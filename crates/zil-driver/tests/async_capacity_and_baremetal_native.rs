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
    yield_now();
    return a * 10 + b;
}

fn main() -> i32 {
    if let Option.Some(start) = task.try_reserve(compute) {
        let t = start(4, 2);
        return t.wait();
    }
    return 1;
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
    yield_now();
    return job.val + 7;
}

fn main() -> i32 {
    let grp: task.Group = task.Group.new(1);
    if grp.capacity() != 1 || grp.available() != 1 {
        return 10;
    }
    let j1 = Job { val: 20 };
    let j2 = Job { val: 30 };
    let r1 = grp.try_reserve(process);
    r1 match {
        Option.Some(start1) => {
            if grp.available() != 0 {
                return 11;
            }
            // Group is full while reservation is held; j2 stays intact in caller.
            if let Option.Some(_) = grp.try_reserve(process) {
                return 12;
            }
            let t1 = start1(j1);
            // Spin-yield until t1 finishes producing its result, WITHOUT calling wait().
            while !t1.is_ready() {
                yield_now();
            }
            // Result is still held in t1 -> slot MUST NOT be returned yet (§4.6, §12).
            if grp.available() != 0 {
                return 13;
            }
            if let Option.Some(_) = grp.try_reserve(process) {
                return 14;
            }
            // Now wait() extracts the result and returns the slot immediately.
            let out1 = t1.wait();
            if out1 != 27 {
                return 15;
            }
            if grp.available() != 1 {
                return 16;
            }
            // Now j2 can be reserved and executed!
            grp.try_reserve(process) match {
                Option.Some(start2) => {
                    let t2 = start2(j2);
                    let out2 = t2.wait();
                    if grp.available() != 1 {
                        return 17;
                    }
                    return out1 + out2;
                }
                Option.None() => return 18,
            }
        }
        Option.None() => return 19,
    };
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
    return x + 1;
}

fn fail_arg() -> i32!i32 {
    return .err(9);
}

fn try_launch(grp: TaskGroup^) -> i32!i32 {
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(fail_arg()!);
        return .ok(t.wait());
    }
    return .err(1);
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    // 1. Reserve and drop without calling start.
    if true {
        if let Option.Some(_unused) = grp.try_reserve(work) {
            if grp.available() != 0 {
                return 10;
            }
        } else {
            return 11;
        }
    }
    if grp.available() != 1 {
        return 12;
    }
    // 2. Reserve, fail while evaluating argument (`fail_arg()!`), verify slot returned.
    try_launch(grp^) match {
        .ok(_) => return 13,
        .err(code) => {
            if code != 9 {
                return 14;
            }
        }
    };
    if grp.available() != 1 {
        return 15;
    }
    // 3. Slot is reusable immediately.
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41);
        let res = t.wait();
        if grp.available() != 1 {
            return 16;
        }
        return res;
    }
    return 17;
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
        let _ = self.tag;
    }
}

fn slow_worker(item: Tracked) -> i32 {
    var i: i32 = 0;
    while i < 40 {
        if is_cancelled() {
            return -1;
        }
        yield_now();
        i = i + 1;
    }
    return item.tag;
}

fn quick_worker(x: i32) -> i32 {
    yield_now();
    return x * 2;
}

fn main() -> i32 {
    let grp = TaskGroup.new(2);
    if grp.capacity() != 2 || grp.available() != 2 {
        return 10;
    }
    // Fill both slots.
    if let Option.Some(s1) = grp.try_reserve(slow_worker) {
        if let Option.Some(s2) = grp.try_reserve(quick_worker) {
            if grp.available() != 0 {
                return 13;
            }
            // 3rd reservation must fail.
            if let Option.Some(_) = grp.try_reserve(quick_worker) {
                return 14;
            }
            let t1 = s1(Tracked { tag: 7 });
            let t2 = s2(15);
            // Cancel t1 (returns slot 1) and wait t2 (returns slot 2).
            let _ = t1.cancel();
            let v2 = t2.wait();
            if v2 != 30 {
                return 15;
            }
            if grp.available() != 2 {
                return 16;
            }
            // Reuse both slots cleanly across another round.
            if let Option.Some(s3) = grp.try_reserve(quick_worker) {
                if let Option.Some(s4) = grp.try_reserve(quick_worker) {
                    let t3 = s3(6);
                    let t4 = s4(15);
                    let sum = t3.wait() + t4.wait();
                    if grp.available() != 2 {
                        return 19;
                    }
                    return sum;
                }
                return 18;
            }
            return 17;
        }
        return 12;
    }
    return 11;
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
    yield_now();
    return x + 10;
}

fn main() -> i32 {
    let t = go { step(32) };
    return t.wait();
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
    yield_now();
    return n + 3;
}

fn main() -> i32 {
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < 5 {
        let t = go { tick(i) };
        acc = acc + t.wait();
        i = i + 1;
    }
    return acc;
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
    let v = blocking(() -> i32 => 42);
    return v;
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
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41);
        return t.wait();
    }
    return 0;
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
    return x;
}

fn main() -> i32 {
    var out: i32 = 0;
    if true {
        let grp = TaskGroup.new(1);
        if let Option.Some(start) = grp.try_reserve(work) {
            // Attempting to drop/move `grp` while `start` borrows it must be rejected.
            let _moved = grp;
            let t = start(1);
            out = t.wait();
        }
    }
    return out;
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
    return x;
}

fn main() -> i32 {
    let grp = TaskGroup.new(2);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t1 = start(1);
        let t2 = start(2);
        return t1.wait() + t2.wait();
    }
    return 0;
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
    return x;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(start) = grp.try_reserve(work) {
        yield_now();
        let t = start(7);
        return t.wait();
    }
    return 0;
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
    let x: i32 = 5;
    if let Option.Some(start) = task.try_reserve(x) {
        let _ = start;
    }
    return 0;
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
    return x;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = go {
            let inner = start(5);
            inner.wait()
        };
        return t.wait();
    }
    return 0;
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
    return blocking(() -> i32 => 7);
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
    var v: Vec<i32> = Vec.new();
    v.push(1);
    return 0;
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
    let t = go { 1 };
    return t.wait();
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
    yield_now();
    return x;
}

fn main() -> i32 {
    let a = go { work(1) };
    let b = go { work(2) };
    return a.wait() + b.wait();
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
    return x;
}

fn main() -> i32 {
    var i: i32 = 0;
    while i < 10 {
        let _ = go { work(1) };
        i = i + 1;
    }
    return 0;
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
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    let t = go { work(41) };
    return t.wait();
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

/// Independently compiles the actual emitted LLVM struct definitions (`%__zil_waker`,
/// `%__zil_async_scope`, `%__zil_async_group`, normal & bounded `%__zil_async_task`)
/// with Clang and verifies their physical `sizeof` bytes match the exact constants
/// used by `zil_semantics::verify_async_deployment`.
#[test]
fn physical_llvm_async_runtime_struct_sizes_match_deployment_constants() {
    let dir = temp_dir("rt_struct_sizeof");
    let clang = zil_backend_llvm::default_clang_path();

    let normal_src = r#"
fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}
fn main() -> i32 {
    let t = go { work(41) };
    return t.wait();
}
"#;
    let bounded_src = r#"
fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}
fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(41);
        return t.wait();
    }
    return 0;
}
"#;

    let emit_ir = |name: &str, src: &str| -> String {
        let lowered = zil_typeck::lower_source(name, src).expect("lowers");
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .expect("solves");
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .expect("checks");
        zil_backend_llvm::emit_verified_body_units(&verified, true, 1)
            .expect("emit IR")
            .pop()
            .unwrap()
    };

    let extract_type_defs = |ir: &str| -> String {
        ir.lines()
            .filter(|l| {
                l.starts_with("%__zil_wait_node = type ")
                    || l.starts_with("%__zil_waker = type ")
                    || l.starts_with("%__zil_timer_shard = type ")
                    || l.starts_with("%__zil_park_bucket = type ")
                    || l.starts_with("%__zil_worker_q = type ")
                    || l.starts_with("%__zil_async_scope = type ")
                    || l.starts_with("%__zil_async_group = type ")
                    || l.starts_with("%__zil_async_task = type ")
                    || l.starts_with("target triple = ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let measure_ir = |label: &str, defs: &str, probe_body: &str| -> Vec<u64> {
        let ll_path = dir.join(format!("{label}.ll"));
        let bin_path = dir.join(format!("{label}.bin"));
        let full_ll = format!(
            "{defs}\n\ndeclare i32 @printf(ptr, ...)\n@.fmt = private unnamed_addr constant [6 x i8] c\"%llu\\0A\\00\"\n\ndefine i32 @main() {{\nentry:\n{probe_body}  ret i32 0\n}}\n"
        );
        std::fs::write(&ll_path, &full_ll).expect("write probe ll");
        let status = std::process::Command::new(clang)
            .arg("-O0")
            .arg(&ll_path)
            .arg("-o")
            .arg(&bin_path)
            .status()
            .expect("run clang on sizeof probe");
        assert!(status.success(), "clang failed on sizeof probe {label}");
        let out = std::process::Command::new(&bin_path)
            .output()
            .expect("run sizeof probe");
        assert!(out.status.success(), "probe {label} exited non-zero");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().parse::<u64>().expect("parse sizeof"))
            .collect()
    };

    let normal_defs = extract_type_defs(&emit_ir("rt_norm.zil", normal_src));
    let normal_sizes = measure_ir(
        "probe_normal",
        &normal_defs,
        "  %p0 = getelementptr %__zil_waker, ptr null, i32 1\n\
  %s0 = ptrtoint ptr %p0 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s0)\n\
  %p1 = getelementptr %__zil_async_scope, ptr null, i32 1\n\
  %s1 = ptrtoint ptr %p1 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s1)\n\
  %p2 = getelementptr %__zil_async_task, ptr null, i32 1\n\
  %s2 = ptrtoint ptr %p2 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s2)\n\
  %p3 = getelementptr %__zil_wait_node, ptr null, i32 1\n\
  %s3 = ptrtoint ptr %p3 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s3)\n\
  %p4 = getelementptr %__zil_timer_shard, ptr null, i32 1\n\
  %s4 = ptrtoint ptr %p4 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s4)\n\
  %p5 = getelementptr %__zil_park_bucket, ptr null, i32 1\n\
  %s5 = ptrtoint ptr %p5 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s5)\n\
  %p6 = getelementptr %__zil_worker_q, ptr null, i32 1\n\
  %s6 = ptrtoint ptr %p6 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s6)\n",
    );
    assert_eq!(normal_sizes[0], zil_check::ASYNC_WAKER_BYTES);
    assert_eq!(normal_sizes[1], zil_check::ASYNC_SCOPE_BYTES);
    assert_eq!(normal_sizes[2], zil_check::ASYNC_TASK_HEADER_NORMAL_BYTES);
    assert_eq!(
        (normal_sizes[2] + 15) & !15,
        zil_check::ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES
    );
    assert_eq!(normal_sizes[3], zil_check::ASYNC_WAIT_NODE_BYTES);
    assert_eq!(normal_sizes[4], zil_check::ASYNC_TIMER_SHARD_BYTES);
    assert_eq!(normal_sizes[5], zil_check::ASYNC_PARK_BUCKET_BYTES);
    assert_eq!(normal_sizes[6], zil_check::ASYNC_WORKER_Q_BYTES);
    let measured_tables = normal_sizes[4] * zil_check::ASYNC_TIMER_SHARDS_COUNT
        + normal_sizes[5] * zil_check::ASYNC_PARK_BUCKETS_COUNT
        + normal_sizes[6] * zil_check::ASYNC_WORKER_QS_COUNT;
    assert_eq!(
        measured_tables,
        zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES
    );

    let bounded_defs = extract_type_defs(&emit_ir("rt_bounded.zil", bounded_src));
    let bounded_sizes = measure_ir(
        "probe_bounded",
        &bounded_defs,
        "  %p0 = getelementptr %__zil_async_group, ptr null, i32 1\n\
  %s0 = ptrtoint ptr %p0 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s0)\n\
  %p1 = getelementptr %__zil_async_task, ptr null, i32 1\n\
  %s1 = ptrtoint ptr %p1 to i64\n\
  call i32 (ptr, ...) @printf(ptr @.fmt, i64 %s1)\n",
    );
    assert_eq!(bounded_sizes[0], zil_check::ASYNC_GROUP_BYTES);
    assert_eq!(bounded_sizes[1], zil_check::ASYNC_TASK_HEADER_BOUNDED_BYTES);
    assert_eq!(
        (bounded_sizes[1] + 15) & !15,
        zil_check::ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end verification that `--no-heap` emits static BSS runtime pools with
/// ZERO `@calloc`/`@realloc`/`@free` calls in LLVM IR, recycles static task slots
/// across more sequential iterations than slot capacity, rejects heap-backed ops
/// (`x@p`, `Pool.new`, `blocking`), enforces exact RAM budget boundaries, and on
/// Linux runs with `-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc` proving zero
/// runtime heap allocation calls from the compiled ZIL binary.
#[test]
fn no_heap_static_bss_runtime_zero_calloc_verified_ir_and_runtime_interposer() {
    let dir = temp_dir("noheap_zero_calloc");
    let src = r#"
import std.task;

fn step(n: i32) -> i32 {
    yield_now();
    return n + 1;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < 6 {
        if let Option.Some(start) = grp.try_reserve(step) {
            let t = start(i);
            acc = acc + t.wait();
        } else {
            return 90;
        }
        i = i + 1;
    }
    task.sleep_ms(1);
    let g = go { step(acc) };
    return g.wait();
}
"#;
    // Expected: sum_{i=0..6} (i + 1) = 21, then step(21) = 22.
    let base_policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        fallible_capacity: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(64 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };

    let src_path = dir.join("noheap_loop.zil");
    std::fs::write(&src_path, src).expect("write noheap_loop.zil");
    let out_bin = dir.join("noheap_loop.bin");
    let report = zil_driver::compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(out_bin.clone()),
            emit_dir: Some(dir.clone()),
            async_policy: base_policy.clone(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "--no-heap build must succeed: {:?}",
        report.diagnostics
    );
    let cap = report
        .async_capacity_report
        .as_ref()
        .expect("capacity report emitted");
    assert!(
        cap.no_heap_storage.is_some(),
        "no_heap_storage plan present"
    );
    let exact_ram = cap.total_ram_upper_bound;
    assert!(
        exact_ram
            >= zil_check::NO_HEAP_TIMER_POOL_BYTES
                + zil_check::ASYNC_SCOPE_BYTES
                + zil_check::ASYNC_GROUP_BYTES
                + zil_check::ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES,
        "exact_ram ({exact_ram}) must include physical scope/group/task/timer BSS sizes"
    );

    // 1. Audit emitted LLVM IR: ZERO calls to @calloc, @malloc, @realloc, or @free.
    let ll_path = report.artifacts.get("llvm").expect("llvm IR artifact");
    let ir_text = std::fs::read_to_string(ll_path).expect("read emitted IR");
    assert!(
        ir_text.contains("@__zil_noheap_scopes")
            && ir_text.contains("@__zil_noheap_tasks")
            && ir_text.contains("@__zil_noheap_groups")
            && ir_text.contains("@__zil_timer_unlink_node_locked")
            && !ir_text.contains("@__zil_noheap_timer_slots"),
        "--no-heap IR must emit static BSS pools for scopes, tasks, groups, and intrusive timers"
    );
    for forbidden in [
        "call ptr @calloc(",
        "call ptr @malloc(",
        "call ptr @realloc(",
        "call void @free(",
    ] {
        assert!(
            !ir_text.contains(forbidden),
            "--no-heap emitted IR must not contain `{forbidden}`"
        );
    }

    // 2. Run compiled binary directly and check exact result (22).
    let run_out = std::process::Command::new(&out_bin)
        .output()
        .expect("run noheap binary");
    assert_eq!(
        run_out.status.code(),
        Some(22),
        "noheap binary exit mismatch: stderr={}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    // 3. On Linux, re-link the exact emitted `.ll` with `-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc`
    //    so any runtime heap call from the ZIL module or async runtime aborts immediately.
    #[cfg(target_os = "linux")]
    {
        let clang = zil_backend_llvm::default_clang_path();
        let wrap_c = dir.join("noheap_wrap.c");
        std::fs::write(
            &wrap_c,
            r#"
#include <stddef.h>
#include <stdlib.h>
#include <unistd.h>
void *__wrap_calloc(size_t n, size_t sz) {
    (void)n; (void)sz;
    const char msg[] = "FORBIDDEN_CALLOC_IN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(97);
}
void *__wrap_malloc(size_t sz) {
    (void)sz;
    const char msg[] = "FORBIDDEN_MALLOC_IN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(98);
}
void *__wrap_realloc(void *p, size_t sz) {
    (void)p; (void)sz;
    const char msg[] = "FORBIDDEN_REALLOC_IN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(99);
}
"#,
        )
        .expect("write noheap_wrap.c");
        let wrapped_bin = dir.join("noheap_wrapped.bin");
        let link_status = std::process::Command::new(clang)
            .arg("-O2")
            .arg("-x")
            .arg("ir")
            .arg(ll_path)
            .arg("-x")
            .arg("c")
            .arg(&wrap_c)
            .arg("-pthread")
            .arg("-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc")
            .arg("-o")
            .arg(&wrapped_bin)
            .status()
            .expect("link wrapped noheap binary");
        assert!(link_status.success(), "wrapped noheap link failed");
        let wrapped_out = std::process::Command::new(&wrapped_bin)
            .output()
            .expect("run wrapped noheap binary");
        assert_eq!(
            wrapped_out.status.code(),
            Some(22),
            "wrapped --no-heap binary triggered forbidden heap allocation! stderr={}",
            String::from_utf8_lossy(&wrapped_out.stderr)
        );
    }

    // 4. Tight boundary check: `exact_ram` succeeds; `exact_ram - 1` rejects with E-ASYNC-RAM-BUDGET.
    let exact_policy = AsyncDeploymentPolicy {
        ram_budget_bytes: Some(exact_ram),
        ..base_policy.clone()
    };
    let rep_exact = zil_driver::compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: exact_policy,
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep_exact.status, ResultCategory::Success);

    let under_policy = AsyncDeploymentPolicy {
        ram_budget_bytes: Some(exact_ram - 1),
        ..base_policy.clone()
    };
    assert_rejected_with_policy(
        &dir,
        "noheap_under_budget",
        src,
        under_policy,
        &["E-ASYNC-RAM-BUDGET"],
    );

    // 5. `--no-heap` must reject `Pool.new()` and `x@p` scope arena placement.
    let pool_src = r#"
fn main() -> i32 {
    var p: Pool<i32> = Pool.new();
    let _ = p.put(1);
    return 0;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "noheap_rejects_pool",
        pool_src,
        base_policy.clone(),
        &["E-ASYNC-NO-HEAP"],
    );

    let arena_src = r#"
fn main() -> i32 {
    let x: i32@ = 7@;
    return x.*;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "noheap_rejects_scope_arena",
        arena_src,
        base_policy,
        &["E-ASYNC-NO-HEAP"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression for `--no-heap` static task-slot reuse across heterogeneous block sizes
/// (large ~1,024 B task followed by small ~256 B task without 2x recycle abort), cross-scope
/// reclamation while the outer scope remains open, `--codegen-units 4` forcing single-unit
/// inlining (zero `@__zil_async_frame_alloc` calls), Linux `--wrap=calloc/malloc/realloc`
/// zero-heap proof, and ELF `.bss` section size coverage by `total_ram_upper_bound`.
#[test]
fn no_heap_slot_reuse_heterogeneous_sizes_cross_scope_and_elf_bss_budget() {
    let dir = temp_dir("noheap_slot_reuse_and_bss");
    let src = r#"
struct SmallRow { a0: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64, a7: i64, }
struct MidSlab { p0: SmallRow, p1: SmallRow, p2: SmallRow, p3: SmallRow, }
struct KiloBlock { b0: MidSlab, b1: MidSlab, b2: MidSlab, b3: MidSlab, }

fn make_1k(seed: i64) -> KiloBlock {
    let p = SmallRow { a0: seed, a1: seed, a2: seed, a3: seed, a4: seed, a5: seed, a6: seed, a7: seed };
    let b = MidSlab { p0: p, p1: p, p2: p, p3: p };
    return KiloBlock { b0: b, b1: b, b2: b, b3: b };
}

fn large_task(seed: i64) -> i32 {
    let buf = make_1k(seed);
    yield_now();
    if buf.b0.p0.a0 == seed && buf.b3.p3.a7 == seed {
        return 10;
    }
    return 0;
}

fn small_task(v: i32) -> i32 {
    yield_now();
    return v + 3;
}

fn inner_scope_helper(x: i32) -> i32 {
    let t = go { small_task(x) };
    return t.wait();
}

fn main() -> i32 {
    // 1. Allocate the single 1-slot static task slot for a large (>1,024 B) task and drop its handle.
    let big = go { large_task(5) };
    let r1 = big.wait();
    // 2. Reuse that SAME 1-slot static pool in the SAME scope for a much smaller (< 0.5x) task.
    let tiny = go { small_task(7) };
    let r2 = tiny.wait();
    // 3. While main's outer scope is still alive, allocate from a DIFFERENT inner scope.
    let r3 = inner_scope_helper(10);
    // 4. Reuse once more in the outer scope after inner scope drops.
    let final_t = go { small_task(r2 + r3) };
    let r4 = final_t.wait();
    // Expected: r1=10, r2=10, r3=13, r4=26 -> r1 + r4 = 36.
    return r1 + r4;
}
"#;
    let src_path = dir.join("reuse.zil");
    std::fs::write(&src_path, src).expect("write reuse.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        fallible_capacity: false,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };

    let out_bin = dir.join("reuse_cgu4.bin");
    let report = zil_driver::compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            codegen: zil_backend_llvm::CodegenOptions { units: 4, jobs: 2 },
            output: Some(out_bin.clone()),
            emit_dir: Some(dir.clone()),
            async_policy: policy,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report.status,
        ResultCategory::Success,
        "--no-heap --codegen-units 4 build failed: {:?}",
        report.diagnostics
    );
    let cap = report
        .async_capacity_report
        .as_ref()
        .expect("capacity report");
    assert_eq!(
        cap.no_heap_storage.expect("no_heap_storage").task_slots,
        1,
        "must prove reuse with literally 1 static task slot"
    );
    assert!(
        cap.static_runtime_tables_bytes >= zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES,
        "static_runtime_tables_bytes ({}) must cover 45,056 B global runtime tables",
        cap.static_runtime_tables_bytes
    );

    let ll_path = report.artifacts.get("llvm").expect("llvm IR artifact");
    let ir_text = std::fs::read_to_string(ll_path).expect("read IR");
    assert!(
        !ir_text.contains("call ptr @__zil_frame_new_"),
        "--no-heap with --codegen-units 4 must inline all child frames and never call @__zil_frame_new_*"
    );
    for forbidden in [
        "call ptr @calloc(",
        "call ptr @malloc(",
        "call ptr @realloc(",
    ] {
        assert!(
            !ir_text.contains(forbidden),
            "--no-heap IR must not contain `{forbidden}`"
        );
    }

    let run_out = std::process::Command::new(&out_bin)
        .output()
        .expect("run reuse_cgu4.bin");
    assert_eq!(
        run_out.status.code(),
        Some(36),
        "heterogeneous + cross-scope 1-slot reuse failed: status={:?} stderr={}",
        run_out.status,
        String::from_utf8_lossy(&run_out.stderr)
    );

    #[cfg(target_os = "linux")]
    {
        // Verify linked ELF `.bss` + `.tbss` size is honestly covered by `total_ram_upper_bound`.
        // Use SysV `size -A` (fail-closed) so we measure actual `.bss` + `.tbss` sections rather
        // than Berkeley `size -B`'s aggregate `NOBITS` total, which under `ld.lld` includes
        // `.relro_padding` (up to 4,095 B of virtual page gap for `PT_GNU_RELRO` protection).
        let size_out = std::process::Command::new("size")
            .arg("-A")
            .arg(&out_bin)
            .output()
            .expect("`size -A` must be available on Linux for fail-closed ELF .bss verification");
        assert!(
            size_out.status.success(),
            "`size -A` failed with status {:?}\nstderr: {}",
            size_out.status,
            String::from_utf8_lossy(&size_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&size_out.stdout);
        let mut bss_bytes = 0u64;
        let mut saw_bss = false;
        for line in stdout.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if let (Some(&sec), Some(&sz_str)) = (cols.first(), cols.get(1))
                && (sec == ".bss" || sec == ".tbss")
                && let Ok(sz) = sz_str.parse::<u64>()
            {
                if sec == ".bss" {
                    saw_bss = true;
                }
                bss_bytes += sz;
            }
        }
        assert!(
            saw_bss && bss_bytes >= zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES,
            "expected `.bss` >= {} B in `size -A` output:\n{stdout}",
            zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES
        );
        if cap.total_ram_upper_bound < bss_bytes {
            let nm_out = std::process::Command::new("nm")
                .args(["-S", "--size-sort"])
                .arg(&out_bin)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let bss_syms: String = nm_out
                .lines()
                .filter(|l| l.contains(" b ") || l.contains(" B "))
                .collect::<Vec<_>>()
                .join("\n");
            panic!(
                "total_ram_upper_bound ({}) must cover linked ELF .bss+.tbss ({bss_bytes} B); static_runtime_tables={}, static_groups={}\nsize -A:\n{stdout}\n.bss symbols:\n{bss_syms}",
                cap.total_ram_upper_bound, cap.static_runtime_tables_bytes, cap.static_groups_bytes
            );
        }

        // Re-link with --wrap=calloc,--wrap=malloc,--wrap=realloc to prove 0 runtime heap calls.
        let clang = zil_backend_llvm::default_clang_path();
        let wrap_c = dir.join("wrap.c");
        std::fs::write(
            &wrap_c,
            r#"
#include <stddef.h>
#include <unistd.h>
void *__wrap_calloc(size_t n, size_t sz) { (void)n; (void)sz; _exit(97); }
void *__wrap_malloc(size_t sz) { (void)sz; _exit(98); }
void *__wrap_realloc(void *p, size_t sz) { (void)p; (void)sz; _exit(99); }
"#,
        )
        .expect("write wrap.c");
        let wrapped_bin = dir.join("reuse_wrapped.bin");
        let link_ok = std::process::Command::new(clang)
            .arg("-O2")
            .arg("-x")
            .arg("ir")
            .arg(ll_path)
            .arg("-x")
            .arg("c")
            .arg(&wrap_c)
            .arg("-pthread")
            .arg("-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc")
            .arg("-o")
            .arg(&wrapped_bin)
            .status()
            .expect("link wrapped");
        assert!(link_ok.success(), "wrapped link failed");
        let wrapped_out = std::process::Command::new(&wrapped_bin)
            .output()
            .expect("run wrapped");
        assert_eq!(wrapped_out.status.code(), Some(36));
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies `--no-heap` statically enforces the shared `MAX_INLINE_FRAME_DEPTH` (16):
/// a 12-deep suspending chain (depth 11 <= 16) builds with `--codegen-units 4` and runs
/// with zero `@__zil_frame_new_*` calls, while an 18-deep chain (depth 17 > 16) is
/// statically rejected with `E-ASYNC-NO-HEAP` instead of compiling to a runtime `abort()`.
#[test]
fn no_heap_rejects_deep_inline_chain_exceeding_limit_and_accepts_within_limit() {
    let dir = temp_dir("noheap_inline_depth");
    let make_chain = |count: usize| -> String {
        let mut s = String::new();
        s.push_str("fn leaf(x: i32) -> i32 {\n    yield_now();\n    return x + 1;\n}\n");
        for i in 1..count {
            let prev = if i == 1 {
                "leaf".to_string()
            } else {
                format!("step_{}", i - 1)
            };
            s.push_str(&format!(
                "fn step_{i}(x: i32) -> i32 {{\n    let y = {prev}(x);\n    return y + 1;\n}}\n"
            ));
        }
        s.push_str(&format!(
            "fn main() -> i32 {{\n    return step_{}(10);\n}}\n",
            count - 1
        ));
        s
    };

    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        default_group_capacity: Some(1),
        ..AsyncDeploymentPolicy::default()
    };

    // 12 functions -> main depth = 11 <= 16 -> accepted & executes cleanly.
    let ok_src = make_chain(12);
    let ok_path = dir.join("depth12.zil");
    std::fs::write(&ok_path, &ok_src).expect("write depth12.zil");
    let ok_bin = dir.join("depth12.bin");
    let ok_rep = zil_driver::compile_path(
        &ok_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            codegen: zil_backend_llvm::CodegenOptions { units: 4, jobs: 2 },
            output: Some(ok_bin.clone()),
            emit_dir: Some(dir.clone()),
            async_policy: policy.clone(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        ok_rep.status,
        ResultCategory::Success,
        "12-deep chain must succeed under --no-heap: {:?}",
        ok_rep.diagnostics
    );
    let ll_path = ok_rep.artifacts.get("llvm").expect("llvm IR");
    let ir = std::fs::read_to_string(ll_path).expect("read IR");
    assert!(
        !ir.contains("call ptr @__zil_frame_new_"),
        "12-deep chain under --no-heap must inline every frame and never call @__zil_frame_new_*"
    );
    let out = std::process::Command::new(&ok_bin)
        .output()
        .expect("run depth12");
    assert_eq!(out.status.code(), Some(22));

    // 18 functions -> main depth = 17 > 16 -> statically rejected with E-ASYNC-NO-HEAP.
    let deep_src = make_chain(18);
    assert_rejected_with_policy(
        &dir,
        "depth18_reject",
        &deep_src,
        policy,
        &["E-ASYNC-NO-HEAP", "inline frame depth"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies host-mode `--ram-budget` honestly accounts for exact doubling bump-slab
/// allocations (e.g., 2 x >=2048 B tasks in one scope => >= 12,288 B slabs) AND the
/// 45,056 B static stackless runtime BSS tables.
#[test]
fn host_ram_budget_accounts_for_doubling_slabs_and_static_runtime_tables() {
    let dir = temp_dir("host_doubling_slab_budget");
    let src = r#"
struct SmallRow { a0: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64, a7: i64, }
struct MidSlab { p0: SmallRow, p1: SmallRow, p2: SmallRow, p3: SmallRow, }
struct KiloBlock { b0: MidSlab, b1: MidSlab, b2: MidSlab, b3: MidSlab, }
struct TwoKiloBlock { k0: KiloBlock, k1: KiloBlock, }

fn make_2k(seed: i64) -> TwoKiloBlock {
    let p = SmallRow { a0: seed, a1: seed, a2: seed, a3: seed, a4: seed, a5: seed, a6: seed, a7: seed };
    let b = MidSlab { p0: p, p1: p, p2: p, p3: p };
    let k = KiloBlock { b0: b, b1: b, b2: b, b3: b };
    return TwoKiloBlock { k0: k, k1: k };
}

fn big_worker(seed: i64) -> i32 {
    let arr = make_2k(seed);
    yield_now();
    if arr.k0.b0.p0.a0 == seed && arr.k1.b3.p3.a7 == seed {
        return 7;
    }
    return 0;
}

fn main() -> i32 {
    let a = go { big_worker(3) };
    let b = go { big_worker(4) };
    return a.wait() + b.wait();
}
"#;
    let src_path = dir.join("host_slabs.zil");
    std::fs::write(&src_path, src).expect("write host_slabs.zil");
    let policy = AsyncDeploymentPolicy {
        default_group_capacity: Some(2),
        ram_budget_bytes: Some(256 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    let rep = zil_driver::compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: policy.clone(),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "host budget verification failed: {:?}",
        rep.diagnostics
    );
    let cap = rep.async_capacity_report.as_ref().expect("capacity report");
    assert!(
        cap.static_runtime_tables_bytes >= zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES,
        "host budget must include 45,056 B static runtime tables, got {}",
        cap.static_runtime_tables_bytes
    );
    assert!(
        cap.static_groups_bytes >= 12_288 + zil_check::ASYNC_SCOPE_BYTES,
        "2 x >=2048 B tasks in host scope must budget >= 12,288 B doubling slabs + 72 B scope, got {}",
        cap.static_groups_bytes
    );
    assert_rejected_with_policy(
        &dir,
        "host_slabs_tight_reject",
        src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(cap.total_ram_upper_bound - 1),
            ..policy
        },
        &["E-ASYNC-RAM-BUDGET"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end ZIL `--no-heap` regression:
/// 1. Default static pool (`default_group_capacity = Some(1)`) exhaustion makes
///    `task.try_reserve(...)` return `Option.None` instead of succeeding and aborting on `start()`.
/// 2. Default pool (`[0..D)`) and explicit `TaskGroup` (`[D..D+G)`) are isolated (`§10.4.3`), so
///    exhausting the default pool never starves `grp.try_reserve(...)` and vice versa.
/// 3. Dropping an explicit `TaskGroup` task handle BEFORE the task finishes keeps capacity held
///    while running (`grp.available() == 0`) and immediately returns capacity upon completion
///    INSIDE the same scope (without waiting for scope exit).
/// 4. A pinned `!Send` result with custom `Drop` is dropped exactly once under `--no-heap`.
#[test]
fn no_heap_try_reserve_exhaustion_group_isolation_detached_release_and_pinned_drop() {
    let dir = temp_dir("noheap_reserve_isolation_e2e");
    let src = r#"
import std.task;

struct PinnedBox<@a> {
    val: i32,
    drops: AtomicI32^a,
}

impl<@a> !Send for PinnedBox<@a> {}

impl<@a> Drop for PinnedBox<@a> {
    fn drop(self: Self~) {
        let _ = atomic_fetch_add_ordered(self.drops, 1, MemoryOrder.SeqCst);
    }
}

fn consume_task<@s>(t: Task<@s, i32>) {
    let _ = t;
}

fn plain_work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn wait_sig_work(sig: task.Signal^, done_flag: AtomicI32^) -> i32 {
    sig.wait();
    let _ = atomic_store_ordered(done_flag, 1, MemoryOrder.SeqCst);
    return 77;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    let sig = task.Signal.new();
    let done_flag = AtomicI32.new(0);
    let pin_drops = AtomicI32.new(0);

    // 1. Default static pool capacity = 1: first `task.try_reserve` succeeds,
    //    second returns None (never aborts), while `grp.try_reserve` STILL succeeds (isolated!).
    if let Option.Some(r1) = task.try_reserve(plain_work) {
        if let Option.Some(_r2) = task.try_reserve(plain_work) {
            return 10;
        }
        if let Option.Some(g1) = grp.try_reserve(wait_sig_work) {
            if let Option.Some(_g2) = grp.try_reserve(wait_sig_work) {
                return 11;
            }
            // Start both default task and detached bounded group task BEFORE suspending
            // (a reservation is SyncOnly and cannot be held across `t1.wait()`).
            let t1 = r1(40);
            consume_task(g1(sig^, done_flag^));
            if t1.wait() != 41 {
                return 12;
            }
            // While still running, capacity MUST remain held (`available() == 0`).
            if grp.available() != 0 {
                return 13;
            }
            // Unblock the detached task so it completes inside this same scope.
            sig.fire();
            var spins: i32 = 0;
            while grp.available() == 0 && spins < 500 {
                task.sleep_ms(1);
                spins += 1;
            }
            // Capacity MUST be returned immediately on completion, before scope exit!
            if grp.available() != 1 {
                return 14;
            }
            if atomic_load_ordered(done_flag^, MemoryOrder.SeqCst) != 1 {
                return 15;
            }
            // Immediately reuse the group slot inside the SAME scope.
            if let Option.Some(g3) = grp.try_reserve(plain_work) {
                let t3 = g3(9);
                if t3.wait() != 10 {
                    return 16;
                }
            } else {
                return 17;
            }
        } else {
            return 18;
        }
    } else {
        return 19;
    }

    // 2. Verify unconsumed default reservation releases its static slot cleanly on drop.
    if let Option.Some(_unused) = task.try_reserve(plain_work) {
    } else {
        return 20;
    }
    if let Option.Some(r_again) = task.try_reserve(plain_work) {
        let t_again = r_again(2);
        if t_again.wait() != 3 {
            return 21;
        }
    } else {
        return 22;
    }

    // 3. Pinned `!Send` result dropped after completion + handle drop, then slot reused.
    if true {
        let pt = go {
            yield_now();
            return PinnedBox { val: 5, drops: pin_drops^ };
        };
        // Step pinned task to completion, then drop handle without claiming result.
        while !pt.is_ready() {
            yield_now();
        }
    }
    if atomic_load_ordered(pin_drops^, MemoryOrder.SeqCst) != 1 {
        return 23;
    }
    // Slot must now be reusable immediately.
    let t_final = go { plain_work(6) };
    if t_final.wait() != 7 {
        return 24;
    }
    return 0;
}
"#;
    let src_path = dir.join("noheap_reserve_isolation_e2e.zil");
    std::fs::write(&src_path, src).expect("write noheap_reserve_isolation_e2e.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        has_blocking_pool: false,
        no_heap: true,
        fallible_capacity: false,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
    };
    for (opt_tag, opt) in [("o0", Optimization::O0), ("o2", Optimization::O2)] {
        let out_bin = dir.join(format!("noheap_reserve_isolation_{opt_tag}.bin"));
        let rep = zil_driver::compile_path(
            &src_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend: NativeBackend::Clang,
                output: Some(out_bin.clone()),
                emit_dir: Some(dir.clone()),
                async_policy: policy.clone(),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "noheap_reserve_isolation ({opt_tag}) compile failed: {:?}",
            rep.diagnostics
        );
        assert!(
            rep.async_capacity_report.is_some(),
            "expected capacity report"
        );
        let ll_path = rep.artifacts.get("llvm").expect("llvm IR");
        let ir = std::fs::read_to_string(ll_path).expect("read IR");
        assert!(
            ir.contains("@__zil_noheap_try_reserve_slot")
                && ir.contains("@__zil_async_scope_alloc_task_reserved")
                && !ir.contains("call ptr @calloc("),
            "no-heap IR must use partitioned static reservation without heap fallback"
        );
        let run = std::process::Command::new(&out_bin)
            .output()
            .expect("run noheap_reserve_isolation");
        assert_eq!(
            run.status.code(),
            Some(0),
            "noheap_reserve_isolation ({opt_tag}) exited {:?}\nstdout: {}\nstderr: {}",
            run.status,
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Direct runtime C-harness verification against emitted `--no-heap` LLVM IR:
/// 1. Cross-thread slot reclamation of a pinned (`pinned = 1`) task NEVER executes
///    `res_drop_fn` on the reclaiming thread — both finish-then-drop and drop-then-finish
///    execute `res_drop_fn` exactly once on the owner thread (Thread A), not Thread B.
/// 2. Default static pool exhaustion causes `@__zil_async_group_try_reserve(NULL)` to
///    return `NULL`, and once reclaimed returns the exact pre-reserved slot.
/// 3. Arming 128 simultaneous timers spaced 65536 bytes apart (all hashing to the EXACT
///    SAME timer shard!) under `--no-heap` succeeds with zero `abort()`, accurate
///    `earliest_ns`, clean disarm, and full expiry draining.
#[cfg(target_os = "linux")]
#[test]
fn no_heap_runtime_pinned_owner_thread_drop_and_many_same_shard_timers() {
    let dir = temp_dir("noheap_pinned_drop_and_timers_rt");
    let zil_src = r#"
import std.task;

fn leaf(x: i32) -> i32 {
    task.sleep_ms(1);
    return x + 1;
}

fn nested(x: i32) -> i32 {
    let t = go { leaf(x) };
    return t.wait();
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(s) = grp.try_reserve(nested) {
        let t = s(1);
        return t.wait();
    }
    return 0;
}
"#;
    let zil_path = dir.join("rt_seed.zil");
    std::fs::write(&zil_path, zil_src).expect("write rt_seed.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    let bin_path = dir.join("rt_seed.bin");
    let rep = zil_driver::compile_path(
        &zil_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(bin_path),
            emit_dir: Some(dir.clone()),
            async_policy: policy,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "compile rt_seed failed: {:?}",
        rep.diagnostics
    );
    let plan = rep
        .async_capacity_report
        .as_ref()
        .and_then(|r| r.no_heap_storage)
        .expect("no_heap_storage");
    assert!(
        plan.scope_slots >= 2 && plan.default_task_slots == 1,
        "seed plan must have >=2 scope slots and 1 default slot, got {plan:?}"
    );
    let ll_path = rep.artifacts.get("llvm").expect("llvm IR");
    let ir_raw = std::fs::read_to_string(ll_path).expect("read IR");
    // Export runtime helpers and rename ZIL's C `main` so our C harness supplies `main`.
    let ir_exported = ir_raw
        .replace(
            "define i32 @main(",
            "define internal i32 @__zil_unused_main(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_new(",
            "define ptr @__zil_async_scope_new(",
        )
        .replace(
            "define internal void @__zil_async_scope_drop(",
            "define void @__zil_async_scope_drop(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_alloc_task(",
            "define ptr @__zil_async_scope_alloc_task(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_alloc_task_reserved(",
            "define ptr @__zil_async_scope_alloc_task_reserved(",
        )
        .replace(
            "define internal ptr @__zil_async_task_spawn(",
            "define ptr @__zil_async_task_spawn(",
        )
        .replace(
            "define internal i32 @__zil_async_task_step_single(",
            "define i32 @__zil_async_task_step_single(",
        )
        .replace(
            "define internal void @__zil_async_task_drop_handle(",
            "define void @__zil_async_task_drop_handle(",
        )
        .replace(
            "define internal ptr @__zil_async_group_try_reserve(",
            "define ptr @__zil_async_group_try_reserve(",
        )
        .replace(
            "define internal void @__zil_async_reservation_drop(",
            "define void @__zil_async_reservation_drop(",
        )
        .replace(
            "define internal i32 @__zil_async_sleep_arm(",
            "define i32 @__zil_async_sleep_arm(",
        )
        .replace(
            "define internal void @__zil_async_node_disarm(",
            "define void @__zil_async_node_disarm(",
        )
        .replace(
            "define internal i64 @__zil_async_timer_earliest_ns(",
            "define i64 @__zil_async_timer_earliest_ns(",
        )
        .replace(
            "define internal i32 @__zil_async_timer_pop_expired(",
            "define i32 @__zil_async_timer_pop_expired(",
        )
        .replace(
            "define internal i64 @__zil_os_now_ns(",
            "define i64 @__zil_os_now_ns(",
        );
    let rt_ll = dir.join("rt_exported.ll");
    std::fs::write(&rt_ll, ir_exported).expect("write rt_exported.ll");

    let harness_c = r#"
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void* __zil_async_scope_new(void);
extern void __zil_async_scope_drop(void* scope);
extern void* __zil_async_scope_alloc_task(void* scope, int64_t bytes);
extern void* __zil_async_scope_alloc_task_reserved(void* scope, void* res, int64_t bytes);
extern void* __zil_async_task_spawn(void* scope, void* task_mem, int32_t pinned, void* frame,
                                    void* poll_fn, void* drop_fn, void* res_ptr, void* res_drop_fn);
extern int32_t __zil_async_task_step_single(void* task);
extern void __zil_async_task_drop_handle(void* task);
extern void* __zil_async_group_try_reserve(void* grp);
extern void __zil_async_reservation_drop(void* res);
extern int32_t __zil_async_sleep_arm(void* node, int64_t deadline_ns, void* cancel_ptr);
extern void __zil_async_node_disarm(void* node);
extern int64_t __zil_async_timer_earliest_ns(void);
extern int32_t __zil_async_timer_pop_expired(void** out_buf, int32_t max_n);
extern int64_t __zil_os_now_ns(void);

static _Atomic uint64_t g_drop_tid = 0;
static _Atomic int g_drop_count = 0;
static void* g_scope_a = NULL;
static uint64_t g_tid_a = 0;
static uint64_t g_tid_b = 0;

static int32_t immediate_poll(void* frame, void* res_ptr, void* cancel_ptr) {
    (void)frame; (void)cancel_ptr;
    if (res_ptr) *(int64_t*)res_ptr = 42;
    return 0; // Ready
}

static void pinned_res_dtor(void* res_ptr) {
    (void)res_ptr;
    atomic_store(&g_drop_tid, (uint64_t)pthread_self());
    atomic_fetch_add(&g_drop_count, 1);
}

static void* thread_b_reclaim(void* arg) {
    (void)arg;
    g_tid_b = (uint64_t)pthread_self();
    void* scope_b = __zil_async_scope_new();
    void* slot = __zil_async_scope_alloc_task(scope_b, 256);
    if (!slot) return (void*)1;
    void* t = __zil_async_task_spawn(scope_b, slot, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
    __zil_async_task_step_single(t);
    __zil_async_task_drop_handle(t);
    __zil_async_scope_drop(scope_b);
    return NULL;
}

int main(void) {
    g_tid_a = (uint64_t)pthread_self();

    // Test 1a: Finish pinned task on Thread A, then drop handle on Thread A, then reclaim on Thread B.
    atomic_store(&g_drop_tid, 0);
    atomic_store(&g_drop_count, 0);
    g_scope_a = __zil_async_scope_new();
    int64_t dummy_res = 0;
    void* m1 = __zil_async_scope_alloc_task(g_scope_a, 256);
    void* t1 = __zil_async_task_spawn(g_scope_a, m1, 1, NULL, (void*)immediate_poll, NULL,
                                      &dummy_res, (void*)pinned_res_dtor);
    if (__zil_async_task_step_single(t1) != 1) return 10;
    // Before dropping handle, try_reserve(NULL) MUST return NULL because default pool (cap=1) is full.
    if (__zil_async_group_try_reserve(NULL) != NULL) return 11;
    __zil_async_task_drop_handle(t1);
    if (atomic_load(&g_drop_count) != 1 || atomic_load(&g_drop_tid) != g_tid_a) return 12;

    pthread_t tb;
    void* rv = NULL;
    if (pthread_create(&tb, NULL, thread_b_reclaim, NULL) != 0) return 13;
    pthread_join(tb, &rv);
    if (rv != NULL) return 14;
    if (atomic_load(&g_drop_count) != 1 || atomic_load(&g_drop_tid) != g_tid_a || atomic_load(&g_drop_tid) == g_tid_b) {
        return 15;
    }

    // Test 1b: Drop handle FIRST on Thread A, THEN finish pinned task on Thread A, THEN reclaim on Thread B.
    atomic_store(&g_drop_tid, 0);
    atomic_store(&g_drop_count, 0);
    void* r_def = __zil_async_group_try_reserve(NULL);
    if (!r_def) return 16;
    if (__zil_async_group_try_reserve(NULL) != NULL) return 17;
    void* m2 = __zil_async_scope_alloc_task_reserved(g_scope_a, r_def, 256);
    if (m2 != r_def) return 18;
    void* t2 = __zil_async_task_spawn(g_scope_a, m2, 1, NULL, (void*)immediate_poll, NULL,
                                      &dummy_res, (void*)pinned_res_dtor);
    __zil_async_task_drop_handle(t2);
    // Not yet finished -> dtor must NOT have run yet!
    if (atomic_load(&g_drop_count) != 0) return 19;
    if (__zil_async_task_step_single(t2) != 1) return 20;
    // Finished on Thread A with handle already dropped -> dtor MUST have run on Thread A!
    if (atomic_load(&g_drop_count) != 1 || atomic_load(&g_drop_tid) != g_tid_a) return 21;

    if (pthread_create(&tb, NULL, thread_b_reclaim, NULL) != 0) return 22;
    pthread_join(tb, &rv);
    if (rv != NULL) return 23;
    if (atomic_load(&g_drop_count) != 1 || atomic_load(&g_drop_tid) != g_tid_a) return 24;
    __zil_async_scope_drop(g_scope_a);

    // Test 2: 128 simultaneous timers spaced 65536 bytes apart (ALL hash to the EXACT SAME shard!).
    size_t stride = 65536;
    char* arena = (char*)aligned_alloc(65536, 128 * stride);
    if (!arena) return 30;
    memset(arena, 0, 128 * stride);
    int64_t now = __zil_os_now_ns();
    int64_t base_dl = now + 5000000000LL; // +5s
    for (int i = 0; i < 128; i++) {
        void* node = arena + (size_t)i * stride;
        ((int32_t*)node)[1] = -1;
        int64_t dl = base_dl + (int64_t)(127 - i) * 1000000LL;
        int32_t rc = __zil_async_sleep_arm(node, dl, NULL);
        if (rc != 1) return 31;
    }
    int64_t earliest = __zil_async_timer_earliest_ns();
    if (earliest != base_dl) return 32;
    for (int i = 1; i < 128; i += 2) {
        __zil_async_node_disarm(arena + (size_t)i * stride);
    }
    if (__zil_async_timer_earliest_ns() != base_dl + 1000000LL) return 33;
    for (int i = 0; i < 128; i += 2) {
        __zil_async_node_disarm(arena + (size_t)i * stride);
    }
    if (__zil_async_timer_earliest_ns() != 9223372036854775807LL) return 34;
    free(arena);
    return 0;
}
"#;
    let c_path = dir.join("harness.c");
    let exe_path = dir.join("harness.bin");
    std::fs::write(&c_path, harness_c).expect("write harness.c");
    let clang_status = std::process::Command::new("clang")
        .args([
            "-O1",
            "-pthread",
            rt_ll.to_str().unwrap(),
            c_path.to_str().unwrap(),
            "-o",
            exe_path.to_str().unwrap(),
        ])
        .output()
        .expect("run clang for harness");
    assert!(
        clang_status.status.success(),
        "clang harness build failed:\n{}",
        String::from_utf8_lossy(&clang_status.stderr)
    );
    let run = std::process::Command::new(&exe_path)
        .output()
        .expect("run harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "no-heap runtime harness failed with status {:?}\nstdout: {}\nstderr: {}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Host runtime slab allocator upper-bound regression:
/// Intercepts every `@calloc` inside the emitted host stackless runtime IR and verifies:
/// 1. Retaining 8 finished unwaited 2,048 B tasks (`handle_dropped == 0`) and then looping
///    64, 512, and 2,048 times allocating + finishing + dropping a 9th 2,048 B task keeps
///    cumulative bump-slab bytes at EXACTLY 28,672 B (`host_single_scope_slabs_bytes(9, 2048)`),
///    eliminating the 8-item sweep/recycle-cap leak.
/// 2. Heterogeneous size classes (512 B, 2,048 B, 256 B) with peak 4 live tasks stay strictly
///    within the multi-size-class proof `host_single_scope_slabs_bytes(4 * 3, 2048) == 61,440 B`
///    even across hundreds of alternating iterations.
/// 3. Two concurrently open scopes each allocating 2 x 2,048 B stay within
///    `2 * host_single_scope_slabs_bytes(2, 2048) == 24,576 B`.
#[cfg(target_os = "linux")]
#[test]
fn host_runtime_retained_tasks_full_sweep_slab_bound() {
    let dir = temp_dir("host_slab_upper_bound_rt");
    let src = r#"
fn worker(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    let t = go { worker(41) };
    return t.wait();
}
"#;
    let src_path = dir.join("seed.zil");
    std::fs::write(&src_path, src).expect("write seed");
    let bin_path = dir.join("seed.bin");
    let rep = zil_driver::compile_path(
        &src_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(bin_path),
            emit_dir: Some(dir.clone()),
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "compile host seed failed: {:?}",
        rep.diagnostics
    );
    let ll_path = rep.artifacts.get("llvm").expect("llvm IR");
    let raw_ir = std::fs::read_to_string(ll_path).expect("read seed IR");

    let mut exposed_ir = raw_ir
        .replace(
            "define i32 @main(",
            "define internal i32 @__zil_unused_main(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_new(",
            "define ptr @__zil_async_scope_new(",
        )
        .replace(
            "define internal void @__zil_async_scope_drop(",
            "define void @__zil_async_scope_drop(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_alloc_task(",
            "define ptr @__zil_async_scope_alloc_task(",
        )
        .replace(
            "define internal ptr @__zil_async_task_spawn(",
            "define ptr @__zil_async_task_spawn(",
        )
        .replace(
            "define internal i32 @__zil_async_task_step_single(",
            "define i32 @__zil_async_task_step_single(",
        )
        .replace(
            "define internal void @__zil_async_task_drop_handle(",
            "define void @__zil_async_task_drop_handle(",
        )
        .replace("@calloc(", "@__test_calloc(");
    assert!(
        exposed_ir.contains("@__zil_host_try_pop_recycled("),
        "host IR must emit full-scan recycle helper"
    );
    exposed_ir.push('\n');
    let rt_ll = dir.join("host_rt.ll");
    std::fs::write(&rt_ll, exposed_ir).expect("write host_rt.ll");

    let expected_9 = zil_check::host_single_scope_slabs_bytes(9, 2048).unwrap();
    let expected_het = zil_check::host_heterogeneous_scope_slabs_upper_bound(4 * 3, 2048).unwrap();
    let expected_2sc = 2 * zil_check::host_single_scope_slabs_bytes(2, 2048).unwrap();
    let expected_mix =
        zil_check::host_heterogeneous_scope_slabs_upper_bound(3 * 2, 11_264).unwrap();
    assert_eq!(expected_9, 28_672);
    assert!(expected_het >= 61_440);
    assert_eq!(expected_2sc, 24_576);
    assert!(
        (122_992..6 * 65_536).contains(&expected_mix),
        "expected_mix={expected_mix} must cover 122,992 B while staying tighter than 6*64KiB"
    );

    let harness_c = format!(
        r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static uint64_t g_slab_bytes = 0;
static uint64_t g_scope_bytes = 0;

void* __test_calloc(size_t nmemb, size_t size) {{
    uint64_t total = (uint64_t)nmemb * (uint64_t)size;
    if (total == 72) {{
        g_scope_bytes += total;
    }} else if (total >= 4096) {{
        g_slab_bytes += total;
    }}
    return calloc(nmemb, size);
}}

extern void* __zil_async_scope_new(void);
extern void __zil_async_scope_drop(void* scope);
extern void* __zil_async_scope_alloc_task(void* scope, int64_t bytes);
extern void* __zil_async_task_spawn(void* scope, void* task_mem, int32_t pinned,
                                    void* frame, void* poll_fn, void* drop_fn,
                                    void* res_ptr, void* res_drop_fn);
extern int32_t __zil_async_task_step_single(void* task);
extern void __zil_async_task_drop_handle(void* task);

static int32_t immediate_poll(void* frame, void* res, void* cancel) {{
    (void)frame; (void)res; (void)cancel;
    return 0;
}}

int main(void) {{
    // 1. Retain 8 finished unwaited 2,048 B tasks, then loop 64 / 512 / 2048 times
    //    spawning + finishing + dropping a 9th 2,048 B task.
    g_slab_bytes = 0;
    g_scope_bytes = 0;
    void* sc1 = __zil_async_scope_new();
    void* retained[8];
    for (int i = 0; i < 8; i++) {{
        void* m = __zil_async_scope_alloc_task(sc1, 2048);
        retained[i] = __zil_async_task_spawn(sc1, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(retained[i]) != 1) return 10;
    }}
    for (int iter = 1; iter <= 2048; iter++) {{
        void* m = __zil_async_scope_alloc_task(sc1, 2048);
        void* t = __zil_async_task_spawn(sc1, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(t) != 1) return 11;
        __zil_async_task_drop_handle(t);
        if (iter == 64 || iter == 512 || iter == 2048) {{
            if (g_slab_bytes != 28672ULL) {{
                fprintf(stderr, "iter=%d expected 28672 got %llu\n",
                        iter, (unsigned long long)g_slab_bytes);
                return 12;
            }}
        }}
    }}
    for (int i = 0; i < 8; i++) {{
        __zil_async_task_drop_handle(retained[i]);
    }}
    __zil_async_scope_drop(sc1);

    // 2. Heterogeneous size classes (512 B, 2048 B, 256 B) with peak 4 live tasks.
    g_slab_bytes = 0;
    void* sc2 = __zil_async_scope_new();
    const int64_t sizes[3] = {{ 512, 2048, 256 }};
    for (int round = 0; round < 120; round++) {{
        int64_t sz = sizes[round % 3];
        void* batch[4];
        for (int j = 0; j < 4; j++) {{
            void* m = __zil_async_scope_alloc_task(sc2, sz);
            batch[j] = __zil_async_task_spawn(sc2, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
            if (__zil_async_task_step_single(batch[j]) != 1) return 20;
        }}
        for (int j = 0; j < 4; j++) {{
            __zil_async_task_drop_handle(batch[j]);
        }}
    }}
    if (g_slab_bytes > {expected_het}ULL) {{
        fprintf(stderr, "heterogeneous slab bytes %llu exceeded {expected_het}\n",
                (unsigned long long)g_slab_bytes);
        return 21;
    }}
    __zil_async_scope_drop(sc2);

    // 3. Two concurrently open scopes each running 2 concurrent x 2,048 B tasks.
    g_slab_bytes = 0;
    void* sa = __zil_async_scope_new();
    void* sb = __zil_async_scope_new();
    void* ta[2];
    for (int k = 0; k < 2; k++) {{
        void* ma = __zil_async_scope_alloc_task(sa, 2048);
        ta[k] = __zil_async_task_spawn(sa, ma, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(ta[k]) != 1) return 30;
    }}
    for (int k = 0; k < 2; k++) {{
        __zil_async_task_drop_handle(ta[k]);
    }}
    void* tb[2];
    for (int k = 0; k < 2; k++) {{
        void* mb = __zil_async_scope_alloc_task(sb, 2048);
        tb[k] = __zil_async_task_spawn(sb, mb, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(tb[k]) != 1) return 31;
    }}
    for (int k = 0; k < 2; k++) {{
        __zil_async_task_drop_handle(tb[k]);
    }}
    if (g_slab_bytes != 24576ULL) {{
        fprintf(stderr, "two-scope slab bytes expected 24576 got %llu\n",
                (unsigned long long)g_slab_bytes);
        return 32;
    }}
    __zil_async_scope_drop(sb);
    __zil_async_scope_drop(sa);

    // 4. Heterogeneous doubling base-shift counterexample: 3 x 8,192 B completed+dropped,
    //    then 3 x 11,264 B in the same scope (allocates 8,208 + 16,416 + 32,832 + 65,536
    //    = 122,992 B), plus reversed order (3 x 11,264 B then 3 x 8,192 B).
    g_slab_bytes = 0;
    void* smix = __zil_async_scope_new();
    void* small_t[3];
    for (int k = 0; k < 3; k++) {{
        void* m = __zil_async_scope_alloc_task(smix, 8192);
        small_t[k] = __zil_async_task_spawn(smix, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(small_t[k]) != 1) return 40;
    }}
    for (int k = 0; k < 3; k++) {{
        __zil_async_task_drop_handle(small_t[k]);
    }}
    void* big_t[3];
    for (int k = 0; k < 3; k++) {{
        void* m = __zil_async_scope_alloc_task(smix, 11264);
        big_t[k] = __zil_async_task_spawn(smix, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(big_t[k]) != 1) return 41;
    }}
    for (int k = 0; k < 3; k++) {{
        __zil_async_task_drop_handle(big_t[k]);
    }}
    if (g_slab_bytes != 122992ULL || g_slab_bytes > {expected_mix}ULL) {{
        fprintf(stderr, "slab_mix expected 122992 <= {expected_mix}, got %llu\n",
                (unsigned long long)g_slab_bytes);
        return 42;
    }}
    __zil_async_scope_drop(smix);

    g_slab_bytes = 0;
    void* srev = __zil_async_scope_new();
    for (int k = 0; k < 3; k++) {{
        void* m = __zil_async_scope_alloc_task(srev, 11264);
        big_t[k] = __zil_async_task_spawn(srev, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(big_t[k]) != 1) return 43;
    }}
    for (int k = 0; k < 3; k++) {{
        __zil_async_task_drop_handle(big_t[k]);
    }}
    for (int k = 0; k < 3; k++) {{
        void* m = __zil_async_scope_alloc_task(srev, 8192);
        small_t[k] = __zil_async_task_spawn(srev, m, 1, NULL, (void*)immediate_poll, NULL, NULL, NULL);
        if (__zil_async_task_step_single(small_t[k]) != 1) return 44;
    }}
    for (int k = 0; k < 3; k++) {{
        __zil_async_task_drop_handle(small_t[k]);
    }}
    if (g_slab_bytes > {expected_mix}ULL) {{
        fprintf(stderr, "slab_mix reversed %llu exceeded {expected_mix}\n",
                (unsigned long long)g_slab_bytes);
        return 45;
    }}
    __zil_async_scope_drop(srev);
    return 0;
}}
"#
    );
    let c_path = dir.join("harness.c");
    let exe_path = dir.join("harness.bin");
    std::fs::write(&c_path, harness_c).expect("write harness.c");
    let clang_status = std::process::Command::new("clang")
        .args([
            "-O1",
            "-pthread",
            rt_ll.to_str().unwrap(),
            c_path.to_str().unwrap(),
            "-o",
            exe_path.to_str().unwrap(),
        ])
        .output()
        .expect("run clang for host slab harness");
    assert!(
        clang_status.status.success(),
        "clang host slab harness build failed:\n{}",
        String::from_utf8_lossy(&clang_status.stderr)
    );
    let run = std::process::Command::new(&exe_path)
        .output()
        .expect("run host slab harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "host slab harness failed with status {:?}\nstdout: {}\nstderr: {}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end host `--ram-budget` proof regressions:
/// 1. Mixed ordinary `go` (8 concurrent) + `TaskGroup.new(1)` must account for all 9 task slots
///    rather than letting `TaskGroup.new(1)` hide the 8 `go` tasks.
/// 2. Unbounded loop `go` in host mode (`no_heap = false`) with `default_group_capacity = Some(2)`
///    and `ram_budget_bytes = Some(...)` MUST be rejected (`E-ASYNC-RAM-BUDGET`).
/// 3. Concurrent `try_join` arms calling the same `TaskGroup.new(2)` helper must sum group slots
///    across arms (4 slots total, not 2).
/// 4. `TaskGroup.new(2)` inside a CFG loop under host `--ram-budget` MUST be rejected.
#[test]
fn host_ram_budget_mixed_go_group_concurrent_and_unbounded_proof() {
    let dir = temp_dir("host_ram_budget_proofs");

    // 1. Mixed 8 concurrent `go` + `TaskGroup.new(1)` with big 2,048 B payload:
    //    1 slot would only budget 4,096 B, whereas 9 slots require >= 28,672 B in slabs.
    let mixed_src = r#"
struct Row8 { a0: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64, a7: i64, }
struct Slab4 { p0: Row8, p1: Row8, p2: Row8, p3: Row8, }
struct BlockK { b0: Slab4, b1: Slab4, b2: Slab4, b3: Slab4, }
struct Block2K { k0: BlockK, k1: BlockK, }

fn make_pad(seed: i64) -> Block2K {
    let p = Row8 { a0: seed, a1: seed, a2: seed, a3: seed, a4: seed, a5: seed, a6: seed, a7: seed };
    let b = Slab4 { p0: p, p1: p, p2: p, p3: p };
    let k = BlockK { b0: b, b1: b, b2: b, b3: b };
    return Block2K { k0: k, k1: k };
}

fn big_work(seed: i64, ret_val: i32) -> i32 {
    let pad = make_pad(seed);
    yield_now();
    if pad.k0.b0.p0.a0 == seed {
        return ret_val;
    }
    return 0;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    let t1 = go { big_work(1, 2) };
    let t2 = go { big_work(2, 3) };
    let t3 = go { big_work(3, 4) };
    let t4 = go { big_work(4, 5) };
    let t5 = go { big_work(5, 6) };
    let t6 = go { big_work(6, 7) };
    let t7 = go { big_work(7, 8) };
    let t8 = go { big_work(8, 9) };
    var acc: i32 = 0;
    if let Option.Some(s) = grp.try_reserve(big_work) {
        let tg = s(9, 10);
        acc = acc + tg.wait();
    }
    acc = acc + t1.wait() + t2.wait() + t3.wait() + t4.wait();
    acc = acc + t5.wait() + t6.wait() + t7.wait() + t8.wait();
    return acc;
}
"#;
    let mixed_path = dir.join("mixed_probe.zil");
    std::fs::write(&mixed_path, mixed_src).expect("write mixed_probe");
    let mixed_probe = zil_driver::compile_path(
        &mixed_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                emit_capacity_report: true,
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        mixed_probe.status,
        ResultCategory::Success,
        "verify mixed go+group failed: {:?}",
        mixed_probe.diagnostics
    );
    let mixed_rep = mixed_probe
        .async_capacity_report
        .expect("mixed async_capacity_report");
    assert!(
        mixed_rep.static_groups_bytes >= 28_672,
        "mixed 8 go + TaskGroup(1) must reserve slabs for all 9 tasks (>= 28,672 B), got {}",
        mixed_rep.static_groups_bytes
    );
    // Exact upper bound succeeds natively; budget - 1 fails with E-ASYNC-RAM-BUDGET.
    run_dual_native_with_policy(
        &dir,
        "mixed_go_group",
        mixed_src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(mixed_rep.total_ram_upper_bound),
            emit_capacity_report: true,
            ..AsyncDeploymentPolicy::default()
        },
        54,
    );
    assert_rejected_with_policy(
        &dir,
        "mixed_go_group_tight",
        mixed_src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(mixed_rep.total_ram_upper_bound - 1),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-RAM-BUDGET"],
    );

    // 2. Host unbounded loop `go` with `default_group_capacity = Some(2)` (no `--no-heap`) MUST fail!
    let unbounded_host_src = r#"
fn tick(x: i32) -> i32 {
    yield_now();
    return x;
}

fn main() -> i32 {
    var i: i32 = 0;
    while i < 16 {
        let _t = go { tick(1) };
        i = i + 1;
    }
    return 0;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "host_unbounded_with_default_cap",
        unbounded_host_src,
        AsyncDeploymentPolicy {
            default_group_capacity: Some(2),
            ram_budget_bytes: Some(1_000_000),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-RAM-BUDGET", "unbounded"],
    );

    // 3. Concurrent `try_join` arms both calling the same `TaskGroup.new(2)` helper:
    //    must sum group slots across both arms (4 total, not static single-site 2).
    let concurrent_grp_src = r#"
import std.task;

struct Row8 { a0: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64, a7: i64, }
struct Slab4 { p0: Row8, p1: Row8, p2: Row8, p3: Row8, }
struct BlockK { b0: Slab4, b1: Slab4, b2: Slab4, b3: Slab4, }
struct Block2K { k0: BlockK, k1: BlockK, }

fn make_pad(seed: i64) -> Block2K {
    let p = Row8 { a0: seed, a1: seed, a2: seed, a3: seed, a4: seed, a5: seed, a6: seed, a7: seed };
    let b = Slab4 { p0: p, p1: p, p2: p, p3: p };
    let k = BlockK { b0: b, b1: b, b2: b, b3: b };
    return Block2K { k0: k, k1: k };
}

fn work(seed: i64, ret_val: i32) -> i32 {
    let pad = make_pad(seed);
    yield_now();
    if pad.k0.b0.p0.a0 == seed {
        return ret_val;
    }
    return 0;
}

fn run_pair(base: i32) -> i32!i32 {
    let grp = TaskGroup.new(2);
    var total: i32 = 0;
    if let Option.Some(s1) = grp.try_reserve(work) {
        if let Option.Some(s2) = grp.try_reserve(work) {
            let t1 = s1(1, base);
            let t2 = s2(2, base + 1);
            total = t1.wait() + t2.wait();
        }
    }
    return .ok(total);
}

fn main() -> i32 {
    task.try_join(() => run_pair(10), () => run_pair(20)) match {
        .ok((a, b)) => return a + b,
        .err(_) => return 99,
    };
}
"#;
    let cg_path = dir.join("concurrent_grp.zil");
    std::fs::write(&cg_path, concurrent_grp_src).expect("write concurrent_grp.zil");
    // Single-site 2 slots for 1 scope would only need 12,288 B; 2 concurrent arms with 4 slots
    // and 2 live scopes must exceed 12,288 B (specifically >= 2 * 12,288 = 24,576 B).
    let tight_budget = zil_check::ASYNC_RUNTIME_GLOBAL_TABLES_BYTES
        + zil_check::ASYNC_RUNTIME_MISC_GLOBALS_BYTES
        + 18_000;
    let tight_rep = zil_driver::compile_path(
        &cg_path,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: AsyncDeploymentPolicy {
                ram_budget_bytes: Some(tight_budget),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        tight_rep.status,
        ResultCategory::SafeReject,
        "concurrent try_join TaskGroup arms must exceed single-site 2-slot budget: {:?}",
        tight_rep.diagnostics
    );
    assert!(
        tight_rep
            .diagnostics
            .iter()
            .any(|d| d.code == "E-ASYNC-RAM-BUDGET" || d.message.contains("E-ASYNC-RAM-BUDGET")),
        "expected E-ASYNC-RAM-BUDGET, got: {:?}",
        tight_rep.diagnostics
    );
    // With adequate budget it compiles and runs cleanly.
    let cg_exe = dir.join(format!("concurrent_grp{}", std::env::consts::EXE_SUFFIX));
    let rep = zil_driver::compile_path(
        &cg_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            output: Some(cg_exe.clone()),
            emit_dir: Some(dir.clone()),
            async_policy: AsyncDeploymentPolicy {
                ram_budget_bytes: Some(256_000),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "compile concurrent_grp with sufficient budget failed: {:?}",
        rep.diagnostics
    );
    let run = std::process::Command::new(&cg_exe)
        .output()
        .expect("run concurrent_grp");
    // (10 + 11) + (20 + 21) = 62
    assert_eq!(run.status.code(), Some(62));

    // 4. `TaskGroup.new(2)` inside a CFG loop under host `--ram-budget` MUST be rejected.
    let loop_grp_src = r#"
fn step(x: i32) -> i32 {
    yield_now();
    return x;
}

fn main() -> i32 {
    var i: i32 = 0;
    while i < 4 {
        let cur: i32 = i;
        let g = TaskGroup.new(2);
        if let Option.Some(s) = g.try_reserve(step) {
            let t = s(cur);
            let _ = t.wait();
        }
        i = i + 1;
    }
    return 0;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "loop_task_group_budget",
        loop_grp_src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(1_000_000),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-RAM-BUDGET", "loop"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Controlled `--no-heap` runtime C-harness regression verifying unified explicit `TaskGroup`
/// physical-slot reservation and post-quiesce release:
/// 1. `groupwalk`: detached explicit-group task finishes (`available() == 1`); a sibling pinned
///    task in the same scope reserves and starts from that group under (a) direct `step_single`,
///    (b) parent `scope_step_pinned` walk, and (c) parent `scope_poll_drain` drain — all succeed
///    without `SIGABRT`.
///    Also verifies that if a task finishes DURING an active scope walk (`scope_busy > 0`),
///    `try_reserve(grp)` cleanly returns `NULL` (rolling back `available`) instead of aborting
///    in `start()`, and succeeds immediately once the walk exits.
/// 2. `window`: pauses a worker thread inside `wake_sc` (after `drop_result`, BEFORE `mark_q`)
///    for a detached explicit-group task and verifies `available() == 0` and `try_reserve == NULL`
///    while unquiesced, then `available() == 1` and exact slot reuse once quiesced.
/// 3. Unconsumed explicit-group reservation drop frees both the physical slot and group count.
#[cfg(target_os = "linux")]
#[test]
fn no_heap_runtime_group_reservation_walk_drain_and_finish_window_safety() {
    let dir = temp_dir("noheap_group_walk_window_rt");
    let zil_src = r#"
import std.task;

fn leaf(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn nested(x: i32) -> i32 {
    let t = go { leaf(x) };
    return t.wait();
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);
    if let Option.Some(s) = grp.try_reserve(nested) {
        let t = s(1);
        return t.wait();
    }
    return 0;
}
"#;
    let zil_path = dir.join("seed.zil");
    std::fs::write(&zil_path, zil_src).expect("write seed.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    let bin_path = dir.join("seed.bin");
    let rep = zil_driver::compile_path(
        &zil_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(bin_path),
            emit_dir: Some(dir.clone()),
            async_policy: policy,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep.status,
        ResultCategory::Success,
        "compile seed failed: {:?}",
        rep.diagnostics
    );
    let ll_path = rep.artifacts.get("llvm").expect("llvm IR");
    let ir_raw = std::fs::read_to_string(ll_path).expect("read seed IR");

    // Expose runtime entrypoints and interpose `@__zil_async_wake_addr` for controlled pause in `wake_sc`.
    let ir_exported = ir_raw
        .replace(
            "define i32 @main(",
            "define internal i32 @__zil_unused_main(",
        )
        .replace(
            "define internal void @__zil_async_wake_addr(",
            "define void @__zil_async_wake_addr_real(",
        )
        .replace(
            "call void @__zil_async_wake_addr(",
            "call void @__test_wake_addr(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_new(",
            "define ptr @__zil_async_scope_new(",
        )
        .replace(
            "define internal void @__zil_async_scope_drop(",
            "define void @__zil_async_scope_drop(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_alloc_task(",
            "define ptr @__zil_async_scope_alloc_task(",
        )
        .replace(
            "define internal ptr @__zil_async_scope_alloc_task_reserved(",
            "define ptr @__zil_async_scope_alloc_task_reserved(",
        )
        .replace(
            "define internal ptr @__zil_async_task_spawn(",
            "define ptr @__zil_async_task_spawn(",
        )
        .replace(
            "define internal ptr @__zil_async_task_spawn_reserved(",
            "define ptr @__zil_async_task_spawn_reserved(",
        )
        .replace(
            "define internal i32 @__zil_async_task_step_single(",
            "define i32 @__zil_async_task_step_single(",
        )
        .replace(
            "define internal void @__zil_async_task_finish(",
            "define void @__zil_async_task_finish(",
        )
        .replace(
            "define internal i1 @__zil_async_scope_step_pinned(",
            "define i1 @__zil_async_scope_step_pinned(",
        )
        .replace(
            "define internal i1 @__zil_async_scope_poll_drain(",
            "define i1 @__zil_async_scope_poll_drain(",
        )
        .replace(
            "define internal void @__zil_async_task_drop_handle(",
            "define void @__zil_async_task_drop_handle(",
        )
        .replace(
            "define internal i32 @__zil_async_task_scope_epoch(",
            "define i32 @__zil_async_task_scope_epoch(",
        )
        .replace(
            "define internal ptr @__zil_async_group_new(",
            "define ptr @__zil_async_group_new(",
        )
        .replace(
            "define internal void @__zil_async_group_drop(",
            "define void @__zil_async_group_drop(",
        )
        .replace(
            "define internal i64 @__zil_async_group_available(",
            "define i64 @__zil_async_group_available(",
        )
        .replace(
            "define internal ptr @__zil_async_group_try_reserve(",
            "define ptr @__zil_async_group_try_reserve(",
        )
        .replace(
            "define internal void @__zil_async_reservation_drop(",
            "define void @__zil_async_reservation_drop(",
        )
        .replace(
            "define internal void @__zil_noheap_scope_walk_enter(",
            "define void @__zil_noheap_scope_walk_enter(",
        )
        .replace(
            "define internal void @__zil_noheap_scope_walk_exit(",
            "define void @__zil_noheap_scope_walk_exit(",
        );
    let mut full_ir = ir_exported;
    full_ir.push_str("\ndeclare void @__test_wake_addr(ptr, i1)\n");
    let rt_ll = dir.join("noheap_group_rt.ll");
    std::fs::write(&rt_ll, full_ir).expect("write noheap_group_rt.ll");

    let harness_c = r#"
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern void __zil_async_wake_addr_real(void* addr, bool all);
extern void* __zil_async_scope_new(void);
extern void __zil_async_scope_drop(void* scope);
extern void* __zil_async_scope_alloc_task(void* scope, int64_t bytes);
extern void* __zil_async_scope_alloc_task_reserved(void* scope, void* res, int64_t bytes);
extern void* __zil_async_task_spawn(void* scope, void* task_mem, int32_t pinned,
                                    void* frame, void* poll_fn, void* drop_fn,
                                    void* res_ptr, void* res_drop_fn);
extern void* __zil_async_task_spawn_reserved(void* scope, void* res, void* task_mem, int32_t pinned,
                                             void* frame, void* poll_fn, void* drop_fn,
                                             void* res_ptr, void* res_drop_fn);
extern int32_t __zil_async_task_step_single(void* task);
extern void __zil_async_task_finish(void* task, int32_t pst);
extern bool __zil_async_scope_step_pinned(void* scope, void* skip);
extern bool __zil_async_scope_poll_drain(void* scope, void* node);
extern void __zil_async_task_drop_handle(void* task);
extern int32_t __zil_async_task_scope_epoch(void* task);
extern void* __zil_async_group_new(int64_t cap);
extern void __zil_async_group_drop(void* g);
extern int64_t __zil_async_group_available(void* g);
extern void* __zil_async_group_try_reserve(void* g);
extern void __zil_async_reservation_drop(void* res);
extern void __zil_noheap_scope_walk_enter(void* scope);
extern void __zil_noheap_scope_walk_exit(void* scope);

static pthread_mutex_t g_win_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_win_cv = PTHREAD_COND_INITIALIZER;
static bool g_arm_pause = false;
static bool g_in_wake = false;
static bool g_release_wake = false;

void __test_wake_addr(void* addr, bool all) {
    pthread_mutex_lock(&g_win_mu);
    if (g_arm_pause) {
        g_arm_pause = false;
        g_in_wake = true;
        pthread_cond_broadcast(&g_win_cv);
        while (!g_release_wake) {
            pthread_cond_wait(&g_win_cv, &g_win_mu);
        }
    }
    pthread_mutex_unlock(&g_win_mu);
    __zil_async_wake_addr_real(addr, all);
}

static int32_t immediate_poll(void* frame, void* res, void* cancel) {
    (void)frame; (void)res; (void)cancel;
    return 0;
}

typedef struct {
    void* grp;
    void* reused_slot;
    int rc;
} SiblingCtx;

static int32_t sibling_reserve_and_start_poll(void* frame, void* res, void* cancel) {
    (void)res; (void)cancel;
    SiblingCtx* ctx = (SiblingCtx*)frame;
    void* child_sc = __zil_async_scope_new();
    void* r = __zil_async_group_try_reserve(ctx->grp);
    if (!r) {
        ctx->rc = 1;
        __zil_async_scope_drop(child_sc);
        return 0;
    }
    void* m = __zil_async_scope_alloc_task_reserved(child_sc, r, 256);
    if (!m) {
        ctx->rc = 2;
        __zil_async_scope_drop(child_sc);
        return 0;
    }
    ctx->reused_slot = m;
    void* t = __zil_async_task_spawn_reserved(child_sc, r, m, 1, NULL,
                                              (void*)immediate_poll, NULL, NULL, NULL);
    if (__zil_async_task_step_single(t) != 1) {
        ctx->rc = 3;
        __zil_async_scope_drop(child_sc);
        return 0;
    }
    __zil_async_task_drop_handle(t);
    uint64_t drain_node[8];
    memset(drain_node, 0, sizeof(drain_node));
    ((int32_t*)drain_node)[1] = -1;
    if (!__zil_async_scope_poll_drain(child_sc, drain_node)) {
        ctx->rc = 4;
        __zil_async_scope_drop(child_sc);
        return 0;
    }
    __zil_async_scope_drop(child_sc);
    ctx->rc = 0;
    return 0;
}

// Run Test 1 (`groupwalk`) in all 3 modes: 0=direct, 1=scope_step_pinned, 2=scope_poll_drain.
static int run_groupwalk_mode(int mode) {
    void* sc = __zil_async_scope_new();
    void* grp = __zil_async_group_new(1);

    // First verify unconsumed reservation drop frees physical slot & group count.
    void* r0 = __zil_async_group_try_reserve(grp);
    if (!r0 || __zil_async_group_available(grp) != 0) return 10;
    if (__zil_async_group_try_reserve(grp) != NULL) return 11;
    __zil_async_reservation_drop(r0);
    if (__zil_async_group_available(grp) != 1) return 12;

    // Launch 256 B task in grp, drop handle, advance to completion.
    void* r1 = __zil_async_group_try_reserve(grp);
    if (!r1) return 13;
    void* m1 = __zil_async_scope_alloc_task_reserved(sc, r1, 256);
    void* t1 = __zil_async_task_spawn_reserved(sc, r1, m1, 1, NULL,
                                               (void*)immediate_poll, NULL, NULL, NULL);
    __zil_async_task_drop_handle(t1);
    if (__zil_async_task_step_single(t1) != 1) return 14;
    if (__zil_async_group_available(grp) != 1) return 15;

    // Spawn sibling pinned task in default pool that reserves & starts from `grp` in a child scope.
    SiblingCtx ctx = { grp, NULL, -1 };
    void* m2 = __zil_async_scope_alloc_task(sc, 256);
    void* t2 = __zil_async_task_spawn(sc, m2, 1, &ctx,
                                      (void*)sibling_reserve_and_start_poll, NULL, NULL, NULL);
    uint64_t drain_node[8];
    memset(drain_node, 0, sizeof(drain_node));
    ((int32_t*)drain_node)[1] = -1;

    if (mode == 0) {
        if (__zil_async_task_step_single(t2) != 1) return 20;
    } else if (mode == 1) {
        __zil_async_scope_step_pinned(sc, NULL);
    } else {
        if (!__zil_async_scope_poll_drain(sc, drain_node)) return 21;
    }
    if (ctx.rc != 0 || ctx.reused_slot != m1) return 22 + mode;
    if (__zil_async_group_available(grp) != 1) return 25;

    if (mode != 2) {
        __zil_async_task_drop_handle(t2);
        if (!__zil_async_scope_poll_drain(sc, drain_node)) return 26;
    }
    __zil_async_scope_drop(sc);
    __zil_async_group_drop(grp);
    return 0;
}

// Test 1b: task completes DURING an active scope walk (`scope_busy > 0`):
// try_reserve MUST return NULL cleanly (never SIGABRT) while busy, and succeed once walk exits.
static int run_busy_during_finish_test(void) {
    void* sc = __zil_async_scope_new();
    void* grp = __zil_async_group_new(1);
    void* r1 = __zil_async_group_try_reserve(grp);
    if (!r1) return 30;
    void* m1 = __zil_async_scope_alloc_task_reserved(sc, r1, 256);
    void* t1 = __zil_async_task_spawn_reserved(sc, r1, m1, 1, NULL,
                                               (void*)immediate_poll, NULL, NULL, NULL);
    __zil_noheap_scope_walk_enter(sc);
    __zil_async_task_drop_handle(t1);
    if (__zil_async_task_step_single(t1) != 1) return 31;
    // Scope is actively being walked -> slot cannot be unlinked yet -> available() stays 0 and try_reserve MUST return NULL cleanly!
    if (__zil_async_group_try_reserve(grp) != NULL) return 32;
    if (__zil_async_group_available(grp) != 0) return 33;
    __zil_noheap_scope_walk_exit(sc);

    // Immediately after walk exits, walk_exit flushes RECLAIMABLE task -> available() == 1 and try_reserve reclaims `m1`!
    if (__zil_async_group_available(grp) != 1) return 34;
    void* r2 = __zil_async_group_try_reserve(grp);
    if (r2 != m1) return 35;
    __zil_async_reservation_drop(r2);
    if (__zil_async_group_available(grp) != 1) return 36;

    uint64_t drain_node[8];
    memset(drain_node, 0, sizeof(drain_node));
    ((int32_t*)drain_node)[1] = -1;
    if (!__zil_async_scope_poll_drain(sc, drain_node)) return 36;
    __zil_async_scope_drop(sc);
    __zil_async_group_drop(grp);
    return 0;
}

// Test 2 (`window`): pause worker thread in `wake_sc` BEFORE `mark_q`.
static void* finish_worker(void* arg) {
    __zil_async_task_finish(arg, 0);
    return NULL;
}

static int run_finish_quiesce_window_test(void) {
    void* sc = __zil_async_scope_new();
    void* grp = __zil_async_group_new(1);
    void* r1 = __zil_async_group_try_reserve(grp);
    if (!r1) return 40;
    void* m1 = __zil_async_scope_alloc_task_reserved(sc, r1, 256);
    void* t1 = __zil_async_task_spawn_reserved(sc, r1, m1, 1, NULL,
                                               (void*)immediate_poll, NULL, NULL, NULL);
    // Register scope epoch waiter so `task_finish` enters `wake_sc` before `mark_q`.
    (void)__zil_async_task_scope_epoch(t1);
    __zil_async_task_drop_handle(t1);

    pthread_mutex_lock(&g_win_mu);
    g_arm_pause = true;
    g_in_wake = false;
    g_release_wake = false;
    pthread_mutex_unlock(&g_win_mu);

    pthread_t th;
    if (pthread_create(&th, NULL, finish_worker, t1) != 0) return 41;

    pthread_mutex_lock(&g_win_mu);
    while (!g_in_wake) {
        pthread_cond_wait(&g_win_cv, &g_win_mu);
    }
    pthread_mutex_unlock(&g_win_mu);

    // Worker is paused in `wake_sc` BEFORE `mark_q`:
    // task is NOT quiesced -> available() MUST still be 0 and try_reserve MUST return NULL!
    if (__zil_async_task_step_single(t1) != 0) return 42;
    if (__zil_async_group_available(grp) != 0) return 43;
    if (__zil_async_group_try_reserve(grp) != NULL) return 44;

    // Release worker so `mark_q` completes.
    pthread_mutex_lock(&g_win_mu);
    g_release_wake = true;
    pthread_cond_broadcast(&g_win_cv);
    pthread_mutex_unlock(&g_win_mu);
    pthread_join(th, NULL);

    // After quiescence, available() == 1 and try_reserve + start immediately reuse `m1`!
    if (__zil_async_group_available(grp) != 1) return 45;
    void* r2 = __zil_async_group_try_reserve(grp);
    if (r2 != m1) return 46;
    void* m2 = __zil_async_scope_alloc_task_reserved(sc, r2, 256);
    if (m2 != m1) return 47;
    void* t2 = __zil_async_task_spawn_reserved(sc, r2, m2, 1, NULL,
                                               (void*)immediate_poll, NULL, NULL, NULL);
    if (__zil_async_task_step_single(t2) != 1) return 48;
    __zil_async_task_drop_handle(t2);
    if (__zil_async_group_available(grp) != 1) return 49;

    uint64_t drain_node[8];
    memset(drain_node, 0, sizeof(drain_node));
    ((int32_t*)drain_node)[1] = -1;
    if (!__zil_async_scope_poll_drain(sc, drain_node)) return 50;
    __zil_async_scope_drop(sc);
    __zil_async_group_drop(grp);
    return 0;
}

// Test 3 (`stale_handle_aba`): prove that a paused `task_drop_handle` holding the HANDLE
// token prevents premature slot/capacity release and NEVER steals capacity from a reused slot,
// followed by a 1,000-iteration concurrent `task_finish` vs `task_drop_handle` race hammer.
static pthread_mutex_t g_aba_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_aba_cv = PTHREAD_COND_INITIALIZER;
static bool g_aba_pause_drop = false;
static bool g_aba_in_drop = false;
static bool g_aba_release_drop = false;
static int g_aba_drops = 0;

static void aba_res_drop(void* res_ptr) {
    (void)res_ptr;
    pthread_mutex_lock(&g_aba_mu);
    g_aba_drops += 1;
    if (g_aba_pause_drop) {
        g_aba_in_drop = true;
        pthread_cond_broadcast(&g_aba_cv);
        while (!g_aba_release_drop) {
            pthread_cond_wait(&g_aba_cv, &g_aba_mu);
        }
        g_aba_pause_drop = false;
    }
    pthread_mutex_unlock(&g_aba_mu);
}

static void* drop_handle_worker(void* arg) {
    __zil_async_task_drop_handle(arg);
    return NULL;
}

static int run_stale_handle_aba_test(void) {
    void* sc = __zil_async_scope_new();
    void* grp = __zil_async_group_new(1);

    // Part A: deterministic barrier inside `task_drop_handle` while `task_finish` completes `mark_q`.
    void* r1 = __zil_async_group_try_reserve(grp);
    if (!r1) return 60;
    void* m1 = __zil_async_scope_alloc_task_reserved(sc, r1, 256);
    if (!m1) return 61;
    void* t1 = __zil_async_task_spawn_reserved(sc, r1, m1, 1, NULL,
                                               (void*)immediate_poll, NULL, (void*)0x1234, (void*)aba_res_drop);
    (void)__zil_async_task_scope_epoch(t1);
    pthread_mutex_lock(&g_win_mu);
    g_arm_pause = true;
    g_in_wake = false;
    g_release_wake = false;
    pthread_mutex_unlock(&g_win_mu);

    pthread_t th_fin;
    if (pthread_create(&th_fin, NULL, finish_worker, t1) != 0) return 62;
    pthread_mutex_lock(&g_win_mu);
    while (!g_in_wake) pthread_cond_wait(&g_win_cv, &g_win_mu);
    pthread_mutex_unlock(&g_win_mu);

    pthread_mutex_lock(&g_aba_mu);
    g_aba_drops = 0;
    g_aba_pause_drop = true;
    g_aba_in_drop = false;
    g_aba_release_drop = false;
    pthread_mutex_unlock(&g_aba_mu);

    pthread_t th_dh;
    if (pthread_create(&th_dh, NULL, drop_handle_worker, t1) != 0) return 63;
    pthread_mutex_lock(&g_aba_mu);
    while (!g_aba_in_drop) pthread_cond_wait(&g_aba_cv, &g_aba_mu);
    pthread_mutex_unlock(&g_aba_mu);

    // Release `task_finish` so `mark_q` sets QUIESCED (1) while `drop_handle` still holds HANDLE token!
    pthread_mutex_lock(&g_win_mu);
    g_release_wake = true;
    pthread_cond_broadcast(&g_win_cv);
    pthread_mutex_unlock(&g_win_mu);
    pthread_join(th_fin, NULL);

    // HANDLE_RELEASED (4) is NOT set -> slot & group capacity MUST NOT be released yet!
    if (__zil_async_group_available(grp) != 0) return 64;
    if (__zil_async_group_try_reserve(grp) != NULL) return 65;

    // Release `drop_handle` -> becomes unique last-out and atomically releases slot + group capacity.
    pthread_mutex_lock(&g_aba_mu);
    g_aba_release_drop = true;
    pthread_cond_broadcast(&g_aba_cv);
    pthread_mutex_unlock(&g_aba_mu);
    pthread_join(th_dh, NULL);

    if (g_aba_drops != 1) return 66;
    if (__zil_async_group_available(grp) != 1) return 67;

    // Immediately reuse `m1` for generation 2 and verify intact capacity.
    void* r2 = __zil_async_group_try_reserve(grp);
    if (r2 != m1) return 68;
    void* m2 = __zil_async_scope_alloc_task_reserved(sc, r2, 256);
    if (m2 != m1) return 69;
    void* t2 = __zil_async_task_spawn_reserved(sc, r2, m2, 1, NULL,
                                               (void*)immediate_poll, NULL, (void*)0x5678, (void*)aba_res_drop);
    if (__zil_async_group_available(grp) != 0) return 70;
    if (__zil_async_task_step_single(t2) != 1) return 71;
    __zil_async_task_drop_handle(t2);
    if (g_aba_drops != 2) return 72;
    if (__zil_async_group_available(grp) != 1) return 73;

    // Part B: 1,000-iteration concurrent `task_finish` vs `task_drop_handle` race hammer.
    for (int iter = 0; iter < 1000; iter++) {
        void* ri = __zil_async_group_try_reserve(grp);
        if (ri != m1) return 80;
        void* mi = __zil_async_scope_alloc_task_reserved(sc, ri, 256);
        if (mi != m1) return 81;
        void* ti = __zil_async_task_spawn_reserved(sc, ri, mi, 1, NULL,
                                                   (void*)immediate_poll, NULL, (void*)0x9999, (void*)aba_res_drop);
        pthread_t tf;
        if (pthread_create(&tf, NULL, finish_worker, ti) != 0) return 82;
        __zil_async_task_drop_handle(ti);
        pthread_join(tf, NULL);
        if (__zil_async_group_available(grp) != 1) return 83;
    }
    if (g_aba_drops != 1002) return 84;

    uint64_t drain_node[8];
    memset(drain_node, 0, sizeof(drain_node));
    ((int32_t*)drain_node)[1] = -1;
    if (!__zil_async_scope_poll_drain(sc, drain_node)) return 85;
    __zil_async_scope_drop(sc);
    __zil_async_group_drop(grp);
    return 0;
}

int main(void) {
    for (int mode = 0; mode < 3; mode++) {
        int rc = run_groupwalk_mode(mode);
        if (rc != 0) {
            fprintf(stderr, "groupwalk mode %d failed with %d\n", mode, rc);
            return rc;
        }
    }
    int rc_busy = run_busy_during_finish_test();
    if (rc_busy != 0) {
        fprintf(stderr, "busy_during_finish failed with %d\n", rc_busy);
        return rc_busy;
    }
    int rc_win = run_finish_quiesce_window_test();
    if (rc_win != 0) {
        fprintf(stderr, "finish_quiesce_window failed with %d\n", rc_win);
        return rc_win;
    }
    int rc_aba = run_stale_handle_aba_test();
    if (rc_aba != 0) {
        fprintf(stderr, "stale_handle_aba failed with %d\n", rc_aba);
        return rc_aba;
    }
    return 0;
}
"#;
    let c_path = dir.join("harness.c");
    let exe_path = dir.join("harness.bin");
    std::fs::write(&c_path, harness_c).expect("write harness.c");
    let clang_status = std::process::Command::new("clang")
        .args([
            "-O1",
            "-pthread",
            rt_ll.to_str().unwrap(),
            c_path.to_str().unwrap(),
            "-o",
            exe_path.to_str().unwrap(),
        ])
        .output()
        .expect("run clang for group walk/window harness");
    assert!(
        clang_status.status.success(),
        "clang harness build failed:\n{}",
        String::from_utf8_lossy(&clang_status.stderr)
    );
    let run = std::process::Command::new(&exe_path)
        .output()
        .expect("run group walk/window harness");
    assert_eq!(
        run.status.code(),
        Some(0),
        "no-heap group walk/window harness failed with status {:?}\nstdout: {}\nstderr: {}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Real ZIL `--no-heap` end-to-end test covering explicit `TaskGroup` reservation binding:
/// - Unconsumed reservation drop and early `!` return during argument evaluation return both
///   physical slot and group capacity cleanly.
/// - `Task.cancel()` on an explicit-group task returns both physical slot and capacity immediately.
/// - Detached group task completed before sibling pinned task runs inside same scope allows
///   sibling pinned task to reserve & start from the same group without aborting.
#[test]
fn no_heap_end_to_end_group_reuse_across_pinned_sibling_cancel_and_early_return() {
    let dir = temp_dir("noheap_group_e2e_reuse");
    let src = r#"
import std.task;

struct PinToken {
    val: i32,
}

impl !Send for PinToken {}

fn quick_add(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn wait_then_add(sig: task.Signal^, x: i32) -> i32 {
    sig.wait();
    return x + 2;
}

fn fail_arg() -> i32!i32 {
    return .err(7);
}

fn try_launch_fail(grp: TaskGroup^) -> i32!i32 {
    if let Option.Some(start) = grp.try_reserve(quick_add) {
        let t = start(fail_arg()!);
        return .ok(t.wait());
    }
    return .err(1);
}

fn consume_task<@s>(t: Task<@s, i32>) {
    let _ = t;
}

fn main() -> i32 {
    let grp = TaskGroup.new(1);

    // 1. Early `!` return during argument evaluation releases physical slot + group count.
    try_launch_fail(grp^) match {
        .ok(_) => return 10,
        .err(e) => {
            if e != 7 || grp.available() != 1 {
                return 11;
            }
        }
    };

    // 2. Task.cancel() returns both physical slot and group count immediately.
    let sig_c = task.Signal.new();
    if let Option.Some(s_cancel) = grp.try_reserve(wait_then_add) {
        let tc = s_cancel(sig_c^, 5);
        let _ = tc.cancel();
        if grp.available() != 1 {
            return 12;
        }
    } else {
        return 13;
    }

    // 3. Detached group task completes -> sibling pinned `!Send` task reserves & starts from `grp`!
    let done = AtomicI32.new(0);
    if let Option.Some(s_det) = grp.try_reserve(quick_add) {
        let td = s_det(10);
        consume_task(td);
    } else {
        return 14;
    }
    while grp.available() != 1 {
        yield_now();
    }
    let tok = PinToken { val: 40 };
    let sib = go {
        let base = tok.val;
        if let Option.Some(s_sib) = grp.try_reserve(quick_add) {
            let ts = s_sib(base);
            let out = ts.wait();
            let _ = atomic_store_ordered(done^, out, MemoryOrder.SeqCst);
            return out;
        }
        return 0;
    };
    let sib_out = sib.wait();
    if sib_out != 41 || atomic_load_ordered(done^, MemoryOrder.SeqCst) != 41 || grp.available() != 1 {
        return 15;
    }
    return 0;
}
"#;
    let src_path = dir.join("e2e_group.zil");
    std::fs::write(&src_path, src).expect("write e2e_group.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    for (opt_tag, opt) in [("o0", Optimization::O0), ("o2", Optimization::O2)] {
        let out_bin = dir.join(format!(
            "e2e_group_{opt_tag}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let rep = zil_driver::compile_path(
            &src_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend: NativeBackend::Clang,
                output: Some(out_bin.clone()),
                emit_dir: Some(dir.clone()),
                async_policy: policy.clone(),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "e2e_group ({opt_tag}) failed: {:?}",
            rep.diagnostics
        );
        let run = std::process::Command::new(&out_bin)
            .output()
            .expect("run e2e_group");
        assert_eq!(
            run.status.code(),
            Some(0),
            "e2e_group ({opt_tag}) exited {:?}\nstdout: {}\nstderr: {}",
            run.status,
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// End-to-end deployment capacity proof regressions covering:
/// 1. Host mode mixing infallible `go` + ungrouped `task.try_reserve` under `--ram-budget`
///    MUST be rejected (independent check, not skipped when `go` is present).
/// 2. Reassigned mutable `var n = 1; n = 8; TaskGroup.new(n)` and parameter-sized
///    `TaskGroup.new(n)` MUST be rejected as dynamic group capacity under `--ram-budget`/`--no-heap`.
/// 3. `--no-heap` with only ungrouped `task.try_reserve` and missing/zero `--default-task-capacity`
///    MUST be rejected with `E-ASYNC-NO-HEAP` (never silently compile with 0 usable slots).
/// 4. `--no-heap --fallible-capacity` with nested parent->child `go` MUST be rejected at
///    `--default-task-capacity 1` and succeed + execute natively at `--default-task-capacity 2`;
///    mixing infallible `go` + ungrouped `task.try_reserve` under `--fallible-capacity` MUST be
///    rejected to prevent default-pool starvation of infallible `go`.
#[test]
fn deployment_capacity_proof_regressions_hostmix_varcap_noheap_default_and_strict_nested_go() {
    let dir = temp_dir("deploy_cap_proof_regs");

    // 1. Host mode mixing infallible `go` + ungrouped `task.try_reserve` under `--ram-budget`.
    let host_mix_src = r#"
import std.task;

fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    let t0 = go { work(1) };
    var acc: i32 = 0;
    if let Option.Some(start) = task.try_reserve(work) {
        let t1 = start(2);
        acc = t1.wait();
    }
    return t0.wait() + acc;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "host_mix_go_try_reserve",
        host_mix_src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(256 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-RAM-BUDGET", "unbounded host task.try_reserve"],
    );

    // 2a. Reassigned mutable variable `var n = 1; n = 8; TaskGroup.new(n)` rejected.
    let reassigned_cap_src = r#"
import std.task;

fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    var n: i64 = 1;
    n = 8;
    let grp = TaskGroup.new(n);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(5);
        return t.wait();
    }
    return 0;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "reassigned_group_cap",
        reassigned_cap_src,
        AsyncDeploymentPolicy {
            ram_budget_bytes: Some(256 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-RAM-BUDGET", "dynamic task.Group capacity"],
    );

    // 2b. Function parameter `TaskGroup.new(n)` rejected under `--no-heap`.
    let param_cap_src = r#"
import std.task;

fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn launch(n: i64) -> i32 {
    let grp = TaskGroup.new(n);
    if let Option.Some(start) = grp.try_reserve(work) {
        let t = start(5);
        return t.wait();
    }
    return 0;
}

fn main() -> i32 {
    return launch(2);
}
"#;
    assert_rejected_with_policy(
        &dir,
        "param_group_cap",
        param_cap_src,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            fallible_capacity: true,
            ram_budget_bytes: Some(256 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-CAPACITY-EXCEEDED", "dynamic task.Group capacity"],
    );

    // 3. `--no-heap` with only ungrouped `task.try_reserve` and no `--default-task-capacity`
    //    (and also `--default-task-capacity 0`) rejected with `E-ASYNC-NO-HEAP`.
    let noheap_ungrouped_src = r#"
import std.task;

fn work(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn main() -> i32 {
    if let Option.Some(start) = task.try_reserve(work) {
        let t = start(5);
        return t.wait();
    }
    return 0;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "noheap_ungrouped_missing_cap",
        noheap_ungrouped_src,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            default_group_capacity: None,
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-NO-HEAP", "default-task-capacity"],
    );
    assert_rejected_with_policy(
        &dir,
        "noheap_ungrouped_zero_cap",
        noheap_ungrouped_src,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            default_group_capacity: Some(0),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-NO-HEAP", "default-task-capacity"],
    );

    // 4a. `--no-heap --fallible-capacity` with nested parent->child `go`:
    //     rejected at `--default-task-capacity 1`, accepted & executes natively at capacity 2!
    let nested_go_src = r#"
fn leaf(x: i32) -> i32 {
    yield_now();
    return x + 10;
}

fn parent(x: i32) -> i32 {
    let child = go { leaf(x) };
    return child.wait() + 1;
}

fn main() -> i32 {
    let p = go { parent(31) };
    let r1 = p.wait();
    // Sequential reuse after wait still fits in 2 slots.
    let p2 = go { parent(r1) };
    let r2 = p2.wait();
    if r1 == 42 && r2 == 53 {
        return 0;
    }
    return 1;
}
"#;
    assert_rejected_with_policy(
        &dir,
        "strict_nested_go_cap1",
        nested_go_src,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            fallible_capacity: true,
            default_group_capacity: Some(1),
            ram_budget_bytes: Some(128 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-CAPACITY-EXCEEDED", "peak 2"],
    );

    let nested_path = dir.join("strict_nested_go_cap2.zil");
    std::fs::write(&nested_path, nested_go_src).expect("write nested_go");
    let cap2_policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        fallible_capacity: true,
        default_group_capacity: Some(2),
        ram_budget_bytes: Some(128 * 1024),
        emit_capacity_report: true,
        ..AsyncDeploymentPolicy::default()
    };
    for (tag, opt) in [("o0", Optimization::O0), ("o2", Optimization::O2)] {
        let out_bin = dir.join(format!("nested_cap2_{tag}{}", std::env::consts::EXE_SUFFIX));
        let rep = zil_driver::compile_path(
            &nested_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend: NativeBackend::Clang,
                output: Some(out_bin.clone()),
                emit_dir: Some(dir.clone()),
                async_policy: cap2_policy.clone(),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "nested_cap2 ({tag}) failed: {:?}",
            rep.diagnostics
        );
        let run = std::process::Command::new(&out_bin)
            .output()
            .expect("run nested_cap2");
        assert_eq!(
            run.status.code(),
            Some(0),
            "nested_cap2 ({tag}) exited {:?}",
            run.status
        );
    }

    // 4b. `--no-heap --fallible-capacity` mixing infallible `go` + default-pool `task.try_reserve`
    //     rejected so optional reservations cannot starve infallible `go`.
    assert_rejected_with_policy(
        &dir,
        "strict_default_pool_contention",
        host_mix_src,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            fallible_capacity: true,
            default_group_capacity: Some(2),
            ram_budget_bytes: Some(128 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-CAPACITY-EXCEEDED", "starve infallible `go`"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Unified static capacity & deployment boundary regressions:
/// 1. Multiple concurrent explicit-`TaskGroup` parent tasks (`Group.new(3)`) each spawning
///    an ordinary child `go` require 3 default-pool slots: rejected at cap 1 & 2, accepted
///    and executed natively at cap 3 (both direct and via helper borrowing `TaskGroup^`).
/// 2. `--no-heap` with requested multi-CGU (`units: 4, jobs: 2`) compiles and executes
///    natively on both Clang and (when enabled) LLVM-API without falling back to heap abort.
/// 3. Exact `MAX_INLINE_FRAME_DEPTH` (16) boundary under `--no-heap`: depth 16 chain is
///    accepted and runs natively; depth 17 chain is rejected with `E-ASYNC-NO-HEAP`.
#[test]
fn multi_parent_explicit_group_spawning_ordinary_go_and_noheap_multicgu_depth_boundary() {
    let dir = temp_dir("multi_parent_grp_and_boundaries");

    // 1a. Direct `TaskGroup.new(3)` parents spawning ordinary `go`.
    let grp_parents_direct_src = r#"
fn child_work() -> i64 {
    yield_now();
    return 7i64;
}

fn parent_work() -> i64 {
    let c = go { return child_work(); };
    return c.wait();
}

fn main() -> i32 {
    let g = TaskGroup.new(3i64);
    var sum: i64 = 0i64;
    if let Option.Some(s1) = g.try_reserve(parent_work) {
        let t1 = s1();
        if let Option.Some(s2) = g.try_reserve(parent_work) {
            let t2 = s2();
            if let Option.Some(s3) = g.try_reserve(parent_work) {
                let t3 = s3();
                sum = t1.wait() + t2.wait() + t3.wait();
            } else {
                sum = t1.wait() + t2.wait();
            }
        } else {
            sum = t1.wait();
        }
    }
    if sum == 21i64 { return 0; }
    return 1;
}
"#;

    // 1b. Helper borrowing `TaskGroup^` launches the 3 concurrent parent tasks.
    let grp_parents_helper_src = r#"
fn child_work() -> i64 {
    yield_now();
    return 11i64;
}

fn parent_work() -> i64 {
    let c = go { return child_work(); };
    return c.wait();
}

fn launch_three<@a>(g: TaskGroup^a) -> i64 {
    var sum: i64 = 0i64;
    if let Option.Some(s1) = g.try_reserve(parent_work) {
        let t1 = s1();
        if let Option.Some(s2) = g.try_reserve(parent_work) {
            let t2 = s2();
            if let Option.Some(s3) = g.try_reserve(parent_work) {
                let t3 = s3();
                sum = t1.wait() + t2.wait() + t3.wait();
            } else {
                sum = t1.wait() + t2.wait();
            }
        } else {
            sum = t1.wait();
        }
    }
    return sum;
}

fn main() -> i32 {
    let g = TaskGroup.new(3i64);
    if launch_three(g^) == 33i64 { return 0; }
    return 1;
}
"#;

    for (name, src) in [
        ("grp_parents_direct", grp_parents_direct_src),
        ("grp_parents_helper", grp_parents_helper_src),
    ] {
        for too_small_cap in [1u32, 2u32] {
            assert_rejected_with_policy(
                &dir,
                &format!("{name}_cap{too_small_cap}"),
                src,
                AsyncDeploymentPolicy {
                    bare_metal: true,
                    no_heap: true,
                    fallible_capacity: true,
                    default_group_capacity: Some(too_small_cap),
                    ram_budget_bytes: Some(256 * 1024),
                    ..AsyncDeploymentPolicy::default()
                },
                &["E-ASYNC-CAPACITY-EXCEEDED", "peak 3 concurrent task slots"],
            );
        }

        // Exact cap 3 MUST pass and execute natively (and also under requested multi-CGU `units: 4`!).
        let src_path = dir.join(format!("{name}_cap3.zil"));
        std::fs::write(&src_path, src).expect("write cap3 source");
        let cap3_policy = AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            fallible_capacity: true,
            default_group_capacity: Some(3),
            ram_budget_bytes: Some(256 * 1024),
            emit_capacity_report: true,
            ..AsyncDeploymentPolicy::default()
        };
        #[allow(unused_mut)]
        let mut backends = vec![("clang", NativeBackend::Clang)];
        #[cfg(feature = "llvm-api")]
        backends.push(("llvm_api", NativeBackend::LlvmApi));
        for (bname, backend) in backends {
            let out_bin = dir.join(format!(
                "{name}_cap3_{bname}_4cu{}",
                std::env::consts::EXE_SUFFIX
            ));
            let rep = zil_driver::compile_path(
                &src_path,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: Optimization::O2,
                    backend,
                    output: Some(out_bin.clone()),
                    emit_dir: Some(dir.clone()),
                    codegen: zil_driver::CodegenOptions { units: 4, jobs: 2 },
                    async_policy: cap3_policy.clone(),
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                rep.status,
                ResultCategory::Success,
                "{name} cap3 ({bname}, 4cu) build failed: {:?}",
                rep.diagnostics
            );
            let run = std::process::Command::new(&out_bin)
                .output()
                .expect("run multi-parent cap3 binary");
            assert_eq!(
                run.status.code(),
                Some(0),
                "{name} cap3 ({bname}, 4cu) exited {:?}",
                run.status
            );
        }
    }

    // 3. Exact `MAX_INLINE_FRAME_DEPTH` (16) boundary under `--no-heap`:
    //    depth 16 (`main -> d1 -> ... -> d16`, 16 nested suspending frames) accepted & runs;
    //    depth 17 (`main -> d1 -> ... -> d17`, 17 nested suspending frames) rejected.
    let gen_chain = |depth: usize| -> String {
        let mut s = String::from("fn d_leaf() -> i32 { yield_now(); return 0; }\n");
        for i in (1..depth).rev() {
            let next = if i + 1 == depth {
                "d_leaf".to_string()
            } else {
                format!("d_{}", i + 1)
            };
            s.push_str(&format!("fn d_{i}() -> i32 {{ return {next}(); }}\n"));
        }
        let first = if depth == 1 {
            "d_leaf".to_string()
        } else {
            "d_1".to_string()
        };
        s.push_str(&format!("fn main() -> i32 {{ return {first}(); }}\n"));
        s
    };

    let depth16 = zil_base::MAX_INLINE_FRAME_DEPTH;
    let src_ok = gen_chain(depth16);
    let p_ok = dir.join("depth_exact_max.zil");
    std::fs::write(&p_ok, &src_ok).expect("write depth16");
    let bin_ok = dir.join(format!("depth_exact_max{}", std::env::consts::EXE_SUFFIX));
    let rep_ok = zil_driver::compile_path(
        &p_ok,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(bin_ok.clone()),
            emit_dir: Some(dir.clone()),
            async_policy: AsyncDeploymentPolicy {
                bare_metal: true,
                no_heap: true,
                ram_budget_bytes: Some(256 * 1024),
                ..AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        rep_ok.status,
        ResultCategory::Success,
        "exact MAX_INLINE_FRAME_DEPTH ({depth16}) must succeed under --no-heap: {:?}",
        rep_ok.diagnostics
    );
    let run_ok = std::process::Command::new(&bin_ok)
        .output()
        .expect("run depth16");
    assert_eq!(run_ok.status.code(), Some(0));

    let src_too_deep = gen_chain(depth16 + 1);
    assert_rejected_with_policy(
        &dir,
        "depth_max_plus_1",
        &src_too_deep,
        AsyncDeploymentPolicy {
            bare_metal: true,
            no_heap: true,
            ram_budget_bytes: Some(256 * 1024),
            ..AsyncDeploymentPolicy::default()
        },
        &["E-ASYNC-NO-HEAP", "exceeding maximum inline depth"],
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Verifies that explicit `TaskGroup` default-pool child demand distinguishes declared
/// group capacity (`C = 3`) from provable concurrent live parent peak inside a function:
/// - 3 parents started concurrently -> demand 3 (rejected at cap 1 & 2, accepted & run at cap 3);
/// - 3 parents started sequentially (each waited before the next) -> demand 1 (accepted & run at cap 1);
/// - Only 1 parent ever started -> demand 1 (accepted & run at cap 1);
/// - Unprovable escaping `TaskGroup^` (passed to helper) -> conservatively falls back to `C = 3`.
#[test]
fn explicit_group_live_parent_peak_matrix_serial_single_concurrent_and_escaping() {
    let dir = temp_dir("group_live_parent_peak_matrix");

    let common = r#"
import std.task;

fn child_leaf(v: i32) -> i32 {
    yield_now();
    return v + 1;
}

fn parent_spawn_one(v: i32) -> i32 {
    let c = go { child_leaf(v) };
    return c.wait();
}
"#;

    // 1. Sequential 3 parents on `TaskGroup.new(3)` (each waited before the next): demand == 1.
    let serial_src = format!(
        r#"{common}
fn main() -> i32 {{
    let grp = TaskGroup.new(3);
    var total: i32 = 0;
    if let Option.Some(s1) = grp.try_reserve(parent_spawn_one) {{
        let t1 = s1(10);
        total += t1.wait();
    }}
    if let Option.Some(s2) = grp.try_reserve(parent_spawn_one) {{
        let t2 = s2(20);
        total += t2.wait();
    }}
    if let Option.Some(s3) = grp.try_reserve(parent_spawn_one) {{
        let t3 = s3(30);
        total += t3.wait();
    }}
    if total != 63 {{ return 1; }}
    return 0;
}}
"#
    );

    // 2. Single parent on `TaskGroup.new(3)`: demand == 1.
    let single_src = format!(
        r#"{common}
fn main() -> i32 {{
    let grp = TaskGroup.new(3);
    var total: i32 = 0;
    if let Option.Some(s1) = grp.try_reserve(parent_spawn_one) {{
        let t1 = s1(41);
        total = t1.wait();
    }}
    if total != 42 {{ return 1; }}
    return 0;
}}
"#
    );

    // 3. 3 concurrent parents on `TaskGroup.new(3)`: demand == 3.
    let concurrent_src = format!(
        r#"{common}
fn main() -> i32 {{
    let grp = TaskGroup.new(3);
    if let Option.Some(s1) = grp.try_reserve(parent_spawn_one) {{
        let t1 = s1(10);
        if let Option.Some(s2) = grp.try_reserve(parent_spawn_one) {{
            let t2 = s2(20);
            if let Option.Some(s3) = grp.try_reserve(parent_spawn_one) {{
                let t3 = s3(30);
                if t1.wait() + t2.wait() + t3.wait() != 63 {{ return 1; }}
                return 0;
            }}
            let _ = t2.wait();
        }}
        let _ = t1.wait();
    }}
    return 2;
}}
"#
    );

    // 4. Escaping `TaskGroup.new(3)` passed to helper: unprovable -> conservative fallback to C = 3.
    let escaping_src = format!(
        r#"{common}
fn helper_one(grp: TaskGroup^) -> i32 {{
    if let Option.Some(s) = grp.try_reserve(parent_spawn_one) {{
        let t = s(41);
        return t.wait();
    }}
    return 0;
}}

fn main() -> i32 {{
    let grp = TaskGroup.new(3);
    if helper_one(grp^) != 42 {{ return 1; }}
    return 0;
}}
"#
    );

    let policy_for = |cap: u32| AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        fallible_capacity: true,
        default_group_capacity: Some(cap),
        ram_budget_bytes: Some(256 * 1024),
        ..AsyncDeploymentPolicy::default()
    };

    // Serial & single BOTH pass and run natively on dual backends at cap == 1!
    for (label, src) in [
        ("group3_serial_cap1", serial_src.as_str()),
        ("group3_single_cap1", single_src.as_str()),
    ] {
        let p = dir.join(format!("{label}.zil"));
        std::fs::write(&p, src).expect("write src");
        for (bname, backend, opt) in backend_configs() {
            let exe = dir.join(format!("{label}_{bname}{}", std::env::consts::EXE_SUFFIX));
            let rep = zil_driver::compile_path(
                &p,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: opt,
                    backend,
                    output: Some(exe.clone()),
                    emit_dir: Some(dir.clone()),
                    async_policy: policy_for(1),
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                rep.status,
                ResultCategory::Success,
                "{label} ({bname}) must succeed at default cap 1: {:?}",
                rep.diagnostics
            );
            let run = std::process::Command::new(&exe).output().expect("run");
            assert_eq!(run.status.code(), Some(0), "{label} ({bname}) failed");
        }
    }

    // Concurrent 3 parents & escaping helper MUST reject at cap 1 & 2, accept at cap 3.
    for (label, src) in [
        ("group3_concurrent", concurrent_src.as_str()),
        ("group3_escaping", escaping_src.as_str()),
    ] {
        for cap in [1u32, 2u32] {
            assert_rejected_with_policy(
                &dir,
                &format!("{label}_cap{cap}"),
                src,
                policy_for(cap),
                &["E-ASYNC-CAPACITY-EXCEEDED"],
            );
        }
        let p = dir.join(format!("{label}_cap3.zil"));
        std::fs::write(&p, src).expect("write cap3 src");
        for (bname, backend, opt) in backend_configs() {
            let exe = dir.join(format!(
                "{label}_cap3_{bname}{}",
                std::env::consts::EXE_SUFFIX
            ));
            let rep = zil_driver::compile_path(
                &p,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: opt,
                    backend,
                    output: Some(exe.clone()),
                    emit_dir: Some(dir.clone()),
                    async_policy: policy_for(3),
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                rep.status,
                ResultCategory::Success,
                "{label} ({bname}) must succeed at cap 3: {:?}",
                rep.diagnostics
            );
            let run = std::process::Command::new(&exe).output().expect("run cap3");
            assert_eq!(run.status.code(), Some(0), "{label} ({bname}) cap 3 failed");
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Formal two-scope, two-group stale-handle interleaving regression on the real
/// `--no-heap` runtime LLVM IR (executed under Clang O1, ASAN+LSAN, and TSAN):
/// verifies that pausing a stale `drop_handle` on `(sc1, grp1)` while `(sc2, grp2)`
/// contends for and reuses physical slots never prematurely frees capacity, never
/// steals capacity from the new task on `grp2` when the old handle resumes, and
/// sustains 200 concurrent two-scope two-group finish/drop race iterations cleanly.
#[cfg(target_os = "linux")]
#[test]
fn no_heap_two_scope_two_group_stale_handle_interleaving_safety() {
    let dir = temp_dir("noheap_two_scope_two_group_aba");
    let zil_src = r#"
import std.task;

fn leaf(x: i32) -> i32 {
    yield_now();
    return x + 1;
}

fn work(x: i32) -> i32 {
    let inner = go { leaf(x) };
    return inner.wait();
}

fn main() -> i32 {
    let g1 = TaskGroup.new(1);
    let g2 = TaskGroup.new(1);
    if let Option.Some(s1) = g1.try_reserve(work) {
        let t1 = s1(1);
        if let Option.Some(s2) = g2.try_reserve(work) {
            let t2 = s2(2);
            let _ = t1.wait() + t2.wait();
            return 0;
        }
        let _ = t1.wait();
    }
    return 0;
}
"#;
    let zil_path = dir.join("seed_two.zil");
    std::fs::write(&zil_path, zil_src).expect("write seed_two.zil");
    let policy = AsyncDeploymentPolicy {
        bare_metal: true,
        no_heap: true,
        default_group_capacity: Some(1),
        ram_budget_bytes: Some(128 * 1024),
        ..AsyncDeploymentPolicy::default()
    };
    let rep = zil_driver::compile_path(
        &zil_path,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(dir.join("seed_two.bin")),
            emit_dir: Some(dir.clone()),
            async_policy: policy,
            ..CompileOptions::default()
        },
    );
    assert_eq!(rep.status, ResultCategory::Success, "{:?}", rep.diagnostics);
    let ll_path = rep.artifacts.get("llvm").expect("llvm IR");
    let raw_ir = std::fs::read_to_string(ll_path).expect("read seed_two.ll");
    let mut rt_ir = raw_ir
        .replace(
            "define i32 @main(",
            "define internal i32 @__zil_unused_seed_main(",
        )
        .replace("define internal ", "define ")
        .replace(
            "define void @__zil_async_wake_addr(",
            "define void @__zil_async_wake_addr_real(",
        )
        .replace(
            "call void @__zil_async_wake_addr(",
            "call void @__zil_test_wake_hook(",
        );
    rt_ir.push_str("\ndeclare void @__zil_test_wake_hook(ptr, i1)\n");
    let rt_ll = dir.join("rt_two.ll");
    std::fs::write(&rt_ll, &rt_ir).expect("write rt_two.ll");

    let harness_c = r#"
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern void __zil_async_wake_addr_real(void* addr, bool all);
extern void* __zil_async_scope_new(void);
extern void __zil_async_scope_drop(void* sc);
extern bool __zil_async_scope_poll_drain(void* sc, void* wait_node);
extern void* __zil_async_group_new(int64_t cap);
extern void __zil_async_group_drop(void* grp);
extern int64_t __zil_async_group_available(void* grp);
extern void* __zil_async_group_try_reserve(void* grp);
extern void* __zil_async_scope_alloc_task_reserved(void* sc, void* res, int64_t bytes);
extern void* __zil_async_task_spawn_reserved(void* sc, void* res, void* mem, int32_t pinned,
    void* env, void* poll_fn, void* frame_deinit, void* res_ptr, void* res_drop);
extern int32_t __zil_async_task_step_single(void* task);
extern void __zil_async_task_drop_handle(void* task);
extern void __zil_async_task_finish(void* task, int32_t pst);
extern int32_t __zil_async_task_scope_epoch(void* task);

static pthread_mutex_t g_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_cv = PTHREAD_COND_INITIALIZER;
static bool g_pause_wake = false;
static bool g_in_wake = false;
static bool g_rel_wake = false;
static bool g_pause_drop = false;
static bool g_in_drop = false;
static bool g_rel_drop = false;
static int g_drops = 0;

void __zil_test_wake_hook(void* addr, bool all) {
    pthread_mutex_lock(&g_mu);
    if (g_pause_wake) {
        g_pause_wake = false;
        g_in_wake = true;
        pthread_cond_broadcast(&g_cv);
        while (!g_rel_wake) pthread_cond_wait(&g_cv, &g_mu);
    }
    pthread_mutex_unlock(&g_mu);
    __zil_async_wake_addr_real(addr, all);
}

static int32_t immediate_poll(void* frame, void* res, void* cancel) {
    (void)frame; (void)res; (void)cancel;
    return 0;
}

static void drop_hook(void* res_ptr) {
    (void)res_ptr;
    pthread_mutex_lock(&g_mu);
    g_drops += 1;
    if (g_pause_drop) {
        g_pause_drop = false;
        g_in_drop = true;
        pthread_cond_broadcast(&g_cv);
        while (!g_rel_drop) pthread_cond_wait(&g_cv, &g_mu);
    }
    pthread_mutex_unlock(&g_mu);
}

static void* finish_thr(void* arg) {
    __zil_async_task_finish(arg, 0);
    return NULL;
}

static void* drop_thr(void* arg) {
    __zil_async_task_drop_handle(arg);
    return NULL;
}

static void drain_and_drop_scope(void* sc) {
    uint64_t node[8];
    memset(node, 0, sizeof(node));
    ((int32_t*)node)[1] = -1;
    __zil_async_scope_poll_drain(sc, node);
    __zil_async_scope_drop(sc);
}

int main(void) {
    void* sc1 = __zil_async_scope_new();
    void* sc2 = __zil_async_scope_new();
    void* g1 = __zil_async_group_new(1);
    void* g2 = __zil_async_group_new(1);
    if (!sc1 || !sc2 || !g1 || !g2) return 1;

    // 1. Occupy both physical explicit slots across (sc1, g1) and (sc2, g2).
    void* r1 = __zil_async_group_try_reserve(g1);
    void* r2 = __zil_async_group_try_reserve(g2);
    if (!r1 || !r2 || r1 == r2) return 2;
    void* m1 = __zil_async_scope_alloc_task_reserved(sc1, r1, 256);
    void* m2 = __zil_async_scope_alloc_task_reserved(sc2, r2, 256);
    if (m1 != r1 || m2 != r2) return 3;
    void* t1 = __zil_async_task_spawn_reserved(sc1, r1, m1, 1, NULL,
        (void*)immediate_poll, NULL, (void*)0x1111, (void*)drop_hook);
    void* t2 = __zil_async_task_spawn_reserved(sc2, r2, m2, 1, NULL,
        (void*)immediate_poll, NULL, (void*)0x2222, (void*)drop_hook);
    (void)__zil_async_task_scope_epoch(t1);

    // Pause t1's task_finish in wake hook and t1's drop_handle in drop_hook.
    pthread_mutex_lock(&g_mu);
    g_pause_wake = true; g_in_wake = false; g_rel_wake = false;
    g_pause_drop = true; g_in_drop = false; g_rel_drop = false;
    pthread_mutex_unlock(&g_mu);

    pthread_t th_f1, th_d1;
    if (pthread_create(&th_f1, NULL, finish_thr, t1) != 0) return 4;
    pthread_mutex_lock(&g_mu);
    while (!g_in_wake) pthread_cond_wait(&g_cv, &g_mu);
    pthread_mutex_unlock(&g_mu);

    if (pthread_create(&th_d1, NULL, drop_thr, t1) != 0) return 5;
    pthread_mutex_lock(&g_mu);
    while (!g_in_drop) pthread_cond_wait(&g_cv, &g_mu);
    pthread_mutex_unlock(&g_mu);

    // Let t1's task_finish reach mark_q while t1's drop_handle still holds HANDLE token.
    pthread_mutex_lock(&g_mu);
    g_rel_wake = true;
    pthread_cond_broadcast(&g_cv);
    pthread_mutex_unlock(&g_mu);
    pthread_join(th_f1, NULL);

    // Neither g1 nor g2 may have available capacity while t1 holds HANDLE and t2 is active.
    if (__zil_async_group_available(g1) != 0) return 6;
    if (__zil_async_group_available(g2) != 0) return 7;
    if (__zil_async_group_try_reserve(g1) != NULL) return 8;
    if (__zil_async_group_try_reserve(g2) != NULL) return 9;

    // Finish & drop t2 on (sc2, g2) while t1's stale handle is STILL paused!
    if (__zil_async_task_step_single(t2) != 1) return 10;
    __zil_async_task_drop_handle(t2);
    if (__zil_async_group_available(g2) != 1) return 11;
    if (__zil_async_group_available(g1) != 0) return 12;

    // g2 immediately re-reserves its freed slot m2 and spawns t2b; t1's stale handle then resumes!
    void* r2b = __zil_async_group_try_reserve(g2);
    if (r2b != m2) return 13;
    void* m2b = __zil_async_scope_alloc_task_reserved(sc2, r2b, 256);
    if (m2b != m2) return 14;
    void* t2b = __zil_async_task_spawn_reserved(sc2, r2b, m2b, 1, NULL,
        (void*)immediate_poll, NULL, (void*)0x3333, (void*)drop_hook);

    // Resume t1's stale handle -> MUST release ONLY g1/m1, leaving g2 at available == 0!
    pthread_mutex_lock(&g_mu);
    g_rel_drop = true;
    pthread_cond_broadcast(&g_cv);
    pthread_mutex_unlock(&g_mu);
    pthread_join(th_d1, NULL);

    if (__zil_async_group_available(g1) != 1) return 15;
    if (__zil_async_group_available(g2) != 0) return 16;
    if (__zil_async_group_try_reserve(g2) != NULL) return 17;

    // Complete t2b, then swap physical slots across scopes & groups (sc1/g1 vs sc2/g2) for 200 race rounds.
    if (__zil_async_task_step_single(t2b) != 1) return 18;
    __zil_async_task_drop_handle(t2b);
    if (__zil_async_group_available(g1) != 1 || __zil_async_group_available(g2) != 1) return 19;

    for (int i = 0; i < 200; i++) {
        void* first_g = (i & 1) ? g2 : g1;
        void* second_g = (i & 1) ? g1 : g2;
        void* ra = __zil_async_group_try_reserve(first_g);
        void* rb = __zil_async_group_try_reserve(second_g);
        if (!ra || !rb || ra == rb) return 20;
        void* ma = __zil_async_scope_alloc_task_reserved((i & 1) ? sc2 : sc1, ra, 256);
        void* mb = __zil_async_scope_alloc_task_reserved((i & 1) ? sc1 : sc2, rb, 256);
        if (ma != ra || mb != rb) return 21;
        void* ta = __zil_async_task_spawn_reserved((i & 1) ? sc2 : sc1, ra, ma, 1, NULL,
            (void*)immediate_poll, NULL, (void*)0xA, (void*)drop_hook);
        void* tb = __zil_async_task_spawn_reserved((i & 1) ? sc1 : sc2, rb, mb, 1, NULL,
            (void*)immediate_poll, NULL, (void*)0xB, (void*)drop_hook);
        pthread_t fa, fb;
        if (pthread_create(&fa, NULL, finish_thr, ta) != 0) return 22;
        if (pthread_create(&fb, NULL, finish_thr, tb) != 0) return 23;
        __zil_async_task_drop_handle(ta);
        __zil_async_task_drop_handle(tb);
        pthread_join(fa, NULL);
        pthread_join(fb, NULL);
        if (__zil_async_group_available(g1) != 1 || __zil_async_group_available(g2) != 1) return 24;
    }

    if (g_drops != 3 + 400) return 25;
    drain_and_drop_scope(sc1);
    drain_and_drop_scope(sc2);
    __zil_async_group_drop(g1);
    __zil_async_group_drop(g2);
    return 0;
}
"#;
    let c_path = dir.join("two_scope_aba.c");
    std::fs::write(&c_path, harness_c).expect("write two_scope_aba.c");

    let annotate_ir = |ir: &str, attr: &str| -> String {
        ir.lines()
            .map(|line| {
                if line.starts_with("define ") && line.ends_with(" {") {
                    format!("{} {attr} {{", &line[..line.len() - 2])
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Run plain O1 + ASAN/LSAN + TSAN (with LLVM IR sanitizer instrumentation).
    for (label, extra_flags, ir_attr, env_pair) in [
        ("o1", vec!["-O1"], None, None),
        (
            "asan",
            vec!["-O1", "-g", "-fsanitize=address"],
            Some("sanitize_address"),
            Some(("ASAN_OPTIONS", "detect_leaks=1:halt_on_error=1")),
        ),
        (
            "tsan",
            vec!["-O1", "-g", "-fsanitize=thread"],
            Some("sanitize_thread"),
            Some(("TSAN_OPTIONS", "halt_on_error=1")),
        ),
    ] {
        let ll_for_build = match ir_attr {
            Some(attr) => {
                let p = dir.join(format!("rt_two_{label}.ll"));
                std::fs::write(&p, annotate_ir(&rt_ir, attr)).expect("write instrumented rt_two");
                p
            }
            None => rt_ll.clone(),
        };
        let exe = dir.join(format!("two_scope_aba_{label}"));
        let mut cmd = std::process::Command::new("clang");
        cmd.args(&extra_flags)
            .args(["-pthread", "-Wno-override-module"])
            .arg(&ll_for_build)
            .arg(&c_path)
            .args(["-o"])
            .arg(&exe);
        let cc = cmd.output().expect("invoke clang");
        assert!(
            cc.status.success(),
            "two-scope ABA build ({label}) failed:\n{}",
            String::from_utf8_lossy(&cc.stderr)
        );
        let mut run_cmd = std::process::Command::new(&exe);
        if let Some((k, v)) = env_pair {
            run_cmd.env(k, v);
        }
        let run = run_cmd.output().expect("run two-scope ABA harness");
        assert_eq!(
            run.status.code(),
            Some(0),
            "two-scope two-group ABA harness ({label}) failed: {:?}\nstdout: {}\nstderr: {}",
            run.status,
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
