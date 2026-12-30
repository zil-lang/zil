//! End-to-end native and frontend regression tests for the 13 historical
//! conformance cases fixed in the 0.10.x conformance & semantics sweep:
//! `CL04`, `CL10`, `CL12`, `RX15`, `RX16`, `RX17`, `RX18`, `RX19`, `RX21`,
//! `RX28`, `RC05`, `PP07`, `SC04`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-conf010-{name}-{}", std::process::id()));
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

fn expect_safe_reject(dir: &Path, label: &str, src: &str, diag_substr: &str) {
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
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let joined: String = report
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains(diag_substr),
        "expected diagnostic containing {diag_substr:?} for {label}, got:\n{joined}"
    );
}

#[test]
fn cl04_cl10_cl12_closure_capture_modes_dual_native() {
    let dir = temp_dir("closures");

    // CL04: non-Copy mutable descriptor (`i64~`) captured by a single-use closure.
    let cl04 = r#"
fn add_to(slot: i64~, delta: i64) -> i64 {
    var f = () => {
        slot.* = slot.* + delta;
        return slot.*;
    };
    return f();
}

pub fn main() -> i32 {
    var total: i64 = 30;
    let out = add_to(total~, 1);
    if out != 31 || total != 31 {
        return 1;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "cl04", cl04, 0);

    // CL10: two closures capturing disjoint fields (`left` vs `right`) of the same record.
    let cl10 = r#"
struct Pair {
    left: i64,
    right: i64,
}

pub fn main() -> i32 {
    var pair = Pair { left: 10, right: 20 };
    var bump_left = () => { pair.left = pair.left + 3; };
    var bump_right = () => { pair.right = pair.right + 5; };
    bump_left();
    bump_right();
    if pair.left != 13 || pair.right != 25 {
        return 1;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "cl10", cl10, 0);

    // CL12: reusable `Fn^` closure writing through a scope pointer (`Node@p` with `@p~`).
    let cl12 = r#"
struct Node {
    count: i64,
}

fn twice<@p, F: Fn^() -> ()>(f: F^) with @p~ {
    f();
    f();
}

pub fn main() -> i32 {
    scope: {
        let n = Node { count: 10 }@scope;
        let bump = () => { n.count = n.count + 7; };
        twice(bump^);
        if n.count != 24 {
            return 1;
        }
    }
    return 0;
}
"#;
    run_dual_native(&dir, "cl12", cl12, 0);
}

#[test]
fn rx15_rx16_rx17_rx18_rx19_rx21_rx28_receiver_semantics_dual_native() {
    let dir = temp_dir("receiver");

    // RX15, RX16, RX17, RX28: `.field` inside closures captures outer `self` and stays distinct
    // from plain local variables with the same name (`x`).
    let rx_capture = r#"
struct Boxed {
    x: i64,
    y: i64,
}

impl Boxed {
    fn sum_with_local_shadow(self^, x: i64) -> i64 {
        let read_self = () => .x + x;
        let nested = () => {
            let inner = () => .x * 10 + .y;
            return inner();
        };
        return read_self() + nested();
    }

    fn mutate_via_closure(self~) -> i64 {
        var bump = () => {
            .x = .x + 4;
            .y = .y + 6;
        };
        bump();
        return .x + .y;
    }
}

pub fn main() -> i32 {
    var b = Boxed { x: 3, y: 7 };
    // read_self(): 3 + 100 = 103; nested(): 3*10 + 7 = 37 => 140
    if b.sum_with_local_shadow(100) != 140 {
        return 1;
    }
    // mutate_via_closure(): (3+4) + (7+6) = 20
    if b.mutate_via_closure() != 20 || b.x != 7 || b.y != 13 {
        return 2;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "rx_closures", rx_capture, 0);

    // RX21: unbound inherent method value (`Point.norm`) called as a first-class function value.
    let rx21 = r#"
struct Point {
    x: i64,
    y: i64,
}

impl Point {
    fn norm(self^) -> i64 {
        return .x * .x + .y * .y;
    }
}

fn apply_point(f: fn(Point^) -> i64, p: Point^) -> i64 {
    return f(p);
}

pub fn main() -> i32 {
    let p = Point { x: 3, y: 4 };
    let f = Point.norm;
    if f(p^) != 25 || apply_point(Point.norm, p^) != 25 {
        return 1;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "rx21", rx21, 0);

    // RX18: free function parameter named `self` is rejected.
    expect_safe_reject(
        &dir,
        "rx18",
        "fn bad(self: i32) -> i32 { return self; }\npub fn main() -> i32 { return 0; }\n",
        "E-RECEIVER-RESERVED-NAME",
    );

    // RX19: local binding named `self` is rejected.
    expect_safe_reject(
        &dir,
        "rx19",
        "pub fn main() -> i32 { let self = 1; return self; }\n",
        "E-RECEIVER-RESERVED-NAME",
    );
}

#[test]
fn rc05_record_spread_ownership_and_pp07_single_eval_and_sc04_entry() {
    let dir = temp_dir("rc05_pp07_sc04");

    // RC05: record spread on Drop type rejected with E-RECORD-SPREAD-CARRIER.
    let rc05_drop = r#"
struct Owner {
    a: i32,
    b: i32,
}

impl Drop for Owner {
    fn drop(self~) {}
}

pub fn main() -> i32 {
    let x = Owner { a: 1, b: 2 };
    let y = Owner { ...x, a: 3 };
    return y.a - 3;
}
"#;
    expect_safe_reject(&dir, "rc05_drop", rc05_drop, "E-RECORD-SPREAD-CARRIER");

    // RC05: record spread on Linear type rejected with E-RECORD-SPREAD-CARRIER.
    let rc05_linear = r#"
struct Ticket {
    id: i32,
    tag: i32,
}

impl Linear for Ticket {
    fn abandon(self) {}
}

pub fn main() -> i32 {
    let t = Ticket { id: 1, tag: 2 };
    let u = Ticket { ...t, id: 3 };
    let Ticket { id, tag } = u;
    return id + tag;
}
"#;
    expect_safe_reject(&dir, "rc05_linear", rc05_linear, "E-RECORD-SPREAD-CARRIER");

    // RC05 boundary: plain struct (not itself Drop/Linear/Scope) containing a Drop field
    // is still allowed to spread-move remaining fields.
    let rc05_plain_with_drop_field = r#"
struct Handle {
    v: i32,
}

impl Drop for Handle {
    fn drop(self~) {}
}

struct Wrapper {
    h: Handle,
    n: i32,
}

pub fn main() -> i32 {
    let w1 = Wrapper { h: Handle { v: 10 }, n: 1 };
    let w2 = Wrapper { ...w1, n: 2 };
    if w2.h.v != 10 || w2.n != 2 {
        return 1;
    }
    return 0;
}
"#;
    run_dual_native(
        &dir,
        "rc05_plain_with_drop_field",
        rc05_plain_with_drop_field,
        0,
    );

    // PP07: spread argument `...expr` evaluates the tuple producer expression exactly once.
    let pp07 = r#"
fn add3(a: i64, b: i64, c: i64) -> i64 {
    return a + b + c;
}

fn make_pair(counter: i64~) -> (i64, i64) {
    counter.* = counter.* + 1;
    return (2, 3);
}

pub fn main() -> i32 {
    var calls: i64 = 0;
    let total = add3(10, ...make_pair(calls~));
    if calls != 1 || total != 15 {
        return 1;
    }
    return 0;
}
"#;
    run_dual_native(&dir, "pp07_single_eval", pp07, 0);

    // SC04: zero-arg `fn main()` returning non-unit/non-i32/non-i64 (`bool`) rejected.
    expect_safe_reject(
        &dir,
        "sc04_bool_main",
        "pub fn main() -> bool { return true; }\n",
        "E-ENTRY-SIGNATURE",
    );
}
