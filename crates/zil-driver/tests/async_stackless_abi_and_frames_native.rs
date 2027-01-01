//! Dual-backend native acceptance, ABI verification, and negative safety tests
//! for stackless async suspension, effective signatures, `sync` blocks,
//! `with sync` contracts, `SyncOnly` cross-suspend checks, and stable frames
//! (`zil_async.md §3.1–§3.3, §10.1–§10.2`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_typeck::{
    EffectiveModuleSignature, EffectiveSigBreak, ModuleInput, check_effective_sig_compat,
    extract_effective_signature,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-abi-{name}-{}", std::process::id()));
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

fn emit_and_check_structured_ir(label: &str, src: &str, requested_units: usize) -> Vec<String> {
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
    let units = zil_backend_llvm::emit_verified_body_units(&verified, true, requested_units)
        .unwrap_or_else(|e| panic!("emit_verified_body_units failed for {label}: {e:?}"));
    let triple = zil_base::TargetProfile::host_llvm().triple;
    for (ui, ir) in units.iter().enumerate() {
        zil_backend_llvm::build_structured_module(ir, &triple, &format!("test-fp-{ui}"))
            .unwrap_or_else(|e| {
                panic!("build_structured_module failed for {label} unit {ui}: {e:?}\n{ir}")
            });
    }
    units
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) -> String {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let units = emit_and_check_structured_ir(label, src, 1);
    let _multi_units = emit_and_check_structured_ir(label, src, 2);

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
            "{label} ({cfg_label}) failed to build: {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .expect("execute binary");
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) unexpected exit code"
        );
    }
    units.into_iter().next().unwrap_or_default()
}

fn assert_rejected(label: &str, src: &str, expected_substr: &str) {
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src);
    let err_msg = match lowered {
        Err(diags) => format!("{diags:?}"),
        Ok(low) => match zil_solve::solve_module(&low.module, zil_solve::Budget { steps: 300_000 })
        {
            Err(errs) => format!("{errs:?}"),
            Ok(cert) => match zil_check::check_module(
                low.module,
                &cert,
                zil_check::CheckBudget { steps: 300_000 },
            ) {
                Err(e) => format!("{e:?}"),
                Ok(_) => panic!("expected {label} to be rejected, but it passed check_module"),
            },
        },
    };
    assert!(
        err_msg.contains(expected_substr),
        "{label}: expected error containing `{expected_substr}`, got: {err_msg}"
    );
}

fn extract_sig_from_source(name: &str, src: &str) -> EffectiveModuleSignature {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), name, src);
    let parsed = zil_syntax::parse(&unit);
    assert!(
        parsed.diagnostics.is_empty(),
        "parse {name}: {:?}",
        parsed.diagnostics
    );
    let inputs = [ModuleInput {
        path: name.to_owned(),
        ast: &parsed.module,
        resolved_imports: None,
    }];
    extract_effective_signature(&inputs, 0, src).unwrap_or_else(|d| panic!("extract {name}: {d:?}"))
}

#[test]
fn yield_now_nested_3_level_chain_and_loop_native() {
    let dir = temp_dir("nested_chain");
    let src = r#"
fn leaf(x: i64) -> i64 {
    yield_now();
    let y = x + 3;
    yield_now();
    return y;
}

fn mid(n: i64) -> i64 {
    var sum: i64 = 0;
    var i: i64 = 0;
    while i < n {
        sum = sum + leaf(i);
        yield_now();
        i = i + 1;
    }
    return sum;
}

fn outer() -> i64 {
    let a = mid(4);
    yield_now();
    let b = leaf(10);
    return a + b;
}

fn main() -> i32 {
    yield_now();
    let total = outer();
    // mid(4) = (0+3) + (1+3) + (2+3) + (3+3) = 18; leaf(10) = 13; total = 31
    return i32(total);
}
"#;
    let ir = run_dual_native(&dir, "nested_chain", src, 31);
    assert!(
        ir.contains("@__zil_frame_new___zil_fn_leaf")
            && ir.contains("@__zil_frame_poll___zil_fn_leaf")
            && ir.contains("@__zil_frame_drop___zil_fn_leaf"),
        "suspending leaf must use 3-function stackless resumable ABI"
    );
    assert!(
        ir.contains("@__zil_frame_poll___zil_fn_main"),
        "suspending root main must use stackless resumable ABI trampoline"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stable_frame_address_preserved_across_suspend_points_native() {
    let dir = temp_dir("stable_frame");
    let src = r#"
fn bump_async(p: i64~) {
    yield_now();
    p.* = p.* + 15;
    yield_now();
}

fn main() -> i32 {
    var x: i64 = 10;
    let a0 = x.^&.addr();
    yield_now();
    let a1 = x.^&.addr();
    if a0 != a1 {
        return 1;
    }
    if true {
        let r: i64~ = x~;
        yield_now();
        r.* = r.* + 7;
        yield_now();
        bump_async(r);
    }
    let a2 = x.^&.addr();
    if a0 != a2 {
        return 2;
    }
    // 10 + 7 + 15 = 32
    return i32(x);
}
"#;
    run_dual_native(&dir, "stable_frame", src, 32);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn direct_abi_zero_frame_overhead_and_sync_block_native() {
    let dir = temp_dir("direct_abi");
    let src = r#"
fn pure_add(a: i64, b: i64) -> i64 with sync {
    return a + b;
}

fn pure_mul(a: i64, b: i64) -> i64 {
    return a * b;
}

fn async_driver(x: i64) -> i64 {
    let v1 = sync {
        let s = pure_add(x, 4);
        pure_mul(s, 3)
    };
    yield_now();
    let v2 = sync {
        pure_add(v1, 5)
    };
    return v2;
}

fn main() -> i32 {
    // ((7 + 4) * 3) + 5 = 38
    return i32(async_driver(7));
}
"#;
    let ir = run_dual_native(&dir, "direct_abi", src, 38);
    // §10.2: non-suspending functions MUST keep direct LLVM ABI with zero frame functions!
    assert!(
        ir.contains("define internal i64 @__zil_fn_pure_add("),
        "pure_add (`with sync`) must keep direct LLVM ABI"
    );
    assert!(
        ir.contains("define internal i64 @__zil_fn_pure_mul("),
        "pure_mul (non-suspending) must keep direct LLVM ABI"
    );
    assert!(
        !ir.contains("__zil_frame_new___zil_fn_pure_add")
            && !ir.contains("__zil_frame_new___zil_fn_pure_mul"),
        "non-suspending functions must never emit stackless frame symbols"
    );
    assert!(
        ir.contains("@__zil_frame_poll___zil_fn_async_driver"),
        "async_driver must emit stackless resumable frame"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn suspending_main_returning_error_union_native() {
    let dir = temp_dir("error_union_main");
    let src_ok = r#"
fn step(x: i32) -> i32!i32 {
    yield_now();
    if x < 0 {
        return .err(1);
    }
    yield_now();
    return .ok(x + 20);
}

fn main() -> i32!i32 {
    let v = step(22)!;
    yield_now();
    return .ok(v);
}
"#;
    run_dual_native(&dir, "eu_ok", src_ok, 42);

    let src_err = r#"
fn step(x: i32) -> i32!i32 {
    yield_now();
    if x < 0 {
        return .err(9);
    }
    return .ok(x);
}

fn main() -> i32!i32 {
    let v = step(-1)!;
    return .ok(v);
}
"#;
    // ErrorUnion `.err` from main returns exit code 1.
    run_dual_native(&dir, "eu_err", src_err, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sync_only_mutex_guard_unlocked_before_yield_now_accepted_native() {
    let dir = temp_dir("mutex_ok");
    let src = r#"
fn main() -> i32 {
    mutex_create(10) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            yield_now();
            var g2 = mutex_lock(m^);
            let p2 = mutex_value(g2~);
            p2.* = v + 17;
            let out = p2.*;
            mutex_unlock(g2);
            return i32(out);
        }
        .err(_) => return 1,
    };
}
"#;
    run_dual_native(&dir, "mutex_ok", src, 27);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn effective_sig_detects_gained_may_suspend_from_yield_now() {
    let old_src = r#"
fn helper(x: i64) -> i64 {
    return x + 1;
}

pub fn api(x: i64) -> i64 {
    return helper(x);
}
"#;
    let new_src = r#"
fn helper(x: i64) -> i64 {
    yield_now();
    return x + 1;
}

pub fn api(x: i64) -> i64 {
    return helper(x);
}
"#;
    let old_sig = extract_sig_from_source("pkg", old_src);
    let new_sig = extract_sig_from_source("pkg", new_src);
    assert!(!old_sig.functions["api"].may_suspend);
    assert!(new_sig.functions["api"].may_suspend);
    let breaks = check_effective_sig_compat(&old_sig, &new_sig);
    assert!(
        breaks
            .iter()
            .any(|b| matches!(b, EffectiveSigBreak::GainedMaySuspend { item } if item == "api")),
        "adding yield_now to private transitive helper must report GainedMaySuspend on pub api, got: {breaks:?}"
    );
}

#[test]
fn yield_now_inside_sync_block_rejected() {
    // Direct yield_now inside sync { ... }
    let direct = r#"
fn main() -> i32 {
    sync {
        yield_now()
    }
    return 0;
}
"#;
    assert_rejected(
        "sync_direct",
        direct,
        "cannot suspend inside a `sync` block",
    );

    // Transitive call to suspending helper inside sync { ... }
    let transitive = r#"
fn susp() {
    yield_now();
}

fn main() -> i32 {
    sync {
        susp()
    }
    return 0;
}
"#;
    assert_rejected(
        "sync_transitive",
        transitive,
        "cannot suspend inside a `sync` block",
    );
}

#[test]
fn with_sync_fn_suspending_rejected() {
    let direct = r#"
fn bad() with sync {
    yield_now();
}

fn main() -> i32 {
    bad();
    return 0;
}
"#;
    assert_rejected("with_sync_direct", direct, "with sync");

    let transitive = r#"
fn susp() {
    yield_now();
}

fn bad() with sync {
    susp();
}

fn main() -> i32 {
    bad();
    return 0;
}
"#;
    assert_rejected("with_sync_transitive", transitive, "with sync");
}

#[test]
fn drop_impl_and_defer_suspending_rejected() {
    let drop_susp = r#"
struct Handle {
    id: i64,
}

impl Drop for Handle {
    fn drop(self~) {
        yield_now();
    }
}

fn main() -> i32 {
    let h = Handle { id: 1 };
    return 0;
}
"#;
    assert_rejected("drop_susp", drop_susp, "Drop");

    let defer_susp = r#"
fn susp() {
    yield_now();
}

fn main() -> i32 {
    defer {
        susp();
    }
    return 0;
}
"#;
    assert_rejected("defer_susp", defer_susp, "defer");
}

#[test]
fn sync_only_mutex_guard_held_across_yield_now_rejected() {
    let direct = r#"
fn main() -> i32 {
    mutex_create(10) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            yield_now();
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            return i32(v);
        }
        .err(_) => return 1,
    };
}
"#;
    assert_rejected("guard_across_yield_direct", direct, "SyncOnly");

    let wrapped = r#"
fn helper() {
    yield_now();
}

fn main() -> i32 {
    mutex_create(10) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            helper();
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            return i32(v);
        }
        .err(_) => return 1,
    };
}
"#;
    assert_rejected("guard_across_yield_transitive", wrapped, "SyncOnly");
}

#[test]
fn inline_child_frames_and_inline_select_zero_child_alloc_native() {
    let dir = temp_dir("inline_child_select");
    let src = r#"
fn leaf_inc(x: i64) -> i64 {
    yield_now();
    return x + 1;
}

fn mid_step(x: i64) -> i64 {
    let a = leaf_inc(x);
    return leaf_inc(a);
}

fn race_loop(n: i64) -> i64 {
    var acc: i64 = 0;
    var i: i64 = 0;
    while i < n {
        let v = select {
            w = mid_step(i) => w,
            w = leaf_inc(i + 100) => w,
        };
        acc = acc + v;
        i = i + 1;
    }
    return acc;
}

fn main() -> i32 {
    let t = go race_loop(5);
    let r = t.wait();
    // Arm 0 (`mid_step`) yields twice; Arm 1 (`leaf_inc`) yields once, so Arm 1 wins
    // on poll 2 with `(i + 100) + 1` while cancelling Arm 0 mid-chain: 101+102+103+104+105 = 515.
    if r == 515 {
        return 0;
    }
    return 1;
}
"#;
    let ir = run_dual_native(&dir, "inline_child_select", src, 0);
    // Named frame types & inline init protocol must be emitted.
    assert!(
        ir.contains("%__zil_frame___zil_fn_leaf_inc = type {"),
        "leaf_inc must define a named %__zil_frame_ struct"
    );
    assert!(
        ir.contains("%__zil_frame___zil_fn_mid_step = type {")
            && ir.contains("call void @__zil_frame_init___zil_fn_leaf_inc("),
        "mid_step must inline leaf_inc child frame via @__zil_frame_init_"
    );
    // Extract mid_step poll body and ensure zero heap frame_new calls inside it.
    let mid_poll_start = ir
        .find("define internal i32 @__zil_frame_poll___zil_fn_mid_step(")
        .expect("mid_step poll function must exist");
    let mid_poll_end = ir[mid_poll_start..]
        .find("\n}\n")
        .map(|off| mid_poll_start + off)
        .expect("mid_step poll closing brace");
    let mid_poll_body = &ir[mid_poll_start..mid_poll_end];
    assert!(
        !mid_poll_body.contains("@__zil_frame_new_"),
        "inlineable child calls inside mid_step must not call @__zil_frame_new_:\n{mid_poll_body}"
    );
    // Extract race_loop poll body and ensure SelectRace state + arms are inlined (no calloc).
    let race_poll_start = ir
        .find("define internal i32 @__zil_frame_poll___zil_fn_race_loop(")
        .expect("race_loop poll function must exist");
    let race_poll_end = ir[race_poll_start..]
        .find("\n}\n")
        .map(|off| race_poll_start + off)
        .expect("race_loop poll closing brace");
    let race_poll_body = &ir[race_poll_start..race_poll_end];
    assert!(
        !race_poll_body.contains("@calloc("),
        "SelectRace inside race_loop must embed its state inline without @calloc:\n{race_poll_body}"
    );
    assert!(
        !race_poll_body.contains("@__zil_frame_new_"),
        "SelectRace inlineable arms must not call @__zil_frame_new_:\n{race_poll_body}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recursive_and_mutually_recursive_suspending_fns_fallback_to_heap_native() {
    let dir = temp_dir("recursive_susp_fallback");
    let src = r#"
fn sum_down(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    yield_now();
    return n + sum_down(n - 1);
}

fn ping_even(n: i64) -> i64 {
    if n <= 0 {
        return 1;
    }
    yield_now();
    return pong_odd(n - 1) + 1;
}

fn pong_odd(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    yield_now();
    return ping_even(n - 1) + 2;
}

fn main() -> i32 {
    let a = sum_down(6);   // 21
    let b = ping_even(4);  // 4->pong(3)+1->ping(2)+3->pong(1)+4->ping(0)+6 = 7
    if a == 21 && b == 7 {
        return 0;
    }
    return 1;
}
"#;
    let ir = run_dual_native(&dir, "recursive_susp_fallback", src, 0);
    // Cyclic functions must fall back to heap @__zil_frame_new_ (never cyclic struct types).
    assert!(
        ir.contains("call ptr @__zil_frame_new___zil_fn_sum_down("),
        "self-recursive suspending fn must fall back to heap @__zil_frame_new_"
    );
    assert!(
        ir.contains("call ptr @__zil_frame_new___zil_fn_pong_odd(")
            && ir.contains("call ptr @__zil_frame_new___zil_fn_ping_even("),
        "mutually-recursive suspending fns must fall back to heap @__zil_frame_new_"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
