//! Body-IR CFG `unsafe` + `ghost linear` + `Drop`/`Abandon` + Sound FFI Verifier.
//!
//! Enforces linear-ghost drop and FFI wrapper rules strictly on Body IR (ZERO AST-based
//! `ProvedKernel` authorization!):
//! 1. **Body-IR CFG One-Shot Drop Settlement**: anchors every `#ghost consume` / `#proof { consume }`
//!    and `defer` registration point onto Body-IR basic blocks via `sym_exec::bind_inline_point` and
//!    walks the Body-IR CFG for `FnRole::Drop` / `FnRole::Abandon` / `close` methods on structs
//!    holding `#ghost linear` resource tokens:
//!    - Single-branch consume (`if c { #ghost consume self.perm }`) -> REJECTED (leak on `else`!).
//!    - Mutually exclusive both-branch consume (`if c { consume } else { consume }`) -> ACCEPTED!
//!    - Double-consume or consume inside a natural loop -> REJECTED!
//!    - Early `return` before consume (without active `defer`) -> REJECTED!
//!    - `defer { #ghost consume self.perm }` -> runs LIFO at every reachable `Return` after registration!
//!    - Unanchored records or truncated CFG walks -> `Incomplete` (`Unsupported`/`Truncated`), NEVER `ProvedKernel`!
//! 2. **Sound FFI Separation, External Total-Return Consistency, & SMT Verification**:
//!    - External `extern "C"` declarations with one or more `#spec` blocks: checked for per-block
//!      `SAT(requires ∧ ensures)` AND pairwise total-return consistency on overlapping inputs
//!      (`∀params. (req_i ∧ req_j) => ∃result. (ret_bounds ∧ ens_i ∧ ens_j)`), and transparently
//!      recorded in `TrustLedger.axioms` (`ObligationStatus::TrustedAxiom`).
//!    - User ZIL wrappers calling `extern "C"`, using raw pointers, or containing `UnsafeEnter`
//!      (`trust { ... }`):
//!      - Without a `#spec` (or raw-ptr/`trust` with empty `ensures`): recorded as
//!        `ObligationStatus::Unproved` -> `ProveVerdict::Incomplete` (NEVER auto-proved!).
//!      - With a `#spec`: verifies callee preconditions semantically at call sites (labeling failed
//!        `has_nul(...)` preconditions as `ffi_nul::<fn>` without fragile name heuristics), havocs
//!        mutable/aliased args on calls, and discharges EVERY wrapper `ensures` clause via SMT!

use crate::ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationStatus, ProofRecord, TrustLedger,
    UnsafeObligationRecord,
};
use crate::reuse::{
    LemmaDepSummary, ObservedProofGoal, OwnerDependencySlice, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, compute_ffi_extern_dependency_slice,
    compute_fn_dependency_slice, goal_result_fp, normalize_pointer_width,
};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, check_vc_with_cache};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_ir::body::{
    Callee, EdgeKind, FnRole, Function, InstructionKind, Module as IrModule, Operand, PlaceRoot,
    Terminator, TyKind,
};
use zil_syntax::ast::Module as AstModule;
use zil_syntax::formal::{FormalClause, FormalExpr, FormalStmtNode, GhostStmt, ProofStep};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinearGhostState {
    Available,
    Consumed,
}

type StateMap = BTreeMap<String, LinearGhostState>;

/// Checks every `FnRole::Drop` / `FnRole::Abandon` / `close` method and every user `unsafe` /
/// `extern "C"` boundary in `verified` against `spec`, updating `ledger`.
pub fn verify_unsafe_and_drop(
    verified: &VerifiedModule,
    ast_mod: &AstModule,
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    ledger: &mut TrustLedger,
) {
    verify_unsafe_and_drop_modules(verified, &[("", ast_mod)], spec, solver, strict, ledger);
}

pub fn verify_unsafe_and_drop_modules(
    verified: &VerifiedModule,
    ast_modules: &[(&str, &AstModule)],
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    ledger: &mut TrustLedger,
) {
    let empty_lemmas = BTreeMap::new();
    let mut stats = ProofReuseStats::default();
    let mut observed = Vec::new();
    verify_unsafe_and_drop_modules_with_cache(
        verified,
        ast_modules,
        spec,
        solver,
        strict,
        64,
        &empty_lemmas,
        ledger,
        None,
        &mut stats,
        &mut observed,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn verify_unsafe_and_drop_modules_with_cache(
    verified: &VerifiedModule,
    _ast_modules: &[(&str, &AstModule)],
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) {
    let pw = normalize_pointer_width(pointer_width);
    let ir = verified.module();
    let linear_ghost_types: BTreeSet<&str> = spec
        .ghost_structs
        .iter()
        .filter(|g| g.linear)
        .map(|g| g.name.as_str())
        .collect();

    // Map struct_name -> list of linear ghost field names.
    let mut struct_linear_fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for gf in &spec.ghost_fields {
        if linear_ghost_types.contains(gf.field_ty.as_str()) {
            struct_linear_fields
                .entry(gf.struct_name.clone())
                .or_default()
                .push(gf.field_name.clone());
        }
    }

    // 1. Audit every `extern "C"` declaration that carries one or more `#spec` blocks
    //    (including pairwise total-return consistency on overlapping inputs!).
    let extern_specs =
        audit_extern_ffi_assumptions(spec, ir, solver, pw, ledger, cache, stats, observed_goals);

    // 2. Body-IR CFG path-sensitive audit of every `Drop` / `Abandon` / `close` method on structs
    //    with `#ghost linear` fields (ZERO AST-based `ProvedKernel` authorization!).
    for func in &ir.functions {
        if func.name.starts_with("std.") {
            continue;
        }
        match func.sig.role {
            FnRole::Drop(adt_id) | FnRole::Abandon(adt_id) => {
                let raw_name = ir.tys.adt(adt_id).name.as_str();
                let short_owner = raw_name.rsplit('.').next().unwrap_or(raw_name);
                if let Some(lin_fields) = struct_linear_fields
                    .get(raw_name)
                    .or_else(|| struct_linear_fields.get(short_owner))
                {
                    let method_name = if matches!(func.sig.role, FnRole::Drop(_)) {
                        "drop"
                    } else {
                        "abandon"
                    };
                    verify_method_linear_settlement_body_ir(
                        func,
                        ir,
                        short_owner,
                        method_name,
                        lin_fields,
                        spec,
                        ledger,
                    );
                }
            }
            _ => {
                if let Some((owner_raw, mname)) = split_method_name(&func.name) {
                    let short_owner = owner_raw.rsplit('.').next().unwrap_or(owner_raw);
                    if let Some(lin_fields) = struct_linear_fields
                        .get(owner_raw)
                        .or_else(|| struct_linear_fields.get(short_owner))
                        && matches!(mname, "drop" | "close" | "abandon")
                    {
                        verify_method_linear_settlement_body_ir(
                            func,
                            ir,
                            short_owner,
                            mname,
                            lin_fields,
                            spec,
                            ledger,
                        );
                    }
                }
            }
        }
    }

    // 3. Audit every user `unsafe` / FFI / raw-pointer / `UnsafeEnter` function in `verified`.
    //    Embedded `std.*` runtime primitives are outside user verification scope and
    //    explicitly disclosed in `TrustLedger.compiler_backend_trust`.
    for func in &ir.functions {
        if func.name.starts_with("std.") {
            continue;
        }
        let mut called_foreigns: Vec<String> = Vec::new();
        let mut has_raw_ptr = false;
        let mut has_unsafe_enter = false;
        for b in &func.body.blocks {
            for inst in &b.instructions {
                match &inst.kind {
                    InstructionKind::UnsafeEnter | InstructionKind::UnsafeExit => {
                        has_unsafe_enter = true;
                    }
                    InstructionKind::Assign {
                        value:
                            zil_ir::body::Rvalue::PtrAdd { .. }
                            | zil_ir::body::Rvalue::PtrCast { .. }
                            | zil_ir::body::Rvalue::AddrOf { .. },
                        ..
                    } => {
                        has_raw_ptr = true;
                    }
                    _ => {}
                }
            }
            if let Terminator::Call {
                callee: Callee::Foreign(fid),
                ..
            } = &b.terminator
            {
                let sym = ir
                    .foreigns
                    .get(fid.index())
                    .map(|fd| fd.symbol.clone())
                    .unwrap_or_else(|| format!("foreign_{}", fid.index()));
                called_foreigns.push(sym);
            }
        }
        if called_foreigns.is_empty() && !has_raw_ptr && !has_unsafe_enter {
            continue;
        }
        let owner_slice = compute_fn_dependency_slice(func, ir, spec, &[], lemma_summaries, pw);
        verify_ffi_and_raw_buf_obligations(
            func,
            ir,
            &called_foreigns,
            has_raw_ptr,
            has_unsafe_enter,
            &extern_specs,
            spec,
            solver,
            strict,
            pw,
            &owner_slice,
            ledger,
            cache,
            stats,
            observed_goals,
        );
    }
}

fn split_method_name(name: &str) -> Option<(&str, &str)> {
    if let Some((lhs, m)) = name.rsplit_once("::") {
        let owner = lhs.split("::").next().unwrap_or(lhs);
        Some((owner, m))
    } else {
        name.rsplit_once('.')
    }
}

// ============================================================================
// Part 1: Body-IR CFG Path-Sensitive Linear Ghost Settlement (ZERO AST Authorization!)
// ============================================================================

fn dedup_states(states: Vec<StateMap>) -> Vec<StateMap> {
    let mut set = BTreeSet::new();
    let mut out = Vec::new();
    for s in states {
        if set.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

fn apply_consume(states: &mut [StateMap], target: &str, fn_name: &str, errors: &mut Vec<String>) {
    let field = target.strip_prefix("self.").unwrap_or(target);
    for st in states.iter_mut() {
        if let Some(cur) = st.get_mut(field) {
            match *cur {
                LinearGhostState::Available => *cur = LinearGhostState::Consumed,
                LinearGhostState::Consumed => {
                    errors.push(format!(
                        "double-consume of linear ghost resource `self.{field}` in `{fn_name}`"
                    ));
                }
            }
        }
    }
}

fn apply_ghost_stmts_path_sensitive(
    stmts: &[GhostStmt],
    mut states: Vec<StateMap>,
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    for s in stmts {
        match s {
            GhostStmt::Consume(e) => {
                apply_consume(&mut states, &expr_path_name(e), fn_name, errors);
            }
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => {
                let t =
                    apply_ghost_stmts_path_sensitive(then_stmts, states.clone(), fn_name, errors);
                let e = apply_ghost_stmts_path_sensitive(else_stmts, states, fn_name, errors);
                let mut merged = t;
                merged.extend(e);
                states = dedup_states(merged);
            }
            _ => {}
        }
    }
    states
}

fn apply_proof_steps_path_sensitive(
    steps: &[ProofStep],
    mut states: Vec<StateMap>,
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    for s in steps {
        match s {
            ProofStep::Consume(e) => {
                apply_consume(&mut states, &expr_path_name(e), fn_name, errors);
            }
            ProofStep::Cases { branches, .. } => {
                let mut merged = Vec::new();
                for (_, bs) in branches {
                    merged.extend(apply_proof_steps_path_sensitive(
                        bs,
                        states.clone(),
                        fn_name,
                        errors,
                    ));
                }
                states = dedup_states(merged);
            }
            ProofStep::Induct { base, step, .. } => {
                let mut merged =
                    apply_proof_steps_path_sensitive(base, states.clone(), fn_name, errors);
                merged.extend(apply_proof_steps_path_sensitive(
                    step, states, fn_name, errors,
                ));
                states = dedup_states(merged);
            }
            ProofStep::Have { by, .. } => {
                states = apply_proof_steps_path_sensitive(by, states, fn_name, errors);
            }
            _ => {}
        }
    }
    states
}

fn ghost_stmts_have_consume(stmts: &[GhostStmt]) -> bool {
    stmts.iter().any(|s| match s {
        GhostStmt::Consume(_) => true,
        GhostStmt::If {
            then_stmts,
            else_stmts,
            ..
        } => ghost_stmts_have_consume(then_stmts) || ghost_stmts_have_consume(else_stmts),
        _ => false,
    })
}

fn proof_steps_have_consume(steps: &[ProofStep]) -> bool {
    steps.iter().any(|s| match s {
        ProofStep::Consume(_) => true,
        ProofStep::Cases { branches, .. } => {
            branches.iter().any(|(_, bs)| proof_steps_have_consume(bs))
        }
        ProofStep::Induct { base, step, .. } => {
            proof_steps_have_consume(base) || proof_steps_have_consume(step)
        }
        ProofStep::Have { by, .. } => proof_steps_have_consume(by),
        _ => false,
    })
}

fn check_exit_settlement(
    states: &[StateMap],
    fn_name: &str,
    exit_kind: &str,
    errors: &mut Vec<String>,
) {
    for st in states {
        let leaked: Vec<String> = st
            .iter()
            .filter_map(|(f, s)| (*s != LinearGhostState::Consumed).then_some(f.clone()))
            .collect();
        if !leaked.is_empty() {
            errors.push(format!(
                "unsettled linear ghost resource leak on {exit_kind} path in `{fn_name}`: field(s) [{}] not consumed",
                leaked.join(", ")
            ));
        }
    }
}

#[derive(Clone)]
enum BodyIrLinearAction {
    Ghost(Vec<GhostStmt>),
    Proof(Vec<ProofStep>),
}

impl BodyIrLinearAction {
    fn apply(
        &self,
        states: Vec<StateMap>,
        fn_name: &str,
        errors: &mut Vec<String>,
    ) -> Vec<StateMap> {
        match self {
            BodyIrLinearAction::Ghost(gs) => {
                apply_ghost_stmts_path_sensitive(gs, states, fn_name, errors)
            }
            BodyIrLinearAction::Proof(ps) => {
                apply_proof_steps_path_sensitive(ps, states, fn_name, errors)
            }
        }
    }
}

/// Verifies linear ghost one-shot settlement directly on Body-IR CFG (ZERO AST fallback!).
fn verify_method_linear_settlement_body_ir(
    func: &Function,
    ir: &IrModule,
    owner: &str,
    method_name: &str,
    lin_fields: &[String],
    spec: &SpecModule,
    ledger: &mut TrustLedger,
) {
    let init_state: StateMap = lin_fields
        .iter()
        .map(|f| (f.clone(), LinearGhostState::Available))
        .collect();
    let mut errors: Vec<String> = Vec::new();
    let mut incomplete_reason: Option<String> = None;

    let dot_key = format!("{owner}.{method_name}");
    let colon_key = format!("{owner}::{method_name}");
    let (rec_key, stmt_records) = if let Some(v) = spec.fn_stmt_records.get(&func.name) {
        (func.name.as_str(), v.as_slice())
    } else if let Some(v) = spec.fn_stmt_records.get(&dot_key) {
        (dot_key.as_str(), v.as_slice())
    } else if let Some(v) = spec.fn_stmt_records.get(&colon_key) {
        (colon_key.as_str(), v.as_slice())
    } else {
        (func.name.as_str(), &[][..])
    };
    let defer_spans: &[zil_base::Span] = spec
        .fn_defer_info
        .get(&func.name)
        .or_else(|| spec.fn_defer_info.get(&dot_key))
        .or_else(|| spec.fn_defer_info.get(&colon_key))
        .map(|d| d.defer_spans.as_slice())
        .unwrap_or(&[]);

    let rpo = crate::sym_exec::compute_rpo(func);
    let natural_loops = crate::sym_exec::compute_natural_loops(func);
    let all_loop_blocks: BTreeSet<usize> = natural_loops
        .values()
        .flat_map(|s| s.iter().copied())
        .collect();

    // Anchor consume actions onto Body-IR `(block, before_inst)` points, separating `defer`-scoped
    // consumes (registered at their Body-IR anchor and executed LIFO at every reachable `Return`).
    let mut point_actions: BTreeMap<(usize, usize), Vec<BodyIrLinearAction>> = BTreeMap::new();
    let mut defer_actions: Vec<BodyIrLinearAction> = Vec::new();
    let mut defer_reg_points: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    let mut consume_proof_obs: Vec<String> = Vec::new();

    for (idx, rec) in stmt_records.iter().enumerate() {
        let action_opt = match &rec.node {
            FormalStmtNode::Ghost(gs) if ghost_stmts_have_consume(gs) => {
                Some(BodyIrLinearAction::Ghost(gs.clone()))
            }
            FormalStmtNode::Proof(ps) if proof_steps_have_consume(ps) => {
                if ps.iter().all(|s| matches!(s, ProofStep::Consume(_))) {
                    consume_proof_obs.push(format!("stmt::{rec_key}::proof_{idx}"));
                }
                Some(BodyIrLinearAction::Proof(ps.clone()))
            }
            _ => None,
        };
        let Some(action) = action_opt else {
            continue;
        };

        if rec.inside_loop {
            errors.push(format!(
                "linear ghost `consume` inside loop in `{}` is unsound (leaks on 0 iterations and double-consumes on 2+ iterations)",
                func.name
            ));
            continue;
        }

        let in_defer = defer_spans
            .iter()
            .any(|&ds| crate::sym_exec::span_contains(ds, rec.span));

        if in_defer {
            let d_id = defer_actions.len();
            defer_actions.push(action);
            if let Some(pt) =
                crate::sym_exec::bind_inline_point(func, ir, &rpo, &natural_loops, rec)
            {
                if all_loop_blocks.contains(&pt.0) {
                    errors.push(format!(
                        "`defer` linear ghost `consume` anchored inside natural loop in `{}`",
                        func.name
                    ));
                } else {
                    defer_reg_points.entry(pt).or_default().push(d_id);
                }
            } else if rec.control_path.is_empty() && rec.prev_stmt.is_none() {
                defer_reg_points.entry((0, 0)).or_default().push(d_id);
            } else {
                incomplete_reason = Some(format!(
                    "could not anchor `defer` linear ghost `consume` #{idx} onto Body IR in `{}`",
                    func.name
                ));
            }
        } else if let Some(pt) =
            crate::sym_exec::bind_inline_point(func, ir, &rpo, &natural_loops, rec)
        {
            if all_loop_blocks.contains(&pt.0) {
                errors.push(format!(
                    "linear ghost `consume` anchored inside natural loop in `{}`",
                    func.name
                ));
            } else {
                point_actions.entry(pt).or_default().push(action);
            }
        } else {
            incomplete_reason = Some(format!(
                "could not anchor linear ghost `consume` #{idx} onto Body IR in `{}`",
                func.name
            ));
        }
    }

    // Collect out-of-line `#proof <owner>.<method>` sidecar consume steps.
    let mut sidecar_proof_steps: Vec<&[ProofStep]> = Vec::new();
    for pf in &spec.proofs {
        let pkey = pf.target.join(".");
        if pkey == func.name || pkey == dot_key || pkey == colon_key {
            sidecar_proof_steps.push(&pf.steps);
        }
    }

    // Walk Body-IR CFG from `bb0` tracking `(block, state_map, active_defers)`!
    let mut saw_return = false;
    let mut visited: BTreeSet<(usize, StateMap, Vec<usize>)> = BTreeSet::new();
    let mut worklist: Vec<(usize, StateMap, Vec<usize>)> = vec![(0, init_state, Vec::new())];
    let mut steps = 0usize;
    let max_steps = func.body.blocks.len().saturating_mul(32).max(256);

    while let Some((bi, cur_state, mut active_defers)) = worklist.pop() {
        steps += 1;
        if steps > max_steps {
            incomplete_reason = Some(format!(
                "Body-IR linear ghost CFG walk truncated for `{}`",
                func.name
            ));
            break;
        }
        if bi >= func.body.blocks.len() {
            continue;
        }
        if !visited.insert((bi, cur_state.clone(), active_defers.clone())) {
            continue;
        }

        let blk = &func.body.blocks[bi];
        let mut states = vec![cur_state];
        for ii in 0..=blk.instructions.len() {
            if let Some(d_ids) = defer_reg_points.get(&(bi, ii)) {
                for &d_id in d_ids {
                    if !active_defers.contains(&d_id) {
                        active_defers.push(d_id);
                    }
                }
            }
            if let Some(acts) = point_actions.get(&(bi, ii)) {
                for act in acts {
                    states = act.apply(states, &func.name, &mut errors);
                }
            }
        }

        match &blk.terminator {
            Terminator::Return { .. } => {
                saw_return = true;
                // Execute registered `defer` consumes in LIFO order, then sidecar `#proof` steps.
                for &d_id in active_defers.iter().rev() {
                    states = defer_actions[d_id].apply(states, &func.name, &mut errors);
                }
                for ps in &sidecar_proof_steps {
                    states = apply_proof_steps_path_sensitive(ps, states, &func.name, &mut errors);
                }
                check_exit_settlement(&states, &func.name, "return", &mut errors);
            }
            Terminator::Trap(_) | Terminator::Unreachable => {}
            _ => {
                for (ek, tgt) in blk.terminator.edges() {
                    if ek == EdgeKind::CallCancel {
                        continue;
                    }
                    for st in &states {
                        worklist.push((tgt.index(), st.clone(), active_defers.clone()));
                    }
                }
            }
        }
    }

    if !errors.is_empty() {
        errors.sort();
        errors.dedup();
        let ob = format!("drop_linear::{}", func.name);
        for msg in errors {
            ledger.record_obligation(
                ob.clone(),
                "unsafe-drop",
                ObligationStatus::Failed,
                msg.clone(),
                None,
            );
            ledger.unsafe_obligations.push(UnsafeObligationRecord {
                function: func.name.clone(),
                kind: "ghost-linear-drop".to_owned(),
                proved: false,
                detail: msg.clone(),
            });
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(func.name.clone()),
                clause: Some(ob.clone()),
                path_id: None,
                phase: "unsafe-drop".to_owned(),
                kind: FailureKind::ContractViolation,
                reason: msg,
                counterexample: None,
            });
        }
        for pob in &consume_proof_obs {
            ledger.record_obligation(
                pob.clone(),
                "unsafe-drop",
                ObligationStatus::Failed,
                format!("linear ghost settlement failed in `{}`", func.name),
                None,
            );
        }
    } else if let Some(reason) = incomplete_reason {
        let ob = format!("drop_linear::{}", func.name);
        ledger.record_obligation(
            ob,
            "unsafe-drop",
            ObligationStatus::Unsupported,
            reason.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "ghost-linear-drop".to_owned(),
            proved: false,
            detail: reason,
        });
    } else if !saw_return {
        let ob = format!("drop_linear::{}", func.name);
        let detail = format!(
            "no normal return path reached in Body IR for `{}`",
            func.name
        );
        ledger.record_obligation(
            ob,
            "unsafe-drop",
            ObligationStatus::Unsupported,
            detail.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "ghost-linear-drop".to_owned(),
            proved: false,
            detail,
        });
    } else {
        let detail = format!(
            "Body-IR CFG one-shot linear ghost settlement verified for [{}]",
            lin_fields.join(", ")
        );
        ledger.record_obligation(
            format!("drop_linear::{}", func.name),
            "unsafe-drop",
            ObligationStatus::ProvedKernel,
            detail.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "ghost-linear-drop".to_owned(),
            proved: true,
            detail,
        });
        for pob in &consume_proof_obs {
            ledger.resolve_preregistered(
                pob,
                "unsafe-drop",
                ObligationStatus::ProvedKernel,
                format!(
                    "Body-IR CFG linear ghost `consume` verified in `{}`",
                    func.name
                ),
            );
        }
    }
}

// ============================================================================
// Part 2: Sound FFI Separation, External Total-Return Consistency, & SMT Verification
// ============================================================================

#[derive(Clone, Debug)]
struct ExternFfiBlock {
    requires: Vec<FormalExpr>,
    ensures: Vec<FormalExpr>,
}

#[derive(Clone, Debug)]
struct ExternFfiContract {
    blocks: Vec<ExternFfiBlock>,
}

fn collect_ffi_free_idents_and_preds(
    exprs: &[FormalExpr],
) -> (BTreeSet<String>, BTreeMap<String, usize>) {
    let mut idents = BTreeSet::new();
    let mut preds: BTreeMap<String, usize> = BTreeMap::new();
    fn visit(
        e: &FormalExpr,
        bound: &mut BTreeSet<String>,
        idents: &mut BTreeSet<String>,
        preds: &mut BTreeMap<String, usize>,
    ) {
        match e {
            FormalExpr::Ident(s) => {
                if !bound.contains(s) {
                    idents.insert(s.clone());
                }
            }
            FormalExpr::Quant { var, body, .. } => {
                let inserted = bound.insert(var.clone());
                visit(body, bound, idents, preds);
                if inserted {
                    bound.remove(var);
                }
            }
            FormalExpr::Call { callee, args } => {
                preds.insert(callee.clone(), args.len());
                for a in args {
                    visit(a, bound, idents, preds);
                }
            }
            FormalExpr::Unary { expr, .. }
            | FormalExpr::Deref(expr)
            | FormalExpr::Old(expr)
            | FormalExpr::Final(expr)
            | FormalExpr::Contribution(expr)
            | FormalExpr::Field { base: expr, .. } => visit(expr, bound, idents, preds),
            FormalExpr::Binary { lhs, rhs, .. } => {
                visit(lhs, bound, idents, preds);
                visit(rhs, bound, idents, preds);
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                visit(cond, bound, idents, preds);
                visit(then_br, bound, idents, preds);
                visit(else_br, bound, idents, preds);
            }
            FormalExpr::ListLit(xs) => {
                for x in xs {
                    visit(x, bound, idents, preds);
                }
            }
            FormalExpr::Index { base, index } => {
                visit(base, bound, idents, preds);
                visit(index, bound, idents, preds);
            }
            FormalExpr::Slice { base, start, end } => {
                visit(base, bound, idents, preds);
                if let Some(s) = start {
                    visit(s, bound, idents, preds);
                }
                if let Some(en) = end {
                    visit(en, bound, idents, preds);
                }
            }
            FormalExpr::MethodCall { receiver, args, .. } => {
                visit(receiver, bound, idents, preds);
                for a in args {
                    visit(a, bound, idents, preds);
                }
            }
            _ => {}
        }
    }
    let mut bound = BTreeSet::new();
    for e in exprs {
        visit(e, &mut bound, &mut idents, &mut preds);
    }
    idents.insert("result".to_owned());
    (idents, preds)
}

fn collect_ffi_pred_decls(exprs: &[FormalExpr]) -> Vec<String> {
    let (_idents, preds) = collect_ffi_free_idents_and_preds(exprs);
    let mut decls = Vec::new();
    for (p, arity) in preds {
        if arity == 0 {
            continue;
        }
        let uf = crate::expr::isolated_uf_sym(&p, arity);
        let arg_sorts = vec!["Int"; arity].join(" ");
        decls.push(format!("(declare-fun {uf} ({arg_sorts}) Bool)"));
    }
    decls.sort();
    decls.dedup();
    decls
}

fn formal_expr_mentions_call(e: &FormalExpr, name: &str) -> bool {
    match e {
        FormalExpr::Call { callee, args } => {
            callee == name || args.iter().any(|a| formal_expr_mentions_call(a, name))
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. } => formal_expr_mentions_call(expr, name),
        FormalExpr::Binary { lhs, rhs, .. } => {
            formal_expr_mentions_call(lhs, name) || formal_expr_mentions_call(rhs, name)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_expr_mentions_call(cond, name)
                || formal_expr_mentions_call(then_br, name)
                || formal_expr_mentions_call(else_br, name)
        }
        FormalExpr::Quant { body, .. } => formal_expr_mentions_call(body, name),
        FormalExpr::ListLit(xs) => xs.iter().any(|x| formal_expr_mentions_call(x, name)),
        FormalExpr::Index { base, index } => {
            formal_expr_mentions_call(base, name) || formal_expr_mentions_call(index, name)
        }
        FormalExpr::Slice { base, start, end } => {
            formal_expr_mentions_call(base, name)
                || start
                    .as_ref()
                    .is_some_and(|s| formal_expr_mentions_call(s, name))
                || end
                    .as_ref()
                    .is_some_and(|e| formal_expr_mentions_call(e, name))
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_expr_mentions_call(receiver, name)
                || args.iter().any(|a| formal_expr_mentions_call(a, name))
        }
        _ => false,
    }
}

fn conjoin_smt_list(parts: &[String]) -> String {
    match parts.len() {
        0 => "true".to_owned(),
        1 => parts[0].clone(),
        _ => format!("(and {})", parts.join(" ")),
    }
}

/// Audits `#spec` declarations attached to `extern "C"` functions:
/// - Groups multiple `#spec` blocks targeting the same `extern "C"` declaration;
/// - Restricts free identifiers strictly to declared extern parameter names (and `result` in
///   `ensures`) so undeclared symbols like `v0` cannot smuggle assumptions into callers;
/// - Verifies per-block `SAT(requires ∧ ensures)` AND pairwise external total-return consistency
///   on overlapping inputs (`∀params. (req_i ∧ req_j) => ∃result. (ret_bounds ∧ ens_i ∧ ens_j)`)!
/// - Records valid blocks transparently as `TrustedAxiom` in `TrustLedger.axioms` & `obligations`.
#[allow(clippy::too_many_arguments)]
fn audit_extern_ffi_assumptions(
    spec: &SpecModule,
    ir: &IrModule,
    solver: SmtSolver,
    pointer_width: u32,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> BTreeMap<String, ExternFfiContract> {
    let mut out: BTreeMap<String, ExternFfiContract> = BTreeMap::new();
    let mut short_to_target: BTreeMap<String, String> = BTreeMap::new();
    let mut grouped: BTreeMap<String, Vec<&zil_syntax::formal::SpecDecl>> = BTreeMap::new();

    for sp in &spec.specs {
        let target = sp.target.join(".");
        if !spec.extern_fns.contains(&target) {
            continue;
        }
        let short = sp.target.last().cloned().unwrap_or_default();
        if let Some(prev_target) = short_to_target.get(&short)
            && *prev_target != target
        {
            let reason = format!(
                "duplicate `extern \"C\"` FFI specification for C symbol `{short}` (`{target}` vs `{prev_target}`)"
            );
            let ob = format!("ffi_assumption::{target}");
            ledger.record_obligation(
                ob.clone(),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-ffi".to_owned(),
                kind: FailureKind::ContractViolation,
                reason,
                counterexample: None,
            });
            continue;
        }
        short_to_target.insert(short, target.clone());
        grouped.entry(target).or_default().push(sp);
    }

    for (target, specs_for_target) in grouped {
        let short = target.rsplit('.').next().unwrap_or(&target).to_owned();
        let Some(declared_params) = spec
            .extern_fn_params
            .get(&target)
            .or_else(|| spec.extern_fn_params.get(&short))
        else {
            let reason = format!(
                "missing parameter signature for `extern \"C\"` FFI specification `{target}`"
            );
            let ob = format!("ffi_assumption::{target}");
            ledger.record_obligation(
                ob.clone(),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-ffi".to_owned(),
                kind: FailureKind::ContractViolation,
                reason,
                counterexample: None,
            });
            continue;
        };

        // Lookup optional IR ForeignDecl return type bounds for total-return consistency.
        let ret_int_bounds: Option<(String, String)> = ir
            .foreigns
            .iter()
            .find(|fd| fd.symbol == short || fd.symbol == target)
            .and_then(|fd| match ir.tys.get(fd.result) {
                Some(TyKind::Int(ity)) => Some(int_bounds_smt(*ity, pointer_width)),
                _ => None,
            });

        // Build shared parameter symbols across all `#spec` blocks for this extern function so
        // pairwise overlap & total-return consistency compare identical parameter variables!
        let mut shared_env = crate::verify::SymEnv {
            pointer_width,
            ..crate::verify::SymEnv::default()
        };
        let empty_env = crate::verify::SymEnv {
            pointer_width,
            ..crate::verify::SymEnv::default()
        };
        let mut req_extra = BTreeMap::new();
        for pname in declared_params {
            let sym = shared_env.alloc_sym("Int", format!("ffi_{target}_{pname}"));
            req_extra.insert(pname.clone(), sym);
        }
        let ret_sym = shared_env.alloc_sym("Int", format!("ffi_{target}_result"));
        let mut ens_extra = req_extra.clone();
        ens_extra.insert("result".to_owned(), ret_sym.clone());

        struct EncodedBlock<'a> {
            sp: &'a zil_syntax::formal::SpecDecl,
            requires: Vec<FormalExpr>,
            ensures: Vec<FormalExpr>,
            req_smts: Vec<String>,
            ens_smts: Vec<String>,
            all_exprs: Vec<FormalExpr>,
        }

        let mut encoded_blocks: Vec<EncodedBlock<'_>> = Vec::new();
        let mut any_block_failed = false;

        for (bidx, sp) in specs_for_target.iter().enumerate() {
            let mut requires = Vec::new();
            let mut ensures = Vec::new();
            for cl in &sp.clauses {
                match cl {
                    FormalClause::Requires(e) => requires.push(e.clone()),
                    FormalClause::Ensures(e) => ensures.push(e.clone()),
                    _ => {}
                }
            }
            let mut all_exprs = requires.clone();
            all_exprs.extend(ensures.iter().cloned());

            let mut req_smts = Vec::with_capacity(requires.len());
            let mut ens_smts = Vec::with_capacity(ensures.len());
            let mut encode_err: Option<String> = None;

            for expr in &requires {
                let mut ctx = crate::expr::FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir: None,
                    extra: &req_extra,
                    contrib_deltas: None,
                    declared: &mut shared_env.declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: true,
                };
                match ctx.lower_and_emit(expr) {
                    Ok(s) => req_smts.push(s),
                    Err(err) => {
                        encode_err = Some(err.into_string());
                        break;
                    }
                }
            }
            if encode_err.is_none() {
                for expr in &ensures {
                    let mut ctx = crate::expr::FormalEvalCtx {
                        cur: &empty_env,
                        entry: &empty_env,
                        func: None,
                        ir: None,
                        extra: &ens_extra,
                        contrib_deltas: None,
                        declared: &mut shared_env.declared,
                        bound_vars: BTreeMap::new(),
                        qvar_counter: 0,
                        allow_standalone_idents: false,
                        allow_uninterpreted_calls: true,
                    };
                    match ctx.lower_and_emit(expr) {
                        Ok(s) => ens_smts.push(s),
                        Err(err) => {
                            encode_err = Some(err.into_string());
                            break;
                        }
                    }
                }
            }
            if let Some(err) = encode_err {
                any_block_failed = true;
                let reason = format!(
                    "invalid `extern \"C\"` FFI specification block #{bidx} for `{target}`: {err}"
                );
                let ob = format!("ffi_assumption::{target}");
                ledger.record_obligation(
                    ob.clone(),
                    "unsafe-ffi",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(target.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "unsafe-ffi".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason,
                    counterexample: None,
                });
                continue;
            }

            // Per-block anti-vacuity consistency check: `SAT(ret_bounds ∧ requires ∧ ensures)`!
            let mut hyps = req_smts.clone();
            hyps.extend(ens_smts.iter().cloned());
            if let Some((lo, hi)) = &ret_int_bounds {
                hyps.push(format!("(and (<= {lo} {ret_sym}) (<= {ret_sym} {hi}))"));
            }
            let mut decls = shared_env.declarations();
            decls.extend(collect_ffi_pred_decls(&all_exprs));
            decls.sort();
            decls.dedup();
            let logic = if hyps
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("(exists ") || h.contains("seq."))
            {
                "ALL"
            } else {
                "QF_UFLIA"
            };
            let consistency_vc = SmtVc {
                name: format!("ffi_assumption_sat::{target}::b{bidx}"),
                logic: logic.to_owned(),
                declarations: decls,
                hypotheses: hyps,
                conclusion: "true".to_owned(),
                allow_vacuous: false,
            };
            let ext_slice = compute_ffi_extern_dependency_slice(&target, sp, spec, pointer_width);
            let goal_key = ProofGoalKey {
                owner_def: ext_slice.owner_def.clone(),
                program_point: format!("extern_decl_b{bidx}"),
                obligation_kind: "ffi_assumption_sat".to_owned(),
                path_id: format!("{target}::b{bidx}"),
                exit_phase: "extern".to_owned(),
            };
            let (sat_res, origin) = check_vc_with_cache(
                &consistency_vc,
                &goal_key,
                ext_slice.dependency_slice_fp,
                pointer_width,
                solver,
                false,
                cache,
                Some(stats),
            );
            if sat_res.vacuity == VacuityStatus::Vacuous || sat_res.error.is_some() {
                any_block_failed = true;
                let fkind = sat_res.failure_kind();
                let reason = sat_res.error.unwrap_or_else(|| {
                    format!(
                        "inconsistent `extern \"C\"` FFI specification for `{target}`: `requires ∧ ensures` is unsatisfiable"
                    )
                });
                let ob = format!("ffi_assumption::{target}");
                ledger.record_obligation(
                    ob.clone(),
                    "unsafe-ffi",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(target.clone()),
                    clause: Some(ob),
                    path_id: Some(goal_key.path_id.clone()),
                    phase: "unsafe-ffi".to_owned(),
                    kind: fkind,
                    reason,
                    counterexample: None,
                });
                observed_goals.push(ObservedProofGoal {
                    owner_def: ext_slice.owner_def,
                    goal_key,
                    contract_fp: ext_slice.contract_fp,
                    result_fp: goal_result_fp(ObligationStatus::Failed, false, 0),
                    dependency_slice_fp: ext_slice.dependency_slice_fp,
                    deps: ext_slice.deps,
                    status: ObligationStatus::Failed,
                    origin: ProofOrigin::Fresh,
                });
                continue;
            }
            observed_goals.push(ObservedProofGoal {
                owner_def: ext_slice.owner_def,
                goal_key,
                contract_fp: ext_slice.contract_fp,
                result_fp: goal_result_fp(ObligationStatus::TrustedAxiom, false, 1),
                dependency_slice_fp: ext_slice.dependency_slice_fp,
                deps: ext_slice.deps,
                status: ObligationStatus::TrustedAxiom,
                origin,
            });
            encoded_blocks.push(EncodedBlock {
                sp,
                requires,
                ensures,
                req_smts,
                ens_smts,
                all_exprs,
            });
        }

        if any_block_failed || encoded_blocks.is_empty() {
            continue;
        }

        // Pairwise External Total-Return Consistency check (Item 11):
        // Whenever two `#spec` blocks on the same external function have overlapping valid inputs
        // (`SAT(req_i ∧ req_j)`), verify that EVERY overlapping input admits a joint return value:
        // `∀params. (req_i ∧ req_j) => ∃result. (ret_bounds ∧ ens_i ∧ ens_j)`!
        let mut pairwise_inconsistent = false;
        'pair_check: for i in 0..encoded_blocks.len() {
            for j in (i + 1)..encoded_blocks.len() {
                let mut pair_exprs = encoded_blocks[i].all_exprs.clone();
                pair_exprs.extend(encoded_blocks[j].all_exprs.iter().cloned());
                let mut decls = shared_env.declarations();
                decls.extend(collect_ffi_pred_decls(&pair_exprs));
                decls.sort();
                decls.dedup();

                // Step A: check whether `req_i ∧ req_j` is satisfiable (do inputs overlap?).
                let mut overlap_hyps = encoded_blocks[i].req_smts.clone();
                overlap_hyps.extend(encoded_blocks[j].req_smts.iter().cloned());
                let overlap_vc = SmtVc {
                    name: format!("ffi_overlap::{target}::b{i}_b{j}"),
                    logic: "ALL".to_owned(),
                    declarations: decls.clone(),
                    hypotheses: overlap_hyps.clone(),
                    conclusion: "true".to_owned(),
                    allow_vacuous: false,
                };
                let overlap_res = crate::smt::check_vc(&overlap_vc, solver, false);
                if overlap_res.vacuity == VacuityStatus::Vacuous {
                    // Disjoint preconditions -> trivially consistent!
                    continue;
                }

                // Step B: inputs overlap! Check `∃result. (ret_bounds ∧ ens_i ∧ ens_j)` for ALL
                // overlapping inputs by proving `overlap_hyps => (exists ((r Int)) (and ...))`!
                let q_ret = "__ext_total_ret";
                let mut joint_parts: Vec<String> = Vec::new();
                if let Some((lo, hi)) = &ret_int_bounds {
                    joint_parts.push(format!("(and (<= {lo} {q_ret}) (<= {q_ret} {hi}))"));
                }
                for e in &encoded_blocks[i].ens_smts {
                    joint_parts.push(e.replace(&ret_sym, q_ret));
                }
                for e in &encoded_blocks[j].ens_smts {
                    joint_parts.push(e.replace(&ret_sym, q_ret));
                }
                let joint_body = conjoin_smt_list(&joint_parts);
                let total_ret_concl = format!("(exists (({q_ret} Int)) {joint_body})");
                let total_vc = SmtVc {
                    name: format!("ffi_total_return_consistency::{target}::b{i}_b{j}"),
                    logic: "ALL".to_owned(),
                    declarations: decls,
                    hypotheses: overlap_hyps,
                    conclusion: total_ret_concl,
                    allow_vacuous: false,
                };
                let total_res = crate::smt::check_vc(&total_vc, solver, false);
                if !total_res.is_proved(false) {
                    pairwise_inconsistent = true;
                    let reason = format!(
                        "inconsistent external total-return `#spec` blocks #{} and #{} on `extern \"C\" fn {target}`: overlapping valid inputs admit no common return value",
                        encoded_blocks[i].sp.block_id, encoded_blocks[j].sp.block_id
                    );
                    let ob = format!("ffi_assumption::{target}");
                    ledger.record_obligation(
                        ob.clone(),
                        "unsafe-ffi",
                        ObligationStatus::Failed,
                        reason.clone(),
                        total_res.counterexample.clone(),
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        owner: Some(target.clone()),
                        clause: Some(ob),
                        path_id: Some(format!("extern_b{i}_b{j}")),
                        phase: "unsafe-ffi".to_owned(),
                        kind: FailureKind::ContractViolation,
                        reason,
                        counterexample: total_res.counterexample,
                    });
                    break 'pair_check;
                }
            }
        }
        if pairwise_inconsistent {
            continue;
        }

        ledger.axioms.push(AxiomEntry {
            name: format!("ffi_assumption::{target}"),
            reason: format!("external C ABI contract assumed for `extern \"C\" fn {target}`"),
            module: spec.module_name.clone(),
        });
        ledger.record_obligation(
            format!("ffi_assumption::{target}"),
            "unsafe-ffi",
            ObligationStatus::TrustedAxiom,
            format!("external C ABI contract assumed for `extern \"C\" fn {target}`"),
            None,
        );
        let blocks: Vec<ExternFfiBlock> = encoded_blocks
            .into_iter()
            .map(|b| ExternFfiBlock {
                requires: b.requires,
                ensures: b.ensures,
            })
            .collect();
        let contract = ExternFfiContract { blocks };
        out.insert(short, contract.clone());
        out.insert(target, contract);
    }
    out
}

/// Havocs `&mut`, `ScopePtr`, `RawPtr`, and `Cell` arguments on a non-inlined call inside `walk_ffi_cfg`.
fn havoc_ffi_call_args(
    func: &Function,
    ir: &IrModule,
    args: &[Operand],
    env: &mut crate::verify::SymEnv,
) {
    let mut touched_scope = false;
    let mut touched_cell = false;
    for a in args {
        let (Operand::Copy(p) | Operand::Move(p)) = a else {
            continue;
        };
        let PlaceRoot::Local(al) = p.root else {
            continue;
        };
        let Some(ty_id) = func.body.locals.get(al.index()).map(|l| l.ty) else {
            continue;
        };
        let is_mut = matches!(
            ir.tys.get(ty_id),
            Some(
                TyKind::Ref {
                    mutability: zil_ir::body::Mutability::Exclusive,
                    ..
                } | TyKind::ScopePtr { .. }
                    | TyKind::RawPtr { .. }
            )
        ) || crate::verify::cell_inner_ty_info(&ir.tys, ty_id).is_some();
        if !is_mut {
            continue;
        }
        if matches!(
            ir.tys.get(ty_id),
            Some(TyKind::ScopePtr { .. } | TyKind::RawPtr { .. })
        ) {
            touched_scope = true;
            touched_cell = true;
        }
        if crate::verify::cell_inner_ty_info(&ir.tys, ty_id).is_some() {
            touched_cell = true;
            if let Some(slot) = env.resolve_cell_slot(a) {
                env.havoc_cell_slot(slot);
                env.havoc_aliased_cells(slot);
            }
        }
        if let Some(&(root, Some(fi))) = env.ref_alias.get(&al) {
            env.havoc_field(root, fi);
            continue;
        }
        let root = env.ref_alias.get(&al).map(|(r, _)| *r).unwrap_or(al);
        if env.local_adt.contains_key(&root) {
            env.havoc_all_fields_of(root);
        } else {
            env.fresh_sym_for_local(root);
        }
    }
    if touched_scope {
        let scope_locals: Vec<zil_ir::body::Local> =
            env.local_is_scope_ptr.iter().copied().collect();
        for sl in scope_locals {
            if env.local_adt.contains_key(&sl) {
                env.havoc_all_fields_of(sl);
            } else {
                env.fresh_sym_for_local(sl);
            }
        }
    }
    if touched_cell {
        let slots: Vec<(zil_ir::body::Local, Option<zil_ir::body::FieldIdx>)> = env
            .cell_val
            .keys()
            .copied()
            .filter(|s| !(env.cell_is_private_fresh.contains(&s.0) && s.1.is_none()))
            .collect();
        for s in slots {
            env.havoc_cell_slot(s);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_ffi_and_raw_buf_obligations(
    func: &Function,
    ir: &IrModule,
    called_foreigns: &[String],
    has_raw_ptr: bool,
    has_unsafe_enter: bool,
    extern_specs: &BTreeMap<String, ExternFfiContract>,
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
    owner_slice: &OwnerDependencySlice,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) {
    let has_foreign = !called_foreigns.is_empty();
    let dot_norm = func.name.replace("::", ".");
    let short_name = dot_norm.rsplit('.').next().unwrap_or(&dot_norm);
    let matching_spec = spec
        .specs
        .iter()
        .find(|s| {
            let joined = s.target.join(".");
            joined == func.name || joined == dot_norm
        })
        .or_else(|| {
            (!dot_norm.contains('.'))
                .then(|| spec.specs.iter().find(|s| s.target.join(".") == short_name))
                .flatten()
        });

    let Some(sp) = matching_spec else {
        // Fail-closed: unannotated user `unsafe`/FFI/`trust` block MUST register
        // `ObligationStatus::Unproved` so `TrustLedger::verdict` is `Incomplete`.
        let detail = format!(
            "`{}` performs unsafe/FFI operations without a `#spec` safety contract",
            func.name
        );
        ledger.record_obligation(
            format!("unsafe_ffi::{}", func.name),
            "unsafe-ffi",
            ObligationStatus::Unproved,
            detail.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: if has_foreign { "ffi" } else { "raw-ptr" }.to_owned(),
            proved: false,
            detail,
        });
        return;
    };

    let mut requires = Vec::new();
    let mut ensures = Vec::new();
    for cl in &sp.clauses {
        match cl {
            FormalClause::Requires(e) => requires.push(e.clone()),
            FormalClause::Ensures(e) => ensures.push(e.clone()),
            _ => {}
        }
    }

    // Fail-closed: raw-pointer or `trust` functions with NO `ensures` safety commitment MUST NOT
    // auto-prove raw-pointer memory safety on empty `ensures`!
    if (has_raw_ptr || has_unsafe_enter) && !has_foreign && ensures.is_empty() {
        let detail = format!(
            "`{}` performs raw-pointer/`trust` operations with an empty `ensures` contract (cannot auto-prove raw-pointer safety)",
            func.name
        );
        ledger.record_obligation(
            format!("unsafe_raw_ptr::{}", func.name),
            "unsafe-ffi",
            ObligationStatus::Unproved,
            detail.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "raw-ptr".to_owned(),
            proved: false,
            detail,
        });
        return;
    }

    // Symbolically execute wrapper Body IR CFG, binding ACTUAL call-site arguments to
    // `extern "C"` parameter names, checking every callee precondition semantically at the call
    // site, havocing mutable call arguments, binding callee postconditions to the call's ACTUAL
    // `dest` local, and checking every wrapper `ensures` clause at `Terminator::Return`!
    let spec_target = sp.target.join(".");
    let mut all_exprs: Vec<FormalExpr> = requires.clone();
    all_exprs.extend(ensures.iter().cloned());
    for cf in called_foreigns {
        if let Some(ext) = extern_specs.get(cf) {
            for blk in &ext.blocks {
                all_exprs.extend(blk.requires.iter().cloned());
                all_exprs.extend(blk.ensures.iter().cloned());
            }
        }
    }
    let pred_decls: Vec<String> = collect_ffi_pred_decls(&all_exprs);

    let mut base_env = crate::verify::SymEnv::from_function_with_width(func, ir, pointer_width);
    let entry_env = base_env.clone();
    let empty_extra: BTreeMap<String, String> = BTreeMap::new();

    let mut base_hyps = base_env.type_domain_hyps();
    for r in &requires {
        let cur_snap = base_env.clone();
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &cur_snap,
            entry: &entry_env,
            func: Some(func),
            ir: Some(ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut base_env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: true,
        };
        match ctx.lower_and_emit(r) {
            Ok(encoded) => base_hyps.push(encoded),
            Err(err) => {
                let reason = format!(
                    "failed to lower `requires` on unsafe/FFI function `{}`: {}",
                    func.name,
                    err.message()
                );
                let ob = format!("unsafe_spec::{}::requires", func.name);
                ledger.record_obligation(
                    ob.clone(),
                    "unsafe-ffi",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "unsafe-ffi".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason,
                    counterexample: None,
                });
                return;
            }
        }
    }

    let mut all_ok = true;
    let mut ensures_all_ok = vec![true; ensures.len()];
    let mut saw_return = false;
    let mut truncated = false;
    let mut call_site_counter = 0usize;

    struct FfiReuseCtx<'a> {
        spec_target: &'a str,
        pointer_width: u32,
        owner_slice: &'a OwnerDependencySlice,
        cache: Option<&'a dyn ProofReuseCache>,
        stats: &'a mut ProofReuseStats,
        observed_goals: &'a mut Vec<ObservedProofGoal>,
    }

    let mut reuse_ctx = FfiReuseCtx {
        spec_target: &spec_target,
        pointer_width,
        owner_slice,
        cache,
        stats,
        observed_goals,
    };

    #[allow(clippy::too_many_arguments)]
    fn walk_ffi_cfg(
        func: &Function,
        ir: &IrModule,
        entry_env: &crate::verify::SymEnv,
        bi: usize,
        mut env: crate::verify::SymEnv,
        mut hyps: Vec<String>,
        depth: usize,
        path_sig: &str,
        pred_decls: &[String],
        extern_specs: &BTreeMap<String, ExternFfiContract>,
        spec: &SpecModule,
        ensures: &[FormalExpr],
        solver: SmtSolver,
        strict: bool,
        ledger: &mut TrustLedger,
        all_ok: &mut bool,
        ensures_all_ok: &mut [bool],
        saw_return: &mut bool,
        truncated: &mut bool,
        call_site_counter: &mut usize,
        reuse: &mut FfiReuseCtx<'_>,
    ) {
        if bi >= func.body.blocks.len() {
            return;
        }
        if depth > 48 {
            *truncated = true;
            *all_ok = false;
            return;
        }
        let blk = &func.body.blocks[bi];
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if let Some((_tag, guard)) = env.rvalue_normal_guard(dest, value, func, ir) {
                        hyps.push(guard);
                    }
                    env.step_assign_with_ir(dest, value, Some(ir));
                    hyps.extend(std::mem::take(&mut env.pending_facts));
                }
                InstructionKind::Replace { place, value, old } => {
                    env.step_replace(place, value, *old);
                    hyps.extend(std::mem::take(&mut env.pending_facts));
                }
                InstructionKind::Swap { left, right } => {
                    env.step_swap(left, right);
                    hyps.extend(std::mem::take(&mut env.pending_facts));
                }
                _ => {}
            }
        }
        match &blk.terminator {
            Terminator::Call {
                callee: Callee::Foreign(fid),
                args,
                dest,
                target,
                ..
            } => {
                let sym = ir
                    .foreigns
                    .get(fid.index())
                    .map(|fd| fd.symbol.clone())
                    .unwrap_or_else(|| format!("foreign_{}", fid.index()));
                let site_id = *call_site_counter;
                *call_site_counter += 1;

                let arg_smts: Vec<String> = args.iter().map(|a| env.operand_smt(a)).collect();
                let ext_params = spec
                    .extern_fn_params
                    .get(&sym)
                    .or_else(|| {
                        let suffix = format!(".{sym}");
                        spec.extern_fn_params
                            .iter()
                            .find(|(k, _)| k.ends_with(&suffix))
                            .map(|(_, v)| v)
                    })
                    .cloned()
                    .unwrap_or_default();

                if let Some(ext) = extern_specs.get(&sym) {
                    let mut pmap: BTreeMap<String, String> = BTreeMap::new();
                    for (pi, asmt) in arg_smts.iter().enumerate() {
                        if let Some(pname) = ext_params.get(pi) {
                            pmap.insert(pname.clone(), asmt.clone());
                        }
                    }
                    let empty_env = crate::verify::SymEnv {
                        pointer_width: reuse.pointer_width,
                        ..crate::verify::SymEnv::default()
                    };

                    // Evaluate which contract block(s) have satisfied preconditions.
                    let mut satisfied_block_indices: Vec<usize> = Vec::new();
                    let mut first_failure: Option<(
                        usize,
                        usize,
                        bool,
                        SmtVc,
                        crate::smt::VcResult,
                    )> = None;

                    for (bidx, eblk) in ext.blocks.iter().enumerate() {
                        let mut blk_ok = true;
                        for (ri, creq) in eblk.requires.iter().enumerate() {
                            let mut ctx = crate::expr::FormalEvalCtx {
                                cur: &empty_env,
                                entry: &empty_env,
                                func: None,
                                ir: Some(ir),
                                extra: &pmap,
                                contrib_deltas: None,
                                declared: &mut env.declared,
                                bound_vars: BTreeMap::new(),
                                qvar_counter: 0,
                                allow_standalone_idents: false,
                                allow_uninterpreted_calls: true,
                            };
                            let req_smt = match ctx.lower_and_emit(creq) {
                                Ok(s) => s,
                                Err(err) => {
                                    *all_ok = false;
                                    let ob = format!(
                                        "ffi_pre::{}::site{site_id}_{sym}_req{ri}",
                                        func.name
                                    );
                                    let reason = format!(
                                        "failed to instantiate precondition #{ri} of extern FFI `{sym}` in `{}`: {}",
                                        func.name,
                                        err.message()
                                    );
                                    ledger.record_obligation(
                                        ob.clone(),
                                        "unsafe-ffi",
                                        ObligationStatus::Failed,
                                        reason.clone(),
                                        None,
                                    );
                                    ledger.unsafe_obligations.push(UnsafeObligationRecord {
                                        function: func.name.clone(),
                                        kind: "ffi-precondition".to_owned(),
                                        proved: false,
                                        detail: reason.clone(),
                                    });
                                    ledger.failures.push(FailureRecord {
                                        obligation: ob.clone(),
                                        owner: Some(func.name.clone()),
                                        clause: Some(ob),
                                        path_id: Some(path_sig.to_owned()),
                                        phase: "unsafe-ffi".to_owned(),
                                        kind: FailureKind::ContractViolation,
                                        reason,
                                        counterexample: None,
                                    });
                                    return;
                                }
                            };
                            let mut decls = env.declarations();
                            decls.extend(pred_decls.iter().cloned());
                            decls.sort();
                            decls.dedup();
                            let logic = if req_smt.contains("(forall ")
                                || req_smt.contains("(exists ")
                                || req_smt.contains("seq.")
                                || hyps.iter().any(|h| {
                                    h.contains("(forall ")
                                        || h.contains("(exists ")
                                        || h.contains("seq.")
                                }) {
                                "ALL"
                            } else {
                                "QF_UFLIA"
                            };
                            let vc = SmtVc {
                                name: format!(
                                    "ffi_pre::{}::site{site_id}_{sym}_req{ri}",
                                    func.name
                                ),
                                logic: logic.to_owned(),
                                declarations: decls,
                                hypotheses: hyps.clone(),
                                conclusion: req_smt,
                                allow_vacuous: true,
                            };
                            let pre_goal = ProofGoalKey {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                program_point: format!("bb{bi}::call_site_{site_id}_b{bidx}"),
                                obligation_kind: format!("ffi_pre::{sym}::req_{ri}"),
                                path_id: path_sig.to_owned(),
                                exit_phase: "body".to_owned(),
                            };
                            let (res, pre_origin) = check_vc_with_cache(
                                &vc,
                                &pre_goal,
                                reuse.owner_slice.dependency_slice_fp,
                                reuse.pointer_width,
                                solver,
                                strict,
                                reuse.cache,
                                Some(reuse.stats),
                            );
                            let pre_proved = res.is_proved(strict);
                            let pre_status = if pre_proved {
                                if res.alethe_report.is_some() {
                                    ObligationStatus::ProvedAlethe
                                } else {
                                    ObligationStatus::ProvedSmtTrusted
                                }
                            } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                                ObligationStatus::Unknown
                            } else {
                                ObligationStatus::Failed
                            };
                            let pre_steps = if pre_proved {
                                res.alethe_report.as_ref().map_or(1, |r| r.steps)
                            } else {
                                0
                            };
                            reuse.observed_goals.push(ObservedProofGoal {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                goal_key: pre_goal,
                                contract_fp: reuse.owner_slice.contract_fp,
                                result_fp: goal_result_fp(
                                    pre_status,
                                    res.alethe_report.is_some(),
                                    pre_steps,
                                ),
                                dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                                deps: reuse.owner_slice.deps.clone(),
                                status: pre_status,
                                origin: if pre_status == ObligationStatus::Unknown {
                                    ProofOrigin::Uncovered
                                } else {
                                    pre_origin
                                },
                            });
                            if !pre_proved {
                                blk_ok = false;
                                if first_failure.is_none() {
                                    let is_nul = formal_expr_mentions_call(creq, "has_nul");
                                    first_failure = Some((bidx, ri, is_nul, vc, res));
                                }
                                break;
                            }
                        }
                        if blk_ok {
                            satisfied_block_indices.push(bidx);
                        }
                    }

                    if satisfied_block_indices.is_empty()
                        && let Some((_bidx, ri, is_nul, vc, res)) = first_failure
                    {
                        *all_ok = false;
                        // Semantic C-string NUL-termination failure classification (zero function-name
                        // string matching: triggered whenever a callee `has_nul(...)` precondition fails!).
                        let (ob_name, kind_label, fkind, reason) = if is_nul {
                            let ob = format!("ffi_nul::{}", func.name);
                            let r = format!(
                                "FFI call to `{sym}` in `{}` does not establish required `has_nul(...)` precondition with actual args {:?}",
                                func.name, arg_smts
                            );
                            (ob, "ffi-nul-termination", FailureKind::ContractViolation, r)
                        } else {
                            let fkind = res.failure_kind();
                            let r = res.error.unwrap_or_else(|| {
                                format!(
                                    "call site #{site_id} in `{}` does not establish precondition #{ri} of extern FFI `{sym}` with actual args {:?}",
                                    func.name, arg_smts
                                )
                            });
                            (vc.name, "ffi-precondition", fkind, r)
                        };
                        ledger.record_obligation(
                            ob_name.clone(),
                            "unsafe-ffi",
                            ObligationStatus::Failed,
                            reason.clone(),
                            res.counterexample.clone(),
                        );
                        ledger.unsafe_obligations.push(UnsafeObligationRecord {
                            function: func.name.clone(),
                            kind: kind_label.to_owned(),
                            proved: false,
                            detail: reason.clone(),
                        });
                        ledger.failures.push(FailureRecord {
                            obligation: ob_name.clone(),
                            owner: Some(func.name.clone()),
                            clause: Some(ob_name),
                            path_id: Some(path_sig.to_owned()),
                            phase: "unsafe-ffi".to_owned(),
                            kind: fkind,
                            reason,
                            counterexample: res.counterexample,
                        });
                        return;
                    }

                    // Havoc mutable/ScopePtr/RawPtr/Cell call arguments before binding return value!
                    havoc_ffi_call_args(func, ir, args, &mut env);

                    // Bind callee postconditions strictly to the call's ACTUAL `dest` local!
                    let call_ret_sym = if let Some(dloc) = dest.as_local() {
                        env.fresh_sym_for_local(dloc)
                    } else {
                        env.alloc_sym("Int", format!("ffi_discarded_{site_id}"))
                    };
                    pmap.insert("result".to_owned(), call_ret_sym);
                    for bidx in satisfied_block_indices {
                        for (ci, cens) in ext.blocks[bidx].ensures.iter().enumerate() {
                            let mut ctx = crate::expr::FormalEvalCtx {
                                cur: &empty_env,
                                entry: &empty_env,
                                func: None,
                                ir: Some(ir),
                                extra: &pmap,
                                contrib_deltas: None,
                                declared: &mut env.declared,
                                bound_vars: BTreeMap::new(),
                                qvar_counter: 0,
                                allow_standalone_idents: false,
                                allow_uninterpreted_calls: true,
                            };
                            match ctx.lower_and_emit(cens) {
                                Ok(ens_smt) => hyps.push(ens_smt),
                                Err(err) => {
                                    *all_ok = false;
                                    let ob = format!(
                                        "ffi_post::{}::site{site_id}_{sym}_ens{ci}",
                                        func.name
                                    );
                                    let reason = format!(
                                        "failed to instantiate postcondition #{ci} of extern FFI `{sym}` in `{}`: {}",
                                        func.name,
                                        err.message()
                                    );
                                    ledger.record_obligation(
                                        ob.clone(),
                                        "unsafe-ffi",
                                        ObligationStatus::Failed,
                                        reason.clone(),
                                        None,
                                    );
                                    ledger.failures.push(FailureRecord {
                                        obligation: ob.clone(),
                                        owner: Some(func.name.clone()),
                                        clause: Some(ob),
                                        path_id: Some(path_sig.to_owned()),
                                        phase: "unsafe-ffi".to_owned(),
                                        kind: FailureKind::ContractViolation,
                                        reason,
                                        counterexample: None,
                                    });
                                    return;
                                }
                            }
                        }
                    }
                } else {
                    // Calling an extern FFI without an `extern` `#spec`: havoc args & return value!
                    havoc_ffi_call_args(func, ir, args, &mut env);
                    if let Some(dloc) = dest.as_local() {
                        env.fresh_sym_for_local(dloc);
                    }
                }

                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Call {
                args, dest, target, ..
            } => {
                havoc_ffi_call_args(func, ir, args, &mut env);
                if let Some(dloc) = dest.as_local() {
                    env.fresh_sym_for_local(dloc);
                }
                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Goto { target } => {
                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                ..
            } => {
                let c = env.operand_smt(cond);
                hyps.push(if *expected { c } else { format!("(not {c})") });
                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = env.operand_smt(discr);
                let is_bool = env.is_bool_operand(discr);
                for (arm_idx, (val, tgt)) in arms.iter().enumerate() {
                    let mut bh = hyps.clone();
                    if is_bool {
                        bh.push(if *val == 0 {
                            format!("(not {d_smt})")
                        } else {
                            d_smt.clone()
                        });
                    } else {
                        bh.push(format!("(= {d_smt} {val})"));
                    }
                    let arm_path = format!("{path_sig}/sw{bi}_arm{arm_idx}_bb{}", tgt.index());
                    walk_ffi_cfg(
                        func,
                        ir,
                        entry_env,
                        tgt.index(),
                        env.clone(),
                        bh,
                        depth + 1,
                        &arm_path,
                        pred_decls,
                        extern_specs,
                        spec,
                        ensures,
                        solver,
                        strict,
                        ledger,
                        all_ok,
                        ensures_all_ok,
                        saw_return,
                        truncated,
                        call_site_counter,
                        reuse,
                    );
                }
                let mut eh = hyps;
                for (val, _) in arms {
                    if is_bool {
                        eh.push(if *val == 0 {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                    } else {
                        eh.push(format!("(not (= {d_smt} {val}))"));
                    }
                }
                let else_path = format!("{path_sig}/sw{bi}_else_bb{}", otherwise.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    otherwise.index(),
                    env,
                    eh,
                    depth + 1,
                    &else_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Return { value } => {
                *saw_return = true;
                let ret_smt = env.operand_smt(value);
                let ret_sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, func.sig.result);
                let mut ret_hyps = hyps;
                ret_hyps.push(format!("(= result {ret_smt})"));
                if let Some(TyKind::Int(ity)) = ir.tys.get(func.sig.result) {
                    let (lo, hi) = int_bounds_smt(*ity, reuse.pointer_width);
                    ret_hyps.push(format!("(and (<= {lo} result) (<= result {hi}))"));
                }
                let mut ret_extra: BTreeMap<String, String> = BTreeMap::new();
                ret_extra.insert("result".to_owned(), "result".to_owned());

                for (ei, ens) in ensures.iter().enumerate() {
                    let cur_snap = env.clone();
                    let mut ctx = crate::expr::FormalEvalCtx {
                        cur: &cur_snap,
                        entry: entry_env,
                        func: Some(func),
                        ir: Some(ir),
                        extra: &ret_extra,
                        contrib_deltas: None,
                        declared: &mut env.declared,
                        bound_vars: BTreeMap::new(),
                        qvar_counter: 0,
                        allow_standalone_idents: false,
                        allow_uninterpreted_calls: true,
                    };
                    let concl = match ctx.lower_and_emit(ens) {
                        Ok(c) => c,
                        Err(err) => {
                            *all_ok = false;
                            ensures_all_ok[ei] = false;
                            let ob = format!("unsafe_spec::{}::bb{bi}_ensures_{ei}", func.name);
                            let reason = format!(
                                "failed to lower `ensures` on unsafe/FFI function `{}`: {}",
                                func.name,
                                err.message()
                            );
                            ledger.record_obligation(
                                ob.clone(),
                                "unsafe-ffi",
                                ObligationStatus::Failed,
                                reason.clone(),
                                None,
                            );
                            let clause_id =
                                format!("spec_clause::{}::ensures_{ei}", reuse.spec_target);
                            ledger.failures.push(FailureRecord {
                                obligation: ob,
                                owner: Some(func.name.clone()),
                                clause: Some(clause_id),
                                path_id: Some(path_sig.to_owned()),
                                phase: "unsafe-ffi".to_owned(),
                                kind: FailureKind::ContractViolation,
                                reason,
                                counterexample: None,
                            });
                            continue;
                        }
                    };
                    let mut decls = env.declarations();
                    decls.extend(pred_decls.iter().cloned());
                    decls.push(format!("(declare-const result {ret_sort})"));
                    decls.sort();
                    decls.dedup();
                    let logic = if pred_decls.is_empty() {
                        crate::passive_ssa::select_smt_logic(&decls, &ret_hyps, &concl)
                    } else if concl.contains("(forall ")
                        || concl.contains("(exists ")
                        || ret_hyps
                            .iter()
                            .any(|h| h.contains("(forall ") || h.contains("(exists "))
                    {
                        "ALL"
                    } else {
                        "QF_UFLIA"
                    };
                    let vc = SmtVc {
                        name: format!("unsafe_spec::{}::bb{bi}_ensures_{ei}", func.name),
                        logic: logic.to_owned(),
                        declarations: decls,
                        hypotheses: ret_hyps.clone(),
                        conclusion: concl,
                        allow_vacuous: false,
                    };
                    let ret_goal = ProofGoalKey {
                        owner_def: reuse.owner_slice.owner_def.clone(),
                        program_point: format!("bb{bi}::return"),
                        obligation_kind: format!("unsafe_ensures_{ei}"),
                        path_id: path_sig.to_owned(),
                        exit_phase: "normal_return".to_owned(),
                    };
                    let (res, origin) = check_vc_with_cache(
                        &vc,
                        &ret_goal,
                        reuse.owner_slice.dependency_slice_fp,
                        reuse.pointer_width,
                        solver,
                        strict,
                        reuse.cache,
                        Some(reuse.stats),
                    );
                    if res.is_proved(strict) {
                        if let Some(alethe) = &res.alethe_report {
                            ledger.record_obligation(
                                vc.name.clone(),
                                "unsafe-ffi",
                                ObligationStatus::ProvedAlethe,
                                format!("verified {} semantic Alethe steps", alethe.steps),
                                None,
                            );
                            ledger.smt_checked_proofs.push(ProofRecord {
                                obligation: vc.name.clone(),
                                engine: "cvc5+alethe".to_owned(),
                                steps: alethe.steps,
                                vacuity_checked: true,
                                proof_object_checked: true,
                                origin,
                            });
                            reuse.observed_goals.push(ObservedProofGoal {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                goal_key: ret_goal,
                                contract_fp: reuse.owner_slice.contract_fp,
                                result_fp: goal_result_fp(
                                    ObligationStatus::ProvedAlethe,
                                    true,
                                    alethe.steps,
                                ),
                                dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                                deps: reuse.owner_slice.deps.clone(),
                                status: ObligationStatus::ProvedAlethe,
                                origin,
                            });
                        } else {
                            ledger.record_obligation(
                                vc.name.clone(),
                                "unsafe-ffi",
                                ObligationStatus::ProvedSmtTrusted,
                                format!("verified via {}", solver.name()),
                                None,
                            );
                            ledger.smt_trusted_vcs.push(ProofRecord {
                                obligation: vc.name.clone(),
                                engine: solver.name().to_owned(),
                                steps: 1,
                                vacuity_checked: true,
                                proof_object_checked: false,
                                origin,
                            });
                            reuse.observed_goals.push(ObservedProofGoal {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                goal_key: ret_goal,
                                contract_fp: reuse.owner_slice.contract_fp,
                                result_fp: goal_result_fp(
                                    ObligationStatus::ProvedSmtTrusted,
                                    false,
                                    1,
                                ),
                                dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                                deps: reuse.owner_slice.deps.clone(),
                                status: ObligationStatus::ProvedSmtTrusted,
                                origin,
                            });
                        }
                    } else {
                        *all_ok = false;
                        ensures_all_ok[ei] = false;
                        let status = if res.conclusion == SatStatus::Unknown && res.error.is_none()
                        {
                            ObligationStatus::Unknown
                        } else {
                            ObligationStatus::Failed
                        };
                        let fkind = res.failure_kind();
                        let reason = res.error.unwrap_or_else(|| {
                            format!(
                                "unsafe/FFI postcondition #{ei} of `{}` failed SMT check on return path bb{bi} (ret = {ret_smt})",
                                func.name
                            )
                        });
                        ledger.record_obligation(
                            vc.name.clone(),
                            "unsafe-ffi",
                            status,
                            reason.clone(),
                            res.counterexample.clone(),
                        );
                        let clause_id = format!("spec_clause::{}::ensures_{ei}", reuse.spec_target);
                        ledger.failures.push(FailureRecord {
                            obligation: vc.name,
                            owner: Some(func.name.clone()),
                            clause: Some(clause_id),
                            path_id: Some(ret_goal.path_id.clone()),
                            phase: "unsafe-ffi".to_owned(),
                            kind: fkind,
                            reason: reason.clone(),
                            counterexample: res.counterexample,
                        });
                        ledger.unsafe_obligations.push(UnsafeObligationRecord {
                            function: func.name.clone(),
                            kind: "unsafe-spec".to_owned(),
                            proved: false,
                            detail: reason,
                        });
                        reuse.observed_goals.push(ObservedProofGoal {
                            owner_def: reuse.owner_slice.owner_def.clone(),
                            goal_key: ret_goal,
                            contract_fp: reuse.owner_slice.contract_fp,
                            result_fp: goal_result_fp(status, false, 0),
                            dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                            deps: reuse.owner_slice.deps.clone(),
                            status,
                            origin: if status == ObligationStatus::Unknown {
                                ProofOrigin::Uncovered
                            } else {
                                ProofOrigin::Fresh
                            },
                        });
                    }
                }
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }

    walk_ffi_cfg(
        func,
        ir,
        &entry_env,
        0,
        base_env,
        base_hyps,
        0,
        "bb0",
        &pred_decls,
        extern_specs,
        spec,
        &ensures,
        solver,
        strict,
        ledger,
        &mut all_ok,
        &mut ensures_all_ok,
        &mut saw_return,
        &mut truncated,
        &mut call_site_counter,
        &mut reuse_ctx,
    );

    if truncated {
        ledger.record_obligation(
            format!("unsafe_ffi::{}::path_coverage", func.name),
            "unsafe-ffi",
            ObligationStatus::Truncated,
            format!("FFI symbolic CFG walk truncated for `{}`", func.name),
            None,
        );
    }

    for (ei, &ok) in ensures_all_ok.iter().enumerate() {
        let ob = format!("spec_clause::{spec_target}::ensures_{ei}");
        if ok && all_ok && saw_return && !truncated {
            let st = if strict {
                ObligationStatus::ProvedAlethe
            } else {
                ObligationStatus::ProvedSmtTrusted
            };
            ledger.resolve_preregistered(
                &ob,
                "unsafe-ffi",
                st,
                format!(
                    "FFI wrapper postcondition #{ei} of `{}` verified across return paths",
                    func.name
                ),
            );
        } else {
            ledger.record_obligation(
                ob,
                "unsafe-ffi",
                if truncated {
                    ObligationStatus::Truncated
                } else {
                    ObligationStatus::Failed
                },
                format!("FFI wrapper postcondition #{ei} of `{}` failed", func.name),
                None,
            );
        }
    }

    if all_ok && saw_return && !truncated {
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: if has_foreign { "ffi" } else { "raw-ptr" }.to_owned(),
            proved: true,
            detail: format!(
                "FFI/unsafe contract verified ({} postcondition(s), {} call site(s)) for `{}`",
                ensures.len(),
                call_site_counter,
                func.name
            ),
        });
    }
}

fn int_bounds_smt(ty: zil_ir::body::IntTy, pointer_width: u32) -> (String, String) {
    crate::verify::int_ty_bounds(ty, pointer_width)
}

fn expr_path_name(e: &FormalExpr) -> String {
    match e {
        FormalExpr::Ident(id) => id.clone(),
        FormalExpr::Field { base, name } => format!("{}.{name}", expr_path_name(base)),
        FormalExpr::Deref(base) => expr_path_name(base),
        other => format!("{other:?}"),
    }
}
