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
    if let PlaceRoot::Capture(cidx) = place.root {
        let cap_ty = *func.body.captures.get(cidx as usize)?;
        let fi = first_field_proj(place)?;
        let TyKind::ScopePtr { region, .. } = ir.tys.get(cap_ty)? else {
            return None;
        };
        let reg = format_ir_region(*region);
        let fname = field_name_for_adt_idx(ir, cap_ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
        let adt_name = peel_adt_id(&ir.tys, cap_ty).map(|id| ir.tys.adt(id).name.clone());
        return Some((reg, format!("cap{cidx}"), adt_name, fname));
    }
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

// ============================================================================
// Part 3: Closed-Host `stable O` Yield-Boundary Verification & Mutual-Induction SCC
// ============================================================================

/// One `stable O` obligation registered on a function work-item for closed-host verification.
#[derive(Clone, Debug)]
pub(crate) struct ClosedHostStableInput {
    pub fn_idx: usize,
    pub block_id: usize,
    pub stable_idx: usize,
    pub expr: FormalExpr,
    pub scope_label: String,
    pub requires: Vec<FormalExpr>,
    pub yield_pre_failed: bool,
}

/// Summary of closed-host `stable O` verification across all `serial @w` / `go { ... }` hosts.
#[derive(Clone, Debug, Default)]
pub(crate) struct ClosedHostStableReport {
    /// `(fn_idx, block_id, stable_idx)` obligations completely discharged by closed-host proof.
    pub proved_stables: BTreeSet<(usize, usize, usize)>,
    /// `(fn_idx, block_id, stable_idx, scope_label, reason)` obligations refuted in a closed host.
    pub failed_stables: Vec<(usize, usize, usize, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StableSubKind {
    WholeField,
    VecIndexConst(String),
    VecLen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StableTarget {
    AdtField {
        adt_id: zil_ir::body::AdtId,
        field_idx: FieldIdx,
        sub: StableSubKind,
    },
    DirectVec {
        sub: StableSubKind,
    },
    Cell,
    Opaque,
}

#[derive(Clone, Debug)]
struct SpawnedTask {
    #[allow(dead_code)]
    entry_fi: usize,
    reachable_fns: BTreeSet<usize>,
}

#[derive(Clone, Debug)]
struct ClosedHost {
    host_fi: usize,
    tasks: Vec<SpawnedTask>,
}

/// Discovers closed concurrent hosts (`GoSpawn` sites) and each spawned task's transitive
/// direct-call closure in `ir`.
fn discover_closed_hosts(ir: &IrModule) -> Vec<ClosedHost> {
    let mut closure_to_fn: BTreeMap<zil_ir::body::ClosureId, usize> = BTreeMap::new();
    for (fi, f) in ir.functions.iter().enumerate() {
        if let Some(cid) = f.body.closure {
            closure_to_fn.insert(cid, fi);
        }
    }

    let mut hosts = Vec::new();
    for (host_fi, host_fn) in ir.functions.iter().enumerate() {
        if host_fn.name.starts_with("std.") {
            continue;
        }
        let mut spawned_entries: Vec<usize> = Vec::new();
        for blk in &host_fn.body.blocks {
            if let Terminator::Call {
                callee: Callee::Intrinsic(zil_ir::body::IntrinsicOp::GoSpawn),
                args,
                ..
            } = &blk.terminator
                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(1)
                && let PlaceRoot::Local(cloc) = p.root
                && let Some(ld) = host_fn.body.locals.get(cloc.index())
                && let Some(TyKind::Closure { def, .. }) = ir.tys.get(ld.ty)
                && let Some(&cfi) = closure_to_fn.get(def)
            {
                spawned_entries.push(cfi);
            }
        }
        if spawned_entries.is_empty() {
            continue;
        }
        let mut tasks = Vec::with_capacity(spawned_entries.len());
        for entry_fi in spawned_entries {
            let mut reachable_fns = BTreeSet::new();
            let mut work = VecDeque::new();
            reachable_fns.insert(entry_fi);
            work.push_back(entry_fi);
            while let Some(fi) = work.pop_front() {
                let Some(f) = ir.functions.get(fi) else {
                    continue;
                };
                for blk in &f.body.blocks {
                    if let Terminator::Call {
                        callee: Callee::Direct(sub_fid),
                        ..
                    } = &blk.terminator
                    {
                        let sidx = sub_fid.index();
                        if let Some(sf) = ir.functions.get(sidx)
                            && !sf.name.starts_with("std.")
                            && reachable_fns.insert(sidx)
                        {
                            work.push_back(sidx);
                        }
                    }
                }
            }
            tasks.push(SpawnedTask {
                entry_fi,
                reachable_fns,
            });
        }
        hosts.push(ClosedHost { host_fi, tasks });
    }
    hosts
}

fn find_field_idx_on_adt(
    ir: &IrModule,
    adt_id: zil_ir::body::AdtId,
    field_name: &str,
) -> Option<FieldIdx> {
    ir.tys
        .adt(adt_id)
        .variants
        .first()?
        .fields
        .iter()
        .position(|f| f.name == field_name)
        .map(|i| FieldIdx(i as u32))
}

fn unwrap_stable_sub(expr: &FormalExpr) -> (&FormalExpr, StableSubKind) {
    match expr {
        FormalExpr::Index { base, index } => {
            if let FormalExpr::Int(k) = index.as_ref() {
                (base.as_ref(), StableSubKind::VecIndexConst(k.to_string()))
            } else {
                (base.as_ref(), StableSubKind::VecIndexConst("0".to_owned()))
            }
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if method == "len" && args.is_empty() => (receiver.as_ref(), StableSubKind::VecLen),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => unwrap_stable_sub(inner),
        other => (other, StableSubKind::WholeField),
    }
}

fn resolve_stable_target(owner_fn: &Function, ir: &IrModule, expr: &FormalExpr) -> StableTarget {
    let (core, sub) = unwrap_stable_sub(expr);
    match core {
        FormalExpr::Field { base, name: fname } => {
            let base_name = match base.as_ref() {
                FormalExpr::Ident(s) => Some(s.as_str()),
                FormalExpr::Deref(inner) => match inner.as_ref() {
                    FormalExpr::Ident(s) => Some(s.as_str()),
                    _ => None,
                },
                _ => None,
            };
            if let Some(bname) = base_name {
                // 1. Parameter/local lookup on `owner_fn`.
                if let Some(ld) = owner_fn
                    .body
                    .locals
                    .iter()
                    .find(|l| l.name.as_deref() == Some(bname))
                    && let Some(adt_id) = peel_adt_id(&ir.tys, ld.ty)
                    && let Some(fi) = find_field_idx_on_adt(ir, adt_id, fname)
                {
                    return StableTarget::AdtField {
                        adt_id,
                        field_idx: fi,
                        sub,
                    };
                }
                // 2. Type-level ADT scope `TypeName.field`.
                for i in 0..ir.tys.adt_count() {
                    let adt_id = zil_ir::body::AdtId(i as u32);
                    let adt = ir.tys.adt(adt_id);
                    let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                    if (adt.name == bname || short == bname)
                        && let Some(fi) = find_field_idx_on_adt(ir, adt_id, fname)
                    {
                        return StableTarget::AdtField {
                            adt_id,
                            field_idx: fi,
                            sub,
                        };
                    }
                }
            }
            StableTarget::Opaque
        }
        FormalExpr::Ident(bname) => {
            if let Some(ld) = owner_fn
                .body
                .locals
                .iter()
                .find(|l| l.name.as_deref() == Some(bname.as_str()))
            {
                if crate::verify::cell_inner_ty_info(&ir.tys, ld.ty).is_some() {
                    return StableTarget::Cell;
                }
                let inner_ty = match ir.tys.get(ld.ty) {
                    Some(TyKind::ScopePtr { pointee, .. } | TyKind::Ref { pointee, .. }) => {
                        *pointee
                    }
                    _ => ld.ty,
                };
                if matches!(
                    ir.tys.get(inner_ty),
                    Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                ) {
                    return StableTarget::DirectVec { sub };
                }
            }
            StableTarget::Opaque
        }
        _ => StableTarget::Opaque,
    }
}

fn is_vec_ty(ir: &IrModule, ty: zil_ir::body::TyId) -> bool {
    let inner = match ir.tys.get(ty) {
        Some(TyKind::ScopePtr { pointee, .. } | TyKind::Ref { pointee, .. }) => *pointee,
        _ => ty,
    };
    matches!(
        ir.tys.get(inner),
        Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
    )
}

/// Initializes a `SymEnv` for a peer function `pf` including synthetic locals for `pf.body.captures`
/// (at indices `pf.body.locals.len() + cidx`) so inline `go { s.v = 9; yield_now(); }` closures
/// are executed identically to named functions!
fn init_peer_env_with_captures(pf: &Function, ir: &IrModule, pw: u32) -> (SymEnv, usize) {
    let mut env = SymEnv::from_function_with_width(pf, ir, pw);
    let cap_base = pf.body.locals.len();
    for (ci, &cap_ty) in pf.body.captures.iter().enumerate() {
        let vloc = Local::from_index(cap_base + ci);
        let cname = format!("cap{ci}");
        if matches!(ir.tys.get(cap_ty), Some(TyKind::ScopePtr { .. })) {
            env.local_is_scope_ptr.insert(vloc);
        }
        if let Some(adt_id) = peel_adt_id(&ir.tys, cap_ty) {
            env.local_adt.insert(vloc, adt_id);
            let adt = ir.tys.adt(adt_id);
            if let Some(var) = adt.variants.first() {
                for (fi, fdef) in var.fields.iter().enumerate() {
                    let fidx = FieldIdx(fi as u32);
                    let fsort = crate::verify::smt_sort_for_ir_ty(&ir.tys, fdef.ty);
                    let fsym = env.alloc_sym(fsort, format!("{cname}_{}", fdef.name));
                    if let Some(TyKind::Int(ity)) = ir.tys.get(fdef.ty) {
                        env.field_int_ty.insert((vloc, fidx), *ity);
                        env.sym_bounds
                            .insert(fsym.clone(), crate::verify::int_ty_bounds(*ity, pw));
                    }
                    env.field_expr.insert((vloc, fidx), fsym);
                }
            }
        } else if is_vec_ty(ir, cap_ty) {
            let sym = env.alloc_sym("(Seq Int)", format!("{cname}_seq"));
            env.local_is_seq.insert(vloc);
            env.local_expr.insert(vloc, sym);
        } else if let Some((sort, ity_opt, fty_opt)) =
            crate::verify::cell_inner_ty_info(&ir.tys, cap_ty)
        {
            let sym = env.alloc_sym(sort, format!("{cname}_cell"));
            if let Some(ity) = ity_opt {
                env.cell_inner_int_ty.insert((vloc, None), ity);
                env.sym_bounds
                    .insert(sym.clone(), crate::verify::int_ty_bounds(ity, pw));
            }
            if let Some(fty) = fty_opt {
                env.cell_inner_float_ty.insert((vloc, None), fty);
            }
            env.cell_val.insert((vloc, None), sym);
            env.cell_inner_sort.insert((vloc, None), sort.to_owned());
        } else {
            let sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, cap_ty);
            let sym = env.alloc_sym(sort, cname);
            env.local_expr.insert(vloc, sym);
        }
    }
    (env, cap_base)
}

fn rewrite_capture_place(place: &Place, cap_base: usize) -> Place {
    match place.root {
        PlaceRoot::Capture(cidx) => Place {
            root: PlaceRoot::Local(Local::from_index(cap_base + cidx as usize)),
            projections: place.projections.clone(),
        },
        PlaceRoot::Local(_) => place.clone(),
    }
}

fn rewrite_capture_operand(op: &Operand, cap_base: usize) -> Operand {
    match op {
        Operand::Copy(p) => Operand::Copy(rewrite_capture_place(p, cap_base)),
        Operand::Move(p) => Operand::Move(rewrite_capture_place(p, cap_base)),
        Operand::Const(c) => Operand::Const(*c),
        Operand::Pooled(c) => Operand::Pooled(*c),
    }
}

fn rewrite_capture_rvalue(rv: &Rvalue, cap_base: usize) -> Rvalue {
    match rv {
        Rvalue::Use(op) => Rvalue::Use(rewrite_capture_operand(op, cap_base)),
        Rvalue::Ref {
            region,
            mutability,
            place,
        } => Rvalue::Ref {
            region: *region,
            mutability: *mutability,
            place: rewrite_capture_place(place, cap_base),
        },
        Rvalue::AddrOf { write, place } => Rvalue::AddrOf {
            write: *write,
            place: rewrite_capture_place(place, cap_base),
        },
        Rvalue::Unary { op, operand } => Rvalue::Unary {
            op: *op,
            operand: rewrite_capture_operand(operand, cap_base),
        },
        Rvalue::Binary { op, lhs, rhs } => Rvalue::Binary {
            op: *op,
            lhs: rewrite_capture_operand(lhs, cap_base),
            rhs: rewrite_capture_operand(rhs, cap_base),
        },
        Rvalue::Convert { operand, to } => Rvalue::Convert {
            operand: rewrite_capture_operand(operand, cap_base),
            to: *to,
        },
        Rvalue::Len(p) => Rvalue::Len(rewrite_capture_place(p, cap_base)),
        Rvalue::Discriminant(p) => Rvalue::Discriminant(rewrite_capture_place(p, cap_base)),
        other => other.clone(),
    }
}

/// One yield-free atomic segment outcome of a peer function:
/// starts either at function entry OR right after a suspension point, and ends either at a
/// suspension point (yield boundary!) OR at function `Return`.
struct PeerSegmentOutcome {
    peer_fn_name: String,
    end_label: String,
    pre_env: SymEnv,
    post_env: SymEnv,
    facts: Vec<String>,
    /// ADT fields read in branch conditions (`Switch`/`Assert`) along this segment (for SCC deps).
    branch_read_adt_fields: BTreeSet<(zil_ir::body::AdtId, FieldIdx)>,
    /// True if this segment invoked an opaque callback (`DynSlot`/`Indirect`/`Foreign`/`Closure`)
    /// passing a `ScopePtr` / `&mut` / `Cell` matching a specific ADT (or `None` for any).
    opaque_callback_adts: BTreeSet<Option<zil_ir::body::AdtId>>,
    /// True if this segment ran any opaque callback with a mutable/Cell/Vec argument.
    opaque_callback_any_vec_or_cell: bool,
}

fn callee_suspends(callee: &Callee, may_suspend_fns: &BTreeSet<usize>) -> bool {
    match callee {
        Callee::Intrinsic(
            zil_ir::body::IntrinsicOp::YieldNow
            | zil_ir::body::IntrinsicOp::TaskScopeWait
            | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
            | zil_ir::body::IntrinsicOp::TaskWait
            | zil_ir::body::IntrinsicOp::TaskCancel
            | zil_ir::body::IntrinsicOp::SelectRace
            | zil_ir::body::IntrinsicOp::TryJoin
            | zil_ir::body::IntrinsicOp::AsyncBlocking
            | zil_ir::body::IntrinsicOp::AsyncSleepUntil
            | zil_ir::body::IntrinsicOp::AsyncWaitI32
            | zil_ir::body::IntrinsicOp::AsyncWaitI64
            | zil_ir::body::IntrinsicOp::AsyncWaitTaskScope
            | zil_ir::body::IntrinsicOp::AsyncIoWait,
        ) => true,
        Callee::Direct(fid) => may_suspend_fns.contains(&fid.index()),
        _ => false,
    }
}

/// Extracts EVERY yield-to-yield atomic segment of `pf`, stopping at every suspension point
/// (never hiding `1 -> 9; yield_now(); 9 -> 1` behind start==end!).
fn extract_yield_segments(
    pf: &Function,
    ir: &IrModule,
    may_suspend_fns: &BTreeSet<usize>,
    pw: u32,
) -> Vec<PeerSegmentOutcome> {
    let mut start_points: Vec<(usize, usize)> = Vec::new();
    if !pf.body.blocks.is_empty() {
        start_points.push((0, 0));
    }
    for (bi, blk) in pf.body.blocks.iter().enumerate() {
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if inst.kind.effects().contains(Effect::Suspend) {
                start_points.push((bi, ii + 1));
            }
        }
        if let Terminator::Call { callee, target, .. } = &blk.terminator
            && (blk.terminator.effects().contains(Effect::Suspend)
                || callee_suspends(callee, may_suspend_fns))
        {
            start_points.push((target.index(), 0));
        }
    }
    start_points.sort();
    start_points.dedup();

    let mut outcomes = Vec::new();
    for (s_bb, s_ii) in start_points {
        let (init_env, cap_base) = init_peer_env_with_captures(pf, ir, pw);
        let pre_env = init_env.clone();

        #[derive(Clone)]
        struct SegFrame {
            bi: usize,
            start_ii: usize,
            env: SymEnv,
            facts: Vec<String>,
            visited: BTreeSet<usize>,
            local_read_adt_fields: BTreeMap<Local, BTreeSet<(zil_ir::body::AdtId, FieldIdx)>>,
            branch_read_adt_fields: BTreeSet<(zil_ir::body::AdtId, FieldIdx)>,
            opaque_callback_adts: BTreeSet<Option<zil_ir::body::AdtId>>,
            opaque_callback_any_vec_or_cell: bool,
        }

        let mut stack = vec![SegFrame {
            bi: s_bb,
            start_ii: s_ii,
            env: init_env,
            facts: Vec::new(),
            visited: BTreeSet::new(),
            local_read_adt_fields: BTreeMap::new(),
            branch_read_adt_fields: BTreeSet::new(),
            opaque_callback_adts: BTreeSet::new(),
            opaque_callback_any_vec_or_cell: false,
        }];
        let mut steps = 0usize;
        while let Some(mut fr) = stack.pop() {
            steps += 1;
            if steps > 64 || fr.bi >= pf.body.blocks.len() {
                continue;
            }
            if fr.start_ii == 0 && !fr.visited.insert(fr.bi) {
                // Back-edge inside yield-free loop: emit segment snapshot at loop boundary.
                outcomes.push(PeerSegmentOutcome {
                    peer_fn_name: pf.name.clone(),
                    end_label: format!("seg_bb{s_bb}_i{s_ii}_to_loop_bb{}", fr.bi),
                    pre_env: pre_env.clone(),
                    post_env: fr.env,
                    facts: fr.facts,
                    branch_read_adt_fields: fr.branch_read_adt_fields,
                    opaque_callback_adts: fr.opaque_callback_adts,
                    opaque_callback_any_vec_or_cell: fr.opaque_callback_any_vec_or_cell,
                });
                continue;
            }
            let blk = &pf.body.blocks[fr.bi];
            let mut hit_inst_suspend = false;
            for (ii, inst) in blk.instructions.iter().enumerate().skip(fr.start_ii) {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
                        let d_rw = rewrite_capture_place(dest, cap_base);
                        let v_rw = rewrite_capture_rvalue(value, cap_base);
                        // Track which ADT fields flow into `dest` local (for branch-dep detection).
                        if let Some(dl) = d_rw.as_local() {
                            let mut deps = BTreeSet::new();
                            let mut collect_op = |op: &Operand| {
                                if let Operand::Copy(p) | Operand::Move(p) = op
                                    && let PlaceRoot::Local(bl) = p.root
                                {
                                    let root =
                                        fr.env.ref_alias.get(&bl).map(|(r, _)| *r).unwrap_or(bl);
                                    if let Some(fi) = first_field_proj(p)
                                        && let Some(&adt_id) = fr.env.local_adt.get(&root)
                                    {
                                        deps.insert((adt_id, fi));
                                    } else if let Some(prev) = fr.local_read_adt_fields.get(&bl) {
                                        deps.extend(prev.iter().copied());
                                    }
                                }
                            };
                            match &v_rw {
                                Rvalue::Use(op)
                                | Rvalue::Unary { operand: op, .. }
                                | Rvalue::Convert { operand: op, .. } => collect_op(op),
                                Rvalue::Binary { lhs, rhs, .. } => {
                                    collect_op(lhs);
                                    collect_op(rhs);
                                }
                                _ => {}
                            }
                            if !deps.is_empty() {
                                fr.local_read_adt_fields.insert(dl, deps);
                            }
                        }
                        if let Some((_tag, guard)) =
                            fr.env.rvalue_normal_guard(&d_rw, &v_rw, pf, ir)
                        {
                            fr.facts.push(guard);
                        }
                        fr.env.step_assign_with_ir(&d_rw, &v_rw, Some(ir));
                        fr.facts.extend(std::mem::take(&mut fr.env.pending_facts));
                    }
                    InstructionKind::Replace { place, value, old } => {
                        let p_rw = rewrite_capture_place(place, cap_base);
                        let v_rw = rewrite_capture_operand(value, cap_base);
                        fr.env.step_replace(&p_rw, &v_rw, *old);
                        fr.facts.extend(std::mem::take(&mut fr.env.pending_facts));
                    }
                    InstructionKind::Swap { left, right } => {
                        let l_rw = rewrite_capture_place(left, cap_base);
                        let r_rw = rewrite_capture_place(right, cap_base);
                        fr.env.step_swap(&l_rw, &r_rw);
                        fr.facts.extend(std::mem::take(&mut fr.env.pending_facts));
                    }
                    _ => {}
                }
                if inst.kind.effects().contains(Effect::Suspend) {
                    outcomes.push(PeerSegmentOutcome {
                        peer_fn_name: pf.name.clone(),
                        end_label: format!("seg_bb{s_bb}_i{s_ii}_yield_bb{}_i{ii}", fr.bi),
                        pre_env: pre_env.clone(),
                        post_env: fr.env.clone(),
                        facts: fr.facts.clone(),
                        branch_read_adt_fields: fr.branch_read_adt_fields.clone(),
                        opaque_callback_adts: fr.opaque_callback_adts.clone(),
                        opaque_callback_any_vec_or_cell: fr.opaque_callback_any_vec_or_cell,
                    });
                    hit_inst_suspend = true;
                    break;
                }
            }
            if hit_inst_suspend {
                continue;
            }
            match &blk.terminator {
                Terminator::Return { .. } => {
                    outcomes.push(PeerSegmentOutcome {
                        peer_fn_name: pf.name.clone(),
                        end_label: format!("seg_bb{s_bb}_i{s_ii}_ret_bb{}", fr.bi),
                        pre_env: pre_env.clone(),
                        post_env: fr.env,
                        facts: fr.facts,
                        branch_read_adt_fields: fr.branch_read_adt_fields,
                        opaque_callback_adts: fr.opaque_callback_adts,
                        opaque_callback_any_vec_or_cell: fr.opaque_callback_any_vec_or_cell,
                    });
                }
                Terminator::Goto { target } => {
                    fr.bi = target.index();
                    fr.start_ii = 0;
                    stack.push(fr);
                }
                Terminator::Assert {
                    cond,
                    expected,
                    target,
                    ..
                } => {
                    let c_rw = rewrite_capture_operand(cond, cap_base);
                    if let Operand::Copy(p) | Operand::Move(p) = &c_rw
                        && let Some(cl) = p.as_local()
                        && let Some(deps) = fr.local_read_adt_fields.get(&cl)
                    {
                        fr.branch_read_adt_fields.extend(deps.iter().copied());
                    }
                    let c_smt = fr.env.operand_smt(&c_rw);
                    fr.facts.push(if *expected {
                        c_smt
                    } else {
                        format!("(not {c_smt})")
                    });
                    fr.bi = target.index();
                    fr.start_ii = 0;
                    stack.push(fr);
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_rw = rewrite_capture_operand(discr, cap_base);
                    if let Operand::Copy(p) | Operand::Move(p) = &d_rw
                        && let Some(dl) = p.as_local()
                        && let Some(deps) = fr.local_read_adt_fields.get(&dl)
                    {
                        fr.branch_read_adt_fields.extend(deps.iter().copied());
                    }
                    let d_smt = fr.env.operand_smt(&d_rw);
                    let is_bool = fr.env.is_bool_operand(&d_rw);
                    for (val, tgt) in arms {
                        let mut bfr = fr.clone();
                        if is_bool {
                            bfr.facts.push(if *val != 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            bfr.facts.push(format!("(= {d_smt} {val})"));
                        }
                        bfr.bi = tgt.index();
                        bfr.start_ii = 0;
                        stack.push(bfr);
                    }
                    let mut efr = fr;
                    for (val, _) in arms {
                        if is_bool {
                            efr.facts.push(if *val == 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            efr.facts.push(format!("(not (= {d_smt} {val}))"));
                        }
                    }
                    efr.bi = otherwise.index();
                    efr.start_ii = 0;
                    stack.push(efr);
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    let args_rw: Vec<Operand> = args
                        .iter()
                        .map(|a| rewrite_capture_operand(a, cap_base))
                        .collect();
                    let dest_rw = rewrite_capture_place(dest, cap_base);
                    let is_opaque_cb = matches!(
                        callee,
                        Callee::DynSlot { .. }
                            | Callee::Indirect(_)
                            | Callee::Foreign(_)
                            | Callee::Closure { .. }
                    );
                    let is_susp = blk.terminator.effects().contains(Effect::Suspend)
                        || callee_suspends(callee, may_suspend_fns);
                    if is_susp {
                        // Emit segment outcome RIGHT AT the suspension boundary!
                        outcomes.push(PeerSegmentOutcome {
                            peer_fn_name: pf.name.clone(),
                            end_label: format!("seg_bb{s_bb}_i{s_ii}_yield_bb{}", fr.bi),
                            pre_env: pre_env.clone(),
                            post_env: fr.env.clone(),
                            facts: fr.facts.clone(),
                            branch_read_adt_fields: fr.branch_read_adt_fields.clone(),
                            opaque_callback_adts: fr.opaque_callback_adts.clone(),
                            opaque_callback_any_vec_or_cell: fr.opaque_callback_any_vec_or_cell,
                        });
                        if is_opaque_cb {
                            // A resumable opaque callback ALSO runs arbitrary callee code over its
                            // arguments/captures and MUST NOT silently bypass preservation!
                            let mut cb_adts = fr.opaque_callback_adts.clone();
                            let mut cb_vec_cell = fr.opaque_callback_any_vec_or_cell;
                            let mut any_arg_adt = false;
                            for a in &args_rw {
                                if let Operand::Copy(p) | Operand::Move(p) = a
                                    && let PlaceRoot::Local(al) = p.root
                                {
                                    let root =
                                        fr.env.ref_alias.get(&al).map(|(r, _)| *r).unwrap_or(al);
                                    if let Some(&adt_id) = fr.env.local_adt.get(&root) {
                                        cb_adts.insert(Some(adt_id));
                                        fr.env.havoc_all_fields_of(root);
                                        any_arg_adt = true;
                                    } else if fr.env.local_is_seq.contains(&root) {
                                        cb_vec_cell = true;
                                        fr.env.fresh_sym_for_local(root);
                                    } else if fr.env.cell_val.contains_key(&(root, None)) {
                                        cb_vec_cell = true;
                                        fr.env.havoc_cell_slot((root, None));
                                    }
                                }
                            }
                            if !any_arg_adt && !cb_vec_cell {
                                cb_adts.insert(None);
                                cb_vec_cell = true;
                            }
                            outcomes.push(PeerSegmentOutcome {
                                peer_fn_name: pf.name.clone(),
                                end_label: format!("seg_bb{s_bb}_i{s_ii}_opaque_cb_bb{}", fr.bi),
                                pre_env: pre_env.clone(),
                                post_env: fr.env,
                                facts: fr.facts,
                                branch_read_adt_fields: fr.branch_read_adt_fields,
                                opaque_callback_adts: cb_adts,
                                opaque_callback_any_vec_or_cell: cb_vec_cell,
                            });
                        }
                        continue;
                    }
                    match callee {
                        Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args_rw.first(), args_rw.get(1))
                                && let Some(slot) = fr.env.resolve_vec_slot(a0)
                                && let Some(cur_s) = fr.env.read_vec_slot(slot)
                            {
                                let val_s = fr.env.operand_smt(a1);
                                fr.env.write_vec_slot(
                                    slot,
                                    format!("(seq.++ {cur_s} (seq.unit {val_s}))"),
                                );
                            }
                        }
                        Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecTruncate) => {
                            if let (Some(a0), Some(a1)) = (args_rw.first(), args_rw.get(1))
                                && let Some(slot) = fr.env.resolve_vec_slot(a0)
                                && let Some(cur_s) = fr.env.read_vec_slot(slot)
                            {
                                let new_len = fr.env.operand_smt(a1);
                                let trunc_s = format!(
                                    "(ite (<= {new_len} 0) (as seq.empty (Seq Int)) (ite (< {new_len} (seq.len {cur_s})) (seq.extract {cur_s} 0 {new_len}) {cur_s}))"
                                );
                                fr.env.write_vec_slot(slot, trunc_s);
                            }
                        }
                        Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecPop) => {
                            if let Some(a0) = args_rw.first()
                                && let Some(slot) = fr.env.resolve_vec_slot(a0)
                            {
                                match slot {
                                    (r, Some(fi)) => {
                                        fr.env.havoc_field(r, fi);
                                    }
                                    (r, None) => {
                                        fr.env.fresh_sym_for_local(r);
                                    }
                                }
                            }
                        }
                        Callee::Intrinsic(op)
                            if fr.env.step_cell_intrinsic(*op, &args_rw, &dest_rw) => {}
                        Callee::Intrinsic(_) => {
                            if let Some(dl) = dest_rw.as_local() {
                                fr.env.fresh_sym_for_local(dl);
                            }
                        }
                        Callee::Direct(_) => {
                            // Direct callees in `peer_task.reachable_fns` have their own segments
                            // audited independently! Only fresh-havoc `dest` here.
                            if let Some(dl) = dest_rw.as_local() {
                                fr.env.fresh_sym_for_local(dl);
                            }
                        }
                        Callee::DynSlot { .. }
                        | Callee::Indirect(_)
                        | Callee::Foreign(_)
                        | Callee::Closure { .. } => {
                            // Opaque callback! Record which ADT / Vec / Cell arguments could be mutated
                            // and havoc ALL matching fields/slots!
                            let mut any_arg_adt = false;
                            for a in &args_rw {
                                if let Operand::Copy(p) | Operand::Move(p) = a
                                    && let PlaceRoot::Local(al) = p.root
                                {
                                    let root =
                                        fr.env.ref_alias.get(&al).map(|(r, _)| *r).unwrap_or(al);
                                    if let Some(&adt_id) = fr.env.local_adt.get(&root) {
                                        fr.opaque_callback_adts.insert(Some(adt_id));
                                        fr.env.havoc_all_fields_of(root);
                                        any_arg_adt = true;
                                    } else if fr.env.local_is_seq.contains(&root) {
                                        fr.opaque_callback_any_vec_or_cell = true;
                                        fr.env.fresh_sym_for_local(root);
                                    } else if fr.env.cell_val.contains_key(&(root, None)) {
                                        fr.opaque_callback_any_vec_or_cell = true;
                                        fr.env.havoc_cell_slot((root, None));
                                    }
                                }
                            }
                            if !any_arg_adt && !fr.opaque_callback_any_vec_or_cell {
                                // Closure/dyn callback without visible ADT args may capture arbitrary scope pointers!
                                fr.opaque_callback_adts.insert(None);
                                fr.opaque_callback_any_vec_or_cell = true;
                            }
                            if let Some(dl) = dest_rw.as_local() {
                                fr.env.fresh_sym_for_local(dl);
                            }
                        }
                    }
                    fr.bi = target.index();
                    fr.start_ii = 0;
                    stack.push(fr);
                }
                Terminator::Trap(_) | Terminator::Unreachable => {}
            }
        }
    }
    outcomes
}

/// Evaluates `(domain_smt, value_smt)` of `target` on matching local `loc` in `env`.
fn eval_target_on_local(
    target: &StableTarget,
    env: &SymEnv,
    loc: Local,
) -> Option<(Option<String>, String)> {
    match target {
        StableTarget::AdtField { field_idx, sub, .. } => {
            let fv = env.field_expr.get(&(loc, *field_idx))?.clone();
            match sub {
                StableSubKind::WholeField => Some((None, fv)),
                StableSubKind::VecIndexConst(k) => Some((
                    Some(format!("(and (<= 0 {k}) (< {k} (seq.len {fv})))")),
                    format!("(seq.nth {fv} {k})"),
                )),
                StableSubKind::VecLen => Some((None, format!("(seq.len {fv})"))),
            }
        }
        StableTarget::DirectVec { sub } => {
            let lv = env.local_expr.get(&loc)?.clone();
            match sub {
                StableSubKind::WholeField => Some((None, lv)),
                StableSubKind::VecIndexConst(k) => Some((
                    Some(format!("(and (<= 0 {k}) (< {k} (seq.len {lv})))")),
                    format!("(seq.nth {lv} {k})"),
                )),
                StableSubKind::VecLen => Some((None, format!("(seq.len {lv})"))),
            }
        }
        StableTarget::Cell => {
            let cv = env.cell_val.get(&(loc, None))?.clone();
            Some((None, cv))
        }
        StableTarget::Opaque => None,
    }
}

fn matching_locals_for_target(target: &StableTarget, env: &SymEnv) -> Vec<Local> {
    match target {
        StableTarget::AdtField { adt_id, .. } => env
            .local_adt
            .iter()
            .filter_map(|(&l, &aid)| (aid == *adt_id).then_some(l))
            .collect(),
        StableTarget::DirectVec { .. } => env
            .local_is_seq
            .iter()
            .copied()
            .filter(|l| env.local_is_scope_ptr.contains(l))
            .collect(),
        StableTarget::Cell => env
            .cell_val
            .keys()
            .filter_map(|(l, fi)| fi.is_none().then_some(*l))
            .collect(),
        StableTarget::Opaque => Vec::new(),
    }
}

/// Extracts simple constant/relational guards on `target` from `owner_fn`'s `requires` clauses
/// (e.g., `requires s.a == 1` -> guard predicate expressed over a placeholder symbol `val_sym`).
fn extract_target_guard_on_sym(
    owner_fn: &Function,
    ir: &IrModule,
    target: &StableTarget,
    requires: &[FormalExpr],
    target_sym: &str,
    pw: u32,
) -> Vec<String> {
    let StableTarget::AdtField {
        adt_id, field_idx, ..
    } = target
    else {
        return Vec::new();
    };
    let Some(fname) = ir
        .tys
        .adt(*adt_id)
        .variants
        .first()
        .and_then(|v| v.fields.get(field_idx.0 as usize))
        .map(|f| f.name.as_str())
    else {
        return Vec::new();
    };
    // Build a minimal SymEnv for `owner_fn` where the matching param's field maps to `target_sym`!
    let mut env = SymEnv::from_function_with_width(owner_fn, ir, pw);
    let mut param_names_for_adt = BTreeSet::new();
    for (i, ld) in owner_fn
        .body
        .locals
        .iter()
        .take(owner_fn.body.param_count as usize)
        .enumerate()
    {
        let loc = Local::from_index(i);
        if env.local_adt.get(&loc) == Some(adt_id) {
            env.field_expr
                .insert((loc, *field_idx), target_sym.to_owned());
            if let Some(n) = &ld.name {
                param_names_for_adt.insert(n.as_str());
            }
        }
    }
    let mut guards = Vec::new();
    let empty_extra = BTreeMap::new();
    for req in requires {
        // Only lift `requires` clauses that mention `<param>.<fname>` and NO other free fields.
        let mentions_target = formal_expr_mentions_field(req, &param_names_for_adt, fname);
        if !mentions_target {
            continue;
        }
        let mut decls = env.declared.clone();
        let mut fctx = FormalEvalCtx {
            cur: &env,
            entry: &env,
            func: Some(owner_fn),
            ir: Some(ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut decls,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        if let Ok(smt) = fctx.lower_and_emit(req)
            && smt.contains(target_sym)
        {
            guards.push(smt);
        }
    }
    guards
}

fn formal_expr_mentions_field(e: &FormalExpr, bases: &BTreeSet<&str>, fname: &str) -> bool {
    match e {
        FormalExpr::Field { base, name } => {
            if name == fname
                && let FormalExpr::Ident(b) = base.as_ref()
                && bases.contains(b.as_str())
            {
                return true;
            }
            formal_expr_mentions_field(base, bases, fname)
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            formal_expr_mentions_field(lhs, bases, fname)
                || formal_expr_mentions_field(rhs, bases, fname)
        }
        FormalExpr::Unary { expr, .. } | FormalExpr::Deref(expr) | FormalExpr::Old(expr) => {
            formal_expr_mentions_field(expr, bases, fname)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_expr_mentions_field(cond, bases, fname)
                || formal_expr_mentions_field(then_br, bases, fname)
                || formal_expr_mentions_field(else_br, bases, fname)
        }
        _ => false,
    }
}

/// Checks whether a single `PeerSegmentOutcome` preserves `target` under optional active
/// invariant hypotheses `active_guards` (mapping `(adt_id, field_idx) -> Vec<guard_builder>`).
#[allow(clippy::too_many_arguments)]
fn check_segment_preserves_target(
    seg: &PeerSegmentOutcome,
    target: &StableTarget,
    extra_guard_hyps: &[String],
    solver: SmtSolver,
    strict: bool,
    pw: u32,
) -> Result<(), String> {
    // 1. Opaque callbacks that may mutate `target` ALWAYS refute preservation!
    match target {
        StableTarget::AdtField { adt_id, .. } => {
            if seg.opaque_callback_adts.contains(&None)
                || seg.opaque_callback_adts.contains(&Some(*adt_id))
            {
                return Err(format!(
                    "peer `{}` invokes opaque callback that may mutate target at `{}`",
                    seg.peer_fn_name, seg.end_label
                ));
            }
        }
        StableTarget::DirectVec { .. } | StableTarget::Cell => {
            if seg.opaque_callback_any_vec_or_cell {
                return Err(format!(
                    "peer `{}` invokes opaque callback that may mutate Vec/Cell at `{}`",
                    seg.peer_fn_name, seg.end_label
                ));
            }
        }
        StableTarget::Opaque => {
            return Err(format!(
                "opaque `stable` target cannot be proved preserved across peer `{}`",
                seg.peer_fn_name
            ));
        }
    }

    let locs = matching_locals_for_target(target, &seg.pre_env);
    for loc in locs {
        let Some((pre_dom, pre_val)) = eval_target_on_local(target, &seg.pre_env, loc) else {
            continue;
        };
        let Some((post_dom, post_val)) = eval_target_on_local(target, &seg.post_env, loc) else {
            continue;
        };
        if pre_val == post_val && pre_dom == post_dom {
            continue;
        }
        let mut hyps = seg.post_env.type_domain_hyps();
        hyps.extend(seg.facts.iter().cloned());
        if let Some(pd) = &pre_dom {
            hyps.push(pd.clone());
        }
        hyps.extend(extra_guard_hyps.iter().cloned());
        let eq = format!("(= {post_val} {pre_val})");
        let concl = match post_dom {
            Some(pd) => format!("(and {pd} {eq})"),
            None => eq,
        };
        let decls = seg.post_env.declarations();
        let logic = crate::passive_ssa::select_smt_logic(&decls, &hyps, &concl);
        let vc = SmtVc {
            name: format!("stable_env::{}::{}", seg.peer_fn_name, seg.end_label),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous: true,
        };
        let _ = pw;
        let res = crate::smt::check_vc(&vc, solver, strict);
        if !res.is_proved(strict) {
            return Err(format!(
                "peer `{}` violates `stable` preservation at yield/exit `{}` (`post={post_val}` vs `pre={pre_val}`)",
                seg.peer_fn_name, seg.end_label
            ));
        }
    }
    Ok(())
}

/// Tarjan's strongly connected components algorithm returning SCCs in **reverse topological order**
/// (dependency roots / leaves come FIRST!).
fn tarjan_scc(n: usize, adj: &[BTreeSet<usize>]) -> Vec<Vec<usize>> {
    struct State<'a> {
        adj: &'a [BTreeSet<usize>],
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }
    fn strongconnect(v: usize, st: &mut State<'_>) {
        st.indices[v] = Some(st.index);
        st.lowlink[v] = st.index;
        st.index += 1;
        st.stack.push(v);
        st.on_stack[v] = true;

        for &w in &st.adj[v] {
            if st.indices[w].is_none() {
                strongconnect(w, st);
                st.lowlink[v] = st.lowlink[v].min(st.lowlink[w]);
            } else if st.on_stack[w] {
                st.lowlink[v] = st.lowlink[v].min(st.indices[w].unwrap());
            }
        }

        if st.lowlink[v] == st.indices[v].unwrap() {
            let mut comp = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack[w] = false;
                comp.push(w);
                if w == v {
                    break;
                }
            }
            st.sccs.push(comp);
        }
    }

    let mut st = State {
        adj,
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for v in 0..n {
        if st.indices[v].is_none() {
            strongconnect(v, &mut st);
        }
    }
    st.sccs
}

/// Verifies all `stable O` obligations participating in closed hosts (`serial @w` / `go { ... }`)
/// using yield-to-yield atomic segment preservation AND Tarjan mutual-induction SCCs (Items 10 & 16).
pub(crate) fn verify_closed_host_stables(
    ir: &IrModule,
    stable_inputs: &[ClosedHostStableInput],
    may_suspend_fns: &BTreeSet<usize>,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
) -> ClosedHostStableReport {
    let pw = normalize_pointer_width(pointer_width);
    let mut report = ClosedHostStableReport::default();
    if stable_inputs.is_empty() {
        return report;
    }

    let hosts = discover_closed_hosts(ir);
    if hosts.is_empty() {
        return report;
    }

    // Cache extracted yield segments per IR function index.
    let mut seg_cache: BTreeMap<usize, Vec<PeerSegmentOutcome>> = BTreeMap::new();

    for host in &hosts {
        let _ = host.host_fi;
        // Collect all stable obligations owned by any task in this closed host.
        struct HostOb<'a> {
            input: &'a ClosedHostStableInput,
            owner_task_idx: usize,
            target: StableTarget,
        }
        let mut host_obs: Vec<HostOb<'_>> = Vec::new();
        for inp in stable_inputs {
            for (tidx, task) in host.tasks.iter().enumerate() {
                if task.reachable_fns.contains(&inp.fn_idx) {
                    let owner_fn = &ir.functions[inp.fn_idx];
                    let target = resolve_stable_target(owner_fn, ir, &inp.expr);
                    host_obs.push(HostOb {
                        input: inp,
                        owner_task_idx: tidx,
                        target,
                    });
                }
            }
        }
        if host_obs.is_empty() {
            continue;
        }

        // Pre-extract yield segments for all functions reachable from all tasks in this host.
        let mut all_host_fns = BTreeSet::new();
        for task in &host.tasks {
            all_host_fns.extend(task.reachable_fns.iter().copied());
        }
        for &fi in &all_host_fns {
            seg_cache.entry(fi).or_insert_with(|| {
                extract_yield_segments(&ir.functions[fi], ir, may_suspend_fns, pw)
            });
        }

        // Build directed dependency graph `adj[i]` (`O_i -> O_j` when a peer segment of `O_i`
        // branches on `O_j`'s ADT field before possibly mutating `O_i`!).
        let n = host_obs.len();
        let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        for (i, ob_i) in host_obs.iter().enumerate() {
            for (tidx, task) in host.tasks.iter().enumerate() {
                if tidx == ob_i.owner_task_idx {
                    continue;
                }
                for &pfi in &task.reachable_fns {
                    let Some(segs) = seg_cache.get(&pfi) else {
                        continue;
                    };
                    for seg in segs {
                        // Only add dependency edges when this segment does NOT trivially preserve
                        // `ob_i` unconditionally, AND reads `ob_j`'s ADT field in a branch guard!
                        if seg.branch_read_adt_fields.is_empty() {
                            continue;
                        }
                        if check_segment_preserves_target(
                            seg,
                            &ob_i.target,
                            &[],
                            solver,
                            strict,
                            pw,
                        )
                        .is_ok()
                        {
                            continue;
                        }
                        for (j, ob_j) in host_obs.iter().enumerate() {
                            if i == j {
                                continue;
                            }
                            if let StableTarget::AdtField {
                                adt_id, field_idx, ..
                            } = &ob_j.target
                                && seg.branch_read_adt_fields.contains(&(*adt_id, *field_idx))
                            {
                                adj[i].insert(j);
                            }
                        }
                    }
                }
            }
        }

        // Compute Tarjan SCCs in reverse topological order (roots/leaves FIRST!).
        let sccs = tarjan_scc(n, &adj);
        let mut ob_proved = vec![false; n];
        let mut ob_fail_reason: Vec<Option<String>> = vec![None; n];

        for comp in sccs {
            // 1. Check if any external dependency outside `comp` already failed.
            let comp_set: BTreeSet<usize> = comp.iter().copied().collect();
            let mut dep_failed_reason: Option<String> = None;
            for &u in &comp {
                if host_obs[u].input.yield_pre_failed {
                    dep_failed_reason = Some(format!(
                        "Step 1 yield-pre domain `D({})` failed in `{}`",
                        host_obs[u].input.scope_label, ir.functions[host_obs[u].input.fn_idx].name
                    ));
                    break;
                }
                for &v in &adj[u] {
                    if !comp_set.contains(&v) && !ob_proved[v] {
                        dep_failed_reason = Some(format!(
                            "dependency `stable {}` in `{}` failed: {}",
                            host_obs[v].input.scope_label,
                            ir.functions[host_obs[v].input.fn_idx].name,
                            ob_fail_reason[v].as_deref().unwrap_or("unproved")
                        ));
                        break;
                    }
                }
                if dep_failed_reason.is_some() {
                    break;
                }
            }
            if let Some(reason) = dep_failed_reason {
                for &u in &comp {
                    ob_fail_reason[u] = Some(reason.clone());
                }
                continue;
            }

            // 2. Verify ALL members of `comp` JOINTLY assuming all guards of `comp ∪ proved_deps`!
            let active_guard_indices: Vec<usize> = comp
                .iter()
                .copied()
                .chain((0..n).filter(|&k| ob_proved[k] && !comp_set.contains(&k)))
                .collect();

            let mut scc_failure: Option<String> = None;
            'scc_check: for &u in &comp {
                let ob_u = &host_obs[u];
                for (tidx, task) in host.tasks.iter().enumerate() {
                    if tidx == ob_u.owner_task_idx {
                        continue;
                    }
                    for &pfi in &task.reachable_fns {
                        let Some(segs) = seg_cache.get(&pfi) else {
                            continue;
                        };
                        for seg in segs {
                            // Build extra invariant guard hypotheses on `seg.pre_env` from all
                            // active SCC members + already-proved dependencies!
                            let mut extra_hyps = Vec::new();
                            for &gidx in &active_guard_indices {
                                let ob_g = &host_obs[gidx];
                                let g_owner_fn = &ir.functions[ob_g.input.fn_idx];
                                for loc in matching_locals_for_target(&ob_g.target, &seg.pre_env) {
                                    if let Some((_, g_sym)) =
                                        eval_target_on_local(&ob_g.target, &seg.pre_env, loc)
                                    {
                                        extra_hyps.extend(extract_target_guard_on_sym(
                                            g_owner_fn,
                                            ir,
                                            &ob_g.target,
                                            &ob_g.input.requires,
                                            &g_sym,
                                            pw,
                                        ));
                                    }
                                }
                            }
                            if let Err(err) = check_segment_preserves_target(
                                seg,
                                &ob_u.target,
                                &extra_hyps,
                                solver,
                                strict,
                                pw,
                            ) {
                                scc_failure = Some(if comp.len() > 1 {
                                    format!(
                                        "mutual-induction SCC (size {}) invalidated: {err}",
                                        comp.len()
                                    )
                                } else {
                                    err
                                });
                                break 'scc_check;
                            }
                        }
                    }
                }
            }

            if let Some(reason) = scc_failure {
                // Invalidate ENTIRE mutual SCC while leaving independent SCCs untouched!
                for &u in &comp {
                    ob_fail_reason[u] = Some(reason.clone());
                }
            } else {
                for &u in &comp {
                    ob_proved[u] = true;
                }
            }
        }

        for (i, ob) in host_obs.iter().enumerate() {
            let key = (ob.input.fn_idx, ob.input.block_id, ob.input.stable_idx);
            if ob_proved[i] {
                report.proved_stables.insert(key);
            } else {
                let reason = ob_fail_reason[i]
                    .clone()
                    .unwrap_or_else(|| "closed-host `stable` preservation failed".to_owned());
                report.failed_stables.push((
                    ob.input.fn_idx,
                    ob.input.block_id,
                    ob.input.stable_idx,
                    ob.input.scope_label.clone(),
                    reason,
                ));
            }
        }
    }

    report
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
                    self_pool_field: None,
                }],
            }],
            user_drop: false,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            min_align: None,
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
            target: Default::default(),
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
