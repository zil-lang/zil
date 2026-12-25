//! End-to-end verification for same-task `std.task.try_join` (`spec/async.md §5.2, §9, §10.1`):
//! - Zero `go` child task spawns and inline arm frames (LLVM IR audit).
//! - Both-ok (A-first & B-first), first-err cancelling sibling to quiescence with single `Drop`
//!   of earlier `.ok` value, unstarted sibling closure single `Drop`, parent cancellation
//!   with one `.ok` ready + one suspended arm, `!Send` / `Cell<T>` local borrows on the same task,
//!   and `void` ok/err payloads across dual backends (Clang + LLVM-API × O0/O2).
//! - `--no-heap` + `--ram-budget` static frame summation acceptance and too-small budget rejection.
//! - Safety negatives: overlapping mutable borrows, `sync {}`, `with sync`, `defer {}`, `SyncOnly`.
//! - Raw/Wire round-trip (tag 102) and forged IR rejection by independent `zil-check`.
//! - Windows x64 IR preflight and Linux ASAN+LSAN / TSAN clean verification.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit};
use zil_check::{CheckBudget, check_module};
use zil_driver::{
    AsyncDeploymentPolicy, CodegenOptions, CompilationSession, CompileOptions, NativeBackend,
    Optimization, Stage,
};
use zil_ir::body::{Callee, IntrinsicOp, Terminator, decode_module, encode_module};
use zil_solve::{Budget, solve_module};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zil_try_join_{tag}_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn compile_source(
    dir: &Path,
    name: &str,
    src: &str,
    opts: &CompileOptions,
) -> zil_driver::CompileReport {
    let entry = dir.join(format!("{name}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    session.compile_path(&entry, opts)
}

fn run_dual_native(dir: &Path, name: &str, src: &str, expected_exit: i32) {
    #[allow(unused_mut)]
    let mut backends = vec![("clang", NativeBackend::Clang)];
    #[cfg(feature = "llvm-api")]
    backends.push(("llvm_api", NativeBackend::LlvmApi));
    let opts = [("o0", Optimization::O0), ("o2", Optimization::O2)];
    for (bname, backend) in backends {
        for (oname, opt) in opts {
            let label = format!("{name}_{bname}_{oname}");
            let out_bin = dir.join(&label);
            let report = compile_source(
                dir,
                &label,
                src,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: opt,
                    backend,
                    output: Some(out_bin.clone()),
                    codegen: CodegenOptions { units: 1, jobs: 1 },
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                report.status,
                ResultCategory::Success,
                "{label} build failed: {:?}",
                report.diagnostics
            );
            let run = Command::new(&out_bin).output().expect("execute binary");
            assert_eq!(
                run.status.code(),
                Some(expected_exit),
                "{label} exited with {:?} (expected {expected_exit})\nstdout: {}\nstderr: {}",
                run.status.code(),
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr),
            );
        }
    }
}

fn expect_safe_reject(dir: &Path, name: &str, src: &str, expected_tokens: &[&str]) {
    let report = compile_source(
        dir,
        name,
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "{name} expected SafeReject, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    let combined = report
        .diagnostics
        .iter()
        .map(|d| format!("{} {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    assert!(
        expected_tokens
            .iter()
            .any(|tok| combined.contains(&tok.to_ascii_lowercase())),
        "{name} diagnostics did not match any of {expected_tokens:?}:\n{combined}"
    );
}

const COMPREHENSIVE_TRY_JOIN_SRC: &str = r#"
import std.task;

struct Payload<@a> {
    val: i64,
    drops: AtomicI32^a,
}

impl<@a> Drop for Payload<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
    }
}

struct ErrVal<@a> {
    code: i64,
    drops: AtomicI32^a,
}

impl<@a> Drop for ErrVal<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
    }
}

struct LocalOnly {
    base: i64,
}

impl !Send for LocalOnly {}

fn case_both_ok_a_first<@a>(p_drops: AtomicI32^a) -> i32 {
    let sig_b = task.Signal.new();
    let w = go {
        task.sleep_ms(5);
        sig_b.fire()
    };
    let res = task.try_join(
        () -> Payload<@a>!i64 => {
            yield_now();
            return .ok(Payload { val: 10, drops: p_drops });
        },
        () -> Payload<@a>!i64 => {
            sig_b.wait();
            return .ok(Payload { val: 32, drops: p_drops });
        },
    );
    w.wait();
    res match {
        .ok((a, b)) => {
            if a.val + b.val != 42 { return 1; }
            return 0;
        },
        .err(_) => { return 2; },
    };
}

fn case_both_ok_b_first<@a>(p_drops: AtomicI32^a) -> i32 {
    let sig_a = task.Signal.new();
    let w = go {
        task.sleep_ms(5);
        sig_a.fire()
    };
    let res = task.try_join(
        () -> Payload<@a>!i64 => {
            sig_a.wait();
            return .ok(Payload { val: 17, drops: p_drops });
        },
        () -> Payload<@a>!i64 => {
            return .ok(Payload { val: 25, drops: p_drops });
        },
    );
    w.wait();
    res match {
        .ok((a, b)) => {
            if a.val + b.val != 42 { return 4; }
            return 0;
        },
        .err(_) => { return 5; },
    };
}

fn case_a_ok_then_b_err<@a>(p_drops: AtomicI32^a, e_drops: AtomicI32^a) -> i32 {
    let res = task.try_join(
        () -> Payload<@a>!ErrVal<@a> => {
            return .ok(Payload { val: 99, drops: p_drops });
        },
        () -> i64!ErrVal<@a> => {
            task.sleep_ms(4);
            return .err(ErrVal { code: 77, drops: e_drops });
        },
    );
    // Earlier `.ok(Payload)` from A MUST already have been dropped inside try_join!
    if atomic_load_ordered(p_drops, MemoryOrder.SeqCst) != 5 { return 7; }
    res match {
        .ok(_) => { return 8; },
        .err(ev) => {
            if ev.code != 77 { return 9; }
            return 0;
        },
    };
}

fn case_b_err_cancels_a_to_quiescence<@a>(p_drops: AtomicI32^a, defer_hits: AtomicI32^a) -> i32 {
    let never_sig = task.Signal.new();
    let res = task.try_join(
        () -> i64!i64 => {
            let held = Payload { val: 5, drops: p_drops };
            defer {
                let _ = atomic_fetch_add_ordered(defer_hits, 1, MemoryOrder.SeqCst);
            }
            never_sig.wait();
            return .ok(held.val);
        },
        () -> i64!i64 => {
            task.sleep_ms(4);
            return .err(88i64);
        },
    );
    if atomic_load_ordered(defer_hits, MemoryOrder.SeqCst) != 1 { return 11; }
    if atomic_load_ordered(p_drops, MemoryOrder.SeqCst) != 6 { return 12; }
    res match {
        .ok(_) => { return 13; },
        .err(c) => {
            if c != 88 { return 14; }
            return 0;
        },
    };
}

fn case_a_direct_err_drops_unstarted_b_closure<@a>(p_drops: AtomicI32^a) -> i32 {
    let unstarted = Payload { val: 123, drops: p_drops };
    let b_ran = AtomicI32.new(0);
    let b_ran_ref = b_ran^;
    let res = task.try_join(
        () -> i64!i64 => { return .err(9i64); },
        move() -> i64!i64 => {
            let _ = atomic_fetch_add_ordered(b_ran_ref, 1, MemoryOrder.SeqCst);
            return .ok(unstarted.val);
        },
    );
    if atomic_load_ordered(b_ran^, MemoryOrder.SeqCst) != 0 { return 15; }
    if atomic_load_ordered(p_drops, MemoryOrder.SeqCst) != 7 { return 16; }
    res match {
        .ok(_) => { return 17; },
        .err(c) => {
            if c != 9 { return 18; }
            return 0;
        },
    };
}

fn case_parent_cancel_drops_ready_ok_and_drains_sibling<@a>(
    p_drops: AtomicI32^a,
    defer_hits: AtomicI32^a,
) -> i32 {
    let a_ready = task.Signal.new();
    let never_b = task.Signal.new();
    let parent = go {
        let _ = task.try_join(
            () -> Payload<@a>!i64 => {
                let p = Payload { val: 55, drops: p_drops };
                a_ready.fire();
                return .ok(p);
            },
            () -> i64!i64 => {
                defer {
                    let _ = atomic_fetch_add_ordered(defer_hits, 1, MemoryOrder.SeqCst);
                }
                never_b.wait();
                return .ok(1i64);
            },
        );
        return 0i64;
    };
    a_ready.wait();
    task.sleep_ms(3);
    parent.cancel() match {
        Option.None() => {},
        Option.Some(_) => { return 19; },
    };
    if atomic_load_ordered(defer_hits, MemoryOrder.SeqCst) != 2 { return 20; }
    if atomic_load_ordered(p_drops, MemoryOrder.SeqCst) != 8 { return 21; }
    return 0;
}

fn case_non_send_local_borrows_and_cell() -> i32 {
    let local = LocalOnly { base: 100 };
    let cell = Cell.new(0i64);
    var out_a: i64 = 0;
    var out_b: i64 = 0;
    let res = task.try_join(
        () -> i64!i64 => {
            cell.set(cell.get() + 10);
            task.sleep_ms(3);
            out_a = local.base + cell.get();
            return .ok(out_a);
        },
        () -> i64!i64 => {
            yield_now();
            cell.set(cell.get() + 5);
            out_b = local.base + 7;
            return .ok(out_b);
        },
    );
    res match {
        .ok((va, vb)) => {
            if va != out_a || vb != out_b || vb != 107 || cell.get() != 15 || va != 115 {
                return 22;
            }
            return 0;
        },
        .err(_) => { return 23; },
    };
}

fn case_void_payloads_and_churn() -> i32 {
    let r_void_ok = task.try_join(
        () -> ()!i64 => { yield_now(); return .ok(()); },
        () -> ()!i64 => { return .ok(()); },
    );
    r_void_ok match {
        .ok((_, _)) => {},
        .err(_) => { return 24; },
    };
    let r_void_err = task.try_join(
        () -> i64!() => { return .err(()); },
        () -> i64!() => { return .ok(2i64); },
    );
    r_void_err match {
        .ok(_) => { return 25; },
        .err(_) => {},
    };

    var iter_i: i64 = 0;
    while iter_i < 200 {
        let cur = iter_i;
        let r = task.try_join(
            () -> i64!i64 => {
                yield_now();
                if cur % 4 == 0 { return .err(cur); }
                return .ok(cur);
            },
            () -> i64!i64 => {
                yield_now();
                if cur % 4 == 1 { return .err(cur + 1000); }
                return .ok(cur * 2);
            },
        );
        r match {
            .ok((a, b)) => {
                if cur % 4 == 0 || cur % 4 == 1 || a != cur || b != cur * 2 {
                    return 26;
                }
            },
            .err(e) => {
                if cur % 4 == 0 && e != cur { return 27; }
                if cur % 4 == 1 && e != cur + 1000 { return 28; }
                if cur % 4 >= 2 { return 29; }
            },
        };
        iter_i += 1;
    }
    return 0;
}

fn main() -> i32 {
    let p_drops = AtomicI32.new(0);
    let e_drops = AtomicI32.new(0);
    let defer_hits = AtomicI32.new(0);

    let c1 = case_both_ok_a_first(p_drops^);
    if c1 != 0 { return c1; }
    if atomic_load_ordered(p_drops^, MemoryOrder.SeqCst) != 2 { return 3; }

    let c2 = case_both_ok_b_first(p_drops^);
    if c2 != 0 { return c2; }
    if atomic_load_ordered(p_drops^, MemoryOrder.SeqCst) != 4 { return 6; }

    let c3a = case_a_ok_then_b_err(p_drops^, e_drops^);
    if c3a != 0 { return c3a; }
    if atomic_load_ordered(e_drops^, MemoryOrder.SeqCst) != 1 { return 10; }

    let c3b = case_b_err_cancels_a_to_quiescence(p_drops^, defer_hits^);
    if c3b != 0 { return c3b; }

    let c3c = case_a_direct_err_drops_unstarted_b_closure(p_drops^);
    if c3c != 0 { return c3c; }

    let c4 = case_parent_cancel_drops_ready_ok_and_drains_sibling(p_drops^, defer_hits^);
    if c4 != 0 { return c4; }

    let c5 = case_non_send_local_borrows_and_cell();
    if c5 != 0 { return c5; }

    let c6 = case_void_payloads_and_churn();
    if c6 != 0 { return c6; }

    return 0;
}
"#;

/// Executes all 7 same-task `try_join` cases across Clang and LLVM-API at O0 and O2.
#[test]
fn same_task_try_join_success_err_cancel_drop_and_non_send_borrows_native() {
    let dir = temp_dir("comprehensive");
    run_dual_native(
        &dir,
        "try_join_comprehensive",
        COMPREHENSIVE_TRY_JOIN_SRC,
        0,
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Audits emitted O2 LLVM IR for `task.try_join`: must contain ZERO `@__zil_async_go_spawn`,
/// ZERO `@__zil_async_scope_wait`, and inline both arm frames without `@calloc` or `@__zil_frame_new_`.
#[test]
fn same_task_try_join_zero_go_spawn_and_inline_frame_ir_audit() {
    let dir = temp_dir("zero_go_ir");
    let src = r#"
import std.task;

fn join_two() -> (i64, i64)!i64 {
    return task.try_join(
        () -> i64!i64 => {
            yield_now();
            return .ok(11i64);
        },
        () -> i64!i64 => {
            yield_now();
            return .ok(31i64);
        },
    );
}

fn main() -> i32 {
    join_two() match {
        .ok((a, b)) => {
            if a + b == 42 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let out_bin = dir.join("ir_audit_bin");
    let rep = compile_source(
        &dir,
        "ir_audit",
        src,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(out_bin.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::Success, "{:?}", rep.diagnostics);
    let ll_path = rep.artifacts.get("llvm").expect("llvm artifact path");
    let ir = std::fs::read_to_string(ll_path).expect("read llvm ir");

    assert!(
        !ir.contains("@__zil_async_go_spawn"),
        "same-task try_join must NEVER call @__zil_async_go_spawn"
    );
    assert!(
        !ir.contains("@__zil_async_scope_wait"),
        "same-task try_join must NEVER call @__zil_async_scope_wait"
    );
    assert!(
        !ir.contains("call void @__zil_async_task_wait_scope"),
        "same-task try_join must NEVER call @__zil_async_task_wait_scope"
    );

    // Extract the `try_join` poll function and confirm arm frames are embedded inline
    // (zero @calloc, zero @__zil_frame_new_).
    let tj_poll_start = ir
        .find("define internal i32 @__zil_frame_poll_")
        .or_else(|| ir.find("define i32 @__zil_frame_poll_"))
        .expect("expected stackless frame poll function in IR");
    let mut found_tj_poll = false;
    let mut cursor = tj_poll_start;
    while let Some(rel) = ir[cursor..].find("@__zil_frame_poll_") {
        let abs = cursor + rel;
        let line_start = ir[..abs].rfind('\n').map_or(0, |p| p + 1);
        let rest = &ir[line_start..];
        if rest.starts_with("define ") && rest.lines().next().unwrap_or("").contains("try_join") {
            let body_end = rest.find("\n}\n").unwrap_or(rest.len());
            let body = &rest[..body_end];
            assert!(
                !body.contains("@calloc("),
                "try_join poll must inline its state struct without @calloc:\n{body}"
            );
            assert!(
                !body.contains("@__zil_frame_new_"),
                "try_join poll must inline acyclic arm frames without @__zil_frame_new_:\n{body}"
            );
            found_tj_poll = true;
            break;
        }
        cursor = abs + 18;
    }
    assert!(
        found_tj_poll,
        "expected monomorphized try_join poll function in IR"
    );

    let run = Command::new(&out_bin).output().expect("run binary");
    assert_eq!(run.status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies same-task `try_join` works under `--no-heap --ram-budget` (zero heap allocation)
/// and properly accounts for summed concurrent arm frame sizes (`spec/async.md §10.1`).
#[test]
fn same_task_try_join_no_heap_and_ram_budget_verification() {
    let dir = temp_dir("no_heap_ram_budget");
    let src = r#"
import std.task;

struct WordsEight {
    a0: i64, a1: i64, a2: i64, a3: i64,
    a4: i64, a5: i64, a6: i64, a7: i64,
}

struct WordsBlock {
    p0: WordsEight, p1: WordsEight, p2: WordsEight, p3: WordsEight,
}

struct BigBlock {
    b0: WordsBlock, b1: WordsBlock, b2: WordsBlock, b3: WordsBlock,
    b4: WordsBlock, b5: WordsBlock, b6: WordsBlock, b7: WordsBlock,
    b8: WordsBlock, b9: WordsBlock, b10: WordsBlock, b11: WordsBlock,
    b12: WordsBlock, b13: WordsBlock, b14: WordsBlock, b15: WordsBlock,
}

fn make_big(v: i64) -> BigBlock {
    let p = WordsEight { a0: v, a1: v, a2: v, a3: v, a4: v, a5: v, a6: v, a7: v };
    let w = WordsBlock { p0: p, p1: p, p2: p, p3: p };
    return BigBlock {
        b0: w, b1: w, b2: w, b3: w,
        b4: w, b5: w, b6: w, b7: w,
        b8: w, b9: w, b10: w, b11: w,
        b12: w, b13: w, b14: w, b15: w,
    };
}

fn main() -> i32 {
    let r = task.try_join(
        () -> i64!i64 => {
            let a = make_big(1i64);
            yield_now();
            return .ok(a.b0.p0.a0);
        },
        () -> i64!i64 => {
            let b = make_big(2i64);
            yield_now();
            return .ok(b.b0.p0.a0);
        },
    );
    r match {
        .ok((x, y)) => {
            if x + y == 3 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let one_arm_src = r#"
struct WordsEight {
    a0: i64, a1: i64, a2: i64, a3: i64,
    a4: i64, a5: i64, a6: i64, a7: i64,
}

struct WordsBlock {
    p0: WordsEight, p1: WordsEight, p2: WordsEight, p3: WordsEight,
}

struct BigBlock {
    b0: WordsBlock, b1: WordsBlock, b2: WordsBlock, b3: WordsBlock,
    b4: WordsBlock, b5: WordsBlock, b6: WordsBlock, b7: WordsBlock,
    b8: WordsBlock, b9: WordsBlock, b10: WordsBlock, b11: WordsBlock,
    b12: WordsBlock, b13: WordsBlock, b14: WordsBlock, b15: WordsBlock,
}

fn make_big(v: i64) -> BigBlock {
    let p = WordsEight { a0: v, a1: v, a2: v, a3: v, a4: v, a5: v, a6: v, a7: v };
    let w = WordsBlock { p0: p, p1: p, p2: p, p3: p };
    return BigBlock {
        b0: w, b1: w, b2: w, b3: w,
        b4: w, b5: w, b6: w, b7: w,
        b8: w, b9: w, b10: w, b11: w,
        b12: w, b13: w, b14: w, b15: w,
    };
}

fn main() -> i32 {
    let a = make_big(1i64);
    yield_now();
    if a.b0.p0.a0 == 1 { return 0; }
    return 1;
}
"#;
    let rep_one = compile_source(
        &dir,
        "try_join_one_arm_baseline",
        one_arm_src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(128 * 1024),
                emit_capacity_report: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_one.status,
        ResultCategory::Success,
        "single-arm baseline must pass --no-heap: {:?}",
        rep_one.diagnostics
    );
    let one_arm_ram = rep_one
        .async_capacity_report
        .as_ref()
        .expect("capacity report for single-arm baseline")
        .total_ram_upper_bound;

    let rep_ok = compile_source(
        &dir,
        "try_join_no_heap_ok",
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(128 * 1024),
                emit_capacity_report: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_ok.status,
        ResultCategory::Success,
        "same-task try_join must pass --no-heap with sufficient --ram-budget: {:?}",
        rep_ok.diagnostics
    );
    let two_arm_ram = rep_ok
        .async_capacity_report
        .as_ref()
        .expect("capacity report for try_join")
        .total_ram_upper_bound;

    // Each arm holds a 4096-byte `[i64; 512]` live across `yield_now()`.
    // Summing BOTH concurrent arms must exceed the single-arm baseline by at least 4096 bytes
    // AND exceed `8192 + 1024` bytes (strictly proving neither arm was dropped or max'd).
    assert!(
        two_arm_ram >= one_arm_ram + 4096,
        "try_join RAM upper bound ({two_arm_ram}) must sum both 4KiB arms vs single-arm ({one_arm_ram})"
    );
    assert!(
        two_arm_ram >= 8192 + 1024,
        "try_join RAM upper bound ({two_arm_ram}) must include both 4KiB arms plus sync stack reserve"
    );

    // Exact boundary: budget == two_arm_ram MUST pass, budget == two_arm_ram - 1 MUST fail!
    let rep_exact = compile_source(
        &dir,
        "try_join_ram_budget_exact",
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(two_arm_ram),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_exact.status,
        ResultCategory::Success,
        "exact budget ({two_arm_ram}) must succeed: {:?}",
        rep_exact.diagnostics
    );

    let rep_too_small = compile_source(
        &dir,
        "try_join_ram_budget_tight_reject",
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(two_arm_ram - 1),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_too_small.status,
        ResultCategory::SafeReject,
        "try_join exceeding tight summed arm RAM budget ({}) must be rejected: {:?}",
        two_arm_ram - 1,
        rep_too_small.diagnostics
    );
    assert!(
        rep_too_small
            .diagnostics
            .iter()
            .any(|d| d.code == "E-ASYNC-RAM-BUDGET"),
        "expected E-ASYNC-RAM-BUDGET, got: {:?}",
        rep_too_small.diagnostics
    );

    // Also verify tight rejection strictly between one-arm and two-arm budgets (above 1024B reserve!):
    let between_budget = one_arm_ram + 2048;
    assert!(between_budget < two_arm_ram);
    let rep_between = compile_source(
        &dir,
        "try_join_ram_budget_between_one_and_two_arms",
        src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(between_budget),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_between.status,
        ResultCategory::SafeReject,
        "budget ({between_budget}) fitting 1 arm ({one_arm_ram}) but not 2 summed arms ({two_arm_ram}) must reject"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Physical LLVM parent frame alignment check:
/// `stackless.rs` embeds a distinct inline frame slot per distinct suspending callee and
/// suspending closure in `%__zil_frame_main`. `async_deployment.rs` MUST sum all distinct
/// embedded child frames (never taking `max`) so `frame_bytes` is >= the true LLVM
/// `sizeof(%__zil_frame_main)` measured directly via Clang.
#[test]
fn sequential_suspending_children_ram_budget_matches_llvm_physical_frame() {
    let dir = temp_dir("seq_children_ram_budget");
    let seq_src = r#"
struct WordsEight {
    a0: i64, a1: i64, a2: i64, a3: i64,
    a4: i64, a5: i64, a6: i64, a7: i64,
}

struct WordsBlock {
    p0: WordsEight, p1: WordsEight, p2: WordsEight, p3: WordsEight,
}

struct BigBlock {
    b0: WordsBlock, b1: WordsBlock, b2: WordsBlock, b3: WordsBlock,
    b4: WordsBlock, b5: WordsBlock, b6: WordsBlock, b7: WordsBlock,
    b8: WordsBlock, b9: WordsBlock, b10: WordsBlock, b11: WordsBlock,
    b12: WordsBlock, b13: WordsBlock, b14: WordsBlock, b15: WordsBlock,
}

fn make_big(v: i64) -> BigBlock {
    let p = WordsEight { a0: v, a1: v, a2: v, a3: v, a4: v, a5: v, a6: v, a7: v };
    let w = WordsBlock { p0: p, p1: p, p2: p, p3: p };
    return BigBlock {
        b0: w, b1: w, b2: w, b3: w,
        b4: w, b5: w, b6: w, b7: w,
        b8: w, b9: w, b10: w, b11: w,
        b12: w, b13: w, b14: w, b15: w,
    };
}

fn child_a(v: i64) -> i64 {
    let a = make_big(v);
    yield_now();
    return a.b0.p0.a0 + a.b15.p3.a7;
}

fn child_b(v: i64) -> i64 {
    let b = make_big(v);
    yield_now();
    return b.b0.p0.a0 + b.b15.p3.a7;
}

fn main() -> i32 {
    let x = child_a(1i64);
    let y = child_b(2i64);
    let cb = () -> i64 => {
        let c = make_big(3i64);
        yield_now();
        return c.b0.p0.a0;
    };
    let z = cb();
    if x + y + z == 9 { return 0; }
    return 1;
}
"#;
    let rep_ok = compile_source(
        &dir,
        "seq_children_ok",
        seq_src,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                no_heap: true,
                ram_budget_bytes: Some(131_072),
                emit_capacity_report: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_ok.status,
        ResultCategory::Success,
        "sequential children + closure program must pass --no-heap: {:?}",
        rep_ok.diagnostics
    );
    let cap = rep_ok
        .async_capacity_report
        .as_ref()
        .expect("capacity report");
    let main_entry = cap
        .entries
        .iter()
        .find(|e| e.name == "main" || e.name.ends_with(".main") || e.name.ends_with("::main"))
        .expect("main entry in capacity report");
    // 3 distinct 4096B suspending frames (child_a, child_b, closure) embedded in main's physical frame!
    assert!(
        main_entry.frame_bytes >= 3 * 4096,
        "main frame_bytes ({}) must sum all 3 distinct 4KiB inline child/closure frames (>= 12288)",
        main_entry.frame_bytes
    );

    // Budget == total_ram_upper_bound - 1 MUST reject; budget == 8192 (fitting 1 child + reserve) MUST reject.
    for too_small in [cap.total_ram_upper_bound - 1, 8192u64] {
        let rep_rej = compile_source(
            &dir,
            &format!("seq_children_rej_{too_small}"),
            seq_src,
            &CompileOptions {
                stop_after: Stage::Verify,
                async_policy: AsyncDeploymentPolicy {
                    no_heap: true,
                    ram_budget_bytes: Some(too_small),
                    ..AsyncDeploymentPolicy::default()
                },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep_rej.status,
            ResultCategory::SafeReject,
            "budget {too_small} below total_ram_upper_bound ({}) must reject",
            cap.total_ram_upper_bound
        );
        assert!(
            rep_rej
                .diagnostics
                .iter()
                .any(|d| d.code == "E-ASYNC-RAM-BUDGET"),
            "expected E-ASYNC-RAM-BUDGET, got: {:?}",
            rep_rej.diagnostics
        );
    }

    // Measure the REAL LLVM physical `sizeof(%__zil_frame_<main>)` from emitted LLVM IR via Clang
    // and prove `main_entry.frame_bytes >= actual_llvm_sizeof` with zero underestimation!
    let ir_rep = compile_source(
        &dir,
        "seq_children_ir",
        seq_src,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(dir.join("seq_children_ir_bin")),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        ir_rep.status,
        ResultCategory::Success,
        "LLVM build failed: {:?}",
        ir_rep.diagnostics
    );
    let ll_path = ir_rep.artifacts.get("llvm").expect("llvm artifact path");
    let ir = std::fs::read_to_string(ll_path).expect("read emitted LLVM IR");
    let mut type_defs = String::new();
    let mut main_frame_ty: Option<String> = None;
    for line in ir.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('%') && trimmed.contains(" = type ") {
            type_defs.push_str(trimmed);
            type_defs.push('\n');
            if let Some(lhs) = trimmed.split(" = type ").next()
                && lhs.starts_with("%__zil_frame_")
                && lhs.ends_with("main")
            {
                main_frame_ty = Some(lhs.to_string());
            }
        }
    }
    let main_frame_ty = main_frame_ty.expect("expected %__zil_frame_*main type definition in IR");

    #[cfg(unix)]
    {
        let probe_ll = format!(
            "{type_defs}\n@.fmt = private unnamed_addr constant [6 x i8] c\"%lld\\0A\\00\"\ndeclare i32 @printf(ptr, ...)\ndefine i32 @main() {{\n  %p = getelementptr {main_frame_ty}, ptr null, i32 1\n  %sz = ptrtoint ptr %p to i64\n  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %sz)\n  ret i32 0\n}}\n"
        );
        let probe_ll_path = dir.join("probe_frame_size.ll");
        let probe_bin = dir.join("probe_frame_size");
        std::fs::write(&probe_ll_path, &probe_ll).expect("write probe .ll");
        let cc = Command::new("clang")
            .args([
                "-Wno-override-module",
                probe_ll_path.to_str().unwrap(),
                "-o",
                probe_bin.to_str().unwrap(),
            ])
            .output()
            .expect("invoke clang for sizeof probe");
        assert!(
            cc.status.success(),
            "clang probe failed: {}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let run = Command::new(&probe_bin).output().expect("run sizeof probe");
        assert!(run.status.success());
        let actual_llvm_bytes: u64 = String::from_utf8_lossy(&run.stdout)
            .trim()
            .parse()
            .expect("parse LLVM sizeof");
        assert!(
            main_entry.frame_bytes >= actual_llvm_bytes,
            "RAM budget UNDERESTIMATED actual LLVM frame size: reported={} < actual_llvm={actual_llvm_bytes}",
            main_entry.frame_bytes
        );
        assert!(
            main_entry.frame_bytes <= actual_llvm_bytes + 64,
            "RAM budget drifted from actual LLVM frame size: reported={} vs actual_llvm={actual_llvm_bytes}",
            main_entry.frame_bytes
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Safety negatives: overlapping mutable borrows across arms, `sync {}`, `with sync`,
/// `defer {}`, and holding a `SyncOnly` guard across `try_join` must all be rejected.
#[test]
fn same_task_try_join_safety_negatives() {
    let dir = temp_dir("negatives");

    // 1. Overlapping exclusive borrows of the same local in `fa` and `fb`.
    expect_safe_reject(
        &dir,
        "neg_overlapping_mut_borrows",
        r#"
import std.task;

fn main() -> i32 {
    var x: i64 = 0;
    let _ = task.try_join(
        () -> i64!i64 => {
            x += 1;
            yield_now();
            return .ok(x);
        },
        () -> i64!i64 => {
            x += 2;
            yield_now();
            return .ok(x);
        },
    );
    return 0;
}
"#,
        &["borrow", "conflict", "exclusive", "mut", "e-"],
    );

    // 2. `try_join` inside `sync { ... }` rejected.
    expect_safe_reject(
        &dir,
        "neg_try_join_in_sync_block",
        r#"
import std.task;

fn main() -> i32 {
    sync {
        let _ = task.try_join(
            () -> i64!i64 => { yield_now(); return .ok(1i64); },
            () -> i64!i64 => { return .ok(2i64); },
        );
    }
    return 0;
}
"#,
        &["sync", "suspend"],
    );

    // 3. `try_join` inside `with sync` function rejected.
    expect_safe_reject(
        &dir,
        "neg_try_join_in_with_sync",
        r#"
import std.task;

fn bad() -> (i64, i64)!i64 with sync {
    return task.try_join(
        () -> i64!i64 => { yield_now(); return .ok(1i64); },
        () -> i64!i64 => { return .ok(2i64); },
    );
}

fn main() -> i32 {
    let _ = bad();
    return 0;
}
"#,
        &["sync", "suspend"],
    );

    // 4. `try_join` inside `defer { ... }` rejected.
    expect_safe_reject(
        &dir,
        "neg_try_join_in_defer",
        r#"
import std.task;

fn main() -> i32 {
    defer {
        let _ = task.try_join(
            () -> i64!i64 => { yield_now(); return .ok(1i64); },
            () -> i64!i64 => { return .ok(2i64); },
        );
    }
    return 0;
}
"#,
        &["defer", "suspend"],
    );

    // 5. Holding a real `SyncOnly` guard (`MutexGuard`) across `try_join` rejected.
    expect_safe_reject(
        &dir,
        "neg_sync_only_across_try_join",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let _ = task.try_join(
                () -> i64!i64 => { yield_now(); return .ok(1i64); },
                () -> i64!i64 => { return .ok(2i64); },
            );
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            if v == 1 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#,
        &["cannot be held live across a suspend point"],
    );
    // 5b. Positive control: identical `MutexGuard` usage WITHOUT suspending `try_join` passes Verify.
    let pos_sync_only = compile_source(
        &dir,
        "pos_sync_only_without_try_join",
        r#"
import std.task;

fn main() -> i32 {
    mutex_create(1i64) match {
        .ok(m) => {
            var g = mutex_lock(m^);
            let v = mutex_value(g~).*;
            mutex_unlock(g);
            if v == 1 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        pos_sync_only.status,
        ResultCategory::Success,
        "positive control for MutexGuard without try_join must pass Verify: {:?}",
        pos_sync_only.diagnostics
    );

    // 6. Returning a local borrow escaped through `try_join` rejected.
    expect_safe_reject(
        &dir,
        "neg_local_borrow_escape_through_try_join",
        r#"
import std.task;

fn bad<@a>(p: i64^a) -> i64^a {
    let local: i64 = 7;
    let r = task.try_join(
        () -> i64^a!i64 => { return .ok(local^); },
        () -> i64^a!i64 => { return .ok(p); },
    );
    r match {
        .ok((a, _)) => { return a; },
        .err(_) => { return p; },
    };
}

fn main() -> i32 {
    let x: i64 = 1;
    let y = bad(x^);
    if y.* == 1 { return 0; }
    return 1;
}
"#,
        &["returnslocalborrow", "regionescape", "borrow", "e-safety"],
    );

    // 7. Returning an unannotated `i64^` as named `i64^a` through `try_join` rejected by solver/checker.
    expect_safe_reject(
        &dir,
        "neg_unannotated_ref_escape_through_try_join",
        r#"
import std.task;

fn bad<@a>(pa: i64^a, pu: i64^) -> i64^a {
    let r = task.try_join(
        () -> i64^a!i64 => { return .ok(pu); },
        () -> i64^a!i64 => { return .ok(pa); },
    );
    r match {
        .ok((a, _)) => { return a; },
        .err(_) => { return pa; },
    };
}

fn main() -> i32 {
    let x: i64 = 1;
    let y: i64 = 2;
    let z = bad(x^, y^);
    if z.* == 1 { return 0; }
    return 1;
}
"#,
        &["regionescape", "region", "e-safety", "e-type-mismatch"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Raw/Wire tamper test: verifies `IntrinsicOp::TryJoin` wire tag 102 round-trips cleanly
/// and independent `zil-check` rejects forged arity and forged `SyncOnly` contract.
#[test]
fn same_task_try_join_raw_wire_tamper_rejected_by_zil_check() {
    let src = r#"
fn main() -> i32 {
    let r = async_try_join(
        () -> i64!i64 => { yield_now(); return .ok(1i64); },
        () -> i64!i64 => { return .ok(2i64); },
    );
    r match {
        .ok((a, b)) => {
            if a + b == 3 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let lowered = zil_typeck::lower_source("tamper_try_join.zil", src).expect("lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 1_000_000 }).expect("solves");
    let wire_bytes = encode_module(&lowered.module);
    let honest = decode_module(&wire_bytes).expect("decode honest TryJoin wire");
    check_module(honest.clone(), &cert, CheckBudget { steps: 1_000_000 })
        .expect("honest TryJoin wire passes zil-check");

    // Attack A: Forged arity (drop second closure argument).
    let mut attack_a = honest.clone();
    let mut patched_a = false;
    for f in &mut attack_a.functions {
        for blk in &mut f.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::TryJoin),
                args,
                ..
            } = &mut blk.terminator
            {
                args.pop();
                patched_a = true;
            }
        }
    }
    assert!(patched_a, "expected TryJoin call in lowered IR");
    let wire_a = decode_module(&encode_module(&attack_a)).expect("decode attack A");
    assert!(
        check_module(wire_a, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack A: forged 1-arg TryJoin must be rejected by independent zil-check"
    );

    // Attack B: Forged `with sync` contract (`StateContractClause::SyncOnly`) on function calling TryJoin.
    let mut attack_b = honest.clone();
    let mut patched_b = false;
    for f in &mut attack_b.functions {
        let has_tj = f.body.blocks.iter().any(|b| {
            matches!(
                b.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::TryJoin),
                    ..
                }
            )
        });
        if has_tj {
            f.sig
                .state_contracts
                .push(zil_ir::body::StateContractClause::SyncOnly);
            patched_b = true;
        }
    }
    assert!(patched_b);
    let wire_b = decode_module(&encode_module(&attack_b)).expect("decode attack B");
    assert!(
        check_module(wire_b, &cert, CheckBudget { steps: 1_000_000 }).is_err(),
        "Attack B: forged SyncOnly contract on function containing TryJoin must be rejected"
    );
}

/// Windows x64 IR codegen preflight for same-task `try_join`.
#[test]
fn same_task_try_join_win64_ir_preflight() {
    let src = r#"
fn main() -> i32 {
    let r = async_try_join(
        () -> i64!i64 => { yield_now(); return .ok(20i64); },
        () -> i64!i64 => { yield_now(); return .ok(22i64); },
    );
    r match {
        .ok((a, b)) => {
            if a + b == 42 { return 0; }
            return 1;
        },
        .err(_) => { return 2; },
    };
}
"#;
    let su = SourceUnit::new(FileId(0), ModuleId(0), "win64_tj.zil", src);
    let parsed = zil_syntax::parse(&su);
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let lowered = zil_typeck::lower_module(&parsed.module, zil_typeck::Limits::default())
        .expect("win64 lowers");
    let cert = solve_module(&lowered.module, Budget { steps: 1_000_000 }).expect("win64 solves");
    let verified = check_module(lowered.module, &cert, CheckBudget { steps: 1_000_000 })
        .expect("win64 checks");
    let win_triple = zil_base::TargetProfile::windows_x64_llvm().triple;
    let ir = zil_backend_llvm::emit_verified_body_for_target(&verified, true, &win_triple)
        .expect("win64 IR emits");
    zil_backend_llvm::build_structured_module(&ir, &win_triple, "win64-try-join-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}"));
    assert!(ir.contains("__zil_tj_finish_"));
    assert!(!ir.contains("@__zil_async_go_spawn"));
}

#[cfg(target_os = "linux")]
fn annotate_llvm_ir_for_sanitizer(ir: &str, attr: &str) -> String {
    let mut out = String::with_capacity(ir.len() + 2048);
    for line in ir.lines() {
        if line.starts_with("define ") && line.ends_with(" {") {
            out.push_str(&line[..line.len() - 2]);
            out.push(' ');
            out.push_str(attr);
            out.push_str(" {\n");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn clang_supports_sanitizer(dir: &Path, flag: &str) -> bool {
    let tag = flag.trim_start_matches('-').replace('=', "_");
    let probe_c = dir.join(format!("probe_{tag}.c"));
    let probe_bin = dir.join(format!("probe_{tag}"));
    std::fs::write(&probe_c, "int main(void) { return 0; }\n").expect("write probe");
    let Ok(out) = Command::new("clang")
        .args([
            flag,
            probe_c.to_str().unwrap(),
            "-o",
            probe_bin.to_str().unwrap(),
        ])
        .output()
    else {
        return false;
    };
    out.status.success()
}

/// Runs the full 7-case same-task `try_join` workload under Linux ASAN+LSAN and TSAN,
/// proving zero leaks, zero use-after-free, zero double-drops, and zero data races.
#[cfg(target_os = "linux")]
#[test]
fn linux_asan_lsan_and_tsan_same_task_try_join() {
    let dir = temp_dir("sanitizers");
    let available: Vec<(&str, &str, &str, &str, &str)> = [
        (
            "sanitize_address",
            "-fsanitize=address",
            "asan",
            "ASAN_OPTIONS",
            "detect_leaks=1:halt_on_error=1",
        ),
        (
            "sanitize_thread",
            "-fsanitize=thread",
            "tsan",
            "TSAN_OPTIONS",
            "halt_on_error=1:second_deadlock_stack=1",
        ),
    ]
    .into_iter()
    .filter(|(_, flag, _, _, _)| clang_supports_sanitizer(&dir, flag))
    .collect();
    assert!(
        !available.is_empty(),
        "expected clang with ASAN or TSAN runtime on Linux test host"
    );

    let out_bin = dir.join("tj_san_base");
    let rep = compile_source(
        &dir,
        "tj_san",
        COMPREHENSIVE_TRY_JOIN_SRC,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(out_bin),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::Success, "{:?}", rep.diagnostics);
    let ll_path = rep.artifacts.get("llvm").expect("llvm artifact path");
    let ir = std::fs::read_to_string(ll_path).expect("read llvm ir");

    let mut ran_count = 0usize;
    for &(ir_attr, flag, name, env_key, env_val) in &available {
        let patched = annotate_llvm_ir_for_sanitizer(&ir, ir_attr);
        let san_ll = dir.join(format!("tj_{name}.ll"));
        let san_bin = dir.join(format!("tj_{name}"));
        std::fs::write(&san_ll, patched).expect("write san ll");
        let cc = Command::new("clang")
            .args([
                "-O1",
                "-g",
                flag,
                "-Wno-override-module",
                san_ll.to_str().unwrap(),
                "-lpthread",
                "-lm",
                "-o",
                san_bin.to_str().unwrap(),
            ])
            .output()
            .expect("invoke clang sanitizer");
        assert!(
            cc.status.success(),
            "clang {flag} failed on emitted TryJoin IR:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let run = Command::new(&san_bin)
            .env(env_key, env_val)
            .output()
            .expect("run sanitized binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "try_join ({name}) failed with {:?}\nstdout: {}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            run.stderr.is_empty(),
            "try_join ({name}) reported sanitizer warnings:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        ran_count += 1;
    }
    assert!(
        ran_count > 0 && ran_count == available.len(),
        "expected at least one sanitizer run for try_join, ran {ran_count}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Parent cancellation arriving WHILE `try_join` is already in `phase == 1`
/// (draining the sibling arm after the first arm returned `.err(...)`) MUST:
/// 1. Transition `phase 1 -> 2` and finish draining the sibling arm to quiescence;
/// 2. Drop the winning `.err` payload exactly ONCE (no leak, no double-drop);
/// 3. Exit the parent task via its cancellation edge (`Task.cancel()` returns `Option.None()`).
#[test]
fn same_task_try_join_parent_cancel_during_err_drain_native() {
    let dir = temp_dir("parent_cancel_phase1");
    let src = r#"
import std.task;

struct ErrToken<@a> {
    flag: AtomicI32^a,
    tag: i64,
}

impl<@a> Drop for ErrToken<@a> {
    fn drop(self~) {
        let _ = atomic_fetch_add_ordered(self.flag, 1, MemoryOrder.SeqCst);
    }
}

fn run_case<@a>(
    sub_started: AtomicI32^a,
    err_sent: AtomicI32^a,
    gate_open: AtomicI32^a,
    err_drops: AtomicI32^a,
    arm1_cleaned: AtomicI32^a,
) -> i32 {
    let tj_task = go {
        let r = task.try_join(
            () -> i64!ErrToken<@a> => {
                while atomic_load_ordered(sub_started, MemoryOrder.SeqCst) == 0 {
                    yield_now();
                }
                let _ = atomic_fetch_add_ordered(err_sent, 1, MemoryOrder.SeqCst);
                return .err(ErrToken.<@a> { flag: err_drops, tag: 77i64 });
            },
            () -> i64!ErrToken<@a> => {
                defer {
                    let _ = atomic_fetch_add_ordered(arm1_cleaned, 1, MemoryOrder.SeqCst);
                }
                let sub = go {
                    let _ = atomic_fetch_add_ordered(sub_started, 1, MemoryOrder.SeqCst);
                    while atomic_load_ordered(gate_open, MemoryOrder.SeqCst) == 0 {}
                    yield_now();
                };
                sub.wait();
                return .ok(99i64);
            },
        );
        r match {
            .ok(_) => { return 10i64; },
            .err(_) => { return 20i64; },
        };
    };

    // Wait until arm1's sub-task is running (holding arm1 open during drain) AND arm0 returned .err!
    while atomic_load_ordered(sub_started, MemoryOrder.SeqCst) == 0 || atomic_load_ordered(err_sent, MemoryOrder.SeqCst) == 0 {
        yield_now();
    }
    // Give `tj_task` a moment to suspend inside `try_join` phase == 1 (draining arm1).
    task.sleep_ms(10);

    // Release `gate_open` shortly AFTER `tj_task.cancel()` sets parent cancel during phase == 1.
    let opener = go {
        task.sleep_ms(15);
        let _ = atomic_fetch_add_ordered(gate_open, 1, MemoryOrder.SeqCst);
    };

    let outcome = tj_task.cancel();
    opener.wait();

    outcome match {
        Option.Some(_) => { return 1; },
        Option.None() => {},
    };
    if atomic_load_ordered(err_drops, MemoryOrder.SeqCst) != 1 { return 2; }
    if atomic_load_ordered(arm1_cleaned, MemoryOrder.SeqCst) != 1 { return 3; }
    return 0;
}

fn main() -> i32 {
    let sub_started = AtomicI32.new(0);
    let err_sent = AtomicI32.new(0);
    let gate_open = AtomicI32.new(0);
    let err_drops = AtomicI32.new(0);
    let arm1_cleaned = AtomicI32.new(0);
    return run_case(sub_started^, err_sent^, gate_open^, err_drops^, arm1_cleaned^);
}
"#;
    // Dual backend × O0/O2
    run_dual_native(&dir, "phase1_parent_cancel", src, 0);

    // Linux Clang ASAN/LSAN leak & UAF verification (non-zero assertion)
    #[cfg(target_os = "linux")]
    {
        let rep = compile_source(
            &dir,
            "phase1_parent_cancel_san",
            src,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: Optimization::O0,
                backend: NativeBackend::Clang,
                output: Some(dir.join("phase1_parent_cancel_san_bin")),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(rep.status, ResultCategory::Success, "{:?}", rep.diagnostics);
        let ll_path = rep.artifacts.get("llvm").expect("llvm artifact path");
        let ir = std::fs::read_to_string(ll_path).expect("read llvm ir");
        let patched = annotate_llvm_ir_for_sanitizer(&ir, "sanitize_address");
        let san_ll = dir.join("phase1_asan.ll");
        let san_bin = dir.join("phase1_asan");
        std::fs::write(&san_ll, patched).expect("write san ll");
        let cc = Command::new("clang")
            .args([
                "-O1",
                "-g",
                "-fsanitize=address",
                "-Wno-override-module",
                san_ll.to_str().unwrap(),
                "-lpthread",
                "-lm",
                "-o",
                san_bin.to_str().unwrap(),
            ])
            .output()
            .expect("invoke clang asan");
        assert!(
            cc.status.success(),
            "clang -fsanitize=address failed:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let run = Command::new(&san_bin)
            .env("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")
            .output()
            .expect("run asan binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "phase1_parent_cancel (asan) failed with {:?}\nstderr: {}",
            run.status.code(),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            run.stderr.is_empty(),
            "phase1_parent_cancel (asan) reported warnings:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
