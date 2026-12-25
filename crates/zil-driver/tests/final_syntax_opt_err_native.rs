//! Dual-backend native tests for ZIL-0.10 Section 5.2–5.4:
//! unified `?.`, `?[`, `?(` (`cb?(args)`, `pair?.0`), single-eval short-circuiting,
//! `x?.f()!` vs `(x?.f())!`, `!!`, `T?!E`, `?? return`/`break`/`continue`/`break :outer val`,
//! error flattening/dedup/canonical sorting, `Some(None)` preservation, and real-storage `a?.x^`/`a?.x~`.

use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-opt-err-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, name: &str, src: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, src).expect("write source");
    p
}

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

fn build_and_run(dir: &Path, tag: &str, src: &str) -> i32 {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut exit_code = None;
    for (label, backend, opt) in dual_configs() {
        let out = dir.join(format!("{tag}_{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                output: Some(out.clone()),
                backend,
                optimization: opt,
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "[{tag}/{label}] expected compile success, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&out).output().expect("run binary");
        let code = output.status.code().unwrap_or(-1);
        if let Some(prev) = exit_code {
            assert_eq!(prev, code, "[{tag}/{label}] exit code mismatch");
        } else {
            exit_code = Some(code);
        }
    }
    exit_code.unwrap()
}

fn check_rejected(dir: &Path, tag: &str, src: &str) -> Vec<zil_base::Diagnostic> {
    let entry = write_source(dir, &format!("{tag}.zil"), src);
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert!(
        matches!(
            report.status,
            ResultCategory::SafeReject | ResultCategory::Unsupported
        ),
        "[{tag}] expected rejection, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    report.diagnostics
}

#[test]
fn optional_call_tuple_error_dedup_early_exit_and_real_storage_borrow_native() {
    let dir = temp_dir("pos");
    let src = r#"
struct E1 { code: i32, }
struct E2 { code: i32, }

struct Holder {
    x: i32,
    nested: i32??,
}

impl Holder {
    fn step_e1(self^) -> i32!E1 => self.x + 1;
    fn step_e2(self^) -> i32!E2 => self.x + 2;
}

fn add_ten(v: i32) -> i32 => v + 10;

fn get_opt_cb(some: bool) -> (fn(i32) -> i32)? {
    if some { Option.Some(add_ten) } else { Option.None }
}

fn get_err_cb(ok: bool) -> (fn(i32) -> i32)!E1 {
    if ok { add_ten } else { .err(E1 { code: 9 }) }
}

fn same_err_chain(h: Holder!E1) -> i32!E1 {
    // Error dedup: E1 from `h` + E1 from `step_e1` collapses to single `E1` (NOT `E1 | E1`)!
    h?.step_e1()
}

fn diff_err_chain(h: Holder!E1) -> i32!(E2 | E1) {
    // Canonical sort: `E1 | E2` matches `E2 | E1`!
    h?.step_e2()
}

fn test_t_opt_err(r: i32?!E1) -> i32!E1 {
    // `r! ?? d`: propagate E1 first, then recover None with 7.
    let v = r! ?? 7;
    v
}

fn test_double_bang(x: i32??) -> i32? {
    // `!!` is two successive `!` applications.
    let v = x!!;
    Option.Some(v + 1)
}

fn test_coalesce_early_return(opt: i32?) -> i32!E1 {
    let v = opt ?? return .err(E1 { code: 3 });
    v + 1
}

fn test_coalesce_break_continue() -> i32 {
    var acc = 0;
    let out = outer: loop {
        var i = 0;
        loop {
            i += 1;
            let opt: i32? = if i == 1 { Option.None } else { Option.Some(i) };
            let v = opt ?? continue;
            acc += v;
            if i == 3 {
                let stop: i32? = Option.None;
                let _ = stop ?? break :outer acc;
            }
        }
    };
    out
}

fn bump(c: i32~) -> i32 {
    c += 1;
    c.*
}

fn main() -> i32 {
    // 1. `cb?(args)` for Option and ErrorUnion callables + short-circuit skips arg evaluation!
    var side = 0;
    let c1 = get_opt_cb(true)?(bump(side~)) ?? 0;   // side becomes 1, c1 = 11
    let c2 = get_opt_cb(false)?(bump(side~)) ?? 5;  // skipped! side stays 1, c2 = 5
    let c3 = get_err_cb(true)?(bump(side~)) ?? 0;   // side becomes 2, c3 = 12
    let c4 = get_err_cb(false)?(bump(side~)) ?? 6;  // skipped! side stays 2, c4 = 6

    // 2. `pair?.0` and `pair?.1`
    let p_some: (i32, i32)? = Option.Some((3, 4));
    let p_none: (i32, i32)? = Option.None;
    let tup = (p_some?.0 ?? 0) + (p_some?.1 ?? 0) + (p_none?.0 ?? 2); // 3 + 4 + 2 = 9

    // 3. Error dedup & canonical sort
    let h1: Holder!E1 = Holder { x: 4, nested: Option.Some(Option.None) };
    let h2: Holder!E1 = Holder { x: 4, nested: Option.None };
    let e_dedup = same_err_chain(h1) ?? 0; // 5
    let e_sort = diff_err_chain(h2) ?? 0;  // 6

    // 4. `Some(None)` preservation in `a?.nested`
    let box_sn: Holder? = Option.Some(Holder { x: 1, nested: Option.Some(Option.None) });
    let box_none: Holder? = Option.None;
    let sn_tag = box_sn?.nested match {
        Option.Some(Option.None()) => 10,
        Option.Some(Option.Some(_)) => 1,
        Option.None() => 2,
    };
    let none_tag = box_none?.nested match {
        Option.None() => 20,
        _ => 0,
    };

    // 5. `T?!E` (`r! ?? d` vs `(r ?? None) ?? d`) and `!!`
    let r_none_ok: i32?!E1 = Option.None;
    let r_err: i32?!E1 = .err(E1 { code: 1 });
    let t1 = test_t_opt_err(r_none_ok) ?? 99;        // 7
    let t2 = (r_none_ok ?? Option.None) ?? 8;        // 8 (keeps Ok(None), then recovers to 8)
    let t3 = (r_err ?? Option.None) ?? 9;            // 9 (recovers Err to None, then 9)
    let dbl = test_double_bang(Option.Some(Option.Some(4))) ?? 0; // 5

    // 6. `?? return .err(e)` and `?? continue` / `?? break :outer val`
    let er_miss = test_coalesce_early_return(Option.None) match {
        .ok(_) => 0,
        .err(e) => e.code, // 3
    };
    let bc = test_coalesce_break_continue(); // i=2 + i=3 = 5

    // 7. Real-storage `a?.x^` and `a?.x~`: mutating through `a?.x~` updates `a`'s real field!
    var h_mut: Holder? = Option.Some(Holder { x: 10, nested: Option.None });
    let mx = h_mut?.x~;
    if let Option.Some(r) = mx {
        r += 5;
    }
    let rx = h_mut?.x^;
    let real_x = rx match {
        Option.Some(r) => r.*,
        Option.None() => 0,
    }; // 15

    // Check total:
    // side==2 -> 2
    // c1(11)+c2(5)+c3(12)+c4(6) = 34
    // tup(9) + e_dedup(5) + e_sort(6) = 20
    // sn_tag(10) + none_tag(20) = 30
    // t1(7) + t2(8) + t3(9) + dbl(5) = 29
    // er_miss(3) + bc(5) + real_x(15) = 23
    // Total = 2 + 34 + 20 + 30 + 29 + 23 = 138
    side + c1 + c2 + c3 + c4 + tup + e_dedup + e_sort + sn_tag + none_tag + t1 + t2 + t3 + dbl + er_miss + bc + real_x
}
"#;
    assert_eq!(build_and_run(&dir, "pos_opt_err", src), 138);
}

#[test]
fn optional_call_syntax_error_union_dup_and_immut_chain_borrow_rejections() {
    let dir = temp_dir("neg");

    // 1. `cb?.(args)` is NOT valid syntax (must use `cb?(args)`).
    let diags = check_rejected(
        &dir,
        "neg_cb_dot_paren",
        "fn main() -> i32 { let f: (fn(i32) -> i32)? = Option.None; let _ = f?.(1); 0 }\n",
    );
    assert!(diags.iter().any(|d| d.phase == Phase::Parse), "{diags:?}");

    // 2. Explicit `E | E` stays rejected.
    let diags = check_rejected(
        &dir,
        "neg_explicit_dup_err_union",
        "struct E {}\nfn f() -> i32!(E | E) => 0;\nfn main() -> i32 => 0;\n",
    );
    assert!(diags.iter().any(|d| d.code.starts_with("E-")), "{diags:?}");

    // 3. `a?.x = rhs` rejects `T!E` (only skips `None`; errors must be handled explicitly).
    let diags = check_rejected(
        &dir,
        "neg_assign_err_union_chain",
        "struct E {}\nstruct S { x: i32, }\nfn main() -> i32 { var s: S!E = S { x: 1 }; s?.x = 2; 0 }\n",
    );
    assert!(diags.iter().any(|d| d.code.starts_with("E-")), "{diags:?}");

    // 4. `a?.x~` on immutable `let a: S?` is rejected (cannot borrow immutable storage exclusively).
    let diags = check_rejected(
        &dir,
        "neg_immut_chain_excl_borrow",
        "struct S { x: i32, }\nfn main() -> i32 { let s: S? = Option.Some(S { x: 1 }); let _ = s?.x~; 0 }\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "{diags:?}"
    );

    // 5. `r ?? 0` on `r: i32?!E` must NOT silently auto-wrap `0` into `Some(0)`!
    let diags = check_rejected(
        &dir,
        "neg_t_opt_err_no_auto_some",
        "struct E {}\nfn f(r: i32?!E) -> i32? => r ?? 0;\nfn main() -> i32 => 0;\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "{diags:?}"
    );
}

#[test]
fn conditional_fn_mut_option_ref_reborrow_and_generic_error_dedup_native() {
    let dir = temp_dir("opt_err_audit_regressions");

    let pos = r#"
struct ErrA {}
struct BoxS { x: i32, }
impl BoxS {
    fn read(self^) -> i32!ErrA => self.x;
}

fn wrap_ok<T>(v: T) -> T!ErrA => v;

fn read_generic<E>(v: BoxS!E) -> i32 => v?.read() ?? 0;

fn call_gen_mut<F: Fn~(i32) -> i32>(f: F?) -> i32 {
    var g = f;
    g?(5) ?? 0
}

fn main() -> i32 {
    // 1. Conditional call on `Option<Fn~>` mutating captured state.
    var c1 = 0;
    var cb1 = Some((x: i32) -> i32 => { c1 += x; c1 });
    let r1 = cb1?(9) ?? 0; // 9

    // 2. Conditional call on `Fn~!ErrA`.
    var c2 = 0;
    var cb2 = wrap_ok((x: i32) -> i32 => { c2 += x; c2 });
    let r2 = cb2?(9) ?? 0; // 9

    // 3. Generic `F: Fn~` wrapped in `Option`.
    var c3 = 4;
    let r3 = call_gen_mut(Some((x: i32) -> i32 => { c3 += x; c3 })); // 9

    // 4. `Option<S~>` reborrow via `p?.x~` keeps `p` usable afterwards.
    var s = BoxS { x: 1 };
    let p: BoxS~? = Some(s~);
    if let Some(q) = p?.x~ {
        q += 8;
    }
    let r4 = p?.x ?? 0; // 9

    // 5. Generic error union deduplication (`ErrA | ErrA` after instantiation collapses cleanly).
    let sb: BoxS!ErrA = BoxS { x: 42 };
    let r5 = read_generic(sb); // 42

    if r1 == 9 && r2 == 9 && r3 == 9 && r4 == 9 && r5 == 42 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_opt_err_audit", pos), 42);
}

#[test]
fn generic_union_explicit_dup_reject_and_sub_union_chain_widening_native() {
    let dir = temp_dir("opt_err_generic_union_audit");

    // 1. Explicit written generic union instantiations collapsing duplicates MUST be rejected.
    let dup_cases: &[(&str, &str)] = &[
        (
            "neg_union_written_dup",
            "struct A { n: i32, } struct B { n: i32, } struct S { x: i32, } impl S { fn read(self^) -> i32!A => self.x; } fn f(v: S!(B | B)) -> i32 { v?.read() ?? 7 } fn main() -> i32 { 0 }\n",
        ),
        (
            "neg_union_generic_dup",
            "struct A {} fn f<T, E>(v: i32!(T | E)) -> i32 { v ?? 0 } fn main() -> i32 { f.<A, A>(42) }\n",
        ),
        (
            "neg_union_generic_written",
            "struct A {} fn f<E>(v: i32!(A | E)) -> i32 { v ?? 0 } fn main() -> i32 { f.<A>(42) }\n",
        ),
    ];
    for &(tag, src) in dup_cases {
        let diags = check_rejected(&dir, tag, src);
        assert!(
            diags.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
            "{tag}: expected E-TYPE-MISMATCH, got {diags:?}"
        );
    }

    // 2. Multi-member generic error chains (`E = B | C`, `E = B | A`, plus owning `Drop` payloads)
    //    must widen sub-unions cleanly without double-drop or safety failures.
    let pos = r#"
struct A { n: i32, }
struct B { n: i32, }
struct C { n: i32, }
struct DropB { log: Cell<i32>^, }
struct DropC { log: Cell<i32>^, }
impl Drop for DropB { fn drop(self~) { self.log.set(self.log.get() + 10); } }
impl Drop for DropC { fn drop(self~) { self.log.set(self.log.get() + 20); } }
struct S { x: i32, }
impl S { fn read(self^) -> i32!A => self.x; }

fn f<E>(v: S!E) -> i32 { v?.read() ?? 7 }
fn f_drop<E>(v: S!E) -> i32 { v?.read() ?? 32 }

fn main() -> i32 {
    let s_bc_err: S!(B | C) = .err(B { n: 1 });
    let r1 = f(s_bc_err); // 7

    let s_bc_ok: S!(B | C) = S { x: 42 };
    let r2 = f(s_bc_ok); // 42

    let s_ba_err: S!(B | A) = .err(B { n: 2 });
    let r3 = f(s_ba_err); // 7

    let c = Cell.new(0);
    let s_drop: S!(DropB | DropC) = .err(DropB { log: c^ });
    let r4 = f_drop(s_drop) + c.get(); // 32 + 10 == 42

    if r1 == 7 && r2 == 42 && r3 == 7 && r4 == 42 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_sub_union_widening", pos), 42);
}

#[test]
fn generic_sub_union_split_chain_nested_and_drop_regressions() {
    let dir = temp_dir("opt_err_sub_union_split_audit");

    let pos = r#"
struct A { n: i32, }
struct B { n: i32, }
struct C { n: i32, }
struct D { n: i32, }
struct DropA { log: Cell<i32>^, }
struct DropB { log: Cell<i32>^, }
struct DropC { log: Cell<i32>^, }
impl Drop for DropA { fn drop(self~) { self.log.set(self.log.get() + 1); } }
impl Drop for DropB { fn drop(self~) { self.log.set(self.log.get() + 10); } }
impl Drop for DropC { fn drop(self~) { self.log.set(self.log.get() + 100); } }
struct S { x: i32, }
impl S {
    fn next(self^) -> S!A => S { x: self.x };
    fn read(self^) -> i32!D => self.x;
}

fn nested<E>(v: S!(A | E)) -> i32 { v?.read() ?? 7 }
fn split_let<E>(v: S!E) -> i32 {
    let mid = v?.next();
    mid?.read() ?? 7
}
fn split_paren<E>(v: S!E) -> i32 { (v?.next())?.read() ?? 7 }
fn split_drop<E>(v: S!E) -> i32 {
    let mid = v?.next();
    mid?.read() ?? 7
}

fn main() -> i32 {
    let s_nested_a: S!(A | B | C) = .err(A { n: 1 });
    let s_nested_b: S!(A | B | C) = .err(B { n: 2 });
    let s_nested_c: S!(A | B | C) = .err(C { n: 3 });
    let s_nested_ok: S!(A | B | C) = S { x: 42 };
    let r_na = nested.<B | C>(s_nested_a);
    let r_nb = nested.<B | C>(s_nested_b);
    let r_nc = nested.<B | C>(s_nested_c);
    let r_nok = nested.<B | C>(s_nested_ok);

    let s_bc_err: S!(B | C) = .err(C { n: 1 });
    let s_bc_ok: S!(B | C) = S { x: 42 };
    let s_bc_par: S!(B | C) = .err(C { n: 2 });
    let r_sl = split_let(s_bc_err);
    let r_sok = split_let(s_bc_ok);
    let r_sp = split_paren(s_bc_par);

    // Overlapping `E = A | B` and owning `Drop` payloads across split chains.
    let s_ab_a: S!(A | B) = .err(A { n: 1 });
    let s_ab_b: S!(A | B) = .err(B { n: 2 });
    let r_aba = split_let(s_ab_a);
    let r_abb = split_let(s_ab_b);

    let cnt = Cell.new(0);
    let r_da = {
        let s: S!(DropB | DropC) = .err(DropC { log: cnt^ });
        split_drop(s)
    };
    let r_db = {
        let s: S!(DropA | DropB) = .err(DropA { log: cnt^ });
        split_drop(s)
    };
    let r_dc = {
        let s: S!(DropA | DropB) = .err(DropB { log: cnt^ });
        split_drop(s)
    };

    if r_na == 7
        && r_nb == 7
        && r_nc == 7
        && r_nok == 42
        && r_sl == 7
        && r_sok == 42
        && r_sp == 7
        && r_aba == 7
        && r_abb == 7
        && r_da == 7
        && r_db == 7
        && r_dc == 7
        && cnt.get() == 111
    {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_sub_union_split_drop", pos), 42);
}
