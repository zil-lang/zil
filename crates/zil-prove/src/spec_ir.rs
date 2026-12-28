//! `SpecIR` lowering and independent `check_spec_fidelity` checker.
//!
//! `SpecIR` is completely isolated from Layer-1 `zil_ir::body::Module` so normal
//! compilation never builds, hashes, or touches specifications.
//!
//! Orphan & sidecar rules enforced here:
//! 1. `.zilp` sidecar files may attach `#proof`/`#lemma`/`#spec`/`#model` ONLY to
//!    items declared in the paired module (orphan proofs for foreign modules are rejected).
//! 2. `.zilp` sidecar files may NEVER introduce `#axiom` or `#ghost` runtime-affecting items.
//! 3. `check_spec_fidelity` independently re-walks the original unstripped ASTs and verifies
//!    exact 1-to-1 correspondence with `SpecModule` (no silently dropped specs or hidden axioms).

use std::collections::{BTreeMap, BTreeSet};
use zil_base::Span;
use zil_syntax::ast::{
    self, FormalItem, FormalItemKind, FunctionBody, ItemKind, MetaStatement, Module, StmtKind,
};
use zil_syntax::formal::{
    AxiomDecl, FormalDecl, FormalOrigin, FormalStmtNode, GhostStructDecl, InvDecl, LawDecl,
    LemmaDecl, ModelFnDecl, ProofDecl, ProtocolDecl, SpecDecl, meta_item_to_formal_item_with_meta,
    parse_formal_item, parse_formal_stmt,
};

#[derive(Clone, Debug, PartialEq)]
pub struct GhostParamInfo {
    pub fn_name: String,
    pub param_name: String,
    pub prop_or_ty: String,
    pub is_proof: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GhostFieldInfo {
    pub struct_name: String,
    pub field_name: String,
    pub field_ty: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraitContract {
    pub trait_name: String,
    pub models: Vec<ModelFnDecl>,
    pub method_specs: Vec<SpecDecl>,
    pub laws: Vec<LawDecl>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImplBinding {
    pub trait_name: String,
    pub target_type: String,
    pub method_names: Vec<String>,
    pub models: Vec<ModelFnDecl>,
    pub proofs: Vec<ProofDecl>,
    pub laws: Vec<LawDecl>,
}

/// One structural control-flow step enclosing an inline formal statement in the AST,
/// used solely to bind the formal statement to its exact Body-IR program point (R3)
/// without performing any AST-level value or path-condition inference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AstControlStep {
    IfThen {
        cond_span: Span,
        if_span: Span,
        if_ord: usize,
    },
    IfElse {
        cond_span: Span,
        if_span: Span,
        if_ord: usize,
    },
    MatchArm {
        scrut_span: Span,
        match_ord: usize,
        arm_idx: usize,
        arm_span: Span,
        lit_val: Option<i64>,
    },
    WhileBody {
        loop_span: Span,
        loop_ord: usize,
    },
    Closure {
        closure_span: Span,
        closure_ord: usize,
    },
}

/// Immediate runtime neighbor statement around an inline formal statement in its enclosing block,
/// used to pinpoint exact `(BlockId, before_inst)` in Body IR (for both real-span lowered IR
/// and zero-span synthetic IR).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AstNeighborHint {
    AssignLocal(String),
    AssignField { base: String, field: String },
    CallIdent(String),
    WhileLoop { loop_span: Span, loop_ord: usize },
    IfStmt { if_span: Span },
    Return,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FnFormalStmtRecord {
    pub node: FormalStmtNode,
    pub span: Span,
    pub inside_loop: bool,
    /// Innermost enclosing loop `(loop_span, loop_ord)` if `inside_loop == true`.
    pub enclosing_loop: Option<(Span, usize)>,
    /// Enclosing AST control-flow path from function root down to this formal statement.
    pub control_path: Vec<AstControlStep>,
    /// Immediately preceding non-formal statement in the same block (span + structural hint).
    pub prev_stmt: Option<(Span, AstNeighborHint)>,
    /// Immediately following non-formal statement in the same block (span + structural hint).
    pub next_stmt: Option<(Span, AstNeighborHint)>,
}

/// Structural `defer` metadata for a single function/method, used by the unified executor to
/// classify `ExecutionPhase::NormalCleanup` reliably on normal return & block exit (R8).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FnDeferInfo {
    /// Source byte spans of every `defer { ... }` block in this function.
    pub defer_spans: Vec<Span>,
    /// Callee identifiers invoked inside `defer { ... }` blocks and NEVER in the non-defer body.
    pub defer_only_callees: BTreeSet<String>,
    /// Callee identifiers invoked inside `defer { ... }` blocks (even if also in body).
    pub defer_callees: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SpecModule {
    pub module_name: String,
    pub declared_items: BTreeSet<String>,
    pub extern_fns: BTreeSet<String>,
    pub extern_fn_params: BTreeMap<String, Vec<String>>,
    pub specs: Vec<SpecDecl>,
    pub invs: Vec<InvDecl>,
    pub models: Vec<ModelFnDecl>,
    pub lemmas: Vec<LemmaDecl>,
    pub laws: Vec<LawDecl>,
    pub protocols: Vec<ProtocolDecl>,
    pub proofs: Vec<ProofDecl>,
    pub axioms: Vec<AxiomDecl>,
    pub ghost_structs: Vec<GhostStructDecl>,
    pub ghost_params: Vec<GhostParamInfo>,
    pub ghost_fields: Vec<GhostFieldInfo>,
    pub fn_stmts: BTreeMap<String, Vec<FormalStmtNode>>,
    pub fn_stmt_records: BTreeMap<String, Vec<FnFormalStmtRecord>>,
    pub fn_defer_info: BTreeMap<String, FnDeferInfo>,
    pub trait_contracts: Vec<TraitContract>,
    pub impl_bindings: Vec<ImplBinding>,
    pub spec_loc: usize,
    pub manual_proof_loc: usize,
    /// Non-empty lines of formal blocks inside primary `.zil` files ONLY (excludes `.zilp` sidecars).
    pub inline_formal_loc: usize,
    /// Maps a module-qualified `#spec` target (e.g. `["event_loop", "apply_search_update"]`)
    /// to its owning module prefix (`["event_loop"]`) ONLY when the user originally wrote an
    /// unqualified single-segment `#spec method` inside that module.
    pub spec_unqualified_module: BTreeMap<Vec<String>, Vec<String>>,
    /// Cross-module name collision errors detected during `merge_from` (fail-closed).
    pub merge_collisions: Vec<String>,
}

impl SpecModule {
    /// Qualifies module-owned targets (`specs`, `invs`, `lemmas`, `laws`, `proofs`, `axioms`,
    /// `fn_stmts`, `fn_stmt_records`, `fn_defer_info`, `extern_fns`, `declared_items`) with
    /// `logical_path` (e.g. `"a"` or `"pkg.sub"`) so items with identical short names in distinct
    /// modules (`a.read` vs `b.read`) never collide during Layer-2 verification.
    pub fn qualify_for_module(&mut self, logical_path: &str) {
        let prefix_segs: Vec<String> = logical_path
            .split('.')
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if prefix_segs.is_empty() {
            return;
        }
        let prefix = prefix_segs.join(".");
        let prefix_dot = format!("{prefix}.");

        let qualify_name = |name: String| -> String {
            if name.starts_with(&prefix_dot) {
                name
            } else {
                format!("{prefix}.{name}")
            }
        };

        self.declared_items = std::mem::take(&mut self.declared_items)
            .into_iter()
            .map(qualify_name)
            .collect();
        self.extern_fns = std::mem::take(&mut self.extern_fns)
            .into_iter()
            .map(qualify_name)
            .collect();
        self.extern_fn_params = std::mem::take(&mut self.extern_fn_params)
            .into_iter()
            .map(|(k, v)| (qualify_name(k), v))
            .collect();
        for sp in &mut self.specs {
            let was_unqualified = sp.target.len() == 1;
            if !sp.target.starts_with(&prefix_segs) {
                let mut q = prefix_segs.clone();
                q.extend(std::mem::take(&mut sp.target));
                sp.target = q;
            }
            if was_unqualified {
                self.spec_unqualified_module
                    .insert(sp.target.clone(), prefix_segs.clone());
            }
        }
        for inv in &mut self.invs {
            if !inv.target.starts_with(&prefix_segs) {
                let mut q = prefix_segs.clone();
                q.extend(std::mem::take(&mut inv.target));
                inv.target = q;
            }
        }
        for lm in &mut self.lemmas {
            lm.name = qualify_name(std::mem::take(&mut lm.name));
        }
        for lw in &mut self.laws {
            lw.name = qualify_name(std::mem::take(&mut lw.name));
        }
        for pf in &mut self.proofs {
            if !pf.target.starts_with(&prefix_segs) {
                let mut q = prefix_segs.clone();
                q.extend(std::mem::take(&mut pf.target));
                pf.target = q;
            }
        }
        for ax in &mut self.axioms {
            ax.name = qualify_name(std::mem::take(&mut ax.name));
        }
        for gp in &mut self.ghost_params {
            gp.fn_name = qualify_name(std::mem::take(&mut gp.fn_name));
        }
        for gf in &mut self.ghost_fields {
            gf.struct_name = qualify_name(std::mem::take(&mut gf.struct_name));
        }
        self.fn_stmts = std::mem::take(&mut self.fn_stmts)
            .into_iter()
            .map(|(k, v)| (qualify_name(k), v))
            .collect();
        self.fn_stmt_records = std::mem::take(&mut self.fn_stmt_records)
            .into_iter()
            .map(|(k, v)| (qualify_name(k), v))
            .collect();
        self.fn_defer_info = std::mem::take(&mut self.fn_defer_info)
            .into_iter()
            .map(|(k, v)| (qualify_name(k), v))
            .collect();
    }

    /// Merges an already-lowered, already-qualified per-module `SpecModule` into `self`,
    /// recording fail-closed collisions if two modules define identically named `#protocol` or
    /// `#model` declarations.
    pub fn merge_from(&mut self, other: SpecModule) {
        for md in &other.models {
            if self.models.iter().any(|existing| existing.name == md.name) {
                self.merge_collisions.push(format!(
                    "duplicate `#model {}` declared across multiple modules (module `{}`)",
                    md.name, other.module_name
                ));
            }
        }
        for pr in &other.protocols {
            if self
                .protocols
                .iter()
                .any(|existing| existing.name == pr.name)
            {
                self.merge_collisions.push(format!(
                    "duplicate `#protocol {}` declared across multiple modules (module `{}`)",
                    pr.name, other.module_name
                ));
            }
        }
        self.declared_items.extend(other.declared_items);
        self.extern_fns.extend(other.extern_fns);
        self.extern_fn_params.extend(other.extern_fn_params);
        let base_block_id = self.specs.len();
        for (offset, mut sp) in other.specs.into_iter().enumerate() {
            sp.block_id = base_block_id + offset;
            self.specs.push(sp);
        }
        self.invs.extend(other.invs);
        self.models.extend(other.models);
        self.lemmas.extend(other.lemmas);
        self.laws.extend(other.laws);
        self.protocols.extend(other.protocols);
        self.proofs.extend(other.proofs);
        self.axioms.extend(other.axioms);
        self.ghost_structs.extend(other.ghost_structs);
        self.ghost_params.extend(other.ghost_params);
        self.ghost_fields.extend(other.ghost_fields);
        for (k, v) in other.fn_stmts {
            self.fn_stmts.entry(k).or_default().extend(v);
        }
        for (k, v) in other.fn_stmt_records {
            self.fn_stmt_records.entry(k).or_default().extend(v);
        }
        for (k, v) in other.fn_defer_info {
            self.fn_defer_info.insert(k, v);
        }
        self.trait_contracts.extend(other.trait_contracts);
        self.impl_bindings.extend(other.impl_bindings);
        self.spec_loc += other.spec_loc;
        self.manual_proof_loc += other.manual_proof_loc;
        self.inline_formal_loc += other.inline_formal_loc;
        self.spec_unqualified_module
            .extend(other.spec_unqualified_module);
        self.merge_collisions.extend(other.merge_collisions);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecError {
    pub message: String,
    pub span: Option<Span>,
}

fn non_empty_lines(raw: &str) -> usize {
    raw.lines().filter(|l| !l.trim().is_empty()).count().max(1)
}

#[derive(Default)]
struct StructuralWalkCtx {
    loop_count: usize,
    if_count: usize,
    match_count: usize,
    closure_count: usize,
    control_path: Vec<AstControlStep>,
    enclosing_loops: Vec<(Span, usize)>,
    in_defer: bool,
    defer_spans: Vec<Span>,
    defer_callees: BTreeSet<String>,
    body_callees: BTreeSet<String>,
}

impl StructuralWalkCtx {
    fn into_defer_info(self) -> FnDeferInfo {
        let defer_only_callees: BTreeSet<String> = self
            .defer_callees
            .difference(&self.body_callees)
            .cloned()
            .collect();
        FnDeferInfo {
            defer_spans: self.defer_spans,
            defer_only_callees,
            defer_callees: self.defer_callees,
        }
    }

    fn record_call_ident(&mut self, callee: &str) {
        if self.in_defer {
            self.defer_callees.insert(callee.to_owned());
        } else {
            self.body_callees.insert(callee.to_owned());
        }
    }
}

fn parse_simple_int_lit(raw: &str) -> Option<i64> {
    let clean: String = raw.chars().filter(|&c| c != '_').collect();
    let trimmed = clean
        .trim_end_matches("i64")
        .trim_end_matches("i32")
        .trim_end_matches("u64")
        .trim_end_matches("u32")
        .trim_end_matches("u8")
        .trim_end_matches("i8")
        .trim_end_matches("usize")
        .trim_end_matches("isize");
    trimmed.parse::<i64>().ok()
}

fn first_call_ident_in_expr(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ast::ExprKind::Call { callee, .. } => match &callee.kind {
            ast::ExprKind::Name(n) => Some(n.clone()),
            ast::ExprKind::Member { member, .. } => match member {
                ast::MemberName::Name(n) | ast::MemberName::Constrained { name: n, .. } => {
                    Some(n.clone())
                }
                ast::MemberName::TupleIndex(_) => None,
            },
            _ => first_call_ident_in_expr(callee),
        },
        ast::ExprKind::Group(inner)
        | ast::ExprKind::Not { expr: inner }
        | ast::ExprKind::Neg { expr: inner }
        | ast::ExprKind::Propagate { expr: inner } => first_call_ident_in_expr(inner),
        _ => None,
    }
}

fn neighbor_hint_for_stmt(st: &ast::Stmt, loop_ord: Option<usize>) -> AstNeighborHint {
    match &st.kind {
        StmtKind::Assign { target, .. }
        | StmtKind::CoalesceAssign { target, .. }
        | StmtKind::XorAssign { target, .. } => match &target.kind {
            ast::ExprKind::Name(n) => AstNeighborHint::AssignLocal(n.clone()),
            ast::ExprKind::Member { object, member } => {
                if let ast::ExprKind::Name(base) = &object.kind {
                    let field = match member {
                        ast::MemberName::Name(n) | ast::MemberName::Constrained { name: n, .. } => {
                            n.clone()
                        }
                        ast::MemberName::TupleIndex(i) => i.to_string(),
                    };
                    AstNeighborHint::AssignField {
                        base: base.clone(),
                        field,
                    }
                } else {
                    AstNeighborHint::Other
                }
            }
            _ => AstNeighborHint::Other,
        },
        StmtKind::Binding { pattern, value, .. } => {
            if let Some(callee) = first_call_ident_in_expr(value) {
                AstNeighborHint::CallIdent(callee)
            } else if let ast::PatternKind::Name(n) = &pattern.kind {
                AstNeighborHint::AssignLocal(n.clone())
            } else {
                AstNeighborHint::Other
            }
        }
        StmtKind::Discard(e) | StmtKind::Expression { expr: e, .. } => match &e.kind {
            ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. } => AstNeighborHint::WhileLoop {
                loop_span: e.span,
                loop_ord: loop_ord.unwrap_or(0),
            },
            ast::ExprKind::If { .. } => AstNeighborHint::IfStmt { if_span: e.span },
            ast::ExprKind::Return(_) => AstNeighborHint::Return,
            _ => {
                if let Some(callee) = first_call_ident_in_expr(e) {
                    AstNeighborHint::CallIdent(callee)
                } else {
                    AstNeighborHint::Other
                }
            }
        },
        _ => AstNeighborHint::Other,
    }
}

fn collect_block_formals(
    b: &ast::Block,
    ctx: &mut StructuralWalkCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    collect_stmt_formals(&b.statements, ctx, out, proof_loc)?;
    if let Some(tail) = &b.tail {
        collect_expr_formals(tail, ctx, out, proof_loc)?;
    }
    Ok(())
}

fn collect_fn_body_formals(
    body: &FunctionBody,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<FnDeferInfo, SpecError> {
    let mut ctx = StructuralWalkCtx::default();
    match body {
        FunctionBody::Block(b) => {
            collect_block_formals(b, &mut ctx, out, proof_loc)?;
        }
        FunctionBody::Expression(e) => {
            collect_expr_formals(e, &mut ctx, out, proof_loc)?;
        }
        FunctionBody::Declaration => {}
    }
    Ok(ctx.into_defer_info())
}

fn collect_cond_formals(
    cond: &ast::Condition,
    ctx: &mut StructuralWalkCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    match cond {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_expr_formals(e, ctx, out, proof_loc)
        }
    }
}

fn collect_expr_formals(
    expr: &ast::Expr,
    ctx: &mut StructuralWalkCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    use ast::ExprKind;
    match &expr.kind {
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Continue(_)
        | ExprKind::SyntaxExt { .. } => Ok(()),
        ExprKind::Break { value, .. } => {
            if let Some(e) = value {
                collect_expr_formals(e, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Group(e)
        | ExprKind::Ascribed { value: e, .. }
        | ExprKind::Not { expr: e }
        | ExprKind::Neg { expr: e }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Deref { expr: e }
        | ExprKind::Place { expr: e, .. }
        | ExprKind::AddrOf { expr: e, .. }
        | ExprKind::Propagate { expr: e }
        | ExprKind::Member { object: e, .. }
        | ExprKind::TypeApply { callee: e, .. }
        | ExprKind::NumericCast { expr: e, .. }
        | ExprKind::MetaEval(e)
        | ExprKind::MetaSplice(e) => collect_expr_formals(e, ctx, out, proof_loc),
        ExprKind::Return(opt) => {
            if let Some(e) = opt {
                collect_expr_formals(e, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
            for x in xs {
                collect_expr_formals(x, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::ArrayRepeat { value, length } => {
            collect_expr_formals(value, ctx, out, proof_loc)?;
            collect_expr_formals(length, ctx, out, proof_loc)
        }
        ExprKind::OptionalChain {
            expr: base,
            postfix,
        } => {
            collect_expr_formals(base, ctx, out, proof_loc)?;
            for step in postfix {
                match step {
                    ast::ChainStep::Index { index, .. } => {
                        collect_expr_formals(index, ctx, out, proof_loc)?;
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_formals(s, ctx, out, proof_loc)?;
                        }
                        if let Some(en) = end {
                            collect_expr_formals(en, ctx, out, proof_loc)?;
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_formals(&a.value, ctx, out, proof_loc)?;
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::NumericCast { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => {}
                }
            }
            Ok(())
        }
        ExprKind::Coalesce {
            expr: l,
            else_expr: r,
        }
        | ExprKind::Xor { left: l, right: r }
        | ExprKind::Binary {
            left: l, right: r, ..
        }
        | ExprKind::Pipeline {
            input: l,
            target: r,
        }
        | ExprKind::Index {
            object: l,
            index: r,
        } => {
            collect_expr_formals(l, ctx, out, proof_loc)?;
            collect_expr_formals(r, ctx, out, proof_loc)
        }
        ExprKind::Slice {
            object, start, end, ..
        } => {
            collect_expr_formals(object, ctx, out, proof_loc)?;
            if let Some(s) = start {
                collect_expr_formals(s, ctx, out, proof_loc)?;
            }
            if let Some(en) = end {
                collect_expr_formals(en, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Call { callee, arguments } => {
            if let ExprKind::Name(n) = &callee.kind {
                ctx.record_call_ident(n);
            }
            collect_expr_formals(callee, ctx, out, proof_loc)?;
            for a in arguments {
                collect_expr_formals(&a.value, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_formals(t, ctx, out, proof_loc)?;
            }
            if let Some(b) = base {
                collect_expr_formals(b, ctx, out, proof_loc)?;
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_formals(v, ctx, out, proof_loc)?;
                }
            }
            Ok(())
        }
        ExprKind::Match { value, arms } => {
            collect_expr_formals(value, ctx, out, proof_loc)?;
            let match_ord = ctx.match_count;
            ctx.match_count += 1;
            for (arm_idx, arm) in arms.iter().enumerate() {
                let lit_val = match &arm.pattern.kind {
                    ast::PatternKind::Literal(ast::Literal::Integer(raw)) => {
                        parse_simple_int_lit(raw)
                    }
                    ast::PatternKind::Literal(ast::Literal::Bool(b)) => Some(i64::from(*b)),
                    _ => None,
                };
                ctx.control_path.push(AstControlStep::MatchArm {
                    scrut_span: value.span,
                    match_ord,
                    arm_idx,
                    arm_span: arm.body.span,
                    lit_val,
                });
                if let Some(g) = &arm.guard {
                    collect_expr_formals(g, ctx, out, proof_loc)?;
                }
                collect_expr_formals(&arm.body, ctx, out, proof_loc)?;
                ctx.control_path.pop();
            }
            Ok(())
        }
        ExprKind::Closure { body, .. } => {
            let closure_ord = ctx.closure_count;
            ctx.closure_count += 1;
            ctx.control_path.push(AstControlStep::Closure {
                closure_span: expr.span,
                closure_ord,
            });
            let saved_loops = std::mem::take(&mut ctx.enclosing_loops);
            let res = collect_expr_formals(body, ctx, out, proof_loc);
            ctx.enclosing_loops = saved_loops;
            ctx.control_path.pop();
            res
        }
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => {
            collect_cond_formals(condition, ctx, out, proof_loc)?;
            let cond_span = match condition.as_ref() {
                ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => e.span,
            };
            let if_ord = ctx.if_count;
            ctx.if_count += 1;
            ctx.control_path.push(AstControlStep::IfThen {
                cond_span,
                if_span: expr.span,
                if_ord,
            });
            collect_block_formals(then_body, ctx, out, proof_loc)?;
            ctx.control_path.pop();
            if let Some(eb) = else_body {
                ctx.control_path.push(AstControlStep::IfElse {
                    cond_span,
                    if_span: expr.span,
                    if_ord,
                });
                collect_expr_formals(eb, ctx, out, proof_loc)?;
                ctx.control_path.pop();
            }
            Ok(())
        }
        ExprKind::While {
            condition, body, ..
        } => {
            collect_cond_formals(condition, ctx, out, proof_loc)?;
            let loop_ord = ctx.loop_count;
            ctx.loop_count += 1;
            ctx.enclosing_loops.push((expr.span, loop_ord));
            ctx.control_path.push(AstControlStep::WhileBody {
                loop_span: expr.span,
                loop_ord,
            });
            collect_block_formals(body, ctx, out, proof_loc)?;
            ctx.control_path.pop();
            ctx.enclosing_loops.pop();
            Ok(())
        }
        ExprKind::For { iterable, body, .. } => {
            collect_expr_formals(iterable, ctx, out, proof_loc)?;
            let loop_ord = ctx.loop_count;
            ctx.loop_count += 1;
            ctx.enclosing_loops.push((expr.span, loop_ord));
            ctx.control_path.push(AstControlStep::WhileBody {
                loop_span: expr.span,
                loop_ord,
            });
            collect_block_formals(body, ctx, out, proof_loc)?;
            ctx.control_path.pop();
            ctx.enclosing_loops.pop();
            Ok(())
        }
        ExprKind::Loop { body, .. } => {
            let loop_ord = ctx.loop_count;
            ctx.loop_count += 1;
            ctx.enclosing_loops.push((expr.span, loop_ord));
            ctx.control_path.push(AstControlStep::WhileBody {
                loop_span: expr.span,
                loop_ord,
            });
            collect_block_formals(body, ctx, out, proof_loc)?;
            ctx.control_path.pop();
            ctx.enclosing_loops.pop();
            Ok(())
        }
        ExprKind::Unsafe(body)
        | ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock { block: body, .. } => {
            collect_block_formals(body, ctx, out, proof_loc)
        }
        ExprKind::Go { body, .. } => {
            let saved_loops = std::mem::take(&mut ctx.enclosing_loops);
            let res = match body {
                ast::GoBody::Expr(e) => collect_expr_formals(e, ctx, out, proof_loc),
                ast::GoBody::Block(b) => collect_block_formals(b, ctx, out, proof_loc),
            };
            ctx.enclosing_loops = saved_loops;
            res
        }
        ExprKind::Select { arms } => {
            for arm in arms {
                collect_expr_formals(&arm.candidate, ctx, out, proof_loc)?;
                collect_expr_formals(&arm.handler, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Quote { template, .. } => {
            for h in &template.holes {
                collect_expr_formals(&h.value, ctx, out, proof_loc)?;
            }
            Ok(())
        }
    }
}

fn collect_stmt_formals(
    stmts: &[ast::Stmt],
    ctx: &mut StructuralWalkCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    let mut prev_runtime: Option<(Span, AstNeighborHint)> = None;
    for (idx, st) in stmts.iter().enumerate() {
        match &st.kind {
            StmtKind::Empty => {}
            StmtKind::Meta(MetaStatement::Formal(fs)) => {
                *proof_loc += non_empty_lines(&fs.raw);
                let parsed = parse_formal_stmt(fs).map_err(|e| SpecError {
                    message: format!("failed to parse formal statement: {}", e.message),
                    span: Some(e.span),
                })?;
                let next_runtime = stmts[idx + 1..]
                    .iter()
                    .find(|s| !matches!(s.kind, StmtKind::Meta(MetaStatement::Formal(_))))
                    .map(|ns| (ns.span, neighbor_hint_for_stmt(ns, Some(ctx.loop_count))));
                out.push(FnFormalStmtRecord {
                    node: parsed,
                    span: st.span,
                    inside_loop: !ctx.enclosing_loops.is_empty(),
                    enclosing_loop: ctx.enclosing_loops.last().copied(),
                    control_path: ctx.control_path.clone(),
                    prev_stmt: prev_runtime.clone(),
                    next_stmt: next_runtime,
                });
            }
            StmtKind::Meta(MetaStatement::If {
                condition,
                then_body,
                else_body,
            }) => {
                collect_expr_formals(condition, ctx, out, proof_loc)?;
                collect_block_formals(then_body, ctx, out, proof_loc)?;
                if let Some(eb) = else_body {
                    collect_block_formals(eb, ctx, out, proof_loc)?;
                }
            }
            StmtKind::Meta(MetaStatement::For { iterable, body, .. }) => {
                collect_expr_formals(iterable, ctx, out, proof_loc)?;
                let loop_ord = ctx.loop_count;
                ctx.loop_count += 1;
                ctx.enclosing_loops.push((st.span, loop_ord));
                collect_block_formals(body, ctx, out, proof_loc)?;
                ctx.enclosing_loops.pop();
            }
            StmtKind::Meta(MetaStatement::Emit(e)) => {
                collect_expr_formals(e, ctx, out, proof_loc)?;
            }
            StmtKind::Binding { value, .. } => {
                collect_expr_formals(value, ctx, out, proof_loc)?;
                prev_runtime = Some((st.span, neighbor_hint_for_stmt(st, None)));
            }
            StmtKind::Discard(e) | StmtKind::Expression { expr: e, .. } => {
                let loop_ord_before = ctx.loop_count;
                collect_expr_formals(e, ctx, out, proof_loc)?;
                prev_runtime = Some((st.span, neighbor_hint_for_stmt(st, Some(loop_ord_before))));
            }
            StmtKind::Assign { target, value, .. }
            | StmtKind::CoalesceAssign { target, value }
            | StmtKind::XorAssign { target, value } => {
                collect_expr_formals(target, ctx, out, proof_loc)?;
                collect_expr_formals(value, ctx, out, proof_loc)?;
                prev_runtime = Some((st.span, neighbor_hint_for_stmt(st, None)));
            }
            StmtKind::Defer(body) => {
                ctx.defer_spans.push(st.span);
                ctx.defer_spans.push(body.span);
                let prev_defer = ctx.in_defer;
                ctx.in_defer = true;
                let res = collect_block_formals(body, ctx, out, proof_loc);
                ctx.in_defer = prev_defer;
                res?;
            }
        }
    }
    Ok(())
}

fn extract_ghost_params(fn_name: &str, f: &ast::Function, out: &mut Vec<GhostParamInfo>) {
    for p in &f.params {
        if !p.ghost {
            continue;
        }
        let (is_proof, prop_or_ty) = match &p.ty.kind {
            ast::TypeKind::Named { path, args } if path.len() == 1 && path[0] == "Proof" => {
                let inner = match args.as_slice() {
                    [
                        ast::GenericArg::Const(ast::Expr {
                            kind: ast::ExprKind::Literal(ast::Literal::String(prop)),
                            ..
                        }),
                    ] => prop.clone(),
                    [ast::GenericArg::Type(ty_ref)] => type_ref_head_name(ty_ref),
                    _ => "True".to_owned(),
                };
                (true, inner)
            }
            ast::TypeKind::Named { path, .. } => (false, path.join(".")),
            _ => (false, "Ghost".to_owned()),
        };
        out.push(GhostParamInfo {
            fn_name: fn_name.to_owned(),
            param_name: p.name.clone(),
            prop_or_ty,
            is_proof,
            span: p.span,
        });
    }
}

fn type_ref_head_name(ty: &ast::TypeRef) -> String {
    match &ty.kind {
        ast::TypeKind::Named { path, .. } => path.join("."),
        _ => "Unknown".to_owned(),
    }
}

/// Lowers an unstripped parsed `ast::Module` plus optional `.zilp` sidecar formal
/// items into a checked `SpecModule`.
pub fn lower_spec_module(
    module_name: &str,
    ast_mod: &Module,
    sidecar_items: &[FormalItem],
) -> Result<SpecModule, Vec<SpecError>> {
    lower_spec_module_with_source(module_name, ast_mod, "", sidecar_items)
}

/// Lowers an unstripped parsed `ast::Module`, its raw source text (for slicing
/// 0.10 `#spec`/`#proof` token trees), and optional `.zilp` sidecar formal items
/// into a checked `SpecModule`.
pub fn lower_spec_module_with_source(
    module_name: &str,
    ast_mod: &Module,
    raw_source: &str,
    sidecar_items: &[FormalItem],
) -> Result<SpecModule, Vec<SpecError>> {
    let mut sm = SpecModule {
        module_name: module_name.to_owned(),
        ..SpecModule::default()
    };
    let mut errs = Vec::new();

    // Pass 1: record every locally declared runtime item (for sidecar orphan check)
    // plus ghost params, ghost fields, trait contracts, and impl bindings.
    for item in &ast_mod.items {
        match &item.kind {
            ItemKind::Function(f) => {
                sm.declared_items.insert(f.name.clone());
                extract_ghost_params(&f.name, f, &mut sm.ghost_params);
                let mut recs = Vec::new();
                match collect_fn_body_formals(&f.body, &mut recs, &mut sm.manual_proof_loc) {
                    Ok(defer_info) => {
                        if !defer_info.defer_spans.is_empty() {
                            sm.fn_defer_info.insert(f.name.clone(), defer_info);
                        }
                    }
                    Err(e) => errs.push(e),
                }
                if !recs.is_empty() {
                    let nodes = recs.iter().map(|r| r.node.clone()).collect();
                    sm.fn_stmts.insert(f.name.clone(), nodes);
                    sm.fn_stmt_records.insert(f.name.clone(), recs);
                }
            }
            ItemKind::Aggregate(a) => {
                sm.declared_items.insert(a.name.clone());
                for field in &a.fields {
                    if field.ghost {
                        sm.ghost_fields.push(GhostFieldInfo {
                            struct_name: a.name.clone(),
                            field_name: field.name.clone(),
                            field_ty: type_ref_head_name(&field.ty),
                            span: field.span,
                        });
                        sm.spec_loc += 1;
                    }
                }
                for m in &a.methods {
                    match &m.kind {
                        ItemKind::Function(f) => {
                            let qname = format!("{}.{}", a.name, f.name);
                            sm.declared_items.insert(qname.clone());
                            sm.declared_items.insert(f.name.clone());
                            extract_ghost_params(&qname, f, &mut sm.ghost_params);
                            let mut recs = Vec::new();
                            match collect_fn_body_formals(
                                &f.body,
                                &mut recs,
                                &mut sm.manual_proof_loc,
                            ) {
                                Ok(defer_info) => {
                                    if !defer_info.defer_spans.is_empty() {
                                        sm.fn_defer_info.insert(qname.clone(), defer_info);
                                    }
                                }
                                Err(e) => errs.push(e),
                            }
                            if !recs.is_empty() {
                                let nodes = recs.iter().map(|r| r.node.clone()).collect();
                                sm.fn_stmts.insert(qname.clone(), nodes);
                                sm.fn_stmt_records.insert(qname, recs);
                            }
                        }
                        ItemKind::Meta(meta) => {
                            if let Some(fi) = meta_item_to_formal_item_with_meta(
                                meta,
                                m.public,
                                FormalOrigin::Inline,
                                raw_source,
                            ) && let Err(e) = push_formal_item(&mut sm, &fi, Some(&a.name))
                            {
                                errs.push(e);
                            }
                        }
                        _ => {}
                    }
                }
            }
            ItemKind::Enum(e) => {
                sm.declared_items.insert(e.name.clone());
            }
            ItemKind::Trait(t) => {
                sm.declared_items.insert(t.name.clone());
                let mut tc = TraitContract {
                    trait_name: t.name.clone(),
                    models: Vec::new(),
                    method_specs: Vec::new(),
                    laws: Vec::new(),
                };
                for m in &t.members {
                    if let ItemKind::Meta(meta) = &m.kind
                        && let Some(fi) = meta_item_to_formal_item_with_meta(
                            meta,
                            m.public,
                            FormalOrigin::Inline,
                            raw_source,
                        )
                    {
                        match parse_formal_item(&fi) {
                            Ok(FormalDecl::Model(md)) => {
                                sm.spec_loc += non_empty_lines(&fi.raw);
                                tc.models.push(md);
                            }
                            Ok(FormalDecl::Spec(sp)) => {
                                sm.spec_loc += non_empty_lines(&fi.raw);
                                tc.method_specs.push(sp);
                            }
                            Ok(FormalDecl::Law(lw)) => {
                                sm.spec_loc += non_empty_lines(&fi.raw);
                                sm.laws.push(lw.clone());
                                tc.laws.push(lw);
                            }
                            Ok(_) => {}
                            Err(e) => errs.push(SpecError {
                                message: e.message,
                                span: Some(e.span),
                            }),
                        }
                    }
                }
                if !tc.models.is_empty() || !tc.method_specs.is_empty() || !tc.laws.is_empty() {
                    sm.trait_contracts.push(tc);
                }
            }
            ItemKind::Impl(imp) => {
                let target_type = type_ref_head_name(&imp.target);
                let trait_name = imp
                    .trait_type
                    .as_ref()
                    .map(type_ref_head_name)
                    .unwrap_or_default();
                let mut binding = ImplBinding {
                    trait_name: trait_name.clone(),
                    target_type: target_type.clone(),
                    method_names: Vec::new(),
                    models: Vec::new(),
                    proofs: Vec::new(),
                    laws: Vec::new(),
                };
                for m in &imp.members {
                    match &m.kind {
                        ItemKind::Function(f) => {
                            let qname = format!("{target_type}.{}", f.name);
                            sm.declared_items.insert(qname.clone());
                            sm.declared_items.insert(f.name.clone());
                            binding.method_names.push(f.name.clone());
                            extract_ghost_params(&qname, f, &mut sm.ghost_params);
                            let mut recs = Vec::new();
                            match collect_fn_body_formals(
                                &f.body,
                                &mut recs,
                                &mut sm.manual_proof_loc,
                            ) {
                                Ok(defer_info) => {
                                    if !defer_info.defer_spans.is_empty() {
                                        sm.fn_defer_info.insert(qname.clone(), defer_info);
                                    }
                                }
                                Err(e) => errs.push(e),
                            }
                            if !recs.is_empty() {
                                let nodes = recs.iter().map(|r| r.node.clone()).collect();
                                sm.fn_stmts.insert(qname.clone(), nodes);
                                sm.fn_stmt_records.insert(qname, recs);
                            }
                        }
                        ItemKind::Meta(meta) => {
                            if let Some(fi) = meta_item_to_formal_item_with_meta(
                                meta,
                                m.public,
                                FormalOrigin::Inline,
                                raw_source,
                            ) {
                                match parse_formal_item(&fi) {
                                    Ok(FormalDecl::Model(md)) => {
                                        sm.spec_loc += non_empty_lines(&fi.raw);
                                        binding.models.push(md);
                                    }
                                    Ok(FormalDecl::Proof(pf)) => {
                                        sm.manual_proof_loc += non_empty_lines(&fi.raw);
                                        binding.proofs.push(pf);
                                    }
                                    Ok(FormalDecl::Law(lw)) => {
                                        sm.manual_proof_loc += non_empty_lines(&fi.raw);
                                        binding.laws.push(lw);
                                    }
                                    Ok(_) => {
                                        if let Err(e) =
                                            push_formal_item(&mut sm, &fi, Some(&target_type))
                                        {
                                            errs.push(e);
                                        }
                                    }
                                    Err(e) => errs.push(SpecError {
                                        message: e.message,
                                        span: Some(e.span),
                                    }),
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !trait_name.is_empty() {
                    sm.impl_bindings.push(binding);
                }
            }
            ItemKind::Extern { function, .. } => {
                sm.declared_items.insert(function.name.clone());
                sm.extern_fns.insert(function.name.clone());
                sm.extern_fn_params.insert(
                    function.name.clone(),
                    function.params.iter().map(|p| p.name.clone()).collect(),
                );
                extract_ghost_params(&function.name, function, &mut sm.ghost_params);
            }
            ItemKind::Meta(meta) => {
                if let Some(fi) = meta_item_to_formal_item_with_meta(
                    meta,
                    item.public,
                    FormalOrigin::Inline,
                    raw_source,
                ) && let Err(e) = push_formal_item(&mut sm, &fi, None)
                {
                    errs.push(e);
                }
            }
            _ => {}
        }
    }

    // Snapshot formal LOC originating strictly inside primary `.zil` files (Pass 1 ONLY),
    // before Pass 2 adds `.zilp` sidecar lines.
    sm.inline_formal_loc = sm.spec_loc + sm.manual_proof_loc;

    // Pass 2: attach `.zilp` sidecar formal items with strict orphan & no-axiom enforcement.
    for fi in sidecar_items {
        if fi.kind == FormalItemKind::Axiom {
            errs.push(SpecError {
                message: "`.zilp` sidecar files are forbidden from declaring `#axiom` (axioms must be audited in primary `.zil` source)".to_owned(),
                span: Some(fi.span),
            });
            continue;
        }
        if fi.kind == FormalItemKind::GhostStruct {
            errs.push(SpecError {
                message: "`.zilp` sidecar files cannot declare `#ghost` resource types".to_owned(),
                span: Some(fi.span),
            });
            continue;
        }
        match parse_formal_item(fi) {
            Ok(FormalDecl::Proof(pf)) => {
                let target_key = pf.target.join(".");
                let declared = sm.declared_items.contains(&target_key)
                    || (pf.target.len() == 1
                        && pf
                            .target
                            .last()
                            .is_some_and(|t| sm.declared_items.contains(t)));
                if !declared {
                    errs.push(SpecError {
                        message: format!(
                            "orphan `.zilp` proof for `{target_key}`: target item is not declared in module `{}`",
                            sm.module_name
                        ),
                        span: Some(pf.span),
                    });
                    continue;
                }
                sm.manual_proof_loc += non_empty_lines(&fi.raw);
                sm.proofs.push(pf);
            }
            Ok(FormalDecl::Spec(sp)) => {
                let target_key = sp.target.join(".");
                let declared = sm.declared_items.contains(&target_key)
                    || (sp.target.len() == 1
                        && sp
                            .target
                            .last()
                            .is_some_and(|t| sm.declared_items.contains(t)));
                if !declared {
                    errs.push(SpecError {
                        message: format!(
                            "orphan `.zilp` spec for `{target_key}`: target item is not declared in module `{}`",
                            sm.module_name
                        ),
                        span: Some(sp.span),
                    });
                    continue;
                }
                sm.spec_loc += non_empty_lines(&fi.raw);
                sm.specs.push(sp);
            }
            Ok(_) => {
                if let Err(e) = push_formal_item(&mut sm, fi, None) {
                    errs.push(e);
                }
            }
            Err(e) => errs.push(SpecError {
                message: e.message,
                span: Some(e.span),
            }),
        }
    }

    // Assign deterministic sequential `block_id`s to every `#spec` block in this module
    // (renumbered again in `merge_from` across multi-module programs).
    for (idx, sp) in sm.specs.iter_mut().enumerate() {
        sp.block_id = idx;
    }

    if errs.is_empty() { Ok(sm) } else { Err(errs) }
}

fn push_formal_item(
    sm: &mut SpecModule,
    fi: &FormalItem,
    owner_prefix: Option<&str>,
) -> Result<(), SpecError> {
    let decl = parse_formal_item(fi).map_err(|e| SpecError {
        message: format!("failed to parse `#{}`: {}", fi.kind.keyword(), e.message),
        span: Some(e.span),
    })?;
    let lines = non_empty_lines(&fi.raw);
    match decl {
        FormalDecl::Spec(mut s) => {
            if let Some(prefix) = owner_prefix
                && s.target.len() == 1
            {
                s.target.insert(0, prefix.to_owned());
            }
            sm.spec_loc += lines;
            sm.specs.push(s);
        }
        FormalDecl::Inv(i) => {
            sm.spec_loc += lines;
            sm.invs.push(i);
        }
        FormalDecl::Model(m) => {
            sm.spec_loc += lines;
            sm.models.push(m);
        }
        FormalDecl::Lemma(l) => {
            sm.manual_proof_loc += lines;
            sm.lemmas.push(l);
        }
        FormalDecl::Law(l) => {
            sm.spec_loc += lines;
            sm.laws.push(l);
        }
        FormalDecl::Protocol(p) => {
            sm.spec_loc += lines;
            sm.protocols.push(p);
        }
        FormalDecl::Proof(p) => {
            sm.manual_proof_loc += lines;
            sm.proofs.push(p);
        }
        FormalDecl::Axiom(a) => {
            sm.spec_loc += lines;
            sm.axioms.push(a);
        }
        FormalDecl::GhostStruct(g) => {
            sm.spec_loc += lines;
            sm.ghost_structs.push(g);
        }
    }
    Ok(())
}

/// Independent content-level `SpecIR` fidelity checker:
/// independently re-parses EVERY formal declaration, clause, proposition, statement,
/// ghost parameter, ghost field, trait contract, and axiom directly from the original
/// unstripped AST + `.zilp` sidecar inputs, and asserts exact structural equality (`==`)
/// with `spec` — rejecting dropped declarations, hidden axioms, OR mutated propositions
/// (such as replacing an `ensures` formula with `false` while keeping counts unchanged).
pub fn check_spec_fidelity(
    ast_mod: &Module,
    sidecar_items: &[FormalItem],
    spec: &SpecModule,
) -> Result<(), SpecError> {
    check_spec_fidelity_with_source(ast_mod, "", sidecar_items, spec)
}

pub fn check_spec_fidelity_with_source(
    ast_mod: &Module,
    raw_source: &str,
    sidecar_items: &[FormalItem],
    spec: &SpecModule,
) -> Result<(), SpecError> {
    let expected =
        lower_spec_module_with_source(&spec.module_name, ast_mod, raw_source, sidecar_items)
            .map_err(|errs| SpecError {
                message: format!(
                    "spec fidelity re-lowering failed: {}",
                    errs.into_iter()
                        .map(|e| e.message)
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                span: None,
            })?;

    if spec.specs != expected.specs {
        return Err(SpecError {
            message: format!(
                "spec fidelity content mismatch in `#spec` declarations (expected {} spec(s) matching AST, got {})",
                expected.specs.len(),
                spec.specs.len()
            ),
            span: None,
        });
    }
    if spec.invs != expected.invs {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#inv` declarations".to_owned(),
            span: None,
        });
    }
    if spec.models != expected.models {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#model` declarations".to_owned(),
            span: None,
        });
    }
    if spec.lemmas != expected.lemmas {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#lemma` declarations".to_owned(),
            span: None,
        });
    }
    if spec.laws != expected.laws {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#law` declarations".to_owned(),
            span: None,
        });
    }
    if spec.protocols != expected.protocols {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#protocol` declarations".to_owned(),
            span: None,
        });
    }
    if spec.proofs != expected.proofs {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#proof` declarations".to_owned(),
            span: None,
        });
    }
    if spec.axioms != expected.axioms {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#axiom` declarations".to_owned(),
            span: None,
        });
    }
    if spec.ghost_structs != expected.ghost_structs {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `#ghost` struct declarations".to_owned(),
            span: None,
        });
    }
    if spec.ghost_params != expected.ghost_params {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `ghost` parameters".to_owned(),
            span: None,
        });
    }
    if spec.ghost_fields != expected.ghost_fields {
        return Err(SpecError {
            message: "spec fidelity content mismatch in `ghost` struct fields".to_owned(),
            span: None,
        });
    }
    if spec.fn_stmts != expected.fn_stmts {
        return Err(SpecError {
            message: "spec fidelity content mismatch in function-body formal statements".to_owned(),
            span: None,
        });
    }
    if spec.trait_contracts != expected.trait_contracts
        || spec.impl_bindings != expected.impl_bindings
    {
        return Err(SpecError {
            message: "spec fidelity content mismatch in trait/impl formal contracts".to_owned(),
            span: None,
        });
    }
    if spec.extern_fns != expected.extern_fns {
        return Err(SpecError {
            message: "spec fidelity content mismatch in extern function declarations".to_owned(),
            span: None,
        });
    }
    Ok(())
}

/// Builds a collision-free obligation key for a clause belonging to `#spec` block `sp`.
///
/// When multiple `#spec` blocks target the same function (e.g. a `pub #spec probe` plus a
/// private `.zilp` `#spec probe`), includes `::b{block_id}::` so the two blocks' clauses
/// NEVER collide in `TrustLedger`.
pub fn spec_clause_key(spec: &SpecModule, sp: &SpecDecl, suffix: &str) -> String {
    let target = sp.target.join(".");
    let multi_block = spec
        .specs
        .iter()
        .filter(|other| other.target == sp.target)
        .count()
        > 1;
    if multi_block {
        format!("spec_clause::{target}::b{}::{suffix}", sp.block_id)
    } else {
        format!("spec_clause::{target}::{suffix}")
    }
}

/// Pre-registers EVERY formal verification obligation parsed into `SpecIR` as
/// `ObligationStatus::Unproved` in `TrustLedger` BEFORE any verifier pass runs.
///
/// Soundness guarantees:
/// - No parsed `#spec` clause (`no_trap`, `no_alloc`, `no_oom`, `ensures`, `ensures_cancel`,
///   `satisfies`, `after`, `decreases`, `terminates`, `modifies`), `#lemma`, `#law`,
///   `#protocol`, `#inv`, standalone `#proof`, trait/impl contract, or function-body formal
///   statement (`#assert`, `#proof`, `#invariant`, `#decreases`, `#ghost { assert ... }`) can
///   EVER be silently dropped to yield `Proved`.
/// - Multiple `#spec` blocks on the same target are keyed distinctly by `block_id`.
/// - Bare `requires` / environment-only `#spec` blocks with no commitment fail closed with
///   `FailureKind::SpecOrInputError`.
/// - Extern FFI detection matches exact qualified target names only (no short-name shadowing).
pub fn preregister_spec_obligations(spec: &SpecModule, ledger: &mut crate::ledger::TrustLedger) {
    use crate::ledger::{FailureKind, FailureRecord, ObligationStatus};
    use zil_syntax::formal::{FormalClause, GhostStmt};

    fn ghost_has_assert(stmts: &[GhostStmt]) -> bool {
        stmts.iter().any(|s| match s {
            GhostStmt::Assert(_) => true,
            GhostStmt::If {
                then_stmts,
                else_stmts,
                ..
            } => ghost_has_assert(then_stmts) || ghost_has_assert(else_stmts),
            _ => false,
        })
    }

    for l in &spec.lemmas {
        ledger.preregister_obligation(
            format!("lemma::{}", l.name),
            "proof-kernel",
            format!("pre-registered `#lemma {}`", l.name),
        );
    }
    for law in &spec.laws {
        ledger.preregister_obligation(
            format!("lemma::law::{}", law.name),
            "trait-law",
            format!("pre-registered `#law {}`", law.name),
        );
    }
    for p in &spec.protocols {
        ledger.preregister_obligation(
            format!("protocol::{}", p.name),
            "protocol-audit",
            format!("pre-registered `#protocol {}`", p.name),
        );
    }
    for inv in &spec.invs {
        let target = inv.target.join(".");
        ledger.preregister_obligation(
            format!("inv::{target}"),
            "type-inv",
            format!("pre-registered `#inv {target}`"),
        );
    }
    for (idx, pf) in spec.proofs.iter().enumerate() {
        let target = pf.target.join(".");
        ledger.preregister_obligation(
            format!("proof::{target}::{idx}"),
            "proof-kernel",
            format!("pre-registered standalone `#proof {target}` #{idx}"),
        );
    }
    for ib in &spec.impl_bindings {
        if spec
            .trait_contracts
            .iter()
            .any(|t| t.trait_name == ib.trait_name)
        {
            ledger.preregister_obligation(
                format!("trait_impl::{}::{}", ib.trait_name, ib.target_type),
                "trait-contract",
                format!(
                    "pre-registered trait contract `impl {} for {}`",
                    ib.trait_name, ib.target_type
                ),
            );
        }
    }
    for sp in &spec.specs {
        let target = sp.target.join(".");
        // Match exact qualified target name ONLY (never let an entry-module `extern fn foo()`
        // shadow `#spec other.foo`).
        if spec.extern_fns.contains(&target) {
            ledger.preregister_obligation_with_block(
                format!("ffi_assumption::{target}"),
                "unsafe-ffi",
                format!("pre-registered extern FFI `#spec {target}`"),
                Some(sp.block_id),
            );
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
            let ob = spec_clause_key(spec, sp, "missing_commitment");
            let reason = format!(
                "`#spec {target}` (block #{}) contains only preconditions/environment clauses (`requires`/`stable`/`ghost`) with no commitment (`ensures`, `no_trap`, `no_alloc`, `no_oom`, `protocol`, `after`, `decreases`, `terminates`, `modifies`, `invariant`, or `#proof`)",
                sp.block_id
            );
            ledger.record_obligation_with_block(
                ob.clone(),
                "spec-lower",
                ObligationStatus::Failed,
                reason.clone(),
                None,
                Some(sp.block_id),
            );
            ledger.failures.push(FailureRecord {
                obligation: ob.clone(),
                owner: Some(target),
                clause: Some(ob),
                path_id: None,
                phase: "spec-lower".to_owned(),
                kind: FailureKind::SpecOrInputError,
                reason,
                counterexample: None,
            });
            continue;
        }
        let mut ens_idx = 0usize;
        let mut cancel_idx = 0usize;
        let mut after_idx = 0usize;
        let mut dec_idx = 0usize;
        let mut mod_idx = 0usize;
        for cl in &sp.clauses {
            match cl {
                FormalClause::NoTrap => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, "no_trap"),
                        "no-trap-arith",
                        format!(
                            "pre-registered `no_trap` on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                }
                FormalClause::NoAlloc => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, "no_alloc"),
                        "effect-contract",
                        format!(
                            "pre-registered `no_alloc` on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                }
                FormalClause::NoOom => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, "no_oom"),
                        "effect-contract",
                        format!(
                            "pre-registered `no_oom` on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                }
                FormalClause::Ensures(_) => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("ensures_{ens_idx}")),
                        "spec-verify",
                        format!(
                            "pre-registered `ensures` #{ens_idx} on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                    ens_idx += 1;
                }
                FormalClause::EnsuresCancel(_) => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("ensures_cancel_{cancel_idx}")),
                        "async-protocol",
                        format!(
                            "pre-registered `ensures_cancel` #{cancel_idx} on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                    cancel_idx += 1;
                }
                FormalClause::Satisfies {
                    target: cb,
                    protocol,
                    ..
                } => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("satisfies_{cb}_{protocol}")),
                        "async-protocol",
                        format!(
                            "pre-registered `{cb} satisfies {protocol}` on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                }
                FormalClause::After(_) => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("after_{after_idx}")),
                        "async-protocol",
                        format!(
                            "pre-registered `after` observer #{after_idx} on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                    after_idx += 1;
                }
                FormalClause::Decreases(_) => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("decreases_{dec_idx}")),
                        "termination",
                        format!(
                            "pre-registered `decreases` #{dec_idx} on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                    dec_idx += 1;
                }
                FormalClause::Terminates => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, "terminates"),
                        "termination",
                        format!(
                            "pre-registered `terminates` on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                }
                FormalClause::Modifies(_) => {
                    ledger.preregister_obligation_with_block(
                        spec_clause_key(spec, sp, &format!("modifies_{mod_idx}")),
                        "frame-contract",
                        format!(
                            "pre-registered `modifies` #{mod_idx} on `{target}` (block #{})",
                            sp.block_id
                        ),
                        Some(sp.block_id),
                    );
                    mod_idx += 1;
                }
                FormalClause::Requires(_)
                | FormalClause::Invariant(_)
                | FormalClause::Stable(_)
                | FormalClause::Reason(_)
                | FormalClause::GhostLet { .. }
                | FormalClause::GhostVar { .. }
                | FormalClause::ProofBlock(_) => {}
            }
        }
    }
    for (fn_name, recs) in &spec.fn_stmt_records {
        for (idx, rec) in recs.iter().enumerate() {
            match &rec.node {
                FormalStmtNode::Assert(_) => {
                    ledger.preregister_obligation(
                        format!("stmt::{fn_name}::assert_{idx}"),
                        "inline-stmt",
                        format!("pre-registered `#assert` #{idx} in `{fn_name}`"),
                    );
                }
                FormalStmtNode::Invariant(_) => {
                    ledger.preregister_obligation(
                        format!("stmt::{fn_name}::invariant_{idx}"),
                        "inline-stmt",
                        format!("pre-registered `#invariant` #{idx} in `{fn_name}`"),
                    );
                }
                FormalStmtNode::Proof(_) => {
                    ledger.preregister_obligation(
                        format!("stmt::{fn_name}::proof_{idx}"),
                        "inline-stmt",
                        format!("pre-registered `#proof` #{idx} in `{fn_name}`"),
                    );
                }
                FormalStmtNode::Decreases(_) => {
                    ledger.preregister_obligation(
                        format!("stmt::{fn_name}::decreases_{idx}"),
                        "inline-stmt",
                        format!("pre-registered `#decreases` #{idx} in `{fn_name}`"),
                    );
                }
                FormalStmtNode::Ghost(gs) if ghost_has_assert(gs) => {
                    ledger.preregister_obligation(
                        format!("stmt::{fn_name}::ghost_assert_{idx}"),
                        "inline-stmt",
                        format!("pre-registered `#ghost assert` #{idx} in `{fn_name}`"),
                    );
                }
                FormalStmtNode::Ghost(_) | FormalStmtNode::Reason(_) => {}
            }
        }
    }
}
