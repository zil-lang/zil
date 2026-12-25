//! Generic Real Body IR Verification Engine (Levels L1 / L2 Bounded / L3 Unbounded SMT).
//!
//! Operates directly on `zil_check::VerifiedModule` Body IR — NEVER re-implementing
//! ZIL's borrow checker, ownership rules, or drop elaboration, and NEVER dispatching
//! on benchmark-specific function names:
//! - **Creusot Borrow-Identity Prophecy Model**: each exclusive borrow `~` carries
//!   a unique `BorrowId` and `(cur, fin)` pair so reborrows resolve independently.
//! - **Domain Projection Lens Model**: `Map<GhostAllocId, ObjVal>` indexed by full `Place`
//!   projection paths (whole-parent replacement invalidates child projections).
//! - **Exact Machine Integer Semantics** (matching `zil-interp/src/arith.rs` & `_zil_design.md §2.4`):
//!   - checked `+ - *`, unary `-`, signed `MIN / -1`, divide-by-zero, shift range `0 <= amt < N`,
//!     and checked integer range conversions;
//!   - truncating-toward-zero division/remainder (`-3 / 2 == -1`, `-3 % 2 == -1`);
//!   - exact modulo-`2^N` wrapping arithmetic (`+%`, `-%`, `*%`, wrapping negation).
//! - **Generic Struct Field + `Vec<T>` Sequence + `old(...)` + Copy-Loop Induction + Pure Helper
//!   Inlining**: compiles ANY user `#spec` (`requires`, `ensures`, `no_trap`, `no_alloc`, `no_oom`)
//!   and inline `#assert`/`#proof`/`#invariant` directly against real Body IR CFG paths.

use crate::classify::{FnSemanticProfile, classify_function};
use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger, VerificationLevel};
use crate::smt::{
    SatStatus, SmtSolver, SmtVc, check_vc, smt_trunc_div, smt_trunc_rem, smt_wrap_int,
    try_encode_formal_expr_smt,
};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, ConstValue, FieldIdx, Function, InstructionKind, IntTy, IntrinsicOp, Local,
    Module as IrModule, Mutability, Operand, Place, PlaceRoot, Projection, Rvalue, Terminator,
    TyId, TyKind, TyTable, UnOp,
};
use zil_syntax::formal::{
    FormalBinOp, FormalClause, FormalExpr, FormalStmtNode, FormalUnOp, GhostStmt, ProofStep,
};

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
        self.values.retain(|k, _| !path.is_prefix_of(k));
        self.values.insert(path, val_sym);
    }

    pub fn read(&self, path: &LogicPlacePath) -> Option<&str> {
        self.values.get(path).map(String::as_str)
    }
}

// ---- Generic Body IR Symbolic Verification ----------------------------------

#[derive(Clone, Debug)]
pub struct VerifyOptions {
    pub level: VerificationLevel,
    pub bounded_steps: usize,
    pub solver: SmtSolver,
    pub strict: bool,
}

/// Splits a ZIL function/method name (`mod.Struct::method`, `Struct.method`, `fn_name`) into
/// its non-empty path segments.
fn split_path_segments(name: &str) -> Vec<&str> {
    name.split(['.', ':']).filter(|s| !s.is_empty()).collect()
}

/// Strictly resolves a `#spec` target path (`["Second", "score"]` or `["apply_search_update"]`)
/// against Body IR functions with ZERO IR-order dependence:
/// 1. Exact full segment match (`ir_segs == target_segs`);
/// 2. Qualified suffix match (`target_segs.len() >= 2 && ir_segs.ends_with(target_segs)`);
///    NEVER falls back to short-name matching when the user qualified the receiver/module!
/// 3. Unique unqualified short-name match (`target_segs.len() == 1`); fails on ambiguity!
pub(crate) fn resolve_ir_function<'a>(
    ir: &'a IrModule,
    target_segs: &[String],
) -> Result<(usize, &'a Function), String> {
    let target_str = target_segs.join(".");
    if target_segs.is_empty() {
        return Err("empty `#spec` target path".to_owned());
    }
    let t_refs: Vec<&str> = target_segs
        .iter()
        .flat_map(|s| split_path_segments(s))
        .collect();

    // Pass 1: exact full segment equality.
    let exact: Vec<(usize, &Function)> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| split_path_segments(&f.name) == t_refs)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!(
            "`#spec {target_str}` matches {} functions identically in Body IR",
            exact.len()
        ));
    }

    // Pass 2: qualified suffix match (`Struct.method` matches `mod.Struct::method`, NEVER `Other::method`!).
    if t_refs.len() >= 2 {
        let suffix: Vec<(usize, &Function)> = ir
            .functions
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                let segs = split_path_segments(&f.name);
                segs.len() >= t_refs.len() && segs[segs.len() - t_refs.len()..] == t_refs[..]
            })
            .collect();
        if suffix.len() == 1 {
            return Ok(suffix[0]);
        }
        if suffix.len() > 1 {
            let names: Vec<&str> = suffix.iter().map(|(_, f)| f.name.as_str()).collect();
            return Err(format!(
                "ambiguous qualified `#spec {target_str}` matches multiple functions: {}",
                names.join(", ")
            ));
        }
        return Err(format!(
            "qualified `#spec {target_str}` not found in Body IR"
        ));
    }

    // Pass 3: unqualified single-segment name — MUST be unique across the module!
    let short = t_refs[0];
    let by_short: Vec<(usize, &Function)> = ir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| split_path_segments(&f.name).last().copied() == Some(short))
        .collect();
    match by_short.as_slice() {
        [only] => Ok(*only),
        [] => Err(format!(
            "`#spec {target_str}` refers to a function not found in Body IR"
        )),
        many => {
            let names: Vec<&str> = many.iter().map(|(_, f)| f.name.as_str()).collect();
            Err(format!(
                "ambiguous unqualified `#spec {target_str}` matches multiple functions ({}); qualify with `Type.{short}`",
                names.join(", ")
            ))
        }
    }
}

/// Verifies all `#spec` obligations (`no_trap`, `no_alloc`, `no_oom`, `requires => ensures`),
/// plus all function-body formal statements (`#assert`, `#proof`, `#invariant`, `#ghost assert`)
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

    // 1. Check every non-extern `#spec` declaration directly against its Body IR function.
    let mut audited_no_trap_fns: BTreeSet<usize> = BTreeSet::new();
    for sp in &spec.specs {
        let target = sp.target.join(".");
        let short = sp.target.last().cloned().unwrap_or_else(|| target.clone());
        if spec.extern_fns.contains(&target) || spec.extern_fns.contains(&short) {
            continue;
        }
        let (fi, func) = match resolve_ir_function(ir, &sp.target) {
            Ok(resolved) => resolved,
            Err(reason) => {
                // Unresolved or ambiguous `#spec` target MUST fail closed!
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
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        let mut has_no_trap = false;
        let mut has_no_alloc = false;
        let mut has_no_oom = false;

        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => requires.push(e.clone()),
                FormalClause::Ensures(e) => ensures.push(e.clone()),
                FormalClause::NoTrap => has_no_trap = true,
                FormalClause::NoAlloc => has_no_alloc = true,
                FormalClause::NoOom => has_no_oom = true,
                _ => {}
            }
        }

        // 1a. Effect contracts: `no_alloc` and `no_oom` (NEVER silently ignored!).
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
                    "`{}` violates `#spec` `no_alloc`: Body IR allocates (e.g. Vec push/reserve or allocating call)",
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
                    "`{}` violates `#spec` `no_oom`: Body IR contains OOM-trapping allocation (e.g. Vec push/reserve)",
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

        // 1b. Checked arithmetic `no_trap` verification.
        if has_no_trap {
            audited_no_trap_fns.insert(fi);
            let ok =
                verify_checked_arith_no_trap(func, ir, &requires, opts, ledger, auto_proof_lines);
            let ob = format!("spec_clause::{target}::no_trap");
            if ok {
                let status = if opts.level == VerificationLevel::Bounded {
                    ObligationStatus::BoundedOnly
                } else if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                };
                ledger.resolve_preregistered(
                    &ob,
                    "no-trap-arith",
                    status,
                    format!(
                        "all checked arithmetic sites in `{}` verified trap-free",
                        func.name
                    ),
                );
            } else {
                ledger.record_obligation(
                    ob,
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

        // 1c. Generic functional `requires => ensures` verification on Body IR!
        //     Runs even when the same `#spec` also declares `#protocol` `satisfies` clauses
        //     so ordinary functional postconditions compose naturally with protocol contracts!
        if !ensures.is_empty() && !profile.uses_unsafe_or_ffi {
            verify_function_spec_body_ir(
                func,
                ir,
                &target,
                &requires,
                &ensures,
                opts,
                ledger,
                auto_proof_lines,
            );
        }
    }

    // 2. In L2 bounded mode, also audit non-std functions with checked-arith sites even without `#spec`.
    if opts.level == VerificationLevel::Bounded {
        for (fi, func) in ir.functions.iter().enumerate() {
            if !audited_no_trap_fns.contains(&fi)
                && !profiles[fi].arith_trap_sites.is_empty()
                && !func.name.starts_with("std.")
            {
                verify_checked_arith_no_trap(func, ir, &[], opts, ledger, auto_proof_lines);
            }
        }
    }

    // 3. Verify EVERY inline formal statement (`#assert`, `#proof`, `#invariant`, `#ghost assert`)
    //    recorded in `spec.fn_stmt_records` (P0-2: ZERO silent drops!).
    verify_inline_function_statements(ir, spec, opts, ledger, auto_proof_lines);

    profiles
}

// ---- Inline Function-Body Formal Statement Verifier (P0-2) ------------------

fn verify_inline_function_statements(
    ir: &IrModule,
    spec: &SpecModule,
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    for (fn_name, recs) in &spec.fn_stmt_records {
        let segs: Vec<String> = split_path_segments(fn_name)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        let resolved = resolve_ir_function(ir, &segs).ok();
        let target_fid = resolved.map(|(fi, _)| fi);
        let ir_fn = resolved.map(|(_, f)| f);

        // Exact identity binding: collect `requires` ONLY from specs that resolve to the
        // EXACT same IR `FuncId` (never short-name matching across free functions & methods!).
        let requires: Vec<FormalExpr> = spec
            .specs
            .iter()
            .filter(|s| match target_fid {
                Some(fid) => resolve_ir_function(ir, &s.target)
                    .ok()
                    .is_some_and(|(sfi, _)| sfi == fid),
                None => s.target.join(".") == *fn_name,
            })
            .flat_map(|s| s.clauses.iter())
            .filter_map(|c| match c {
                FormalClause::Requires(e) => Some(e.clone()),
                _ => None,
            })
            .collect();

        for (idx, rec) in recs.iter().enumerate() {
            match &rec.node {
                FormalStmtNode::Assert(expr) => {
                    let ob = format!("stmt::{fn_name}::assert_{idx}");
                    check_inline_assertion(
                        &ob,
                        fn_name,
                        expr,
                        ir_fn,
                        ir,
                        &requires,
                        &rec.path_conds,
                        opts,
                        ledger,
                        auto_proof_lines,
                    );
                }
                FormalStmtNode::Invariant(expr) => {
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
                    } else {
                        check_inline_assertion(
                            &ob,
                            fn_name,
                            expr,
                            ir_fn,
                            ir,
                            &requires,
                            &rec.path_conds,
                            opts,
                            ledger,
                            auto_proof_lines,
                        );
                    }
                }
                FormalStmtNode::Proof(steps) => {
                    let ob = format!("stmt::{fn_name}::proof_{idx}");
                    verify_inline_proof_block(
                        &ob,
                        fn_name,
                        steps,
                        ir_fn,
                        ir,
                        &requires,
                        &rec.path_conds,
                        opts,
                        ledger,
                        auto_proof_lines,
                    );
                }
                FormalStmtNode::Ghost(gs) => {
                    let mut asserts = Vec::new();
                    collect_ghost_stmt_asserts(gs, &mut asserts);
                    if !asserts.is_empty() {
                        let ob = format!("stmt::{fn_name}::ghost_assert_{idx}");
                        let conj = conjoin_exprs(&asserts);
                        check_inline_assertion(
                            &ob,
                            fn_name,
                            &conj,
                            ir_fn,
                            ir,
                            &requires,
                            &rec.path_conds,
                            opts,
                            ledger,
                            auto_proof_lines,
                        );
                    }
                }
                FormalStmtNode::Decreases(_) => {
                    let ob = format!("stmt::{fn_name}::decreases_{idx}");
                    ledger.record_obligation(
                        ob,
                        "inline-stmt",
                        ObligationStatus::Unsupported,
                        format!("inline `#decreases` termination measure in `{fn_name}` is not yet mechanically verified"),
                        None,
                    );
                }
                FormalStmtNode::Reason(_) => {}
            }
        }
    }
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

#[allow(clippy::too_many_arguments)]
fn verify_inline_proof_block(
    ob: &str,
    fn_name: &str,
    steps: &[ProofStep],
    ir_fn: Option<&Function>,
    ir: &IrModule,
    requires: &[FormalExpr],
    path_conds: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    if steps.is_empty() {
        let reason = format!("empty `#proof {{}}` block in `{fn_name}` proves nothing");
        ledger.record_obligation(
            ob.to_owned(),
            "inline-stmt",
            ObligationStatus::Failed,
            reason.clone(),
            None,
        );
        ledger.failures.push(FailureRecord {
            obligation: ob.to_owned(),
            phase: "inline-stmt".to_owned(),
            reason,
            counterexample: None,
        });
        return;
    }

    // If the block consists solely of `consume` steps, linear ghost settlement (`unsafe_drop.rs`)
    // verifies it against linear ghost struct fields!
    let only_consume = steps.iter().all(|s| matches!(s, ProofStep::Consume(_)));
    if only_consume {
        ledger.resolve_preregistered(
            ob,
            "unsafe-drop",
            ObligationStatus::ProvedKernel,
            format!("linear ghost `consume` proof step in `{fn_name}` checked by drop-settlement"),
        );
        return;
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
    if !asserts.is_empty() {
        let conj = conjoin_exprs(&asserts);
        check_inline_assertion(
            ob,
            fn_name,
            &conj,
            ir_fn,
            ir,
            requires,
            path_conds,
            opts,
            ledger,
            auto_proof_lines,
        );
    } else if has_unsupported {
        ledger.record_obligation(
            ob.to_owned(),
            "inline-stmt",
            ObligationStatus::Unsupported,
            format!("inline `#proof` block in `{fn_name}` contains unsupported tactic steps"),
            None,
        );
    } else {
        ledger.resolve_preregistered(
            ob,
            "inline-stmt",
            ObligationStatus::ProvedKernel,
            format!("trivial inline `#proof` step in `{fn_name}`"),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn check_inline_assertion(
    ob: &str,
    fn_name: &str,
    expr: &FormalExpr,
    ir_fn: Option<&Function>,
    ir: &IrModule,
    requires: &[FormalExpr],
    path_conds: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    let mut env = ir_fn
        .map(|f| SymEnv::from_function(f, ir))
        .unwrap_or_default();
    let mut hyps = env.type_domain_hyps();
    for r in requires {
        match try_encode_formal_expr_smt(r) {
            Ok(s) => hyps.push(s),
            Err(err) => {
                ledger.record_obligation(
                    ob.to_owned(),
                    "inline-stmt",
                    ObligationStatus::Unsupported,
                    format!("unsupported `requires` expression in `{fn_name}`: {err}"),
                    None,
                );
                return;
            }
        }
    }
    for pc in path_conds {
        if let Ok(s) = try_encode_formal_expr_smt(pc) {
            hyps.push(s);
        }
    }
    let concl = match try_encode_formal_expr_smt(expr) {
        Ok(c) => c,
        Err(err) => {
            ledger.record_obligation(
                ob.to_owned(),
                "inline-stmt",
                ObligationStatus::Unsupported,
                format!("unsupported inline assertion expression in `{fn_name}`: {err}"),
                None,
            );
            return;
        }
    };
    // Ensure any free identifiers mentioned in `expr`/`requires`/`path_conds` are declared in SMT.
    let mut free = BTreeSet::new();
    collect_formal_idents(expr, &mut free);
    for r in requires {
        collect_formal_idents(r, &mut free);
    }
    for pc in path_conds {
        collect_formal_idents(pc, &mut free);
    }
    for id in free {
        env.declared.entry(id).or_insert_with(|| "Int".to_owned());
    }
    let uses_seq = concl.contains("seq.") || hyps.iter().any(|h| h.contains("seq."));
    let vc = SmtVc {
        name: ob.to_owned(),
        logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
        declarations: env.declarations(),
        hypotheses: hyps,
        conclusion: concl,
        allow_vacuous: false,
    };
    *auto_proof_lines += 2;
    let res = check_vc(&vc, opts.solver, opts.strict);
    if res.is_proved(opts.strict) {
        record_vc_success(opts, ob, &res, ledger, auto_proof_lines);
    } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
        ledger.record_obligation(
            ob.to_owned(),
            "inline-stmt",
            ObligationStatus::Unknown,
            format!("solver returned unknown for inline assertion `{ob}` in `{fn_name}`"),
            None,
        );
    } else {
        let reason = res
            .error
            .unwrap_or_else(|| format!("inline formal assertion `{ob}` in `{fn_name}` falsified"));
        ledger.record_obligation(
            ob.to_owned(),
            "inline-stmt",
            ObligationStatus::Failed,
            reason.clone(),
            res.counterexample.clone(),
        );
        ledger.failures.push(FailureRecord {
            obligation: ob.to_owned(),
            phase: "inline-stmt".to_owned(),
            reason,
            counterexample: res.counterexample,
        });
    }
}

fn collect_formal_idents(e: &FormalExpr, out: &mut BTreeSet<String>) {
    match e {
        FormalExpr::Ident(s) => {
            out.insert(s.clone());
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr) => collect_formal_idents(expr, out),
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_formal_idents(lhs, out);
            collect_formal_idents(rhs, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_formal_idents(cond, out);
            collect_formal_idents(then_br, out);
            collect_formal_idents(else_br, out);
        }
        FormalExpr::Call { args, .. } => {
            for a in args {
                collect_formal_idents(a, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_formal_idents(receiver, out);
            for a in args {
                collect_formal_idents(a, out);
            }
        }
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_formal_idents(x, out);
            }
        }
        FormalExpr::Index { base, index } => {
            collect_formal_idents(base, out);
            collect_formal_idents(index, out);
        }
        _ => {}
    }
}

// ---- Counting Loop Summarization & Checked-Arithmetic `no_trap` Verifier ----

fn detect_counting_loop_at_header(func: &Function, hdr: usize) -> Option<(Local, BTreeSet<Local>)> {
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

    let mut hdr_copy_of: BTreeMap<Local, Local> = BTreeMap::new();
    let mut counter_cand: Option<Local> = None;
    let mut cur_hdr = hdr;
    for _ in 0..4 {
        let Some(hdr_blk) = func.body.blocks.get(cur_hdr) else {
            break;
        };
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
        if counter_cand.is_some() {
            break;
        }
        match &hdr_blk.terminator {
            Terminator::Goto { target }
            | Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecLen),
                target,
                ..
            } if loop_blocks.contains(&target.index()) => {
                cur_hdr = target.index();
            }
            _ => break,
        }
    }
    let counter = counter_cand?;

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

/// Checks EVERY checked-integer trap site (`+ - * / %`, unary `-`, shifts `<< >>`,
/// checked int conversions) matching `zil-interp/src/arith.rs` exact machine semantics!
/// Returns `true` iff 0 sites failed AND 0 paths truncated.
fn verify_checked_arith_no_trap(
    func: &Function,
    ir: &IrModule,
    requires: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> bool {
    let base_env = SymEnv::from_function(func, ir);
    let base_hyps: Vec<String> = requires
        .iter()
        .filter_map(|r| try_encode_formal_expr_smt(r).ok())
        .collect();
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
    fn check_trap_vc(
        func_name: &str,
        bi: usize,
        ii: usize,
        tag: &str,
        logic: &str,
        obligation_expr: String,
        env: &SymEnv,
        hyps: &[String],
        failed_sites: &mut BTreeSet<(usize, usize)>,
        passed_sites: &mut BTreeSet<(usize, usize)>,
        opts: &VerifyOptions,
        ledger: &mut TrustLedger,
        auto_proof_lines: &mut usize,
    ) {
        if failed_sites.contains(&(bi, ii)) {
            return;
        }
        let mut all_hyps = env.type_domain_hyps();
        all_hyps.extend(hyps.iter().cloned());
        let vc = SmtVc {
            name: format!("no_trap::{func_name}::bb{bi}_i{ii}_{tag}"),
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
            failed_sites.insert((bi, ii));
            ledger.record_obligation(
                vc.name,
                "no-trap-arith",
                ObligationStatus::Unknown,
                format!("solver returned unknown for `{func_name}` at bb{bi}:i{ii}"),
                None,
            );
        } else {
            failed_sites.insert((bi, ii));
            let reason = res.error.unwrap_or_else(|| {
                format!(
                    "checked integer `{tag}` in `{func_name}` at bb{bi}:i{ii} can overflow/trap"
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
        if inductive_headers.contains(&bi) {
            *visited_paths += 1;
            return;
        }
        if depth > max_depth || *visited_paths >= max_paths {
            *truncated = true;
            return;
        }

        let mut next_inductive = inductive_headers;
        if let Some((counter, modified)) = detect_counting_loop_at_header(func, bi)
            && env.local_expr.get(&counter).map(String::as_str) == Some("0")
        {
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
                if env.is_int_place(dest) {
                    let int_ty = env.int_ty_for_place(dest);
                    let (min_b, max_b) = env.int_bounds_for_place(dest);
                    match rvalue {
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
                            let l_smt = env.operand_smt(lhs);
                            let r_smt = env.operand_smt(rhs);
                            let is_signed = int_ty.is_none_or(IntTy::signed);
                            let width = int_ty.map_or(64, |t| t.bits(64));
                            let (obligation_expr, logic) = match op {
                                BinOp::Add => (
                                    format!(
                                        "(and (<= {min_b} (+ {l_smt} {r_smt})) (<= (+ {l_smt} {r_smt}) {max_b}))"
                                    ),
                                    "QF_LIA",
                                ),
                                BinOp::Sub => (
                                    format!(
                                        "(and (<= {min_b} (- {l_smt} {r_smt})) (<= (- {l_smt} {r_smt}) {max_b}))"
                                    ),
                                    "QF_LIA",
                                ),
                                BinOp::Mul => (
                                    format!(
                                        "(and (<= {min_b} (* {l_smt} {r_smt})) (<= (* {l_smt} {r_smt}) {max_b}))"
                                    ),
                                    "QF_NIA",
                                ),
                                BinOp::Div => {
                                    // `zil-interp/src/arith.rs`: DivideByZero on `r == 0`, AND
                                    // Overflow Trap on signed `MIN / -1`!
                                    let expr = if is_signed {
                                        format!(
                                            "(and (not (= {r_smt} 0)) (not (and (= {l_smt} {min_b}) (= {r_smt} (- 1)))))"
                                        )
                                    } else {
                                        format!("(not (= {r_smt} 0))")
                                    };
                                    (expr, "QF_LIA")
                                }
                                BinOp::Rem => (format!("(not (= {r_smt} 0))"), "QF_LIA"),
                                BinOp::Shl | BinOp::Shr => (
                                    format!("(and (<= 0 {r_smt}) (< {r_smt} {width}))"),
                                    "QF_LIA",
                                ),
                                _ => unreachable!(),
                            };
                            check_trap_vc(
                                &func.name,
                                bi,
                                ii,
                                &format!("{op:?}"),
                                logic,
                                obligation_expr,
                                &env,
                                &hyps,
                                failed_sites,
                                passed_sites,
                                opts,
                                ledger,
                                auto_proof_lines,
                            );
                        }
                        Rvalue::Unary {
                            op: UnOp::Neg,
                            operand,
                        } if int_ty.is_none_or(IntTy::signed) => {
                            let x_smt = env.operand_smt(operand);
                            check_trap_vc(
                                &func.name,
                                bi,
                                ii,
                                "Neg",
                                "QF_LIA",
                                format!("(not (= {x_smt} {min_b}))"),
                                &env,
                                &hyps,
                                failed_sites,
                                passed_sites,
                                opts,
                                ledger,
                                auto_proof_lines,
                            );
                        }
                        Rvalue::Convert { operand, .. } => {
                            let src_ty = env.int_ty_for_operand(operand);
                            if src_ty != int_ty && src_ty.is_some() {
                                let x_smt = env.operand_smt(operand);
                                check_trap_vc(
                                    &func.name,
                                    bi,
                                    ii,
                                    "Convert",
                                    "QF_LIA",
                                    format!("(and (<= {min_b} {x_smt}) (<= {x_smt} {max_b}))"),
                                    &env,
                                    &hyps,
                                    failed_sites,
                                    passed_sites,
                                    opts,
                                    ledger,
                                    auto_proof_lines,
                                );
                            }
                        }
                        _ => {}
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
                            IntrinsicOp::VecLen
                                | IntrinsicOp::VecCapacity
                                | IntrinsicOp::VecIntoIterLen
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

    failed_sites.is_empty() && !truncated
}

// ---- Generic Function `#spec` Verifier (Scalar + Struct + Vec + Copy Loops) -

/// Computes the set of fields of parameter `0` (`self`) written by `callee` (transitively
/// up to depth 3), or `None` if `callee` can write arbitrary fields.
fn callee_param0_written_fields(
    ir: &IrModule,
    fid: zil_ir::body::FnId,
    depth: usize,
) -> Option<BTreeSet<FieldIdx>> {
    if depth > 3 {
        return None;
    }
    let callee_fn = ir.functions.get(fid.index())?;
    if callee_fn.body.param_count == 0 {
        return Some(BTreeSet::new());
    }
    let self_loc = Local::from_index(0);
    // Track locals that hold `&mut self` or `&mut self.field` ONLY (shared borrows cannot mutate!).
    let mut self_aliases: BTreeSet<Local> = BTreeSet::new();
    let mut field_aliases: BTreeMap<Local, FieldIdx> = BTreeMap::new();
    self_aliases.insert(self_loc);

    let mut written: BTreeSet<FieldIdx> = BTreeSet::new();
    for blk in &callee_fn.body.blocks {
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    // Case 1: initializing a plain local reference (`let r = &mut self` or `&mut self.f`).
                    // Assigning to a local variable NEVER mutates the pointee of `self`!
                    if let Some(dl) = dest.as_local() {
                        match value {
                            Rvalue::Ref {
                                mutability: Mutability::Exclusive,
                                place,
                                ..
                            } => {
                                if let PlaceRoot::Local(base) = place.root
                                    && self_aliases.contains(&base)
                                {
                                    if let Some(fi) = first_field_proj(place) {
                                        field_aliases.insert(dl, fi);
                                    } else {
                                        self_aliases.insert(dl);
                                    }
                                }
                            }
                            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                                if let Some(sl) = p.as_local() {
                                    if self_aliases.contains(&sl) {
                                        self_aliases.insert(dl);
                                    } else if let Some(&fi) = field_aliases.get(&sl) {
                                        field_aliases.insert(dl, fi);
                                    }
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    // Case 2: writing through a projection (`(*self).field = ...` or `*field_ref = ...`).
                    if let PlaceRoot::Local(base) = dest.root {
                        if self_aliases.contains(&base) {
                            let fi = first_field_proj(dest)?;
                            written.insert(fi);
                        } else if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        }
                    }
                }
                InstructionKind::Replace { place, .. } => {
                    if let PlaceRoot::Local(base) = place.root {
                        if self_aliases.contains(&base) {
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
                        } else if self_aliases.contains(&base)
                            && let Some(fi) = first_field_proj(p)
                        {
                            written.insert(fi);
                        }
                    }
                }
                Callee::Direct(sub_fid) => {
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                        && let PlaceRoot::Local(base) = p.root
                    {
                        if self_aliases.contains(&base) {
                            if let Some(fi) = first_field_proj(p) {
                                written.insert(fi);
                            } else {
                                let sub_w = callee_param0_written_fields(ir, *sub_fid, depth + 1)?;
                                written.extend(sub_w);
                            }
                        } else if let Some(&fi) = field_aliases.get(&base) {
                            written.insert(fi);
                        }
                    }
                }
                Callee::Foreign(_) | Callee::DynSlot { .. }
                    if args.iter().any(|a| {
                        matches!(a, Operand::Copy(p) | Operand::Move(p)
                            if matches!(p.root, PlaceRoot::Local(b) if self_aliases.contains(&b) || field_aliases.contains_key(&b)))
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

/// Sound Hoare-logic inductive summary of a straight-line counting loop `while counter < bound`:
/// - `bound_smt`: EXACT SMT expression for the upper bound compared against `counter` (e.g.,
///   `(seq.len batch)` vs `(- (seq.len batch) 1)` — NEVER assumed equal to `src.len()`!);
/// - `counter_step_exact_plus_1`: verified directly from 1-iteration symbolic execution of the
///   actual loop body (`step_env[counter] == (+ k 1)` — immediately catches `i += 1; i += 1;`!);
/// - `pushes`: exact `(dst_slot, Vec<pushed_val_smt>)` observed in 1 iteration;
/// - `extra_field_writes`: EVERY struct field `(base, field_idx)` modified during the iteration
///   outside `pushes` (immediately catches `self.searching = false` inside the loop!).
struct VecCopyLoopSummary {
    exit_bb: usize,
    /// `(dst_target, push_vals_in_one_iter)`
    pushes: BTreeMap<(Local, Option<FieldIdx>), Vec<String>>,
    /// Extra struct field writes `((base, field_idx), idempotent_val_or_none)` inside loop body.
    /// `Some(val)` ONLY when `val` references ZERO symbols from the loop's complete write-set
    /// `W = W_local ∪ W_field ∪ {iter_k_sym}` (provably idempotent across 1..N iterations);
    /// `None` forces conservative havoc (e.g. `self.flag = !self.flag`, `self.count += 1`).
    extra_field_writes: Vec<((Local, FieldIdx), Option<String>)>,
    src_seq_smt: String,
    bound_smt: String,
    counter_step_exact_plus_1: bool,
    iter_k_sym: String,
    loop_modified_locals: BTreeSet<Local>,
}

fn smt_expr_tokens(expr: &str) -> BTreeSet<&str> {
    expr.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|s| !s.is_empty())
        .collect()
}

fn summarize_vec_counting_loop(
    func: &Function,
    hdr: usize,
    env: &SymEnv,
) -> Option<VecCopyLoopSummary> {
    let (counter, modified_locals) = detect_counting_loop_at_header(func, hdr)?;
    if env.local_expr.get(&counter).map(String::as_str) != Some("0") {
        return None;
    }

    // Collect natural loop blocks.
    let mut back_srcs = Vec::new();
    for (bi, blk) in func.body.blocks.iter().enumerate() {
        if bi >= hdr && blk.terminator.edges().iter().any(|(_, t)| t.index() == hdr) {
            back_srcs.push(bi);
        }
    }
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

    // Inspect header chain (`VecLen(src)` -> arithmetic -> `counter < bound` -> `Switch`) to find
    // `src_seq_smt`, exact `bound_smt`, `body_bb`, and `exit_bb`.
    let mut cur = hdr;
    let mut src_seq_smt: Option<String> = None;
    let mut bound_smt: Option<String> = None;
    let mut body_bb: Option<usize> = None;
    let mut exit_bb: Option<usize> = None;
    let mut hdr_env = env.clone();
    let iter_k_sym = format!("__loop_k_{hdr}");
    hdr_env.local_expr.insert(counter, iter_k_sym.clone());

    for _ in 0..6 {
        let blk = func.body.blocks.get(cur)?;
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind {
                if let Rvalue::Binary {
                    op: BinOp::Lt,
                    lhs,
                    rhs,
                } = value
                    && hdr_env.operand_smt(lhs) == iter_k_sym
                {
                    bound_smt = Some(hdr_env.operand_smt(rhs));
                }
                hdr_env.step_assign(dest, value);
            }
        }
        match &blk.terminator {
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::VecLen),
                args,
                dest,
                target,
                ..
            } => {
                if let Some(a0) = args.first()
                    && let Some(seq_expr) = hdr_env.vec_operand_smt(a0)
                {
                    if let Some(dl) = dest.as_local() {
                        hdr_env
                            .local_expr
                            .insert(dl, format!("(seq.len {seq_expr})"));
                    }
                    src_seq_smt = Some(seq_expr);
                }
                cur = target.index();
            }
            Terminator::Switch {
                arms, otherwise, ..
            } => {
                let true_bb = arms
                    .iter()
                    .find(|(v, _)| *v != 0)
                    .map(|(_, b)| b.index())
                    .unwrap_or_else(|| otherwise.index());
                let false_bb = arms
                    .iter()
                    .find(|(v, _)| *v == 0)
                    .map(|(_, b)| b.index())
                    .unwrap_or_else(|| otherwise.index());
                if loop_blocks.contains(&true_bb) && !loop_blocks.contains(&false_bb) {
                    body_bb = Some(true_bb);
                    exit_bb = Some(false_bb);
                }
                break;
            }
            Terminator::Goto { target } => cur = target.index(),
            _ => break,
        }
    }

    let (src_seq_smt, bound_smt, body_start, exit_bb) =
        (src_seq_smt?, bound_smt?, body_bb?, exit_bb?);

    // Symbolically execute ONE straight-line iteration from `body_start` back to `hdr`
    // with `counter = iter_k_sym`. Track exact pushes, exact counter step, AND exact
    // extra struct-field writes!
    let mut iter_env = hdr_env;
    iter_env.local_expr.insert(counter, iter_k_sym.clone());
    let pre_field_expr = iter_env.field_expr.clone();
    let mut pushes: BTreeMap<(Local, Option<FieldIdx>), Vec<String>> = BTreeMap::new();

    let mut bb = body_start;
    let mut seen = BTreeSet::new();
    while bb != hdr {
        if !seen.insert(bb) || !loop_blocks.contains(&bb) {
            return None;
        }
        let blk = func.body.blocks.get(bb)?;
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    iter_env.step_assign(dest, value);
                }
                InstructionKind::Replace { place, .. } => {
                    if let PlaceRoot::Local(base) = place.root {
                        let root = iter_env
                            .ref_alias
                            .get(&base)
                            .map(|(b, _)| *b)
                            .unwrap_or(base);
                        let fi = first_field_proj(place)?;
                        iter_env.havoc_field(root, fi);
                    }
                }
                _ => {}
            }
        }
        match &blk.terminator {
            Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                bb = target.index();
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
                            && let Some(vsmt) = iter_env.vec_operand_smt(a0)
                        {
                            let ismt = iter_env.operand_smt(a1);
                            iter_env
                                .local_expr
                                .insert(dl, format!("(seq.nth {vsmt} {ismt})"));
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecPush) => {
                        if let (Some(a0), Some(a1)) = (args.first(), args.get(1)) {
                            let target_slot = iter_env.resolve_vec_slot(a0)?;
                            let val_smt = iter_env.operand_smt(a1);
                            pushes.entry(target_slot).or_default().push(val_smt);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecLen) => {
                        if let (Some(a0), Some(dl)) = (args.first(), dest.as_local())
                            && let Some(vsmt) = iter_env.vec_operand_smt(a0)
                        {
                            iter_env.local_expr.insert(dl, format!("(seq.len {vsmt})"));
                        }
                    }
                    _ => return None,
                }
                bb = target.index();
            }
            _ => return None,
        }
    }

    // Verify exact counter increment `counter' == (+ __loop_k 1)`!
    let step_expr = iter_env
        .local_expr
        .get(&counter)
        .map(String::as_str)
        .unwrap_or("");
    let counter_step_exact_plus_1 =
        step_expr == format!("(+ {iter_k_sym} 1)") || step_expr == format!("(+ 1 {iter_k_sym})");

    // Compute the complete SMT symbol write-set `W = W_local ∪ W_field ∪ {iter_k_sym}` of this loop!
    // A single-iteration update `f := post_val` is sound for arbitrary non-empty iteration counts
    // `n >= 1` ONLY when `post_val` depends on ZERO symbols in `W` (provably constant/idempotent,
    // e.g. `self.searching = false`). Non-idempotent updates like `self.flag = !self.flag` or
    // `self.count += 1` depend on `self_flag`/`self_count ∈ W` and MUST be conservatively havoced!
    let mut written_smt_syms: BTreeSet<String> = BTreeSet::new();
    written_smt_syms.insert(iter_k_sym.clone());
    for &ml in &modified_locals {
        if let Some(s) = env.local_expr.get(&ml) {
            for tok in smt_expr_tokens(s) {
                written_smt_syms.insert(tok.to_owned());
            }
        }
    }
    for (&(base, fi), post_val) in &iter_env.field_expr {
        if pre_field_expr.get(&(base, fi)) != Some(post_val)
            && let Some(pre_s) = pre_field_expr.get(&(base, fi))
        {
            for tok in smt_expr_tokens(pre_s) {
                written_smt_syms.insert(tok.to_owned());
            }
        }
    }
    for &(base, fi_opt) in pushes.keys() {
        if let Some(fi) = fi_opt
            && let Some(pre_s) = pre_field_expr.get(&(base, fi))
        {
            for tok in smt_expr_tokens(pre_s) {
                written_smt_syms.insert(tok.to_owned());
            }
        }
    }

    // Record EVERY struct field mutated during the iteration (excluding Vec slots already in `pushes`).
    let mut extra_field_writes = Vec::new();
    for (&(base, fi), post_val) in &iter_env.field_expr {
        if pushes.contains_key(&(base, Some(fi))) {
            continue;
        }
        if pre_field_expr.get(&(base, fi)) != Some(post_val) {
            let depends_on_write_set = smt_expr_tokens(post_val)
                .iter()
                .any(|tok| written_smt_syms.contains(*tok));
            if depends_on_write_set {
                extra_field_writes.push(((base, fi), None));
            } else {
                extra_field_writes.push(((base, fi), Some(post_val.clone())));
            }
        }
    }

    Some(VecCopyLoopSummary {
        exit_bb,
        pushes,
        extra_field_writes,
        src_seq_smt,
        bound_smt,
        counter_step_exact_plus_1,
        iter_k_sym,
        loop_modified_locals: modified_locals,
    })
}

#[allow(clippy::too_many_arguments)]
fn verify_function_spec_body_ir(
    func: &Function,
    ir: &IrModule,
    spec_target: &str,
    requires: &[FormalExpr],
    ensures: &[FormalExpr],
    opts: &VerifyOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) {
    let entry_env = SymEnv::from_function(func, ir);
    let mut paths: Vec<(SymEnv, Vec<String>, String)> = Vec::new();
    let max_depth = if opts.level == VerificationLevel::Bounded {
        opts.bounded_steps.clamp(8, 32)
    } else {
        func.body.blocks.len().saturating_mul(2).max(64)
    };
    let mut truncated = false;

    collect_symbolic_return_paths(
        func,
        ir,
        0,
        entry_env.clone(),
        Vec::new(),
        0,
        max_depth,
        &mut paths,
        &mut truncated,
    );

    if paths.is_empty() {
        for ei in 0..ensures.len() {
            ledger.record_obligation(
                format!("spec_clause::{spec_target}::ensures_{ei}"),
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
        }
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

    let ret_sort = smt_sort_for_ir_ty(&ir.tys, func.sig.result);
    let mut ensures_all_paths_ok = vec![true; ensures.len()];
    let mut ensures_any_unknown = vec![false; ensures.len()];

    for (pi, (env, path_hyps, ret_smt)) in paths.iter().enumerate() {
        let mut work_env = env.clone();
        work_env
            .declared
            .insert("result".to_owned(), ret_sort.to_owned());
        // Include entry-snapshot declarations for `old(...)`.
        for (k, s) in &entry_env.declared {
            work_env
                .declared
                .entry(k.clone())
                .or_insert_with(|| s.clone());
        }

        let mut hyps = work_env.type_domain_hyps();
        for req in requires {
            if let Some(r_smt) =
                encode_formal_in_env(req, &entry_env, &entry_env, ir, &mut work_env)
            {
                hyps.push(r_smt);
            } else if let Ok(r_smt) = try_encode_formal_expr_smt(req) {
                hyps.push(r_smt);
            }
        }
        hyps.extend(path_hyps.iter().cloned());
        hyps.push(format!("(= result {ret_smt})"));

        for (ei, ens) in ensures.iter().enumerate() {
            let Some(concl) = encode_formal_in_env(ens, env, &entry_env, ir, &mut work_env) else {
                ensures_all_paths_ok[ei] = false;
                ledger.record_obligation(
                    format!("spec_clause::{spec_target}::ensures_{ei}"),
                    opts.level.as_str(),
                    ObligationStatus::Unsupported,
                    format!(
                        "postcondition #{ei} of `{}` uses expression construct not supported by Body-IR verifier",
                        func.name
                    ),
                    None,
                );
                continue;
            };
            let decls = work_env.declarations();
            let uses_seq = concl.contains("seq.")
                || hyps.iter().any(|h| h.contains("seq."))
                || decls.iter().any(|d| d.contains("(Seq "));
            let uses_mul_or_div = concl.contains("(div ")
                || concl.contains("(mod ")
                || hyps
                    .iter()
                    .any(|h| h.contains("(div ") || h.contains("(mod "));
            let logic = if uses_seq {
                "QF_SLIA"
            } else if uses_mul_or_div {
                "QF_NIA"
            } else {
                "QF_LIA"
            };
            let vc = SmtVc {
                name: format!("spec::{}::path{pi}_ensures{ei}", func.name),
                logic: logic.to_owned(),
                declarations: decls,
                hypotheses: hyps.clone(),
                conclusion: concl,
                allow_vacuous: true, // unreachable paths under `requires` are vacuous (valid)
            };
            *auto_proof_lines += 2;
            let res = check_vc(&vc, opts.solver, opts.strict);
            if res.is_proved(opts.strict) {
                record_vc_success(opts, &vc.name, &res, ledger, auto_proof_lines);
            } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                ensures_all_paths_ok[ei] = false;
                ensures_any_unknown[ei] = true;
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
                ensures_all_paths_ok[ei] = false;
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

    // Update the pre-registered `spec_clause::<spec_target>::ensures_{ei}` obligations!
    for ei in 0..ensures.len() {
        let ob = format!("spec_clause::{spec_target}::ensures_{ei}");
        if ensures_all_paths_ok[ei] && !truncated {
            let status = if opts.level == VerificationLevel::Bounded {
                ObligationStatus::BoundedOnly
            } else if opts.strict {
                ObligationStatus::ProvedAlethe
            } else {
                ObligationStatus::ProvedSmtTrusted
            };
            ledger.resolve_preregistered(
                &ob,
                opts.level.as_str(),
                status,
                format!(
                    "postcondition #{ei} of `{}` proved across {} CFG path(s)",
                    func.name,
                    paths.len()
                ),
            );
        } else if ensures_any_unknown[ei] {
            ledger.record_obligation(
                ob,
                opts.level.as_str(),
                ObligationStatus::Unknown,
                format!("postcondition #{ei} of `{}` returned unknown", func.name),
                None,
            );
        } else if !truncated {
            ledger.record_obligation(
                ob,
                opts.level.as_str(),
                ObligationStatus::Failed,
                format!("postcondition #{ei} of `{}` failed", func.name),
                None,
            );
        }
    }
}

/// Evaluates a pure single-return `with sync` helper method (such as `self.is_gen_active(gen)`)
/// directly from its Body IR into an SMT expression bound to `recv_loc`'s fields in `env`,
/// resolving the callee strictly by the receiver's compiler-resolved `AdtId`!
fn inline_pure_method_smt(
    ir: &IrModule,
    method_name: &str,
    recv_local: Local,
    arg_smts: &[String],
    state_env: &SymEnv,
    decl_env: &mut SymEnv,
) -> Option<String> {
    let recv_adt = state_env.local_adt.get(&recv_local).copied();
    let candidates: Vec<&Function> = ir
        .functions
        .iter()
        .filter(|f| {
            if f.body.param_count as usize != 1 + arg_smts.len() {
                return false;
            }
            if split_path_segments(&f.name).last().copied() != Some(method_name) {
                return false;
            }
            if let Some(expected_adt) = recv_adt {
                let param0_adt = f
                    .body
                    .locals
                    .first()
                    .and_then(|l| peel_adt_id(&ir.tys, l.ty));
                param0_adt == Some(expected_adt)
            } else {
                true
            }
        })
        .collect();
    if candidates.len() != 1 {
        return None;
    }
    let callee = candidates[0];
    // Only inline acyclic, pure single-receiver helpers (no loops, no mutations to self).
    let mut sub_env = SymEnv::from_function(callee, ir);
    // Bind callee param 0 (`self`) fields to caller's `recv_local` fields in `state_env`!
    let callee_self = Local::from_index(0);
    for ((l, fi), sym) in &state_env.field_expr {
        if *l == recv_local {
            sub_env.field_expr.insert((callee_self, *fi), sym.clone());
        }
    }
    for (idx, asmt) in arg_smts.iter().enumerate() {
        sub_env
            .local_expr
            .insert(Local::from_index(idx + 1), asmt.clone());
    }
    // Symbolically collect paths of `callee` (must be tiny acyclic pure helper, depth <= 16).
    let mut sub_paths = Vec::new();
    let mut sub_trunc = false;
    collect_symbolic_return_paths(
        callee,
        ir,
        0,
        sub_env,
        Vec::new(),
        0,
        16,
        &mut sub_paths,
        &mut sub_trunc,
    );
    if sub_trunc || sub_paths.is_empty() || sub_paths.len() > 8 {
        return None;
    }
    for (k, s) in &state_env.declared {
        decl_env
            .declared
            .entry(k.clone())
            .or_insert_with(|| s.clone());
    }
    // Combine path conditions into nested `(ite cond_i ret_i ...)` expression.
    if sub_paths.len() == 1 {
        return Some(sub_paths[0].2.clone());
    }
    let mut acc = sub_paths.last()?.2.clone();
    for (_, phyps, ret) in sub_paths[..sub_paths.len() - 1].iter().rev() {
        let cond = if phyps.is_empty() {
            "true".to_owned()
        } else if phyps.len() == 1 {
            phyps[0].clone()
        } else {
            format!("(and {})", phyps.join(" "))
        };
        acc = format!("(ite {cond} {ret} {acc})");
    }
    Some(acc)
}

/// Compiles a `FormalExpr` directly to SMT-LIB2 against real Body-IR `cur_env` and
/// `old_env` (for `old(...)`), supporting struct fields, `Vec.seq()`, pure helper inlining,
/// and exact ZIL truncating division/remainder.
fn encode_formal_in_env(
    expr: &FormalExpr,
    cur_env: &SymEnv,
    old_env: &SymEnv,
    ir: &IrModule,
    decl_env: &mut SymEnv,
) -> Option<String> {
    fn go(
        e: &FormalExpr,
        env: &SymEnv,
        old_env: &SymEnv,
        ir: &IrModule,
        decl_env: &mut SymEnv,
    ) -> Option<String> {
        match e {
            FormalExpr::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
            FormalExpr::Int(v) => Some(if *v < 0 {
                format!("(- {})", v.unsigned_abs())
            } else {
                v.to_string()
            }),
            FormalExpr::Str(s) => Some(format!("\"{}\"", s.replace('"', "\"\""))),
            FormalExpr::EmptySeq => Some("(as seq.empty (Seq Int))".to_owned()),
            FormalExpr::ListLit(xs) => {
                if xs.is_empty() {
                    Some("(as seq.empty (Seq Int))".to_owned())
                } else if xs.len() == 1 {
                    Some(format!(
                        "(seq.unit {})",
                        go(&xs[0], env, old_env, ir, decl_env)?
                    ))
                } else {
                    let mut parts = Vec::new();
                    for x in xs {
                        parts.push(format!("(seq.unit {})", go(x, env, old_env, ir, decl_env)?));
                    }
                    Some(format!("(seq.++ {})", parts.join(" ")))
                }
            }
            FormalExpr::Ident(id) => {
                if id == "result" {
                    return Some("result".to_owned());
                }
                if let Some(&loc) = env.name_to_local.get(id)
                    && let Some(sym) = env.local_expr.get(&loc)
                {
                    return Some(sym.clone());
                }
                decl_env
                    .declared
                    .entry(id.clone())
                    .or_insert_with(|| "Int".to_owned());
                Some(id.clone())
            }
            FormalExpr::Old(inner) => go(inner, old_env, old_env, ir, decl_env),
            FormalExpr::Deref(inner) => go(inner, env, old_env, ir, decl_env),
            FormalExpr::Field { base, name } => {
                if let FormalExpr::Ident(bname) = base.as_ref()
                    && let Some(&bloc) = env.name_to_local.get(bname)
                    && let Some(&fi) = env.adt_field_names.get(&(bloc, name.clone()))
                    && let Some(val) = env.field_expr.get(&(bloc, fi))
                {
                    return Some(val.clone());
                }
                let b = go(base, env, old_env, ir, decl_env)?;
                let sym = format!("{b}_{name}");
                decl_env
                    .declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Some(sym)
            }
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => match method.as_str() {
                "seq" | "view" if args.is_empty() => go(receiver, env, old_env, ir, decl_env),
                "len" if args.is_empty() => {
                    let r = go(receiver, env, old_env, ir, decl_env)?;
                    Some(format!("(seq.len {r})"))
                }
                "is_prefix_of" if args.len() == 1 => {
                    let r = go(receiver, env, old_env, ir, decl_env)?;
                    let a0 = go(&args[0], env, old_env, ir, decl_env)?;
                    Some(format!("(seq.prefixof {r} {a0})"))
                }
                _ => {
                    // Try generic pure `with sync` helper inlining from Body IR!
                    if let FormalExpr::Ident(rname) = receiver.as_ref()
                        && let Some(&rloc) = env.name_to_local.get(rname)
                    {
                        let mut arg_smts = Vec::new();
                        for a in args {
                            arg_smts.push(go(a, env, old_env, ir, decl_env)?);
                        }
                        if let Some(inlined) =
                            inline_pure_method_smt(ir, method, rloc, &arg_smts, env, decl_env)
                        {
                            return Some(inlined);
                        }
                    }
                    None
                }
            },
            FormalExpr::Unary { op, expr } => {
                let inner = go(expr, env, old_env, ir, decl_env)?;
                Some(match op {
                    FormalUnOp::Not => format!("(not {inner})"),
                    FormalUnOp::Neg => format!("(- {inner})"),
                })
            }
            FormalExpr::Binary { op, lhs, rhs } => {
                let l = go(lhs, env, old_env, ir, decl_env)?;
                let r = go(rhs, env, old_env, ir, decl_env)?;
                Some(match op {
                    FormalBinOp::Add => format!("(+ {l} {r})"),
                    FormalBinOp::Sub => format!("(- {l} {r})"),
                    FormalBinOp::Mul => format!("(* {l} {r})"),
                    FormalBinOp::Div => smt_trunc_div(&l, &r),
                    FormalBinOp::Mod => smt_trunc_rem(&l, &r),
                    FormalBinOp::Concat => format!("(seq.++ {l} {r})"),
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
                })
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => Some(format!(
                "(ite {} {} {})",
                go(cond, env, old_env, ir, decl_env)?,
                go(then_br, env, old_env, ir, decl_env)?,
                go(else_br, env, old_env, ir, decl_env)?
            )),
            FormalExpr::Index { base, index } => Some(format!(
                "(seq.nth {} {})",
                go(base, env, old_env, ir, decl_env)?,
                go(index, env, old_env, ir, decl_env)?
            )),
            FormalExpr::Slice { base, start, end } => {
                let b = go(base, env, old_env, ir, decl_env)?;
                let s = match start {
                    Some(st) => go(st, env, old_env, ir, decl_env)?,
                    None => "0".to_owned(),
                };
                let len = match end {
                    Some(en) => format!("(- {} {s})", go(en, env, old_env, ir, decl_env)?),
                    None => format!("(- (seq.len {b}) {s})"),
                };
                Some(format!("(seq.extract {b} {s} {len})"))
            }
            FormalExpr::Call { callee, args } => {
                if args.is_empty() {
                    Some(callee.clone())
                } else {
                    let mut rendered = Vec::new();
                    for a in args {
                        rendered.push(go(a, env, old_env, ir, decl_env)?);
                    }
                    Some(format!("({callee} {})", rendered.join(" ")))
                }
            }
            FormalExpr::Quant {
                kind,
                var,
                ty,
                body,
            } => {
                let q = match kind {
                    zil_syntax::formal::FormalQuant::Forall => "forall",
                    zil_syntax::formal::FormalQuant::Exists => "exists",
                };
                let sort = if ty == "bool" {
                    "Bool"
                } else if ty.starts_with("Seq<") {
                    "(Seq Int)"
                } else {
                    "Int"
                };
                let b = go(body, env, old_env, ir, decl_env)?;
                Some(format!("({q} (({var} {sort})) {b})"))
            }
            FormalExpr::Final(_) | FormalExpr::Contribution(_) | FormalExpr::Lambda { .. } => None,
        }
    }
    go(expr, cur_env, old_env, ir, decl_env)
}

#[allow(clippy::too_many_arguments)]
fn collect_symbolic_return_paths(
    func: &Function,
    ir: &IrModule,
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
    if depth >= max_depth || out.len() >= 32 {
        *truncated = true;
        return;
    }

    // Sound Hoare-logic inductive counting-loop summarization:
    // Splits cleanly on 0-iteration (`bound <= 0`) vs >=1-iteration (`bound > 0`),
    // verifying exact step (`k' == k + 1`), exact upper bound (`bound == len(src)` vs prefix),
    // and exact loop write-set (never silently preserving extra mutated fields like `self.searching = false`!).
    if let Some(summary) = summarize_vec_counting_loop(func, block_idx, &env) {
        let len_src = format!("(seq.len {})", summary.src_seq_smt);
        let bound_is_full_len = summary.bound_smt == len_src;

        // Branch A: 0 iterations (`bound <= 0`): all pre-loop fields & Vecs unchanged!
        {
            let mut hyps0 = hyps.clone();
            hyps0.push(format!("(<= {} 0)", summary.bound_smt));
            if bound_is_full_len {
                // `len(src) <= 0` => `src == seq.empty` (helps Alethe close `dst ++ [] == dst` cleanly).
                hyps0.push(format!(
                    "(= {} (as seq.empty (Seq Int)))",
                    summary.src_seq_smt
                ));
            }
            collect_symbolic_return_paths(
                func,
                ir,
                summary.exit_bb,
                env.clone(),
                hyps0,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }

        // Branch B: >= 1 iterations (`bound > 0`): apply verified inductive postcondition + extra writes!
        {
            let mut env1 = env;
            let mut hyps1 = hyps;
            hyps1.push(format!("(> {} 0)", summary.bound_smt));
            for ml in summary.loop_modified_locals {
                env1.fresh_sym_for_local(ml);
            }
            let expected_elem = format!("(seq.nth {} {})", summary.src_seq_smt, summary.iter_k_sym);
            for (slot, push_vals) in summary.pushes {
                let old_dst = env1
                    .read_vec_slot(slot)
                    .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());
                if summary.counter_step_exact_plus_1
                    && push_vals.len() == 1
                    && push_vals[0] == expected_elem
                {
                    if bound_is_full_len {
                        // Exact Hoare inductive invariant:
                        // Init: `i = 0, dst = dst_pre ++ src[0..0]`
                        // Step: `i' = i + 1, dst' = dst ++ [src[i]] = dst_pre ++ src[0..i+1]`
                        // Exit (`i = len(src)`): `dst = dst_pre ++ src`!
                        let new_dst = format!("(seq.++ {old_dst} {})", summary.src_seq_smt);
                        env1.write_vec_slot(slot, new_dst);
                    } else {
                        // Exact prefix copy (`0 <= i <= bound`, e.g. `while i < batch.len() - 1`!):
                        // Exit (`i = bound`): `len(dst') == len(dst_pre) + bound` (refutes full copy!).
                        let fresh_dst = env1.fresh_seq_sym("loop_prefix_dst");
                        hyps1.push(format!(
                            "(= (seq.len {fresh_dst}) (+ (seq.len {old_dst}) {}))",
                            summary.bound_smt
                        ));
                        env1.write_vec_slot(slot, fresh_dst);
                    }
                } else {
                    // Non-1-step stride (`i += 1; i += 1;`), multi-push (`m >= 2`), or wrong element (`push(0)`):
                    // NEVER claim `dst' == dst_pre ++ src`!
                    let fresh_dst = env1.fresh_seq_sym("loop_dst");
                    if summary.counter_step_exact_plus_1 {
                        let m = push_vals.len();
                        let added_len = if m == 1 {
                            summary.bound_smt.clone()
                        } else {
                            format!("(* {m} {})", summary.bound_smt)
                        };
                        hyps1.push(format!(
                            "(= (seq.len {fresh_dst}) (+ (seq.len {old_dst}) {added_len}))"
                        ));
                        if m == 1 && !push_vals[0].contains(&summary.iter_k_sym) {
                            hyps1.push(format!(
                                "(= (seq.nth {fresh_dst} (seq.len {old_dst})) {})",
                                push_vals[0]
                            ));
                        }
                    }
                    env1.write_vec_slot(slot, fresh_dst);
                }
            }
            // Apply EVERY extra struct field written during the loop body:
            // keep only provably idempotent loop-invariant values; conservatively havoc all others!
            for ((base, fi), idempotent_val) in summary.extra_field_writes {
                match idempotent_val {
                    Some(post_val) => {
                        env1.field_expr.insert((base, fi), post_val);
                    }
                    None => {
                        env1.havoc_field(base, fi);
                    }
                }
            }
            collect_symbolic_return_paths(
                func,
                ir,
                summary.exit_bb,
                env1,
                hyps1,
                depth + 1,
                max_depth,
                out,
                truncated,
            );
        }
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
            if matches!(rvalue, Rvalue::Len(_))
                && let Some(l) = dest.as_local()
                && let Some(sym) = env.local_expr.get(&l)
            {
                hyps.push(format!("(>= {sym} 0)"));
            }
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
                ir,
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
                    ir,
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
                ir,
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
                ir,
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
            args,
            dest,
            target,
            ..
        } => {
            match callee {
                Callee::Intrinsic(IntrinsicOp::VecNew) => {
                    if let Some(l) = dest.as_local() {
                        env.local_expr
                            .insert(l, "(as seq.empty (Seq Int))".to_owned());
                    }
                }
                Callee::Intrinsic(IntrinsicOp::VecLen) => {
                    if let Some(l) = dest.as_local() {
                        if let Some(a0) = args.first()
                            && let Some(vsmt) = env.vec_operand_smt(a0)
                        {
                            env.local_expr.insert(l, format!("(seq.len {vsmt})"));
                        } else {
                            let sym = env.fresh_sym_for_local(l);
                            hyps.push(format!("(>= {sym} 0)"));
                        }
                    }
                }
                Callee::Intrinsic(IntrinsicOp::VecPush) => {
                    if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                        && let Some(slot) = env.resolve_vec_slot(a0)
                    {
                        let old_v = env
                            .read_vec_slot(slot)
                            .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());
                        let elem = env.operand_smt(a1);
                        env.write_vec_slot(slot, format!("(seq.++ {old_v} (seq.unit {elem}))"));
                    }
                }
                Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                    if let (Some(a0), Some(a1), Some(l)) =
                        (args.first(), args.get(1), dest.as_local())
                    {
                        if let Some(vsmt) = env.vec_operand_smt(a0) {
                            let idx = env.operand_smt(a1);
                            env.local_expr.insert(l, format!("(seq.nth {vsmt} {idx})"));
                        } else {
                            env.fresh_sym_for_local(l);
                        }
                    }
                }
                Callee::Intrinsic(IntrinsicOp::VecCapacity | IntrinsicOp::VecIntoIterLen) => {
                    if let Some(l) = dest.as_local() {
                        let sym = env.fresh_sym_for_local(l);
                        hyps.push(format!("(>= {sym} 0)"));
                    }
                }
                Callee::Direct(fid) => {
                    // Sound field-frame havoc: if `args[0]` is a struct local/ref, havoc ONLY
                    // the fields that `fid` can write (or all fields if write-set is unknown).
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                        && let Some(base) = env.resolve_struct_base(p)
                    {
                        match callee_param0_written_fields(ir, *fid, 0) {
                            Some(wfields) => {
                                for fi in wfields {
                                    env.havoc_field(base, fi);
                                }
                            }
                            None => env.havoc_all_fields_of(base),
                        }
                    }
                    if let Some(l) = dest.as_local() {
                        env.fresh_sym_for_local(l);
                    }
                }
                _ => {
                    if let Some(l) = dest.as_local() {
                        env.fresh_sym_for_local(l);
                    }
                }
            }
            collect_symbolic_return_paths(
                func,
                ir,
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

// ---- Symbolic SSA Environment for Body IR (Scalar + Struct + Vec) -----------

fn is_vec_ty(tys: &TyTable, mut ty: TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. })) => return true,
            _ => return false,
        }
    }
    false
}

fn smt_sort_for_ir_ty(tys: &TyTable, ty: TyId) -> &'static str {
    if is_vec_ty(tys, ty) {
        "(Seq Int)"
    } else if matches!(tys.get(ty), Some(TyKind::Bool)) {
        "Bool"
    } else {
        "Int"
    }
}

fn first_field_proj(p: &Place) -> Option<FieldIdx> {
    for proj in &p.projections {
        if let Projection::Field(fr) = proj {
            return Some(fr.field);
        }
    }
    None
}

pub(crate) fn peel_adt_id(tys: &TyTable, mut ty: TyId) -> Option<zil_ir::body::AdtId> {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Adt { adt, .. }) => return Some(*adt),
            _ => return None,
        }
    }
    None
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SymEnv {
    pub(crate) local_expr: BTreeMap<Local, String>,
    pub(crate) local_is_bool: BTreeSet<Local>,
    pub(crate) local_is_int: BTreeSet<Local>,
    pub(crate) local_is_seq: BTreeSet<Local>,
    pub(crate) local_int_ty: BTreeMap<Local, IntTy>,
    pub(crate) local_adt: BTreeMap<Local, zil_ir::body::AdtId>,
    pub(crate) local_bounds: BTreeMap<Local, (String, String)>,
    pub(crate) sym_bounds: BTreeMap<String, (String, String)>,
    pub(crate) field_expr: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_sort: BTreeMap<(Local, FieldIdx), String>,
    pub(crate) field_bounds: BTreeMap<(Local, FieldIdx), (String, String)>,
    pub(crate) adt_field_names: BTreeMap<(Local, String), FieldIdx>,
    pub(crate) name_to_local: BTreeMap<String, Local>,
    pub(crate) ref_alias: BTreeMap<Local, (Local, Option<FieldIdx>)>,
    pub(crate) len_cache: BTreeMap<Local, String>,
    pub(crate) declared: BTreeMap<String, String>,
    pub(crate) counter: u32,
}

impl SymEnv {
    pub(crate) fn from_function(func: &Function, ir: &IrModule) -> Self {
        let tys = &ir.tys;
        let mut env = Self::default();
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
            if let Some(name) = &decl.name {
                env.name_to_local.entry(name.clone()).or_insert(loc);
            }
            if is_vec_ty(tys, decl.ty) {
                env.local_is_seq.insert(loc);
                env.declared.insert(sym.clone(), "(Seq Int)".to_owned());
                env.local_expr.insert(loc, sym);
            } else {
                match tys.get(decl.ty) {
                    Some(TyKind::Bool) => {
                        env.local_is_bool.insert(loc);
                        env.declared.insert(sym.clone(), "Bool".to_owned());
                        env.local_expr.insert(loc, sym);
                    }
                    Some(TyKind::Int(ity)) => {
                        let bounds = int_ty_bounds(*ity);
                        env.local_is_int.insert(loc);
                        env.local_int_ty.insert(loc, *ity);
                        env.local_bounds.insert(loc, bounds.clone());
                        env.sym_bounds.insert(sym.clone(), bounds);
                        env.declared.insert(sym.clone(), "Int".to_owned());
                        env.local_expr.insert(loc, sym);
                    }
                    _ => {
                        env.declared.insert(sym.clone(), "Int".to_owned());
                        env.local_expr.insert(loc, sym.clone());
                        // If local (or its pointee) is a struct ADT, initialize symbolic fields!
                        env.init_adt_fields(loc, &sym, decl.ty, tys);
                    }
                }
            }
        }
        env
    }

    fn init_adt_fields(&mut self, loc: Local, base_sym: &str, ty: TyId, tys: &TyTable) {
        let Some(adt_id) = peel_adt_id(tys, ty) else {
            return;
        };
        self.local_adt.insert(loc, adt_id);
        let adt = tys.adt(adt_id);
        if let Some(v) = adt.variants.first() {
            for (fi, f) in v.fields.iter().enumerate() {
                let fidx = FieldIdx(fi as u32);
                let fsym = format!("{base_sym}_{}", f.name);
                let sort = smt_sort_for_ir_ty(tys, f.ty).to_owned();
                self.adt_field_names.insert((loc, f.name.clone()), fidx);
                self.field_sort.insert((loc, fidx), sort.clone());
                self.field_expr.insert((loc, fidx), fsym.clone());
                self.declared.insert(fsym.clone(), sort);
                if let Some(TyKind::Int(ity)) = tys.get(f.ty) {
                    let b = int_ty_bounds(*ity);
                    self.field_bounds.insert((loc, fidx), b.clone());
                    self.sym_bounds.insert(fsym, b);
                }
            }
        }
    }

    pub(crate) fn fresh_sym_for_local(&mut self, l: Local) -> String {
        self.counter += 1;
        let sym = format!("v_{}_{}", l.0, self.counter);
        let sort = if self.local_is_seq.contains(&l) {
            "(Seq Int)"
        } else if self.local_is_bool.contains(&l) {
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

    pub(crate) fn fresh_seq_sym(&mut self, prefix: &str) -> String {
        self.counter += 1;
        let sym = format!("{prefix}_{}", self.counter);
        self.declared.insert(sym.clone(), "(Seq Int)".to_owned());
        sym
    }

    pub(crate) fn havoc_field(&mut self, base: Local, fi: FieldIdx) {
        self.counter += 1;
        let sym = format!("f_{}_{}_{}", base.0, fi.0, self.counter);
        let sort = self
            .field_sort
            .get(&(base, fi))
            .cloned()
            .unwrap_or_else(|| "Int".to_owned());
        self.declared.insert(sym.clone(), sort);
        if let Some(b) = self.field_bounds.get(&(base, fi)).cloned() {
            self.sym_bounds.insert(sym.clone(), b);
        }
        self.field_expr.insert((base, fi), sym);
    }

    fn havoc_all_fields_of(&mut self, base: Local) {
        let keys: Vec<FieldIdx> = self
            .field_expr
            .keys()
            .filter_map(|(b, fi)| (*b == base).then_some(*fi))
            .collect();
        for fi in keys {
            self.havoc_field(base, fi);
        }
    }

    fn resolve_struct_base(&self, p: &Place) -> Option<Local> {
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(&(orig, None)) = self.ref_alias.get(&base) {
            return Some(orig);
        }
        Some(base)
    }

    pub(crate) fn resolve_vec_slot(&self, op: &Operand) -> Option<(Local, Option<FieldIdx>)> {
        let (Operand::Copy(p) | Operand::Move(p)) = op else {
            return None;
        };
        let PlaceRoot::Local(base) = p.root else {
            return None;
        };
        if let Some(fi) = first_field_proj(p) {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            return Some((root, Some(fi)));
        }
        if let Some(&aliased) = self.ref_alias.get(&base) {
            return Some(aliased);
        }
        if self.local_is_seq.contains(&base) {
            return Some((base, None));
        }
        None
    }

    fn read_vec_slot(&self, slot: (Local, Option<FieldIdx>)) -> Option<String> {
        match slot {
            (base, Some(fi)) => self.field_expr.get(&(base, fi)).cloned(),
            (base, None) => self.local_expr.get(&base).cloned(),
        }
    }

    fn write_vec_slot(&mut self, slot: (Local, Option<FieldIdx>), val: String) {
        match slot {
            (base, Some(fi)) => {
                self.field_expr.insert((base, fi), val);
            }
            (base, None) => {
                self.local_expr.insert(base, val);
            }
        }
    }

    fn vec_operand_smt(&self, op: &Operand) -> Option<String> {
        let slot = self.resolve_vec_slot(op)?;
        self.read_vec_slot(slot)
    }

    pub(crate) fn declarations(&self) -> Vec<String> {
        self.declared
            .iter()
            .map(|(n, s)| format!("(declare-const {n} {s})"))
            .collect()
    }

    pub(crate) fn type_domain_hyps(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (sym, (lo, hi)) in &self.sym_bounds {
            out.push(format!("(and (<= {lo} {sym}) (<= {sym} {hi}))"));
        }
        out
    }

    fn is_int_place(&self, p: &Place) -> bool {
        p.as_local().is_some_and(|l| self.local_is_int.contains(&l))
    }

    fn int_ty_for_place(&self, p: &Place) -> Option<IntTy> {
        p.as_local()
            .and_then(|l| self.local_int_ty.get(&l).copied())
    }

    fn int_ty_for_operand(&self, op: &Operand) -> Option<IntTy> {
        match op {
            Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
            Operand::Copy(p) | Operand::Move(p) => self.int_ty_for_place(p),
            _ => None,
        }
    }

    pub(crate) fn is_bool_operand(&self, op: &Operand) -> bool {
        match op {
            Operand::Const(ConstValue::Bool(_)) => true,
            Operand::Copy(p) | Operand::Move(p) => {
                if let Some(l) = p.as_local() {
                    return self.local_is_bool.contains(&l);
                }
                if let PlaceRoot::Local(base) = p.root
                    && let Some(fi) = first_field_proj(p)
                {
                    let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                    return self.field_sort.get(&(root, fi)).map(String::as_str) == Some("Bool");
                }
                false
            }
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

    pub(crate) fn operand_smt(&self, op: &Operand) -> String {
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
                if let PlaceRoot::Local(base) = p.root {
                    if let Some(fi) = first_field_proj(p) {
                        let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                        if let Some(fval) = self.field_expr.get(&(root, fi)) {
                            return fval.clone();
                        }
                    }
                    if let Some(expr) = self.local_expr.get(&base) {
                        return expr.clone();
                    }
                    return format!("l_{}", base.0);
                }
                "0".to_owned()
            }
            _ => "0".to_owned(),
        }
    }

    pub(crate) fn step_assign(&mut self, dest: &Place, rvalue: &Rvalue) {
        // Struct field write: `self.field = value`!
        if dest.as_local().is_none()
            && let PlaceRoot::Local(base) = dest.root
            && let Some(fi) = first_field_proj(dest)
        {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            let val = self.eval_rvalue_smt(rvalue, None);
            self.field_expr.insert((root, fi), val);
            return;
        }

        let Some(d) = dest.as_local() else {
            return;
        };
        if let Rvalue::Ref { place, .. } = rvalue
            && let PlaceRoot::Local(base) = place.root
        {
            let root = self.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            let fi = first_field_proj(place);
            self.ref_alias.insert(d, (root, fi));
            if let Some(f) = fi
                && let Some(val) = self.field_expr.get(&(root, f)).cloned()
            {
                self.local_expr.insert(d, val);
            } else if let Some(val) = self.local_expr.get(&root).cloned() {
                self.local_expr.insert(d, val);
            }
            return;
        }
        let expr = self.eval_rvalue_smt(rvalue, Some(d));
        self.local_expr.insert(d, expr);
    }

    fn eval_rvalue_smt(&mut self, rvalue: &Rvalue, dest_local: Option<Local>) -> String {
        match rvalue {
            Rvalue::Use(op) | Rvalue::Convert { operand: op, .. } => {
                if let (Operand::Copy(p) | Operand::Move(p), Some(dl)) = (op, dest_local)
                    && let Some(sl) = p.as_local()
                    && let Some(&aliased) = self.ref_alias.get(&sl)
                {
                    self.ref_alias.insert(dl, aliased);
                }
                self.operand_smt(op)
            }
            Rvalue::Unary { op, operand } => {
                let inner = self.operand_smt(operand);
                match op {
                    UnOp::Not => format!("(not {inner})"),
                    UnOp::Neg => format!("(- {inner})"),
                    UnOp::WrappingNeg => {
                        if let Some(ity) =
                            dest_local.and_then(|l| self.local_int_ty.get(&l).copied())
                        {
                            smt_wrap_int(&format!("(- {inner})"), ity)
                        } else if let Some(dl) = dest_local {
                            self.fresh_sym_for_local(dl)
                        } else {
                            format!("(- {inner})")
                        }
                    }
                }
            }
            Rvalue::Binary { op, lhs, rhs } => {
                let l = self.operand_smt(lhs);
                let r = self.operand_smt(rhs);
                let dst_int_ty = dest_local.and_then(|l| self.local_int_ty.get(&l).copied());
                match op {
                    BinOp::Add => format!("(+ {l} {r})"),
                    BinOp::Sub => format!("(- {l} {r})"),
                    BinOp::Mul => format!("(* {l} {r})"),
                    // Exact ZIL truncating-toward-zero division & remainder (matching `zil-interp`)!
                    BinOp::Div => smt_trunc_div(&l, &r),
                    BinOp::Rem => smt_trunc_rem(&l, &r),
                    BinOp::WrappingAdd => dst_int_ty
                        .map(|ity| smt_wrap_int(&format!("(+ {l} {r})"), ity))
                        .unwrap_or_else(|| format!("(+ {l} {r})")),
                    BinOp::WrappingSub => dst_int_ty
                        .map(|ity| smt_wrap_int(&format!("(- {l} {r})"), ity))
                        .unwrap_or_else(|| format!("(- {l} {r})")),
                    BinOp::WrappingMul => dst_int_ty
                        .map(|ity| smt_wrap_int(&format!("(* {l} {r})"), ity))
                        .unwrap_or_else(|| format!("(* {l} {r})")),
                    BinOp::Eq => format!("(= {l} {r})"),
                    BinOp::Ne => format!("(not (= {l} {r}))"),
                    BinOp::Lt => format!("(< {l} {r})"),
                    BinOp::Le => format!("(<= {l} {r})"),
                    BinOp::Gt => format!("(> {l} {r})"),
                    BinOp::Ge => format!("(>= {l} {r})"),
                    _ => dest_local
                        .map(|dl| self.fresh_sym_for_local(dl))
                        .unwrap_or_else(|| "0".to_owned()),
                }
            }
            Rvalue::Len(place) => {
                if let PlaceRoot::Local(src_loc) = place.root {
                    if let Some(existing) = self.len_cache.get(&src_loc).cloned() {
                        existing
                    } else if let Some(dl) = dest_local {
                        let sym = self.fresh_sym_for_local(dl);
                        self.sym_bounds.insert(
                            sym.clone(),
                            ("0".to_owned(), "9223372036854775807".to_owned()),
                        );
                        self.len_cache.insert(src_loc, sym.clone());
                        sym
                    } else {
                        "0".to_owned()
                    }
                } else if let Some(dl) = dest_local {
                    let sym = self.fresh_sym_for_local(dl);
                    self.sym_bounds.insert(
                        sym.clone(),
                        ("0".to_owned(), "9223372036854775807".to_owned()),
                    );
                    sym
                } else {
                    "0".to_owned()
                }
            }
            _ => dest_local
                .map(|dl| self.fresh_sym_for_local(dl))
                .unwrap_or_else(|| "0".to_owned()),
        }
    }
}

fn int_ty_bounds(ty: IntTy) -> (String, String) {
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

fn sign_extend(ty: IntTy, bits: u128) -> i128 {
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
        let mut ps = ProphecyStore::default();
        let a = ps.open_borrow("x0".to_owned(), None);
        let b = ps.open_borrow("x0".to_owned(), Some(a));
        ps.write_borrow(b, "1".to_owned());
        ps.resolve_borrow(b);
        assert_eq!(ps.get(a).unwrap().cur_sym, "fin_b1");
        ps.write_borrow(a, "2".to_owned());
        ps.resolve_borrow(a);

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
        heap.write(
            LogicPlacePath {
                alloc,
                fields: Vec::new(),
            },
            "obj1".to_owned(),
        );
        assert_eq!(heap.read(&child), None);
    }

    #[test]
    fn p0_3_truncating_div_and_rem_match_zil_interpreter() {
        // `-3 / 2 == -1` (NOT `-2`), `-3 % 2 == -1` (NOT `1`)!
        let vc_good = SmtVc {
            name: "trunc_div_rem_good".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![],
            hypotheses: vec!["true".to_owned()],
            conclusion: format!(
                "(and (= {} (- 1)) (= {} (- 1)) (= {} (- 1)) (= {} 1) (= {} 1) (= {} (- 1)))",
                smt_trunc_div("(- 3)", "2"),
                smt_trunc_rem("(- 3)", "2"),
                smt_trunc_div("3", "(- 2)"),
                smt_trunc_rem("3", "(- 2)"),
                smt_trunc_div("(- 3)", "(- 2)"),
                smt_trunc_rem("(- 3)", "(- 2)"),
            ),
            allow_vacuous: false,
        };
        assert!(
            check_vc(&vc_good, SmtSolver::Z3, false).is_proved(false),
            "truncating div/rem must match ZIL interpreter across all 4 quadrants"
        );

        let vc_euclid_wrong = SmtVc {
            name: "trunc_div_euclid_rejected".to_owned(),
            logic: "QF_LIA".to_owned(),
            declarations: vec![],
            hypotheses: vec!["true".to_owned()],
            conclusion: format!("(= {} (- 2))", smt_trunc_div("(- 3)", "2")),
            allow_vacuous: false,
        };
        assert!(
            !check_vc(&vc_euclid_wrong, SmtSolver::Z3, false).is_proved(false),
            "Euclidean `-3 / 2 == -2` MUST be refuted!"
        );
    }
}
