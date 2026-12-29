//! Executable Body-IR and dual-backend native tests for Task Scope Exit
//! Alignment (`_zil_design.md §10.2`, `spec/scope.md §5.1`, `spec/async.md §5.1`,
//! Formal Appendix §4.2 & §8.1 Item 14):
//!
//! 1. Direct return & tail-return of `.err(...)`, `None`, `.ok(None)` (on `T?!E`),
//!    and `!` propagation failure edges emit `TaskScopeCancelWait` (request cancel
//!    first, then wait) and agree cleanly with `drop_elab` + `zil-check` linear
//!    `abandon`.
//! 2. Ordinary variable returns (`let v = .err(7); return v;`, `let v = None; return v;`,
//!    `let v = .ok(None); return v;`) and ordinary call returns (`return compute();`)
//!    emit `TaskScopeWait` (WAIT ONLY, do NOT cancel children), invariant under
//!    `O0` and `O2` optimization / inlining / constant propagation.
//! 3. Cancellation arriving while waiting in `TaskScopeWait` propagates downward
//!    to children and MUST NOT be overwritten by a racing child that completes
//!    promptly (nor restore a pending success delivery); pending `Linear` return
//!    values are abandoned on cancel.
//! 4. Zero-child task scopes do NOT fabricate a cancellation point on normal return
//!    and exit cleanly without spurious cancellation or traps.
//! 5. Nested task scopes exit inner-to-outer, quiescing children before dropping
//!    same-scope locals and guards.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{Body, Callee, IntrinsicOp, Terminator};

fn temp_dir(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("zil-task-scope-exit-{name}-{}", std::process::id()));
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

fn lower_solve_check(label: &str, src: &str) -> zil_check::VerifiedModule {
    let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
        .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
    let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
        .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
    zil_check::check_module(
        lowered.module,
        &cert,
        zil_check::CheckBudget { steps: 300_000 },
    )
    .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"))
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let verified = lower_solve_check(label, src);
    let triple = zil_base::TargetProfile::host_llvm().triple;
    for units_req in [1usize, 2usize] {
        let units = zil_backend_llvm::emit_verified_body_units(&verified, true, units_req)
            .unwrap_or_else(|e| {
                panic!("emit_verified_body_units({units_req}) failed for {label}: {e:?}")
            });
        for (ui, ir) in units.iter().enumerate() {
            zil_backend_llvm::build_structured_module(ir, &triple, &format!("ts-exit-{ui}"))
                .unwrap_or_else(|e| {
                    panic!(
                        "build_structured_module failed for {label} (units={units_req}, u={ui}): {e:?}\n{ir}"
                    )
                });
        }
    }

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
        let output = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("execute binary");
        assert_eq!(
            output.status.code(),
            Some(expected_exit),
            "{label} ({cfg_label}) unexpected exit code (stdout={:?}, stderr={:?})",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Computes blocks that can reach a `Terminator::Return` in `body` (i.e. excluding
/// pure cancel/trap-only blocks that terminate in `Terminator::Trap(Cancel)`).
fn blocks_reaching_return(body: &Body) -> HashSet<usize> {
    let preds = body.predecessors();
    let mut reaches = HashSet::new();
    let mut stack = Vec::new();
    for (bi, block) in body.blocks.iter().enumerate() {
        if matches!(block.terminator, Terminator::Return { .. }) {
            reaches.insert(bi);
            stack.push(bi);
        }
    }
    while let Some(bi) = stack.pop() {
        for &(pred, _) in &preds[bi] {
            if reaches.insert(pred.index()) {
                stack.push(pred.index());
            }
        }
    }
    reaches
}

#[derive(Debug, Default)]
struct ScopeExitCounts {
    wait_on_return_path: usize,
    wait_with_cancel_edge_on_return_path: usize,
    cancel_wait_on_return_path: usize,
    cancel_wait_in_trap_only_path: usize,
}

fn count_scope_exits(body: &Body) -> ScopeExitCounts {
    let reaches_ret = blocks_reaching_return(body);
    let mut counts = ScopeExitCounts::default();
    for (bi, block) in body.blocks.iter().enumerate() {
        let on_ret = reaches_ret.contains(&bi);
        if let Terminator::Call { callee, cancel, .. } = &block.terminator {
            match callee {
                Callee::Intrinsic(IntrinsicOp::TaskScopeWait) => {
                    if on_ret {
                        counts.wait_on_return_path += 1;
                        if cancel.is_some() {
                            counts.wait_with_cancel_edge_on_return_path += 1;
                        }
                    }
                }
                Callee::Intrinsic(IntrinsicOp::TaskScopeCancelWait) => {
                    if on_ret {
                        counts.cancel_wait_on_return_path += 1;
                    } else {
                        counts.cancel_wait_in_trap_only_path += 1;
                    }
                }
                _ => {}
            }
        }
    }
    counts
}

#[test]
fn item14_body_ir_exit_classification_all_forms() {
    let src = r#"
fn compute_err() -> i32!i32 {
    return .err(7);
}

fn compute_none() -> i32? {
    return None;
}

fn compute_ok_none() -> i32?!i32 {
    return .ok(None);
}

fn ret_direct_err() -> i32!i32 {
    let _c = go { yield_now(); };
    return .err(7);
}

fn tail_direct_err() -> i32!i32 {
    let _c = go { yield_now(); };
    .err(7)
}

fn ret_direct_none() -> i32? {
    let _c = go { yield_now(); };
    return None;
}

fn tail_direct_none() -> i32? {
    let _c = go { yield_now(); };
    None
}

fn ret_direct_ok_none() -> i32?!i32 {
    let _c = go { yield_now(); };
    return .ok(None);
}

fn tail_direct_ok_none() -> i32?!i32 {
    let _c = go { yield_now(); };
    .ok(None)
}

fn ret_coerced_none_in_opt_err() -> i32?!i32 {
    let _c = go { yield_now(); };
    return None;
}

fn prop_err_bang() -> i32!i32 {
    let _c = go { yield_now(); };
    let x = compute_err()!;
    return .ok(x);
}

fn prop_opt_bang_in_opt_err() -> i32?!i32 {
    let _c = go { yield_now(); };
    let x = compute_none()!;
    return .ok(Option.Some(x));
}

fn ret_var_err() -> i32!i32 {
    let _c = go { yield_now(); };
    let v: i32!i32 = .err(7);
    return v;
}

fn ret_var_none() -> i32? {
    let _c = go { yield_now(); };
    let v: i32? = None;
    return v;
}

fn ret_var_ok_none() -> i32?!i32 {
    let _c = go { yield_now(); };
    let v: i32?!i32 = .ok(None);
    return v;
}

fn ret_call_err() -> i32!i32 {
    let _c = go { yield_now(); };
    return compute_err();
}

fn ret_call_none() -> i32? {
    let _c = go { yield_now(); };
    return compute_none();
}

fn ret_call_ok_none() -> i32?!i32 {
    let _c = go { yield_now(); };
    return compute_ok_none();
}

fn main() -> i32 {
    let _ = ret_direct_err();
    let _ = tail_direct_err();
    let _ = ret_direct_none();
    let _ = tail_direct_none();
    let _ = ret_direct_ok_none();
    let _ = tail_direct_ok_none();
    let _ = ret_coerced_none_in_opt_err();
    let _ = prop_err_bang();
    let _ = prop_opt_bang_in_opt_err();
    let _ = ret_var_err();
    let _ = ret_var_none();
    let _ = ret_var_ok_none();
    let _ = ret_call_err();
    let _ = ret_call_none();
    let _ = ret_call_ok_none();
    return 0;
}
"#;
    let verified = lower_solve_check("item14_ir_matrix", src);
    let by_name: HashMap<&str, ScopeExitCounts> = verified
        .module()
        .functions
        .iter()
        .map(|f| (f.name.as_str(), count_scope_exits(&f.body)))
        .collect();

    // 1. Direct failure returns & tail-returns MUST emit `TaskScopeCancelWait` (no `TaskScopeWait`).
    for fname in [
        "ret_direct_err",
        "tail_direct_err",
        "ret_direct_none",
        "tail_direct_none",
        "ret_direct_ok_none",
        "tail_direct_ok_none",
        "ret_coerced_none_in_opt_err",
    ] {
        let c = by_name
            .get(fname)
            .unwrap_or_else(|| panic!("missing function `{fname}`"));
        assert!(
            c.cancel_wait_on_return_path >= 1 && c.wait_on_return_path == 0,
            "`{fname}` must emit TaskScopeCancelWait on failure return path (got {c:?})"
        );
    }

    // 2. `!` propagation failure edges MUST emit `TaskScopeCancelWait` on the failure edge
    //    and `TaskScopeWait` (with cancel edge) on the normal success return edge.
    for fname in ["prop_err_bang", "prop_opt_bang_in_opt_err"] {
        let c = by_name
            .get(fname)
            .unwrap_or_else(|| panic!("missing function `{fname}`"));
        assert!(
            c.cancel_wait_on_return_path >= 1
                && c.wait_on_return_path >= 1
                && c.wait_with_cancel_edge_on_return_path == c.wait_on_return_path,
            "`{fname}` must emit TaskScopeCancelWait on `!` failure edge and TaskScopeWait(cancel: Some) on ok edge (got {c:?})"
        );
    }

    // 3. Ordinary variable returns and ordinary call returns MUST emit ONLY `TaskScopeWait`
    //    (with cancel edge) on paths reaching Return — NEVER `TaskScopeCancelWait` on Return paths!
    for fname in [
        "ret_var_err",
        "ret_var_none",
        "ret_var_ok_none",
        "ret_call_err",
        "ret_call_none",
        "ret_call_ok_none",
    ] {
        let c = by_name
            .get(fname)
            .unwrap_or_else(|| panic!("missing function `{fname}`"));
        assert!(
            c.wait_on_return_path >= 1
                && c.wait_with_cancel_edge_on_return_path == c.wait_on_return_path
                && c.cancel_wait_on_return_path == 0,
            "`{fname}` must emit TaskScopeWait(cancel: Some) and ZERO TaskScopeCancelWait on Return paths (got {c:?})"
        );
    }
}

#[test]
fn item14_observable_cancel_vs_wait_all_forms_native() {
    let dir = temp_dir("observable_matrix");
    let src = r#"
struct DropLog {
    log: Cell<i64>^,
    tag: i64,
}

impl Drop for DropLog {
    fn drop(self: Self~) {
        self.log.set(self.log.get() * 10 + self.tag);
    }
}

// Child observes whether it received cancellation (sets obs = 100 + step)
// or ran all 4 cooperative steps to normal completion (sets obs = 200).
fn probe_child(obs: Cell<i64>^) {
    var step: i64 = 0;
    while step < 4 {
        if is_cancelled() {
            obs.set(100 + step);
            return;
        }
        step = step + 1;
        yield_now();
    }
    obs.set(200);
}

fn compute_err() -> i32!i32 {
    return .err(7);
}

fn compute_none() -> i32? {
    return None;
}

fn compute_ok_none() -> i32?!i32 {
    return .ok(None);
}

// --- Failure exits (MUST cancel child -> obs == 100) ---

fn case_direct_err(obs: Cell<i64>^) -> i32!i32 {
    let _c = go probe_child(obs);
    return .err(7);
}

fn case_tail_err(obs: Cell<i64>^) -> i32!i32 {
    let _c = go probe_child(obs);
    .err(7)
}

fn case_direct_none(obs: Cell<i64>^) -> i32? {
    let _c = go probe_child(obs);
    return None;
}

fn case_tail_none(obs: Cell<i64>^) -> i32? {
    let _c = go probe_child(obs);
    None
}

fn case_direct_ok_none(obs: Cell<i64>^) -> i32?!i32 {
    let _c = go probe_child(obs);
    return .ok(None);
}

fn case_tail_ok_none(obs: Cell<i64>^) -> i32?!i32 {
    let _c = go probe_child(obs);
    .ok(None)
}

fn case_bang_err(obs: Cell<i64>^) -> i32!i32 {
    let _c = go probe_child(obs);
    let v = compute_err()!;
    return .ok(v);
}

fn case_bang_opt_in_opt_err(obs: Cell<i64>^) -> i32?!i32 {
    let _c = go probe_child(obs);
    let v = compute_none()!;
    return .ok(Option.Some(v));
}

// --- Normal exits carrying error/none (MUST WAIT ONLY -> obs == 200, even at O2!) ---

fn case_var_err(obs: Cell<i64>^) -> i32!i32 {
    let _c = go probe_child(obs);
    let v: i32!i32 = .err(7);
    return v;
}

fn case_var_none(obs: Cell<i64>^) -> i32? {
    let _c = go probe_child(obs);
    let v: i32? = None;
    return v;
}

fn case_var_ok_none(obs: Cell<i64>^) -> i32?!i32 {
    let _c = go probe_child(obs);
    let v: i32?!i32 = .ok(None);
    return v;
}

fn case_call_err(obs: Cell<i64>^) -> i32!i32 {
    let _c = go probe_child(obs);
    return compute_err();
}

fn case_call_none(obs: Cell<i64>^) -> i32? {
    let _c = go probe_child(obs);
    return compute_none();
}

fn case_call_ok_none(obs: Cell<i64>^) -> i32?!i32 {
    let _c = go probe_child(obs);
    return compute_ok_none();
}

// --- Nested task scopes: inner-to-outer order & break only waits inner ---

fn case_nested_failure_order(log: Cell<i64>^) -> i32!i32 {
    let outer_g = DropLog { log: log, tag: 4 };
    let _outer_t = go {
        let og = DropLog { log: log, tag: 3 };
        while !is_cancelled() {
            yield_now();
        }
        let _k = og;
    };
    inner: {
        let inner_g = DropLog { log: log, tag: 2 };
        let _inner_t = go@inner {
            let ig = DropLog { log: log, tag: 1 };
            while !is_cancelled() {
                yield_now();
            }
            let _k = ig;
        };
        return .err(9);
    }
    let _ko = outer_g;
    return .ok(0);
}

fn case_break_waits_only_inner(obs_inner: Cell<i64>^, obs_outer: Cell<i64>^) -> i32 {
    let _outer = go {
        yield_now();
        yield_now();
        obs_outer.set(55);
    };
    blk: {
        let _inner = go@blk probe_child(obs_inner);
        break :blk;
    }
    // Inner child MUST have completed (200) without cancellation on `break :blk`.
    if obs_inner.get() != 200 {
        return 1;
    }
    return 0;
}

fn main() -> i32 {
    let obs: Cell<i64> = Cell.new(0);
    let op: Cell<i64>^ = obs^;

    // 1. Direct `.err(7)` cancels child & still delivers `.err(7)`.
    op.set(0);
    var ok_val: bool = false;
    case_direct_err(op) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 7; }
    };
    if !ok_val || op.get() != 100 { return 1; }

    // 2. Tail `.err(7)` cancels child & still delivers `.err(7)`.
    op.set(0);
    ok_val = false;
    case_tail_err(op) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 7; }
    };
    if !ok_val || op.get() != 100 { return 2; }

    // 3. Direct `None` cancels child & still delivers `None`.
    op.set(0);
    ok_val = false;
    case_direct_none(op) match {
        Option.None() => { ok_val = true; }
        Option.Some(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 100 { return 3; }

    // 4. Tail `None` cancels child & still delivers `None`.
    op.set(0);
    ok_val = false;
    case_tail_none(op) match {
        Option.None() => { ok_val = true; }
        Option.Some(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 100 { return 4; }

    // 5. Direct `.ok(None)` on `T?!E` cancels child & still delivers `.ok(None)`.
    op.set(0);
    ok_val = false;
    case_direct_ok_none(op) match {
        .ok(inner) => {
            inner match {
                Option.None() => { ok_val = true; }
                Option.Some(_) => { ok_val = false; }
            };
        }
        .err(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 100 { return 5; }

    // 6. Tail `.ok(None)` on `T?!E` cancels child & still delivers `.ok(None)`.
    op.set(0);
    ok_val = false;
    case_tail_ok_none(op) match {
        .ok(inner) => {
            inner match {
                Option.None() => { ok_val = true; }
                Option.Some(_) => { ok_val = false; }
            };
        }
        .err(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 100 { return 6; }

    // 7. `!` propagation on `T!E` cancels child & delivers `.err(7)`.
    op.set(0);
    ok_val = false;
    case_bang_err(op) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 7; }
    };
    if !ok_val || op.get() != 100 { return 7; }

    // 8. `!` propagation on `T?` inside `T?!E` cancels child & delivers `.ok(None)`.
    op.set(0);
    ok_val = false;
    case_bang_opt_in_opt_err(op) match {
        .ok(inner) => {
            inner match {
                Option.None() => { ok_val = true; }
                Option.Some(_) => { ok_val = false; }
            };
        }
        .err(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 100 { return 8; }

    // 9. `let v = .err(7); return v;` -> WAIT ONLY (child runs to completion -> 200)!
    op.set(0);
    ok_val = false;
    case_var_err(op) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 7; }
    };
    if !ok_val || op.get() != 200 { return 9; }

    // 10. `let v: i32? = None; return v;` -> WAIT ONLY (200)!
    op.set(0);
    ok_val = false;
    case_var_none(op) match {
        Option.None() => { ok_val = true; }
        Option.Some(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 200 { return 10; }

    // 11. `let v: i32?!i32 = .ok(None); return v;` -> WAIT ONLY (200)!
    op.set(0);
    ok_val = false;
    case_var_ok_none(op) match {
        .ok(inner) => {
            inner match {
                Option.None() => { ok_val = true; }
                Option.Some(_) => { ok_val = false; }
            };
        }
        .err(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 200 { return 11; }

    // 12. `return compute_err();` -> WAIT ONLY (200, invariant under O2 inlining)!
    op.set(0);
    ok_val = false;
    case_call_err(op) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 7; }
    };
    if !ok_val || op.get() != 200 { return 12; }

    // 13. `return compute_none();` -> WAIT ONLY (200)!
    op.set(0);
    ok_val = false;
    case_call_none(op) match {
        Option.None() => { ok_val = true; }
        Option.Some(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 200 { return 13; }

    // 14. `return compute_ok_none();` -> WAIT ONLY (200)!
    op.set(0);
    ok_val = false;
    case_call_ok_none(op) match {
        .ok(inner) => {
            inner match {
                Option.None() => { ok_val = true; }
                Option.Some(_) => { ok_val = false; }
            };
        }
        .err(_) => { ok_val = false; }
    };
    if !ok_val || op.get() != 200 { return 14; }

    // 15. Nested task scopes exit strictly inner-to-outer:
    //     inner_t (1) -> inner_g (2) -> outer_t (3) -> outer_g (4) => 1234.
    let nlog: Cell<i64> = Cell.new(0);
    let nlp: Cell<i64>^ = nlog^;
    ok_val = false;
    case_nested_failure_order(nlp) match {
        .ok(_) => { ok_val = false; }
        .err(e) => { ok_val = e == 9; }
    };
    if !ok_val || nlp.get() != 1234 { return 15; }

    // 16. `break :blk` waits only inner scope without cancelling inner child.
    let oi: Cell<i64> = Cell.new(0);
    let oo: Cell<i64> = Cell.new(0);
    if case_break_waits_only_inner(oi^, oo^) != 0 || oo.get() != 55 {
        return 16;
    }

    return 42;
}
"#;
    run_dual_native(&dir, "observable_matrix", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item14_linear_abandon_with_ok_none_and_task_scope_native() {
    let dir = temp_dir("linear_ok_none");
    let src = r#"
struct Txn {
    tag: i64,
    log: Cell<i64>^,
}

impl Txn {
    fn commit(self) -> i32 {
        return i32(self.tag);
    }
}

impl Linear for Txn {
    fn abandon(self) {
        self.log.set(self.log.get() * 10 + self.tag);
    }
}

fn always_none() -> i32? {
    return None;
}

// Direct `.ok(None)` on `T?!E` with live `Linear` AND spawned child task:
// child MUST cancel & quiesce (tag 1) BEFORE `Txn::abandon` (tag 2).
fn direct_ok_none_with_linear(log: Cell<i64>^) -> i32?!i32 {
    let tx = Txn { tag: 2, log: log };
    let _c = go {
        while !is_cancelled() {
            yield_now();
        }
        log.set(log.get() * 10 + 1);
    };
    return .ok(None);
}

// Tail `.ok(None)` on `T?!E` with live `Linear` AND spawned child task:
// child MUST cancel & quiesce (tag 3) BEFORE `Txn::abandon` (tag 4).
fn tail_ok_none_with_linear(log: Cell<i64>^) -> i32?!i32 {
    let tx = Txn { tag: 4, log: log };
    let _c = go {
        while !is_cancelled() {
            yield_now();
        }
        log.set(log.get() * 10 + 3);
    };
    .ok(None)
}

// `opt!` propagating `None` inside `T?!E` with live `Linear` AND spawned child task:
// child MUST cancel & quiesce (tag 5) BEFORE `Txn::abandon` (tag 6).
fn bang_none_in_opt_err_with_linear(log: Cell<i64>^) -> i32?!i32 {
    let tx = Txn { tag: 6, log: log };
    let _c = go {
        while !is_cancelled() {
            yield_now();
        }
        log.set(log.get() * 10 + 5);
    };
    let v = always_none()!;
    return .ok(Option.Some(v + tx.commit()));
}

fn is_ok_none(r: i32?!i32) -> bool {
    r match {
        .ok(inner) => {
            inner match {
                Option.None() => return true,
                Option.Some(_) => return false,
            };
        }
        .err(_) => return false,
    };
}

fn main() -> i32 {
    let log: Cell<i64> = Cell.new(0);
    let lp: Cell<i64>^ = log^;

    if !is_ok_none(direct_ok_none_with_linear(lp)) { return 1; }
    if !is_ok_none(tail_ok_none_with_linear(lp)) { return 2; }
    if !is_ok_none(bang_none_in_opt_err_with_linear(lp)) { return 3; }

    // Expected exact log: 1 -> 12 -> 123 -> 1234 -> 12345 -> 123456
    if lp.get() != 123456 {
        return 4;
    }
    return 42;
}
"#;
    run_dual_native(&dir, "linear_ok_none", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item14_cancel_during_wait_propagates_and_not_overwritten_by_fast_child_native() {
    let dir = temp_dir("cancel_during_wait");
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

struct Txn {
    log: Cell<i64>^,
    tag: i64,
}

impl Txn {
    fn commit(self) -> i64 {
        return self.tag;
    }
}

impl Linear for Txn {
    fn abandon(self) {
        self.log.set(self.log.get() * 10 + self.tag);
    }
}

// Scenario A: Parent executes normal `return 42;` while waiting on a yielding child.
// Cancellation arrives during `TaskScopeWait`: MUST propagate to child (cancelling
// it at `yield_now()` so `reached_after` stays 0 and `child_g` drops -> tag 1),
// drop parent guard (tag 2), and return Cancelled (`Option.None()`), NOT `Some(42)`.
fn parent_normal_return_cancel_during_wait(
    entered: Cell<i64>^,
    reached_after: Cell<i64>^,
    log: Cell<i64>^,
) -> i64 {
    let parent_g = DropTag { log: log, tag: 2 };
    let _child = go {
        let child_g = DropTag { log: log, tag: 1 };
        while true {
            yield_now();
        }
        reached_after.set(999);
        let _k = child_g;
    };
    entered.set(1);
    return 42;
}

// Scenario B: Movable child observes propagated `is_cancelled()` during parent's
// `TaskScopeWait` and STILL COMPLETES NORMALLY (no cancellation point inside child;
// sets `child_done = 1` and returns `999` cleanly). Even though the child finished
// normally without being aborted, parent MUST take the selected cancel exit
// (`Option.None()`) and NEVER restore pending `77`!
fn parent_racing_fast_child(
    entered: Cell<i64>^,
    child_started: AtomicI64^,
    child_done: AtomicI64^,
    never_yield: bool,
) -> i64 {
    let _child = go {
        atomic_store_ordered(child_started, 1i64, MemoryOrder.Release);
        while !is_cancelled() {
            if never_yield {
                yield_now();
            }
        }
        atomic_store_ordered(child_done, 1i64, MemoryOrder.Release);
        return 999;
    };
    while atomic_load_ordered(child_started, MemoryOrder.Acquire) == 0 {
        yield_now();
    }
    entered.set(1);
    return 77;
}

// Scenario C: Callee function has a pending `Linear` return value (`return tx;`) and is
// cancelled while waiting in `TaskScopeWait`. Child must cancel & quiesce (tag 3)
// and pending `tx` MUST be abandoned (tag 4), propagating Cancel to caller task
// (so `tx.commit()` is NEVER reached and `pc.cancel()` returns `Option.None()`).
fn helper_linear_return_cancelled_during_wait(
    entered: Cell<i64>^,
    log: Cell<i64>^,
) -> Txn {
    let tx = Txn { log: log, tag: 4 };
    let _child = go {
        let g = DropTag { log: log, tag: 3 };
        while true {
            yield_now();
        }
        let _k = g;
    };
    entered.set(1);
    return tx;
}

// Scenario D: Task directly returns a `Drop` value (`DropTag`) while waiting on
// a child in `TaskScopeWait`. Cancellation arriving during wait MUST cancel child
// (tag 5), drop the undelivered return value (tag 6), and yield `Option.None()`.
fn parent_drop_return_cancelled_during_wait(
    entered: Cell<i64>^,
    log: Cell<i64>^,
) -> DropTag {
    let ret_val = DropTag { log: log, tag: 6 };
    let _child = go {
        let g = DropTag { log: log, tag: 5 };
        while true {
            yield_now();
        }
        let _k = g;
    };
    entered.set(1);
    return ret_val;
}

fn main() -> i32 {
    // --- Scenario A ---
    let ent_a: Cell<i64> = Cell.new(0);
    let after_a: Cell<i64> = Cell.new(0);
    let log_a: Cell<i64> = Cell.new(0);
    let pa = go parent_normal_return_cancel_during_wait(ent_a^, after_a^, log_a^);
    while ent_a.get() == 0 {
        if pa.is_ready() {
            return 10;
        }
    }
    // `pa` is now suspended inside `TaskScopeWait` waiting on its yielding child.
    var a_cancelled: bool = false;
    pa.cancel() match {
        Option.None() => { a_cancelled = true; }
        Option.Some(_) => { a_cancelled = false; }
    };
    if !a_cancelled || after_a.get() != 0 || log_a.get() != 12 {
        return 1;
    }

    // --- Scenario B (movable child observes cancel & finishes normally; cancel NOT overwritten!) ---
    let ent_b: Cell<i64> = Cell.new(0);
    let started_b: AtomicI64 = AtomicI64.new(0);
    let done_b: AtomicI64 = AtomicI64.new(0);
    let pb = go parent_racing_fast_child(ent_b^, started_b^, done_b^, false);
    while ent_b.get() == 0 {
        if pb.is_ready() {
            return 20;
        }
    }
    var b_cancelled: bool = false;
    pb.cancel() match {
        Option.None() => { b_cancelled = true; }
        Option.Some(_) => { b_cancelled = false; }
    };
    if !b_cancelled || atomic_load_ordered(done_b^, MemoryOrder.Acquire) != 1 {
        return 2;
    }

    // --- Scenario C (pending Linear return value in callee abandoned on cancel during wait) ---
    let ent_c: Cell<i64> = Cell.new(0);
    let log_c: Cell<i64> = Cell.new(0);
    let ec: Cell<i64>^ = ent_c^;
    let lc: Cell<i64>^ = log_c^;
    let pc = go {
        let tx = helper_linear_return_cancelled_during_wait(ec, lc);
        return tx.commit();
    };
    while ent_c.get() == 0 {
        if pc.is_ready() {
            return 30;
        }
    }
    var c_cancelled: bool = false;
    pc.cancel() match {
        Option.None() => { c_cancelled = true; }
        Option.Some(_) => { c_cancelled = false; }
    };
    if !c_cancelled || log_c.get() != 34 {
        return 3;
    }

    // --- Scenario D (pending Drop return value dropped on cancel during wait) ---
    let ent_d: Cell<i64> = Cell.new(0);
    let log_d: Cell<i64> = Cell.new(0);
    let pd = go parent_drop_return_cancelled_during_wait(ent_d^, log_d^);
    while ent_d.get() == 0 {
        if pd.is_ready() {
            return 40;
        }
    }
    var d_cancelled: bool = false;
    pd.cancel() match {
        Option.None() => { d_cancelled = true; }
        Option.Some(_) => { d_cancelled = false; }
    };
    if !d_cancelled || log_d.get() != 56 {
        return 4;
    }

    return 42;
}
"#;
    run_dual_native(&dir, "cancel_during_wait", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item14_zero_child_task_scope_does_not_fabricate_cancel_point_native() {
    let dir = temp_dir("zero_child_scope");
    let src = r#"
// Function has a lexical task scope (because of the `go` inside `if spawn`),
// but when `spawn == false` zero child tasks are registered.
// `spec/async.md §5.1`: Do NOT fabricate a cancellation point when there are no
// unfinished child tasks to wait on!
fn zero_child_worker(spawn: bool, log: Cell<i64>^) -> i64 {
    if spawn {
        let _c = go {
            yield_now();
            log.set(999);
        };
    }
    // Also exercise a zero-child nested labeled task scope.
    inner: {
        if spawn {
            let _c2 = go@inner {
                yield_now();
                log.set(888);
            };
        }
    }
    if is_cancelled() {
        log.set(10);
        return 25;
    }
    return 33;
}

fn main() -> i32 {
    let log: Cell<i64> = Cell.new(0);
    let lp: Cell<i64>^ = log^;

    // 1. Zero-child scope under normal wait returns 33 cleanly without trapping.
    let t_norm = go zero_child_worker(false, lp);
    if t_norm.wait() != 33 || lp.get() != 0 {
        return 1;
    }

    // 2. Zero-child scope when already cancelled MUST NOT fabricate a cancel point
    //    on `inner` exit or `return 25;` -> `t_canc.cancel()` MUST return `Option.Some(25)`!
    let t_canc = go zero_child_worker(false, lp);
    var got: i64 = -1;
    t_canc.cancel() match {
        Option.Some(v) => { got = v; }
        Option.None() => { got = -2; }
    };
    if got != 25 || lp.get() != 10 {
        return 2;
    }

    return 42;
}
"#;
    run_dual_native(&dir, "zero_child_scope", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}
