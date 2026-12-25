//! Unified Body-IR Symbolic Execution Engine, Program-Point Anchor Binder, & Hoare Loop Inductor.
//!
//! Single source of truth replacing all three previous independent verification pipelines
//! (ordinary contracts, inline assertions/invariants, and `#protocol` state machines):
//! - **R1 (One `SymbolicState`)**: Every program point carries ONE unified state
//!   `(SymEnv, PathFacts, ProtocolGhosts, ObsFlags, ExecutionPhase)`.
//! - **R2 (One CFG Executor & One Hoare Loop Inductor)**: Ordinary `ensures`, inline `#assert` /
//!   `#invariant` / `#proof`, checked arithmetic `no_trap`, `#protocol` `after` / `ensures`, and
//!   `ensures_cancel` ALL run inside ONE CFG traversal and ONE 4-step Hoare loop rule
//!   (`P => I`, havoc complete write-set `W`, `I ∧ B => wp(S, I)`, `I_proved ∧ ¬B => exit`).
//! - **R3 (Body-IR Program-Point Binding)**: Inline `#assert`, `#proof`, and `#invariant` bind
//!   directly to Body-IR anchors (`Point { block, before_inst }` or `LoopInvariant { hdr }`);
//!   standalone AST path-condition inference has been deleted.
//! - **R4 (Unified Entry Preconditions, Versions & Write-Sets)**: `#spec` `requires` are loaded
//!   ONCE into the shared entry `SymbolicState` so ordinary contracts, inline assertions, and
//!   protocols observe identical preconditions and identical mutated field/local versions.
//! - **R5 (True `#invariant` Induction)**: User `#invariant` generates real Init + Preservation
//!   VCs; falsified invariants are NEVER assumed at loop exit.
//! - **R6 (Unified Typed Expression Lowering)**: All three paths evaluate formal expressions
//!   exclusively through [`crate::expr::FormalEvalCtx`] (fail-closed, exact machine integer
//!   quantifier bounds).
//! - **R7 (Per-Place `contribution(...)` Deltas)**: Every distinct `contribution(obj.field)` in
//!   `ensures_cancel` computes its own independent arithmetic delta `(- post_val pre_val)`.
//! - **R8 (First-Class `ExecutionPhase`)**: Distinguishes `Body`, `NormalCleanup` (`defer` on
//!   normal exit/return), and `CancelCleanup` (cancel unwind paths) directly from Body-IR spans
//!   and cancel edges.

use crate::classify::{FnSemanticProfile, classify_function};
use crate::expr::{
    ExprError, FormalEvalCtx, collect_all_contribution_targets, expr_has_contribution,
    field_name_for_adt_idx, find_adt_field_idx, inline_pure_fn_with_args, resolve_vec_source_slot,
    sanitize_smt_ident,
};
use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger, VerificationLevel};
use crate::protocol::{
    ProtocolMachine, audit_protocol_spec_clauses, check_domain_stability_with_type_aliases,
    collect_host_written_scopes, collect_written_ghost_vars, compile_after_transition,
    compile_protocol_machine, extract_domain_read_footprint, first_field_proj,
    stmts_branch_on_ident,
};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VcResult, check_vc};
use crate::spec_ir::{
    AstControlStep, AstNeighborHint, FnDeferInfo, FnFormalStmtRecord, SpecModule,
};
use crate::verify::{SymEnv, VerifyOptions, peel_adt_id, resolve_ir_function, split_path_segments};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_base::Span;
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, EdgeKind, FieldIdx, Function, InstructionKind, IntTy, IntrinsicOp, Local,
    Module as IrModule, Operand, PlaceRoot, Rvalue, Terminator, TyId, TyKind, UnOp,
};
use zil_syntax::ast;
use zil_syntax::formal::{
    AfterClause, AfterPhase, FormalBinOp, FormalClause, FormalExpr, FormalStmtNode, GhostStmt,
    ModelFnDecl, ProofStep,
};

// ============================================================================
// Part 1: Unified Program-Point State, ExecutionPhase, & Semantic Model IR
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionPhase {
    Body,
    NormalCleanup,
    CancelCleanup,
}

impl ExecutionPhase {
    fn matches_after(self, phase: AfterPhase) -> bool {
        match phase {
            AfterPhase::All => true,
            AfterPhase::Body => self == ExecutionPhase::Body,
            AfterPhase::Cleanup => {
                matches!(
                    self,
                    ExecutionPhase::NormalCleanup | ExecutionPhase::CancelCleanup
                )
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ObsFlags {
    pub cancelled: String,
    pub inactive: String,
    pub rejected: String,
}

impl ObsFlags {
    fn init() -> Self {
        Self {
            cancelled: "false".to_owned(),
            inactive: "false".to_owned(),
            rejected: "false".to_owned(),
        }
    }

    fn or_bool(cur: &str, add: &str) -> String {
        if cur == "true" || add == "true" {
            "true".to_owned()
        } else if cur == "false" {
            add.to_owned()
        } else if add == "false" {
            cur.to_owned()
        } else {
            format!("(or {cur} {add})")
        }
    }
}

type VecSlot = (Local, Option<FieldIdx>);
type SliceVecInfo = (VecSlot, String, String, ModelTransform);

/// Semantic model transform over a source sequence (R9/Issue ⑨): carries the REAL SMT
/// element predicate `pred_smt` over canonical element fields (`__elem_<field>`), NOT
/// just an opaque AST hash!
#[derive(Clone, Debug)]
pub(crate) struct ModelTransform {
    /// Canonical SMT boolean predicate over element fields (`"true"`, `"(= __elem_seq_no 1)"`,
    /// `"(pred_matches_query __elem req_query)"`, etc.).
    pub pred_smt: String,
    /// Declarations referenced by `pred_smt` (e.g. `__elem_seq_no -> Int`).
    pub pred_decls: BTreeMap<String, String>,
    /// Extracted field name (`Some("seq_no")`, `Some("id")`, or `None` for identity).
    pub map_field: Option<String>,
    /// Canonical SMT symbol tag (unified whenever two transforms are proved SMT-equivalent!).
    pub op_tag: String,
}

impl ModelTransform {
    fn slice_sym(&self, src_key: &str, lo_key: &str, hi_key: &str) -> String {
        format!("mseq_{}_{src_key}_{lo_key}_{hi_key}", self.op_tag)
    }
}

#[derive(Clone, Debug)]
struct SpecModelBinding {
    var_name: String,
    src_slot: VecSlot,
    src_key: String,
    transform: ModelTransform,
}

/// THE ONE unified program-point symbolic state shared across ordinary contracts,
/// inline `#assert`/`#invariant`/`#proof`, checked arithmetic `no_trap`, and `#protocol`s (R1).
#[derive(Clone, Debug)]
pub(crate) struct SymbolicState {
    pub env: SymEnv,
    pub facts: Vec<String>,
    /// Ghost state per active protocol instance attached to the function.
    pub proto_ghosts: Vec<BTreeMap<String, String>>,
    /// Observation flags per active protocol instance.
    pub proto_obs: Vec<ObsFlags>,
    pub phase: ExecutionPhase,
    /// Auxiliary CFG value tracking shared by loop induction and protocols.
    pub len_of_slot: BTreeMap<Local, VecSlot>,
    pub borrowed_elem: BTreeMap<Local, (VecSlot, String)>,
    pub cancel_check_locals: BTreeSet<Local>,
    pub guard_check_locals: BTreeMap<Local, String>,
    pub neg_of_local: BTreeMap<Local, Local>,
    pub cb_result_locals: BTreeSet<Local>,
    pub slice_vec_info: BTreeMap<Local, SliceVecInfo>,
    pub slice_axioms_emitted: BTreeSet<String>,
    /// Lazy `(len_sym, seq_smt)` equalities recorded by `VecLen` — emitted in `make_vc` ONLY
    /// when a VC references `(seq.len ...)` so `cvc5` Alethe never triggers spurious `:rule hole`
    /// sequence-length lemmas on pure sequence/integer VCs.
    pub seq_len_eqs: Vec<(String, String)>,
}

/// An inline formal statement anchored onto a concrete Body-IR program point (R3).
#[derive(Clone, Debug)]
struct InlineCheck {
    obligation: String,
    expr: FormalExpr,
    phase_tag: &'static str,
}

#[derive(Clone, Debug)]
struct LoopInvariantCheck {
    obligation: String,
    expr: FormalExpr,
}

/// One validated `#protocol` `satisfies` attachment bound to a function.
#[derive(Clone, Debug)]
struct ProtocolBinding {
    sat_obligation: String,
    cb_name: String,
    machine: ProtocolMachine,
    proto_arg_exprs: BTreeMap<String, FormalExpr>,
    expected_id_smt: Option<String>,
    guard_cb_params: BTreeSet<Local>,
}

/// Aggregated obligations for ONE Body-IR `Function` (`FuncId`), verified together in
/// ONE unified symbolic pass (R1/R2/R4).
#[derive(Default)]
struct FnWorkItem {
    requires: Vec<FormalExpr>,
    ensures: Vec<(String, FormalExpr)>, // (obligation_name, expr)
    ensures_cancel: Vec<(String, FormalExpr)>,
    spec_let_exprs: BTreeMap<String, FormalExpr>,
    model_bindings: Vec<SpecModelBinding>,
    protocols: Vec<ProtocolBinding>,
    inline_records: Vec<(String, FnFormalStmtRecord, &'static str)>,
    check_no_trap: bool,
    no_trap_obs: Vec<String>,
    defer_info: FnDeferInfo,
    uses_unsafe_or_ffi: bool,
}

// ============================================================================
// Part 2: Natural Loops, RPO, & Body-IR Program-Point Anchor Binder (R3)
// ============================================================================

fn compute_rpo(func: &Function) -> Vec<usize> {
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

fn compute_natural_loops(func: &Function) -> BTreeMap<usize, BTreeSet<usize>> {
    let n = func.body.blocks.len();
    if n == 0 {
        return BTreeMap::new();
    }
    let mut reachable = BTreeSet::new();
    let mut q = VecDeque::new();
    reachable.insert(0usize);
    q.push_back(0usize);
    let mut preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    while let Some(bi) = q.pop_front() {
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                let t = tgt.index();
                preds.entry(t).or_default().push(bi);
                if reachable.insert(t) {
                    q.push_back(t);
                }
            }
        }
    }

    let mut dom: Vec<BTreeSet<usize>> = vec![reachable.clone(); n];
    dom[0] = [0usize].into_iter().collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &reachable {
            if b == 0 {
                continue;
            }
            let mut inter: Option<BTreeSet<usize>> = None;
            if let Some(ps) = preds.get(&b) {
                for &p in ps {
                    if !reachable.contains(&p) {
                        continue;
                    }
                    inter = Some(match inter {
                        None => dom[p].clone(),
                        Some(cur) => cur.intersection(&dom[p]).copied().collect(),
                    });
                }
            }
            let mut new_dom = inter.unwrap_or_default();
            new_dom.insert(b);
            if new_dom != dom[b] {
                dom[b] = new_dom;
                changed = true;
            }
        }
    }

    let mut back_edges: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &bi in &reachable {
        for (ek, tgt) in func.body.blocks[bi].terminator.edges() {
            if ek != EdgeKind::CallCancel {
                let hdr = tgt.index();
                if dom[bi].contains(&hdr) {
                    back_edges.entry(hdr).or_default().push(bi);
                }
            }
        }
    }

    let mut out = BTreeMap::new();
    for (hdr, srcs) in back_edges {
        let mut loop_blocks = BTreeSet::new();
        loop_blocks.insert(hdr);
        let mut stack = srcs;
        while let Some(b) = stack.pop() {
            if loop_blocks.insert(b)
                && let Some(ps) = preds.get(&b)
            {
                for &p in ps {
                    if reachable.contains(&p) && !loop_blocks.contains(&p) {
                        stack.push(p);
                    }
                }
            }
        }
        out.insert(hdr, loop_blocks);
    }
    out
}

fn compute_cancel_unwind_blocks(func: &Function) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut q = VecDeque::new();
    for blk in &func.body.blocks {
        if let Terminator::Call {
            cancel: Some(c), ..
        } = &blk.terminator
            && out.insert(c.index())
        {
            q.push_back(c.index());
        }
    }
    while let Some(bi) = q.pop_front() {
        if let Some(blk) = func.body.blocks.get(bi) {
            for (_, tgt) in blk.terminator.edges() {
                if out.insert(tgt.index()) {
                    q.push_back(tgt.index());
                }
            }
        }
    }
    out
}

fn span_nonempty(s: Span) -> bool {
    s.end > s.start
}

fn span_contains(outer: Span, inner: Span) -> bool {
    span_nonempty(outer)
        && span_nonempty(inner)
        && outer.file == inner.file
        && inner.start >= outer.start
        && inner.end <= outer.end
}

fn span_overlaps(a: Span, b: Span) -> bool {
    span_nonempty(a) && span_nonempty(b) && a.file == b.file && a.start < b.end && b.start < a.end
}

fn func_has_real_spans(func: &Function) -> bool {
    func.body.blocks.iter().any(|b| {
        span_nonempty(b.terminator_span) || b.instructions.iter().any(|i| span_nonempty(i.span))
    })
}

fn block_has_span_in(func: &Function, bi: usize, range: Span) -> bool {
    let Some(blk) = func.body.blocks.get(bi) else {
        return false;
    };
    span_overlaps(range, blk.terminator_span)
        || blk
            .instructions
            .iter()
            .any(|i| span_overlaps(range, i.span))
}

fn loop_exit_block(func: &Function, loop_blocks: &BTreeSet<usize>) -> Option<usize> {
    for &bi in loop_blocks {
        if let Some(blk) = func.body.blocks.get(bi) {
            for (ek, tgt) in blk.terminator.edges() {
                if ek != EdgeKind::CallCancel && !loop_blocks.contains(&tgt.index()) {
                    return Some(tgt.index());
                }
            }
        }
    }
    None
}

fn find_loop_header_for_ast(
    func: &Function,
    rpo: &[usize],
    natural_loops: &BTreeMap<usize, BTreeSet<usize>>,
    has_real_spans: bool,
    loop_span: Span,
    loop_ord: usize,
) -> Option<usize> {
    if has_real_spans && span_nonempty(loop_span) {
        let mut candidates: Vec<(usize, usize)> = natural_loops
            .iter()
            .filter(|(_, blks)| {
                blks.iter()
                    .any(|&bi| block_has_span_in(func, bi, loop_span))
            })
            .map(|(&hdr, blks)| (blks.len(), hdr))
            .collect();
        candidates.sort_unstable();
        if let Some(&(_, hdr)) = candidates.first() {
            return Some(hdr);
        }
    }
    let ordered_hdrs: Vec<usize> = rpo
        .iter()
        .copied()
        .filter(|b| natural_loops.contains_key(b))
        .collect();
    ordered_hdrs
        .get(loop_ord)
        .copied()
        .or_else(|| ordered_hdrs.first().copied())
}

fn reachable_in_subset(
    func: &Function,
    start: usize,
    allowed: &BTreeSet<usize>,
    stop_set: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut q = VecDeque::new();
    if allowed.contains(&start) {
        out.insert(start);
        q.push_back(start);
    }
    while let Some(bi) = q.pop_front() {
        let Some(blk) = func.body.blocks.get(bi) else {
            continue;
        };
        for (ek, tgt) in blk.terminator.edges() {
            if ek == EdgeKind::CallCancel {
                continue;
            }
            let t = tgt.index();
            if allowed.contains(&t) && !stop_set.contains(&t) && out.insert(t) {
                q.push_back(t);
            }
        }
    }
    out
}

fn find_branch_exclusive_blocks(
    func: &Function,
    chosen: usize,
    others: &[usize],
    allowed: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let empty = BTreeSet::new();
    let r_chosen = reachable_in_subset(func, chosen, allowed, &empty);
    let mut r_others = BTreeSet::new();
    for &o in others {
        r_others.extend(reachable_in_subset(func, o, allowed, &empty));
    }
    // Join blocks are reachable from BOTH `chosen` and at least one sibling branch (excluding `chosen` itself).
    let mut join: BTreeSet<usize> = r_chosen.intersection(&r_others).copied().collect();
    join.remove(&chosen);
    let mut exclusive = reachable_in_subset(func, chosen, allowed, &join);
    if allowed.contains(&chosen) {
        exclusive.insert(chosen);
    }
    exclusive
}

fn switch_true_false_targets(
    arms: &[(u128, zil_ir::body::BlockId)],
    otherwise: usize,
) -> (usize, usize) {
    let t_bb = arms
        .iter()
        .find(|(v, _)| *v != 0)
        .map(|(_, b)| b.index())
        .unwrap_or(otherwise);
    let f_bb = arms
        .iter()
        .find(|(v, _)| *v == 0)
        .map(|(_, b)| b.index())
        .unwrap_or(otherwise);
    (t_bb, f_bb)
}

/// Anchors an inline `#assert` / `#proof { assert }` / `#ghost assert` statement directly
/// onto an exact `(block, before_inst)` Body-IR program point (R3).
fn bind_inline_point(
    func: &Function,
    ir: &IrModule,
    rpo: &[usize],
    natural_loops: &BTreeMap<usize, BTreeSet<usize>>,
    rec: &FnFormalStmtRecord,
) -> Option<(usize, usize)> {
    let has_real = func_has_real_spans(func);
    let mut allowed: BTreeSet<usize> = rpo.iter().copied().collect();

    // 1. Narrow `allowed` along the enclosing AST control-flow path (if/else/match/while).
    for step in &rec.control_path {
        match step {
            AstControlStep::Closure { .. } => {}
            AstControlStep::WhileBody {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) = find_loop_header_for_ast(
                    func,
                    rpo,
                    natural_loops,
                    has_real,
                    *loop_span,
                    *loop_ord,
                ) && let Some(blks) = natural_loops.get(&hdr)
                {
                    let mut body_only = blks.clone();
                    if body_only.len() > 1 {
                        body_only.remove(&hdr);
                    }
                    let inter: BTreeSet<usize> =
                        allowed.intersection(&body_only).copied().collect();
                    if !inter.is_empty() {
                        allowed = inter;
                    }
                }
            }
            AstControlStep::IfThen {
                cond_span,
                if_span,
                if_ord,
            }
            | AstControlStep::IfElse {
                cond_span,
                if_span,
                if_ord,
            } => {
                let is_then = matches!(step, AstControlStep::IfThen { .. });
                let switches: Vec<usize> = rpo
                    .iter()
                    .copied()
                    .filter(|&bi| {
                        allowed.contains(&bi)
                            && matches!(func.body.blocks[bi].terminator, Terminator::Switch { .. })
                    })
                    .collect();
                let sw_bb = if has_real {
                    switches
                        .iter()
                        .copied()
                        .find(|&bi| {
                            let ts = func.body.blocks[bi].terminator_span;
                            span_overlaps(*cond_span, ts)
                        })
                        .or_else(|| {
                            switches.iter().copied().find(|&bi| {
                                let ts = func.body.blocks[bi].terminator_span;
                                span_contains(*if_span, ts)
                                    && (!span_nonempty(rec.span) || ts.start <= rec.span.start)
                            })
                        })
                        .or_else(|| switches.get(*if_ord).copied())
                } else {
                    switches
                        .get(*if_ord)
                        .copied()
                        .or_else(|| switches.first().copied())
                };
                if let Some(sb) = sw_bb
                    && let Terminator::Switch {
                        arms, otherwise, ..
                    } = &func.body.blocks[sb].terminator
                {
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    let (chosen, other) = if is_then { (t_bb, f_bb) } else { (f_bb, t_bb) };
                    let narrowed = find_branch_exclusive_blocks(func, chosen, &[other], &allowed);
                    if !narrowed.is_empty() {
                        allowed = narrowed;
                    }
                }
            }
            AstControlStep::MatchArm {
                scrut_span,
                match_ord,
                arm_idx,
                arm_span,
                lit_val,
            } => {
                let switches: Vec<usize> = rpo
                    .iter()
                    .copied()
                    .filter(|&bi| {
                        allowed.contains(&bi)
                            && matches!(func.body.blocks[bi].terminator, Terminator::Switch { .. })
                    })
                    .collect();
                let sw_bb = if has_real {
                    switches
                        .iter()
                        .copied()
                        .find(|&bi| {
                            span_overlaps(*scrut_span, func.body.blocks[bi].terminator_span)
                        })
                        .or_else(|| switches.get(*match_ord).copied())
                        .or_else(|| switches.first().copied())
                } else {
                    switches
                        .get(*match_ord)
                        .copied()
                        .or_else(|| switches.first().copied())
                };
                if let Some(sb) = sw_bb
                    && let Terminator::Switch {
                        arms, otherwise, ..
                    } = &func.body.blocks[sb].terminator
                {
                    let all_targets: Vec<usize> = arms
                        .iter()
                        .map(|(_, b)| b.index())
                        .chain(std::iter::once(otherwise.index()))
                        .collect();
                    let chosen = lit_val
                        .and_then(|v| {
                            arms.iter()
                                .find(|(av, _)| *av == v as u128)
                                .map(|(_, b)| b.index())
                        })
                        .or_else(|| {
                            if has_real && span_nonempty(*arm_span) {
                                all_targets
                                    .iter()
                                    .copied()
                                    .find(|&t| block_has_span_in(func, t, *arm_span))
                            } else {
                                None
                            }
                        })
                        .or_else(|| arms.get(*arm_idx).map(|(_, b)| b.index()))
                        .unwrap_or_else(|| otherwise.index());
                    let others: Vec<usize> =
                        all_targets.into_iter().filter(|&t| t != chosen).collect();
                    let narrowed = find_branch_exclusive_blocks(func, chosen, &others, &allowed);
                    if !narrowed.is_empty() {
                        allowed = narrowed;
                    }
                }
            }
        }
    }

    let ordered_allowed: Vec<usize> = rpo
        .iter()
        .copied()
        .filter(|b| allowed.contains(b))
        .collect();
    if ordered_allowed.is_empty() {
        return None;
    }

    // 2. Pinpoint exact `(block, before_inst)` inside `ordered_allowed`.
    // 2a. Real-span lowered Body IR (exact source spans from `zil-typeck`).
    if has_real {
        if let Some((next_span, next_hint)) = &rec.next_stmt
            && span_nonempty(*next_span)
        {
            if let AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } = next_hint
                && let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, true, *loop_span, *loop_ord)
            {
                return Some((hdr, 0));
            }
            for &bi in &ordered_allowed {
                let blk = &func.body.blocks[bi];
                for (ii, inst) in blk.instructions.iter().enumerate() {
                    if span_overlaps(*next_span, inst.span) {
                        return Some((bi, ii));
                    }
                }
                if span_overlaps(*next_span, blk.terminator_span) {
                    return Some((bi, blk.instructions.len()));
                }
            }
        }
        if let Some((prev_span, prev_hint)) = &rec.prev_stmt
            && span_nonempty(*prev_span)
        {
            if let AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } = prev_hint
                && let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, true, *loop_span, *loop_ord)
                && let Some(blks) = natural_loops.get(&hdr)
                && let Some(exit_bb) = loop_exit_block(func, blks)
            {
                return Some((exit_bb, 0));
            }
            let mut last_match: Option<(usize, usize)> = None;
            for &bi in &ordered_allowed {
                let blk = &func.body.blocks[bi];
                for (ii, inst) in blk.instructions.iter().enumerate() {
                    if span_overlaps(*prev_span, inst.span) {
                        last_match = Some((bi, ii + 1));
                    }
                }
                if span_overlaps(*prev_span, blk.terminator_span) {
                    match &blk.terminator {
                        Terminator::Call { target, .. } | Terminator::Goto { target } => {
                            last_match = Some((target.index(), 0));
                        }
                        _ => {
                            last_match = Some((bi, blk.instructions.len()));
                        }
                    }
                }
            }
            if let Some(pt) = last_match {
                return Some(pt);
            }
        }
        return Some((ordered_allowed[0], 0));
    }

    // 2b. Zero-span synthetic Body IR: structural neighbor matching (never guessing AST values!).
    if let Some((_, prev_hint)) = &rec.prev_stmt {
        match prev_hint {
            AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, false, *loop_span, *loop_ord)
                    && let Some(blks) = natural_loops.get(&hdr)
                    && let Some(exit_bb) = loop_exit_block(func, blks)
                {
                    return Some((exit_bb, 0));
                }
            }
            AstNeighborHint::AssignField { base, field } => {
                if let Some(pt) =
                    find_last_field_assign_point(func, ir, &ordered_allowed, base, field)
                {
                    return Some(pt);
                }
            }
            AstNeighborHint::AssignLocal(name) => {
                if let Some(pt) = find_last_local_assign_point(func, &ordered_allowed, name) {
                    return Some(pt);
                }
            }
            AstNeighborHint::CallIdent(cname) => {
                if let Some(pt) = find_after_call_ident_point(func, ir, &ordered_allowed, cname) {
                    return Some(pt);
                }
            }
            AstNeighborHint::IfStmt { .. } | AstNeighborHint::Return | AstNeighborHint::Other => {}
        }
    }
    if let Some((_, next_hint)) = &rec.next_stmt {
        match next_hint {
            AstNeighborHint::CallIdent(cname) => {
                if let Some(pt) = find_before_call_ident_point(func, ir, &ordered_allowed, cname) {
                    return Some(pt);
                }
            }
            AstNeighborHint::Return => {
                for &bi in &ordered_allowed {
                    let blk = &func.body.blocks[bi];
                    if matches!(blk.terminator, Terminator::Return { .. }) {
                        return Some((bi, blk.instructions.len()));
                    }
                }
            }
            AstNeighborHint::AssignField { base, field } => {
                if let Some((bi, ii)) =
                    find_last_field_assign_point(func, ir, &ordered_allowed, base, field)
                {
                    return Some((bi, ii.saturating_sub(1)));
                }
            }
            AstNeighborHint::AssignLocal(name) => {
                if let Some((bi, ii)) = find_last_local_assign_point(func, &ordered_allowed, name) {
                    return Some((bi, ii.saturating_sub(1)));
                }
            }
            AstNeighborHint::WhileLoop {
                loop_span,
                loop_ord,
            } => {
                if let Some(hdr) =
                    find_loop_header_for_ast(func, rpo, natural_loops, false, *loop_span, *loop_ord)
                {
                    return Some((hdr, 0));
                }
            }
            AstNeighborHint::IfStmt { .. } | AstNeighborHint::Other => {}
        }
    }
    Some((ordered_allowed[0], 0))
}

fn find_last_field_assign_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    base: &str,
    field: &str,
) -> Option<(usize, usize)> {
    let mut found = None;
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if let InstructionKind::Assign { dest, .. } = &inst.kind
                && let PlaceRoot::Local(loc) = dest.root
                && let Some(fi) = first_field_proj(dest)
                && let Some(ld) = func.body.locals.get(loc.index())
                && ld.name.as_deref() == Some(base)
                && find_adt_field_idx(ir, ld.ty, field) == Some(fi)
            {
                found = Some((bi, ii + 1));
            }
        }
    }
    found
}

fn find_last_local_assign_point(
    func: &Function,
    blocks: &[usize],
    name: &str,
) -> Option<(usize, usize)> {
    let mut found = None;
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        for (ii, inst) in blk.instructions.iter().enumerate() {
            if let InstructionKind::Assign { dest, .. } = &inst.kind
                && let Some(loc) = dest.as_local()
                && func
                    .body
                    .locals
                    .get(loc.index())
                    .and_then(|d| d.name.as_deref())
                    == Some(name)
            {
                found = Some((bi, ii + 1));
            }
        }
    }
    found
}

fn callee_matches_name(func: &Function, ir: &IrModule, callee: &Callee, target: &str) -> bool {
    match callee {
        Callee::Direct(fid) => ir.functions.get(fid.index()).is_some_and(|f| {
            f.name == target || f.name.split(['.', ':']).next_back() == Some(target)
        }),
        Callee::DynSlot { object, .. } | Callee::Indirect(object) => {
            if let Operand::Copy(p) | Operand::Move(p) = object
                && let Some(loc) = p.as_local()
            {
                return func
                    .body
                    .locals
                    .get(loc.index())
                    .and_then(|d| d.name.as_deref())
                    == Some(target);
            }
            false
        }
        _ => false,
    }
}

fn find_before_call_ident_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    cname: &str,
) -> Option<(usize, usize)> {
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        if let Terminator::Call { callee, .. } = &blk.terminator
            && callee_matches_name(func, ir, callee, cname)
        {
            return Some((bi, blk.instructions.len()));
        }
    }
    None
}

fn find_after_call_ident_point(
    func: &Function,
    ir: &IrModule,
    blocks: &[usize],
    cname: &str,
) -> Option<(usize, usize)> {
    for &bi in blocks {
        let blk = &func.body.blocks[bi];
        if let Terminator::Call { callee, target, .. } = &blk.terminator
            && callee_matches_name(func, ir, callee, cname)
        {
            return Some((target.index(), 0));
        }
    }
    None
}

// ============================================================================
// Part 3: Callable Validation (Issue ⑧) & Semantic Model Equivalence (Issue ⑨)
// ============================================================================

/// Returns `Some(arity)` iff `ty` is genuinely callable (`Dyn`, `BoxDyn`, `FnPtr`, `Closure`
/// after peeling refs/scope ptrs), using exact `ClosureDef` arity from `TyTable` (R8!).
/// Returns `None` for non-callable types such as `i64`, `bool`, or plain structs!
fn callable_ty_info(tys: &zil_ir::body::TyTable, mut ty: TyId) -> Option<Option<usize>> {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => {
                let arity = tys.dyn_def(*def).slots.first().map(|s| s.params.len());
                return Some(arity);
            }
            Some(TyKind::FnPtr { params, .. }) => return Some(Some(params.len())),
            Some(TyKind::Closure { def, .. }) => {
                return Some(tys.closure(*def).map(|c| c.params.len()));
            }
            _ => return None,
        }
    }
    None
}

/// Checks if `ty` is a 1-arg callable returning `Bool` (for explicit `inactive` guard callbacks),
/// including exact `ClosureDef` arity & return type inspection (R8!).
fn is_bool_guard_callable_ty(tys: &zil_ir::body::TyTable, mut ty: TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => {
                return tys.dyn_def(*def).slots.first().is_some_and(|s| {
                    s.params.len() == 1 && matches!(tys.get(s.result), Some(TyKind::Bool))
                });
            }
            Some(TyKind::FnPtr { params, result }) => {
                return params.len() == 1 && matches!(tys.get(*result), Some(TyKind::Bool));
            }
            Some(TyKind::Closure { def, .. }) => {
                return tys.closure(*def).is_some_and(|c| {
                    c.params.len() == 1 && matches!(tys.get(c.result), Some(TyKind::Bool))
                });
            }
            _ => return false,
        }
    }
    false
}

fn formal_expr_mentions_ident(e: &FormalExpr, target: &str) -> bool {
    match e {
        FormalExpr::Ident(s) => s == target,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. } => formal_expr_mentions_ident(expr, target),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => formal_expr_mentions_ident(lhs, target) || formal_expr_mentions_ident(rhs, target),
        FormalExpr::Call { args, .. } => args.iter().any(|a| formal_expr_mentions_ident(a, target)),
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_expr_mentions_ident(receiver, target)
                || args.iter().any(|a| formal_expr_mentions_ident(a, target))
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_expr_mentions_ident(cond, target)
                || formal_expr_mentions_ident(then_br, target)
                || formal_expr_mentions_ident(else_br, target)
        }
        FormalExpr::ListLit(elems) => elems.iter().any(|x| formal_expr_mentions_ident(x, target)),
        FormalExpr::Slice { base, start, end } => {
            formal_expr_mentions_ident(base, target)
                || start
                    .as_deref()
                    .is_some_and(|e| formal_expr_mentions_ident(e, target))
                || end
                    .as_deref()
                    .is_some_and(|e| formal_expr_mentions_ident(e, target))
        }
        FormalExpr::Quant { var, body, .. } => {
            var != target && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Lambda { params, body } => {
            !params.iter().any(|p| p == target) && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Int(_) | FormalExpr::Bool(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            false
        }
    }
}

fn find_after_id_param(
    machine: &ProtocolMachine,
    proto_arg_exprs: &BTreeMap<String, FormalExpr>,
) -> Option<String> {
    fn scan(
        stmts: &[GhostStmt],
        cb_args: &[String],
        proto_arg_exprs: &BTreeMap<String, FormalExpr>,
    ) -> Option<String> {
        for st in stmts {
            match st {
                GhostStmt::Assert(FormalExpr::Binary {
                    op: FormalBinOp::Eq,
                    lhs,
                    rhs,
                }) => {
                    if let (FormalExpr::Ident(a), FormalExpr::Ident(b)) =
                        (lhs.as_ref(), rhs.as_ref())
                    {
                        if cb_args.iter().any(|p| p == a) && proto_arg_exprs.contains_key(b) {
                            return Some(b.clone());
                        }
                        if cb_args.iter().any(|p| p == b) && proto_arg_exprs.contains_key(a) {
                            return Some(a.clone());
                        }
                    }
                }
                GhostStmt::If {
                    then_stmts,
                    else_stmts,
                    ..
                } => {
                    if let Some(f) = scan(then_stmts, cb_args, proto_arg_exprs)
                        .or_else(|| scan(else_stmts, cb_args, proto_arg_exprs))
                    {
                        return Some(f);
                    }
                }
                _ => {}
            }
        }
        None
    }
    for h in &machine.after_handlers {
        if let Some(f) = scan(&h.stmts, &h.args, proto_arg_exprs) {
            return Some(f);
        }
    }
    None
}

fn fnv1a_64_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn subst_formal_expr(e: &FormalExpr, subst: &BTreeMap<String, FormalExpr>) -> FormalExpr {
    match e {
        FormalExpr::Ident(name) => subst.get(name).cloned().unwrap_or_else(|| e.clone()),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_expr(expr, subst)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_expr(lhs, subst)),
            rhs: Box::new(subst_formal_expr(rhs, subst)),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(subst_formal_expr(base, subst)),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => FormalExpr::Deref(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Old(inner) => FormalExpr::Old(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Final(inner) => FormalExpr::Final(Box::new(subst_formal_expr(inner, subst))),
        FormalExpr::Contribution(inner) => {
            FormalExpr::Contribution(Box::new(subst_formal_expr(inner, subst)))
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_formal_expr(base, subst)),
            index: Box::new(subst_formal_expr(index, subst)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_formal_expr(base, subst)),
            start: start
                .as_ref()
                .map(|x| Box::new(subst_formal_expr(x, subst))),
            end: end.as_ref().map(|x| Box::new(subst_formal_expr(x, subst))),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args.iter().map(|a| subst_formal_expr(a, subst)).collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(subst_formal_expr(receiver, subst)),
            method: method.clone(),
            args: args.iter().map(|a| subst_formal_expr(a, subst)).collect(),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(subst_formal_expr(cond, subst)),
            then_br: Box::new(subst_formal_expr(then_br, subst)),
            else_br: Box::new(subst_formal_expr(else_br, subst)),
        },
        FormalExpr::ListLit(xs) => {
            FormalExpr::ListLit(xs.iter().map(|x| subst_formal_expr(x, subst)).collect())
        }
        FormalExpr::Lambda { params, body } => {
            let mut inner_subst = subst.clone();
            for p in params {
                inner_subst.remove(p);
            }
            FormalExpr::Lambda {
                params: params.clone(),
                body: Box::new(subst_formal_expr(body, &inner_subst)),
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let mut inner_subst = subst.clone();
            inner_subst.remove(var);
            FormalExpr::Quant {
                kind: *kind,
                var: var.clone(),
                ty: ty.clone(),
                body: Box::new(subst_formal_expr(body, &inner_subst)),
            }
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            e.clone()
        }
    }
}

fn extract_lambda_field(e: &FormalExpr) -> Option<String> {
    if let FormalExpr::Lambda { params, body } = e
        && params.len() == 1
        && let FormalExpr::Field { base, name } = body.as_ref()
        && matches!(base.as_ref(), FormalExpr::Ident(p) if p == &params[0])
    {
        return Some(name.clone());
    }
    None
}

/// Evaluates a filter lambda `r => E(r)` over canonical element symbol `__elem` (and fields
/// `__elem_<field>`), inlining pure Body-IR predicates (`pick_row(r, 1)` -> `(= __elem_seq_no 1)`)
/// so `r => pick_row(r, 1)` and `r => r.seq_no == 1` produce IDENTICAL semantic SMT predicates!
fn eval_filter_lambda_smt(
    lambda: &FormalExpr,
    entry_env: &SymEnv,
    ir: &IrModule,
    decls: &mut BTreeMap<String, String>,
) -> Option<String> {
    let FormalExpr::Lambda { params, body } = lambda else {
        return None;
    };
    if params.len() != 1 {
        return None;
    }
    let elem_var = &params[0];
    eval_elem_pred_expr(body, elem_var, entry_env, ir, decls)
}

fn eval_elem_pred_expr(
    expr: &FormalExpr,
    elem_var: &str,
    entry_env: &SymEnv,
    ir: &IrModule,
    decls: &mut BTreeMap<String, String>,
) -> Option<String> {
    match expr {
        FormalExpr::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        FormalExpr::Int(v) => Some(if *v < 0 {
            format!("(- {})", v.unsigned_abs())
        } else {
            v.to_string()
        }),
        FormalExpr::Ident(n) if n == elem_var => {
            decls
                .entry("__elem".to_owned())
                .or_insert_with(|| "Int".to_owned());
            Some("__elem".to_owned())
        }
        FormalExpr::Field { base, name } if matches!(base.as_ref(), FormalExpr::Ident(n) if n == elem_var) =>
        {
            let sym = format!("__elem_{}", sanitize_smt_ident(name));
            decls.entry(sym.clone()).or_insert_with(|| "Int".to_owned());
            Some(sym)
        }
        FormalExpr::Deref(inner) => eval_elem_pred_expr(inner, elem_var, entry_env, ir, decls),
        FormalExpr::Unary { op, expr } => {
            let inner = eval_elem_pred_expr(expr, elem_var, entry_env, ir, decls)?;
            Some(match op {
                zil_syntax::formal::FormalUnOp::Not => format!("(not {inner})"),
                zil_syntax::formal::FormalUnOp::Neg => format!("(- {inner})"),
            })
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = eval_elem_pred_expr(lhs, elem_var, entry_env, ir, decls)?;
            let r = eval_elem_pred_expr(rhs, elem_var, entry_env, ir, decls)?;
            Some(match op {
                FormalBinOp::Add => format!("(+ {l} {r})"),
                FormalBinOp::Sub => format!("(- {l} {r})"),
                FormalBinOp::Mul => format!("(* {l} {r})"),
                FormalBinOp::Div => crate::smt::smt_trunc_div(&l, &r),
                FormalBinOp::Mod => crate::smt::smt_trunc_rem(&l, &r),
                FormalBinOp::Eq => format!("(= {l} {r})"),
                FormalBinOp::Ne => format!("(not (= {l} {r}))"),
                FormalBinOp::Lt => format!("(< {l} {r})"),
                FormalBinOp::Le => format!("(<= {l} {r})"),
                FormalBinOp::Gt => format!("(> {l} {r})"),
                FormalBinOp::Ge => format!("(>= {l} {r})"),
                FormalBinOp::And => format!("(and {l} {r})"),
                FormalBinOp::Or => format!("(or {l} {r})"),
                FormalBinOp::Implies => format!("(=> {l} {r})"),
                FormalBinOp::Iff => format!("(= {l} {r})"),
                FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
            })
        }
        FormalExpr::Call { callee, args }
            if args
                .first()
                .is_some_and(|a| matches!(a, FormalExpr::Ident(n) if n == elem_var)) =>
        {
            let mut extra_smts = Vec::new();
            let empty_extra = BTreeMap::new();
            for a in args.iter().skip(1) {
                let mut ctx = FormalEvalCtx {
                    cur: entry_env,
                    entry: entry_env,
                    func: None,
                    ir: Some(ir),
                    extra: &empty_extra,
                    contrib_deltas: None,
                    declared: decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                };
                extra_smts.push(ctx.lower_and_emit(a).ok()?);
            }
            // Try pure Body-IR inlining first (e.g. `pick_row(r, 1)` -> `(= __elem_seq_no 1)`)!
            let matching_fns: Vec<&Function> = ir
                .functions
                .iter()
                .filter(|f| {
                    f.name == *callee
                        || f.name.split(['.', ':']).next_back() == Some(callee.as_str())
                })
                .collect();
            if matching_fns.len() == 1
                && let Some(inlined) = inline_pure_fn_with_args(
                    ir,
                    matching_fns[0],
                    &extra_smts,
                    Some("__elem"),
                    decls,
                )
            {
                return Some(inlined);
            }
            // Otherwise preserve uninterpreted predicate call WITH ALL extra args!
            let mut parts = vec![
                format!("pred_{}", sanitize_smt_ident(callee)),
                "__elem".to_owned(),
            ];
            parts.extend(extra_smts);
            Some(format!("({})", parts.join(" ")))
        }
        _ => {
            let empty_extra = BTreeMap::new();
            let mut ctx = FormalEvalCtx {
                cur: entry_env,
                entry: entry_env,
                func: None,
                ir: Some(ir),
                extra: &empty_extra,
                contrib_deltas: None,
                declared: decls,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
            };
            ctx.lower_and_emit(expr).ok()
        }
    }
}

fn canonical_transform_tag(pred_smt: &str, map_field: Option<&str>) -> String {
    let field_part = map_field
        .map(|f| format!("map_{}", sanitize_smt_ident(f)))
        .unwrap_or_else(|| "id".to_owned());
    if pred_smt == "true" {
        field_part
    } else {
        format!("flt_{}_{field_part}", fnv1a_64_hex(pred_smt))
    }
}

fn extract_model_transform(
    md: &ModelFnDecl,
    spec_call_args: &[FormalExpr],
    entry_env: &SymEnv,
    ir: &IrModule,
) -> Option<ModelTransform> {
    let body = md.body.as_ref()?;
    let mut param_subst: BTreeMap<String, FormalExpr> = BTreeMap::new();
    for ((pname, _), aexpr) in md.params.iter().zip(spec_call_args.iter()) {
        param_subst.insert(pname.clone(), aexpr.clone());
    }
    let seq_param_name = md.params.first().map(|(n, _)| n.as_str());

    match body {
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if method == "map" && args.len() == 1 => {
            let field = extract_lambda_field(&args[0])?;
            match receiver.as_ref() {
                FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
                    let pred_smt = "true".to_owned();
                    let op_tag = canonical_transform_tag(&pred_smt, Some(&field));
                    Some(ModelTransform {
                        pred_smt,
                        pred_decls: BTreeMap::new(),
                        map_field: Some(field),
                        op_tag,
                    })
                }
                FormalExpr::MethodCall {
                    receiver: inner_r,
                    method: r_method,
                    args: r_args,
                } if r_method == "filter" && r_args.len() == 1 => {
                    let inner_ok = matches!(
                        inner_r.as_ref(),
                        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str())
                    );
                    if !inner_ok {
                        let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                        return Some(ModelTransform {
                            pred_smt: format!("__custom_{sig}"),
                            pred_decls: BTreeMap::new(),
                            map_field: Some(field.clone()),
                            op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
                        });
                    }
                    let sub_lambda = subst_formal_expr(&r_args[0], &param_subst);
                    let mut decls = BTreeMap::new();
                    let pred_smt = eval_filter_lambda_smt(&sub_lambda, entry_env, ir, &mut decls)
                        .unwrap_or_else(|| {
                            format!("__custom_{}", fnv1a_64_hex(&format!("{sub_lambda:?}")))
                        });
                    let op_tag = canonical_transform_tag(&pred_smt, Some(&field));
                    Some(ModelTransform {
                        pred_smt,
                        pred_decls: decls,
                        map_field: Some(field),
                        op_tag,
                    })
                }
                _ => {
                    let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                    Some(ModelTransform {
                        pred_smt: format!("__custom_{sig}"),
                        pred_decls: BTreeMap::new(),
                        map_field: Some(field),
                        op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
                    })
                }
            }
        }
        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
            Some(ModelTransform {
                pred_smt: "true".to_owned(),
                pred_decls: BTreeMap::new(),
                map_field: None,
                op_tag: "id".to_owned(),
            })
        }
        _ => {
            let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
            Some(ModelTransform {
                pred_smt: format!("__custom_{sig}"),
                pred_decls: BTreeMap::new(),
                map_field: None,
                op_tag: format!("custom_{}_{sig}", sanitize_smt_ident(&md.name)),
            })
        }
    }
}

enum ModelEquivOutcome {
    NotEquivalent,
    SyntacticEqual,
    SmtChecked(Box<(SmtVc, VcResult)>),
}

/// Semantic predicate equivalence check (Issue ⑨ / Round-6 P0-4 & Rule 3):
/// enforces `strict` (requiring Alethe proof verification when `--strict` is active) and returns
/// the `(SmtVc, VcResult)` so EVERY relied-upon SMT equivalence proof is logged in `TrustLedger`!
fn transforms_semantically_equivalent(
    fn_name: &str,
    a: &ModelTransform,
    b: &ModelTransform,
    solver: SmtSolver,
    strict: bool,
) -> ModelEquivOutcome {
    if a.map_field != b.map_field {
        return ModelEquivOutcome::NotEquivalent;
    }
    if a.pred_smt == b.pred_smt {
        return ModelEquivOutcome::SyntacticEqual;
    }
    // Uninterpreted predicates with different names or extra args are distinct unless proved equal.
    if a.pred_smt.contains("(pred_") || b.pred_smt.contains("(pred_") {
        return ModelEquivOutcome::NotEquivalent;
    }
    if a.pred_smt.starts_with("__custom_") || b.pred_smt.starts_with("__custom_") {
        return ModelEquivOutcome::NotEquivalent;
    }
    let mut decls = BTreeMap::new();
    for (k, v) in &a.pred_decls {
        decls.insert(k.clone(), v.clone());
    }
    for (k, v) in &b.pred_decls {
        decls.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let tag = fnv1a_64_hex(&format!("{}=={}", a.pred_smt, b.pred_smt));
    let vc = SmtVc {
        name: format!("model_equiv::{fn_name}::{tag}"),
        logic: "QF_LIA".to_owned(),
        declarations: decls
            .into_iter()
            .map(|(k, s)| format!("(declare-const {k} {s})"))
            .collect(),
        hypotheses: vec!["true".to_owned()],
        conclusion: format!("(= {} {})", a.pred_smt, b.pred_smt),
        allow_vacuous: false,
    };
    let res = check_vc(&vc, solver, strict);
    if res.is_proved(strict) {
        ModelEquivOutcome::SmtChecked(Box::new((vc, res)))
    } else {
        ModelEquivOutcome::NotEquivalent
    }
}

fn slot_key_name(func: &Function, ir: &IrModule, slot: VecSlot) -> String {
    let base = func
        .body
        .locals
        .get(slot.0.index())
        .and_then(|l| l.name.as_deref())
        .unwrap_or("src");
    if let Some(fi) = slot.1 {
        let base_ty = func.body.locals[slot.0.index()].ty;
        let fname = field_name_for_adt_idx(ir, base_ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
        format!(
            "{}_{}",
            sanitize_smt_ident(base),
            sanitize_smt_ident(&fname)
        )
    } else {
        sanitize_smt_ident(base)
    }
}

fn vec_elem_ty(ir: &IrModule, mut ty: TyId) -> Option<TyId> {
    for _ in 0..4 {
        match ir.tys.get(ty)? {
            TyKind::Ref { pointee, .. }
            | TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. } => ty = *pointee,
            TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { element }) => return Some(*element),
            _ => return None,
        }
    }
    None
}

fn slot_elem_ty(func: &Function, ir: &IrModule, slot: VecSlot) -> Option<TyId> {
    let base_ty = func.body.locals.get(slot.0.index())?.ty;
    let vec_ty = if let Some(fi) = slot.1 {
        let adt_id = peel_adt_id(&ir.tys, base_ty)?;
        ir.tys
            .adt(adt_id)
            .variants
            .first()?
            .fields
            .get(fi.0 as usize)?
            .ty
    } else {
        base_ty
    };
    vec_elem_ty(ir, vec_ty)
}

// ============================================================================
// Part 4: THE Unified Symbolic Executor & Unified Hoare Loop Inductor (R1–R8)
// ============================================================================

fn replace_smt_token(expr: &str, token: &str, replacement: &str) -> String {
    if token.is_empty() {
        return expr.to_owned();
    }
    let bytes = expr.as_bytes();
    let tbytes = token.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(tbytes) {
            let left_ok = i == 0 || matches!(bytes[i - 1], b'(' | b')' | b' ' | b'\t' | b'\n');
            let end = i + tbytes.len();
            let right_ok =
                end == bytes.len() || matches!(bytes[end], b'(' | b')' | b' ' | b'\t' | b'\n');
            if left_ok && right_ok {
                out.push_str(replacement);
                i = end;
                continue;
            }
        }
        let ch = expr[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct ActiveLoopFrame {
    hdr: usize,
    body_start: usize,
    header_blocks: Vec<usize>,
    cursor_loc: Option<Local>,
    cursor_lb: Option<String>,
    bound_loc: Option<Local>,
    bound_mutated: bool,
    bound_smt_at_head: Option<String>,
    header_is_positive_lt: bool,
    user_invariants: Vec<LoopInvariantCheck>,
    local_framed: Vec<(Local, String)>,
    idempotent_fields: Vec<(Local, FieldIdx, String, String)>,
    proto_int_lbs: Vec<(usize, String, String)>,
    proto_bool_framed: Vec<(usize, String, String)>,
    proto_seq_targets: Vec<(usize, String, VecSlot, ModelTransform)>,
}

#[derive(Default)]
struct LoopRunCollector {
    any_user_inv_pres_failed: bool,
    cursor_lb_failed: bool,
    failed_local_framed: BTreeSet<Local>,
    failed_idempotent_fields: BTreeSet<(Local, FieldIdx)>,
    failed_proto_int_lbs: BTreeSet<(usize, String)>,
    failed_proto_bool_framed: BTreeSet<(usize, String)>,
    proved_auto_checks: Vec<(String, &'static str, SmtVc, VcResult)>,
    exit_states: Vec<SymbolicState>,
}

impl LoopRunCollector {
    fn any_auto_failed(&self) -> bool {
        self.cursor_lb_failed
            || !self.failed_local_framed.is_empty()
            || !self.failed_idempotent_fields.is_empty()
            || !self.failed_proto_int_lbs.is_empty()
            || !self.failed_proto_bool_framed.is_empty()
    }
}

struct InnerSliceLoopSummary {
    exit_bb: usize,
    dst_vec_local: Local,
    src_slot: VecSlot,
    lo_smt: String,
    hi_smt: String,
    verified_transform: Option<ModelTransform>,
    modified_locals: BTreeSet<Local>,
    equiv_proofs: Vec<(SmtVc, VcResult)>,
}

struct VecCopySummary {
    exit_bb: usize,
    dst_slot: VecSlot,
    src_slot: VecSlot,
    const_fields_on_nonempty: Vec<(Local, FieldIdx, String)>,
    havoc_fields: Vec<(Local, FieldIdx)>,
    modified_locals: BTreeSet<Local>,
    summary_vc: (SmtVc, VcResult),
}

struct EmittedVc {
    obligation_key: String,
    phase: &'static str,
    vc: SmtVc,
}

struct UnifiedExecutor<'a> {
    func: &'a Function,
    ir: &'a IrModule,
    work: &'a FnWorkItem,
    opts: &'a VerifyOptions,
    entry_env: SymEnv,
    param_names: BTreeMap<Local, String>,
    natural_loops: BTreeMap<usize, BTreeSet<usize>>,
    cancel_unwind_blocks: BTreeSet<usize>,
    has_real_spans: bool,
    point_checks: BTreeMap<(usize, usize), Vec<InlineCheck>>,
    loop_invariants: BTreeMap<usize, Vec<LoopInvariantCheck>>,
    visited_inline_obs: BTreeSet<String>,
    emitted_vcs: Vec<EmittedVc>,
    /// Immediate SMT results for obligations checked inline (loop invariants, auto-invariants, model_equiv).
    immediate_results: Vec<(String, &'static str, SmtVc, VcResult)>,
    checked_trap_sites: BTreeSet<(usize, usize)>,
    failed_trap_sites: BTreeSet<(usize, usize)>,
    unsupported_obs: BTreeMap<String, String>,
    failed_expr_obs: BTreeMap<String, String>,
    vc_counter: usize,
    truncated: bool,
    max_depth: usize,
    max_vcs: usize,
}

impl<'a> UnifiedExecutor<'a> {
    fn phase_for_span(&self, bi: usize, span: Span, callee: Option<&Callee>) -> ExecutionPhase {
        if self.cancel_unwind_blocks.contains(&bi) {
            return ExecutionPhase::CancelCleanup;
        }
        if self.has_real_spans && span_nonempty(span) {
            if self
                .work
                .defer_info
                .defer_spans
                .iter()
                .any(|&ds| span_contains(ds, span))
            {
                return ExecutionPhase::NormalCleanup;
            }
            return ExecutionPhase::Body;
        }
        // Synthetic zero-span IR fallback: if a callee appears ONLY inside `defer` blocks in AST,
        // classify calls to it as `NormalCleanup`.
        if !self.has_real_spans
            && let Some(c) = callee
            && self
                .work
                .defer_info
                .defer_only_callees
                .iter()
                .any(|name| callee_matches_name(self.func, self.ir, c, name))
        {
            return ExecutionPhase::NormalCleanup;
        }
        ExecutionPhase::Body
    }

    fn resolve_callee_name(&self, callee: &Callee, env: &SymEnv) -> Option<String> {
        match callee {
            Callee::Direct(fid) => self.ir.functions.get(fid.index()).map(|f| {
                f.name
                    .split(['.', ':'])
                    .next_back()
                    .unwrap_or(&f.name)
                    .to_owned()
            }),
            Callee::DynSlot { object, .. } | Callee::Indirect(object) => {
                if let Operand::Copy(p) | Operand::Move(p) = object
                    && let Some(loc) = p.as_local()
                {
                    let root = env.ref_alias.get(&loc).map(|(b, _)| *b).unwrap_or(loc);
                    return self.param_names.get(&root).cloned();
                }
                None
            }
            _ => None,
        }
    }

    fn matching_after_handlers(
        &self,
        proto_idx: usize,
        callee: &Callee,
        env: &SymEnv,
        phase: ExecutionPhase,
    ) -> Vec<AfterClause> {
        let Some(cname) = self.resolve_callee_name(callee, env) else {
            return Vec::new();
        };
        let pb = &self.work.protocols[proto_idx];
        pb.machine
            .after_handlers
            .iter()
            .filter(|h| h.callee == cname && phase.matches_after(h.phase))
            .cloned()
            .collect()
    }

    fn is_suspend_call(&self, callee: &Callee) -> bool {
        matches!(
            callee,
            Callee::Intrinsic(
                IntrinsicOp::YieldNow | IntrinsicOp::AsyncSleepUntil | IntrinsicOp::TaskWait
            )
        )
    }

    fn is_guard_cb_call(&self, proto_idx: usize, callee: &Callee, env: &SymEnv) -> bool {
        if let Callee::DynSlot { object, .. } | Callee::Indirect(object) = callee
            && let Operand::Copy(p) | Operand::Move(p) = object
            && let Some(loc) = p.as_local()
        {
            let root = env.ref_alias.get(&loc).map(|(b, _)| *b).unwrap_or(loc);
            return self.work.protocols[proto_idx]
                .guard_cb_params
                .contains(&root);
        }
        false
    }

    fn make_vc(
        &mut self,
        name: String,
        st: &SymbolicState,
        extra_hyps: &[String],
        concl: String,
        allow_vacuous: bool,
    ) -> SmtVc {
        self.vc_counter += 1;
        let mut hyps = st.env.type_domain_hyps();
        hyps.extend(st.facts.iter().cloned());
        hyps.extend(extra_hyps.iter().cloned());
        let needs_seq_len =
            concl.contains("(seq.len ") || hyps.iter().any(|h| h.contains("(seq.len "));
        if needs_seq_len {
            for (len_sym, seq_s) in &st.seq_len_eqs {
                hyps.push(format!("(= {len_sym} (seq.len {seq_s}))"));
            }
        }
        let mut decls = st.env.declarations();
        if (concl.contains("result") || hyps.iter().any(|h| h.contains("result")))
            && !st.env.declared.contains_key("result")
        {
            let ret_sort = if matches!(self.ir.tys.get(self.func.sig.result), Some(TyKind::Bool)) {
                "Bool"
            } else {
                "Int"
            };
            decls.push(format!("(declare-const result {ret_sort})"));
        }
        let uses_quant = concl.contains("(forall ")
            || concl.contains("(exists ")
            || hyps
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("(exists "));
        let uses_seq = concl.contains("seq.")
            || hyps.iter().any(|h| h.contains("seq."))
            || decls.iter().any(|d| d.contains("(Seq Int)"));
        let uses_mul = concl.contains("(* ") || hyps.iter().any(|h| h.contains("(* "));
        let logic = if uses_quant {
            "ALL"
        } else if uses_seq {
            "QF_SLIA"
        } else if uses_mul {
            "QF_NIA"
        } else {
            "QF_LIA"
        };
        SmtVc {
            name: format!("{name}_{}", self.vc_counter),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_vc(
        &mut self,
        ob_key: &str,
        phase: &'static str,
        vc_label: &str,
        st: &SymbolicState,
        extra_hyps: &[String],
        concl: String,
        allow_vacuous: bool,
    ) {
        let vc = self.make_vc(
            format!("{}::{vc_label}", self.func.name),
            st,
            extra_hyps,
            concl,
            allow_vacuous,
        );
        self.emitted_vcs.push(EmittedVc {
            obligation_key: ob_key.to_owned(),
            phase,
            vc,
        });
    }

    fn record_expr_err(&mut self, ob: String, err: ExprError) {
        match err {
            ExprError::NameOrType(msg) => {
                self.failed_expr_obs.entry(ob).or_insert(msg);
            }
            ExprError::Unsupported(msg) => {
                self.unsupported_obs.entry(ob).or_insert(msg);
            }
        }
    }

    /// Evaluates a `FormalExpr` in the UNIFIED Typed Logic IR (`expr::FormalEvalCtx`)
    /// using the live `SymbolicState`, entry snapshot `entry_env`, and optional extra bindings.
    fn eval_in_state(
        &self,
        expr: &FormalExpr,
        st: &mut SymbolicState,
        extra: &BTreeMap<String, String>,
        contrib_deltas: Option<&BTreeMap<(Local, FieldIdx), String>>,
    ) -> Result<String, ExprError> {
        // Resolve `#spec` `let` bindings bound to `#model fn` transforms into canonical total slice symbols.
        let mut full_extra = extra.clone();
        for mb in &self.work.model_bindings {
            let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
            st.env
                .declared
                .entry(total_sym.clone())
                .or_insert_with(|| "(Seq Int)".to_owned());
            full_extra.entry(mb.var_name.clone()).or_insert(total_sym);
        }
        // Snapshot cur & declared cleanly so `FormalEvalCtx` can mutate `declared`.
        let cur_snapshot = st.env.clone();
        let mut ctx = FormalEvalCtx {
            cur: &cur_snapshot,
            entry: &self.entry_env,
            func: Some(self.func),
            ir: Some(self.ir),
            extra: &full_extra,
            contrib_deltas,
            declared: &mut st.env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
        };
        ctx.lower_and_emit(expr)
    }

    /// Builds the unified `extra` map for protocol `proto_idx` at live state `st`!
    fn build_proto_extra(
        &self,
        proto_idx: usize,
        st: &mut SymbolicState,
        ret_smt: Option<&str>,
    ) -> Result<BTreeMap<String, String>, ExprError> {
        let pb = &self.work.protocols[proto_idx];
        let mut base = BTreeMap::new();
        base.insert(
            "cancelled".to_owned(),
            st.proto_obs[proto_idx].cancelled.clone(),
        );
        base.insert(
            "inactive".to_owned(),
            st.proto_obs[proto_idx].inactive.clone(),
        );
        base.insert(
            "rejected".to_owned(),
            st.proto_obs[proto_idx].rejected.clone(),
        );
        if let Some(rv) = ret_smt {
            base.insert("result".to_owned(), rv.to_owned());
        }
        for (gn, gv) in &st.proto_ghosts[proto_idx] {
            base.insert(gn.clone(), gv.clone());
        }
        for (lname, lexpr) in &self.work.spec_let_exprs {
            if let Some(mb) = self
                .work
                .model_bindings
                .iter()
                .find(|m| m.var_name == *lname)
            {
                let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
                st.env
                    .declared
                    .entry(total_sym.clone())
                    .or_insert_with(|| "(Seq Int)".to_owned());
                base.insert(lname.clone(), total_sym);
            } else {
                let v = self.eval_in_state(lexpr, st, &base, None)?;
                base.insert(lname.clone(), v);
            }
        }
        let mut out = base.clone();
        for (pn, aexpr) in &pb.proto_arg_exprs {
            // Arguments referencing `result` (e.g. `success: result`, `replied: result`) are
            // postcondition-only bindings and are not yet in scope during mid-body `after` hooks!
            if ret_smt.is_none() && formal_expr_mentions_ident(aexpr, "result") {
                continue;
            }
            let val = self.eval_in_state(aexpr, st, &base, None)?;
            out.insert(pn.clone(), val);
        }
        Ok(out)
    }

    /// Checks all inline assertions anchored at `(bi, before_inst)` against live `st` (R1/R3)!
    fn check_anchored_inline_stmts(
        &mut self,
        bi: usize,
        before_inst: usize,
        st: &mut SymbolicState,
    ) {
        let Some(checks) = self.point_checks.get(&(bi, before_inst)).cloned() else {
            return;
        };
        let empty = BTreeMap::new();
        for chk in checks {
            self.visited_inline_obs.insert(chk.obligation.clone());
            match self.eval_in_state(&chk.expr, st, &empty, None) {
                Ok(concl) => {
                    self.push_vc(
                        &chk.obligation,
                        chk.phase_tag,
                        "inline_assert",
                        st,
                        &[],
                        concl,
                        true,
                    );
                }
                Err(err) => {
                    self.record_expr_err(chk.obligation, err);
                }
            }
        }
    }

    /// Checks a checked-arithmetic instruction at `(bi, ii)` against live `st` when `no_trap` is active!
    fn check_arith_no_trap_inst(
        &mut self,
        bi: usize,
        ii: usize,
        dest: &zil_ir::body::Place,
        rvalue: &Rvalue,
        st: &SymbolicState,
    ) {
        if !self.work.check_no_trap || self.failed_trap_sites.contains(&(bi, ii)) {
            return;
        }
        if !st.env.is_int_place(dest) {
            return;
        }
        let int_ty = st.env.int_ty_for_place(dest);
        let (min_b, max_b) = st.env.int_bounds_for_place(dest);
        let (tag, obligation_expr) = match rvalue {
            Rvalue::Binary { op, lhs, rhs }
                if matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Div
                        | BinOp::Rem
                        | BinOp::Shl
                        | BinOp::Shr
                ) =>
            {
                let l_smt = st.env.operand_smt(lhs);
                let r_smt = st.env.operand_smt(rhs);
                let is_signed = int_ty.is_none_or(IntTy::signed);
                let width = int_ty.map_or(64, |t| t.bits(64));
                let expr = match op {
                    BinOp::Add => format!(
                        "(and (<= {min_b} (+ {l_smt} {r_smt})) (<= (+ {l_smt} {r_smt}) {max_b}))"
                    ),
                    BinOp::Sub => format!(
                        "(and (<= {min_b} (- {l_smt} {r_smt})) (<= (- {l_smt} {r_smt}) {max_b}))"
                    ),
                    BinOp::Mul => format!(
                        "(and (<= {min_b} (* {l_smt} {r_smt})) (<= (* {l_smt} {r_smt}) {max_b}))"
                    ),
                    BinOp::Div => {
                        if is_signed {
                            format!(
                                "(and (not (= {r_smt} 0)) (not (and (= {l_smt} {min_b}) (= {r_smt} (- 1)))))"
                            )
                        } else {
                            format!("(not (= {r_smt} 0))")
                        }
                    }
                    BinOp::Rem => format!("(not (= {r_smt} 0))"),
                    BinOp::Shl | BinOp::Shr => format!("(and (<= 0 {r_smt}) (< {r_smt} {width}))"),
                    _ => unreachable!(),
                };
                (format!("{op:?}"), expr)
            }
            Rvalue::Unary {
                op: UnOp::Neg,
                operand,
            } if int_ty.is_none_or(IntTy::signed) => {
                let x_smt = st.env.operand_smt(operand);
                ("Neg".to_owned(), format!("(not (= {x_smt} {min_b}))"))
            }
            Rvalue::Convert { operand, .. } => {
                let src_ty = st.env.int_ty_for_operand(operand);
                if src_ty != int_ty && src_ty.is_some() {
                    let x_smt = st.env.operand_smt(operand);
                    (
                        "Convert".to_owned(),
                        format!("(and (<= {min_b} {x_smt}) (<= {x_smt} {max_b}))"),
                    )
                } else {
                    return;
                }
            }
            _ => return,
        };
        let ob = format!("no_trap::{}::bb{bi}_i{ii}_{tag}", self.func.name);
        let vc = self.make_vc(ob.clone(), st, &[], obligation_expr, true);
        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
        if !res.is_proved(self.opts.strict) {
            self.failed_trap_sites.insert((bi, ii));
        }
        self.checked_trap_sites.insert((bi, ii));
        self.immediate_results.push((ob, "no-trap-arith", vc, res));
    }

    /// Runs cleanup CFG paths on a cancel edge with `is_cancelled() == true`, updating live
    /// `SymbolicState` (fields, locals, and cleanup-phase `after` handlers!).
    fn run_cleanup_cfg_paths(
        &mut self,
        start_bb: usize,
        init_st: &SymbolicState,
    ) -> Vec<SymbolicState> {
        let mut exits = Vec::new();
        let mut stack: Vec<(usize, SymbolicState, BTreeSet<usize>)> =
            vec![(start_bb, init_st.clone(), BTreeSet::new())];
        let mut steps = 0usize;
        while let Some((bi, mut cst, mut visited)) = stack.pop() {
            steps += 1;
            if steps > 128 || !visited.insert(bi) {
                self.truncated = true;
                return exits;
            }
            cst.phase = ExecutionPhase::CancelCleanup;
            let Some(blk) = self.func.body.blocks.get(bi) else {
                exits.push(cst);
                continue;
            };
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    cst.env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_) => {
                    exits.push(cst);
                }
                Terminator::Goto { target } => {
                    stack.push((target.index(), cst, visited));
                }
                Terminator::Assert {
                    cond,
                    expected,
                    target,
                    ..
                } => {
                    let c = cst.env.operand_smt(cond);
                    cst.facts
                        .push(if *expected { c } else { format!("(not {c})") });
                    stack.push((target.index(), cst, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_smt = cst.env.operand_smt(discr);
                    let is_bool = cst.env.is_bool_operand(discr);
                    if is_bool && (d_smt == "true" || d_smt == "false") {
                        let vt = d_smt == "true";
                        let chosen = arms
                            .iter()
                            .find(|(v, _)| (*v != 0) == vt)
                            .map(|(_, t)| t.index())
                            .unwrap_or_else(|| otherwise.index());
                        stack.push((chosen, cst, visited));
                        continue;
                    }
                    for (val, tgt) in arms {
                        let mut bst = cst.clone();
                        if is_bool {
                            bst.facts.push(if *val != 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            bst.facts.push(format!("(= {d_smt} {val})"));
                        }
                        stack.push((tgt.index(), bst, visited.clone()));
                    }
                    let mut est = cst;
                    for (val, _) in arms {
                        if is_bool {
                            est.facts.push(if *val == 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            est.facts.push(format!("(not (= {d_smt} {val}))"));
                        }
                    }
                    stack.push((otherwise.index(), est, visited));
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    if matches!(callee, Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled)) {
                        if let Some(dl) = dest.as_local() {
                            cst.env.local_expr.insert(dl, "true".to_owned());
                        }
                        stack.push((target.index(), cst, visited));
                        continue;
                    }
                    let arg_smts: Vec<String> =
                        args.iter().map(|a| cst.env.operand_smt(a)).collect();
                    let ret_sym = dest.as_local().map(|dl| cst.env.fresh_sym_for_local(dl));
                    for pi in 0..self.work.protocols.len() {
                        let matched = self.matching_after_handlers(
                            pi,
                            callee,
                            &cst.env,
                            ExecutionPhase::CancelCleanup,
                        );
                        if matched.is_empty() {
                            continue;
                        }
                        let mut pextra = match self.build_proto_extra(pi, &mut cst, None) {
                            Ok(p) => p,
                            Err(err) => {
                                self.record_expr_err(
                                    self.work.protocols[pi].sat_obligation.clone(),
                                    err,
                                );
                                return exits;
                            }
                        };
                        let cur_snap = cst.env.clone();
                        for h in &matched {
                            let tr = match compile_after_transition(
                                h,
                                &cur_snap,
                                &self.entry_env,
                                Some(self.func),
                                Some(self.ir),
                                &pextra,
                                &arg_smts,
                                ret_sym.as_deref(),
                                &mut cst.env.declared,
                            ) {
                                Ok(t) => t,
                                Err(err) => {
                                    self.record_expr_err(
                                        self.work.protocols[pi].sat_obligation.clone(),
                                        err,
                                    );
                                    return exits;
                                }
                            };
                            for (guard, assert_smt) in tr.asserts {
                                let concl = if guard == "true" {
                                    assert_smt
                                } else {
                                    format!("(=> {guard} {assert_smt})")
                                };
                                self.push_vc(
                                    &self.work.protocols[pi].sat_obligation,
                                    "async-protocol",
                                    &format!("cleanup_after_{}", h.callee),
                                    &cst,
                                    &[],
                                    concl,
                                    true,
                                );
                            }
                            pextra = tr.next_state;
                        }
                        for (gn, _, _) in &self.work.protocols[pi].machine.ghost_vars {
                            if let Some(nv) = pextra.get(gn) {
                                cst.proto_ghosts[pi].insert(gn.clone(), nv.clone());
                            }
                        }
                    }
                    stack.push((target.index(), cst, visited));
                }
            }
        }
        exits
    }

    /// Checks ALL `proto.ensures_cancel` AND `spec.ensures_cancel` at a suspension/cancel edge,
    /// computing an INDEPENDENT arithmetic delta `(- post_val pre_val)` for EVERY distinct
    /// `contribution(obj.field)` target (R7 — fixes GPT-6 Issue ⑤!).
    fn check_cancel_edge(&mut self, st: &SymbolicState, cancel_bb: Option<usize>) {
        let has_proto_cancel = self
            .work
            .protocols
            .iter()
            .any(|p| !p.machine.ensures_cancel.is_empty());
        if !has_proto_cancel && self.work.ensures_cancel.is_empty() {
            return;
        }
        let cleanup_entry = cancel_bb.or_else(|| {
            if self.cancel_unwind_blocks.is_empty() {
                return None;
            }
            let mut inner_targets = BTreeSet::new();
            for &bi in &self.cancel_unwind_blocks {
                if let Some(blk) = self.func.body.blocks.get(bi) {
                    for (_, tgt) in blk.terminator.edges() {
                        if self.cancel_unwind_blocks.contains(&tgt.index()) {
                            inner_targets.insert(tgt.index());
                        }
                    }
                }
            }
            self.cancel_unwind_blocks
                .iter()
                .copied()
                .find(|b| !inner_targets.contains(b))
                .or_else(|| self.cancel_unwind_blocks.iter().copied().next())
        });

        // Collect EVERY distinct `contribution(obj.field)` target across ALL `ensures_cancel` clauses!
        let mut all_targets: BTreeSet<(Local, FieldIdx)> = BTreeSet::new();
        for (_, ce) in &self.work.ensures_cancel {
            collect_all_contribution_targets(ce, self.func, self.ir, &mut all_targets);
        }
        let mut pre_vals: BTreeMap<(Local, FieldIdx), String> = BTreeMap::new();
        for &(cloc, cfi) in &all_targets {
            let pre_v = st
                .env
                .field_expr
                .get(&(cloc, cfi))
                .cloned()
                .or_else(|| self.entry_env.field_expr.get(&(cloc, cfi)).cloned())
                .unwrap_or_else(|| format!("__field_{}_{}", cloc.index(), cfi.0));
            pre_vals.insert((cloc, cfi), pre_v);
        }

        let exit_states = match cleanup_entry {
            Some(entry_bb) => self.run_cleanup_cfg_paths(entry_bb, st),
            None => vec![st.clone()],
        };

        for mut exit_st in exit_states {
            // Compute independent arithmetic delta `(- post_val pre_val)` per target place (R7)!
            let mut contrib_deltas: BTreeMap<(Local, FieldIdx), String> = BTreeMap::new();
            for (&(cloc, cfi), pre_v) in &pre_vals {
                let post_v = exit_st
                    .env
                    .field_expr
                    .get(&(cloc, cfi))
                    .cloned()
                    .unwrap_or_else(|| pre_v.clone());
                let delta = if post_v == *pre_v {
                    "0".to_owned()
                } else {
                    format!("(- {post_v} {pre_v})")
                };
                contrib_deltas.insert((cloc, cfi), delta);
            }

            // 1. Check EVERY protocol's `ensures_cancel`!
            for pi in 0..self.work.protocols.len() {
                if self.work.protocols[pi].machine.ensures_cancel.is_empty() {
                    continue;
                }
                let pextra = match self.build_proto_extra(pi, &mut exit_st, None) {
                    Ok(p) => p,
                    Err(err) => {
                        self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                        continue;
                    }
                };
                let mut parts = Vec::new();
                let mut err_opt = None;
                for ce in &self.work.protocols[pi].machine.ensures_cancel {
                    match self.eval_in_state(ce, &mut exit_st, &pextra, Some(&contrib_deltas)) {
                        Ok(s) => parts.push(s),
                        Err(err) => {
                            err_opt = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = err_opt {
                    self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                    continue;
                }
                let concl = if parts.len() == 1 {
                    parts[0].clone()
                } else {
                    format!("(and {})", parts.join(" "))
                };
                self.push_vc(
                    &self.work.protocols[pi].sat_obligation,
                    "async-protocol",
                    "cancel_edge_proto",
                    &exit_st,
                    &[],
                    concl,
                    true,
                );
            }

            // 2. Check EVERY `#spec` `ensures_cancel` clause with independent per-target deltas!
            let base_extra = if !self.work.protocols.is_empty() {
                self.build_proto_extra(0, &mut exit_st, None)
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            for (ob, ce) in &self.work.ensures_cancel {
                let deltas_opt = expr_has_contribution(ce).then_some(&contrib_deltas);
                match self.eval_in_state(ce, &mut exit_st, &base_extra, deltas_opt) {
                    Ok(concl) => {
                        self.push_vc(
                            ob,
                            "async-protocol",
                            "cancel_edge_spec",
                            &exit_st,
                            &[],
                            concl,
                            true,
                        );
                    }
                    Err(err) => {
                        self.record_expr_err(ob.clone(), err);
                    }
                }
            }
        }
    }

    /// Checks BOTH ordinary `#spec` `ensures` AND all `#protocol` `ensures` at a `Return` terminator!
    fn check_return_obligations(&mut self, st: &mut SymbolicState, ret_smt: &str) {
        // 1. Ordinary `#spec` `ensures` (skipped only when function uses unsafe/FFI, handled by `unsafe_drop.rs`).
        if !self.work.uses_unsafe_or_ffi && !self.work.ensures.is_empty() {
            let mut extra = BTreeMap::new();
            extra.insert("result".to_owned(), ret_smt.to_owned());
            for (ob, ens) in &self.work.ensures {
                match self.eval_in_state(ens, st, &extra, None) {
                    Ok(concl) => {
                        self.push_vc(
                            ob,
                            self.opts.level.as_str(),
                            "spec_ensures",
                            st,
                            &[format!("(= result {ret_smt})")],
                            concl,
                            true,
                        );
                    }
                    Err(err) => {
                        self.record_expr_err(ob.clone(), err);
                    }
                }
            }
        }

        // 2. Active `#protocol` `ensures` (sharing the EXACT SAME live `SymbolicState`!).
        for pi in 0..self.work.protocols.len() {
            let pextra = match self.build_proto_extra(pi, st, Some(ret_smt)) {
                Ok(p) => p,
                Err(err) => {
                    self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                    continue;
                }
            };
            let ob = &self.work.protocols[pi].sat_obligation;
            if self.work.protocols[pi].machine.ensures.is_empty() {
                self.push_vc(
                    ob,
                    "async-protocol",
                    "return_ensures_empty",
                    st,
                    &[],
                    "true".to_owned(),
                    true,
                );
                continue;
            }
            let mut parts = Vec::new();
            let mut err_opt = None;
            for ens in &self.work.protocols[pi].machine.ensures {
                match self.eval_in_state(ens, st, &pextra, None) {
                    Ok(s) => parts.push(s),
                    Err(err) => {
                        err_opt = Some(err);
                        break;
                    }
                }
            }
            if let Some(err) = err_opt {
                self.record_expr_err(ob.clone(), err);
                continue;
            }
            let concl = if parts.len() == 1 {
                parts[0].clone()
            } else {
                format!("(and {})", parts.join(" "))
            };
            self.push_vc(ob, "async-protocol", "return_ensures", st, &[], concl, true);
        }
    }

    // ---- Unified Natural Loop Header & Write-Set Analysis -------------------

    /// Traces the straight-line header block chain starting at `hdr` up to the loop exit `Switch`,
    /// returning `(header_blocks, body_start, exit_bb, optional_cursor_loc, optional_bound_loc)`.
    #[allow(clippy::type_complexity)]
    fn inspect_loop_header(
        &self,
        hdr: usize,
        loop_blocks: &BTreeSet<usize>,
    ) -> Option<(Vec<usize>, usize, usize, Option<Local>, Option<Local>)> {
        let mut header_blocks = Vec::new();
        let mut cur = hdr;
        let mut cursor_loc: Option<Local> = None;
        let mut bound_loc: Option<Local> = None;
        let mut copy_of: BTreeMap<Local, Local> = BTreeMap::new();

        for _ in 0..6 {
            let blk = self.func.body.blocks.get(cur)?;
            header_blocks.push(cur);
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    if let Some(dl) = dest.as_local()
                        && let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp)) = value
                        && let Some(sl) = sp.as_local()
                    {
                        let root = copy_of.get(&sl).copied().unwrap_or(sl);
                        copy_of.insert(dl, root);
                    }
                    if let Rvalue::Binary {
                        op: BinOp::Lt,
                        lhs: Operand::Copy(lp) | Operand::Move(lp),
                        rhs: Operand::Copy(rp) | Operand::Move(rp),
                    } = value
                        && let (Some(ll), Some(rl)) = (lp.as_local(), rp.as_local())
                    {
                        cursor_loc = Some(copy_of.get(&ll).copied().unwrap_or(ll));
                        bound_loc = Some(copy_of.get(&rl).copied().unwrap_or(rl));
                    }
                }
            }
            match &blk.terminator {
                Terminator::Goto { target }
                | Terminator::Assert { target, .. }
                | Terminator::Call { target, .. }
                    if loop_blocks.contains(&target.index()) && target.index() != hdr =>
                {
                    cur = target.index();
                }
                Terminator::Switch {
                    arms, otherwise, ..
                } => {
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    if loop_blocks.contains(&t_bb) && !loop_blocks.contains(&f_bb) {
                        return Some((header_blocks, t_bb, f_bb, cursor_loc, bound_loc));
                    }
                    if loop_blocks.contains(&f_bb) && !loop_blocks.contains(&t_bb) {
                        return Some((header_blocks, f_bb, t_bb, cursor_loc, bound_loc));
                    }
                    return None;
                }
                _ => return None,
            }
        }
        None
    }

    /// Evaluates the loop header block chain `header_blocks` on a given `SymbolicState`,
    /// returning the SMT Bool expression `B` for entering the loop body!
    fn eval_header_cond(
        &self,
        header_blocks: &[usize],
        body_start: usize,
        st: &mut SymbolicState,
    ) -> Option<String> {
        for &bi in header_blocks {
            let blk = self.func.body.blocks.get(bi)?;
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    st.env.step_assign(dest, value);
                    if matches!(value, Rvalue::Len(_))
                        && let Some(l) = dest.as_local()
                        && let Some(sym) = st.env.local_expr.get(&l)
                    {
                        st.facts.push(format!("(>= {sym} 0)"));
                    }
                }
            }
            match &blk.terminator {
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecLen),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(dl) = dest.as_local() {
                        let sym = st.env.fresh_sym_for_local(dl);
                        st.facts.push(format!("(>= {sym} 0)"));
                        if let Some(a0) = args.first()
                            && let Some(ss) = st.env.resolve_vec_slot(a0)
                        {
                            st.len_of_slot.insert(dl, ss);
                            if let Some(seq_s) = st.env.read_vec_slot(ss) {
                                st.seq_len_eqs.push((sym, seq_s));
                            }
                        }
                    }
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_smt = st.env.operand_smt(discr);
                    let is_bool = st.env.is_bool_operand(discr);
                    let (t_bb, _) = switch_true_false_targets(arms, otherwise.index());
                    if is_bool {
                        return Some(if body_start == t_bb {
                            d_smt
                        } else {
                            format!("(not {d_smt})")
                        });
                    }
                    let entering_arm = arms.iter().find(|(_, b)| b.index() == body_start);
                    if let Some((v, _)) = entering_arm {
                        return Some(format!("(= {d_smt} {v})"));
                    }
                    return Some(d_smt);
                }
                _ => {}
            }
        }
        None
    }

    fn compute_can_reach_hdr(&self, hdr: usize, loop_blocks: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut loop_preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut back_srcs: Vec<usize> = Vec::new();
        for &bi in loop_blocks {
            for (ek, tgt) in self.func.body.blocks[bi].terminator.edges() {
                if ek == EdgeKind::CallCancel {
                    continue;
                }
                let t = tgt.index();
                if t == hdr {
                    back_srcs.push(bi);
                } else if loop_blocks.contains(&t) {
                    loop_preds.entry(t).or_default().push(bi);
                }
            }
        }
        let mut can_reach: BTreeSet<usize> = BTreeSet::new();
        let mut rq = VecDeque::new();
        for src in back_srcs {
            if can_reach.insert(src) {
                rq.push_back(src);
            }
        }
        while let Some(b) = rq.pop_front() {
            if b == hdr {
                continue;
            }
            if let Some(ps) = loop_preds.get(&b) {
                for &p in ps {
                    if can_reach.insert(p) {
                        rq.push_back(p);
                    }
                }
            }
        }
        can_reach
    }

    /// Computes COMPLETE write-set `(written_locals, written_fields)` over `blocks`, resolving
    /// `ref_alias` so writes through `&mut` / `VecPush` are NEVER missed!
    fn compute_write_set(
        &self,
        blocks: &BTreeSet<usize>,
        base_env: &SymEnv,
    ) -> (BTreeSet<Local>, BTreeSet<(Local, FieldIdx)>) {
        let mut alias_env = base_env.clone();
        for _ in 0..3 {
            for &bi in blocks {
                for inst in &self.func.body.blocks[bi].instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && matches!(
                            value,
                            Rvalue::Ref { .. } | Rvalue::Use(Operand::Copy(_) | Operand::Move(_))
                        )
                    {
                        alias_env.step_assign(dest, value);
                    }
                }
            }
        }
        let mut w_locals = BTreeSet::new();
        let mut w_fields = BTreeSet::new();
        for &bi in blocks {
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, .. } = &inst.kind {
                    if let Some(dl) = dest.as_local() {
                        w_locals.insert(dl);
                    } else if let PlaceRoot::Local(base) = dest.root
                        && let Some(fi) = first_field_proj(dest)
                    {
                        let root = alias_env
                            .ref_alias
                            .get(&base)
                            .map(|(b, _)| *b)
                            .unwrap_or(base);
                        w_fields.insert((root, fi));
                    }
                }
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = &blk.terminator
            {
                if let Some(dl) = dest.as_local() {
                    w_locals.insert(dl);
                }
                if matches!(
                    callee,
                    Callee::Intrinsic(
                        IntrinsicOp::VecPush
                            | IntrinsicOp::VecTryPush
                            | IntrinsicOp::VecPop
                            | IntrinsicOp::VecTruncate
                    )
                ) && let Some(a0) = args.first()
                    && let Some(slot) = alias_env.resolve_vec_slot(a0)
                {
                    match slot {
                        (r, Some(fi)) => {
                            w_fields.insert((r, fi));
                        }
                        (r, None) => {
                            w_locals.insert(r);
                        }
                    }
                }
            }
        }
        (w_locals, w_fields)
    }

    /// Soundly summarizes a pure Vec-copy loop (`while i < src.len() { dst.push(src.at(i)); i += 1 }`)
    /// by executing 1 iteration from a FULLY HAVOCED inductive head (so delayed/non-idempotent field
    /// mutations like `roll` or `flag = !flag` can NEVER sneak through!) and discharging Hoare
    /// Verifies a pure `Vec`-copy loop (`while i < src.len() { dst.push(src.at(i)); i += 1 }`)
    /// with bound-slot lookup, havoced header re-evaluation, and an explicit strict Hoare step VC!
    #[allow(clippy::too_many_arguments)]
    fn try_verify_vec_copy_loop(
        &mut self,
        hdr: usize,
        header_blocks: &[usize],
        body_start: usize,
        exit_bb: usize,
        c_loc: Local,
        bound_loc: Option<Local>,
        loop_blocks: &BTreeSet<usize>,
        body_blocks: &BTreeSet<usize>,
        st: &SymbolicState,
    ) -> Option<VecCopySummary> {
        // Must have entry `c_loc == 0`, NO nested loops, NO user `#invariant`, NO protocol `after` calls!
        if st.env.local_expr.get(&c_loc).map(String::as_str) != Some("0") {
            return None;
        }
        let (w_locals, w_fields) = self.compute_write_set(body_blocks, &st.env);
        if w_locals.is_empty() && w_fields.is_empty() {
            return None;
        }

        // Check header bound is `(seq.len <src_slot>)` via the EXACT `bound_loc` (never `.next()`!).
        let mut hdr_probe = st.clone();
        let mut b_cond = self.eval_header_cond(header_blocks, body_start, &mut hdr_probe)?;
        for (len_sym, seq_s) in &hdr_probe.seq_len_eqs {
            b_cond = replace_smt_token(&b_cond, len_sym, &format!("(seq.len {seq_s})"));
        }
        let src_slot = bound_loc
            .and_then(|bl| hdr_probe.len_of_slot.get(&bl).copied())
            .or_else(|| {
                (hdr_probe.len_of_slot.len() == 1)
                    .then(|| hdr_probe.len_of_slot.values().next().copied())
                    .flatten()
            })?;
        let src_seq_smt = st.env.read_vec_slot(src_slot)?;
        if b_cond != format!("(< 0 (seq.len {src_seq_smt}))") {
            return None;
        }

        // Build FULLY HAVOCED inductive head state `inv_st` over `W_body`!
        let mut inv_st = st.clone();
        let iter_k = format!("__k_{hdr}");
        inv_st.env.declared.insert(iter_k.clone(), "Int".to_owned());
        let mut havoced_syms: BTreeSet<String> = BTreeSet::new();
        havoced_syms.insert(iter_k.clone());
        for &ml in &w_locals {
            if ml == c_loc {
                inv_st.env.local_expr.insert(c_loc, iter_k.clone());
            } else {
                let s = inv_st.env.fresh_sym_for_local(ml);
                havoced_syms.insert(s);
                inv_st.len_of_slot.remove(&ml);
            }
        }
        for &(r, fi) in &w_fields {
            let s = inv_st.env.havoc_field(r, fi);
            havoced_syms.insert(s);
        }

        // Re-evaluate header condition ON THE HAVOCED `inv_st`!
        // Rejects any loop that mutates the cached bound `n` (`let n = batch.len(); n -= 1`)
        // OR mutates `src_slot`!
        if inv_st.env.read_vec_slot(src_slot).as_deref() != Some(src_seq_smt.as_str()) {
            return None;
        }
        let mut inv_hdr_probe = inv_st.clone();
        let mut inv_b_cond =
            self.eval_header_cond(header_blocks, body_start, &mut inv_hdr_probe)?;
        for (len_sym, seq_s) in &inv_hdr_probe.seq_len_eqs {
            inv_b_cond = replace_smt_token(&inv_b_cond, len_sym, &format!("(seq.len {seq_s})"));
        }
        if inv_b_cond != format!("(< {iter_k} (seq.len {src_seq_smt}))") {
            return None;
        }

        // Symbolically walk ONE iteration from `body_start` back to `hdr`, collecting pushes!
        type PushLog = Vec<(VecSlot, String)>;
        let mut step_paths: Vec<(SymEnv, PushLog, String)> = Vec::new();
        let mut stack: Vec<(usize, SymEnv, PushLog, BTreeSet<usize>)> =
            vec![(body_start, inv_st.env.clone(), Vec::new(), BTreeSet::new())];
        let mut steps = 0usize;
        while let Some((bi, mut env, mut pushes, mut visited)) = stack.pop() {
            steps += 1;
            if steps > 64 {
                return None;
            }
            if bi == hdr {
                let next_k = env
                    .local_expr
                    .get(&c_loc)
                    .cloned()
                    .unwrap_or_else(|| iter_k.clone());
                step_paths.push((env, pushes, next_k));
                continue;
            }
            if !loop_blocks.contains(&bi) || !visited.insert(bi) {
                return None;
            }
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                    stack.push((target.index(), env, pushes, visited));
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    match callee {
                        Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                            if let (Some(a0), Some(a1), Some(dl)) =
                                (args.first(), args.get(1), dest.as_local())
                                && let Some(ss) = env.resolve_vec_slot(a0)
                                && let Some(seq_s) = env.read_vec_slot(ss)
                            {
                                let idx_s = env.operand_smt(a1);
                                env.local_expr
                                    .insert(dl, format!("(seq.nth {seq_s} {idx_s})"));
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                                && let Some(dst_slot) = env.resolve_vec_slot(a0)
                            {
                                let val_s = env.operand_smt(a1);
                                pushes.push((dst_slot, val_s));
                            }
                        }
                        _ => return None,
                    }
                    stack.push((target.index(), env, pushes, visited));
                }
                _ => return None,
            }
        }

        if step_paths.len() != 1 {
            return None;
        }
        let (post_env, pushes, next_k) = &step_paths[0];
        if next_k != &format!("(+ {iter_k} 1)") && next_k != &format!("(+ 1 {iter_k})") {
            return None;
        }
        if pushes.len() != 1 {
            return None;
        }
        let (dst_slot, pushed_val) = &pushes[0];
        if *dst_slot == src_slot {
            return None;
        }
        if *pushed_val != format!("(seq.nth {src_seq_smt} {iter_k})") {
            return None;
        }

        // Classify any OTHER written fields in `w_fields` (excluding `dst_slot`):
        // ONLY preserve `post_val` if 100% disjoint from `havoced_syms` (provably constant-disjoint);
        // otherwise HAVOC!
        let mut const_fields_on_nonempty = Vec::new();
        let mut havoc_fields = Vec::new();
        for &(r, fi) in &w_fields {
            if *dst_slot == (r, Some(fi)) {
                continue;
            }
            if let Some(pv) = post_env.field_expr.get(&(r, fi))
                && !havoced_syms.iter().any(|hs| smt_mentions_token(pv, hs))
            {
                const_fields_on_nonempty.push((r, fi, pv.clone()));
            } else {
                havoc_fields.push((r, fi));
            }
        }

        // Explicitly discharge the Hoare inductive step VC under `self.opts.strict` so
        // `VecCopySummary` is NEVER an unverified/unlogged shortcut (Round-6 Rule 1 & Rule 3)!
        let mut step_st = inv_st.clone();
        step_st
            .env
            .declared
            .entry(src_seq_smt.clone())
            .or_insert_with(|| "(Seq Int)".to_owned());
        step_st
            .env
            .declared
            .insert("__vc_src_len".to_owned(), "Int".to_owned());
        step_st
            .env
            .declared
            .insert("__vc_pre_dst".to_owned(), "(Seq Int)".to_owned());
        step_st
            .env
            .declared
            .insert("__vc_pref_k".to_owned(), "(Seq Int)".to_owned());
        step_st
            .env
            .declared
            .insert("__vc_dst_k".to_owned(), "(Seq Int)".to_owned());
        step_st.facts.push(format!("(<= 0 {iter_k})"));
        step_st.facts.push(format!("(< {iter_k} __vc_src_len)"));
        step_st
            .facts
            .push("(= __vc_dst_k (seq.++ __vc_pre_dst __vc_pref_k))".to_owned());
        let step_concl = format!(
            "(and (= {next_k} (+ {iter_k} 1)) (<= 0 {next_k}) (<= {next_k} __vc_src_len) (= (seq.++ __vc_dst_k (seq.unit {pushed_val})) (seq.++ __vc_pre_dst (seq.++ __vc_pref_k (seq.unit (seq.nth {src_seq_smt} {iter_k}))))))"
        );
        let summary_vc = self.make_vc(
            format!("vec_copy_summary::{}::hdr_{hdr}", self.func.name),
            &step_st,
            &[],
            step_concl,
            false,
        );
        let summary_res = check_vc(&summary_vc, self.opts.solver, self.opts.strict);
        if !summary_res.is_proved(self.opts.strict) {
            return None;
        }

        Some(VecCopySummary {
            exit_bb,
            dst_slot: *dst_slot,
            src_slot,
            const_fields_on_nonempty,
            havoc_fields,
            modified_locals: w_locals,
            summary_vc: (summary_vc, summary_res),
        })
    }

    /// Soundly summarizes an inner data-building loop `while j < limit` (containing NO protocol
    /// `after` calls, NO nested loops, NO user `#invariant`) using REAL semantic predicate extraction
    /// (inlining pure predicate functions like `pick_row(rec, 1)` -> `(= __elem_seq_no 1)`!).
    fn try_summarize_inner_slice_loop(
        &self,
        hdr: usize,
        st: &SymbolicState,
    ) -> Option<InnerSliceLoopSummary> {
        let loop_blocks = self.natural_loops.get(&hdr)?;
        for &bi in loop_blocks {
            if bi != hdr && self.natural_loops.contains_key(&bi) {
                return None;
            }
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                for pi in 0..self.work.protocols.len() {
                    if !self
                        .matching_after_handlers(pi, callee, &st.env, ExecutionPhase::Body)
                        .is_empty()
                    {
                        return None;
                    }
                }
            }
        }
        let (header_blocks, body_start, exit_bb, idx_local_opt, _) =
            self.inspect_loop_header(hdr, loop_blocks)?;
        let idx_loc = idx_local_opt?;

        let mut hdr_probe = st.clone();
        let cond_smt = self.eval_header_cond(&header_blocks, body_start, &mut hdr_probe)?;
        // Parse `(< idx_val hi_smt)` from `cond_smt`.
        let lo_smt = st.env.local_expr.get(&idx_loc)?.clone();
        let prefix = format!("(< {lo_smt} ");
        let hi_smt = cond_smt
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(')'))?
            .to_owned();

        let header_set: BTreeSet<usize> = header_blocks.iter().copied().collect();
        let body_blocks: BTreeSet<usize> = loop_blocks.difference(&header_set).copied().collect();
        let (modified_locals, _) = self.compute_write_set(&body_blocks, &st.env);

        let iter_k_sym = format!("__inner_k_{hdr}");
        let mut init_ist = st.clone();
        init_ist
            .env
            .declared
            .insert(iter_k_sym.clone(), "Int".to_owned());
        init_ist.env.local_expr.insert(idx_loc, iter_k_sym.clone());

        #[derive(Clone)]
        struct PushObs {
            dst_local: Local,
            field_proj: Option<(VecSlot, String, Option<String>)>,
            guard_pred: Option<(String, BTreeMap<String, String>)>,
        }
        struct IterPath {
            pushes: Vec<PushObs>,
            counter_step: String,
        }

        // Track boolean locals holding element predicate expressions `(pred_smt, pred_decls)`.
        let mut iter_results: Vec<IterPath> = Vec::new();
        type StackItem = (
            usize,
            SymbolicState,
            BTreeMap<Local, (String, BTreeMap<String, String>)>,
            Vec<PushObs>,
            Option<(String, BTreeMap<String, String>)>,
            BTreeSet<usize>,
        );
        let mut stack: Vec<StackItem> = vec![(
            body_start,
            init_ist,
            BTreeMap::new(),
            Vec::new(),
            None,
            BTreeSet::new(),
        )];
        let mut steps = 0usize;

        while let Some((bi, mut ist, mut pred_locals, mut pushes, cur_guard, mut visited)) =
            stack.pop()
        {
            steps += 1;
            if steps > 64 {
                return None;
            }
            if bi == hdr {
                let cstep = ist
                    .env
                    .local_expr
                    .get(&idx_loc)
                    .cloned()
                    .unwrap_or_default();
                iter_results.push(IterPath {
                    pushes,
                    counter_step: cstep,
                });
                continue;
            }
            if !loop_blocks.contains(&bi) || !visited.insert(bi) {
                return None;
            }
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    if let Some(dl) = dest.as_local() {
                        if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                            && let Some(sl) = p.as_local()
                        {
                            if let Some(be) = ist.borrowed_elem.get(&sl).cloned() {
                                ist.borrowed_elem.insert(dl, be);
                            }
                            if let Some(fp) = pred_locals.get(&sl).cloned() {
                                pred_locals.insert(dl, fp);
                            }
                        }
                        if let Rvalue::Ref { place, .. } = value
                            && let PlaceRoot::Local(sl) = place.root
                            && let Some(be) = ist.borrowed_elem.get(&sl).cloned()
                        {
                            ist.borrowed_elem.insert(dl, be);
                        }
                        // Track inline comparisons over borrowed element fields (e.g. `rec.seq_no == 1`!).
                        if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                            && let PlaceRoot::Local(bl) = p.root
                            && let Some(fi) = first_field_proj(p)
                            && let Some(&(ss, _)) = ist.borrowed_elem.get(&bl)
                            && let Some(ety) = slot_elem_ty(self.func, self.ir, ss)
                            && let Some(fname) = field_name_for_adt_idx(self.ir, ety, fi)
                        {
                            let sym = format!("__elem_{}", sanitize_smt_ident(&fname));
                            ist.env
                                .declared
                                .entry(sym.clone())
                                .or_insert_with(|| "Int".to_owned());
                            ist.env.local_expr.insert(dl, sym);
                            continue;
                        }
                    }
                    ist.env.step_assign(dest, value);
                    // If `dest` is a Bool expression referencing `__elem_`, record it as an inline element predicate!
                    if let Some(dl) = dest.as_local()
                        && ist.env.local_is_bool.contains(&dl)
                        && let Some(expr_s) = ist.env.local_expr.get(&dl)
                        && expr_s.contains("__elem_")
                    {
                        let mut pdecls = BTreeMap::new();
                        for (k, v) in &ist.env.declared {
                            if k.starts_with("__elem_") && expr_s.contains(k.as_str()) {
                                pdecls.insert(k.clone(), v.clone());
                            }
                        }
                        pred_locals.insert(dl, (expr_s.clone(), pdecls));
                    }
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                    stack.push((target.index(), ist, pred_locals, pushes, cur_guard, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let guard_opt = match discr {
                        Operand::Copy(p) | Operand::Move(p) => {
                            p.as_local().and_then(|l| pred_locals.get(&l).cloned())
                        }
                        _ => None,
                    };
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    stack.push((
                        t_bb,
                        ist.clone(),
                        pred_locals.clone(),
                        pushes.clone(),
                        guard_opt.or_else(|| cur_guard.clone()),
                        visited.clone(),
                    ));
                    stack.push((f_bb, ist, pred_locals, pushes, cur_guard, visited));
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    match callee {
                        Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                            if let (Some(a0), Some(a1), Some(dl)) =
                                (args.first(), args.get(1), dest.as_local())
                                && let Some(ss) = ist.env.resolve_vec_slot(a0)
                            {
                                let idx_smt = ist.env.operand_smt(a1);
                                ist.borrowed_elem.insert(dl, (ss, idx_smt));
                                if let Some(ety) = slot_elem_ty(self.func, self.ir, ss)
                                    && let Some(adt_id) = peel_adt_id(&self.ir.tys, ety)
                                    && let Some(v) = self.ir.tys.adt(adt_id).variants.first()
                                {
                                    for (fi, f) in v.fields.iter().enumerate() {
                                        let sym = format!("__elem_{}", sanitize_smt_ident(&f.name));
                                        let sort = if matches!(
                                            self.ir.tys.get(f.ty),
                                            Some(TyKind::Bool)
                                        ) {
                                            "Bool"
                                        } else {
                                            "Int"
                                        };
                                        ist.env
                                            .declared
                                            .entry(sym.clone())
                                            .or_insert_with(|| sort.to_owned());
                                        ist.env.field_expr.insert((dl, FieldIdx(fi as u32)), sym);
                                    }
                                }
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                                && let Some((dst_loc, None)) = ist.env.resolve_vec_slot(a0)
                            {
                                let field_proj = match a1 {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        if let PlaceRoot::Local(bl) = p.root {
                                            if let Some((ss, ismt)) =
                                                ist.borrowed_elem.get(&bl).cloned()
                                            {
                                                let fname = first_field_proj(p).and_then(|fi| {
                                                    slot_elem_ty(self.func, self.ir, ss).and_then(
                                                        |ety| {
                                                            field_name_for_adt_idx(self.ir, ety, fi)
                                                        },
                                                    )
                                                });
                                                Some((ss, ismt, fname))
                                            } else if let Some(expr_s) = ist.env.local_expr.get(&bl)
                                                && let Some(fname) = expr_s.strip_prefix("__elem_")
                                            {
                                                ist.borrowed_elem.values().next().cloned().map(
                                                    |(ss, ismt)| (ss, ismt, Some(fname.to_owned())),
                                                )
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                    _ => None,
                                };
                                pushes.push(PushObs {
                                    dst_local: dst_loc,
                                    field_proj,
                                    guard_pred: cur_guard.clone(),
                                });
                            }
                        }
                        Callee::Direct(fid) => {
                            if let Some(cf) = self.ir.functions.get(fid.index())
                                && matches!(self.ir.tys.get(cf.sig.result), Some(TyKind::Bool))
                                && let Some(dl) = dest.as_local()
                                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                                && let Some(al) = p.as_local()
                                && let Some((_ss, ismt)) = ist.borrowed_elem.get(&al).cloned()
                                && ismt == iter_k_sym
                            {
                                let extra_args: Vec<String> = args
                                    .iter()
                                    .skip(1)
                                    .map(|a| ist.env.operand_smt(a))
                                    .collect();
                                let mut pdecls = BTreeMap::new();
                                // Try pure Body-IR inlining first (`pick_row(rec, 1)` -> `(= __elem_seq_no 1)`)!
                                let pred_smt = inline_pure_fn_with_args(
                                    self.ir,
                                    cf,
                                    &extra_args,
                                    Some("__elem"),
                                    &mut pdecls,
                                )
                                .unwrap_or_else(|| {
                                    let pred_short =
                                        cf.name.split(['.', ':']).next_back().unwrap_or(&cf.name);
                                    let mut parts = vec![
                                        format!("pred_{}", sanitize_smt_ident(pred_short)),
                                        "__elem".to_owned(),
                                    ];
                                    parts.extend(extra_args);
                                    format!("({})", parts.join(" "))
                                });
                                pred_locals.insert(dl, (pred_smt, pdecls));
                            }
                        }
                        _ => {}
                    }
                    stack.push((target.index(), ist, pred_locals, pushes, cur_guard, visited));
                }
                _ => return None,
            }
        }

        if iter_results.is_empty() {
            return None;
        }
        let dst_vec_local = iter_results
            .iter()
            .flat_map(|r| r.pushes.iter())
            .map(|p| p.dst_local)
            .next()?;
        let step_ok = iter_results.iter().all(|r| {
            r.counter_step == format!("(+ {iter_k_sym} 1)")
                || r.counter_step == format!("(+ 1 {iter_k_sym})")
        });

        let mut verified = None;
        let mut src_slot_found = None;

        if iter_results.len() == 1 {
            let r = &iter_results[0];
            src_slot_found = r
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.work.model_bindings.first().map(|m| m.src_slot));
            if step_ok
                && r.pushes.len() == 1
                && let Some((_, ismt, fname)) = &r.pushes[0].field_proj
                && *ismt == iter_k_sym
            {
                let pred_smt = "true".to_owned();
                let op_tag = canonical_transform_tag(&pred_smt, fname.as_deref());
                verified = Some(ModelTransform {
                    pred_smt,
                    pred_decls: BTreeMap::new(),
                    map_field: fname.clone(),
                    op_tag,
                });
            }
        } else if iter_results.len() == 2 {
            let push_path = iter_results.iter().find(|r| !r.pushes.is_empty())?;
            let skip_path = iter_results.iter().find(|r| r.pushes.is_empty());
            src_slot_found = push_path
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.work.model_bindings.first().map(|m| m.src_slot));
            if step_ok
                && skip_path.is_some()
                && push_path.pushes.len() == 1
                && let Some((_, ismt, fname)) = &push_path.pushes[0].field_proj
                && *ismt == iter_k_sym
                && let Some((pred_smt, pred_decls)) = &push_path.pushes[0].guard_pred
            {
                let op_tag = canonical_transform_tag(pred_smt, fname.as_deref());
                verified = Some(ModelTransform {
                    pred_smt: pred_smt.clone(),
                    pred_decls: pred_decls.clone(),
                    map_field: fname.clone(),
                    op_tag,
                });
            }
        }

        // Unify `verified`'s `op_tag` with any semantically SMT-equivalent `#spec` model binding
        // under `self.opts.strict` AND log every relied-upon SMT equivalence proof in `TrustLedger`!
        let mut equiv_proofs = Vec::new();
        if let Some(ref mut tr) = verified {
            for mb in &self.work.model_bindings {
                match transforms_semantically_equivalent(
                    &self.func.name,
                    tr,
                    &mb.transform,
                    self.opts.solver,
                    self.opts.strict,
                ) {
                    ModelEquivOutcome::NotEquivalent => {}
                    ModelEquivOutcome::SyntacticEqual => {
                        tr.op_tag = mb.transform.op_tag.clone();
                        break;
                    }
                    ModelEquivOutcome::SmtChecked(pair) => {
                        equiv_proofs.push(*pair);
                        tr.op_tag = mb.transform.op_tag.clone();
                        break;
                    }
                }
            }
        }

        Some(InnerSliceLoopSummary {
            exit_bb,
            dst_vec_local,
            src_slot: src_slot_found?,
            lo_smt,
            hi_smt,
            verified_transform: verified,
            modified_locals,
            equiv_proofs,
        })
    }

    // ---- THE ONE Unified 4-Step Hoare Loop Inductor (R2/R4/R5) --------------

    fn execute_unified_loop(
        &mut self,
        hdr: usize,
        st: SymbolicState,
        depth: usize,
        outer_loop: Option<&ActiveLoopFrame>,
        mut outer_collector: Option<&mut LoopRunCollector>,
    ) {
        let Some(loop_blocks) = self.natural_loops.get(&hdr).cloned() else {
            return;
        };
        let Some((header_blocks, body_start, exit_bb, cursor_loc, bound_loc)) =
            self.inspect_loop_header(hdr, &loop_blocks)
        else {
            self.truncated = true;
            return;
        };
        let user_invs = self.loop_invariants.get(&hdr).cloned().unwrap_or_default();
        let has_nested_loop = loop_blocks
            .iter()
            .any(|&bi| bi != hdr && self.natural_loops.contains_key(&bi));
        let has_inline_in_loop = loop_blocks
            .iter()
            .any(|&bi| self.point_checks.keys().any(|&(b, _)| b == bi));
        let has_after_in_loop = loop_blocks.iter().any(|&bi| {
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                (0..self.work.protocols.len()).any(|pi| {
                    !self
                        .matching_after_handlers(pi, callee, &st.env, ExecutionPhase::Body)
                        .is_empty()
                })
            } else {
                false
            }
        });
        let has_early_return_in_loop = loop_blocks.iter().any(|&bi| {
            matches!(
                self.func.body.blocks[bi].terminator,
                Terminator::Return { .. }
            )
        });

        let header_set: BTreeSet<usize> = header_blocks.iter().copied().collect();
        let can_reach_hdr = self.compute_can_reach_hdr(hdr, &loop_blocks);
        let cycle_body_blocks: BTreeSet<usize> =
            can_reach_hdr.difference(&header_set).copied().collect();
        let all_body_blocks: BTreeSet<usize> =
            loop_blocks.difference(&header_set).copied().collect();

        // Fast verified sub-case A: Pure inner slice-building loop inside an outer loop (no protocols/invariants).
        if outer_loop.is_some()
            && !has_nested_loop
            && !has_after_in_loop
            && user_invs.is_empty()
            && !has_inline_in_loop
            && let Some(summary) = self.try_summarize_inner_slice_loop(hdr, &st)
        {
            for (vc, res) in summary.equiv_proofs {
                self.immediate_results
                    .push((vc.name.clone(), "model-equiv", vc, res));
            }
            let mut next_st = st;
            for &ml in &summary.modified_locals {
                next_st.env.fresh_sym_for_local(ml);
            }
            if let Some(tr) = summary.verified_transform {
                let sk = slot_key_name(self.func, self.ir, summary.src_slot);
                let lo_k = sanitize_smt_ident(&summary.lo_smt);
                let hi_k = sanitize_smt_ident(&summary.hi_smt);
                let batch_sym = tr.slice_sym(&sk, &lo_k, &hi_k);
                next_st
                    .env
                    .declared
                    .entry(batch_sym.clone())
                    .or_insert_with(|| "(Seq Int)".to_owned());
                next_st
                    .env
                    .local_expr
                    .insert(summary.dst_vec_local, batch_sym);
                next_st.slice_vec_info.insert(
                    summary.dst_vec_local,
                    (summary.src_slot, summary.lo_smt, summary.hi_smt, tr),
                );
            } else {
                let fresh = next_st.env.fresh_seq_sym("mut_batch");
                next_st.env.local_expr.insert(summary.dst_vec_local, fresh);
                next_st.slice_vec_info.remove(&summary.dst_vec_local);
            }
            self.walk_cfg(
                summary.exit_bb,
                next_st,
                depth + 1,
                outer_loop,
                outer_collector,
            );
            return;
        }

        // Fast verified sub-case B: Pure Vec-copy loop (`while i < src.len() { dst.push(src.at(i)); i += 1 }`)
        // with NO protocols, NO user `#invariant`, NO nested loops, NO early returns, NO inline asserts!
        if !has_nested_loop
            && !has_after_in_loop
            && !has_early_return_in_loop
            && user_invs.is_empty()
            && !has_inline_in_loop
            && let Some(c_loc) = cursor_loc
            && let Some(vcsum) = self.try_verify_vec_copy_loop(
                hdr,
                &header_blocks,
                body_start,
                exit_bb,
                c_loc,
                bound_loc,
                &loop_blocks,
                &cycle_body_blocks,
                &st,
            )
        {
            let (sum_vc, sum_res) = vcsum.summary_vc;
            self.immediate_results
                .push((sum_vc.name.clone(), "loop-auto-inv", sum_vc, sum_res));

            let pre_dst = st
                .env
                .read_vec_slot(vcsum.dst_slot)
                .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());
            let src_seq = st
                .env
                .read_vec_slot(vcsum.src_slot)
                .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());

            // Branch 0: empty source (`src.len() == 0`).
            {
                let mut st0 = st.clone();
                st0.facts.push(format!("(= (seq.len {src_seq}) 0)"));
                st0.facts
                    .push(format!("(= {src_seq} (as seq.empty (Seq Int)))"));
                self.walk_cfg(vcsum.exit_bb, st0, depth + 1, outer_loop, None);
            }
            // Branch 1: non-empty source (`src.len() > 0`): `dst = pre_dst ++ src`, untouched framed!
            {
                let mut st1 = st;
                st1.facts.push(format!("(> (seq.len {src_seq}) 0)"));
                for &ml in &vcsum.modified_locals {
                    st1.env.fresh_sym_for_local(ml);
                }
                st1.env
                    .write_vec_slot(vcsum.dst_slot, format!("(seq.++ {pre_dst} {src_seq})"));
                for (r, fi, pv) in vcsum.const_fields_on_nonempty {
                    st1.env.field_expr.insert((r, fi), pv);
                }
                for (r, fi) in vcsum.havoc_fields {
                    st1.env.havoc_field(r, fi);
                }
                self.walk_cfg(vcsum.exit_bb, st1, depth + 1, outer_loop, outer_collector);
            }
            return;
        }

        // ====================================================================
        // General Unified 4-Step Hoare Loop Inductor (R2 / R4 / R5 / Rule 1)
        // ZERO unverified auto-derived loop invariants: EVERY candidate auto-invariant
        // (`cursor_lb`, `local_framed`, `idempotent_fields`, `proto_int_lbs`,
        // `proto_bool_framed`, `proto_seq_targets`) is verified under `self.opts.strict`
        // on EVERY back-edge; any failing candidate is rolled back, retracted, and re-run!
        // ====================================================================

        // Step 1: Verify Init (`P => I`) for EVERY user `#invariant` at loop entry `st`!
        let mut user_invs_init_ok = Vec::with_capacity(user_invs.len());
        let mut init_check_st = st.clone();
        let empty_extra = BTreeMap::new();
        for inv in &user_invs {
            self.visited_inline_obs.insert(inv.obligation.clone());
            match self.eval_in_state(&inv.expr, &mut init_check_st, &empty_extra, None) {
                Ok(concl) => {
                    let vc = self.make_vc(
                        format!("{}::inv_init", inv.obligation),
                        &init_check_st,
                        &[],
                        concl,
                        false,
                    );
                    let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                    let ok = res.is_proved(self.opts.strict);
                    user_invs_init_ok.push(ok);
                    self.immediate_results.push((
                        inv.obligation.clone(),
                        "loop-invariant",
                        vc,
                        res,
                    ));
                }
                Err(err) => {
                    user_invs_init_ok.push(false);
                    self.record_expr_err(inv.obligation.clone(), err);
                }
            }
        }

        // Evaluate entry header condition `B(st)`!
        let mut entry_hdr_st = st.clone();
        let Some(entry_cond_smt) =
            self.eval_header_cond(&header_blocks, body_start, &mut entry_hdr_st)
        else {
            self.truncated = true;
            return;
        };

        // Step 2: Zero-iteration exit branch (`P ∧ ¬B(st) => exit_bb`).
        {
            let mut skip_st = entry_hdr_st.clone();
            skip_st.facts.push(format!("(not {entry_cond_smt})"));
            if let (Some(c_loc), Some(b_loc)) = (cursor_loc, bound_loc)
                && st.env.local_expr.get(&c_loc).map(String::as_str) == Some("0")
                && let Some(&src_slot) = skip_st.len_of_slot.get(&b_loc)
            {
                let sk = slot_key_name(self.func, self.ir, src_slot);
                for mb in &self.work.model_bindings {
                    if mb.src_slot == src_slot {
                        let total_sym = mb.transform.slice_sym(&sk, "0", "total");
                        skip_st
                            .env
                            .declared
                            .entry(total_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        skip_st
                            .facts
                            .push(format!("(= {total_sym} (as seq.empty (Seq Int)))"));
                    }
                }
            }
            self.walk_cfg(
                exit_bb,
                skip_st,
                depth + 1,
                outer_loop,
                outer_collector.as_deref_mut(),
            );
        }

        // Step 3: Compute COMPLETE loop write-sets (`W_cycle` for inductive head, `W_all` for fallback exit)
        // across ordinary locals, struct fields, AND protocol ghost variables!
        let (w_cycle_locals, w_cycle_fields) = self.compute_write_set(&cycle_body_blocks, &st.env);
        let (w_all_locals, w_all_fields) = self.compute_write_set(&all_body_blocks, &st.env);

        let mut loop_alias_env = st.env.clone();
        for _ in 0..3 {
            for &bi in &loop_blocks {
                for inst in &self.func.body.blocks[bi].instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && matches!(
                            value,
                            Rvalue::Ref { .. } | Rvalue::Use(Operand::Copy(_) | Operand::Move(_))
                        )
                    {
                        loop_alias_env.step_assign(dest, value);
                    }
                }
            }
        }
        let mut proto_ghost_written: Vec<BTreeSet<String>> =
            vec![BTreeSet::new(); self.work.protocols.len()];
        for &bi in &loop_blocks {
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                for (pi, gw) in proto_ghost_written.iter_mut().enumerate() {
                    for h in self.matching_after_handlers(
                        pi,
                        callee,
                        &loop_alias_env,
                        ExecutionPhase::Body,
                    ) {
                        collect_written_ghost_vars(&h.stmts, gw);
                    }
                }
            }
        }

        // Probe whether `loop_blocks` contains an inner slice-building loop for sequence protocols!
        type InnerSliceProbe = (VecSlot, ModelTransform, Vec<(SmtVc, VcResult)>);
        let inner_slice_probe: Option<InnerSliceProbe> = if let Some(c_loc) = cursor_loc {
            loop_blocks
                .iter()
                .filter(|&&bi| bi != hdr && self.natural_loops.contains_key(&bi))
                .find_map(|&sub_hdr| {
                    let inner_blocks = self.natural_loops.get(&sub_hdr)?;
                    let mut probe_st = st.clone();
                    probe_st.env.local_expr.insert(c_loc, "pos_inv".to_owned());
                    let mut q = VecDeque::new();
                    let mut seen = BTreeSet::new();
                    q.push_back(body_start);
                    seen.insert(body_start);
                    while let Some(bi) = q.pop_front() {
                        if inner_blocks.contains(&bi) || !loop_blocks.contains(&bi) {
                            continue;
                        }
                        let blk = &self.func.body.blocks[bi];
                        for inst in &blk.instructions {
                            if let InstructionKind::Assign { dest, value } = &inst.kind {
                                probe_st.env.step_assign(dest, value);
                            }
                        }
                        for (ek, tgt) in blk.terminator.edges() {
                            if ek != EdgeKind::CallCancel && seen.insert(tgt.index()) {
                                q.push_back(tgt.index());
                            }
                        }
                    }
                    let s = self.try_summarize_inner_slice_loop(sub_hdr, &probe_st)?;
                    Some((s.src_slot, s.verified_transform?, s.equiv_proofs))
                })
        } else {
            None
        };
        let inner_slice_info = inner_slice_probe
            .as_ref()
            .map(|(ss, tr, _)| (*ss, tr.clone()));
        let inner_slice_equiv_proofs = inner_slice_probe
            .map(|(_, _, proofs)| proofs)
            .unwrap_or_default();

        // Pre-compute candidate auto-invariants (ALL will be checked on EVERY back-edge and
        // retracted with full rollback if preservation fails!).
        let bound_mutated = bound_loc.is_some_and(|bl| w_cycle_locals.contains(&bl));
        let mut use_cursor_lb = cursor_loc.is_some();

        let mut cand_local_framed: BTreeMap<Local, String> = BTreeMap::new();
        for &ml in &w_cycle_locals {
            if Some(ml) == cursor_loc {
                continue;
            }
            if let Some(ev) = st.env.local_expr.get(&ml).cloned() {
                let mut all_match = true;
                for &bi in &cycle_body_blocks {
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind
                            && dest.as_local() == Some(ml)
                        {
                            let matches_ev = match value {
                                Rvalue::Use(op @ Operand::Const(_)) => st.env.operand_smt(op) == ev,
                                Rvalue::Use(op @ (Operand::Copy(p) | Operand::Move(p))) => {
                                    p.as_local().is_some_and(|sl| {
                                        Some(sl) != cursor_loc
                                            && !w_cycle_locals.contains(&sl)
                                            && st.env.operand_smt(op) == ev
                                    })
                                }
                                _ => false,
                            };
                            if !matches_ev {
                                all_match = false;
                                break;
                            }
                        }
                    }
                    if let Terminator::Call { dest, .. } = &blk.terminator
                        && dest.as_local() == Some(ml)
                    {
                        all_match = false;
                    }
                    if !all_match {
                        break;
                    }
                }
                if all_match {
                    cand_local_framed.insert(ml, ev);
                }
            }
        }

        let mut cand_idempotent_fields: BTreeMap<(Local, FieldIdx), (String, String)> =
            BTreeMap::new();
        if let Some(c_loc) = cursor_loc {
            let c_entry = st
                .env
                .local_expr
                .get(&c_loc)
                .cloned()
                .unwrap_or_else(|| "0".to_owned());
            for &(root, fi) in &w_cycle_fields {
                let mut const_val: Option<String> = None;
                let mut all_same_const = true;
                for &bi in &cycle_body_blocks {
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind
                            && let PlaceRoot::Local(b) = dest.root
                            && first_field_proj(dest) == Some(fi)
                        {
                            let r = loop_alias_env
                                .ref_alias
                                .get(&b)
                                .map(|(orig, _)| *orig)
                                .unwrap_or(b);
                            if r == root {
                                if let Rvalue::Use(op @ Operand::Const(_)) = value {
                                    let v = st.env.operand_smt(op);
                                    match &const_val {
                                        None => const_val = Some(v),
                                        Some(prev) if prev == &v => {}
                                        Some(_) => all_same_const = false,
                                    }
                                } else {
                                    all_same_const = false;
                                }
                            }
                        }
                    }
                }
                if all_same_const && let Some(cv) = const_val {
                    cand_idempotent_fields.insert((root, fi), (cv, c_entry.clone()));
                }
            }
        }

        let mut cand_proto_int_lbs: BTreeSet<(usize, String)> = BTreeSet::new();
        let mut cand_proto_bool_framed: BTreeSet<(usize, String)> = BTreeSet::new();
        for pi in 0..self.work.protocols.len() {
            let gw = &proto_ghost_written[pi];
            let pb = &self.work.protocols[pi];
            for (gn, gs, _) in &pb.machine.ghost_vars {
                if !gw.contains(gn) {
                    continue;
                }
                match gs.as_str() {
                    "Int" => {
                        cand_proto_int_lbs.insert((pi, gn.clone()));
                    }
                    "Bool" => {
                        cand_proto_bool_framed.insert((pi, gn.clone()));
                    }
                    _ => {}
                }
            }
        }

        // Step 4: Verified auto-invariant refinement loop with clean rollback on ANY candidate failure!
        let mut final_collector: Option<LoopRunCollector> = None;
        let mut used_proto_seq_targets = false;

        for _attempt in 0..16 {
            let snap_emitted_len = self.emitted_vcs.len();
            let snap_immediate_len = self.immediate_results.len();
            let snap_visited_inline = self.visited_inline_obs.clone();
            let snap_checked_traps = self.checked_trap_sites.clone();
            let snap_failed_traps = self.failed_trap_sites.clone();
            let snap_unsupported = self.unsupported_obs.clone();
            let snap_failed_expr = self.failed_expr_obs.clone();
            let snap_truncated = self.truncated;

            // Construct inductive loop-head state `inv_st` with ONLY currently-active candidates!
            let mut inv_st = st.clone();
            for (k, v) in &entry_hdr_st.env.declared {
                inv_st
                    .env
                    .declared
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
            for pair in &entry_hdr_st.seq_len_eqs {
                if !inv_st.seq_len_eqs.contains(pair) {
                    inv_st.seq_len_eqs.push(pair.clone());
                }
            }
            for f in entry_hdr_st.facts.iter().skip(st.facts.len()) {
                inv_st.facts.push(f.clone());
            }
            inv_st.facts.push(entry_cond_smt.clone());

            let mut pos_sym_opt = None;
            let mut cursor_lb_opt = None;
            if let Some(c_loc) = cursor_loc {
                let c_entry = st
                    .env
                    .local_expr
                    .get(&c_loc)
                    .cloned()
                    .unwrap_or_else(|| "0".to_owned());
                let pos_sym = format!("__pos_{hdr}");
                inv_st
                    .env
                    .declared
                    .insert(pos_sym.clone(), "Int".to_owned());
                inv_st.env.local_expr.insert(c_loc, pos_sym.clone());
                if use_cursor_lb {
                    inv_st.facts.push(format!("(<= {c_entry} {pos_sym})"));
                    cursor_lb_opt = Some(c_entry);
                }
                pos_sym_opt = Some(pos_sym);
            }

            let mut inv_local_framed: Vec<(Local, String)> = Vec::new();
            for &ml in &w_cycle_locals {
                if Some(ml) == cursor_loc {
                    continue;
                }
                if let Some(ev) = cand_local_framed.get(&ml).cloned() {
                    inv_st.env.local_expr.insert(ml, ev.clone());
                    inv_local_framed.push((ml, ev));
                } else {
                    inv_st.env.fresh_sym_for_local(ml);
                    inv_st.len_of_slot.remove(&ml);
                    inv_st.borrowed_elem.remove(&ml);
                    inv_st.cancel_check_locals.remove(&ml);
                    inv_st.guard_check_locals.remove(&ml);
                    inv_st.neg_of_local.remove(&ml);
                    inv_st.cb_result_locals.remove(&ml);
                    inv_st.slice_vec_info.remove(&ml);
                }
            }

            let mut idempotent_fields: Vec<(Local, FieldIdx, String, String)> = Vec::new();
            for &(root, fi) in &w_cycle_fields {
                let fsym = inv_st.env.havoc_field(root, fi);
                if use_cursor_lb
                    && let Some(pos_s) = &pos_sym_opt
                    && let Some((cv, c_entry)) = cand_idempotent_fields.get(&(root, fi)).cloned()
                {
                    inv_st
                        .facts
                        .push(format!("(=> (> {pos_s} {c_entry}) (= {fsym} {cv}))"));
                    idempotent_fields.push((root, fi, cv, c_entry));
                }
            }

            // Evaluate the header condition ON THE HAVOCED `inv_st`!
            let Some(head_cond_smt) =
                self.eval_header_cond(&header_blocks, body_start, &mut inv_st)
            else {
                self.truncated = true;
                return;
            };
            let header_is_positive_lt = head_cond_smt.starts_with("(< ");
            inv_st.facts.push(head_cond_smt);
            let bound_smt_at_head =
                bound_loc.and_then(|bl| inv_st.env.local_expr.get(&bl).cloned());

            let mut proto_int_lbs = Vec::new();
            let mut proto_bool_framed = Vec::new();
            let mut proto_seq_targets = Vec::new();
            for pi in 0..self.work.protocols.len() {
                let gw = &proto_ghost_written[pi];
                let pb = &self.work.protocols[pi];
                for (gn, gs, _) in &pb.machine.ghost_vars {
                    if !gw.contains(gn) {
                        continue;
                    }
                    let entry_val = st.proto_ghosts[pi]
                        .get(gn)
                        .cloned()
                        .unwrap_or_else(|| gn.clone());
                    match gs.as_str() {
                        "Int" => {
                            let g_inv = format!("__inv_p{pi}_{gn}_{hdr}");
                            inv_st.env.declared.insert(g_inv.clone(), "Int".to_owned());
                            inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv.clone());
                            if cand_proto_int_lbs.contains(&(pi, gn.clone())) {
                                inv_st.facts.push(format!("(>= {g_inv} {entry_val})"));
                                proto_int_lbs.push((pi, gn.clone(), entry_val));
                            }
                        }
                        "Bool" => {
                            if cand_proto_bool_framed.contains(&(pi, gn.clone())) {
                                inv_st.proto_ghosts[pi].insert(gn.clone(), entry_val.clone());
                                proto_bool_framed.push((pi, gn.clone(), entry_val));
                            } else {
                                let g_inv = format!("__inv_p{pi}_{gn}_{hdr}");
                                inv_st.env.declared.insert(g_inv.clone(), "Bool".to_owned());
                                inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv);
                            }
                        }
                        "(Seq Int)" => {
                            if use_cursor_lb
                                && let (Some((src_slot, tr)), Some(c_loc), Some(pos_sym)) =
                                    (&inner_slice_info, cursor_loc, &pos_sym_opt)
                                && st.env.local_expr.get(&c_loc).map(String::as_str) == Some("0")
                                && entry_val == "(as seq.empty (Seq Int))"
                            {
                                let sk = slot_key_name(self.func, self.ir, *src_slot);
                                let pos_k = sanitize_smt_ident(pos_sym);
                                let prefix_sym = tr.slice_sym(&sk, "0", &pos_k);
                                let tail_sym = tr.slice_sym(&sk, &pos_k, "total");
                                let total_sym = tr.slice_sym(&sk, "0", "total");
                                for s in [&prefix_sym, &tail_sym, &total_sym] {
                                    inv_st
                                        .env
                                        .declared
                                        .entry(s.clone())
                                        .or_insert_with(|| "(Seq Int)".to_owned());
                                }
                                inv_st.facts.push(format!(
                                    "(= {total_sym} (seq.++ {prefix_sym} {tail_sym}))"
                                ));
                                inv_st.proto_ghosts[pi].insert(gn.clone(), prefix_sym);
                                proto_seq_targets.push((pi, gn.clone(), *src_slot, tr.clone()));
                            } else {
                                let g_inv = format!("__inv_p{pi}_{gn}_{hdr}");
                                inv_st
                                    .env
                                    .declared
                                    .insert(g_inv.clone(), "(Seq Int)".to_owned());
                                inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv);
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Assume ONLY user `#invariant`s whose Init actually PASSED!
            for (inv, &init_ok) in user_invs.iter().zip(user_invs_init_ok.iter()) {
                if init_ok
                    && let Ok(inv_smt) =
                        self.eval_in_state(&inv.expr, &mut inv_st, &empty_extra, None)
                {
                    inv_st.facts.push(inv_smt);
                }
            }

            let loop_frame = ActiveLoopFrame {
                hdr,
                body_start,
                header_blocks: header_blocks.clone(),
                cursor_loc,
                cursor_lb: cursor_lb_opt,
                bound_loc,
                bound_mutated,
                bound_smt_at_head,
                header_is_positive_lt,
                user_invariants: user_invs.clone(),
                local_framed: inv_local_framed,
                idempotent_fields,
                proto_int_lbs,
                proto_bool_framed,
                proto_seq_targets,
            };
            let mut collector = LoopRunCollector::default();

            self.walk_cfg(
                body_start,
                inv_st,
                depth + 1,
                Some(&loop_frame),
                Some(&mut collector),
            );

            if collector.any_auto_failed() {
                // ROLLBACK all VCs & executor state emitted under unverified candidate assumptions!
                self.emitted_vcs.truncate(snap_emitted_len);
                self.immediate_results.truncate(snap_immediate_len);
                self.visited_inline_obs = snap_visited_inline;
                self.checked_trap_sites = snap_checked_traps;
                self.failed_trap_sites = snap_failed_traps;
                self.unsupported_obs = snap_unsupported;
                self.failed_expr_obs = snap_failed_expr;
                self.truncated = snap_truncated;

                if collector.cursor_lb_failed {
                    use_cursor_lb = false;
                }
                for ml in collector.failed_local_framed {
                    cand_local_framed.remove(&ml);
                }
                for rf in collector.failed_idempotent_fields {
                    cand_idempotent_fields.remove(&rf);
                }
                for pg in collector.failed_proto_int_lbs {
                    cand_proto_int_lbs.remove(&pg);
                }
                for pg in collector.failed_proto_bool_framed {
                    cand_proto_bool_framed.remove(&pg);
                }
                continue;
            }

            used_proto_seq_targets = !loop_frame.proto_seq_targets.is_empty();
            final_collector = Some(collector);
            break;
        }

        let Some(mut collector) = final_collector else {
            self.truncated = true;
            return;
        };

        // Commit EVERY verified auto-invariant preservation VC & inner-slice model-equiv VC
        // to `immediate_results` -> `TrustLedger`!
        self.immediate_results
            .append(&mut collector.proved_auto_checks);
        if used_proto_seq_targets {
            for (vc, res) in inner_slice_equiv_proofs {
                self.immediate_results
                    .push((vc.name.clone(), "model-equiv", vc, res));
            }
        }

        // Step 5: Soundly flow to `exit_bb`!
        // CRITICAL SOUNDNESS (R5): if ANY user `#invariant` failed Init or Preservation,
        // NEVER assume it at `exit_bb` — flow a cleanly HAVOCED state over `W_all` instead!
        let all_user_invs_valid =
            user_invs_init_ok.iter().all(|&ok| ok) && !collector.any_user_inv_pres_failed;

        if all_user_invs_valid && !collector.exit_states.is_empty() {
            for exit_st in collector.exit_states {
                self.walk_cfg(
                    exit_bb,
                    exit_st,
                    depth + 1,
                    outer_loop,
                    outer_collector.as_deref_mut(),
                );
            }
        } else if !all_user_invs_valid {
            let mut havoc_exit = st;
            for &ml in &w_all_locals {
                havoc_exit.env.fresh_sym_for_local(ml);
            }
            for &(r, fi) in &w_all_fields {
                havoc_exit.env.havoc_field(r, fi);
            }
            if let Some(exit_cond) =
                self.eval_header_cond(&header_blocks, body_start, &mut havoc_exit)
            {
                havoc_exit.facts.push(format!("(not {exit_cond})"));
            }
            self.walk_cfg(exit_bb, havoc_exit, depth + 1, outer_loop, outer_collector);
        }
    }

    /// THE ONE Unified Body-IR CFG Executor (R1 / R2)!
    fn walk_cfg(
        &mut self,
        bi: usize,
        mut st: SymbolicState,
        depth: usize,
        active_loop: Option<&ActiveLoopFrame>,
        mut loop_collector: Option<&mut LoopRunCollector>,
    ) {
        if bi >= self.func.body.blocks.len() {
            return;
        }
        // Abort remaining exploration of a doomed loop attempt immediately once any
        // candidate auto-invariant failed preservation (the attempt will roll back anyway).
        if loop_collector.as_ref().is_some_and(|c| c.any_auto_failed()) {
            return;
        }
        if depth > self.max_depth || self.emitted_vcs.len() > self.max_vcs {
            self.truncated = true;
            return;
        }

        // Back-edge of active unified Hoare loop!
        if let Some(lp) = active_loop
            && bi == lp.hdr
        {
            let mut eval_st = st.clone();
            let next_pos_opt = lp
                .cursor_loc
                .and_then(|cl| eval_st.env.local_expr.get(&cl).cloned());
            let next_cond_opt =
                self.eval_header_cond(&lp.header_blocks, lp.body_start, &mut eval_st);
            let next_cond = if lp.header_is_positive_lt
                && !lp.bound_mutated
                && let (Some(np), Some(b_head)) = (&next_pos_opt, &lp.bound_smt_at_head)
            {
                format!("(< {np} {b_head})")
            } else if lp.header_is_positive_lt
                && let (Some(np), Some(bl)) = (&next_pos_opt, lp.bound_loc)
                && let Some(nb) = eval_st.env.local_expr.get(&bl)
            {
                format!("(< {np} {nb})")
            } else {
                next_cond_opt.unwrap_or_else(|| "true".to_owned())
            };

            // 1. Unconditional Hoare Preservation (`{I ∧ B} S {I}`) for explicit user `#invariant`s
            //    BEFORE branching on `next_cond` (holds on BOTH continuing AND final iterations!).
            {
                let empty_extra = BTreeMap::new();
                for inv in &lp.user_invariants {
                    match self.eval_in_state(&inv.expr, &mut st, &empty_extra, None) {
                        Ok(concl) => {
                            let vc = self.make_vc(
                                format!("{}::inv_pres", inv.obligation),
                                &st,
                                &[],
                                concl,
                                true,
                            );
                            let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                            if !res.is_proved(self.opts.strict)
                                && let Some(ref mut col) = loop_collector
                            {
                                col.any_user_inv_pres_failed = true;
                            }
                            self.immediate_results.push((
                                inv.obligation.clone(),
                                "loop-invariant",
                                vc,
                                res,
                            ));
                        }
                        Err(err) => {
                            if let Some(ref mut col) = loop_collector {
                                col.any_user_inv_pres_failed = true;
                            }
                            self.record_expr_err(inv.obligation.clone(), err);
                        }
                    }
                }
            }

            // Branch A: Continuing iteration (`next_cond` holds) -> VERIFY EVERY ACTIVE
            // AUTO-INVARIANT CANDIDATE UNDER `self.opts.strict` (Round-6 Rule 1)!
            {
                let mut cont_st = st.clone();
                cont_st.facts.push(next_cond.clone());

                // A1. Cursor lower-bound candidate (`c_entry <= next_pos`) — fixes GPT-6 P0-1!
                if let Some(c_entry) = &lp.cursor_lb {
                    if let Some(np) = &next_pos_opt {
                        let ob = format!(
                            "loop_auto_inv::{}::hdr_{}::cursor_lb",
                            self.func.name, lp.hdr
                        );
                        let vc = self.make_vc(
                            ob.clone(),
                            &cont_st,
                            &[],
                            format!("(<= {c_entry} {np})"),
                            true,
                        );
                        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push((ob, "loop-auto-inv", vc, res));
                            }
                        } else if let Some(ref mut col) = loop_collector {
                            col.cursor_lb_failed = true;
                        }
                    } else if let Some(ref mut col) = loop_collector {
                        col.cursor_lb_failed = true;
                    }
                }

                // A2. Self-preserving local frame candidates (`lv == expected_val`)!
                for (ml, expected_val) in &lp.local_framed {
                    if let Some(lv) = cont_st.env.local_expr.get(ml).cloned() {
                        let ob = format!(
                            "loop_auto_inv::{}::hdr_{}::local_{}",
                            self.func.name, lp.hdr, ml.0
                        );
                        let vc = self.make_vc(
                            ob.clone(),
                            &cont_st,
                            &[],
                            format!("(= {lv} {expected_val})"),
                            true,
                        );
                        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push((ob, "loop-auto-inv", vc, res));
                            }
                        } else if let Some(ref mut col) = loop_collector {
                            col.failed_local_framed.insert(*ml);
                        }
                    } else if let Some(ref mut col) = loop_collector {
                        col.failed_local_framed.insert(*ml);
                    }
                }

                // A3. Idempotent constant-field candidates (`next_pos > c_entry => fv == cv`)!
                for (root, fi, cv, c_entry) in &lp.idempotent_fields {
                    if let (Some(np), Some(fv)) = (
                        &next_pos_opt,
                        cont_st.env.field_expr.get(&(*root, *fi)).cloned(),
                    ) {
                        let ob = format!(
                            "loop_auto_inv::{}::hdr_{}::idem_{}_{}",
                            self.func.name, lp.hdr, root.0, fi.0
                        );
                        let vc = self.make_vc(
                            ob.clone(),
                            &cont_st,
                            &[],
                            format!("(=> (> {np} {c_entry}) (= {fv} {cv}))"),
                            true,
                        );
                        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push((ob, "loop-auto-inv", vc, res));
                            }
                        } else if let Some(ref mut col) = loop_collector {
                            col.failed_idempotent_fields.insert((*root, *fi));
                        }
                    } else if let Some(ref mut col) = loop_collector {
                        col.failed_idempotent_fields.insert((*root, *fi));
                    }
                }

                // A4. Protocol ghost lower-bound, boolean-frame, and sequence-slice candidates!
                for (p, gn, lb) in &lp.proto_int_lbs {
                    if let Some(gv) = cont_st.proto_ghosts[*p].get(gn).cloned() {
                        let ob = format!(
                            "loop_auto_inv::{}::hdr_{}::proto_{p}_{gn}_lb",
                            self.func.name, lp.hdr
                        );
                        let vc = self.make_vc(
                            ob.clone(),
                            &cont_st,
                            &[],
                            format!("(>= {gv} {lb})"),
                            true,
                        );
                        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push((ob, "loop-auto-inv", vc, res));
                            }
                        } else if let Some(ref mut col) = loop_collector {
                            col.failed_proto_int_lbs.insert((*p, gn.clone()));
                        }
                    } else if let Some(ref mut col) = loop_collector {
                        col.failed_proto_int_lbs.insert((*p, gn.clone()));
                    }
                }

                for (p, gn, eb) in &lp.proto_bool_framed {
                    if let Some(gv) = cont_st.proto_ghosts[*p].get(gn).cloned() {
                        let ob = format!(
                            "loop_auto_inv::{}::hdr_{}::proto_{p}_{gn}_frame",
                            self.func.name, lp.hdr
                        );
                        let vc =
                            self.make_vc(ob.clone(), &cont_st, &[], format!("(= {gv} {eb})"), true);
                        let res = check_vc(&vc, self.opts.solver, self.opts.strict);
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push((ob, "loop-auto-inv", vc, res));
                            }
                        } else if let Some(ref mut col) = loop_collector {
                            col.failed_proto_bool_framed.insert((*p, gn.clone()));
                        }
                    } else if let Some(ref mut col) = loop_collector {
                        col.failed_proto_bool_framed.insert((*p, gn.clone()));
                    }
                }

                for (p, gn, src_slot, tr) in &lp.proto_seq_targets {
                    if let (Some(gv), Some(np)) =
                        (cont_st.proto_ghosts[*p].get(gn).cloned(), &next_pos_opt)
                    {
                        let sk = slot_key_name(self.func, self.ir, *src_slot);
                        let target_sym = tr.slice_sym(&sk, "0", &sanitize_smt_ident(np));
                        cont_st
                            .env
                            .declared
                            .entry(target_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        self.push_vc(
                            &self.work.protocols[*p].sat_obligation,
                            "async-protocol",
                            "loop_preservation",
                            &cont_st,
                            &[],
                            format!("(= {gv} {target_sym})"),
                            true,
                        );
                    }
                }
            }

            // Branch B: Loop terminates (`¬next_cond`) -> collect exit state for Step 5!
            {
                let mut exit_st = st;
                exit_st.facts.push(format!("(not {next_cond})"));
                if lp.header_is_positive_lt
                    && !lp.bound_mutated
                    && let (Some(np), Some(b_head)) = (&next_pos_opt, &lp.bound_smt_at_head)
                {
                    for (_, _, src_slot, tr) in &lp.proto_seq_targets {
                        let sk = slot_key_name(self.func, self.ir, *src_slot);
                        let lim_sym = tr.slice_sym(&sk, "0", &sanitize_smt_ident(np));
                        let tot_sym = tr.slice_sym(&sk, "0", "total");
                        exit_st
                            .env
                            .declared
                            .entry(lim_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        exit_st
                            .env
                            .declared
                            .entry(tot_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        exit_st
                            .facts
                            .push(format!("(=> (= {np} {b_head}) (= {lim_sym} {tot_sym}))"));
                    }
                }
                if let Some(col) = loop_collector {
                    col.exit_states.push(exit_st);
                }
            }
            return;
        }

        // Entering a natural loop header!
        if self.natural_loops.contains_key(&bi) && active_loop.is_none_or(|lp| lp.hdr != bi) {
            self.execute_unified_loop(bi, st, depth, active_loop, loop_collector);
            return;
        }

        let blk = &self.func.body.blocks[bi];
        for (ii, inst) in blk.instructions.iter().enumerate() {
            self.check_anchored_inline_stmts(bi, ii, &mut st);
            if let InstructionKind::Assign { dest, value } = &inst.kind {
                self.check_arith_no_trap_inst(bi, ii, dest, value, &st);
                if let Some(dl) = dest.as_local() {
                    if let Rvalue::Unary {
                        op: UnOp::Not,
                        operand: Operand::Copy(p) | Operand::Move(p),
                    } = value
                        && let Some(sl) = p.as_local()
                    {
                        st.neg_of_local.insert(dl, sl);
                    } else {
                        st.neg_of_local.remove(&dl);
                    }
                    if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                        && let Some(sl) = p.as_local()
                    {
                        if let Some(&ls) = st.len_of_slot.get(&sl) {
                            st.len_of_slot.insert(dl, ls);
                        }
                        if let Some(sv) = st.slice_vec_info.get(&sl).cloned() {
                            st.slice_vec_info.insert(dl, sv);
                        }
                        if st.cancel_check_locals.contains(&sl) {
                            st.cancel_check_locals.insert(dl);
                        }
                        if let Some(ga) = st.guard_check_locals.get(&sl).cloned() {
                            st.guard_check_locals.insert(dl, ga);
                        }
                        if st.cb_result_locals.contains(&sl) {
                            st.cb_result_locals.insert(dl);
                        }
                    }
                }
                st.env.step_assign(dest, value);
                if matches!(value, Rvalue::Len(_))
                    && let Some(l) = dest.as_local()
                    && let Some(sym) = st.env.local_expr.get(&l)
                {
                    st.facts.push(format!("(>= {sym} 0)"));
                }
            }
        }

        // Check inline assertions anchored immediately before the block terminator!
        self.check_anchored_inline_stmts(bi, blk.instructions.len(), &mut st);

        match &blk.terminator {
            Terminator::Return { value } => {
                let ret_smt = st.env.operand_smt(value);
                self.check_return_obligations(&mut st, &ret_smt);
            }
            Terminator::Goto { target } => {
                self.walk_cfg(target.index(), st, depth + 1, active_loop, loop_collector);
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                ..
            } => {
                let c = st.env.operand_smt(cond);
                st.facts
                    .push(if *expected { c } else { format!("(not {c})") });
                self.walk_cfg(target.index(), st, depth + 1, active_loop, loop_collector);
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = st.env.operand_smt(discr);
                let is_bool = st.env.is_bool_operand(discr);
                let discr_local = match discr {
                    Operand::Copy(p) | Operand::Move(p) => p.as_local(),
                    _ => None,
                };
                let apply_obs = |s: &mut SymbolicState, is_true_branch: bool| {
                    let Some(dl) = discr_local else {
                        return;
                    };
                    let (orig_l, effective_val) = if let Some(&inner) = s.neg_of_local.get(&dl) {
                        (inner, !is_true_branch)
                    } else {
                        (dl, is_true_branch)
                    };
                    for pi in 0..self.work.protocols.len() {
                        if s.cancel_check_locals.contains(&orig_l) && effective_val {
                            s.proto_obs[pi].cancelled = "true".to_owned();
                        }
                        if let Some(ga) = s.guard_check_locals.get(&orig_l)
                            && !effective_val
                        {
                            let eq_expr = match &self.work.protocols[pi].expected_id_smt {
                                Some(exp_id) => {
                                    if ga == exp_id {
                                        "true".to_owned()
                                    } else {
                                        format!("(= {ga} {exp_id})")
                                    }
                                }
                                None => "true".to_owned(),
                            };
                            s.proto_obs[pi].inactive =
                                ObsFlags::or_bool(&s.proto_obs[pi].inactive, &eq_expr);
                        }
                        if s.cb_result_locals.contains(&orig_l) && !effective_val {
                            s.proto_obs[pi].rejected = "true".to_owned();
                        }
                    }
                };

                if is_bool && (d_smt == "true" || d_smt == "false") {
                    let vt = d_smt == "true";
                    let chosen = arms
                        .iter()
                        .find(|(v, _)| (*v != 0) == vt)
                        .map(|(_, t)| t.index())
                        .unwrap_or_else(|| otherwise.index());
                    apply_obs(&mut st, vt);
                    self.walk_cfg(chosen, st, depth + 1, active_loop, loop_collector);
                    return;
                }

                for (val, target) in arms {
                    let mut bst = st.clone();
                    if is_bool {
                        let is_t = *val != 0;
                        bst.facts.push(if is_t {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                        apply_obs(&mut bst, is_t);
                    } else {
                        bst.facts.push(format!("(= {d_smt} {val})"));
                    }
                    self.walk_cfg(
                        target.index(),
                        bst,
                        depth + 1,
                        active_loop,
                        loop_collector.as_deref_mut(),
                    );
                }
                let mut est = st;
                for (val, _) in arms {
                    if is_bool {
                        let is_t = *val == 0;
                        est.facts.push(if is_t {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                        apply_obs(&mut est, is_t);
                    } else {
                        est.facts.push(format!("(not (= {d_smt} {val}))"));
                    }
                }
                self.walk_cfg(
                    otherwise.index(),
                    est,
                    depth + 1,
                    active_loop,
                    loop_collector,
                );
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                cancel,
            } => {
                // 1. Suspension / cancel-edge check!
                if self.is_suspend_call(callee) || cancel.is_some() {
                    self.check_cancel_edge(&st, cancel.map(|c| c.index()));
                }

                // 2. Determine EXACT execution phase (`Body` / `NormalCleanup` / `CancelCleanup`) (R8)!
                let call_phase = self.phase_for_span(bi, blk.terminator_span, Some(callee));
                st.phase = call_phase;

                // 3. Emit verified same-transform sequence-splitting axioms for any slice-loop Vec arg!
                for a in args {
                    if let Operand::Copy(p) | Operand::Move(p) = a
                        && let Some(al) = p.as_local()
                        && let Some((src_slot, lo_smt, hi_smt, tr)) =
                            st.slice_vec_info.get(&al).cloned()
                    {
                        let sk = slot_key_name(self.func, self.ir, src_slot);
                        let lo_k = sanitize_smt_ident(&lo_smt);
                        let hi_k = sanitize_smt_ident(&hi_smt);
                        let ax_key = format!("{}_{sk}_{lo_k}_{hi_k}", tr.op_tag);
                        if st.slice_axioms_emitted.insert(ax_key) {
                            let s_0_lo = tr.slice_sym(&sk, "0", &lo_k);
                            let s_lo_hi = tr.slice_sym(&sk, &lo_k, &hi_k);
                            let s_0_hi = tr.slice_sym(&sk, "0", &hi_k);
                            let s_hi_tot = tr.slice_sym(&sk, &hi_k, "total");
                            let s_0_tot = tr.slice_sym(&sk, "0", "total");
                            for s in [&s_0_lo, &s_lo_hi, &s_0_hi, &s_hi_tot, &s_0_tot] {
                                st.env
                                    .declared
                                    .entry(s.clone())
                                    .or_insert_with(|| "(Seq Int)".to_owned());
                            }
                            // Replace any superseded coarse partition `(= s_0_tot (seq.++ s_0_lo ...))`
                            // with the strictly stronger refined partition `s_0_hi = s_0_lo ++ s_lo_hi`
                            // and `s_0_tot = s_0_hi ++ s_hi_tot` (avoids overlapping word equations that
                            // cause cvc5 Alethe Fresh Skolem aborts).
                            let coarse_prefix = format!("(= {s_0_tot} (seq.++ {s_0_lo} ");
                            st.facts.retain(|h| !h.starts_with(&coarse_prefix));
                            st.facts
                                .push(format!("(= {s_0_hi} (seq.++ {s_0_lo} {s_lo_hi}))"));
                            st.facts
                                .push(format!("(= {s_0_tot} (seq.++ {s_0_hi} {s_hi_tot}))"));
                            if let Some(lp) = active_loop
                                && let Some(b_head) = &lp.bound_smt_at_head
                                && !lp.bound_mutated
                            {
                                st.facts.push(format!(
                                    "(=> (= {hi_smt} {b_head}) (= {s_hi_tot} (as seq.empty (Seq Int))))"
                                ));
                            }
                        }
                    }
                }

                // 4. Collect matching protocol `after` handlers across ALL active protocols for `call_phase`!
                let mut matched_per_proto: Vec<(usize, Vec<AfterClause>)> = Vec::new();
                for pi in 0..self.work.protocols.len() {
                    let hs = self.matching_after_handlers(pi, callee, &st.env, call_phase);
                    if !hs.is_empty() {
                        matched_per_proto.push((pi, hs));
                    }
                }

                if !matched_per_proto.is_empty() {
                    let arg_smts: Vec<String> =
                        args.iter().map(|a| st.env.operand_smt(a)).collect();
                    let ret_is_bool = dest
                        .as_local()
                        .is_some_and(|dl| st.env.local_is_bool.contains(&dl));
                    let any_branches_on_ret = matched_per_proto.iter().any(|(_, hs)| {
                        hs.iter().any(|h| {
                            h.ret
                                .as_ref()
                                .is_some_and(|r| stmts_branch_on_ident(&h.stmts, r))
                        })
                    });
                    let branches: Vec<Option<&str>> = if ret_is_bool && any_branches_on_ret {
                        vec![Some("true"), Some("false")]
                    } else {
                        vec![None]
                    };

                    for br in branches {
                        let mut bst = st.clone();
                        let ret_sym = if let Some(bval) = br {
                            if let Some(dl) = dest.as_local() {
                                bst.env.local_expr.insert(dl, bval.to_owned());
                                bst.cb_result_locals.insert(dl);
                            }
                            if bval == "false" {
                                for obs in &mut bst.proto_obs {
                                    obs.rejected = "true".to_owned();
                                }
                            }
                            Some(bval.to_owned())
                        } else {
                            dest.as_local().map(|dl| {
                                bst.cb_result_locals.insert(dl);
                                bst.env.fresh_sym_for_local(dl)
                            })
                        };

                        for (pi, hs) in &matched_per_proto {
                            let mut pextra = match self.build_proto_extra(*pi, &mut bst, None) {
                                Ok(p) => p,
                                Err(err) => {
                                    self.record_expr_err(
                                        self.work.protocols[*pi].sat_obligation.clone(),
                                        err,
                                    );
                                    continue;
                                }
                            };
                            let cur_snap = bst.env.clone();
                            let mut failed_tr = false;
                            for h in hs {
                                let tr = match compile_after_transition(
                                    h,
                                    &cur_snap,
                                    &self.entry_env,
                                    Some(self.func),
                                    Some(self.ir),
                                    &pextra,
                                    &arg_smts,
                                    ret_sym.as_deref(),
                                    &mut bst.env.declared,
                                ) {
                                    Ok(t) => t,
                                    Err(err) => {
                                        self.record_expr_err(
                                            self.work.protocols[*pi].sat_obligation.clone(),
                                            err,
                                        );
                                        failed_tr = true;
                                        break;
                                    }
                                };
                                for (guard, assert_smt) in tr.asserts {
                                    let concl = if guard == "true" {
                                        assert_smt
                                    } else {
                                        format!("(=> {guard} {assert_smt})")
                                    };
                                    self.push_vc(
                                        &self.work.protocols[*pi].sat_obligation,
                                        "async-protocol",
                                        &format!("after_{}", h.callee),
                                        &bst,
                                        &[],
                                        concl,
                                        true,
                                    );
                                }
                                pextra = tr.next_state;
                            }
                            if !failed_tr {
                                for (gn, _, _) in &self.work.protocols[*pi].machine.ghost_vars {
                                    if let Some(nv) = pextra.get(gn) {
                                        bst.proto_ghosts[*pi].insert(gn.clone(), nv.clone());
                                    }
                                }
                            }
                        }
                        self.walk_cfg(
                            target.index(),
                            bst,
                            depth + 1,
                            active_loop,
                            loop_collector.as_deref_mut(),
                        );
                    }
                    return;
                }

                // 5. Built-in intrinsics, pure helper calls, and explicit guard callbacks!
                match callee {
                    Callee::Intrinsic(IntrinsicOp::VecNew) => {
                        if let Some(dl) = dest.as_local() {
                            st.env
                                .local_expr
                                .insert(dl, "(as seq.empty (Seq Int))".to_owned());
                            st.env.local_is_seq.insert(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecLen) => {
                        if let Some(dl) = dest.as_local() {
                            if let Some(a0) = args.first()
                                && let Some(ss) = st.env.resolve_vec_slot(a0)
                            {
                                st.len_of_slot.insert(dl, ss);
                                let sym = st.env.fresh_sym_for_local(dl);
                                st.facts.push(format!("(>= {sym} 0)"));
                                if let Some(seq_s) = st.env.read_vec_slot(ss) {
                                    st.seq_len_eqs.push((sym.clone(), seq_s));
                                }
                                let sk = slot_key_name(self.func, self.ir, ss);
                                for mb in &self.work.model_bindings {
                                    if mb.src_slot == ss {
                                        let total_sym = mb.transform.slice_sym(&sk, "0", "total");
                                        st.env
                                            .declared
                                            .entry(total_sym.clone())
                                            .or_insert_with(|| "(Seq Int)".to_owned());
                                        st.facts.push(format!(
                                            "(=> (= {sym} 0) (= {total_sym} (as seq.empty (Seq Int))))"
                                        ));
                                    }
                                }
                            } else {
                                let sym = st.env.fresh_sym_for_local(dl);
                                st.facts.push(format!("(>= {sym} 0)"));
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecPush) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(slot) = st.env.resolve_vec_slot(a0)
                            && let Some(cur_s) = st.env.read_vec_slot(slot)
                        {
                            let val_s = st.env.operand_smt(a1);
                            st.env.write_vec_slot(
                                slot,
                                format!("(seq.++ {cur_s} (seq.unit {val_s}))"),
                            );
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                        if let (Some(a0), Some(a1), Some(dl)) =
                            (args.first(), args.get(1), dest.as_local())
                            && let Some(ss) = st.env.resolve_vec_slot(a0)
                            && let Some(seq_s) = st.env.read_vec_slot(ss)
                        {
                            let idx_s = st.env.operand_smt(a1);
                            st.env
                                .local_expr
                                .insert(dl, format!("(seq.nth {seq_s} {idx_s})"));
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => {
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                            st.cancel_check_locals.insert(dl);
                        }
                    }
                    Callee::Direct(fid) => {
                        // Inline pure helper method/function calls (e.g. `self.is_gen_active(gen)`)!
                        let mut handled = false;
                        if let Some(cf) = self.ir.functions.get(fid.index())
                            && let Some(dl) = dest.as_local()
                            && cf.body.param_count as usize == args.len()
                        {
                            if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                                && let Some(root) = st.env.resolve_struct_base(p)
                                && st.env.local_adt.contains_key(&root)
                            {
                                let rest_args: Vec<String> =
                                    args.iter().skip(1).map(|a| st.env.operand_smt(a)).collect();
                                let cur_snap = st.env.clone();
                                if let Some(inlined) = crate::expr::inline_pure_method_on_receiver(
                                    self.ir,
                                    cf,
                                    &cur_snap,
                                    root,
                                    &rest_args,
                                    &mut st.env.declared,
                                ) {
                                    st.env.local_expr.insert(dl, inlined);
                                    handled = true;
                                }
                            } else {
                                let all_args: Vec<String> =
                                    args.iter().map(|a| st.env.operand_smt(a)).collect();
                                if let Some(inlined) = inline_pure_fn_with_args(
                                    self.ir,
                                    cf,
                                    &all_args,
                                    None,
                                    &mut st.env.declared,
                                ) {
                                    st.env.local_expr.insert(dl, inlined);
                                    handled = true;
                                }
                            }
                        }
                        if !handled {
                            // Precisely havoc ONLY the fields of each `&mut` struct arg that
                            // `callee` transitively writes (falling back to full havoc if opaque).
                            for (ai, a) in args.iter().enumerate() {
                                if let Operand::Copy(p) | Operand::Move(p) = a
                                    && let Some(r) = st.env.resolve_struct_base(p)
                                    && matches!(
                                        self.func
                                            .body
                                            .locals
                                            .get(r.index())
                                            .and_then(|l| self.ir.tys.get(l.ty)),
                                        Some(TyKind::Ref {
                                            mutability: zil_ir::body::Mutability::Exclusive,
                                            ..
                                        })
                                    )
                                {
                                    if let Some(written) =
                                        callee_param_written_fields(self.ir, *fid, ai, 0)
                                    {
                                        for fi in written {
                                            st.env.havoc_field(r, fi);
                                        }
                                    } else {
                                        st.env.havoc_all_fields_of(r);
                                    }
                                }
                            }
                            if let Some(dl) = dest.as_local() {
                                st.env.fresh_sym_for_local(dl);
                            }
                        }
                    }
                    _ if (0..self.work.protocols.len())
                        .any(|pi| self.is_guard_cb_call(pi, callee, &st.env)) =>
                    {
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                            if let Some(a0) = args.first() {
                                let ga = st.env.operand_smt(a0);
                                st.guard_check_locals.insert(dl, ga);
                            }
                        }
                    }
                    _ => {
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                        }
                    }
                }
                self.walk_cfg(target.index(), st, depth + 1, active_loop, loop_collector);
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
}

fn smt_mentions_token(smt: &str, token: &str) -> bool {
    let bytes = smt.as_bytes();
    let tb = token.as_bytes();
    if tb.is_empty() || tb.len() > bytes.len() {
        return false;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for i in 0..=(bytes.len() - tb.len()) {
        if &bytes[i..i + tb.len()] == tb {
            let left_ok = i == 0 || !is_id(bytes[i - 1]);
            let right_ok = i + tb.len() == bytes.len() || !is_id(bytes[i + tb.len()]);
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

fn collect_ghost_stmt_asserts(stmts: &[GhostStmt], out: &mut Vec<FormalExpr>) {
    for s in stmts {
        match s {
            GhostStmt::Assert(e) => out.push(e.clone()),
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => {
                collect_ghost_stmt_asserts(then_stmts, out);
                collect_ghost_stmt_asserts(else_stmts, out);
            }
            _ => {}
        }
    }
}

fn conjoin_exprs(exprs: &[FormalExpr]) -> FormalExpr {
    let mut it = exprs.iter().cloned();
    let Some(mut acc) = it.next() else {
        return FormalExpr::Bool(true);
    };
    for e in it {
        acc = FormalExpr::Binary {
            op: FormalBinOp::And,
            lhs: Box::new(acc),
            rhs: Box::new(e),
        };
    }
    acc
}

fn formal_expr_path_string(e: &FormalExpr) -> Option<String> {
    match e {
        FormalExpr::Ident(s) => Some(s.clone()),
        FormalExpr::Field { base, name } => {
            Some(format!("{}.{name}", formal_expr_path_string(base)?))
        }
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) => formal_expr_path_string(inner),
        _ => None,
    }
}

fn record_vc_outcome(
    opts: &VerifyOptions,
    ob: &str,
    phase: &'static str,
    vc: &SmtVc,
    res: &VcResult,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> ObligationStatus {
    *auto_proof_lines += 2;
    if res.is_proved(opts.strict) {
        if let Some(alethe) = &res.alethe_report {
            *auto_proof_lines += alethe.steps;
            let status = if opts.level == VerificationLevel::Bounded {
                ObligationStatus::BoundedOnly
            } else {
                ObligationStatus::ProvedAlethe
            };
            ledger.record_obligation(
                ob.to_owned(),
                phase,
                status,
                format!("verified {} semantic Alethe steps", alethe.steps),
                None,
            );
            ledger.smt_checked_proofs.push(ProofRecord {
                obligation: ob.to_owned(),
                engine: "cvc5+alethe".to_owned(),
                steps: alethe.steps,
                vacuity_checked: true,
                proof_object_checked: true,
            });
            status
        } else {
            let status = if opts.level == VerificationLevel::Bounded {
                ObligationStatus::BoundedOnly
            } else {
                ObligationStatus::ProvedSmtTrusted
            };
            ledger.record_obligation(
                ob.to_owned(),
                phase,
                status,
                format!("solver {} UNSAT + SAT(H)", opts.solver.name()),
                None,
            );
            ledger.smt_trusted_vcs.push(ProofRecord {
                obligation: ob.to_owned(),
                engine: opts.solver.name().to_owned(),
                steps: 1,
                vacuity_checked: true,
                proof_object_checked: false,
            });
            status
        }
    } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
        ledger.record_obligation(
            ob.to_owned(),
            phase,
            ObligationStatus::Unknown,
            format!("solver returned unknown for `{}`", vc.name),
            None,
        );
        ObligationStatus::Unknown
    } else {
        let reason = res
            .error
            .clone()
            .unwrap_or_else(|| format!("VC `{}` refuted with concrete counterexample", vc.name));
        ledger.record_obligation(
            ob.to_owned(),
            phase,
            ObligationStatus::Failed,
            reason.clone(),
            res.counterexample.clone(),
        );
        ledger.failures.push(FailureRecord {
            obligation: ob.to_owned(),
            phase: phase.to_owned(),
            reason,
            counterexample: res.counterexample.clone(),
        });
        ObligationStatus::Failed
    }
}

fn find_closure_ir_fn(ir: &IrModule, closure_span: Span, closure_ord: usize) -> Option<usize> {
    let closures: Vec<usize> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| f.body.closure.is_some())
        .map(|(i, _)| i)
        .collect();
    if span_nonempty(closure_span)
        && let Some(&fi) = closures.iter().find(|&&i| {
            let f = &ir.functions[i];
            f.body.blocks.iter().any(|b| {
                span_overlaps(closure_span, b.terminator_span)
                    || b.instructions
                        .iter()
                        .any(|inst| span_overlaps(closure_span, inst.span))
            })
        })
    {
        return Some(fi);
    }
    closures.get(closure_ord).copied()
}

// ============================================================================
// Part 5: Single Unified Module Verification Entry Point (`verify_module_unified`)
// ============================================================================

/// Runs THE SINGLE unified Layer-2 Body-IR verification pass over `verified`, discharging
/// ordinary `#spec` contracts, effect contracts (`no_alloc`/`no_oom`), `no_trap` checked
/// arithmetic, inline `#assert`/`#invariant`/`#proof`/`#ghost assert`, `#protocol` state
/// machines, `ensures_cancel` contributions, and scoped domain stability in one unified
/// architecture (R1–R10).
pub fn verify_module_unified(
    verified: &VerifiedModule,
    _ast_mod: &ast::Module,
    spec: &SpecModule,
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> Vec<FnSemanticProfile> {
    let ir = verified.module();
    let profiles: Vec<FnSemanticProfile> = ir
        .functions
        .iter()
        .map(|f| classify_function(f, &ir.tys))
        .collect();

    // 1. Audit `#protocol` declarations for typed name/type resolution & SAT consistency.
    let _ = audit_protocol_spec_clauses(spec, Some(ir), opts.solver, ledger);

    // 2. Collect module-wide host-written scopes (both param-named & type-qualified).
    let (host_written_named, host_written_typed) = collect_host_written_scopes(ir);

    // 3. Aggregate ALL obligations onto exact resolved `FuncId`s!
    let mut fn_work: BTreeMap<usize, FnWorkItem> = BTreeMap::new();
    let mut audited_no_trap_fns: BTreeSet<usize> = BTreeSet::new();

    // Attach `defer` metadata from AST to each resolved IR function.
    for (fn_name, dinfo) in &spec.fn_defer_info {
        let segs: Vec<String> = split_path_segments(fn_name)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        if let Ok((fi, _)) = resolve_ir_function(ir, &segs) {
            fn_work.entry(fi).or_default().defer_info = dinfo.clone();
        }
    }

    // 3a. Aggregate `#spec` declarations.
    for sp in &spec.specs {
        let target = sp.target.join(".");
        let short = sp.target.last().cloned().unwrap_or_else(|| target.clone());
        if spec.extern_fns.contains(&target) || spec.extern_fns.contains(&short) {
            continue;
        }
        let (fi, func) = match resolve_ir_function(ir, &sp.target) {
            Ok(resolved) => resolved,
            Err(reason) => {
                ledger.record_obligation(
                    format!("spec_target::{target}"),
                    "spec-verify",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: format!("spec_target::{target}"),
                    phase: "spec-verify".to_owned(),
                    reason,
                    counterexample: None,
                });
                continue;
            }
        };
        let profile = &profiles[fi];
        let fn_entry_env = SymEnv::from_function(func, ir);
        let work = fn_work.entry(fi).or_default();
        work.uses_unsafe_or_ffi = profile.uses_unsafe_or_ffi;

        let mut has_no_alloc = false;
        let mut has_no_oom = false;
        let mut has_no_trap = false;
        let mut explicit_stables = Vec::new();
        let mut ensures_idx = 0usize;
        let mut cancel_idx = 0usize;

        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => work.requires.push(e.clone()),
                FormalClause::Ensures(e) => {
                    work.ensures.push((
                        format!("spec_clause::{target}::ensures_{ensures_idx}"),
                        e.clone(),
                    ));
                    ensures_idx += 1;
                }
                FormalClause::EnsuresCancel(e) => {
                    work.ensures_cancel.push((
                        format!("spec_clause::{target}::ensures_cancel_{cancel_idx}"),
                        e.clone(),
                    ));
                    cancel_idx += 1;
                }
                FormalClause::NoAlloc => has_no_alloc = true,
                FormalClause::NoOom => has_no_oom = true,
                FormalClause::NoTrap => has_no_trap = true,
                FormalClause::Stable(e) => {
                    if let Some(p) = formal_expr_path_string(e) {
                        explicit_stables.push(p);
                    }
                }
                FormalClause::GhostLet { name, value } => {
                    work.spec_let_exprs.insert(name.clone(), value.clone());
                    let inner = match value {
                        FormalExpr::Old(e) => e.as_ref(),
                        other => other,
                    };
                    if let FormalExpr::Call { callee, args } = inner
                        && let Some(md) = spec.models.iter().find(|m| m.name == *callee)
                        && let Some(tr) = extract_model_transform(md, args, &fn_entry_env, ir)
                        && let Some(a0) = args.first()
                        && let Some(src_slot) = resolve_vec_source_slot(a0, func, ir)
                    {
                        let src_key = slot_key_name(func, ir, src_slot);
                        work.model_bindings.push(SpecModelBinding {
                            var_name: name.clone(),
                            src_slot,
                            src_key,
                            transform: tr,
                        });
                    }
                }
                _ => {}
            }
        }

        // Effect contracts (`no_alloc`, `no_oom`).
        if has_no_alloc {
            let ob = format!("spec_clause::{target}::no_alloc");
            if profile.no_alloc {
                ledger.record_obligation(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::ProvedKernel,
                    format!(
                        "`{}` contains no heap allocation intrinsics or calls",
                        func.name
                    ),
                    None,
                );
                ledger.kernel_checked_lemmas.push(ProofRecord {
                    obligation: ob,
                    engine: "effect-checker".to_owned(),
                    steps: 1,
                    vacuity_checked: true,
                    proof_object_checked: true,
                });
            } else {
                let reason = format!(
                    "`{}` violates `#spec` `no_alloc`: Body IR allocates",
                    func.name
                );
                ledger.record_obligation(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob,
                    phase: "effect-contract".to_owned(),
                    reason,
                    counterexample: None,
                });
            }
        }
        if has_no_oom {
            let ob = format!("spec_clause::{target}::no_oom");
            if profile.no_oom {
                ledger.record_obligation(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::ProvedKernel,
                    format!(
                        "`{}` contains no fallible/OOM-trapping allocation",
                        func.name
                    ),
                    None,
                );
                ledger.kernel_checked_lemmas.push(ProofRecord {
                    obligation: ob,
                    engine: "effect-checker".to_owned(),
                    steps: 1,
                    vacuity_checked: true,
                    proof_object_checked: true,
                });
            } else {
                let reason = format!(
                    "`{}` violates `#spec` `no_oom`: Body IR contains OOM-trapping allocation",
                    func.name
                );
                ledger.record_obligation(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob,
                    phase: "effect-contract".to_owned(),
                    reason,
                    counterexample: None,
                });
            }
        }
        if has_no_trap {
            audited_no_trap_fns.insert(fi);
            work.check_no_trap = true;
            work.no_trap_obs
                .push(format!("spec_clause::{target}::no_trap"));
        }

        // Scoped 2-Step Domain Stability (with real IR Region + type-qualified cross-fn alias check!).
        // Runs on EVERY `#spec`-annotated function (returns Ok immediately when `!fp.has_suspend_point`),
        // so suspending ordinary `#spec` functions ALSO require `stable` for host-written cross-suspend reads!
        {
            let fp = extract_domain_read_footprint(func, ir, explicit_stables);
            if let Err(err) = check_domain_stability_with_type_aliases(
                func,
                ir,
                &fp,
                &host_written_named,
                &host_written_typed,
            ) {
                let ob = format!("stability::{}", func.name);
                ledger.record_obligation(
                    ob.clone(),
                    "domain-stability",
                    ObligationStatus::Failed,
                    err.reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob,
                    phase: "domain-stability".to_owned(),
                    reason: err.reason,
                    counterexample: None,
                });
            }
        }

        // Validate and bind EVERY `ensures <cb> satisfies <Proto>(...)` (Issue ⑧ strict callable check!).
        for cl in &sp.clauses {
            let FormalClause::Satisfies {
                target: cb_name,
                protocol: proto_name,
                args: proto_args,
            } = cl
            else {
                continue;
            };
            let sat_ob = format!("spec_clause::{target}::satisfies_{cb_name}_{proto_name}");
            let Some(proto) = spec.protocols.iter().find(|p| p.name == *proto_name) else {
                let reason =
                    format!("protocol `{proto_name}` referenced by `#spec {target}` not found");
                ledger.record_obligation(
                    sat_ob.clone(),
                    "async-protocol",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: sat_ob,
                    phase: "async-protocol".to_owned(),
                    reason,
                    counterexample: None,
                });
                continue;
            };
            let machine = match compile_protocol_machine(proto, Some(ir)) {
                Ok(m) => m,
                Err(err) => {
                    let (status, reason) = match err {
                        ExprError::NameOrType(m) => (ObligationStatus::Failed, m),
                        ExprError::Unsupported(m) => (ObligationStatus::Unsupported, m),
                    };
                    ledger.record_obligation(
                        sat_ob.clone(),
                        "async-protocol",
                        status,
                        reason.clone(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: sat_ob,
                        phase: "async-protocol".to_owned(),
                        reason,
                        counterexample: None,
                    });
                    continue;
                }
            };

            let observed_callees: BTreeSet<&str> = machine
                .after_handlers
                .iter()
                .map(|h| h.callee.as_str())
                .collect();

            // Issue ⑧: Strictly check that `cb_name` is a CALLABLE parameter or IR function
            // (NEVER a plain `i64`/`bool`/struct!) and matches `after` handler arity!
            let param_match = func
                .body
                .locals
                .iter()
                .take(func.body.param_count as usize)
                .enumerate()
                .find(|(_, ld)| ld.name.as_deref() == Some(cb_name.as_str()));
            let ir_fn_match = ir.functions.iter().find(|f| {
                f.name == *cb_name || f.name.split(['.', ':']).next_back() == Some(cb_name.as_str())
            });

            let target_err: Option<String> = if let Some((_, ld)) = param_match {
                match callable_ty_info(&ir.tys, ld.ty) {
                    None => Some(format!(
                        "protocol target `{cb_name}` in `#spec {target}` has non-callable type (expected function, closure, or `dyn Fn`)"
                    )),
                    Some(opt_arity) => {
                        if let Some(arity) = opt_arity
                            && let Some(bad_h) = machine
                                .after_handlers
                                .iter()
                                .find(|h| h.callee == *cb_name && h.args.len() != arity)
                        {
                            Some(format!(
                                "protocol target `{cb_name}` expects {arity} argument(s), but `after {}` binds {}",
                                bad_h.callee,
                                bad_h.args.len()
                            ))
                        } else if !observed_callees.is_empty()
                            && !observed_callees.contains(cb_name.as_str())
                        {
                            Some(format!(
                                "protocol target `{cb_name}` in `#spec {target}` is not observed by any `after` handler in `#protocol {proto_name}`"
                            ))
                        } else {
                            None
                        }
                    }
                }
            } else if let Some(cf) = ir_fn_match {
                let arity = cf.body.param_count as usize;
                if let Some(bad_h) = machine
                    .after_handlers
                    .iter()
                    .find(|h| h.callee == *cb_name && h.args.len() != arity)
                {
                    Some(format!(
                        "protocol target function `{cb_name}` takes {arity} parameter(s), but `after {}` binds {}",
                        bad_h.callee,
                        bad_h.args.len()
                    ))
                } else if !observed_callees.is_empty()
                    && !observed_callees.contains(cb_name.as_str())
                {
                    Some(format!(
                        "protocol target `{cb_name}` in `#spec {target}` is not observed by any `after` handler in `#protocol {proto_name}`"
                    ))
                } else {
                    None
                }
            } else {
                Some(format!(
                    "protocol target `{cb_name}` in `#spec {target}` does not exist in `{}`",
                    func.name
                ))
            };

            if let Some(reason) = target_err {
                ledger.record_obligation(
                    sat_ob.clone(),
                    "async-protocol",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: sat_ob,
                    phase: "async-protocol".to_owned(),
                    reason,
                    counterexample: None,
                });
                continue;
            }

            let mut proto_arg_exprs = BTreeMap::new();
            for (idx, (aname, aexpr)) in proto_args.iter().enumerate() {
                if !aname.is_empty() {
                    proto_arg_exprs.insert(aname.clone(), aexpr.clone());
                } else if let Some((pname, _)) = machine.params.get(idx) {
                    proto_arg_exprs.insert(pname.clone(), aexpr.clone());
                }
            }

            // Explicit `inactive` guard callbacks ONLY when `proto_args` references `inactive`
            // AND the parameter is a 1-arg `Bool`-returning callable not observed by `after`!
            let proto_uses_inactive = proto_args
                .iter()
                .any(|(_, aexpr)| formal_expr_mentions_ident(aexpr, "inactive"));
            let mut guard_cb_params = BTreeSet::new();
            if proto_uses_inactive {
                for (i, ld) in func
                    .body
                    .locals
                    .iter()
                    .take(func.body.param_count as usize)
                    .enumerate()
                {
                    if let Some(n) = &ld.name
                        && !observed_callees.contains(n.as_str())
                        && is_bool_guard_callable_ty(&ir.tys, ld.ty)
                    {
                        guard_cb_params.insert(Local::from_index(i));
                    }
                }
            }

            let mut tmp_decls = fn_entry_env.declared.clone();
            let empty_extra = BTreeMap::new();
            let expected_id_smt = find_after_id_param(&machine, &proto_arg_exprs).and_then(|ip| {
                let aexpr = proto_arg_exprs.get(&ip)?;
                let mut ctx = FormalEvalCtx {
                    cur: &fn_entry_env,
                    entry: &fn_entry_env,
                    func: Some(func),
                    ir: Some(ir),
                    extra: &empty_extra,
                    contrib_deltas: None,
                    declared: &mut tmp_decls,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                };
                ctx.lower_and_emit(aexpr).ok()
            });

            work.protocols.push(ProtocolBinding {
                sat_obligation: sat_ob,
                cb_name: cb_name.clone(),
                machine,
                proto_arg_exprs,
                expected_id_smt,
                guard_cb_params,
            });
        }
    }

    // 3b. L2 Bounded mode: audit non-std checked-arith functions even without explicit `#spec`.
    if opts.level == VerificationLevel::Bounded {
        for (fi, func) in ir.functions.iter().enumerate() {
            if !audited_no_trap_fns.contains(&fi)
                && !profiles[fi].arith_trap_sites.is_empty()
                && !func.name.starts_with("std.")
            {
                fn_work.entry(fi).or_default().check_no_trap = true;
            }
        }
    }

    // 3c. Aggregate ALL inline formal statements (`#assert`, `#invariant`, `#proof`, `#ghost assert`)
    //     onto their EXACT Body-IR functions (routing closure statements to lowered closure Body IR!).
    for (fn_name, recs) in &spec.fn_stmt_records {
        let segs: Vec<String> = split_path_segments(fn_name)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let owner_fi = resolve_ir_function(ir, &segs).ok().map(|(fi, _)| fi);

        for (idx, rec) in recs.iter().enumerate() {
            let (ob, phase_tag, opt_node_ok): (String, &'static str, bool) = match &rec.node {
                FormalStmtNode::Assert(_) => (
                    format!("stmt::{fn_name}::assert_{idx}"),
                    "inline-stmt",
                    true,
                ),
                FormalStmtNode::Invariant(_) => {
                    let ob = format!("stmt::{fn_name}::invariant_{idx}");
                    if !rec.inside_loop {
                        let reason = format!(
                            "`#invariant` #{idx} in `{fn_name}` appears outside any loop (`while`/`for`/`loop`)"
                        );
                        ledger.record_obligation(
                            ob.clone(),
                            "inline-stmt",
                            ObligationStatus::Failed,
                            reason.clone(),
                            None,
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: ob,
                            phase: "inline-stmt".to_owned(),
                            reason,
                            counterexample: None,
                        });
                        continue;
                    }
                    (ob, "loop-invariant", true)
                }
                FormalStmtNode::Proof(steps) => {
                    let ob = format!("stmt::{fn_name}::proof_{idx}");
                    if steps.is_empty() {
                        let reason =
                            format!("empty `#proof {{}}` block in `{fn_name}` proves nothing");
                        ledger.record_obligation(
                            ob.clone(),
                            "inline-stmt",
                            ObligationStatus::Failed,
                            reason.clone(),
                            None,
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: ob,
                            phase: "inline-stmt".to_owned(),
                            reason,
                            counterexample: None,
                        });
                        continue;
                    }
                    if steps.iter().all(|s| matches!(s, ProofStep::Consume(_))) {
                        ledger.resolve_preregistered(
                            &ob,
                            "unsafe-drop",
                            ObligationStatus::ProvedKernel,
                            format!(
                                "linear ghost `consume` proof step in `{fn_name}` checked by drop-settlement"
                            ),
                        );
                        continue;
                    }
                    let mut asserts = Vec::new();
                    let mut has_unsupported = false;
                    for s in steps {
                        match s {
                            ProofStep::Assert(e) => asserts.push(e.clone()),
                            ProofStep::Have { prop, .. } => asserts.push(prop.clone()),
                            ProofStep::Consume(_) | ProofStep::Refl | ProofStep::Smt => {}
                            _ => has_unsupported = true,
                        }
                    }
                    if asserts.is_empty() {
                        if has_unsupported {
                            ledger.record_obligation(
                                ob,
                                "inline-stmt",
                                ObligationStatus::Unsupported,
                                format!("inline `#proof` block in `{fn_name}` contains unsupported tactic steps"),
                                None,
                            );
                        } else {
                            ledger.resolve_preregistered(
                                &ob,
                                "inline-stmt",
                                ObligationStatus::ProvedKernel,
                                format!("trivial inline `#proof` step in `{fn_name}`"),
                            );
                        }
                        continue;
                    }
                    (ob, "inline-stmt", true)
                }
                FormalStmtNode::Ghost(gs) => {
                    let mut asserts = Vec::new();
                    collect_ghost_stmt_asserts(gs, &mut asserts);
                    if asserts.is_empty() {
                        continue;
                    }
                    (
                        format!("stmt::{fn_name}::ghost_assert_{idx}"),
                        "inline-stmt",
                        true,
                    )
                }
                FormalStmtNode::Decreases(_) => {
                    ledger.record_obligation(
                        format!("stmt::{fn_name}::decreases_{idx}"),
                        "inline-stmt",
                        ObligationStatus::Unsupported,
                        format!(
                            "inline `#decreases` termination measure in `{fn_name}` is not yet mechanically verified"
                        ),
                        None,
                    );
                    continue;
                }
                FormalStmtNode::Reason(_) => continue,
            };
            let _ = opt_node_ok;

            // Route closure-body formal statements directly to the lowered closure `Function`!
            let closure_step = rec
                .control_path
                .iter()
                .enumerate()
                .rev()
                .find_map(|(pos, step)| match step {
                    AstControlStep::Closure {
                        closure_span,
                        closure_ord,
                    } => Some((pos, *closure_span, *closure_ord)),
                    _ => None,
                });

            let (target_fi_opt, routed_rec) = if let Some((pos, cspan, cord)) = closure_step {
                let mut trimmed = rec.clone();
                trimmed.control_path = rec.control_path[pos + 1..].to_vec();
                (find_closure_ir_fn(ir, cspan, cord), trimmed)
            } else {
                (owner_fi, rec.clone())
            };

            let Some(tfi) = target_fi_opt else {
                ledger.record_obligation(
                    ob.clone(),
                    phase_tag,
                    ObligationStatus::Unsupported,
                    format!(
                        "could not bind inline formal statement `{ob}` in `{fn_name}` to a lowered Body-IR function"
                    ),
                    None,
                );
                continue;
            };
            fn_work
                .entry(tfi)
                .or_default()
                .inline_records
                .push((ob, routed_rec, phase_tag));
        }
    }

    // 4. Execute THE ONE unified `UnifiedExecutor` ONCE per function with obligations!
    for (fi, work) in &fn_work {
        let func = &ir.functions[*fi];
        let rpo = compute_rpo(func);
        let natural_loops = compute_natural_loops(func);
        let cancel_unwind_blocks = compute_cancel_unwind_blocks(func);
        let has_real_spans = func_has_real_spans(func);

        // Bind ALL inline statements on `func` to exact Body-IR program points (R3)!
        let mut point_checks: BTreeMap<(usize, usize), Vec<InlineCheck>> = BTreeMap::new();
        let mut loop_invariants: BTreeMap<usize, Vec<LoopInvariantCheck>> = BTreeMap::new();
        let mut expected_inline_obs: BTreeSet<String> = BTreeSet::new();

        for (ob, rec, phase_tag) in &work.inline_records {
            match &rec.node {
                FormalStmtNode::Invariant(expr) => {
                    let Some((lspan, lord)) = rec.enclosing_loop else {
                        ledger.record_obligation(
                            ob.clone(),
                            "loop-invariant",
                            ObligationStatus::Failed,
                            format!("`#invariant` `{ob}` has no enclosing loop"),
                            None,
                        );
                        continue;
                    };
                    if let Some(hdr) = find_loop_header_for_ast(
                        func,
                        &rpo,
                        &natural_loops,
                        has_real_spans,
                        lspan,
                        lord,
                    ) {
                        expected_inline_obs.insert(ob.clone());
                        loop_invariants
                            .entry(hdr)
                            .or_default()
                            .push(LoopInvariantCheck {
                                obligation: ob.clone(),
                                expr: expr.clone(),
                            });
                    } else {
                        ledger.record_obligation(
                            ob.clone(),
                            "loop-invariant",
                            ObligationStatus::Unsupported,
                            format!(
                                "could not anchor `#invariant` `{ob}` to a natural loop header in `{}`",
                                func.name
                            ),
                            None,
                        );
                    }
                }
                FormalStmtNode::Assert(expr) => {
                    if let Some(pt) = bind_inline_point(func, ir, &rpo, &natural_loops, rec) {
                        expected_inline_obs.insert(ob.clone());
                        point_checks.entry(pt).or_default().push(InlineCheck {
                            obligation: ob.clone(),
                            expr: expr.clone(),
                            phase_tag,
                        });
                    } else {
                        ledger.record_obligation(
                            ob.clone(),
                            *phase_tag,
                            ObligationStatus::Unsupported,
                            format!(
                                "could not anchor `#assert` `{ob}` to Body IR in `{}`",
                                func.name
                            ),
                            None,
                        );
                    }
                }
                FormalStmtNode::Proof(steps) => {
                    let mut asserts = Vec::new();
                    for s in steps {
                        match s {
                            ProofStep::Assert(e) => asserts.push(e.clone()),
                            ProofStep::Have { prop, .. } => asserts.push(prop.clone()),
                            _ => {}
                        }
                    }
                    let expr = conjoin_exprs(&asserts);
                    if let Some(pt) = bind_inline_point(func, ir, &rpo, &natural_loops, rec) {
                        expected_inline_obs.insert(ob.clone());
                        point_checks.entry(pt).or_default().push(InlineCheck {
                            obligation: ob.clone(),
                            expr,
                            phase_tag,
                        });
                    } else {
                        ledger.record_obligation(
                            ob.clone(),
                            *phase_tag,
                            ObligationStatus::Unsupported,
                            format!(
                                "could not anchor `#proof` `{ob}` to Body IR in `{}`",
                                func.name
                            ),
                            None,
                        );
                    }
                }
                FormalStmtNode::Ghost(gs) => {
                    let mut asserts = Vec::new();
                    collect_ghost_stmt_asserts(gs, &mut asserts);
                    let expr = conjoin_exprs(&asserts);
                    if let Some(pt) = bind_inline_point(func, ir, &rpo, &natural_loops, rec) {
                        expected_inline_obs.insert(ob.clone());
                        point_checks.entry(pt).or_default().push(InlineCheck {
                            obligation: ob.clone(),
                            expr,
                            phase_tag,
                        });
                    } else {
                        ledger.record_obligation(
                            ob.clone(),
                            *phase_tag,
                            ObligationStatus::Unsupported,
                            format!(
                                "could not anchor `#ghost` `{ob}` to Body IR in `{}`",
                                func.name
                            ),
                            None,
                        );
                    }
                }
                _ => {}
            }
        }

        // Build THE ONE shared entry `SymbolicState` (R1 / R4):
        // initializes `SymEnv`, ALL `#spec` `requires` (shared by ordinary + inline + protocol + no_trap!),
        // and ALL active protocol ghost states!
        let entry_env = SymEnv::from_function(func, ir);
        let mut param_names = BTreeMap::new();
        for (i, ld) in func
            .body
            .locals
            .iter()
            .take(func.body.param_count as usize)
            .enumerate()
        {
            if let Some(n) = &ld.name {
                param_names.insert(Local::from_index(i), n.clone());
            }
        }
        let mut init_st = SymbolicState {
            env: entry_env.clone(),
            facts: Vec::new(),
            proto_ghosts: work
                .protocols
                .iter()
                .map(|pb| {
                    pb.machine
                        .ghost_vars
                        .iter()
                        .map(|(gn, _, init_s)| (gn.clone(), init_s.clone()))
                        .collect()
                })
                .collect(),
            proto_obs: vec![ObsFlags::init(); work.protocols.len()],
            phase: ExecutionPhase::Body,
            len_of_slot: BTreeMap::new(),
            borrowed_elem: BTreeMap::new(),
            cancel_check_locals: BTreeSet::new(),
            guard_check_locals: BTreeMap::new(),
            neg_of_local: BTreeMap::new(),
            cb_result_locals: BTreeSet::new(),
            slice_vec_info: BTreeMap::new(),
            slice_axioms_emitted: BTreeSet::new(),
            seq_len_eqs: Vec::new(),
        };

        // Encode EVERY `#spec` `requires` ONCE into the shared entry state `init_st.facts`!
        // Skip FFI/unsafe-only wrappers whose contracts (e.g. `requires has_nul(buf)`) are owned
        // by `unsafe_drop.rs` when there are no protocols or inline assertions on the function.
        let mut req_encode_err: Option<ExprError> = None;
        let encode_reqs = !work.uses_unsafe_or_ffi
            || !work.protocols.is_empty()
            || !expected_inline_obs.is_empty();
        let empty_extra = BTreeMap::new();
        if encode_reqs {
            for req in &work.requires {
                let cur_snap = init_st.env.clone();
                let mut ctx = FormalEvalCtx {
                    cur: &cur_snap,
                    entry: &entry_env,
                    func: Some(func),
                    ir: Some(ir),
                    extra: &empty_extra,
                    contrib_deltas: None,
                    declared: &mut init_st.env.declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                };
                match ctx.lower_and_emit(req) {
                    Ok(r_smt) => init_st.facts.push(r_smt),
                    Err(err) => {
                        req_encode_err = Some(err);
                        break;
                    }
                }
            }
        }
        if let Some(err) = req_encode_err {
            let (status, phase, label) = match &err {
                ExprError::NameOrType(_) => (
                    ObligationStatus::Failed,
                    "typed-logic-ir",
                    "invalid `requires` expression",
                ),
                ExprError::Unsupported(_) => (
                    ObligationStatus::Unsupported,
                    "spec-verify",
                    "unsupported `requires` expression",
                ),
            };
            let msg = format!("{label} in `{}`: {}", func.name, err.message());
            if !work.uses_unsafe_or_ffi {
                for (ob, _) in &work.ensures {
                    ledger.record_obligation(ob.clone(), phase, status, msg.clone(), None);
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        phase: phase.to_owned(),
                        reason: msg.clone(),
                        counterexample: None,
                    });
                }
            }
            for pb in &work.protocols {
                ledger.record_obligation(
                    pb.sat_obligation.clone(),
                    phase,
                    status,
                    msg.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: pb.sat_obligation.clone(),
                    phase: phase.to_owned(),
                    reason: msg.clone(),
                    counterexample: None,
                });
            }
            for ob in &expected_inline_obs {
                ledger.record_obligation(ob.clone(), phase, status, msg.clone(), None);
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    phase: phase.to_owned(),
                    reason: msg.clone(),
                    counterexample: None,
                });
            }
            continue;
        }

        // Anti-vacuity gate at function entry: if explicit `requires` is unsatisfiable
        // (`UNSAT(type_domain ∧ requires)`), fail-closed across ALL obligations of this function!
        if !work.requires.is_empty() && !work.uses_unsafe_or_ffi {
            let mut req_hyps = init_st.env.type_domain_hyps();
            req_hyps.extend(init_st.facts.iter().cloned());
            let req_decls = init_st.env.declarations();
            let uses_quant = req_hyps
                .iter()
                .any(|h| h.contains("(forall ") || h.contains("(exists "));
            let uses_seq = req_hyps.iter().any(|h| h.contains("seq."))
                || req_decls.iter().any(|d| d.contains("(Seq Int)"));
            let req_logic = if uses_quant {
                "ALL"
            } else if uses_seq {
                "QF_SLIA"
            } else {
                "QF_LIA"
            };
            let req_vc = SmtVc {
                name: format!("{}::requires_sat", func.name),
                logic: req_logic.to_owned(),
                declarations: req_decls,
                hypotheses: req_hyps,
                conclusion: "true".to_owned(),
                allow_vacuous: false,
            };
            let req_res = check_vc(&req_vc, opts.solver, false);
            if req_res.vacuity == crate::smt::VacuityStatus::Vacuous {
                let reason = format!(
                    "vacuous `#spec` preconditions (`requires`) on `{}` are unsatisfiable (UNSAT)",
                    func.name
                );
                for (ob, _) in &work.ensures {
                    ledger.record_obligation(
                        ob.clone(),
                        opts.level.as_str(),
                        ObligationStatus::Failed,
                        reason.clone(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        phase: opts.level.as_str().to_owned(),
                        reason: reason.clone(),
                        counterexample: None,
                    });
                }
                for pb in &work.protocols {
                    ledger.record_obligation(
                        pb.sat_obligation.clone(),
                        "async-protocol",
                        ObligationStatus::Failed,
                        reason.clone(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: pb.sat_obligation.clone(),
                        phase: "async-protocol".to_owned(),
                        reason: reason.clone(),
                        counterexample: None,
                    });
                }
                for ob in &expected_inline_obs {
                    ledger.record_obligation(
                        ob.clone(),
                        "inline-stmt",
                        ObligationStatus::Failed,
                        reason.clone(),
                        None,
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: ob.clone(),
                        phase: "inline-stmt".to_owned(),
                        reason: reason.clone(),
                        counterexample: None,
                    });
                }
                continue;
            }
        }

        let max_depth = if opts.level == VerificationLevel::Bounded {
            opts.bounded_steps.clamp(12, 48)
        } else {
            func.body.blocks.len().saturating_mul(4).max(128)
        };
        let mut exec = UnifiedExecutor {
            func,
            ir,
            work,
            opts,
            entry_env,
            param_names,
            natural_loops,
            cancel_unwind_blocks,
            has_real_spans,
            point_checks,
            loop_invariants,
            visited_inline_obs: BTreeSet::new(),
            emitted_vcs: Vec::new(),
            immediate_results: Vec::new(),
            checked_trap_sites: BTreeSet::new(),
            failed_trap_sites: BTreeSet::new(),
            unsupported_obs: BTreeMap::new(),
            failed_expr_obs: BTreeMap::new(),
            vc_counter: 0,
            truncated: false,
            max_depth,
            max_vcs: 768,
        };

        exec.walk_cfg(0, init_st, 0, None, None);

        // 5. Discharge all emitted & immediate VCs and update `TrustLedger` per obligation!
        let mut ob_vc_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut ob_worst_status: BTreeMap<String, ObligationStatus> = BTreeMap::new();
        let mut merge_status = |ob: &str, st: ObligationStatus| {
            *ob_vc_counts.entry(ob.to_owned()).or_insert(0) += 1;
            ob_worst_status
                .entry(ob.to_owned())
                .and_modify(|cur| {
                    if status_rank(st) > status_rank(*cur) {
                        *cur = st;
                    }
                })
                .or_insert(st);
        };

        let mut seen_immediate_vcs: BTreeSet<String> = BTreeSet::new();
        for (ob, phase, vc, res) in &exec.immediate_results {
            if !seen_immediate_vcs.insert(vc.name.clone()) {
                continue;
            }
            let st = record_vc_outcome(opts, &vc.name, phase, vc, res, ledger, auto_proof_lines);
            merge_status(ob, st);
        }

        for item in &exec.emitted_vcs {
            let res = check_vc(&item.vc, opts.solver, opts.strict);
            let st = record_vc_outcome(
                opts,
                &item.vc.name,
                item.phase,
                &item.vc,
                &res,
                ledger,
                auto_proof_lines,
            );
            merge_status(&item.obligation_key, st);
        }

        // Record Typed Logic IR name/type errors as `Failed` (NEVER `Unsupported` or `Proved`!).
        for (ob, reason) in &exec.failed_expr_obs {
            ledger.record_obligation(
                ob.clone(),
                "typed-logic-ir",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                phase: "typed-logic-ir".to_owned(),
                reason: reason.clone(),
                counterexample: None,
            });
            merge_status(ob, ObligationStatus::Failed);
        }

        // Record genuinely unsupported constructs cleanly (fail-closed!).
        for (ob, reason) in &exec.unsupported_obs {
            if exec.failed_expr_obs.contains_key(ob) {
                continue;
            }
            ledger.record_obligation(
                ob.clone(),
                "unified-verify",
                ObligationStatus::Unsupported,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                phase: "unified-verify".to_owned(),
                reason: reason.clone(),
                counterexample: None,
            });
            merge_status(ob, ObligationStatus::Unsupported);
        }

        // Summarize every ordinary `ensures` obligation!
        if !work.uses_unsafe_or_ffi {
            for (ob, _) in &work.ensures {
                if exec.failed_expr_obs.contains_key(ob) || exec.unsupported_obs.contains_key(ob) {
                    continue;
                }
                if exec.truncated {
                    ledger.record_obligation(
                        ob.clone(),
                        opts.level.as_str(),
                        ObligationStatus::Truncated,
                        format!("unified CFG exploration truncated for `{}`", func.name),
                        None,
                    );
                } else if let Some(&st) = ob_worst_status.get(ob) {
                    let count = ob_vc_counts.get(ob).copied().unwrap_or(0);
                    ledger.record_obligation(
                        ob.clone(),
                        opts.level.as_str(),
                        st,
                        format!("discharged {count} unified CFG VC(s) for `{}`", func.name),
                        None,
                    );
                } else {
                    ledger.record_obligation(
                        ob.clone(),
                        opts.level.as_str(),
                        ObligationStatus::Unsupported,
                        format!("no return path reached for `{}`", func.name),
                        None,
                    );
                }
            }
        }

        // Summarize every `#protocol` `satisfies` obligation!
        for pb in &work.protocols {
            let ob = &pb.sat_obligation;
            if exec.failed_expr_obs.contains_key(ob) || exec.unsupported_obs.contains_key(ob) {
                continue;
            }
            if exec.truncated {
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    ObligationStatus::Truncated,
                    format!(
                        "unified CFG exploration truncated for `{}` (`{} satisfies {}`)",
                        func.name, pb.cb_name, pb.machine.name
                    ),
                    None,
                );
            } else if let Some(&st) = ob_worst_status.get(ob) {
                let count = ob_vc_counts.get(ob).copied().unwrap_or(0);
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    st,
                    format!(
                        "discharged {count} unified ghost-instrumented CFG VC(s) for `{} satisfies {}`",
                        pb.cb_name, pb.machine.name
                    ),
                    None,
                );
            } else {
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    ObligationStatus::Unsupported,
                    format!(
                        "no verification conditions generated for `{}` (`{} satisfies {}`)",
                        func.name, pb.cb_name, pb.machine.name
                    ),
                    None,
                );
            }
        }

        // Summarize every `#spec` `ensures_cancel` obligation!
        for (ob, _) in &work.ensures_cancel {
            if exec.failed_expr_obs.contains_key(ob) || exec.unsupported_obs.contains_key(ob) {
                continue;
            }
            if exec.truncated {
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    ObligationStatus::Truncated,
                    format!("cancel-edge verification truncated for `{}`", func.name),
                    None,
                );
            } else if let Some(&st) = ob_worst_status.get(ob) {
                let count = ob_vc_counts.get(ob).copied().unwrap_or(0);
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    st,
                    format!("checked {count} cancel-edge VC(s) in `{}`", func.name),
                    None,
                );
            } else {
                // Function had no suspend/cancel edge -> vacuously satisfied on cancel!
                let st = if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                };
                ledger.record_obligation(
                    ob.clone(),
                    "async-protocol",
                    st,
                    format!("no cancel edge reachable in `{}`", func.name),
                    None,
                );
            }
        }

        // Summarize every anchored inline `#assert` / `#invariant` / `#proof` obligation!
        for ob in &expected_inline_obs {
            if exec.failed_expr_obs.contains_key(ob) || exec.unsupported_obs.contains_key(ob) {
                continue;
            }
            if let Some(&st) = ob_worst_status.get(ob) {
                let count = ob_vc_counts.get(ob).copied().unwrap_or(0);
                ledger.record_obligation(
                    ob.clone(),
                    "inline-stmt",
                    st,
                    format!("verified {count} program-point VC(s) in `{}`", func.name),
                    None,
                );
            } else if exec.truncated {
                ledger.record_obligation(
                    ob.clone(),
                    "inline-stmt",
                    ObligationStatus::Truncated,
                    format!("unified CFG exploration truncated before reaching `{ob}`"),
                    None,
                );
            } else {
                ledger.record_obligation(
                    ob.clone(),
                    "inline-stmt",
                    ObligationStatus::Unsupported,
                    format!(
                        "program point for `{ob}` was not reached in `{}`",
                        func.name
                    ),
                    None,
                );
            }
        }

        // Summarize `no_trap` obligations!
        for ob in &work.no_trap_obs {
            if !exec.truncated && exec.failed_trap_sites.is_empty() {
                let st = if opts.level == VerificationLevel::Bounded {
                    ObligationStatus::BoundedOnly
                } else if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                };
                ledger.resolve_preregistered(
                    ob,
                    "no-trap-arith",
                    st,
                    format!(
                        "all {} checked arithmetic site(s) in `{}` verified trap-free",
                        exec.checked_trap_sites.len(),
                        func.name
                    ),
                );
            } else {
                ledger.record_obligation(
                    ob.clone(),
                    "no-trap-arith",
                    ObligationStatus::Failed,
                    format!(
                        "checked arithmetic `no_trap` failed or truncated for `{}`",
                        func.name
                    ),
                    None,
                );
            }
        }
    }

    profiles
}

fn status_rank(s: ObligationStatus) -> u8 {
    match s {
        ObligationStatus::ProvedKernel
        | ObligationStatus::ProvedAlethe
        | ObligationStatus::ProvedLeanExternal => 0,
        ObligationStatus::ProvedSmtTrusted => 1,
        ObligationStatus::BoundedOnly => 2,
        ObligationStatus::TrustedAxiom => 3,
        ObligationStatus::Unknown => 4,
        ObligationStatus::Truncated => 5,
        ObligationStatus::Unsupported => 6,
        ObligationStatus::Unproved => 7,
        ObligationStatus::Failed => 8,
    }
}

/// Computes the transitive set of fields of `&mut` parameter `param_idx` written by `callee`
/// (up to call depth 3), returning `None` if `callee` may write arbitrary/unknown fields.
fn callee_param_written_fields(
    ir: &IrModule,
    fid: zil_ir::body::FnId,
    param_idx: usize,
    depth: usize,
) -> Option<BTreeSet<FieldIdx>> {
    if depth > 3 {
        return None;
    }
    let callee_fn = ir.functions.get(fid.index())?;
    if param_idx >= callee_fn.body.param_count as usize {
        return Some(BTreeSet::new());
    }
    let target_loc = Local::from_index(param_idx);
    let mut base_aliases: BTreeSet<Local> = BTreeSet::new();
    let mut field_aliases: BTreeMap<Local, FieldIdx> = BTreeMap::new();
    base_aliases.insert(target_loc);

    let mut written: BTreeSet<FieldIdx> = BTreeSet::new();
    for blk in &callee_fn.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if let Some(dl) = dest.as_local() {
                        match value {
                            Rvalue::Ref {
                                mutability: zil_ir::body::Mutability::Exclusive,
                                place,
                                ..
                            } => {
                                if let PlaceRoot::Local(base) = place.root
                                    && base_aliases.contains(&base)
                                {
                                    if let Some(fi) = first_field_proj(place) {
                                        field_aliases.insert(dl, fi);
                                    } else {
                                        base_aliases.insert(dl);
                                    }
                                }
                            }
                            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                                if let Some(sl) = p.as_local() {
                                    if base_aliases.contains(&sl) {
                                        base_aliases.insert(dl);
                                    } else if let Some(&fi) = field_aliases.get(&sl) {
                                        field_aliases.insert(dl, fi);
                                    }
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if let PlaceRoot::Local(base) = dest.root {
                        if base_aliases.contains(&base) {
                            let fi = first_field_proj(dest)?;
                            written.insert(fi);
                        } else if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        }
                    }
                }
                InstructionKind::Replace { place, .. } => {
                    if let PlaceRoot::Local(base) = place.root {
                        if base_aliases.contains(&base) {
                            let fi = first_field_proj(place)?;
                            written.insert(fi);
                        } else if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Terminator::Call { callee, args, .. } = &blk.terminator {
            match callee {
                Callee::Intrinsic(
                    IntrinsicOp::VecPush
                    | IntrinsicOp::VecTryPush
                    | IntrinsicOp::VecPop
                    | IntrinsicOp::VecReserve
                    | IntrinsicOp::VecTruncate,
                ) => {
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                        && let PlaceRoot::Local(base) = p.root
                    {
                        if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        } else if base_aliases.contains(&base)
                            && let Some(fi) = first_field_proj(p)
                        {
                            written.insert(fi);
                        }
                    }
                }
                Callee::Direct(sub_fid) => {
                    for (sub_ai, arg) in args.iter().enumerate() {
                        if let Operand::Copy(p) | Operand::Move(p) = arg
                            && let PlaceRoot::Local(base) = p.root
                        {
                            if base_aliases.contains(&base) {
                                if let Some(fi) = first_field_proj(p) {
                                    written.insert(fi);
                                } else {
                                    let sub_w = callee_param_written_fields(
                                        ir,
                                        *sub_fid,
                                        sub_ai,
                                        depth + 1,
                                    )?;
                                    written.extend(sub_w);
                                }
                            } else if let Some(&fi) = field_aliases.get(&base) {
                                written.insert(fi);
                            }
                        }
                    }
                }
                Callee::Foreign(_) | Callee::DynSlot { .. } | Callee::Indirect(_)
                    if args.iter().any(|a| {
                        matches!(a, Operand::Copy(p) | Operand::Move(p)
                            if matches!(p.root, PlaceRoot::Local(b)
                                if base_aliases.contains(&b) || field_aliases.contains_key(&b)))
                    }) =>
                {
                    return None;
                }
                _ => {}
            }
        }
    }
    Some(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_ir::body::{ClosureDef, ClosureKind, GenericArgs, IntTy, TyTable};

    #[test]
    fn r6_r8_closure_arity_and_guard_return_ty_enforced() {
        let mut tys = TyTable::new();
        let ty_i64 = tys.intern(TyKind::Int(IntTy::I64));
        let ty_bool = tys.intern(TyKind::Bool);
        let empty_args = tys.intern_args(GenericArgs {
            tys: Vec::new(),
            regions: Vec::new(),
        });

        let c1_bool = tys.add_closure(ClosureDef {
            kind: ClosureKind::Fn,
            type_params: 0,
            captures: Vec::new(),
            params: vec![ty_i64],
            result: ty_bool,
        });
        let c1_i64 = tys.add_closure(ClosureDef {
            kind: ClosureKind::Fn,
            type_params: 0,
            captures: Vec::new(),
            params: vec![ty_i64],
            result: ty_i64,
        });
        let c2_bool = tys.add_closure(ClosureDef {
            kind: ClosureKind::Fn,
            type_params: 0,
            captures: Vec::new(),
            params: vec![ty_i64, ty_i64],
            result: ty_bool,
        });

        let ty_c1_bool = tys.intern(TyKind::Closure {
            def: c1_bool,
            args: empty_args,
        });
        let ty_c1_i64 = tys.intern(TyKind::Closure {
            def: c1_i64,
            args: empty_args,
        });
        let ty_c2_bool = tys.intern(TyKind::Closure {
            def: c2_bool,
            args: empty_args,
        });

        assert_eq!(callable_ty_info(&tys, ty_c1_bool), Some(Some(1)));
        assert_eq!(callable_ty_info(&tys, ty_c1_i64), Some(Some(1)));
        assert_eq!(callable_ty_info(&tys, ty_c2_bool), Some(Some(2)));
        assert_eq!(callable_ty_info(&tys, ty_i64), None);

        assert!(is_bool_guard_callable_ty(&tys, ty_c1_bool));
        assert!(
            !is_bool_guard_callable_ty(&tys, ty_c1_i64),
            "1-arg i64-returning closure MUST NOT pass Bool guard check"
        );
        assert!(
            !is_bool_guard_callable_ty(&tys, ty_c2_bool),
            "2-arg closure MUST NOT pass 1-arg Bool guard check"
        );
    }
}
