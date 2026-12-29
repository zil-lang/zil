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
    field_name_for_adt_idx, find_adt_field_idx, inline_pure_fn_with_args_for_width,
    resolve_vec_source_slot, sanitize_smt_ident,
};
use crate::ledger::{
    FailureKind, FailureRecord, ObligationStatus, ProofRecord, StabilityAssumption, TrustLedger,
    VerificationLevel,
};
use crate::protocol::{
    ProtocolMachine, audit_protocol_spec_clauses_with_cache,
    check_domain_stability_with_type_aliases, collect_host_written_scopes,
    collect_written_ghost_vars, compile_after_transition, compile_protocol_machine,
    compute_may_suspend_fns, extract_domain_read_footprint, first_field_proj,
    stmts_branch_on_ident,
};
use crate::reuse::{
    LemmaDepSummary, ObservedProofGoal, OwnerDependencySlice, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, compute_fn_dependency_slice, goal_result_fp,
    normalize_pointer_width,
};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VcResult, check_vc_with_cache};
use crate::spec_ir::{
    AstControlStep, AstNeighborHint, FnDeferInfo, FnFormalStmtRecord, SpecModule, spec_clause_key,
};
use crate::verify::{SymEnv, VerifyOptions, peel_adt_id, resolve_ir_function, split_path_segments};
pub(crate) use cfg_points::{
    bind_inline_point, callee_param_is_readonly_shared, callee_param_written_fields,
    compute_natural_loops, compute_rpo, find_closure_ir_fn, func_has_real_spans, span_contains,
    span_nonempty,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_base::Span;
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, EdgeKind, Effect, FieldIdx, Function, InstructionKind, IntrinsicOp, Local,
    Module as IrModule, Operand, PlaceRoot, Rvalue, Terminator, TyId, TyKind, UnOp,
};
use zil_syntax::ast;
use zil_syntax::formal::{
    AfterClause, AfterPhase, FormalBinOp, FormalClause, FormalExpr, FormalStmtNode, GhostStmt,
    ModelFnDecl, ProofStep,
};

mod cfg_points;
mod loops;
mod model_equiv;
mod protocol_obs;

use cfg_points::*;
use loops::*;
use model_equiv::*;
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
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            ExecutionPhase::Body => "body",
            ExecutionPhase::NormalCleanup => "normal_cleanup",
            ExecutionPhase::CancelCleanup => "cancel_cleanup",
        }
    }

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

/// Semantic model transform over a source sequence: carries the REAL SMT
/// element predicate `pred_smt` over canonical element fields (`__elem_<field>`), NOT
/// just an opaque AST hash!
#[derive(Clone, Debug)]
pub(crate) struct SymbolicState {
    pub env: SymEnv,
    pub pointer_width: u32,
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
    spec_target: String,
    cb_name: String,
    machine: ProtocolMachine,
    proto_arg_exprs: BTreeMap<String, FormalExpr>,
    expected_id_smt: Option<String>,
    guard_cb_params: BTreeSet<Local>,
}

/// Declaration-ordered entry-phase `#spec` clauses (`requires`, `let`/`ghost let`, `ghost var`).
enum EntrySpecClause {
    Requires {
        req_idx: usize,
        expr: FormalExpr,
    },
    GhostLet {
        let_idx: usize,
        name: String,
        value: FormalExpr,
    },
    GhostVar {
        var_idx: usize,
        name: String,
        value: FormalExpr,
    },
}

/// Isolated obligations for ONE `#spec` block (or inline-only / bounded-only work item)
/// on a Body-IR `Function` (`FuncId`), verified in its own independent symbolic pass (v3).
#[derive(Default)]
struct FnWorkItem {
    block_id: Option<usize>,
    is_multi_block: bool,
    requires: Vec<FormalExpr>,
    entry_clauses: Vec<EntrySpecClause>,
    ensures: Vec<(String, FormalExpr)>, // (obligation_name, expr)
    ensures_cancel: Vec<(String, FormalExpr)>,
    stable_exprs: Vec<FormalExpr>,
    explicit_stables: Vec<String>,
    spec_let_exprs: BTreeMap<String, FormalExpr>,
    spec_let_bindings: BTreeMap<String, crate::expr::SpecLetBinding>,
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

struct LocalizedSubClause {
    vc_label: String,
    clause_id: String,
    concl_smt: String,
}

struct EmittedVc {
    obligation_key: String,
    clause_id: String,
    phase: &'static str,
    vc: SmtVc,
    goal_key: ProofGoalKey,
    sub_clauses: Vec<LocalizedSubClause>,
    over_approximated: bool,
}

pub(super) struct ImmediateVcResult {
    pub(super) obligation_key: String,
    pub(super) clause_id: String,
    pub(super) phase: &'static str,
    pub(super) vc: SmtVc,
    pub(super) res: VcResult,
    pub(super) origin: ProofOrigin,
    pub(super) goal_key: ProofGoalKey,
    pub(super) over_approximated: bool,
}

struct UnifiedExecutor<'a> {
    func: &'a Function,
    ir: &'a IrModule,
    spec: &'a SpecModule,
    work: &'a FnWorkItem,
    opts: &'a VerifyOptions,
    owner_slice: &'a OwnerDependencySlice,
    cache: Option<&'a dyn ProofReuseCache>,
    reuse_stats: &'a mut ProofReuseStats,
    entry_env: SymEnv,
    param_names: BTreeMap<Local, String>,
    may_suspend_fns: BTreeSet<usize>,
    natural_loops: BTreeMap<usize, BTreeSet<usize>>,
    cancel_unwind_blocks: BTreeSet<usize>,
    has_real_spans: bool,
    point_checks: BTreeMap<(usize, usize), Vec<InlineCheck>>,
    loop_invariants: BTreeMap<usize, Vec<LoopInvariantCheck>>,
    visited_inline_obs: BTreeSet<String>,
    emitted_vcs: Vec<EmittedVc>,
    /// Immediate SMT results for obligations checked inline (loop invariants, auto-invariants, model_equiv).
    immediate_results: Vec<ImmediateVcResult>,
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
    pub(super) fn check_vc_cached(
        &mut self,
        vc: &SmtVc,
        program_point: impl Into<String>,
        obligation_kind: impl Into<String>,
        path_id: impl Into<String>,
        exit_phase: ExecutionPhase,
    ) -> (VcResult, ProofOrigin, ProofGoalKey) {
        let goal_key = ProofGoalKey {
            owner_def: self.owner_slice.owner_def.clone(),
            program_point: program_point.into(),
            obligation_kind: obligation_kind.into(),
            path_id: path_id.into(),
            exit_phase: exit_phase.as_str().to_owned(),
        };
        let (res, origin) = check_vc_with_cache(
            vc,
            &goal_key,
            self.owner_slice.dependency_slice_fp,
            self.opts.pointer_width,
            self.opts.solver,
            self.opts.strict,
            self.cache,
            Some(self.reuse_stats),
        );
        (res, origin, goal_key)
    }

    /// THE ONE Unified Body-IR CFG Executor (R1 / R2)!
    fn walk_cfg(
        &mut self,
        bi: usize,
        mut st: Box<SymbolicState>,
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
            // 1. Unconditional Hoare Preservation (`{I ∧ B} S {I}`) for explicit user `#invariant`s
            //    BEFORE re-evaluating header condition/side-effects!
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
                            let (res, origin, goal_key) = self.check_vc_cached(
                                &vc,
                                format!("hdr_{}::backedge", lp.hdr),
                                "loop_inv_pres",
                                vc.name.clone(),
                                st.phase,
                            );
                            if !res.is_proved(self.opts.strict)
                                && let Some(ref mut col) = loop_collector
                            {
                                col.any_user_inv_pres_failed = true;
                            }
                            self.immediate_results.push(ImmediateVcResult {
                                obligation_key: inv.obligation.clone(),
                                clause_id: inv.obligation.clone(),
                                phase: "loop-invariant",
                                vc,
                                res,
                                origin,
                                goal_key,
                                over_approximated: st.env.over_approximated,
                            });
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

            let next_pos_opt = lp
                .cursor_loc
                .and_then(|cl| st.env.local_expr.get(&cl).cloned());
            let mut eval_st = st;
            let Some(next_cond_raw) =
                self.eval_header_cond(&lp.header_blocks, lp.body_start, &mut eval_st, true)
            else {
                self.truncated = true;
                return;
            };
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
                next_cond_raw
            };

            // Branch A: Continuing iteration (`next_cond` holds) -> verify every active
            // auto-invariant candidate under `self.opts.strict`.
            {
                let mut cont_st = eval_st.clone();
                cont_st.facts.push(next_cond.clone());

                // A1. Cursor lower-bound candidate (`c_entry <= next_pos`).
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
                        let (res, origin, goal_key) = self.check_vc_cached(
                            &vc,
                            format!("hdr_{}::auto_cursor_lb", lp.hdr),
                            "loop_auto_inv",
                            vc.name.clone(),
                            cont_st.phase,
                        );
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "loop-auto-inv",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: cont_st.env.over_approximated,
                                });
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
                        let (res, origin, goal_key) = self.check_vc_cached(
                            &vc,
                            format!("hdr_{}::auto_local_{}", lp.hdr, ml.0),
                            "loop_auto_inv",
                            vc.name.clone(),
                            cont_st.phase,
                        );
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "loop-auto-inv",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: cont_st.env.over_approximated,
                                });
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
                        let (res, origin, goal_key) = self.check_vc_cached(
                            &vc,
                            format!("hdr_{}::auto_idem_{}_{}", lp.hdr, root.0, fi.0),
                            "loop_auto_inv",
                            vc.name.clone(),
                            cont_st.phase,
                        );
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "loop-auto-inv",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: cont_st.env.over_approximated,
                                });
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
                        let (res, origin, goal_key) = self.check_vc_cached(
                            &vc,
                            format!("hdr_{}::auto_proto_{p}_{gn}_lb", lp.hdr),
                            "loop_auto_inv",
                            vc.name.clone(),
                            cont_st.phase,
                        );
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "loop-auto-inv",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: cont_st.env.over_approximated,
                                });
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
                        let (res, origin, goal_key) = self.check_vc_cached(
                            &vc,
                            format!("hdr_{}::auto_proto_{p}_{gn}_frame", lp.hdr),
                            "loop_auto_inv",
                            vc.name.clone(),
                            cont_st.phase,
                        );
                        if res.is_proved(self.opts.strict) {
                            if let Some(ref mut col) = loop_collector {
                                col.proved_auto_checks.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "loop-auto-inv",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: cont_st.env.over_approximated,
                                });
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
                        let ob = self.work.protocols[*p].sat_obligation.clone();
                        let clause_id = format!(
                            "spec_clause::{}::protocol::{}::loop_preservation_{gn}",
                            self.work.protocols[*p].spec_target,
                            self.work.protocols[*p].machine.name
                        );
                        self.push_vc_detailed(
                            &ob,
                            &clause_id,
                            "async-protocol",
                            "loop_preservation",
                            &cont_st,
                            &[],
                            format!("(= {gv} {target_sym})"),
                            true,
                            Vec::new(),
                        );
                    }
                }
            }

            // Branch B: Loop terminates (`¬next_cond`) -> collect exit state for Step 5!
            {
                let mut exit_st = eval_st;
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
                    col.exit_states.push(*exit_st);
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
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if let crate::verify::RvalueTrapCheck::Unsupported(tag, reason) =
                        st.env.rvalue_trap_check(dest, value, self.func, self.ir)
                    {
                        st.env.over_approximated = true;
                        if self.work.check_no_trap {
                            let ob = format!("no_trap::{}::bb{bi}_i{ii}_{tag}", self.func.name);
                            self.unsupported_obs.entry(ob).or_insert(reason);
                            self.checked_trap_sites.insert((bi, ii));
                            self.failed_trap_sites.insert((bi, ii));
                        }
                    } else if let Some(guard) =
                        self.check_arith_no_trap_inst(bi, ii, dest, value, &st)
                    {
                        st.facts.push(guard);
                    }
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
                    st.env.step_assign_with_ir(dest, value, Some(self.ir));
                    st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                    if matches!(value, Rvalue::Len(_))
                        && let Some(l) = dest.as_local()
                        && let Some(sym) = st.env.local_expr.get(&l)
                    {
                        st.facts.push(format!("(>= {sym} 0)"));
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    st.env.step_replace(place, value, *old);
                    st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                }
                InstructionKind::Swap { left, right } => {
                    st.env.step_swap(left, right);
                    st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                }
                _ => {}
            }
            if inst.kind.effects().contains(Effect::Suspend) {
                self.check_stable_yield_pre(&format!("bb{bi}_i{ii}"), &mut st);
                self.apply_suspend_havoc(&mut st);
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
                self.check_assert_no_trap(bi, cond, *expected, &st);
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
                let is_susp = blk.terminator.effects().contains(Effect::Suspend)
                    || self.is_suspend_call(callee);
                if is_susp {
                    self.check_stable_yield_pre(&format!("bb{bi}_call"), &mut st);
                }
                if is_susp || cancel.is_some() {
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
                                for (ai, (guard, assert_smt)) in tr.asserts.into_iter().enumerate()
                                {
                                    let concl = if guard == "true" {
                                        assert_smt
                                    } else {
                                        format!("(=> {guard} {assert_smt})")
                                    };
                                    let ob = self.work.protocols[*pi].sat_obligation.clone();
                                    let clause_id = format!(
                                        "spec_clause::{}::protocol::{}::after_{}::assert_{ai}",
                                        self.work.protocols[*pi].spec_target,
                                        self.work.protocols[*pi].machine.name,
                                        h.callee
                                    );
                                    self.push_vc_detailed(
                                        &ob,
                                        &clause_id,
                                        "async-protocol",
                                        &format!("after_{}", h.callee),
                                        &bst,
                                        &[],
                                        concl,
                                        true,
                                        Vec::new(),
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
                        if is_susp {
                            self.apply_suspend_havoc(&mut bst);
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
                            Self::invalidate_slot_caches(&mut st, slot);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecTruncate) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(slot) = st.env.resolve_vec_slot(a0)
                            && let Some(cur_s) = st.env.read_vec_slot(slot)
                        {
                            let new_len = st.env.operand_smt(a1);
                            let trunc_s = format!(
                                "(ite (<= {new_len} 0) (as seq.empty (Seq Int)) (ite (< {new_len} (seq.len {cur_s})) (seq.extract {cur_s} 0 {new_len}) {cur_s}))"
                            );
                            st.env.write_vec_slot(slot, trunc_s);
                            Self::invalidate_slot_caches(&mut st, slot);
                        }
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecPop) => {
                        if let Some(a0) = args.first()
                            && let Some(slot) = st.env.resolve_vec_slot(a0)
                        {
                            match slot {
                                (r, Some(fi)) => {
                                    st.env.havoc_field(r, fi);
                                }
                                (r, None) => {
                                    st.env.fresh_sym_for_local(r);
                                }
                            }
                            Self::invalidate_slot_caches(&mut st, slot);
                        }
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                            && let Some(ss) = st.env.resolve_vec_slot(a0)
                            && let Some(seq_s) = st.env.read_vec_slot(ss)
                        {
                            let idx_s = st.env.operand_smt(a1);
                            let guard =
                                format!("(and (<= 0 {idx_s}) (< {idx_s} (seq.len {seq_s})))");
                            let site_idx = blk.instructions.len();
                            if self.work.check_no_trap
                                && !self.failed_trap_sites.contains(&(bi, site_idx))
                            {
                                let ob = format!("no_trap::{}::bb{bi}_vec_bounds", self.func.name);
                                let vc = self.make_vc(ob.clone(), &st, &[], guard.clone(), true);
                                let (res, origin, goal_key) = self.check_vc_cached(
                                    &vc,
                                    format!("bb{bi}::vec_bounds"),
                                    "no_trap::VecBounds",
                                    vc.name.clone(),
                                    st.phase,
                                );
                                if !res.is_proved(self.opts.strict) {
                                    self.failed_trap_sites.insert((bi, site_idx));
                                }
                                self.checked_trap_sites.insert((bi, site_idx));
                                self.immediate_results.push(ImmediateVcResult {
                                    obligation_key: ob.clone(),
                                    clause_id: ob,
                                    phase: "no-trap-arith",
                                    vc,
                                    res,
                                    origin,
                                    goal_key,
                                    over_approximated: st.env.over_approximated,
                                });
                            }
                            st.facts.push(guard);
                            if let Some(dl) = dest.as_local() {
                                st.env
                                    .local_expr
                                    .insert(dl, format!("(seq.nth {seq_s} {idx_s})"));
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => {
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                            st.cancel_check_locals.insert(dl);
                        }
                    }
                    Callee::Intrinsic(op) if st.env.step_cell_intrinsic(*op, args, dest) => {}
                    Callee::Direct(fid) => {
                        // Inline pure helper method/function calls (e.g. `self.is_gen_active(gen)`)!
                        let mut handled = false;
                        if let Some(cf) = self.ir.functions.get(fid.index())
                            && let Some(dl) = dest.as_local()
                            && cf.body.param_count as usize == args.len()
                        {
                            let cur_snap = st.env.clone();
                            let inline_args: Vec<crate::expr::InlineArg<'_>> = args
                                .iter()
                                .map(|a| crate::expr::resolve_operand_inline_arg(&cur_snap, a))
                                .collect();
                            if let Ok(inlined) = crate::expr::inline_pure_call_guarded(
                                self.ir,
                                cf,
                                &inline_args,
                                self.opts.pointer_width,
                                &mut st.env.declared,
                            ) {
                                if inlined.normal_guard_smt != "true" {
                                    let site_idx = blk.instructions.len() + 1;
                                    if self.work.check_no_trap
                                        && !self.failed_trap_sites.contains(&(bi, site_idx))
                                    {
                                        let ob = format!(
                                            "no_trap::{}::bb{bi}_callee_{}_guard",
                                            self.func.name, cf.name
                                        );
                                        let vc = self.make_vc(
                                            ob.clone(),
                                            &st,
                                            &[],
                                            inlined.normal_guard_smt.clone(),
                                            true,
                                        );
                                        let (res, origin, goal_key) = self.check_vc_cached(
                                            &vc,
                                            format!("bb{bi}::callee_guard"),
                                            "no_trap::callee_guard".to_owned(),
                                            vc.name.clone(),
                                            st.phase,
                                        );
                                        if !res.is_proved(self.opts.strict) {
                                            self.failed_trap_sites.insert((bi, site_idx));
                                        }
                                        self.checked_trap_sites.insert((bi, site_idx));
                                        self.immediate_results.push(ImmediateVcResult {
                                            obligation_key: ob.clone(),
                                            clause_id: ob,
                                            phase: "no-trap-arith",
                                            vc,
                                            res,
                                            origin,
                                            goal_key,
                                            over_approximated: st.env.over_approximated,
                                        });
                                    }
                                    st.facts.push(inlined.normal_guard_smt);
                                }
                                st.env.local_expr.insert(dl, inlined.value_smt);
                                handled = true;
                            } else if let Some(inlined) =
                                crate::passive_ssa::inline_pure_callee_recursive(
                                    self.ir,
                                    cf,
                                    &cur_snap,
                                    args,
                                    self.opts.pointer_width,
                                    0,
                                    &mut st.env.declared,
                                )
                            {
                                for (gi, (gtag, gsmt)) in inlined.trap_guards.iter().enumerate() {
                                    let site_idx = blk.instructions.len() + 1 + gi;
                                    if self.work.check_no_trap
                                        && !self.failed_trap_sites.contains(&(bi, site_idx))
                                    {
                                        let ob = format!(
                                            "no_trap::{}::bb{bi}_callee_{}_{gtag}",
                                            self.func.name, cf.name
                                        );
                                        let vc =
                                            self.make_vc(ob.clone(), &st, &[], gsmt.clone(), true);
                                        let (res, origin, goal_key) = self.check_vc_cached(
                                            &vc,
                                            format!("bb{bi}::callee_{gtag}"),
                                            format!("no_trap::callee_{gtag}"),
                                            vc.name.clone(),
                                            st.phase,
                                        );
                                        if !res.is_proved(self.opts.strict) {
                                            self.failed_trap_sites.insert((bi, site_idx));
                                        }
                                        self.checked_trap_sites.insert((bi, site_idx));
                                        self.immediate_results.push(ImmediateVcResult {
                                            obligation_key: ob.clone(),
                                            clause_id: ob,
                                            phase: "no-trap-arith",
                                            vc,
                                            res,
                                            origin,
                                            goal_key,
                                            over_approximated: st.env.over_approximated,
                                        });
                                    }
                                    st.facts.push(gsmt.clone());
                                }
                                st.env.local_expr.insert(dl, inlined.ret_smt);
                                handled = true;
                            }
                        }
                        if !handled {
                            self.check_call_no_trap(bi, callee, self.spec, &st);
                            self.havoc_mutable_call_args(callee, args, &mut st);
                            self.havoc_call_dest(dest, &mut st);
                        }
                    }
                    _ if (0..self.work.protocols.len())
                        .any(|pi| self.is_guard_cb_call(pi, callee, &st.env)) =>
                    {
                        self.check_call_no_trap(bi, callee, self.spec, &st);
                        self.havoc_mutable_call_args(callee, args, &mut st);
                        self.havoc_call_dest(dest, &mut st);
                        if let Some(dl) = dest.as_local()
                            && let Some(a0) = args.first()
                        {
                            let ga = st.env.operand_smt(a0);
                            st.guard_check_locals.insert(dl, ga);
                        }
                    }
                    _ => {
                        self.check_call_no_trap(bi, callee, self.spec, &st);
                        self.havoc_mutable_call_args(callee, args, &mut st);
                        self.havoc_call_dest(dest, &mut st);
                    }
                }
                if is_susp {
                    self.apply_suspend_havoc(&mut st);
                }
                self.walk_cfg(target.index(), st, depth + 1, active_loop, loop_collector);
            }
            Terminator::Trap(kind) => {
                if *kind != zil_ir::body::TrapKind::Cancel {
                    self.check_trap_no_trap(bi, &st);
                }
            }
            Terminator::Unreachable => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_vc_outcome(
    opts: &VerifyOptions,
    ob: &str,
    clause_id: &str,
    phase: &'static str,
    vc: &SmtVc,
    res: &VcResult,
    origin: ProofOrigin,
    goal_key: &ProofGoalKey,
    owner_slice: &OwnerDependencySlice,
    over_approximated: bool,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> ObligationStatus {
    *auto_proof_lines += vc.generated_smt_lines(opts.strict);
    let status = if res.is_proved(opts.strict) {
        if let Some(alethe) = &res.alethe_report {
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
            ledger.proof_cert_metrics.insert(
                ob.to_owned(),
                (res.alethe_certificate_bytes, res.alethe_replay_ms),
            );
            ledger.smt_checked_proofs.push(ProofRecord {
                obligation: ob.to_owned(),
                engine: "cvc5+alethe".to_owned(),
                steps: alethe.steps,
                vacuity_checked: true,
                proof_object_checked: true,
                origin,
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
                origin,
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
    } else if crate::passive_ssa::vc_uses_floating_point(vc)
        && res.conclusion == SatStatus::Unsat
        && res.error.is_some()
    {
        let reason = format!(
            "symbolic IEEE floating-point proof object for `{}` is not yet supported by strict Alethe checker ({})",
            vc.name,
            res.error.as_deref().unwrap_or("unsupported FP proof rule")
        );
        ledger.record_obligation(
            ob.to_owned(),
            phase,
            ObligationStatus::Unsupported,
            reason,
            None,
        );
        ObligationStatus::Unsupported
    } else {
        let mut kind = res.failure_kind();
        if over_approximated && kind == FailureKind::Counterexample {
            kind = FailureKind::CandidateCounterexample;
        }
        let reason = res.error.clone().unwrap_or_else(|| {
            if kind == FailureKind::CandidateCounterexample {
                format!(
                    "VC `{}` produced candidate counterexample under over-approximated encoding",
                    vc.name
                )
            } else {
                format!("VC `{}` refuted with concrete counterexample", vc.name)
            }
        });
        ledger.record_obligation(
            ob.to_owned(),
            phase,
            ObligationStatus::Failed,
            reason.clone(),
            res.counterexample.clone(),
        );
        ledger.failures.push(FailureRecord {
            obligation: ob.to_owned(),
            owner: Some(owner_slice.owner_def.clone()),
            clause: Some(clause_id.to_owned()),
            path_id: Some(goal_key.path_id.clone()),
            phase: phase.to_owned(),
            kind,
            reason,
            counterexample: res.counterexample.clone(),
        });
        ObligationStatus::Failed
    };
    let steps = if status.is_unproved_or_incomplete() {
        0
    } else {
        res.alethe_report.as_ref().map_or(1, |r| r.steps)
    };
    let obs_origin = if status.is_unproved_or_incomplete() && status != ObligationStatus::Failed {
        ProofOrigin::Uncovered
    } else {
        origin
    };
    observed_goals.push(ObservedProofGoal {
        owner_def: owner_slice.owner_def.clone(),
        goal_key: goal_key.clone(),
        contract_fp: owner_slice.contract_fp,
        result_fp: goal_result_fp(status, status.satisfies_strict(), steps),
        dependency_slice_fp: owner_slice.dependency_slice_fp,
        deps: owner_slice.deps.clone(),
        status,
        origin: obs_origin,
    });
    status
}

pub fn verify_module_unified(
    verified: &VerifiedModule,
    _ast_mod: &ast::Module,
    spec: &SpecModule,
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> Vec<FnSemanticProfile> {
    verify_module_unified_spec(verified, spec, opts, ledger, auto_proof_lines)
}

pub fn verify_module_unified_spec(
    verified: &VerifiedModule,
    spec: &SpecModule,
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> Vec<FnSemanticProfile> {
    let empty_lemmas = BTreeMap::new();
    let mut stats = ProofReuseStats::default();
    let mut observed = Vec::new();
    verify_module_unified_spec_with_cache(
        verified,
        spec,
        opts,
        &empty_lemmas,
        ledger,
        auto_proof_lines,
        None,
        &mut stats,
        &mut observed,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn verify_module_unified_spec_with_cache(
    verified: &VerifiedModule,
    spec: &SpecModule,
    opts: &VerifyOptions,
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
    cache: Option<&dyn ProofReuseCache>,
    reuse_stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> Vec<FnSemanticProfile> {
    let pw = normalize_pointer_width(opts.pointer_width);
    let ir = verified.module();
    let profiles: Vec<FnSemanticProfile> = ir
        .functions
        .iter()
        .map(|f| classify_function(f, &ir.tys))
        .collect();

    // 1. Audit `#protocol` declarations for typed name/type resolution & SAT consistency.
    let _ = audit_protocol_spec_clauses_with_cache(
        spec,
        Some(ir),
        opts.solver,
        pw,
        ledger,
        cache,
        reuse_stats,
        observed_goals,
    );

    // 2. Collect module-wide host-written scopes (both param-named & type-qualified)
    //    and transitively suspending functions.
    let (host_written_named, host_written_typed) = collect_host_written_scopes(ir);
    let may_suspend_fns = compute_may_suspend_fns(ir);

    // 3. Build ISOLATED per-block `FnWorkItem`s (NEVER merging `requires` across `#spec` blocks!).
    let mut work_items: Vec<(usize, FnWorkItem)> = Vec::new();
    let mut audited_no_trap_fns: BTreeSet<usize> = BTreeSet::new();
    let mut defer_by_fn: BTreeMap<usize, FnDeferInfo> = BTreeMap::new();

    // Attach `defer` metadata from AST to each resolved IR function.
    for (fn_name, dinfo) in &spec.fn_defer_info {
        let segs: Vec<String> = split_path_segments(fn_name)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        if let Ok((fi, _)) = resolve_ir_function(ir, &segs) {
            defer_by_fn.insert(fi, dinfo.clone());
        }
    }

    // Pre-count how many `#spec` blocks target each `sp.target` so multi-block slices stay isolated.
    let mut target_block_counts: BTreeMap<&[String], usize> = BTreeMap::new();
    for sp in &spec.specs {
        *target_block_counts.entry(sp.target.as_slice()).or_insert(0) += 1;
    }

    // 3a. Create ONE isolated `FnWorkItem` per `#spec` declaration block!
    for sp in &spec.specs {
        let target = sp.target.join(".");
        // Match exact qualified target name ONLY (never let entry-module `extern fn foo()`
        // shadow `#spec other.foo`).
        if spec.extern_fns.contains(&target) {
            continue;
        }
        let has_commitment = sp.clauses.iter().any(|cl| {
            matches!(
                cl,
                FormalClause::NoTrap
                    | FormalClause::NoAlloc
                    | FormalClause::NoOom
                    | FormalClause::Ensures(_)
                    | FormalClause::EnsuresCancel(_)
                    | FormalClause::Satisfies { .. }
                    | FormalClause::After(_)
                    | FormalClause::Decreases(_)
                    | FormalClause::Terminates
                    | FormalClause::Modifies(_)
                    | FormalClause::Invariant(_)
                    | FormalClause::ProofBlock(_)
            )
        });
        if !has_commitment {
            // Already recorded as `FailureKind::SpecOrInputError` by `preregister_spec_obligations`.
            continue;
        }
        let (fi, func) = match crate::verify::resolve_ir_function_in_module(
            ir,
            &sp.target,
            spec.spec_unqualified_module
                .get(&sp.target)
                .map(Vec::as_slice),
        ) {
            Ok(resolved) => resolved,
            Err(reason) => {
                let ob = format!("spec_target::{target}");
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "spec-verify",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                    Some(sp.block_id),
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(target.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "spec-verify".to_owned(),
                    kind: FailureKind::SpecOrInputError,
                    reason,
                    counterexample: None,
                });
                continue;
            }
        };
        let profile = &profiles[fi];
        let fn_entry_env = SymEnv::from_function_with_width(func, ir, pw);
        let is_multi_block = target_block_counts
            .get(sp.target.as_slice())
            .copied()
            .unwrap_or(1)
            > 1;
        let mut work = FnWorkItem {
            block_id: Some(sp.block_id),
            is_multi_block,
            defer_info: defer_by_fn.get(&fi).cloned().unwrap_or_default(),
            uses_unsafe_or_ffi: profile.uses_unsafe_or_ffi,
            ..FnWorkItem::default()
        };

        let mut has_no_alloc = false;
        let mut has_no_oom = false;
        let mut has_no_trap = false;
        let mut explicit_stables = Vec::new();
        let mut domain_footprint_stables = Vec::new();
        let mut req_idx = 0usize;
        let mut let_idx = 0usize;
        let mut var_idx = 0usize;
        let mut ensures_idx = 0usize;
        let mut cancel_idx = 0usize;

        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => {
                    work.requires.push(e.clone());
                    work.entry_clauses.push(EntrySpecClause::Requires {
                        req_idx,
                        expr: e.clone(),
                    });
                    req_idx += 1;
                }
                FormalClause::Ensures(e) => {
                    work.ensures.push((
                        spec_clause_key(spec, sp, &format!("ensures_{ensures_idx}")),
                        e.clone(),
                    ));
                    ensures_idx += 1;
                }
                FormalClause::EnsuresCancel(e) => {
                    work.ensures_cancel.push((
                        spec_clause_key(spec, sp, &format!("ensures_cancel_{cancel_idx}")),
                        e.clone(),
                    ));
                    cancel_idx += 1;
                }
                FormalClause::NoAlloc => has_no_alloc = true,
                FormalClause::NoOom => has_no_oom = true,
                FormalClause::NoTrap => has_no_trap = true,
                FormalClause::Stable(e) => {
                    work.stable_exprs.push(e.clone());
                    if let Some(p) = formal_expr_path_string(e) {
                        explicit_stables.push(p.clone());
                        if !domain_footprint_stables.contains(&p) {
                            domain_footprint_stables.push(p);
                        }
                    } else if let Some(bp) = formal_expr_base_path(e)
                        && !domain_footprint_stables.contains(&bp)
                    {
                        domain_footprint_stables.push(bp);
                    }
                }
                FormalClause::GhostLet { name, value } => {
                    work.spec_let_exprs.insert(name.clone(), value.clone());
                    work.entry_clauses.push(EntrySpecClause::GhostLet {
                        let_idx,
                        name: name.clone(),
                        value: value.clone(),
                    });
                    let_idx += 1;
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
                FormalClause::GhostVar { name, value } => {
                    work.entry_clauses.push(EntrySpecClause::GhostVar {
                        var_idx,
                        name: name.clone(),
                        value: value.clone(),
                    });
                    var_idx += 1;
                }
                _ => {}
            }
        }
        for scope in &explicit_stables {
            if !work.explicit_stables.contains(scope) {
                work.explicit_stables.push(scope.clone());
            }
        }
        for scope in &domain_footprint_stables {
            let assumption = StabilityAssumption {
                function: func.name.clone(),
                scope: scope.clone(),
                source: format!("#spec {target} stable {scope}"),
            };
            if !ledger.stability_assumptions.contains(&assumption) {
                ledger.stability_assumptions.push(assumption);
            }
        }

        // Effect contracts (`no_alloc`, `no_oom`).
        if has_no_alloc {
            let ob = spec_clause_key(spec, sp, "no_alloc");
            if profile.no_alloc {
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::ProvedKernel,
                    format!(
                        "`{}` contains no heap allocation intrinsics or calls",
                        func.name
                    ),
                    None,
                    Some(sp.block_id),
                );
                ledger.kernel_checked_lemmas.push(ProofRecord {
                    obligation: ob,
                    engine: "effect-checker".to_owned(),
                    steps: 1,
                    vacuity_checked: true,
                    proof_object_checked: true,
                    origin: ProofOrigin::Fresh,
                });
            } else {
                let reason = format!(
                    "`{}` violates `#spec` `no_alloc`: Body IR allocates",
                    func.name
                );
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                    Some(sp.block_id),
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "effect-contract".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason,
                    counterexample: None,
                });
            }
        }
        if has_no_oom {
            let ob = spec_clause_key(spec, sp, "no_oom");
            if profile.no_oom {
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::ProvedKernel,
                    format!(
                        "`{}` contains no fallible/OOM-trapping allocation",
                        func.name
                    ),
                    None,
                    Some(sp.block_id),
                );
                ledger.kernel_checked_lemmas.push(ProofRecord {
                    obligation: ob,
                    engine: "effect-checker".to_owned(),
                    steps: 1,
                    vacuity_checked: true,
                    proof_object_checked: true,
                    origin: ProofOrigin::Fresh,
                });
            } else {
                let reason = format!(
                    "`{}` violates `#spec` `no_oom`: Body IR contains OOM-trapping allocation",
                    func.name
                );
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "effect-contract",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                    Some(sp.block_id),
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "effect-contract".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason,
                    counterexample: None,
                });
            }
        }
        if has_no_trap {
            audited_no_trap_fns.insert(fi);
            work.check_no_trap = true;
            work.no_trap_obs.push(spec_clause_key(spec, sp, "no_trap"));
        }

        // Scoped 2-Step Domain Stability (with real IR Region + type-qualified cross-fn alias check!).
        // Runs on EVERY `#spec`-annotated function (returns Ok immediately when `!fp.has_suspend_point`),
        // so suspending ordinary `#spec` functions ALSO require `stable` for host-written cross-suspend reads!
        {
            let fp = extract_domain_read_footprint(func, ir, domain_footprint_stables);
            if let Err(err) = check_domain_stability_with_type_aliases(
                func,
                ir,
                &fp,
                &host_written_named,
                &host_written_typed,
            ) {
                let ob = format!("stability::{}", func.name);
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "domain-stability",
                    ObligationStatus::Failed,
                    err.reason.clone(),
                    None,
                    Some(sp.block_id),
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "domain-stability".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason: err.reason,
                    counterexample: None,
                });
            }
        }

        // Validate and bind EVERY `ensures <cb> satisfies <Proto>(...)` with strict callable check.
        for cl in &sp.clauses {
            let FormalClause::Satisfies {
                target: cb_name,
                protocol: proto_name,
                args: proto_args,
            } = cl
            else {
                continue;
            };
            let sat_ob = spec_clause_key(spec, sp, &format!("satisfies_{cb_name}_{proto_name}"));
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
                    obligation: sat_ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(sat_ob),
                    path_id: None,
                    phase: "async-protocol".to_owned(),
                    kind: FailureKind::SpecOrInputError,
                    reason,
                    counterexample: None,
                });
                continue;
            };
            let machine = match compile_protocol_machine(proto, Some(ir), pw) {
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
                        obligation: sat_ob.clone(),
                        owner: Some(func.name.clone()),
                        clause: Some(sat_ob),
                        path_id: None,
                        phase: "async-protocol".to_owned(),
                        kind: FailureKind::SpecOrInputError,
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

            // Strictly check that `cb_name` is a callable parameter or IR function
            // (never a plain `i64`/`bool`/struct) and matches `after` handler arity.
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
                    obligation: sat_ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(sat_ob),
                    path_id: None,
                    phase: "async-protocol".to_owned(),
                    kind: FailureKind::SpecOrInputError,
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
                    allow_uninterpreted_calls: false,
                };
                ctx.lower_and_emit_with_models(aexpr, &spec.models).ok()
            });

            work.protocols.push(ProtocolBinding {
                sat_obligation: sat_ob,
                spec_target: target.clone(),
                cb_name: cb_name.clone(),
                machine,
                proto_arg_exprs,
                expected_id_smt,
                guard_cb_params,
            });
        }
        work_items.push((fi, work));
    }

    // 3b. L2 Bounded mode: audit non-std checked-arith functions even without explicit `#spec`.
    if opts.level == VerificationLevel::Bounded {
        for (fi, func) in ir.functions.iter().enumerate() {
            if !audited_no_trap_fns.contains(&fi)
                && !profiles[fi].arith_trap_sites.is_empty()
                && !func.name.starts_with("std.")
            {
                let matching: Vec<usize> = work_items
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (wfi, _))| (*wfi == fi).then_some(idx))
                    .collect();
                if matching.len() == 1 {
                    work_items[matching[0]].1.check_no_trap = true;
                } else {
                    work_items.push((
                        fi,
                        FnWorkItem {
                            defer_info: defer_by_fn.get(&fi).cloned().unwrap_or_default(),
                            check_no_trap: true,
                            uses_unsafe_or_ffi: profiles[fi].uses_unsafe_or_ffi,
                            ..FnWorkItem::default()
                        },
                    ));
                }
            }
        }
    }

    // 3c. Aggregate ALL inline formal statements (`#assert`, `#invariant`, `#proof`, `#ghost assert`)
    //     onto their EXACT Body-IR functions (routing closure statements to lowered closure Body IR!).
    let mut inline_by_fn: BTreeMap<usize, Vec<(String, FnFormalStmtRecord, &'static str)>> =
        BTreeMap::new();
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
                            obligation: ob.clone(),
                            owner: Some(fn_name.clone()),
                            clause: Some(ob),
                            path_id: None,
                            phase: "inline-stmt".to_owned(),
                            kind: FailureKind::ContractViolation,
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
                            obligation: ob.clone(),
                            owner: Some(fn_name.clone()),
                            clause: Some(ob),
                            path_id: None,
                            phase: "inline-stmt".to_owned(),
                            kind: FailureKind::ContractViolation,
                            reason,
                            counterexample: None,
                        });
                        continue;
                    }
                    if steps.iter().all(|s| matches!(s, ProofStep::Consume(_))) {
                        // Leave `consume`-only `#proof` steps for Body-IR linear-drop settlement in
                        // `unsafe_drop.rs` — NEVER award unconditional `ProvedKernel` here!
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
                        let reason = if has_unsupported {
                            format!(
                                "inline `#proof` block in `{fn_name}` contains unsupported tactic steps"
                            )
                        } else {
                            format!(
                                "inline `#proof` block in `{fn_name}` contains no verifiable `assert`/`have` goal (bare `refl`/`smt` cannot award `ProvedKernel`)"
                            )
                        };
                        ledger.record_obligation(
                            ob,
                            "inline-stmt",
                            ObligationStatus::Unsupported,
                            reason,
                            None,
                        );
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
            inline_by_fn
                .entry(tfi)
                .or_default()
                .push((ob, routed_rec, phase_tag));
        }
    }

    // Attach inline statements to a single `#spec` work item ONLY when the function has
    // exactly one `#spec` block; otherwise keep inline statements in their own isolated work
    // item so inline `#assert`s NEVER borrow preconditions from private `.zilp` `#spec` blocks.
    for (tfi, recs) in inline_by_fn {
        let matching_indices: Vec<usize> = work_items
            .iter()
            .enumerate()
            .filter_map(|(idx, (fi, w))| (*fi == tfi && w.block_id.is_some()).then_some(idx))
            .collect();
        if matching_indices.len() == 1 {
            work_items[matching_indices[0]]
                .1
                .inline_records
                .extend(recs);
        } else {
            work_items.push((
                tfi,
                FnWorkItem {
                    defer_info: defer_by_fn.get(&tfi).cloned().unwrap_or_default(),
                    inline_records: recs,
                    uses_unsafe_or_ffi: profiles[tfi].uses_unsafe_or_ffi,
                    ..FnWorkItem::default()
                },
            ));
        }
    }

    // 4. Execute THE ONE unified `UnifiedExecutor` independently PER ISOLATED WORK ITEM!
    let mut closed_host_stable_inputs: Vec<crate::protocol::ClosedHostStableInput> = Vec::new();
    for (fi, work) in &mut work_items {
        if opts
            .cancellation
            .as_ref()
            .is_some_and(zil_base::CancellationToken::is_cancelled)
        {
            ledger.cancelled = true;
            break;
        }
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

        // Compute exact per-owner dependency slice BEFORE running any SMT checks for `func`.
        // When multiple `#spec` blocks target `func`, isolate `owner_def` and `dependency_slice_fp`
        // per `block_id` so distinct blocks NEVER poison each other's proof reuse cache!
        let mut owner_slice = compute_fn_dependency_slice(
            func,
            ir,
            spec,
            &work.explicit_stables,
            lemma_summaries,
            pw,
        );
        if work.is_multi_block
            && let Some(bid) = work.block_id
        {
            owner_slice.owner_def = format!("{}::b{bid}", owner_slice.owner_def);
            let tag = format!("block_id={bid}");
            let mut h = Vec::with_capacity(64);
            h.extend_from_slice(&owner_slice.dependency_slice_fp.0);
            h.extend_from_slice(tag.as_bytes());
            owner_slice.dependency_slice_fp = zil_base::Fingerprint::of(&h);
        }

        // Helper closure to fail or mark unsupported EVERY obligation belonging to this isolated
        // block and record corresponding `ObservedProofGoal` entries for incremental reuse!
        let fail_all_block_obligations = |ledger: &mut TrustLedger,
                                          observed_goals: &mut Vec<ObservedProofGoal>,
                                          status: ObligationStatus,
                                          phase: &str,
                                          kind: Option<FailureKind>,
                                          msg: &str| {
            let mut push_obs = |ob: &str, block_id: Option<usize>| {
                ledger.record_obligation_with_block(
                    ob.to_owned(),
                    phase,
                    status,
                    msg.to_owned(),
                    None,
                    block_id,
                );
                if let Some(fk) = kind {
                    ledger.failures.push(FailureRecord {
                        obligation: ob.to_owned(),
                        owner: Some(func.name.clone()),
                        clause: Some(ob.to_owned()),
                        path_id: Some("entry".to_owned()),
                        phase: phase.to_owned(),
                        kind: fk,
                        reason: msg.to_owned(),
                        counterexample: None,
                    });
                }
                observed_goals.push(ObservedProofGoal {
                    owner_def: owner_slice.owner_def.clone(),
                    goal_key: ProofGoalKey {
                        owner_def: owner_slice.owner_def.clone(),
                        program_point: "entry".to_owned(),
                        obligation_kind: ob.to_owned(),
                        path_id: "entry".to_owned(),
                        exit_phase: phase.to_owned(),
                    },
                    contract_fp: owner_slice.contract_fp,
                    result_fp: goal_result_fp(status, false, 0),
                    dependency_slice_fp: owner_slice.dependency_slice_fp,
                    deps: owner_slice.deps.clone(),
                    status,
                    origin: ProofOrigin::Fresh,
                });
            };
            let mut pushed_any = false;
            if !work.uses_unsafe_or_ffi {
                for (ob, _) in &work.ensures {
                    pushed_any = true;
                    push_obs(ob, work.block_id);
                }
            }
            for (ob, _) in &work.ensures_cancel {
                pushed_any = true;
                push_obs(ob, work.block_id);
            }
            for ob in &work.no_trap_obs {
                pushed_any = true;
                push_obs(ob, work.block_id);
            }
            for pb in &work.protocols {
                pushed_any = true;
                push_obs(&pb.sat_obligation, work.block_id);
            }
            for ob in &expected_inline_obs {
                pushed_any = true;
                push_obs(ob, None);
            }
            if !pushed_any {
                let fallback_ob = format!("spec_clause::{}::entry", func.name);
                push_obs(&fallback_ob, work.block_id);
            }
        };

        // Build THE ONE isolated entry `SymbolicState` for this block:
        // initializes `SymEnv`, ONLY this block's `#spec` `requires`/`let`, and this block's protocol ghosts!
        let mut entry_env = SymEnv::from_function_with_width(func, ir, pw);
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
            pointer_width: pw,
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

        // Evaluate EVERY `#spec` entry clause (`requires`, `let`/`ghost let`, `ghost var`)
        // strictly in declaration order, checking name resolution, types, and pre-simplification
        // Domain of Definition `D(e)` under `type_domain ∧ preceding requires` (Appendix §3.3)!
        let mut spec_let_bindings: BTreeMap<String, crate::expr::SpecLetBinding> = BTreeMap::new();
        let mut entry_abort: Option<(ObligationStatus, &'static str, Option<FailureKind>, String)> =
            None;
        let encode_reqs = !work.uses_unsafe_or_ffi
            || !work.protocols.is_empty()
            || !expected_inline_obs.is_empty();
        let empty_extra = BTreeMap::new();
        let model_dom_env = crate::domain::domain_env_for_models(&spec.models, pw);
        if encode_reqs {
            for clause in &work.entry_clauses {
                match clause {
                    EntrySpecClause::Requires { req_idx, expr: req } => {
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
                            allow_uninterpreted_calls: false,
                        };
                        match ctx.lower_to_logic_with_models_and_lets(
                            req,
                            &spec.models,
                            &spec_let_bindings,
                        ) {
                            Ok(logic_req) => {
                                let dom =
                                    crate::domain::domain_of_definition(&logic_req, &model_dom_env);
                                if !crate::domain::is_trivially_true(&dom) {
                                    let dom_smt = dom.emit_smt_for_width(pw);
                                    let mut hyps = init_st.env.type_domain_hyps();
                                    hyps.extend(init_st.facts.iter().cloned());
                                    let decls = init_st.env.declarations();
                                    let dom_logic = crate::passive_ssa::select_smt_logic(
                                        &decls, &hyps, &dom_smt,
                                    );
                                    let dom_vc = SmtVc {
                                        name: format!(
                                            "{}::requires_{req_idx}_domain",
                                            owner_slice.owner_def
                                        ),
                                        logic: dom_logic.to_owned(),
                                        declarations: decls,
                                        hypotheses: hyps,
                                        conclusion: dom_smt,
                                        allow_vacuous: false,
                                    };
                                    let dom_goal = ProofGoalKey {
                                        owner_def: owner_slice.owner_def.clone(),
                                        program_point: format!("requires_{req_idx}"),
                                        obligation_kind: "requires_domain".to_owned(),
                                        path_id: "entry".to_owned(),
                                        exit_phase: "entry".to_owned(),
                                    };
                                    let (dom_res, _) = check_vc_with_cache(
                                        &dom_vc,
                                        &dom_goal,
                                        owner_slice.dependency_slice_fp,
                                        pw,
                                        opts.solver,
                                        opts.strict,
                                        cache,
                                        Some(reuse_stats),
                                    );
                                    if !dom_res.is_proved(opts.strict) {
                                        entry_abort = Some((
                                            ObligationStatus::Failed,
                                            "domain-check",
                                            Some(FailureKind::SpecOrInputError),
                                            format!(
                                                "domain of definition `D(requires)` not proved for `requires` #{req_idx} in `{}`",
                                                func.name
                                            ),
                                        ));
                                        break;
                                    }
                                }
                                let r_smt = logic_req.emit_smt_for_width(pw);
                                init_st.facts.push(r_smt);
                            }
                            Err(ExprError::NameOrType(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Failed,
                                    "typed-logic-ir",
                                    Some(FailureKind::SpecOrInputError),
                                    format!(
                                        "invalid `requires` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                            Err(ExprError::Unsupported(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Unsupported,
                                    "spec-verify",
                                    None,
                                    format!(
                                        "unsupported `requires` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                        }
                    }
                    EntrySpecClause::GhostLet {
                        let_idx,
                        name,
                        value,
                    } => {
                        if let Some(mb) = work.model_bindings.iter().find(|m| m.var_name == *name) {
                            let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
                            init_st
                                .env
                                .declared
                                .entry(total_sym.clone())
                                .or_insert_with(|| "(Seq Int)".to_owned());
                            spec_let_bindings.insert(
                                name.clone(),
                                crate::expr::SpecLetBinding {
                                    smt: total_sym,
                                    ty: crate::expr::LogicTy::Seq(Box::new(
                                        crate::expr::LogicTy::Int(crate::expr::IntWidth::MathInt),
                                    )),
                                    origin_expr: None,
                                },
                            );
                            continue;
                        }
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
                            allow_uninterpreted_calls: false,
                        };
                        match ctx.lower_to_logic_with_models_and_lets(
                            value,
                            &spec.models,
                            &spec_let_bindings,
                        ) {
                            Ok(logic_val) => {
                                let dom =
                                    crate::domain::domain_of_definition(&logic_val, &model_dom_env);
                                if !crate::domain::is_trivially_true(&dom) {
                                    let dom_smt = dom.emit_smt_for_width(pw);
                                    let mut hyps = init_st.env.type_domain_hyps();
                                    hyps.extend(init_st.facts.iter().cloned());
                                    let decls = init_st.env.declarations();
                                    let dom_logic = crate::passive_ssa::select_smt_logic(
                                        &decls, &hyps, &dom_smt,
                                    );
                                    let dom_vc = SmtVc {
                                        name: format!(
                                            "{}::let_{let_idx}_{name}_domain",
                                            owner_slice.owner_def
                                        ),
                                        logic: dom_logic.to_owned(),
                                        declarations: decls,
                                        hypotheses: hyps,
                                        conclusion: dom_smt,
                                        allow_vacuous: false,
                                    };
                                    let dom_goal = ProofGoalKey {
                                        owner_def: owner_slice.owner_def.clone(),
                                        program_point: format!("let_{let_idx}_{name}"),
                                        obligation_kind: "let_domain".to_owned(),
                                        path_id: "entry".to_owned(),
                                        exit_phase: "entry".to_owned(),
                                    };
                                    let (dom_res, _) = check_vc_with_cache(
                                        &dom_vc,
                                        &dom_goal,
                                        owner_slice.dependency_slice_fp,
                                        pw,
                                        opts.solver,
                                        opts.strict,
                                        cache,
                                        Some(reuse_stats),
                                    );
                                    if !dom_res.is_proved(opts.strict) {
                                        entry_abort = Some((
                                            ObligationStatus::Failed,
                                            "domain-check",
                                            Some(FailureKind::SpecOrInputError),
                                            format!(
                                                "domain of definition `D(let {name})` not proved for `#spec` `let` #{let_idx} in `{}`",
                                                func.name
                                            ),
                                        ));
                                        break;
                                    }
                                }
                                let val_smt = logic_val.emit_smt_for_width(pw);
                                let mut peeled = value;
                                while let FormalExpr::Deref(inner) | FormalExpr::Old(inner) = peeled
                                {
                                    peeled = inner;
                                }
                                let origin_expr = matches!(
                                    peeled,
                                    FormalExpr::Ident(_) | FormalExpr::Field { .. }
                                )
                                .then(|| value.clone());
                                spec_let_bindings.insert(
                                    name.clone(),
                                    crate::expr::SpecLetBinding {
                                        smt: val_smt,
                                        ty: logic_val.ty(),
                                        origin_expr,
                                    },
                                );
                            }
                            Err(ExprError::NameOrType(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Failed,
                                    "typed-logic-ir",
                                    Some(FailureKind::SpecOrInputError),
                                    format!(
                                        "invalid `#spec` `let {name}` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                            Err(ExprError::Unsupported(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Unsupported,
                                    "spec-verify",
                                    None,
                                    format!(
                                        "unsupported `#spec` `let {name}` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                        }
                    }
                    EntrySpecClause::GhostVar {
                        var_idx,
                        name,
                        value,
                    } => {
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
                            allow_uninterpreted_calls: false,
                        };
                        match ctx.lower_to_logic_with_models_and_lets(
                            value,
                            &spec.models,
                            &spec_let_bindings,
                        ) {
                            Ok(logic_val) => {
                                let dom =
                                    crate::domain::domain_of_definition(&logic_val, &model_dom_env);
                                if !crate::domain::is_trivially_true(&dom) {
                                    let dom_smt = dom.emit_smt_for_width(pw);
                                    let mut hyps = init_st.env.type_domain_hyps();
                                    hyps.extend(init_st.facts.iter().cloned());
                                    let decls = init_st.env.declarations();
                                    let dom_logic = crate::passive_ssa::select_smt_logic(
                                        &decls, &hyps, &dom_smt,
                                    );
                                    let dom_vc = SmtVc {
                                        name: format!(
                                            "{}::ghost_var_{var_idx}_{name}_domain",
                                            owner_slice.owner_def
                                        ),
                                        logic: dom_logic.to_owned(),
                                        declarations: decls,
                                        hypotheses: hyps,
                                        conclusion: dom_smt,
                                        allow_vacuous: false,
                                    };
                                    let dom_goal = ProofGoalKey {
                                        owner_def: owner_slice.owner_def.clone(),
                                        program_point: format!("ghost_var_{var_idx}_{name}"),
                                        obligation_kind: "ghost_var_domain".to_owned(),
                                        path_id: "entry".to_owned(),
                                        exit_phase: "entry".to_owned(),
                                    };
                                    let (dom_res, _) = check_vc_with_cache(
                                        &dom_vc,
                                        &dom_goal,
                                        owner_slice.dependency_slice_fp,
                                        pw,
                                        opts.solver,
                                        opts.strict,
                                        cache,
                                        Some(reuse_stats),
                                    );
                                    if !dom_res.is_proved(opts.strict) {
                                        entry_abort = Some((
                                            ObligationStatus::Failed,
                                            "domain-check",
                                            Some(FailureKind::SpecOrInputError),
                                            format!(
                                                "domain of definition `D(ghost var {name})` not proved for `#spec` `ghost var` #{var_idx} in `{}`",
                                                func.name
                                            ),
                                        ));
                                        break;
                                    }
                                }
                                entry_abort = Some((
                                    ObligationStatus::Unsupported,
                                    "spec-verify",
                                    None,
                                    format!(
                                        "mutable `ghost var {name}` is not supported in ordinary `#spec` for `{}` (use immutable `let` / `ghost let` or `#protocol`)",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                            Err(ExprError::NameOrType(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Failed,
                                    "typed-logic-ir",
                                    Some(FailureKind::SpecOrInputError),
                                    format!(
                                        "invalid `#spec` `ghost var {name}` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                            Err(ExprError::Unsupported(m)) => {
                                entry_abort = Some((
                                    ObligationStatus::Unsupported,
                                    "spec-verify",
                                    None,
                                    format!(
                                        "unsupported `#spec` `ghost var {name}` expression in `{}`: {m}",
                                        func.name
                                    ),
                                ));
                                break;
                            }
                        }
                    }
                }
            }
        }
        if let Some((status, phase, kind, msg)) = entry_abort {
            fail_all_block_obligations(ledger, observed_goals, status, phase, kind, &msg);
            continue;
        }

        // Bind & type-check EVERY full `stable O` expression at entry state!
        // Accepts valid ADT type-level scopes `TypeName.field` where `TypeName` is a declared
        // ADT in `ir.tys` with field `field`; rejects unresolved or ill-typed `stable missing[0]`
        // or `stable other.items` fail-closed!
        // For suspending functions, `D(O, s)` is checked at EVERY reachable suspension point `s`
        // (Step 1 in `passive_ssa` / `walk_cfg`) rather than prematurely at entry before initialization.
        if !work.stable_exprs.is_empty() && !work.uses_unsafe_or_ffi {
            let fn_may_suspend = may_suspend_fns.contains(fi);
            let mut stable_err: Option<String> = None;
            for (sidx, sexpr) in work.stable_exprs.iter().enumerate() {
                if let FormalExpr::Field { base, name: fname } = sexpr
                    && let FormalExpr::Ident(ty_name) = base.as_ref()
                {
                    let is_real_adt_field = (0..ir.tys.adt_count()).any(|i| {
                        let adt = ir.tys.adt(zil_ir::body::AdtId(i as u32));
                        let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                        (adt.name == *ty_name || short == ty_name)
                            && adt
                                .variants
                                .iter()
                                .any(|v| v.fields.iter().any(|f| f.name == *fname))
                    });
                    if is_real_adt_field {
                        continue;
                    }
                }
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
                    allow_uninterpreted_calls: false,
                };
                match ctx.lower_to_logic_with_models_and_lets(
                    sexpr,
                    &spec.models,
                    &spec_let_bindings,
                ) {
                    Ok(logic_stable) => {
                        if !fn_may_suspend {
                            let dom =
                                crate::domain::domain_of_definition(&logic_stable, &model_dom_env);
                            if !crate::domain::is_trivially_true(&dom) {
                                let dom_smt = dom.emit_smt_for_width(pw);
                                let mut hyps = init_st.env.type_domain_hyps();
                                hyps.extend(init_st.facts.iter().cloned());
                                let decls = init_st.env.declarations();
                                let dom_logic =
                                    crate::passive_ssa::select_smt_logic(&decls, &hyps, &dom_smt);
                                let dom_vc = SmtVc {
                                    name: format!(
                                        "{}::stable_{sidx}_domain",
                                        owner_slice.owner_def
                                    ),
                                    logic: dom_logic.to_owned(),
                                    declarations: decls,
                                    hypotheses: hyps,
                                    conclusion: dom_smt,
                                    allow_vacuous: false,
                                };
                                let dom_goal = ProofGoalKey {
                                    owner_def: owner_slice.owner_def.clone(),
                                    program_point: format!("stable_{sidx}"),
                                    obligation_kind: "stable_domain".to_owned(),
                                    path_id: "entry".to_owned(),
                                    exit_phase: "entry".to_owned(),
                                };
                                let (dom_res, _) = check_vc_with_cache(
                                    &dom_vc,
                                    &dom_goal,
                                    owner_slice.dependency_slice_fp,
                                    pw,
                                    opts.solver,
                                    opts.strict,
                                    cache,
                                    Some(reuse_stats),
                                );
                                if !dom_res.is_proved(opts.strict) {
                                    stable_err = Some(format!(
                                        "domain of definition `D(stable)` not proved for `stable` #{sidx} in `{}`",
                                        func.name
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        stable_err = Some(format!(
                            "invalid `stable` expression #{sidx} in `{}`: {}",
                            func.name,
                            err.message()
                        ));
                        break;
                    }
                }
            }
            if let Some(msg) = stable_err {
                fail_all_block_obligations(
                    ledger,
                    observed_goals,
                    ObligationStatus::Failed,
                    "typed-logic-ir",
                    Some(FailureKind::SpecOrInputError),
                    &msg,
                );
                continue;
            }
        }

        // Anti-vacuity gate at function entry: if explicit `requires` is unsatisfiable
        // (`UNSAT(type_domain ∧ requires)`), fail-closed across ALL obligations of this block!
        if !work.requires.is_empty() && !work.uses_unsafe_or_ffi {
            let mut req_hyps = init_st.env.type_domain_hyps();
            req_hyps.extend(init_st.facts.iter().cloned());
            let req_decls = init_st.env.declarations();
            let req_logic = crate::passive_ssa::select_smt_logic(&req_decls, &req_hyps, "true");
            let req_vc = SmtVc {
                name: format!("{}::requires_sat", owner_slice.owner_def),
                logic: req_logic.to_owned(),
                declarations: req_decls,
                hypotheses: req_hyps,
                conclusion: "true".to_owned(),
                allow_vacuous: false,
            };
            let req_goal = ProofGoalKey {
                owner_def: owner_slice.owner_def.clone(),
                program_point: "entry".to_owned(),
                obligation_kind: "requires_sat".to_owned(),
                path_id: "entry".to_owned(),
                exit_phase: "entry".to_owned(),
            };
            let (req_res, _req_origin) = check_vc_with_cache(
                &req_vc,
                &req_goal,
                owner_slice.dependency_slice_fp,
                pw,
                opts.solver,
                false,
                cache,
                Some(reuse_stats),
            );
            if req_res.vacuity == crate::smt::VacuityStatus::Vacuous {
                let reason = format!(
                    "vacuous `#spec` preconditions (`requires`) on `{}` are unsatisfiable (UNSAT)",
                    func.name
                );
                fail_all_block_obligations(
                    ledger,
                    observed_goals,
                    ObligationStatus::Failed,
                    opts.level.as_str(),
                    Some(FailureKind::VacuousPremise),
                    &reason,
                );
                continue;
            }
        }

        for (k, v) in &init_st.env.declared {
            entry_env
                .declared
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
        work.spec_let_bindings = spec_let_bindings;

        let use_passive_ssa = natural_loops.is_empty()
            && work.protocols.is_empty()
            && work.ensures_cancel.is_empty()
            && !work.uses_unsafe_or_ffi
            && work.model_bindings.is_empty()
            && loop_invariants.is_empty();

        let (
            emitted_vcs,
            immediate_results,
            exec_failed_expr_obs,
            exec_unsupported_obs,
            exec_truncated,
            exec_visited_inline_obs,
            exec_checked_trap_sites,
            exec_failed_trap_sites,
            exec_normal_exit_unreachable_static,
            exec_exit_reach_check_vc,
            exec_kernel_exists_witnesses,
        ) = if use_passive_ssa {
            let passive_points: BTreeMap<
                (usize, usize),
                Vec<crate::passive_ssa::PassiveInlineCheck>,
            > = point_checks
                .iter()
                .map(|(&pt, list)| {
                    (
                        pt,
                        list.iter()
                            .map(|c| crate::passive_ssa::PassiveInlineCheck {
                                obligation: c.obligation.clone(),
                                expr: c.expr.clone(),
                                phase_tag: c.phase_tag,
                            })
                            .collect(),
                    )
                })
                .collect();
            let p_input = crate::passive_ssa::PassiveSsaInput {
                func,
                ir,
                spec,
                entry_env: &entry_env,
                entry_facts: &init_st.facts,
                spec_lets: &work.spec_let_bindings,
                ensures: &work.ensures,
                stable_exprs: &work.stable_exprs,
                explicit_stables: &work.explicit_stables,
                point_checks: &passive_points,
                check_no_trap: work.check_no_trap,
                may_suspend_fns: &may_suspend_fns,
                pointer_width: pw,
                level_phase: opts.level.as_str(),
            };
            let p_out = crate::passive_ssa::execute_passive_ssa(&p_input);
            let mut p_emitted = Vec::new();
            let mut p_immediate = Vec::new();
            let mut p_failed_traps = p_out.unsupported_trap_sites;
            for (vi, pvc) in p_out.vcs.into_iter().enumerate() {
                let goal_key = ProofGoalKey {
                    owner_def: owner_slice.owner_def.clone(),
                    program_point: pvc.program_point,
                    obligation_kind: pvc.clause_id.clone(),
                    path_id: format!("pssa_{vi}"),
                    exit_phase: "body".to_owned(),
                };
                if pvc.is_no_trap {
                    let (res, origin) = check_vc_with_cache(
                        &pvc.vc,
                        &goal_key,
                        owner_slice.dependency_slice_fp,
                        pw,
                        opts.solver,
                        opts.strict,
                        cache,
                        Some(reuse_stats),
                    );
                    if !res.is_proved(opts.strict) {
                        p_failed_traps.insert(pvc.trap_site.unwrap_or((usize::MAX, vi)));
                    }
                    p_immediate.push(ImmediateVcResult {
                        obligation_key: pvc.obligation_key,
                        clause_id: pvc.clause_id,
                        phase: pvc.phase,
                        vc: pvc.vc,
                        res,
                        origin,
                        goal_key,
                        over_approximated: pvc.over_approximated,
                    });
                } else {
                    p_emitted.push(EmittedVc {
                        obligation_key: pvc.obligation_key,
                        clause_id: pvc.clause_id,
                        phase: pvc.phase,
                        vc: pvc.vc,
                        goal_key,
                        sub_clauses: Vec::new(),
                        over_approximated: pvc.over_approximated,
                    });
                }
            }
            (
                p_emitted,
                p_immediate,
                p_out.failed_expr_obs,
                p_out.unsupported_obs,
                false,
                p_out.visited_inline_obs,
                p_out.checked_trap_sites,
                p_failed_traps,
                p_out.normal_exit_unreachable_static,
                p_out.exit_reach_check_vc,
                p_out.kernel_exists_witnesses,
            )
        } else {
            let max_depth = if opts.level == VerificationLevel::Bounded {
                opts.bounded_steps.clamp(12, 48)
            } else {
                func.body.blocks.len().saturating_mul(4).max(128)
            };
            let mut exec = UnifiedExecutor {
                func,
                ir,
                spec,
                work,
                opts,
                owner_slice: &owner_slice,
                cache,
                reuse_stats,
                entry_env,
                param_names,
                may_suspend_fns: may_suspend_fns.clone(),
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

            exec.walk_cfg(0, Box::new(init_st), 0, None, None);

            (
                std::mem::take(&mut exec.emitted_vcs),
                std::mem::take(&mut exec.immediate_results),
                std::mem::take(&mut exec.failed_expr_obs),
                std::mem::take(&mut exec.unsupported_obs),
                exec.truncated,
                std::mem::take(&mut exec.visited_inline_obs),
                std::mem::take(&mut exec.checked_trap_sites),
                std::mem::take(&mut exec.failed_trap_sites),
                false,
                None,
                Vec::new(),
            )
        };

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

        let mut kernel_proved_ensures: BTreeSet<String> = BTreeSet::new();
        for kw in &exec_kernel_exists_witnesses {
            if let Some(ref dom_vc) = kw.witness.domain_vc {
                let dom_goal_key = ProofGoalKey {
                    owner_def: owner_slice.owner_def.clone(),
                    program_point: format!("{}::exists_domain", kw.program_point),
                    obligation_kind: kw.clause_id.clone(),
                    path_id: "exists_dom".to_owned(),
                    exit_phase: "body".to_owned(),
                };
                let (dom_res, dom_origin) = check_vc_with_cache(
                    dom_vc,
                    &dom_goal_key,
                    owner_slice.dependency_slice_fp,
                    pw,
                    opts.solver,
                    opts.strict,
                    cache,
                    Some(reuse_stats),
                );
                if !dom_res.is_proved(opts.strict) {
                    let st = record_vc_outcome(
                        opts,
                        &dom_vc.name,
                        &kw.clause_id,
                        opts.level.as_str(),
                        dom_vc,
                        &dom_res,
                        dom_origin,
                        &dom_goal_key,
                        &owner_slice,
                        false,
                        ledger,
                        auto_proof_lines,
                        observed_goals,
                    );
                    merge_status(&kw.obligation_key, st);
                    continue;
                }
            } else if let Some(ref prem_vc) = kw.premise_check_vc {
                match crate::smt::check_premise_sat(prem_vc, opts.solver) {
                    crate::smt::VacuityStatus::Satisfiable => {}
                    crate::smt::VacuityStatus::Vacuous => {
                        let reason = format!(
                            "vacuous VC `{}`: premises are unsatisfiable (UNSAT(H))",
                            prem_vc.name
                        );
                        ledger.record_obligation(
                            kw.obligation_key.clone(),
                            opts.level.as_str(),
                            ObligationStatus::Failed,
                            reason.clone(),
                            None,
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: kw.obligation_key.clone(),
                            owner: Some(func.name.clone()),
                            clause: Some(kw.clause_id.clone()),
                            path_id: Some("exists_witness".to_owned()),
                            phase: opts.level.as_str().to_owned(),
                            kind: FailureKind::VacuousPremise,
                            reason,
                            counterexample: None,
                        });
                        merge_status(&kw.obligation_key, ObligationStatus::Failed);
                        continue;
                    }
                    crate::smt::VacuityStatus::Unknown => {
                        if opts.strict {
                            let reason = format!(
                                "premise satisfiability unknown for `{}` in strict mode",
                                prem_vc.name
                            );
                            ledger.record_obligation(
                                kw.obligation_key.clone(),
                                opts.level.as_str(),
                                ObligationStatus::Unknown,
                                reason.clone(),
                                None,
                            );
                            ledger.failures.push(FailureRecord {
                                obligation: kw.obligation_key.clone(),
                                owner: Some(func.name.clone()),
                                clause: Some(kw.clause_id.clone()),
                                path_id: Some("exists_witness".to_owned()),
                                phase: opts.level.as_str().to_owned(),
                                kind: FailureKind::TruncatedOrUnknown,
                                reason,
                                counterexample: None,
                            });
                            merge_status(&kw.obligation_key, ObligationStatus::Unknown);
                            continue;
                        }
                    }
                }
            }

            ledger.record_obligation(
                kw.obligation_key.clone(),
                opts.level.as_str(),
                ObligationStatus::ProvedKernel,
                format!(
                    "constructive existential witness ({}) verified in kernel for `{}`",
                    kw.witness.witness_desc, func.name
                ),
                None,
            );
            ledger.kernel_checked_lemmas.push(ProofRecord {
                obligation: kw.obligation_key.clone(),
                engine: "zil-kernel-exists-witness".to_owned(),
                steps: 1,
                vacuity_checked: true,
                proof_object_checked: true,
                origin: ProofOrigin::Fresh,
            });
            observed_goals.push(ObservedProofGoal {
                owner_def: owner_slice.owner_def.clone(),
                goal_key: ProofGoalKey {
                    owner_def: owner_slice.owner_def.clone(),
                    program_point: kw.program_point.clone(),
                    obligation_kind: kw.clause_id.clone(),
                    path_id: "exists_witness".to_owned(),
                    exit_phase: "body".to_owned(),
                },
                contract_fp: owner_slice.contract_fp,
                result_fp: goal_result_fp(ObligationStatus::ProvedKernel, true, 1),
                dependency_slice_fp: owner_slice.dependency_slice_fp,
                deps: owner_slice.deps.clone(),
                status: ObligationStatus::ProvedKernel,
                origin: ProofOrigin::Fresh,
            });
            kernel_proved_ensures.insert(kw.obligation_key.clone());
            merge_status(&kw.obligation_key, ObligationStatus::ProvedKernel);
        }

        let mut seen_immediate_vcs: BTreeSet<String> = BTreeSet::new();
        for imm in &immediate_results {
            if !seen_immediate_vcs.insert(imm.vc.name.clone()) {
                continue;
            }
            let st = record_vc_outcome(
                opts,
                &imm.vc.name,
                &imm.clause_id,
                imm.phase,
                &imm.vc,
                &imm.res,
                imm.origin,
                &imm.goal_key,
                &owner_slice,
                imm.over_approximated,
                ledger,
                auto_proof_lines,
                observed_goals,
            );
            merge_status(&imm.obligation_key, st);
        }

        for item in &emitted_vcs {
            if opts
                .cancellation
                .as_ref()
                .is_some_and(zil_base::CancellationToken::is_cancelled)
            {
                ledger.cancelled = true;
                break;
            }
            let (res, origin) = check_vc_with_cache(
                &item.vc,
                &item.goal_key,
                owner_slice.dependency_slice_fp,
                pw,
                opts.solver,
                opts.strict,
                cache,
                Some(reuse_stats),
            );
            let should_localize = !res.is_proved(opts.strict)
                && !item.sub_clauses.is_empty()
                && res.vacuity != crate::smt::VacuityStatus::Vacuous
                && !res.failure_kind().is_tool_or_infra_failure();
            if should_localize {
                let mut localized_outcomes = Vec::with_capacity(item.sub_clauses.len());
                let mut any_sub_unproved = false;
                for sub in &item.sub_clauses {
                    let sub_logic = crate::passive_ssa::select_smt_logic(
                        &item.vc.declarations,
                        &item.vc.hypotheses,
                        &sub.concl_smt,
                    );
                    let sub_vc = SmtVc {
                        name: format!(
                            "{}::{}_{}",
                            owner_slice.owner_def, sub.vc_label, item.goal_key.path_id
                        ),
                        logic: sub_logic.to_owned(),
                        declarations: item.vc.declarations.clone(),
                        hypotheses: item.vc.hypotheses.clone(),
                        conclusion: sub.concl_smt.clone(),
                        allow_vacuous: item.vc.allow_vacuous,
                    };
                    let sub_goal_key = ProofGoalKey {
                        owner_def: item.goal_key.owner_def.clone(),
                        program_point: sub.vc_label.clone(),
                        obligation_kind: sub.clause_id.clone(),
                        path_id: item.goal_key.path_id.clone(),
                        exit_phase: item.goal_key.exit_phase.clone(),
                    };
                    let (sub_res, sub_origin) = check_vc_with_cache(
                        &sub_vc,
                        &sub_goal_key,
                        owner_slice.dependency_slice_fp,
                        pw,
                        opts.solver,
                        opts.strict,
                        cache,
                        Some(reuse_stats),
                    );
                    if !sub_res.is_proved(opts.strict) {
                        any_sub_unproved = true;
                    }
                    localized_outcomes.push((sub, sub_vc, sub_goal_key, sub_res, sub_origin));
                }
                if any_sub_unproved {
                    for (sub, sub_vc, sub_goal_key, sub_res, sub_origin) in localized_outcomes {
                        if !sub_res.is_proved(opts.strict) {
                            let st = record_vc_outcome(
                                opts,
                                &sub_vc.name,
                                &sub.clause_id,
                                item.phase,
                                &sub_vc,
                                &sub_res,
                                sub_origin,
                                &sub_goal_key,
                                &owner_slice,
                                item.over_approximated,
                                ledger,
                                auto_proof_lines,
                                observed_goals,
                            );
                            ledger.record_obligation(
                                sub.clause_id.clone(),
                                item.phase,
                                st,
                                format!("localized protocol clause `{}`", sub.clause_id),
                                sub_res.counterexample.clone(),
                            );
                            merge_status(&item.obligation_key, st);
                        }
                    }
                } else if res.conclusion != SatStatus::Sat {
                    for (sub, sub_vc, sub_goal_key, sub_res, sub_origin) in localized_outcomes {
                        let st = record_vc_outcome(
                            opts,
                            &sub_vc.name,
                            &sub.clause_id,
                            item.phase,
                            &sub_vc,
                            &sub_res,
                            sub_origin,
                            &sub_goal_key,
                            &owner_slice,
                            item.over_approximated,
                            ledger,
                            auto_proof_lines,
                            observed_goals,
                        );
                        merge_status(&item.obligation_key, st);
                    }
                } else {
                    let st = record_vc_outcome(
                        opts,
                        &item.vc.name,
                        &item.clause_id,
                        item.phase,
                        &item.vc,
                        &res,
                        origin,
                        &item.goal_key,
                        &owner_slice,
                        item.over_approximated,
                        ledger,
                        auto_proof_lines,
                        observed_goals,
                    );
                    merge_status(&item.obligation_key, st);
                }
            } else {
                let st = record_vc_outcome(
                    opts,
                    &item.vc.name,
                    &item.clause_id,
                    item.phase,
                    &item.vc,
                    &res,
                    origin,
                    &item.goal_key,
                    &owner_slice,
                    item.over_approximated,
                    ledger,
                    auto_proof_lines,
                    observed_goals,
                );
                merge_status(&item.obligation_key, st);
            }
        }

        // Record Typed Logic IR name/type errors as `Failed` (NEVER `Unsupported` or `Proved`!).
        let _ = &exec_visited_inline_obs;
        for (ob, reason) in &exec_failed_expr_obs {
            ledger.record_obligation(
                ob.clone(),
                "typed-logic-ir",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(func.name.clone()),
                clause: Some(ob.clone()),
                path_id: None,
                phase: "typed-logic-ir".to_owned(),
                kind: FailureKind::SpecOrInputError,
                reason: reason.clone(),
                counterexample: None,
            });
            merge_status(ob, ObligationStatus::Failed);
        }

        // Record genuinely unsupported constructs cleanly (fail-closed -> `Incomplete`, NEVER `SpecError`!).
        for (ob, reason) in &exec_unsupported_obs {
            if exec_failed_expr_obs.contains_key(ob) {
                continue;
            }
            ledger.record_obligation(
                ob.clone(),
                "unified-verify",
                ObligationStatus::Unsupported,
                reason.clone(),
                None,
            );
            merge_status(ob, ObligationStatus::Unsupported);
        }

        // Summarize every ordinary `ensures` obligation (with explicit Item 07 vacuous-normal-exit disclosure)!
        if !work.uses_unsafe_or_ffi {
            let vacuous_normal_exit = if exec_truncated || work.ensures.is_empty() {
                false
            } else if exec_normal_exit_unreachable_static {
                true
            } else if let Some(ref reach_vc) = exec_exit_reach_check_vc {
                let any_proved = work.ensures.iter().any(|(ob, _)| {
                    ob_worst_status
                        .get(ob)
                        .is_some_and(|st| st.satisfies_unbounded(false))
                });
                any_proved
                    && crate::smt::check_premise_sat(reach_vc, opts.solver)
                        == crate::smt::VacuityStatus::Vacuous
            } else {
                false
            };
            const VACUOUS_EXIT_DETAIL: &str =
                "no reachable normal return path; postcondition holds vacuously on normal exits";
            for (ob, _) in &work.ensures {
                if exec_failed_expr_obs.contains_key(ob) || exec_unsupported_obs.contains_key(ob) {
                    continue;
                }
                if kernel_proved_ensures.contains(ob) {
                    if vacuous_normal_exit {
                        ledger.mark_obligation_vacuous_normal_exit(ob, VACUOUS_EXIT_DETAIL);
                    }
                    continue;
                }
                if exec_truncated {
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
                    if vacuous_normal_exit {
                        ledger.mark_obligation_vacuous_normal_exit(ob, VACUOUS_EXIT_DETAIL);
                    }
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
            if vacuous_normal_exit {
                for item in &emitted_vcs {
                    if work
                        .ensures
                        .iter()
                        .any(|(ob, _)| ob == &item.obligation_key)
                    {
                        ledger.mark_obligation_vacuous_normal_exit(
                            &item.vc.name,
                            VACUOUS_EXIT_DETAIL,
                        );
                    }
                }
            }
        }

        // Summarize every `#protocol` `satisfies` obligation!
        for pb in &work.protocols {
            let ob = &pb.sat_obligation;
            if exec_failed_expr_obs.contains_key(ob) || exec_unsupported_obs.contains_key(ob) {
                continue;
            }
            if exec_truncated {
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
            if exec_failed_expr_obs.contains_key(ob) || exec_unsupported_obs.contains_key(ob) {
                continue;
            }
            if exec_truncated {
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
            if exec_failed_expr_obs.contains_key(ob) || exec_unsupported_obs.contains_key(ob) {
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
            } else if exec_truncated {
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
        let nt_prefix = format!("no_trap::{}::", func.name);
        let any_site_failed = exec_failed_expr_obs
            .keys()
            .any(|k| k.starts_with(&nt_prefix))
            || ob_worst_status
                .iter()
                .any(|(k, &st)| k.starts_with(&nt_prefix) && st == ObligationStatus::Failed);
        let any_site_unsupported = exec_unsupported_obs
            .keys()
            .any(|k| k.starts_with(&nt_prefix))
            || ob_worst_status
                .iter()
                .any(|(k, &st)| k.starts_with(&nt_prefix) && st == ObligationStatus::Unsupported);
        let structurally_trap_free = exec_checked_trap_sites.is_empty()
            && !any_site_failed
            && !any_site_unsupported
            && crate::passive_ssa::fn_body_is_structurally_trap_free(
                ir,
                *fi,
                pw,
                &mut BTreeSet::new(),
            );
        for ob in &work.no_trap_obs {
            if !exec_truncated
                && exec_failed_trap_sites.is_empty()
                && !any_site_failed
                && !any_site_unsupported
            {
                if structurally_trap_free && opts.level != VerificationLevel::Bounded {
                    ledger.resolve_preregistered(
                        ob,
                        "no-trap-arith",
                        ObligationStatus::ProvedKernel,
                        format!(
                            "structural Body-IR scan independently confirmed 0 trapping sites in `{}`",
                            func.name
                        ),
                    );
                    ledger.kernel_checked_lemmas.push(ProofRecord {
                        obligation: ob.clone(),
                        engine: "structural-ir-scan".to_owned(),
                        steps: 1,
                        vacuity_checked: true,
                        proof_object_checked: true,
                        origin: ProofOrigin::Fresh,
                    });
                    observed_goals.push(ObservedProofGoal {
                        owner_def: owner_slice.owner_def.clone(),
                        goal_key: ProofGoalKey {
                            owner_def: owner_slice.owner_def.clone(),
                            program_point: "structural_ir_scan".to_owned(),
                            obligation_kind: ob.clone(),
                            path_id: "zero_risk_no_trap".to_owned(),
                            exit_phase: "body".to_owned(),
                        },
                        contract_fp: owner_slice.contract_fp,
                        result_fp: goal_result_fp(ObligationStatus::ProvedKernel, true, 1),
                        dependency_slice_fp: owner_slice.dependency_slice_fp,
                        deps: owner_slice.deps.clone(),
                        status: ObligationStatus::ProvedKernel,
                        origin: ProofOrigin::Fresh,
                    });
                } else {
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
                            exec_checked_trap_sites.len(),
                            func.name
                        ),
                    );
                }
            } else {
                let parent_st = if any_site_failed {
                    ObligationStatus::Failed
                } else if exec_truncated {
                    ObligationStatus::Truncated
                } else if any_site_unsupported {
                    ObligationStatus::Unsupported
                } else {
                    ObligationStatus::Unknown
                };
                ledger.record_obligation_with_block(
                    ob.clone(),
                    "no-trap-arith",
                    parent_st,
                    format!(
                        "checked arithmetic `no_trap` ended with `{}` for `{}`",
                        parent_st.as_str(),
                        func.name
                    ),
                    None,
                    work.block_id,
                );
            }
        }

        // Attribute explicit `stable` assumptions to every obligation of this block.
        if !work.explicit_stables.is_empty() {
            for scope in &work.explicit_stables {
                let tag = format!("stability_assumption::{}::{scope}", func.name);
                for (ob, _) in &work.ensures {
                    ledger.mark_obligation_assumption(ob, tag.clone());
                }
                for (ob, _) in &work.ensures_cancel {
                    ledger.mark_obligation_assumption(ob, tag.clone());
                }
                for ob in &work.no_trap_obs {
                    ledger.mark_obligation_assumption(ob, tag.clone());
                }
                for pb in &work.protocols {
                    ledger.mark_obligation_assumption(&pb.sat_obligation, tag.clone());
                }
            }
        }

        // Collect `stable O` obligations for closed-host Step 2 & mutual-induction SCC checks.
        for (sidx, sexpr) in work.stable_exprs.iter().enumerate() {
            let yp_prefix = format!("stable_yield_pre::{}::s{sidx}_", func.name);
            let yield_pre_failed = ob_worst_status
                .iter()
                .any(|(k, &st)| k.starts_with(&yp_prefix) && st == ObligationStatus::Failed);
            let scope_label = formal_expr_path_string(sexpr)
                .or_else(|| formal_expr_base_path(sexpr))
                .unwrap_or_else(|| format!("stable_{sidx}"));
            closed_host_stable_inputs.push(crate::protocol::ClosedHostStableInput {
                fn_idx: *fi,
                block_id: work.block_id.unwrap_or(0),
                stable_idx: sidx,
                expr: sexpr.clone(),
                scope_label,
                requires: work.requires.clone(),
                yield_pre_failed,
            });
        }
    }

    // 6. Closed-Host `stable O` Yield-Boundary Preservation & Tarjan Mutual-Induction SCC!
    if !closed_host_stable_inputs.is_empty() && !ledger.cancelled {
        let ch_report = crate::protocol::verify_closed_host_stables(
            ir,
            &closed_host_stable_inputs,
            &may_suspend_fns,
            opts.solver,
            opts.strict,
            pw,
        );
        for (fn_idx, block_id, sidx, scope_label, reason) in &ch_report.failed_stables {
            let fn_name = &ir.functions[*fn_idx].name;
            let ob = format!("stable_closed::{fn_name}::b{block_id}_s{sidx}");
            ledger.record_obligation_with_block(
                ob.clone(),
                "domain-stability",
                ObligationStatus::Failed,
                reason.clone(),
                None,
                Some(*block_id),
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(fn_name.clone()),
                clause: Some(format!("stable::{fn_name}::{scope_label}")),
                path_id: Some("closed_host_scc".to_owned()),
                phase: "domain-stability".to_owned(),
                kind: FailureKind::ContractViolation,
                reason: reason.clone(),
                counterexample: None,
            });
        }
        // Only strip `StabilityAssumption` for `(fn_idx, scope)` if EVERY closed-host instance
        // of that `(fn_idx, scope)` proved cleanly (never strip if any failed!).
        let failed_keys: BTreeSet<(usize, usize, usize)> = ch_report
            .failed_stables
            .iter()
            .map(|(f, b, s, _, _)| (*f, *b, *s))
            .collect();
        for inp in &closed_host_stable_inputs {
            let key = (inp.fn_idx, inp.block_id, inp.stable_idx);
            if ch_report.proved_stables.contains(&key) && !failed_keys.contains(&key) {
                let fn_name = &ir.functions[inp.fn_idx].name;
                let ob = format!(
                    "stable_closed::{fn_name}::b{}_s{}",
                    inp.block_id, inp.stable_idx
                );
                let st = if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                };
                ledger.record_obligation_with_block(
                    ob,
                    "domain-stability",
                    st,
                    format!(
                        "closed-host yield-boundary preservation verified for `stable {}` in `{fn_name}`",
                        inp.scope_label
                    ),
                    None,
                    Some(inp.block_id),
                );
                ledger
                    .stability_assumptions
                    .retain(|a| !(a.function == *fn_name && a.scope == inp.scope_label));
                let tag = format!("stability_assumption::{fn_name}::{}", inp.scope_label);
                for o in &mut ledger.obligations {
                    o.used_assumptions.remove(&tag);
                }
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
