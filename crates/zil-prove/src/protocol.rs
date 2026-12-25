//! Generic Ghost-Instrumented Protocol State-Machine & Domain Stability Verifier.
//!
//! Completely free of benchmark- or domain-specific templates:
//! 1. **Strict Scoped 2-Step Domain Stability** (`check_domain_stability`):
//!    - Verifies that any read footprint crossing a suspension point is either disjoint from
//!      host-written scopes OR explicitly covered by a matching `stable` clause (strictly
//!      checking domain prefix `@rX` and receiver object identity so `other.items` NEVER covers
//!      `@r0.catalog.items` or `@r0.items`, and `@r1.catalog.items` NEVER covers `@r0.catalog.items`).
//! 2. **General `#protocol` State-Machine Compiler**:
//!    - Compiles ANY `#protocol` (0, 1, 2, 4, or N parameters; arbitrary `Int`/`Bool`/`Seq` ghost
//!      variables with their actual initial values; 0, 1, or multiple `after` observers; arbitrary
//!      `ensures` and `ensures_cancel` clauses) directly from its SpecIR AST.
//! 3. **Ghost-Instrumented Symbolic Body-IR CFG Execution + Sound Inductive Loops**:
//!    - Walks the actual Body IR CFG carrying `(SymEnv, GhostState, ObsFlags, PathHyps)`:
//!      - At every matching `Terminator::Call`, snapshots the ACTUAL argument expressions from
//!        `SymEnv` (including exact ADT field projections and exact `Vec` expressions), executes
//!        ALL matching `after` handlers in order, and discharges EVERY `assert` immediately via SMT!
//!      - At every suspension point / cancel edge (and `defer` cleanup), executes cleanup observers,
//!        tracks exact `contribution(obj.field)` increments, and checks EVERY `ensures_cancel`!
//!      - At every `Terminator::Return`, evaluates the `#spec`'s ACTUAL protocol argument bindings
//!        (e.g., `ok_done: result` vs `ok_done: !result`, `expected_pages: want` vs `[]`,
//!        `aborted: ...` vs `false`) and checks EVERY `proto.ensures` via SMT!
//!      - Handles handlerless protocols (never allowing 0-VC vacuously-proved verdicts!),
//!        counting protocols (`CountPages`), multi-handler protocols (`RequestResponse`,
//!        `OpenUseClose`), and nested streaming/chunked protocols (`OrderedChunks`, `PagedStream`)
//!        through the exact same unified engine!

use crate::ledger::{FailureRecord, ObligationStatus, ProofRecord, TrustLedger};
use crate::smt::{SatStatus, SmtSolver, SmtVc, check_vc};
use crate::spec_ir::SpecModule;
use crate::verify::{SymEnv, peel_adt_id, resolve_ir_function};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, EdgeKind, FieldIdx, Function, InstructionKind, IntrinsicOp, Local,
    Module as IrModule, Operand, Place, PlaceRoot, Projection, Region, Rvalue, Terminator, TyId,
    TyKind, UnOp,
};
use zil_syntax::ast::{self, ItemKind, StmtKind};
use zil_syntax::formal::{
    AfterClause, AfterPhase, FormalBinOp, FormalClause, FormalExpr, FormalUnOp, GhostStmt,
    ModelFnDecl, ProtocolDecl,
};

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
fn stable_clause_covers_scope(stable_clause: &str, scope: &str) -> bool {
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

    // If the clause explicitly names a domain `@rX`, it MUST match the scope's domain!
    if let Some(cd) = cl_dom
        && sc_dom != Some(cd)
    {
        return false;
    }
    if cl_segs.is_empty() || sc_segs.is_empty() {
        return false;
    }
    // Exact path equality (after stripping matching/absent domain prefix).
    if cl_segs == sc_segs {
        return true;
    }
    // Whole-object stability (`stable catalog` covers `@r0.catalog.items`):
    // `cl_segs` must be a strict prefix of `sc_segs`.
    if cl_segs.len() < sc_segs.len() && sc_segs[..cl_segs.len()] == cl_segs[..] {
        return true;
    }
    // Qualified suffix match ONLY when clause itself has >= 2 segments (e.g. `catalog.items`
    // matching `@r0.env.catalog.items`), NEVER matching a bare field `@r0.items` with `other.items`!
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

// ============================================================================
// Part 2: General `#protocol` Ghost State-Machine Compiler & Auditor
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
                let init_smt = eval_proto_expr(value, &BTreeMap::new())
                    .unwrap_or_else(|_| format!("__unsupported_init_{name}"));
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

/// Fail-closed SMT-LIB2 lowering for `#protocol` expressions:
/// NEVER falls back to `"true"`; translates `Quant` (`forall`/`exists`) faithfully and returns
/// `Err(reason)` for any genuinely unsupported expression so the verifier records `Unsupported`.
fn eval_proto_expr(e: &FormalExpr, env: &BTreeMap<String, String>) -> Result<String, String> {
    if is_empty_seq_expr(e) {
        return Ok("(as seq.empty (Seq Int))".to_owned());
    }
    match e {
        FormalExpr::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
        FormalExpr::Int(v) => {
            if *v < 0 {
                Ok(format!("(- {})", v.unsigned_abs()))
            } else {
                Ok(v.to_string())
            }
        }
        FormalExpr::Str(s) => Ok(format!("\"{}\"", s.replace('"', "\"\""))),
        FormalExpr::EmptySeq => Ok("(as seq.empty (Seq Int))".to_owned()),
        FormalExpr::ListLit(xs) => {
            if xs.is_empty() {
                Ok("(as seq.empty (Seq Int))".to_owned())
            } else if xs.len() == 1 {
                Ok(format!("(seq.unit {})", eval_proto_expr(&xs[0], env)?))
            } else {
                let mut parts = Vec::with_capacity(xs.len());
                for x in xs {
                    parts.push(format!("(seq.unit {})", eval_proto_expr(x, env)?));
                }
                Ok(format!("(seq.++ {})", parts.join(" ")))
            }
        }
        FormalExpr::Ident(id) => Ok(env.get(id).cloned().unwrap_or_else(|| id.clone())),
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => eval_proto_expr(inner, env),
        FormalExpr::Unary { op, expr } => {
            let inner = eval_proto_expr(expr, env)?;
            Ok(match op {
                FormalUnOp::Not => {
                    if inner == "true" {
                        "false".to_owned()
                    } else if inner == "false" {
                        "true".to_owned()
                    } else {
                        format!("(not {inner})")
                    }
                }
                FormalUnOp::Neg => format!("(- {inner})"),
            })
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = eval_proto_expr(lhs, env)?;
            let r = eval_proto_expr(rhs, env)?;
            Ok(match op {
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
            })
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = eval_proto_expr(cond, env)?;
            if c == "true" {
                eval_proto_expr(then_br, env)
            } else if c == "false" {
                eval_proto_expr(else_br, env)
            } else {
                Ok(format!(
                    "(ite {c} {} {})",
                    eval_proto_expr(then_br, env)?,
                    eval_proto_expr(else_br, env)?
                ))
            }
        }
        FormalExpr::Index { base, index } => Ok(format!(
            "(seq.nth {} {})",
            eval_proto_expr(base, env)?,
            eval_proto_expr(index, env)?
        )),
        FormalExpr::Slice { base, start, end } => {
            let b = eval_proto_expr(base, env)?;
            let s = match start {
                Some(x) => eval_proto_expr(x, env)?,
                None => "0".to_owned(),
            };
            let len = match end {
                Some(en) => format!("(- {} {s})", eval_proto_expr(en, env)?),
                None => format!("(- (seq.len {b}) {s})"),
            };
            Ok(format!("(seq.extract {b} {s} {len})"))
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let r = eval_proto_expr(receiver, env)?;
            match method.as_str() {
                "is_prefix_of" if args.len() == 1 => Ok(format!(
                    "(seq.prefixof {r} {})",
                    eval_proto_expr(&args[0], env)?
                )),
                "len" if args.is_empty() => Ok(format!("(seq.len {r})")),
                "seq" | "view" if args.is_empty() => Ok(r),
                _ => Err(format!(
                    "unsupported protocol method call `.{method}(...)` in SMT lowering"
                )),
            }
        }
        FormalExpr::Field { base, name } => Ok(format!("{}_{name}", eval_proto_expr(base, env)?)),
        FormalExpr::Contribution(inner) => Ok(format!("contrib_{}", eval_proto_expr(inner, env)?)),
        FormalExpr::Call { callee, args } => {
            if args.is_empty() {
                Ok(callee.clone())
            } else {
                let mut parts = Vec::with_capacity(args.len());
                for a in args {
                    parts.push(eval_proto_expr(a, env)?);
                }
                Ok(format!("({callee} {})", parts.join(" ")))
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
            let sort = smt_sort_from_ty_or_init(ty, None);
            let mut inner_env = env.clone();
            inner_env.insert(var.clone(), var.clone());
            let b = eval_proto_expr(body, &inner_env)?;
            Ok(format!("({q} (({var} {sort})) {b})"))
        }
        FormalExpr::Final(_) => {
            Err("`final(...)` expression is not yet supported in protocol SMT lowering".to_owned())
        }
        FormalExpr::Lambda { .. } => {
            Err("lambda expression cannot be directly lowered in protocol SMT".to_owned())
        }
    }
}

struct CompiledAfterTransition {
    asserts: Vec<(String, String)>,
    next_state: BTreeMap<String, String>,
}

fn compile_ghost_stmts(
    stmts: &[GhostStmt],
    guard: &str,
    mut state: BTreeMap<String, String>,
    out_asserts: &mut Vec<(String, String)>,
) -> Result<BTreeMap<String, String>, String> {
    for st in stmts {
        match st {
            GhostStmt::Assert(e) => {
                let a = eval_proto_expr(e, &state)?;
                out_asserts.push((guard.to_owned(), a));
            }
            GhostStmt::Assign { target, value } => {
                let v = eval_proto_expr(value, &state)?;
                state.insert(target.clone(), v);
            }
            GhostStmt::OrAssign { target, value } => {
                let cur = state
                    .get(target)
                    .cloned()
                    .unwrap_or_else(|| "false".to_owned());
                let v = eval_proto_expr(value, &state)?;
                state.insert(target.clone(), format!("(or {cur} {v})"));
            }
            GhostStmt::AddAssign { target, value } => {
                let cur = state.get(target).cloned().unwrap_or_else(|| "0".to_owned());
                let v = eval_proto_expr(value, &state)?;
                state.insert(target.clone(), format!("(+ {cur} {v})"));
            }
            GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            } => {
                let c = eval_proto_expr(cond, &state)?;
                if c == "true" {
                    state = compile_ghost_stmts(then_stmts, guard, state, out_asserts)?;
                    continue;
                }
                if c == "false" {
                    state = compile_ghost_stmts(else_stmts, guard, state, out_asserts)?;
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
                let s_then = compile_ghost_stmts(then_stmts, &g_then, state.clone(), out_asserts)?;
                let s_else = compile_ghost_stmts(else_stmts, &g_else, state, out_asserts)?;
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
    Ok(state)
}

fn compile_after_transition(
    handler: &AfterClause,
    base_env: &BTreeMap<String, String>,
    arg_bindings: &[String],
    ret_binding: Option<&str>,
) -> Result<CompiledAfterTransition, String> {
    let mut env = base_env.clone();
    for (p, val) in handler.args.iter().zip(arg_bindings.iter()) {
        env.insert(p.clone(), val.clone());
    }
    if let (Some(rname), Some(rval)) = (&handler.ret, ret_binding) {
        env.insert(rname.clone(), rval.to_owned());
    }
    let mut asserts = Vec::new();
    let next_state = compile_ghost_stmts(&handler.stmts, "true", env, &mut asserts)?;
    // Remove transient parameter/ret bindings so only ghost vars & protocol params persist!
    let mut clean_next = base_env.clone();
    for (k, v) in next_state {
        if clean_next.contains_key(&k) {
            clean_next.insert(k, v);
        }
    }
    Ok(CompiledAfterTransition {
        asserts,
        next_state: clean_next,
    })
}

fn stmts_branch_on_ident(stmts: &[GhostStmt], name: &str) -> bool {
    stmts.iter().any(|s| match s {
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            expr_mentions_ident(cond, name)
                || stmts_branch_on_ident(then_stmts, name)
                || stmts_branch_on_ident(else_stmts, name)
        }
        _ => false,
    })
}

fn expr_mentions_ident(e: &FormalExpr, name: &str) -> bool {
    match e {
        FormalExpr::Ident(n) => n == name,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Contribution(expr) => expr_mentions_ident(expr, name),
        FormalExpr::Binary { lhs, rhs, .. } => {
            expr_mentions_ident(lhs, name) || expr_mentions_ident(rhs, name)
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            expr_mentions_ident(cond, name)
                || expr_mentions_ident(then_br, name)
                || expr_mentions_ident(else_br, name)
        }
        FormalExpr::Call { args, .. } => args.iter().any(|a| expr_mentions_ident(a, name)),
        FormalExpr::MethodCall { receiver, args, .. } => {
            expr_mentions_ident(receiver, name) || args.iter().any(|a| expr_mentions_ident(a, name))
        }
        _ => false,
    }
}

fn infer_after_arg_sort(name: &str, stmts: &[GhostStmt]) -> &'static str {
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
    } else if stmt_uses_as_bool(stmts, name) {
        "Bool"
    } else {
        "Int"
    }
}

/// Audits every `#protocol` declaration for internal SAT consistency BEFORE instantiation:
/// - Checks EVERY `after` handler (AND combined assertions of duplicate observers on the same
///   callee!) on BOTH `ret = true` and `ret = false` branches so `assert false`, `assert false`
///   inside `else`, and contradictory assertions (e.g. `assert g == gen` + `assert g != gen`,
///   or a second `after` observer contradicting the first) are immediately caught!
/// - Checks that `proto.ensures` is itself satisfiable (catches `ensures false` and
///   `if ok { false } else { false }` even on handlerless protocols!).
pub fn audit_protocol_spec_clauses(
    spec: &SpecModule,
    solver: SmtSolver,
    ledger: &mut TrustLedger,
) -> usize {
    let mut checked = 0usize;
    for proto in &spec.protocols {
        let machine = compile_protocol_machine(proto);
        let mut audit_err: Option<(ObligationStatus, String)> = None;

        // Build base declarations for protocol params & ghost vars.
        let mut base_decls = Vec::new();
        let mut sym_env = BTreeMap::new();
        for (pn, pt) in &machine.params {
            let s = smt_sort_from_ty_or_init(pt, None);
            base_decls.push(format!("(declare-const {pn} {s})"));
            sym_env.insert(pn.clone(), pn.clone());
        }
        for (gn, gs, init_s) in &machine.ghost_vars {
            if init_s.starts_with("__unsupported_init_") {
                audit_err = Some((
                    ObligationStatus::Unsupported,
                    format!(
                        "protocol `{}` ghost variable `{gn}` initializer uses unsupported SMT expression",
                        proto.name
                    ),
                ));
                break;
            }
            base_decls.push(format!("(declare-const {gn} {gs})"));
            sym_env.insert(gn.clone(), gn.clone());
        }

        // 1. Audit `proto.ensures` satisfiability (catches `#protocol Test() { ensures false }`,
        //    unsatisfiable quantifiers like `forall x: i64, x == 0` / `exists x: i64, x != x`,
        //    and unsupported expressions!).
        if audit_err.is_none() && !machine.ensures.is_empty() {
            let mut ens_hyps = Vec::with_capacity(machine.ensures.len());
            for e in &machine.ensures {
                match eval_proto_expr(e, &sym_env) {
                    Ok(s) => ens_hyps.push(s),
                    Err(err) => {
                        audit_err = Some((
                            ObligationStatus::Unsupported,
                            format!("protocol `{}` has unsupported `ensures`: {err}", proto.name),
                        ));
                        break;
                    }
                }
            }
            if audit_err.is_none() {
                let uses_seq = ens_hyps.iter().any(|h| h.contains("seq."))
                    || base_decls.iter().any(|d| d.contains("(Seq "));
                let vc = SmtVc {
                    name: format!("protocol_audit::{}::ensures_sat", proto.name),
                    logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
                    declarations: base_decls.clone(),
                    hypotheses: ens_hyps,
                    conclusion: "true".to_owned(),
                    allow_vacuous: false,
                };
                let res = check_vc(&vc, solver, false);
                if res.vacuity == crate::smt::VacuityStatus::Vacuous {
                    audit_err = Some((
                        ObligationStatus::Failed,
                        format!(
                            "protocol `{}` has unsatisfiable `ensures` clauses (`UNSAT`)",
                            proto.name
                        ),
                    ));
                }
            }
        }

        // 2. Group `after` handlers by `(callee, phase)` and audit ALL handlers together on
        //    BOTH `ret = true` and `ret = false` branches!
        if audit_err.is_none() {
            let mut by_callee: BTreeMap<&str, Vec<&AfterClause>> = BTreeMap::new();
            for ah in &machine.after_handlers {
                by_callee.entry(ah.callee.as_str()).or_default().push(ah);
            }
            'callee_loop: for (callee, handlers) in by_callee {
                let max_args = handlers.iter().map(|h| h.args.len()).max().unwrap_or(0);
                let mut decls = base_decls.clone();
                let mut arg_syms = Vec::new();
                for ai in 0..max_args {
                    let sym = format!("__audit_arg_{ai}");
                    let sort = handlers
                        .iter()
                        .find_map(|h| {
                            h.args.get(ai).and_then(|an| {
                                let s = infer_after_arg_sort(an, &h.stmts);
                                if s != "Int" { Some(s) } else { None }
                            })
                        })
                        .unwrap_or("Int");
                    decls.push(format!("(declare-const {sym} {sort})"));
                    arg_syms.push(sym);
                }
                let has_bool_ret = handlers.iter().any(|h| {
                    h.ret
                        .as_ref()
                        .is_some_and(|r| stmts_branch_on_ident(&h.stmts, r))
                });
                let ret_branches: &[&str] = if has_bool_ret {
                    &["true", "false"]
                } else {
                    &["true"]
                };

                for &ret_val in ret_branches {
                    let mut st = sym_env.clone();
                    let mut all_asserts = Vec::new();
                    for h in &handlers {
                        match compile_after_transition(h, &st, &arg_syms, Some(ret_val)) {
                            Ok(tr) => {
                                all_asserts.extend(tr.asserts);
                                st = tr.next_state;
                            }
                            Err(err) => {
                                audit_err = Some((
                                    ObligationStatus::Unsupported,
                                    format!(
                                        "protocol `{}` observer `{callee}` has unsupported expression: {err}",
                                        proto.name
                                    ),
                                ));
                                break 'callee_loop;
                            }
                        }
                    }
                    if all_asserts.is_empty() {
                        continue;
                    }
                    let assert_hyps: Vec<String> = all_asserts
                        .iter()
                        .map(|(g, a)| {
                            if g == "true" {
                                a.clone()
                            } else {
                                format!("(=> {g} {a})")
                            }
                        })
                        .collect();
                    let uses_seq = assert_hyps.iter().any(|h| h.contains("seq."))
                        || decls.iter().any(|d| d.contains("(Seq "));
                    let vc = SmtVc {
                        name: format!("protocol_audit::{}::{callee}_{ret_val}", proto.name),
                        logic: if uses_seq { "QF_SLIA" } else { "QF_LIA" }.to_owned(),
                        declarations: decls.clone(),
                        hypotheses: assert_hyps,
                        conclusion: "true".to_owned(),
                        allow_vacuous: false,
                    };
                    let res = check_vc(&vc, solver, false);
                    if res.vacuity == crate::smt::VacuityStatus::Vacuous {
                        audit_err = Some((
                            ObligationStatus::Failed,
                            format!(
                                "protocol `{}` observer(s) for `{callee}` have unsatisfiable assertions on `ret={ret_val}` (`UNSAT`)",
                                proto.name
                            ),
                        ));
                        break 'callee_loop;
                    }
                }
            }
        }

        if let Some((status, reason)) = audit_err {
            ledger.record_obligation(
                format!("protocol::{}", proto.name),
                "protocol-audit",
                status,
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

// ============================================================================
// Part 3: Semantic Model Transform Extraction (`#model fn` -> Uninterpreted
//         Field/Predicate-Indexed Sequence Slices)
// ============================================================================

/// Exact mathematical operator represented by a `#model fn` body (e.g.,
/// `rs.map(r => r.seq_no)` vs `xs.filter(x => matches_query(x, q)).map(x => x.id)`).
/// Every distinct field name or predicate function yields a DISTINCT `op_tag`!
#[derive(Clone, Debug, PartialEq, Eq)]
struct ModelTransform {
    /// Canonical SMT operator tag, e.g. `map_seq_no` or `filter_matches_query_args_req_query_map_id`.
    op_tag: String,
    /// Optional filter predicate function short name (e.g. `matches_query`, `pick_row`).
    filter_pred: Option<String>,
    /// Canonical SMT terms of ALL extra arguments passed to the filter predicate (`args[1..]`).
    filter_extra_args: Vec<String>,
    /// Projected element field name (e.g. `seq_no`, `id`, `payload`), or `None` for identity.
    map_field: Option<String>,
    /// True iff transformation preserves sequence length 1-to-1 (no filter!).
    length_preserving: bool,
}

impl ModelTransform {
    fn slice_sym(&self, src_key: &str, lo_key: &str, hi_key: &str) -> String {
        format!("mseq_{}_{}_{}_{}", self.op_tag, src_key, lo_key, hi_key)
    }
}

fn sanitize_smt_ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn build_filter_map_op_tag(pred: &str, extra_args: &[String], field: &str) -> String {
    if extra_args.is_empty() {
        format!(
            "filter_{}_map_{}",
            sanitize_smt_ident(pred),
            sanitize_smt_ident(field)
        )
    } else {
        let arg_sig: Vec<String> = extra_args.iter().map(|a| sanitize_smt_ident(a)).collect();
        format!(
            "filter_{}_args_{}_map_{}",
            sanitize_smt_ident(pred),
            arg_sig.join("__"),
            sanitize_smt_ident(field)
        )
    }
}

fn fnv1a_64_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn subst_formal_expr(e: &FormalExpr, subst: &BTreeMap<String, FormalExpr>) -> FormalExpr {
    match e {
        FormalExpr::Ident(n) => subst.get(n).cloned().unwrap_or_else(|| e.clone()),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(subst_formal_expr(expr, subst)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(subst_formal_expr(lhs, subst)),
            rhs: Box::new(subst_formal_expr(rhs, subst)),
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
        FormalExpr::ListLit(xs) => {
            FormalExpr::ListLit(xs.iter().map(|x| subst_formal_expr(x, subst)).collect())
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(subst_formal_expr(base, subst)),
            index: Box::new(subst_formal_expr(index, subst)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(subst_formal_expr(base, subst)),
            start: start
                .as_ref()
                .map(|s| Box::new(subst_formal_expr(s, subst))),
            end: end
                .as_ref()
                .map(|en| Box::new(subst_formal_expr(en, subst))),
        },
        FormalExpr::Lambda { params, body } => {
            let mut inner = subst.clone();
            for p in params {
                inner.remove(p);
            }
            FormalExpr::Lambda {
                params: params.clone(),
                body: Box::new(subst_formal_expr(body, &inner)),
            }
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let mut inner = subst.clone();
            inner.remove(var);
            FormalExpr::Quant {
                kind: *kind,
                var: var.clone(),
                ty: ty.clone(),
                body: Box::new(subst_formal_expr(body, &inner)),
            }
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            e.clone()
        }
    }
}

fn eval_model_arg_in_entry(e: &FormalExpr, entry_env: &SymEnv) -> String {
    match e {
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => {
            eval_model_arg_in_entry(inner, entry_env)
        }
        FormalExpr::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FormalExpr::Int(v) => {
            if *v < 0 {
                format!("(- {})", v.unsigned_abs())
            } else {
                v.to_string()
            }
        }
        FormalExpr::Ident(id) => entry_env
            .name_to_local
            .get(id)
            .and_then(|loc| entry_env.local_expr.get(loc))
            .cloned()
            .unwrap_or_else(|| id.clone()),
        FormalExpr::Field { base, name } => {
            if let FormalExpr::Ident(bname) = base.as_ref()
                && let Some(&bloc) = entry_env.name_to_local.get(bname)
                && let Some(&fi) = entry_env.adt_field_names.get(&(bloc, name.clone()))
                && let Some(val) = entry_env.field_expr.get(&(bloc, fi))
            {
                return val.clone();
            }
            format!("{}_{name}", eval_model_arg_in_entry(base, entry_env))
        }
        other => format!("expr_{}", fnv1a_64_hex(&format!("{other:?}"))),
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

fn extract_lambda_pred_call(e: &FormalExpr) -> Option<(String, Vec<FormalExpr>)> {
    if let FormalExpr::Lambda { params, body } = e
        && params.len() == 1
        && let FormalExpr::Call { callee, args } = body.as_ref()
        && args
            .first()
            .is_some_and(|a| matches!(a, FormalExpr::Ident(p) if p == &params[0]))
    {
        return Some((callee.clone(), args[1..].to_vec()));
    }
    None
}

fn extract_model_transform(
    md: &ModelFnDecl,
    spec_call_args: &[FormalExpr],
    entry_env: &SymEnv,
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
                // Direct `xs.map(r => r.field)` (ONLY when receiver is the sequence parameter!).
                FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
                    let tag = format!("map_{}", sanitize_smt_ident(&field));
                    Some(ModelTransform {
                        op_tag: tag,
                        filter_pred: None,
                        filter_extra_args: Vec::new(),
                        map_field: Some(field),
                        length_preserving: true,
                    })
                }
                // `xs.filter(lambda).map(r => r.field)`: NEVER silently drop `.filter(...)` to plain `map`!
                FormalExpr::MethodCall {
                    receiver: inner_r,
                    method: r_method,
                    args: r_args,
                } if r_method == "filter" && r_args.len() == 1 => {
                    let inner_is_seq_param = matches!(
                        inner_r.as_ref(),
                        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str())
                    );
                    if !inner_is_seq_param {
                        let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                        return Some(ModelTransform {
                            op_tag: format!("custom_model_{}_{sig}", sanitize_smt_ident(&md.name)),
                            filter_pred: Some("<custom>".to_owned()),
                            filter_extra_args: Vec::new(),
                            map_field: Some(field),
                            length_preserving: false,
                        });
                    }
                    if let Some((pred, extra_exprs)) = extract_lambda_pred_call(&r_args[0]) {
                        let extra_smts: Vec<String> = extra_exprs
                            .iter()
                            .map(|ae| {
                                let sub = subst_formal_expr(ae, &param_subst);
                                eval_model_arg_in_entry(&sub, entry_env)
                            })
                            .collect();
                        let tag = build_filter_map_op_tag(&pred, &extra_smts, &field);
                        Some(ModelTransform {
                            op_tag: tag,
                            filter_pred: Some(pred),
                            filter_extra_args: extra_smts,
                            map_field: Some(field),
                            length_preserving: false,
                        })
                    } else {
                        // Arbitrary filter lambda (e.g. `r => false`, `r => r.seq_no > 0`):
                        // preserve exact AST fingerprint so it NEVER aliases plain `map_<field>`!
                        let sub_filter = subst_formal_expr(&r_args[0], &param_subst);
                        let sig = fnv1a_64_hex(&format!("{sub_filter:?}"));
                        Some(ModelTransform {
                            op_tag: format!("filter_expr_{sig}_map_{}", sanitize_smt_ident(&field)),
                            filter_pred: Some(format!("expr_{sig}")),
                            filter_extra_args: Vec::new(),
                            map_field: Some(field),
                            length_preserving: false,
                        })
                    }
                }
                // Any other receiver expression: distinct custom model tag (NEVER plain `map`!).
                _ => {
                    let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
                    Some(ModelTransform {
                        op_tag: format!("custom_model_{}_{sig}", sanitize_smt_ident(&md.name)),
                        filter_pred: Some("<custom>".to_owned()),
                        filter_extra_args: Vec::new(),
                        map_field: Some(field),
                        length_preserving: false,
                    })
                }
            }
        }
        FormalExpr::Ident(rn) if seq_param_name.is_none_or(|sp| sp == rn.as_str()) => {
            Some(ModelTransform {
                op_tag: "id".to_owned(),
                filter_pred: None,
                filter_extra_args: Vec::new(),
                map_field: None,
                length_preserving: true,
            })
        }
        _ => {
            let sig = fnv1a_64_hex(&format!("{body:?}:{spec_call_args:?}"));
            Some(ModelTransform {
                op_tag: format!("custom_model_{}_{sig}", sanitize_smt_ident(&md.name)),
                filter_pred: Some("<custom>".to_owned()),
                filter_extra_args: Vec::new(),
                map_field: None,
                length_preserving: false,
            })
        }
    }
}

/// Resolves a `#spec` expression like `catalog.items.seq()` or `records.seq()` into the
/// exact Body-IR source `Vec` slot `(param_local, optional_field_idx)`.
fn resolve_vec_source_slot(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, Option<FieldIdx>)> {
    match expr {
        FormalExpr::Old(inner) | FormalExpr::Deref(inner) => {
            resolve_vec_source_slot(inner, func, ir)
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } if (method == "seq" || method == "view") && args.is_empty() => {
            resolve_vec_source_slot(receiver, func, ir)
        }
        FormalExpr::Ident(name) => param_local_by_name(func, name).map(|l| (l, None)),
        FormalExpr::Field { base, name } => {
            let (ploc, None) = resolve_vec_source_slot(base, func, ir)? else {
                return None;
            };
            let ty = func.body.locals.get(ploc.index())?.ty;
            let fi = find_adt_field_idx(ir, ty, name)?;
            Some((ploc, Some(fi)))
        }
        _ => None,
    }
}

fn find_adt_field_idx(ir: &IrModule, ty: TyId, field_name: &str) -> Option<FieldIdx> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    for v in &adt.variants {
        for (fi, f) in v.fields.iter().enumerate() {
            if f.name == field_name {
                return Some(FieldIdx(fi as u32));
            }
        }
    }
    None
}

fn field_name_for_adt_idx(ir: &IrModule, ty: TyId, fi: FieldIdx) -> Option<String> {
    let adt_id = peel_adt_id(&ir.tys, ty)?;
    let adt = ir.tys.adt(adt_id);
    adt.variants
        .first()
        .and_then(|v| v.fields.get(fi.0 as usize))
        .map(|f| f.name.clone())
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

fn slot_elem_ty(func: &Function, ir: &IrModule, slot: (Local, Option<FieldIdx>)) -> Option<TyId> {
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

fn slot_key_name(func: &Function, ir: &IrModule, slot: (Local, Option<FieldIdx>)) -> String {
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

/// Information about a `#spec` `let` binding bound to a `#model fn` over a Body-IR `Vec` slot.
#[derive(Clone, Debug)]
struct SpecModelBinding {
    var_name: String,
    src_slot: (Local, Option<FieldIdx>),
    src_key: String,
    transform: ModelTransform,
}

// ============================================================================
// Part 4: Generic Ghost-Instrumented Symbolic CFG + Sound Inductive Loop Engine
// ============================================================================

#[derive(Clone, Debug, Default)]
struct ObsFlags {
    cancelled: String, // Bool SMT expr (starts "false")
    inactive: String,  // Bool SMT expr (starts "false")
    rejected: String,  // Bool SMT expr (starts "false")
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
type FilterPredObs = (String, VecSlot, String, Vec<String>);
type SliceVecInfo = (VecSlot, String, String, ModelTransform);
type ElemFieldProj = (VecSlot, String, Option<String>);

#[derive(Clone, Debug)]
struct ProtoExecState {
    env: SymEnv,
    ghost: BTreeMap<String, String>,
    obs: ObsFlags,
    hyps: Vec<String>,
    /// Tracks locals whose SMT value equals `(seq.len src_slot)` for exact slice-bound tracking!
    len_of_slot: BTreeMap<Local, VecSlot>,
    /// Tracks locals holding an element borrowed from `(src_slot, index_smt)`.
    borrowed_elem: BTreeMap<Local, (VecSlot, String)>,
    /// Tracks locals holding `pred_fn(borrowed_elem, extra_args...)`.
    filter_pred_local: BTreeMap<Local, FilterPredObs>,
    /// Tracks locals holding the Bool result of `is_cancelled()` (true => abort).
    cancel_check_locals: BTreeSet<Local>,
    /// Tracks locals holding the Bool result of a 1-arg guard callback `(guard_arg_smt)` (false => inactive).
    guard_check_locals: BTreeMap<Local, String>,
    /// Tracks locals holding negated bool checks `!(local)`.
    neg_of_local: BTreeMap<Local, Local>,
    /// Tracks locals holding the Bool result of an observed callback (`after` callee) (false => rejected).
    cb_result_locals: BTreeSet<Local>,
    /// Tracks `Vec` locals produced by an inner slice loop: `(src_slot, lo_smt, hi_smt, transform)`.
    slice_vec_info: BTreeMap<Local, SliceVecInfo>,
    /// Tracks `(src_slot, op_tag, pos_sym, limit_sym, count_sym)` slice axioms instantiated on this path.
    slice_axioms_emitted: BTreeSet<String>,
}

/// Result of analyzing an inner data-building loop `while j < limit { ... batch.push(...); j += 1 }`
/// that contains NO protocol `after` callbacks.
struct InnerSliceLoopSummary {
    exit_bb: usize,
    dst_vec_local: Local,
    src_slot: (Local, Option<FieldIdx>),
    lo_smt: String,
    hi_smt: String,
    /// `Some(transform)` ONLY if verified exact 1-step, index-`j`, single-push matching a
    /// clean `MapField` or `FilterMapField`! `None` if mutated (`index0`, `double`, `stride2`,
    /// `constant 0`, wrong bound, etc.) — in which case `dst_vec` gets a fresh unconstrained seq!
    verified_transform: Option<ModelTransform>,
    /// Exact loop-modified locals to havoc on exit.
    modified_locals: BTreeSet<Local>,
}

struct ProtoVerifierCtx<'a> {
    func: &'a Function,
    ir: &'a IrModule,
    ast_mod: Option<&'a ast::Module>,
    machine: &'a ProtocolMachine,
    /// Named protocol argument bindings from `#spec`: `param_name -> FormalExpr`.
    proto_arg_exprs: BTreeMap<String, FormalExpr>,
    /// `#spec` `let` bindings evaluated in `entry_env`.
    spec_let_exprs: BTreeMap<String, FormalExpr>,
    /// `#spec` `let` bindings resolved to `#model fn` transforms over Body-IR `Vec` slots.
    model_bindings: Vec<SpecModelBinding>,
    /// Extra `#spec` `ensures_cancel` clauses (e.g. `contribution(metrics.tasks_cancelled) == 1`).
    spec_ensures_cancel: Vec<FormalExpr>,
    /// Expected ID expression SMT (explicitly derived from `assert arg == param` in `after`).
    expected_id_smt: Option<String>,
    /// Entry environment snapshot for `old(...)`.
    entry_env: SymEnv,
    /// Map from `Local` (param index) to its parameter name (for `Callee::DynSlot` matching).
    param_names: BTreeMap<Local, String>,
    /// Params that are 1-arg bool guard callbacks (populated ONLY when `#spec` uses `inactive`).
    guard_cb_params: BTreeSet<Local>,
    /// Natural loop headers mapped to their loop block sets.
    natural_loops: BTreeMap<usize, BTreeSet<usize>>,
    /// Cancel-unwind blocks reachable from `EdgeKind::CallCancel`.
    cancel_unwind_blocks: BTreeSet<usize>,
    /// Accumulated VCs to discharge.
    vcs: Vec<SmtVc>,
    vc_counter: usize,
    truncated: bool,
    /// Fail-closed reason if any `#spec` / `#protocol` expression could not be lowered to SMT!
    unsupported_reason: Option<String>,
}

impl<'a> ProtoVerifierCtx<'a> {
    fn callee_matches_name(&self, callee: &Callee, target_name: &str, env: &SymEnv) -> bool {
        match callee {
            Callee::DynSlot { object, .. } => {
                if let Operand::Copy(p) | Operand::Move(p) = object
                    && let PlaceRoot::Local(base) = p.root
                {
                    let root = env.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
                    if self.param_names.get(&root).map(String::as_str) == Some(target_name) {
                        return true;
                    }
                    if let Some(pname) = self
                        .func
                        .body
                        .locals
                        .get(root.index())
                        .and_then(|l| l.name.as_deref())
                        && pname == target_name
                    {
                        return true;
                    }
                }
                false
            }
            Callee::Direct(fid) => self.ir.functions.get(fid.index()).is_some_and(|f| {
                f.name == target_name || f.name.split(['.', ':']).next_back() == Some(target_name)
            }),
            Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => target_name == "is_cancelled",
            _ => false,
        }
    }

    fn matching_after_handlers(
        &self,
        callee: &Callee,
        env: &SymEnv,
        in_cleanup: bool,
    ) -> Vec<&'a AfterClause> {
        self.machine
            .after_handlers
            .iter()
            .filter(|h| {
                let phase_ok = match h.phase {
                    AfterPhase::All => true,
                    AfterPhase::Body => !in_cleanup,
                    AfterPhase::Cleanup => in_cleanup,
                };
                phase_ok && self.callee_matches_name(callee, &h.callee, env)
            })
            .collect()
    }

    fn is_guard_cb_call(&self, callee: &Callee, env: &SymEnv) -> bool {
        if let Callee::DynSlot { object, .. } = callee
            && let Operand::Copy(p) | Operand::Move(p) = object
            && let PlaceRoot::Local(base) = p.root
        {
            let root = env.ref_alias.get(&base).map(|(b, _)| *b).unwrap_or(base);
            return self.guard_cb_params.contains(&root);
        }
        false
    }

    fn is_suspend_call(&self, callee: &Callee) -> bool {
        match callee {
            Callee::Intrinsic(
                IntrinsicOp::YieldNow | IntrinsicOp::AsyncSleepUntil | IntrinsicOp::TaskWait,
            ) => true,
            Callee::Direct(fid) => self
                .ir
                .functions
                .get(fid.index())
                .is_some_and(|f| f.name.contains("sleep_ms")),
            _ => false,
        }
    }

    /// Evaluates a `#spec` expression (such as `old(req.gen)`, `want`, `result`, `!result`,
    /// `[]`, `cancelled || inactive || rejected`, `false`) in `(st, entry_env)`!
    /// Fail-closed: NEVER falls back to `"true"`.
    fn eval_spec_expr(
        &self,
        expr: &FormalExpr,
        st: &mut ProtoExecState,
        ret_smt: Option<&str>,
    ) -> Result<String, String> {
        if is_empty_seq_expr(expr) {
            return Ok("(as seq.empty (Seq Int))".to_owned());
        }
        match expr {
            FormalExpr::Bool(b) => Ok(if *b { "true" } else { "false" }.to_owned()),
            FormalExpr::Int(v) => {
                if *v < 0 {
                    Ok(format!("(- {})", v.unsigned_abs()))
                } else {
                    Ok(v.to_string())
                }
            }
            FormalExpr::Ident(id) => {
                if id == "result" {
                    return Ok(ret_smt.unwrap_or("result").to_owned());
                }
                if id == "cancelled" {
                    return Ok(st.obs.cancelled.clone());
                }
                if id == "inactive" {
                    return Ok(st.obs.inactive.clone());
                }
                if id == "rejected" {
                    return Ok(st.obs.rejected.clone());
                }
                // Check `#spec` `let` model bindings (e.g. `want = old(wanted(catalog.items.seq(), ...))`)!
                if let Some(mb) = self.model_bindings.iter().find(|m| m.var_name == *id) {
                    let sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
                    st.env
                        .declared
                        .entry(sym.clone())
                        .or_insert_with(|| "(Seq Int)".to_owned());
                    return Ok(sym);
                }
                if let Some(let_e) = self.spec_let_exprs.get(id) {
                    return self.eval_spec_expr(let_e, st, ret_smt);
                }
                if let Some(gv) = st.ghost.get(id) {
                    return Ok(gv.clone());
                }
                if let Some(&loc) = st.env.name_to_local.get(id)
                    && let Some(sym) = st.env.local_expr.get(&loc)
                {
                    return Ok(sym.clone());
                }
                st.env
                    .declared
                    .entry(id.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(id.clone())
            }
            FormalExpr::Old(inner) => self.eval_in_entry(inner, st),
            FormalExpr::Deref(inner) => self.eval_spec_expr(inner, st, ret_smt),
            FormalExpr::Field { base, name } => {
                if let FormalExpr::Ident(bname) = base.as_ref()
                    && let Some(&bloc) = st.env.name_to_local.get(bname)
                    && let Some(&fi) = st.env.adt_field_names.get(&(bloc, name.clone()))
                    && let Some(val) = st.env.field_expr.get(&(bloc, fi))
                {
                    return Ok(val.clone());
                }
                let b = self.eval_spec_expr(base, st, ret_smt)?;
                let sym = format!("{b}_{name}");
                st.env
                    .declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(sym)
            }
            FormalExpr::Unary { op, expr } => {
                let inner = self.eval_spec_expr(expr, st, ret_smt)?;
                Ok(match op {
                    FormalUnOp::Not => {
                        if inner == "true" {
                            "false".to_owned()
                        } else if inner == "false" {
                            "true".to_owned()
                        } else {
                            format!("(not {inner})")
                        }
                    }
                    FormalUnOp::Neg => format!("(- {inner})"),
                })
            }
            FormalExpr::Binary { op, lhs, rhs } => {
                let l = self.eval_spec_expr(lhs, st, ret_smt)?;
                let r = self.eval_spec_expr(rhs, st, ret_smt)?;
                Ok(match op {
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
                })
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                let c = self.eval_spec_expr(cond, st, ret_smt)?;
                if c == "true" {
                    self.eval_spec_expr(then_br, st, ret_smt)
                } else if c == "false" {
                    self.eval_spec_expr(else_br, st, ret_smt)
                } else {
                    Ok(format!(
                        "(ite {c} {} {})",
                        self.eval_spec_expr(then_br, st, ret_smt)?,
                        self.eval_spec_expr(else_br, st, ret_smt)?
                    ))
                }
            }
            FormalExpr::MethodCall {
                receiver,
                method,
                args,
            } => {
                let r = self.eval_spec_expr(receiver, st, ret_smt)?;
                match method.as_str() {
                    "seq" | "view" if args.is_empty() => Ok(r),
                    "len" if args.is_empty() => Ok(format!("(seq.len {r})")),
                    "is_prefix_of" if args.len() == 1 => Ok(format!(
                        "(seq.prefixof {r} {})",
                        self.eval_spec_expr(&args[0], st, ret_smt)?
                    )),
                    _ => Err(format!(
                        "unsupported `#spec` method call `.{method}(...)` in protocol lowering"
                    )),
                }
            }
            _ => eval_proto_expr(expr, &st.ghost),
        }
    }

    fn eval_in_entry(&self, expr: &FormalExpr, st: &mut ProtoExecState) -> Result<String, String> {
        if is_empty_seq_expr(expr) {
            return Ok("(as seq.empty (Seq Int))".to_owned());
        }
        match expr {
            FormalExpr::Old(inner) | FormalExpr::Deref(inner) => self.eval_in_entry(inner, st),
            FormalExpr::Ident(id) => {
                if let Some(&loc) = self.entry_env.name_to_local.get(id)
                    && let Some(sym) = self.entry_env.local_expr.get(&loc)
                {
                    if let Some(s) = self.entry_env.declared.get(sym) {
                        st.env
                            .declared
                            .entry(sym.clone())
                            .or_insert_with(|| s.clone());
                    }
                    return Ok(sym.clone());
                }
                Ok(id.clone())
            }
            FormalExpr::Field { base, name } => {
                if let FormalExpr::Ident(bname) = base.as_ref()
                    && let Some(&bloc) = self.entry_env.name_to_local.get(bname)
                    && let Some(&fi) = self.entry_env.adt_field_names.get(&(bloc, name.clone()))
                    && let Some(val) = self.entry_env.field_expr.get(&(bloc, fi))
                {
                    if let Some(s) = self.entry_env.declared.get(val) {
                        st.env
                            .declared
                            .entry(val.clone())
                            .or_insert_with(|| s.clone());
                    }
                    return Ok(val.clone());
                }
                let b = self.eval_in_entry(base, st)?;
                let sym = format!("{b}_{name}");
                st.env
                    .declared
                    .entry(sym.clone())
                    .or_insert_with(|| "Int".to_owned());
                Ok(sym)
            }
            _ => self.eval_spec_expr(expr, st, None),
        }
    }

    /// Builds the evaluation environment for `#protocol` expressions: ALL protocol parameters
    /// bound to their ACTUAL `#spec` argument expressions + ALL current ghost variables!
    fn build_proto_eval_env(
        &self,
        st: &mut ProtoExecState,
        ret_smt: Option<&str>,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut penv = st.ghost.clone();
        for (pn, pt) in &self.machine.params {
            if let Some(arg_expr) = self.proto_arg_exprs.get(pn) {
                let v = self.eval_spec_expr(arg_expr, st, ret_smt)?;
                penv.insert(pn.clone(), v);
            } else {
                let s = smt_sort_from_ty_or_init(pt, None);
                st.env.declared.entry(pn.clone()).or_insert(s);
                penv.insert(pn.clone(), pn.clone());
            }
        }
        Ok(penv)
    }

    fn emit_vc(
        &mut self,
        label: &str,
        st: &ProtoExecState,
        extra_hyps: &[String],
        conclusion: String,
        allow_vacuous: bool,
    ) {
        self.vc_counter += 1;
        let mut hyps = st.env.type_domain_hyps();
        hyps.extend(st.hyps.iter().cloned());
        hyps.extend(extra_hyps.iter().cloned());
        let decls = st.env.declarations();
        let uses_seq = conclusion.contains("seq.")
            || hyps.iter().any(|h| h.contains("seq."))
            || decls.iter().any(|d| d.contains("(Seq "));
        let logic = if uses_seq { "QF_SLIA" } else { "QF_LIA" };
        self.vcs.push(SmtVc {
            name: format!(
                "{}::{}::{}_{}",
                self.func.name, self.machine.name, label, self.vc_counter
            ),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion,
            allow_vacuous,
        });
    }

    /// Checks EVERY `proto.ensures` clause at a `Terminator::Return`!
    fn check_return_ensures(&mut self, st: &mut ProtoExecState, ret_smt: &str) {
        let penv = match self.build_proto_eval_env(st, Some(ret_smt)) {
            Ok(p) => p,
            Err(err) => {
                self.unsupported_reason = Some(err);
                return;
            }
        };
        if self.machine.ensures.is_empty() {
            // Even an empty `#protocol` emits 1 explicit check (`true`) so 0-VC bypass never occurs.
            self.emit_vc("return_ensures_empty", st, &[], "true".to_owned(), true);
            return;
        }
        let mut parts = Vec::with_capacity(self.machine.ensures.len());
        for e in &self.machine.ensures {
            match eval_proto_expr(e, &penv) {
                Ok(s) => parts.push(s),
                Err(err) => {
                    self.unsupported_reason = Some(err);
                    return;
                }
            }
        }
        let concl = if parts.len() == 1 {
            parts[0].clone()
        } else {
            format!("(and {})", parts.join(" "))
        };
        self.emit_vc("return_ensures", st, &[], concl, true);
    }

    /// Symbolically executes the actual cancel-cleanup CFG starting at `start_bb` with
    /// `is_cancelled() == true`, tracking exact field writes (`+= 0`, `+= 1`, `+= 2`, repeated
    /// writes, branches, `&mut` aliases) and cleanup-phase `after` handlers!
    /// Returns a list of `(exit_state, path_extra_hyps)` for every reachable cleanup exit path.
    fn run_cleanup_cfg_paths(
        &mut self,
        start_bb: usize,
        init_st: &ProtoExecState,
    ) -> Vec<ProtoExecState> {
        let mut exits = Vec::new();
        let mut stack: Vec<(usize, ProtoExecState, BTreeSet<usize>)> =
            vec![(start_bb, init_st.clone(), BTreeSet::new())];
        let mut steps = 0usize;
        while let Some((bi, mut cst, mut visited)) = stack.pop() {
            steps += 1;
            if steps > 128 || !visited.insert(bi) {
                self.truncated = true;
                return exits;
            }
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
                Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap { .. } => {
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
                    cst.hyps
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
                            bst.hyps.push(if *val != 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            bst.hyps.push(format!("(= {d_smt} {val})"));
                        }
                        stack.push((tgt.index(), bst, visited.clone()));
                    }
                    let mut est = cst;
                    for (val, _) in arms {
                        if is_bool {
                            est.hyps.push(if *val == 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            est.hyps.push(format!("(not (= {d_smt} {val}))"));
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
                    // On a cancel edge, `is_cancelled()` is guaranteed `true`!
                    if matches!(callee, Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled)) {
                        if let Some(dl) = dest.as_local() {
                            cst.env.local_expr.insert(dl, "true".to_owned());
                        }
                        stack.push((target.index(), cst, visited));
                        continue;
                    }
                    // Run any `after[phase=cleanup | all]` handlers observed during cleanup!
                    let matched = self.matching_after_handlers(callee, &cst.env, true);
                    if !matched.is_empty() {
                        let arg_smts: Vec<String> =
                            args.iter().map(|a| cst.env.operand_smt(a)).collect();
                        let ret_sym = dest.as_local().map(|dl| cst.env.fresh_sym_for_local(dl));
                        let mut penv = match self.build_proto_eval_env(&mut cst, None) {
                            Ok(p) => p,
                            Err(err) => {
                                self.unsupported_reason = Some(err);
                                return exits;
                            }
                        };
                        for h in &matched {
                            let tr = match compile_after_transition(
                                h,
                                &penv,
                                &arg_smts,
                                ret_sym.as_deref(),
                            ) {
                                Ok(t) => t,
                                Err(err) => {
                                    self.unsupported_reason = Some(err);
                                    return exits;
                                }
                            };
                            for (guard, assert_smt) in tr.asserts {
                                let concl = if guard == "true" {
                                    assert_smt
                                } else {
                                    format!("(=> {guard} {assert_smt})")
                                };
                                self.emit_vc(
                                    &format!("cleanup_after_{}", h.callee),
                                    &cst,
                                    &[],
                                    concl,
                                    true,
                                );
                            }
                            penv = tr.next_state;
                        }
                        for (gn, _, _) in &self.machine.ghost_vars {
                            if let Some(nv) = penv.get(gn) {
                                cst.ghost.insert(gn.clone(), nv.clone());
                            }
                        }
                        stack.push((target.index(), cst, visited));
                        continue;
                    }
                    if let Some(dl) = dest.as_local() {
                        cst.env.fresh_sym_for_local(dl);
                    }
                    stack.push((target.index(), cst, visited));
                }
            }
        }
        exits
    }

    /// Checks EVERY `proto.ensures_cancel` + `spec.ensures_cancel` clause at a suspension point
    /// or cancel edge by symbolically executing the actual cleanup CFG (computing exact arithmetic
    /// deltas `(- final_val entry_val)` for `contribution(...)` and executing cleanup observers!).
    fn check_cancel_edge(&mut self, st: &mut ProtoExecState, cancel_bb: Option<usize>) {
        // Determine cleanup CFG entry block (either the explicit `CallCancel` target or the
        // entry root of `cancel_unwind_blocks`).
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

        // Snapshot pre-cleanup field values for exact `contribution(obj.field)` arithmetic deltas!
        let mut contrib_targets: Vec<(usize, Local, FieldIdx, String)> = Vec::new();
        for (idx, ce) in self.spec_ensures_cancel.iter().enumerate() {
            if let Some((cloc, cfi)) = resolve_contribution_target(ce, self.func, self.ir) {
                let pre_val = st
                    .env
                    .field_expr
                    .get(&(cloc, cfi))
                    .cloned()
                    .or_else(|| self.entry_env.field_expr.get(&(cloc, cfi)).cloned())
                    .unwrap_or_else(|| format!("__field_{}_{}", cloc.index(), cfi.0));
                contrib_targets.push((idx, cloc, cfi, pre_val));
            }
        }

        // Symbolically execute the cleanup CFG (if present) or keep current state if no cleanup exists.
        let exit_states = match cleanup_entry {
            Some(entry_bb) => self.run_cleanup_cfg_paths(entry_bb, st),
            None => vec![st.clone()],
        };

        // Also check AST `defer` blocks for calls to `after[phase=all]` observers that might not
        // appear on a synthetic IR cancel edge.
        let mut ast_defer_called_all_cb = false;
        if cleanup_entry.is_none()
            && let Some(amod) = self.ast_mod
        {
            let short_fn = self.func.name.rsplit('.').next().unwrap_or(&self.func.name);
            for ah in &self.machine.after_handlers {
                if ah.phase != AfterPhase::Body
                    && ast_fn_defer_calls_ident(amod, short_fn, &ah.callee)
                {
                    ast_defer_called_all_cb = true;
                }
            }
        }

        for mut exit_st in exit_states {
            let penv = match self.build_proto_eval_env(&mut exit_st, None) {
                Ok(p) => p,
                Err(err) => {
                    self.unsupported_reason = Some(err);
                    return;
                }
            };
            let mut concls = Vec::new();
            for ce in &self.machine.ensures_cancel {
                match eval_proto_expr(ce, &penv) {
                    Ok(s) => concls.push(s),
                    Err(err) => {
                        self.unsupported_reason = Some(err);
                        return;
                    }
                }
            }
            if ast_defer_called_all_cb {
                concls.push("false".to_owned());
            }

            let mut extra_hyps = Vec::new();
            for (idx, ce) in self.spec_ensures_cancel.iter().enumerate() {
                if let Some(&(_, cloc, cfi, ref pre_val)) =
                    contrib_targets.iter().find(|(i, _, _, _)| *i == idx)
                {
                    let post_val = exit_st
                        .env
                        .field_expr
                        .get(&(cloc, cfi))
                        .cloned()
                        .unwrap_or_else(|| pre_val.clone());
                    // Exact arithmetic delta: `(- post_val pre_val)`!
                    // Distinguishes `+= 0` (0), `+= 1` (1), `+= 2` (2), `+= 1; += 1` (2), and branches!
                    let delta_smt = if post_val == *pre_val {
                        "0".to_owned()
                    } else {
                        format!("(- {post_val} {pre_val})")
                    };
                    let c_smt = match eval_proto_expr(ce, &penv) {
                        Ok(s) => s,
                        Err(err) => {
                            self.unsupported_reason = Some(err);
                            return;
                        }
                    };
                    if let Err(err) = bind_contrib_symbols(
                        ce,
                        &penv,
                        &delta_smt,
                        &mut exit_st.env,
                        &mut extra_hyps,
                    ) {
                        self.unsupported_reason = Some(err);
                        return;
                    }
                    concls.push(c_smt);
                } else {
                    match eval_proto_expr(ce, &penv) {
                        Ok(s) => concls.push(s),
                        Err(err) => {
                            self.unsupported_reason = Some(err);
                            return;
                        }
                    }
                }
            }

            if concls.is_empty() {
                continue;
            }
            let concl = if concls.len() == 1 {
                concls[0].clone()
            } else {
                format!("(and {})", concls.join(" "))
            };
            self.emit_vc("cancel_edge", &exit_st, &extra_hyps, concl, true);
        }
    }

    /// Detects and soundly summarizes an inner data-building loop `while j < limit` that contains
    /// NO protocol `after` callbacks!
    fn try_summarize_inner_slice_loop(
        &self,
        hdr: usize,
        st: &ProtoExecState,
    ) -> Option<InnerSliceLoopSummary> {
        let loop_blocks = self.natural_loops.get(&hdr)?;
        // Must contain NO protocol `after` calls and NO nested sub-loops!
        for &bi in loop_blocks {
            if bi != hdr && self.natural_loops.contains_key(&bi) {
                return None;
            }
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator
                && !self
                    .matching_after_handlers(callee, &st.env, false)
                    .is_empty()
            {
                return None;
            }
        }

        // Find header comparison `idx < bound` -> `Switch(cond, body_bb, exit_bb)`.
        let mut hdr_env = st.env.clone();
        let mut cur = hdr;
        let mut idx_local: Option<Local> = None;
        let mut bound_smt: Option<String> = None;
        let mut body_bb: Option<usize> = None;
        let mut exit_bb: Option<usize> = None;
        let mut hdr_copy_of: BTreeMap<Local, Local> = BTreeMap::new();

        for _ in 0..4 {
            let blk = self.func.body.blocks.get(cur)?;
            for inst in &blk.instructions {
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
                        lhs: Operand::Copy(lp) | Operand::Move(lp),
                        rhs,
                    } = value
                        && let Some(ll) = lp.as_local()
                    {
                        let root = hdr_copy_of.get(&ll).copied().unwrap_or(ll);
                        idx_local = Some(root);
                        bound_smt = Some(hdr_env.operand_smt(rhs));
                    }
                    hdr_env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } if loop_blocks.contains(&target.index()) => {
                    cur = target.index();
                }
                Terminator::Switch {
                    arms, otherwise, ..
                } => {
                    let t_bb = arms
                        .iter()
                        .find(|(v, _)| *v != 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    let f_bb = arms
                        .iter()
                        .find(|(v, _)| *v == 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    if loop_blocks.contains(&t_bb) && !loop_blocks.contains(&f_bb) {
                        body_bb = Some(t_bb);
                        exit_bb = Some(f_bb);
                    }
                    break;
                }
                _ => break,
            }
        }

        let (idx_loc, hi_smt, body_start, exit_bb) = (idx_local?, bound_smt?, body_bb?, exit_bb?);
        let lo_smt = st.env.local_expr.get(&idx_loc)?.clone();

        // Collect all modified locals inside `loop_blocks`.
        let mut modified_locals = BTreeSet::new();
        for &bi in loop_blocks {
            for inst in &self.func.body.blocks[bi].instructions {
                if let InstructionKind::Assign { dest, .. } = &inst.kind
                    && let Some(dl) = dest.as_local()
                {
                    modified_locals.insert(dl);
                }
            }
            if let Terminator::Call { dest, .. } = &self.func.body.blocks[bi].terminator
                && let Some(dl) = dest.as_local()
            {
                modified_locals.insert(dl);
            }
        }

        // Symbolically execute ALL paths through ONE iteration from `body_start` back to `hdr`
        // with `idx_loc = iter_k_sym`! (Handles both straight-line `Map` loops and 1-branch
        // `if pred(item, q) { batch.push(item.id) }` `FilterMap` loops!)
        let iter_k_sym = format!("__inner_k_{hdr}");
        let mut init_iter = st.clone();
        init_iter.env.local_expr.insert(idx_loc, iter_k_sym.clone());

        #[derive(Clone)]
        struct PushObs {
            dst_local: Local,
            /// `Some((src_slot, index_smt, field_name))` if value is exact `src_slot.at(index).field`!
            field_proj: Option<ElemFieldProj>,
            /// Active filter predicate guarding this push (if any).
            guard_pred: Option<FilterPredObs>,
        }
        struct IterPathResult {
            pushes: Vec<PushObs>,
            counter_step: String,
        }
        type InnerIterFrame = (
            usize,
            ProtoExecState,
            Vec<PushObs>,
            Option<FilterPredObs>,
            BTreeSet<usize>,
        );

        let mut iter_results: Vec<IterPathResult> = Vec::new();
        let mut stack: Vec<InnerIterFrame> =
            vec![(body_start, init_iter, Vec::new(), None, BTreeSet::new())];

        while let Some((bb, mut ist, mut pushes, cur_guard, mut visited)) = stack.pop() {
            if bb == hdr {
                let step = ist
                    .env
                    .local_expr
                    .get(&idx_loc)
                    .cloned()
                    .unwrap_or_default();
                iter_results.push(IterPathResult {
                    pushes,
                    counter_step: step,
                });
                continue;
            }
            if !loop_blocks.contains(&bb) || !visited.insert(bb) {
                return None;
            }
            let blk = &self.func.body.blocks[bb];
            // Track locals that hold an exact field projection `borrowed_elem.field`!
            let mut local_field_proj: BTreeMap<Local, ElemFieldProj> = BTreeMap::new();
            for (&bl, (ss, ismt)) in &ist.borrowed_elem {
                local_field_proj.insert(bl, (*ss, ismt.clone(), None));
            }
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    if let Some(dl) = dest.as_local() {
                        match value {
                            Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                                if let PlaceRoot::Local(base) = p.root {
                                    if let Some((ss, ismt)) = ist.borrowed_elem.get(&base).cloned()
                                    {
                                        if let Some(fi) = first_field_proj(p) {
                                            let elem_ty = slot_elem_ty(self.func, self.ir, ss);
                                            let fname = elem_ty.and_then(|t| {
                                                field_name_for_adt_idx(self.ir, t, fi)
                                            });
                                            local_field_proj.insert(dl, (ss, ismt, fname));
                                        } else {
                                            ist.borrowed_elem.insert(dl, (ss, ismt.clone()));
                                            local_field_proj.insert(dl, (ss, ismt, None));
                                        }
                                    } else if let Some(fp) = local_field_proj.get(&base).cloned() {
                                        local_field_proj.insert(dl, fp);
                                    }
                                    if let Some(pf) = ist.filter_pred_local.get(&base).cloned() {
                                        ist.filter_pred_local.insert(dl, pf);
                                    }
                                }
                            }
                            Rvalue::Ref { place, .. } => {
                                if let PlaceRoot::Local(base) = place.root
                                    && let Some(be) = ist.borrowed_elem.get(&base).cloned()
                                {
                                    ist.borrowed_elem.insert(dl, be);
                                }
                            }
                            _ => {}
                        }
                    }
                    ist.env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                    stack.push((target.index(), ist, pushes, cur_guard, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let pred_info = match discr {
                        Operand::Copy(p) | Operand::Move(p) => p
                            .as_local()
                            .and_then(|l| ist.filter_pred_local.get(&l).cloned()),
                        _ => None,
                    };
                    let t_bb = arms
                        .iter()
                        .find(|(v, _)| *v != 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    let f_bb = arms
                        .iter()
                        .find(|(v, _)| *v == 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    stack.push((
                        t_bb,
                        ist.clone(),
                        pushes.clone(),
                        pred_info.or(cur_guard.clone()),
                        visited.clone(),
                    ));
                    stack.push((f_bb, ist, pushes, None, visited));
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
                                let ismt = ist.env.operand_smt(a1);
                                ist.borrowed_elem.insert(dl, (ss, ismt));
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                                && let Some((dst_loc, None)) = ist.env.resolve_vec_slot(a0)
                            {
                                let field_proj = match a1 {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        if let PlaceRoot::Local(base) = p.root {
                                            if let Some(fp) = local_field_proj.get(&base).cloned() {
                                                if let Some(fi) = first_field_proj(p) {
                                                    let elem_ty =
                                                        slot_elem_ty(self.func, self.ir, fp.0);
                                                    let fname = elem_ty.and_then(|t| {
                                                        field_name_for_adt_idx(self.ir, t, fi)
                                                    });
                                                    Some((fp.0, fp.1, fname))
                                                } else {
                                                    Some(fp)
                                                }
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
                                && let Some((ss, ismt)) = ist.borrowed_elem.get(&al).cloned()
                            {
                                let pred_short = cf
                                    .name
                                    .split(['.', ':'])
                                    .next_back()
                                    .unwrap_or(&cf.name)
                                    .to_owned();
                                let extra_args: Vec<String> = args
                                    .iter()
                                    .skip(1)
                                    .map(|a| ist.env.operand_smt(a))
                                    .collect();
                                ist.filter_pred_local
                                    .insert(dl, (pred_short, ss, ismt, extra_args));
                            }
                        }
                        _ => {}
                    }
                    stack.push((target.index(), ist, pushes, cur_guard, visited));
                }
                _ => return None,
            }
        }

        if iter_results.is_empty() {
            return None;
        }
        // Find the destination `Vec` local pushed in at least one path.
        let dst_vec_local = iter_results
            .iter()
            .flat_map(|r| r.pushes.iter())
            .map(|p| p.dst_local)
            .next()?;

        // Check that EVERY iteration path increments `idx_loc` by exact `+ 1`.
        let step_ok = iter_results.iter().all(|r| {
            r.counter_step == format!("(+ {iter_k_sym} 1)")
                || r.counter_step == format!("(+ 1 {iter_k_sym})")
        });

        // Case A: Unconditional 1-path `Map` loop (e.g. `page.push(rec.seq_no)`):
        // MUST have 1 path, 1 push, exact index `== iter_k_sym`, exact field projection!
        if iter_results.len() == 1 {
            let r = &iter_results[0];
            let src_slot = r
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.model_bindings.first().map(|m| m.src_slot))?;
            let verified = if step_ok
                && r.pushes.len() == 1
                && let Some((ss, ismt, fname)) = &r.pushes[0].field_proj
                && *ismt == iter_k_sym
            {
                let _ = ss;
                let tag = match fname {
                    Some(f) => format!("map_{}", sanitize_smt_ident(f)),
                    None => "id".to_owned(),
                };
                Some(ModelTransform {
                    op_tag: tag,
                    filter_pred: None,
                    filter_extra_args: Vec::new(),
                    map_field: fname.clone(),
                    length_preserving: true,
                })
            } else {
                None
            };
            return Some(InnerSliceLoopSummary {
                exit_bb,
                dst_vec_local,
                src_slot,
                lo_smt,
                hi_smt,
                verified_transform: verified,
                modified_locals,
            });
        }

        // Case B: 2-path `FilterMap` loop (`if pred(item, q) { batch.push(item.id) }`):
        // One path pushes 1 element guarded by `pred(src[k], extra_args...)`, the other path pushes 0 elements!
        if iter_results.len() == 2 {
            let push_path = iter_results.iter().find(|r| !r.pushes.is_empty())?;
            let skip_path = iter_results.iter().find(|r| r.pushes.is_empty());
            let src_slot = push_path
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.model_bindings.first().map(|m| m.src_slot))?;
            let verified = if step_ok
                && skip_path.is_some()
                && push_path.pushes.len() == 1
                && let Some((ss, ismt, fname)) = &push_path.pushes[0].field_proj
                && *ismt == iter_k_sym
                && let Some((pred_fn, p_ss, p_ismt, extra_args)) = &push_path.pushes[0].guard_pred
                && p_ss == ss
                && *p_ismt == iter_k_sym
            {
                let field = fname.clone().unwrap_or_else(|| "elem".to_owned());
                let tag = build_filter_map_op_tag(pred_fn, extra_args, &field);
                Some(ModelTransform {
                    op_tag: tag,
                    filter_pred: Some(pred_fn.clone()),
                    filter_extra_args: extra_args.clone(),
                    map_field: fname.clone(),
                    length_preserving: false,
                })
            } else {
                None
            };
            return Some(InnerSliceLoopSummary {
                exit_bb,
                dst_vec_local,
                src_slot,
                lo_smt,
                hi_smt,
                verified_transform: verified,
                modified_locals,
            });
        }

        None
    }

    /// Detects a loop header `hdr` that contains protocol `after` calls (such as `while pos < count`
    /// in `OrderedChunks`/`PagedStream`/`CountPages`, or `while i < n { use_res(h); i += 1 }` in
    /// `OpenUseClose`), and executes the sound Hoare-logic loop rule:
    /// - Branch 0 (loop skipped, `¬loop_cond` at entry): continue to `exit_bb` with entry state!
    /// - Branch 1 (loop entered, `loop_cond` holds at entry):
    ///   - Determine the loop's exact ghost write-set (`ghost_writes`) by scanning all `after`
    ///     handlers invoked inside `loop_blocks`.
    ///   - Frame EVERY non-written ghost variable (e.g. `state == 1` in `OpenUseClose`!) automatically!
    ///   - Construct the inductive loop-head state `(inv_state)`:
    ///     - `cursor = pos_inv` with `0 <= pos_inv < bound` (when `bound` is the upper bound),
    ///     - For each written `Int` ghost var `g` incremented in loop: `g_inv >= g_entry` (Init: `g_entry >= g_entry`),
    ///     - For each written `Bool` ghost var `b`: stays `b_entry` while looping (verified on back-edge!),
    ///     - For each written `Seq` ghost var `d`: if loop reads `src_slot` via verified inner slice
    ///       transform `T` and `d_entry == seq.empty`, `d_inv == mseq_<T>_<src>_0_pos` (Init: `pos == 0 => mseq_0_0 == seq.empty`!);
    ///       otherwise fresh unconstrained `d_inv`!
    ///   - Symbolically execute ONE full iteration from `body_bb`:
    ///     - Every `after` call inside the loop runs ALL matching `after` handlers & checks ALL `assert`s!
    ///     - Every early `Return` inside the loop checks ALL `proto.ensures`!
    ///     - Every suspension point inside the loop checks ALL `ensures_cancel`!
    ///     - On the back-edge returning to `hdr`:
    ///       - Branch 1a (continues looping, `next_cond` holds): check **Preservation** of the loop invariant!
    ///       - Branch 1b (exits loop, `¬next_cond` holds): flow the ACTUAL post-step state directly to `exit_bb`!
    fn execute_protocol_loop(&mut self, hdr: usize, st: ProtoExecState, depth: usize) {
        let Some(loop_blocks) = self.natural_loops.get(&hdr).cloned() else {
            return;
        };

        // 1. Inspect header `cursor < bound` -> `Switch(cond, body_bb, exit_bb)`.
        let mut hdr_env = st.env.clone();
        let mut cur = hdr;
        let mut cursor_loc: Option<Local> = None;
        let mut bound_loc: Option<Local> = None;
        let mut body_bb: Option<usize> = None;
        let mut exit_bb: Option<usize> = None;
        let mut copy_of: BTreeMap<Local, Local> = BTreeMap::new();

        for _ in 0..4 {
            let Some(blk) = self.func.body.blocks.get(cur) else {
                break;
            };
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
                    hdr_env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } if loop_blocks.contains(&target.index()) => {
                    cur = target.index();
                }
                Terminator::Switch {
                    arms, otherwise, ..
                } => {
                    let t_bb = arms
                        .iter()
                        .find(|(v, _)| *v != 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    let f_bb = arms
                        .iter()
                        .find(|(v, _)| *v == 0)
                        .map(|(_, b)| b.index())
                        .unwrap_or_else(|| otherwise.index());
                    if loop_blocks.contains(&t_bb) && !loop_blocks.contains(&f_bb) {
                        body_bb = Some(t_bb);
                        exit_bb = Some(f_bb);
                    }
                    break;
                }
                _ => break,
            }
        }

        let (Some(c_loc), Some(b_loc), Some(body_start), Some(exit_bb)) =
            (cursor_loc, bound_loc, body_bb, exit_bb)
        else {
            self.truncated = true;
            return;
        };

        let c_entry = st
            .env
            .local_expr
            .get(&c_loc)
            .cloned()
            .unwrap_or_else(|| "0".to_owned());
        let b_smt = st
            .env
            .local_expr
            .get(&b_loc)
            .cloned()
            .unwrap_or_else(|| "0".to_owned());

        // 2. Branch 0: Loop skipped (`!(c_entry < b_smt)`): continue straight to `exit_bb`!
        {
            let mut skip_st = st.clone();
            skip_st.hyps.push(format!("(>= {c_entry} {b_smt})"));
            // If `b_loc` is the length of a source Vec and `c_entry == 0`, then `b_smt == 0` => empty model slice!
            if c_entry == "0"
                && let Some(&src_slot) = skip_st.len_of_slot.get(&b_loc)
            {
                let sk = slot_key_name(self.func, self.ir, src_slot);
                for mb in &self.model_bindings {
                    if mb.src_slot == src_slot {
                        let total_sym = mb.transform.slice_sym(&sk, "0", "total");
                        skip_st
                            .env
                            .declared
                            .entry(total_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        skip_st
                            .hyps
                            .push(format!("(= {total_sym} (as seq.empty (Seq Int)))"));
                    }
                }
            }
            self.walk_cfg(exit_bb, skip_st, depth + 1, None);
        }

        // 3. Branch 1: Loop entered (`c_entry < b_smt`): compute exact ghost write-set of `loop_blocks`!
        // First propagate `Rvalue::Ref` / copy aliases inside `loop_blocks` so `Callee::DynSlot`
        // receivers (e.g. `let tmp = &emit_page; tmp(...)`) resolve to the true callback param!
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
        let mut ghost_written: BTreeSet<String> = BTreeSet::new();
        for &bi in &loop_blocks {
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                for h in self.matching_after_handlers(callee, &loop_alias_env, false) {
                    collect_written_ghost_vars(&h.stmts, &mut ghost_written);
                }
            }
        }

        // Compute the exact subset of `loop_blocks` that can reach `hdr` via a back-edge
        // (i.e., excluding early-return-only blocks like `aborted = true; return false`).
        let mut loop_preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut back_srcs: Vec<usize> = Vec::new();
        for &bi in &loop_blocks {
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
        let mut can_reach_hdr: BTreeSet<usize> = BTreeSet::new();
        let mut rq: VecDeque<usize> = VecDeque::new();
        for src in back_srcs {
            if can_reach_hdr.insert(src) {
                rq.push_back(src);
            }
        }
        while let Some(b) = rq.pop_front() {
            if b == hdr {
                continue;
            }
            if let Some(ps) = loop_preds.get(&b) {
                for &p in ps {
                    if can_reach_hdr.insert(p) {
                        rq.push_back(p);
                    }
                }
            }
        }

        // Sound complete loop write-set over ordinary locals & struct fields in `can_reach_hdr`!
        let mut written_locals_in_cycle: BTreeSet<Local> = BTreeSet::new();
        let mut written_fields_in_cycle: BTreeSet<(Local, FieldIdx)> = BTreeSet::new();
        for &bi in &can_reach_hdr {
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, .. } = &inst.kind {
                    if let Some(dl) = dest.as_local() {
                        if dl != c_loc {
                            written_locals_in_cycle.insert(dl);
                        }
                    } else if let PlaceRoot::Local(root) = dest.root
                        && let Some(fi) = first_field_proj(dest)
                    {
                        written_fields_in_cycle.insert((root, fi));
                    }
                }
            }
            if let Terminator::Call { dest, .. } = &blk.terminator
                && let Some(dl) = dest.as_local()
                && dl != c_loc
            {
                written_locals_in_cycle.insert(dl);
            }
        }

        // Probe whether `loop_blocks` contains an inner slice loop building a `Vec` from `b_loc`'s source!
        let inner_slice_info: Option<((Local, Option<FieldIdx>), ModelTransform)> = loop_blocks
            .iter()
            .filter(|&&bi| bi != hdr && self.natural_loops.contains_key(&bi))
            .find_map(|&sub_hdr| {
                let inner_blocks = self.natural_loops.get(&sub_hdr)?;
                let mut probe_st = st.clone();
                // Bind `c_loc` to symbolic `pos` for probing inner loop.
                probe_st.env.local_expr.insert(c_loc, "pos_inv".to_owned());
                // Step pre-inner-loop assignments in `loop_blocks \ inner_blocks` (in BFS order from `body_start`).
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
                    let mut succs = Vec::new();
                    match &blk.terminator {
                        Terminator::Goto { target }
                        | Terminator::Assert { target, .. }
                        | Terminator::Call { target, .. } => succs.push(target.index()),
                        Terminator::Switch {
                            arms, otherwise, ..
                        } => {
                            for (_, t) in arms {
                                succs.push(t.index());
                            }
                            succs.push(otherwise.index());
                        }
                        _ => {}
                    }
                    for succ in succs {
                        if seen.insert(succ) {
                            q.push_back(succ);
                        }
                    }
                }
                let s = self.try_summarize_inner_slice_loop(sub_hdr, &probe_st)?;
                Some((s.src_slot, s.verified_transform?))
            });

        // Build inductive loop-head state `inv_st`!
        let mut inv_st = st.clone();
        let pos_sym = format!("__pos_{hdr}");
        inv_st
            .env
            .declared
            .insert(pos_sym.clone(), "Int".to_owned());
        inv_st.env.local_expr.insert(c_loc, pos_sym.clone());
        inv_st.hyps.push(format!("(< {c_entry} {b_smt})"));
        inv_st.hyps.push(format!("(<= {c_entry} {pos_sym})"));
        inv_st.hyps.push(format!("(< {pos_sym} {b_smt})"));

        // Soundly havoc ALL loop-mutated ordinary locals & fields unless every write in
        // `can_reach_hdr` is provably self-preserving (matching `entry_val`), in which case
        // keep `entry_val` AND verify `(= next_val entry_val)` via SMT on every back-edge!
        let mut inv_local_framed: Vec<(Local, String)> = Vec::new();
        for &ml in &written_locals_in_cycle {
            let entry_val = st.env.local_expr.get(&ml).cloned();
            let self_preserving = if let Some(ref ev) = entry_val {
                let mut all_match = true;
                for &bi in &can_reach_hdr {
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind
                            && dest.as_local() == Some(ml)
                        {
                            let matches_ev = match value {
                                Rvalue::Use(op @ Operand::Const(_)) => {
                                    st.env.operand_smt(op) == *ev
                                }
                                Rvalue::Use(op @ (Operand::Copy(p) | Operand::Move(p))) => {
                                    p.as_local().is_some_and(|sl| {
                                        sl != c_loc
                                            && !written_locals_in_cycle.contains(&sl)
                                            && st.env.operand_smt(op) == *ev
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
                all_match
            } else {
                false
            };

            if self_preserving && let Some(ev) = entry_val {
                inv_st.env.local_expr.insert(ml, ev.clone());
                inv_local_framed.push((ml, ev));
            } else {
                inv_st.env.fresh_sym_for_local(ml);
                inv_st.len_of_slot.remove(&ml);
                inv_st.borrowed_elem.remove(&ml);
                inv_st.filter_pred_local.remove(&ml);
                inv_st.cancel_check_locals.remove(&ml);
                inv_st.guard_check_locals.remove(&ml);
                inv_st.neg_of_local.remove(&ml);
                inv_st.cb_result_locals.remove(&ml);
                inv_st.slice_vec_info.remove(&ml);
            }
        }
        for &(root, fi) in &written_fields_in_cycle {
            inv_st.env.havoc_field(root, fi);
        }

        // Save invariant formulas for checking Init + Preservation!
        let mut inv_ghost_entry: BTreeMap<String, String> = BTreeMap::new();
        let mut inv_int_lower_bounds: Vec<(String, String)> = Vec::new();
        let mut inv_bool_framed: Vec<(String, String)> = Vec::new();
        let mut inv_seq_target: Option<(String, (Local, Option<FieldIdx>), ModelTransform)> = None;

        for (gn, gs, _) in &self.machine.ghost_vars {
            let entry_val = st.ghost.get(gn).cloned().unwrap_or_else(|| gn.clone());
            inv_ghost_entry.insert(gn.clone(), entry_val.clone());
            if !ghost_written.contains(gn) {
                // NOT written inside loop => sound exact frame! Keeps `entry_val`!
                continue;
            }
            match gs.as_str() {
                "Int" => {
                    let g_inv = format!("__inv_{gn}_{hdr}");
                    inv_st.env.declared.insert(g_inv.clone(), "Int".to_owned());
                    inv_st.ghost.insert(gn.clone(), g_inv.clone());
                    inv_st.hyps.push(format!("(>= {g_inv} {entry_val})"));
                    inv_int_lower_bounds.push((gn.clone(), entry_val));
                }
                "Bool" => {
                    // Candidate invariant while looping: `gn` remains at its entry value `entry_val`!
                    // (Verified on back-edge!)
                    inv_st.ghost.insert(gn.clone(), entry_val.clone());
                    inv_bool_framed.push((gn.clone(), entry_val));
                }
                "(Seq Int)" => {
                    if let Some((src_slot, ref tr)) = inner_slice_info
                        && c_entry == "0"
                        && entry_val == "(as seq.empty (Seq Int))"
                    {
                        // Candidate inductive invariant: `gn == model_code(src, 0, pos_inv)`!
                        // (Note: uses `tr`, the ACTUAL code's verified inner-loop transform,
                        // NEVER blindly `expected_pages`! And Init `0 == 0 => mseq_0_0 == []` holds!)
                        let sk = slot_key_name(self.func, self.ir, src_slot);
                        let pos_k = sanitize_smt_ident(&pos_sym);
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
                        // Sound same-transform partition for `0 <= pos < total`:
                        // `mseq_T(src, 0, total) == mseq_T(src, 0, pos) ++ mseq_T(src, pos, total)`.
                        inv_st
                            .hyps
                            .push(format!("(= {total_sym} (seq.++ {prefix_sym} {tail_sym}))"));
                        inv_st.ghost.insert(gn.clone(), prefix_sym);
                        inv_seq_target = Some((gn.clone(), src_slot, tr.clone()));
                    } else {
                        let g_inv = format!("__inv_{gn}_{hdr}");
                        inv_st
                            .env
                            .declared
                            .insert(g_inv.clone(), "(Seq Int)".to_owned());
                        inv_st.ghost.insert(gn.clone(), g_inv);
                    }
                }
                _ => {}
            }
        }

        let loop_ctx = ActiveProtocolLoop {
            hdr,
            exit_bb,
            cursor_loc: c_loc,
            pos_sym,
            bound_smt: b_smt,
            int_lower_bounds: inv_int_lower_bounds,
            bool_framed: inv_bool_framed,
            local_framed: inv_local_framed,
            seq_target: inv_seq_target,
        };

        self.walk_cfg(body_start, inv_st, depth + 1, Some(&loop_ctx));
    }

    fn walk_cfg(
        &mut self,
        bi: usize,
        mut st: ProtoExecState,
        depth: usize,
        active_loop: Option<&ActiveProtocolLoop>,
    ) {
        if bi >= self.func.body.blocks.len() {
            return;
        }
        if depth > 128 || self.vcs.len() > 512 {
            self.truncated = true;
            return;
        }

        // Did we hit the back-edge of the active protocol loop?
        if let Some(lp) = active_loop
            && bi == lp.hdr
        {
            let next_pos = st
                .env
                .local_expr
                .get(&lp.cursor_loc)
                .cloned()
                .unwrap_or_else(|| lp.pos_sym.clone());

            // Check strict progress `next_pos > pos_sym` and bound `next_pos <= bound_smt`!
            // Branch 1a (continues looping: `next_pos < bound_smt`): CHECK PRESERVATION!
            {
                let mut cont_st = st.clone();
                cont_st
                    .hyps
                    .push(format!("(< {next_pos} {})", lp.bound_smt));
                let mut pres_concls = Vec::new();
                for (gn, lb) in &lp.int_lower_bounds {
                    if let Some(gv) = cont_st.ghost.get(gn) {
                        pres_concls.push(format!("(>= {gv} {lb})"));
                    }
                }
                for (gn, expected_b) in &lp.bool_framed {
                    if let Some(gv) = cont_st.ghost.get(gn) {
                        pres_concls.push(format!("(= {gv} {expected_b})"));
                    }
                }
                for (ml, expected_val) in &lp.local_framed {
                    if let Some(lv) = cont_st.env.local_expr.get(ml) {
                        pres_concls.push(format!("(= {lv} {expected_val})"));
                    }
                }
                if let Some((gn, src_slot, tr)) = &lp.seq_target
                    && let Some(gv) = cont_st.ghost.get(gn).cloned()
                {
                    let sk = slot_key_name(self.func, self.ir, *src_slot);
                    let target_sym = tr.slice_sym(&sk, "0", &sanitize_smt_ident(&next_pos));
                    cont_st
                        .env
                        .declared
                        .entry(target_sym.clone())
                        .or_insert_with(|| "(Seq Int)".to_owned());
                    pres_concls.push(format!("(= {gv} {target_sym})"));
                }
                if !pres_concls.is_empty() {
                    let concl = if pres_concls.len() == 1 {
                        pres_concls[0].clone()
                    } else {
                        format!("(and {})", pres_concls.join(" "))
                    };
                    self.emit_vc("loop_preservation", &cont_st, &[], concl, true);
                }
            }

            // Branch 1b (loop finishes: `next_pos >= bound_smt`): flow post-step state into `exit_bb`!
            {
                let mut exit_st = st;
                exit_st
                    .hyps
                    .push(format!("(>= {next_pos} {})", lp.bound_smt));
                // When `next_pos == bound_smt` (the full total), equate `mseq_0_<next_pos>` with `mseq_0_total`!
                if let Some((_, src_slot, tr)) = &lp.seq_target {
                    let sk = slot_key_name(self.func, self.ir, *src_slot);
                    let lim_sym = tr.slice_sym(&sk, "0", &sanitize_smt_ident(&next_pos));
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
                    exit_st.hyps.push(format!(
                        "(=> (= {next_pos} {}) (= {lim_sym} {tot_sym}))",
                        lp.bound_smt
                    ));
                }
                self.walk_cfg(lp.exit_bb, exit_st, depth + 1, None);
            }
            return;
        }

        // Entering a natural loop header (not currently active)?
        if self.natural_loops.contains_key(&bi) {
            // Try inner pure data-building slice loop first (no protocol callbacks inside)!
            if let Some(inner) = self.try_summarize_inner_slice_loop(bi, &st) {
                for ml in inner.modified_locals {
                    if ml != inner.dst_vec_local {
                        st.env.fresh_sym_for_local(ml);
                    }
                }
                if let Some(tr) = inner.verified_transform {
                    let sk = slot_key_name(self.func, self.ir, inner.src_slot);
                    let lo_k = sanitize_smt_ident(&inner.lo_smt);
                    let hi_k = sanitize_smt_ident(&inner.hi_smt);
                    let slice_sym = tr.slice_sym(&sk, &lo_k, &hi_k);
                    st.env
                        .declared
                        .entry(slice_sym.clone())
                        .or_insert_with(|| "(Seq Int)".to_owned());
                    st.env
                        .local_expr
                        .insert(inner.dst_vec_local, slice_sym.clone());
                    st.env.local_is_seq.insert(inner.dst_vec_local);
                    st.slice_vec_info.insert(
                        inner.dst_vec_local,
                        (
                            inner.src_slot,
                            inner.lo_smt.clone(),
                            inner.hi_smt.clone(),
                            tr.clone(),
                        ),
                    );

                    // Emit sound split axioms for the SAME `(tr.op_tag, src_slot)` ONLY!
                    let pref_lo = tr.slice_sym(&sk, "0", &lo_k);
                    let pref_hi = tr.slice_sym(&sk, "0", &hi_k);
                    let rest_hi = tr.slice_sym(&sk, &hi_k, "total");
                    let full_tot = tr.slice_sym(&sk, "0", "total");
                    for s in [&pref_lo, &pref_hi, &rest_hi, &full_tot] {
                        st.env
                            .declared
                            .entry(s.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                    }
                    let ax_key = format!("{}_{}_{}", tr.op_tag, lo_k, hi_k);
                    if st.slice_axioms_emitted.insert(ax_key) {
                        // Replace any superseded coarse partition `(= full_tot (seq.++ pref_lo tail_lo))`
                        // with the strictly stronger refined partition `pref_hi = pref_lo ++ slice`
                        // and `full_tot = pref_hi ++ rest_hi` (avoids overlapping word equations).
                        let coarse_prefix = format!("(= {full_tot} (seq.++ {pref_lo} ");
                        st.hyps.retain(|h| !h.starts_with(&coarse_prefix));
                        st.hyps
                            .push(format!("(= {pref_hi} (seq.++ {pref_lo} {slice_sym}))"));
                        st.hyps
                            .push(format!("(= {full_tot} (seq.++ {pref_hi} {rest_hi}))"));
                        if let Some(lp) = active_loop {
                            st.hyps.push(format!(
                                "(=> (= {} {}) (= {rest_hi} (as seq.empty (Seq Int))))",
                                inner.hi_smt, lp.bound_smt
                            ));
                        }
                        if tr.length_preserving {
                            // Exact length preservation for `map` (no filter): when `lo < hi`, `len(slice) >= 1`!
                            st.hyps.push(format!(
                                "(=> (< {} {}) (>= (seq.len {slice_sym}) 1))",
                                inner.lo_smt, inner.hi_smt
                            ));
                            if let Some(lp) = active_loop {
                                st.hyps.push(format!(
                                    "(=> (< {} {}) (>= (seq.len {rest_hi}) 1))",
                                    inner.hi_smt, lp.bound_smt
                                ));
                            }
                        }
                    }
                } else {
                    // Unverified/mutated inner loop (`index0`, `double`, `constant 0`, `stride2`):
                    // produce a fresh unconstrained `(Seq Int)` so it NEVER falsely equals `mseq_*`!
                    let fresh = st.env.fresh_seq_sym("unverified_batch");
                    st.env.local_expr.insert(inner.dst_vec_local, fresh);
                    st.env.local_is_seq.insert(inner.dst_vec_local);
                }
                self.walk_cfg(inner.exit_bb, st, depth + 1, active_loop);
                return;
            }
            // Otherwise, it's an outer protocol loop (contains `after` callbacks)!
            if active_loop.is_none() {
                self.execute_protocol_loop(bi, st, depth);
                return;
            }
        }

        // Execute block instructions cleanly on `st.env` (also tracking `neg_of_local` & `len_of_slot`).
        let blk = &self.func.body.blocks[bi];
        for inst in &blk.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind {
                if let Some(dl) = dest.as_local() {
                    match value {
                        Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                            if let Some(sl) = p.as_local() {
                                if let Some(&ss) = st.len_of_slot.get(&sl) {
                                    st.len_of_slot.insert(dl, ss);
                                }
                                if st.cancel_check_locals.contains(&sl) {
                                    st.cancel_check_locals.insert(dl);
                                }
                                if let Some(g) = st.guard_check_locals.get(&sl).cloned() {
                                    st.guard_check_locals.insert(dl, g);
                                }
                                if st.cb_result_locals.contains(&sl) {
                                    st.cb_result_locals.insert(dl);
                                }
                                if let Some(&n) = st.neg_of_local.get(&sl) {
                                    st.neg_of_local.insert(dl, n);
                                }
                                if let Some(si) = st.slice_vec_info.get(&sl).cloned() {
                                    st.slice_vec_info.insert(dl, si);
                                }
                            }
                        }
                        Rvalue::Unary {
                            op: UnOp::Not,
                            operand: Operand::Copy(p) | Operand::Move(p),
                        } => {
                            if let Some(sl) = p.as_local() {
                                st.neg_of_local.insert(dl, sl);
                            }
                        }
                        _ => {}
                    }
                }
                st.env.step_assign(dest, value);
            }
        }

        // Dispatch terminator!
        match &blk.terminator {
            Terminator::Return { value } => {
                let ret_smt = st.env.operand_smt(value);
                self.check_return_ensures(&mut st, &ret_smt);
            }
            Terminator::Goto { target } => {
                self.walk_cfg(target.index(), st, depth + 1, active_loop);
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                ..
            } => {
                let c = st.env.operand_smt(cond);
                st.hyps
                    .push(if *expected { c } else { format!("(not {c})") });
                self.walk_cfg(target.index(), st, depth + 1, active_loop);
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = st.env.operand_smt(discr);
                let is_bool = st.env.is_bool_operand(discr);
                let discr_loc = match discr {
                    Operand::Copy(p) | Operand::Move(p) => p.as_local(),
                    _ => None,
                };
                // Determine if branching on `is_cancelled()`, `!is_active(arg)`, or `!cb(...)`!
                let (true_cancel, false_cancel, true_inact, false_inact, true_rej, false_rej) =
                    if let Some(dl) = discr_loc {
                        if st.cancel_check_locals.contains(&dl) {
                            (true, false, None, None, false, false)
                        } else if let Some(ga) = st.guard_check_locals.get(&dl).cloned() {
                            (false, false, None, Some(ga), false, false)
                        } else if st.cb_result_locals.contains(&dl) {
                            (false, false, None, None, false, true)
                        } else if let Some(&neg_src) = st.neg_of_local.get(&dl) {
                            if st.cancel_check_locals.contains(&neg_src) {
                                (false, true, None, None, false, false)
                            } else if let Some(ga) = st.guard_check_locals.get(&neg_src).cloned() {
                                (false, false, Some(ga), None, false, false)
                            } else if st.cb_result_locals.contains(&neg_src) {
                                (false, false, None, None, true, false)
                            } else {
                                (false, false, None, None, false, false)
                            }
                        } else {
                            (false, false, None, None, false, false)
                        }
                    } else {
                        (false, false, None, None, false, false)
                    };

                // Helper to apply abort observation flags on true/false branches.
                let expected_id_opt = self.expected_id_smt.clone();
                let apply_obs = |bst: &mut ProtoExecState, is_true_br: bool| {
                    if (is_true_br && true_cancel) || (!is_true_br && false_cancel) {
                        bst.obs.cancelled = "true".to_owned();
                    }
                    let inact_arg = if is_true_br {
                        true_inact.as_ref()
                    } else {
                        false_inact.as_ref()
                    };
                    if let Some(ga) = inact_arg {
                        // Guard callback only establishes `inactive` for THIS stream/gen if its
                        // argument actually equals the protocol's expected stream/gen ID!
                        let cond = if let Some(exp_id) = &expected_id_opt {
                            format!("(= {ga} {exp_id})")
                        } else {
                            "true".to_owned()
                        };
                        bst.obs.inactive = ObsFlags::or_bool(&bst.obs.inactive, &cond);
                    }
                    if (is_true_br && true_rej) || (!is_true_br && false_rej) {
                        bst.obs.rejected = "true".to_owned();
                    }
                };

                // Short-circuit statically known `"true"` / `"false"` discriminants to avoid dead paths!
                if is_bool && (d_smt == "true" || d_smt == "false") {
                    let val_is_true = d_smt == "true";
                    let chosen = arms
                        .iter()
                        .find(|(v, _)| (*v != 0) == val_is_true)
                        .map(|(_, t)| t.index())
                        .unwrap_or_else(|| otherwise.index());
                    apply_obs(&mut st, val_is_true);
                    self.walk_cfg(chosen, st, depth + 1, active_loop);
                    return;
                }

                for (val, target) in arms {
                    let mut bst = st.clone();
                    if is_bool {
                        let is_t = *val != 0;
                        bst.hyps.push(if is_t {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                        apply_obs(&mut bst, is_t);
                    } else {
                        bst.hyps.push(format!("(= {d_smt} {val})"));
                    }
                    self.walk_cfg(target.index(), bst, depth + 1, active_loop);
                }
                let mut est = st;
                for (val, _) in arms {
                    if is_bool {
                        let is_t = *val == 0;
                        est.hyps.push(if is_t {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                        apply_obs(&mut est, is_t);
                    } else {
                        est.hyps.push(format!("(not (= {d_smt} {val}))"));
                    }
                }
                self.walk_cfg(otherwise.index(), est, depth + 1, active_loop);
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                cancel,
            } => {
                // 1. If this call can suspend or unwind on cancel, check the cancel edge BEFORE advancing!
                if self.is_suspend_call(callee) || cancel.is_some() {
                    self.check_cancel_edge(&mut st, cancel.map(|c| c.index()));
                }

                // 2. Check if this call matches ANY `#protocol` `after` handler(s) for the current phase!
                let in_cleanup = self.cancel_unwind_blocks.contains(&bi);
                let matched_handlers = self.matching_after_handlers(callee, &st.env, in_cleanup);
                if !matched_handlers.is_empty() {
                    let arg_smts: Vec<String> =
                        args.iter().map(|a| st.env.operand_smt(a)).collect();
                    let ret_is_bool = dest
                        .as_local()
                        .is_some_and(|dl| st.env.local_is_bool.contains(&dl));
                    let any_branches_on_ret = matched_handlers.iter().any(|h| {
                        h.ret
                            .as_ref()
                            .is_some_and(|r| stmts_branch_on_ident(&h.stmts, r))
                    });

                    // Split Bool return into `true` and `false` branches so BOTH accept & reject
                    // `after` assertions execute cleanly without `ite` over `(Seq Int)`!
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
                                bst.obs.rejected = "true".to_owned();
                            }
                            Some(bval.to_owned())
                        } else {
                            dest.as_local().map(|dl| {
                                bst.cb_result_locals.insert(dl);
                                bst.env.fresh_sym_for_local(dl)
                            })
                        };

                        // Build protocol eval env (all protocol params + current ghost vars),
                        // run ALL matching `after` handlers in order, and immediately check EVERY assert!
                        let mut penv = match self.build_proto_eval_env(&mut bst, None) {
                            Ok(p) => p,
                            Err(err) => {
                                self.unsupported_reason = Some(err);
                                return;
                            }
                        };
                        for h in &matched_handlers {
                            let tr = match compile_after_transition(
                                h,
                                &penv,
                                &arg_smts,
                                ret_sym.as_deref(),
                            ) {
                                Ok(t) => t,
                                Err(err) => {
                                    self.unsupported_reason = Some(err);
                                    return;
                                }
                            };
                            for (guard, assert_smt) in tr.asserts {
                                let concl = if guard == "true" {
                                    assert_smt
                                } else {
                                    format!("(=> {guard} {assert_smt})")
                                };
                                self.emit_vc(
                                    &format!("after_{}", h.callee),
                                    &bst,
                                    &[],
                                    concl,
                                    true,
                                );
                            }
                            penv = tr.next_state;
                        }
                        // Commit updated ghost variables back into `bst.ghost`!
                        for (gn, _, _) in &self.machine.ghost_vars {
                            if let Some(nv) = penv.get(gn) {
                                bst.ghost.insert(gn.clone(), nv.clone());
                            }
                        }
                        self.walk_cfg(target.index(), bst, depth + 1, active_loop);
                    }
                    return;
                }

                // 3. Built-in intrinsics & guard callbacks!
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
                            let sym = st.env.fresh_sym_for_local(dl);
                            st.hyps.push(format!("(>= {sym} 0)"));
                            if let Some(a0) = args.first()
                                && let Some(ss) = st.env.resolve_vec_slot(a0)
                            {
                                st.len_of_slot.insert(dl, ss);
                                let sk = slot_key_name(self.func, self.ir, ss);
                                for mb in &self.model_bindings {
                                    if mb.src_slot == ss {
                                        let total_sym = mb.transform.slice_sym(&sk, "0", "total");
                                        st.env
                                            .declared
                                            .entry(total_sym.clone())
                                            .or_insert_with(|| "(Seq Int)".to_owned());
                                        st.hyps.push(format!(
                                            "(=> (= {sym} 0) (= {total_sym} (as seq.empty (Seq Int))))"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled) => {
                        if let Some(dl) = dest.as_local() {
                            st.env.fresh_sym_for_local(dl);
                            st.cancel_check_locals.insert(dl);
                        }
                    }
                    _ if self.is_guard_cb_call(callee, &st.env) => {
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
                self.walk_cfg(target.index(), st, depth + 1, active_loop);
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
}

struct ActiveProtocolLoop {
    hdr: usize,
    exit_bb: usize,
    cursor_loc: Local,
    pos_sym: String,
    bound_smt: String,
    int_lower_bounds: Vec<(String, String)>,
    bool_framed: Vec<(String, String)>,
    local_framed: Vec<(Local, String)>,
    seq_target: Option<(String, (Local, Option<FieldIdx>), ModelTransform)>,
}

fn collect_written_ghost_vars(stmts: &[GhostStmt], out: &mut BTreeSet<String>) {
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

fn first_field_proj(p: &Place) -> Option<FieldIdx> {
    for proj in &p.projections {
        if let Projection::Field(fr) = proj {
            return Some(fr.field);
        }
    }
    None
}

fn is_dyn_fn_ty(tys: &zil_ir::body::TyTable, mut ty: TyId) -> bool {
    for _ in 0..4 {
        match tys.get(ty) {
            Some(
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. },
            ) => ty = *pointee,
            Some(
                TyKind::Dyn { .. }
                | TyKind::BoxDyn { .. }
                | TyKind::FnPtr { .. }
                | TyKind::Closure { .. },
            ) => {
                return true;
            }
            _ => return false,
        }
    }
    false
}

fn compute_natural_loops(func: &Function) -> BTreeMap<usize, BTreeSet<usize>> {
    let n = func.body.blocks.len();
    if n == 0 {
        return BTreeMap::new();
    }
    // 1. Reachable normal blocks from entry `0`.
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

    // 2. Exact fixed-point dominators: `dom[0] = {0}`, `dom[b] = {b} ∪ ⋂_{p ∈ pred(b)} dom[p]`.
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

    // 3. True natural-loop back-edges: `bi -> hdr` iff `hdr` dominates `bi`!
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

fn resolve_contribution_target(
    expr: &FormalExpr,
    func: &Function,
    ir: &IrModule,
) -> Option<(Local, FieldIdx)> {
    match expr {
        FormalExpr::Contribution(inner) => {
            let (l, Some(fi)) = resolve_vec_source_slot(inner, func, ir)? else {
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

fn bind_contrib_symbols(
    e: &FormalExpr,
    env: &BTreeMap<String, String>,
    val_smt: &str,
    sym_env: &mut SymEnv,
    hyps: &mut Vec<String>,
) -> Result<(), String> {
    match e {
        FormalExpr::Contribution(inner) => {
            let sym = format!("contrib_{}", eval_proto_expr(inner, env)?);
            sym_env
                .declared
                .entry(sym.clone())
                .or_insert_with(|| "Int".to_owned());
            hyps.push(format!("(= {sym} {val_smt})"));
            Ok(())
        }
        FormalExpr::Binary { lhs, rhs, .. } => {
            bind_contrib_symbols(lhs, env, val_smt, sym_env, hyps)?;
            bind_contrib_symbols(rhs, env, val_smt, sym_env, hyps)
        }
        FormalExpr::Unary { expr, .. } => bind_contrib_symbols(expr, env, val_smt, sym_env, hyps),
        _ => Ok(()),
    }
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
            ast::ExprKind::Call { callee, arguments } => {
                matches!(&callee.kind, ast::ExprKind::Name(n) if n == target)
                    || expr_calls(callee, target)
                    || arguments.iter().any(|a| expr_calls(&a.value, target))
            }
            ast::ExprKind::Binary { left, right, .. }
            | ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            } => expr_calls(left, target) || expr_calls(right, target),
            ast::ExprKind::Not { expr }
            | ast::ExprKind::Neg { expr }
            | ast::ExprKind::Group(expr)
            | ast::ExprKind::Borrow { expr, .. }
            | ast::ExprKind::Deref { expr } => expr_calls(expr, target),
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
// Part 5: Public Entry Point (`verify_async_protocols`)
// ============================================================================

#[derive(Clone, Debug)]
pub struct ProtocolCheckOptions {
    pub solver: SmtSolver,
    pub strict: bool,
    pub bounded_depth: Option<usize>,
    pub require_empty_catalog_done: bool,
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

fn format_ir_region(r: Region) -> String {
    match r {
        Region::Static => "@static".to_owned(),
        Region::Param(n) => format!("@r{n}"),
        Region::Var(v) => format!("@rv{}", v.0),
    }
}

fn formal_expr_mentions_ident(e: &FormalExpr, target: &str) -> bool {
    match e {
        FormalExpr::Ident(s) => s == target,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Deref(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr) => formal_expr_mentions_ident(expr, target),
        FormalExpr::Binary { lhs, rhs, .. } => {
            formal_expr_mentions_ident(lhs, target) || formal_expr_mentions_ident(rhs, target)
        }
        FormalExpr::Field { base, .. } => formal_expr_mentions_ident(base, target),
        FormalExpr::Index { base, index } => {
            formal_expr_mentions_ident(base, target) || formal_expr_mentions_ident(index, target)
        }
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
        FormalExpr::Quant { body, .. } | FormalExpr::Lambda { body, .. } => {
            formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Int(_) | FormalExpr::Bool(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            false
        }
    }
}

/// Derives the protocol's expected session/generation ID parameter strictly from an explicit
/// `assert <cb_arg> == <proto_param>` (or `<proto_param> == <cb_arg>`) inside an `after` handler,
/// rather than blindly assuming the first `Int` parameter is an ID.
fn find_after_id_param(
    machine: &ProtocolMachine,
    proto_arg_exprs: &BTreeMap<String, FormalExpr>,
) -> Option<String> {
    fn scan_stmts(
        stmts: &[GhostStmt],
        cb_params: &[String],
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
                        if cb_params.iter().any(|p| p == a) && proto_arg_exprs.contains_key(b) {
                            return Some(b.clone());
                        }
                        if cb_params.iter().any(|p| p == b) && proto_arg_exprs.contains_key(a) {
                            return Some(a.clone());
                        }
                    }
                }
                GhostStmt::If {
                    then_stmts,
                    else_stmts,
                    ..
                } => {
                    if let Some(found) = scan_stmts(then_stmts, cb_params, proto_arg_exprs)
                        .or_else(|| scan_stmts(else_stmts, cb_params, proto_arg_exprs))
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    for h in &machine.after_handlers {
        if let Some(found) = scan_stmts(&h.stmts, &h.args, proto_arg_exprs) {
            return Some(found);
        }
    }
    None
}

/// Extracts a function's `DomainReadFootprint` directly from its Body IR & explicit `stable` clauses.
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

/// Verifies ALL `#protocol` declarations and ALL `#spec` `satisfies`/`ensures_cancel` obligations
/// using our unified ghost-instrumented Body-IR CFG verifier (ZERO business-specific templates!).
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

    // Collect module-wide host-written scopes for 2-step domain stability using real IR `Region`.
    let mut host_written_scopes: BTreeSet<String> = BTreeSet::new();
    for f in &ir.functions {
        for blk in &f.body.blocks {
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, .. } = &inst.kind
                    && let PlaceRoot::Local(loc) = dest.root
                    && let Some(ld) = f.body.locals.get(loc.index())
                    && let Some(TyKind::ScopePtr { region, .. }) = ir.tys.get(ld.ty)
                    && let Some(fi) = first_field_proj(dest)
                {
                    let reg = format_ir_region(*region);
                    let base_name = ld.name.as_deref().unwrap_or("obj");
                    let fname = field_name_for_adt_idx(ir, ld.ty, fi)
                        .unwrap_or_else(|| format!("f{}", fi.0));
                    host_written_scopes.insert(format!("{reg}.{base_name}.{fname}"));
                }
            }
        }
    }

    for sp in &spec.specs {
        let target_name = sp.target.join(".");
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
        if satisfies_clauses.is_empty() {
            continue;
        }
        let Ok((_, func)) = resolve_ir_function(ir, &sp.target) else {
            continue;
        };

        // 1. Scoped 2-Step Domain Stability check for functions with `stable` or `satisfies`.
        let explicit_stables: Vec<String> = sp
            .clauses
            .iter()
            .filter_map(|c| match c {
                FormalClause::Stable(e) => formal_expr_path_string(e),
                _ => None,
            })
            .collect();
        let fp = extract_domain_read_footprint(func, ir, explicit_stables);
        if let Err(err) = check_domain_stability(&fp, &host_written_scopes) {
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

        // 2. Collect `#spec` `let` bindings & model transforms + `ensures_cancel`.
        let fn_entry_env = SymEnv::from_function(func, ir);
        let mut spec_let_exprs: BTreeMap<String, FormalExpr> = BTreeMap::new();
        let mut model_bindings: Vec<SpecModelBinding> = Vec::new();
        let mut spec_ensures_cancel: Vec<FormalExpr> = Vec::new();
        for cl in &sp.clauses {
            match cl {
                FormalClause::GhostLet { name, value } => {
                    spec_let_exprs.insert(name.clone(), value.clone());
                    // Unwrap `old(model_fn(src.seq(), ...))` to extract semantic `ModelTransform`!
                    let inner = match value {
                        FormalExpr::Old(e) => e.as_ref(),
                        other => other,
                    };
                    if let FormalExpr::Call { callee, args } = inner
                        && let Some(md) = spec.models.iter().find(|m| m.name == *callee)
                        && let Some(tr) = extract_model_transform(md, args, &fn_entry_env)
                        && let Some(a0) = args.first()
                        && let Some(src_slot) = resolve_vec_source_slot(a0, func, ir)
                    {
                        let src_key = slot_key_name(func, ir, src_slot);
                        model_bindings.push(SpecModelBinding {
                            var_name: name.clone(),
                            src_slot,
                            src_key,
                            transform: tr,
                        });
                    }
                }
                FormalClause::EnsuresCancel(e) => spec_ensures_cancel.push(e.clone()),
                _ => {}
            }
        }

        // 3. Discharge EACH `ensures <cb> satisfies <Proto>(...)` via ghost-instrumented CFG execution!
        for (cb_name, proto_name, proto_args) in satisfies_clauses {
            let sat_ob = format!("spec_clause::{target_name}::satisfies_{cb_name}_{proto_name}");
            let Some(proto) = spec.protocols.iter().find(|p| p.name == proto_name) else {
                let reason = format!(
                    "protocol `{proto_name}` referenced by `#spec {target_name}` not found"
                );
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
            let machine = compile_protocol_machine(proto);

            // Bind EVERY named/positional protocol argument directly to its ACTUAL FormalExpr!
            let mut proto_arg_exprs: BTreeMap<String, FormalExpr> = BTreeMap::new();
            for (idx, (aname, aexpr)) in proto_args.iter().enumerate() {
                if !aname.is_empty() {
                    proto_arg_exprs.insert(aname.clone(), aexpr.clone());
                } else if let Some((pname, _)) = machine.params.get(idx) {
                    proto_arg_exprs.insert(pname.clone(), aexpr.clone());
                }
            }

            let entry_env = fn_entry_env.clone();
            let mut param_names: BTreeMap<Local, String> = BTreeMap::new();
            let mut guard_cb_params: BTreeSet<Local> = BTreeSet::new();
            let observed_callees: BTreeSet<&str> = machine
                .after_handlers
                .iter()
                .map(|h| h.callee.as_str())
                .collect();
            let proto_uses_inactive = proto_args
                .iter()
                .any(|(_, aexpr)| formal_expr_mentions_ident(aexpr, "inactive"));
            for (i, ld) in func
                .body
                .locals
                .iter()
                .take(func.body.param_count as usize)
                .enumerate()
            {
                let loc = Local::from_index(i);
                if let Some(n) = &ld.name {
                    param_names.insert(loc, n.clone());
                    if proto_uses_inactive
                        && !observed_callees.contains(n.as_str())
                        && is_dyn_fn_ty(&ir.tys, ld.ty)
                    {
                        guard_cb_params.insert(loc);
                    }
                }
            }

            // P0-6: Strictly verify that the `satisfies` target `<cb_name>` actually exists
            // as a parameter of `func` (or callable in `ir`) AND participates in `machine`!
            let cb_exists_in_fn = param_names.values().any(|n| n == cb_name)
                || ir
                    .functions
                    .iter()
                    .any(|f| f.name == cb_name || f.name.rsplit('.').next() == Some(cb_name));
            let cb_bound_in_proto =
                observed_callees.is_empty() || observed_callees.contains(cb_name);
            if !cb_exists_in_fn || !cb_bound_in_proto {
                let reason = if !cb_exists_in_fn {
                    format!(
                        "protocol target `{cb_name}` in `#spec {target_name}` does not exist in `{}`",
                        func.name
                    )
                } else {
                    format!(
                        "protocol target `{cb_name}` in `#spec {target_name}` is not observed by any `after` handler in `#protocol {proto_name}`"
                    )
                };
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

            let mut init_st = ProtoExecState {
                env: entry_env.clone(),
                ghost: BTreeMap::new(),
                obs: ObsFlags::init(),
                hyps: Vec::new(),
                len_of_slot: BTreeMap::new(),
                borrowed_elem: BTreeMap::new(),
                filter_pred_local: BTreeMap::new(),
                cancel_check_locals: BTreeSet::new(),
                guard_check_locals: BTreeMap::new(),
                neg_of_local: BTreeMap::new(),
                cb_result_locals: BTreeSet::new(),
                slice_vec_info: BTreeMap::new(),
                slice_axioms_emitted: BTreeSet::new(),
            };
            for (gn, _, init_smt) in &machine.ghost_vars {
                init_st.ghost.insert(gn.clone(), init_smt.clone());
            }

            let mut ctx = ProtoVerifierCtx {
                func,
                ir,
                ast_mod: Some(ast_mod),
                machine: &machine,
                proto_arg_exprs: proto_arg_exprs.clone(),
                spec_let_exprs: spec_let_exprs.clone(),
                model_bindings: model_bindings.clone(),
                spec_ensures_cancel: spec_ensures_cancel.clone(),
                expected_id_smt: None,
                entry_env,
                param_names,
                guard_cb_params,
                natural_loops: compute_natural_loops(func),
                cancel_unwind_blocks: compute_cancel_unwind_blocks(func),
                vcs: Vec::new(),
                vc_counter: 0,
                truncated: false,
                unsupported_reason: None,
            };
            // P1-2: Derive expected ID SMT expr ONLY from a protocol parameter explicitly
            // compared against a callback argument inside an `after` handler (`assert arg == param`).
            if let Some(id_param) = find_after_id_param(&machine, &proto_arg_exprs)
                && let Some(aexpr) = proto_arg_exprs.get(&id_param)
            {
                match ctx.eval_in_entry(aexpr, &mut init_st) {
                    Ok(id_smt) => ctx.expected_id_smt = Some(id_smt),
                    Err(err) => ctx.unsupported_reason = Some(err),
                }
            }

            if ctx.unsupported_reason.is_none() {
                ctx.walk_cfg(0, init_st, 0, None);
            }

            // Fail-closed: unsupported expressions, 0 generated VCs, or truncated exploration
            // MUST NEVER return Proved!
            if let Some(err) = ctx.unsupported_reason {
                ledger.record_obligation(
                    sat_ob.clone(),
                    "async-protocol",
                    ObligationStatus::Unsupported,
                    err.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: sat_ob,
                    phase: "async-protocol".to_owned(),
                    reason: err,
                    counterexample: None,
                });
                continue;
            }
            if ctx.vcs.is_empty() || ctx.truncated {
                let status = if ctx.truncated {
                    ObligationStatus::Truncated
                } else {
                    ObligationStatus::Unsupported
                };
                let reason = if ctx.truncated {
                    format!(
                        "protocol CFG exploration truncated for `{}` (`{cb_name} satisfies {proto_name}`)",
                        func.name
                    )
                } else {
                    format!(
                        "no verification conditions generated for `{}` (`{cb_name} satisfies {proto_name}`)",
                        func.name
                    )
                };
                ledger.record_obligation(sat_ob, "async-protocol", status, reason, None);
                continue;
            }

            let mut all_ok = true;
            let mut any_unknown = false;
            for vc in &ctx.vcs {
                *auto_proof_lines += 2;
                let res = check_vc(vc, opts.solver, opts.strict);
                if res.is_proved(opts.strict) {
                    total += 1;
                    if let Some(alethe) = &res.alethe_report {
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
                } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                    all_ok = false;
                    any_unknown = true;
                    ledger.record_obligation(
                        vc.name.clone(),
                        "async-protocol",
                        ObligationStatus::Unknown,
                        format!("solver returned unknown for `{}`", vc.name),
                        None,
                    );
                } else {
                    all_ok = false;
                    let reason = res.error.unwrap_or_else(|| {
                        format!(
                            "protocol VC `{}` refuted with concrete counterexample",
                            vc.name
                        )
                    });
                    ledger.record_obligation(
                        vc.name.clone(),
                        "async-protocol",
                        ObligationStatus::Failed,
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
                if opts.strict {
                    ObligationStatus::ProvedAlethe
                } else {
                    ObligationStatus::ProvedSmtTrusted
                }
            } else if any_unknown {
                ObligationStatus::Unknown
            } else {
                ObligationStatus::Failed
            };
            ledger.record_obligation(
                sat_ob,
                "async-protocol",
                final_status,
                format!(
                    "discharged {} ghost-instrumented CFG VC(s) for `{cb_name} satisfies {proto_name}`",
                    ctx.vcs.len()
                ),
                None,
            );
            for ci in 0..spec_ensures_cancel.len() {
                ledger.record_obligation(
                    format!("spec_clause::{target_name}::ensures_cancel_{ci}"),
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

        // Bare domain field `@r0.items` MUST reject `other.items`!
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
            Instruction, LocalDecl, Module as IrModule, Mutability, ParamEnv, Place, PlaceRoot,
            Projection, Region, ResumeMode, Rvalue, ScopeAddr, TyKind, TyTable, VariantDef,
            VariantIdx,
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
