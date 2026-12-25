//! Dual-backend native acceptance, Windows x64 preflight, and nearest safety
//! negative tests for stackless structured concurrency: `go`, `go@lbl`, `go@s`,
//! `Task<@s, T>.wait()` / `.cancel()`, auto-pinning (`Send`), task-scope exit
//! wait & failure cancellation order, `select` racing/quiescence/cleanup, and
//! `is_cancelled()` (`zil_async.md §3.3, §4–§7, §12`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-async-sc-{name}-{}", std::process::id()));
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
            "{label} ({cfg_label}) unexpected exit code\n--- LLVM IR ---\n{}",
            units[0]
        );
    }
    units.into_iter().next().unwrap_or_default()
}

fn assert_rejected(label: &str, src: &str, expected_substrings: &[&str]) {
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
        expected_substrings.iter().any(|s| err_msg.contains(s)),
        "{label}: expected error containing one of {expected_substrings:?}, got: {err_msg}"
    );
}

#[test]
fn go_parallel_movable_call_and_block_wait_native() {
    let dir = temp_dir("go_parallel");
    let src = r#"
fn work(a: i64, b: i64) -> i64 {
    yield_now();
    let s = a * 2 + b;
    yield_now();
    return s;
}

fn main() -> i32 {
    var base: i64 = 5;
    // `go f(a, b)` evaluates arguments in parent before spawn (§4.1)
    let t1 = go work(base, 7);
    base = 10;
    let t2 = go {
        yield_now();
        return base + 4;
    };
    let r1 = t1.wait();
    let r2 = t2.wait();
    // t1 = 5*2 + 7 = 17, t2 = 10 + 4 = 14 -> total = 31
    return i32(r1 + r2);
}
"#;
    let ir = run_dual_native(&dir, "go_parallel", src, 31);
    assert!(
        ir.contains("@__zil_async_task_spawn(") && ir.contains(", i32 0, ptr "),
        "Send closure + Send result must spawn as movable (pinned = 0)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_auto_pinned_not_send_cell_cooperative_native() {
    let dir = temp_dir("go_pinned");
    let src = r#"
fn main() -> i32 {
    let cell: Cell<i64> = Cell.new(0);
    let c: Cell<i64>^ = cell^;
    // Captures `Cell<i64>^` (!Send because Cell is !Share) -> auto-pinned (§4.4)
    let t1 = go {
        yield_now();
        c.set(19)
    };
    let t2 = go {
        while c.get() == 0 {
            yield_now();
        }
        return c.get() + 23;
    };
    let res = t2.wait();
    t1.wait();
    // 19 + 23 = 42
    return i32(res);
}
"#;
    let ir = run_dual_native(&dir, "go_pinned", src, 42);
    assert!(
        ir.contains("@__zil_async_task_spawn(") && ir.contains(", i32 1, ptr "),
        "!Send capture (Cell^) must auto-pin to owner thread (pinned = 1)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_in_loop_and_labeled_block_go_at_label_native() {
    let dir = temp_dir("go_loop_label");
    let src = r#"
fn fill(out: i64~, v: i64) {
    yield_now();
    out.* = v;
}

fn main() -> i32 {
    var total: i64 = 0;
    var i: i64 = 1;
    while i <= 4 {
        var slot: i64 = 0;
        let t = go fill(slot~, i * 3);
        t.wait();
        total = total + slot;
        i = i + 1;
    }
    // Labeled block `go@it` attaches task to outer `it` scope (§4.1, §12)
    var out_b: i64 = 0;
    it: {
        if true {
            let t = go@it fill(out_b~, 12);
            t.wait();
        }
    }
    // (3 + 6 + 9 + 12) + 12 = 42
    return i32(total + out_b);
}
"#;
    run_dual_native(&dir, "go_loop_label", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn go_cross_function_external_scope_param_native() {
    let dir = temp_dir("go_ext_scope");
    let src = r#"
fn compute(x: i64) -> i64 {
    yield_now();
    return x * 3 + 1;
}

fn start_job<@s>(x: i64) -> Task<@s, i64> {
    return go@s compute(x);
}

fn main() -> i32 {
    let t1 = start_job(4);
    let t2 = start_job(9);
    let a = t1.wait();
    let b = t2.wait();
    // (4*3+1) + (9*3+1) = 13 + 28 = 41
    return i32(a + b);
}
"#;
    let ir = run_dual_native(&dir, "go_ext_scope", src, 41);
    assert!(
        ir.contains("define internal ptr @__zil_fn_start_job(")
            && !ir.contains("__zil_frame_new___zil_fn_start_job("),
        "start_job only spawns via go@s and does not suspend, so it must keep direct ABI"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn task_cancel_none_on_cancel_and_some_when_finished_native() {
    let dir = temp_dir("task_cancel");
    let src = r#"
fn main() -> i32 {
    let flag: Cell<i64> = Cell.new(0);
    let f: Cell<i64>^ = flag^;
    // Task 1 yields unconditionally -> cancelled at yield_now(), returning Option.None().
    let t1 = go {
        f.set(1);
        yield_now();
        return 99;
    };
    // Task 2 checks `is_cancelled()` cooperatively and returns a value cleanly -> Option.Some(25).
    let t2 = go {
        if is_cancelled() {
            f.set(f.get() + 10);
            return 25;
        }
        yield_now();
        return 77;
    };
    let r1 = t1.cancel();
    let r2 = t2.cancel();
    var score: i64 = 0;
    r1 match {
        Option.None() => { score = score + 10; }
        Option.Some(_) => { score = score + 100; }
    };
    r2 match {
        Option.Some(v) => { score = score + v; }
        Option.None() => { score = score + 200; }
    };
    // score = 10 + 25 = 35
    return i32(score);
}
"#;
    run_dual_native(&dir, "task_cancel", src, 35);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dropped_handle_waits_and_error_exit_cancels_before_local_drop_native() {
    let dir = temp_dir("scope_exit_order");
    let src = r#"
struct LogGuard {
    log: Cell<i64>^,
    tag: i64,
}

impl Drop for LogGuard {
    fn drop(self: Self~) {
        self.log.set(self.log.get() * 10 + self.tag);
    }
}

fn failing_step() -> i32!i32 {
    yield_now();
    return .err(7);
}

fn run_failure_path(log: Cell<i64>^) -> i32!i32 {
    let outer_guard = LogGuard { log: log, tag: 2 };
    // Spawn a pinned sibling task that holds its own LogGuard (tag 1) and loops yielding.
    let _bg = go {
        let bg_guard = LogGuard { log: log, tag: 1 };
        while true {
            yield_now();
        }
        let _keep = bg_guard;
    };
    // Failure propagation (`!`) must cancel `_bg`, drain it to quiescence
    // (running `bg_guard.drop` -> tag 1) BEFORE running `outer_guard.drop` (tag 2)!
    let _x = failing_step()!;
    let _keep2 = outer_guard;
    return .ok(0);
}

fn main() -> i32 {
    let log: Cell<i64> = Cell.new(0);
    let lp: Cell<i64>^ = log^;
    // 1. Normal dropped handle must complete before its block exits.
    blk: {
        let _done = go@blk {
            yield_now();
            lp.set(3)
        };
    }
    if lp.get() != 3 {
        return 1;
    }
    // 2. Failure exit must log `3 -> 31 -> 312` (bg_guard drops BEFORE outer_guard!).
    run_failure_path(lp) match {
        .ok(_) => return 2,
        .err(_) => {
            if lp.get() == 312 {
                return 42;
            }
            return i32(lp.get() % 200);
        }
    };
}
"#;
    run_dual_native(&dir, "scope_exit_order", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_lazy_start_and_loser_cancel_quiescence_before_handler_native() {
    let dir = temp_dir("select_race");
    let src = r#"
struct DropTag {
    log: Cell<i64>^,
    tag: i64,
}

impl Drop for DropTag {
    fn drop(self: Self~) {
        self.log.set(self.log.get() * 10 + self.tag);
    }
}

fn slow_loser(log: Cell<i64>^) -> i64 {
    let g = DropTag { log: log, tag: 4 };
    while true {
        yield_now();
    }
    let _keep = g;
    return 99;
}

fn fast_winner() -> i64 {
    yield_now();
    return 7;
}

fn unstarted_arm(log: Cell<i64>^, cap: DropTag) -> i64 {
    log.set(999);
    let _c = cap;
    return 20;
}

fn main() -> i32 {
    let log: Cell<i64> = Cell.new(0);
    let lp: Cell<i64>^ = log^;
    // 1. Lazy source-order start (§7.1): arm 0 finishes immediately, so arm 1
    //    never runs its body, yet arm 1's captured DropTag (tag 5) MUST be dropped.
    let unstarted_cap = DropTag { log: lp, tag: 5 };
    let r1: i64 = select {
        v = 10 => v,
        v = unstarted_arm(lp, unstarted_cap) => v,
    };
    if r1 != 10 || lp.get() != 5 {
        return 1;
    }

    // 2. Racing + loser cancellation & quiescence BEFORE winner handler (§7.2):
    //    arm 0 starts and suspends holding DropTag(4); arm 1 finishes on tick 2.
    //    arm 0 MUST be cancelled and drop DropTag(4) (log: 5 -> 54) BEFORE arm 1's
    //    handler observes `lp.get()` and appends 8 (log: 54 -> 548)!
    let r2: i64 = select {
        a = slow_loser(lp) => a,
        b = fast_winner() => {
            if lp.get() != 54 {
                return 2;
            }
            lp.set(lp.get() * 10 + 8);
            b
        }
    };
    if r2 != 7 || lp.get() != 548 {
        return 3;
    }
    return 42;
}
"#;
    run_dual_native(&dir, "select_race", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_x64_structured_concurrency_ir_and_preflight() {
    let src = r#"
extern "C" fn Sleep(ms: u32);

fn worker(x: i64) -> i64 {
    if is_cancelled() {
        return 0;
    }
    yield_now();
    return x + 1;
}

fn start_one<@s>(x: i64) -> Task<@s, i64> {
    return go@s worker(x);
}

fn cancel_or_zero<@s>(t: Task<@s, i64>) -> i64 {
    t.cancel() match {
        Option.Some(v) => return v,
        Option.None() => return 0,
    };
}

fn main() -> i32 {
    unsafe { Sleep(0u32); }
    let t1 = start_one(10);
    let t2 = go worker(20);
    let r: i64 = select {
        a = t1.wait() => a,
        b = cancel_or_zero(t2) => b,
    };
    return i32(r);
}
"#;
    let lowered = zil_typeck::lower_source("win64_sc.zil", src).expect("lowers");
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .expect("solves");
    let verified = zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .expect("checks");
    let win_triple = zil_base::TargetProfile::windows_x64_llvm().triple;
    let ir = zil_backend_llvm::emit_verified_body_for_target(&verified, true, &win_triple)
        .expect("emit win64 IR");
    assert!(
        ir.contains("@_beginthreadex")
            && ir.contains("@WaitForSingleObject")
            && ir.contains("@CloseHandle")
            && ir.contains("@Sleep"),
        "Windows x64 structured concurrency IR must use Win32 thread & Sleep APIs"
    );
    assert_eq!(
        ir.matches("declare void @Sleep(i32)").count(),
        1,
        "Win32 Sleep must not be declared twice when user/stdlib also declares extern Sleep"
    );
    zil_backend_llvm::build_structured_module(&ir, &win_triple, "win64-sc-fp")
        .unwrap_or_else(|e| panic!("win64 build_structured_module failed: {e:?}\n{ir}"));
}

#[test]
fn negative_go_at_self_and_loop_local_into_outer_scope_rejected() {
    let go_self = r#"
fn main() -> i32 {
    let t = go@self { 1 };
    return t.wait();
}
"#;
    assert_rejected("go_at_self", go_self, &["go@self"]);

    let loop_local_outer = r#"
fn fill(p: i64~) {
    p.* = 1;
}

fn main() -> i32 {
    outer: {
        var i: i64 = 0;
        while i < 2 {
            var b: i64 = 0;
            let t = go@outer fill(b~);
            let _ = t;
            i = i + 1;
        }
    }
    return 0;
}
"#;
    assert_rejected(
        "loop_local_outer",
        loop_local_outer,
        &["outlive", "borrow", "loan", "scope", "Loan"],
    );
}

#[test]
fn negative_dropped_handle_immediate_read_and_wait_result_borrow_rejected() {
    let dropped_handle_read = r#"
fn fill(p: i64~) {
    yield_now();
    p.* = 7;
}

fn main() -> i32 {
    var b: i64 = 0;
    let t = go fill(b~);
    // Dropping `t` keeps `b~` borrowed until enclosing task scope exits (§4.3, §12).
    if true {
        let _drop_t = t;
    }
    return i32(b);
}
"#;
    assert_rejected(
        "dropped_handle_read",
        dropped_handle_read,
        &["LoanConflict", "borrow", "loan", "conflict"],
    );

    let wait_borrow_conflict = r#"
fn peek(p: i64^) -> i64^ {
    yield_now();
    return p;
}

fn main() -> i32 {
    var b: i64 = 10;
    let t = go peek(b^);
    let v = t.wait();
    // `v` still borrows `b` after `t.wait()` (§4.3, §12).
    b = 20;
    return i32(v.*);
}
"#;
    assert_rejected(
        "wait_borrow_conflict",
        wait_borrow_conflict,
        &["LoanConflict", "borrow", "loan", "conflict"],
    );

    let cancel_then_wait = r#"
fn main() -> i32 {
    let t = go { 1 };
    let _a = t.cancel();
    return t.wait();
}
"#;
    assert_rejected(
        "cancel_then_wait",
        cancel_then_wait,
        &["moved", "Move", "UseOfUninit", "uninitialized"],
    );
}

#[test]
fn negative_with_sync_go_and_sync_only_guard_violations_rejected() {
    let with_sync_go = r#"
fn bad() -> i32 with sync {
    let t = go { 1 };
    return t.wait();
}
fn main() -> i32 {
    return bad();
}
"#;
    assert_rejected("with_sync_go", with_sync_go, &["with sync", "suspend"]);

    let guard_into_go = r#"
fn main() -> i32 {
    mutex_create(1) match {
        .ok(m) => {
            let g = mutex_lock(m^);
            let t = go {
                let _g = g;
                1
            };
            return t.wait();
        }
        .err(_) => return 0,
    };
}
"#;
    assert_rejected("guard_into_go", guard_into_go, &["SyncOnly"]);

    let guard_across_wait = r#"
fn main() -> i32 {
    mutex_create(1) match {
        .ok(m) => {
            let t = go {
                yield_now();
                1
            };
            let g = mutex_lock(m^);
            let v = t.wait();
            mutex_unlock(g);
            return v;
        }
        .err(_) => return 0,
    };
}
"#;
    assert_rejected("guard_across_wait", guard_across_wait, &["SyncOnly"]);

    let guard_across_scope_exit = r#"
fn main() -> i32 {
    mutex_create(1) match {
        .ok(m) => {
            let _u = s: {
                let g = mutex_lock(m^);
                let _t = go@s {
                    yield_now();
                    1
                };
                // `go@s` waits at `s` exit BEFORE `g` drops -> SyncOnly across suspend (§5.1.4)!
                let _keep = g;
            };
            return 0;
        }
        .err(_) => return 0,
    };
}
"#;
    assert_rejected(
        "guard_across_scope_exit",
        guard_across_scope_exit,
        &["SyncOnly"],
    );

    // §12: bare `go` inside a loop inherits the outer function task scope, so borrowing
    // a loop-iteration local `b~` into bare `go` without an inner labeled scope MUST be rejected!
    let bare_go_loop_local = r#"
fn fill(p: i64~) {
    yield_now();
    p.* = 1;
}

fn main() -> i32 {
    var i: i64 = 0;
    while i < 2 {
        var b: i64 = 0;
        let _t = go fill(b~);
        i = i + 1;
    }
    return 0;
}
"#;
    assert_rejected(
        "bare_go_loop_local",
        bare_go_loop_local,
        &[
            "LoanConflict",
            "EscapingLocalBorrow",
            "borrow",
            "loan",
            "scope",
        ],
    );
}

#[test]
fn negative_select_borrow_conflict_control_flow_and_refutable_pattern_rejected() {
    let select_alias_mut = r#"
fn bump(p: i64~) -> i64 {
    yield_now();
    p.* = p.* + 1;
    return p.*;
}

fn main() -> i32 {
    var x: i64 = 0;
    let r = select {
        a = bump(x~) => a,
        b = bump(x~) => b,
    };
    return i32(r);
}
"#;
    assert_rejected(
        "select_alias_mut",
        select_alias_mut,
        &["LoanConflict", "borrow", "loan", "conflict"],
    );

    let select_cand_return = r#"
fn main() -> i32 {
    let r = select {
        a = return 1 => a,
        b = 2 => b,
    };
    return r;
}
"#;
    assert_rejected(
        "select_cand_return",
        select_cand_return,
        &["select", "return"],
    );

    let select_cand_propagate = r#"
fn maybe() -> i32!i32 {
    return .ok(1);
}

fn run() -> i32!i32 {
    let r = select {
        a = maybe()! => a,
        b = 2 => b,
    };
    return .ok(r);
}

fn main() -> i32 {
    run() match {
        .ok(v) => return v,
        .err(_) => return 1,
    };
}
"#;
    assert_rejected(
        "select_cand_propagate",
        select_cand_propagate,
        &["select", "propagate", "!"],
    );

    let select_refutable = r#"
fn main() -> i32 {
    let r = select {
        1 = 1 => 10,
        b = 2 => b,
    };
    return r;
}
"#;
    assert_rejected(
        "select_refutable",
        select_refutable,
        &["irrefutable", "refutable", "select"],
    );
}

#[test]
fn negative_linear_task_result_and_external_scope_rules_rejected() {
    let linear_result = r#"
struct Token {
    id: i32,
}

impl Linear for Token {
    fn abandon(self) {}
}

impl Token {
    fn consume(self) -> i32 {
        return self.id;
    }
}

fn make_tok() -> Token {
    return Token { id: 1 };
}

fn main() -> i32 {
    let t = go make_tok();
    let tok = t.wait();
    return tok.consume();
}
"#;
    assert_rejected("linear_result", linear_result, &["Linear"]);

    let double_external_go = r#"
fn start_two<@s>() -> Task<@s, i32> {
    let _orphan = go@s { 1 };
    return go@s { 2 };
}

fn main() -> i32 {
    let t = start_two();
    return t.wait();
}
"#;
    assert_rejected(
        "double_external_go",
        double_external_go,
        &["external", "task", "go@"],
    );

    let task_escape_scope = r#"
fn main() -> i32 {
    let escaped = blk: {
        let t = go@blk { 1 };
        t
    };
    return escaped.wait();
}
"#;
    assert_rejected(
        "task_escape_scope",
        task_escape_scope,
        &["EscapingLocalBorrow", "escape", "scope", "Scope", "outlive"],
    );
}
