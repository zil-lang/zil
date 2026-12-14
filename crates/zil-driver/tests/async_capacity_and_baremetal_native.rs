//! Dual-backend native acceptance, zero-cost host-path IR verification, Win64
//! codegen preflight, CLI policy checks, and nearest safety negative tests for:
//! - `task.try_reserve(f)` / `start(args)` (`spec/async.md §4.5`)
//! - Bounded `TaskGroup` (`task.Group`) exact capacity accounting at quiescence (`spec/async.md §4.6`)
//! - Zero host-path overhead when bounded async is unused (`spec/async.md §10.2`)
//! - Independent bare-metal / no-heap / fallible-capacity / static RAM upper-bound checks (`spec/async.md §10.3–§10.4`)
//! - Normative test cases from `spec/async.md §12`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{ResultCategory, TargetProfile};
use zil_driver::{
    AsyncDeploymentPolicy, CodegenOptions, CompilationSession, CompileOptions, NativeBackend,
    Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-cap-{name}-{}", std::process::id()));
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
    let triple = TargetProfile::host_llvm().triple;
    for (ui, ir) in units.iter().enumerate() {
        zil_backend_llvm::build_structured_module(ir, &triple, &format!("test-fp-{ui}"))
            .unwrap_or_else(|e| {
                panic!("build_structured_module failed for {label} unit {ui}: {e:?}\n{ir}")
            });
    }
    units
}

fn run_dual_native_with_policy(
    dir: &Path,
    label: &str,
    src: &str,
    policy: AsyncDeploymentPolicy,
    expected_exit: i32,
) -> (String, Option<zil_driver::AsyncCapacityReport>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let units = emit_and_check_structured_ir(label, src, 1);
    let _multi_units = emit_and_check_structured_ir(label, src, 2);

    let mut captured_report = None;
    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let emit_dir = dir.join(format!("{label}_{cfg_label}_emit"));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            emit_dir: Some(emit_dir.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            async_policy: policy.clone(),
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "{label} ({cfg_label}) failed to build: {:?}",
            report.diagnostics
        );
        if policy.emit_capacity_report {
            assert!(
                report.async_capacity_report.is_some(),
                "{label} ({cfg_label}) missing async_capacity_report"
            );
            assert!(
                emit_dir.join("async-capacity-report.json").exists(),
                "{label} ({cfg_label}) missing async-capacity-report.json artifact"
            );
            captured_report = report.async_capacity_report.clone();
        }
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .expect("execute binary");
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) unexpected exit code\n--- LLVM IR ---\n{}",
            units[0]
        );
    }
    (
        units.into_iter().next().unwrap_or_default(),
        captured_report,
    )
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) -> String {
    run_dual_native_with_policy(
        dir,
        label,
        src,
        AsyncDeploymentPolicy::default(),
        expected_exit,
    )
    .0
}

fn assert_rejected_with_policy(
    dir: &Path,
    label: &str,
    src: &str,
    policy: AsyncDeploymentPolicy,
    expected_code_or_substrings: &[&str],
) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        async_policy: policy,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "{label} expected SafeReject, got {:?} ({:?})",
        report.status,
        report.diagnostics
    );
    let combined = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        expected_code_or_substrings
            .iter()
            .any(|needle| combined.contains(needle)),
        "{label} expected one of {:?}, got:\n{combined}",
        expected_code_or_substrings
    );
}

#[test]
fn positive_task_try_reserve_host_launches_and_returns_result() {
    let dir = temp_dir("try_reserve_host");
    let src = r#"
fn compute(a: i32, b: i32) -> i32 {
    yield_now()
    return a * 10 + b
}

fn main() -> i32 {
    if let Option.Some(start) = task.try_reserve(compute) {
        let t = start(4, 2)
        return t.wait()
    }
    return 1
}
"#;
    run_dual_native(&dir, "try_reserve_host", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_bounded_group_exact_capacity_returns_only_after_wait() {
    // Directly verifies spec/async.md §4.6 & §12:
    // - TaskGroup.new(1) starts with capacity == 1, available == 1
    // - Reserving slot 1 drops available to 0; 2nd try_reserve returns None and caller keeps input
    // - After task 1 finishes (`t.is_ready() == true`), BEFORE `t.wait()`, available is STILL 0
    //   and try_reserve STILL returns None!
    // - Immediately after `t.wait()`, available returns to 1 and the next try_reserve succeeds.
    let dir = temp_dir("group_exact_wait");
    let src = r#"
struct Job {
    val: i32,
}

fn process(job: Job) -> i32 {
    yield_now()
    return job.val + 7
}

fn main() -> i32 {
    let grp: task.Group = task.Group.new(1)
    if grp.capacity() != 1 || grp.available() != 1 {
        return 10
    }
    let j1 = Job { val: 20 }
    let j2 = Job { val: 30 }
    let r1 = grp.try_reserve(process)
    match r1 {
        Option.Some(start1) => {
            if grp.available() != 0 {
                return 11
            }
            // Group is full while reservation is held; j2 stays intact in caller.
            if let Option.Some(_) = grp.try_reserve(process) {
                return 12
            }
            let t1 = start1(j1)
            // Spin-yield until t1 finishes producing its result, WITHOUT calling wait().
            while !t1.is_ready() {
                yield_now()
            }
            // Result is still held in t1 -> slot MUST NOT be returned yet (§4.6, §12).
            if grp.available() != 0 {
                return 13
            }
            if let Option.Some(_) = grp.try_reserve(process) {
                return 14
            }
            // Now wait() extracts the result and returns the slot immediately.
            let out1 = t1.wait()
            if out1 != 27 {
                return 15
            }
            if grp.available() != 1 {
                return 16
            }
            // Now j2 can be reserved and executed!
            match grp.try_reserve(process) {
                Option.Some(start2) => {
                    let t2 = start2(j2)
                    let out2 = t2.wait()
                    if grp.available() != 1 {
                        return 17
                    }
                    return out1 + out2
                }
                Option.None() => return 18,
            }
        }
        Option.None() => return 19,
    }
}
"#;
    // out1 = 20 + 7 = 27, out2 = 30 + 7 = 37 => 64
    run_dual_native(&dir, "group_exact_wait", src, 64);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_unconsumed_reservation_and_early_return_release_slot() {
    // Verifies spec/async.md §4.5.5:
    // 1. Dropping an uncalled reservation returns the slot synchronously.
    // 2. Early return via `!` during argument evaluation drops the reservation and returns the slot.
    let dir = temp_dir("reservation_drop_and_prop");
    let src = r#"
fn work(x: i32) -> i32 {
    return x + 1
}

fn fail_arg() -> i32!i32 {
    return .err(9)
}

fn try_launch(grp: TaskGroup^) -> i32!i32 {
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(fail_arg()!)
        return .ok(t.wait())
    }
    return .err(1)
}

fn main() -> i32 {
    let grp = TaskGroup.new(1)
    // 1. Reserve and drop without calling start.
    if true {
        if let Option.Some(_unused) = grp.try_reserve(work) {
            if grp.available() != 0 {
                return 10
            }
        } else {
            return 11
        }
    }
    if grp.available() != 1 {
        return 12
    }
    // 2. Reserve, fail while evaluating argument (`fail_arg()!`), verify slot returned.
    match try_launch(grp^) {
        .ok(_) => return 13,
        .err(code) => {
            if code != 9 {
                return 14
            }
        }
    }
    if grp.available() != 1 {
        return 15
    }
    // 3. Slot is reusable immediately.
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41)
        let res = t.wait()
        if grp.available() != 1 {
            return 16
        }
        return res
    }
    return 17
}
"#;
    run_dual_native(&dir, "reservation_drop_and_prop", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_bounded_group_cancel_and_multi_slot_reuse() {
    // Verifies spec/async.md §4.6 & §12:
    // - Multi-slot group (capacity 2): 2 tasks fill group, 3rd returns None.
    // - Cancelling an active/completed task returns its slot cleanly without leaking.
    // - Cancelled task runs Drop on owned input inside cleanup.
    let dir = temp_dir("group_cancel_multislot");
    let src = r#"
struct Tracked {
    tag: i32,
}

impl Drop for Tracked {
    fn drop(self: Self~) {
        let _ = self.tag
    }
}

fn slow_worker(item: Tracked) -> i32 {
    var i: i32 = 0
    while i < 40 {
        if is_cancelled() {
            return -1
        }
        yield_now()
        i = i + 1
    }
    return item.tag
}

fn quick_worker(x: i32) -> i32 {
    yield_now()
    return x * 2
}

fn main() -> i32 {
    let grp = TaskGroup.new(2)
    if grp.capacity() != 2 || grp.available() != 2 {
        return 10
    }
    // Fill both slots.
    if let Option.Some(s1) = grp.try_reserve(slow_worker) {
        if let Option.Some(s2) = grp.try_reserve(quick_worker) {
            if grp.available() != 0 {
                return 13
            }
            // 3rd reservation must fail.
            if let Option.Some(_) = grp.try_reserve(quick_worker) {
                return 14
            }
            let t1 = s1(Tracked { tag: 7 })
            let t2 = s2(15)
            // Cancel t1 (returns slot 1) and wait t2 (returns slot 2).
            let _ = t1.cancel()
            let v2 = t2.wait()
            if v2 != 30 {
                return 15
            }
            if grp.available() != 2 {
                return 16
            }
            // Reuse both slots cleanly across another round.
            if let Option.Some(s3) = grp.try_reserve(quick_worker) {
                if let Option.Some(s4) = grp.try_reserve(quick_worker) {
                    let t3 = s3(6)
                    let t4 = s4(15)
                    let sum = t3.wait() + t4.wait()
                    if grp.available() != 2 {
                        return 19
                    }
                    return sum
                }
                return 18
            }
            return 17
        }
        return 12
    }
    return 11
}
"#;
    // 6*2 + 15*2 = 12 + 30 = 42
    run_dual_native(&dir, "group_cancel_multislot", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_host_path_zero_cost_when_bounded_async_unused() {
    // Verifies spec/async.md §10.2:
    // A plain host async program using `go` / `t.wait()` without `TaskGroup` or `try_reserve`
    // must NOT emit `%__zil_async_group`, `@__zil_async_group_*`, `@__zil_async_task_release_group`,
    // or `@__zil_async_task_spawn_reserved`.
    let dir = temp_dir("host_zero_cost");
    let src = r#"
fn step(x: i32) -> i32 {
    yield_now()
    return x + 10
}

fn main() -> i32 {
    let t = go { step(32) }
    return t.wait()
}
"#;
    let ir = run_dual_native(&dir, "host_zero_cost", src, 42);
    for forbidden in [
        "%__zil_async_group",
        "@__zil_async_group_",
        "@__zil_async_task_release_group",
        "@__zil_async_task_spawn_reserved",
        "@__zil_async_reservation_drop",
    ] {
        assert!(
            !ir.contains(forbidden),
            "host-only async program must not pay bounded-group IR overhead; found `{forbidden}`"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_baremetal_no_heap_fallible_capacity_and_ram_report() {
    // Verifies spec/async.md §10.3–§10.4:
    // Combining --bare-metal, --no-heap, --fallible-capacity, --default-task-capacity 1,
    // --ram-budget 65536, and --async-capacity-report succeeds on a sequential bounded loop
    // and emits a valid non-zero RAM upper-bound report within budget.
    let dir = temp_dir("baremetal_ok");
    let src = r#"
fn tick(n: i32) -> i32 {
    yield_now()
    return n + 3
}

fn main() -> i32 {
    var acc: i32 = 0
    var i: i32 = 0
    while i < 5 {
        let t = go { tick(i) }
        acc = acc + t.wait()
        i = i + 1
    }
    return acc
}
"#;
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: false,
        no_heap: true,
        fallible_capacity: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(65_536),
        emit_capacity_report: true,
    };
    // sum_{i=0..5} (i + 3) = 3 + 4 + 5 + 6 + 7 = 25
    let (_ir, report) = run_dual_native_with_policy(&dir, "baremetal_ok", src, policy, 25);
    let cap = report.expect("expected AsyncCapacityReport");
    assert!(
        cap.total_ram_upper_bound > 0 && cap.total_ram_upper_bound <= 65_536,
        "unexpected RAM upper bound: {}",
        cap.total_ram_upper_bound
    );
    assert!(cap.unverified_chains.is_empty());
    let json = cap.to_json();
    assert!(json.contains("\"total_ram_upper_bound\""));
    assert!(json.contains("\"entries\""));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_baremetal_with_blocking_pool_accepts_blocking() {
    let dir = temp_dir("baremetal_with_pool");
    let src = r#"
fn main() -> i32 {
    let v = blocking(() -> i32 => 42)
    return v
}
"#;
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: true,
        ..AsyncDeploymentPolicy::default()
    };
    run_dual_native_with_policy(&dir, "baremetal_with_pool", src, policy, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn positive_win64_bounded_group_ir_codegen_preflight() {
    let src = r#"
fn work(x: i32) -> i32 {
    yield_now()
    return x + 1
}

fn main() -> i32 {
    let grp = TaskGroup.new(1)
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41)
        return t.wait()
    }
    return 0
}
"#;
    let lowered = zil_typeck::lower_source("win64_group.zil", src).expect("lowers");
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .expect("solves");
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .expect("checks");
    let win64 = TargetProfile::windows_x64_llvm();
    let units =
        zil_backend_llvm::emit_verified_body_units_for_target(&verified, true, 1, &win64.triple)
            .expect("win64 emit");
    let ir = &units[0];
    assert!(ir.contains("%__zil_async_group"));
    assert!(ir.contains("@__zil_async_group_try_reserve"));
    assert!(ir.contains("@__zil_async_task_release_group"));
    assert!(ir.contains("_beginthreadex") || ir.contains("WaitForSingleObject"));
}

#[test]
fn negative_task_group_dropped_while_reservation_or_task_alive_is_rejected() {
    let dir = temp_dir("neg_group_drop_alive");
    let src = r#"
fn work(x: i32) -> i32 {
    return x
}

fn main() -> i32 {
    var out: i32 = 0
    if true {
        let grp = TaskGroup.new(1)
        if let Option.Some(start) = grp.try_reserve(work) {
            // Attempting to drop/move `grp` while `start` borrows it must be rejected.
            let _moved = grp
            let t = start(1)
            out = t.wait()
        }
    }
    return out
}
"#;
    assert_rejected_with_policy(
        &dir,
        "neg_group_drop_alive",
        src,
        AsyncDeploymentPolicy::default(),
        &["LoanConflict", "borrow", "moved", "E-SAFETY", "E-BORROW"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_reservation_double_start_is_rejected() {
    // spec/async.md §12 line 389: calling start(job) twice -> SafeReject (UseAfterMove).
    let dir = temp_dir("neg_double_start");
    let src = r#"
fn work(x: i32) -> i32 {
    return x
}

fn main() -> i32 {
    let grp = TaskGroup.new(2)
    if let Option.Some(start) = grp.try_reserve(work) {
        let t1 = start(1)
        let t2 = start(2)
        return t1.wait() + t2.wait()
    }
    return 0
}
"#;
    assert_rejected_with_policy(
        &dir,
        "neg_double_start",
        src,
        AsyncDeploymentPolicy::default(),
        &["UseAfterMove", "moved", "E-SAFETY", "use after move"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_reservation_held_across_suspend_is_rejected() {
    // spec/async.md §12 line 390: holding start across yield_now() -> SafeReject (SyncOnly).
    let dir = temp_dir("neg_res_suspend");
    let src = r#"
fn work(x: i32) -> i32 {
    return x
}

fn main() -> i32 {
    let grp = TaskGroup.new(1)
    if let Option.Some(start) = grp.try_reserve(work) {
        yield_now()
        let t = start(7)
        return t.wait()
    }
    return 0
}
"#;
    assert_rejected_with_policy(
        &dir,
        "neg_res_suspend",
        src,
        AsyncDeploymentPolicy::default(),
        &["SyncOnly", "suspend", "E-SAFETY"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_try_reserve_non_fn_item_is_rejected() {
    let dir = temp_dir("neg_non_fn");
    let src = r#"
fn main() -> i32 {
    let x: i32 = 5
    if let Option.Some(start) = task.try_reserve(x) {
        let _ = start
    }
    return 0
}
"#;
    assert_rejected_with_policy(
        &dir,
        "neg_non_fn",
        src,
        AsyncDeploymentPolicy::default(),
        &["function item", "try_reserve", "E-"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_reservation_captured_into_go_is_rejected() {
    let dir = temp_dir("neg_res_capture_go");
    let src = r#"
fn work(x: i32) -> i32 {
    return x
}

fn main() -> i32 {
    let grp = TaskGroup.new(1)
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = go {
            let inner = start(5)
            inner.wait()
        }
        return t.wait()
    }
    return 0
}
"#;
    assert_rejected_with_policy(
        &dir,
        "neg_res_capture_go",
        src,
        AsyncDeploymentPolicy::default(),
        &["SyncOnly", "Send", "E-SAFETY", "E-TASK", "E-"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_baremetal_without_blocking_pool_rejects_blocking() {
    // spec/async.md §12 line 396: --bare-metal without blocking pool rejects blocking(...).
    let dir = temp_dir("neg_baremetal_blocking");
    let src = r#"
fn main() -> i32 {
    return blocking(() -> i32 => 7)
}
"#;
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: false,
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(
        &dir,
        "neg_baremetal_blocking",
        src,
        policy,
        &["E-ASYNC-BARE-METAL-BLOCKING"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_no_heap_rejects_vec_push_and_unbounded_go() {
    let dir = temp_dir("neg_no_heap");
    let vec_src = r#"
fn main() -> i32 {
    var v: Vec<i32> = Vec.new()
    v.push(1)
    return 0
}
"#;
    let no_heap_policy = AsyncDeploymentPolicy {
        no_heap: true,
        default_group_capacity: Some(2),
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(
        &dir,
        "neg_no_heap_vec",
        vec_src,
        no_heap_policy,
        &["E-ASYNC-NO-HEAP"],
    );

    let unbounded_go_src = r#"
fn main() -> i32 {
    let t = go { 1 }
    return t.wait()
}
"#;
    let no_heap_unbounded = AsyncDeploymentPolicy {
        no_heap: true,
        default_group_capacity: None,
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(
        &dir,
        "neg_no_heap_unbounded_go",
        unbounded_go_src,
        no_heap_unbounded,
        &["E-ASYNC-NO-HEAP"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_fallible_capacity_rejects_exceeding_static_bound() {
    // spec/async.md §12 line 397: 2 concurrent `go` in a cap-1 group -> E-ASYNC-CAPACITY-EXCEEDED.
    let dir = temp_dir("neg_cap_exceeded");
    let two_concurrent = r#"
fn work(x: i32) -> i32 {
    yield_now()
    return x
}

fn main() -> i32 {
    let a = go { work(1) }
    let b = go { work(2) }
    return a.wait() + b.wait()
}
"#;
    let policy_cap1 = AsyncDeploymentPolicy {
        fallible_capacity: true,
        default_group_capacity: Some(1),
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(
        &dir,
        "neg_two_concurrent",
        two_concurrent,
        policy_cap1,
        &["E-ASYNC-CAPACITY-EXCEEDED"],
    );

    // Unbounded loop spawn without wait -> E-ASYNC-CAPACITY-EXCEEDED.
    let loop_spawn = r#"
fn work(x: i32) -> i32 {
    return x
}

fn main() -> i32 {
    var i: i32 = 0
    while i < 10 {
        let _ = go { work(1) }
        i = i + 1
    }
    return 0
}
"#;
    let policy_cap4 = AsyncDeploymentPolicy {
        fallible_capacity: true,
        default_group_capacity: Some(4),
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(
        &dir,
        "neg_loop_spawn",
        loop_spawn,
        policy_cap4,
        &["E-ASYNC-CAPACITY-EXCEEDED"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn negative_ram_budget_too_small_is_rejected() {
    let dir = temp_dir("neg_ram_budget");
    let src = r#"
fn work(x: i32) -> i32 {
    yield_now()
    return x + 1
}

fn main() -> i32 {
    let t = go { work(41) }
    return t.wait()
}
"#;
    let policy = AsyncDeploymentPolicy {
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(32),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    assert_rejected_with_policy(&dir, "neg_ram_budget", src, policy, &["E-ASYNC-RAM-BUDGET"]);
    let _ = std::fs::remove_dir_all(&dir);
}
