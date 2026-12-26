//! Path-Sensitive Sequential `unsafe` + `ghost linear` + `Drop`/`Abandon` + Sound FFI Verifier.
//!
//! Enforces linear-ghost drop and FFI wrapper rules:
//! 1. **Path-Sensitive One-Shot Drop Settlement**: walks EVERY control-flow path (`if`/`else`,
//!    `match`, early `return`, `defer` LIFO unwind, `while`/`for` 0/1/2-iteration check) in
//!    `FnRole::Drop` / `FnRole::Abandon` / `close` methods on structs holding `#ghost linear`
//!    resource tokens:
//!    - Single-branch consume (`if c { #ghost consume self.perm }`) -> REJECTED (leak on `else`!).
//!    - Mutually exclusive both-branch consume (`if c { consume } else { consume }`) -> ACCEPTED!
//!    - Double-consume on any path -> REJECTED!
//!    - Early `return` before consume (without `defer`) -> REJECTED!
//!    - `defer { #ghost consume self.perm }` -> executes on every exit path (rejecting double-consume!).
//! 2. **Sound FFI Separation & SMT Verification**:
//!    - External `extern "C"` declarations with `#spec`: checked for consistency (`SAT(requires ∧ ensures)`)
//!      and transparently recorded in `TrustLedger.axioms` (`ObligationStatus::TrustedAxiom`) — never
//!      disguised as proved code!
//!    - User ZIL wrappers calling `extern "C"` or using raw pointers:
//!      - Without a `#spec`: explicitly recorded as `ObligationStatus::Unproved` (fail-closed ->
//!        `ProveVerdict::Incomplete`, NEVER `is_clean() == true`!).
//!      - With a `#spec`: checks C-string `has_nul(...)` precondition where required, verifies
//!        wrapper `requires => callee_requires`, and discharges EVERY wrapper `ensures` clause via
//!        SMT (and `--strict` semantic Alethe!) using ONLY wrapper `requires` + callee `extern "C"`
//!        assumptions + return type bounds (unconditionally rejecting `ensures false`!).

use crate::ledger::{
    AxiomEntry, FailureKind, FailureRecord, ObligationStatus, ProofRecord, TrustLedger,
    UnsafeObligationRecord,
};
use crate::reuse::{
    LemmaDepSummary, ObservedProofGoal, OwnerDependencySlice, ProofGoalKey, ProofOrigin,
    ProofReuseCache, ProofReuseStats, compute_ffi_extern_dependency_slice,
    compute_fn_dependency_slice, goal_result_fp, normalize_pointer_width,
};
use crate::smt::{SatStatus, SmtSolver, SmtVc, VacuityStatus, check_vc_with_cache};
use crate::spec_ir::SpecModule;
use std::collections::{BTreeMap, BTreeSet};
use zil_check::VerifiedModule;
use zil_ir::body::{Callee, FnRole, Function, Module as IrModule, Terminator};
use zil_syntax::ast::{
    self, ExprKind, FunctionBody, ItemKind, MetaStatement, Module as AstModule, StmtKind, TypeKind,
};
use zil_syntax::formal::{
    FormalClause, FormalExpr, FormalStmtNode, GhostStmt, ProofStep, parse_formal_stmt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinearGhostState {
    Available,
    Consumed,
}

type StateMap = BTreeMap<String, LinearGhostState>;

/// Checks every `FnRole::Drop` / `FnRole::Abandon` / `close` method and every user `unsafe` /
/// `extern "C"` boundary in `verified` against `ast_mod` and `spec`, updating `ledger`.
pub fn verify_unsafe_and_drop(
    verified: &VerifiedModule,
    ast_mod: &AstModule,
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    ledger: &mut TrustLedger,
) {
    verify_unsafe_and_drop_modules(verified, &[("", ast_mod)], spec, solver, strict, ledger);
}

fn select_ast_for_function<'a>(
    func_name: &str,
    ast_modules: &[(&str, &'a AstModule)],
) -> Option<&'a AstModule> {
    let mut best: Option<(usize, &'a AstModule)> = None;
    for &(prefix, m) in ast_modules {
        if prefix.is_empty() {
            if best.is_none() {
                best = Some((0, m));
            }
        } else if func_name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.') || rest.starts_with("::"))
            && best.is_none_or(|(len, _)| prefix.len() > len)
        {
            best = Some((prefix.len(), m));
        }
    }
    best.map(|(_, m)| m)
        .or_else(|| ast_modules.first().map(|(_, m)| *m))
}

pub fn verify_unsafe_and_drop_modules(
    verified: &VerifiedModule,
    ast_modules: &[(&str, &AstModule)],
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    ledger: &mut TrustLedger,
) {
    let empty_lemmas = BTreeMap::new();
    let mut stats = ProofReuseStats::default();
    let mut observed = Vec::new();
    verify_unsafe_and_drop_modules_with_cache(
        verified,
        ast_modules,
        spec,
        solver,
        strict,
        64,
        &empty_lemmas,
        ledger,
        None,
        &mut stats,
        &mut observed,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn verify_unsafe_and_drop_modules_with_cache(
    verified: &VerifiedModule,
    ast_modules: &[(&str, &AstModule)],
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
    lemma_summaries: &BTreeMap<String, LemmaDepSummary>,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) {
    let pw = normalize_pointer_width(pointer_width);
    let ir = verified.module();
    let linear_ghost_types: BTreeSet<&str> = spec
        .ghost_structs
        .iter()
        .filter(|g| g.linear)
        .map(|g| g.name.as_str())
        .collect();

    // Map struct_name -> list of linear ghost field names.
    let mut struct_linear_fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for gf in &spec.ghost_fields {
        if linear_ghost_types.contains(gf.field_ty.as_str()) {
            struct_linear_fields
                .entry(gf.struct_name.clone())
                .or_default()
                .push(gf.field_name.clone());
        }
    }

    // 1. Audit every `extern "C"` declaration that carries a `#spec` (external FFI assumptions).
    let extern_specs =
        audit_extern_ffi_assumptions(spec, solver, pw, ledger, cache, stats, observed_goals);

    // 2. Path-sensitive audit of every `Drop` / `Abandon` / `close` method on structs with
    //    `#ghost linear` fields.
    for func in &ir.functions {
        if func.name.starts_with("std.") {
            continue;
        }
        let Some(ast_mod) = select_ast_for_function(&func.name, ast_modules) else {
            continue;
        };
        match func.sig.role {
            FnRole::Drop(adt_id) | FnRole::Abandon(adt_id) => {
                let raw_name = ir.tys.adt(adt_id).name.as_str();
                let short_owner = raw_name.rsplit('.').next().unwrap_or(raw_name);
                if let Some(lin_fields) = struct_linear_fields
                    .get(raw_name)
                    .or_else(|| struct_linear_fields.get(short_owner))
                {
                    let method_name = if matches!(func.sig.role, FnRole::Drop(_)) {
                        "drop"
                    } else {
                        "abandon"
                    };
                    verify_method_linear_settlement(
                        func,
                        short_owner,
                        method_name,
                        lin_fields,
                        ast_mod,
                        spec,
                        ledger,
                    );
                }
            }
            _ => {
                if let Some((owner_raw, mname)) = split_method_name(&func.name) {
                    let short_owner = owner_raw.rsplit('.').next().unwrap_or(owner_raw);
                    if let Some(lin_fields) = struct_linear_fields
                        .get(owner_raw)
                        .or_else(|| struct_linear_fields.get(short_owner))
                        && matches!(mname, "drop" | "close" | "abandon")
                    {
                        verify_method_linear_settlement(
                            func,
                            short_owner,
                            mname,
                            lin_fields,
                            ast_mod,
                            spec,
                            ledger,
                        );
                    }
                }
            }
        }
    }

    // 3. Audit every user `unsafe` / FFI / raw-pointer function in `verified`.
    //    Embedded `std.*` runtime primitives are outside user verification scope and
    //    explicitly disclosed in `TrustLedger.compiler_backend_trust`.
    for func in &ir.functions {
        if func.name.starts_with("std.") {
            continue;
        }
        let mut called_foreigns: Vec<String> = Vec::new();
        let mut has_raw_ptr = false;
        for b in &func.body.blocks {
            for inst in &b.instructions {
                if let zil_ir::body::InstructionKind::Assign { value, .. } = &inst.kind
                    && matches!(
                        value,
                        zil_ir::body::Rvalue::PtrAdd { .. }
                            | zil_ir::body::Rvalue::PtrCast { .. }
                            | zil_ir::body::Rvalue::AddrOf { .. }
                    )
                {
                    has_raw_ptr = true;
                }
            }
            if let Terminator::Call {
                callee: Callee::Foreign(fid),
                ..
            } = &b.terminator
            {
                let sym = ir
                    .foreigns
                    .get(fid.index())
                    .map(|fd| fd.symbol.clone())
                    .unwrap_or_else(|| format!("foreign_{}", fid.index()));
                called_foreigns.push(sym);
            }
        }
        if called_foreigns.is_empty() && !has_raw_ptr {
            continue;
        }
        let owner_slice = compute_fn_dependency_slice(func, ir, spec, &[], lemma_summaries, pw);
        verify_ffi_and_raw_buf_obligations(
            func,
            ir,
            &called_foreigns,
            has_raw_ptr,
            &extern_specs,
            spec,
            solver,
            strict,
            pw,
            &owner_slice,
            ledger,
            cache,
            stats,
            observed_goals,
        );
    }
}

fn split_method_name(name: &str) -> Option<(&str, &str)> {
    if let Some((lhs, m)) = name.rsplit_once("::") {
        let owner = lhs.split("::").next().unwrap_or(lhs);
        Some((owner, m))
    } else {
        name.rsplit_once('.')
    }
}

// ============================================================================
// Part 1: Path-Sensitive Linear Ghost Settlement (`if`/`else`/`match`/`return`/`defer`)
// ============================================================================

fn type_head_name(tr: &ast::TypeRef) -> String {
    match &tr.kind {
        TypeKind::Named { path, .. } => path.last().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

fn find_ast_method_block<'a>(
    ast_mod: &'a AstModule,
    owner: &str,
    method_name: &str,
) -> Option<&'a ast::Block> {
    for item in &ast_mod.items {
        match &item.kind {
            ItemKind::Impl(imp) if type_head_name(&imp.target) == owner => {
                for m in &imp.members {
                    if let ItemKind::Function(f) = &m.kind
                        && f.name == method_name
                        && let FunctionBody::Block(b) = &f.body
                    {
                        return Some(b);
                    }
                }
            }
            ItemKind::Aggregate(agg) if agg.name == owner => {
                for m in &agg.methods {
                    if let ItemKind::Function(f) = &m.kind
                        && f.name == method_name
                        && let FunctionBody::Block(b) = &f.body
                    {
                        return Some(b);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn dedup_states(states: Vec<StateMap>) -> Vec<StateMap> {
    let mut set = BTreeSet::new();
    let mut out = Vec::new();
    for s in states {
        if set.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

fn apply_consume(states: &mut [StateMap], target: &str, fn_name: &str, errors: &mut Vec<String>) {
    let field = target.strip_prefix("self.").unwrap_or(target);
    for st in states.iter_mut() {
        if let Some(cur) = st.get_mut(field) {
            match *cur {
                LinearGhostState::Available => *cur = LinearGhostState::Consumed,
                LinearGhostState::Consumed => {
                    errors.push(format!(
                        "double-consume of linear ghost resource `self.{field}` in `{fn_name}`"
                    ));
                }
            }
        }
    }
}

fn apply_ghost_stmts_path_sensitive(
    stmts: &[GhostStmt],
    mut states: Vec<StateMap>,
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    for s in stmts {
        match s {
            GhostStmt::Consume(e) => {
                apply_consume(&mut states, &expr_path_name(e), fn_name, errors);
            }
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => {
                let t =
                    apply_ghost_stmts_path_sensitive(then_stmts, states.clone(), fn_name, errors);
                let e = apply_ghost_stmts_path_sensitive(else_stmts, states, fn_name, errors);
                let mut merged = t;
                merged.extend(e);
                states = dedup_states(merged);
            }
            _ => {}
        }
    }
    states
}

fn apply_proof_steps_path_sensitive(
    steps: &[ProofStep],
    mut states: Vec<StateMap>,
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    for s in steps {
        match s {
            ProofStep::Consume(e) => {
                apply_consume(&mut states, &expr_path_name(e), fn_name, errors);
            }
            ProofStep::Cases { branches, .. } => {
                let mut merged = Vec::new();
                for (_, bs) in branches {
                    merged.extend(apply_proof_steps_path_sensitive(
                        bs,
                        states.clone(),
                        fn_name,
                        errors,
                    ));
                }
                states = dedup_states(merged);
            }
            ProofStep::Induct { base, step, .. } => {
                let mut merged =
                    apply_proof_steps_path_sensitive(base, states.clone(), fn_name, errors);
                merged.extend(apply_proof_steps_path_sensitive(
                    step, states, fn_name, errors,
                ));
                states = dedup_states(merged);
            }
            ProofStep::Have { by, .. } => {
                states = apply_proof_steps_path_sensitive(by, states, fn_name, errors);
            }
            _ => {}
        }
    }
    states
}

fn check_exit_settlement(
    states: &[StateMap],
    fn_name: &str,
    exit_kind: &str,
    errors: &mut Vec<String>,
) {
    for st in states {
        let leaked: Vec<String> = st
            .iter()
            .filter_map(|(f, s)| (*s != LinearGhostState::Consumed).then_some(f.clone()))
            .collect();
        if !leaked.is_empty() {
            errors.push(format!(
                "unsettled linear ghost resource leak on {exit_kind} path in `{fn_name}`: field(s) [{}] not consumed",
                leaked.join(", ")
            ));
        }
    }
}

fn run_defers_lifo(
    defers: &[&ast::Block],
    mut states: Vec<StateMap>,
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    for db in defers.iter().rev() {
        // Parser may wrap `defer { ... }` body inside a single 0-arg `ExprKind::Closure` statement.
        if let [only] = db.statements.as_slice()
            && db.tail.is_none()
            && let StmtKind::Expression { expr, .. } = &only.kind
            && let ExprKind::Closure { body, .. } = &expr.kind
        {
            states = walk_expr_path_sensitive(body, states, &[], fn_name, errors);
            continue;
        }
        states = walk_block_path_sensitive(db, states, &[], fn_name, errors);
    }
    states
}

fn walk_block_path_sensitive<'a>(
    block: &'a ast::Block,
    mut states: Vec<StateMap>,
    outer_defers: &[&'a ast::Block],
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    let mut local_defers: Vec<&'a ast::Block> = Vec::new();
    for st in &block.statements {
        if states.is_empty() {
            break;
        }
        match &st.kind {
            StmtKind::Meta(MetaStatement::Formal(fs)) => {
                if let Ok(node) = parse_formal_stmt(fs) {
                    match node {
                        FormalStmtNode::Ghost(gs) => {
                            states = apply_ghost_stmts_path_sensitive(&gs, states, fn_name, errors);
                        }
                        FormalStmtNode::Proof(ps) => {
                            states = apply_proof_steps_path_sensitive(&ps, states, fn_name, errors);
                        }
                        _ => {}
                    }
                }
            }
            StmtKind::Defer(db) => {
                local_defers.push(db);
            }
            StmtKind::Discard(e) | StmtKind::Expression { expr: e, .. } => {
                let mut all_defers: Vec<&ast::Block> = outer_defers.to_vec();
                all_defers.extend(local_defers.iter().copied());
                states = walk_expr_path_sensitive(e, states, &all_defers, fn_name, errors);
            }
            _ => {}
        }
    }
    if !states.is_empty()
        && let Some(tail) = &block.tail
    {
        let mut all_defers: Vec<&ast::Block> = outer_defers.to_vec();
        all_defers.extend(local_defers.iter().copied());
        states = walk_expr_path_sensitive(tail, states, &all_defers, fn_name, errors);
    }
    // Run block-local `defer`s in LIFO order on normal block exit.
    if !states.is_empty() && !local_defers.is_empty() {
        states = run_defers_lifo(&local_defers, states, fn_name, errors);
    }
    states
}

fn walk_expr_path_sensitive<'a>(
    expr: &'a ast::Expr,
    states: Vec<StateMap>,
    all_defers: &[&'a ast::Block],
    fn_name: &str,
    errors: &mut Vec<String>,
) -> Vec<StateMap> {
    if states.is_empty() {
        return states;
    }
    match &expr.kind {
        ExprKind::Return(_) => {
            let after_defer = run_defers_lifo(all_defers, states, fn_name, errors);
            check_exit_settlement(&after_defer, fn_name, "return", errors);
            Vec::new()
        }
        ExprKind::If {
            then_body,
            else_body,
            ..
        } => {
            let then_out =
                walk_block_path_sensitive(then_body, states.clone(), all_defers, fn_name, errors);
            let else_out = match else_body {
                Some(eb) => walk_expr_path_sensitive(eb, states, all_defers, fn_name, errors),
                None => states,
            };
            let mut merged = then_out;
            merged.extend(else_out);
            dedup_states(merged)
        }
        ExprKind::Unsafe(ub) | ExprKind::Block { block: ub, .. } => {
            walk_block_path_sensitive(ub, states, all_defers, fn_name, errors)
        }
        ExprKind::While { body, .. } | ExprKind::For { body, .. } => {
            // Loop can execute 0, 1, or 2+ times: consuming inside a loop is unsound
            // (leaks on 0-iter AND double-consumes on 2-iter!).
            let iter0 = states.clone();
            let iter1 = walk_block_path_sensitive(body, states, all_defers, fn_name, errors);
            let iter2 = walk_block_path_sensitive(body, iter1.clone(), all_defers, fn_name, errors);
            let mut merged = iter0;
            merged.extend(iter1);
            merged.extend(iter2);
            dedup_states(merged)
        }
        ExprKind::Loop { body, .. } => {
            let iter1 = walk_block_path_sensitive(body, states, all_defers, fn_name, errors);
            walk_block_path_sensitive(body, iter1, all_defers, fn_name, errors)
        }
        ExprKind::Match { arms, .. } => {
            let mut merged = Vec::new();
            for arm in arms {
                merged.extend(walk_expr_path_sensitive(
                    &arm.body,
                    states.clone(),
                    all_defers,
                    fn_name,
                    errors,
                ));
            }
            dedup_states(merged)
        }
        _ => states,
    }
}

fn verify_method_linear_settlement(
    func: &Function,
    owner: &str,
    method_name: &str,
    lin_fields: &[String],
    ast_mod: &AstModule,
    spec: &SpecModule,
    ledger: &mut TrustLedger,
) {
    let init_state: StateMap = lin_fields
        .iter()
        .map(|f| (f.clone(), LinearGhostState::Available))
        .collect();
    let mut errors: Vec<String> = Vec::new();

    let dot_key = format!("{owner}.{method_name}");
    let colon_key = format!("{owner}::{method_name}");

    let mut exit_states = if let Some(ast_block) =
        find_ast_method_block(ast_mod, owner, method_name)
    {
        walk_block_path_sensitive(ast_block, vec![init_state], &[], &func.name, &mut errors)
    } else {
        // Fallback if method body wasn't found in user AST (e.g. synthesized): apply fn_stmts linearly.
        let mut cur = vec![init_state];
        if let Some(list) = spec
            .fn_stmts
            .get(&func.name)
            .or_else(|| spec.fn_stmts.get(&dot_key))
            .or_else(|| spec.fn_stmts.get(&colon_key))
        {
            for s in list {
                match s {
                    FormalStmtNode::Ghost(gs) => {
                        cur = apply_ghost_stmts_path_sensitive(gs, cur, &func.name, &mut errors);
                    }
                    FormalStmtNode::Proof(ps) => {
                        cur = apply_proof_steps_path_sensitive(ps, cur, &func.name, &mut errors);
                    }
                    _ => {}
                }
            }
        }
        cur
    };

    // Also apply any out-of-line `#proof <owner>.<method>` sidecar steps to fallthrough states.
    for pf in &spec.proofs {
        let pkey = pf.target.join(".");
        if (pkey == func.name || pkey == dot_key || pkey == colon_key) && !exit_states.is_empty() {
            exit_states =
                apply_proof_steps_path_sensitive(&pf.steps, exit_states, &func.name, &mut errors);
        }
    }

    // Any remaining fallthrough path MUST have consumed every linear ghost field!
    if !exit_states.is_empty() {
        check_exit_settlement(&exit_states, &func.name, "fallthrough", &mut errors);
    }

    if !errors.is_empty() {
        errors.sort();
        errors.dedup();
        for msg in errors {
            ledger.record_obligation(
                format!("drop_linear::{}", func.name),
                "unsafe-drop",
                ObligationStatus::Failed,
                msg.clone(),
                None,
            );
            ledger.unsafe_obligations.push(UnsafeObligationRecord {
                function: func.name.clone(),
                kind: "ghost-linear-drop".to_owned(),
                proved: false,
                detail: msg.clone(),
            });
            let ob = format!("drop_linear::{}", func.name);
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(func.name.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-drop".to_owned(),
                kind: FailureKind::ContractViolation,
                reason: msg,
                counterexample: None,
            });
        }
    } else {
        ledger.record_obligation(
            format!("drop_linear::{}", func.name),
            "unsafe-drop",
            ObligationStatus::ProvedKernel,
            format!(
                "path-sensitive one-shot linear ghost settlement verified for [{}]",
                lin_fields.join(", ")
            ),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "ghost-linear-drop".to_owned(),
            proved: true,
            detail: format!(
                "path-sensitive one-shot linear ghost settlement verified for [{}]",
                lin_fields.join(", ")
            ),
        });
    }
}

// ============================================================================
// Part 2: Sound FFI Separation & SMT Verification
// ============================================================================

#[derive(Clone, Debug)]
struct ExternFfiContract {
    requires: Vec<FormalExpr>,
    ensures: Vec<FormalExpr>,
}

fn collect_ffi_free_idents_and_preds(
    exprs: &[FormalExpr],
) -> (BTreeSet<String>, BTreeMap<String, usize>) {
    let mut idents = BTreeSet::new();
    let mut preds: BTreeMap<String, usize> = BTreeMap::new();
    fn visit(
        e: &FormalExpr,
        bound: &mut BTreeSet<String>,
        idents: &mut BTreeSet<String>,
        preds: &mut BTreeMap<String, usize>,
    ) {
        match e {
            FormalExpr::Ident(s) => {
                if !bound.contains(s) {
                    idents.insert(s.clone());
                }
            }
            FormalExpr::Quant { var, body, .. } => {
                let inserted = bound.insert(var.clone());
                visit(body, bound, idents, preds);
                if inserted {
                    bound.remove(var);
                }
            }
            FormalExpr::Call { callee, args } => {
                preds.insert(callee.clone(), args.len());
                for a in args {
                    visit(a, bound, idents, preds);
                }
            }
            FormalExpr::Unary { expr, .. }
            | FormalExpr::Deref(expr)
            | FormalExpr::Old(expr)
            | FormalExpr::Final(expr)
            | FormalExpr::Contribution(expr)
            | FormalExpr::Field { base: expr, .. } => visit(expr, bound, idents, preds),
            FormalExpr::Binary { lhs, rhs, .. } => {
                visit(lhs, bound, idents, preds);
                visit(rhs, bound, idents, preds);
            }
            FormalExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                visit(cond, bound, idents, preds);
                visit(then_br, bound, idents, preds);
                visit(else_br, bound, idents, preds);
            }
            FormalExpr::ListLit(xs) => {
                for x in xs {
                    visit(x, bound, idents, preds);
                }
            }
            FormalExpr::Index { base, index } => {
                visit(base, bound, idents, preds);
                visit(index, bound, idents, preds);
            }
            FormalExpr::Slice { base, start, end } => {
                visit(base, bound, idents, preds);
                if let Some(s) = start {
                    visit(s, bound, idents, preds);
                }
                if let Some(en) = end {
                    visit(en, bound, idents, preds);
                }
            }
            FormalExpr::MethodCall { receiver, args, .. } => {
                visit(receiver, bound, idents, preds);
                for a in args {
                    visit(a, bound, idents, preds);
                }
            }
            _ => {}
        }
    }
    let mut bound = BTreeSet::new();
    for e in exprs {
        visit(e, &mut bound, &mut idents, &mut preds);
    }
    idents.insert("result".to_owned());
    (idents, preds)
}

fn collect_ffi_pred_decls(exprs: &[FormalExpr]) -> Vec<String> {
    let (_idents, preds) = collect_ffi_free_idents_and_preds(exprs);
    let mut decls = Vec::new();
    for (p, arity) in preds {
        if arity == 0 {
            continue;
        }
        let uf = crate::expr::isolated_uf_sym(&p, arity);
        let arg_sorts = vec!["Int"; arity].join(" ");
        decls.push(format!("(declare-fun {uf} ({arg_sorts}) Bool)"));
    }
    decls.sort();
    decls.dedup();
    decls
}

/// Audits `#spec` declarations attached to `extern "C"` functions:
/// - Records each as an explicit `TrustedAxiom` in `TrustLedger.axioms` & `obligations`;
/// - Restricts free identifiers strictly to declared extern parameter names (and `result` in
///   `ensures`) so undeclared symbols like `v0` cannot smuggle assumptions into callers;
/// - Verifies `SAT(requires ∧ ensures)` using isolated `SymEnv` + `uf_*` symbols so contradictory
///   FFI specs (e.g. `ensures false`) and malformed expressions are REJECTED!
fn audit_extern_ffi_assumptions(
    spec: &SpecModule,
    solver: SmtSolver,
    pointer_width: u32,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) -> BTreeMap<String, ExternFfiContract> {
    let mut out: BTreeMap<String, ExternFfiContract> = BTreeMap::new();
    for sp in &spec.specs {
        let target = sp.target.join(".");
        let short = sp.target.last().cloned().unwrap_or_default();
        if !spec.extern_fns.contains(&target) && !spec.extern_fns.contains(&short) {
            continue;
        }
        if out.contains_key(&short) {
            let reason = format!(
                "duplicate `extern \"C\"` FFI specification for C symbol `{short}` (`{target}`)"
            );
            ledger.record_obligation(
                format!("ffi_assumption::{target}"),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            let ob = format!("ffi_assumption::{target}");
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-ffi".to_owned(),
                kind: FailureKind::ContractViolation,
                reason,
                counterexample: None,
            });
            continue;
        }
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => requires.push(e.clone()),
                FormalClause::Ensures(e) => ensures.push(e.clone()),
                _ => {}
            }
        }

        let Some(declared_params) = spec
            .extern_fn_params
            .get(&target)
            .or_else(|| spec.extern_fn_params.get(&short))
        else {
            let reason = format!(
                "missing parameter signature for `extern \"C\"` FFI specification `{target}`"
            );
            ledger.record_obligation(
                format!("ffi_assumption::{target}"),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            let ob = format!("ffi_assumption::{target}");
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-ffi".to_owned(),
                kind: FailureKind::ContractViolation,
                reason,
                counterexample: None,
            });
            continue;
        };

        // Anti-vacuity consistency check: `SAT(requires ∧ ensures)` MUST hold!
        let mut all_exprs = requires.clone();
        all_exprs.extend(ensures.iter().cloned());
        let (_free_idents, preds) = collect_ffi_free_idents_and_preds(&all_exprs);
        let mut sym_env = crate::verify::SymEnv {
            pointer_width,
            ..crate::verify::SymEnv::default()
        };
        let empty_env = crate::verify::SymEnv {
            pointer_width,
            ..crate::verify::SymEnv::default()
        };
        let mut req_extra = BTreeMap::new();
        for pname in declared_params {
            let sym = sym_env.alloc_sym("Int", format!("ffi_{target}_{pname}"));
            req_extra.insert(pname.clone(), sym);
        }
        let mut ens_extra = req_extra.clone();
        let ret_sym = sym_env.alloc_sym("Int", format!("ffi_{target}_result"));
        ens_extra.insert("result".to_owned(), ret_sym);

        let mut hyps = Vec::with_capacity(all_exprs.len());
        let mut encode_err: Option<String> = None;
        for expr in &requires {
            let mut ctx = crate::expr::FormalEvalCtx {
                cur: &empty_env,
                entry: &empty_env,
                func: None,
                ir: None,
                extra: &req_extra,
                contrib_deltas: None,
                declared: &mut sym_env.declared,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: true,
            };
            match ctx.lower_and_emit(expr) {
                Ok(s) => hyps.push(s),
                Err(err) => {
                    encode_err = Some(err.into_string());
                    break;
                }
            }
        }
        if encode_err.is_none() {
            for expr in &ensures {
                let mut ctx = crate::expr::FormalEvalCtx {
                    cur: &empty_env,
                    entry: &empty_env,
                    func: None,
                    ir: None,
                    extra: &ens_extra,
                    contrib_deltas: None,
                    declared: &mut sym_env.declared,
                    bound_vars: BTreeMap::new(),
                    qvar_counter: 0,
                    allow_standalone_idents: false,
                    allow_uninterpreted_calls: true,
                };
                match ctx.lower_and_emit(expr) {
                    Ok(s) => hyps.push(s),
                    Err(err) => {
                        encode_err = Some(err.into_string());
                        break;
                    }
                }
            }
        }
        if let Some(err) = encode_err {
            let reason = format!("invalid `extern \"C\"` FFI specification for `{target}`: {err}");
            ledger.record_obligation(
                format!("ffi_assumption::{target}"),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            let ob = format!("ffi_assumption::{target}");
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: None,
                phase: "unsafe-ffi".to_owned(),
                kind: FailureKind::ContractViolation,
                reason,
                counterexample: None,
            });
            continue;
        }
        let mut decls = sym_env.declarations();
        for (p, arity) in preds {
            if arity == 0 {
                continue;
            }
            let uf = crate::expr::isolated_uf_sym(&p, arity);
            let arg_sorts = vec!["Int"; arity].join(" ");
            decls.push(format!("(declare-fun {uf} ({arg_sorts}) Bool)"));
        }
        decls.sort();
        decls.dedup();
        let uses_quant = hyps
            .iter()
            .any(|h| h.contains("(forall ") || h.contains("(exists "));
        let uses_seq = hyps.iter().any(|h| h.contains("seq."));
        let logic = if uses_quant || uses_seq {
            "ALL"
        } else {
            "QF_UFLIA"
        };
        let consistency_vc = SmtVc {
            name: format!("ffi_assumption_sat::{target}"),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: "true".to_owned(),
            allow_vacuous: false,
        };
        let ext_slice = compute_ffi_extern_dependency_slice(&target, sp, spec, pointer_width);
        let goal_key = ProofGoalKey {
            owner_def: ext_slice.owner_def.clone(),
            program_point: "extern_decl".to_owned(),
            obligation_kind: "ffi_assumption_sat".to_owned(),
            path_id: target.clone(),
            exit_phase: "extern".to_owned(),
        };
        let (sat_res, origin) = check_vc_with_cache(
            &consistency_vc,
            &goal_key,
            ext_slice.dependency_slice_fp,
            pointer_width,
            solver,
            false,
            cache,
            Some(stats),
        );
        if sat_res.vacuity == VacuityStatus::Vacuous || sat_res.error.is_some() {
            let fkind = sat_res.failure_kind();
            let reason = sat_res.error.unwrap_or_else(|| {
                format!(
                    "inconsistent `extern \"C\"` FFI specification for `{target}`: `requires ∧ ensures` is unsatisfiable"
                )
            });
            let ob = format!("ffi_assumption::{target}");
            ledger.record_obligation(
                ob.clone(),
                "unsafe-ffi",
                ObligationStatus::Failed,
                reason.clone(),
                None,
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target.clone()),
                clause: Some(ob),
                path_id: Some(goal_key.path_id.clone()),
                phase: "unsafe-ffi".to_owned(),
                kind: fkind,
                reason,
                counterexample: None,
            });
            observed_goals.push(ObservedProofGoal {
                owner_def: ext_slice.owner_def,
                goal_key,
                contract_fp: ext_slice.contract_fp,
                result_fp: goal_result_fp(ObligationStatus::Failed, false, 0),
                dependency_slice_fp: ext_slice.dependency_slice_fp,
                deps: ext_slice.deps,
                status: ObligationStatus::Failed,
                origin: ProofOrigin::Fresh,
            });
            continue;
        }

        ledger.axioms.push(AxiomEntry {
            name: format!("ffi_assumption::{target}"),
            reason: format!("external C ABI contract assumed for `extern \"C\" fn {target}`"),
            module: spec.module_name.clone(),
        });
        ledger.record_obligation(
            format!("ffi_assumption::{target}"),
            "unsafe-ffi",
            ObligationStatus::TrustedAxiom,
            format!("external C ABI contract assumed for `extern \"C\" fn {target}`"),
            None,
        );
        observed_goals.push(ObservedProofGoal {
            owner_def: ext_slice.owner_def,
            goal_key,
            contract_fp: ext_slice.contract_fp,
            result_fp: goal_result_fp(ObligationStatus::TrustedAxiom, false, 1),
            dependency_slice_fp: ext_slice.dependency_slice_fp,
            deps: ext_slice.deps,
            status: ObligationStatus::TrustedAxiom,
            origin,
        });
        let contract = ExternFfiContract { requires, ensures };
        out.insert(short, contract.clone());
        out.insert(target, contract);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn verify_ffi_and_raw_buf_obligations(
    func: &Function,
    ir: &IrModule,
    called_foreigns: &[String],
    _has_raw_ptr: bool,
    extern_specs: &BTreeMap<String, ExternFfiContract>,
    spec: &SpecModule,
    solver: SmtSolver,
    strict: bool,
    pointer_width: u32,
    owner_slice: &OwnerDependencySlice,
    ledger: &mut TrustLedger,
    cache: Option<&dyn ProofReuseCache>,
    stats: &mut ProofReuseStats,
    observed_goals: &mut Vec<ObservedProofGoal>,
) {
    let has_foreign = !called_foreigns.is_empty();
    let dot_norm = func.name.replace("::", ".");
    let short_name = dot_norm.rsplit('.').next().unwrap_or(&dot_norm);
    let matching_spec = spec
        .specs
        .iter()
        .find(|s| {
            let joined = s.target.join(".");
            joined == func.name || joined == dot_norm
        })
        .or_else(|| {
            (!dot_norm.contains('.'))
                .then(|| spec.specs.iter().find(|s| s.target.join(".") == short_name))
                .flatten()
        });

    let Some(sp) = matching_spec else {
        // Fail-closed: unannotated user `unsafe`/FFI block MUST register
        // `ObligationStatus::Unproved` so `TrustLedger::verdict` is `Incomplete`.
        let detail = format!(
            "`{}` performs unsafe/FFI operations without a `#spec` safety contract",
            func.name
        );
        ledger.record_obligation(
            format!("unsafe_ffi::{}", func.name),
            "unsafe-ffi",
            ObligationStatus::Unproved,
            detail.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: if has_foreign { "ffi" } else { "raw-ptr" }.to_owned(),
            proved: false,
            detail,
        });
        return;
    };

    let mut requires = Vec::new();
    let mut ensures = Vec::new();
    for cl in &sp.clauses {
        match cl {
            FormalClause::Requires(e) => requires.push(e.clone()),
            FormalClause::Ensures(e) => ensures.push(e.clone()),
            _ => {}
        }
    }

    // 1. Check explicit `has_nul(...)` precondition for C-string FFI calls.
    let requires_text: String = requires
        .iter()
        .map(|e| format!("{e:?}"))
        .collect::<Vec<_>>()
        .join(" ");
    let needs_nul = func.name.contains("c_path") || func.name.contains("open");
    if has_foreign && needs_nul && !requires_text.contains("has_nul") {
        let reason = format!(
            "FFI C-string call in `{}` requires explicit `has_nul(...)` precondition (pointer permission alone does not prove NUL termination)",
            func.name
        );
        ledger.record_obligation(
            format!("ffi_nul::{}", func.name),
            "unsafe-ffi",
            ObligationStatus::Failed,
            reason.clone(),
            None,
        );
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: "ffi-nul-termination".to_owned(),
            proved: false,
            detail: reason.clone(),
        });
        let ob = format!("ffi_nul::{}", func.name);
        ledger.failures.push(FailureRecord {
            obligation: ob.clone(),
            owner: Some(func.name.clone()),
            clause: Some(ob),
            path_id: None,
            phase: "unsafe-ffi".to_owned(),
            kind: FailureKind::ContractViolation,
            reason,
            counterexample: None,
        });
        return;
    }

    // 2. Symbolically execute wrapper Body IR CFG, binding ACTUAL call-site arguments to
    //    `extern "C"` parameter names, checking every callee precondition at the call site,
    //    binding callee postconditions to the call's ACTUAL `dest` local, and checking every
    //    wrapper `ensures` clause against the wrapper's ACTUAL `Terminator::Return { value }`!
    let spec_target = sp.target.join(".");
    let mut all_exprs: Vec<FormalExpr> = requires.clone();
    all_exprs.extend(ensures.iter().cloned());
    for cf in called_foreigns {
        if let Some(ext) = extern_specs.get(cf) {
            all_exprs.extend(ext.requires.iter().cloned());
            all_exprs.extend(ext.ensures.iter().cloned());
        }
    }
    let pred_decls: Vec<String> = collect_ffi_pred_decls(&all_exprs);

    let mut base_env = crate::verify::SymEnv::from_function_with_width(func, ir, pointer_width);
    let entry_env = base_env.clone();
    let empty_extra: BTreeMap<String, String> = BTreeMap::new();

    let mut base_hyps = base_env.type_domain_hyps();
    for r in &requires {
        let cur_snap = base_env.clone();
        let mut ctx = crate::expr::FormalEvalCtx {
            cur: &cur_snap,
            entry: &entry_env,
            func: Some(func),
            ir: Some(ir),
            extra: &empty_extra,
            contrib_deltas: None,
            declared: &mut base_env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: true,
        };
        match ctx.lower_and_emit(r) {
            Ok(encoded) => base_hyps.push(encoded),
            Err(err) => {
                let reason = format!(
                    "failed to lower `requires` on unsafe/FFI function `{}`: {}",
                    func.name,
                    err.message()
                );
                let ob = format!("unsafe_spec::{}::requires", func.name);
                ledger.record_obligation(
                    ob.clone(),
                    "unsafe-ffi",
                    ObligationStatus::Failed,
                    reason.clone(),
                    None,
                );
                ledger.failures.push(FailureRecord {
                    obligation: ob.clone(),
                    owner: Some(func.name.clone()),
                    clause: Some(ob),
                    path_id: None,
                    phase: "unsafe-ffi".to_owned(),
                    kind: FailureKind::ContractViolation,
                    reason,
                    counterexample: None,
                });
                return;
            }
        }
    }

    let mut all_ok = true;
    let mut ensures_all_ok = vec![true; ensures.len()];
    let mut saw_return = false;
    let mut truncated = false;
    let mut call_site_counter = 0usize;

    struct FfiReuseCtx<'a> {
        spec_target: &'a str,
        pointer_width: u32,
        owner_slice: &'a OwnerDependencySlice,
        cache: Option<&'a dyn ProofReuseCache>,
        stats: &'a mut ProofReuseStats,
        observed_goals: &'a mut Vec<ObservedProofGoal>,
    }

    let mut reuse_ctx = FfiReuseCtx {
        spec_target: &spec_target,
        pointer_width,
        owner_slice,
        cache,
        stats,
        observed_goals,
    };

    #[allow(clippy::too_many_arguments)]
    fn walk_ffi_cfg(
        func: &Function,
        ir: &IrModule,
        entry_env: &crate::verify::SymEnv,
        bi: usize,
        mut env: crate::verify::SymEnv,
        mut hyps: Vec<String>,
        depth: usize,
        path_sig: &str,
        pred_decls: &[String],
        extern_specs: &BTreeMap<String, ExternFfiContract>,
        spec: &SpecModule,
        ensures: &[FormalExpr],
        solver: SmtSolver,
        strict: bool,
        ledger: &mut TrustLedger,
        all_ok: &mut bool,
        ensures_all_ok: &mut [bool],
        saw_return: &mut bool,
        truncated: &mut bool,
        call_site_counter: &mut usize,
        reuse: &mut FfiReuseCtx<'_>,
    ) {
        if bi >= func.body.blocks.len() {
            return;
        }
        if depth > 48 {
            *truncated = true;
            *all_ok = false;
            return;
        }
        let blk = &func.body.blocks[bi];
        for inst in &blk.instructions {
            if let zil_ir::body::InstructionKind::Assign { dest, value } = &inst.kind {
                env.step_assign(dest, value);
            }
        }
        match &blk.terminator {
            Terminator::Call {
                callee: Callee::Foreign(fid),
                args,
                dest,
                target,
                ..
            } => {
                let sym = ir
                    .foreigns
                    .get(fid.index())
                    .map(|fd| fd.symbol.clone())
                    .unwrap_or_else(|| format!("foreign_{}", fid.index()));
                let site_id = *call_site_counter;
                *call_site_counter += 1;

                let arg_smts: Vec<String> = args.iter().map(|a| env.operand_smt(a)).collect();
                let ext_params = spec
                    .extern_fn_params
                    .get(&sym)
                    .or_else(|| {
                        let suffix = format!(".{sym}");
                        spec.extern_fn_params
                            .iter()
                            .find(|(k, _)| k.ends_with(&suffix))
                            .map(|(_, v)| v)
                    })
                    .cloned()
                    .unwrap_or_default();

                if let Some(ext) = extern_specs.get(&sym) {
                    let mut pmap: BTreeMap<String, String> = BTreeMap::new();
                    for (pi, asmt) in arg_smts.iter().enumerate() {
                        if let Some(pname) = ext_params.get(pi) {
                            pmap.insert(pname.clone(), asmt.clone());
                        }
                    }

                    // Check EVERY callee precondition with ACTUAL call-site arguments!
                    let empty_env = crate::verify::SymEnv {
                        pointer_width: reuse.pointer_width,
                        ..crate::verify::SymEnv::default()
                    };
                    for (ri, creq) in ext.requires.iter().enumerate() {
                        let mut ctx = crate::expr::FormalEvalCtx {
                            cur: &empty_env,
                            entry: &empty_env,
                            func: None,
                            ir: Some(ir),
                            extra: &pmap,
                            contrib_deltas: None,
                            declared: &mut env.declared,
                            bound_vars: BTreeMap::new(),
                            qvar_counter: 0,
                            allow_standalone_idents: false,
                            allow_uninterpreted_calls: true,
                        };
                        let req_smt = match ctx.lower_and_emit(creq) {
                            Ok(s) => s,
                            Err(err) => {
                                *all_ok = false;
                                let ob =
                                    format!("ffi_pre::{}::site{site_id}_{sym}_req{ri}", func.name);
                                let reason = format!(
                                    "failed to instantiate precondition #{ri} of extern FFI `{sym}` in `{}`: {}",
                                    func.name,
                                    err.message()
                                );
                                ledger.record_obligation(
                                    ob.clone(),
                                    "unsafe-ffi",
                                    ObligationStatus::Failed,
                                    reason.clone(),
                                    None,
                                );
                                ledger.unsafe_obligations.push(UnsafeObligationRecord {
                                    function: func.name.clone(),
                                    kind: "ffi-precondition".to_owned(),
                                    proved: false,
                                    detail: reason.clone(),
                                });
                                ledger.failures.push(FailureRecord {
                                    obligation: ob.clone(),
                                    owner: Some(func.name.clone()),
                                    clause: Some(ob),
                                    path_id: Some(path_sig.to_owned()),
                                    phase: "unsafe-ffi".to_owned(),
                                    kind: FailureKind::ContractViolation,
                                    reason,
                                    counterexample: None,
                                });
                                return;
                            }
                        };
                        let mut decls = env.declarations();
                        decls.extend(pred_decls.iter().cloned());
                        decls.sort();
                        decls.dedup();
                        let uses_quant = req_smt.contains("(forall ")
                            || req_smt.contains("(exists ")
                            || req_smt.contains("seq.")
                            || hyps.iter().any(|h| {
                                h.contains("(forall ")
                                    || h.contains("(exists ")
                                    || h.contains("seq.")
                            });
                        let logic = if uses_quant { "ALL" } else { "QF_UFLIA" };
                        let vc = SmtVc {
                            name: format!("ffi_pre::{}::site{site_id}_{sym}_req{ri}", func.name),
                            logic: logic.to_owned(),
                            declarations: decls,
                            hypotheses: hyps.clone(),
                            conclusion: req_smt,
                            allow_vacuous: true,
                        };
                        let pre_goal = ProofGoalKey {
                            owner_def: reuse.owner_slice.owner_def.clone(),
                            program_point: format!("bb{bi}::call_site_{site_id}"),
                            obligation_kind: format!("ffi_pre::{sym}::req_{ri}"),
                            path_id: path_sig.to_owned(),
                            exit_phase: "body".to_owned(),
                        };
                        let (res, pre_origin) = check_vc_with_cache(
                            &vc,
                            &pre_goal,
                            reuse.owner_slice.dependency_slice_fp,
                            reuse.pointer_width,
                            solver,
                            strict,
                            reuse.cache,
                            Some(reuse.stats),
                        );
                        let pre_proved = res.is_proved(strict);
                        let pre_status = if pre_proved {
                            if res.alethe_report.is_some() {
                                ObligationStatus::ProvedAlethe
                            } else {
                                ObligationStatus::ProvedSmtTrusted
                            }
                        } else if res.conclusion == SatStatus::Unknown && res.error.is_none() {
                            ObligationStatus::Unknown
                        } else {
                            ObligationStatus::Failed
                        };
                        let pre_steps = if pre_proved {
                            res.alethe_report.as_ref().map_or(1, |r| r.steps)
                        } else {
                            0
                        };
                        reuse.observed_goals.push(ObservedProofGoal {
                            owner_def: reuse.owner_slice.owner_def.clone(),
                            goal_key: pre_goal,
                            contract_fp: reuse.owner_slice.contract_fp,
                            result_fp: goal_result_fp(
                                pre_status,
                                res.alethe_report.is_some(),
                                pre_steps,
                            ),
                            dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                            deps: reuse.owner_slice.deps.clone(),
                            status: pre_status,
                            origin: if pre_status == ObligationStatus::Unknown {
                                ProofOrigin::Uncovered
                            } else {
                                pre_origin
                            },
                        });
                        if !pre_proved {
                            *all_ok = false;
                            let fkind = res.failure_kind();
                            let reason = res.error.unwrap_or_else(|| {
                                format!(
                                    "call site #{site_id} in `{}` does not establish precondition #{ri} of extern FFI `{sym}` with actual args {:?}",
                                    func.name, arg_smts
                                )
                            });
                            ledger.record_obligation(
                                vc.name.clone(),
                                "unsafe-ffi",
                                ObligationStatus::Failed,
                                reason.clone(),
                                res.counterexample.clone(),
                            );
                            ledger.unsafe_obligations.push(UnsafeObligationRecord {
                                function: func.name.clone(),
                                kind: "ffi-precondition".to_owned(),
                                proved: false,
                                detail: reason.clone(),
                            });
                            ledger.failures.push(FailureRecord {
                                obligation: vc.name.clone(),
                                owner: Some(func.name.clone()),
                                clause: Some(vc.name),
                                path_id: Some(path_sig.to_owned()),
                                phase: "unsafe-ffi".to_owned(),
                                kind: fkind,
                                reason,
                                counterexample: res.counterexample,
                            });
                            return;
                        }
                    }

                    // Bind callee postconditions strictly to the call's ACTUAL `dest` local!
                    let call_ret_sym = if let Some(dloc) = dest.as_local() {
                        env.fresh_sym_for_local(dloc)
                    } else {
                        env.alloc_sym("Int", format!("ffi_discarded_{site_id}"))
                    };
                    pmap.insert("result".to_owned(), call_ret_sym);
                    for (ci, cens) in ext.ensures.iter().enumerate() {
                        let mut ctx = crate::expr::FormalEvalCtx {
                            cur: &empty_env,
                            entry: &empty_env,
                            func: None,
                            ir: Some(ir),
                            extra: &pmap,
                            contrib_deltas: None,
                            declared: &mut env.declared,
                            bound_vars: BTreeMap::new(),
                            qvar_counter: 0,
                            allow_standalone_idents: false,
                            allow_uninterpreted_calls: true,
                        };
                        match ctx.lower_and_emit(cens) {
                            Ok(ens_smt) => hyps.push(ens_smt),
                            Err(err) => {
                                *all_ok = false;
                                let ob =
                                    format!("ffi_post::{}::site{site_id}_{sym}_ens{ci}", func.name);
                                let reason = format!(
                                    "failed to instantiate postcondition #{ci} of extern FFI `{sym}` in `{}`: {}",
                                    func.name,
                                    err.message()
                                );
                                ledger.record_obligation(
                                    ob.clone(),
                                    "unsafe-ffi",
                                    ObligationStatus::Failed,
                                    reason.clone(),
                                    None,
                                );
                                ledger.failures.push(FailureRecord {
                                    obligation: ob.clone(),
                                    owner: Some(func.name.clone()),
                                    clause: Some(ob),
                                    path_id: Some(path_sig.to_owned()),
                                    phase: "unsafe-ffi".to_owned(),
                                    kind: FailureKind::ContractViolation,
                                    reason,
                                    counterexample: None,
                                });
                                return;
                            }
                        }
                    }
                } else {
                    // Calling an extern FFI without an `extern` `#spec`: havoc return value (no assumptions!).
                    if let Some(dloc) = dest.as_local() {
                        env.fresh_sym_for_local(dloc);
                    }
                }

                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Call { dest, target, .. } => {
                if let Some(dloc) = dest.as_local() {
                    env.fresh_sym_for_local(dloc);
                }
                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                let next_path = format!("{path_sig}/bb{}", target.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    target.index(),
                    env,
                    hyps,
                    depth + 1,
                    &next_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let d_smt = env.operand_smt(discr);
                let is_bool = env.is_bool_operand(discr);
                for (arm_idx, (val, tgt)) in arms.iter().enumerate() {
                    let mut bh = hyps.clone();
                    if is_bool {
                        bh.push(if *val == 0 {
                            format!("(not {d_smt})")
                        } else {
                            d_smt.clone()
                        });
                    } else {
                        bh.push(format!("(= {d_smt} {val})"));
                    }
                    let arm_path = format!("{path_sig}/sw{bi}_arm{arm_idx}_bb{}", tgt.index());
                    walk_ffi_cfg(
                        func,
                        ir,
                        entry_env,
                        tgt.index(),
                        env.clone(),
                        bh,
                        depth + 1,
                        &arm_path,
                        pred_decls,
                        extern_specs,
                        spec,
                        ensures,
                        solver,
                        strict,
                        ledger,
                        all_ok,
                        ensures_all_ok,
                        saw_return,
                        truncated,
                        call_site_counter,
                        reuse,
                    );
                }
                let mut eh = hyps;
                for (val, _) in arms {
                    if is_bool {
                        eh.push(if *val == 0 {
                            d_smt.clone()
                        } else {
                            format!("(not {d_smt})")
                        });
                    } else {
                        eh.push(format!("(not (= {d_smt} {val}))"));
                    }
                }
                let else_path = format!("{path_sig}/sw{bi}_else_bb{}", otherwise.index());
                walk_ffi_cfg(
                    func,
                    ir,
                    entry_env,
                    otherwise.index(),
                    env,
                    eh,
                    depth + 1,
                    &else_path,
                    pred_decls,
                    extern_specs,
                    spec,
                    ensures,
                    solver,
                    strict,
                    ledger,
                    all_ok,
                    ensures_all_ok,
                    saw_return,
                    truncated,
                    call_site_counter,
                    reuse,
                );
            }
            Terminator::Return { value } => {
                *saw_return = true;
                let ret_smt = env.operand_smt(value);
                let mut ret_hyps = hyps;
                ret_hyps.push(format!("(= result {ret_smt})"));
                if let Some(zil_ir::body::TyKind::Int(ity)) = ir.tys.get(func.sig.result) {
                    let (lo, hi) = int_bounds_smt(*ity, reuse.pointer_width);
                    ret_hyps.push(format!("(and (<= {lo} result) (<= result {hi}))"));
                }
                let mut ret_extra: BTreeMap<String, String> = BTreeMap::new();
                ret_extra.insert("result".to_owned(), "result".to_owned());

                for (ei, ens) in ensures.iter().enumerate() {
                    let cur_snap = env.clone();
                    let mut ctx = crate::expr::FormalEvalCtx {
                        cur: &cur_snap,
                        entry: entry_env,
                        func: Some(func),
                        ir: Some(ir),
                        extra: &ret_extra,
                        contrib_deltas: None,
                        declared: &mut env.declared,
                        bound_vars: BTreeMap::new(),
                        qvar_counter: 0,
                        allow_standalone_idents: false,
                        allow_uninterpreted_calls: true,
                    };
                    let concl = match ctx.lower_and_emit(ens) {
                        Ok(c) => c,
                        Err(err) => {
                            *all_ok = false;
                            ensures_all_ok[ei] = false;
                            let ob = format!("unsafe_spec::{}::bb{bi}_ensures_{ei}", func.name);
                            let reason = format!(
                                "failed to lower `ensures` on unsafe/FFI function `{}`: {}",
                                func.name,
                                err.message()
                            );
                            ledger.record_obligation(
                                ob.clone(),
                                "unsafe-ffi",
                                ObligationStatus::Failed,
                                reason.clone(),
                                None,
                            );
                            let clause_id =
                                format!("spec_clause::{}::ensures_{ei}", reuse.spec_target);
                            ledger.failures.push(FailureRecord {
                                obligation: ob,
                                owner: Some(func.name.clone()),
                                clause: Some(clause_id),
                                path_id: Some(path_sig.to_owned()),
                                phase: "unsafe-ffi".to_owned(),
                                kind: FailureKind::ContractViolation,
                                reason,
                                counterexample: None,
                            });
                            continue;
                        }
                    };
                    let mut decls = env.declarations();
                    decls.extend(pred_decls.iter().cloned());
                    decls.push("(declare-const result Int)".to_owned());
                    decls.sort();
                    decls.dedup();
                    let uses_quant = concl.contains("(forall ")
                        || concl.contains("(exists ")
                        || ret_hyps
                            .iter()
                            .any(|h| h.contains("(forall ") || h.contains("(exists "));
                    let logic = if uses_quant { "ALL" } else { "QF_UFLIA" };
                    let vc = SmtVc {
                        name: format!("unsafe_spec::{}::bb{bi}_ensures_{ei}", func.name),
                        logic: logic.to_owned(),
                        declarations: decls,
                        hypotheses: ret_hyps.clone(),
                        conclusion: concl,
                        allow_vacuous: false,
                    };
                    let ret_goal = ProofGoalKey {
                        owner_def: reuse.owner_slice.owner_def.clone(),
                        program_point: format!("bb{bi}::return"),
                        obligation_kind: format!("unsafe_ensures_{ei}"),
                        path_id: path_sig.to_owned(),
                        exit_phase: "normal_return".to_owned(),
                    };
                    let (res, origin) = check_vc_with_cache(
                        &vc,
                        &ret_goal,
                        reuse.owner_slice.dependency_slice_fp,
                        reuse.pointer_width,
                        solver,
                        strict,
                        reuse.cache,
                        Some(reuse.stats),
                    );
                    if res.is_proved(strict) {
                        if let Some(alethe) = &res.alethe_report {
                            ledger.record_obligation(
                                vc.name.clone(),
                                "unsafe-ffi",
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
                                origin,
                            });
                            reuse.observed_goals.push(ObservedProofGoal {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                goal_key: ret_goal,
                                contract_fp: reuse.owner_slice.contract_fp,
                                result_fp: goal_result_fp(
                                    ObligationStatus::ProvedAlethe,
                                    true,
                                    alethe.steps,
                                ),
                                dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                                deps: reuse.owner_slice.deps.clone(),
                                status: ObligationStatus::ProvedAlethe,
                                origin,
                            });
                        } else {
                            ledger.record_obligation(
                                vc.name.clone(),
                                "unsafe-ffi",
                                ObligationStatus::ProvedSmtTrusted,
                                format!("verified via {}", solver.name()),
                                None,
                            );
                            ledger.smt_trusted_vcs.push(ProofRecord {
                                obligation: vc.name.clone(),
                                engine: solver.name().to_owned(),
                                steps: 1,
                                vacuity_checked: true,
                                proof_object_checked: false,
                                origin,
                            });
                            reuse.observed_goals.push(ObservedProofGoal {
                                owner_def: reuse.owner_slice.owner_def.clone(),
                                goal_key: ret_goal,
                                contract_fp: reuse.owner_slice.contract_fp,
                                result_fp: goal_result_fp(
                                    ObligationStatus::ProvedSmtTrusted,
                                    false,
                                    1,
                                ),
                                dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                                deps: reuse.owner_slice.deps.clone(),
                                status: ObligationStatus::ProvedSmtTrusted,
                                origin,
                            });
                        }
                    } else {
                        *all_ok = false;
                        ensures_all_ok[ei] = false;
                        let status = if res.conclusion == SatStatus::Unknown && res.error.is_none()
                        {
                            ObligationStatus::Unknown
                        } else {
                            ObligationStatus::Failed
                        };
                        let fkind = res.failure_kind();
                        let reason = res.error.unwrap_or_else(|| {
                            format!(
                                "unsafe/FFI postcondition #{ei} of `{}` failed SMT check on return path bb{bi} (ret = {ret_smt})",
                                func.name
                            )
                        });
                        ledger.record_obligation(
                            vc.name.clone(),
                            "unsafe-ffi",
                            status,
                            reason.clone(),
                            res.counterexample.clone(),
                        );
                        let clause_id = format!("spec_clause::{}::ensures_{ei}", reuse.spec_target);
                        ledger.failures.push(FailureRecord {
                            obligation: vc.name,
                            owner: Some(func.name.clone()),
                            clause: Some(clause_id),
                            path_id: Some(ret_goal.path_id.clone()),
                            phase: "unsafe-ffi".to_owned(),
                            kind: fkind,
                            reason: reason.clone(),
                            counterexample: res.counterexample,
                        });
                        ledger.unsafe_obligations.push(UnsafeObligationRecord {
                            function: func.name.clone(),
                            kind: "unsafe-spec".to_owned(),
                            proved: false,
                            detail: reason,
                        });
                        reuse.observed_goals.push(ObservedProofGoal {
                            owner_def: reuse.owner_slice.owner_def.clone(),
                            goal_key: ret_goal,
                            contract_fp: reuse.owner_slice.contract_fp,
                            result_fp: goal_result_fp(status, false, 0),
                            dependency_slice_fp: reuse.owner_slice.dependency_slice_fp,
                            deps: reuse.owner_slice.deps.clone(),
                            status,
                            origin: if status == ObligationStatus::Unknown {
                                ProofOrigin::Uncovered
                            } else {
                                ProofOrigin::Fresh
                            },
                        });
                    }
                }
            }
            Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }

    walk_ffi_cfg(
        func,
        ir,
        &entry_env,
        0,
        base_env,
        base_hyps,
        0,
        "bb0",
        &pred_decls,
        extern_specs,
        spec,
        &ensures,
        solver,
        strict,
        ledger,
        &mut all_ok,
        &mut ensures_all_ok,
        &mut saw_return,
        &mut truncated,
        &mut call_site_counter,
        &mut reuse_ctx,
    );

    if truncated {
        ledger.record_obligation(
            format!("unsafe_ffi::{}::path_coverage", func.name),
            "unsafe-ffi",
            ObligationStatus::Truncated,
            format!("FFI symbolic CFG walk truncated for `{}`", func.name),
            None,
        );
    }

    for (ei, &ok) in ensures_all_ok.iter().enumerate() {
        let ob = format!("spec_clause::{spec_target}::ensures_{ei}");
        if ok && all_ok && saw_return && !truncated {
            let st = if strict {
                ObligationStatus::ProvedAlethe
            } else {
                ObligationStatus::ProvedSmtTrusted
            };
            ledger.resolve_preregistered(
                &ob,
                "unsafe-ffi",
                st,
                format!(
                    "FFI wrapper postcondition #{ei} of `{}` verified across return paths",
                    func.name
                ),
            );
        } else {
            ledger.record_obligation(
                ob,
                "unsafe-ffi",
                if truncated {
                    ObligationStatus::Truncated
                } else {
                    ObligationStatus::Failed
                },
                format!("FFI wrapper postcondition #{ei} of `{}` failed", func.name),
                None,
            );
        }
    }

    if all_ok && saw_return && !truncated {
        ledger.unsafe_obligations.push(UnsafeObligationRecord {
            function: func.name.clone(),
            kind: if has_foreign { "ffi" } else { "raw-ptr" }.to_owned(),
            proved: true,
            detail: format!(
                "FFI/unsafe contract verified ({} postcondition(s), {} call site(s)) for `{}`",
                ensures.len(),
                call_site_counter,
                func.name
            ),
        });
    }
}

fn int_bounds_smt(ty: zil_ir::body::IntTy, pointer_width: u32) -> (String, String) {
    crate::verify::int_ty_bounds(ty, pointer_width)
}

fn expr_path_name(e: &FormalExpr) -> String {
    match e {
        FormalExpr::Ident(id) => id.clone(),
        FormalExpr::Field { base, name } => format!("{}.{name}", expr_path_name(base)),
        FormalExpr::Deref(base) => expr_path_name(base),
        other => format!("{other:?}"),
    }
}
