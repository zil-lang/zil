//! End-to-end dual-backend native execution, independent Verify (`zil-check`),
//! and SafeReject regression tests for contextual type propagation:
//! - Propagate known element type `E` into array literal elements when
//!   inferring const-generic `[E; N]`
//! - Propagate expected `Fn*` parameter/return types into closures inside
//!   generic config record literals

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
    let dir =
        std::env::temp_dir().join(format!("zil-ctx-infer-{name}-{}-{seq}", std::process::id()));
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

fn build_and_run_dual(dir: &Path, label: &str, src: &str, expected_exit: i32) {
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
        assert_eq!(
            report.verification_runs, 1,
            "expected independent Verify run for {label} ({cfg_label})"
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr for {label} ({cfg_label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn check_rejected(dir: &Path, label: &str, src: &str, expected_code: &str) {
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
    assert!(
        report.diagnostics.iter().any(|d| d.code == expected_code),
        "expected diagnostic `{expected_code}` for {label}, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn const_generic_array_contextual_propagation_native_and_negatives() {
    let dir = temp_dir("const-generic-array");

    // Contextual records, unions, nested `[Option<A>; N]`, `[[A; M]; N]`, `[Boxed<A>; N]`,
    // struct-field `[A; N]`, borrowed `[A; N]^`, element reborrow `[A^; N]`, and empty `[]`.
    build_and_run_dual(
        &dir,
        "pos_array_records_unions_nested",
        r#"
struct A { n: i32, v: i32 = 10 }
struct B { n: i32 }
struct Boxed<T> { val: T }
struct Holder<T> { items: T }
struct FixedBuf<#N: usize> { items: [A; N] }

fn sum_a<#N: usize>(xs: [A; N]) -> i32 {
    var total: i32 = i32(N) * 100;
    var i: usize = 0usize;
    while i < N {
        total = total + xs[i].n + xs[i].v;
        i = i + 1usize;
    }
    total
}

fn sum_ab<#N: usize>(xs: [A | B; N]) -> i32 {
    var total: i32 = i32(N) * 10;
    var i: usize = 0usize;
    while i < N {
        let v = xs[i] match {
            A(a) => a.n + a.v,
            B(b) => b.n,
        };
        total = total + v;
        i = i + 1usize;
    }
    total
}

fn sum_opt<#N: usize>(xs: [Option<A>; N]) -> i32 {
    var total: i32 = 0;
    var i: usize = 0usize;
    while i < N {
        let v = xs[i] match {
            Some(a) => a.n + a.v,
            None => 1,
        };
        total = total + v;
        i = i + 1usize;
    }
    total
}

fn sum_mat<#M: usize, #N: usize>(xs: [[A; M]; N]) -> i32 {
    var total: i32 = i32(M) * 10 + i32(N);
    var r: usize = 0usize;
    while r < N {
        var c: usize = 0usize;
        while c < M {
            total = total + xs[r][c].n;
            c = c + 1usize;
        }
        r = r + 1usize;
    }
    total
}

fn sum_boxed<#N: usize>(xs: [Boxed<A>; N]) -> i32 {
    var total: i32 = 0;
    var i: usize = 0usize;
    while i < N {
        total = total + xs[i].val.n + xs[i].val.v;
        i = i + 1usize;
    }
    total
}

fn sum_holder<#N: usize>(h: Holder<[A; N]>) -> i32 {
    sum_a(h.items)
}

fn sum_buf<#N: usize>(b: FixedBuf<N>) -> i32 {
    sum_a(b.items)
}

fn count_ref<#N: usize>(xs: [A; N]^) -> i32 {
    i32(N) + xs[0usize].n + xs[1usize].v
}

fn sum_elem_ref<#N: usize>(xs: [A^; N]) -> i32 {
    var total: i32 = 0;
    var i: usize = 0usize;
    while i < N {
        total = total + xs[i].n;
        i = i + 1usize;
    }
    total
}

fn main() -> i32 {
    // Repro 1: 2*100 + (1+10) + (2+10) = 223.
    let r1 = sum_a([.{ n: 1 }, .{ n: 2 }]);
    // Empty `[]` with concrete element `A`: N = 0 -> 0.
    let r_empty = sum_a([]);
    // Repro 2: 2*10 + (1+10) + 2 = 33.
    let a = A { n: 1 };
    let b = B { n: 2 };
    let r2 = sum_ab([a, b]);
    // [Option<A>; 2]: (3+10) + 1 = 14.
    let r3 = sum_opt([Some(.{ n: 3 }), None()]);
    // [[A; 2]; 2]: 2*10 + 2 + (1+2+3+4) = 32.
    let r4 = sum_mat([[.{ n: 1 }, .{ n: 2 }], [.{ n: 3 }, .{ n: 4 }]]);
    // [Boxed<A>; 2]: (4+10) + (5+10) = 29.
    let r5 = sum_boxed([.{ val: .{ n: 4 } }, .{ val: .{ n: 5 } }]);
    // [A; 2]^: 2 + 7 + 10 = 19.
    let r6 = count_ref([.{ n: 7 }, .{ n: 8 }]^);
    // [A^; 2] with exclusive -> shared element reborrow: 6 + 9 = 15.
    var x1 = A { n: 6 };
    var x2 = A { n: 9 };
    let r7 = sum_elem_ref([x1~, x2~]);
    // Struct-field `[A; N]` via generic `Holder<[A; N]>` and const-generic `FixedBuf<N>`:
    let r8 = sum_holder(.{ items: [.{ n: 1 }, .{ n: 2 }] });
    let r9 = sum_holder(Holder { items: [.{ n: 1 }, .{ n: 2 }] });
    let r10 = sum_buf(.{ items: [.{ n: 1 }, .{ n: 2 }] });
    let r11 = sum_buf(FixedBuf { items: [.{ n: 1 }, .{ n: 2 }] });

    if r1 == 223
        && r_empty == 0
        && r2 == 33
        && r3 == 14
        && r4 == 32
        && r5 == 29
        && r6 == 19
        && r7 == 15
        && r8 == 223
        && r9 == 223
        && r10 == 223
        && r11 == 223
    {
        0
    } else {
        1
    }
}
"#,
        0,
    );

    // Left-to-right single evaluation, normal Drop cleanup, and partial-initialization
    // cleanup when an element fails via `!` inside const-generic `[Guard; N]`.
    build_and_run_dual(
        &dir,
        "pos_array_eval_order_and_partial_init_drop_cleanup",
        r#"
struct Guard {
    log: Cell<i32>^,
    id: i32,
}

impl Drop for Guard {
    fn drop(self~) {
        self.log.set(self.log.get() * 10 + self.id);
    }
}

struct Fail {}

fn take_guards<#N: usize>(xs: [Guard; N]) -> i32 {
    let n = i32(N);
    _ = xs;
    n
}

fn step(log: Cell<i32>^, tag: i32) -> i32 {
    log.set(log.get() * 10 + tag);
    tag
}

fn maybe_guard(log: Cell<i32>^, id: i32, fail: bool) -> Guard!Fail {
    if fail {
        return .err(Fail {});
    }
    Guard { log: log, id: id }
}

fn partial_fail(log: Cell<i32>^) -> i32!Fail {
    // Element 0 succeeds (constructs Guard id=1); element 1 fails -> Guard 1 must be dropped!
    take_guards([
        maybe_guard(log, 1, false)!,
        maybe_guard(log, 2, true)!,
    ])
}

fn main() -> i32 {
    // 1. Verify strict left-to-right evaluation of elements inside `[Guard; N]`.
    let eval_log = Cell.new(0);
    let drop_log = Cell.new(0);
    let n = take_guards([
        .{ log: drop_log^, id: step(eval_log^, 1) },
        .{ log: drop_log^, id: step(eval_log^, 2) },
        .{ log: drop_log^, id: step(eval_log^, 3) },
    ]);

    // 2. Verify partial-initialization cleanup drops element 0 on element 1 error.
    let partial_log = Cell.new(0);
    let failed = partial_fail(partial_log^) match {
        .ok(_) => false,
        .err(_) => true,
    };

    // eval_log == 123 (left-to-right), all 3 guards dropped (drop_log != 0),
    // partial_log == 1 (guard 1 dropped, guard 2 never constructed).
    if n == 3 && eval_log.get() == 123 && drop_log.get() > 0 && failed && partial_log.get() == 1 {
        0
    } else {
        1
    }
}
"#,
        0,
    );

    // Negative 1: unconstrained `T` with empty array `[]` rejected with `E-TYPE-INFERENCE`.
    check_rejected(
        &dir,
        "neg_array_unconstrained_empty",
        r#"
fn take<T, #N: usize>(xs: [T; N]) -> i32 { i32(N) }
fn main() -> i32 { take([]) }
"#,
        "E-TYPE-INFERENCE",
    );

    // Negative 2: unconstrained `T` with heterogeneous `[a, b]` rejected (no union synthesis).
    check_rejected(
        &dir,
        "neg_array_no_union_synthesis",
        r#"
struct A { n: i32 }
struct B { n: i32 }
fn take<T, #N: usize>(xs: [T; N]) -> i32 { i32(N) }
fn main() -> i32 {
    let a = A { n: 1 };
    let b = B { n: 2 };
    take([a, b])
}
"#,
        "E-TYPE-MISMATCH",
    );

    // Negative 3: unconstrained `T` does NOT search global structs by field names.
    check_rejected(
        &dir,
        "neg_array_no_global_field_search",
        r#"
struct A { n: i32 }
fn take<T, #N: usize>(xs: [T; N]) -> i32 { i32(N) }
fn main() -> i32 { take([.{ n: 1 }]) }
"#,
        "E-RECORD-NO-CONTEXT",
    );

    // Negative 4: conflicting `N` across two arguments rejected.
    check_rejected(
        &dir,
        "neg_array_length_conflict",
        r#"
struct A { n: i32 }
fn pair<#N: usize>(a: [A; N], b: [A; N]) -> i32 { i32(N) }
fn main() -> i32 { pair([.{ n: 1 }], [.{ n: 1 }, .{ n: 2 }]) }
"#,
        "E-TYPE-MISMATCH",
    );
}

#[test]
fn generic_config_closure_bound_propagation_native_and_negatives() {
    let dir = temp_dir("generic-config-closure");

    // Anonymous/named records + contextual return + Fn^/Fn~/Fn + captures + Drop move capture
    // + nested records + Option<F> + MultiCfg<F1, F2> + [F; N] + wildcard -> _ + struct bound
    // + trait method.
    build_and_run_dual(
        &dir,
        "pos_generic_config_closures",
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }
struct Outer<F> { inner: Cfg<F> }
struct OptCfg<F> { ready: Option<F> }
struct MultiCfg<F1, F2> { on_ok: F1, on_err: F2 }
struct BoundCfg<F: Fn^(Ui, i32) -> El> { ready: F }

struct Token {
    log: Cell<i32>^,
    bonus: i32,
}

impl Drop for Token {
    fn drop(self~) {
        self.log.set(self.log.get() + self.bonus);
    }
}

fn consume_token(t: Token) -> i32 {
    let b = t.bonus;
    _ = t;
    b
}

fn run<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn run_mut_twice<F>(u1: Ui, u2: Ui, var cfg: Cfg<F>) -> i32 where F: Fn~(Ui, i32) -> El {
    let a = (cfg.ready)(u1, 3).id;
    let b = (cfg.ready)(u2, 4).id;
    a + b
}

fn run_once<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn(Ui, i32) -> El {
    (cfg.ready)(u, 5)
}

fn run_nested<F>(u: Ui, cfg: Outer<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.inner.ready)(u, 6)
}

fn run_opt<F>(u: Ui, cfg: OptCfg<F>) -> i32 where F: Fn^(Ui, i32) -> El {
    cfg.ready match {
        Some(f) => f(u, 8).id,
        None => 0,
    }
}

fn run_multi<F1, F2>(u: Ui, cfg: MultiCfg<F1, F2>) -> i32
where
    F1: Fn^(Ui, i32) -> El,
    F2: Fn^(Ui) -> i32
{
    let a = (cfg.on_ok)(Ui { v: u.v }, 2).id;
    let b = (cfg.on_err)(u);
    a + b
}

fn run_arr<F, #N: usize>(u: Ui, fns: [F; N]) -> i32 where F: Fn^(Ui, i32) -> El {
    if N > 0usize { fns[0usize](u, 9).id } else { 0 }
}

fn run_wild<F>(u: Ui, cfg: Cfg<F>) -> F.Output where F: Fn^(Ui, i32) -> _ {
    (cfg.ready)(u, 11)
}

trait Runner {
    fn exec<F>(self: Self^, u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El;
}

struct R {}
impl Runner for R {
    fn exec<F>(self: Self^, u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
        (cfg.ready)(u, 12)
    }
}

fn main() -> i32 {
    // 1. Anonymous record literal with unannotated closure parameters.
    let e1 = run(Ui { v: 10 }, .{ ready: (uu, x) => El { id: uu.v + x } });
    // 2. Named record literal + shared capture.
    let bias: i32 = 3;
    let e2 = run(Ui { v: 10 }, Cfg { ready: (uu, x) => El { id: uu.v + x + bias } });
    // 3. Contextual record literal inside closure return.
    let e3 = run(Ui { v: 10 }, .{ ready: (uu, x) => .{ id: uu.v + x } });

    // 4. Fn~ mutable capture mutated across two calls: (1 + 3 + 10) + (2 + 4 + 13) = 14 + 19 = 33; acc = 17.
    var acc: i32 = 10;
    let r_mut = run_mut_twice(
        Ui { v: 1 },
        Ui { v: 2 },
        .{ ready: (uu, x) => { let cur = acc; acc = acc + x; El { id: uu.v + x + cur } } },
    );

    // 5. Fn (once) consuming move capture of a Drop resource: 4 + 5 + 20 = 29, drop_log == 20.
    let drop_log = Cell.new(0);
    let tok = Token { log: drop_log^, bonus: 20 };
    let e_once = run_once(Ui { v: 4 }, .{ ready: (uu, x) => El { id: uu.v + x + consume_token(tok) } });

    // 6. Nested Outer<Cfg<F>>: 10 + 6 = 16.
    let e_nested = run_nested(Ui { v: 10 }, .{ inner: .{ ready: (uu, x) => El { id: uu.v + x } } });

    // 7. Option<F>: 10 + 8 = 18.
    let r_opt = run_opt(Ui { v: 10 }, .{ ready: Some((uu, x) => El { id: uu.v + x }) });

    // 8. MultiCfg<F1, F2>: (5 + 2) + (5 * 3) = 22.
    let r_multi = run_multi(Ui { v: 5 }, .{
        on_ok: (uu, x) => El { id: uu.v + x },
        on_err: (uu) => uu.v * 3,
    });

    // 9. Composition with const-generic array: `[F; N]` array literal of hinted closure: 10 + 9 = 19.
    let r_arr = run_arr(Ui { v: 10 }, [(uu, x) => El { id: uu.v + x }]);

    // 10. Wildcard return `-> _`: 10 + 11 = 21.
    let r_wild = run_wild(Ui { v: 10 }, .{ ready: (uu, x) => uu.v + x });

    // 11. Struct-level callable bound: 10 + 1 = 11.
    let bc = BoundCfg { ready: (uu, x) => El { id: uu.v + x } };
    let e_bound = (bc.ready)(Ui { v: 10 }, 1);

    // 12. Trait method: 10 + 12 = 22.
    let runner = R {};
    let e_trait = runner.exec(Ui { v: 10 }, .{ ready: (uu, x) => El { id: uu.v + x } });

    if e1.id == 17
        && e2.id == 20
        && e3.id == 17
        && r_mut == 33
        && acc == 17
        && e_once.id == 29
        && drop_log.get() == 20
        && e_nested.id == 16
        && r_opt == 18
        && r_multi == 22
        && r_arr == 19
        && r_wild == 21
        && e_bound.id == 11
        && e_trait.id == 22
    {
        0
    } else {
        1
    }
}
"#,
        0,
    );

    // Negative 1: conflicting multiple callable bounds on `F` rejected.
    check_rejected(
        &dir,
        "neg_closure_conflicting_fn_bounds",
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }

fn bad<F>(u: Ui, cfg: Cfg<F>) -> El
where
    F: Fn^(Ui, i32) -> El,
    F: Fn^(i32, i32) -> El
{
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    let e = bad(Ui { v: 10 }, .{ ready: (uu, x) => El { id: uu.v + x } });
    e.id
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 2: mutating capture rejected for `Fn^` bound inside `Cfg<F>`.
    check_rejected(
        &dir,
        "neg_closure_fn_mut_in_fn_shared",
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }

fn run<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    var count: i32 = 0;
    let e = run(Ui { v: 1 }, .{ ready: (uu, x) => { count = count + 1; El { id: uu.v + x + count } } });
    e.id
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 3: consuming move capture (`Fn`) rejected for `Fn~` bound inside `Cfg<F>`.
    check_rejected(
        &dir,
        "neg_closure_fn_once_in_fn_mut",
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }
struct Owned { n: i32 }
impl Drop for Owned { fn drop(self~) {} }
fn take_owned(o: Owned) -> i32 { let n = o.n; _ = o; n }

fn run_mut<F>(u: Ui, var cfg: Cfg<F>) -> El where F: Fn~(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    let o = Owned { n: 5 };
    let e = run_mut(Ui { v: 1 }, .{ ready: (uu, x) => El { id: uu.v + x + take_owned(o) } });
    e.id
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 4: unconstrained `F` still rejects unannotated member access.
    check_rejected(
        &dir,
        "neg_closure_unconstrained_f",
        r#"
struct Ui { v: i32 }
struct Cfg<F> { ready: F }
fn take_any<F>(cfg: Cfg<F>) -> i32 { 0 }
fn main() -> i32 {
    take_any(.{ ready: (uu, x) => uu.v + x })
}
"#,
        "E-TYPE-INFERENCE",
    );

    // Negative 5: conflicting struct-level + function-level implied callable bounds rejected.
    check_rejected(
        &dir,
        "neg_closure_conflicting_struct_and_fn_bounds",
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct StrictCfg<F: Fn^(i32, i32) -> El> { ready: F }

fn bad<F>(u: Ui, cfg: StrictCfg<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    let e = bad(Ui { v: 10 }, .{ ready: (uu, x) => El { id: uu.v + x } });
    e.id
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Negative 6: borrow conflict on captured mutable variable inside hinted closure in `Cfg<F>`
    // must still be rejected by independent Verify (`zil-check`).
    let entry = dir.join("neg_closure_capture_borrow_conflict.zil");
    std::fs::write(
        &entry,
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }

fn run_with_ref<F>(u: Ui, r: i32^, var cfg: Cfg<F>) -> i32 where F: Fn~(Ui, i32) -> El {
    let e = (cfg.ready)(u, r.*);
    e.id + r.*
}

fn main() -> i32 {
    var acc: i32 = 10;
    run_with_ref(
        Ui { v: 1 },
        acc^,
        .{ ready: (uu, x) => { acc = acc + x; El { id: uu.v + acc } } },
    )
}
"#,
    )
    .expect("write borrow conflict source");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject on capture borrow conflict, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
}
