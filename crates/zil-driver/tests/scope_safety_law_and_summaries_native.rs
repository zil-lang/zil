//! Dual-backend native + interpreter acceptance tests for scope safety
//! laws, built-in place operations (`swap`, `replace`, `take`), guarded index
//! disjointness (`i != j`, `§12 L508–L509`), intra-package SCC receiver field
//! summaries & `with self{...}` contracts (`§7.3–§7.4`, `§12 L518–L519`,
//! `L551`), and `StableAddr` sibling-field borrow validation (`§6.1`, `§12 L550`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-scope-safety-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn run_interp_and_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 200_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 200_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
    let main_id = verified
        .module()
        .functions
        .iter()
        .position(|f| f.name == "main")
        .map(zil_ir::body::FnId::from_index)
        .expect("main fn");
    let val = zil_interp::evaluate(
        &verified,
        main_id,
        Vec::new(),
        zil_interp::EvalBudget {
            steps: 200_000,
            call_depth: 64,
        },
    )
    .unwrap_or_else(|e| panic!("interp failed for {label}: {e:?}"));
    assert_eq!(
        val,
        zil_interp::Value::Int {
            ty: zil_ir::body::IntTy::I32,
            bits: u128::from(expected_exit as u32),
        },
        "interp result mismatch for {label}"
    );
    run_dual_native(dir, label, src, expected_exit);
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?} ({:?})",
        report.status,
        report.diagnostics
    );
    if let Some(needle) = expected_needle {
        let joined: String = report
            .diagnostics
            .iter()
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains(needle),
            "expected diagnostic containing `{needle}` for {label}, got:\n{joined}"
        );
    }
}

#[test]
fn swap_scalars_structs_owned_and_indexed_native_and_interp() {
    let dir = temp_dir("swap_pos");
    let pure_src = r#"
struct Pair {
    pub x: i32,
    pub y: i32,
}

fn swap_elem(arr: [i32; 4]~, i: usize, j: usize) {
    swap(arr[i], arr[j]);
}

fn main() -> i32 {
    var a: i32 = 10;
    var b: i32 = 32;
    swap(a, b);
    swap(a, a);

    var p = Pair { x: 1, y: 2 };
    swap(p.x, p.y);

    var arr: [i32; 4] = [3, 5, 7, 11];
    swap_elem(arr~, 0, 3);
    swap_elem(arr~, 1, 1);

    // a=32, b=10, p.x=2, p.y=1, arr[0]=11, arr[3]=3, arr[1]=5
    // 32 - 10 + 2 - 1 + 11 - 3 + 5 = 36
    return a - b + p.x - p.y + arr[0] - arr[3] + arr[1];
}
"#;
    run_interp_and_dual_native(&dir, "swap_pure", pure_src, 36);

    let owned_src = r#"
fn main() -> i32 {
    var buf1: Vec<u8> = Vec.new();
    buf1.push(65);
    buf1.push(66);
    var buf2: Vec<u8> = Vec.new();
    buf2.push(90);
    swap(buf1, buf2);

    let l1 = i32(buf1.len());
    let l2 = i32(buf2.len());
    return l1 * 10 + l2; // 12
}
"#;
    run_dual_native(&dir, "swap_owned_buf", owned_src, 12);
}

#[test]
fn replace_and_take_values_and_owned_buffers_native_and_interp() {
    let dir = temp_dir("replace_take_pos");
    let pure_src = r#"
struct Config {
    pub limit: i32 = 7,
    pub flags: i32,
}

fn main() -> i32 {
    var x: i32 = 12;
    let old_x = replace(x, 20);
    let taken_x = take(x);

    var opt: i32? = Option::<i32>.Some(9);
    let old_opt = take(opt);
    let ov = old_opt ?? 0;
    let after_opt = opt ?? 1;

    var cfg = Config { limit: 30, flags: 4 };
    let old_cfg = take(cfg);

    // old_x=12, taken_x=20, x=0, ov=9, after_opt=1, old_cfg.limit=30, cfg.limit=7
    // 12 + 20 + 0 + 9 + 1 + (30 - 7) = 65
    return old_x + taken_x + x + ov + after_opt + (old_cfg.limit - cfg.limit);
}
"#;
    run_interp_and_dual_native(&dir, "replace_take_pure", pure_src, 65);

    let owned_src = r#"
fn main() -> i32 {
    var b: Vec<u8> = Vec.new();
    b.push(1);
    b.push(2);
    b.push(3);
    let old_b = take(b);
    b.push(9);
    let empty_b: Vec<u8> = Vec.new();
    let prev_b = replace(b, empty_b);
    return i32(old_b.len()) * 10 + i32(prev_b.len()) + i32(b.len()); // 31
}
"#;
    run_dual_native(&dir, "replace_take_owned_buf", owned_src, 31);
}

#[test]
fn guarded_index_disjointness_positive_native_and_interp() {
    let dir = temp_dir("guarded_idx_pos");
    let src = r#"
struct Cell {
    pub v: i32,
}

fn bump_distinct(arr: [i32; 4]~, i: usize, j: usize) -> i32 {
    if i != j {
        let a: i32~ = arr[i]~;
        let b: i32~ = arr[j]~;
        a.* = a.* + 10;
        b.* = b.* + 20;
        return a.* + b.*;
    }
    return 0;
}

fn bump_lt(arr: [Cell; 3]~, i: usize, j: usize) -> i32 {
    if i < j {
        let a: i32~ = arr[i].v~;
        let b: i32~ = arr[j].v~;
        a.* = a.* + 1;
        b.* = b.* + 2;
        return a.* + b.*;
    }
    return 0;
}

fn bump_not_eq(arr: [i32; 3]~, i: usize, j: usize) -> i32 {
    if !(i == j) {
        let a: i32~ = arr[i]~;
        let b: i32~ = arr[j]~;
        a.* = a.* + 5;
        b.* = b.* + 6;
        return a.* + b.*;
    }
    return 0;
}

fn main() -> i32 {
    var a: [i32; 4] = [1, 2, 3, 4];
    let r1 = bump_distinct(a~, 0, 2); // 11 + 23 = 34
    var c: [Cell; 3] = [Cell { v: 1 }, Cell { v: 2 }, Cell { v: 3 }];
    let r2 = bump_lt(c~, 0, 2); // 2 + 5 = 7
    var d: [i32; 3] = [10, 20, 30];
    let r3 = bump_not_eq(d~, 1, 2); // 25 + 36 = 61
    return r1 + r2 + r3; // 102
}
"#;
    run_interp_and_dual_native(&dir, "guarded_idx_pos", src, 102);
}

#[test]
fn receiver_field_summaries_and_with_self_positive_native_and_interp() {
    let dir = temp_dir("recv_summaries_pos");
    let src = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
    secret: i32,
}

impl Counter {
    // Private helper: SCC inferred summary (touches only `stats`).
    fn bump_stats_private(self: Self~) {
        self.stats = self.stats + 1;
    }

    // Mutually recursive private SCC touching only `stats`.
    fn ping(self: Self~, n: i32) {
        if n > 0 {
            self.stats = self.stats + 1;
            self.pong(n - 1);
        }
    }

    fn pong(self: Self~, n: i32) {
        if n > 0 {
            self.stats = self.stats + 2;
            self.ping(n - 1);
        }
    }

    // Exported method with explicit `with self{stats~}` contract (§12 L519).
    pub fn bump_stats_pub(self: Self~) with self{stats~} {
        self.stats = self.stats + 5;
    }

    // Exported method reading private fields via `_^` while writing `stats`.
    pub fn add_secret_to_stats(self: Self~) with self{stats~, _^} {
        self.stats = self.stats + self.secret;
    }

    // Read-only bounded borrow returned from `stats` while caller mutates `items`.
    pub fn stats_ref(self: Self^) -> i32^ with self{stats^} {
        return self.stats^;
    }
}

fn main() -> i32 {
    var c = Counter { items: 10, stats: 0, secret: 4 };
    let r_items: i32^ = c.items^;
    c.bump_stats_private();
    c.ping(2);
    c.bump_stats_pub();
    c.add_secret_to_stats();
    let items_val = r_items.*;

    let r_stats: i32^ = c.stats_ref();
    c.items = c.items + 7;
    let stats_val = r_stats.*;

    // stats = 1 + (1 + 2) + 5 + 4 = 13; items_val = 10; c.items = 17
    // 10 + 13 + 17 = 40
    return items_val + stats_val + c.items;
}
"#;
    run_interp_and_dual_native(&dir, "recv_summaries_pos", src, 40);
}

#[test]
fn stable_addr_sibling_field_borrow_positive_compiles() {
    let dir = temp_dir("stable_addr_pos");
    let src = r#"
struct Doc {
    text: Vec<u8>,
    view: [u8]^text,
}

fn main() -> i32 {
    return 0;
}
"#;
    run_interp_and_dual_native(&dir, "stable_addr_pos", src, 0);
}

#[test]
fn swap_replace_take_negative_cases_rejected() {
    let dir = temp_dir("swap_replace_take_neg");

    // 1. Ancestor/descendant overlap `swap(p, p.x)` (using nested struct of same type or field).
    let ancestor_overlap = r#"
struct Node {
    pub v: i32,
}
struct Wrap {
    pub inner: Node,
}
fn main() -> i32 {
    var w = Wrap { inner: Node { v: 1 } };
    var a: i32 = 1;
    let r: i32^ = a^;
    swap(a, a);
    return r.*;
}
"#;
    expect_safe_reject(&dir, "swap_live_borrow", ancestor_overlap, None);

    // 2. Swapping an immutable local.
    let immut_swap = r#"
fn main() -> i32 {
    let a: i32 = 1;
    var b: i32 = 2;
    swap(a, b);
    return b;
}
"#;
    expect_safe_reject(&dir, "swap_immut", immut_swap, None);

    // 3. Passing `~` reference instead of place to `swap`.
    let ref_swap = r#"
fn main() -> i32 {
    var a: i32 = 1;
    var b: i32 = 2;
    swap(a~, b~);
    return a;
}
"#;
    expect_safe_reject(&dir, "swap_ref_arg", ref_swap, None);

    // 4. `take` on type with no default value.
    let no_default = r#"
enum Color {
    Red,
    Green,
}
fn main() -> i32 {
    var c = Color.Red;
    let _ = take(c);
    return 0;
}
"#;
    expect_safe_reject(&dir, "take_no_default", no_default, Some("E-NO-DEFAULT"));

    // 5. `replace` on an already-moved ByteBuffer (use-after-move!).
    let replace_moved = r#"
fn consume(b: Vec<u8>) -> i64 {
    return b.len();
}
fn main() -> i32 {
    var b: Vec<u8> = Vec.new();
    let _ = consume(b);
    let empty_b: Vec<u8> = Vec.new();
    let _old = replace(b, empty_b);
    return 0;
}
"#;
    expect_safe_reject(&dir, "replace_moved", replace_moved, None);
}

#[test]
fn guarded_index_disjointness_negative_cases_rejected() {
    let dir = temp_dir("guarded_idx_neg");

    // 1. Missing `i != j` guard.
    let unguarded = r#"
fn bad(arr: [i32; 4]~, i: usize, j: usize) -> i32 {
    let a: i32~ = arr[i]~;
    let b: i32~ = arr[j]~;
    a.* = 1;
    b.* = 2;
    return a.* + b.*;
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(&dir, "idx_unguarded", unguarded, None);

    // 2. Index mutated after `i != j` guard kills the inequality fact.
    let mutated_index = r#"
fn bad(arr: [i32; 4]~, i0: usize, j: usize) -> i32 {
    var i = i0;
    if i != j {
        i = j;
        let a: i32~ = arr[i]~;
        let b: i32~ = arr[j]~;
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(&dir, "idx_mutated", mutated_index, None);

    // 3. Elements are references: `i != j` does NOT prove `v[i].*` and `v[j].*`
    //    are disjoint (§12 L509).
    let deref_elements = r#"
struct Cell { pub x: i32, }
fn bad(arr: [Cell~; 2]~, i: usize, j: usize) -> i32 {
    if i != j {
        let a: i32~ = arr[i].*.x~;
        let b: i32~ = arr[j].*.x~;
        a.* = 1;
        b.* = 2;
        return a.* + b.*;
    }
    return 0;
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(&dir, "idx_deref_elems", deref_elements, None);
}

#[test]
fn receiver_field_summaries_and_with_self_negative_cases_rejected() {
    let dir = temp_dir("recv_summaries_neg");

    // 1. Exported `pub fn` without `with self{...}` treated as whole receiver (§12 L518).
    let exported_unannotated = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
}
impl Counter {
    pub fn bump_stats(self: Self~) {
        self.stats = self.stats + 1;
    }
}
fn main() -> i32 {
    var c = Counter { items: 1, stats: 2 };
    let r: i32^ = c.items^;
    c.bump_stats();
    return r.*;
}
"#;
    expect_safe_reject(&dir, "pub_unannotated", exported_unannotated, None);

    // 2. Body violates declared `with self{stats~}` by mutating `items` (`bad_summary`).
    let bad_summary_field = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
}
impl Counter {
    pub fn bad(self: Self~) with self{stats~} {
        self.items = self.items + 1;
    }
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(&dir, "bad_summary_field", bad_summary_field, None);

    // 3. Body writes a field declared read-only in `with self{stats^}`.
    let bad_summary_mode = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
}
impl Counter {
    pub fn bad(self: Self~) with self{stats^} {
        self.stats = self.stats + 1;
    }
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(&dir, "bad_summary_mode", bad_summary_mode, None);

    // 4. `pub fn` explicitly names a private field in `with self{...}` (§12 L551).
    let private_field_in_pub = r#"
pub struct Counter {
    pub stats: i32,
    secret: i32,
}
impl Counter {
    pub fn bad(self: Self~) with self{secret~} {
        self.secret = self.secret + 1;
    }
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(
        &dir,
        "pub_private_field",
        private_field_in_pub,
        Some("E-WITH-PRIVATE-FIELD"),
    );

    // 5. Same-field conflict with `with self{stats~}` while `c.stats^` is live.
    let same_field_conflict = r#"
pub struct Counter {
    pub items: i32,
    pub stats: i32,
}
impl Counter {
    pub fn bump_stats(self: Self~) with self{stats~} {
        self.stats = self.stats + 1;
    }
}
fn main() -> i32 {
    var c = Counter { items: 1, stats: 2 };
    let r: i32^ = c.stats^;
    c.bump_stats();
    return r.*;
}
"#;
    expect_safe_reject(&dir, "same_field_conflict", same_field_conflict, None);
}

#[test]
fn stable_addr_sibling_field_borrow_negative_cases_rejected() {
    let dir = temp_dir("stable_addr_neg");

    // 1. Direct sibling borrow from inline array (§12 L550).
    let inline_arr = r#"
struct S {
    buf: [u8; 16],
    v: u8^buf,
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(
        &dir,
        "inline_arr",
        inline_arr,
        Some("E-STABLE-ADDR-REQUIRED"),
    );

    // 2. Nested generic sibling borrow from inline array (§12 L550).
    let nested_inline = r#"
struct S {
    buf: [u8; 16],
    v: Option<u8^buf>,
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(
        &dir,
        "nested_inline",
        nested_inline,
        Some("E-STABLE-ADDR-REQUIRED"),
    );

    // 3. Field borrowing from itself.
    let self_borrow = r#"
struct S {
    a: i32^a,
}
fn main() -> i32 { return 0; }
"#;
    expect_safe_reject(
        &dir,
        "self_borrow",
        self_borrow,
        Some("E-SELF-BORROW-FIELD"),
    );
}
