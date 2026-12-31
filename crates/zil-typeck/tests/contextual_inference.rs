//! Typeck regression tests for contextual type propagation:
//! - Propagate known element type `E` into array literal elements when inferring `[E; N]`
//! - Propagate expected `Fn*` parameter/return types into closures inside generic records

use zil_base::{FileId, ModuleId, SourceUnit};
use zil_syntax::parse;
use zil_typeck::{Limits, lower_module};

fn check_ok(src: &str) {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "test.zil", src);
    let parsed = parse(&unit);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse errors: {:?}",
        parsed.diagnostics
    );
    let res = lower_module(&parsed.module, Limits::default());
    assert!(
        res.is_ok(),
        "expected typecheck success, got: {:?}",
        res.err()
    );
}

fn check_err(src: &str, expected_code: &str) {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "test.zil", src);
    let parsed = parse(&unit);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse errors: {:?}",
        parsed.diagnostics
    );
    let errs =
        lower_module(&parsed.module, Limits::default()).expect_err("expected typecheck rejection");
    assert!(
        errs.iter().any(|d| d.code == expected_code),
        "expected diagnostic `{expected_code}`, got: {errs:?}"
    );
}

#[test]
fn const_generic_array_contextual_records_and_unions() {
    // Repro 1: contextual record literals with defaults in `[A; N]`.
    check_ok(
        r#"
struct A { n: i32, v: i32 = 0 }
fn take<#N: usize>(xs: [A; N]) -> i32 { i32(N) }
fn main() -> i32 { take([.{ n: 1 }, .{ n: 2 }]) }
"#,
    );

    // Repro 2: declared anonymous union `[A | B; N]`.
    check_ok(
        r#"
struct A { n: i32 }
struct B { n: i32 }
fn take<#N: usize>(xs: [A | B; N]) -> i32 { i32(N) }
fn main() -> i32 {
    let a = A { n: 1 };
    let b = B { n: 2 };
    take([a, b])
}
"#,
    );

    // Empty array with concrete element type `A` infers `N = 0`.
    check_ok(
        r#"
struct A { n: i32 }
fn take<#N: usize>(xs: [A; N]) -> i32 { i32(N) }
fn main() -> i32 { take([]) }
"#,
    );

    // Nested `[Option<A>; N]`, `[[A; 2]; N]`, `[[A; M]; N]`, `[Boxed<A>; N]`, and borrowed `[A; N]^`.
    check_ok(
        r#"
struct A { n: i32, v: i32 = 5 }
struct Boxed<T> { val: T }

fn take_opt<#N: usize>(xs: [Option<A>; N]) -> i32 { i32(N) }
fn take_mat<#N: usize>(xs: [[A; 2]; N]) -> i32 { i32(N) }
fn take_mat2<#M: usize, #N: usize>(xs: [[A; M]; N]) -> i32 { i32(M) + i32(N) }
fn take_boxed<#N: usize>(xs: [Boxed<A>; N]) -> i32 { i32(N) }
fn take_ref<#N: usize>(xs: [A; N]^) -> i32 { i32(N) }
fn take_elem_ref<#N: usize>(xs: [A^; N]) -> i32 { i32(N) }

fn main() -> i32 {
    var a1 = A { n: 1 };
    var a2 = A { n: 2 };
    let r1 = take_opt([Some(.{ n: 1 }), None()]);
    let r2 = take_mat([[.{ n: 1 }, .{ n: 2 }], [.{ n: 3 }, .{ n: 4 }]]);
    let r3 = take_mat2([[.{ n: 1 }, .{ n: 2 }]]);
    let r4 = take_boxed([.{ val: .{ n: 1 } }, .{ val: .{ n: 2 } }]);
    let r5 = take_ref([.{ n: 1 }, .{ n: 2 }]^);
    let r6 = take_elem_ref([a1~, a2~]);
    r1 + r2 + r3 + r4 + r5 + r6
}
"#,
    );
}

#[test]
fn const_generic_array_negative_boundaries() {
    // Unconstrained `T` with empty array `[]` must remain `E-TYPE-INFERENCE`.
    check_err(
        r#"
fn take<T, #N: usize>(xs: [T; N]) -> i32 { i32(N) }
fn main() -> i32 { take([]) }
"#,
        "E-TYPE-INFERENCE",
    );

    // Unconstrained `T` with heterogeneous `[a, b]` must NOT synthesize a union.
    check_err(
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

    // Unconstrained `T` must NOT search global types by field names for `.{ ... }`.
    check_err(
        r#"
struct A { n: i32 }
fn take<T, #N: usize>(xs: [T; N]) -> i32 { i32(N) }
fn main() -> i32 { take([.{ n: 1 }]) }
"#,
        "E-RECORD-NO-CONTEXT",
    );

    // Conflicting `N` across multiple arguments must remain rejected.
    check_err(
        r#"
struct A { n: i32 }
fn pair<#N: usize>(a: [A; N], b: [A; N]) -> i32 { i32(N) }
fn main() -> i32 { pair([.{ n: 1 }], [.{ n: 1 }, .{ n: 2 }]) }
"#,
        "E-TYPE-MISMATCH",
    );

    // Unrelated type inside `[A | B; N]` must be rejected.
    check_err(
        r#"
struct A { n: i32 }
struct B { n: i32 }
struct C { n: i32 }
fn take<#N: usize>(xs: [A | B; N]) -> i32 { i32(N) }
fn main() -> i32 {
    let a = A { n: 1 };
    let c = C { n: 2 };
    take([a, c])
}
"#,
        "E-TYPE-MISMATCH",
    );
}

#[test]
fn closure_hints_in_generic_config_records() {
    // Repro: anonymous `.{ ... }`, named `Cfg { ... }`, and contextual closure return `.{ ... }`.
    check_ok(
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }

fn run<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    let u1 = Ui { v: 10 };
    let u2 = Ui { v: 20 };
    let u3 = Ui { v: 30 };
    let e1 = run(u1, .{ ready: (uu, x) => El { id: uu.v + x } });
    let e2 = run(u2, Cfg { ready: (uu, x) => El { id: uu.v + x } });
    let e3 = run(u3, .{ ready: (uu, x) => .{ id: uu.v + x } });
    e1.id + e2.id + e3.id
}
"#,
    );

    // Unified Fn^ / Fn~ / Fn, nested records, Option<F>, multi-callback, [F; N], wildcard -> _,
    // struct-level bound, dependent generic T, and trait methods.
    check_ok(
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }
struct Outer<F> { inner: Cfg<F> }
struct OptCfg<F> { ready: Option<F> }
struct MultiCfg<F1, F2> { on_ok: F1, on_err: F2 }
struct BoundCfg<F: Fn^(Ui, i32) -> El> { ready: F }

fn run_mut<F>(u: Ui, var cfg: Cfg<F>) -> El where F: Fn~(Ui, i32) -> El {
    (cfg.ready)(u, 3)
}

fn run_once<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn(Ui, i32) -> El {
    (cfg.ready)(u, 4)
}

fn run_nested<F>(u: Ui, cfg: Outer<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.inner.ready)(u, 5)
}

fn run_opt<F>(u: Ui, cfg: OptCfg<F>) -> i32 where F: Fn^(Ui, i32) -> El {
    cfg.ready match {
        Some(f) => f(u, 6).id,
        None => 0,
    }
}

fn run_multi<F1, F2>(u: Ui, cfg: MultiCfg<F1, F2>) -> i32
where
    F1: Fn^(Ui, i32) -> El,
    F2: Fn^(Ui) -> i32
{
    let a = (cfg.on_ok)(Ui { v: u.v }, 1).id;
    let b = (cfg.on_err)(u);
    a + b
}

fn run_arr<F, #N: usize>(u: Ui, fns: [F; N]) -> i32 where F: Fn^(Ui, i32) -> El {
    if N > 0usize { fns[0](u, 2).id } else { 0 }
}

fn run_wild<F>(u: Ui, cfg: Cfg<F>) -> F.Output where F: Fn^(Ui, i32) -> _ {
    (cfg.ready)(u, 8)
}

fn run_dep<T, F>(x: T, cfg: Cfg<F>) -> i32 where F: Fn^(T) -> i32 {
    (cfg.ready)(x)
}

trait Runner {
    fn exec<F>(self: Self^, u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El;
}

struct R {}
impl Runner for R {
    fn exec<F>(self: Self^, u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
        (cfg.ready)(u, 9)
    }
}

fn main() -> i32 {
    var acc: i32 = 1;
    let r1 = run_mut(Ui { v: 1 }, .{ ready: (uu, x) => { acc = acc + x; El { id: uu.v + acc } } });
    let r2 = run_once(Ui { v: 2 }, .{ ready: (uu, x) => El { id: uu.v + x } });
    let r3 = run_nested(Ui { v: 3 }, .{ inner: .{ ready: (uu, x) => El { id: uu.v + x } } });
    let r4 = run_opt(Ui { v: 4 }, .{ ready: Some((uu, x) => El { id: uu.v + x }) });
    let r5 = run_multi(Ui { v: 5 }, .{
        on_ok: (uu, x) => El { id: uu.v + x },
        on_err: (uu) => uu.v * 2,
    });
    let r6 = run_arr(Ui { v: 6 }, [(uu, x) => El { id: uu.v + x }]);
    let r7 = run_wild(Ui { v: 7 }, .{ ready: (uu, x) => uu.v + x });
    let r8 = run_dep(Ui { v: 8 }, .{ ready: (uu) => uu.v });
    let bc = BoundCfg { ready: (uu, x) => El { id: uu.v + x } };
    let r9 = (bc.ready)(Ui { v: 9 }, 1);
    let runner = R {};
    let r10 = runner.exec(Ui { v: 10 }, .{ ready: (uu, x) => El { id: uu.v + x } });
    r1.id + r2.id + r3.id + r4 + r5 + r6 + r7 + r8 + r9.id + r10.id
}
"#,
    );
}

#[test]
fn closure_hints_negative_boundaries() {
    // Conflicting multiple callable bounds on `F` must remain rejected.
    check_err(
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
    let u = Ui { v: 10 };
    let e = bad(u, .{ ready: (uu, x) => El { id: uu.v + x } });
    e.id
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // Mutating capture violates `Fn^` bound inside `Cfg<F>`.
    check_err(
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

    // Unconstrained `F` (no `Fn*` bound) must still reject unannotated member access.
    check_err(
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

    // Return type mismatch inside hinted closure must still be caught.
    check_err(
        r#"
struct Ui { v: i32 }
struct El { id: i32 }
struct Cfg<F> { ready: F }

fn run<F>(u: Ui, cfg: Cfg<F>) -> El where F: Fn^(Ui, i32) -> El {
    (cfg.ready)(u, 7)
}

fn main() -> i32 {
    let e = run(Ui { v: 1 }, .{ ready: (uu, x) => uu.v + x });
    e.id
}
"#,
        "E-TYPE-MISMATCH",
    );
}
