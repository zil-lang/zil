//! Dual-backend native execution and safety rejection tests for anonymous unions
//! containing region-parameterized scope pointers, borrows, nested containers,
//! and pool keys (`bool | S@u`, `bool | i64^u`, `A@u | B@v`, `A@u | B@u`,
//! `bool | Option<S@u>`, `bool | Key<@p>`).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-union-regions-{name}-{}", std::process::id()));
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

fn run_dual_native(label: &str, src: &str, expected_exit: i32) {
    let dir = temp_dir(label);
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    // Verify the standalone kernel pipeline (typeck -> solve -> independent zil-check -> backend IR).
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .unwrap_or_else(|e| {
            let names: Vec<_> = lowered
                .module
                .functions
                .iter()
                .enumerate()
                .map(|(i, f)| (i, f.name.as_str(), f.body.blocks.len()))
                .collect();
            panic!("solve failed for {label}: {e:?}\nfunctions: {names:?}")
        });
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .unwrap_or_else(|e| panic!("zil-check failed for {label}: {e:?}"));
    let ir = zil_backend_llvm::emit_verified_body(&verified, true)
        .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
    zil_backend_llvm::build_structured_module(
        &ir,
        &zil_base::TargetProfile::host_llvm().triple,
        "test-fp",
    )
    .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));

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
        assert_eq!(report.verification_runs, 1);
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "unexpected exit for {label} ({cfg_label}); stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn assert_safety_reject(label: &str, src: &str, require_solve_code: bool) {
    let dir = temp_dir(label);
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write negative source");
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
        !report.diagnostics.is_empty(),
        "expected diagnostics for SafeReject on {label}"
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} must not fail in Parse phase: {:?}",
        report.diagnostics
    );
    if require_solve_code {
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code.starts_with("E-SAFETY-")),
            "expected E-SAFETY-* diagnostic for {label}, got: {:?}",
            report.diagnostics
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn union_scope_ptr_generic_call_native() {
    let src = r#"
struct S { x: i64 }

fn accept<@u>(v: bool | S@u) -> i32 {
    v match {
        bool(b) => if b { 1 } else { 0 },
        S(p) => i32(p.*.x),
    }
}

fn roundtrip<@u>(v: S@u | bool) -> bool | S@u {
    return v;
}

pub fn main() -> i32 {
    s: {
        let a = accept.<@s>(true);
        let p = S { x: 41 }@s;
        let b = accept.<@s>(p);
        let rt = roundtrip.<@s>(p);
        let c = accept.<@s>(rt);
        if a + b == 42 && c == 41 {
            return 0;
        }
        return 1;
    }
}
"#;
    run_dual_native("union_scope_ptr_generic_call", src, 0);
}

#[test]
fn union_borrow_generic_call_native() {
    let src = r#"
fn accept_shared<@u>(v: bool | i64^u) -> i32 {
    v match {
        bool(b) => if b { 1 } else { 0 },
        i64(r) => i32(r.*),
    }
}

fn bump_if_mut<@u>(v: bool | i64~u) -> i32 {
    v match {
        bool(b) => if b { 2 } else { 0 },
        i64(r) => {
            r.* += 10;
            i32(r.*)
        }
    }
}

pub fn main() -> i32 {
    var x: i64 = 31;
    let a = accept_shared(true);
    let bumped = bump_if_mut(x~);
    let b = accept_shared(x^);
    let flag = bump_if_mut(true);
    if a == 1 && bumped == 41 && b == 41 && flag == 2 {
        return 0;
    }
    return 1;
}
"#;
    run_dual_native("union_borrow_generic_call", src, 0);
}

#[test]
fn union_multi_region_and_repeated_region_native() {
    let src = r#"
struct A { v: i64 }
struct B { w: i64 }

fn pick_two<@u, @v>(x: A@u | B@v) -> i32 {
    x match {
        A(a) => i32(a.*.v),
        B(b) => i32(b.*.w),
    }
}

fn forward_two<@x, @y>(v: B@y | A@x) -> i32 {
    return pick_two.<@x, @y>(v);
}

fn pick_same<@u>(x: A@u | B@u) -> i32 {
    x match {
        A(a) => i32(a.*.v),
        B(b) => i32(b.*.w),
    }
}

pub fn main() -> i32 {
    s: {
        t: {
            let a = A { v: 12 }@s;
            let b = B { w: 30 }@t;
            let b_same = B { w: 30 }@s;
            let r1 = pick_two.<@s, @t>(a);
            let r2 = pick_two.<@s, @t>(b);
            let r3 = forward_two.<@s, @t>(a);
            let r4 = forward_two.<@s, @t>(b);
            let r5 = pick_same.<@s>(a);
            let r6 = pick_same.<@s>(b_same);
            if r1 + r2 == 42 && r3 + r4 == 42 && r5 + r6 == 42 {
                return 0;
            }
            return 1;
        }
    }
}
"#;
    run_dual_native("union_multi_region_and_repeated", src, 0);
}

#[test]
fn union_nested_option_compact_and_subunion_widen_native() {
    let src = r#"
struct S { x: i64 }

struct @Compact: u32 {
    head: S@?,
}

fn read_opt<@u>(v: bool | Option<S@u>) -> i32 {
    v match {
        bool(b) => if b { 2 } else { 0 },
        Option(opt) => opt match {
            Option.Some(p) => i32(p.*.x),
            Option.None() => 5,
        },
    }
}

fn fail_narrow<@u>(v: bool | S@u) -> i32!(bool | S@u) {
    return .err(v);
}

fn widen<@u>(v: bool | S@u) -> i32!(bool | i32 | S@u) {
    let x = fail_narrow.<@u>(v)!;
    return x;
}

fn accept_compact<@u>(v: bool | S@u) -> i32 {
    v match {
        bool(b) => if b { 1 } else { 0 },
        S(p) => i32(p.*.x),
    }
}

pub fn main() -> i32 {
    s: {
        let p = S { x: 40 }@s;
        let a = read_opt.<@s>(true);
        let b = read_opt.<@s>(Option.Some(p));
        let none_opt: Option<S@s> = Option.None;
        let c = read_opt.<@s>(none_opt);
        let d = widen.<@s>(p) match {
            .ok(n) => n,
            .err(u) => u match {
                bool(_) => 0,
                i32(n) => n,
                S(q) => i32(q.*.x),
            },
        };

        var arena = Compact { head: Option.None };
        let cp = S { x: 41 }@arena;
        arena.head = Option.Some(cp);
        let e = accept_compact.<@arena>(cp);
        let f = accept_compact.<@arena>(true);

        if a + b == 42 && c == 5 && d == 40 && e + f == 42 {
            return 0;
        }
        return 1;
    }
}
"#;
    run_dual_native("union_nested_option_compact_widen", src, 0);
}

#[test]
fn union_pool_key_generic_call_native() {
    let src = r#"
fn lookup_or_flag<@p>(pool: Pool<i64>^p, v: bool | Key<@p>) -> i64 {
    v match {
        bool(b) => if b { 1 } else { 0 },
        Key(k) => pool.get(k) match {
            Option.Some(ptr) => ptr.*,
            Option.None() => 0,
        },
    }
}

pub fn main() -> i32 {
    var pool = Pool.<i64>.new();
    let k = pool.put(41);
    let a = lookup_or_flag(pool^, true);
    let b = lookup_or_flag(pool^, k);
    if a + b == 42 {
        return 0;
    }
    return 1;
}
"#;
    run_dual_native("union_pool_key_generic_call", src, 0);
}

#[test]
fn reject_union_unpacked_scope_ptr_escape() {
    let src = r#"
struct S { x: i64 }

fn unpack_or_none<@u>(v: bool | S@u) -> Option<S@u> {
    v match {
        bool(_) => Option.None,
        S(p) => Option.Some(p),
    }
}

pub fn main() -> i32 {
    var leaked: Option<S@> = Option.None;
    s: {
        let p = S { x: 42 }@s;
        leaked = unpack_or_none.<@s>(p);
    }
    leaked match {
        Option.Some(q) => i32(q.*.x),
        Option.None() => 0,
    }
}
"#;
    assert_safety_reject("reject_union_unpacked_scope_ptr_escape", src, true);
}

#[test]
fn reject_union_unpacked_borrow_escape() {
    let src = r#"
fn pass_ref<@u>(v: bool | i64^u) -> bool | i64^u {
    return v;
}

pub fn main() -> i32 {
    var escaped: bool | i64^ = false;
    {
        let local: i64 = 42;
        escaped = pass_ref(local^);
    }
    escaped match {
        bool(_) => 0,
        i64(r) => i32(r.*),
    }
}
"#;
    assert_safety_reject("reject_union_unpacked_borrow_escape", src, true);
}

#[test]
fn reject_union_cross_region_mismatch() {
    let src = r#"
struct S { x: i64 }

fn wrong_region<@u, @v>(v: bool | S@u) -> Option<S@v> {
    v match {
        bool(_) => Option.None,
        S(p) => Option.Some(p),
    }
}

pub fn main() -> i32 {
    s: {
        t: {
            let p = S { x: 42 }@s;
            let _ = wrong_region.<@s, @t>(p);
            return 0;
        }
    }
}
"#;
    assert_safety_reject("reject_union_cross_region_mismatch", src, false);
}

#[test]
fn reject_union_cross_pool_key_misuse() {
    let src = r#"
fn lookup_or_flag<@p>(pool: Pool<i64>^p, v: bool | Key<@p>) -> i64 {
    v match {
        bool(b) => if b { 1 } else { 0 },
        Key(k) => pool.get(k) match {
            Option.Some(ptr) => ptr.*,
            Option.None() => 0,
        },
    }
}

pub fn main() -> i32 {
    var p1 = Pool.<i64>.new();
    var p2 = Pool.<i64>.new();
    let k1 = p1.put(41);
    let v = lookup_or_flag(p2^, k1);
    return i32(v);
}
"#;
    assert_safety_reject("reject_union_cross_pool_key_misuse", src, true);
}
