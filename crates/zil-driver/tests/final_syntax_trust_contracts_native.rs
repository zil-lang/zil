//! Dual-backend native and contract tests for ZIL-0.10 Section 7.1–7.3:
//! - `trust { ... }` blocks (replacing legacy `unsafe { ... }` with `zil fix` migration),
//! - `with trust` caller obligation (body still requires explicit `trust { ... }`),
//! - outer `trust` does not authorize closures or `go` task bodies,
//! - read-only raw pointer `x.^&` write rejection inside `trust`,
//! - `with trust` non-erasure across fn pointers, generics, closures, traits, `dyn`, `c_callback`, and cross-package effective signatures,
//! - multi-clause `with sync, trust, @g~`, `with sync, self{x^}`, `fn(i32) -> i32 with sync`,
//! - return-position `with` attachment (`fn f() -> fn() -> i32 with trust` vs `fn f() -> (fn() -> i32 with trust)`),
//! - ordinary `extern` vs `trust extern`, and `trust impl` rejection.

use std::path::{Path, PathBuf};
use std::process::Command;

use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-final-trust-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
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
    let entry = dir.join(format!("{tag}.zil"));
    std::fs::write(&entry, src).expect("write source");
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
            "[{tag}/{label}] expected compile success, got {:?}: {:#?}",
            report.status,
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);
        let output = Command::new(&out).output().expect("run binary");
        assert!(
            output.status.success() || output.status.code().is_some(),
            "[{tag}/{label}] terminated by signal: {:?}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let code = output.status.code().unwrap();
        if let Some(prev) = exit_code {
            assert_eq!(prev, code, "[{tag}/{label}] exit mismatch across configs");
        }
        exit_code = Some(code);
    }
    exit_code.unwrap()
}

fn check_rejected(dir: &Path, name: &str, source: &str) -> Vec<zil_base::Diagnostic> {
    let entry = dir.join(format!("{name}.zil"));
    std::fs::write(&entry, source).expect("write source");
    let mut session = CompilationSession::new();
    let report = session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_ne!(
        report.status,
        ResultCategory::Success,
        "{name} should have been rejected but compiled cleanly"
    );
    report.diagnostics
}

#[test]
fn trust_blocks_contracts_return_attachment_and_trust_extern_native() {
    let src = r#"
struct Counter {
    x: i32,
    y: i32,
}

impl Counter {
    fn read_x(self: Self^) -> i32 with sync, self{x^} {
        .x
    }
}

struct @Cell {
    v: i32,
}

trait LowLevel {
    fn raw_read(self: Self^) -> i32 with trust;
}

struct BoxVal {
    v: i32,
}

impl LowLevel for BoxVal {
    fn raw_read(self: Self^) -> i32 with trust {
        let p = .v.^&;
        trust { p.* }
    }
}

fn safe_add(a: i32) -> i32 with sync => a + 1;

fn write_raw(p: i32~&, v: i32) with trust {
    trust { p.* = v; }
}

fn bump_in_scope<@g>(c: Cell@g, delta: i32) -> i32 with sync, trust, @g~ {
    let raw = c.v.~&;
    trust {
        raw.* = raw.* + delta;
        raw.*
    }
}

fn safe_ten() -> i32 => 10;
fn trusted_twenty() -> i32 with trust { 20 }

// Trailing `with trust` attaches to outer `factory_outer` (returned fn ptr is safe).
fn factory_outer() -> fn() -> i32 with trust {
    safe_ten
}

// Parenthesized `(fn() -> i32 with trust)` attaches `with trust` to returned fn ptr.
fn factory_inner() -> (fn() -> i32 with trust) {
    trusted_twenty
}

fn call_with_sync_cb(f: fn(i32) -> i32 with sync, x: i32) -> i32 with sync {
    defer { _ = f(0); }
    f(x)
}

fn call_generic_low<T: LowLevel>(v: T^) -> i32 {
    trust { v.raw_read() }
}

fn call_dyn_low(v: (dyn LowLevel)^) -> i32 {
    trust { v.raw_read() }
}

trust extern "C" fn abs(x: i32) -> i32;

fn main() -> i32 {
    var n = 5;
    let rp = n.~&;
    trust { write_raw(rp, 12); }

    let c = Counter { x: 8, y: 1 };
    let cx = c.read_x(); // 8

    let sc = {
        let cell = Cell { v: 10 }@;
        trust { bump_in_scope(cell, 5) } // 15
    };

    // Return-position contract attachment:
    // - calling `factory_outer()` requires `trust {}`, calling `f_safe()` does NOT
    // - calling `factory_inner()` does NOT require `trust {}`, calling `f_trust()` DOES
    let f_safe = trust { factory_outer() };
    let v_safe = f_safe(); // 10

    let f_trust = factory_inner();
    let v_trust = trust { f_trust() }; // 20

    // `with sync` fn pointer accepted in `with sync` + `defer`
    let v_sync = call_with_sync_cb(safe_add, 6); // 7

    // Trait & dyn `with trust`
    let bv = BoxVal { v: 9 };
    let v_gen = call_generic_low(bv^); // 9
    let d: (dyn LowLevel)^ = bv^;
    let v_dyn = call_dyn_low(d); // 9

    // `trust extern "C"` callable safely without `trust {}`
    let v_ext = abs(-4); // 4

    // 12 + 8 + 15 + 10 + 20 + 7 + 9 + 9 + 4 = 94
    n + cx + sc + v_safe + v_trust + v_sync + v_gen + v_dyn + v_ext
}
"#;
    let dir = temp_dir("positive");
    let code = build_and_run(&dir, "trust_contracts", src);
    assert_eq!(code, 94);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trust_and_contract_rejections_and_migration() {
    let dir = temp_dir("rejections");

    // 1. Legacy `unsafe { ... }` rejected with E-PARSE-LEGACY-UNSAFE and migrated by `zil fix`
    let legacy = "fn main() -> i32 { let x = 1; let p = x.^&; unsafe { p.* } }";
    let d_legacy = check_rejected(&dir, "legacy_unsafe", legacy);
    assert!(
        d_legacy.iter().any(|d| d.code == "E-PARSE-LEGACY-UNSAFE"),
        "expected E-PARSE-LEGACY-UNSAFE, got: {d_legacy:#?}"
    );
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "legacy.zil", legacy);
    let fixed = zil_syntax::fix::migrate_15_to_20(&unit).expect("migrate legacy unsafe");
    assert!(fixed.contains("trust { p.* }"), "fixed:\n{fixed}");
    assert!(!fixed.contains("unsafe"), "fixed:\n{fixed}");
    // Idempotent second run
    let unit2 = SourceUnit::new(FileId(0), ModuleId(0), "legacy.zil", fixed.clone());
    let fixed2 = zil_syntax::fix::migrate_15_to_20(&unit2).expect("idempotent migrate");
    assert_eq!(fixed, fixed2);

    // 2. `trust impl` rejected
    let d_timpl = check_rejected(
        &dir,
        "trust_impl",
        "struct S { x: i32 } trust impl Send for S {} fn main() -> i32 { 0 }",
    );
    assert!(
        d_timpl
            .iter()
            .any(|d| d.code == "E-PARSE-TRUST-IMPL-UNSUPPORTED"),
        "expected E-PARSE-TRUST-IMPL-UNSUPPORTED, got: {d_timpl:#?}"
    );

    // 3. `with trust` function body STILL requires explicit `trust { ... }` for raw deref
    let d_body = check_rejected(
        &dir,
        "with_trust_body_needs_block",
        "fn bad(p: i32^&) -> i32 with trust { p.* } fn main() -> i32 { 0 }",
    );
    assert!(
        d_body.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_body:#?}"
    );

    // 4. Calling `with trust` function outside `trust { ... }` rejected
    let d_call = check_rejected(
        &dir,
        "call_with_trust_outside",
        "fn danger() -> i32 with trust { 1 } fn main() -> i32 { danger() }",
    );
    assert!(
        d_call.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_call:#?}"
    );

    // 5. Outer `trust { ... }` does NOT authorize nested closure
    let d_closure = check_rejected(
        &dir,
        "trust_no_auth_closure",
        "fn main() -> i32 { let x = 1; let p = x.^&; trust { let f = () => p.*; f() } }",
    );
    assert!(
        d_closure.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_closure:#?}"
    );

    // 6. Outer `trust { ... }` does NOT authorize `go` task body
    let d_go = check_rejected(
        &dir,
        "trust_no_auth_go",
        "fn danger() -> i32 with trust { 1 } fn main() -> i32 { trust { let t = go { danger() }; t.wait() } }",
    );
    assert!(
        d_go.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_go:#?}"
    );

    // 7. Writing through read-only raw pointer `x.^&` rejected even inside `trust`
    let d_ro = check_rejected(
        &dir,
        "readonly_raw_write",
        "fn main() -> i32 { var x = 1; let p = x.^&; trust { p.* = 2; } x }",
    );
    assert!(
        d_ro.iter().any(|d| d.code == "E-ASSIGN-IMMUTABLE"),
        "expected E-ASSIGN-IMMUTABLE, got: {d_ro:#?}"
    );

    // 8. Cannot erase `with trust` via function pointer assignment
    let d_fp = check_rejected(
        &dir,
        "erase_trust_fn_ptr",
        "fn danger(x: i32) -> i32 with trust { x } fn main() -> i32 { let f: fn(i32) -> i32 = danger; f(1) }",
    );
    assert!(
        d_fp.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d_fp:#?}"
    );

    // 9. Cannot erase `with trust` via generic `Fn^` bound
    let d_gen = check_rejected(
        &dir,
        "erase_trust_generic_fn",
        "fn danger(x: i32) -> i32 with trust { x } fn run<F: Fn^(i32) -> i32>(f: F) -> i32 { f(1) } fn main() -> i32 { run(danger) }",
    );
    assert!(
        !d_gen.is_empty(),
        "expected rejection passing with-trust fn to Fn^ bound"
    );

    // 10. Cannot erase `with trust` via `impl Trait for T`
    let d_tr = check_rejected(
        &dir,
        "erase_trust_trait_impl",
        "trait T { fn f(self: Self^) -> i32; } struct S { x: i32 } impl T for S { fn f(self: Self^) -> i32 with trust { .x } } fn main() -> i32 { 0 }",
    );
    assert!(
        d_tr.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d_tr:#?}"
    );

    // 11. Calling `with trust` trait method via `dyn Trait` outside `trust` rejected
    let d_dyn = check_rejected(
        &dir,
        "call_dyn_trust_outside",
        "trait T { fn f(self: Self^) -> i32 with trust; } struct S { x: i32 } impl T for S { fn f(self: Self^) -> i32 with trust { .x } } fn call(d: (dyn T)^) -> i32 { d.f() } fn main() -> i32 { 0 }",
    );
    assert!(
        d_dyn.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_dyn:#?}"
    );

    // 12. Cannot erase `with trust` via `c_callback`
    let d_ffi = check_rejected(
        &dir,
        "erase_trust_c_callback",
        "fn danger(x: i32) -> i32 with trust { x } fn main() -> i32 { let _ = c_callback(danger); 0 }",
    );
    assert!(
        d_ffi.iter().any(|d| d.code == "E-FFI-DECLARATION"),
        "expected E-FFI-DECLARATION, got: {d_ffi:#?}"
    );

    // 13. Ordinary `extern` still requires `trust { ... }`
    let d_ext = check_rejected(
        &dir,
        "plain_extern_requires_trust",
        "extern \"C\" fn abs(x: i32) -> i32; fn main() -> i32 { abs(-1) }",
    );
    assert!(
        d_ext.iter().any(|d| d.code == "E-FFI-UNSAFE"),
        "expected E-FFI-UNSAFE, got: {d_ext:#?}"
    );

    // 14. Return-position attachment: `factory_inner()` returns `fn() -> i32 with trust`,
    //     so calling the returned pointer outside `trust {}` MUST be rejected.
    let d_ret_inner = check_rejected(
        &dir,
        "return_inner_trust_call",
        "fn danger() -> i32 with trust { 1 } fn factory() -> (fn() -> i32 with trust) { danger } fn main() -> i32 { let f = factory(); f() }",
    );
    assert!(
        d_ret_inner.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_ret_inner:#?}"
    );

    // 15. Return-position attachment: `factory_outer() -> fn() -> i32 with trust` attaches
    //     `with trust` to `factory_outer`, so calling `factory_outer()` outside `trust` MUST be rejected.
    let d_ret_outer = check_rejected(
        &dir,
        "return_outer_trust_call",
        "fn safe_fn() -> i32 { 1 } fn factory() -> fn() -> i32 with trust { safe_fn } fn main() -> i32 { let f = factory(); f() }",
    );
    assert!(
        d_ret_outer.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED, got: {d_ret_outer:#?}"
    );

    // 16. Cannot pass non-`with sync` function to `fn(i32) -> i32 with sync`
    let d_sync = check_rejected(
        &dir,
        "non_sync_to_sync_fn_ptr",
        "fn normal(x: i32) -> i32 { x } fn take(f: fn(i32) -> i32 with sync) -> i32 { f(1) } fn main() -> i32 { take(normal) }",
    );
    assert!(
        d_sync.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH, got: {d_sync:#?}"
    );

    // 17. Printer roundtrip preserves `(fn() -> i32 with trust)` return parenthesization
    let src_rt =
        "fn f() -> (fn() -> i32 with trust) { g }\nfn h() -> fn() -> i32 with trust { k }\n";
    let u_rt = SourceUnit::new(FileId(0), ModuleId(0), "rt.zil", src_rt);
    let p1 = zil_syntax::parse(&u_rt);
    assert!(p1.is_ok(), "{:?}", p1.diagnostics);
    let printed = zil_syntax::print::print_module(&p1.module);
    let u_rt2 = SourceUnit::new(FileId(0), ModuleId(0), "rt.zil", printed.clone());
    let p2 = zil_syntax::parse(&u_rt2);
    assert!(
        p2.is_ok(),
        "printed:\n{printed}\ndiags:{:?}",
        p2.diagnostics
    );
    let mut m1 = p1.module;
    let mut m2 = p2.module;
    zil_syntax::print::strip_spans(&mut m1);
    zil_syntax::print::strip_spans(&mut m2);
    assert_eq!(m1, m2, "roundtrip AST mismatch!\nprinted:\n{printed}");

    // 18. Cross-package effective signature detects gaining `with trust`
    let old_mod = SourceUnit::new(
        FileId(1),
        ModuleId(1),
        "api.zil",
        "pub fn op(x: i32) -> i32 { x }",
    );
    let new_mod = SourceUnit::new(
        FileId(1),
        ModuleId(1),
        "api.zil",
        "pub fn op(x: i32) -> i32 with trust { x }",
    );
    let old_ast = zil_syntax::parse(&old_mod).module;
    let new_ast = zil_syntax::parse(&new_mod).module;
    let old_sig = zil_typeck::extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "api".to_string(),
            ast: &old_ast,
            resolved_imports: None,
        }],
        0,
        &old_mod.text,
    )
    .expect("old effective sig");
    let new_sig = zil_typeck::extract_effective_signature(
        &[zil_typeck::ModuleInput {
            path: "api".to_string(),
            ast: &new_ast,
            resolved_imports: None,
        }],
        0,
        &new_mod.text,
    )
    .expect("new effective sig");
    assert_ne!(old_sig.fingerprint(), new_sig.fingerprint());
    let breaks = zil_typeck::check_effective_sig_compat(&old_sig, &new_sig);
    assert!(
        breaks.iter().any(|b| matches!(
            b,
            zil_typeck::EffectiveSigBreak::GainedObligation {
                obligation: "with trust",
                ..
            }
        )),
        "expected GainedObligation(with trust), got: {breaks:#?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trust_contract_static_dispatch_task_reserve_go_and_linear_regressions() {
    let dir = temp_dir("trust_audit_regressions");

    // 1. Static trait dispatch `S.f(s^)` without `trust {}` MUST be rejected.
    let d_static = check_rejected(
        &dir,
        "neg_static_trait_trust",
        r#"
trait Danger {
    fn f(self^) -> i32 with trust;
}
struct S { v: i32, }
impl Danger for S {
    fn f(self^) -> i32 with trust => self.v;
}
fn main() -> i32 {
    let s = S { v: 42 };
    S.f(s^)
}
"#,
    );
    assert!(
        d_static.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED on static trait dispatch, got: {d_static:#?}"
    );

    // 2. Generic static trait dispatch `T.f(x^)` without `trust {}` MUST be rejected.
    let d_gen_static = check_rejected(
        &dir,
        "neg_generic_static_trait_trust",
        r#"
trait Danger {
    fn f(self^) -> i32 with trust;
}
fn run<T: Danger>(x: T^) -> i32 => T.f(x);
fn main() -> i32 => 0;
"#,
    );
    assert!(
        d_gen_static.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED on generic static trait dispatch, got: {d_gen_static:#?}"
    );

    // 3. Authorized `trust { S.f(s^) }` succeeds and runs to 42.
    let ok_static = r#"
trait Danger {
    fn f(self^) -> i32 with trust;
}
struct S { v: i32, }
impl Danger for S {
    fn f(self^) -> i32 with trust => self.v;
}
fn main() -> i32 {
    let s = S { v: 42 };
    trust { S.f(s^) }
}
"#;
    assert_eq!(build_and_run(&dir, "pos_static_trait_trust", ok_static), 42);

    // 4. `task.try_reserve(compute)` MUST reject `with trust` function outside `trust {}`.
    let d_reserve = check_rejected(
        &dir,
        "neg_task_try_reserve_trust",
        r#"
fn compute(a: i32, b: i32) -> i32 with trust => a + b;
fn main() -> i32 {
    if let Some(res) = task.try_reserve(compute) {
        let t = res.start(40, 2);
        return t.wait();
    }
    0
}
"#,
    );
    assert!(
        d_reserve.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED on task.try_reserve, got: {d_reserve:#?}"
    );

    // 5. Outer `trust { go danger() }` MUST NOT authorize the spawned task body.
    let d_go = check_rejected(
        &dir,
        "neg_go_does_not_inherit_trust",
        r#"
fn danger() -> i32 with trust => 42;
fn main() -> i32 {
    trust {
        let t = go danger();
        t.wait()
    }
}
"#,
    );
    assert!(
        d_go.iter().any(|d| d.code == "E-UNSAFE-REQUIRED"),
        "expected E-UNSAFE-REQUIRED on go danger(), got: {d_go:#?}"
    );

    // 6. `impl Linear` `abandon` cannot require `with trust`.
    let d_linear = check_rejected(
        &dir,
        "neg_linear_abandon_with_trust",
        r#"
struct Ticket { n: i32, }
impl Linear for Ticket {
    fn abandon(self: Self) with trust {}
}
fn main() -> i32 => 0;
"#,
    );
    assert!(
        d_linear.iter().any(|d| d.code == "E-TYPE-MISMATCH"),
        "expected E-TYPE-MISMATCH on Linear abandon with trust, got: {d_linear:#?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_parent_task_trust_arguments_and_spawned_callee_boundary_regressions() {
    let dir = temp_dir("go_parent_trust_audit");

    // 1. Parent-evaluated arguments in `trust { go work(input()) }` inherit parent trust,
    //    both for direct functions and safe trait methods.
    let ok_parent = r#"
trait SafeRun {
    fn run(n: i32) -> i32;
}
struct Worker {}
impl SafeRun for Worker {
    fn run(n: i32) -> i32 => n;
}
fn input() -> i32 with trust => 21;
fn work(n: i32) -> i32 => n;
fn main() -> i32 {
    trust {
        let t1 = go work(input());
        let t2 = go Worker.run(input());
        t1.wait() + t2.wait()
    }
}
"#;
    assert_eq!(
        build_and_run(&dir, "pos_go_parent_trust_args", ok_parent),
        42
    );

    // 2. Spawning trust-requiring callees (fn, extern, fnptr, trait method, or block body)
    //    inside an outer `trust { ... }` MUST still be rejected.
    let neg_cases: &[(&str, &str, &str)] = &[
        (
            "neg_go_block_body",
            "fn danger() -> i32 with trust => 42;\nfn main() -> i32 { trust { let t = go { danger() }; t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
        (
            "neg_go_untrusted_extern",
            "extern \"C\" fn abs(x: i32) -> i32;\nfn input() -> i32 with trust => -42;\nfn main() -> i32 { trust { let t = go abs(input()); t.wait() } }\n",
            "E-FFI-UNSAFE",
        ),
        (
            "neg_go_trust_fnptr",
            "fn danger(n: i32) -> i32 with trust => n;\nfn input() -> i32 with trust => 42;\nfn main() -> i32 { let f: fn(i32) -> i32 with trust = danger; trust { let t = go f(input()); t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
        (
            "neg_go_trust_trait_method",
            "trait Bad { fn bad(n: i32) -> i32 with trust; }\nstruct S {}\nimpl Bad for S { fn bad(n: i32) -> i32 with trust => n; }\nfn input() -> i32 with trust => 42;\nfn main() -> i32 { trust { let t = go S.bad(input()); t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
        (
            "neg_field_default_missing_trust",
            "extern \"C\" fn abs(v: i32) -> i32;\nstruct S { n: i32 = abs(-42), }\nfn main() -> i32 { let s = S {}; s.n }\n",
            "E-FFI-UNSAFE",
        ),
    ];
    for &(tag, src, code) in neg_cases {
        let diags = check_rejected(&dir, tag, src);
        assert!(
            diags.iter().any(|d| d.code == code),
            "{tag}: expected {code}, got {diags:#?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_pre_desugar_parent_child_boundary_regressions() {
    let dir = temp_dir("go_pre_desugar_boundary_audit");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_go_paren_trust_arg",
            r#"
fn input() -> i32 with trust => 42;
fn work(x: i32) -> i32 => x;
fn main() -> i32 {
    trust {
        let t = go (work(input()));
        t.wait()
    }
}
"#,
            42,
        ),
        (
            "pos_go_paren_early_return_targets_parent",
            r#"
fn work(x: i32) -> i32 => x;
fn run_paren(flag: bool) -> i32 {
    let t = go (work({ if flag { return 42; } 7 }));
    t.wait() + 1
}
fn run_paren_fn(flag: bool) -> i32 {
    let t = go (work)({ if flag { return 42; } 7 });
    t.wait() + 1
}
fn main() -> i32 {
    if run_paren(true) == 42 && run_paren_fn(true) == 42 { 42 } else { 1 }
}
"#,
            42,
        ),
        (
            "pos_go_ctor_propagate_and_mut_borrow",
            r#"
struct Err {}
fn inner() -> i32!Err => .err(Err {});
fn run_ctor() -> i32?!Err {
    let t = go Some(inner()!);
    t.wait()
}
fn bump(p: i32~) -> i32 { p.* += 1; p.* }
fn run_mut_ctor() -> i32 {
    var x = 7;
    let t = go Some(bump(x~));
    t.wait() ?? 0
}
fn main() -> i32 {
    let r_err = run_ctor() match { .err(_) => 42, .ok(_) => 0 };
    if r_err == 42 && run_mut_ctor() == 8 { 42 } else { 1 }
}
"#,
            42,
        ),
        (
            "pos_go_numeric_cast_early_return",
            r#"
fn run(flag: bool) -> i32 {
    let t = go i64({ if flag { return 42; } 7 });
    t.wait():>i32 + 1
}
fn main() -> i32 => run(true);
"#,
            42,
        ),
        (
            "pos_go_builtin_len_map_and_unwrap_or",
            r#"
fn make_arr() -> [i32; 2] with trust => [10, 20];
fn make_opt() -> i32? with trust => Some(42);
fn make_val() -> i32 with trust => 41;
fn run_unwrap_ret(flag: bool) -> i32 {
    let x: i32? = None;
    let t = go x.unwrap_or({ if flag { return 42; } 7i32 });
    t.wait() + 1
}
fn main() -> i32 {
    let r_len = trust { (go make_arr().len()).wait():>i32 };
    let r_map = trust { (go make_opt().map(x => x)).wait() ?? 0 };
    let r_unw = trust {
        let x: i32? = None;
        (go x.unwrap_or(make_val())).wait() + 1
    };
    if r_len == 2 && r_map == 42 && r_unw == 42 && run_unwrap_ret(true) == 42 {
        42
    } else {
        1
    }
}
"#,
            42,
        ),
        (
            "pos_go_instance_factory_and_dyn_safe",
            r#"
fn input() -> i32 with trust => 42;
trait Worker { fn run(self^, x: i32) -> i32; }
struct S {}
impl S { fn run_inherent(self^, x: i32) -> i32 => x; }
impl Worker for S { fn run(self^, x: i32) -> i32 => x; }
fn work(x: i32) -> i32 => x;
fn make_fn() -> fn(i32) -> i32 => work;
fn main() -> i32 {
    let s = S {};
    let d: dyn Worker^ = s^;
    let a = trust { (go s.run_inherent(input())).wait() };
    let b = trust { (go make_fn()(input())).wait() };
    let c = trust { (go d.run(input())).wait() };
    if a == 42 && b == 42 && c == 42 { 42 } else { 1 }
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run(&dir, tag, src), want, "case {tag}");
    }

    let neg_cases: &[(&str, &str, &str)] = &[
        (
            "neg_go_instance_method_trust",
            "fn input() -> i32 with trust => 42;\nstruct S {}\nimpl S { fn run(self^, x: i32) -> i32 with trust => x; }\nfn main() -> i32 { let s = S {}; trust { let t = go s.run(input()); t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
        (
            "neg_go_factory_fn_trust",
            "fn input() -> i32 with trust => 42;\nfn work(x: i32) -> i32 with trust => x;\nfn make_fn() -> (fn(i32) -> i32 with trust) => work;\nfn main() -> i32 { trust { let t = go make_fn()(input()); t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
        (
            "neg_go_dyn_method_trust",
            "fn input() -> i32 with trust => 42;\ntrait W { fn run(self^, x: i32) -> i32 with trust; }\nstruct S {}\nimpl W for S { fn run(self^, x: i32) -> i32 with trust => x; }\nfn main() -> i32 { let s = S {}; let d: dyn W^ = s^; trust { let t = go d.run(input()); t.wait() } }\n",
            "E-UNSAFE-REQUIRED",
        ),
    ];
    for &(tag, src, code) in neg_cases {
        let diags = check_rejected(&dir, tag, src);
        assert!(
            diags.iter().any(|d| d.code == code),
            "{tag}: expected {code}, got {diags:#?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_reborrow_hoisting_and_diverging_parent_arg_regressions() {
    let dir = temp_dir("go_reborrow_and_diverging");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_go_reborrow_direct_read_generic_method_and_consecutive",
            r#"
struct Boxed { v: i32, }
impl Boxed {
    fn bump(self~) -> i32 { self.v += 1; self.v }
    fn get(self^) -> i32 { self.v }
}
fn bump(x: i32~) -> i32 { x += 1; x.* }
fn read(x: i32^) -> i32 { x.* }
fn fwd_mut<T>(x: T~, f: fn(T~) -> i32) -> i32 { f(x) }
fn fwd_any<T>(f: fn(T) -> i32, x: T) -> i32 { f(x) }
fn helper(p: i32~) -> i32 { let t = go bump(p); _ = t.wait(); p.* }
fn make_adder(k: i32) -> #Fn~(i32) -> i32 { var n = k; move (x: i32) -> i32 => { n += x; n } }
fn main() -> i32 {
    var x = 40;
    let p = x~;
    let t1 = go bump(p);
    _ = t1.wait();
    let t2 = go bump(p);
    _ = t2.wait();
    let t3 = go read(p);
    let r3 = t3.wait();
    let t4 = go fwd_mut(p, bump);
    _ = t4.wait();
    let t5 = go fwd_any(bump, p);
    _ = t5.wait();
    let r_param = helper(p);

    var b = Boxed { v: 40 };
    let bp = b~;
    let tb1 = go bp.bump();
    _ = tb1.wait();
    let tb2 = go bp.get();
    let rb2 = tb2.wait();
    _ = bp.bump();

    var c = make_adder(40);
    let cp = c~;
    let tc = go cp(1);
    _ = tc.wait();
    let rc = cp(1);

    if p.* == 45 && r3 == 42 && r_param == 45 && rb2 == 41 && bp.get() == 42 && rc == 42 {
        42
    } else {
        0
    }
}
"#,
            42,
        ),
        (
            "pos_go_diverging_return_if_break_and_drop_cleanup",
            r#"
struct Guard { log: Cell<i32>^, digit: i32, }
impl Drop for Guard {
    fn drop(self~) { self.log.set(self.log.get() * 10 + self.digit); }
}
struct S { n: i32, }
impl S { fn run(self~, x: i32) -> i32 { self.n + x } }
fn work(x: i32) -> i32 { x }
fn work_guard(g: Guard, x: i32) -> i32 { _ = g; x }
fn ret_direct() -> i32 { let t = go work({ return 42; }); t.wait() }
fn ret_both_branches(flag: bool) -> i32 {
    let t = go work({ if flag { return 42; } else { return 7; } });
    t.wait()
}
fn break_labeled() -> i32 {
    a: {
        let t = go work({ break :a 42; });
        t.wait()
    }
}
fn ret_with_guard_cleanup(log: Cell<i32>^) -> i32 {
    let outer = Guard { log: log, digit: 2 };
    let t = go work_guard(Guard { log: log, digit: 1 }, { return 42; });
    _ = outer;
    t.wait()
}
fn ret_with_receiver() -> i32 {
    var s = S { n: 42 };
    let t = go s.run({ return s.n; });
    t.wait()
}
fn main() -> i32 {
    let log = Cell.<i32>.new(0);
    let r1 = ret_direct();
    let r2 = ret_both_branches(true);
    let r3 = break_labeled();
    let r4 = ret_with_guard_cleanup(log^);
    let r5 = ret_with_receiver();
    if r1 == 42 && r2 == 42 && r3 == 42 && r4 == 42 && r5 == 42 && log.get() == 12 {
        42
    } else {
        0
    }
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run(&dir, tag, src), want, "case {tag}");
    }

    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_go_access_before_wait",
            "fn bump(x: i32~) -> i32 { x += 1; x.* }\nfn main() -> i32 { var x = 41; let p = x~; let t = go bump(p); let v = p.*; t.wait() + v }\n",
        ),
        (
            "neg_go_retained_ref_conflict",
            "fn pass(x: i32~) -> i32~ { x += 1; x }\nfn main() -> i32 { var x = 41; let p = x~; let t = go pass(p); let q = t.wait(); let v = p.*; q.* + v }\n",
        ),
    ];
    for &(tag, src) in neg_cases {
        let diags = check_rejected(&dir, tag, src);
        assert!(
            diags.iter().any(|d| d.code == "E-SAFETY-SOLVE"),
            "{tag}: expected E-SAFETY-SOLVE, got {diags:#?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_shared_deref_hoisting_len_and_pool_wait_recovery_regressions() {
    let dir = temp_dir("go_shared_deref_and_pool_wait");

    let pos_cases: &[(&str, &str, i32)] = &[
        (
            "pos_go_array_and_slice_len_reborrow",
            r#"
fn main() -> i32 {
    var arr = [1, 2];
    let pa = arr~;
    let ta = go pa.len();
    let na = ta.wait();
    pa[0usize] = 40;

    var buf = [10, 20, 30];
    var sl = buf[0usize..2usize]~;
    let ps = sl~;
    let ts = go ps.len();
    let ns = ts.wait();
    ps[0usize] = 40;

    if na == 2 && ns == 2 && pa[0usize] == 40 && ps[0usize] == 40 {
        42
    } else {
        0
    }
}
"#,
            42,
        ),
        (
            "pos_go_noncopy_array_len_reborrow",
            r#"
struct Guard { v: i32, }
impl Drop for Guard { fn drop(self~) {} }
fn main() -> i32 {
    var arr = [Guard { v: 1 }, Guard { v: 2 }];
    let p = arr~;
    let t = go p.len();
    let n = t.wait();
    p[0usize].v = 40;
    p[0usize].v + n:>i32
}
"#,
            42,
        ),
        (
            "pos_go_pool_put_wait_recovers_parent_ref",
            r#"
fn main() -> i32 {
    var x = Pool.<i32>.new();
    let p = x~;
    _ = {
        let t = go p.put(42);
        _ = t.wait();
    };
    let n1 = p.len():>i32;
    let t2 = go p.put(99);
    _ = t2.wait();
    let n2 = p.len():>i32;
    if n1 == 1 && n2 == 2 { 42 } else { 0 }
}
"#,
            42,
        ),
        (
            "pos_go_pool_key_roundtrip",
            r#"
fn main() -> i32 {
    var x = Pool.<i32>.new();
    let p = x~;
    let t = go p.put(40);
    let u = t;
    let k = u.wait();
    let update = go p.get_mut(k);
    let slot = update.wait() ?? return 0;
    slot.* += 2;
    let read = go p.get(k);
    if (read.wait() ?? return 0).* != 42 { return 1; }
    let take = go p.remove(k);
    take.wait() ?? 0
}
"#,
            42,
        ),
        (
            "pos_go_pool_same_origin_join",
            r#"
fn main() -> i32 {
    var x = Pool.<i32>.new();
    let k = if x.len() == 0 { let a = go x.put(42); a.wait() }
        else { let b = go x.put(1); b.wait() };
    x.remove(k) ?? 0
}
"#,
            42,
        ),
        (
            "pos_go_option_and_error_union_readonly_queries",
            r#"
struct Err { c: i32, }
fn main() -> i32 {
    var o: i32? = Some(10);
    let po = o~;
    let to1 = go po.is_some();
    let b1 = to1.wait();
    let to2 = go po.unwrap_or(0);
    let v1 = to2.wait();
    po.* = Some(42);

    var r: i32!Err = 20;
    let pr = r~;
    let tr = go pr.is_ok();
    let b2 = tr.wait();
    pr.* = 30;

    if b1 && v1 == 10 && b2 && (po.* ?? 0) == 42 { 42 } else { 0 }
}
"#,
            42,
        ),
    ];
    for &(tag, src, want) in pos_cases {
        assert_eq!(build_and_run(&dir, tag, src), want, "case {tag}");
    }

    let neg_cases: &[(&str, &str)] = &[
        (
            "neg_go_array_len_mutate_before_wait",
            r#"
fn main() -> i32 {
    var arr = [1, 2];
    let p = arr~;
    let t = go p.len();
    p[0usize] = 99;
    t.wait():>i32
}
"#,
        ),
        (
            "neg_go_pool_access_before_wait",
            r#"
fn main() -> i32 {
    var x = Pool.<i32>.new();
    let p = x~;
    let t = go p.put(42);
    let n = p.len():>i32;
    _ = t.wait();
    n
}
"#,
        ),
        (
            "neg_go_pool_key_foreign_capture",
            "fn main()->i32 { var a=Pool.<i32>.new(); var b=Pool.<i32>.new(); let k=a.put(42); let t=go b.remove(k); t.wait() ?? 0 }",
        ),
        (
            "neg_go_pool_key_foreign_result",
            "fn main()->i32 { var a=Pool.<i32>.new(); var b=Pool.<i32>.new(); let t=go a.put(42); b.remove(t.wait()) ?? 0 }",
        ),
        (
            "neg_go_pool_key_replaced_owner",
            "fn main()->i32 { var a=Pool.<i32>.new(); let p=a~; let t=go p.put(42); let k=t.wait(); p.*=Pool.<i32>.new(); p.remove(k) ?? 0 }",
        ),
        (
            "neg_go_pool_key_ambiguous_join",
            "fn main()->i32 { var x=Pool.<i32>.new(); var y=Pool.<i32>.new(); let k=if x.len()==0 {let a=go y.put(42);a.wait()} else {let b=go x.put(1);b.wait()}; x.remove(k) ?? 0 }",
        ),
        (
            "neg_go_pool_get_live_ref_blocks_mut_access",
            r#"
fn main() -> i32 {
    var x = Pool.<i32>.new();
    let k = x.put(42);
    let p = x~;
    let t = go p.get(k);
    let r = t.wait();
    _ = p.put(99);
    r match { Some(v) => v.*, None => 0 }
}
"#,
        ),
    ];
    for &(tag, src) in neg_cases {
        let diags = check_rejected(&dir, tag, src);
        assert!(
            diags.iter().any(|d| d.code == "E-SAFETY-SOLVE"),
            "{tag}: expected E-SAFETY-SOLVE, got {diags:#?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
