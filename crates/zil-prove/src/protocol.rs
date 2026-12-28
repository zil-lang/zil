//! `#protocol` Ghost State-Machine Compiler, Consistency Auditor, & Scoped Domain Stability.
//!
//! All symbolic CFG execution, loop induction, cancellation cleanup, and postcondition
//! verification now live in the SINGLE unified engine [`crate::sym_exec`] (R1–R8), and all
//! formal expression encoding lives in the SINGLE unified typed encoder [`crate::expr`] (R6).
//!
//! This module retains ONLY:
//! 1. **Strict Scoped 2-Step Domain Stability** (`DomainReadFootprint`, `extract_domain_read_footprint`,
//!    `check_domain_stability`) with real Body-IR `Region` extraction (`@r0`/`@r1`/`@static`) and
//!    ADT type-qualified alias awareness.
//! 2. **General `#protocol` State-Machine Compiler & Auditor** (`ProtocolMachine`,
//!    `compile_protocol_machine`, `compile_after_transition`, `audit_protocol_spec_clauses`),
//!    delegating all expression evaluation to [`crate::expr`].

use crate::expr::{ExprError, FormalEvalCtx, field_name_for_adt_idx, resolve_formal_ty};
use crate::ledger::{FailureKind, FailureRecord, ObligationStatus, ProofRecord, TrustLedger};
use crate::reuse::{
    ObservedProofGoal, ProofGoalKey, ProofOrigin, ProofReuseCache, ProofReuseStats,
    compute_protocol_dependency_slice, goal_result_fp, normalize_pointer_width,
};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, check_vc_with_cache};
use crate::spec_ir::SpecModule;
use crate::verify::{SymEnv, peel_adt_id};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_ir::body::{
    Callee, EdgeKind, Effect, FieldIdx, Function, InstructionKind, Local, Module as IrModule,
    Mutability, Operand, Place, PlaceAccess, PlaceRoot, Projection, Region, Rvalue, Terminator,
    TyKind,
};
use zil_syntax::formal::{AfterClause, FormalClause, FormalExpr, GhostStmt, ProtocolDecl};

// ============================================================================
// Part 1: Strict Scoped 2-Step Domain Stability Analysis (Body IR Normative)
// ============================================================================

#[derive(Clone, Debug)]
pub struct DomainReadFootprint {
    pub function: String,
    pub read_scopes: BTreeSet<String>,
    pub has_suspend_point: bool,
    pub explicit_stable_clauses: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainStabilityError {
    pub function: String,
    pub conflicting_scope: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct ProtocolCheckOptions {
    pub solver: SmtSolver,
    pub strict: bool,
    pub bounded_depth: Option<usize>,
    pub require_empty_catalog_done: bool,
}

fn split_domain_prefix(s: &str) -> (Option<&str>, Vec<&str>) {
    if let Some(rest) = s.strip_prefix('@') {
        if let Some((dom, tail)) = rest.split_once('.') {
            let segs = tail.split('.').filter(|p| !p.is_empty()).collect();
            return (Some(dom), segs);
        }
        return (Some(rest), Vec::new());
    }
    let segs = s.split('.').filter(|p| !p.is_empty()).collect();
    (None, segs)
}

/// Checks whether an explicit `stable <path>` clause covers a conflicting read scope
/// such as `@r0.catalog.items` or `@r0.items`.
pub(crate) fn stable_clause_covers_scope(stable_clause: &str, scope: &str) -> bool {
    let cl = stable_clause.trim();
    let sc = scope.trim();
    if cl.is_empty() || sc.is_empty() {
        return false;
    }
    if cl == sc {
        return true;
    }
    let (cl_dom, cl_segs) = split_domain_prefix(cl);
    let (sc_dom, sc_segs) = split_domain_prefix(sc);

    if let Some(cd) = cl_dom
        && sc_dom != Some(cd)
    {
        return false;
    }
    if cl_segs.is_empty() || sc_segs.is_empty() {
        return false;
    }
    if cl_segs == sc_segs {
        return true;
    }
    if cl_segs.len() < sc_segs.len() && sc_segs[..cl_segs.len()] == cl_segs[..] {
        return true;
    }
    false
}

/// 2-Step Domain Stability Check:
/// 1. If `fp.has_suspend_point == false`, no yield/cancel point exists => trivially stable.
/// 2. For every `s in fp.read_scopes ∩ host_written_scopes`, stability holds ONLY IF
///    `fp.explicit_stable_clauses` contains a clause that strictly covers `s`.
pub fn check_domain_stability(
    fp: &DomainReadFootprint,
    host_written_scopes: &BTreeSet<String>,
) -> Result<(), DomainStabilityError> {
    if !fp.has_suspend_point {
        return Ok(());
    }
    for scope in &fp.read_scopes {
        if host_written_scopes.contains(scope) {
            let covered = fp
                .explicit_stable_clauses
                .iter()
                .any(|cl| stable_clause_covers_scope(cl, scope));
            if !covered {
                return Err(DomainStabilityError {
                    function: fp.function.clone(),
                    conflicting_scope: scope.clone(),
                    reason: format!(
                        "function `{}` reads `{scope}` across a suspension point while host writes `{scope}`, and no matching `stable` clause covers `{scope}`",
                        fp.function
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Computes transitive set of function indices in `ir` that may suspend (via Body IR's
/// normative `InstructionKind::effects()` and `Terminator::effects()`).
pub(crate) fn compute_may_suspend_fns(ir: &IrModule) -> BTreeSet<usize> {
    let mut susp = BTreeSet::new();
    for (fi, f) in ir.functions.iter().enumerate() {
        let direct = f.body.blocks.iter().any(|b| {
            b.terminator.effects().contains(Effect::Suspend)
                || b.instructions
                    .iter()
                    .any(|i| i.kind.effects().contains(Effect::Suspend))
        });
        if direct {
            susp.insert(fi);
        }
    }
    loop {
        let before = susp.len();
        for (fi, f) in ir.functions.iter().enumerate() {
            if susp.contains(&fi) {
                continue;
            }
            let calls_susp = f.body.blocks.iter().any(|b| {
                matches!(
                    b.terminator,
                    Terminator::Call {
                        callee: Callee::Direct(cid),
                        ..
                    } if susp.contains(&cid.index())
                )
            });
            if calls_susp {
                susp.insert(fi);
            }
        }
        if susp.len() == before {
            break;
        }
    }
    susp
}

fn block_terminates_in_suspend(blk: &zil_ir::body::Block, susp_fns: &BTreeSet<usize>) -> bool {
    blk.terminator.effects().contains(Effect::Suspend)
        || matches!(
            blk.terminator,
            Terminator::Call {
                callee: Callee::Direct(cid),
                ..
            } if susp_fns.contains(&cid.index())
        )
}

/// Collects local `ScopePtr` copies/reborrows (`let c = catalog`) and field-ref aliases
/// (`let r = &catalog.items` / `&mut cat.items`) within a function via a small fixpoint.
fn collect_scope_aliases(
    func: &Function,
    ir: &IrModule,
) -> (BTreeMap<Local, Local>, BTreeMap<Local, (Local, FieldIdx)>) {
    let mut ptr_alias: BTreeMap<Local, Local> = BTreeMap::new();
    let mut field_alias: BTreeMap<Local, (Local, FieldIdx)> = BTreeMap::new();
    for (i, ld) in func.body.locals.iter().enumerate() {
        if matches!(ir.tys.get(ld.ty), Some(TyKind::ScopePtr { .. })) {
            let l = Local::from_index(i);
            ptr_alias.insert(l, l);
        }
    }
    for _ in 0..4 {
        let mut changed = false;
        for blk in &func.body.blocks {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind
                    && let Some(dl) = dest.as_local()
                {
                    match value {
                        Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                            if let Some(sl) = p.as_local() {
                                if let Some(&root) = ptr_alias.get(&sl)
                                    && ptr_alias.get(&dl) != Some(&root)
                                {
                                    ptr_alias.insert(dl, root);
                                    changed = true;
                                } else if let Some(&rf) = field_alias.get(&sl)
                                    && field_alias.get(&dl) != Some(&rf)
                                {
                                    field_alias.insert(dl, rf);
                                    changed = true;
                                }
                            }
                        }
                        Rvalue::Ref { place, .. } | Rvalue::AddrOf { place, .. } => {
                            if let PlaceRoot::Local(base) = place.root {
                                if let Some(&root) = ptr_alias.get(&base) {
                                    if let Some(fi) = first_field_proj(place) {
                                        if field_alias.get(&dl) != Some(&(root, fi)) {
                                            field_alias.insert(dl, (root, fi));
                                            changed = true;
                                        }
                                    } else if ptr_alias.get(&dl) != Some(&root) {
                                        ptr_alias.insert(dl, root);
                                        changed = true;
                                    }
                                } else if let Some(&rf) = field_alias.get(&base)
                                    && field_alias.get(&dl) != Some(&rf)
                                {
                                    field_alias.insert(dl, rf);
                                    changed = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    (ptr_alias, field_alias)
}

/// Resolves a `Place` accessed by `InstructionKind::accesses()` / `Terminator::accesses()`
/// to its underlying `(scope_root_local, field_idx, region_str, base_name, adt_name, field_name)`.
fn resolve_scope_field_from_place(
    func: &Function,
    ir: &IrModule,
    place: &Place,
    ptr_alias: &BTreeMap<Local, Local>,
    field_alias: &BTreeMap<Local, (Local, FieldIdx)>,
) -> Option<(String, String, Option<String>, String)> {
    let PlaceRoot::Local(loc) = place.root else {
        return None;
    };
    let (root, fi) = if let Some(&r) = ptr_alias.get(&loc)
        && let Some(fi) = first_field_proj(place)
    {
        (r, fi)
    } else if let Some(&(r, fi)) = field_alias.get(&loc) {
        // Dereferencing a field-ref alias (`*r` or `(*r).sub`) accesses `(r, fi)`.
        if place
            .projections
            .iter()
            .any(|p| matches!(p, Projection::Deref))
        {
            (r, fi)
        } else {
            return None;
        }
    } else {
        return None;
    };
    let ld = func.body.locals.get(root.index())?;
    let TyKind::ScopePtr { region, .. } = ir.tys.get(ld.ty)? else {
        return None;
    };
    let reg = format_ir_region(*region);
    let base_name = ld.name.as_deref().unwrap_or("obj").to_owned();
    let fname = field_name_for_adt_idx(ir, ld.ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
    let adt_name = peel_adt_id(&ir.tys, ld.ty).map(|id| ir.tys.adt(id).name.clone());
    Some((reg, base_name, adt_name, fname))
}

fn access_is_read(a: PlaceAccess) -> bool {
    matches!(
        a,
        PlaceAccess::Copy
            | PlaceAccess::Move
            | PlaceAccess::Borrow(Mutability::Shared)
            | PlaceAccess::AddrOf { write: false }
            | PlaceAccess::InspectTag
            | PlaceAccess::InspectLen
            | PlaceAccess::CallClosure(_)
    )
}

fn access_is_write(a: PlaceAccess, place: &Place) -> bool {
    match a {
        PlaceAccess::Init
        | PlaceAccess::ReplaceInstance
        | PlaceAccess::Borrow(Mutability::Exclusive)
        | PlaceAccess::AddrOf { write: true } => true,
        PlaceAccess::Drop => first_field_proj(place).is_some(),
        _ => false,
    }
}

/// Computes `(normal_reachable, has_any_suspend, can_reach_suspend, reachable_after_suspend)`
/// over `func`'s CFG using Body IR's normative `effects()` (excluding `EdgeKind::CallCancel`!).
fn compute_cfg_suspend_reachability(
    func: &Function,
    susp_fns: &BTreeSet<usize>,
) -> (BTreeSet<usize>, bool, BTreeSet<usize>, BTreeSet<usize>) {
    let n = func.body.blocks.len();
    let mut normal_reachable = BTreeSet::new();
    let mut rev_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    if n > 0 {
        let mut q = VecDeque::new();
        normal_reachable.insert(0);
        q.push_back(0);
        while let Some(bi) = q.pop_front() {
            for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
                if ek == EdgeKind::CallCancel {
                    continue;
                }
                let ti = tgt.index();
                if ti < n {
                    rev_adj[ti].push(bi);
                    if normal_reachable.insert(ti) {
                        q.push_back(ti);
                    }
                }
            }
        }
    }

    let mut susp_blocks = BTreeSet::new();
    for &bi in &normal_reachable {
        let blk = &func.body.blocks[bi];
        if block_terminates_in_suspend(blk, susp_fns)
            || blk
                .instructions
                .iter()
                .any(|i| i.kind.effects().contains(Effect::Suspend))
        {
            susp_blocks.insert(bi);
        }
    }
    let has_any_suspend = !susp_blocks.is_empty();

    let mut can_reach_suspend = BTreeSet::new();
    let mut rq: VecDeque<usize> = susp_blocks.iter().copied().collect();
    for &sb in &susp_blocks {
        can_reach_suspend.insert(sb);
    }
    while let Some(bi) = rq.pop_front() {
        for &pred in &rev_adj[bi] {
            if can_reach_suspend.insert(pred) {
                rq.push_back(pred);
            }
        }
    }

    // Blocks reachable AFTER executing at least one suspension point (normal continuation only).
    let mut reachable_after_suspend = BTreeSet::new();
    let mut fq = VecDeque::new();
    for &sb in &susp_blocks {
        for (ek, tgt) in func.body.blocks[sb].terminator.edges() {
            if ek == EdgeKind::CallCancel {
                continue;
            }
            let ti = tgt.index();
            if ti < n && reachable_after_suspend.insert(ti) {
                fq.push_back(ti);
            }
        }
    }
    while let Some(bi) = fq.pop_front() {
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek == EdgeKind::CallCancel {
                continue;
            }
            let ti = tgt.index();
            if ti < n && reachable_after_suspend.insert(ti) {
                fq.push_back(ti);
            }
        }
    }

    (
        normal_reachable,
        has_any_suspend,
        can_reach_suspend,
        reachable_after_suspend,
    )
}

/// Resolves a `Place` to its `(scope_root_local, field_idx)` identity (for same-field RMW checks).
fn resolve_scope_root_field_from_place(
    place: &Place,
    ptr_alias: &BTreeMap<Local, Local>,
    field_alias: &BTreeMap<Local, (Local, FieldIdx)>,
) -> Option<(Local, FieldIdx)> {
    let PlaceRoot::Local(loc) = place.root else {
        return None;
    };
    if let Some(&r) = ptr_alias.get(&loc)
        && let Some(fi) = first_field_proj(place)
    {
        Some((r, fi))
    } else if let Some(&(r, fi)) = field_alias.get(&loc)
        && place
            .projections
            .iter()
            .any(|p| matches!(p, Projection::Deref))
    {
        Some((r, fi))
    } else {
        None
    }
}

/// Returns `true` iff instruction `(bi, ii)` is a read of `(target_root, target_fi)` into a
/// fresh local whose value (and transitive temps) is ONLY written back to the exact same
/// `(target_root, target_fi)` in the same basic block without crossing any suspension point
/// (e.g. `metrics.tasks_cancelled += 1` inside `defer { ... }`).
#[allow(clippy::too_many_arguments)]
fn is_pure_same_block_field_rmw(
    func: &Function,
    normal_reachable: &BTreeSet<usize>,
    bi: usize,
    ii: usize,
    target_root: Local,
    target_fi: FieldIdx,
    ptr_alias: &BTreeMap<Local, Local>,
    field_alias: &BTreeMap<Local, (Local, FieldIdx)>,
) -> bool {
    let blk = &func.body.blocks[bi];
    let InstructionKind::Assign { dest, .. } = &blk.instructions[ii].kind else {
        return false;
    };
    // Case 0: Direct single-instruction in-place update (`obj.field = obj.field + 1`).
    if resolve_scope_root_field_from_place(dest, ptr_alias, field_alias)
        == Some((target_root, target_fi))
    {
        return true;
    }
    if !dest.projections.is_empty() {
        return false;
    }
    let PlaceRoot::Local(dl) = dest.root else {
        return false;
    };
    let mut tainted: BTreeSet<Local> = BTreeSet::new();
    tainted.insert(dl);
    let mut saw_writeback = false;

    for inst in &blk.instructions[ii + 1..] {
        if inst.kind.effects().contains(Effect::Suspend) {
            return false;
        }
        let reads_tainted = inst.kind.accesses().into_iter().any(|acc| {
            access_is_read(acc.access)
                && matches!(acc.place.root, PlaceRoot::Local(l) if tainted.contains(&l))
        });
        if !reads_tainted {
            continue;
        }
        match &inst.kind {
            InstructionKind::Assign { dest: d2, .. } => {
                if d2.projections.is_empty()
                    && let PlaceRoot::Local(dl2) = d2.root
                {
                    tainted.insert(dl2);
                } else if resolve_scope_root_field_from_place(d2, ptr_alias, field_alias)
                    == Some((target_root, target_fi))
                {
                    saw_writeback = true;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    if !saw_writeback {
        return false;
    }
    // None of the tainted temps may escape into the block's terminator or any other block!
    if blk.terminator.accesses().into_iter().any(|acc| {
        access_is_read(acc.access)
            && matches!(acc.place.root, PlaceRoot::Local(l) if tainted.contains(&l))
    }) {
        return false;
    }
    for &obi in normal_reachable {
        if obi == bi {
            continue;
        }
        let oblk = &func.body.blocks[obi];
        for inst in &oblk.instructions {
            if inst.kind.accesses().into_iter().any(|acc| {
                access_is_read(acc.access)
                    && matches!(acc.place.root, PlaceRoot::Local(l) if tainted.contains(&l))
            }) {
                return false;
            }
        }
        if oblk.terminator.accesses().into_iter().any(|acc| {
            access_is_read(acc.access)
                && matches!(acc.place.root, PlaceRoot::Local(l) if tainted.contains(&l))
        }) {
            return false;
        }
    }
    true
}

/// Collects every `(param_scope, optional_adt_name, field_name, reg)` read across a suspension
/// point (or all normal-path domain reads if the function has no suspend point) using Body IR's
/// normative `InstructionKind::accesses()` / `Terminator::accesses()` AND exact cross-suspend
/// dataflow liveness (so `let saved = catalog.value + 0; yield_now(); emit(saved)` IS caught,
/// while pure same-block atomic counter updates like `metrics.tasks_cancelled += 1` are NOT!).
type NormativeDomainRead = (String, Option<String>, String, String);

fn collect_domain_reads_normative(
    func: &Function,
    ir: &IrModule,
) -> (bool, Vec<NormativeDomainRead>) {
    let susp_fns = compute_may_suspend_fns(ir);
    let (normal_reachable, has_suspend, can_reach_suspend, reachable_after_suspend) =
        compute_cfg_suspend_reachability(func, &susp_fns);
    let (ptr_alias, field_alias) = collect_scope_aliases(func, ir);

    // Backward dataflow: locals whose value is consumed AFTER a suspension point (or controls
    // branching toward a suspension point).
    let mut live_after_suspend: BTreeSet<Local> = BTreeSet::new();
    if has_suspend {
        for &bi in &normal_reachable {
            let blk = &func.body.blocks[bi];
            let after_susp = reachable_after_suspend.contains(&bi);
            let mut seen_inst_susp = false;
            for inst in &blk.instructions {
                if after_susp || seen_inst_susp {
                    for acc in inst.kind.accesses() {
                        if access_is_read(acc.access)
                            && let PlaceRoot::Local(loc) = acc.place.root
                        {
                            live_after_suspend.insert(loc);
                        }
                    }
                }
                if inst.kind.effects().contains(Effect::Suspend) {
                    seen_inst_susp = true;
                }
            }
            if after_susp
                || seen_inst_susp
                || (can_reach_suspend.contains(&bi)
                    && matches!(
                        blk.terminator,
                        Terminator::Switch { .. } | Terminator::Assert { .. }
                    ))
            {
                for acc in blk.terminator.accesses() {
                    if access_is_read(acc.access)
                        && let PlaceRoot::Local(loc) = acc.place.root
                    {
                        live_after_suspend.insert(loc);
                    }
                }
            }
        }
        // Propagate liveness backward across pure local assignments & call results.
        for _ in 0..8 {
            let mut changed = false;
            for &bi in &normal_reachable {
                let blk = &func.body.blocks[bi];
                for inst in blk.instructions.iter().rev() {
                    if let InstructionKind::Assign { dest, .. } = &inst.kind
                        && dest.projections.is_empty()
                        && let PlaceRoot::Local(dl) = dest.root
                        && live_after_suspend.contains(&dl)
                    {
                        for acc in inst.kind.accesses() {
                            if access_is_read(acc.access)
                                && let PlaceRoot::Local(sl) = acc.place.root
                                && live_after_suspend.insert(sl)
                            {
                                changed = true;
                            }
                        }
                    }
                }
                if let Terminator::Call { dest, .. } = &blk.terminator
                    && dest.projections.is_empty()
                    && let PlaceRoot::Local(dl) = dest.root
                    && live_after_suspend.contains(&dl)
                {
                    for acc in blk.terminator.accesses() {
                        if access_is_read(acc.access)
                            && let PlaceRoot::Local(sl) = acc.place.root
                            && live_after_suspend.insert(sl)
                        {
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for &bi in &normal_reachable {
        let blk = &func.body.blocks[bi];
        let after_susp = reachable_after_suspend.contains(&bi);
        let succ_can_suspend = blk.terminator.edges().into_iter().any(|(ek, tgt)| {
            ek != EdgeKind::CallCancel && can_reach_suspend.contains(&tgt.index())
        });
        let term_suspends = block_terminates_in_suspend(blk, &susp_fns);
        let inst_has_later_suspend = |ii: usize| -> bool {
            if !has_suspend {
                return true;
            }
            term_suspends
                || succ_can_suspend
                || blk.instructions[ii + 1..]
                    .iter()
                    .any(|i| i.kind.effects().contains(Effect::Suspend))
        };

        let mut seen_inst_susp = false;
        for (ii, inst) in blk.instructions.iter().enumerate() {
            let is_cross_suspend = if !has_suspend {
                true
            } else if inst_has_later_suspend(ii) {
                match &inst.kind {
                    InstructionKind::Assign { dest, .. } if dest.projections.is_empty() => {
                        matches!(dest.root, PlaceRoot::Local(dl) if live_after_suspend.contains(&dl))
                    }
                    _ => true,
                }
            } else {
                false
            };
            if is_cross_suspend {
                for acc in inst.kind.accesses() {
                    if !access_is_read(acc.access) {
                        continue;
                    }
                    if has_suspend
                        && let Some((troot, tfi)) = resolve_scope_root_field_from_place(
                            &acc.place,
                            &ptr_alias,
                            &field_alias,
                        )
                        && is_pure_same_block_field_rmw(
                            func,
                            &normal_reachable,
                            bi,
                            ii,
                            troot,
                            tfi,
                            &ptr_alias,
                            &field_alias,
                        )
                    {
                        continue;
                    }
                    if let Some((reg, base_name, adt_name, fname)) = resolve_scope_field_from_place(
                        func,
                        ir,
                        &acc.place,
                        &ptr_alias,
                        &field_alias,
                    ) {
                        let param_scope = format!("{reg}.{base_name}.{fname}");
                        if seen.insert((param_scope.clone(), adt_name.clone(), fname.clone())) {
                            out.push((param_scope, adt_name, fname, reg));
                        }
                    }
                }
            }
            if inst.kind.effects().contains(Effect::Suspend) {
                seen_inst_susp = true;
            }
        }
        let _ = (after_susp, seen_inst_susp);

        // Terminator accesses: cross-suspend iff a subsequent suspend is reachable from the
        // terminator (or the terminator itself suspends). Reads strictly after the last suspend
        // point are handled precisely by HeapVersion in symbolic execution.
        let term_cross_suspend = if !has_suspend {
            true
        } else if term_suspends || succ_can_suspend {
            match &blk.terminator {
                Terminator::Call { dest, .. } if !term_suspends && dest.projections.is_empty() => {
                    matches!(dest.root, PlaceRoot::Local(dl) if live_after_suspend.contains(&dl))
                }
                _ => true,
            }
        } else {
            false
        };
        if term_cross_suspend {
            for acc in blk.terminator.accesses() {
                if !access_is_read(acc.access) {
                    continue;
                }
                if let Some((reg, base_name, adt_name, fname)) =
                    resolve_scope_field_from_place(func, ir, &acc.place, &ptr_alias, &field_alias)
                {
                    let param_scope = format!("{reg}.{base_name}.{fname}");
                    if seen.insert((param_scope.clone(), adt_name.clone(), fname.clone())) {
                        out.push((param_scope, adt_name, fname, reg));
                    }
                }
            }
        }
    }
    (has_suspend, out)
}

/// Type-aware cross-function domain stability check:
/// Reuses Body IR's normative `accesses()` & `effects()` + CFG cross-suspend reachability,
/// catching writes to the same `(AdtName, field_name)` across functions regardless of
/// expression shape (`catalog.value + 0`), parameter names (`cat` vs `catalog`), or region
/// parameter ordering (`@r0` vs `@r1`), while never misclassifying cancel-only cleanup!
pub(crate) fn check_domain_stability_with_type_aliases(
    func: &Function,
    ir: &IrModule,
    fp: &DomainReadFootprint,
    host_written_scopes: &BTreeSet<String>,
    host_written_typed_scopes: &BTreeSet<(String, String)>,
) -> Result<(), DomainStabilityError> {
    check_domain_stability(fp, host_written_scopes)?;
    if !fp.has_suspend_point {
        return Ok(());
    }
    let multi_region = func.sig.region_params > 1;
    let (_has_susp, reads) = collect_domain_reads_normative(func, ir);
    for (param_scope, adt_name_opt, fname, reg) in reads {
        if let Some(adt_name) = adt_name_opt
            && host_written_typed_scopes.contains(&(adt_name.clone(), fname.clone()))
        {
            let typed_scope = format!("{reg}.{adt_name}.{fname}");
            let covered = fp.explicit_stable_clauses.iter().any(|cl| {
                stable_clause_covers_scope(cl, &param_scope)
                    || ((!multi_region || cl.trim_start().starts_with('@'))
                        && stable_clause_covers_scope(cl, &typed_scope))
            });
            if !covered {
                return Err(DomainStabilityError {
                    function: fp.function.clone(),
                    conflicting_scope: param_scope.clone(),
                    reason: format!(
                        "function `{}` reads `{param_scope}` (type `{adt_name}.{fname}` in `{reg}`) across a suspension point while host writes `{adt_name}.{fname}`, and no matching `stable` clause covers it",
                        fp.function
                    ),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn format_ir_region(r: Region) -> String {
    match r {
        Region::Static => "@static".to_owned(),
        Region::Param(n) => format!("@r{n}"),
        Region::Var(v) => format!("@rv{}", v.0),
    }
}

pub(crate) fn first_field_proj(p: &Place) -> Option<FieldIdx> {
    for proj in &p.projections {
        if let Projection::Field(fr) = proj {
            return Some(fr.field);
        }
    }
    None
}

/// Extracts a function's `DomainReadFootprint` directly from its Body IR using normative
/// `InstructionKind::accesses()`, `Terminator::accesses()`, `effects()`, and CFG cross-suspend
/// reachability.
pub fn extract_domain_read_footprint(
    func: &Function,
    ir: &IrModule,
    explicit_stable_clauses: Vec<String>,
) -> DomainReadFootprint {
    let (has_suspend, reads) = collect_domain_reads_normative(func, ir);
    let read_scopes: BTreeSet<String> = reads.into_iter().map(|(scope, _, _, _)| scope).collect();
    DomainReadFootprint {
        function: func.name.clone(),
        read_scopes,
        has_suspend_point: has_suspend,
        explicit_stable_clauses,
    }
}

/// Collects both parameter-named scopes (`@r0.catalog.items`) and type-qualified scopes
/// (`(Catalog, items)`) written across all functions in `ir` using Body IR's normative
/// `InstructionKind::accesses()`, `Terminator::accesses()`, and `Terminator::edge_accesses()`.
pub(crate) fn collect_host_written_scopes(
    ir: &IrModule,
) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let mut named: BTreeSet<String> = BTreeSet::new();
    let mut typed: BTreeSet<(String, String)> = BTreeSet::new();
    for f in &ir.functions {
        let (ptr_alias, field_alias) = collect_scope_aliases(f, ir);
        let mut record_access = |acc: zil_ir::body::Access<'_>| {
            if !access_is_write(acc.access, &acc.place) {
                return;
            }
            if let Some((reg, base_name, adt_name, fname)) =
                resolve_scope_field_from_place(f, ir, &acc.place, &ptr_alias, &field_alias)
            {
                named.insert(format!("{reg}.{base_name}.{fname}"));
                if let Some(adt) = adt_name {
                    typed.insert((adt, fname));
                }
            }
        };
        for blk in &f.body.blocks {
            for inst in &blk.instructions {
                for acc in inst.kind.accesses() {
                    record_access(acc);
                }
            }
            for acc in blk.terminator.accesses() {
                record_access(acc);
            }
            for acc in blk.terminator.edge_accesses(EdgeKind::CallReturn) {
                record_access(acc);
            }
        }
    }
    (named, typed)
}

// ============================================================================
// Part 2: General `#protocol` Ghost State-Machine Compiler & Auditor
// ============================================================================

#[derive(Clone, Debug)]
pub(crate) struct ProtocolMachine {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub ghost_vars: Vec<(String, String, String)>, // (name, sort, init_smt)
    pub after_handlers: Vec<AfterClause>,
    pub ensures: Vec<FormalExpr>,
    pub ensures_cancel: Vec<FormalExpr>,
}

pub(crate) fn is_empty_seq_expr(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::EmptySeq => true,
        FormalExpr::ListLit(xs) => xs.is_empty(),
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            args.is_empty()
                && method == "empty"
                && matches!(receiver.as_ref(), FormalExpr::Ident(id) if id == "Seq")
        }
        FormalExpr::Call { callee, args } => args.is_empty() && callee == "empty",
        _ => false,
    }
}

pub(crate) fn smt_sort_from_ty_or_init(ty: &str, init: Option<&FormalExpr>) -> String {
    if ty == "bool" {
        return "Bool".to_owned();
    }
    if ty.starts_with("Seq<") {
        return "(Seq Int)".to_owned();
    }
    if let Some(e) = init {
        if is_empty_seq_expr(e) {
            return "(Seq Int)".to_owned();
        }
        match e {
            FormalExpr::Bool(_) => return "Bool".to_owned(),
            FormalExpr::ListLit(_) => return "(Seq Int)".to_owned(),
            _ => {}
        }
    }
    "Int".to_owned()
}

pub(crate) fn compile_protocol_machine(
    proto: &ProtocolDecl,
    ir: Option<&IrModule>,
    pointer_width: u32,
) -> Result<ProtocolMachine, ExprError> {
    let mut ghost_vars = Vec::new();
    let mut after_handlers = Vec::new();
    let mut ensures = Vec::new();
    let mut ensures_cancel = Vec::new();

    let empty_env = SymEnv {
        pointer_width: normalize_pointer_width(pointer_width),
        ..SymEnv::default()
    };
    let mut base_env = BTreeMap::new();
    let mut base_decls = BTreeMap::new();

    for (pn, pt) in &proto.params {
        let lty = resolve_formal_ty(pt, ir).map_err(ExprError::NameOrType)?;
        base_env.insert(pn.clone(), pn.clone());
        base_decls.insert(pn.clone(), lty.smt_sort().to_owned());
    }

    for cl in &proto.clauses {
        match cl {
            FormalClause::GhostVar { name, value } => {
                let mut ctx = FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir,
                    extra: &base_env,
                    contrib_deltas: None,
                    declared: &mut base_decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                let init_smt = ctx.lower_and_emit(value)?;
                let sort = smt_sort_from_ty_or_init("", Some(value));
                base_env.insert(name.clone(), name.clone());
                base_decls.insert(name.clone(), sort.clone());
                ghost_vars.push((name.clone(), sort, init_smt));
            }
            FormalClause::After(ac) => after_handlers.push(ac.clone()),
            FormalClause::Ensures(e) => ensures.push(e.clone()),
            FormalClause::EnsuresCancel(e) => ensures_cancel.push(e.clone()),
            _ => {}
        }
    }

    Ok(ProtocolMachine {
        name: proto.name.clone(),
        params: proto.params.clone(),
        ghost_vars,
        after_handlers,
        ensures,
        ensures_cancel,
    })
}

/// Symbolic transition output of running ONE `#protocol` `after` handler via the
/// unified typed expression evaluator [`crate::expr::FormalEvalCtx`].
#[derive(Clone, Debug)]
pub(crate) struct AfterTransition {
    pub asserts: Vec<(String, String)>, // (guard_smt, assert_smt)
    pub next_state: BTreeMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
fn compile_ghost_stmts(
    stmts: &[GhostStmt],
    guard: &str,
    cur_env: &SymEnv,
    entry_env: &SymEnv,
    func: Option<&Function>,
    ir: Option<&IrModule>,
    state: &mut BTreeMap<String, String>,
    declared: &mut BTreeMap<String, String>,
    asserts: &mut Vec<(String, String)>,
) -> Result<(), ExprError> {
    for st in stmts {
        match st {
            GhostStmt::Assert(e) => {
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                let es = ctx.lower_and_emit(e)?;
                asserts.push((guard.to_owned(), es));
            }
            GhostStmt::Assign { target, value } => {
                if !state.contains_key(target) {
                    return Err(ExprError::NameOrType(format!(
                        "unresolved protocol ghost variable `{target}` in assignment"
                    )));
                }
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                let vs = ctx.lower_and_emit(value)?;
                let prev = state.get(target).cloned().unwrap_or_else(|| target.clone());
                let updated = if guard == "true" {
                    vs
                } else {
                    format!("(ite {guard} {vs} {prev})")
                };
                state.insert(target.clone(), updated);
            }
            GhostStmt::OrAssign { target, value } => {
                if !state.contains_key(target) {
                    return Err(ExprError::NameOrType(format!(
                        "unresolved protocol ghost variable `{target}` in `|=`"
                    )));
                }
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                let vs = ctx.lower_and_emit(value)?;
                let prev = state
                    .get(target)
                    .cloned()
                    .unwrap_or_else(|| "false".to_owned());
                let rhs = format!("(or {prev} {vs})");
                let updated = if guard == "true" {
                    rhs
                } else {
                    format!("(ite {guard} {rhs} {prev})")
                };
                state.insert(target.clone(), updated);
            }
            GhostStmt::AddAssign { target, value } => {
                if !state.contains_key(target) {
                    return Err(ExprError::NameOrType(format!(
                        "unresolved protocol ghost variable `{target}` in `+=`"
                    )));
                }
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                let vs = ctx.lower_and_emit(value)?;
                let prev = state.get(target).cloned().unwrap_or_else(|| "0".to_owned());
                let rhs = format!("(+ {prev} {vs})");
                let updated = if guard == "true" {
                    rhs
                } else {
                    format!("(ite {guard} {rhs} {prev})")
                };
                state.insert(target.clone(), updated);
            }
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                let c_smt = {
                    let mut ctx = FormalEvalCtx {
                        cur: cur_env,
                        entry: entry_env,
                        func,
                        ir,
                        extra: state,
                        contrib_deltas: None,
                        declared,
                        bound_vars: BTreeMap::new(),
                        qvar_counter: 0,
                        allow_standalone_idents: false,
                        allow_uninterpreted_calls: false,
                    };
                    ctx.lower_and_emit(cond)?
                };
                if c_smt == "true" {
                    compile_ghost_stmts(
                        then_stmts, guard, cur_env, entry_env, func, ir, state, declared, asserts,
                    )?;
                } else if c_smt == "false" {
                    compile_ghost_stmts(
                        else_stmts, guard, cur_env, entry_env, func, ir, state, declared, asserts,
                    )?;
                } else {
                    let tg = if guard == "true" {
                        c_smt.clone()
                    } else {
                        format!("(and {guard} {c_smt})")
                    };
                    let eg = if guard == "true" {
                        format!("(not {c_smt})")
                    } else {
                        format!("(and {guard} (not {c_smt}))")
                    };
                    compile_ghost_stmts(
                        then_stmts, &tg, cur_env, entry_env, func, ir, state, declared, asserts,
                    )?;
                    compile_ghost_stmts(
                        else_stmts, &eg, cur_env, entry_env, func, ir, state, declared, asserts,
                    )?;
                }
            }
            GhostStmt::Consume(_) => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_after_transition(
    ac: &AfterClause,
    cur_env: &SymEnv,
    entry_env: &SymEnv,
    func: Option<&Function>,
    ir: Option<&IrModule>,
    base_extra: &BTreeMap<String, String>,
    arg_smts: &[String],
    ret_smt: Option<&str>,
    declared: &mut BTreeMap<String, String>,
) -> Result<AfterTransition, ExprError> {
    let mut state = base_extra.clone();
    for (pname, aval) in ac.args.iter().zip(arg_smts.iter()) {
        state.insert(pname.clone(), aval.clone());
    }
    if let (Some(rname), Some(rval)) = (&ac.ret, ret_smt) {
        state.insert(rname.clone(), rval.to_owned());
    }
    let mut asserts = Vec::new();
    compile_ghost_stmts(
        &ac.stmts,
        "true",
        cur_env,
        entry_env,
        func,
        ir,
        &mut state,
        declared,
        &mut asserts,
    )?;
    Ok(AfterTransition {
        asserts,
        next_state: state,
    })
}

pub(crate) fn stmts_branch_on_ident(stmts: &[GhostStmt], ident: &str) -> bool {
    fn expr_mentions(e: &FormalExpr, ident: &str) -> bool {
        match e {
            FormalExpr::Ident(s) => s == ident,
            FormalExpr::Unary { expr, .. } => expr_mentions(expr, ident),
            FormalExpr::Binary { lhs, rhs, .. } => {
                expr_mentions(lhs, ident) || expr_mentions(rhs, ident)
            }
            _ => false,
        }
    }
    stmts.iter().any(|s| match s {
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            expr_mentions(cond, ident)
                || stmts_branch_on_ident(then_stmts, ident)
                || stmts_branch_on_ident(else_stmts, ident)
        }
        _ => false,
    })
}

pub(crate) fn collect_written_ghost_vars(stmts: &[GhostStmt], out: &mut BTreeSet<String>) {
    for st in stmts {
        match st {
            GhostStmt::Assign { target, .. }
            | GhostStmt::OrAssign { target, .. }
            | GhostStmt::AddAssign { target, .. } => {
                out.insert(target.clone());
            }
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => {
                collect_written_ghost_vars(then_stmts, out);
                collect_written_ghost_vars(else_stmts, out);
            }
            GhostStmt::Assert(_) | GhostStmt::Consume(_) => {}
        }
    }
}

fn infer_ident_sort_from_expr(
    e: &FormalExpr,
    ident: &str,
    known_sorts: &BTreeMap<String, String>,
) -> Option<&'static str> {
    use zil_syntax::formal::{FormalBinOp, FormalUnOp};
    match e {
        FormalExpr::Unary { op, expr } => {
            if matches!(expr.as_ref(), FormalExpr::Ident(s) if s == ident) {
                return Some(match op {
                    FormalUnOp::Not => "Bool",
                    FormalUnOp::Neg | FormalUnOp::WrappingNeg | FormalUnOp::BitNot => "Int",
                });
            }
            infer_ident_sort_from_expr(expr, ident, known_sorts)
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l_is = matches!(lhs.as_ref(), FormalExpr::Ident(s) if s == ident);
            let r_is = matches!(rhs.as_ref(), FormalExpr::Ident(s) if s == ident);
            if l_is || r_is {
                match op {
                    FormalBinOp::Concat => return Some("(Seq Int)"),
                    FormalBinOp::And
                    | FormalBinOp::Or
                    | FormalBinOp::Implies
                    | FormalBinOp::Iff => {
                        return Some("Bool");
                    }
                    FormalBinOp::Add
                    | FormalBinOp::Sub
                    | FormalBinOp::Mul
                    | FormalBinOp::Div
                    | FormalBinOp::Mod
                    | FormalBinOp::WrappingAdd
                    | FormalBinOp::WrappingSub
                    | FormalBinOp::WrappingMul
                    | FormalBinOp::BitAnd
                    | FormalBinOp::BitOr
                    | FormalBinOp::BitXor
                    | FormalBinOp::Shl
                    | FormalBinOp::Shr
                    | FormalBinOp::Lt
                    | FormalBinOp::Le
                    | FormalBinOp::Gt
                    | FormalBinOp::Ge => return Some("Int"),
                    FormalBinOp::Eq | FormalBinOp::Ne => {
                        let other = if l_is { rhs.as_ref() } else { lhs.as_ref() };
                        match other {
                            FormalExpr::Bool(_) => return Some("Bool"),
                            FormalExpr::Int(_) => return Some("Int"),
                            FormalExpr::EmptySeq | FormalExpr::ListLit(_) => {
                                return Some("(Seq Int)");
                            }
                            FormalExpr::Ident(oid) => {
                                if let Some(s) = known_sorts.get(oid) {
                                    return match s.as_str() {
                                        "Bool" => Some("Bool"),
                                        "(Seq Int)" => Some("(Seq Int)"),
                                        _ => Some("Int"),
                                    };
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            infer_ident_sort_from_expr(lhs, ident, known_sorts)
                .or_else(|| infer_ident_sort_from_expr(rhs, ident, known_sorts))
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            if matches!(receiver.as_ref(), FormalExpr::Ident(s) if s == ident)
                && matches!(method.as_str(), "len" | "is_prefix_of" | "seq")
            {
                return Some("(Seq Int)");
            }
            if method == "is_prefix_of"
                && args
                    .first()
                    .is_some_and(|a| matches!(a, FormalExpr::Ident(s) if s == ident))
            {
                return Some("(Seq Int)");
            }
            infer_ident_sort_from_expr(receiver, ident, known_sorts).or_else(|| {
                args.iter()
                    .find_map(|a| infer_ident_sort_from_expr(a, ident, known_sorts))
            })
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            if matches!(cond.as_ref(), FormalExpr::Ident(s) if s == ident) {
                return Some("Bool");
            }
            infer_ident_sort_from_expr(cond, ident, known_sorts)
                .or_else(|| infer_ident_sort_from_expr(then_br, ident, known_sorts))
                .or_else(|| infer_ident_sort_from_expr(else_br, ident, known_sorts))
        }
        _ => None,
    }
}

fn infer_ident_sort_from_stmts(
    stmts: &[GhostStmt],
    ident: &str,
    known_sorts: &BTreeMap<String, String>,
) -> Option<&'static str> {
    for st in stmts {
        match st {
            GhostStmt::Assert(e) => {
                if matches!(e, FormalExpr::Ident(s) if s == ident) {
                    return Some("Bool");
                }
                if let Some(s) = infer_ident_sort_from_expr(e, ident, known_sorts) {
                    return Some(s);
                }
            }
            GhostStmt::Assign { target, value } => {
                if matches!(value, FormalExpr::Ident(s) if s == ident)
                    && let Some(ts) = known_sorts.get(target)
                {
                    return match ts.as_str() {
                        "Bool" => Some("Bool"),
                        "(Seq Int)" => Some("(Seq Int)"),
                        _ => Some("Int"),
                    };
                }
                if let Some(s) = infer_ident_sort_from_expr(value, ident, known_sorts) {
                    return Some(s);
                }
            }
            GhostStmt::OrAssign { value, .. } => {
                if matches!(value, FormalExpr::Ident(s) if s == ident) {
                    return Some("Bool");
                }
                if let Some(s) = infer_ident_sort_from_expr(value, ident, known_sorts) {
                    return Some(s);
                }
            }
            GhostStmt::AddAssign { value, .. } => {
                if matches!(value, FormalExpr::Ident(s) if s == ident) {
                    return Some("Int");
                }
                if let Some(s) = infer_ident_sort_from_expr(value, ident, known_sorts) {
                    return Some(s);
                }
            }
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                if matches!(cond, FormalExpr::Ident(s) if s == ident) {
                    return Some("Bool");
                }
                if let Some(s) = infer_ident_sort_from_expr(cond, ident, known_sorts)
                    .or_else(|| infer_ident_sort_from_stmts(then_stmts, ident, known_sorts))
                    .or_else(|| infer_ident_sort_from_stmts(else_stmts, ident, known_sorts))
                {
                    return Some(s);
                }
            }
            GhostStmt::Consume(_) => {}
        }
    }
    None
}

fn expr_err_to_status(err: ExprError) -> (ObligationStatus, String) {
    match err {
        ExprError::NameOrType(msg) => (ObligationStatus::Failed, msg),
        ExprError::Unsupported(msg) => (ObligationStatus::Unsupported, msg),
    }
}

/// Audits EVERY `#protocol` declaration's parameter types, `after` handlers, `ensures`, and
/// `ensures_cancel` clauses via the Typed Logic IR (rejecting unresolved names, unknown types,
/// type mismatches, and inconsistent/contradictory protocol definitions), resolving its
/// pre-registered `protocol::<Name>` ledger entry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn audit_protocol_spec_clauses_with_cache(
    spec: &SpecModule,
    ir: Option<&IrModule>,
    solver: SmtSolver,
    pointer_width: u32,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> usize {
    let mut checked = 0usize;
    let pw = normalize_pointer_width(pointer_width);
    let empty_env = SymEnv {
        pointer_width: pw,
        ..SymEnv::default()
    };
    for proto in &spec.protocols {
        let proto_slice = compute_protocol_dependency_slice(proto, spec, ir, pw);
        let mut smt_checks = 0usize;
        let mut smt_replayed = 0usize;
        let machine = match compile_protocol_machine(proto, ir, pw) {
            Ok(m) => m,
            Err(err) => {
                let (status, reason) = expr_err_to_status(err);
                let ob = format!("protocol::{}", proto.name);
                ledger.record_obligation(
                    ob.clone(),
                    "protocol-audit",
                    status,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(proto.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "protocol-audit".to_owned(),
                    kind: FailureKind::SpecOrInputError,
                    reason,
                    counterexample: None,
                });
                continue;
            }
        };

        let mut audit_err: Option<(ObligationStatus, FailureKind, String)> = None;
        let mut audit_env = SymEnv {
            pointer_width: pw,
            ..SymEnv::default()
        };
        let mut base_env = BTreeMap::new();
        let mut base_sorts = BTreeMap::new();
        for (pn, pt) in &machine.params {
            let sort = resolve_formal_ty(pt, ir)
                .map(|t| t.smt_sort().to_owned())
                .unwrap_or_else(|_| smt_sort_from_ty_or_init(pt, None));
            let sym = audit_env.alloc_sym(&sort, format!("proto_param_{pn}"));
            base_env.insert(pn.clone(), sym.clone());
            base_sorts.insert(pn.clone(), sort.clone());
            base_sorts.insert(sym, sort);
        }
        for (gn, gs, _init_s) in &machine.ghost_vars {
            let sym = audit_env.alloc_sym(gs, format!("proto_ghost_{gn}"));
            base_env.insert(gn.clone(), sym.clone());
            base_sorts.insert(gn.clone(), gs.clone());
            base_sorts.insert(sym, gs.clone());
        }
        let mut decls = audit_env.declarations();

        // 1. Audit EVERY `after` handler: its assertions must be well-typed and jointly satisfiable.
        for (hi, ah) in machine.after_handlers.iter().enumerate() {
            let mut h_env = audit_env.clone();
            let mut h_decls = decls.clone();
            let mut arg_smts = Vec::new();
            for (ai, an) in ah.args.iter().enumerate() {
                let sort =
                    infer_ident_sort_from_stmts(&ah.stmts, an, &base_sorts).unwrap_or_else(|| {
                        if an.contains("xs")
                            || an.contains("batch")
                            || an.contains("pg")
                            || an.contains("page")
                            || an.contains("chunk")
                        {
                            "(Seq Int)"
                        } else if an.contains("last") || an.contains("done") || an.contains("eof") {
                            "Bool"
                        } else {
                            "Int"
                        }
                    });
                let asym = h_env.alloc_sym(sort, format!("arg_{hi}_{ai}_{an}"));
                h_decls.push(format!("(declare-const {asym} {sort})"));
                arg_smts.push(asym);
            }
            let ret_sym = ah.ret.as_ref().map(|r| {
                let rsort =
                    infer_ident_sort_from_stmts(&ah.stmts, r, &base_sorts).unwrap_or("Bool");
                let s = h_env.alloc_sym(rsort, format!("ret_{hi}_{r}"));
                h_decls.push(format!("(declare-const {s} {rsort})"));
                s
            });
            let mut h_decl_map = h_env.declared.clone();
            let tr = match compile_after_transition(
                ah,
                &empty_env,
                &empty_env,
                None,
                ir,
                &base_env,
                &arg_smts,
                ret_sym.as_deref(),
                &mut h_decl_map,
            ) {
                Ok(t) => t,
                Err(err) => {
                    {
                        let (st, msg) = expr_err_to_status(err);
                        audit_err = Some((st, FailureKind::SpecOrInputError, msg));
                    }
                    break;
                }
            };
            for (k, s) in h_decl_map {
                let d = format!("(declare-const {k} {s})");
                if !h_decls.contains(&d) {
                    h_decls.push(d);
                }
            }
            if !tr.asserts.is_empty() {
                let mut assert_hyps = Vec::new();
                for (g, a) in &tr.asserts {
                    if g == "true" {
                        assert_hyps.push(a.clone());
                    } else {
                        assert_hyps.push(format!("(=> {g} {a})"));
                    }
                }
                let uses_quant = assert_hyps
                    .iter()
                    .any(|h| h.contains("(forall ") || h.contains("(exists "));
                let uses_seq = assert_hyps.iter().any(|h| h.contains("seq."))
                    || h_decls.iter().any(|d| d.contains("(Seq Int)"));
                let logic = if uses_quant {
                    "ALL"
                } else if uses_seq {
                    "QF_SLIA"
                } else {
                    "QF_LIA"
                };
                let vc = SmtVc {
                    name: format!("protocol_audit::{}::after_{hi}", proto.name),
                    logic: logic.to_owned(),
                    declarations: h_decls,
                    hypotheses: assert_hyps,
                    conclusion: "true".to_owned(),
                    allow_vacuous: false,
                };
                let goal_key = ProofGoalKey {
                    owner_def: proto_slice.owner_def.clone(),
                    program_point: format!("after_{hi}"),
                    obligation_kind: "protocol_audit_after".to_owned(),
                    path_id: ah.callee.clone(),
                    exit_phase: "protocol-audit".to_owned(),
                };
                let (res, origin) = check_vc_with_cache(
                    &vc,
                    &goal_key,
                    proto_slice.dependency_slice_fp,
                    pw,
                    solver,
                    false,
                    cache,
                    Some(stats),
                );
                smt_checks += 1;
                if origin == ProofOrigin::Replayed {
                    smt_replayed += 1;
                }
                if res.vacuity == VacuityStatus::Vacuous || res.error.is_some() {
                    let fkind = res.failure_kind();
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "`#protocol {}` `after {}` assertions are unsatisfiable / contradictory",
                            proto.name, ah.callee
                        )
                    });
                    audit_err = Some((ObligationStatus::Failed, fkind, reason));
                    break;
                }
            }
        }

        // 2. Audit `proto.ensures`: postconditions must be well-typed and jointly satisfiable.
        if audit_err.is_none() && !machine.ensures.is_empty() {
            let mut ens_hyps = Vec::new();
            let mut post_decls = audit_env.declared.clone();
            for e in &machine.ensures {
                let mut ctx = FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir,
                    extra: &base_env,
                    contrib_deltas: None,
                    declared: &mut post_decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                match ctx.lower_and_emit(e) {
                    Ok(s) => ens_hyps.push(s),
                    Err(err) => {
                        {
                            let (st, msg) = expr_err_to_status(err);
                            audit_err = Some((st, FailureKind::SpecOrInputError, msg));
                        }
                        break;
                    }
                }
            }
            for (k, s) in post_decls {
                let d = format!("(declare-const {k} {s})");
                if !decls.contains(&d) {
                    decls.push(d);
                }
            }
            if audit_err.is_none() {
                let uses_quant = ens_hyps
                    .iter()
                    .any(|h| h.contains("(forall ") || h.contains("(exists "));
                let uses_seq = ens_hyps.iter().any(|h| h.contains("seq."))
                    || decls.iter().any(|d| d.contains("(Seq Int)"));
                let logic = if uses_quant {
                    "ALL"
                } else if uses_seq {
                    "QF_SLIA"
                } else {
                    "QF_LIA"
                };
                let vc = SmtVc {
                    name: format!("protocol_audit::{}::ensures_sat", proto.name),
                    logic: logic.to_owned(),
                    declarations: decls.clone(),
                    hypotheses: ens_hyps,
                    conclusion: "true".to_owned(),
                    allow_vacuous: false,
                };
                let goal_key = ProofGoalKey {
                    owner_def: proto_slice.owner_def.clone(),
                    program_point: "ensures".to_owned(),
                    obligation_kind: "protocol_audit_ensures".to_owned(),
                    path_id: "root".to_owned(),
                    exit_phase: "protocol-audit".to_owned(),
                };
                let (res, origin) = check_vc_with_cache(
                    &vc,
                    &goal_key,
                    proto_slice.dependency_slice_fp,
                    pw,
                    solver,
                    false,
                    cache,
                    Some(stats),
                );
                smt_checks += 1;
                if origin == ProofOrigin::Replayed {
                    smt_replayed += 1;
                }
                if res.vacuity == VacuityStatus::Vacuous
                    || res.conclusion == SatStatus::Sat
                    || res.error.is_some()
                {
                    let fkind = res.failure_kind();
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "`#protocol {}` `ensures` clauses are unsatisfiable (vacuous/false)",
                            proto.name
                        )
                    });
                    audit_err = Some((ObligationStatus::Failed, fkind, reason));
                }
            }
        }

        // 3. Audit `proto.ensures_cancel`: cancel postconditions must also be well-typed and
        //    name-resolved (no unresolved names or unknown types!).
        if audit_err.is_none() && !machine.ensures_cancel.is_empty() {
            let mut cancel_decls = audit_env.declared.clone();
            for e in &machine.ensures_cancel {
                let mut ctx = FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir,
                    extra: &base_env,
                    contrib_deltas: None,
                    declared: &mut cancel_decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: false,
                };
                if let Err(err) = ctx.lower_and_emit(e) {
                    {
                        let (st, msg) = expr_err_to_status(err);
                        audit_err = Some((st, FailureKind::SpecOrInputError, msg));
                    }
                    break;
                }
            }
        }

        let ob = format!("protocol::{}", proto.name);
        let proto_goal_key = ProofGoalKey {
            owner_def: proto_slice.owner_def.clone(),
            program_point: "protocol".to_owned(),
            obligation_kind: "protocol_audit".to_owned(),
            path_id: "summary".to_owned(),
            exit_phase: "protocol-audit".to_owned(),
        };
        if let Some((status, kind, reason)) = audit_err {
            ledger.record_obligation(ob.clone(), "protocol-audit", status, reason.clone(), None);
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(proto.name.clone()),
                clause: Some(ob),
                path_id: Some(proto_goal_key.path_id.clone()),
                phase: "protocol-audit".to_owned(),
                kind,
                reason,
                counterexample: None,
            });
            observed_goals.push(ObservedProofGoal {
                owner_def: proto_slice.owner_def.clone(),
                goal_key: proto_goal_key,
                contract_fp: proto_slice.contract_fp,
                result_fp: goal_result_fp(status, false, 0),
                dependency_slice_fp: proto_slice.dependency_slice_fp,
                deps: proto_slice.deps,
                status,
                origin: if status == ObligationStatus::Failed {
                    ProofOrigin::Fresh
                } else {
                    ProofOrigin::Uncovered
                },
            });
        } else {
            checked += 1;
            let origin = if smt_checks > 0 && smt_replayed == smt_checks {
                ProofOrigin::Replayed
            } else {
                ProofOrigin::Fresh
            };
            ledger.record_obligation(
                ob.clone(),
                "protocol-audit",
                ObligationStatus::ProvedKernel,
                format!(
                    "audited {} observer(s) & {} postcondition(s) for typed SAT consistency",
                    machine.after_handlers.len(),
                    machine.ensures.len()
                ),
                None,
            );
            ledger.kernel_checked_lemmas.push(ProofRecord {
                obligation: ob,
                engine: "protocol-auditor".to_owned(),
                steps: proto.clauses.len(),
                vacuity_checked: true,
                proof_object_checked: true,
                origin,
            });
            observed_goals.push(ObservedProofGoal {
                owner_def: proto_slice.owner_def.clone(),
                goal_key: proto_goal_key,
                contract_fp: proto_slice.contract_fp,
                result_fp: goal_result_fp(
                    ObligationStatus::ProvedKernel,
                    true,
                    proto.clauses.len(),
                ),
                dependency_slice_fp: proto_slice.dependency_slice_fp,
                deps: proto_slice.deps,
                status: ObligationStatus::ProvedKernel,
                origin,
            });
        }
    }
    checked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p0_4_domain_stability_rejects_other_object_same_leaf_field_and_cross_domain() {
        let mut read = BTreeSet::new();
        read.insert("@r0.catalog.items".to_owned());
        let mut writes = BTreeSet::new();
        writes.insert("@r0.catalog.items".to_owned());

        let fp_other = DomainReadFootprint {
            function: "worker".to_owned(),
            read_scopes: read.clone(),
            has_suspend_point: true,
            explicit_stable_clauses: vec!["other.items".to_owned()],
        };
        assert!(
            check_domain_stability(&fp_other, &writes).is_err(),
            "`stable other.items` MUST NOT cover `@r0.catalog.items`!"
        );

        let fp_cross_dom = DomainReadFootprint {
            function: "worker".to_owned(),
            read_scopes: read.clone(),
            has_suspend_point: true,
            explicit_stable_clauses: vec!["@r1.catalog.items".to_owned()],
        };
        assert!(
            check_domain_stability(&fp_cross_dom, &writes).is_err(),
            "`stable @r1.catalog.items` MUST NOT cover `@r0.catalog.items`!"
        );

        let fp_exact = DomainReadFootprint {
            function: "worker".to_owned(),
            read_scopes: read,
            has_suspend_point: true,
            explicit_stable_clauses: vec!["catalog.items".to_owned()],
        };
        assert!(check_domain_stability(&fp_exact, &writes).is_ok());

        let mut bare_read = BTreeSet::new();
        bare_read.insert("@r0.items".to_owned());
        let mut bare_writes = BTreeSet::new();
        bare_writes.insert("@r0.items".to_owned());
        let fp_bare_other = DomainReadFootprint {
            function: "worker".to_owned(),
            read_scopes: bare_read.clone(),
            has_suspend_point: true,
            explicit_stable_clauses: vec!["other.items".to_owned()],
        };
        assert!(
            check_domain_stability(&fp_bare_other, &bare_writes).is_err(),
            "`stable other.items` MUST NOT cover bare `@r0.items`!"
        );
        let fp_bare_ok = DomainReadFootprint {
            function: "worker".to_owned(),
            read_scopes: bare_read,
            has_suspend_point: true,
            explicit_stable_clauses: vec!["items".to_owned()],
        };
        assert!(check_domain_stability(&fp_bare_ok, &bare_writes).is_ok());
    }

    #[test]
    fn p0_8_extract_domain_read_footprint_uses_real_ir_regions() {
        use zil_base::{FileId, Span};
        use zil_ir::body::{
            AdtDef, AdtKind, Block, Body, FieldDef, FieldRef, FnRole, FnSig, GenericArgs,
            Instruction, Local, LocalDecl, Module as IrModule, Mutability, ParamEnv, Place,
            PlaceRoot, Projection, Region, ResumeMode, Rvalue, ScopeAddr, TyKind, TyTable,
            VariantDef, VariantIdx,
        };

        let mut tys = TyTable::new();
        let ty_i64 = tys.intern(TyKind::Int(zil_ir::body::IntTy::I64));
        let ty_unit = tys.intern(TyKind::Unit);
        let empty_args = tys.intern_args(GenericArgs {
            tys: Vec::new(),
            regions: Vec::new(),
        });
        let adt_id = tys.add_adt(AdtDef {
            name: "Catalog".to_owned(),
            kind: AdtKind::Record,
            type_params: 0,
            region_params: 0,
            variants: vec![VariantDef {
                name: "Catalog".to_owned(),
                fields: vec![FieldDef {
                    name: "items".to_owned(),
                    ty: ty_i64,
                }],
            }],
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
        });
        let ty_cat = tys.intern(TyKind::Adt {
            adt: adt_id,
            args: empty_args,
        });
        let ty_scope_r0 = tys.intern(TyKind::ScopePtr {
            region: Region::Param(0),
            addr: ScopeAddr::Native,
            pointee: ty_cat,
        });
        let ty_scope_r1 = tys.intern(TyKind::ScopePtr {
            region: Region::Param(1),
            addr: ScopeAddr::Native,
            pointee: ty_cat,
        });
        let ty_ref_i64 = tys.intern(TyKind::Ref {
            region: Region::Param(0),
            mutability: Mutability::Shared,
            pointee: ty_i64,
        });

        let dummy_span = Span::new(FileId(0), 0, 0);
        let func = Function {
            name: "cross_region_reader".to_owned(),
            sig: FnSig {
                params: vec![ty_scope_r0, ty_scope_r1],
                result: ty_unit,
                type_params: 0,
                region_params: 2,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body: Body {
                param_count: 2,
                locals: vec![
                    LocalDecl {
                        ty: ty_scope_r0,
                        name: Some("cat_a".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_scope_r1,
                        name: Some("cat_b".to_owned()),
                    },
                    LocalDecl {
                        ty: ty_ref_i64,
                        name: None,
                    },
                    LocalDecl {
                        ty: ty_ref_i64,
                        name: None,
                    },
                ],
                captures: Vec::new(),
                closure: None,
                result: ty_unit,
                param_env: ParamEnv::default(),
                drop_flags: Vec::new(),
                blocks: vec![Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(2)),
                                value: Rvalue::Ref {
                                    region: Region::Param(0),
                                    mutability: Mutability::Shared,
                                    place: Place {
                                        root: PlaceRoot::Local(Local(0)),
                                        projections: vec![Projection::Field(FieldRef {
                                            adt: adt_id,
                                            variant: VariantIdx(0),
                                            field: FieldIdx(0),
                                            args: empty_args,
                                        })],
                                    },
                                },
                            },
                            span: dummy_span,
                        },
                        Instruction {
                            kind: InstructionKind::Assign {
                                dest: Place::local(Local(3)),
                                value: Rvalue::Ref {
                                    region: Region::Param(1),
                                    mutability: Mutability::Shared,
                                    place: Place {
                                        root: PlaceRoot::Local(Local(1)),
                                        projections: vec![Projection::Field(FieldRef {
                                            adt: adt_id,
                                            variant: VariantIdx(0),
                                            field: FieldIdx(0),
                                            args: empty_args,
                                        })],
                                    },
                                },
                            },
                            span: dummy_span,
                        },
                    ],
                    terminator: Terminator::Return {
                        value: Operand::Const(zil_ir::body::ConstValue::Unit),
                    },
                    terminator_span: dummy_span,
                }],
            },
        };
        let ir = IrModule {
            tys,
            functions: vec![func.clone()],
            foreigns: Vec::new(),
            statics: Vec::new(),
            dyn_impls: Vec::new(),
        };
        let fp = extract_domain_read_footprint(&func, &ir, vec!["@r0.cat_b.items".to_owned()]);
        assert!(
            fp.read_scopes.contains("@r0.cat_a.items"),
            "expected `@r0.cat_a.items`, got {:?}",
            fp.read_scopes
        );
        assert!(
            fp.read_scopes.contains("@r1.cat_b.items"),
            "expected `@r1.cat_b.items` (NOT collapsed to `@r0`!), got {:?}",
            fp.read_scopes
        );

        let mut writes = BTreeSet::new();
        writes.insert("@r1.cat_b.items".to_owned());
        let mut fp_susp = fp;
        fp_susp.has_suspend_point = true;
        assert!(
            check_domain_stability(&fp_susp, &writes).is_err(),
            "`stable @r0.cat_b.items` MUST NOT cover `@r1.cat_b.items`!"
        );
        fp_susp.explicit_stable_clauses = vec!["@r1.cat_b.items".to_owned()];
        assert!(
            check_domain_stability(&fp_susp, &writes).is_ok(),
            "`stable @r1.cat_b.items` must cover `@r1.cat_b.items`"
        );
    }
}
