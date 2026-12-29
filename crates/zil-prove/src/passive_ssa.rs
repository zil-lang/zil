//! Shared Passive SSA / DAG-Merged Verification Condition Generator (F2) &
//! Recursive Transparent Pure Helper Unfolder (F4).
//!
//! Eliminates exponential $2^N$ path blowup on acyclic / loop-free CFGs by executing
//! the Body IR in a single reverse-postorder (RPO) pass:
//! - Each basic block $b$ gets a reachability predicate `reach_b` (`reach_0 = true`,
//!   `reach_b = ∨_e edge_reach(e)`).
//! - Each control-flow edge $e = (p \to b)$ gets `edge_reach(e) = reach_p ∧ guard(e)`.
//! - Risky operations (checked integer arithmetic, casts, `Terminator::Assert`,
//!   `Terminator::Trap`, bounds-checked indexing, trapping calls) split strictly into:
//!   - Normal continuation edge: `R ∧ G` (only binds result when `G` holds!)
//!   - Failure edge: `R ∧ ¬G` (checked under `no_trap`; NEVER routed to normal `Return`!)
//! - At CFG join points, ONLY active/differing SSA values (locals, ADT fields, `Cell`s,
//!   cached lengths) allocate a merged symbol `m` with `(=> edge_reach(e) (= m val_e))`.
//! - All normal `Return` blocks merge into a single exit state so each `ensures` clause
//!   emits ONE linear-size VC (`reach_exit => (D(P) ∧ P)`), scaling cleanly to 64+ branches
//!   under `cvc5 + Alethe` without truncation!

use crate::expr::{ExprError, FormalEvalCtx};
use crate::reuse::normalize_pointer_width;
use crate::smt::SmtVc;
use crate::spec_ir::SpecModule;
use crate::verify::{
    ConstructiveExistsWitness, RvalueTrapCheck, SymEnv, operand_has_any_index_proj,
    place_has_any_index_proj, smt_sort_for_ir_ty, try_find_spec_exists_witness,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    Callee, EdgeKind, Effect, FieldIdx, Function, InstructionKind, IntrinsicOp, Local,
    Module as IrModule, Operand, PlaceRoot, Rvalue, Terminator, TyKind,
};
use zil_syntax::formal::{FormalClause, FormalExpr};

/// Graph-size & VC-count metrics recorded for each Passive SSA verification run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassiveSsaMetrics {
    pub function: String,
    pub nodes: usize,
    pub edges: usize,
    pub merge_points: usize,
    pub vc_count: usize,
}

thread_local! {
    static LAST_PASSIVE_SSA_METRICS: RefCell<Vec<PassiveSsaMetrics>> = const { RefCell::new(Vec::new()) };
}

/// Records one Passive SSA run's graph metrics for test inspection and diagnostics.
pub fn record_passive_ssa_metrics(metrics: PassiveSsaMetrics) {
    LAST_PASSIVE_SSA_METRICS.with(|cell| {
        let mut v = cell.borrow_mut();
        if v.len() >= 256 {
            v.clear();
        }
        v.push(metrics);
    });
}

/// Clears and returns all Passive SSA graph metrics recorded on the current thread.
pub fn take_passive_ssa_metrics() -> Vec<PassiveSsaMetrics> {
    LAST_PASSIVE_SSA_METRICS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

/// Returns a snapshot of Passive SSA metrics recorded on the current thread without clearing.
pub fn snapshot_passive_ssa_metrics() -> Vec<PassiveSsaMetrics> {
    LAST_PASSIVE_SSA_METRICS.with(|cell| cell.borrow().clone())
}

/// A VC emitted by the Passive SSA builder, ready for `UnifiedExecutor` / `check_vc_with_cache`.
#[derive(Clone, Debug)]
pub(crate) struct PassiveSsaVc {
    pub obligation_key: String,
    pub clause_id: String,
    pub phase: &'static str,
    pub program_point: String,
    pub vc: SmtVc,
    /// If `Some((bb, inst_or_term))`, marks a checked `no_trap` site for ledger accounting.
    pub trap_site: Option<(usize, usize)>,
    /// True if this VC checks a `no_trap` obligation (site-level or call-level).
    pub is_no_trap: bool,
    /// True if any step along the merged symbolic state used an over-approximation (havoc).
    pub over_approximated: bool,
}

/// Constructive existential `#spec ensures` witness discharged in kernel without quantified SMT.
#[derive(Clone, Debug)]
pub(crate) struct PassiveExistsWitness {
    pub obligation_key: String,
    pub clause_id: String,
    pub program_point: String,
    pub witness: ConstructiveExistsWitness,
    /// Premise VC for anti-vacuity check when `domain_vc` is `None` and premises are non-empty.
    pub premise_check_vc: Option<SmtVc>,
}

/// Output of executing a loop-free function through the Passive SSA DAG engine.
#[derive(Clone, Debug)]
pub(crate) struct PassiveSsaOutput {
    pub vcs: Vec<PassiveSsaVc>,
    pub visited_inline_obs: BTreeSet<String>,
    pub failed_expr_obs: BTreeMap<String, String>,
    pub unsupported_obs: BTreeMap<String, String>,
    pub checked_trap_sites: BTreeSet<(usize, usize)>,
    /// Trap sites that failed closed as `Unsupported` (must NEVER let `no_trap` prove!).
    pub unsupported_trap_sites: BTreeSet<(usize, usize)>,
    /// Constructive existential witnesses for `#spec ensures` (`exists x: T, body`).
    pub kernel_exists_witnesses: Vec<PassiveExistsWitness>,
    /// True when syntactically 0 normal `Return` edges were reached (every path trapped).
    pub normal_exit_unreachable_static: bool,
    /// When normal `Return` edges exist under a non-trivial `reach_exit` guard, a premise-SAT
    /// check VC whose hypotheses include `reach_exit` (UNSAT => vacuous normal exit, Item 07).
    pub exit_reach_check_vc: Option<SmtVc>,
    #[allow(dead_code)]
    pub metrics: PassiveSsaMetrics,
}

/// Inline check descriptor passed from `sym_exec` into Passive SSA.
#[derive(Clone, Debug)]
pub(crate) struct PassiveInlineCheck {
    pub obligation: String,
    pub expr: FormalExpr,
    pub phase_tag: &'static str,
}

/// Inputs required to execute one isolated function work-item through Passive SSA.
pub(crate) struct PassiveSsaInput<'a> {
    pub func: &'a Function,
    pub ir: &'a IrModule,
    pub spec: &'a SpecModule,
    pub entry_env: &'a SymEnv,
    pub entry_facts: &'a [String],
    pub spec_lets: &'a BTreeMap<String, crate::expr::SpecLetBinding>,
    pub ensures: &'a [(String, FormalExpr)],
    pub stable_exprs: &'a [FormalExpr],
    pub explicit_stables: &'a [String],
    pub point_checks: &'a BTreeMap<(usize, usize), Vec<PassiveInlineCheck>>,
    pub check_no_trap: bool,
    pub may_suspend_fns: &'a BTreeSet<usize>,
    pub pointer_width: u32,
    pub level_phase: &'static str,
}

/// Incoming edge state queued for a successor block in RPO.
struct IncomingEdge {
    reach_sym: String,
    /// When this edge came directly from a binary `Switch` split of `parent_reach` on `cond_smt`
    /// without subsequent reachability-restricting guards, stores `(parent_reach, cond_smt, is_pos)`.
    /// Enables complementary-edge simplification (`(p ∧ c) ∨ (p ∧ ¬c) ≡ p`) and direct functional
    /// `ite` merges (`(= m (ite c v_t v_f))`), keeping 64+ sequential branches linear & unit-propagating!
    branch_origin: Option<(String, String, bool)>,
    env: SymEnv,
    len_of_slot: BTreeMap<Local, (Local, Option<FieldIdx>)>,
}

/// Normal-return edge arriving at the synthetic unified Exit node.
struct ReturnEdge {
    reach_sym: String,
    branch_origin: Option<(String, String, bool)>,
    ret_smt: String,
    env: SymEnv,
}

/// Result of recursively unfolding a small pure intra-package callee (F4).
#[derive(Clone, Debug)]
pub(crate) struct PureInlineResult {
    pub ret_smt: String,
    /// Risky-op normal guards `(tag, guard_smt)` collected along the callee's body.
    pub trap_guards: Vec<(String, String)>,
}

/// Selects the right SMT-LIB2 logic for a VC (supporting IEEE floating-point, sequences,
/// non-linear integer arithmetic, and quantifiers cleanly).
pub(crate) fn select_smt_logic(decls: &[String], hyps: &[String], concl: &str) -> &'static str {
    let uses_quant = concl.contains("(forall ")
        || concl.contains("(exists ")
        || hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("(exists "));
    let uses_fp = decls.iter().any(|d| d.contains("FloatingPoint"))
        || concl.contains("fp.")
        || concl.contains("(fp ")
        || concl.contains("to_fp")
        || hyps
            .iter()
            .any(|h| h.contains("fp.") || h.contains("(fp ") || h.contains("to_fp"));
    let uses_seq = concl.contains("seq.")
        || hyps.iter().any(|h| h.contains("seq."))
        || decls.iter().any(|d| d.contains("(Seq Int)"));
    let uses_bv = concl.contains("int2bv")
        || concl.contains("bv2nat")
        || hyps
            .iter()
            .any(|h| h.contains("int2bv") || h.contains("bv2nat"));
    let uses_nia = crate::smt::smt_term_uses_nonlinear_int(concl)
        || hyps
            .iter()
            .any(|h| crate::smt::smt_term_uses_nonlinear_int(h));
    let has_int_op = |s: &str| {
        s.contains("(+ ")
            || s.contains("(- ")
            || s.contains("(* ")
            || s.contains("(div ")
            || s.contains("(mod ")
            || s.contains("(<= ")
            || s.contains("(< ")
            || s.contains("(>= ")
            || s.contains("(> ")
            || s.contains("to_real")
            || s.contains("to_int")
    };
    let uses_int_arith = has_int_op(concl)
        || hyps.iter().any(|h| has_int_op(h))
        || decls.iter().any(|d| d.ends_with(" Int)"));
    if uses_fp && !uses_quant && !uses_seq && !uses_bv && !uses_int_arith {
        "QF_FP"
    } else if uses_quant || uses_fp || uses_bv || (uses_seq && uses_nia) {
        "ALL"
    } else if uses_seq {
        "QF_SLIA"
    } else if uses_nia {
        "QF_NIA"
    } else {
        "QF_LIA"
    }
}

/// Checks whether `vc` references IEEE floating-point symbols/operations.
pub(crate) fn vc_uses_floating_point(vc: &SmtVc) -> bool {
    vc.declarations.iter().any(|d| d.contains("FloatingPoint"))
        || vc.conclusion.contains("fp.")
        || vc.conclusion.contains("(fp ")
        || vc.conclusion.contains("to_fp")
        || vc
            .hypotheses
            .iter()
            .any(|h| h.contains("fp.") || h.contains("(fp ") || h.contains("to_fp"))
}

/// Independently scans Body IR (NEVER consulting `#spec { no_trap }`) to confirm that a
/// function has ZERO checked arithmetic/div/rem/shift/neg/convert/slice/index/assert/trap/call
/// trap sites across all blocks (used for zero-risk structural `no_trap` -> `ProvedKernel`).
pub(crate) fn fn_body_is_structurally_trap_free(
    ir: &IrModule,
    fid_idx: usize,
    pointer_width: u32,
    visiting: &mut BTreeSet<usize>,
) -> bool {
    if !visiting.insert(fid_idx) {
        return false;
    }
    let Some(f) = ir.functions.get(fid_idx) else {
        visiting.remove(&fid_idx);
        return false;
    };
    if f.body.blocks.is_empty() {
        visiting.remove(&fid_idx);
        return false;
    }
    let env = SymEnv::from_function_with_width(f, ir, pointer_width);
    for blk in &f.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if !matches!(
                        env.rvalue_trap_check(dest, value, f, ir),
                        RvalueTrapCheck::NoTrap
                    ) {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
                InstructionKind::Replace { place, value, .. } => {
                    if place_has_any_index_proj(place) || operand_has_any_index_proj(value) {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
                InstructionKind::Swap { left, right }
                    if place_has_any_index_proj(left) || place_has_any_index_proj(right) =>
                {
                    visiting.remove(&fid_idx);
                    return false;
                }
                _ => {}
            }
        }
        match &blk.terminator {
            Terminator::Trap(kind) if *kind != zil_ir::body::TrapKind::Cancel => {
                visiting.remove(&fid_idx);
                return false;
            }
            Terminator::Assert { .. } => {
                visiting.remove(&fid_idx);
                return false;
            }
            Terminator::Return { value } => {
                if operand_has_any_index_proj(value) {
                    visiting.remove(&fid_idx);
                    return false;
                }
            }
            Terminator::Switch { discr, .. } => {
                if operand_has_any_index_proj(discr) {
                    visiting.remove(&fid_idx);
                    return false;
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                if place_has_any_index_proj(dest) || args.iter().any(operand_has_any_index_proj) {
                    visiting.remove(&fid_idx);
                    return false;
                }
                match callee {
                    Callee::Direct(sub_fid) => {
                        if !fn_body_is_structurally_trap_free(
                            ir,
                            sub_fid.index(),
                            pointer_width,
                            visiting,
                        ) {
                            visiting.remove(&fid_idx);
                            return false;
                        }
                    }
                    Callee::Intrinsic(op) => {
                        if intrinsic_may_trap_under_no_trap(*op) {
                            visiting.remove(&fid_idx);
                            return false;
                        }
                    }
                    Callee::Foreign(_)
                    | Callee::Indirect(_)
                    | Callee::DynSlot { .. }
                    | Callee::Closure { .. } => {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    visiting.remove(&fid_idx);
    true
}

/// Checks whether a `Function` in `ir` is syntactically/transitively trap-free (no `Trap`,
/// no `Assert`, no checked/unsupported arithmetic/convert/slice/index guards, no trapping intrinsics/calls).
pub(crate) fn fn_is_transitively_trap_free(
    ir: &IrModule,
    fid_idx: usize,
    spec: &SpecModule,
    pointer_width: u32,
    visiting: &mut BTreeSet<usize>,
) -> bool {
    if !visiting.insert(fid_idx) {
        // Recursive call without verified `no_trap` summary cannot be assumed trap-free.
        return false;
    }
    let Some(f) = ir.functions.get(fid_idx) else {
        visiting.remove(&fid_idx);
        return false;
    };
    if f.body.blocks.is_empty() {
        visiting.remove(&fid_idx);
        return false;
    }
    // Check if callee has an unconditional `#spec { no_trap }` (no `requires`) in `spec`.
    let has_uncond_no_trap_spec = spec.specs.iter().any(|sp| {
        let matches = crate::verify::resolve_ir_function(ir, &sp.target)
            .ok()
            .is_some_and(|(idx, _)| idx == fid_idx);
        matches
            && sp.clauses.iter().any(|c| matches!(c, FormalClause::NoTrap))
            && !sp
                .clauses
                .iter()
                .any(|c| matches!(c, FormalClause::Requires(_)))
    });
    if has_uncond_no_trap_spec {
        visiting.remove(&fid_idx);
        return true;
    }
    let env = SymEnv::from_function_with_width(f, ir, pointer_width);
    for blk in &f.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if !matches!(
                        env.rvalue_trap_check(dest, value, f, ir),
                        RvalueTrapCheck::NoTrap
                    ) {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
                InstructionKind::Replace { place, value, .. } => {
                    if place_has_any_index_proj(place) || operand_has_any_index_proj(value) {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
                InstructionKind::Swap { left, right }
                    if place_has_any_index_proj(left) || place_has_any_index_proj(right) =>
                {
                    visiting.remove(&fid_idx);
                    return false;
                }
                _ => {}
            }
        }
        match &blk.terminator {
            Terminator::Trap(_) | Terminator::Assert { .. } => {
                visiting.remove(&fid_idx);
                return false;
            }
            Terminator::Return { value } => {
                if operand_has_any_index_proj(value) {
                    visiting.remove(&fid_idx);
                    return false;
                }
            }
            Terminator::Switch { discr, .. } => {
                if operand_has_any_index_proj(discr) {
                    visiting.remove(&fid_idx);
                    return false;
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                if place_has_any_index_proj(dest) || args.iter().any(operand_has_any_index_proj) {
                    visiting.remove(&fid_idx);
                    return false;
                }
                match callee {
                    Callee::Direct(sub_fid) => {
                        if !fn_is_transitively_trap_free(
                            ir,
                            sub_fid.index(),
                            spec,
                            pointer_width,
                            visiting,
                        ) {
                            visiting.remove(&fid_idx);
                            return false;
                        }
                    }
                    Callee::Intrinsic(op) => {
                        if intrinsic_may_trap_under_no_trap(*op) {
                            visiting.remove(&fid_idx);
                            return false;
                        }
                    }
                    Callee::Foreign(_)
                    | Callee::Indirect(_)
                    | Callee::DynSlot { .. }
                    | Callee::Closure { .. } => {
                        visiting.remove(&fid_idx);
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    visiting.remove(&fid_idx);
    true
}

/// Returns `true` iff `op` can trap on a logic/bounds violation under `no_trap`
/// (distinct from OOM allocation traps which are independently governed by `no_oom`).
pub(crate) fn intrinsic_may_trap_under_no_trap(op: IntrinsicOp) -> bool {
    matches!(
        op,
        IntrinsicOp::VecBorrow { .. }
            | IntrinsicOp::ScopedCallback
            | IntrinsicOp::MutexLock
            | IntrinsicOp::MutexUnlock
    )
}

/// Recursively unfolds a small, pure, loop-free intra-package Body-IR callee (depth <= 4),
/// returning BOTH its symbolic return expression (`ite` tree) AND all checked risky-op normal
/// guards along its reachable paths (so calling a pure helper under `no_trap` checks the
/// helper's overflow/div0/assert guards under the caller's actual arguments!).
#[allow(clippy::too_many_arguments)]
pub(crate) fn inline_pure_callee_recursive(
    ir: &IrModule,
    callee_fn: &Function,
    caller_env: &SymEnv,
    args: &[Operand],
    pointer_width: u32,
    depth: usize,
    out_declared: &mut BTreeMap<String, String>,
) -> Option<PureInlineResult> {
    if depth > 4 || callee_fn.body.blocks.is_empty() || callee_fn.body.blocks.len() > 32 {
        return None;
    }
    if callee_fn.body.param_count as usize != args.len() {
        return None;
    }
    // Reject callees with unsafe/FFI, suspending effects, or mutations to non-local places.
    for blk in &callee_fn.body.blocks {
        for inst in &blk.instructions {
            if inst.kind.effects().contains(Effect::Suspend) {
                return None;
            }
            match &inst.kind {
                InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. } => return None,
                InstructionKind::Assign { dest, .. } if dest.as_local().is_none() => return None,
                _ => {}
            }
        }
        if blk.terminator.effects().contains(Effect::Suspend) {
            return None;
        }
    }

    let start_counter = caller_env
        .counter
        .max(crate::verify::next_free_v_counter(&caller_env.declared))
        .max(crate::verify::next_free_v_counter(out_declared));
    let mut cenv =
        SymEnv::from_function_with_start_counter(callee_fn, ir, pointer_width, start_counter);
    cenv.declared.extend(caller_env.declared.clone());

    for (idx, arg) in args.iter().enumerate() {
        let param_loc = Local::from_index(idx);
        let arg_smt = caller_env.operand_smt(arg);
        cenv.local_expr.insert(param_loc, arg_smt.clone());
        // If parameter is a struct/ref-to-struct, map caller's live field values directly,
        // or fail closed (`return None`) if exact field mapping is unavailable!
        if let Some(&callee_adt) = cenv.local_adt.get(&param_loc) {
            let fields = ir
                .tys
                .adt(callee_adt)
                .variants
                .first()
                .map(|v| v.fields.as_slice())
                .unwrap_or(&[]);
            if !fields.is_empty() {
                if let Operand::Copy(p) | Operand::Move(p) = arg
                    && let Some(caller_root) = caller_env.resolve_struct_base(p)
                    && caller_env.local_adt.contains_key(&caller_root)
                {
                    for (fi_idx, f) in fields.iter().enumerate() {
                        let callee_fi = FieldIdx(fi_idx as u32);
                        let &caller_fi = caller_env
                            .adt_field_names
                            .get(&(caller_root, f.name.clone()))?;
                        let val = caller_env.field_expr.get(&(caller_root, caller_fi))?;
                        cenv.field_expr.insert((param_loc, callee_fi), val.clone());
                    }
                } else if let Operand::Copy(p) | Operand::Move(p) = arg
                    && !crate::verify::place_has_index(p)
                    && !crate::verify::field_projs_before_index(p).is_empty()
                {
                    for (fi_idx, f) in fields.iter().enumerate() {
                        let callee_fi = FieldIdx(fi_idx as u32);
                        let proj = crate::verify::injective_field_proj_sym(&arg_smt, &f.name);
                        let sort = crate::verify::smt_sort_for_ir_ty(&ir.tys, f.ty).to_owned();
                        cenv.field_expr.insert((param_loc, callee_fi), proj.clone());
                        cenv.declared.entry(proj.clone()).or_insert(sort.clone());
                        out_declared.entry(proj).or_insert(sort);
                    }
                } else {
                    return None;
                }
            }
        }
    }

    let mut trap_guards = Vec::new();
    let mut visiting = BTreeSet::new();
    let ret_smt = eval_pure_callee_block(
        ir,
        callee_fn,
        0,
        cenv,
        "true",
        0,
        depth,
        &mut visiting,
        &mut trap_guards,
        out_declared,
    )?;
    Some(PureInlineResult {
        ret_smt,
        trap_guards,
    })
}

#[allow(clippy::too_many_arguments)]
fn eval_pure_callee_block(
    ir: &IrModule,
    func: &Function,
    bi: usize,
    mut env: SymEnv,
    path_cond: &str,
    blk_depth: usize,
    call_depth: usize,
    visiting: &mut BTreeSet<usize>,
    trap_guards: &mut Vec<(String, String)>,
    out_declared: &mut BTreeMap<String, String>,
) -> Option<String> {
    if blk_depth > 24 || !visiting.insert(bi) {
        return None;
    }
    let blk = func.body.blocks.get(bi)?;
    let mut cur_cond = path_cond.to_owned();

    for inst in &blk.instructions {
        match &inst.kind {
            InstructionKind::Assign { dest, value } => {
                if dest.as_local().is_none() {
                    visiting.remove(&bi);
                    return None;
                }
                match env.rvalue_trap_check(dest, value, func, ir) {
                    RvalueTrapCheck::NoTrap => {}
                    RvalueTrapCheck::Checked(tag, guard) => {
                        let guarded = if cur_cond == "true" {
                            guard.clone()
                        } else {
                            format!("(=> {cur_cond} {guard})")
                        };
                        trap_guards.push((format!("{}::{tag}", func.name), guarded));
                        cur_cond = if cur_cond == "true" {
                            guard
                        } else {
                            format!("(and {cur_cond} {guard})")
                        };
                    }
                    RvalueTrapCheck::Unsupported(_, _) => {
                        visiting.remove(&bi);
                        return None;
                    }
                }
                env.step_assign_with_ir(dest, value, Some(ir));
            }
            InstructionKind::Replace { .. } | InstructionKind::Swap { .. } => {
                visiting.remove(&bi);
                return None;
            }
            _ => {}
        }
    }

    let res = match &blk.terminator {
        Terminator::Return { value } => {
            for (k, v) in &env.declared {
                out_declared.entry(k.clone()).or_insert_with(|| v.clone());
            }
            Some(env.operand_smt(value))
        }
        Terminator::Goto { target } => eval_pure_callee_block(
            ir,
            func,
            target.index(),
            env,
            &cur_cond,
            blk_depth + 1,
            call_depth,
            visiting,
            trap_guards,
            out_declared,
        ),
        Terminator::Assert {
            cond,
            expected,
            target,
            ..
        } => {
            let c = env.operand_smt(cond);
            let guard = if *expected { c } else { format!("(not {c})") };
            let guarded = if cur_cond == "true" {
                guard.clone()
            } else {
                format!("(=> {cur_cond} {guard})")
            };
            trap_guards.push((format!("{}::Assert", func.name), guarded));
            let next_cond = if cur_cond == "true" {
                guard
            } else {
                format!("(and {cur_cond} {guard})")
            };
            eval_pure_callee_block(
                ir,
                func,
                target.index(),
                env,
                &next_cond,
                blk_depth + 1,
                call_depth,
                visiting,
                trap_guards,
                out_declared,
            )
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            let d = env.operand_smt(discr);
            let is_bool = env.is_bool_operand(discr);
            let mut else_parts = Vec::new();
            for (val, _) in arms {
                let c = if is_bool {
                    if *val == 0 {
                        d.clone()
                    } else {
                        format!("(not {d})")
                    }
                } else {
                    format!("(not (= {d} {val}))")
                };
                else_parts.push(c);
            }
            let else_branch_cond = if else_parts.is_empty() {
                cur_cond.clone()
            } else {
                let e = if else_parts.len() == 1 {
                    else_parts[0].clone()
                } else {
                    format!("(and {})", else_parts.join(" "))
                };
                if cur_cond == "true" {
                    e
                } else {
                    format!("(and {cur_cond} {e})")
                }
            };
            let mut acc = eval_pure_callee_block(
                ir,
                func,
                otherwise.index(),
                env.clone(),
                &else_branch_cond,
                blk_depth + 1,
                call_depth,
                visiting,
                trap_guards,
                out_declared,
            )?;
            for (val, tgt) in arms.iter().rev() {
                let cond = if is_bool {
                    if *val != 0 {
                        d.clone()
                    } else {
                        format!("(not {d})")
                    }
                } else {
                    format!("(= {d} {val})")
                };
                let arm_cond = if cur_cond == "true" {
                    cond.clone()
                } else {
                    format!("(and {cur_cond} {cond})")
                };
                let br_val = eval_pure_callee_block(
                    ir,
                    func,
                    tgt.index(),
                    env.clone(),
                    &arm_cond,
                    blk_depth + 1,
                    call_depth,
                    visiting,
                    trap_guards,
                    out_declared,
                )?;
                acc = format!("(ite {cond} {br_val} {acc})");
            }
            Some(acc)
        }
        Terminator::Call {
            callee: Callee::Direct(sub_fid),
            args,
            dest,
            target,
            ..
        } => {
            let sub_fn = ir.functions.get(sub_fid.index())?;
            let dl = dest.as_local()?;
            let sub_res = inline_pure_callee_recursive(
                ir,
                sub_fn,
                &env,
                args,
                env.pointer_width,
                call_depth + 1,
                out_declared,
            )?;
            for (t, g) in sub_res.trap_guards {
                let guarded = if cur_cond == "true" {
                    g
                } else {
                    format!("(=> {cur_cond} {g})")
                };
                trap_guards.push((t, guarded));
            }
            env.local_expr.insert(dl, sub_res.ret_smt);
            eval_pure_callee_block(
                ir,
                func,
                target.index(),
                env,
                &cur_cond,
                blk_depth + 1,
                call_depth,
                visiting,
                trap_guards,
                out_declared,
            )
        }
        _ => None,
    };
    visiting.remove(&bi);
    res
}

/// Computes RPO of normal-reachable blocks (excluding `CallCancel` edges).
fn compute_acyclic_rpo(func: &Function) -> Vec<usize> {
    let mut visited = BTreeSet::new();
    let mut post = Vec::new();
    fn dfs(func: &Function, bi: usize, visited: &mut BTreeSet<usize>, post: &mut Vec<usize>) {
        if bi >= func.body.blocks.len() || !visited.insert(bi) {
            return;
        }
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                dfs(func, tgt.index(), visited, post);
            }
        }
        post.push(bi);
    }
    dfs(func, 0, &mut visited, &mut post);
    post.reverse();
    post
}

/// Shared symbol/definition store for one Passive SSA DAG execution.
struct PassiveSsaCtx {
    counter: u32,
    declared: BTreeMap<String, String>,
    sym_bounds: BTreeMap<String, (String, String)>,
    defs: Vec<String>,
    seq_len_eqs: Vec<(String, String)>,
    vc_counter: usize,
}

impl PassiveSsaCtx {
    fn from_entry(entry_env: &SymEnv, entry_facts: &[String]) -> Self {
        Self {
            counter: entry_env.counter,
            declared: entry_env.declared.clone(),
            sym_bounds: entry_env.sym_bounds.clone(),
            defs: entry_facts.to_vec(),
            seq_len_eqs: Vec::new(),
            vc_counter: 0,
        }
    }

    fn alloc_sym(&mut self, sort: &str) -> String {
        loop {
            let id = self.counter;
            self.counter += 1;
            let sym = format!("v{id}");
            if !self.declared.contains_key(&sym) {
                self.declared.insert(sym.clone(), sort.to_owned());
                return sym;
            }
        }
    }

    fn sync_from_env(&mut self, env: &mut SymEnv) {
        self.counter = self.counter.max(env.counter);
        env.counter = self.counter;
        for (k, v) in &env.declared {
            self.declared.entry(k.clone()).or_insert_with(|| v.clone());
        }
        for (k, b) in &env.sym_bounds {
            self.sym_bounds
                .entry(k.clone())
                .or_insert_with(|| b.clone());
        }
    }

    fn sync_to_env(&mut self, env: &mut SymEnv) {
        env.counter = self.counter;
        for (k, v) in &self.declared {
            env.declared.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    fn define_bool(&mut self, rhs: String) -> String {
        if rhs == "true" || rhs == "false" || !rhs.contains(' ') {
            return rhs;
        }
        let sym = self.alloc_sym("Bool");
        self.defs.push(format!("(= {sym} {rhs})"));
        sym
    }

    fn and_reach(&mut self, cur_reach: &str, cond: &str) -> String {
        if cur_reach == "false" || cond == "false" {
            return "false".to_owned();
        }
        if cur_reach == "true" {
            return self.define_bool(cond.to_owned());
        }
        if cond == "true" {
            return cur_reach.to_owned();
        }
        self.define_bool(format!("(and {cur_reach} {cond})"))
    }

    fn push_guarded_fact(&mut self, reach: &str, fact: String) {
        if reach == "false" {
            return;
        }
        if reach == "true" {
            self.defs.push(fact);
        } else {
            self.defs.push(format!("(=> {reach} {fact})"));
        }
    }

    fn build_vc(
        &mut self,
        name: String,
        concl: String,
        ret_ty_sort: Option<&str>,
        allow_vacuous: bool,
    ) -> SmtVc {
        self.vc_counter += 1;
        let mut hyps = Vec::with_capacity(self.sym_bounds.len() + self.defs.len());
        for (sym, (lo, hi)) in &self.sym_bounds {
            hyps.push(format!("(and (<= {lo} {sym}) (<= {sym} {hi}))"));
        }
        hyps.extend(self.defs.iter().cloned());
        let needs_seq_len =
            concl.contains("(seq.len ") || hyps.iter().any(|h| h.contains("(seq.len "));
        if needs_seq_len {
            for (len_sym, seq_s) in &self.seq_len_eqs {
                hyps.push(format!("(= {len_sym} (seq.len {seq_s}))"));
            }
        }
        let mut decls: Vec<String> = self
            .declared
            .iter()
            .map(|(n, s)| format!("(declare-const {n} {s})"))
            .collect();
        if let Some(rsort) = ret_ty_sort
            && (concl.contains("result") || hyps.iter().any(|h| h.contains("result")))
            && !self.declared.contains_key("result")
        {
            decls.push(format!("(declare-const result {rsort})"));
        }
        let logic = select_smt_logic(&decls, &hyps, &concl);
        SmtVc {
            name: format!("{name}_{}", self.vc_counter),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous,
        }
    }
}

/// Emits a clean, Alethe-proof-friendly merge for a complementary 2-way branch (`cond ? val_t : val_f`),
/// keeping `reach_b` simplified to `parent_reach` so sequential branches stay O(N) with zero reach blowup.
fn emit_complementary_merge_val(
    ctx: &mut PassiveSsaCtx,
    sort: &str,
    bounds: Option<(String, String)>,
    cond: &str,
    val_t: &str,
    val_f: &str,
) -> String {
    if sort == "Bool" {
        if val_t == "true" && val_f == "false" {
            return cond.to_owned();
        }
        if val_t == "false" && val_f == "true" {
            return ctx.define_bool(format!("(not {cond})"));
        }
    }
    let m = ctx.alloc_sym(sort);
    if let Some(b) = bounds {
        ctx.sym_bounds.insert(m.clone(), b);
    }
    ctx.defs.push(format!("(=> {cond} (= {m} {val_t}))"));
    ctx.defs.push(format!("(=> (not {cond}) (= {m} {val_f}))"));
    m
}

/// Merges `incoming` edges at a CFG join point into `(reach_b, branch_origin, merged_env, merged_len_slots)`.
/// - When 2 incoming edges are complementary children `(p, c, true)` and `(p, c, false)` of the
///   same binary branch, simplifies `reach_b` directly to `p` and emits functional `ite`/`or` defs.
/// - Otherwise allocates a fresh merge symbol ONLY where values differ, emitting linear implications.
#[allow(clippy::type_complexity)]
fn merge_incoming_edges(
    ctx: &mut PassiveSsaCtx,
    incoming: Vec<IncomingEdge>,
) -> (
    String,
    Option<(String, String, bool)>,
    SymEnv,
    BTreeMap<Local, (Local, Option<FieldIdx>)>,
) {
    if incoming.len() == 1 {
        let only = incoming.into_iter().next().unwrap();
        return (
            only.reach_sym,
            only.branch_origin,
            only.env,
            only.len_of_slot,
        );
    }

    // Detect complementary binary-branch join: `(p, c, true)` + `(p, c, false)` => `reach_b == p`!
    let complementary: Option<(String, String, usize, usize)> = if incoming.len() == 2 {
        match (&incoming[0].branch_origin, &incoming[1].branch_origin) {
            (Some((p0, c0, true)), Some((p1, c1, false))) if p0 == p1 && c0 == c1 => {
                Some((p0.clone(), c0.clone(), 0, 1))
            }
            (Some((p0, c0, false)), Some((p1, c1, true))) if p0 == p1 && c0 == c1 => {
                Some((p0.clone(), c0.clone(), 1, 0))
            }
            _ => None,
        }
    } else {
        None
    };

    let reach_b = if let Some((ref parent_reach, _, _, _)) = complementary {
        parent_reach.clone()
    } else {
        let reach_terms: Vec<String> = incoming.iter().map(|e| e.reach_sym.clone()).collect();
        if reach_terms.iter().any(|r| r == "true") {
            "true".to_owned()
        } else {
            ctx.define_bool(format!("(or {})", reach_terms.join(" ")))
        }
    };

    let mut merged = incoming[0].env.clone();
    merged.over_approximated = incoming.iter().any(|e| e.env.over_approximated);
    merged.unsupported_rvalue_reason = incoming
        .iter()
        .find_map(|e| e.env.unsupported_rvalue_reason.clone());
    ctx.sync_to_env(&mut merged);

    // 1. Merge `local_expr` ONLY where values differ across incoming edges.
    let all_locals: BTreeSet<Local> = incoming
        .iter()
        .flat_map(|e| e.env.local_expr.keys().copied())
        .collect();
    for loc in all_locals {
        let vals: Vec<Option<&String>> = incoming
            .iter()
            .map(|e| e.env.local_expr.get(&loc))
            .collect();
        let first = vals[0];
        if vals.iter().all(|v| *v == first) {
            continue;
        }
        let sort = if merged.local_is_seq.contains(&loc) {
            "(Seq Int)".to_owned()
        } else if merged.local_is_bool.contains(&loc) {
            "Bool".to_owned()
        } else if let Some(&fty) = merged.local_float_ty.get(&loc) {
            crate::verify::float_smt_sort(fty).to_owned()
        } else {
            "Int".to_owned()
        };
        let bounds = merged.local_bounds.get(&loc).cloned();
        let m = if let Some((_, ref cond, idx_t, idx_f)) = complementary
            && let (Some(vt), Some(vf)) = (vals[idx_t], vals[idx_f])
        {
            emit_complementary_merge_val(ctx, &sort, bounds, cond, vt, vf)
        } else {
            let m = ctx.alloc_sym(&sort);
            if let Some(b) = bounds {
                ctx.sym_bounds.insert(m.clone(), b);
            }
            for (edge, opt_v) in incoming.iter().zip(vals.iter()) {
                if let Some(v) = opt_v {
                    ctx.push_guarded_fact(&edge.reach_sym, format!("(= {m} {v})"));
                }
            }
            m
        };
        merged.local_expr.insert(loc, m);
    }

    // 2. Merge `field_expr` ONLY where values differ across incoming edges.
    let all_fields: BTreeSet<(Local, FieldIdx)> = incoming
        .iter()
        .flat_map(|e| e.env.field_expr.keys().copied())
        .collect();
    for key in all_fields {
        let vals: Vec<Option<&String>> = incoming
            .iter()
            .map(|e| e.env.field_expr.get(&key))
            .collect();
        let first = vals[0];
        if vals.iter().all(|v| *v == first) {
            continue;
        }
        let sort = merged
            .field_sort
            .get(&key)
            .cloned()
            .unwrap_or_else(|| "Int".to_owned());
        let bounds = merged.field_bounds.get(&key).cloned();
        let m = if let Some((_, ref cond, idx_t, idx_f)) = complementary
            && let (Some(vt), Some(vf)) = (vals[idx_t], vals[idx_f])
        {
            emit_complementary_merge_val(ctx, &sort, bounds, cond, vt, vf)
        } else {
            let m = ctx.alloc_sym(&sort);
            if let Some(b) = bounds {
                ctx.sym_bounds.insert(m.clone(), b);
            }
            for (edge, opt_v) in incoming.iter().zip(vals.iter()) {
                if let Some(v) = opt_v {
                    ctx.push_guarded_fact(&edge.reach_sym, format!("(= {m} {v})"));
                }
            }
            m
        };
        merged.field_expr.insert(key, m);
    }

    // 3. Merge `cell_val` ONLY where values differ across incoming edges.
    let all_cells: BTreeSet<(Local, Option<FieldIdx>)> = incoming
        .iter()
        .flat_map(|e| e.env.cell_val.keys().copied())
        .collect();
    for key in all_cells {
        let vals: Vec<Option<&String>> =
            incoming.iter().map(|e| e.env.cell_val.get(&key)).collect();
        let first = vals[0];
        if vals.iter().all(|v| *v == first) {
            continue;
        }
        let sort = merged
            .cell_inner_sort
            .get(&key)
            .cloned()
            .unwrap_or_else(|| "Int".to_owned());
        let bounds = merged
            .cell_inner_int_ty
            .get(&key)
            .map(|&ity| crate::verify::int_ty_bounds(ity, merged.pointer_width));
        let m = if let Some((_, ref cond, idx_t, idx_f)) = complementary
            && let (Some(vt), Some(vf)) = (vals[idx_t], vals[idx_f])
        {
            emit_complementary_merge_val(ctx, &sort, bounds, cond, vt, vf)
        } else {
            let m = ctx.alloc_sym(&sort);
            if let Some(b) = bounds {
                ctx.sym_bounds.insert(m.clone(), b);
            }
            for (edge, opt_v) in incoming.iter().zip(vals.iter()) {
                if let Some(v) = opt_v {
                    ctx.push_guarded_fact(&edge.reach_sym, format!("(= {m} {v})"));
                }
            }
            m
        };
        merged.cell_val.insert(key, m);
    }

    // 4. Keep `ref_alias`, `indexed_ref_alias`, `len_cache`, `len_of_slot` ONLY when identical across predecessors.
    merged
        .ref_alias
        .retain(|k, v| incoming.iter().all(|e| e.env.ref_alias.get(k) == Some(v)));
    merged.indexed_ref_alias.retain(|k, v| {
        incoming
            .iter()
            .all(|e| e.env.indexed_ref_alias.get(k) == Some(v))
    });
    merged
        .len_cache
        .retain(|k, v| incoming.iter().all(|e| e.env.len_cache.get(k) == Some(v)));
    let mut merged_len_slots = incoming[0].len_of_slot.clone();
    merged_len_slots.retain(|k, v| incoming.iter().all(|e| e.len_of_slot.get(k) == Some(v)));

    ctx.sync_to_env(&mut merged);
    (reach_b, None, merged, merged_len_slots)
}

/// Evaluates `expr` via `FormalEvalCtx`, returning `(domain ∧ expr)` SMT when `D(expr)` is non-trivial.
#[allow(clippy::too_many_arguments)]
fn eval_formal_with_domain(
    expr: &FormalExpr,
    cur_env: &SymEnv,
    entry_env: &SymEnv,
    func: &Function,
    ir: &IrModule,
    extra: &BTreeMap<String, String>,
    spec_lets: &BTreeMap<String, crate::expr::SpecLetBinding>,
    declared: &mut BTreeMap<String, String>,
    pointer_width: u32,
    domain_env: &crate::domain::DomainEnv,
    models: &[zil_syntax::formal::ModelFnDecl],
) -> Result<String, ExprError> {
    let mut ctx = FormalEvalCtx {
        cur: cur_env,
        entry: entry_env,
        func: Some(func),
        ir: Some(ir),
        extra,
        contrib_deltas: None,
        declared,
        bound_vars: BTreeMap::new(),
        qvar_counter: 0,
        allow_standalone_idents: false,
        allow_uninterpreted_calls: false,
    };
    let logic = ctx.lower_to_logic_with_models_and_lets(expr, models, spec_lets)?;
    let dom = crate::domain::domain_of_definition(&logic, domain_env);
    let val_smt = logic.emit_smt_for_width(pointer_width);
    if crate::domain::is_trivially_true(&dom) {
        Ok(val_smt)
    } else {
        let dom_smt = dom.emit_smt_for_width(pointer_width);
        Ok(format!("(and {dom_smt} {val_smt})"))
    }
}

/// Checks Step 1 (`Reach^-(s) => D(O, s)`) for every `stable O` expression at a reachable
/// suspension point BEFORE applying suspend havoc.
#[allow(clippy::too_many_arguments)]
fn check_stable_yield_pre_domains(
    input: &PassiveSsaInput<'_>,
    ctx: &mut PassiveSsaCtx,
    cur_env: &SymEnv,
    cur_reach: &str,
    point_label: &str,
    vcs: &mut Vec<PassiveSsaVc>,
    failed_expr_obs: &mut BTreeMap<String, String>,
    unsupported_obs: &mut BTreeMap<String, String>,
) {
    let empty_extra = BTreeMap::new();
    for (sidx, sexpr) in input.stable_exprs.iter().enumerate() {
        // Skip ADT type-level scope names like `Catalog.items` (no instance expression to check `D(O)`).
        if let FormalExpr::Field { base, name: fname } = sexpr
            && let FormalExpr::Ident(ty_name) = base.as_ref()
        {
            let is_real_adt = (0..input.ir.tys.adt_count()).any(|i| {
                let adt = input.ir.tys.adt(zil_ir::body::AdtId(i as u32));
                let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                (adt.name == *ty_name || short == ty_name)
                    && adt
                        .variants
                        .iter()
                        .any(|v| v.fields.iter().any(|f| f.name == *fname))
            });
            if is_real_adt {
                continue;
            }
        }
        let mut fctx = FormalEvalCtx {
            cur: cur_env,
            entry: input.entry_env,
            func: Some(input.func),
            ir: Some(input.ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut ctx.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let ob = format!(
            "stable_yield_pre::{}::s{sidx}_{point_label}",
            input.func.name
        );
        match fctx.lower_to_logic_with_models_and_lets(sexpr, &input.spec.models, input.spec_lets) {
            Ok(logic) => {
                let model_dom_env =
                    crate::domain::domain_env_for_models(&input.spec.models, input.pointer_width);
                let dom = crate::domain::domain_of_definition(&logic, &model_dom_env);
                if !crate::domain::is_trivially_true(&dom) {
                    let dom_smt = dom.emit_smt_for_width(input.pointer_width);
                    let concl = if cur_reach == "true" {
                        dom_smt
                    } else {
                        format!("(=> {cur_reach} {dom_smt})")
                    };
                    let vc = ctx.build_vc(ob.clone(), concl, None, false);
                    vcs.push(PassiveSsaVc {
                        obligation_key: ob.clone(),
                        clause_id: ob,
                        phase: "domain-stability",
                        program_point: format!("yield_pre::{point_label}::stable_{sidx}"),
                        vc,
                        trap_site: None,
                        is_no_trap: false,
                        over_approximated: cur_env.over_approximated,
                    });
                }
            }
            Err(ExprError::NameOrType(msg)) => {
                failed_expr_obs.entry(ob).or_insert(msg);
            }
            Err(ExprError::Unsupported(msg)) => {
                unsupported_obs.entry(ob).or_insert(msg);
            }
        }
    }
}

/// Applies suspend heap-version havoc while preserving arbitrary `stable O` expressions
/// (including `stable xs[0]`, `stable xs.len()`, etc.) across the suspension boundary:
/// `D(O, post) ∧ (O@post == O@pre)`.
fn apply_suspend_with_stable_exprs(
    input: &PassiveSsaInput<'_>,
    ctx: &mut PassiveSsaCtx,
    cur_env: &mut SymEnv,
    cur_reach: &str,
    len_of_slot: &mut BTreeMap<Local, (Local, Option<FieldIdx>)>,
) {
    let empty_extra = BTreeMap::new();
    let mut pre_evals: Vec<(&FormalExpr, String)> = Vec::new();
    for sexpr in input.stable_exprs {
        if let FormalExpr::Field { base, name: fname } = sexpr
            && let FormalExpr::Ident(ty_name) = base.as_ref()
        {
            let is_real_adt = (0..input.ir.tys.adt_count()).any(|i| {
                let adt = input.ir.tys.adt(zil_ir::body::AdtId(i as u32));
                let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                (adt.name == *ty_name || short == ty_name)
                    && adt
                        .variants
                        .iter()
                        .any(|v| v.fields.iter().any(|f| f.name == *fname))
            });
            if is_real_adt {
                continue;
            }
        }
        let mut fctx = FormalEvalCtx {
            cur: cur_env,
            entry: input.entry_env,
            func: Some(input.func),
            ir: Some(input.ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut ctx.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        if let Ok(logic) =
            fctx.lower_to_logic_with_models_and_lets(sexpr, &input.spec.models, input.spec_lets)
        {
            pre_evals.push((sexpr, logic.emit_smt_for_width(input.pointer_width)));
        }
    }

    ctx.sync_to_env(cur_env);
    let (h_fields, h_locals) =
        cur_env.advance_heap_version_at_suspend(input.func, input.ir, input.explicit_stables);
    ctx.sync_from_env(cur_env);
    for (b, fi) in h_fields {
        len_of_slot.retain(|_, s| *s != (b, Some(fi)));
    }
    for l in h_locals {
        len_of_slot.retain(|_, s| *s != (l, None));
    }

    for (sexpr, pre_smt) in pre_evals {
        let mut fctx = FormalEvalCtx {
            cur: cur_env,
            entry: input.entry_env,
            func: Some(input.func),
            ir: Some(input.ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut ctx.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        if let Ok(post_logic) =
            fctx.lower_to_logic_with_models_and_lets(sexpr, &input.spec.models, input.spec_lets)
        {
            let post_smt = post_logic.emit_smt_for_width(input.pointer_width);
            if post_smt != pre_smt {
                let model_dom_env =
                    crate::domain::domain_env_for_models(&input.spec.models, input.pointer_width);
                let dom = crate::domain::domain_of_definition(&post_logic, &model_dom_env);
                let eq = format!("(= {post_smt} {pre_smt})");
                let preserved = if crate::domain::is_trivially_true(&dom) {
                    eq
                } else {
                    format!("(and {} {eq})", dom.emit_smt_for_width(input.pointer_width))
                };
                ctx.push_guarded_fact(cur_reach, preserved);
            }
        }
    }
}

fn is_suspend_callee(callee: &Callee, may_suspend_fns: &BTreeSet<usize>) -> bool {
    match callee {
        Callee::Intrinsic(
            IntrinsicOp::YieldNow
            | IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::SelectRace
            | IntrinsicOp::TryJoin
            | IntrinsicOp::AsyncBlocking
            | IntrinsicOp::AsyncSleepUntil
            | IntrinsicOp::AsyncWaitI32
            | IntrinsicOp::AsyncWaitI64
            | IntrinsicOp::AsyncWaitTaskScope
            | IntrinsicOp::AsyncIoWait,
        ) => true,
        Callee::Direct(fid) => may_suspend_fns.contains(&fid.index()),
        _ => false,
    }
}

/// Alias-sound mutable call-argument havoc in Passive SSA (havocs `&mut`, `ScopePtr` across
/// distinct region parameters, `RawPtr`, interior pointers, and non-private `Cell`/`SyncCell`s).
fn havoc_mutable_call_args_passive(
    func: &Function,
    ir: &IrModule,
    callee: &Callee,
    args: &[Operand],
    env: &mut SymEnv,
    len_of_slot: &mut BTreeMap<Local, (Local, Option<FieldIdx>)>,
) {
    let mut touched_any_scope = false;
    let mut touched_any_cell = false;
    let mut havoced_any = false;
    for (ai, a) in args.iter().enumerate() {
        let (Operand::Copy(p) | Operand::Move(p)) = a else {
            continue;
        };
        let PlaceRoot::Local(arg_loc) = p.root else {
            continue;
        };
        let Some(ty_id) = func.body.locals.get(arg_loc.index()).map(|l| l.ty) else {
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
        ) || crate::verify::cell_inner_ty_info(&ir.tys, ty_id).is_some()
            || ty_may_mutate_interior(&ir.tys, ty_id, 0);
        if !is_mut {
            continue;
        }
        if crate::verify::cell_inner_ty_info(&ir.tys, ty_id).is_some() {
            touched_any_cell = true;
            if let Some(slot) = env.resolve_cell_slot(a) {
                env.havoc_cell_slot(slot);
                env.havoc_aliased_cells(slot);
                havoced_any = true;
            }
        }
        if matches!(
            ir.tys.get(ty_id),
            Some(TyKind::ScopePtr { .. } | TyKind::RawPtr { .. })
        ) || ty_may_mutate_interior(&ir.tys, ty_id, 0)
        {
            touched_any_scope = true;
            touched_any_cell = true;
        }
        if let Some(&(root, opt_fi)) = env.indexed_ref_alias.get(&arg_loc) {
            match opt_fi {
                Some(fi) => {
                    env.havoc_field(root, fi);
                    len_of_slot.retain(|_, s| *s != (root, Some(fi)));
                }
                None => {
                    env.fresh_sym_for_local(root);
                    env.len_cache.remove(&root);
                    len_of_slot.retain(|_, s| *s != (root, None));
                }
            }
            havoced_any = true;
            continue;
        }
        if let Some(&(root, Some(fi))) = env.ref_alias.get(&arg_loc) {
            env.havoc_field(root, fi);
            len_of_slot.retain(|_, s| *s != (root, Some(fi)));
            havoced_any = true;
            continue;
        }
        let root = env
            .ref_alias
            .get(&arg_loc)
            .map(|(r, _)| *r)
            .unwrap_or(arg_loc);
        if env.local_adt.contains_key(&root) {
            if let Callee::Direct(fid) = callee
                && let Some(written) = crate::sym_exec::callee_param_written_fields(ir, *fid, ai, 0)
            {
                if !written.is_empty() && env.local_is_scope_ptr.contains(&root) {
                    touched_any_scope = true;
                }
                for fi in written {
                    env.havoc_field(root, fi);
                    len_of_slot.retain(|_, s| *s != (root, Some(fi)));
                    havoced_any = true;
                }
            } else {
                env.havoc_all_fields_of(root);
                len_of_slot.retain(|_, (r, _)| *r != root);
                havoced_any = true;
            }
        } else {
            env.fresh_sym_for_local(root);
            env.len_cache.remove(&root);
            len_of_slot.retain(|_, s| *s != (root, None));
            havoced_any = true;
        }
    }
    if touched_any_scope {
        let scope_locals: Vec<Local> = env.local_is_scope_ptr.iter().copied().collect();
        for sl in scope_locals {
            if env.local_adt.contains_key(&sl) {
                env.havoc_all_fields_of(sl);
                len_of_slot.retain(|_, (r, _)| *r != sl);
            } else {
                env.fresh_sym_for_local(sl);
                env.len_cache.remove(&sl);
                len_of_slot.retain(|_, s| *s != (sl, None));
            }
            havoced_any = true;
        }
    }
    if touched_any_cell {
        let slots: Vec<(Local, Option<FieldIdx>)> = env
            .cell_val
            .keys()
            .copied()
            .filter(|s| !(env.cell_is_private_fresh.contains(&s.0) && s.1.is_none()))
            .collect();
        for s in slots {
            env.havoc_cell_slot(s);
            havoced_any = true;
        }
    }
    if havoced_any {
        env.over_approximated = true;
    }
}

fn ty_may_mutate_interior(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
    depth: usize,
) -> bool {
    use zil_ir::body::OpaqueTy;
    if depth > 6 {
        return true;
    }
    match tys.get(ty) {
        Some(TyKind::Unit | TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) | TyKind::Never) => {
            false
        }
        Some(TyKind::Ref { pointee, .. } | TyKind::Slice(pointee)) => {
            ty_may_mutate_interior(tys, *pointee, depth + 1)
        }
        Some(TyKind::Array { element, .. } | TyKind::Opaque(OpaqueTy::Vec { element })) => {
            ty_may_mutate_interior(tys, *element, depth + 1)
        }
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .any(|&e| ty_may_mutate_interior(tys, e, depth + 1)),
        Some(TyKind::Adt { adt, .. }) => tys.adt(*adt).variants.iter().any(|v| {
            v.fields
                .iter()
                .any(|f| ty_may_mutate_interior(tys, f.ty, depth + 1))
        }),
        _ => true,
    }
}

/// Runs the shared Passive SSA / DAG-merged VC generator over an acyclic Body-IR function.
pub(crate) fn execute_passive_ssa(input: &PassiveSsaInput<'_>) -> PassiveSsaOutput {
    let pw = normalize_pointer_width(input.pointer_width);
    let rpo = compute_acyclic_rpo(input.func);
    let mut ctx = PassiveSsaCtx::from_entry(input.entry_env, input.entry_facts);

    let mut incoming: BTreeMap<usize, Vec<IncomingEdge>> = BTreeMap::new();
    let mut entry_env_mut = input.entry_env.clone();
    ctx.sync_to_env(&mut entry_env_mut);
    incoming.insert(
        0,
        vec![IncomingEdge {
            reach_sym: "true".to_owned(),
            branch_origin: None,
            env: entry_env_mut,
            len_of_slot: BTreeMap::new(),
        }],
    );

    let mut return_edges: Vec<ReturnEdge> = Vec::new();
    let mut vcs: Vec<PassiveSsaVc> = Vec::new();
    let mut visited_inline_obs: BTreeSet<String> = BTreeSet::new();
    let mut failed_expr_obs: BTreeMap<String, String> = BTreeMap::new();
    let mut unsupported_obs: BTreeMap<String, String> = BTreeMap::new();
    let mut checked_trap_sites: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut unsupported_trap_sites: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut kernel_exists_witnesses: Vec<PassiveExistsWitness> = Vec::new();
    let mut nodes_visited = 0usize;
    let mut edges_emitted = 0usize;
    let mut merge_points = 0usize;

    for &bi in &rpo {
        let Some(inc) = incoming.remove(&bi) else {
            continue;
        };
        if inc.is_empty() {
            continue;
        }
        nodes_visited += 1;
        if inc.len() > 1 {
            merge_points += 1;
        }
        let (mut cur_reach, mut cur_branch_origin, mut cur_env, mut len_of_slot) =
            merge_incoming_edges(&mut ctx, inc);
        if cur_reach == "false" {
            continue;
        }

        let blk = &input.func.body.blocks[bi];

        let check_inline_at =
            |before_inst: usize,
             ctx: &mut PassiveSsaCtx,
             cur_env: &SymEnv,
             cur_reach: &str,
             visited_inline_obs: &mut BTreeSet<String>,
             vcs: &mut Vec<PassiveSsaVc>,
             failed_expr_obs: &mut BTreeMap<String, String>,
             unsupported_obs: &mut BTreeMap<String, String>| {
                let Some(checks) = input.point_checks.get(&(bi, before_inst)) else {
                    return;
                };
                let empty = BTreeMap::new();
                let model_dom_env = crate::domain::domain_env_for_models(&input.spec.models, pw);
                for chk in checks {
                    visited_inline_obs.insert(chk.obligation.clone());
                    if let Some(reason) = &cur_env.unsupported_rvalue_reason {
                        unsupported_obs
                            .entry(chk.obligation.clone())
                            .or_insert_with(|| reason.clone());
                        continue;
                    }
                    match eval_formal_with_domain(
                        &chk.expr,
                        cur_env,
                        input.entry_env,
                        input.func,
                        input.ir,
                        &empty,
                        input.spec_lets,
                        &mut ctx.declared,
                        pw,
                        &model_dom_env,
                        &input.spec.models,
                    ) {
                        Ok(concl_raw) => {
                            let concl = if cur_reach == "true" {
                                concl_raw
                            } else {
                                format!("(=> {cur_reach} {concl_raw})")
                            };
                            let vc = ctx.build_vc(
                                format!("{}::inline_assert", input.func.name),
                                concl,
                                None,
                                false,
                            );
                            vcs.push(PassiveSsaVc {
                                obligation_key: chk.obligation.clone(),
                                clause_id: chk.obligation.clone(),
                                phase: chk.phase_tag,
                                program_point: format!("bb{bi}::i{before_inst}::inline_assert"),
                                vc,
                                trap_site: None,
                                is_no_trap: false,
                                over_approximated: cur_env.over_approximated,
                            });
                        }
                        Err(ExprError::NameOrType(msg)) => {
                            failed_expr_obs.entry(chk.obligation.clone()).or_insert(msg);
                        }
                        Err(ExprError::Unsupported(msg)) => {
                            unsupported_obs.entry(chk.obligation.clone()).or_insert(msg);
                        }
                    }
                }
            };

        for (ii, inst) in blk.instructions.iter().enumerate() {
            check_inline_at(
                ii,
                &mut ctx,
                &cur_env,
                &cur_reach,
                &mut visited_inline_obs,
                &mut vcs,
                &mut failed_expr_obs,
                &mut unsupported_obs,
            );
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    // Risky-op splitting: R ∧ G (normal edge) vs R ∧ ¬G (failure edge)!
                    match cur_env.rvalue_trap_check(dest, value, input.func, input.ir) {
                        RvalueTrapCheck::NoTrap => {}
                        RvalueTrapCheck::Checked(tag, guard_smt) => {
                            if input.check_no_trap {
                                let ob =
                                    format!("no_trap::{}::bb{bi}_i{ii}_{tag}", input.func.name);
                                let concl = if cur_reach == "true" {
                                    guard_smt.clone()
                                } else {
                                    format!("(=> {cur_reach} {guard_smt})")
                                };
                                let vc = ctx.build_vc(ob.clone(), concl, None, false);
                                checked_trap_sites.insert((bi, ii));
                                vcs.push(PassiveSsaVc {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "no-trap-arith",
                                    program_point: format!("bb{bi}::i{ii}"),
                                    vc,
                                    trap_site: Some((bi, ii)),
                                    is_no_trap: true,
                                    over_approximated: cur_env.over_approximated,
                                });
                            }
                            // Normal continuation requires `cur_reach ∧ guard_smt` EVEN without `no_trap`!
                            cur_reach = ctx.and_reach(&cur_reach, &guard_smt);
                            cur_branch_origin = None;
                        }
                        RvalueTrapCheck::Unsupported(tag, reason) => {
                            cur_env.over_approximated = true;
                            if input.check_no_trap {
                                let ob =
                                    format!("no_trap::{}::bb{bi}_i{ii}_{tag}", input.func.name);
                                unsupported_obs.entry(ob).or_insert(reason);
                                checked_trap_sites.insert((bi, ii));
                                unsupported_trap_sites.insert((bi, ii));
                            }
                        }
                    }
                    ctx.sync_to_env(&mut cur_env);
                    cur_env.step_assign_with_ir(dest, value, Some(input.ir));
                    ctx.sync_from_env(&mut cur_env);
                    for pf in std::mem::take(&mut cur_env.pending_facts) {
                        ctx.push_guarded_fact(&cur_reach, pf);
                    }
                    if matches!(value, Rvalue::Len(_))
                        && let Some(l) = dest.as_local()
                        && let Some(sym) = cur_env.local_expr.get(&l).cloned()
                    {
                        ctx.push_guarded_fact(&cur_reach, format!("(>= {sym} 0)"));
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    ctx.sync_to_env(&mut cur_env);
                    cur_env.step_replace(place, value, *old);
                    ctx.sync_from_env(&mut cur_env);
                    for pf in std::mem::take(&mut cur_env.pending_facts) {
                        ctx.push_guarded_fact(&cur_reach, pf);
                    }
                }
                InstructionKind::Swap { left, right } => {
                    ctx.sync_to_env(&mut cur_env);
                    cur_env.step_swap(left, right);
                    ctx.sync_from_env(&mut cur_env);
                    for pf in std::mem::take(&mut cur_env.pending_facts) {
                        ctx.push_guarded_fact(&cur_reach, pf);
                    }
                }
                _ => {}
            }
            if inst.kind.effects().contains(Effect::Suspend) {
                check_stable_yield_pre_domains(
                    input,
                    &mut ctx,
                    &cur_env,
                    &cur_reach,
                    &format!("bb{bi}_i{ii}"),
                    &mut vcs,
                    &mut failed_expr_obs,
                    &mut unsupported_obs,
                );
                apply_suspend_with_stable_exprs(
                    input,
                    &mut ctx,
                    &mut cur_env,
                    &cur_reach,
                    &mut len_of_slot,
                );
            }
        }

        check_inline_at(
            blk.instructions.len(),
            &mut ctx,
            &cur_env,
            &cur_reach,
            &mut visited_inline_obs,
            &mut vcs,
            &mut failed_expr_obs,
            &mut unsupported_obs,
        );

        let term_idx = blk.instructions.len();
        match &blk.terminator {
            Terminator::Return { value } => {
                let ret_smt = cur_env.operand_smt(value);
                return_edges.push(ReturnEdge {
                    reach_sym: cur_reach,
                    branch_origin: cur_branch_origin,
                    ret_smt,
                    env: cur_env,
                });
                edges_emitted += 1;
            }
            Terminator::Goto { target } => {
                incoming
                    .entry(target.index())
                    .or_default()
                    .push(IncomingEdge {
                        reach_sym: cur_reach,
                        branch_origin: cur_branch_origin,
                        env: cur_env,
                        len_of_slot,
                    });
                edges_emitted += 1;
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                ..
            } => {
                let c = cur_env.operand_smt(cond);
                let guard = if *expected { c } else { format!("(not {c})") };
                if input.check_no_trap {
                    let ob = format!("no_trap::{}::bb{bi}_assert", input.func.name);
                    let concl = if cur_reach == "true" {
                        guard.clone()
                    } else {
                        format!("(=> {cur_reach} {guard})")
                    };
                    let vc = ctx.build_vc(ob.clone(), concl, None, false);
                    checked_trap_sites.insert((bi, term_idx));
                    vcs.push(PassiveSsaVc {
                        obligation_key: ob.clone(),
                        clause_id: ob,
                        phase: "no-trap-arith",
                        program_point: format!("bb{bi}::assert"),
                        vc,
                        trap_site: Some((bi, term_idx)),
                        is_no_trap: true,
                        over_approximated: cur_env.over_approximated,
                    });
                }
                let next_reach = ctx.and_reach(&cur_reach, &guard);
                incoming
                    .entry(target.index())
                    .or_default()
                    .push(IncomingEdge {
                        reach_sym: next_reach,
                        branch_origin: None,
                        env: cur_env,
                        len_of_slot,
                    });
                edges_emitted += 1;
            }
            Terminator::Trap(kind) => {
                if input.check_no_trap && *kind != zil_ir::body::TrapKind::Cancel {
                    let ob = format!("no_trap::{}::bb{bi}_trap", input.func.name);
                    let concl = format!("(not {cur_reach})");
                    let vc = ctx.build_vc(ob.clone(), concl, None, false);
                    checked_trap_sites.insert((bi, term_idx));
                    vcs.push(PassiveSsaVc {
                        obligation_key: ob.clone(),
                        clause_id: ob,
                        phase: "no-trap-arith",
                        program_point: format!("bb{bi}::trap"),
                        vc,
                        trap_site: Some((bi, term_idx)),
                        is_no_trap: true,
                        over_approximated: cur_env.over_approximated,
                    });
                }
                // Trap NEVER routes to normal `Return`!
            }
            Terminator::Unreachable => {}
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = cur_env.operand_smt(discr);
                let is_bool = cur_env.is_bool_operand(discr);
                if is_bool && (d_smt == "true" || d_smt == "false") {
                    let vt = d_smt == "true";
                    let chosen = arms
                        .iter()
                        .find(|(v, _)| (*v != 0) == vt)
                        .map(|(_, t)| t.index())
                        .unwrap_or_else(|| otherwise.index());
                    incoming.entry(chosen).or_default().push(IncomingEdge {
                        reach_sym: cur_reach,
                        branch_origin: cur_branch_origin,
                        env: cur_env,
                        len_of_slot,
                    });
                    edges_emitted += 1;
                    continue;
                }
                if arms.len() == 1 {
                    let (val, tgt) = arms[0];
                    let (cond_sym, arm_is_pos, arm_cond, else_cond) = if is_bool {
                        let c = ctx.define_bool(d_smt);
                        if val != 0 {
                            (c.clone(), true, c.clone(), format!("(not {c})"))
                        } else {
                            (c.clone(), false, format!("(not {c})"), c)
                        }
                    } else {
                        let c = ctx.define_bool(format!("(= {d_smt} {val})"));
                        (c.clone(), true, c.clone(), format!("(not {c})"))
                    };
                    let arm_reach = ctx.and_reach(&cur_reach, &arm_cond);
                    let else_reach = ctx.and_reach(&cur_reach, &else_cond);
                    incoming.entry(tgt.index()).or_default().push(IncomingEdge {
                        reach_sym: arm_reach,
                        branch_origin: Some((cur_reach.clone(), cond_sym.clone(), arm_is_pos)),
                        env: cur_env.clone(),
                        len_of_slot: len_of_slot.clone(),
                    });
                    incoming
                        .entry(otherwise.index())
                        .or_default()
                        .push(IncomingEdge {
                            reach_sym: else_reach,
                            branch_origin: Some((cur_reach, cond_sym, !arm_is_pos)),
                            env: cur_env,
                            len_of_slot,
                        });
                    edges_emitted += 2;
                } else {
                    let mut else_parts = Vec::with_capacity(arms.len());
                    for (val, tgt) in arms {
                        let cond = if is_bool {
                            if *val != 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            }
                        } else {
                            format!("(= {d_smt} {val})")
                        };
                        let neg_cond = if is_bool {
                            if *val == 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            }
                        } else {
                            format!("(not (= {d_smt} {val}))")
                        };
                        else_parts.push(neg_cond);
                        let arm_reach = ctx.and_reach(&cur_reach, &cond);
                        incoming.entry(tgt.index()).or_default().push(IncomingEdge {
                            reach_sym: arm_reach,
                            branch_origin: None,
                            env: cur_env.clone(),
                            len_of_slot: len_of_slot.clone(),
                        });
                        edges_emitted += 1;
                    }
                    let else_cond = if else_parts.is_empty() {
                        "true".to_owned()
                    } else if else_parts.len() == 1 {
                        else_parts[0].clone()
                    } else {
                        format!("(and {})", else_parts.join(" "))
                    };
                    let else_reach = ctx.and_reach(&cur_reach, &else_cond);
                    incoming
                        .entry(otherwise.index())
                        .or_default()
                        .push(IncomingEdge {
                            reach_sym: else_reach,
                            branch_origin: None,
                            env: cur_env,
                            len_of_slot,
                        });
                    edges_emitted += 1;
                }
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                ..
            } => {
                let is_susp = blk.terminator.effects().contains(Effect::Suspend)
                    || is_suspend_callee(callee, input.may_suspend_fns);
                if is_susp {
                    check_stable_yield_pre_domains(
                        input,
                        &mut ctx,
                        &cur_env,
                        &cur_reach,
                        &format!("bb{bi}_call"),
                        &mut vcs,
                        &mut failed_expr_obs,
                        &mut unsupported_obs,
                    );
                }

                ctx.sync_to_env(&mut cur_env);
                match callee {
                    Callee::Intrinsic(op) if cur_env.step_cell_intrinsic(*op, args, dest) => {}
                    Callee::Intrinsic(IntrinsicOp::VecNew) => {
                        if let Some(dl) = dest.as_local() {
                            cur_env
                                .local_expr
                                .insert(dl, "(as seq.empty (Seq Int))".to_owned());
                            cur_env.local_is_seq.insert(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecLen) => {
                        if let Some(dl) = dest.as_local() {
                            let sym = cur_env.fresh_sym_for_local(dl);
                            ctx.push_guarded_fact(&cur_reach, format!("(>= {sym} 0)"));
                            if let Some(a0) = args.first()
                                && let Some(ss) = cur_env.resolve_vec_slot(a0)
                            {
                                len_of_slot.insert(dl, ss);
                                if let Some(seq_s) = cur_env.read_vec_slot(ss) {
                                    ctx.seq_len_eqs.push((sym, seq_s));
                                }
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecPush) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(slot) = cur_env.resolve_vec_slot(a0)
                            && let Some(cur_s) = cur_env.read_vec_slot(slot)
                        {
                            let val_s = cur_env.operand_smt(a1);
                            cur_env.write_vec_slot(
                                slot,
                                format!("(seq.++ {cur_s} (seq.unit {val_s}))"),
                            );
                            len_of_slot.retain(|_, s| *s != slot);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecTruncate) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(slot) = cur_env.resolve_vec_slot(a0)
                            && let Some(cur_s) = cur_env.read_vec_slot(slot)
                        {
                            let new_len = cur_env.operand_smt(a1);
                            let trunc_s = format!(
                                "(ite (<= {new_len} 0) (as seq.empty (Seq Int)) (ite (< {new_len} (seq.len {cur_s})) (seq.extract {cur_s} 0 {new_len}) {cur_s}))"
                            );
                            cur_env.write_vec_slot(slot, trunc_s);
                            len_of_slot.retain(|_, s| *s != slot);
                        }
                        if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecPop) => {
                        if let Some(a0) = args.first()
                            && let Some(slot) = cur_env.resolve_vec_slot(a0)
                        {
                            match slot {
                                (r, Some(fi)) => {
                                    cur_env.havoc_field(r, fi);
                                }
                                (r, None) => {
                                    cur_env.fresh_sym_for_local(r);
                                }
                            }
                            len_of_slot.retain(|_, s| *s != slot);
                        }
                        if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(ss) = cur_env.resolve_vec_slot(a0)
                            && let Some(seq_s) = cur_env.read_vec_slot(ss)
                        {
                            let idx_s = cur_env.operand_smt(a1);
                            let guard =
                                format!("(and (<= 0 {idx_s}) (< {idx_s} (seq.len {seq_s})))");
                            if input.check_no_trap {
                                let ob = format!("no_trap::{}::bb{bi}_vec_bounds", input.func.name);
                                let concl = if cur_reach == "true" {
                                    guard.clone()
                                } else {
                                    format!("(=> {cur_reach} {guard})")
                                };
                                let vc = ctx.build_vc(ob.clone(), concl, None, false);
                                checked_trap_sites.insert((bi, term_idx));
                                vcs.push(PassiveSsaVc {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "no-trap-arith",
                                    program_point: format!("bb{bi}::vec_bounds"),
                                    vc,
                                    trap_site: Some((bi, term_idx)),
                                    is_no_trap: true,
                                    over_approximated: cur_env.over_approximated,
                                });
                            }
                            cur_reach = ctx.and_reach(&cur_reach, &guard);
                            cur_branch_origin = None;
                            if let Some(dl) = dest.as_local() {
                                cur_env
                                    .local_expr
                                    .insert(dl, format!("(seq.nth {seq_s} {idx_s})"));
                            }
                        } else if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => {
                        if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Direct(fid) => {
                        let mut handled = false;
                        if let Some(cf) = input.ir.functions.get(fid.index())
                            && let Some(dl) = dest.as_local()
                            && let Some(inlined) = inline_pure_callee_recursive(
                                input.ir,
                                cf,
                                &cur_env,
                                args,
                                pw,
                                0,
                                &mut ctx.declared,
                            )
                        {
                            for (gi, (gtag, gsmt)) in inlined.trap_guards.into_iter().enumerate() {
                                if input.check_no_trap {
                                    let ob = format!(
                                        "no_trap::{}::bb{bi}_callee_{gi}_{gtag}",
                                        input.func.name
                                    );
                                    let concl = if cur_reach == "true" {
                                        gsmt.clone()
                                    } else {
                                        format!("(=> {cur_reach} {gsmt})")
                                    };
                                    let vc = ctx.build_vc(ob.clone(), concl, None, false);
                                    checked_trap_sites.insert((bi, term_idx + gi));
                                    vcs.push(PassiveSsaVc {
                                        obligation_key: ob.clone(),
                                        clause_id: ob,
                                        phase: "no-trap-arith",
                                        program_point: format!("bb{bi}::callee_{gi}"),
                                        vc,
                                        trap_site: Some((bi, term_idx + gi)),
                                        is_no_trap: true,
                                        over_approximated: cur_env.over_approximated,
                                    });
                                }
                                cur_reach = ctx.and_reach(&cur_reach, &gsmt);
                                cur_branch_origin = None;
                            }
                            cur_env.local_expr.insert(dl, inlined.ret_smt);
                            handled = true;
                        }
                        if !handled {
                            if input.check_no_trap
                                && !fn_is_transitively_trap_free(
                                    input.ir,
                                    fid.index(),
                                    input.spec,
                                    pw,
                                    &mut BTreeSet::new(),
                                )
                            {
                                let cname = input
                                    .ir
                                    .functions
                                    .get(fid.index())
                                    .map(|f| f.name.as_str())
                                    .unwrap_or("unknown");
                                let ob =
                                    format!("no_trap::{}::bb{bi}_call_{cname}", input.func.name);
                                // Only fails if this call site is actually reachable!
                                let concl = format!("(not {cur_reach})");
                                let vc = ctx.build_vc(ob.clone(), concl, None, false);
                                checked_trap_sites.insert((bi, term_idx));
                                vcs.push(PassiveSsaVc {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "no-trap-arith",
                                    program_point: format!("bb{bi}::call_{cname}"),
                                    vc,
                                    trap_site: Some((bi, term_idx)),
                                    is_no_trap: true,
                                    over_approximated: cur_env.over_approximated,
                                });
                            }
                            havoc_mutable_call_args_passive(
                                input.func,
                                input.ir,
                                callee,
                                args,
                                &mut cur_env,
                                &mut len_of_slot,
                            );
                            if let Some(dl) = dest.as_local() {
                                cur_env.fresh_sym_for_local(dl);
                                if cur_env.local_adt.contains_key(&dl)
                                    && !cur_env.local_is_ref.contains(&dl)
                                    && !cur_env.local_is_scope_ptr.contains(&dl)
                                {
                                    cur_env.havoc_all_fields_of(dl);
                                }
                                let is_unit =
                                    input.func.body.locals.get(dl.index()).is_some_and(|ld| {
                                        matches!(input.ir.tys.get(ld.ty), Some(TyKind::Unit))
                                    });
                                if !is_unit {
                                    cur_env.over_approximated = true;
                                }
                            } else if crate::verify::place_has_index(dest) {
                                cur_env.havoc_place_container(dest);
                                cur_env.over_approximated = true;
                            } else if let PlaceRoot::Local(base) = dest.root
                                && let Some(fi) = crate::verify::first_field_proj_before_index(dest)
                            {
                                let root = cur_env
                                    .ref_alias
                                    .get(&base)
                                    .map(|(r, _)| *r)
                                    .unwrap_or(base);
                                cur_env.havoc_field(root, fi);
                                cur_env.havoc_aliased_scope_ptrs(root, Some(fi));
                                cur_env.over_approximated = true;
                            }
                        }
                    }
                    Callee::Intrinsic(op) => {
                        if input.check_no_trap && intrinsic_may_trap_under_no_trap(*op) {
                            let ob =
                                format!("no_trap::{}::bb{bi}_intrinsic_{op:?}", input.func.name);
                            let concl = format!("(not {cur_reach})");
                            let vc = ctx.build_vc(ob.clone(), concl, None, false);
                            checked_trap_sites.insert((bi, term_idx));
                            vcs.push(PassiveSsaVc {
                                obligation_key: ob.clone(),
                                clause_id: ob,
                                phase: "no-trap-arith",
                                program_point: format!("bb{bi}::intrinsic"),
                                vc,
                                trap_site: Some((bi, term_idx)),
                                is_no_trap: true,
                                over_approximated: cur_env.over_approximated,
                            });
                        }
                        havoc_mutable_call_args_passive(
                            input.func,
                            input.ir,
                            callee,
                            args,
                            &mut cur_env,
                            &mut len_of_slot,
                        );
                        if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                            let is_unit =
                                input.func.body.locals.get(dl.index()).is_some_and(|ld| {
                                    matches!(input.ir.tys.get(ld.ty), Some(TyKind::Unit))
                                });
                            if !is_unit {
                                cur_env.over_approximated = true;
                            }
                        }
                    }
                    Callee::Foreign(_)
                    | Callee::Indirect(_)
                    | Callee::DynSlot { .. }
                    | Callee::Closure { .. } => {
                        if input.check_no_trap {
                            let ob = format!("no_trap::{}::bb{bi}_indirect_call", input.func.name);
                            let concl = format!("(not {cur_reach})");
                            let vc = ctx.build_vc(ob.clone(), concl, None, false);
                            checked_trap_sites.insert((bi, term_idx));
                            vcs.push(PassiveSsaVc {
                                obligation_key: ob.clone(),
                                clause_id: ob,
                                phase: "no-trap-arith",
                                program_point: format!("bb{bi}::indirect_call"),
                                vc,
                                trap_site: Some((bi, term_idx)),
                                is_no_trap: true,
                                over_approximated: cur_env.over_approximated,
                            });
                        }
                        havoc_mutable_call_args_passive(
                            input.func,
                            input.ir,
                            callee,
                            args,
                            &mut cur_env,
                            &mut len_of_slot,
                        );
                        if let Some(dl) = dest.as_local() {
                            cur_env.fresh_sym_for_local(dl);
                            let is_unit =
                                input.func.body.locals.get(dl.index()).is_some_and(|ld| {
                                    matches!(input.ir.tys.get(ld.ty), Some(TyKind::Unit))
                                });
                            if !is_unit {
                                cur_env.over_approximated = true;
                            }
                        }
                    }
                }
                if is_susp {
                    apply_suspend_with_stable_exprs(
                        input,
                        &mut ctx,
                        &mut cur_env,
                        &cur_reach,
                        &mut len_of_slot,
                    );
                }
                ctx.sync_from_env(&mut cur_env);
                incoming
                    .entry(target.index())
                    .or_default()
                    .push(IncomingEdge {
                        reach_sym: cur_reach,
                        branch_origin: cur_branch_origin,
                        env: cur_env,
                        len_of_slot,
                    });
                edges_emitted += 1;
            }
        }
    }

    // Merge all normal `Return` edges into ONE unified Exit state!
    let ret_sort = smt_sort_for_ir_ty(&input.ir.tys, input.func.sig.result);
    let mut normal_exit_unreachable_static = false;
    let mut exit_reach_check_vc = None;
    if !return_edges.is_empty() && !input.ensures.is_empty() {
        let (reach_exit, ret_smt, exit_env) = if return_edges.len() == 1 {
            let only = return_edges.into_iter().next().unwrap();
            (only.reach_sym, only.ret_smt, only.env)
        } else {
            merge_points += 1;
            let comp_ret: Option<(String, usize, usize)> = if return_edges.len() == 2 {
                match (
                    &return_edges[0].branch_origin,
                    &return_edges[1].branch_origin,
                ) {
                    (Some((p0, c0, true)), Some((p1, c1, false))) if p0 == p1 && c0 == c1 => {
                        Some((c0.clone(), 0, 1))
                    }
                    (Some((p0, c0, false)), Some((p1, c1, true))) if p0 == p1 && c0 == c1 => {
                        Some((c0.clone(), 1, 0))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let ret_vals: Vec<(String, String)> = return_edges
                .iter()
                .map(|r| (r.reach_sym.clone(), r.ret_smt.clone()))
                .collect();
            let inc_for_exit: Vec<IncomingEdge> = return_edges
                .into_iter()
                .map(|r| IncomingEdge {
                    reach_sym: r.reach_sym,
                    branch_origin: r.branch_origin,
                    env: r.env,
                    len_of_slot: BTreeMap::new(),
                })
                .collect();
            let (reach_exit, _, exit_env, _) = merge_incoming_edges(&mut ctx, inc_for_exit);
            let first_ret = &ret_vals[0].1;
            let ret_sym = if ret_vals.iter().all(|(_, v)| v == first_ret) {
                first_ret.clone()
            } else if let Some((ref cond, idx_t, idx_f)) = comp_ret {
                let bounds = match input.ir.tys.get(input.func.sig.result) {
                    Some(TyKind::Int(ity)) => Some(crate::verify::int_ty_bounds(*ity, pw)),
                    _ => None,
                };
                emit_complementary_merge_val(
                    &mut ctx,
                    ret_sort,
                    bounds,
                    cond,
                    &ret_vals[idx_t].1,
                    &ret_vals[idx_f].1,
                )
            } else {
                let r = ctx.alloc_sym(ret_sort);
                if let Some(TyKind::Int(ity)) = input.ir.tys.get(input.func.sig.result) {
                    ctx.sym_bounds
                        .insert(r.clone(), crate::verify::int_ty_bounds(*ity, pw));
                }
                for (er, rv) in &ret_vals {
                    ctx.push_guarded_fact(er, format!("(= {r} {rv})"));
                }
                r
            };
            (reach_exit, ret_sym, exit_env)
        };

        if reach_exit == "false" {
            normal_exit_unreachable_static = true;
        } else if reach_exit != "true" {
            let mut reach_vc = ctx.build_vc(
                format!("{}::exit_reachability", input.func.name),
                "true".to_owned(),
                Some(ret_sort),
                false,
            );
            reach_vc.hypotheses.push(reach_exit.clone());
            reach_vc.logic = select_smt_logic(
                &reach_vc.declarations,
                &reach_vc.hypotheses,
                &reach_vc.conclusion,
            )
            .to_owned();
            exit_reach_check_vc = Some(reach_vc);
        }

        let mut extra = BTreeMap::new();
        extra.insert("result".to_owned(), ret_smt.clone());
        let mut ctx_hyps = Vec::with_capacity(ctx.sym_bounds.len() + ctx.defs.len());
        for (sym, (lo, hi)) in &ctx.sym_bounds {
            ctx_hyps.push(format!("(and (<= {lo} {sym}) (<= {sym} {hi}))"));
        }
        ctx_hyps.extend(ctx.defs.iter().cloned());
        for (ei, (ob, ens)) in input.ensures.iter().enumerate() {
            if exit_env.unsupported_rvalue_reason.is_none() {
                match try_find_spec_exists_witness(
                    ens,
                    &exit_env,
                    input.entry_env,
                    input.func,
                    input.ir,
                    &ret_smt,
                    &reach_exit,
                    &ctx.declared,
                    &ctx_hyps,
                    format!("{}::spec_ensures_exists_dom_{ei}", input.func.name),
                    pw,
                    &input.spec.models,
                    input.spec_lets,
                ) {
                    Ok(Some(witness)) => {
                        let premise_check_vc = if witness.domain_vc.is_none()
                            && !ctx_hyps.is_empty()
                        {
                            Some(ctx.build_vc(
                                format!("{}::spec_ensures_exists_premise_{ei}", input.func.name),
                                "true".to_owned(),
                                Some(ret_sort),
                                false,
                            ))
                        } else {
                            None
                        };
                        kernel_exists_witnesses.push(PassiveExistsWitness {
                            obligation_key: ob.clone(),
                            clause_id: ob.clone(),
                            program_point: format!("exit::ensures_{ei}"),
                            witness,
                            premise_check_vc,
                        });
                        continue;
                    }
                    Ok(None) => {}
                    Err(ExprError::NameOrType(msg)) => {
                        failed_expr_obs.entry(ob.clone()).or_insert(msg);
                        continue;
                    }
                    Err(ExprError::Unsupported(msg)) => {
                        unsupported_obs.entry(ob.clone()).or_insert(msg);
                        continue;
                    }
                }
            }
            let model_dom_env = crate::domain::domain_env_for_models(&input.spec.models, pw);
            match eval_formal_with_domain(
                ens,
                &exit_env,
                input.entry_env,
                input.func,
                input.ir,
                &extra,
                input.spec_lets,
                &mut ctx.declared,
                pw,
                &model_dom_env,
                &input.spec.models,
            ) {
                Ok(concl_raw) => {
                    if let Some(reason) = &exit_env.unsupported_rvalue_reason {
                        unsupported_obs
                            .entry(ob.clone())
                            .or_insert_with(|| reason.clone());
                        continue;
                    }
                    let concl = if reach_exit == "true" {
                        concl_raw
                    } else {
                        format!("(=> {reach_exit} {concl_raw})")
                    };
                    let vc = ctx.build_vc(
                        format!("{}::spec_ensures", input.func.name),
                        concl,
                        Some(ret_sort),
                        false,
                    );
                    vcs.push(PassiveSsaVc {
                        obligation_key: ob.clone(),
                        clause_id: ob.clone(),
                        phase: input.level_phase,
                        program_point: format!("exit::ensures_{ei}"),
                        vc,
                        trap_site: None,
                        is_no_trap: false,
                        over_approximated: exit_env.over_approximated,
                    });
                }
                Err(ExprError::NameOrType(msg)) => {
                    failed_expr_obs.entry(ob.clone()).or_insert(msg);
                }
                Err(ExprError::Unsupported(msg)) => {
                    unsupported_obs.entry(ob.clone()).or_insert(msg);
                }
            }
        }
    } else if return_edges.is_empty() && !input.ensures.is_empty() {
        // Every path terminated in `Trap` / `Unreachable` (no normal return exists):
        // normal postcondition holds vacuously on 0 reachable normal exits!
        normal_exit_unreachable_static = true;
        for (ei, (ob, _)) in input.ensures.iter().enumerate() {
            let vc = ctx.build_vc(
                format!("{}::spec_ensures_unreachable_exit", input.func.name),
                "true".to_owned(),
                Some(ret_sort),
                false,
            );
            vcs.push(PassiveSsaVc {
                obligation_key: ob.clone(),
                clause_id: ob.clone(),
                phase: input.level_phase,
                program_point: format!("exit::unreachable_{ei}"),
                vc,
                trap_site: None,
                is_no_trap: false,
                over_approximated: false,
            });
        }
    }

    let metrics = PassiveSsaMetrics {
        function: input.func.name.clone(),
        nodes: nodes_visited,
        edges: edges_emitted,
        merge_points,
        vc_count: vcs.len(),
    };
    record_passive_ssa_metrics(metrics.clone());
    PassiveSsaOutput {
        vcs,
        visited_inline_obs,
        failed_expr_obs,
        unsupported_obs,
        checked_trap_sites,
        unsupported_trap_sites,
        kernel_exists_witnesses,
        normal_exit_unreachable_static,
        exit_reach_check_vc,
        metrics,
    }
}
