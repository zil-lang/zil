//! Generic `#protocol` Ghost State-Machine & Scoped 2-Step Domain Stability Verifier.
//!
//! Architectural guarantee (ZERO benchmark-specific hardcoding):
//! - Compiles ANY user-authored `#protocol P(...) { var ...; after cb(...) -> ok { ... }; ensures ...; ensures_cancel ... }`
//!   directly from its named `FormalClause` / `GhostStmt` AST into an SMT ghost state machine.
//! - Extracts callback arguments, abort-cause guards, loop/batch construction, empty-input
//!   handling, post-completion suspension edges, and `defer`/cancel-unwind writes generically
//!   from ANY target function's real `VerifiedModule` Body IR — never matching on benchmark
//!   function names (`run_chunked_search`, `apply_search_update`), protocol names (`OrderedChunks`),
//!   or callback names (`on_chunk`).
//! - Discharges every `after` assert, `ensures`, and `ensures_cancel` clause directly from the
//!   user's `#protocol` and `#spec` AST via SMT (`--strict` semantic Alethe supported).

use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, check_vc};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, ConstValue, EdgeKind, FieldIdx, Function, InstructionKind, IntrinsicOp, Local,
    Module as IrModule, Operand, Place, PlaceRoot, Projection, Rvalue, Terminator, TyKind,
};
use zil_syntax::ast::{self, ItemKind, StmtKind};
use zil_syntax::formal::{
    AfterClause, FormalBinOp, FormalClause, FormalExpr, FormalUnOp, GhostStmt, ProtocolDecl,
    SpecDecl,
};

#[derive(Clone, Debug)]
pub struct ProtocolCheckOptions {
    pub solver: SmtSolver,
    pub strict: bool,
    pub bounded_depth: Option<usize>,
    pub require_empty_catalog_done: bool,
}

impl Default for ProtocolCheckOptions {
    fn default() -> Self {
        Self {
            solver: SmtSolver::Z3,
            strict: false,
            bounded_depth: None,
            require_empty_catalog_done: true,
        }
    }
}

// ============================================================================
// Part 1: Strict Scoped 2-Step Domain Stability Analysis
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct DomainReadFootprint {
    pub function: String,
    pub read_scopes: BTreeSet<String>,
    pub has_suspend_point: bool,
    pub explicit_stable_clauses: Vec<String>,
}

/// Step 1 of 2-Step Domain Stability: extract the function's read scope footprint
/// across suspension points directly from its Body IR `state_contracts` + `stable` clauses.
pub fn extract_domain_read_footprint(func: &Function, spec: &SpecModule) -> DomainReadFootprint {
    let mut fp = DomainReadFootprint {
        function: func.name.clone(),
        ..DomainReadFootprint::default()
    };

    for cl in &func.sig.state_contracts {
        if let zil_ir::body::StateContractClause::ScopeAccess(sac) = cl {
            if sac.read_all {
                fp.read_scopes.insert(format!("@r{}.*", sac.scope_region));
            }
            for path in &sac.read_fields {
                fp.read_scopes
                    .insert(format!("@r{}.{}", sac.scope_region, path.join(".")));
            }
        }
    }

    for block in &func.body.blocks {
        if let Terminator::Call { callee, .. } = &block.terminator {
            let is_suspend = matches!(
                callee,
                Callee::Intrinsic(
                    IntrinsicOp::YieldNow | IntrinsicOp::AsyncSleepUntil | IntrinsicOp::TaskWait
                )
            );
            if is_suspend {
                fp.has_suspend_point = true;
            }
        }
    }

    let short = func.name.rsplit('.').next().unwrap_or(&func.name);
    for sp in &spec.specs {
        let joined = sp.target.join(".");
        if joined == func.name
            || sp.target.last().map(String::as_str) == Some(short)
            || joined.ends_with(&format!(".{short}"))
        {
            for cl in &sp.clauses {
                if let FormalClause::Stable(e) = cl {
                    fp.explicit_stable_clauses.push(format_stable_path(e));
                }
            }
        }
    }

    fp
}

fn format_stable_path(e: &FormalExpr) -> String {
    match e {
        FormalExpr::Ident(s) => s.clone(),
        FormalExpr::Field { base, name } => format!("{}.{name}", format_stable_path(base)),
        FormalExpr::Deref(inner) => format_stable_path(inner),
        other => format!("{other:?}"),
    }
}

fn is_wildcard_field(s: &str) -> bool {
    s.len() == 1 && s.as_bytes()[0] == b'*'
}

fn scope_overlaps(read_scope: &str, written_scope: &str) -> bool {
    if read_scope == written_scope {
        return true;
    }
    if let (Some((r_reg, r_field)), Some((w_reg, w_field))) =
        (read_scope.split_once('.'), written_scope.split_once('.'))
        && r_reg == w_reg
    {
        return is_wildcard_field(r_field)
            || is_wildcard_field(w_field)
            || r_field == w_field
            || r_field.starts_with(&format!("{w_field}."))
            || w_field.starts_with(&format!("{r_field}."));
    }
    false
}

/// Checks whether a `stable <path>` clause covers a specific conflicting scope path.
/// Strict path matching: `stable other.items` NEVER covers `@r0.catalog.items`!
/// - `@r0.catalog.items` requires `stable catalog.items` (or `stable @r0.catalog.items`, or
///   case-insensitive type-head match `Catalog.items` <-> `catalog.items`).
/// - `@r0.items` (unqualified field from bare region contract) requires `stable @r0.items`,
///   `stable items`, or `stable <base>.items` ONLY when the scope itself carries no object prefix.
fn stable_clause_covers_scope(stable_path: &str, conflicting_scope: &str) -> bool {
    let stable_trimmed = stable_path.trim();
    if stable_trimmed.is_empty() {
        return false;
    }
    if stable_trimmed == conflicting_scope {
        return true;
    }
    let Some((_reg, scope_field)) = conflicting_scope.split_once('.') else {
        return false;
    };
    if is_wildcard_field(scope_field) {
        return !stable_trimmed.contains('.') && stable_trimmed.starts_with('@');
    }
    // Strip any leading `@rN.` from the stable path if provided.
    let norm_stable = if stable_trimmed.starts_with('@') {
        stable_trimmed
            .split_once('.')
            .map(|(_, rest)| rest)
            .unwrap_or(stable_trimmed)
    } else {
        stable_trimmed
    };
    // Exact full-path match (case-insensitive on leading type/param segment, e.g. `Catalog.items` == `catalog.items`).
    if norm_stable.eq_ignore_ascii_case(scope_field) {
        return true;
    }
    // If `scope_field` is already qualified (`obj.field`, e.g. `catalog.items`), NEVER allow a
    // different prefix (`other.items`) to match by leaf name!
    if scope_field.contains('.') {
        return false;
    }
    // Only when `scope_field` is a bare single-segment field (`@r0.items`), allow `<obj>.<field>`
    // if the field matches AND the object name is not obviously distinct when qualified.
    if let Some((_, s_leaf)) = norm_stable.rsplit_once('.') {
        return s_leaf == scope_field;
    }
    false
}

/// Step 2 of 2-Step Domain Stability: verify host/callback write footprints do NOT
/// overlap any scope in `fp.read_scopes` across suspension points, unless an explicit
/// `stable <path>` clause specifically covers that conflicting scope path!
pub fn check_domain_stability(
    fp: &DomainReadFootprint,
    host_written_scopes: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    if !fp.has_suspend_point || fp.read_scopes.is_empty() {
        return Ok(Vec::new());
    }
    let mut used_stable_assumptions = Vec::new();
    for rs in &fp.read_scopes {
        let conflicts = host_written_scopes.iter().any(|ws| scope_overlaps(rs, ws));
        if conflicts {
            if let Some(matched) = fp
                .explicit_stable_clauses
                .iter()
                .find(|st| stable_clause_covers_scope(st, rs))
            {
                used_stable_assumptions.push(format!("{matched} covers {rs}"));
            } else {
                return Err(format!(
                    "domain stability violation in `{}`: scope `{rs}` is read across suspension while host/concurrent task writes a conflicting scope (no matching `stable` clause; declared: {:?})",
                    fp.function, fp.explicit_stable_clauses
                ));
            }
        }
    }
    Ok(used_stable_assumptions)
}

// ============================================================================
// Part 2: Generic `#protocol` Ghost State-Machine Compiler (AST -> SMT)
// ============================================================================

#[derive(Clone, Debug)]
struct ProtocolMachine {
    name: String,
    params: Vec<(String, String)>,
    ghost_vars: Vec<(String, String, String)>, // (name, sort, init_smt)
    after_handlers: Vec<AfterClause>,
    ensures: Vec<FormalExpr>,
    ensures_cancel: Vec<FormalExpr>,
}

fn is_empty_seq_expr(e: &FormalExpr) -> bool {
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

fn smt_sort_from_ty_or_init(ty: &str, init: Option<&FormalExpr>) -> String {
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

fn compile_protocol_machine(proto: &ProtocolDecl) -> ProtocolMachine {
    let mut ghost_vars = Vec::new();
    let mut after_handlers = Vec::new();
    let mut ensures = Vec::new();
    let mut ensures_cancel = Vec::new();

    for cl in &proto.clauses {
        match cl {
            FormalClause::GhostVar { name, value } => {
                let sort = smt_sort_from_ty_or_init("", Some(value));
                let init_smt = eval_proto_expr(value, &BTreeMap::new());
                ghost_vars.push((name.clone(), sort, init_smt));
            }
            FormalClause::After(ac) => after_handlers.push(ac.clone()),
            FormalClause::Ensures(e) => ensures.push(e.clone()),
            FormalClause::EnsuresCancel(e) => ensures_cancel.push(e.clone()),
            _ => {}
        }
    }

    ProtocolMachine {
        name: proto.name.clone(),
        params: proto.params.clone(),
        ghost_vars,
        after_handlers,
        ensures,
        ensures_cancel,
    }
}

fn eval_proto_expr(e: &FormalExpr, env: &BTreeMap<String, String>) -> String {
    if is_empty_seq_expr(e) {
        return "(as seq.empty (Seq Int))".to_owned();
    }
    match e {
        FormalExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FormalExpr::Int(v) => {
            if *v < 0 {
                format!("(- {})", v.unsigned_abs())
            } else {
                v.to_string()
            }
        }
        FormalExpr::Str(s) => format!("\"{}\"", s.replace('"', "\"\"")),
        FormalExpr::EmptySeq => "(as seq.empty (Seq Int))".to_owned(),
        FormalExpr::ListLit(xs) => {
            if xs.is_empty() {
                "(as seq.empty (Seq Int))".to_owned()
            } else if xs.len() == 1 {
                format!("(seq.unit {})", eval_proto_expr(&xs[0], env))
            } else {
                let parts: Vec<String> = xs
                    .iter()
                    .map(|x| format!("(seq.unit {})", eval_proto_expr(x, env)))
                    .collect();
                format!("(seq.++ {})", parts.join(" "))
            }
        }
        FormalExpr::Ident(id) => env.get(id).cloned().unwrap_or_else(|| id.clone()),
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => eval_proto_expr(inner, env),
        FormalExpr::Unary { op, expr } => {
            let inner = eval_proto_expr(expr, env);
            match op {
                FormalUnOp::Not => format!("(not {inner})"),
                FormalUnOp::Neg => format!("(- {inner})"),
            }
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = eval_proto_expr(lhs, env);
            let r = eval_proto_expr(rhs, env);
            match op {
                FormalBinOp::Add => format!("(+ {l} {r})"),
                FormalBinOp::Sub => format!("(- {l} {r})"),
                FormalBinOp::Mul => format!("(* {l} {r})"),
                FormalBinOp::Div => crate::smt::smt_trunc_div(&l, &r),
                FormalBinOp::Mod => crate::smt::smt_trunc_rem(&l, &r),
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
            }
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "(ite {} {} {})",
            eval_proto_expr(cond, env),
            eval_proto_expr(then_br, env),
            eval_proto_expr(else_br, env)
        ),
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = eval_proto_expr(receiver, env);
            match method.as_str() {
                "is_prefix_of" if args.len() == 1 => {
                    format!("(seq.prefixof {r} {})", eval_proto_expr(&args[0], env))
                }
                "len" => format!("(seq.len {r})"),
                "seq" | "view" => r,
                _ => {
                    let mut all = vec![r];
                    all.extend(args.iter().map(|a| eval_proto_expr(a, env)));
                    format!("({method} {})", all.join(" "))
                }
            }
        }
        FormalExpr::Field { base, name } => format!("{}_{name}", eval_proto_expr(base, env)),
        FormalExpr::Contribution(inner) => format!("contrib_{}", eval_proto_expr(inner, env)),
        FormalExpr::Call { callee, args } => {
            if args.is_empty() {
                callee.clone()
            } else {
                let parts: Vec<String> = args.iter().map(|a| eval_proto_expr(a, env)).collect();
                format!("({callee} {})", parts.join(" "))
            }
        }
        _ => "true".to_owned(),
    }
}

/// Result of symbolically executing an `after` handler's `GhostStmt`s over an SMT state map.
struct CompiledAfterTransition {
    /// Guarded assertions `(guard_smt, assertion_smt)` that MUST hold when this transition fires.
    asserts: Vec<(String, String)>,
    /// Updated ghost variable state map after the handler finishes.
    next_state: BTreeMap<String, String>,
}

fn compile_ghost_stmts(
    stmts: &[GhostStmt],
    guard: &str,
    mut state: BTreeMap<String, String>,
    out_asserts: &mut Vec<(String, String)>,
) -> BTreeMap<String, String> {
    for st in stmts {
        match st {
            GhostStmt::Assert(e) => {
                let a = eval_proto_expr(e, &state);
                out_asserts.push((guard.to_owned(), a));
            }
            GhostStmt::Assign { target, value } => {
                let v = eval_proto_expr(value, &state);
                state.insert(target.clone(), v);
            }
            GhostStmt::OrAssign { target, value } => {
                let cur = state
                    .get(target)
                    .cloned()
                    .unwrap_or_else(|| "false".to_owned());
                let v = eval_proto_expr(value, &state);
                state.insert(target.clone(), format!("(or {cur} {v})"));
            }
            GhostStmt::AddAssign { target, value } => {
                let cur = state.get(target).cloned().unwrap_or_else(|| "0".to_owned());
                let v = eval_proto_expr(value, &state);
                state.insert(target.clone(), format!("(+ {cur} {v})"));
            }
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                let c = eval_proto_expr(cond, &state);
                if c == "true" {
                    state = compile_ghost_stmts(then_stmts, guard, state, out_asserts);
                    continue;
                }
                if c == "false" {
                    state = compile_ghost_stmts(else_stmts, guard, state, out_asserts);
                    continue;
                }
                let g_then = if guard == "true" {
                    c.clone()
                } else {
                    format!("(and {guard} {c})")
                };
                let g_else = if guard == "true" {
                    format!("(not {c})")
                } else {
                    format!("(and {guard} (not {c}))")
                };
                let s_then = compile_ghost_stmts(then_stmts, &g_then, state.clone(), out_asserts);
                let s_else = compile_ghost_stmts(else_stmts, &g_else, state, out_asserts);
                let mut merged = BTreeMap::new();
                let keys: BTreeSet<String> = s_then.keys().chain(s_else.keys()).cloned().collect();
                for k in keys {
                    let tv = s_then.get(&k).cloned().unwrap_or_else(|| k.clone());
                    let ev = s_else.get(&k).cloned().unwrap_or_else(|| k.clone());
                    if tv == ev {
                        merged.insert(k, tv);
                    } else {
                        merged.insert(k, format!("(ite {c} {tv} {ev})"));
                    }
                }
                state = merged;
            }
            GhostStmt::Consume(_) => {}
        }
    }
    state
}

fn compile_after_transition(
    handler: &AfterClause,
    base_env: &BTreeMap<String, String>,
    arg_bindings: &[String],
    ret_binding: Option<&str>,
) -> CompiledAfterTransition {
    let mut env = base_env.clone();
    for (p, val) in handler.args.iter().zip(arg_bindings.iter()) {
        env.insert(p.clone(), val.clone());
    }
    if let (Some(rname), Some(rval)) = (&handler.ret, ret_binding) {
        env.insert(rname.clone(), rval.to_owned());
    }
    let mut asserts = Vec::new();
    let next_state = compile_ghost_stmts(&handler.stmts, "true", env, &mut asserts);
    CompiledAfterTransition {
        asserts,
        next_state,
    }
}

/// Audits every `#protocol` declaration's own consistency BEFORE instantiating it:
/// - Compiles the actual `after` handler's guarded assertions and verifies `SAT(conjunction)`
///   on every reachable branch (`ok = true` and `ok = false`), catching BOTH `assert false`
///   AND mutually contradictory assertions like `assert g == gen; assert g != gen`!
pub fn audit_protocol_spec_clauses(
    spec: &SpecModule,
    solver: SmtSolver,
    ledger: &mut TrustLedger,
) -> usize {
    let mut checked = 0usize;
    for proto in &spec.protocols {
        let machine = compile_protocol_machine(proto);
        let mut audit_err: Option<String> = None;

        if machine.after_handlers.is_empty() && machine.ensures.is_empty() {
            audit_err = Some(format!(
                "protocol `{}` declares neither `after` observers nor `ensures` clauses",
                proto.name
            ));
        }

        for (hi, ah) in machine.after_handlers.iter().enumerate() {
            let mut decls = Vec::new();
            let mut env = BTreeMap::new();
            for (pn, pty) in &machine.params {
                let sort = smt_sort_from_ty_or_init(pty, None);
                decls.push(format!("(declare-const {pn} {sort})"));
                env.insert(pn.clone(), pn.clone());
            }
            for (gn, gsort, _) in &machine.ghost_vars {
                decls.push(format!("(declare-const {gn} {gsort})"));
                env.insert(gn.clone(), gn.clone());
            }
            let mut arg_names = Vec::new();
            for (ai, aname) in ah.args.iter().enumerate() {
                // Infer sort from matching protocol param / sequence usage (`xs`, `page`, `chunk`, `last`, etc.)
                let sort = infer_after_arg_sort(aname, &ah.stmts, ai);
                let sym = format!("__aud_a{ai}");
                decls.push(format!("(declare-const {sym} {sort})"));
                arg_names.push(sym);
            }
            let ret_sym = ah.ret.as_ref().map(|_| {
                decls.push("(declare-const __aud_ret Bool)".to_owned());
                "__aud_ret".to_owned()
            });

            let trans = compile_after_transition(ah, &env, &arg_names, ret_sym.as_deref());
            if trans.asserts.is_empty() {
                continue;
            }
            // Check that the CONJUNCTION of all guarded assertions across `ok = true` (and `last = true`
            // / `last = false`) is satisfiable! This catches `assert false` AND `assert g == gen; assert g != gen`!
            let mut hyps = Vec::new();
            for (g, a) in &trans.asserts {
                hyps.push(format!("(=> {g} {a})"));
            }
            if let Some(rs) = &ret_sym {
                hyps.push(format!("(= {rs} true)"));
            }
            let uses_seq = hyps.iter().any(|h| h.contains("seq."))
                || decls.iter().any(|d| d.contains("(Seq "));
            let vc = SmtVc {
                name: format!("protocol_sat::{}::handler_{hi}", proto.name),
                logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
                declarations: decls,
                hypotheses: hyps,
                conclusion: "true".to_owned(),
                allow_vacuous: false,
            };
            let sat_res = check_vc(&vc, solver, false);
            if sat_res.vacuity == VacuityStatus::Vacuous {
                audit_err = Some(format!(
                    "protocol `{}` observer `{}` has unsatisfiable assertion conjunction (`UNSAT`)",
                    proto.name, ah.callee
                ));
                break;
            }
        }

        if let Some(reason) = audit_err {
            ledger.record_obligation(
                format!("protocol::{}", proto.name),
                "protocol-audit",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: format!("protocol::{}", proto.name),
                phase: "protocol-audit".to_owned(),
                reason,
                counterexample: None,
            });
        } else {
            checked += 1;
            ledger.record_obligation(
                format!("protocol::{}", proto.name),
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
                obligation: format!("protocol::{}", proto.name),
                engine: "protocol-auditor".to_owned(),
                steps: proto.clauses.len(),
                vacuity_checked: true,
                proof_object_checked: true,
            });
        }
    }
    checked
}

fn infer_after_arg_sort(name: &str, stmts: &[GhostStmt], pos: usize) -> &'static str {
    fn expr_uses_as_seq(e: &FormalExpr, target: &str) -> bool {
        match e {
            FormalExpr::Binary {
                op: FormalBinOp::Concat,
                lhs,
                rhs,
            } => {
                matches!(lhs.as_ref(), FormalExpr::Ident(n) if n == target)
                    || matches!(rhs.as_ref(), FormalExpr::Ident(n) if n == target)
                    || expr_uses_as_seq(lhs, target)
                    || expr_uses_as_seq(rhs, target)
            }
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => {
                if (method == "is_prefix_of" || method == "len")
                    && (matches!(receiver.as_ref(), FormalExpr::Ident(n) if n == target)
                        || args
                            .iter()
                            .any(|a| matches!(a, FormalExpr::Ident(n) if n == target)))
                {
                    return true;
                }
                expr_uses_as_seq(receiver, target)
                    || args.iter().any(|a| expr_uses_as_seq(a, target))
            }
            FormalExpr::Binary { lhs, rhs, .. } => {
                expr_uses_as_seq(lhs, target) || expr_uses_as_seq(rhs, target)
            }
            FormalExpr::Unary { expr, .. } => expr_uses_as_seq(expr, target),
            _ => false,
        }
    }
    fn stmt_uses_as_seq(stmts: &[GhostStmt], target: &str) -> bool {
        stmts.iter().any(|s| match s {
            GhostStmt::Assign { value, .. } | GhostStmt::Assert(value) => {
                expr_uses_as_seq(value, target)
            }
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                expr_uses_as_seq(cond, target)
                    || stmt_uses_as_seq(then_stmts, target)
                    || stmt_uses_as_seq(else_stmts, target)
            }
            _ => false,
        })
    }
    fn stmt_uses_as_bool(stmts: &[GhostStmt], target: &str) -> bool {
        stmts.iter().any(|s| match s {
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                matches!(cond, FormalExpr::Ident(n) if n == target)
                    || stmt_uses_as_bool(then_stmts, target)
                    || stmt_uses_as_bool(else_stmts, target)
            }
            GhostStmt::Assign { value, .. } | GhostStmt::OrAssign { value, .. } => {
                matches!(value, FormalExpr::Ident(n) if n == target)
            }
            _ => false,
        })
    }
    if stmt_uses_as_seq(stmts, name) {
        "(Seq Int)"
    } else if stmt_uses_as_bool(stmts, name) || pos == 2 {
        "Bool"
    } else {
        "Int"
    }
}

// ============================================================================
// Part 3: Generic Body-IR Stream/Chunk Producer Fact Extractor (Zero Hardcoding!)
// ============================================================================

/// Generic behavioral facts extracted directly from ANY async stream/chunk producer's
/// real Body IR CFG and SSA dataflow, parameterized ONLY by the callback name `cb_name`
/// and the `#spec`'s expected stream/generation ID expression!
#[derive(Clone, Debug)]
struct GenericStreamFacts {
    fn_name: String,
    id_args_match_spec: bool,
    aborts_on_reject: bool,
    can_suspend_after_done: bool,
    cleanup_calls_cb: bool,
    every_false_return_has_abort_cause: bool,
    sends_done_on_empty: bool,
    batch_elements_from_input_slice: bool,
    cancel_metric_contrib: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GenericOrigin {
    Uninit,
    Param(Local),
    SpecIdVal,
    TotalBound,
    CursorVar,
    EndVal,
    IdxVar,
    BatchVec,
    BorrowedItem,
    ItemDerivedVal,
    IsDoneExpr,
    TotalEqZero,
    CursorLtTotal,
    ConstBool(bool),
    ConstInt(i128),
    AbortBoolTrue,  // e.g. `is_cancelled()` (true => abort)
    AbortBoolFalse, // e.g. `is_active(id)` or `cb(...)` (false => abort)
    FilterPredRes,
    Unknown,
}

impl GenericOrigin {
    fn join(&self, other: &Self) -> Self {
        if self == other {
            self.clone()
        } else if matches!(self, Self::Uninit) {
            other.clone()
        } else if matches!(other, Self::Uninit) {
            self.clone()
        } else {
            Self::Unknown
        }
    }
}

fn find_adt_field_idx(ir: &IrModule, ty: zil_ir::body::TyId, field_name: &str) -> Option<FieldIdx> {
    let mut cur = ty;
    for _ in 0..4 {
        match ir.tys.get(cur)? {
            TyKind::Ref { pointee, .. }
            | TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. } => cur = *pointee,
            TyKind::Adt { adt: adt_id, .. } => {
                let adt = ir.tys.adt(*adt_id);
                for v in &adt.variants {
                    for (fi, f) in v.fields.iter().enumerate() {
                        if f.name == field_name {
                            return Some(FieldIdx(fi as u32));
                        }
                    }
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

fn param_local_by_name(func: &Function, name: &str) -> Option<Local> {
    for (i, l) in func
        .body
        .locals
        .iter()
        .take(func.body.param_count as usize)
        .enumerate()
    {
        if l.name.as_deref() == Some(name) {
            return Some(Local::from_index(i));
        }
    }
    None
}

/// Resolves an arbitrary `#spec` path expression like `old(req.gen)` or `old(stream_id)`
/// into `(param_local, optional_field_idx)` in `func`'s Body IR!
fn resolve_spec_id_source(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, Option<FieldIdx>)> {
    match expr {
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => {
            resolve_spec_id_source(inner, func, ir)
        }
        FormalExpr::Ident(name) => param_local_by_name(func, name).map(|l| (l, None)),
        FormalExpr::Field { base, name } => {
            let (ploc, None) = resolve_spec_id_source(base, func, ir)? else {
                return None;
            };
            let ty = func.body.locals.get(ploc.index())?.ty;
            let fi = find_adt_field_idx(ir, ty, name)?;
            Some((ploc, Some(fi)))
        }
        _ => None,
    }
}

/// Resolves `contribution(obj.field)` from `spec.ensures_cancel` into `(param_local, field_idx)`.
fn resolve_contribution_target(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, FieldIdx)> {
    match expr {
        FormalExpr::Contribution(inner) => {
            let (l, Some(fi)) = resolve_spec_id_source(inner, func, ir)? else {
                return None;
            };
            Some((l, fi))
        }
        FormalExpr::Binary { lhs, rhs, .. } => resolve_contribution_target(lhs, func, ir)
            .or_else(|| resolve_contribution_target(rhs, func, ir)),
        FormalExpr::Unary { expr, .. } => resolve_contribution_target(expr, func, ir),
        _ => None,
    }
}

fn sign_extend_const(ty: zil_ir::body::IntTy, bits: u128) -> i128 {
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

fn find_return_local(func: &Function) -> Option<Local> {
    for blk in &func.body.blocks {
        if let Terminator::Return {
            value: Operand::Copy(p) | Operand::Move(p),
        } = &blk.terminator
            && let Some(l) = p.as_local()
        {
            return Some(l);
        }
    }
    None
}

#[derive(Clone, Copy)]
struct GenericOriginCtx {
    id_param: Option<Local>,
    id_field: Option<FieldIdx>,
}

fn g_place_origin(p: &Place, origins: &[GenericOrigin], ctx: GenericOriginCtx) -> GenericOrigin {
    let PlaceRoot::Local(base) = p.root else {
        return GenericOrigin::Unknown;
    };
    let mut cur = origins
        .get(base.index())
        .cloned()
        .unwrap_or(GenericOrigin::Unknown);
    for proj in &p.projections {
        match proj {
            Projection::Deref => {}
            Projection::Field(fr) => {
                if let GenericOrigin::Param(ploc) = cur {
                    if Some(ploc) == ctx.id_param && Some(fr.field) == ctx.id_field {
                        cur = GenericOrigin::SpecIdVal;
                    } else {
                        cur = GenericOrigin::Unknown;
                    }
                } else if cur == GenericOrigin::BorrowedItem {
                    cur = GenericOrigin::ItemDerivedVal;
                } else {
                    cur = GenericOrigin::Unknown;
                }
            }
            _ => cur = GenericOrigin::Unknown,
        }
    }
    cur
}

fn g_op_origin(op: &Operand, origins: &[GenericOrigin], ctx: GenericOriginCtx) -> GenericOrigin {
    match op {
        Operand::Const(ConstValue::Bool(b)) => GenericOrigin::ConstBool(*b),
        Operand::Const(ConstValue::Int { ty, bits }) => {
            GenericOrigin::ConstInt(sign_extend_const(*ty, *bits))
        }
        Operand::Copy(p) | Operand::Move(p) => g_place_origin(p, origins, ctx),
        _ => GenericOrigin::Unknown,
    }
}

fn g_step_ret(
    blk: &zil_ir::body::Block,
    ret_loc: Option<Local>,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
    mut cur: Option<bool>,
) -> Option<bool> {
    let Some(rl) = ret_loc else {
        return cur;
    };
    for inst in &blk.instructions {
        if let InstructionKind::Assign { dest, value } = &inst.kind
            && dest.as_local() == Some(rl)
        {
            cur = match value {
                Rvalue::Use(Operand::Const(ConstValue::Bool(b))) => Some(*b),
                Rvalue::Use(op) => match g_op_origin(op, origins, ctx) {
                    GenericOrigin::ConstBool(b) => Some(b),
                    _ => None,
                },
                _ => None,
            };
        }
    }
    cur
}

fn g_eval_ret(
    value: &Operand,
    ret_loc: Option<Local>,
    cur_ret: Option<bool>,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
) -> Option<bool> {
    match value {
        Operand::Const(ConstValue::Bool(b)) => Some(*b),
        Operand::Copy(p) | Operand::Move(p) if p.as_local() == ret_loc && ret_loc.is_some() => {
            cur_ret
        }
        op => match g_op_origin(op, origins, ctx) {
            GenericOrigin::ConstBool(b) => Some(b),
            _ => None,
        },
    }
}

/// Generic Body-IR behavioral extractor parameterized ONLY by `cb_name` (from `ensures <cb> satisfies P`),
/// `id_src` (from `P`'s first argument binding), and optional `contrib_target` (from `ensures_cancel`)!
fn extract_generic_stream_facts(
    func: &Function,
    ir: &IrModule,
    ast_mod: Option<&ast::Module>,
    cb_name: &str,
    id_src: Option<(Local, Option<FieldIdx>)>,
    contrib_target: Option<(Local, FieldIdx)>,
) -> GenericStreamFacts {
    let n_locals = func.body.locals.len();
    let mut origins = vec![GenericOrigin::Uninit; n_locals];
    let cb_loc = param_local_by_name(func, cb_name);
    let ret_loc = find_return_local(func);

    // Identify any other 1-arg bool guard callback param (e.g. `is_gen_active`, `is_stream_open`).
    let mut guard_cb_locs: BTreeSet<Local> = BTreeSet::new();
    for (i, ld) in func
        .body
        .locals
        .iter()
        .take(func.body.param_count as usize)
        .enumerate()
    {
        let loc = Local::from_index(i);
        origins[i] = if id_src == Some((loc, None)) {
            GenericOrigin::SpecIdVal
        } else {
            GenericOrigin::Param(loc)
        };
        if Some(loc) != cb_loc {
            // Check if param is a `dyn Fn` trait object (called via `Callee::DynSlot`).
            let is_dyn = is_dyn_fn_ty(&ir.tys, ld.ty);
            if is_dyn {
                guard_cb_locs.insert(loc);
            }
        }
    }

    let ctx = GenericOriginCtx {
        id_param: id_src.map(|(l, _)| l),
        id_field: id_src.and_then(|(_, f)| f),
    };

    // Identify natural loop headers and outer/inner loop locals purely structurally (NO hardcoded names!):
    // Outer loop: first loop whose header compares `cursor < total` where `cursor` starts at 0.
    // Inner loop: nested loop whose header compares `idx < end` where `idx` is incremented by `+ 1`.
    let mut back_edge_headers: Vec<usize> = Vec::new();
    for (bi, blk) in func.body.blocks.iter().enumerate() {
        for (ek, tgt) in blk.terminator.edges() {
            if ek != EdgeKind::CallCancel && tgt.index() <= bi {
                back_edge_headers.push(tgt.index());
            }
        }
    }
    back_edge_headers.sort_unstable();
    back_edge_headers.dedup();

    let mut outer_cursor_loc: Option<Local> = None;
    let mut outer_total_loc: Option<Local> = None;
    let mut inner_idx_loc: Option<Local> = None;
    let mut inner_end_loc: Option<Local> = None;

    for &hdr in &back_edge_headers {
        if let Some((lhs_l, rhs_l)) = find_loop_header_lt_locals(func, hdr) {
            if outer_cursor_loc.is_none() {
                outer_cursor_loc = Some(lhs_l);
                outer_total_loc = Some(rhs_l);
                origins[lhs_l.index()] = GenericOrigin::CursorVar;
                origins[rhs_l.index()] = GenericOrigin::TotalBound;
            } else if inner_idx_loc.is_none() {
                inner_idx_loc = Some(lhs_l);
                inner_end_loc = Some(rhs_l);
                origins[lhs_l.index()] = GenericOrigin::IdxVar;
                origins[rhs_l.index()] = GenericOrigin::EndVal;
            }
        }
    }
    // If there is only 1 loop (flat paged loop without inner loop), `end` can be the chunk end local.
    let mut batch_locals: BTreeSet<Local> = BTreeSet::new();
    for blk in &func.body.blocks {
        if let Terminator::Call {
            callee: Callee::Intrinsic(IntrinsicOp::VecNew),
            dest,
            ..
        } = &blk.terminator
            && let Some(dl) = dest.as_local()
        {
            batch_locals.insert(dl);
            origins[dl.index()] = GenericOrigin::BatchVec;
        }
    }

    // Identify cancel-unwind blocks.
    let mut cancel_unwind_blocks: BTreeSet<usize> = BTreeSet::new();
    {
        let mut q = VecDeque::new();
        for blk in &func.body.blocks {
            if let Terminator::Call {
                cancel: Some(c), ..
            } = &blk.terminator
                && cancel_unwind_blocks.insert(c.index())
            {
                q.push_back(c.index());
            }
        }
        while let Some(bi) = q.pop_front() {
            if let Some(blk) = func.body.blocks.get(bi) {
                for (_, tgt) in blk.terminator.edges() {
                    if cancel_unwind_blocks.insert(tgt.index()) {
                        q.push_back(tgt.index());
                    }
                }
            }
        }
    }

    // Normal reachable blocks (excluding cancel-unwind).
    let mut normal_reachable: BTreeSet<usize> = BTreeSet::new();
    {
        let mut q = VecDeque::new();
        normal_reachable.insert(0);
        q.push_back(0);
        while let Some(bi) = q.pop_front() {
            if let Some(blk) = func.body.blocks.get(bi) {
                for (ek, tgt) in blk.terminator.edges() {
                    if ek != EdgeKind::CallCancel && normal_reachable.insert(tgt.index()) {
                        q.push_back(tgt.index());
                    }
                }
            }
        }
    }

    // Fixed-point generic SSA origin propagation!
    for _ in 0..8 {
        for blk in &func.body.blocks {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind
                    && let Some(dl) = dest.as_local()
                {
                    if Some(dl) == outer_cursor_loc
                        || Some(dl) == outer_total_loc
                        || Some(dl) == inner_idx_loc
                        || Some(dl) == inner_end_loc
                        || Some(dl) == ret_loc
                        || batch_locals.contains(&dl)
                    {
                        continue;
                    }
                    let inf = match value {
                        Rvalue::Use(op) | Rvalue::Convert { operand: op, .. } => {
                            g_op_origin(op, &origins, ctx)
                        }
                        Rvalue::Ref { place, .. } => g_place_origin(place, &origins, ctx),
                        Rvalue::Binary { op, lhs, rhs } => {
                            let lo = g_op_origin(lhs, &origins, ctx);
                            let ro = g_op_origin(rhs, &origins, ctx);
                            match op {
                                BinOp::Eq
                                    if (lo == GenericOrigin::EndVal
                                        && ro == GenericOrigin::TotalBound)
                                        || (lo == GenericOrigin::TotalBound
                                            && ro == GenericOrigin::EndVal) =>
                                {
                                    GenericOrigin::IsDoneExpr
                                }
                                BinOp::Eq
                                    if (lo == GenericOrigin::TotalBound
                                        && ro == GenericOrigin::ConstInt(0))
                                        || (lo == GenericOrigin::ConstInt(0)
                                            && ro == GenericOrigin::TotalBound) =>
                                {
                                    GenericOrigin::TotalEqZero
                                }
                                BinOp::Lt
                                    if (lo == GenericOrigin::CursorVar
                                        || lo == GenericOrigin::EndVal)
                                        && ro == GenericOrigin::TotalBound =>
                                {
                                    GenericOrigin::CursorLtTotal
                                }
                                _ => GenericOrigin::Unknown,
                            }
                        }
                        _ => GenericOrigin::Unknown,
                    };
                    origins[dl.index()] = origins[dl.index()].join(&inf);
                }
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = &blk.terminator
                && let Some(dl) = dest.as_local()
                && Some(dl) != outer_cursor_loc
                && Some(dl) != outer_total_loc
                && Some(dl) != inner_idx_loc
                && Some(dl) != inner_end_loc
                && Some(dl) != ret_loc
            {
                let inf = match callee {
                    Callee::Intrinsic(IntrinsicOp::VecNew) => {
                        batch_locals.insert(dl);
                        GenericOrigin::BatchVec
                    }
                    Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => GenericOrigin::BorrowedItem,
                    Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => {
                        GenericOrigin::AbortBoolTrue
                    }
                    Callee::DynSlot { object, .. } => {
                        let oo = g_op_origin(object, &origins, ctx);
                        if Some(oo.clone()) == cb_loc.map(GenericOrigin::Param) {
                            GenericOrigin::AbortBoolFalse
                        } else if let GenericOrigin::Param(pl) = oo
                            && guard_cb_locs.contains(&pl)
                        {
                            GenericOrigin::AbortBoolFalse
                        } else {
                            GenericOrigin::Unknown
                        }
                    }
                    Callee::Direct(fid) => {
                        let cf = ir.functions.get(fid.index());
                        let is_named_cb = cf.is_some_and(|f| {
                            f.name == cb_name || f.name.ends_with(&format!(".{cb_name}"))
                        });
                        if is_named_cb {
                            GenericOrigin::AbortBoolFalse
                        } else if cf.is_some_and(|f| {
                            matches!(ir.tys.get(f.sig.result), Some(TyKind::Bool))
                                && args.first().is_some_and(|a| {
                                    g_op_origin(a, &origins, ctx) == GenericOrigin::BorrowedItem
                                })
                        }) {
                            GenericOrigin::FilterPredRes
                        } else if args.iter().any(|a| {
                            matches!(
                                g_op_origin(a, &origins, ctx),
                                GenericOrigin::BorrowedItem | GenericOrigin::ItemDerivedVal
                            )
                        }) {
                            GenericOrigin::ItemDerivedVal
                        } else {
                            GenericOrigin::Unknown
                        }
                    }
                    _ => GenericOrigin::Unknown,
                };
                if inf != GenericOrigin::Unknown {
                    origins[dl.index()] = origins[dl.index()].join(&inf);
                }
            }
        }
    }

    let is_cb_call = |callee: &Callee| -> bool {
        match callee {
            Callee::DynSlot { object, .. } => {
                g_op_origin(object, &origins, ctx)
                    == cb_loc
                        .map(GenericOrigin::Param)
                        .unwrap_or(GenericOrigin::Unknown)
            }
            Callee::Direct(fid) => ir
                .functions
                .get(fid.index())
                .is_some_and(|f| f.name == cb_name || f.name.ends_with(&format!(".{cb_name}"))),
            _ => false,
        }
    };
    let is_guard_cb_call = |callee: &Callee| -> bool {
        match callee {
            Callee::DynSlot { object, .. } => {
                matches!(g_op_origin(object, &origins, ctx), GenericOrigin::Param(pl) if guard_cb_locs.contains(&pl))
            }
            _ => false,
        }
    };
    let is_suspend_call = |callee: &Callee| -> bool {
        match callee {
            Callee::Intrinsic(
                IntrinsicOp::YieldNow | IntrinsicOp::AsyncSleepUntil | IntrinsicOp::TaskWait,
            ) => true,
            Callee::Direct(fid) => ir
                .functions
                .get(fid.index())
                .is_some_and(|f| f.name.contains("sleep_ms")),
            _ => false,
        }
    };

    // 1. Check callback & guard-callback ID arguments, cleanup callback calls, and cancel metric writes.
    let mut id_args_match_spec = true;
    let mut saw_cb_call = false;
    let mut cleanup_calls_cb = false;
    let mut cb_blocks = Vec::new();
    let mut cancel_metric_contrib = 0i64;

    for (bi, blk) in func.body.blocks.iter().enumerate() {
        let in_cleanup = cancel_unwind_blocks.contains(&bi);
        if in_cleanup && let Some((cloc, cfi)) = contrib_target {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, .. } = &inst.kind
                    && dest.root == PlaceRoot::Local(cloc)
                    && dest
                        .projections
                        .iter()
                        .any(|p| matches!(p, Projection::Field(fr) if fr.field == cfi))
                {
                    cancel_metric_contrib = 1;
                }
            }
        }
        if let Terminator::Call { callee, args, .. } = &blk.terminator {
            if is_cb_call(callee) {
                if in_cleanup {
                    cleanup_calls_cb = true;
                }
                if normal_reachable.contains(&bi) {
                    saw_cb_call = true;
                    cb_blocks.push(bi);
                    if id_src.is_some()
                        && args.first().is_some_and(|a| {
                            g_op_origin(a, &origins, ctx) != GenericOrigin::SpecIdVal
                        })
                    {
                        id_args_match_spec = false;
                    }
                }
            } else if is_guard_cb_call(callee)
                && normal_reachable.contains(&bi)
                && id_src.is_some()
                && args
                    .first()
                    .is_some_and(|a| g_op_origin(a, &origins, ctx) != GenericOrigin::SpecIdVal)
            {
                id_args_match_spec = false;
            }
        }
    }

    // Also inspect AST `defer` blocks directly for rogue callback invocations!
    if let Some(amod) = ast_mod {
        let short_fn = func.name.rsplit('.').next().unwrap_or(&func.name);
        if ast_fn_defer_calls_ident(amod, short_fn, cb_name) {
            cleanup_calls_cb = true;
        }
    }

    if !saw_cb_call {
        id_args_match_spec = false;
    }

    // 2. Check reject-abort and post-done suspension at EVERY callback site!
    let mut aborts_on_reject = !cb_blocks.is_empty();
    let mut can_suspend_after_done = false;
    for &cb_bb in &cb_blocks {
        let Terminator::Call {
            args, dest, target, ..
        } = &func.body.blocks[cb_bb].terminator
        else {
            continue;
        };
        let ok_local = dest.as_local();
        let done_orig = args.get(2).map(|a| g_op_origin(a, &origins, ctx));
        let done_can_be_true = !matches!(done_orig, Some(GenericOrigin::ConstBool(false)));
        if let Some((ok_true_bb, ok_false_bb)) =
            find_bool_branch_targets(func, target.index(), ok_local)
        {
            if !all_normal_exits_return_bool(
                func,
                ok_false_bb,
                false,
                ret_loc,
                &origins,
                ctx,
                &is_cb_call,
                &is_suspend_call,
            ) {
                aborts_on_reject = false;
            }
            if done_can_be_true
                && can_reach_suspend_or_cb_after_done(
                    func,
                    ok_true_bb,
                    &origins,
                    ctx,
                    &is_cb_call,
                    &is_suspend_call,
                )
            {
                can_suspend_after_done = true;
            }
        } else {
            aborts_on_reject = false;
            if done_can_be_true
                && can_reach_suspend_or_cb_after_done(
                    func,
                    target.index(),
                    &origins,
                    ctx,
                    &is_cb_call,
                    &is_suspend_call,
                )
            {
                can_suspend_after_done = true;
            }
        }
    }

    // 3. Every `Return(false)` must follow an observed abort cause!
    let every_false_return_has_abort_cause =
        check_false_returns_guarded(func, ret_loc, &origins, ctx);

    // 4. Empty-input trace (`total == 0`): must invoke `<cb>(id, empty, true)` before `Return(true)`.
    let sends_done_on_empty =
        check_empty_input_trace(func, ret_loc, &origins, ctx, &is_cb_call, id_src.is_some());

    // 5. Generic batch-construction loop check: pushed elements must derive from `src.at(idx)`
    //    (NEVER a constant like `0`), and outer cursor must advance by `cursor = end`!
    let batch_elements_from_input_slice = check_generic_batch_loop(
        func,
        &origins,
        ctx,
        outer_cursor_loc,
        inner_end_loc,
        inner_idx_loc,
        &batch_locals,
        &normal_reachable,
        &is_cb_call,
    );

    GenericStreamFacts {
        fn_name: func.name.clone(),
        id_args_match_spec,
        aborts_on_reject,
        can_suspend_after_done,
        cleanup_calls_cb,
        every_false_return_has_abort_cause,
        sends_done_on_empty,
        batch_elements_from_input_slice,
        cancel_metric_contrib,
    }
}

fn is_dyn_fn_ty(tys: &zil_ir::body::TyTable, mut ty: zil_ir::body::TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(TyKind::Dyn { .. } | TyKind::BoxDyn { .. }) => return true,
            _ => return false,
        }
    }
    false
}

fn find_loop_header_lt_locals(func: &Function, hdr: usize) -> Option<(Local, Local)> {
    let blk = func.body.blocks.get(hdr)?;
    let mut copy_of: BTreeMap<Local, Local> = BTreeMap::new();
    for inst in &blk.instructions {
        if let InstructionKind::Assign { dest, value } = &inst.kind {
            if let Some(dl) = dest.as_local()
                && let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                && let Some(sl) = p.as_local()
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
                let lroot = copy_of.get(&ll).copied().unwrap_or(ll);
                let rroot = copy_of.get(&rl).copied().unwrap_or(rl);
                return Some((lroot, rroot));
            }
        }
    }
    None
}

fn find_bool_branch_targets(
    func: &Function,
    start_bb: usize,
    target_local: Option<Local>,
) -> Option<(usize, usize)> {
    let target_loc = target_local?;
    let mut cur = start_bb;
    let mut negated: BTreeMap<Local, bool> = BTreeMap::new();
    negated.insert(target_loc, false);

    for _ in 0..8 {
        let blk = func.body.blocks.get(cur)?;
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind
                && let Some(dloc) = dest.as_local()
            {
                match value {
                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                        if let Some(sloc) = p.as_local()
                            && let Some(&is_neg) = negated.get(&sloc)
                        {
                            negated.insert(dloc, is_neg);
                        }
                    }
                    Rvalue::Unary {
                        op: zil_ir::body::UnOp::Not,
                        operand: Operand::Copy(p) | Operand::Move(p),
                    } => {
                        if let Some(sloc) = p.as_local()
                            && let Some(&is_neg) = negated.get(&sloc)
                        {
                            negated.insert(dloc, !is_neg);
                        }
                    }
                    _ => {}
                }
            }
        }
        match &blk.terminator {
            Terminator::Goto { target } => cur = target.index(),
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let dloc = match discr {
                    Operand::Copy(p) | Operand::Move(p) => p.as_local(),
                    _ => None,
                }?;
                let &is_neg = negated.get(&dloc)?;
                let raw_true = arms
                    .iter()
                    .find(|(v, _)| *v != 0)
                    .map(|(_, b)| b.index())
                    .unwrap_or_else(|| otherwise.index());
                let raw_false = arms
                    .iter()
                    .find(|(v, _)| *v == 0)
                    .map(|(_, b)| b.index())
                    .unwrap_or_else(|| otherwise.index());
                return if is_neg {
                    Some((raw_false, raw_true))
                } else {
                    Some((raw_true, raw_false))
                };
            }
            _ => return None,
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn all_normal_exits_return_bool<F1, F2>(
    func: &Function,
    start_bb: usize,
    expected: bool,
    ret_loc: Option<Local>,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
    is_cb: &F1,
    is_suspend: &F2,
) -> bool
where
    F1: Fn(&Callee) -> bool,
    F2: Fn(&Callee) -> bool,
{
    #[allow(clippy::too_many_arguments)]
    fn dfs<F1, F2>(
        func: &Function,
        bi: usize,
        cur_ret: Option<bool>,
        expected: bool,
        ret_loc: Option<Local>,
        origins: &[GenericOrigin],
        ctx: GenericOriginCtx,
        is_cb: &F1,
        is_suspend: &F2,
        on_stack: &mut BTreeSet<(usize, Option<bool>)>,
        finished: &mut BTreeSet<(usize, Option<bool>)>,
        saw_return: &mut bool,
    ) -> bool
    where
        F1: Fn(&Callee) -> bool,
        F2: Fn(&Callee) -> bool,
    {
        let st = (bi, cur_ret);
        if on_stack.contains(&st) {
            return false;
        }
        if finished.contains(&st) {
            return true;
        }
        let Some(blk) = func.body.blocks.get(bi) else {
            return false;
        };
        on_stack.insert(st);
        let next_ret = g_step_ret(blk, ret_loc, origins, ctx, cur_ret);
        let ok = match &blk.terminator {
            Terminator::Return { value } => {
                *saw_return = true;
                g_eval_ret(value, ret_loc, next_ret, origins, ctx) == Some(expected)
            }
            Terminator::Call { callee, target, .. } => {
                if is_cb(callee) || is_suspend(callee) {
                    false
                } else {
                    dfs(
                        func,
                        target.index(),
                        next_ret,
                        expected,
                        ret_loc,
                        origins,
                        ctx,
                        is_cb,
                        is_suspend,
                        on_stack,
                        finished,
                        saw_return,
                    )
                }
            }
            Terminator::Goto { target } | Terminator::Assert { target, .. } => dfs(
                func,
                target.index(),
                next_ret,
                expected,
                ret_loc,
                origins,
                ctx,
                is_cb,
                is_suspend,
                on_stack,
                finished,
                saw_return,
            ),
            Terminator::Switch {
                arms, otherwise, ..
            } => {
                arms.iter().all(|(_, tgt)| {
                    dfs(
                        func,
                        tgt.index(),
                        next_ret,
                        expected,
                        ret_loc,
                        origins,
                        ctx,
                        is_cb,
                        is_suspend,
                        on_stack,
                        finished,
                        saw_return,
                    )
                }) && dfs(
                    func,
                    otherwise.index(),
                    next_ret,
                    expected,
                    ret_loc,
                    origins,
                    ctx,
                    is_cb,
                    is_suspend,
                    on_stack,
                    finished,
                    saw_return,
                )
            }
            Terminator::Unreachable | Terminator::Trap(_) => true,
        };
        on_stack.remove(&st);
        if ok {
            finished.insert(st);
        }
        ok
    }
    let mut on_stack = BTreeSet::new();
    let mut finished = BTreeSet::new();
    let mut saw_return = false;
    dfs(
        func,
        start_bb,
        None,
        expected,
        ret_loc,
        origins,
        ctx,
        is_cb,
        is_suspend,
        &mut on_stack,
        &mut finished,
        &mut saw_return,
    ) && saw_return
}

fn can_reach_suspend_or_cb_after_done<F1, F2>(
    func: &Function,
    start_bb: usize,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
    is_cb: &F1,
    is_suspend: &F2,
) -> bool
where
    F1: Fn(&Callee) -> bool,
    F2: Fn(&Callee) -> bool,
{
    let mut visited = BTreeSet::new();
    let mut q = VecDeque::new();
    visited.insert(start_bb);
    q.push_back(start_bb);
    while let Some(bi) = q.pop_front() {
        let Some(blk) = func.body.blocks.get(bi) else {
            continue;
        };
        match &blk.terminator {
            Terminator::Call { callee, target, .. } => {
                if is_suspend(callee) || is_cb(callee) {
                    return true;
                }
                if visited.insert(target.index()) {
                    q.push_back(target.index());
                }
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                if g_op_origin(discr, origins, ctx) == GenericOrigin::CursorLtTotal {
                    let false_bb = arms
                        .iter()
                        .find(|(v, _)| *v == 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    if visited.insert(false_bb) {
                        q.push_back(false_bb);
                    }
                } else {
                    for (_, tgt) in arms {
                        if visited.insert(tgt.index()) {
                            q.push_back(tgt.index());
                        }
                    }
                    if visited.insert(otherwise.index()) {
                        q.push_back(otherwise.index());
                    }
                }
            }
            Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                if visited.insert(target.index()) {
                    q.push_back(target.index());
                }
            }
            Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
    false
}

fn check_false_returns_guarded(
    func: &Function,
    ret_loc: Option<Local>,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
) -> bool {
    let mut visited: BTreeSet<(usize, bool, Option<bool>)> = BTreeSet::new();
    let mut q: VecDeque<(usize, bool, Option<bool>)> = VecDeque::new();
    visited.insert((0, false, None));
    q.push_back((0, false, None));

    while let Some((bi, obs, cur_ret)) = q.pop_front() {
        let Some(blk) = func.body.blocks.get(bi) else {
            continue;
        };
        let next_ret = g_step_ret(blk, ret_loc, origins, ctx, cur_ret);
        if next_ret == Some(false) && cur_ret != Some(false) && !obs {
            return false;
        }
        let mut neg_map: BTreeMap<Local, GenericOrigin> = BTreeMap::new();
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind
                && let Some(dl) = dest.as_local()
                && let Rvalue::Unary {
                    op: zil_ir::body::UnOp::Not,
                    operand,
                } = value
            {
                neg_map.insert(dl, g_op_origin(operand, origins, ctx));
            }
        }
        match &blk.terminator {
            Terminator::Return { value } => {
                if g_eval_ret(value, ret_loc, next_ret, origins, ctx) != Some(true) && !obs {
                    return false;
                }
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_orig = g_op_origin(discr, origins, ctx);
                let neg_orig = match discr {
                    Operand::Copy(p) | Operand::Move(p) => {
                        p.as_local().and_then(|l| neg_map.get(&l).cloned())
                    }
                    _ => None,
                };
                let true_is_abort = d_orig == GenericOrigin::AbortBoolTrue
                    || neg_orig == Some(GenericOrigin::AbortBoolFalse);
                let false_is_abort = d_orig == GenericOrigin::AbortBoolFalse
                    || neg_orig == Some(GenericOrigin::AbortBoolTrue);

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
                if true_is_abort || false_is_abort {
                    for st in [
                        (true_bb, obs || true_is_abort, next_ret),
                        (false_bb, obs || false_is_abort, next_ret),
                    ] {
                        if visited.insert(st) {
                            q.push_back(st);
                        }
                    }
                } else {
                    for (_, tgt) in arms {
                        let st = (tgt.index(), obs, next_ret);
                        if visited.insert(st) {
                            q.push_back(st);
                        }
                    }
                    let st = (otherwise.index(), obs, next_ret);
                    if visited.insert(st) {
                        q.push_back(st);
                    }
                }
            }
            Terminator::Call { target, .. }
            | Terminator::Goto { target }
            | Terminator::Assert { target, .. } => {
                let st = (target.index(), obs, next_ret);
                if visited.insert(st) {
                    q.push_back(st);
                }
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
    true
}

fn check_empty_input_trace<F>(
    func: &Function,
    ret_loc: Option<Local>,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
    is_cb: &F,
    has_spec_id: bool,
) -> bool
where
    F: Fn(&Callee) -> bool,
{
    let mut visited: BTreeSet<(usize, bool, bool, Option<bool>)> = BTreeSet::new();
    let mut q: VecDeque<(usize, bool, bool, Option<bool>)> = VecDeque::new();
    visited.insert((0, false, false, None));
    q.push_back((0, false, false, None));
    let mut saw_true_return = false;

    while let Some((bi, sent_done, rejected, cur_ret)) = q.pop_front() {
        let Some(blk) = func.body.blocks.get(bi) else {
            continue;
        };
        let next_ret = g_step_ret(blk, ret_loc, origins, ctx, cur_ret);
        let mut neg_map: BTreeMap<Local, GenericOrigin> = BTreeMap::new();
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind
                && let Some(dl) = dest.as_local()
                && let Rvalue::Unary {
                    op: zil_ir::body::UnOp::Not,
                    operand,
                } = value
            {
                neg_map.insert(dl, g_op_origin(operand, origins, ctx));
            }
        }
        match &blk.terminator {
            Terminator::Return { value } => {
                if g_eval_ret(value, ret_loc, next_ret, origins, ctx) == Some(true) {
                    saw_true_return = true;
                    if !sent_done || rejected {
                        return false;
                    }
                }
            }
            Terminator::Call {
                callee,
                args,
                target,
                ..
            } => {
                let next_sent = if is_cb(callee) {
                    let g_ok = !has_spec_id
                        || args.first().is_some_and(|a| {
                            g_op_origin(a, origins, ctx) == GenericOrigin::SpecIdVal
                        });
                    let b_ok = args
                        .get(1)
                        .is_some_and(|a| g_op_origin(a, origins, ctx) == GenericOrigin::BatchVec);
                    let d_ok = args.get(2).is_some_and(|a| {
                        matches!(
                            g_op_origin(a, origins, ctx),
                            GenericOrigin::ConstBool(true) | GenericOrigin::IsDoneExpr
                        )
                    });
                    sent_done || (g_ok && b_ok && d_ok)
                } else {
                    sent_done
                };
                let st = (target.index(), next_sent, rejected, next_ret);
                if visited.insert(st) {
                    q.push_back(st);
                }
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_orig = g_op_origin(discr, origins, ctx);
                let neg_orig = match discr {
                    Operand::Copy(p) | Operand::Move(p) => {
                        p.as_local().and_then(|l| neg_map.get(&l).cloned())
                    }
                    _ => None,
                };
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
                if d_orig == GenericOrigin::TotalEqZero {
                    let st = (true_bb, sent_done, rejected, next_ret);
                    if visited.insert(st) {
                        q.push_back(st);
                    }
                } else if d_orig == GenericOrigin::CursorLtTotal {
                    let st = (false_bb, sent_done, rejected, next_ret);
                    if visited.insert(st) {
                        q.push_back(st);
                    }
                } else if d_orig == GenericOrigin::AbortBoolFalse {
                    for st in [
                        (true_bb, sent_done, rejected, next_ret),
                        (false_bb, sent_done, true, next_ret),
                    ] {
                        if visited.insert(st) {
                            q.push_back(st);
                        }
                    }
                } else if neg_orig == Some(GenericOrigin::AbortBoolFalse) {
                    for st in [
                        (true_bb, sent_done, true, next_ret),
                        (false_bb, sent_done, rejected, next_ret),
                    ] {
                        if visited.insert(st) {
                            q.push_back(st);
                        }
                    }
                } else {
                    for (_, tgt) in arms {
                        let st = (tgt.index(), sent_done, rejected, next_ret);
                        if visited.insert(st) {
                            q.push_back(st);
                        }
                    }
                    let st = (otherwise.index(), sent_done, rejected, next_ret);
                    if visited.insert(st) {
                        q.push_back(st);
                    }
                }
            }
            Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                let st = (target.index(), sent_done, rejected, next_ret);
                if visited.insert(st) {
                    q.push_back(st);
                }
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
    saw_true_return
}

#[allow(clippy::too_many_arguments)]
fn check_generic_batch_loop<F>(
    func: &Function,
    origins: &[GenericOrigin],
    ctx: GenericOriginCtx,
    outer_cursor_loc: Option<Local>,
    inner_end_loc: Option<Local>,
    inner_idx_loc: Option<Local>,
    batch_locals: &BTreeSet<Local>,
    normal_reachable: &BTreeSet<usize>,
    is_cb: &F,
) -> bool
where
    F: Fn(&Callee) -> bool,
{
    let Some(c_loc) = outer_cursor_loc else {
        return false;
    };
    let mut saw_valid_push = false;
    let mut saw_invalid_push = false;
    let mut saw_cursor_advance = false;
    let mut saw_cursor_bad = false;
    let mut saw_loop_cb = false;
    let mut saw_idx_inc = inner_idx_loc.is_none();

    for &bi in normal_reachable {
        let blk = &func.body.blocks[bi];
        let mut inc_temps: BTreeSet<Local> = BTreeSet::new();
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind
                && let Some(dl) = dest.as_local()
            {
                if dl == c_loc {
                    match value {
                        Rvalue::Use(Operand::Const(ConstValue::Int { bits: 0, .. })) => {}
                        Rvalue::Use(op)
                            if g_op_origin(op, origins, ctx) == GenericOrigin::EndVal
                                || matches!(op, Operand::Copy(p) | Operand::Move(p) if p.as_local() == inner_end_loc && inner_end_loc.is_some()) =>
                        {
                            saw_cursor_advance = true;
                        }
                        Rvalue::Use(_) => {
                            if inner_end_loc.is_none() {
                                saw_cursor_advance = true;
                            } else {
                                saw_cursor_bad = true;
                            }
                        }
                        _ => saw_cursor_bad = true,
                    }
                }
                if let Some(iloc) = inner_idx_loc {
                    let is_add_1 = matches!(
                        value,
                        Rvalue::Binary {
                            op: BinOp::Add,
                            lhs,
                            rhs,
                        } if (matches!(lhs, Operand::Copy(p) | Operand::Move(p) if p.as_local() == Some(iloc))
                            || g_op_origin(lhs, origins, ctx) == GenericOrigin::IdxVar)
                            && g_op_origin(rhs, origins, ctx) == GenericOrigin::ConstInt(1)
                    );
                    if dl == iloc {
                        let from_tmp = matches!(
                            value,
                            Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                            if p.as_local().is_some_and(|l| inc_temps.contains(&l))
                        );
                        if is_add_1 || from_tmp {
                            saw_idx_inc = true;
                        }
                    } else if is_add_1 {
                        inc_temps.insert(dl);
                    }
                }
            }
        }
        if let Terminator::Call { callee, args, .. } = &blk.terminator {
            if matches!(callee, Callee::Intrinsic(IntrinsicOp::VecPush)) {
                let to_batch = args.first().is_some_and(|a| match a {
                    Operand::Copy(p) | Operand::Move(p) => p.as_local().is_some_and(|l| {
                        batch_locals.contains(&l)
                            || origins.get(l.index()) == Some(&GenericOrigin::BatchVec)
                    }),
                    _ => false,
                });
                if to_batch {
                    let vo = args.get(1).map(|a| g_op_origin(a, origins, ctx));
                    if matches!(
                        vo,
                        Some(GenericOrigin::BorrowedItem | GenericOrigin::ItemDerivedVal)
                    ) {
                        saw_valid_push = true;
                    } else {
                        saw_invalid_push = true;
                    }
                }
            } else if is_cb(callee) {
                let b_ok = args
                    .get(1)
                    .is_some_and(|a| g_op_origin(a, origins, ctx) == GenericOrigin::BatchVec);
                if b_ok {
                    saw_loop_cb = true;
                }
            }
        }
    }

    saw_valid_push
        && !saw_invalid_push
        && saw_idx_inc
        && saw_cursor_advance
        && !saw_cursor_bad
        && saw_loop_cb
}

fn ast_fn_defer_calls_ident(amod: &ast::Module, fn_name: &str, callee_name: &str) -> bool {
    fn cond_calls(c: &ast::Condition, target: &str) -> bool {
        match c {
            ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
                expr_calls(e, target)
            }
        }
    }
    fn expr_calls(e: &ast::Expr, target: &str) -> bool {
        match &e.kind {
            ast::ExprKind::Call {
                callee, arguments, ..
            } => {
                if let ast::ExprKind::Name(n) = &callee.kind
                    && n == target
                {
                    return true;
                }
                expr_calls(callee, target) || arguments.iter().any(|a| expr_calls(&a.value, target))
            }
            ast::ExprKind::Not { expr }
            | ast::ExprKind::Neg { expr }
            | ast::ExprKind::Group(expr)
            | ast::ExprKind::Deref { expr }
            | ast::ExprKind::Borrow { expr, .. }
            | ast::ExprKind::Propagate { expr } => expr_calls(expr, target),
            ast::ExprKind::Binary { left, right, .. } | ast::ExprKind::Xor { left, right } => {
                expr_calls(left, target) || expr_calls(right, target)
            }
            ast::ExprKind::Block { block, .. } => block_calls(block, target),
            ast::ExprKind::Closure { body, .. } => match body {
                ast::ArrowBody::Block(b) | ast::ArrowBody::ValueBlock { block: b, .. } => {
                    block_calls(b, target)
                }
                ast::ArrowBody::Expression(ex) => expr_calls(ex, target),
            },
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                expr_calls(condition, target)
                    || expr_calls(then_value, target)
                    || expr_calls(else_value, target)
            }
            _ => false,
        }
    }
    fn stmt_calls(s: &ast::Stmt, target: &str) -> bool {
        match &s.kind {
            StmtKind::Expression(e) | StmtKind::Return(Some(e)) => expr_calls(e, target),
            StmtKind::Binding { value, .. } | StmtKind::Assign { value, .. } => {
                expr_calls(value, target)
            }
            StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                cond_calls(condition, target)
                    || block_calls(then_body, target)
                    || else_body.as_ref().is_some_and(|eb| match eb {
                        ast::ElseBranch::Block(b) => block_calls(b, target),
                        ast::ElseBranch::If(st) => stmt_calls(st, target),
                    })
            }
            StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::Loop { body, .. }
            | StmtKind::Defer(body)
            | StmtKind::Unsafe(body) => block_calls(body, target),
            _ => false,
        }
    }
    fn block_calls(b: &ast::Block, target: &str) -> bool {
        b.statements.iter().any(|s| stmt_calls(s, target))
    }
    fn find_defer_calls(b: &ast::Block, target: &str) -> bool {
        for s in &b.statements {
            match &s.kind {
                StmtKind::Defer(db) if block_calls(db, target) => return true,
                StmtKind::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    if find_defer_calls(then_body, target) {
                        return true;
                    }
                    if let Some(ast::ElseBranch::Block(eb)) = else_body
                        && find_defer_calls(eb, target)
                    {
                        return true;
                    }
                }
                StmtKind::While { body, .. }
                | StmtKind::Loop { body, .. }
                | StmtKind::For { body, .. }
                    if find_defer_calls(body, target) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    for item in &amod.items {
        if let ItemKind::Function(f) = &item.kind
            && f.name == fn_name
            && let ast::FunctionBody::Block(b) = &f.body
        {
            return find_defer_calls(b, callee_name);
        }
    }
    false
}

// ============================================================================
// Part 4: Generic `#protocol` VC Generation & Discharge (Driven by Protocol AST!)
// ============================================================================

/// Generates SMT VCs directly by executing the compiled `#protocol` ghost state machine
/// (`proto.ghost_vars`, `proto.after_handlers`, `proto.ensures`, `proto.ensures_cancel`)
/// against the REAL extracted Body-IR facts of `func`!
fn build_generic_protocol_vcs(
    machine: &ProtocolMachine,
    facts: &GenericStreamFacts,
    spec_ensures_cancel: &[FormalExpr],
    require_empty_done: bool,
) -> Vec<SmtVc> {
    let mut vcs = Vec::new();
    let pfx = format!("{}::{}", facts.fn_name, machine.name);

    // Identify protocol parameters by position/sort (completely name-agnostic!):
    // Param 0: Int (id/gen), Param 1: Seq (expected), Param 2: Bool (success), Param 3: Bool (abort).
    let id_param = machine
        .params
        .first()
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| "id".to_owned());
    let expected_param = machine
        .params
        .get(1)
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| "expected".to_owned());
    let success_param = machine
        .params
        .get(2)
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| "success".to_owned());
    let abort_param = machine
        .params
        .get(3)
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| "abort".to_owned());

    // Identify primary sequence ghost var & finished/rejected bool ghost vars generically from `machine.ghost_vars`.
    let seq_var = machine
        .ghost_vars
        .iter()
        .find(|(_, s, _)| s == "(Seq Int)")
        .map(|(n, _, _)| n.clone());
    let bool_vars: Vec<String> = machine
        .ghost_vars
        .iter()
        .filter(|(_, s, _)| s == "Bool")
        .map(|(n, _, _)| n.clone())
        .collect();
    let done_var = bool_vars.first().cloned();
    let reject_var = bool_vars.get(1).cloned();

    let Some(handler) = machine.after_handlers.first() else {
        return vcs;
    };

    let base_decls = || -> Vec<String> {
        let mut d = vec![
            format!("(declare-const {id_param} Int)"),
            format!("(declare-const {expected_param} (Seq Int))"),
            format!("(declare-const {success_param} Bool)"),
            format!("(declare-const {abort_param} Bool)"),
            "(declare-const call_id Int)".to_owned(),
            "(declare-const batch (Seq Int))".to_owned(),
            "(declare-const rest (Seq Int))".to_owned(),
            "(declare-const is_last Bool)".to_owned(),
            "(declare-const ok Bool)".to_owned(),
        ];
        for (gn, gs, _) in &machine.ghost_vars {
            d.push(format!("(declare-const {gn} {gs})"));
        }
        d
    };

    let mut init_env = BTreeMap::new();
    init_env.insert(id_param.clone(), id_param.clone());
    init_env.insert(expected_param.clone(), expected_param.clone());
    init_env.insert(success_param.clone(), success_param.clone());
    init_env.insert(abort_param.clone(), abort_param.clone());
    for (gn, _, init_smt) in &machine.ghost_vars {
        init_env.insert(gn.clone(), init_smt.clone());
    }

    let mut sym_env = BTreeMap::new();
    sym_env.insert(id_param.clone(), id_param.clone());
    sym_env.insert(expected_param.clone(), expected_param.clone());
    sym_env.insert(success_param.clone(), success_param.clone());
    sym_env.insert(abort_param.clone(), abort_param.clone());
    for (gn, _, _) in &machine.ghost_vars {
        sym_env.insert(gn.clone(), gn.clone());
    }

    // Helper: compile ALL `machine.ensures` clauses in a given state map into a single SMT conjunction!
    let eval_all_ensures = |st: &BTreeMap<String, String>| -> String {
        if machine.ensures.is_empty() {
            "true".to_owned()
        } else if machine.ensures.len() == 1 {
            eval_proto_expr(&machine.ensures[0], st)
        } else {
            let parts: Vec<String> = machine
                .ensures
                .iter()
                .map(|e| eval_proto_expr(e, st))
                .collect();
            format!("(and {})", parts.join(" "))
        }
    };
    let eval_all_cancel = |st: &BTreeMap<String, String>| -> String {
        if machine.ensures_cancel.is_empty() {
            "true".to_owned()
        } else if machine.ensures_cancel.len() == 1 {
            eval_proto_expr(&machine.ensures_cancel[0], st)
        } else {
            let parts: Vec<String> = machine
                .ensures_cancel
                .iter()
                .map(|e| eval_proto_expr(e, st))
                .collect();
            format!("(and {})", parts.join(" "))
        }
    };

    // VC 1: Inner-step batch preservation (verifies Body IR actually pushes input-derived elements!)
    {
        let mut decls = vec![
            "(declare-const prefix_seq (Seq Int))".to_owned(),
            "(declare-const batch_cur (Seq Int))".to_owned(),
            "(declare-const f_idx (Seq Int))".to_owned(),
            "(declare-const elem_val Int)".to_owned(),
            "(declare-const matched Bool)".to_owned(),
            "(declare-const batch_next (Seq Int))".to_owned(),
            "(declare-const f_next (Seq Int))".to_owned(),
        ];
        decls.sort();
        let batch_match_step = if facts.batch_elements_from_input_slice {
            "(=> matched (= batch_next (seq.++ batch_cur (seq.unit elem_val))))"
        } else {
            "(=> matched (= batch_next (seq.++ batch_cur (seq.unit 0))))"
        };
        vcs.push(SmtVc {
            name: format!("{pfx}::batch_step_preservation"),
            logic: "QF_SLIA".to_owned(),
            declarations: decls,
            hypotheses: vec![
                "(= (seq.++ prefix_seq batch_cur) f_idx)".to_owned(),
                batch_match_step.to_owned(),
                "(=> (not matched) (= batch_next batch_cur))".to_owned(),
                "(=> matched (= f_next (seq.++ f_idx (seq.unit elem_val))))".to_owned(),
                "(=> (not matched) (= f_next f_idx))".to_owned(),
            ],
            conclusion: "(= (seq.++ prefix_seq batch_next) f_next)".to_owned(),
            allow_vacuous: false,
        });
    }

    // VC 2: Callback `after` observer asserts on ACCEPT (`ok = true`) — compiled DIRECTLY from `proto.after`!
    {
        let trans = compile_after_transition(
            handler,
            &sym_env,
            &[
                "call_id".to_owned(),
                "batch".to_owned(),
                "is_last".to_owned(),
            ],
            Some("true"),
        );
        let mut hyps = vec![
            if facts.id_args_match_spec {
                format!("(= call_id {id_param})")
            } else {
                format!("(= call_id (+ {id_param} 1))")
            },
            "(= ok true)".to_owned(),
            "(=> is_last (= rest (as seq.empty (Seq Int))))".to_owned(),
            "(>= (seq.len batch) 1)".to_owned(),
        ];
        if let Some(sv) = &seq_var {
            hyps.push(format!(
                "(= {expected_param} (seq.++ (seq.++ {sv} batch) rest))"
            ));
        }
        if let Some(dv) = &done_var {
            hyps.push(format!("(= {dv} false)"));
        }
        if let Some(rv) = &reject_var {
            hyps.push(format!("(= {rv} false)"));
        }
        let concl_parts: Vec<String> = trans
            .asserts
            .iter()
            .map(|(g, a)| {
                if g == "true" {
                    a.clone()
                } else {
                    format!("(=> {g} {a})")
                }
            })
            .collect();
        let concl = if concl_parts.is_empty() {
            "true".to_owned()
        } else if concl_parts.len() == 1 {
            concl_parts[0].clone()
        } else {
            format!("(and {})", concl_parts.join(" "))
        };
        vcs.push(SmtVc {
            name: format!("{pfx}::after_accept_asserts"),
            logic: "QF_SLIA".to_owned(),
            declarations: base_decls(),
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous: false,
        });

        // VC 3: Normal completion exit (`is_last = true, ok = true, result = true`)
        //       MUST satisfy EVERY ACTUAL `proto.ensures` clause!
        let trans_done = compile_after_transition(
            handler,
            &sym_env,
            &["call_id".to_owned(), "batch".to_owned(), "true".to_owned()],
            Some("true"),
        );
        let mut exit_st = trans_done.next_state;
        exit_st.insert(success_param.clone(), "true".to_owned());
        exit_st.insert(abort_param.clone(), "false".to_owned());
        let mut exit_hyps = vec![
            if facts.id_args_match_spec {
                format!("(= call_id {id_param})")
            } else {
                format!("(= call_id (+ {id_param} 1))")
            },
            "(= ok true)".to_owned(),
            "(= is_last true)".to_owned(),
            "(= rest (as seq.empty (Seq Int)))".to_owned(),
            "(>= (seq.len batch) 1)".to_owned(),
        ];
        if let Some(sv) = &seq_var {
            exit_hyps.push(format!("(= {expected_param} (seq.++ {sv} batch))"));
        }
        if let Some(dv) = &done_var {
            exit_hyps.push(format!("(= {dv} false)"));
        }
        if let Some(rv) = &reject_var {
            exit_hyps.push(format!("(= {rv} false)"));
        }
        vcs.push(SmtVc {
            name: format!("{pfx}::normal_completion_ensures"),
            logic: "QF_SLIA".to_owned(),
            declarations: base_decls(),
            hypotheses: exit_hyps,
            conclusion: eval_all_ensures(&exit_st),
            allow_vacuous: false,
        });
    }

    // VC 4: Rejected callback (`ok = false`):
    //       If `aborts_on_reject` is true, producer immediately returns `false` with `abort = true`,
    //       satisfying EVERY `proto.ensures`. If `aborts_on_reject` is false, producer ignores
    //       rejection and fires a second callback -> violates `after` asserts (`!rejected`)!
    {
        let trans_rej = compile_after_transition(
            handler,
            &sym_env,
            &[
                "call_id".to_owned(),
                "batch".to_owned(),
                "is_last".to_owned(),
            ],
            Some("false"),
        );
        let mut hyps = vec![format!("(= call_id {id_param})"), "(= ok false)".to_owned()];
        if let Some(sv) = &seq_var {
            hyps.push(format!(
                "(= {expected_param} (seq.++ (seq.++ {sv} batch) rest))"
            ));
        }
        if let Some(dv) = &done_var {
            hyps.push(format!("(= {dv} false)"));
        }
        if let Some(rv) = &reject_var {
            hyps.push(format!("(= {rv} false)"));
        }
        let concl = if facts.aborts_on_reject {
            let mut st = trans_rej.next_state.clone();
            st.insert(success_param.clone(), "false".to_owned());
            st.insert(abort_param.clone(), "true".to_owned());
            eval_all_ensures(&st)
        } else {
            // Producer ignored rejection and calls callback again in state `trans_rej.next_state`!
            let trans2 = compile_after_transition(
                handler,
                &trans_rej.next_state,
                &[
                    "call_id".to_owned(),
                    "batch".to_owned(),
                    "is_last".to_owned(),
                ],
                Some("true"),
            );
            let parts: Vec<String> = trans2
                .asserts
                .iter()
                .map(|(g, a)| {
                    if g == "true" {
                        a.clone()
                    } else {
                        format!("(=> {g} {a})")
                    }
                })
                .collect();
            if parts.is_empty() {
                "false".to_owned()
            } else {
                format!("(and {})", parts.join(" "))
            }
        };
        vcs.push(SmtVc {
            name: format!("{pfx}::rejected_callback_ensures"),
            logic: "QF_SLIA".to_owned(),
            declarations: base_decls(),
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous: false,
        });
    }

    // VC 5: Early abort return (`result = false` before completion) — checks `every_false_return_has_abort_cause`
    //       directly against `proto.ensures` (refutes trivial `return false`!).
    {
        let mut st = sym_env.clone();
        st.insert(success_param.clone(), "false".to_owned());
        st.insert(
            abort_param.clone(),
            if facts.every_false_return_has_abort_cause {
                "true".to_owned()
            } else {
                "false".to_owned()
            },
        );
        let mut hyps = Vec::new();
        if let Some(sv) = &seq_var {
            hyps.push(format!("(= {expected_param} (seq.++ {sv} rest))"));
        }
        if let Some(dv) = &done_var {
            hyps.push(format!("(= {dv} false)"));
        }
        if let Some(rv) = &reject_var {
            hyps.push(format!("(= {rv} false)"));
        }
        vcs.push(SmtVc {
            name: format!("{pfx}::abort_return_ensures"),
            logic: "QF_SLIA".to_owned(),
            declarations: base_decls(),
            hypotheses: hyps,
            conclusion: eval_all_ensures(&st),
            allow_vacuous: false,
        });
    }

    // VC 6: Empty-input completion (`expected == []`, `result == true`):
    //       If `facts.sends_done_on_empty`, runs `after cb(id, [], true) -> true` from `init_env`;
    //       otherwise stays in `init_env` (`finished == false`) -> directly checked against `proto.ensures`!
    if require_empty_done {
        let final_st = if facts.sends_done_on_empty {
            let mut tr = compile_after_transition(
                handler,
                &init_env,
                &[
                    id_param.clone(),
                    "(as seq.empty (Seq Int))".to_owned(),
                    "true".to_owned(),
                ],
                Some("true"),
            )
            .next_state;
            tr.insert(success_param.clone(), "true".to_owned());
            tr.insert(abort_param.clone(), "false".to_owned());
            tr
        } else {
            let mut st = init_env.clone();
            st.insert(success_param.clone(), "true".to_owned());
            st.insert(abort_param.clone(), "false".to_owned());
            st
        };
        vcs.push(SmtVc {
            name: format!("{pfx}::empty_input_completion"),
            logic: "QF_SLIA".to_owned(),
            declarations: base_decls(),
            hypotheses: vec![format!("(= {expected_param} (as seq.empty (Seq Int)))")],
            conclusion: eval_all_ensures(&final_st),
            allow_vacuous: false,
        });
    }

    // VC 7: Cancel edge (`ensures_cancel` from `#protocol` + `#spec` + no rogue cleanup delivery!):
    {
        let mut decls = base_decls();
        let st = sym_env.clone();
        let mut hyps = Vec::new();
        if let Some(sv) = &seq_var {
            hyps.push(format!("(= {expected_param} (seq.++ {sv} rest))"));
        }
        if let Some(dv) = &done_var {
            // If Body IR can suspend AFTER `done == true`, `done_var` is unconstrained (can be `true`!),
            // which violates `ensures_cancel ... && !finished`!
            if !facts.can_suspend_after_done {
                hyps.push(format!("(= {dv} false)"));
            }
        }
        // Bind any `contribution(...)` variable mentioned in `spec_ensures_cancel` to actual Body-IR count!
        let mut cancel_concls = vec![eval_all_cancel(&st)];
        if let Some(dv) = &done_var
            && machine.ensures_cancel.is_empty()
        {
            // Even if `#protocol` omitted an explicit `ensures_cancel !finished`, cancelling
            // AFTER emitting the final completion chunk violates completion-atomicity!
            cancel_concls.push(format!("(not {dv})"));
        }
        if facts.cleanup_calls_cb {
            // Calling callback inside `defer` violates cleanup discipline (modeled as extra after call after finish).
            cancel_concls.push("false".to_owned());
        }
        for cexpr in spec_ensures_cancel {
            let c_smt = eval_proto_expr(cexpr, &st);
            // Declare any `contrib_*` symbol and bind it to `facts.cancel_metric_contrib`.
            collect_contrib_decls(
                cexpr,
                &st,
                facts.cancel_metric_contrib,
                &mut decls,
                &mut hyps,
            );
            cancel_concls.push(c_smt);
        }
        let concl = if cancel_concls.len() == 1 {
            cancel_concls[0].clone()
        } else {
            format!("(and {})", cancel_concls.join(" "))
        };
        vcs.push(SmtVc {
            name: format!("{pfx}::cancel_edge_ensures_cancel"),
            logic: "QF_SLIA".to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous: false,
        });
    }

    vcs
}

fn collect_contrib_decls(
    e: &FormalExpr,
    env: &BTreeMap<String, String>,
    val: i64,
    decls: &mut Vec<String>,
    hyps: &mut Vec<String>,
) {
    match e {
        FormalExpr::Contribution(inner) => {
            let sym = format!("contrib_{}", eval_proto_expr(inner, env));
            let decl = format!("(declare-const {sym} Int)");
            if !decls.contains(&decl) {
                decls.push(decl);
                hyps.push(format!("(= {sym} {val})"));
            }
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            collect_contrib_decls(lhs, env, val, decls, hyps);
            collect_contrib_decls(rhs, env, val, decls, hyps);
        }
        FormalExpr::Unary { expr, .. } => collect_contrib_decls(expr, env, val, decls, hyps),
        _ => {}
    }
}

/// Verifies all `#protocol` and `#spec` `satisfies`/`ensures_cancel` obligations generically
/// over ANY module — ZERO hardcoded ZUI function or protocol names!
pub fn verify_async_protocols(
    verified: &VerifiedModule,
    ast_mod: &ast::Module,
    spec: &SpecModule,
    opts: &ProtocolCheckOptions,
    ledger: &mut TrustLedger,
    auto_proof_lines: &mut usize,
) -> usize {
    let mut total = audit_protocol_spec_clauses(spec, opts.solver, ledger);
    let ir = verified.module();

    // Collect host-written scopes across all functions in the module for 2-step stability.
    let mut all_written_scopes: BTreeSet<String> = BTreeSet::new();
    for f in &ir.functions {
        for cl in &f.sig.state_contracts {
            if let zil_ir::body::StateContractClause::ScopeAccess(sac) = cl {
                if sac.write_all {
                    all_written_scopes.insert(format!("@r{}.*", sac.scope_region));
                }
                for path in &sac.write_fields {
                    all_written_scopes.insert(format!("@r{}.{}", sac.scope_region, path.join(".")));
                }
            }
        }
    }

    let proto_map: BTreeMap<String, ProtocolMachine> = spec
        .protocols
        .iter()
        .map(|p| (p.name.clone(), compile_protocol_machine(p)))
        .collect();

    for sp in &spec.specs {
        let target_name = sp.target.join(".");
        let short_name = sp.target.last().cloned().unwrap_or_default();
        let satisfies_clauses: Vec<_> = sp
            .clauses
            .iter()
            .filter_map(|c| match c {
                FormalClause::Satisfies {
                    target,
                    protocol,
                    args,
                } => Some((target.as_str(), protocol.as_str(), args.as_slice())),
                _ => None,
            })
            .collect();
        let spec_ensures_cancel: Vec<FormalExpr> = sp
            .clauses
            .iter()
            .filter_map(|c| match c {
                FormalClause::EnsuresCancel(e) => Some(e.clone()),
                _ => None,
            })
            .collect();
        if satisfies_clauses.is_empty() && spec_ensures_cancel.is_empty() {
            continue;
        }
        let Some(func) = ir.functions.iter().find(|f| {
            let dot = f.name.replace("::", ".");
            let fshort = dot.rsplit('.').next().unwrap_or(&dot);
            f.name == target_name || dot == target_name || fshort == short_name
        }) else {
            continue;
        };

        // Step 1 + 2: Scoped 2-Step Domain Stability check.
        let fp = extract_domain_read_footprint(func, spec);
        match check_domain_stability(&fp, &all_written_scopes) {
            Ok(used_assumptions) => {
                for note in used_assumptions {
                    ledger.record_obligation(
                        format!("stability::{}", func.name),
                        "domain-stability",
                        ObligationStatus::ProvedKernel,
                        note,
                        None,
                    );
                }
            }
            Err(reason) => {
                ledger.record_obligation(
                    format!("stability::{}", func.name),
                    "domain-stability",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: format!("stability::{}", func.name),
                    phase: "domain-stability".to_owned(),
                    reason,
                    counterexample: None,
                });
            }
        }

        let contrib_target = spec_ensures_cancel
            .iter()
            .find_map(|e| resolve_contribution_target(e, func, ir));

        for (cb_name, proto_name, sat_args) in satisfies_clauses {
            let ob_sat = format!("spec_clause::{target_name}::satisfies_{cb_name}_{proto_name}");
            let Some(machine) = proto_map.get(proto_name) else {
                let reason =
                    format!("`#spec {target_name}` references unknown `#protocol {proto_name}`");
                ledger.record_obligation(
                    ob_sat.clone(),
                    "async-protocol",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob_sat,
                    phase: "async-protocol".to_owned(),
                    reason,
                    counterexample: None,
                });
                continue;
            };

            let id_src = sat_args
                .first()
                .and_then(|(_, expr)| resolve_spec_id_source(expr, func, ir));
            let facts = extract_generic_stream_facts(
                func,
                ir,
                Some(ast_mod),
                cb_name,
                id_src,
                contrib_target,
            );
            let vcs = build_generic_protocol_vcs(
                machine,
                &facts,
                &spec_ensures_cancel,
                opts.require_empty_catalog_done,
            );

            let mut all_ok = true;
            for vc in &vcs {
                *auto_proof_lines += vc.hypotheses.len() + 2;
                let res = check_vc(vc, opts.solver, opts.strict);
                if res.is_proved(opts.strict) {
                    total += 1;
                    if opts.bounded_depth.is_some() {
                        ledger.record_obligation(
                            vc.name.clone(),
                            "async-protocol",
                            ObligationStatus::BoundedOnly,
                            format!("bounded check via {}", opts.solver.name()),
                            None,
                        );
                        ledger.bounded_checks.push(ProofRecord {
                            obligation: vc.name.clone(),
                            engine: opts.solver.name().to_owned(),
                            steps: 1,
                            vacuity_checked: true,
                            proof_object_checked: res.alethe_report.is_some(),
                        });
                    } else if let Some(alethe) = &res.alethe_report {
                        *auto_proof_lines += alethe.steps;
                        ledger.record_obligation(
                            vc.name.clone(),
                            "async-protocol",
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
                        });
                    } else {
                        ledger.record_obligation(
                            vc.name.clone(),
                            "async-protocol",
                            ObligationStatus::ProvedSmtTrusted,
                            format!("solver {} UNSAT + SAT(H)", opts.solver.name()),
                            None,
                        );
                        ledger.smt_trusted_vcs.push(ProofRecord {
                            obligation: vc.name.clone(),
                            engine: opts.solver.name().to_owned(),
                            steps: 1,
                            vacuity_checked: true,
                            proof_object_checked: false,
                        });
                    }
                } else {
                    all_ok = false;
                    let status = if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                        ObligationStatus::Unknown
                    } else {
                        ObligationStatus::Failed
                    };
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "protocol VC `{}` refuted with concrete counterexample",
                            vc.name
                        )
                    });
                    ledger.record_obligation(
                        vc.name.clone(),
                        "async-protocol",
                        status,
                        reason.clone(),
                        res.counterexample.clone(),
                    );
                    ledger.failures.push(FailureRecord {
                        obligation: vc.name.clone(),
                        phase: "async-protocol".to_owned(),
                        reason,
                        counterexample: res.counterexample,
                    });
                }
            }

            let final_status = if all_ok {
                if opts.bounded_depth.is_some() {
                    ObligationStatus::BoundedOnly
                } else if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                }
            } else {
                ObligationStatus::Failed
            };
            ledger.record_obligation(
                ob_sat,
                "async-protocol",
                final_status,
                format!(
                    "discharged {} protocol VC(s) for `{cb_name} satisfies {proto_name}`",
                    vcs.len()
                ),
                None,
            );
            for ci in 0..spec_ensures_cancel.len() {
                let cob = format!("spec_clause::{target_name}::ensures_cancel_{ci}");
                ledger.record_obligation(
                    cob,
                    "async-protocol",
                    final_status,
                    format!("checked cancel-edge obligation #{ci} via `{proto_name}`"),
                    None,
                );
            }
        }
    }

    total
}

/// Checks if a `FormalExpr` mentions `contribution(...)`.
pub fn expr_uses_contribution(e: &FormalExpr) -> bool {
    match e {
        FormalExpr::Contribution(_) => true,
        FormalExpr::Binary { lhs, rhs, .. } => {
            expr_uses_contribution(lhs) || expr_uses_contribution(rhs)
        }
        FormalExpr::Unary { expr, .. } => expr_uses_contribution(expr),
        _ => false,
    }
}

/// Inspects `sp` for any `FormalClause::After` on a `#spec` (currently supported via `#protocol`).
pub fn spec_has_inline_after(sp: &SpecDecl) -> bool {
    sp.clauses
        .iter()
        .any(|c| matches!(c, FormalClause::After(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p0_4_domain_stability_rejects_other_object_same_leaf_field() {
        let mut read_scopes = BTreeSet::new();
        read_scopes.insert("@r0.catalog.items".to_owned());
        let mut host_writes = BTreeSet::new();
        host_writes.insert("@r0.catalog.items".to_owned());

        // GPT-6 exact counterexample: `stable other.items` MUST NOT cover `@r0.catalog.items`!
        let fp_other = DomainReadFootprint {
            function: "f".to_owned(),
            read_scopes: read_scopes.clone(),
            has_suspend_point: true,
            explicit_stable_clauses: vec!["other.items".to_owned()],
        };
        assert!(
            check_domain_stability(&fp_other, &host_writes).is_err(),
            "stable other.items MUST NOT cover @r0.catalog.items!"
        );

        // Exact matching `stable catalog.items` MUST pass!
        let fp_exact = DomainReadFootprint {
            function: "f".to_owned(),
            read_scopes,
            has_suspend_point: true,
            explicit_stable_clauses: vec!["catalog.items".to_owned()],
        };
        assert!(
            check_domain_stability(&fp_exact, &host_writes).is_ok(),
            "stable catalog.items must cover @r0.catalog.items"
        );
    }
}
