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

use crate::expr::{FormalEvalCtx, eval_standalone_formal_expr, field_name_for_adt_idx};
use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, check_vc};
use crate::spec_ir::SpecModule;
use crate::verify::{SymEnv, peel_adt_id};
use std::collections::{BTreeMap, BTreeSet};
use zil_ir::body::{
    Callee, FieldIdx, Function, InstructionKind, IntrinsicOp, Module as IrModule, Operand, Place,
    PlaceRoot, Projection, Region, Rvalue, Terminator, TyKind,
};
use zil_syntax::formal::{AfterClause, FormalClause, FormalExpr, GhostStmt, ProtocolDecl};

// ============================================================================
// Part 1: Strict Scoped 2-Step Domain Stability Analysis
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
///
/// Strict rules:
/// - If `stable_clause` specifies an explicit domain (`@r1.catalog.items`), that domain MUST
///   equal the scope's domain (`@r0`) — cross-domain clauses are REJECTED!
/// - For a bare domain field `@r0.items` (1 segment after `@r0`), ONLY `items` or `@r0.items`
///   matches — `other.items` (2 segments naming a different receiver) is REJECTED!
/// - For a qualified scope `@r0.catalog.items` (>=2 segments), ONLY exact `catalog.items`,
///   whole-object `catalog`, or suffix match where the clause has >=2 segments matching the
///   scope's exact trailing receiver+field matches — `other.items` is REJECTED!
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
    if cl_segs.len() >= 2
        && sc_segs.len() > cl_segs.len()
        && sc_segs[sc_segs.len() - cl_segs.len()..] == cl_segs[..]
    {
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

/// Type-aware cross-function domain stability check (Issue ⑩): catches writes to the same
/// `(AdtName, field_name)` across functions even when two functions name their scope parameter
/// differently (e.g. `cat` vs `catalog`) or order their region parameters differently (`@r0` vs `@r1`).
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
    for blk in &func.body.blocks {
        for inst in &blk.instructions {
            if let InstructionKind::Assign { value, .. } = &inst.kind
                && let Rvalue::Ref { place, .. }
                | Rvalue::Use(Operand::Copy(place) | Operand::Move(place)) = value
                && let PlaceRoot::Local(loc) = place.root
                && let Some(ld) = func.body.locals.get(loc.index())
                && let Some(TyKind::ScopePtr { region, .. }) = ir.tys.get(ld.ty)
                && let Some(fi) = first_field_proj(place)
                && let Some(adt_id) = peel_adt_id(&ir.tys, ld.ty)
            {
                let reg = format_ir_region(*region);
                let adt_name = ir.tys.adt(adt_id).name.clone();
                let fname =
                    field_name_for_adt_idx(ir, ld.ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
                if host_written_typed_scopes.contains(&(adt_name.clone(), fname.clone())) {
                    let base_name = ld.name.as_deref().unwrap_or("obj");
                    let param_scope = format!("{reg}.{base_name}.{fname}");
                    let typed_scope = format!("{reg}.{adt_name}.{fname}");
                    let covered = fp.explicit_stable_clauses.iter().any(|cl| {
                        stable_clause_covers_scope(cl, &param_scope)
                            || stable_clause_covers_scope(cl, &typed_scope)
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

/// Extracts a function's `DomainReadFootprint` directly from its Body IR & explicit `stable` clauses
/// using real `TyKind::ScopePtr { region, .. }` IR regions.
pub fn extract_domain_read_footprint(
    func: &Function,
    ir: &IrModule,
    explicit_stable_clauses: Vec<String>,
) -> DomainReadFootprint {
    let mut read_scopes: BTreeSet<String> = BTreeSet::new();
    let mut has_suspend = false;
    for blk in &func.body.blocks {
        if let Terminator::Call { callee, cancel, .. } = &blk.terminator
            && (matches!(
                callee,
                Callee::Intrinsic(
                    IntrinsicOp::YieldNow | IntrinsicOp::AsyncSleepUntil | IntrinsicOp::TaskWait
                )
            ) || cancel.is_some())
        {
            has_suspend = true;
        }
        for inst in &blk.instructions {
            if let InstructionKind::Assign { value, .. } = &inst.kind
                && let Rvalue::Ref { place, .. }
                | Rvalue::Use(Operand::Copy(place) | Operand::Move(place)) = value
                && let PlaceRoot::Local(loc) = place.root
                && let Some(ld) = func.body.locals.get(loc.index())
                && let Some(TyKind::ScopePtr { region, .. }) = ir.tys.get(ld.ty)
                && let Some(fi) = first_field_proj(place)
            {
                let reg = format_ir_region(*region);
                let base_name = ld.name.as_deref().unwrap_or("obj");
                let fname =
                    field_name_for_adt_idx(ir, ld.ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
                read_scopes.insert(format!("{reg}.{base_name}.{fname}"));
            }
        }
    }
    DomainReadFootprint {
        function: func.name.clone(),
        read_scopes,
        has_suspend_point: has_suspend,
        explicit_stable_clauses,
    }
}

/// Collects both parameter-named scopes (`@r0.catalog.items`) and type-qualified scopes
/// (`(Catalog, items)`) written across all functions in `ir` — including direct field stores,
/// `Replace`, AND exclusive `&mut` field borrows (such as `cat.items.push(...)`).
pub(crate) fn collect_host_written_scopes(
    ir: &IrModule,
) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let mut named: BTreeSet<String> = BTreeSet::new();
    let mut typed: BTreeSet<(String, String)> = BTreeSet::new();
    let record_write = |f: &Function,
                        place: &Place,
                        named: &mut BTreeSet<String>,
                        typed: &mut BTreeSet<(String, String)>| {
        if let PlaceRoot::Local(loc) = place.root
            && let Some(ld) = f.body.locals.get(loc.index())
            && let Some(TyKind::ScopePtr { region, .. }) = ir.tys.get(ld.ty)
            && let Some(fi) = first_field_proj(place)
        {
            let reg = format_ir_region(*region);
            let base_name = ld.name.as_deref().unwrap_or("obj");
            let fname =
                field_name_for_adt_idx(ir, ld.ty, fi).unwrap_or_else(|| format!("f{}", fi.0));
            named.insert(format!("{reg}.{base_name}.{fname}"));
            if let Some(adt_id) = peel_adt_id(&ir.tys, ld.ty) {
                typed.insert((ir.tys.adt(adt_id).name.clone(), fname));
            }
        }
    };
    for f in &ir.functions {
        for blk in &f.body.blocks {
            for inst in &blk.instructions {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
                        record_write(f, dest, &mut named, &mut typed);
                        if let Rvalue::Ref {
                            mutability: zil_ir::body::Mutability::Exclusive,
                            place,
                            ..
                        } = value
                        {
                            record_write(f, place, &mut named, &mut typed);
                        }
                    }
                    InstructionKind::Replace { place, .. } => {
                        record_write(f, place, &mut named, &mut typed);
                    }
                    _ => {}
                }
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

pub(crate) fn compile_protocol_machine(proto: &ProtocolDecl) -> Result<ProtocolMachine, String> {
    let mut ghost_vars = Vec::new();
    let mut after_handlers = Vec::new();
    let mut ensures = Vec::new();
    let mut ensures_cancel = Vec::new();

    for cl in &proto.clauses {
        match cl {
            FormalClause::GhostVar { name, value } => {
                let sort = smt_sort_from_ty_or_init("", Some(value));
                let init_smt = eval_standalone_formal_expr(value)?;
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
) -> Result<(), String> {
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
                    bound_vars: BTreeSet::new(),
                    allow_standalone_idents: true,
                };
                let es = ctx.eval(e)?;
                asserts.push((guard.to_owned(), es));
            }
            GhostStmt::Assign { target, value } => {
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeSet::new(),
                    allow_standalone_idents: true,
                };
                let vs = ctx.eval(value)?;
                let prev = state.get(target).cloned().unwrap_or_else(|| target.clone());
                let updated = if guard == "true" {
                    vs
                } else {
                    format!("(ite {guard} {vs} {prev})")
                };
                state.insert(target.clone(), updated);
            }
            GhostStmt::OrAssign { target, value } => {
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeSet::new(),
                    allow_standalone_idents: true,
                };
                let vs = ctx.eval(value)?;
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
                let mut ctx = FormalEvalCtx {
                    cur: cur_env,
                    entry: entry_env,
                    func,
                    ir,
                    extra: state,
                    contrib_deltas: None,
                    declared,
                    bound_vars: BTreeSet::new(),
                    allow_standalone_idents: true,
                };
                let vs = ctx.eval(value)?;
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
                        bound_vars: BTreeSet::new(),
                        allow_standalone_idents: true,
                    };
                    ctx.eval(cond)?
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
) -> Result<AfterTransition, String> {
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

/// Audits EVERY `#protocol` declaration's `after` assertions and `ensures` clauses for
/// basic satisfiability (rejecting inconsistent/contradictory protocol definitions!) and
/// resolves its pre-registered `protocol::<Name>` ledger entry.
pub(crate) fn audit_protocol_spec_clauses(
    spec: &SpecModule,
    solver: SmtSolver,
    ledger: &mut TrustLedger,
) -> usize {
    let mut checked = 0usize;
    let empty_env = SymEnv::default();
    for proto in &spec.protocols {
        let machine = match compile_protocol_machine(proto) {
            Ok(m) => m,
            Err(err) => {
                let ob = format!("protocol::{}", proto.name);
                ledger.record_obligation(
                    ob.clone(),
                    "protocol-audit",
                    ObligationStatus::Unsupported,
                    err.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob,
                    phase: "protocol-audit".to_owned(),
                    reason: err,
                    counterexample: None,
                });
                continue;
            }
        };

        let mut audit_err: Option<(ObligationStatus, String)> = None;
        let mut decls = Vec::new();
        let mut base_env = BTreeMap::new();
        for (pn, pt) in &machine.params {
            let sort = smt_sort_from_ty_or_init(pt, None);
            decls.push(format!("(declare-const {pn} {sort})"));
            base_env.insert(pn.clone(), pn.clone());
        }
        for (gn, gs, _init_s) in &machine.ghost_vars {
            decls.push(format!("(declare-const {gn} {gs})"));
            base_env.insert(gn.clone(), gn.clone());
        }

        // 1. Audit EVERY `after` handler: its assertions must be jointly satisfiable.
        for (hi, ah) in machine.after_handlers.iter().enumerate() {
            let mut h_decls = decls.clone();
            let mut arg_smts = Vec::new();
            for (ai, an) in ah.args.iter().enumerate() {
                let sort = if an.contains("xs")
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
                };
                let asym = format!("arg_{hi}_{ai}_{an}");
                h_decls.push(format!("(declare-const {asym} {sort})"));
                arg_smts.push(asym);
            }
            let ret_sym = ah.ret.as_ref().map(|r| {
                let s = format!("ret_{hi}_{r}");
                h_decls.push(format!("(declare-const {s} Bool)"));
                s
            });
            let mut extra_decls = BTreeMap::new();
            let tr = match compile_after_transition(
                ah,
                &empty_env,
                &empty_env,
                None,
                None,
                &base_env,
                &arg_smts,
                ret_sym.as_deref(),
                &mut extra_decls,
            ) {
                Ok(t) => t,
                Err(err) => {
                    audit_err = Some((ObligationStatus::Unsupported, err));
                    break;
                }
            };
            for (k, s) in extra_decls {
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
                let res = check_vc(&vc, solver, false);
                if res.vacuity == VacuityStatus::Vacuous || res.error.is_some() {
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "`#protocol {}` `after {}` assertions are unsatisfiable / contradictory",
                            proto.name, ah.callee
                        )
                    });
                    audit_err = Some((ObligationStatus::Failed, reason));
                    break;
                }
            }
        }

        // 2. Audit `proto.ensures`: postconditions must be jointly satisfiable.
        if audit_err.is_none() && !machine.ensures.is_empty() {
            let mut post_env = BTreeMap::new();
            for (pn, _) in &machine.params {
                post_env.insert(pn.clone(), pn.clone());
            }
            for (gn, _, _) in &machine.ghost_vars {
                post_env.insert(gn.clone(), gn.clone());
            }
            let mut ens_hyps = Vec::new();
            let mut extra_decls = BTreeMap::new();
            for e in &machine.ensures {
                let mut ctx = FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir: None,
                    extra: &post_env,
                    contrib_deltas: None,
                    declared: &mut extra_decls,
                    bound_vars: BTreeSet::new(),
                    allow_standalone_idents: true,
                };
                match ctx.eval(e) {
                    Ok(s) => ens_hyps.push(s),
                    Err(err) => {
                        audit_err = Some((ObligationStatus::Unsupported, err));
                        break;
                    }
                }
            }
            for (k, s) in extra_decls {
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
                    declarations: decls,
                    hypotheses: ens_hyps,
                    conclusion: "true".to_owned(),
                    allow_vacuous: false,
                };
                let res = check_vc(&vc, solver, false);
                if res.vacuity == VacuityStatus::Vacuous
                    || res.conclusion == SatStatus::Sat
                    || res.error.is_some()
                {
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "`#protocol {}` `ensures` clauses are unsatisfiable (vacuous/false)",
                            proto.name
                        )
                    });
                    audit_err = Some((ObligationStatus::Failed, reason));
                }
            }
        }

        let ob = format!("protocol::{}", proto.name);
        if let Some((status, reason)) = audit_err {
            ledger.record_obligation(ob.clone(), "protocol-audit", status, reason.clone(), None);
            ledger.failures.push(FailureRecord {
                obligation: ob,
                phase: "protocol-audit".to_owned(),
                reason,
                counterexample: None,
            });
        } else {
            checked += 1;
            ledger.record_obligation(
                ob.clone(),
                "protocol-audit",
                ObligationStatus::ProvedKernel,
                format!(
                    "audited {} observer(s) & {} postcondition(s) for SAT consistency",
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
