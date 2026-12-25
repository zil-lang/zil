//! End-to-end dual-backend tests for ZIL-0.10 Section 4:
//! unified blocks, postfix chains, match/select guards, `@` placement,
//! `let x:i32??=...` split vs expression `??=`, and pipeline borrow semantics.

use std::path::{Path, PathBuf};
use std::process::Command;
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-chains-{tag}-{}", std::process::id()));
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
fn match_guards_placement_qq_eq_split_and_pipe_reborrow_native() {
    let dir = temp_dir("pos");
    let src = r#"
struct Boxed {
    val: i32,
}

enum E {
    Wrap(Boxed),
    Empty,
}

fn check_pred(v: i32, f: #Fn(i32) -> bool) -> bool => f(v);

fn read_ref(p: i32^) -> i32 => p.* + 1;
fn bump_ref(p: i32~) -> i32 {
    p += 2;
    p.*
}

fn parse_ok(x: i32) -> i32!i32 {
    x + 1
}

fn make_worker(v: i32) -> i32 => v + 1;

fn main() -> i32 {
    // 1. Match guards: bare `if flag =>`, parenthesized `if (a > 0) =>`, nested closure inside call `if check_pred(...) =>`,
    //    and failed guard MUST NOT move payload!
    let flag = false;
    let e = E.Wrap(Boxed { val: 10 });
    let g_res = e match {
        E.Wrap(b) if flag => b.val + 100,
        E.Wrap(b) if (b.val > 50) => b.val + 200,
        E.Wrap(b) if check_pred(b.val, x => x > 5) => b.val + 1,
        E.Wrap(b) => b.val,
        E.Empty() => 0,
    };

    // 2. `@` placement in expression chains: `v@g.val` == `(v@g).val`, `v@.val` == `(v@).val`.
    let place_sum = g: {
        let a = Boxed { val: 7 }@g.val;
        let b = Boxed { val: 8 }@.val;
        a + b
    };

    // 3. `let x:i32??=Option.None;` split ONLY at binding type end, while expression `??=` stays longest-match.
    let x:i32??=Option.None;
    var opt: i32? = Option.None;
    opt ??= 5;
    let qq_val = (x ?? opt) ?? 0;

    // 4. Pipeline `p |> read_ref`, `p |> bump_ref`, `p |> i64`, `p:>i64` all preserve `p: i32~`!
    var num: i32 = 3;
    let p = num~;
    let r1 = read_ref(p);
    let r2 = p |> read_ref;
    let r3 = p |> bump_ref;
    let r4 = (p |> i64):>i32;
    let r5 = (p:>i64):>i32;
    let r6 = i64(p):>i32;
    p += 1;
    let pipe_ok = if r1 == 4 && r2 == 4 && r3 == 5 && r4 == 5 && r5 == 5 && r6 == 5 && num == 6 {
        1
    } else {
        0
    };

    // 5. `(x |> parse_ok)!` propagates the pipeline result cleanly; `(go make_worker(4)).wait()` works!
    let p_err = (10 |> parse_ok) ?? 0;
    let go_val = (go make_worker(4)).wait();

    // 6. Safe block boundary does NOT swallow next-line `.{...}`, `!`, `@g {}`, or unary `-`.
    let neg_after = {
        { let _ = 1; }
        -2
    };
    let not_after = {
        if true { let _ = 1; }
        !false
    };
    let dot_rec_after: Boxed = {
        if true { let _ = 1; }
        .{ val: 3 }
    };
    let dom_after = d: {
        if true { let _ = 1; }
        @d { 4 }
    };

    // Expected: g_res(11) + place_sum(15) + qq_val(5) + pipe_ok(1) + p_err(11) + go_val(5) + neg_after(-2) + (not_after?1:0) + dot_rec_after(3) + dom_after(4) = 54
    let not_i = if not_after { 1 } else { 0 };
    g_res + place_sum + qq_val + pipe_ok + p_err + go_val + neg_after + not_i + dot_rec_after.val + dom_after
}
"#;
    assert_eq!(build_and_run(&dir, "pos_chains_all", src), 54);
}

#[test]
fn pipe_propagate_go_wait_and_mid_match_diagnostics() {
    let dir = temp_dir("neg");

    // 1. `x |> parse!` applies `!` to `parse` (callable), giving E-TRY-NOT-ERROR + parentheses hint.
    let diags = check_rejected(
        &dir,
        "neg_pipe_bang_precedence",
        r#"
fn parse(x: i32) -> i32!i32 => x + 1;
fn f() -> i32!i32 {
    let v = 10 |> parse!;
    v
}
fn main() -> i32 => 0;
"#,
    );
    assert!(
        diags.iter().any(|d| d.code == "E-TRY-NOT-ERROR"
            && d.notes.iter().any(|n| n.contains("(expr |> target)!"))),
        "expected E-TRY-NOT-ERROR with parentheses note, got: {diags:?}"
    );

    // 2. `go f().wait()` parses as `go (f().wait())` and gives actionable `(go f()).wait()` hint.
    let diags = check_rejected(
        &dir,
        "neg_go_wait_precedence",
        r#"
fn work() -> i32 => 42;
fn main() -> i32 {
    let _ = go work().wait();
    0
}
"#,
    );
    assert!(
        diags
            .iter()
            .any(|d| d.notes.iter().any(|n| n.contains("(go f()).wait()"))),
        "expected diagnostic with `(go f()).wait()` note, got: {diags:?}"
    );

    // 3. Mid-block postfix `match` expression statement requires `;`.
    let diags = check_rejected(
        &dir,
        "neg_mid_block_postfix_match_no_semi",
        r#"
fn main() -> i32 {
    let x = 1;
    x match { 1 => {}, _ => {} }
    0
}
"#,
    );
    assert!(
        diags.iter().any(|d| d.phase == Phase::Parse),
        "expected parse error for missing `;` after mid-block postfix match, got: {diags:?}"
    );

    // 4. Escaping exclusive borrow via pipeline MUST still reject concurrent use of `p`!
    let diags = check_rejected(
        &dir,
        "neg_pipe_reborrow_escape_conflict",
        r#"
fn id_mut(r: i32~) -> i32~r => r;
fn main() -> i32 {
    var x = 1;
    let p = x~;
    let q = p |> id_mut;
    p += 1;
    q.*
}
"#,
    );
    assert!(
        diags.iter().any(|d| d.code.starts_with("E-")),
        "expected borrow conflict rejection, got: {diags:?}"
    );
}

#[test]
fn chain_hygiene_guard_pipe_pipe_borrows_and_optional_must_use_regressions() {
    let dir = temp_dir("chains_audit_regressions");

    let pos = r#"
struct Boxed { v: u32, }
struct S { x: i32, }
impl S {
    #[must_use]
    fn get(self^) -> i32 => self.x;
}
fn is_even(v: i32^) -> bool => (v % 2) == 0;
fn read_ref(p: i32^) -> i32 => p.*;

fn main() -> i32 {
    // 1. Optional chain internal temps MUST NOT shadow user variables `__chain_v_0` / `__chain_assign_0`.
    let __chain_v_0 = [1usize];
    let a: [usize; 2]? = Some([0usize, 42usize]);
    let r1 = (a?[__chain_v_0[0usize]] ?? 99usize):>i32; // 42

    let __chain_assign_0 = 9;
    var ob: Boxed? = Some(Boxed { v: 1u32 });
    ob?.v = __chain_assign_0:>u32;
    let r2 = (ob?.v ?? 0u32):>i32; // 9

    // 2. Optional chain `|^=` bitwise xor assignment.
    var ob2: Boxed? = Some(Boxed { v: 1u32 });
    ob2?.v |^= 3u32;
    let r3 = (ob2?.v ?? 0u32):>i32; // 2

    // 3. Match guard containing `|>` parses cleanly (not as pipe lambda).
    let r4 = 42 match {
        v if v |> is_even => v,
        _ => 0,
    }; // 42

    // 4. `p |> read_ref` and `p |> i64` on `p: i32~` coexist with an active shared reborrow `q = p.*^`.
    var x = 10;
    let p = x~;
    let q = p.*^;
    let r5 = (p |> read_ref) + q.*; // 20
    let r6 = ((p |> i64) + i64(q)):>i32; // 20

    // 5. Explicit discard `_ = s?.get();` satisfies `#[must_use]`.
    let opt_s: S? = Some(S { x: 7 });
    _ = opt_s?.get();

    if r1 == 42 && r2 == 9 && r3 == 2 && r4 == 42 && r5 == 20 && r6 == 20 {
        42
    } else {
        1
    }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_chains_audit", pos), 42);

    // 6. `p |> consume` with generic `fn consume<T>(v: T)` truly moves/consumes exclusive borrow;
    //    subsequent use MUST fail E-SAFETY-SOLVE.
    let d_consume = check_rejected(
        &dir,
        "neg_pipe_consume_moves_ref",
        r#"
fn consume<T>(v: T) { _ = v; }
fn main() -> i32 {
    var x = 1;
    let p = x~;
    p |> consume;
    p += 1;
    x
}
"#,
    );
    assert!(
        d_consume.iter().any(|d| d.code == "E-SAFETY-SOLVE"),
        "expected E-SAFETY-SOLVE after `p |> consume`, got: {d_consume:#?}"
    );

    // 7. `s?.get();` and `s?.get();;` MUST enforce `#[must_use]`.
    let d_mu1 = check_rejected(
        &dir,
        "neg_opt_chain_must_use",
        r#"
struct S { x: i32, }
impl S {
    #[must_use]
    fn get(self^) -> i32 => self.x;
}
fn main() -> i32 {
    let s: S? = Some(S { x: 1 });
    s?.get();
    0
}
"#,
    );
    assert!(
        d_mu1.iter().any(|d| d.code == "E-MUST-USE"),
        "expected E-MUST-USE on `s?.get();`, got: {d_mu1:#?}"
    );

    let d_mu2 = check_rejected(
        &dir,
        "neg_opt_chain_must_use_double_semi",
        r#"
struct S { x: i32, }
impl S {
    #[must_use]
    fn get(self^) -> i32 => self.x;
}
fn main() -> i32 {
    let s: S? = Some(S { x: 1 });
    s?.get();;
    0
}
"#,
    );
    assert!(
        d_mu2.iter().any(|d| d.code == "E-MUST-USE"),
        "expected E-MUST-USE on `s?.get();;`, got: {d_mu2:#?}"
    );
}
