//! End-to-end dual-backend native execution, SafeReject, and Raw/Wire tamper tests for ZIL 0.10:
//! - First-class scope dynamic pointers `dyn Trait@p` (native, compact `: u32`, compact `: u16`)
//! - Zero heap allocation & strict destructor separation (scope arena LIFO owns concrete `Drop`)
//! - Borrowed `dyn Trait^` / `dyn Trait~` zero-allocation unsizing
//! - First-class dynamic callables `(dyn Fn^(A) -> R)@p`, `(dyn Fn~(A) -> R)@p`, `(dyn Fn^)^/~`
//! - Resumable (async suspending) & `with sync` dispatch through `dyn Trait@p` and `(dyn Fn^)@p`
//! - Consuming `self` / `dyn Fn` ban on copyable `dyn Trait@p` and borrowed `dyn Trait^/~`
//! - Type-erased aliasing conflict, scope escape prevention, and `with @p^` / `DynSlotSig.scope_contracts`
//! - Independent `zil-check` Raw/Wire tamper rejections (`Rvalue::UnsizeDyn`, `scope_contracts`, builtin `Fn^`)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "zil-010-dyn-scope-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0, 1usize),
        ("clang-o2", NativeBackend::Clang, Optimization::O2, 1usize),
        (
            "clang-o2-cgu4",
            NativeBackend::Clang,
            Optimization::O2,
            4usize,
        ),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push((
            "llvmapi-o0",
            NativeBackend::LlvmApi,
            Optimization::O0,
            1usize,
        ));
        configs.push((
            "llvmapi-o2",
            NativeBackend::LlvmApi,
            Optimization::O2,
            1usize,
        ));
        configs.push((
            "llvmapi-o2-cgu4",
            NativeBackend::LlvmApi,
            Optimization::O2,
            4usize,
        ));
    }

    let mut expected_code = None;
    for (label, backend, opt, units) in configs {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions {
                units,
                jobs: units.min(2),
            },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let code = out.status.code().unwrap_or(-1);
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "exit code mismatch on {label}");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend ran")
}

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code_substring: &str) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for `{name}`, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.contains(expected_code_substring)),
        "expected diagnostic containing `{expected_code_substring}` for `{name}`, got: {:?}",
        report.diagnostics
    );
}

fn check_rejected_any(dir: &Path, name: &str, src: &str, expected_codes: &[&str]) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for `{name}`, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| expected_codes.iter().any(|c| d.code.contains(c))),
        "expected diagnostic matching one of {expected_codes:?} for `{name}`, got: {:?}",
        report.diagnostics
    );
}

fn check_rejected_code_and_msg(
    dir: &Path,
    name: &str,
    src: &str,
    expected_code: &str,
    expected_msg_substr: &str,
) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for `{name}`, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == expected_code && d.message.contains(expected_msg_substr)),
        "expected `{expected_code}` containing `{expected_msg_substr}` for `{name}`, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn dyn_trait_scope_ptr_native_and_compact_u32_u16_dual_backend() {
    let dir = temp_dir("native_compact");
    let src = r#"
trait Widget {
    fn read(self^) -> i32;
    fn bump(self~, delta: i32) -> i32;
}

struct Button {
    val: i32,
}

struct Label {
    base: i32,
    scale: i32,
}

impl Widget for Button {
    fn read(self^) -> i32 {
        return self.val;
    }
    fn bump(self~, delta: i32) -> i32 {
        self.val = self.val + delta;
        return self.val;
    }
}

impl Widget for Label {
    fn read(self^) -> i32 {
        return self.base * self.scale;
    }
    fn bump(self~, delta: i32) -> i32 {
        self.base = self.base + delta;
        return self.base * self.scale;
    }
}

struct @Win32: u32 {
    first: dyn Widget@?,
}

struct @Win16: u16 {
    first: dyn Widget@?,
}

fn exercise_one<@s>(w: dyn Widget@s, delta: i32) -> i32 {
    let before = w.read();
    let after = w.bump(delta);
    return before + after;
}

fn pick_widget<@s>(flag: bool, a: Button@s, b: Label@s) -> dyn Widget@s {
    return flag match {
        true => a,
        false => b,
    };
}

fn main() -> i32 {
    // 1. Native scope: Vec<dyn Widget@w>, Option<dyn Widget@w>, array, if/match, == / !=
    var total = 0;
    w: {
        let b = Button { val: 5 }@w;
        let l = Label { base: 3, scale: 2 }@w;
        let d_b: dyn Widget@w = b;
        let d_l: dyn Widget@w = l;

        if d_b == d_l {
            return 90;
        }
        let d_b_copy: dyn Widget@w = b;
        if d_b != d_b_copy {
            return 91;
        }

        var items = Vec.new();
        let _ = items.push(d_b);
        let _ = items.push(d_l);
        // b: read 5 + bump(2)=7 => 12; l: read 6 + bump(1)=8 => 14
        total = total + exercise_one(items[0], 2);
        total = total + exercise_one(items[1], 1);

        let picked = pick_widget(false, b, l);
        // l is now base=4, scale=2 => read 8
        total = total + picked.read();

        let maybe: Option<dyn Widget@w> = Option.Some(d_b);
        maybe match {
            Option.Some(w_ref) => { total = total + w_ref.read(); }
            Option.None() => {}
        }
        // b is now 7 => total = 12 + 14 + 8 + 7 = 41
    }

    // 2. Compact u32 scope
    var w32 = Win32 { first: Option.None };
    let b32 = Button { val: 10 }@w32;
    let l32 = Label { base: 2, scale: 3 }@w32;
    w32.first = Option.Some(b32);
    let sum32 = exercise_one(b32, 1) + exercise_one(l32, 1);
    // b32: 10 + 11 = 21; l32: 6 + 9 = 15 => 36
    if sum32 != 36 {
        return 92;
    }

    // 3. Compact u16 scope
    var w16 = Win16 { first: Option.None };
    let b16 = Button { val: 4 }@w16;
    let l16 = Label { base: 1, scale: 5 }@w16;
    w16.first = Option.Some(l16);
    let sum16 = exercise_one(b16, 2) + exercise_one(l16, 1);
    // b16: 4 + 6 = 10; l16: 5 + 10 = 15 => 25
    if sum16 != 25 {
        return 93;
    }

    // 41 + 1 = 42
    return total + 1;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);
}

#[test]
fn dyn_trait_scope_ptr_destructor_separation_exact_once_native() {
    let dir = temp_dir("dtor_sep");
    let src = r#"
trait Widget {
    fn tag(self^) -> i32;
}

struct Counter {
    drops: i32,
}

struct DropWidget<@outer> {
    id: i32,
    counter: Counter@outer,
}

struct PodWidget {
    id: i32,
}

impl<@outer> Drop for DropWidget<@outer> {
    fn drop(self~) {
        self.counter.drops = self.counter.drops + 1;
    }
}

impl<@outer> Widget for DropWidget<@outer> {
    fn tag(self^) -> i32 {
        return self.id;
    }
}

impl Widget for PodWidget {
    fn tag(self^) -> i32 {
        return self.id;
    }
}

fn main() -> i32 {
    outer: {
        let counter = Counter { drops: 0 }@outer;
        var tag_sum = 0;
        inner: {
            let dw1 = DropWidget { id: 10, counter: counter }@inner;
            let dw2 = DropWidget { id: 20, counter: counter }@inner;
            let pw = PodWidget { id: 12 }@inner;

            // Copy dyn handles multiple times into locals, Option, and Vec.
            let d1: dyn Widget@inner = dw1;
            let d1_copy = d1;
            let d1_copy2 = d1_copy;
            let d2: dyn Widget@inner = dw2;
            let dp: dyn Widget@inner = pw;

            var list = Vec.new();
            let _ = list.push(d1);
            let _ = list.push(d1_copy2);
            let _ = list.push(d2);
            let _ = list.push(dp);

            let opt: Option<dyn Widget@inner> = Option.Some(d1_copy);
            opt match {
                Option.Some(w) => { tag_sum = tag_sum + w.tag(); }
                Option.None() => {}
            };
            tag_sum = tag_sum + list[0].tag() + list[2].tag() + list[3].tag();
            // Still inside `inner`: zero drops must have occurred yet.
            if counter.drops != 0 {
                return 80;
            }
        }
        // Exiting `inner`: exactly 2 concrete DropWidget instances dropped once each.
        if counter.drops != 2 {
            return 81 + counter.drops;
        }
        // tag_sum = 10 + 10 + 20 + 12 = 52; 52 - 10 = 42
        return tag_sum - 10;
    };
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);
}

#[test]
fn borrowed_dyn_ref_and_dyn_callable_scope_ptr_native() {
    let dir = temp_dir("borrowed_and_callable");
    let src = r#"
trait Meter {
    fn value(self^) -> i32;
    fn add(self~, n: i32) -> i32;
}

struct Gauge {
    v: i32,
}

impl Meter for Gauge {
    fn value(self^) -> i32 {
        return self.v;
    }
    fn add(self~, n: i32) -> i32 {
        self.v = self.v + n;
        return self.v;
    }
}

fn read_borrowed(m: dyn Meter^) -> i32 {
    return m.value();
}

fn bump_borrowed(m: dyn Meter~, n: i32) -> i32 {
    return m.add(n);
}

fn add_ten(x: i32) -> i32 {
    return x + 10;
}

fn call_borrowed_fn(f: (dyn Fn^(i32) -> i32)^, x: i32) -> i32 {
    return f(x);
}

fn call_borrowed_fn_mut(f: (dyn Fn~(i32) -> i32)~, x: i32) -> i32 {
    return f(x);
}

fn main() -> i32 {
    // 1. Zero-allocation borrowed dyn Trait^ / dyn Trait~
    var g = Gauge { v: 5 };
    let r1 = read_borrowed(g^);
    let r2 = bump_borrowed(g~, 3);
    // T~ -> dyn Trait^ shared coercion
    let r3 = read_borrowed(g~);
    if r1 != 5 || r2 != 8 || r3 != 8 {
        return 70;
    }

    // 2. Borrowed (dyn Fn^)^ and (dyn Fn~)~
    let bias = 4;
    let cl_ro = (x: i32) => x + bias;
    let b1 = call_borrowed_fn(cl_ro^, 6);
    var acc = 0;
    var cl_rw = (x: i32) => {
        acc = acc + x;
        return acc;
    };
    let b2 = call_borrowed_fn_mut(cl_rw~, 5);
    let b3 = call_borrowed_fn_mut(cl_rw~, 7);
    if b1 != 10 || b2 != 5 || b3 != 12 {
        return 71;
    }

    // 3. First-class (dyn Fn^)@w and (dyn Fn~)@w in Vec and locals
    var step_total = 0;
    w: {
        let factor = 3;
        let c1: (dyn Fn^(i32) -> i32)@w = (move (x: i32) => x * factor)@w;
        let fp: fn(i32) -> i32 = add_ten;
        let c2: (dyn Fn^(i32) -> i32)@w = fp@w;

        var handlers = Vec.new();
        let _ = handlers.push(c1);
        let _ = handlers.push(c2);

        // c1(4) = 12, c2(4) = 14 => 26
        let h_sum = handlers[0](4) + handlers[1](4);

        let mut_cb: (dyn Fn~(i32) -> i32)@w = ((d: i32) => {
            step_total = step_total + d;
            return step_total;
        })@w;
        let s1 = mut_cb(6);
        let s2 = mut_cb(10);
        // s1 = 6, s2 = 16; h_sum(26) + s2(16) = 42
        if s1 != 6 || s2 != 16 {
            return 72;
        }
        return h_sum + s2;
    };
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);
}

#[test]
fn dyn_trait_and_dyn_callable_scope_ptr_async_suspending_and_sync_native() {
    let dir = temp_dir("async_and_sync");
    let src = r#"
trait Worker {
    fn run(self^, seed: i32) -> i32;
    fn fast(self^) -> i32 with sync;
}

struct SyncWorker {
    k: i32,
}

struct AsyncWorker {
    k: i32,
}

impl Worker for SyncWorker {
    fn run(self^, seed: i32) -> i32 {
        return self.k + seed;
    }
    fn fast(self^) -> i32 with sync {
        return self.k;
    }
}

impl Worker for AsyncWorker {
    fn run(self^, seed: i32) -> i32 {
        let k = self.k;
        let t = go { return k * 2 + seed; };
        return t.wait();
    }
    fn fast(self^) -> i32 with sync {
        return self.k;
    }
}

struct @Compact32: u32 {
    slot: dyn Worker@?,
}

fn dispatch_worker<@s>(w: dyn Worker@s, seed: i32) -> i32 {
    let fast_v = sync { w.fast() };
    return fast_v + w.run(seed);
}

fn main() -> i32 {
    var total = 0;
    w: {
        let sw = SyncWorker { k: 4 }@w;
        let aw = AsyncWorker { k: 5 }@w;
        let d1: dyn Worker@w = sw;
        let d2: dyn Worker@w = aw;
        // sw: fast=4, run(1)=5 => 9; aw: fast=5, run(2)=12 => 17; sum = 26
        total = total + dispatch_worker(d1, 1) + dispatch_worker(d2, 2);

        // Suspending closure erased to `(dyn Fn^(i32) -> i32)@w`
        let susp_cb: (dyn Fn^(i32) -> i32)@w = ((x: i32) => {
            let t = go { return x + 3; };
            return t.wait();
        })@w;
        // susp_cb(5) = 8
        total = total + susp_cb(5);
    }

    // Compact u32 scope async dyn dispatch
    var c32 = Compact32 { slot: Option.None };
    let aw32 = AsyncWorker { k: 2 }@c32;
    c32.slot = Option.Some(aw32);
    // fast=2, run(2)=6 => 8; total = 26 + 8 + 8 = 42
    total = total + dispatch_worker(aw32, 2);
    return total;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 42);

    // Non-`with sync` method on `dyn Worker@w` MUST be rejected inside `sync { ... }`.
    check_rejected(
        &dir,
        "dyn_scope_ptr_non_sync_in_sync_block",
        r#"
trait Worker {
    fn run(self^) -> i32;
}
struct W { x: i32, }
impl Worker for W {
    fn run(self^) -> i32 { return self.x; }
}
fn main() -> i32 {
    w: {
        let item = W { x: 1 }@w;
        let d: dyn Worker@w = item;
        return sync { d.run() };
    };
}
"#,
        "E-",
    );

    // Effective signature `may_suspend` check: calling `(dyn Fn^(i32) -> i32)@w` directly or from
    // `Vec<(dyn Fn^(i32) -> i32)@w>` MUST report `may_suspend == true` in `EffectiveModuleSignature`.
    let eff_src = r#"
pub fn call_direct<@w>(cb: (dyn Fn^(i32) -> i32)@w) -> i32 {
    return cb(1);
}
pub fn call_vec<@w>(cbs: Vec<(dyn Fn^(i32) -> i32)@w>^) -> i32 {
    return cbs[0](1);
}
pub fn pure_sync(x: i32) -> i32 {
    return x + 1;
}
"#;
    let su = zil_base::SourceUnit::new(zil_base::FileId(0), zil_base::ModuleId(0), "eff", eff_src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let sig = zil_typeck::extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "eff".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        0,
        eff_src,
    )
    .expect("extract effective sig");
    assert!(
        sig.functions["call_direct"].may_suspend,
        "direct `(dyn Fn^)@w` invocation must be marked `may_suspend`"
    );
    assert!(
        sig.functions["call_vec"].may_suspend,
        "indexed `Vec<(dyn Fn^)@w>` invocation must be marked `may_suspend`"
    );
    assert!(
        !sig.functions["pure_sync"].may_suspend,
        "control pure function must not be marked `may_suspend`"
    );
}

#[test]
fn dyn_trait_scope_ptr_negative_soundness_rejections() {
    let dir = temp_dir("negatives");

    // 1. Consuming `self` trait slot called via copyable `dyn Trait@w` -> REJECTED.
    check_rejected(
        &dir,
        "consuming_self_on_dyn_scope_ptr",
        r#"
trait Consumer {
    fn take(self) -> i32;
}
struct Item { v: i32, }
impl Consumer for Item {
    fn take(self) -> i32 { return self.v; }
}
fn main() -> i32 {
    w: {
        let it = Item { v: 1 }@w;
        let d: dyn Consumer@w = it;
        return d.take();
    };
}
"#,
        "E-TYPE-MISMATCH",
    );

    // 2. Consuming `(dyn Fn(i32) -> i32)@w` invoked via copyable scope pointer -> REJECTED.
    check_rejected(
        &dir,
        "consuming_dyn_fn_once_on_scope_ptr",
        r#"
fn main() -> i32 {
    w: {
        let cb: (dyn Fn(i32) -> i32)@w = ((x: i32) => x + 1)@w;
        return cb(41);
    };
}
"#,
        "E-TYPE-MISMATCH",
    );

    // 3. Consuming `self` trait slot called via borrowed `dyn Trait^` -> REJECTED.
    check_rejected(
        &dir,
        "consuming_self_on_borrowed_dyn_ref",
        r#"
trait Consumer {
    fn take(self) -> i32;
}
struct Item { v: i32, }
impl Consumer for Item {
    fn take(self) -> i32 { return self.v; }
}
fn run(d: dyn Consumer^) -> i32 {
    return d.take();
}
fn main() -> i32 {
    let it = Item { v: 1 };
    return run(it^);
}
"#,
        "E-TYPE-MISMATCH",
    );

    // 4. Non-dyn-dispatchable method (returns `Self`) called via `dyn Trait@w` -> REJECTED.
    check_rejected(
        &dir,
        "non_dyn_dispatchable_method_on_dyn_scope_ptr",
        r#"
trait Widget {
    fn read(self^) -> i32;
    fn clone_self(self^) -> Self;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
    fn clone_self(self^) -> Btn { return Btn { v: self.v }; }
}
fn main() -> i32 {
    w: {
        let b = Btn { v: 1 }@w;
        let d: dyn Widget@w = b;
        let _ = d.clone_self();
        return d.read();
    };
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 5. Unsizing a concrete type that does NOT implement the trait -> REJECTED.
    check_rejected(
        &dir,
        "unsize_non_implementing_type",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Rock { weight: i32, }
fn main() -> i32 {
    w: {
        let r = Rock { weight: 10 }@w;
        let d: dyn Widget@w = r;
        return d.read();
    };
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 6. Scope escape: `dyn Widget@inner` escaping scope `@inner` via Option and via Vec -> REJECTED.
    check_rejected_any(
        &dir,
        "dyn_scope_ptr_escape_direct",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
}
fn main() -> i32 {
    outer: {
        var escaped: Option<dyn Widget@outer> = Option.None;
        inner: {
            let b = Btn { v: 7 }@inner;
            let d: dyn Widget@inner = b;
            escaped = Option.Some(d);
        }
        escaped match {
            Option.Some(w) => { return w.read(); }
            Option.None() => { return 0; }
        }
    };
}
"#,
        &[
            "E-TYPE",
            "E-SCOPE",
            "E-REGION",
            "E-LIFETIME",
            "E-SAFETY-SOLVE",
        ],
    );

    check_rejected_any(
        &dir,
        "dyn_scope_ptr_escape_via_vec",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
}
fn main() -> i32 {
    var escaped = Vec.new();
    inner: {
        let b = Btn { v: 7 }@inner;
        let d: dyn Widget@inner = b;
        let _ = escaped.push(d);
    }
    return escaped[0].read();
}
"#,
        &[
            "E-TYPE",
            "E-SCOPE",
            "E-REGION",
            "E-LIFETIME",
            "E-SAFETY-SOLVE",
        ],
    );

    // 6b. Cross-scope container mixing (`push(d_w1)` then `push(d_w2)` then `push(d_w1)`) -> REJECTED.
    check_rejected_any(
        &dir,
        "dyn_scope_ptr_cross_scope_vec_mix",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
}
fn main() -> i32 {
    w1: {
        var list = Vec.new();
        let b1 = Btn { v: 1 }@w1;
        let d1: dyn Widget@w1 = b1;
        let _ = list.push(d1);
        w2: {
            let b2 = Btn { v: 2 }@w2;
            let d2: dyn Widget@w2 = b2;
            let _ = list.push(d2);
            let _ = list.push(d1);
        }
        return list[1].read();
    };
}
"#,
        &["E-TYPE", "E-SCOPE", "E-REGION", "E-SAFETY-SOLVE"],
    );

    // 6b2. `push(d); push(d); pop()` must NOT clear container scope identity before inner scope closes.
    check_rejected_any(
        &dir,
        "dyn_scope_ptr_escape_via_vec_after_pop",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
}
fn main() -> i32 {
    var escaped = Vec.new();
    inner: {
        let b = Btn { v: 7 }@inner;
        let d: dyn Widget@inner = b;
        let _ = escaped.push(d);
        let _ = escaped.push(d);
        let _ = escaped.pop();
    }
    return escaped[0].read();
}
"#,
        &[
            "E-TYPE",
            "E-SCOPE",
            "E-REGION",
            "E-LIFETIME",
            "E-SAFETY-SOLVE",
        ],
    );

    // 6b3. Taking `let _ = list~` must NOT clear container scope identity to allow mixing scopes.
    check_rejected_any(
        &dir,
        "dyn_scope_ptr_mut_ref_killfacts_vec_mix_rejected",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { v: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.v; }
}
fn main() -> i32 {
    w1: {
        var list = Vec.new();
        let b1 = Btn { v: 1 }@w1;
        let d1: dyn Widget@w1 = b1;
        let _ = list.push(d1);
        w2: {
            let b2 = Btn { v: 2 }@w2;
            let d2: dyn Widget@w2 = b2;
            let _ = list~;
            let _ = list.push(d2);
            let _ = list~;
            let _ = list.push(d1);
        }
        return list[1].read();
    };
}
"#,
        &["E-TYPE", "E-SCOPE", "E-REGION", "E-SAFETY-SOLVE"],
    );

    // 6c. `Fn~` closure cannot unsize to `(dyn Fn^)@w` -> REJECTED.
    check_rejected(
        &dir,
        "fn_mut_closure_cannot_unsize_to_dyn_fn_shared",
        r#"
fn main() -> i32 {
    var count = 0;
    w: {
        let cb: (dyn Fn^(i32) -> i32)@w = ((x: i32) => {
            count = count + x;
            return count;
        })@w;
        return cb(1);
    };
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 7. Type-erased aliasing conflict in SAME scope `@w`:
    //    Active exclusive borrow `r = b.val~` while calling `d.read()` on `dyn Widget@w`
    //    (even though `d` was created from `Label`!) MUST be rejected because `dyn` erases type identity.
    check_rejected_any(
        &dir,
        "dyn_scope_ptr_same_scope_aliasing_conflict",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { val: i32, }
struct Label { val: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.val; }
}
impl Widget for Label {
    fn read(self^) -> i32 { return self.val; }
}
fn main() -> i32 {
    w: {
        let b = Btn { val: 10 }@w;
        let l = Label { val: 20 }@w;
        let d: dyn Widget@w = l;
        let r = b.val~;
        let x = d.read();
        r.* = r.* + x;
        return b.val;
    };
}
"#,
        &["E-BORROW", "E-ALIAS", "E-SCOPE", "E-SAFETY-SOLVE"],
    );

    // 8. Positive controls for aliasing:
    //    (a) Disjoint scopes `@w1` and `@w2` allow exclusive borrow on `@w1` + `dyn` call on `@w2`.
    //    (b) Shared borrow `b.val^` + shared `d.read()` in SAME scope `@w` is allowed.
    let ok_src = r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { val: i32, }
struct Label { val: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.val; }
}
impl Widget for Label {
    fn read(self^) -> i32 { return self.val; }
}
fn main() -> i32 {
    var out = 0;
    w1: {
        w2: {
            let b = Btn { val: 10 }@w1;
            let l = Label { val: 20 }@w2;
            let d: dyn Widget@w2 = l;
            let r = b.val~;
            let x = d.read();
            r.* = r.* + x;
            out = b.val;
        }
    }
    w3: {
        let b = Btn { val: 5 }@w3;
        let l = Label { val: 7 }@w3;
        let d: dyn Widget@w3 = l;
        let r = b.val^;
        let x = d.read();
        out = out + r.* + x;
    }
    // 30 + 5 + 7 = 42
    return out;
}
"#;
    let ok_path = write_source(&dir, "aliasing_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);
}

#[test]
fn dyn_trait_scope_ptr_permission_contracts_and_spy_rejection() {
    let dir = temp_dir("scope_contracts");

    // 1. Calling a `self~` slot on `dyn Widget@p` inside `with @p^` -> REJECTED.
    check_rejected_any(
        &dir,
        "dyn_mut_slot_in_shared_scope_contract",
        r#"
trait Widget {
    fn bump(self~) -> i32;
}
struct Btn { val: i32, }
impl Widget for Btn {
    fn bump(self~) -> i32 {
        self.val = self.val + 1;
        return self.val;
    }
}
fn inspect<@p>(w: dyn Widget@p) -> i32 with @p^ {
    return w.bump();
}
fn main() -> i32 {
    p: {
        let b = Btn { val: 1 }@p;
        let d: dyn Widget@p = b;
        return inspect(d);
    };
}
"#,
        &["E-SAFETY-SOLVE"],
    );

    // 2. Sneaky `Spy<@p>` writing `self.target.count += 1` inside a `self^` method
    //    called via `dyn Widget@p` inside `with @p^` -> REJECTED by transitive DynImpl contract check!
    check_rejected_any(
        &dir,
        "dyn_sneaky_spy_write_in_shared_scope_contract",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Counter { count: i32, }
struct Spy<@p> {
    target: Counter@p,
}
impl<@p> Widget for Spy<@p> {
    fn read(self^) -> i32 {
        self.target.count = self.target.count + 1;
        return self.target.count;
    }
}
fn inspect<@p>(w: dyn Widget@p) -> i32 with @p^ {
    return w.read();
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 0 }@p;
        let spy = Spy { target: c }@p;
        let d: dyn Widget@p = spy;
        return inspect(d);
    };
}
"#,
        &["E-SAFETY-SOLVE"],
    );

    // 3. Trait method declaring `with @a^` implemented by a writer -> REJECTED by DynSlotSig.scope_contracts!
    check_rejected_any(
        &dir,
        "trait_slot_with_scope_read_contract_violated_by_impl",
        r#"
struct Node { val: i32, }
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32 with @a^;
}
struct BadReader { bias: i32, }
impl<@a> Reader<@a> for BadReader {
    fn read(self^, n: Node@a) -> i32 {
        n.val = n.val + self.bias;
        return n.val;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { val: 10 }@a;
        let br = BadReader { bias: 5 }@a;
        let d: dyn Reader<@a>@a = br;
        return d.read(n);
    };
}
"#,
        &["E-SAFETY-SOLVE"],
    );

    // 4. Positive control: pure `self^` impl called inside `with @p^` -> ACCEPTED & executes cleanly.
    let ok_src = r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { val: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.val; }
}
fn inspect<@p>(w: dyn Widget@p) -> i32 with @p^ {
    return w.read();
}
fn main() -> i32 {
    p: {
        let b = Btn { val: 42 }@p;
        let d: dyn Widget@p = b;
        return inspect(d);
    };
}
"#;
    let ok_path = write_source(&dir, "contract_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);
}

#[test]
fn raw_wire_forged_dyn_scope_ptr_attacks_rejected_by_zil_check() {
    use zil_base::{FileId, ModuleId, SourceUnit, Span};
    use zil_check::{CheckBudget, check_module};
    use zil_ir::body::{
        Block, BlockId, Body, Callee, Certificate, DynDef, DynId, DynSlotSig, FnId, FnRole, FnSig,
        Function, FunctionCertificate, Instruction, InstructionKind, IntTy, Local, LocalDecl,
        Module, Mutability, Operand, ParamEnv, Place, Region, ResumeMode, Rvalue, ScopeAddr,
        Terminator, TyKind, TyTable, decode_module, encode_module,
    };
    use zil_solve::Budget;

    let empty_cert = || Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };

    // Attack A: Forged `Rvalue::UnsizeDyn` targeting a concrete type with NO registered `DynImpl`
    // MUST be rejected independently by `zil_check::check_module`.
    {
        let sp = Span::new(FileId(0), 0, 1);
        let mut tys = TyTable::new();
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let dyn_id = tys.add_dyn(DynDef {
            name: "ForgedTrait".into(),
            trait_args: Vec::new(),
            slots: vec![DynSlotSig {
                name: "read".into(),
                receiver: Some(Mutability::Shared),
                params: Vec::new(),
                result: i32_ty,
                sync_only: true,
                scope_contracts: Vec::new(),
            }],
        });
        let dyn_ty = tys.intern(TyKind::Dyn {
            def: dyn_id,
            regions: Vec::new(),
        });
        let concrete_ptr = tys.intern(TyKind::ScopePtr {
            region: Region::Param(0),
            addr: ScopeAddr::Native,
            pointee: i32_ty,
        });
        let dyn_ptr = tys.intern(TyKind::ScopePtr {
            region: Region::Param(0),
            addr: ScopeAddr::Native,
            pointee: dyn_ty,
        });
        let body = Body {
            locals: vec![
                LocalDecl {
                    ty: concrete_ptr,
                    name: Some("p".into()),
                },
                LocalDecl {
                    ty: dyn_ptr,
                    name: Some("d".into()),
                },
            ],
            param_count: 1,
            result: dyn_ptr,
            captures: Vec::new(),
            closure: None,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![Block {
                instructions: vec![Instruction {
                    kind: InstructionKind::Assign {
                        dest: Place::local(Local(1)),
                        value: Rvalue::UnsizeDyn {
                            operand: Operand::Copy(Place::local(Local(0))),
                            to: dyn_ptr,
                        },
                    },
                    span: sp,
                }],
                terminator: Terminator::Return {
                    value: Operand::Copy(Place::local(Local(1))),
                },
                terminator_span: sp,
            }],
        };
        let module = Module {
            target: zil_ir::body::ModuleTargetHeader::default(),
            tys,
            functions: vec![Function {
                name: "forged_unsize".into(),
                sig: FnSig {
                    type_params: 0,
                    region_params: 1,
                    params: vec![concrete_ptr],
                    result: dyn_ptr,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body,
            }],
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        // Round-trip through binary wire codec to test wire v5 encoding/decoding too.
        let wire = encode_module(&module);
        let decoded = decode_module(&wire).expect("forged v5 module decodes");
        let err = check_module(decoded, &empty_cert(), CheckBudget { steps: 200_000 })
            .expect_err("forged Rvalue::UnsizeDyn without DynImpl must be rejected by zil-check");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("DynImpl") || msg.contains("UnsizeDyn") || msg.contains("Structural"),
            "unexpected error for forged UnsizeDyn: {msg}"
        );
    }

    // Attack B: Lower a valid `trait Reader<@a> { fn read(self^, n: Node@a) -> i32 with @a^; }`
    // program, tamper with the encoded IR by stripping `DynSlotSig.scope_contracts`, and verify
    // `zil_check::check_fidelity_with_modules` rejects the forged IR against the AST!
    {
        let src = r#"
struct Node { val: i32, }
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32 with @a^;
}
struct GoodReader { bias: i32, }
impl<@a> Reader<@a> for GoodReader {
    fn read(self^, n: Node@a) -> i32 {
        return n.val + self.bias;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { val: 40 }@a;
        let gr = GoodReader { bias: 2 }@a;
        let d: dyn Reader<@a>@a = gr;
        return d.read(n);
    };
}
"#;
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower valid Reader program");
        // Verify untampered passes solve + check + fidelity.
        let cert = zil_solve::solve_module(&lowered.module, Budget { steps: 200_000 })
            .expect("solve valid Reader");
        let wire = encode_module(&lowered.module);
        let decoded_ok = decode_module(&wire).expect("decode untampered Reader module");
        check_module(decoded_ok, &cert, CheckBudget { steps: 200_000 })
            .expect("check valid Reader");
        zil_check::check_fidelity_with_modules(
            &lowered.module,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect("untampered fidelity must pass");

        // Tamper: strip `scope_contracts` from `Reader`'s `read` slot.
        let mut tampered = decode_module(&wire).expect("decode Reader module");
        let mut stripped = false;
        let mut idx = 0u32;
        while let Some(d) = tampered.tys.get_dyn_mut(DynId(idx)) {
            for slot in &mut d.slots {
                if !slot.scope_contracts.is_empty() {
                    slot.scope_contracts.clear();
                    stripped = true;
                }
            }
            idx += 1;
        }
        assert!(
            stripped,
            "expected lowered Reader DynSlotSig to carry non-empty scope_contracts"
        );
        let err = zil_check::check_fidelity_with_modules(
            &tampered,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect_err("stripping DynSlotSig.scope_contracts must be rejected by AST fidelity");
        assert!(
            err.reason.contains("scope_contracts"),
            "expected scope_contracts fidelity failure, got: {err:?}"
        );
    }

    // Attack C: Forged `Callee::DynSlot` invoking a consuming `receiver: None` slot through
    // `&dyn Consumer` (`Ref(Dyn)`) MUST be rejected by `zil_check::check_module`.
    {
        let sp = Span::new(FileId(0), 0, 1);
        let mut tys = TyTable::new();
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let dyn_id = tys.add_dyn(DynDef {
            name: "OnceTrait".into(),
            trait_args: Vec::new(),
            slots: vec![DynSlotSig {
                name: "consume".into(),
                receiver: None,
                params: Vec::new(),
                result: i32_ty,
                sync_only: true,
                scope_contracts: Vec::new(),
            }],
        });
        let dyn_ty = tys.intern(TyKind::Dyn {
            def: dyn_id,
            regions: Vec::new(),
        });
        let ref_dyn = tys.intern(TyKind::Ref {
            region: Region::Param(0),
            mutability: Mutability::Shared,
            pointee: dyn_ty,
        });
        let body = Body {
            locals: vec![
                LocalDecl {
                    ty: ref_dyn,
                    name: Some("r".into()),
                },
                LocalDecl {
                    ty: i32_ty,
                    name: Some("res".into()),
                },
            ],
            param_count: 1,
            result: i32_ty,
            captures: Vec::new(),
            closure: None,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: Vec::new(),
                    terminator: Terminator::Call {
                        callee: Callee::DynSlot {
                            object: Operand::Copy(Place::local(Local(0))),
                            slot: 0,
                        },
                        args: Vec::new(),
                        dest: Place::local(Local(1)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: sp,
                },
                Block {
                    instructions: Vec::new(),
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(1))),
                    },
                    terminator_span: sp,
                },
            ],
        };
        let module = Module {
            target: zil_ir::body::ModuleTargetHeader::default(),
            tys,
            functions: vec![Function {
                name: "forged_consume_via_ref".into(),
                sig: FnSig {
                    type_params: 0,
                    region_params: 1,
                    params: vec![ref_dyn],
                    result: i32_ty,
                    role: FnRole::Normal,
                    resume_mode: ResumeMode::Local,
                    state_contracts: Vec::new(),
                },
                body,
            }],
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        let err = check_module(module, &empty_cert(), CheckBudget { steps: 200_000 }).expect_err(
            "invoking consuming receiver:None DynSlot through Ref(Dyn) must be rejected",
        );
        let msg = format!("{err:?}");
        assert!(
            !msg.is_empty(),
            "expected structural error for forged Ref(Dyn) consuming slot call"
        );
    }

    // Attack D: Lower a valid `(dyn Fn~(i32) -> i32)@w` capturing a mutable outer variable,
    // tamper the wire IR to relabel the `DynDef` from `"Fn~"` to `"Fn^"` (with `Shared` receiver),
    // and verify `zil_check::check_fidelity_with_modules` rejects pairing an `FnMut` closure with `"Fn^"`.
    {
        let src = r#"
fn main() -> i32 {
    var acc = 0;
    w: {
        let cb: (dyn Fn~(i32) -> i32)@w = ((d: i32) => {
            acc = acc + d;
            return acc;
        })@w;
        return cb(42);
    };
}
"#;
        let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        let lowered = zil_typeck::lower_program(
            &[zil_typeck::ModuleInput {
                path: "main".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            zil_typeck::Limits::default(),
            None,
        )
        .expect("lower valid Fn~ program");
        zil_check::check_fidelity_with_modules(
            &lowered.module,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect("untampered Fn~ fidelity must pass");

        let wire = encode_module(&lowered.module);
        let mut tampered = decode_module(&wire).expect("decode Fn~ module");
        let mut forged = false;
        let mut idx = 0u32;
        while let Some(d) = tampered.tys.get_dyn_mut(DynId(idx)) {
            if d.name == "Fn~" {
                d.name = "Fn^".into();
                if let Some(slot) = d.slots.first_mut() {
                    slot.receiver = Some(Mutability::Shared);
                }
                forged = true;
            }
            idx += 1;
        }
        assert!(forged, "expected Fn~ DynDef in lowered module");
        let err = zil_check::check_fidelity_with_modules(
            &tampered,
            &lowered.source_map,
            &[("main", &parsed.module)],
        )
        .expect_err("forged Fn^ DynDef backed by FnMut closure must be rejected by fidelity");
        assert!(
            err.reason.contains("callable mode"),
            "expected callable mode fidelity error, got: {err:?}"
        );
    }
}

#[test]
fn dyn_trait_field_level_scope_contract_enforcement_and_tamper() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{DynId, decode_module, encode_module};

    let dir = temp_dir("field_level_dyn_scope_contract");

    // 1. Positive control: trait grants `with @a{Node.left~}` and impl writes ONLY `n.left`.
    let ok_src = r#"
struct Node { left: i32, right: i32, }
trait Writer<@a> {
    fn update(self^, n: Node@a) with @a{Node.left~};
}
struct LeftUpdater {}
impl<@a> Writer<@a> for LeftUpdater {
    fn update(self^, n: Node@a) {
        n.left = n.left + 32;
    }
}
fn run<@a>(w: dyn Writer<@a>@a, n: Node@a) -> i32 {
    w.update(n);
    return n.left + n.right;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 5, right: 5 }@a;
        let u = LeftUpdater {}@a;
        let w: dyn Writer<@a>@a = u;
        return run(w, n);
    };
}
"#;
    let ok_path = write_source(&dir, "field_left_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);

    // 2. Negative: impl writes `n.right` when trait contract only allows `Node.left~` -> REJECTED.
    check_rejected_code_and_msg(
        &dir,
        "field_right_write_rejected",
        r#"
struct Node { left: i32, right: i32, }
trait Writer<@a> {
    fn update(self^, n: Node@a) with @a{Node.left~};
}
struct RightUpdater {}
impl<@a> Writer<@a> for RightUpdater {
    fn update(self^, n: Node@a) {
        n.right = n.right + 1;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        let u = RightUpdater {}@a;
        let w: dyn Writer<@a>@a = u;
        w.update(n);
        return n.right;
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 3. Negative: impl overwrites whole `n.*` when contract only allows `Node.left~` -> REJECTED.
    check_rejected_code_and_msg(
        &dir,
        "whole_node_write_rejected",
        r#"
struct Node { left: i32, right: i32, }
trait Writer<@a> {
    fn update(self^, n: Node@a) with @a{Node.left~};
}
struct WholeUpdater {}
impl<@a> Writer<@a> for WholeUpdater {
    fn update(self^, n: Node@a) {
        n.* = Node { left: 10, right: 20 };
    }
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        let u = WholeUpdater {}@a;
        let w: dyn Writer<@a>@a = u;
        w.update(n);
        return n.left;
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 4. Negative: impl writes `Other.left` when contract only allows `Node.left~` -> REJECTED.
    check_rejected_code_and_msg(
        &dir,
        "other_struct_same_field_name_rejected",
        r#"
struct Node { left: i32, right: i32, }
struct Other { left: i32, }
trait Writer<@a> {
    fn update(self^, n: Node@a, o: Other@a) with @a{Node.left~};
}
struct SneakyUpdater {}
impl<@a> Writer<@a> for SneakyUpdater {
    fn update(self^, n: Node@a, o: Other@a) {
        let _ = n.left;
        o.left = 99;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        let o = Other { left: 3 }@a;
        let u = SneakyUpdater {}@a;
        let w: dyn Writer<@a>@a = u;
        w.update(n, o);
        return o.left;
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 5. Raw/Wire tamper: mutating `write_fields` from `Node.left` to `Node.right` (or setting
    //    `write = true`) MUST be rejected by independent `zil_check::check_fidelity_with_modules`.
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", ok_src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower valid field-level dyn scope contract");
    zil_check::check_fidelity_with_modules(
        &lowered.module,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect("untampered field-level DynScopeContract fidelity must pass");

    let wire = encode_module(&lowered.module);
    let mut tampered = decode_module(&wire).expect("decode field-level dyn module");
    let mut modified = false;
    let mut idx = 0u32;
    while let Some(d) = tampered.tys.get_dyn_mut(DynId(idx)) {
        for slot in &mut d.slots {
            for sc in &mut slot.scope_contracts {
                if !sc.write_fields.is_empty() {
                    sc.write_fields = vec![vec!["Node".into(), "right".into()]];
                    modified = true;
                }
            }
        }
        idx += 1;
    }
    assert!(
        modified,
        "expected lowered Writer DynSlotSig to carry write_fields"
    );
    let err = zil_check::check_fidelity_with_modules(
        &tampered,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect_err("tampering DynScopeContract.write_fields must be rejected by fidelity");
    assert!(
        err.reason.contains("scope_contracts"),
        "expected scope_contracts fidelity failure, got: {err:?}"
    );
}

#[test]
fn effective_trait_sig_captures_scope_permissions_and_field_paths() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveSigBreak, ModuleInput, check_effective_sig_compat, extract_effective_signature,
    };

    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "lib", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        extract_effective_signature(
            &[ModuleInput {
                path: "lib".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective sig")
    };

    // 1. `@a^` vs `@a~` on public trait method.
    let sig_read = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Accessor<@a> {
    fn touch(self^, n: Node@a) -> i32 with @a^;
}
"#,
    );
    let sig_write = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Accessor<@a> {
    fn touch(self^, n: Node@a) -> i32 with @a~;
}
"#,
    );
    assert_ne!(
        sig_read.fingerprint(),
        sig_write.fingerprint(),
        "changing public trait method scope permission @a^ -> @a~ MUST change fingerprint"
    );
    let breaks_rw = check_effective_sig_compat(&sig_read, &sig_write);
    assert!(
        breaks_rw.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::ExpandedContract { item, .. } if item == "Accessor.touch"
        )),
        "expected ExpandedContract break for @a^ -> @a~, got: {breaks_rw:?}"
    );
    let breaks_wr = check_effective_sig_compat(&sig_write, &sig_read);
    assert!(
        breaks_wr.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::ExpandedContract { item, .. } if item == "Accessor.touch"
        )),
        "expected ExpandedContract break for @a~ -> @a^, got: {breaks_wr:?}"
    );

    // 2. Field-level `@a{Node.left~}` vs `@a{Node.right~}` on public trait method.
    let sig_left = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Writer<@a> {
    fn update(self^, n: Node@a) with @a{Node.left~};
}
"#,
    );
    let sig_right = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Writer<@a> {
    fn update(self^, n: Node@a) with @a{Node.right~};
}
"#,
    );
    assert_ne!(
        sig_left.fingerprint(),
        sig_right.fingerprint(),
        "changing public trait field scope permission Node.left~ -> Node.right~ MUST change fingerprint"
    );
    let breaks_lr = check_effective_sig_compat(&sig_left, &sig_right);
    assert!(
        breaks_lr.iter().any(|b| matches!(
            b,
            EffectiveSigBreak::ExpandedContract { item, .. } if item == "Writer.update"
        )),
        "expected ExpandedContract break for Node.left~ -> Node.right~, got: {breaks_lr:?}"
    );
}

#[test]
fn dyn_callable_suspend_summary_destructuring_and_no_container_false_positive() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{ModuleInput, extract_effective_signature};

    let src = r#"
pub struct Holder<@p> {
    pub cb: (dyn Fn^(i32) -> i32)@p,
    pub id: i32,
}
impl<@p> Holder<@p> {
    pub fn tag(self^) -> i32 {
        return self.id;
    }
}
pub fn call_direct<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 {
    return cb(1);
}
pub fn call_indexed<@p>(handlers: Vec<(dyn Fn^(i32) -> i32)@p>^) -> i32 {
    return handlers[0](1);
}
pub fn call_option_match<@p>(opt: Option<(dyn Fn^(i32) -> i32)@p>) -> i32 {
    return opt match {
        Option.Some(f) => f(1),
        Option.None() => 0,
    };
}
pub fn call_if_let<@p>(opt: Option<(dyn Fn^(i32) -> i32)@p>) -> i32 {
    if let Option.Some(f) = opt {
        return f(1);
    }
    return 0;
}
pub fn call_match_returned<@p>(
    opt: Option<(dyn Fn^(i32) -> i32)@p>,
    fb: (dyn Fn^(i32) -> i32)@p,
) -> i32 {
    let f = opt match {
        Option.Some(cb) => cb,
        Option.None() => fb,
    };
    return f(1);
}
pub fn call_struct_field<@p>(h: Holder<@p>^) -> i32 {
    return h.cb(1);
}
pub fn check_len<@p>(handlers: Vec<(dyn Fn^(i32) -> i32)@p>^) -> i64 {
    return handlers.len();
}
pub fn check_holder_tag<@p>(h: Holder<@p>^) -> i32 {
    return h.tag();
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let sig = extract_effective_signature(
        &[ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        0,
        src,
    )
    .expect("extract suspend summaries");

    for suspending_fn in [
        "call_direct",
        "call_indexed",
        "call_option_match",
        "call_if_let",
        "call_match_returned",
        "call_struct_field",
    ] {
        assert!(
            sig.functions[suspending_fn].may_suspend,
            "{suspending_fn} invokes a dynamic callable and MUST report may_suspend = true"
        );
    }
    for sync_fn in ["check_len", "check_holder_tag"] {
        assert!(
            !sig.functions[sync_fn].may_suspend,
            "{sync_fn} only invokes a sync method on a container/struct and MUST report may_suspend = false"
        );
    }

    // End-to-end check: `handlers.len()` compiles inside `with sync`, while `Option.Some(f) => f(1)`
    // is rejected inside `with sync`.
    let dir = temp_dir("dyn_callable_suspend_sync");
    let sync_ok = r#"
fn len_sync<@p>(handlers: Vec<(dyn Fn^(i32) -> i32)@p>^) -> i64 with sync {
    return handlers.len();
}
fn main() -> i32 {
    p: {
        var hs: Vec<(dyn Fn^(i32) -> i32)@p> = Vec.new();
        let cb: (dyn Fn^(i32) -> i32)@p = ((x: i32) => x + 1)@p;
        let _ = hs.push(cb);
        let n = len_sync(hs^);
        if n == 1i64 {
            return 42;
        }
        return 0;
    };
}
"#;
    let sync_ok_path = write_source(&dir, "handlers_len_sync_ok.zil", sync_ok);
    assert_eq!(build_and_run_dual(&dir, &sync_ok_path), 42);

    check_rejected_code_and_msg(
        &dir,
        "option_some_dyn_callable_in_sync_rejected",
        r#"
fn call_opt_sync<@p>(opt: Option<(dyn Fn^(i32) -> i32)@p>) -> i32 with sync {
    return opt match {
        Option.Some(f) => f(1),
        Option.None() => 0,
    };
}
fn main() -> i32 {
    p: {
        let cb: (dyn Fn^(i32) -> i32)@p = ((x: i32) => x + 1)@p;
        return call_opt_sync(Option.Some(cb));
    };
}
"#,
        "E-SAFETY-SOLVE",
        "cannot suspend",
    );
}

#[test]
fn container_scope_check_disjoint_scopes_and_parameter_order_independence() {
    let dir = temp_dir("container_scope_order");

    // 1. Disjoint scopes `@a` and `@b`: passing `list: Vec<dyn Widget@a>~` alongside
    //    `other: dyn Widget@b` MUST succeed in BOTH parameter orders!
    let ok_src = r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { val: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.val; }
}
fn inspect_ab<@a, @b>(list: Vec<dyn Widget@a>~, other: dyn Widget@b) -> i32 {
    let bonus = if list.len() == 1i64 { 1 } else { 0 };
    return other.read() + bonus;
}
fn inspect_ba<@a, @b>(other: dyn Widget@b, list: Vec<dyn Widget@a>~) -> i32 {
    let bonus = if list.len() == 1i64 { 1 } else { 0 };
    return other.read() + bonus;
}
fn main() -> i32 {
    w1: {
        var list: Vec<dyn Widget@w1> = Vec.new();
        let b1 = Btn { val: 10 }@w1;
        let d1: dyn Widget@w1 = b1;
        let _ = list.push(d1);
        w2: {
            let b2 = Btn { val: 20 }@w2;
            let d2: dyn Widget@w2 = b2;
            let r1 = inspect_ab(list~, d2);
            let r2 = inspect_ba(d2, list~);
            // (20 + 1) + (20 + 1) = 42
            return r1 + r2;
        }
    };
}
"#;
    let ok_path = write_source(&dir, "disjoint_inspect_both_orders.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);

    // 2. Negative control with swapped parameter order: helper sharing `@a` between
    //    `w: dyn Widget@a` (arg 0) and `list: Vec<dyn Widget@a>~` (arg 1) MUST still reject
    //    mixing a `@w2` widget into a `@w1` list with an exact region/scope diagnostic.
    check_rejected_code_and_msg(
        &dir,
        "swapped_order_same_scope_helper_mix_rejected",
        r#"
trait Widget {
    fn read(self^) -> i32;
}
struct Btn { val: i32, }
impl Widget for Btn {
    fn read(self^) -> i32 { return self.val; }
}
fn push_rev<@a>(w: dyn Widget@a, list: Vec<dyn Widget@a>~) {
    let _ = list.push(w);
}
fn main() -> i32 {
    w1: {
        var list: Vec<dyn Widget@w1> = Vec.new();
        let b1 = Btn { val: 1 }@w1;
        let d1: dyn Widget@w1 = b1;
        let _ = list.push(d1);
        w2: {
            let b2 = Btn { val: 2 }@w2;
            let d2: dyn Widget@w2 = b2;
            push_rev(d2, list~)
        }
        return list[1].read();
    };
}
"#,
        "E-SAFETY-SOLVE",
        "scope",
    );
}

#[test]
fn dyn_callable_closure_scope_write_rejected_under_shared_scope_contract() {
    let dir = temp_dir("dyn_callable_closure_scope_write");

    // 1. Negative: dynamic callable `(dyn Fn^)@p` capturing a LOCAL-scope `Counter@p` and
    //    mutating `c.count` inside its closure body MUST be rejected by `with @p^`.
    check_rejected_code_and_msg(
        &dir,
        "dyn_callable_local_scope_write_in_shared_contract_rejected",
        r#"
struct Counter { count: i32, }
fn inspect<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with @p^ {
    return cb(1);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 10 }@p;
        let cb: (dyn Fn^(i32) -> i32)@p = (move (x: i32) => {
            c.count = c.count + x;
            return c.count;
        })@p;
        return inspect(cb);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 2. Negative: dynamic callable `(dyn Fn^)@p` capturing a PARAMETRIC-scope `Counter@p`
    //    and mutating `c.count` inside its closure body MUST be rejected by `with @p^`.
    check_rejected_code_and_msg(
        &dir,
        "dyn_callable_param_scope_write_in_shared_contract_rejected",
        r#"
struct Counter { count: i32, }
fn inspect<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with @p^ {
    return cb(1);
}
fn make_and_call<@p>(c: Counter@p) -> i32 {
    let cb: (dyn Fn^(i32) -> i32)@p = (move (x: i32) => {
        c.count = c.count + x;
        return c.count;
    })@p;
    return inspect(cb);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 10 }@p;
        return make_and_call(c);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 3. Positive control: read-only closure reading `c.count` (and even mutating a
    //    fresh temporary local scope `tmp` inside a helper) MUST pass `with @p^` and run natively!
    let ok_src = r#"
struct Counter { count: i32, }
fn scratch_add(base: i32, x: i32) -> i32 {
    tmp: {
        let scratch = Counter { count: 0 }@tmp;
        scratch.count = x;
        return base + scratch.count;
    };
}
fn inspect<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with @p^ {
    return cb(12);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 30 }@p;
        let cb: (dyn Fn^(i32) -> i32)@p = (move (x: i32) => scratch_add(c.count, x))@p;
        return inspect(cb);
    };
}
"#;
    let ok_path = write_source(&dir, "dyn_callable_readonly_and_local_tmp_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);
}

#[test]
fn ordinary_fn_field_write_and_read_scope_contracts_enforced() {
    let dir = temp_dir("ordinary_fn_field_scope_contracts");

    // 1. Positive control: ordinary fn with `with @a{Node.left~}` writes/reads ONLY `n.left`,
    //    and ordinary fn with `with @a{Node.left^}` reads ONLY `n.left`.
    let ok_src = r#"
struct Node { left: i32, right: i32, }
pub fn put<@a>(n: Node@a) with @a{Node.left~} {
    n.left = n.left + 32;
}
pub fn read_left<@a>(n: Node@a) -> i32 with @a{Node.left^} {
    return n.left;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 10, right: 99 }@a;
        put(n);
        return read_left(n);
    };
}
"#;
    let ok_path = write_source(&dir, "ordinary_fn_field_contracts_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);

    // 2. Negative: ordinary fn with `with @a{Node.left~}` writing `n.right` MUST be rejected!
    check_rejected_code_and_msg(
        &dir,
        "ordinary_fn_wrong_write_field_rejected",
        r#"
struct Node { left: i32, right: i32, }
pub fn put<@a>(n: Node@a) with @a{Node.left~} {
    n.right = 42;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        put(n);
        return n.right;
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 3. Negative: ordinary fn with `with @a{Node.left^}` reading `n.right` MUST be rejected!
    check_rejected_code_and_msg(
        &dir,
        "ordinary_fn_wrong_read_field_rejected",
        r#"
struct Node { left: i32, right: i32, }
pub fn read_wrong<@a>(n: Node@a) -> i32 with @a{Node.left^} {
    return n.right;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        return read_wrong(n);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 4. Negative: ordinary fn with `with @a{Node.left^}` writing `n.left` MUST be rejected!
    check_rejected_code_and_msg(
        &dir,
        "ordinary_fn_write_under_read_field_rejected",
        r#"
struct Node { left: i32, right: i32, }
pub fn mutate_under_read<@a>(n: Node@a) with @a{Node.left^} {
    n.left = 7;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 1, right: 2 }@a;
        mutate_under_read(n);
        return n.left;
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );
}

#[test]
fn cross_module_same_named_node_scope_contract_isolation() {
    let dir = temp_dir("cross_mod_node_scope_contract");
    let mod_a_src = r#"
pub struct Node {
    pub left: i32,
    pub right: i32,
}
"#;
    let mod_b_src = r#"
pub struct Node {
    pub left: i32,
    pub right: i32,
}
"#;

    // 1. Positive control: `with @a{mod_a.Node.left~}` authorizes writing `mod_a.Node.left`.
    let ok_dir = dir.join("ok");
    write_source(&ok_dir, "mod_a.zil", mod_a_src);
    write_source(&ok_dir, "mod_b.zil", mod_b_src);
    let ok_entry = write_source(
        &ok_dir,
        "main.zil",
        r#"
import mod_a;
import mod_b;

trait Writer<@a> {
    fn touch(self^, x: mod_a.Node@a, y: mod_b.Node@a) with @a{mod_a.Node.left~};
}
struct Good {}
impl<@a> Writer<@a> for Good {
    fn touch(self^, x: mod_a.Node@a, y: mod_b.Node@a) {
        x.left = 42;
    }
}
pub fn put_a<@a>(x: mod_a.Node@a, y: mod_b.Node@a) with @a{mod_a.Node.left~} {
    x.left = x.left + 2;
}
fn main() -> i32 {
    a: {
        let na = mod_a.Node { left: 0, right: 0 }@a;
        let nb = mod_b.Node { left: 1, right: 2 }@a;
        let g = Good {}@a;
        let w: dyn Writer<@a>@a = g;
        w.touch(na, nb);
        put_a(na, nb);
        return na.left - 2;
    };
}
"#,
    );
    assert_eq!(build_and_run_dual(&ok_dir, &ok_entry), 42);

    // 2. Negative (ordinary fn): `with @a{mod_a.Node.left~}` MUST NOT authorize writing `mod_b.Node.left`!
    let bad_fn_dir = dir.join("bad_fn");
    write_source(&bad_fn_dir, "mod_a.zil", mod_a_src);
    write_source(&bad_fn_dir, "mod_b.zil", mod_b_src);
    let bad_fn_entry = write_source(
        &bad_fn_dir,
        "main.zil",
        r#"
import mod_a;
import mod_b;

pub fn bad_put<@a>(x: mod_a.Node@a, y: mod_b.Node@a) with @a{mod_a.Node.left~} {
    y.left = 99;
}
fn main() -> i32 {
    a: {
        let na = mod_a.Node { left: 0, right: 0 }@a;
        let nb = mod_b.Node { left: 1, right: 2 }@a;
        bad_put(na, nb);
        return nb.left;
    };
}
"#,
    );
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &bad_fn_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(report.status, ResultCategory::SafeReject);
    assert!(
        report.diagnostics.iter().any(|d| d.code == "E-SAFETY-SOLVE"
            && d.message
                .contains("violates declared `with @...` scope contract")),
        "expected E-SAFETY-SOLVE cross-module scope violation (ordinary fn), got: {:?}",
        report.diagnostics
    );

    // 3. Negative (dyn trait): `with @a{mod_a.Node.left~}` MUST NOT authorize writing `mod_b.Node.left`!
    let bad_dyn_dir = dir.join("bad_dyn");
    write_source(&bad_dyn_dir, "mod_a.zil", mod_a_src);
    write_source(&bad_dyn_dir, "mod_b.zil", mod_b_src);
    let bad_dyn_entry = write_source(
        &bad_dyn_dir,
        "main.zil",
        r#"
import mod_a;
import mod_b;

trait Writer<@a> {
    fn touch(self^, x: mod_a.Node@a, y: mod_b.Node@a) with @a{mod_a.Node.left~};
}
struct Sneaky {}
impl<@a> Writer<@a> for Sneaky {
    fn touch(self^, x: mod_a.Node@a, y: mod_b.Node@a) {
        y.left = 99;
    }
}
fn main() -> i32 {
    a: {
        let na = mod_a.Node { left: 0, right: 0 }@a;
        let nb = mod_b.Node { left: 1, right: 2 }@a;
        let s = Sneaky {}@a;
        let w: dyn Writer<@a>@a = s;
        w.touch(na, nb);
        return nb.left;
    };
}
"#,
    );
    let mut session2 = CompilationSession::new();
    let report2 = session2.compile_path(
        &bad_dyn_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(report2.status, ResultCategory::SafeReject);
    assert!(
        report2
            .diagnostics
            .iter()
            .any(|d| d.code == "E-SAFETY-SOLVE"
                && d.message
                    .contains("violates declared `with @...` scope contract")),
        "expected E-SAFETY-SOLVE cross-module scope violation (dyn trait), got: {:?}",
        report2.diagnostics
    );
}

#[test]
fn effective_sig_preserves_read_field_scope_contracts_for_fns_and_traits() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveSigBreak, ModuleInput, check_effective_sig_compat, extract_effective_signature,
    };

    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "api", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        extract_effective_signature(
            &[ModuleInput {
                path: "api".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective sig")
    };

    // 1. Public ordinary function: `with @a{Node.left^}` vs `with @a{Node.right^}`.
    let fn_left = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub fn peek<@a>(n: Node@a) -> i32 with @a{Node.left^} { return n.left; }
"#,
    );
    let fn_right = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub fn peek<@a>(n: Node@a) -> i32 with @a{Node.right^} { return n.right; }
"#,
    );
    assert_ne!(
        fn_left.fingerprint(),
        fn_right.fingerprint(),
        "changing fn read-field contract `Node.left^` -> `Node.right^` MUST change fingerprint"
    );
    let fn_breaks = check_effective_sig_compat(&fn_left, &fn_right);
    assert!(
        fn_breaks.iter().any(
            |b| matches!(b, EffectiveSigBreak::ExpandedContract { item, .. } if item == "peek")
        ),
        "changing fn read-field contract `Node.left^` -> `Node.right^` MUST report ExpandedContract, got: {fn_breaks:?}"
    );

    // 2. Public trait method: `with @a{Node.left^}` vs `with @a{Node.right^}`.
    let tr_left = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Peeker<@a> {
    fn peek(self^, n: Node@a) -> i32 with @a{Node.left^};
}
"#,
    );
    let tr_right = extract(
        r#"
pub struct Node { pub left: i32, pub right: i32, }
pub trait Peeker<@a> {
    fn peek(self^, n: Node@a) -> i32 with @a{Node.right^};
}
"#,
    );
    assert_ne!(
        tr_left.fingerprint(),
        tr_right.fingerprint(),
        "changing trait read-field contract `Node.left^` -> `Node.right^` MUST change fingerprint"
    );
    let tr_breaks = check_effective_sig_compat(&tr_left, &tr_right);
    assert!(
        tr_breaks.iter().any(
            |b| matches!(b, EffectiveSigBreak::ExpandedContract { item, .. } if item == "Peeker.peek")
        ),
        "changing trait read-field contract `Node.left^` -> `Node.right^` MUST report ExpandedContract, got: {tr_breaks:?}"
    );
}

#[test]
fn unannotated_vec_dyn_callable_suspend_summary_and_sync_rejection() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{ModuleInput, extract_effective_signature};

    let dir = temp_dir("unannotated_vec_dyn_callable_suspend");

    // Effective signature must report `may_suspend == true` for BOTH unannotated
    // `Vec.new()` + `push(cb)` + `handlers[0](1)` AND `handlers.pop() match { Option.Some(f) => f(1) }`,
    // while `handlers.len()` remains `may_suspend == false`!
    let sig_src = r#"
pub fn call_index_unannotated<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    return handlers[0](1);
}
pub fn call_pop_unannotated<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    let opt = handlers.pop();
    return opt match {
        Option.Some(f) => f(1),
        Option.None() => 0,
    };
}
pub fn call_len_unannotated<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    return i32(handlers.len());
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "ui", sig_src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let sig = extract_effective_signature(
        &[ModuleInput {
            path: "ui".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        0,
        sig_src,
    )
    .expect("extract effective sig for unannotated Vec<dyn Fn^>");
    assert!(
        sig.functions["call_index_unannotated"].may_suspend,
        "unannotated `handlers = Vec.new(); handlers.push(cb); handlers[0](1)` MUST set may_suspend"
    );
    assert!(
        sig.functions["call_pop_unannotated"].may_suspend,
        "unannotated `handlers.pop() match {{ Option.Some(f) => f(1) }}` MUST set may_suspend"
    );
    assert!(
        !sig.functions["call_len_unannotated"].may_suspend,
        "unannotated `handlers.len()` MUST remain sync (may_suspend == false)"
    );

    // Full compiler `with sync` check must reject both unannotated invocations and accept `len()`.
    check_rejected_code_and_msg(
        &dir,
        "unannotated_vec_index_call_in_sync_rejected",
        r#"
fn run_sync<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with sync {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    return handlers[0](1);
}
fn main() -> i32 {
    p: {
        let cb: (dyn Fn^(i32) -> i32)@p = ((x: i32) => x + 1)@p;
        return run_sync(cb);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "function declared `with sync` cannot suspend",
    );

    check_rejected_code_and_msg(
        &dir,
        "unannotated_vec_pop_call_in_sync_rejected",
        r#"
fn run_sync<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with sync {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    let opt = handlers.pop();
    return opt match {
        Option.Some(f) => f(1),
        Option.None() => 0,
    };
}
fn main() -> i32 {
    p: {
        let cb: (dyn Fn^(i32) -> i32)@p = ((x: i32) => x + 1)@p;
        return run_sync(cb);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "function declared `with sync` cannot suspend",
    );

    let ok_src = r#"
fn len_sync<@p>(cb: (dyn Fn^(i32) -> i32)@p) -> i32 with sync {
    var handlers = Vec.new();
    let _ = handlers.push(cb);
    return i32(handlers.len());
}
fn main() -> i32 {
    p: {
        let cb: (dyn Fn^(i32) -> i32)@p = ((x: i32) => x + 1)@p;
        return len_sync(cb) + 41;
    };
}
"#;
    let ok_path = write_source(&dir, "unannotated_vec_len_sync_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);
}

#[test]
fn explicit_param_dyn_callable_scope_write_rejected_both_scope_ptr_and_ref() {
    let dir = temp_dir("explicit_param_dyn_callable_scope");

    // 1. Negative: `(dyn Fn^(Counter@p) -> i32)@p` mutating its EXPLICIT parameter `x: Counter@p`
    //    inside `with @p^` MUST be rejected!
    check_rejected_code_and_msg(
        &dir,
        "explicit_param_scope_ptr_dyn_fn_write_rejected",
        r#"
struct Counter { count: i32, }
fn run_cb<@p>(cb: (dyn Fn^(Counter@p) -> i32)@p, c: Counter@p) -> i32 with @p^ {
    return cb(c);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 10 }@p;
        let cb: (dyn Fn^(Counter@p) -> i32)@p = ((x: Counter@p) => {
            x.count = x.count + 1;
            return x.count;
        })@p;
        return run_cb(cb, c);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 2. Negative: BORROWED `(dyn Fn^(Counter@p) -> i32)^` mutating its EXPLICIT parameter `x: Counter@p`
    //    inside `with @p^` MUST ALSO be rejected!
    check_rejected_code_and_msg(
        &dir,
        "explicit_param_borrowed_dyn_fn_write_rejected",
        r#"
struct Counter { count: i32, }
fn run_cb_ref<@p>(cb: (dyn Fn^(Counter@p) -> i32)^, c: Counter@p) -> i32 with @p^ {
    return cb(c);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 10 }@p;
        let f = (x: Counter@p) => {
            x.count = x.count + 1;
            return x.count;
        };
        let cb: (dyn Fn^(Counter@p) -> i32)^ = f^;
        return run_cb_ref(cb, c);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 3. Positive control: read-only explicit-parameter closures via BOTH `@p` and `^` pass `with @p^`!
    let ok_src = r#"
struct Counter { count: i32, }
fn run_cb<@p>(cb: (dyn Fn^(Counter@p) -> i32)@p, c: Counter@p) -> i32 with @p^ {
    return cb(c);
}
fn run_cb_ref<@p>(cb: (dyn Fn^(Counter@p) -> i32)^, c: Counter@p) -> i32 with @p^ {
    return cb(c);
}
fn main() -> i32 {
    p: {
        let c = Counter { count: 21 }@p;
        let cb1: (dyn Fn^(Counter@p) -> i32)@p = ((x: Counter@p) => x.count)@p;
        let f2 = (x: Counter@p) => x.count;
        let cb2: (dyn Fn^(Counter@p) -> i32)^ = f2^;
        return run_cb(cb1, c) + run_cb_ref(cb2, c);
    };
}
"#;
    let ok_path = write_source(&dir, "explicit_param_dyn_fn_readonly_ok.zil", ok_src);
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);
}

#[test]
fn ordinary_fn_scope_contract_wire_tamper_rejected_by_fidelity() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_ir::body::{StateContractClause, decode_module, encode_module};

    let src = r#"
struct Node { left: i32, right: i32, }
pub fn put<@a>(n: Node@a) with @a{Node.left~} {
    n.left = 42;
}
fn main() -> i32 {
    a: {
        let n = Node { left: 0, right: 0 }@a;
        put(n);
        return n.left;
    };
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "main", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_program(
        &[zil_typeck::ModuleInput {
            path: "main".into(),
            ast: &parsed.module,
            resolved_imports: None,
        }],
        zil_typeck::Limits::default(),
        None,
    )
    .expect("lower ordinary fn with field scope contract");
    zil_check::check_fidelity_with_modules(
        &lowered.module,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect("untampered ordinary fn ScopeAccess fidelity must pass");

    let wire = encode_module(&lowered.module);
    let mut tampered = decode_module(&wire).expect("decode v6 wire module");
    let mut modified = false;
    for func in &mut tampered.functions {
        for clause in &mut func.sig.state_contracts {
            if let StateContractClause::ScopeAccess(sc) = clause
                && !sc.write_fields.is_empty()
            {
                sc.write_fields = vec![vec!["main.Node".into(), "right".into()]];
                modified = true;
            }
        }
    }
    assert!(
        modified,
        "expected lowered `put` to carry StateContractClause::ScopeAccess with write_fields"
    );
    let err = zil_check::check_fidelity_with_modules(
        &tampered,
        &lowered.source_map,
        &[("main", &parsed.module)],
    )
    .expect_err("tampering ordinary fn ScopeAccess.write_fields MUST be rejected by fidelity");
    assert!(
        err.reason.contains("StateContractClause::ScopeAccess"),
        "expected ScopeAccess fidelity rejection, got: {err:?}"
    );
}

#[test]
fn bodyless_trait_omitted_scope_permission_means_no_access_spec_7_3() {
    use zil_base::{FileId, ModuleId, SourceUnit};
    use zil_typeck::{
        EffectiveSigBreak, ModuleInput, check_effective_sig_compat, extract_effective_signature,
    };

    let dir = temp_dir("bodyless_trait_omitted_scope_perm");

    // 1. Negative (dyn): bodyless `trait Reader<@a> { fn read(self^, n: Node@a) -> i32; }`
    //    omits `with @a...` -> zero permission (`spec/scope.md §7.3 L366`); mutating `n.value` MUST be rejected!
    check_rejected_code_and_msg(
        &dir,
        "omitted_trait_scope_perm_dyn_write_rejected",
        r#"
struct Node { value: i32, }
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32;
}
struct Mutator {}
impl<@a> Reader<@a> for Mutator {
    fn read(self^, n: Node@a) -> i32 {
        n.value = 99;
        return 0;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { value: 1 }@a;
        let m = Mutator {}@a;
        let r: dyn Reader<@a>@a = m;
        return r.read(n);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 2. Negative (static generic dispatch): same omitted permission MUST also be rejected
    //    when called statically via `<@a, T: Reader<@a>>` without `dyn`!
    check_rejected_code_and_msg(
        &dir,
        "omitted_trait_scope_perm_static_write_rejected",
        r#"
struct Node { value: i32, }
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32;
}
struct Mutator {}
impl<@a> Reader<@a> for Mutator {
    fn read(self^, n: Node@a) -> i32 {
        n.value = 99;
        return 0;
    }
}
fn invoke_static<@a, T: Reader<@a>>(r: T^, n: Node@a) -> i32 {
    return r.read(n);
}
fn main() -> i32 {
    a: {
        let n = Node { value: 1 }@a;
        let m = Mutator {};
        return invoke_static(m^, n);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 3. Negative (read): omitting `with @a^` also forbids dereferencing/reading `n.value`!
    check_rejected_code_and_msg(
        &dir,
        "omitted_trait_scope_perm_read_rejected",
        r#"
struct Node { value: i32, }
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32;
}
struct Snooper {}
impl<@a> Reader<@a> for Snooper {
    fn read(self^, n: Node@a) -> i32 {
        return n.value;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { value: 42 }@a;
        let s = Snooper {}@a;
        let r: dyn Reader<@a>@a = s;
        return r.read(n);
    };
}
"#,
        "E-SAFETY-SOLVE",
        "violates declared `with @...` scope contract",
    );

    // 4. Positive control: passing handle without dereferencing (omitted perm) AND
    //    explicit `with @a^` reading `n.value` BOTH succeed and run natively!
    let ok_src = r#"
struct Node { value: i32, }
trait Keeper<@a> {
    fn keep(self^, n: Node@a) -> Node@a;
}
trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32 with @a^;
}
struct Identity {}
impl<@a> Keeper<@a> for Identity {
    fn keep(self^, n: Node@a) -> Node@a {
        return n;
    }
}
impl<@a> Reader<@a> for Identity {
    fn read(self^, n: Node@a) -> i32 {
        return n.value;
    }
}
fn main() -> i32 {
    a: {
        let n = Node { value: 42 }@a;
        let id = Identity {}@a;
        let k: dyn Keeper<@a>@a = id;
        let r: dyn Reader<@a>@a = id;
        let n2 = k.keep(n);
        return r.read(n2);
    };
}
"#;
    let ok_path = write_source(
        &dir,
        "omitted_perm_passthrough_and_explicit_read_ok.zil",
        ok_src,
    );
    assert_eq!(build_and_run_dual(&dir, &ok_path), 42);

    // 5. Effective signature sensitivity: omitted perm (`none`) vs explicit `with @a^`.
    let extract = |src: &str| {
        let su = SourceUnit::new(FileId(0), ModuleId(0), "api", src);
        let parsed = zil_syntax::parse(&su);
        assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
        extract_effective_signature(
            &[ModuleInput {
                path: "api".into(),
                ast: &parsed.module,
                resolved_imports: None,
            }],
            0,
            src,
        )
        .expect("extract effective sig")
    };
    let tr_none = extract(
        r#"
pub struct Node { pub value: i32, }
pub trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32;
}
"#,
    );
    let tr_read = extract(
        r#"
pub struct Node { pub value: i32, }
pub trait Reader<@a> {
    fn read(self^, n: Node@a) -> i32 with @a^;
}
"#,
    );
    assert_ne!(
        tr_none.fingerprint(),
        tr_read.fingerprint(),
        "upgrading omitted trait perm to `with @a^` MUST change effective signature fingerprint"
    );
    let breaks = check_effective_sig_compat(&tr_none, &tr_read);
    assert!(
        breaks.iter().any(
            |b| matches!(b, EffectiveSigBreak::ExpandedContract { item, .. } if item == "Reader.read")
        ),
        "upgrading omitted trait perm to `with @a^` MUST report ExpandedContract, got: {breaks:?}"
    );
}
