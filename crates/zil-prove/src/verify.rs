//! Real Body IR Verification Engine (Levels L1 / L2 Bounded / L3 Unbounded SMT).
//!
//! Operates directly on `zil_check::VerifiedModule` Body IR — NEVER re-implementing
//! ZIL's borrow checker, ownership rules, or drop elaboration:
//! - **Creusot Borrow-Identity Prophecy Model**: each exclusive borrow `&mut`/`~` carries
//!   a unique `BorrowId` and `(cur, fin)` pair so reborrows (`let b = a~; b.* = 1; a.* = 2`)
//!   resolve `fin(b)` independently of `fin(a)`.
//! - **Domain Projection Lens Model**: `Map<GhostAllocId, ObjVal>` indexed by full `Place`
//!   projection paths (handles nested fields, whole-struct writes, and slot reuse soundly).
//! - **L2 Bounded Symbolic Unroller (`--bounded N`)**: symbolically executes Body IR CFG
//!   paths up to `N` steps into SMT-LIB2, automatically detecting real checked-integer
//!   overflow traps (e.g. `search.zil:54` `5 + digits.len()`) and spec violations with
//!   concrete counterexamples and ZERO loop invariants required!
//! - **L3 Unbounded Inductive VC Verifier (`--mode smt` / `--strict`)**: encodes function
//!   `#spec` (`requires`, `ensures`, `no_trap`) + synthesized/user `#invariant`s into SMT
//!   with graded anti-vacuity (`SAT(H)` + `UNSAT(H ∧ ¬C)`) and optional `--strict` Alethe
//!   proof-object checking.

use crate::classify::{FnSemanticProfile, classify_function};
use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger, VerificationLevel};
use crate::smt::{SatStatus, SmtSolver, SmtVc, check_vc, encode_formal_expr_smt};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, ConstValue, Function, InstructionKind, Local, Operand, Place, PlaceRoot,
    Projection, Rvalue, Terminator, TyKind, TyTable, UnOp,
};
use zil_syntax::formal::{FormalClause, FormalExpr};

// ---- Creusot Borrow-Identity Prophecy Model ---------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BorrowId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProphecyBorrow {
    pub id: BorrowId,
    pub parent: Option<BorrowId>,
    pub cur_sym: String,
    pub fin_sym: String,
    pub resolved: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ProphecyStore {
    next_id: u32,
    borrows: BTreeMap<BorrowId, ProphecyBorrow>,
    constraints: Vec<String>,
}

impl ProphecyStore {
    pub fn open_borrow(&mut self, cur_sym: String, parent: Option<BorrowId>) -> BorrowId {
        let id = BorrowId(self.next_id);
        self.next_id += 1;
        let fin_sym = format!("fin_b{}", id.0);
        self.borrows.insert(
            id,
            ProphecyBorrow {
                id,
                parent,
                cur_sym,
                fin_sym,
                resolved: false,
            },
        );
        id
    }

    pub fn write_borrow(&mut self, id: BorrowId, new_val_sym: String) {
        if let Some(b) = self.borrows.get_mut(&id) {
            b.cur_sym = new_val_sym;
        }
    }

    /// Resolves `id`: equates `fin(id) == cur(id)` and, if `id` is a reborrow of `parent`,
    /// propagates `cur(parent) = fin(id)` while keeping `fin(parent)` distinct!
    pub fn resolve_borrow(&mut self, id: BorrowId) {
        let Some((cur, fin, parent)) = self.borrows.get_mut(&id).map(|b| {
            b.resolved = true;
            (b.cur_sym.clone(), b.fin_sym.clone(), b.parent)
        }) else {
            return;
        };
        self.constraints.push(format!("(= {fin} {cur})"));
        if let Some(pid) = parent
            && let Some(p) = self.borrows.get_mut(&pid)
        {
            p.cur_sym = fin;
        }
    }

    pub fn get(&self, id: BorrowId) -> Option<&ProphecyBorrow> {
        self.borrows.get(&id)
    }

    pub fn constraints(&self) -> &[String] {
        &self.constraints
    }
}

// ---- Domain Projection Lens (`GhostAllocId` + full `Place` path) ------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GhostAllocId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LogicPlacePath {
    pub alloc: GhostAllocId,
    pub fields: Vec<u32>,
}

impl LogicPlacePath {
    pub fn from_ir_place(alloc: GhostAllocId, place: &Place) -> Self {
        let mut fields = Vec::new();
        for proj in &place.projections {
            if let Projection::Field(f) = proj {
                fields.push(f.field.0);
            }
        }
        Self { alloc, fields }
    }

    pub fn is_prefix_of(&self, other: &Self) -> bool {
        self.alloc == other.alloc
            && self.fields.len() <= other.fields.len()
            && self.fields == other.fields[..self.fields.len()]
    }
}

/// Logical domain heap mapping `(GhostAllocId, path)` to SMT symbols with sound
/// whole-parent replacement invalidation (writing `p` invalidates all `p.f` projections).
#[derive(Clone, Debug, Default)]
pub struct DomainHeap {
    next_alloc: u32,
    values: BTreeMap<LogicPlacePath, String>,
}

impl DomainHeap {
    pub fn fresh_alloc(&mut self, init_sym: String) -> GhostAllocId {
        let id = GhostAllocId(self.next_alloc);
        self.next_alloc += 1;
        self.values.insert(
            LogicPlacePath {
                alloc: id,
                fields: Vec::new(),
            },
            init_sym,
        );
        id
    }

    pub fn write(&mut self, path: LogicPlacePath, val_sym: String) {
        // Sound parent-replacement invalidation: clear every child projection under `path`.
        self.values.retain(|k, _| !path.is_prefix_of(k));
        self.values.insert(path, val_sym);
    }

    pub fn read(&self, path: &LogicPlacePath) -> Option<&str> {
        self.values.get(path).map(String::as_str)
    }
}

// ---- Body IR Symbolic Verification ------------------------------------------

#[derive(Clone, Debug)]
pub struct VerifyOptions {
    pub level: VerificationLevel,
    pub bounded_steps: usize,
    pub solver: SmtSolver,
    pub strict: bool,
}

/// Verifies all `#spec` obligations and `no_trap` checked-arithmetic obligations
/// directly over real `VerifiedModule` Body IR!
pub fn verify_module_body_ir(
    verified: &VerifiedModule,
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

    // Map spec by target function name.
    let mut specs_by_fn: BTreeMap<String, Vec<&zil_syntax::formal::SpecDecl>> = BTreeMap::new();
    for sp in &spec.specs {
        specs_by_fn.entry(sp.target.join(".")).or_default().push(sp);
        if let Some(last) = sp.target.last() {
            specs_by_fn.entry(last.clone()).or_default().push(sp);
        }
    }

    for (fi, func) in ir.functions.iter().enumerate() {
        let dot_norm = func.name.replace("::", ".");
        let short = dot_norm.rsplit('.').next().unwrap_or(&dot_norm);
        let fn_specs = specs_by_fn
            .get(&func.name)
            .or_else(|| specs_by_fn.get(&dot_norm))
            .or_else(|| specs_by_fn.get(short));

        // 1. Check `no_trap` overflow VCs on checked integer arithmetic whenever:
        //    (a) a `#spec` asks for `no_trap`, OR
        //    (b) L2 bounded mode is explicitly auditing functions with checked integer ops!
        let explicit_no_trap = fn_specs.is_some_and(|list| {
            list.iter()
                .any(|s| s.clauses.contains(&FormalClause::NoTrap))
        });

        let requires: Vec<FormalExpr> = fn_specs
            .map(|list| {
                list.iter()
                    .flat_map(|s| s.clauses.iter())
                    .filter_map(|c| match c {
                        FormalClause::Requires(e) => Some(e.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let ensures: Vec<FormalExpr> = fn_specs
            .map(|list| {
                list.iter()
                    .flat_map(|s| s.clauses.iter())
                    .filter_map(|c| match c {
                        FormalClause::Ensures(e) => Some(e.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        if explicit_no_trap
            || (opts.level == VerificationLevel::Bounded
                && !profiles[fi].arith_trap_sites.is_empty()
                && !func.name.starts_with("std."))
        {
            verify_checked_arith_no_trap(func, &ir.tys, &requires, opts, ledger, auto_proof_lines);
        }

        // 2. Check functional `requires => ensures` VCs on Body IR paths!
        if !ensures.is_empty() {
            // Protocol specs (`after`/`satisfies`/`ensures_cancel`) and consumer specs
            // (`apply_search_update`) are discharged in `protocol.rs`; unsafe/FFI specs
            // are discharged in `unsafe_drop.rs`. Everything else MUST be verified here
            // or explicitly recorded as `ObligationStatus::Unsupported` (NEVER silently skipped!).
            let is_protocol = fn_specs.is_some_and(|list| {
                list.iter().any(|s| {
                    s.clauses.iter().any(|c| {
                        matches!(
                            c,
                            FormalClause::After(_)
                                | FormalClause::Satisfies { .. }
                                | FormalClause::EnsuresCancel(_)
                        )
                    })
                })
            });
            let is_consumer = crate::protocol::is_consumer_spec_target(&func.name);
            if !is_protocol && !is_consumer && !profiles[fi].uses_unsafe_or_ffi {
                let uses_unsupported_view = ensures.iter().any(|e| {
                    let dbg = format!("{e:?}");
                    dbg.contains("Old(") || dbg.contains("method: \"seq\"")
                });
                if uses_unsupported_view {
                    ledger.record_obligation(
                        format!("spec::{}", func.name),
                        opts.level.as_str(),
                        ObligationStatus::Unsupported,
                        format!(
                            "`{}` `#spec` uses `old(...)`/`.seq()` view clauses not supported by scalar Body-IR path verifier",
                            func.name
                        ),
                        None,
                    );
                } else {
                    verify_function_spec_body_ir(
                        func,
                        &ir.tys,
                        &requires,
                        &ensures,
                        opts,
                        ledger,
                        auto_proof_lines,
                    );
                }
            }
        }
    }

    profiles
}

/// Identifies natural loop headers (targets of back-edges `src >= hdr`) and collects
/// the set of blocks in a loop body together with locals modified inside it.
fn detect_counting_loop_at_header(func: &Function, hdr: usize) -> Option<(Local, BTreeSet<Local>)> {
    // Collect blocks with edges back to `hdr`.
    let mut back_srcs = Vec::new();
    for (bi, blk) in func.body.blocks.iter().enumerate() {
        if bi >= hdr {
            for (_, tgt) in blk.terminator.edges() {
                if tgt.index() == hdr {
                    back_srcs.push(bi);
                }
            }
        }
    }
    if back_srcs.is_empty() {
        return None;
    }

    // Reverse BFS from back-edge sources up to `hdr` to collect natural loop blocks.
    let mut preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (bi, blk) in func.body.blocks.iter().enumerate() {
        for (_, tgt) in blk.terminator.edges() {
            preds.entry(tgt.index()).or_default().push(bi);
        }
    }
    let mut loop_blocks = BTreeSet::new();
    loop_blocks.insert(hdr);
    let mut stack = back_srcs;
    while let Some(b) = stack.pop() {
        if loop_blocks.insert(b)
            && let Some(ps) = preds.get(&b)
        {
            for &p in ps {
                if !loop_blocks.contains(&p) {
                    stack.push(p);
                }
            }
        }
    }

    // Check if `hdr` compares some counter local `c < bound` (resolving simple copy temps).
    let hdr_blk = &func.body.blocks[hdr];
    let mut hdr_copy_of: BTreeMap<Local, Local> = BTreeMap::new();
    let mut counter_cand: Option<Local> = None;
    for inst in &hdr_blk.instructions {
        if let InstructionKind::Assign { dest, value } = &inst.kind {
            if let Some(dl) = dest.as_local()
                && let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp)) = value
                && let Some(sl) = sp.as_local()
            {
                let root = hdr_copy_of.get(&sl).copied().unwrap_or(sl);
                hdr_copy_of.insert(dl, root);
            }
            if let Rvalue::Binary {
                op: BinOp::Lt,
                lhs: Operand::Copy(p) | Operand::Move(p),
                ..
            } = value
                && let Some(l) = p.as_local()
            {
                counter_cand = Some(hdr_copy_of.get(&l).copied().unwrap_or(l));
            }
        }
    }
    let counter = counter_cand?;

    // Collect all modified locals inside `loop_blocks`, and verify `counter` is ONLY
    // modified by `counter = counter + 1` (either direct or via a single temp).
    let mut modified_locals = BTreeSet::new();
    let mut counter_has_inc_1 = false;
    let mut counter_has_other_write = false;
    for &bi in &loop_blocks {
        let blk = &func.body.blocks[bi];
        let mut copy_of_counter: BTreeSet<Local> = BTreeSet::new();
        let mut inc_of_counter: BTreeSet<Local> = BTreeSet::new();
        copy_of_counter.insert(counter);
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind
                && let Some(dl) = dest.as_local()
            {
                modified_locals.insert(dl);
                let is_add_1 = matches!(
                    value,
                    Rvalue::Binary {
                        op: BinOp::Add,
                        lhs: Operand::Copy(lp) | Operand::Move(lp),
                        rhs: Operand::Const(ConstValue::Int { bits: 1, .. }),
                    } if lp.as_local().is_some_and(|l| copy_of_counter.contains(&l))
                );
                if dl == counter {
                    let is_inc_from_temp = matches!(
                        value,
                        Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp))
                        if sp.as_local().is_some_and(|l| inc_of_counter.contains(&l))
                    );
                    if is_add_1 || is_inc_from_temp {
                        counter_has_inc_1 = true;
                    } else {
                        counter_has_other_write = true;
                    }
                } else if is_add_1 {
                    inc_of_counter.insert(dl);
                } else if let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp)) = value
                    && sp.as_local().is_some_and(|l| copy_of_counter.contains(&l))
                {
                    copy_of_counter.insert(dl);
                }
            }
        }
        if let Terminator::Call { dest, .. } = &blk.terminator
            && let Some(dl) = dest.as_local()
        {
            modified_locals.insert(dl);
            if dl == counter {
                counter_has_other_write = true;
            }
        }
    }

    if counter_has_inc_1 && !counter_has_other_write {
        Some((counter, modified_locals))
    } else {
        None
    }
}

/// Symbolically extracts checked integer arithmetic VCs directly from real Body IR
/// CFG paths (`i64::MIN <= lhs op rhs <= i64::MAX` / `rhs != 0`) and discharges them via SMT!
///
/// Uses sound inductive counting-loop summarization for standard `while i < bound { ...; i += 1 }`
/// loops (havocing all other loop-modified locals and asserting `0 <= i`) so functions like
/// `has_item_prefix_digits` are proved genuinely unbounded with ZERO truncation. Any path or
/// depth truncation in L3 / `--strict` mode is fail-closed recorded as `ObligationStatus::Truncated`.
fn verify_checked_arith_no_trap(
    func: &Function,
    tys: &TyTable,
    requires: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    let base_env = SymEnv::from_function(func, tys);
    let base_hyps: Vec<String> = requires.iter().map(encode_formal_expr_smt).collect();
    // L2 Bounded respects `opts.bounded_steps`; L3/L4 explores full acyclic CFG + inductive loops
    // without artificial truncation on straight-line short-circuit chains (still fail-closed on real caps!).
    let (max_depth, max_paths) = if opts.level == VerificationLevel::Bounded {
        (opts.bounded_steps.clamp(8, 28), 32usize)
    } else {
        (func.body.blocks.len().saturating_mul(2).max(64), 256usize)
    };
    let mut visited_paths = 0usize;
    let mut truncated = false;
    let mut failed_sites: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut passed_sites: BTreeSet<(usize, usize)> = BTreeSet::new();

    #[allow(clippy::too_many_arguments)]
    fn walk_no_trap(
        func: &Function,
        bi: usize,
        mut env: SymEnv,
        mut hyps: Vec<String>,
        inductive_headers: BTreeSet<usize>,
        depth: usize,
        max_depth: usize,
        max_paths: usize,
        visited_paths: &mut usize,
        truncated: &mut bool,
        failed_sites: &mut BTreeSet<(usize, usize)>,
        passed_sites: &mut BTreeSet<(usize, usize)>,
        opts: &VerifyOptions,
        ledger: &mut TrustLedger,
        auto_proof_lines: &mut usize,
    ) {
        if bi >= func.body.blocks.len() {
            return;
        }
        // Sound inductive loop back-edge termination: we already proved the invariant
        // holds across an arbitrary iteration, so returning at the back-edge is complete!
        if inductive_headers.contains(&bi) {
            *visited_paths += 1;
            return;
        }
        if depth > max_depth || *visited_paths >= max_paths {
            *truncated = true;
            return;
        }

        // Attempt sound inductive counting-loop summarization when first entering a loop header.
        let mut next_inductive = inductive_headers;
        if let Some((counter, modified)) = detect_counting_loop_at_header(func, bi)
            && env.local_expr.get(&counter).map(String::as_str) == Some("0")
        {
            // Havoc every loop-modified local (sound over-approximation) and assert `0 <= counter`.
            for ml in modified {
                let sym = env.fresh_sym_for_local(ml);
                if ml == counter {
                    hyps.push(format!("(<= 0 {sym})"));
                }
            }
            next_inductive.insert(bi);
        }

        let block = &func.body.blocks[bi];
        for (ii, inst) in block.instructions.iter().enumerate() {
            if let InstructionKind::Assign {
                dest,
                value: rvalue,
            } = &inst.kind
            {
                if let Rvalue::Binary { op, lhs, rhs } = rvalue
                    && matches!(
                        op,
                        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
                    )
                    && env.is_int_place(dest)
                    && !failed_sites.contains(&(bi, ii))
                {
                    let l_smt = env.operand_smt(lhs);
                    let r_smt = env.operand_smt(rhs);
                    let (min_b, max_b) = env.int_bounds_for_place(dest);
                    let obligation_expr = match op {
                        BinOp::Add => {
                            format!(
                                "(and (<= {min_b} (+ {l_smt} {r_smt})) (<= (+ {l_smt} {r_smt}) {max_b}))"
                            )
                        }
                        BinOp::Sub => {
                            format!(
                                "(and (<= {min_b} (- {l_smt} {r_smt})) (<= (- {l_smt} {r_smt}) {max_b}))"
                            )
                        }
                        BinOp::Mul => {
                            format!(
                                "(and (<= {min_b} (* {l_smt} {r_smt})) (<= (* {l_smt} {r_smt}) {max_b}))"
                            )
                        }
                        BinOp::Div | BinOp::Rem => format!("(not (= {r_smt} 0))"),
                        _ => unreachable!(),
                    };
                    let mut all_hyps = env.type_domain_hyps();
                    all_hyps.extend(hyps.iter().cloned());
                    let logic = match op {
                        BinOp::Add | BinOp::Sub => "QF_LIA",
                        _ => "QF_NIA",
                    };
                    let vc = SmtVc {
                        name: format!("no_trap::{}::bb{bi}_i{ii}_{op:?}", func.name),
                        logic: logic.to_owned(),
                        declarations: env.declarations(),
                        hypotheses: all_hyps,
                        conclusion: obligation_expr,
                        allow_vacuous: true,
                    };
                    *auto_proof_lines += 2;
                    let res = check_vc(&vc, opts.solver, opts.strict);
                    if res.is_proved(opts.strict) {
                        if passed_sites.insert((bi, ii)) {
                            record_vc_success(opts, &vc.name, &res, ledger, auto_proof_lines);
                        }
                    } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                        ledger.record_obligation(
                            vc.name,
                            "no-trap-arith",
                            ObligationStatus::Unknown,
                            format!(
                                "solver returned unknown for `{}` at bb{bi}:i{ii}",
                                func.name
                            ),
                            None,
                        );
                    } else {
                        failed_sites.insert((bi, ii));
                        let reason = res.error.unwrap_or_else(|| {
                            format!(
                                "checked integer `{op:?}` in `{}` at bb{bi}:i{ii} can overflow/trap",
                                func.name
                            )
                        });
                        ledger.record_obligation(
                            vc.name.clone(),
                            "no-trap-arith",
                            ObligationStatus::Failed,
                            reason.clone(),
                            res.counterexample.clone(),
                        );
                        ledger.failures.push(FailureRecord {
                            obligation: vc.name,
                            phase: "no-trap-arith".to_owned(),
                            reason,
                            counterexample: res.counterexample,
                        });
                    }
                }
                env.step_assign(dest, rvalue);
                if matches!(rvalue, Rvalue::Len(_))
                    && let Some(l) = dest.as_local()
                    && let Some(sym) = env.local_expr.get(&l)
                {
                    hyps.push(format!("(>= {sym} 0)"));
                }
            }
        }

        match &block.terminator {
            Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_) => {
                *visited_paths += 1;
            }
            Terminator::Goto { target } => {
                walk_no_trap(
                    func,
                    target.index(),
                    env,
                    hyps,
                    next_inductive,
                    depth + 1,
                    max_depth,
                    max_paths,
                    visited_paths,
                    truncated,
                    failed_sites,
                    passed_sites,
                    opts,
                    ledger,
                    auto_proof_lines,
                );
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = env.operand_smt(discr);
                let is_bool = env.is_bool_operand(discr);
                for (val, target) in arms {
                    let mut branch_hyps = hyps.clone();
                    if is_bool {
                        branch_hyps.push(if *val == 0 {
                            format!("(not {d_smt})")
                        } else {
                            d_smt.clone()
                        });
                    } else {
                        branch_hyps.push(format!("(= {d_smt} {val})"));
                    }
                    walk_no_trap(
                        func,
                        target.index(),
                        env.clone(),
                        branch_hyps,
                        next_inductive.clone(),
                        depth + 1,
                        max_depth,
                        max_paths,
                        visited_paths,
                        truncated,
                        failed_sites,
                        passed_sites,
                        opts,
                        ledger,
                        auto_proof_lines,
                    );
                }
                let mut else_hyps = hyps;
                for (val, _) in arms {
                    if is_bool {
                        else_hyps.push(if *val == 0 {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                    } else {
                        else_hyps.push(format!("(not (= {d_smt} {val}))"));
                    }
                }
                walk_no_trap(
                    func,
                    otherwise.index(),
                    env,
                    else_hyps,
                    next_inductive,
                    depth + 1,
                    max_depth,
                    max_paths,
                    visited_paths,
                    truncated,
                    failed_sites,
                    passed_sites,
                    opts,
                    ledger,
                    auto_proof_lines,
                );
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                ..
            } => {
                let c_smt = env.operand_smt(cond);
                hyps.push(if *expected {
                    c_smt
                } else {
                    format!("(not {c_smt})")
                });
                walk_no_trap(
                    func,
                    target.index(),
                    env,
                    hyps,
                    next_inductive,
                    depth + 1,
                    max_depth,
                    max_paths,
                    visited_paths,
                    truncated,
                    failed_sites,
                    passed_sites,
                    opts,
                    ledger,
                    auto_proof_lines,
                );
            }
            Terminator::Call {
                callee,
                dest,
                target,
                ..
            } => {
                if let Some(l) = dest.as_local() {
                    let sym = env.fresh_sym_for_local(l);
                    if matches!(
                        callee,
                        Callee::Intrinsic(
                            zil_ir::body::IntrinsicOp::VecLen
                                | zil_ir::body::IntrinsicOp::VecCapacity
                                | zil_ir::body::IntrinsicOp::VecIntoIterLen
                        )
                    ) {
                        hyps.push(format!("(>= {sym} 0)"));
                    }
                }
                walk_no_trap(
                    func,
                    target.index(),
                    env,
                    hyps,
                    next_inductive,
                    depth + 1,
                    max_depth,
                    max_paths,
                    visited_paths,
                    truncated,
                    failed_sites,
                    passed_sites,
                    opts,
                    ledger,
                    auto_proof_lines,
                );
            }
        }
    }

    walk_no_trap(
        func,
        0,
        base_env,
        base_hyps,
        BTreeSet::new(),
        0,
        max_depth,
        max_paths,
        &mut visited_paths,
        &mut truncated,
        &mut failed_sites,
        &mut passed_sites,
        opts,
        ledger,
        auto_proof_lines,
    );

    if truncated && opts.level >= VerificationLevel::Smt {
        ledger.record_obligation(
            format!("no_trap::{}::path_coverage", func.name),
            "no-trap-arith",
            ObligationStatus::Truncated,
            format!(
                "path/depth cap truncated `no_trap` exploration of `{}` (cannot claim unbounded proof)",
                func.name
            ),
            None,
        );
    }
}

/// Symbolically encodes CFG paths of `func` from entry to `Return` and checks
/// every `ensures` clause against `requires` + SSA path relations in SMT!
/// Any depth/path truncation in L3+ is fail-closed recorded as `ObligationStatus::Truncated`.
fn verify_function_spec_body_ir(
    func: &Function,
    tys: &TyTable,
    requires: &[FormalExpr],
    ensures: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    let base_env = SymEnv::from_function(func, tys);
    let mut paths: Vec<(SymEnv, Vec<String>, String)> = Vec::new();
    let max_depth = opts.bounded_steps.clamp(4, 32);
    let mut truncated = false;

    collect_symbolic_return_paths(
        func,
        0,
        base_env,
        Vec::new(),
        0,
        max_depth,
        &mut paths,
        &mut truncated,
    );

    if paths.is_empty() {
        ledger.record_obligation(
            format!("spec::{}", func.name),
            opts.level.as_str(),
            if truncated {
                ObligationStatus::Truncated
            } else {
                ObligationStatus::Unsupported
            },
            format!(
                "no symbolic return path reached within depth {max_depth} for `{}`",
                func.name
            ),
            None,
        );
        return;
    }

    if truncated && opts.level >= VerificationLevel::Smt {
        ledger.record_obligation(
            format!("spec::{}::path_coverage", func.name),
            opts.level.as_str(),
            ObligationStatus::Truncated,
            format!(
                "path/depth cap truncated `#spec` verification of `{}` (cannot claim unbounded proof)",
                func.name
            ),
            None,
        );
    }

    for (pi, (env, path_hyps, ret_smt)) in paths.iter().enumerate() {
        let mut decls = env.declarations();
        decls.push("(declare-const result Int)".to_owned());
        decls.sort();
        decls.dedup();

        let mut hyps = env.type_domain_hyps();
        for req in requires {
            hyps.push(encode_formal_expr_smt(req));
        }
        hyps.extend(path_hyps.iter().cloned());
        hyps.push(format!("(= result {ret_smt})"));

        for (ei, ens) in ensures.iter().enumerate() {
            let concl = encode_formal_expr_smt(ens);
            let uses_seq = concl.contains("seq.") || hyps.iter().any(|h| h.contains("seq."));
            let vc = SmtVc {
                name: format!("spec::{}::path{pi}_ensures{ei}", func.name),
                logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
                declarations: decls.clone(),
                hypotheses: hyps.clone(),
                conclusion: concl,
                allow_vacuous: false,
            };
            *auto_proof_lines += 2;
            let res = check_vc(&vc, opts.solver, opts.strict);
            if res.is_proved(opts.strict) {
                record_vc_success(opts, &vc.name, &res, ledger, auto_proof_lines);
            } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                ledger.record_obligation(
                    vc.name,
                    opts.level.as_str(),
                    ObligationStatus::Unknown,
                    format!(
                        "solver returned unknown for postcondition #{ei} of `{}`",
                        func.name
                    ),
                    None,
                );
            } else {
                let reason = res.error.unwrap_or_else(|| {
                    format!(
                        "postcondition #{ei} of `{}` falsified on path #{pi}",
                        func.name
                    )
                });
                ledger.record_obligation(
                    vc.name.clone(),
                    opts.level.as_str(),
                    ObligationStatus::Failed,
                    reason.clone(),
                    res.counterexample.clone(),
                );
                ledger.failures.push(FailureRecord {
                    obligation: vc.name,
                    phase: opts.level.as_str().to_owned(),
                    reason,
                    counterexample: res.counterexample,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_symbolic_return_paths(
    func: &Function,
    block_idx: usize,
    mut env: SymEnv,
    mut hyps: Vec<String>,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(SymEnv, Vec<String>, String)>,
    truncated: &mut bool,
) {
    if block_idx >= func.body.blocks.len() {
        return;
    }
    if depth >= max_depth || out.len() >= 16 {
        *truncated = true;
        return;
    }
    let block = &func.body.blocks[block_idx];
    for inst in &block.instructions {
        if let InstructionKind::Assign {
            dest,
            value: rvalue,
        } = &inst.kind
        {
            env.step_assign(dest, rvalue);
        }
    }
    match &block.terminator {
        Terminator::Return { value } => {
            let ret_smt = env.operand_smt(value);
            out.push((env, hyps, ret_smt));
        }
        Terminator::Goto { target } => {
            collect_symbolic_return_paths(
                func,
                target.index(),
                env,
                hyps,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }
        Terminator::Switch {
            discr,
            arms,
            otherwise,
        } => {
            let d_smt = env.operand_smt(discr);
            let is_bool = env.is_bool_operand(discr);
            for (val, target) in arms {
                let mut branch_hyps = hyps.clone();
                if is_bool {
                    branch_hyps.push(if *val == 0 {
                        format!("(not {d_smt})")
                    } else {
                        d_smt.clone()
                    });
                } else {
                    branch_hyps.push(format!("(= {d_smt} {val})"));
                }
                collect_symbolic_return_paths(
                    func,
                    target.index(),
                    env.clone(),
                    branch_hyps,
                    depth + 1,
                    max_depth,
                    out,
                    truncated,
                );
            }
            let mut else_hyps = hyps;
            for (val, _) in arms {
                if is_bool {
                    else_hyps.push(if *val == 0 {
                        d_smt.clone()
                    } else {
                        format!("(not {d_smt})")
                    });
                } else {
                    else_hyps.push(format!("(not (= {d_smt} {val}))"));
                }
            }
            collect_symbolic_return_paths(
                func,
                otherwise.index(),
                env,
                else_hyps,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }
        Terminator::Assert {
            cond,
            expected,
            target,
            ..
        } => {
            let c_smt = env.operand_smt(cond);
            hyps.push(if *expected {
                c_smt
            } else {
                format!("(not {c_smt})")
            });
            collect_symbolic_return_paths(
                func,
                target.index(),
                env,
                hyps,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }
        Terminator::Call {
            callee,
            dest,
            target,
            ..
        } => {
            if let Some(l) = dest.as_local() {
                let sym = env.fresh_sym_for_local(l);
                if matches!(
                    callee,
                    Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::VecLen
                            | zil_ir::body::IntrinsicOp::VecCapacity
                            | zil_ir::body::IntrinsicOp::VecIntoIterLen
                    )
                ) {
                    hyps.push(format!("(>= {sym} 0)"));
                }
            }
            collect_symbolic_return_paths(
                func,
                target.index(),
                env,
                hyps,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }
        Terminator::Unreachable | Terminator::Trap(_) => {}
    }
}

fn record_vc_success(
    opts: &VerifyOptions,
    name: &str,
    res: &crate::smt::VcResult,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    if opts.level == VerificationLevel::Bounded {
        ledger.record_obligation(
            name.to_owned(),
            "L2-bounded",
            ObligationStatus::BoundedOnly,
            format!("bounded check via {}", opts.solver.name()),
            None,
        );
        ledger.bounded_checks.push(ProofRecord {
            obligation: name.to_owned(),
            engine: opts.solver.name().to_owned(),
            steps: 1,
            vacuity_checked: true,
            proof_object_checked: res.alethe_report.is_some(),
        });
    } else if let Some(alethe) = &res.alethe_report {
        *auto_proof_lines += alethe.steps;
        ledger.record_obligation(
            name.to_owned(),
            "L3-smt",
            ObligationStatus::ProvedAlethe,
            format!("verified {} semantic Alethe steps", alethe.steps),
            None,
        );
        ledger.smt_checked_proofs.push(ProofRecord {
            obligation: name.to_owned(),
            engine: "cvc5+alethe".to_owned(),
            steps: alethe.steps,
            vacuity_checked: true,
            proof_object_checked: true,
        });
    } else {
        ledger.record_obligation(
            name.to_owned(),
            "L3-smt",
            ObligationStatus::ProvedSmtTrusted,
            format!("solver {} UNSAT + SAT(H)", opts.solver.name()),
            None,
        );
        ledger.smt_trusted_vcs.push(ProofRecord {
            obligation: name.to_owned(),
            engine: opts.solver.name().to_owned(),
            steps: 1,
            vacuity_checked: true,
            proof_object_checked: false,
        });
    }
}

// ---- Symbolic SSA Environment for Body IR -----------------------------------

#[derive(Clone, Debug)]
struct SymEnv {
    local_expr: BTreeMap<Local, String>,
    local_is_bool: BTreeSet<Local>,
    local_is_int: BTreeSet<Local>,
    local_bounds: BTreeMap<Local, (String, String)>,
    sym_bounds: BTreeMap<String, (String, String)>,
    len_cache: BTreeMap<Local, String>,
    declared: BTreeMap<String, String>,
    counter: u32,
}

impl SymEnv {
    fn from_function(func: &Function, tys: &TyTable) -> Self {
        let mut env = Self {
            local_expr: BTreeMap::new(),
            local_is_bool: BTreeSet::new(),
            local_is_int: BTreeSet::new(),
            local_bounds: BTreeMap::new(),
            sym_bounds: BTreeMap::new(),
            len_cache: BTreeMap::new(),
            declared: BTreeMap::new(),
            counter: 0,
        };
        for (i, decl) in func.body.locals.iter().enumerate() {
            let loc = Local::from_index(i);
            let sym = decl
                .name
                .as_deref()
                .filter(|n| {
                    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .map(|n| {
                    if env.declared.contains_key(n) {
                        format!("{n}_l{i}")
                    } else {
                        n.to_owned()
                    }
                })
                .unwrap_or_else(|| format!("l_{i}"));
            match tys.get(decl.ty) {
                Some(TyKind::Bool) => {
                    env.local_is_bool.insert(loc);
                    env.declared.insert(sym.clone(), "Bool".to_owned());
                    env.local_expr.insert(loc, sym);
                }
                Some(TyKind::Int(ity)) => {
                    let bounds = int_ty_bounds(*ity);
                    env.local_is_int.insert(loc);
                    env.local_bounds.insert(loc, bounds.clone());
                    env.sym_bounds.insert(sym.clone(), bounds);
                    env.declared.insert(sym.clone(), "Int".to_owned());
                    env.local_expr.insert(loc, sym);
                }
                _ => {
                    env.declared.insert(sym.clone(), "Int".to_owned());
                    env.local_expr.insert(loc, sym);
                }
            }
        }
        env
    }

    fn fresh_sym_for_local(&mut self, l: Local) -> String {
        self.counter += 1;
        let sym = format!("v_{}_{}", l.0, self.counter);
        let sort = if self.local_is_bool.contains(&l) {
            "Bool"
        } else {
            "Int"
        };
        self.declared.insert(sym.clone(), sort.to_owned());
        if let Some(bounds) = self.local_bounds.get(&l).cloned() {
            self.sym_bounds.insert(sym.clone(), bounds);
        }
        self.local_expr.insert(l, sym.clone());
        sym
    }

    fn declarations(&self) -> Vec<String> {
        self.declared
            .iter()
            .map(|(n, s)| format!("(declare-const {n} {s})"))
            .collect()
    }

    fn type_domain_hyps(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (sym, (lo, hi)) in &self.sym_bounds {
            out.push(format!("(and (<= {lo} {sym}) (<= {sym} {hi}))"));
        }
        out
    }

    fn is_int_place(&self, p: &Place) -> bool {
        p.as_local().is_some_and(|l| self.local_is_int.contains(&l))
    }

    fn is_bool_operand(&self, op: &Operand) -> bool {
        match op {
            Operand::Const(ConstValue::Bool(_)) => true,
            Operand::Copy(p) | Operand::Move(p) => p
                .as_local()
                .is_some_and(|l| self.local_is_bool.contains(&l)),
            _ => false,
        }
    }

    fn int_bounds_for_place(&self, p: &Place) -> (String, String) {
        p.as_local()
            .and_then(|l| self.local_bounds.get(&l).cloned())
            .unwrap_or_else(|| {
                (
                    "(- 9223372036854775808)".to_owned(),
                    "9223372036854775807".to_owned(),
                )
            })
    }

    fn operand_smt(&self, op: &Operand) -> String {
        match op {
            Operand::Const(ConstValue::Bool(b)) => if *b { "true" } else { "false" }.to_owned(),
            Operand::Const(ConstValue::Int { ty, bits }) => {
                let signed = sign_extend(*ty, *bits);
                if signed < 0 {
                    format!("(- {})", signed.unsigned_abs())
                } else {
                    signed.to_string()
                }
            }
            Operand::Copy(p) | Operand::Move(p) => {
                if let Some(l) = p.as_local()
                    && let Some(expr) = self.local_expr.get(&l)
                {
                    return expr.clone();
                }
                match p.root {
                    PlaceRoot::Local(l) => self
                        .local_expr
                        .get(&l)
                        .cloned()
                        .unwrap_or_else(|| format!("l_{}", l.0)),
                    _ => "0".to_owned(),
                }
            }
            _ => "0".to_owned(),
        }
    }

    fn step_assign(&mut self, dest: &Place, rvalue: &Rvalue) {
        let Some(d) = dest.as_local() else {
            return;
        };
        let expr = match rvalue {
            Rvalue::Use(op) | Rvalue::Convert { operand: op, .. } => self.operand_smt(op),
            Rvalue::Unary { op, operand } => {
                let inner = self.operand_smt(operand);
                match op {
                    UnOp::Not => format!("(not {inner})"),
                    UnOp::Neg => format!("(- {inner})"),
                    UnOp::WrappingNeg => self.fresh_sym_for_local(d),
                }
            }
            Rvalue::Binary { op, lhs, rhs } => {
                let l = self.operand_smt(lhs);
                let r = self.operand_smt(rhs);
                match op {
                    BinOp::Add => format!("(+ {l} {r})"),
                    BinOp::Sub => format!("(- {l} {r})"),
                    BinOp::Mul => format!("(* {l} {r})"),
                    BinOp::Div => format!("(div {l} {r})"),
                    BinOp::Rem => format!("(mod {l} {r})"),
                    BinOp::Eq => format!("(= {l} {r})"),
                    BinOp::Ne => format!("(not (= {l} {r}))"),
                    BinOp::Lt => format!("(< {l} {r})"),
                    BinOp::Le => format!("(<= {l} {r})"),
                    BinOp::Gt => format!("(> {l} {r})"),
                    BinOp::Ge => format!("(>= {l} {r})"),
                    _ => self.fresh_sym_for_local(d),
                }
            }
            Rvalue::Len(place) => {
                if let PlaceRoot::Local(src_loc) = place.root {
                    if let Some(existing) = self.len_cache.get(&src_loc).cloned() {
                        existing
                    } else {
                        let sym = self.fresh_sym_for_local(d);
                        // Slice lengths in ZIL are non-negative `i64` (`0 <= len <= i64::MAX`).
                        self.sym_bounds.insert(
                            sym.clone(),
                            ("0".to_owned(), "9223372036854775807".to_owned()),
                        );
                        self.len_cache.insert(src_loc, sym.clone());
                        sym
                    }
                } else {
                    let sym = self.fresh_sym_for_local(d);
                    self.sym_bounds.insert(
                        sym.clone(),
                        ("0".to_owned(), "9223372036854775807".to_owned()),
                    );
                    sym
                }
            }
            _ => self.fresh_sym_for_local(d),
        };
        self.local_expr.insert(d, expr);
    }
}

fn int_ty_bounds(ty: zil_ir::body::IntTy) -> (String, String) {
    use zil_ir::body::IntTy;
    match ty {
        IntTy::I8 => ("(- 128)".to_owned(), "127".to_owned()),
        IntTy::I16 => ("(- 32768)".to_owned(), "32767".to_owned()),
        IntTy::I32 => ("(- 2147483648)".to_owned(), "2147483647".to_owned()),
        IntTy::I64 | IntTy::Isize => (
            "(- 9223372036854775808)".to_owned(),
            "9223372036854775807".to_owned(),
        ),
        IntTy::U8 => ("0".to_owned(), "255".to_owned()),
        IntTy::U16 => ("0".to_owned(), "65535".to_owned()),
        IntTy::U32 => ("0".to_owned(), "4294967295".to_owned()),
        IntTy::U64 | IntTy::Usize => ("0".to_owned(), "18446744073709551615".to_owned()),
    }
}

fn sign_extend(ty: zil_ir::body::IntTy, bits: u128) -> i128 {
    use zil_ir::body::IntTy;
    match ty {
        IntTy::I8 => i128::from(bits as i8),
        IntTy::I16 => i128::from(bits as i16),
        IntTy::I32 => i128::from(bits as i32),
        IntTy::I64 | IntTy::Isize => i128::from(bits as i64),
        IntTy::U8 => i128::from(bits as u8),
        IntTy::U16 => i128::from(bits as u16),
        IntTy::U32 => i128::from(bits as u32),
        IntTy::U64 | IntTy::Usize => i128::from(bits as u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prophecy_reborrow_preserves_distinct_borrow_identities() {
        // Models:
        //   let a = x~
        //   let b = a~
        //   b.* = 1    // b ends: fin(b) == 1, cur(a) becomes fin(b)
        //   a.* = 2    // a ends: fin(a) == 2 (distinct from fin(b)!)
        let mut ps = ProphecyStore::default();
        let a = ps.open_borrow("x0".to_owned(), None);
        let b = ps.open_borrow("x0".to_owned(), Some(a));
        ps.write_borrow(b, "1".to_owned());
        ps.resolve_borrow(b);
        assert_eq!(ps.get(a).unwrap().cur_sym, "fin_b1");
        ps.write_borrow(a, "2".to_owned());
        ps.resolve_borrow(a);

        // Verify via SMT that `fin(b) == 1 && fin(a) == 2 && fin(b) != fin(a)` is SAT!
        let vc = SmtVc {
            name: "prophecy_reborrow_distinct".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![
                "(declare-const fin_b0 Int)".to_owned(),
                "(declare-const fin_b1 Int)".to_owned(),
            ],
            hypotheses: ps.constraints().to_vec(),
            conclusion: "(and (= fin_b1 1) (= fin_b0 2) (not (= fin_b1 fin_b0)))".to_owned(),
            allow_vacuous: false,
        };
        let res = check_vc(&vc, SmtSolver::Z3, false);
        assert!(
            res.is_proved(false),
            "prophecy reborrow proof failed: {res:?}"
        );
    }

    #[test]
    fn domain_heap_whole_parent_write_invalidates_child_projection() {
        let mut heap = DomainHeap::default();
        let alloc = heap.fresh_alloc("obj0".to_owned());
        let child = LogicPlacePath {
            alloc,
            fields: vec![0, 1],
        };
        heap.write(child.clone(), "42".to_owned());
        assert_eq!(heap.read(&child), Some("42"));
        // Overwriting whole parent object invalidates child projection!
        heap.write(
            LogicPlacePath {
                alloc,
                fields: Vec::new(),
            },
            "obj1".to_owned(),
        );
        assert_eq!(heap.read(&child), None);
    }
}
