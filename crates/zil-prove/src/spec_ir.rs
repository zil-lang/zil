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
use zil_base::{FingerprintBuilder, Span};
use zil_syntax::ast::{
    self, FormalItem, FormalItemKind, FunctionBody, ItemKind, MetaStatement, Module, StmtKind,
};
use zil_syntax::formal::{
    AfterClause, AfterPhase, AxiomDecl, FormalBinOp, FormalClause, FormalDecl, FormalExpr,
    FormalOrigin, FormalQuant, FormalStmtNode, FormalUnOp, GhostStmt, GhostStructDecl, InvDecl,
    LawDecl, LemmaDecl, ModelFnDecl, ProofDecl, ProtocolDecl, SpecDecl,
    meta_item_to_formal_item_with_meta, parse_formal_item, parse_formal_stmt,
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
    /// Visibility of locally declared items (`true` = `pub`, `false` = private), keyed by item
    /// name (and module-qualified by `qualify_for_module`).
    pub item_visibility: BTreeMap<String, bool>,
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
    /// `fn_stmts`, `fn_stmt_records`, `fn_defer_info`, `extern_fns`, `declared_items`,
    /// `item_visibility`) with `logical_path` (e.g. `"a"` or `"pkg.sub"`) so items with identical
    /// short names in distinct modules (`a.read` vs `b.read`) never collide during Layer-2
    /// verification.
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
        self.item_visibility = std::mem::take(&mut self.item_visibility)
            .into_iter()
            .map(|(k, v)| (qualify_name(k), v))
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
        self.item_visibility.extend(other.item_visibility);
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
    let mut deferred_impl_method_vis: Vec<(String, String, String, bool, bool)> = Vec::new();

    // Pass 1: record every locally declared runtime item (for sidecar orphan check),
    // its source visibility (`pub` vs private), plus ghost params, ghost fields,
    // trait contracts, and impl bindings.
    for item in &ast_mod.items {
        match &item.kind {
            ItemKind::Function(f) => {
                sm.declared_items.insert(f.name.clone());
                sm.item_visibility.insert(f.name.clone(), item.public);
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
                sm.item_visibility.insert(a.name.clone(), item.public);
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
                            sm.item_visibility
                                .insert(qname.clone(), item.public && m.public);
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
                sm.item_visibility.insert(e.name.clone(), item.public);
            }
            ItemKind::Trait(t) => {
                sm.declared_items.insert(t.name.clone());
                sm.item_visibility.insert(t.name.clone(), item.public);
                let mut tc = TraitContract {
                    trait_name: t.name.clone(),
                    models: Vec::new(),
                    method_specs: Vec::new(),
                    laws: Vec::new(),
                };
                for m in &t.members {
                    match &m.kind {
                        ItemKind::Function(f) => {
                            let qname = format!("{}.{}", t.name, f.name);
                            sm.item_visibility.insert(qname, item.public);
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
                        _ => {}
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
                            deferred_impl_method_vis.push((
                                qname.clone(),
                                target_type.clone(),
                                trait_name.clone(),
                                item.public,
                                m.public,
                            ));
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
                sm.item_visibility
                    .insert(function.name.clone(), item.public);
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

    // Resolve `impl` method visibility order-independently after all types & traits are recorded.
    for (qname, target_type, trait_name, impl_pub, method_pub) in deferred_impl_method_vis {
        let target_pub = sm
            .item_visibility
            .get(&target_type)
            .copied()
            .unwrap_or(true);
        let vis = if trait_name.is_empty() {
            target_pub && method_pub
        } else {
            let trait_pub = sm.item_visibility.get(&trait_name).copied().unwrap_or(true);
            target_pub && (method_pub || impl_pub || trait_pub)
        };
        sm.item_visibility.insert(qname, vis);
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
    if spec.item_visibility != expected.item_visibility {
        return Err(SpecError {
            message: "spec fidelity content mismatch in item visibility declarations".to_owned(),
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ClauseAstPayload {
    Expr(FormalExpr),
    Satisfies {
        target: String,
        protocol: String,
        args: Vec<(String, FormalExpr)>,
    },
    After(AfterClause),
    GhostStmts(Vec<GhostStmt>),
}

/// Authoritative, AST-bound metadata for one root formal obligation derived directly from
/// [`SpecModule`].
///
/// Used by the immutable release gate (`B ⊆ C`) and §7.3 public compatibility checker so
/// visibility, proposition fingerprints, precondition fingerprints, and public contracts
/// NEVER fall back to obligation names or synthetic defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct ObligationSpecMeta {
    pub obligation_id: String,
    pub target: String,
    pub block_id: Option<usize>,
    pub is_public: bool,
    /// Visibility of the target declaration (`Some(true)` = `pub`, `Some(false)` = private,
    /// `None` = target visibility could not be confirmed, which fail-closes to `Private`).
    pub target_is_public: Option<bool>,
    /// SHA-256 of canonical clause AST (NEVER bare obligation name!).
    pub proposition_fp: String,
    /// SHA-256 of canonical sorted `requires` + `stable` + `modifies` ASTs.
    pub precondition_fp: String,
    pub requires: Vec<FormalExpr>,
    pub ensures: Vec<FormalExpr>,
    pub stables: Vec<FormalExpr>,
    pub modifies: Vec<FormalExpr>,
    pub has_no_trap: bool,
    pub clause_kind: String,
    pub signature_fp: String,
    pub model_domain_fp: String,
    pub quantifier_shape_fp: String,
    pub supports_auto_compat: bool,
    pub(crate) clause_payload: Option<ClauseAstPayload>,
    pub(crate) spec_lets: Vec<(String, FormalExpr)>,
    pub(crate) spec_vars: Vec<(String, FormalExpr)>,
}

/// Formats a [`FormalExpr`] into canonical, unambiguous ZIL formal expression syntax that
/// round-trips cleanly through `zil_syntax::formal::parse_formal_item`.
pub fn format_formal_expr(expr: &FormalExpr) -> String {
    match expr {
        FormalExpr::Bool(true) => "true".to_owned(),
        FormalExpr::Bool(false) => "false".to_owned(),
        FormalExpr::Int(fi) => fi.to_string(),
        FormalExpr::Str(s) => format!("{s:?}"),
        FormalExpr::Ident(n) => n.clone(),
        FormalExpr::EmptySeq => "[]".to_owned(),
        FormalExpr::ListLit(xs) => {
            let parts: Vec<String> = xs.iter().map(format_formal_expr).collect();
            format!("[{}]", parts.join(", "))
        }
        FormalExpr::Unary { op, expr } => {
            let inner = format_formal_expr(expr);
            let sym = match op {
                FormalUnOp::Not => "!",
                FormalUnOp::Neg => "-",
                FormalUnOp::WrappingNeg => "-%",
                FormalUnOp::BitNot => "~",
            };
            format!("({sym}{inner})")
        }
        FormalExpr::Binary { op, lhs, rhs } => {
            let l = format_formal_expr(lhs);
            let r = format_formal_expr(rhs);
            let sym = match op {
                FormalBinOp::Add => "+",
                FormalBinOp::Sub => "-",
                FormalBinOp::Mul => "*",
                FormalBinOp::Div => "/",
                FormalBinOp::Mod => "%",
                FormalBinOp::WrappingAdd => "+%",
                FormalBinOp::WrappingSub => "-%",
                FormalBinOp::WrappingMul => "*%",
                FormalBinOp::BitAnd => "&",
                FormalBinOp::BitOr => "|",
                FormalBinOp::BitXor => "^",
                FormalBinOp::Shl => "<<",
                FormalBinOp::Shr => ">>",
                FormalBinOp::Concat => "++",
                FormalBinOp::Eq => "==",
                FormalBinOp::Ne => "!=",
                FormalBinOp::Lt => "<",
                FormalBinOp::Le => "<=",
                FormalBinOp::Gt => ">",
                FormalBinOp::Ge => ">=",
                FormalBinOp::And => "&&",
                FormalBinOp::Or => "||",
                FormalBinOp::Implies => "==>",
                FormalBinOp::Iff => "<=>",
            };
            format!("({l} {sym} {r})")
        }
        FormalExpr::Cast { expr, ty } => format!("({} as {ty})", format_formal_expr(expr)),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "(if {} {{ {} }} else {{ {} }})",
            format_formal_expr(cond),
            format_formal_expr(then_br),
            format_formal_expr(else_br),
        ),
        FormalExpr::Field { base, name } => format!("({}.{name})", format_formal_expr(base)),
        FormalExpr::Deref(inner) => format!("({}.*)", format_formal_expr(inner)),
        FormalExpr::Index { base, index } => {
            format!(
                "({}[{}])",
                format_formal_expr(base),
                format_formal_expr(index)
            )
        }
        FormalExpr::Slice { base, start, end } => {
            let s = start.as_deref().map(format_formal_expr).unwrap_or_default();
            let e = end.as_deref().map(format_formal_expr).unwrap_or_default();
            format!("({}[{s}..{e}])", format_formal_expr(base))
        }
        FormalExpr::Call { callee, args } => {
            let parts: Vec<String> = args.iter().map(format_formal_expr).collect();
            format!("{callee}({})", parts.join(", "))
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            let parts: Vec<String> = args.iter().map(format_formal_expr).collect();
            format!(
                "({}).{method}({})",
                format_formal_expr(receiver),
                parts.join(", ")
            )
        }
        FormalExpr::Lambda { params, body } => {
            if params.len() == 1 {
                format!("({} => {})", params[0], format_formal_expr(body))
            } else {
                format!("(({}) => {})", params.join(", "), format_formal_expr(body))
            }
        }
        FormalExpr::Old(inner) => format!("old({})", format_formal_expr(inner)),
        FormalExpr::Final(inner) => format!("final({})", format_formal_expr(inner)),
        FormalExpr::Contribution(inner) => format!("contribution({})", format_formal_expr(inner)),
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let kw = match kind {
                FormalQuant::Forall => "forall",
                FormalQuant::Exists => "exists",
            };
            format!("({kw} {var}: {ty} => {})", format_formal_expr(body))
        }
    }
}

fn fp_len_str(b: &mut FingerprintBuilder, s: &str) {
    b.update(&(s.len() as u64).to_le_bytes());
    b.update(s.as_bytes());
}

fn format_ghost_stmt(st: &GhostStmt) -> String {
    match st {
        GhostStmt::Assign { target, value } => {
            format!("{target} := {}", format_formal_expr(value))
        }
        GhostStmt::OrAssign { target, value } => {
            format!("{target} |= {}", format_formal_expr(value))
        }
        GhostStmt::AddAssign { target, value } => {
            format!("{target} += {}", format_formal_expr(value))
        }
        GhostStmt::Assert(e) => format!("assert({})", format_formal_expr(e)),
        GhostStmt::Consume(e) => format!("consume({})", format_formal_expr(e)),
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            let t: Vec<String> = then_stmts.iter().map(format_ghost_stmt).collect();
            let e: Vec<String> = else_stmts.iter().map(format_ghost_stmt).collect();
            format!(
                "if({}) {{ {} }} else {{ {} }}",
                format_formal_expr(cond),
                t.join("; "),
                e.join("; ")
            )
        }
    }
}

fn format_after_clause(ac: &AfterClause) -> String {
    let phase = match ac.phase {
        AfterPhase::Body => "body",
        AfterPhase::Cleanup => "cleanup",
        AfterPhase::All => "all",
    };
    let ret = ac.ret.as_deref().unwrap_or("_");
    let stmts: Vec<String> = ac.stmts.iter().map(format_ghost_stmt).collect();
    format!(
        "after({phase},{}({}),ret={ret}) {{ {} }}",
        ac.callee,
        ac.args.join(","),
        stmts.join("; ")
    )
}

fn format_clause_canonical(cl: &FormalClause) -> String {
    match cl {
        FormalClause::Requires(e) => format!("requires {}", format_formal_expr(e)),
        FormalClause::Ensures(e) => format!("ensures {}", format_formal_expr(e)),
        FormalClause::EnsuresCancel(e) => format!("ensures_cancel {}", format_formal_expr(e)),
        FormalClause::Invariant(e) => format!("invariant {}", format_formal_expr(e)),
        FormalClause::Decreases(e) => format!("decreases {}", format_formal_expr(e)),
        FormalClause::Terminates => "terminates".to_owned(),
        FormalClause::Modifies(e) => format!("modifies {}", format_formal_expr(e)),
        FormalClause::NoTrap => "no_trap".to_owned(),
        FormalClause::NoAlloc => "no_alloc".to_owned(),
        FormalClause::NoOom => "no_oom".to_owned(),
        FormalClause::Stable(e) => format!("stable {}", format_formal_expr(e)),
        FormalClause::Reason(r) => format!("reason {r:?}"),
        FormalClause::GhostLet { name, value } => {
            format!("ghost_let {name} = {}", format_formal_expr(value))
        }
        FormalClause::GhostVar { name, value } => {
            format!("ghost_var {name} = {}", format_formal_expr(value))
        }
        FormalClause::After(ac) => format_after_clause(ac),
        FormalClause::Satisfies {
            target,
            protocol,
            args,
        } => {
            let a: Vec<String> = args
                .iter()
                .map(|(k, v)| format!("{k}={}", format_formal_expr(v)))
                .collect();
            format!("satisfies {target}:{protocol}({})", a.join(", "))
        }
        FormalClause::ProofBlock(steps) => format!("proof_block({steps:?})"),
    }
}

fn collect_quantifier_shape(expr: &FormalExpr, depth: usize, out: &mut Vec<String>) {
    match expr {
        FormalExpr::Quant { kind, ty, body, .. } => {
            let kw = match kind {
                FormalQuant::Forall => "forall",
                FormalQuant::Exists => "exists",
            };
            out.push(format!("{depth}:{kw}:{ty}"));
            collect_quantifier_shape(body, depth + 1, out);
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => {
            collect_quantifier_shape(expr, depth, out);
        }
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_quantifier_shape(lhs, depth, out);
            collect_quantifier_shape(rhs, depth, out);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_quantifier_shape(cond, depth, out);
            collect_quantifier_shape(then_br, depth, out);
            collect_quantifier_shape(else_br, depth, out);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_quantifier_shape(base, depth, out);
            if let Some(s) = start {
                collect_quantifier_shape(s, depth, out);
            }
            if let Some(e) = end {
                collect_quantifier_shape(e, depth, out);
            }
        }
        FormalExpr::Call { args, .. } | FormalExpr::ListLit(args) => {
            for a in args {
                collect_quantifier_shape(a, depth, out);
            }
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            collect_quantifier_shape(receiver, depth, out);
            for a in args {
                collect_quantifier_shape(a, depth, out);
            }
        }
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => {}
    }
}

fn compute_quantifier_shape_fp(requires: &[FormalExpr], ensures: &[FormalExpr]) -> String {
    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.quant.v1");
    let mut req_shapes = Vec::new();
    for r in requires {
        collect_quantifier_shape(r, 0, &mut req_shapes);
    }
    req_shapes.sort();
    b.update(&(req_shapes.len() as u64).to_le_bytes());
    for s in &req_shapes {
        fp_len_str(&mut b, s);
    }
    let mut ens_shapes = Vec::new();
    for e in ensures {
        collect_quantifier_shape(e, 0, &mut ens_shapes);
    }
    ens_shapes.sort();
    b.update(&(ens_shapes.len() as u64).to_le_bytes());
    for s in &ens_shapes {
        fp_len_str(&mut b, s);
    }
    b.digest().to_hex()
}

/// Returns the canonical positional function-parameter identifier for 0-based index `idx`.
///
/// Part of three pairwise-disjoint canonical identifier namespaces (all valid ZIL formal
/// identifiers so formatted clauses round-trip cleanly through `parse_formal_item`):
/// - Function parameters: `__zil_fp_{i}`
/// - Local binders (`Quant`, `Lambda`, `AfterClause`): `__zil_qb_{d}` (De Bruijn depth `d`)
/// - Escaped free user identifiers starting with `__zil_`: `__zil_u_{name}`
pub fn canonical_param_name(idx: usize) -> String {
    format!("__zil_fp_{idx}")
}

/// Returns the canonical De Bruijn binder identifier for 0-based binding depth `depth`.
pub fn canonical_binder_name(depth: usize) -> String {
    format!("__zil_qb_{depth}")
}

/// Escapes any free user identifier starting with the reserved `__zil_` prefix into the
/// disjoint `__zil_u_` namespace so it can never collide with `__zil_fp_*` or `__zil_qb_*`.
pub fn escape_reserved_ident(name: &str) -> String {
    if name.starts_with("__zil_") {
        format!("__zil_u_{name}")
    } else {
        name.to_owned()
    }
}

struct CanonCtx<'a> {
    param_map: &'a BTreeMap<String, String>,
    let_env_entry: &'a BTreeMap<String, FormalExpr>,
    let_env_post: &'a BTreeMap<String, FormalExpr>,
}

struct SpecLetEnvs {
    entry_env: BTreeMap<String, FormalExpr>,
    post_env: BTreeMap<String, FormalExpr>,
    canon_entry: Vec<FormalExpr>,
    canon_post: Vec<FormalExpr>,
}

fn shift_binder_ident(name: &str, delta: usize) -> String {
    if delta == 0 {
        return name.to_owned();
    }
    if let Some(rest) = name.strip_prefix("__zil_qb_")
        && let Ok(depth) = rest.parse::<usize>()
    {
        return canonical_binder_name(depth + delta);
    }
    name.to_owned()
}

fn shift_formal_expr_binders(expr: &FormalExpr, delta: usize) -> FormalExpr {
    if delta == 0 {
        return expr.clone();
    }
    match expr {
        FormalExpr::Bool(b) => FormalExpr::Bool(*b),
        FormalExpr::Int(fi) => FormalExpr::Int(fi.clone()),
        FormalExpr::Str(s) => FormalExpr::Str(s.clone()),
        FormalExpr::Ident(n) => FormalExpr::Ident(shift_binder_ident(n, delta)),
        FormalExpr::EmptySeq => FormalExpr::EmptySeq,
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| shift_formal_expr_binders(x, delta))
                .collect(),
        ),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(shift_formal_expr_binders(expr, delta)),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(shift_formal_expr_binders(lhs, delta)),
            rhs: Box::new(shift_formal_expr_binders(rhs, delta)),
        },
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(shift_formal_expr_binders(expr, delta)),
            ty: ty.clone(),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(shift_formal_expr_binders(cond, delta)),
            then_br: Box::new(shift_formal_expr_binders(then_br, delta)),
            else_br: Box::new(shift_formal_expr_binders(else_br, delta)),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(shift_formal_expr_binders(base, delta)),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => {
            FormalExpr::Deref(Box::new(shift_formal_expr_binders(inner, delta)))
        }
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(shift_formal_expr_binders(base, delta)),
            index: Box::new(shift_formal_expr_binders(index, delta)),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(shift_formal_expr_binders(base, delta)),
            start: start
                .as_deref()
                .map(|s| Box::new(shift_formal_expr_binders(s, delta))),
            end: end
                .as_deref()
                .map(|e| Box::new(shift_formal_expr_binders(e, delta))),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| shift_formal_expr_binders(a, delta))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(shift_formal_expr_binders(receiver, delta)),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| shift_formal_expr_binders(a, delta))
                .collect(),
        },
        FormalExpr::Lambda { params, body } => FormalExpr::Lambda {
            params: params
                .iter()
                .map(|p| shift_binder_ident(p, delta))
                .collect(),
            body: Box::new(shift_formal_expr_binders(body, delta)),
        },
        FormalExpr::Old(inner) => {
            FormalExpr::Old(Box::new(shift_formal_expr_binders(inner, delta)))
        }
        FormalExpr::Final(inner) => {
            FormalExpr::Final(Box::new(shift_formal_expr_binders(inner, delta)))
        }
        FormalExpr::Contribution(inner) => {
            FormalExpr::Contribution(Box::new(shift_formal_expr_binders(inner, delta)))
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => FormalExpr::Quant {
            kind: *kind,
            var: shift_binder_ident(var, delta),
            ty: ty.clone(),
            body: Box::new(shift_formal_expr_binders(body, delta)),
        },
    }
}

fn formal_expr_node_count(expr: &FormalExpr) -> usize {
    match expr {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => 1,
        FormalExpr::ListLit(xs) => 1 + xs.iter().map(formal_expr_node_count).sum::<usize>(),
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Cast { expr, .. }
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Lambda { body: expr, .. }
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Quant { body: expr, .. } => 1 + formal_expr_node_count(expr),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => 1 + formal_expr_node_count(lhs) + formal_expr_node_count(rhs),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            1 + formal_expr_node_count(cond)
                + formal_expr_node_count(then_br)
                + formal_expr_node_count(else_br)
        }
        FormalExpr::Slice { base, start, end } => {
            1 + formal_expr_node_count(base)
                + start.as_deref().map_or(0, formal_expr_node_count)
                + end.as_deref().map_or(0, formal_expr_node_count)
        }
        FormalExpr::Call { args, .. } => 1 + args.iter().map(formal_expr_node_count).sum::<usize>(),
        FormalExpr::MethodCall { receiver, args, .. } => {
            1 + formal_expr_node_count(receiver)
                + args.iter().map(formal_expr_node_count).sum::<usize>()
        }
    }
}

fn canonicalize_ident(
    name: &str,
    param_map: &BTreeMap<String, String>,
    bound_map: &BTreeMap<String, String>,
    result_is_return_value: bool,
) -> String {
    if let Some(bound) = bound_map.get(name) {
        bound.clone()
    } else if name == "result" && result_is_return_value {
        name.to_owned()
    } else if let Some(param) = param_map.get(name) {
        param.clone()
    } else {
        escape_reserved_ident(name)
    }
}

fn canonicalize_formal_expr_inner(
    expr: &FormalExpr,
    ctx: &CanonCtx<'_>,
    bound_map: &BTreeMap<String, String>,
    binder_depth: usize,
    result_is_return_value: bool,
) -> FormalExpr {
    match expr {
        FormalExpr::Bool(b) => FormalExpr::Bool(*b),
        FormalExpr::Int(fi) => FormalExpr::Int(fi.clone()),
        FormalExpr::Str(s) => FormalExpr::Str(s.clone()),
        FormalExpr::Ident(name) => {
            if let Some(bound) = bound_map.get(name) {
                FormalExpr::Ident(bound.clone())
            } else {
                let let_env = if result_is_return_value {
                    ctx.let_env_post
                } else {
                    ctx.let_env_entry
                };
                if let Some(let_expr) = let_env.get(name) {
                    shift_formal_expr_binders(let_expr, binder_depth)
                } else {
                    FormalExpr::Ident(canonicalize_ident(
                        name,
                        ctx.param_map,
                        bound_map,
                        result_is_return_value,
                    ))
                }
            }
        }
        FormalExpr::EmptySeq => FormalExpr::EmptySeq,
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| {
                    canonicalize_formal_expr_inner(
                        x,
                        ctx,
                        bound_map,
                        binder_depth,
                        result_is_return_value,
                    )
                })
                .collect(),
        ),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(canonicalize_formal_expr_inner(
                expr,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(canonicalize_formal_expr_inner(
                lhs,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            rhs: Box::new(canonicalize_formal_expr_inner(
                rhs,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
        },
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(canonicalize_formal_expr_inner(
                expr,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            ty: ty.clone(),
        },
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => FormalExpr::If {
            cond: Box::new(canonicalize_formal_expr_inner(
                cond,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            then_br: Box::new(canonicalize_formal_expr_inner(
                then_br,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            else_br: Box::new(canonicalize_formal_expr_inner(
                else_br,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => FormalExpr::Deref(Box::new(canonicalize_formal_expr_inner(
            inner,
            ctx,
            bound_map,
            binder_depth,
            result_is_return_value,
        ))),
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            index: Box::new(canonicalize_formal_expr_inner(
                index,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            start: start.as_deref().map(|s| {
                Box::new(canonicalize_formal_expr_inner(
                    s,
                    ctx,
                    bound_map,
                    binder_depth,
                    result_is_return_value,
                ))
            }),
            end: end.as_deref().map(|e| {
                Box::new(canonicalize_formal_expr_inner(
                    e,
                    ctx,
                    bound_map,
                    binder_depth,
                    result_is_return_value,
                ))
            }),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| {
                    canonicalize_formal_expr_inner(
                        a,
                        ctx,
                        bound_map,
                        binder_depth,
                        result_is_return_value,
                    )
                })
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(canonicalize_formal_expr_inner(
                receiver,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| {
                    canonicalize_formal_expr_inner(
                        a,
                        ctx,
                        bound_map,
                        binder_depth,
                        result_is_return_value,
                    )
                })
                .collect(),
        },
        FormalExpr::Lambda { params, body } => {
            let mut inner_bound = bound_map.clone();
            let mut next_depth = binder_depth;
            let mut canon_params = Vec::with_capacity(params.len());
            for p in params {
                let canon_p = canonical_binder_name(next_depth);
                next_depth += 1;
                inner_bound.insert(p.clone(), canon_p.clone());
                canon_params.push(canon_p);
            }
            FormalExpr::Lambda {
                params: canon_params,
                body: Box::new(canonicalize_formal_expr_inner(
                    body,
                    ctx,
                    &inner_bound,
                    next_depth,
                    result_is_return_value,
                )),
            }
        }
        FormalExpr::Old(inner) => FormalExpr::Old(Box::new(canonicalize_formal_expr_inner(
            inner,
            ctx,
            bound_map,
            binder_depth,
            false,
        ))),
        FormalExpr::Final(inner) => FormalExpr::Final(Box::new(canonicalize_formal_expr_inner(
            inner,
            ctx,
            bound_map,
            binder_depth,
            result_is_return_value,
        ))),
        FormalExpr::Contribution(inner) => {
            FormalExpr::Contribution(Box::new(canonicalize_formal_expr_inner(
                inner,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            )))
        }
        FormalExpr::Quant {
            kind,
            var,
            ty,
            body,
        } => {
            let canon_var = canonical_binder_name(binder_depth);
            let mut inner_bound = bound_map.clone();
            inner_bound.insert(var.clone(), canon_var.clone());
            FormalExpr::Quant {
                kind: *kind,
                var: canon_var,
                ty: ty.clone(),
                body: Box::new(canonicalize_formal_expr_inner(
                    body,
                    ctx,
                    &inner_bound,
                    binder_depth + 1,
                    result_is_return_value,
                )),
            }
        }
    }
}

fn build_spec_let_envs(
    spec_lets: &[(String, FormalExpr)],
    param_map: &BTreeMap<String, String>,
) -> SpecLetEnvs {
    const MAX_INLINE_LET_NODES: usize = 256;
    let mut entry_env: BTreeMap<String, FormalExpr> = BTreeMap::new();
    let mut post_env: BTreeMap<String, FormalExpr> = BTreeMap::new();
    let mut canon_entry = Vec::with_capacity(spec_lets.len());
    let mut canon_post = Vec::with_capacity(spec_lets.len());
    let empty_bound = BTreeMap::new();

    for (idx, (name, value)) in spec_lets.iter().enumerate() {
        let ctx = CanonCtx {
            param_map,
            let_env_entry: &entry_env,
            let_env_post: &post_env,
        };
        let ce = canonicalize_formal_expr_inner(value, &ctx, &empty_bound, 0, false);
        let cp = canonicalize_formal_expr_inner(value, &ctx, &empty_bound, 0, true);
        let inline_e = if formal_expr_node_count(&ce) <= MAX_INLINE_LET_NODES {
            ce.clone()
        } else {
            FormalExpr::Ident(format!("__zil_let_{idx}"))
        };
        let inline_p = if formal_expr_node_count(&cp) <= MAX_INLINE_LET_NODES {
            cp.clone()
        } else {
            FormalExpr::Ident(format!("__zil_let_{idx}"))
        };
        canon_entry.push(ce);
        canon_post.push(cp);
        entry_env.insert(name.clone(), inline_e);
        post_env.insert(name.clone(), inline_p);
    }

    SpecLetEnvs {
        entry_env,
        post_env,
        canon_entry,
        canon_post,
    }
}

/// Capture-avoiding canonicalization of `expr` using three pairwise-disjoint namespaces:
/// - Local binders (`Quant`, `Lambda`, `AfterClause`): `__zil_qb_{d}` (De Bruijn depth `d`,
///   checked FIRST so even a quantifier binder named `result` shadows the implicit return value)
/// - Implicit return value `result` (ONLY when `result_is_return_value == true` and outside `old(...)`)
/// - Function parameters (`param_map`, INCLUDING parameters named `result`!): `__zil_fp_{i}`
/// - Free user identifiers starting with `__zil_`: escaped to `__zil_u_{name}`
///
/// NEVER renames field names (`Field.name`), method names (`MethodCall.method`), or function
/// callee names (`Call.callee`).
pub fn canonicalize_formal_expr_with_result_mode(
    expr: &FormalExpr,
    param_map: &BTreeMap<String, String>,
    result_is_return_value: bool,
) -> FormalExpr {
    let empty_lets = BTreeMap::new();
    let ctx = CanonCtx {
        param_map,
        let_env_entry: &empty_lets,
        let_env_post: &empty_lets,
    };
    canonicalize_formal_expr_inner(expr, &ctx, &BTreeMap::new(), 0, result_is_return_value)
}

/// Capture-avoiding canonicalization of a postcondition expression (`result_is_return_value = true`,
/// automatically flipping to `false` inside `old(...)` and shadowed by any lexical binder named
/// `result`).
pub fn canonicalize_formal_expr_params(
    expr: &FormalExpr,
    param_map: &BTreeMap<String, String>,
) -> FormalExpr {
    canonicalize_formal_expr_with_result_mode(expr, param_map, true)
}

fn canonicalize_ghost_stmt_inner(
    st: &GhostStmt,
    ctx: &CanonCtx<'_>,
    bound_map: &BTreeMap<String, String>,
    binder_depth: usize,
    result_is_return_value: bool,
) -> GhostStmt {
    match st {
        GhostStmt::Assign { target, value } => GhostStmt::Assign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(
                value,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            ),
        },
        GhostStmt::OrAssign { target, value } => GhostStmt::OrAssign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(
                value,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            ),
        },
        GhostStmt::AddAssign { target, value } => GhostStmt::AddAssign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(
                value,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            ),
        },
        GhostStmt::Assert(e) => GhostStmt::Assert(canonicalize_formal_expr_inner(
            e,
            ctx,
            bound_map,
            binder_depth,
            result_is_return_value,
        )),
        GhostStmt::Consume(e) => GhostStmt::Consume(canonicalize_formal_expr_inner(
            e,
            ctx,
            bound_map,
            binder_depth,
            result_is_return_value,
        )),
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => GhostStmt::If {
            cond: canonicalize_formal_expr_inner(
                cond,
                ctx,
                bound_map,
                binder_depth,
                result_is_return_value,
            ),
            then_stmts: then_stmts
                .iter()
                .map(|s| {
                    canonicalize_ghost_stmt_inner(
                        s,
                        ctx,
                        bound_map,
                        binder_depth,
                        result_is_return_value,
                    )
                })
                .collect(),
            else_stmts: else_stmts
                .iter()
                .map(|s| {
                    canonicalize_ghost_stmt_inner(
                        s,
                        ctx,
                        bound_map,
                        binder_depth,
                        result_is_return_value,
                    )
                })
                .collect(),
        },
    }
}

fn canonicalize_ghost_stmt_with_ctx(st: &GhostStmt, ctx: &CanonCtx<'_>) -> GhostStmt {
    canonicalize_ghost_stmt_inner(st, ctx, &BTreeMap::new(), 0, false)
}

fn canonicalize_after_clause_with_ctx(ac: &AfterClause, ctx: &CanonCtx<'_>) -> AfterClause {
    let empty_bound = BTreeMap::new();
    let callee = canonicalize_ident(&ac.callee, ctx.param_map, &empty_bound, false);
    let mut inner_bound = BTreeMap::new();
    let mut next_depth = 0usize;
    let mut canon_args = Vec::with_capacity(ac.args.len());
    for a in &ac.args {
        if a == "_" {
            canon_args.push(a.clone());
        } else {
            let canon_a = canonical_binder_name(next_depth);
            next_depth += 1;
            inner_bound.insert(a.clone(), canon_a.clone());
            canon_args.push(canon_a);
        }
    }
    let canon_ret = ac.ret.as_ref().map(|r| {
        if r == "_" {
            r.clone()
        } else {
            let canon_r = canonical_binder_name(next_depth);
            next_depth += 1;
            inner_bound.insert(r.clone(), canon_r.clone());
            canon_r
        }
    });
    AfterClause {
        phase: ac.phase,
        callee,
        args: canon_args,
        ret: canon_ret,
        stmts: ac
            .stmts
            .iter()
            .map(|s| canonicalize_ghost_stmt_inner(s, ctx, &inner_bound, next_depth, false))
            .collect(),
    }
}

fn canonicalize_formal_clause_with_ctx(cl: &FormalClause, ctx: &CanonCtx<'_>) -> FormalClause {
    let empty_bound = BTreeMap::new();
    match cl {
        FormalClause::Requires(e) => FormalClause::Requires(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            false,
        )),
        FormalClause::Ensures(e) => FormalClause::Ensures(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            true,
        )),
        FormalClause::EnsuresCancel(e) => FormalClause::EnsuresCancel(
            canonicalize_formal_expr_inner(e, ctx, &empty_bound, 0, true),
        ),
        FormalClause::Invariant(e) => FormalClause::Invariant(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            false,
        )),
        FormalClause::Decreases(e) => FormalClause::Decreases(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            false,
        )),
        FormalClause::Terminates => FormalClause::Terminates,
        FormalClause::Modifies(e) => FormalClause::Modifies(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            false,
        )),
        FormalClause::NoTrap => FormalClause::NoTrap,
        FormalClause::NoAlloc => FormalClause::NoAlloc,
        FormalClause::NoOom => FormalClause::NoOom,
        FormalClause::Stable(e) => FormalClause::Stable(canonicalize_formal_expr_inner(
            e,
            ctx,
            &empty_bound,
            0,
            false,
        )),
        FormalClause::Reason(r) => FormalClause::Reason(r.clone()),
        FormalClause::GhostLet { name, value } => FormalClause::GhostLet {
            name: name.clone(),
            value: canonicalize_formal_expr_inner(value, ctx, &empty_bound, 0, false),
        },
        FormalClause::GhostVar { name, value } => FormalClause::GhostVar {
            name: name.clone(),
            value: canonicalize_formal_expr_inner(value, ctx, &empty_bound, 0, false),
        },
        FormalClause::After(ac) => FormalClause::After(canonicalize_after_clause_with_ctx(ac, ctx)),
        FormalClause::Satisfies {
            target,
            protocol,
            args,
        } => FormalClause::Satisfies {
            target: canonicalize_ident(target, ctx.param_map, &empty_bound, false),
            protocol: protocol.clone(),
            args: args
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        canonicalize_formal_expr_inner(v, ctx, &empty_bound, 0, false),
                    )
                })
                .collect(),
        },
        FormalClause::ProofBlock(steps) => FormalClause::ProofBlock(steps.clone()),
    }
}

fn canonicalize_spec_clauses_with_lets(
    clauses: &[FormalClause],
    param_map: &BTreeMap<String, String>,
) -> Vec<FormalClause> {
    let spec_lets: Vec<(String, FormalExpr)> = clauses
        .iter()
        .filter_map(|cl| match cl {
            FormalClause::GhostLet { name, value } => Some((name.clone(), value.clone())),
            _ => None,
        })
        .collect();
    let let_envs = build_spec_let_envs(&spec_lets, param_map);
    let ctx = CanonCtx {
        param_map,
        let_env_entry: &let_envs.entry_env,
        let_env_post: &let_envs.post_env,
    };
    let mut let_idx = 0usize;
    clauses
        .iter()
        .map(|cl| match cl {
            FormalClause::GhostLet { .. } => {
                let canon_val = let_envs.canon_entry[let_idx].clone();
                let name = format!("__zil_let_{let_idx}");
                let_idx += 1;
                FormalClause::GhostLet {
                    name,
                    value: canon_val,
                }
            }
            other => canonicalize_formal_clause_with_ctx(other, &ctx),
        })
        .collect()
}

fn build_decl_param_map(params: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (idx, (name, _)) in params.iter().enumerate() {
        if !name.is_empty() {
            map.insert(name.clone(), canonical_param_name(idx));
        }
    }
    map
}

fn format_spec_bindings_suffix(
    canon_lets: &[FormalExpr],
    canon_vars: &[(String, FormalExpr)],
) -> String {
    if canon_lets.is_empty() && canon_vars.is_empty() {
        return String::new();
    }
    let lets: Vec<String> = canon_lets
        .iter()
        .enumerate()
        .map(|(i, e)| format!("let#{i}={}", format_formal_expr(e)))
        .collect();
    let vars: Vec<String> = canon_vars
        .iter()
        .map(|(n, e)| format!("var:{n}={}", format_formal_expr(e)))
        .collect();
    format!("|lets=[{}]|vars=[{}]", lets.join(";"), vars.join(";"))
}

fn canonical_precondition_fp_with_bindings(
    requires: &[FormalExpr],
    stables: &[FormalExpr],
    modifies: &[FormalExpr],
    canon_lets: &[FormalExpr],
    canon_vars: &[(String, FormalExpr)],
) -> String {
    let mut req_strs: Vec<String> = requires.iter().map(format_formal_expr).collect();
    req_strs.sort();
    let mut stable_strs: Vec<String> = stables.iter().map(format_formal_expr).collect();
    stable_strs.sort();
    let mut mod_strs: Vec<String> = modifies.iter().map(format_formal_expr).collect();
    mod_strs.sort();

    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.pre.v3");
    b.update(&(req_strs.len() as u64).to_le_bytes());
    for r in &req_strs {
        fp_len_str(&mut b, r);
    }
    b.update(&(stable_strs.len() as u64).to_le_bytes());
    for s in &stable_strs {
        fp_len_str(&mut b, s);
    }
    b.update(&(mod_strs.len() as u64).to_le_bytes());
    for m in &mod_strs {
        fp_len_str(&mut b, m);
    }
    b.update(&(canon_lets.len() as u64).to_le_bytes());
    for (idx, e) in canon_lets.iter().enumerate() {
        fp_len_str(&mut b, &format!("let#{idx}={}", format_formal_expr(e)));
    }
    b.update(&(canon_vars.len() as u64).to_le_bytes());
    for (name, e) in canon_vars {
        fp_len_str(&mut b, &format!("var:{name}={}", format_formal_expr(e)));
    }
    b.digest().to_hex()
}

fn canonical_precondition_fp(
    requires: &[FormalExpr],
    stables: &[FormalExpr],
    modifies: &[FormalExpr],
) -> String {
    canonical_precondition_fp_with_bindings(requires, stables, modifies, &[], &[])
}

fn canonical_proposition_fp(kind: &str, payload: &str) -> String {
    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.prop.v1");
    fp_len_str(&mut b, kind);
    fp_len_str(&mut b, payload);
    b.digest().to_hex()
}

fn lookup_target_visibility(
    spec: &SpecModule,
    target: &str,
    spec_target_segs: Option<&[String]>,
) -> Option<bool> {
    if let Some(&vis) = spec.item_visibility.get(target) {
        return Some(vis);
    }
    if let Some(segs) = spec_target_segs
        && let Some(mod_prefix) = spec.spec_unqualified_module.get(segs)
        && let Some(short) = segs.last()
    {
        let prefix_dot = format!("{}.", mod_prefix.join("."));
        let mut matched: Option<bool> = None;
        let mut count = 0usize;
        for (k, &v) in &spec.item_visibility {
            if k.starts_with(&prefix_dot) && k.rsplit('.').next() == Some(short.as_str()) {
                matched = Some(v);
                count += 1;
            }
        }
        if count == 1 {
            return matched;
        }
    }
    if !target.contains('.') {
        let mut matched: Option<bool> = None;
        let mut count = 0usize;
        for (k, &v) in &spec.item_visibility {
            if k.rsplit('.').next() == Some(target) {
                matched = Some(v);
                count += 1;
            }
        }
        if count == 1 {
            return matched;
        }
    }
    None
}

/// Collects authoritative AST-bound [`ObligationSpecMeta`] for every root obligation declared
/// in `spec`, using the exact same obligation keys as [`preregister_spec_obligations`] plus
/// independent `#model` release contracts (`model::*`, `model::trait::*`, `model::impl::*`).
pub fn collect_obligation_spec_meta(spec: &SpecModule) -> BTreeMap<String, ObligationSpecMeta> {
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

    fn build_model_spec_meta(
        id: String,
        target: String,
        md: &ModelFnDecl,
        is_public: bool,
        target_is_public: bool,
        empty_pre_fp: &str,
        model_domain_fp: &str,
    ) -> ObligationSpecMeta {
        let pmap = build_decl_param_map(&md.params);
        let params_str: Vec<String> = md
            .params
            .iter()
            .enumerate()
            .map(|(idx, (_, t))| format!("{}:{t}", canonical_param_name(idx)))
            .collect();
        let canon_body = md
            .body
            .as_ref()
            .map(|e| canonicalize_formal_expr_with_result_mode(e, &pmap, false));
        let body_str = canon_body
            .as_ref()
            .map(format_formal_expr)
            .unwrap_or_default();
        let payload = format!(
            "generics=[{}]|params=[{}]|ret={}|body={body_str}",
            md.generics.join(","),
            params_str.join(","),
            md.return_ty.as_deref().unwrap_or("")
        );
        let sig_payload = format!(
            "model::{target}<{}>({})->{}",
            md.generics.join(","),
            params_str.join(","),
            md.return_ty.as_deref().unwrap_or("")
        );
        let quant_slice: Vec<FormalExpr> = canon_body.into_iter().collect();
        let quantifier_shape_fp = compute_quantifier_shape_fp(&[], &quant_slice);
        ObligationSpecMeta {
            obligation_id: id,
            target,
            block_id: None,
            is_public,
            target_is_public: Some(target_is_public),
            proposition_fp: canonical_proposition_fp("model", &payload),
            precondition_fp: empty_pre_fp.to_owned(),
            requires: Vec::new(),
            ensures: Vec::new(),
            stables: Vec::new(),
            modifies: Vec::new(),
            has_no_trap: false,
            clause_kind: "model".to_owned(),
            signature_fp: canonical_proposition_fp("sig", &sig_payload),
            model_domain_fp: model_domain_fp.to_owned(),
            quantifier_shape_fp,
            supports_auto_compat: false,
            clause_payload: None,
            spec_lets: Vec::new(),
            spec_vars: Vec::new(),
        }
    }

    // Per-obligation exact transitive semantic dependency closure is populated by
    // `attach_ir_signatures_and_deps` (never a coarse whole-module model hash).
    let model_domain_fp = String::new();
    let empty_pre_fp = canonical_precondition_fp(&[], &[], &[]);
    let empty_pmap = BTreeMap::new();
    let mut out = BTreeMap::new();

    for md in &spec.models {
        let id = format!("model::{}", md.name);
        out.insert(
            id.clone(),
            build_model_spec_meta(
                id,
                md.name.clone(),
                md,
                md.is_public,
                md.is_public,
                &empty_pre_fp,
                &model_domain_fp,
            ),
        );
    }

    for tc in &spec.trait_contracts {
        let trait_pub = lookup_target_visibility(spec, &tc.trait_name, None).unwrap_or(false);
        for md in &tc.models {
            let id = format!("model::trait::{}::{}", tc.trait_name, md.name);
            let target = format!("{}::{}", tc.trait_name, md.name);
            let eff_pub = md.is_public || trait_pub;
            out.insert(
                id.clone(),
                build_model_spec_meta(
                    id,
                    target,
                    md,
                    eff_pub,
                    eff_pub,
                    &empty_pre_fp,
                    &model_domain_fp,
                ),
            );
        }
    }

    for ib in &spec.impl_bindings {
        let trait_pub = lookup_target_visibility(spec, &ib.trait_name, None).unwrap_or(false);
        let type_pub = lookup_target_visibility(spec, &ib.target_type, None).unwrap_or(false);
        for md in &ib.models {
            let id = format!(
                "model::impl::{}::{}::{}",
                ib.trait_name, ib.target_type, md.name
            );
            let target = format!("{}::{}::{}", ib.trait_name, ib.target_type, md.name);
            let eff_pub = md.is_public || (trait_pub && type_pub);
            out.insert(
                id.clone(),
                build_model_spec_meta(
                    id,
                    target,
                    md,
                    eff_pub,
                    eff_pub,
                    &empty_pre_fp,
                    &model_domain_fp,
                ),
            );
        }
    }

    for l in &spec.lemmas {
        let id = format!("lemma::{}", l.name);
        let pmap = build_decl_param_map(&l.params);
        let lemma_has_ret = l.return_ty.is_some();
        let params_str: Vec<String> = l
            .params
            .iter()
            .enumerate()
            .map(|(idx, (_, t))| format!("{}:{t}", canonical_param_name(idx)))
            .collect();
        let canon_requires: Vec<FormalExpr> = l
            .requires
            .iter()
            .map(|e| canonicalize_formal_expr_with_result_mode(e, &pmap, false))
            .collect();
        let canon_ensures: Vec<FormalExpr> = l
            .ensures
            .iter()
            .map(|e| canonicalize_formal_expr_with_result_mode(e, &pmap, lemma_has_ret))
            .collect();
        let ens_strs: Vec<String> = canon_ensures.iter().map(format_formal_expr).collect();
        let dec_str = l
            .decreases
            .as_ref()
            .map(|e| {
                format_formal_expr(&canonicalize_formal_expr_with_result_mode(e, &pmap, false))
            })
            .unwrap_or_default();
        let body_str = l
            .body_expr
            .as_ref()
            .map(|e| {
                format_formal_expr(&canonicalize_formal_expr_with_result_mode(e, &pmap, false))
            })
            .unwrap_or_default();
        let payload = format!(
            "params=[{}]|ret={}|dec={dec_str}|ens=[{}]|body={body_str}",
            params_str.join(","),
            l.return_ty.as_deref().unwrap_or(""),
            ens_strs.join(";")
        );
        let sig_payload = format!(
            "lemma::{}({})->{}",
            l.name,
            params_str.join(","),
            l.return_ty.as_deref().unwrap_or("")
        );
        let proposition_fp = canonical_proposition_fp("lemma", &payload);
        let precondition_fp = canonical_precondition_fp(&canon_requires, &[], &[]);
        let quantifier_shape_fp = compute_quantifier_shape_fp(&canon_requires, &canon_ensures);
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: l.name.clone(),
                block_id: None,
                is_public: l.is_public,
                target_is_public: Some(l.is_public),
                proposition_fp,
                precondition_fp,
                requires: canon_requires,
                ensures: canon_ensures,
                stables: Vec::new(),
                modifies: Vec::new(),
                has_no_trap: false,
                clause_kind: "lemma".to_owned(),
                signature_fp: canonical_proposition_fp("sig", &sig_payload),
                model_domain_fp: model_domain_fp.clone(),
                quantifier_shape_fp,
                supports_auto_compat: l.decreases.is_none() && l.body_expr.is_none(),
                clause_payload: None,
                spec_lets: Vec::new(),
                spec_vars: Vec::new(),
            },
        );
    }

    for law in &spec.laws {
        let id = format!("lemma::law::{}", law.name);
        let pmap = build_decl_param_map(&law.params);
        let params_str: Vec<String> = law
            .params
            .iter()
            .enumerate()
            .map(|(idx, (_, t))| format!("{}:{t}", canonical_param_name(idx)))
            .collect();
        let canon_prop = canonicalize_formal_expr_with_result_mode(&law.prop, &pmap, false);
        let payload = format!(
            "params=[{}]|prop={}",
            params_str.join(","),
            format_formal_expr(&canon_prop)
        );
        let proposition_fp = canonical_proposition_fp("law", &payload);
        let ensures = vec![canon_prop];
        let quantifier_shape_fp = compute_quantifier_shape_fp(&[], &ensures);
        let owned_by_pub_trait = spec.trait_contracts.iter().any(|tc| {
            lookup_target_visibility(spec, &tc.trait_name, None) == Some(true)
                && tc.laws.iter().any(|tlw| {
                    tlw.name == law.name
                        || law
                            .name
                            .rsplit('.')
                            .next()
                            .is_some_and(|short| short == tlw.name)
                })
        });
        let eff_pub = law.is_public || owned_by_pub_trait;
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: law.name.clone(),
                block_id: None,
                is_public: eff_pub,
                target_is_public: Some(eff_pub),
                proposition_fp,
                precondition_fp: empty_pre_fp.clone(),
                requires: Vec::new(),
                ensures,
                stables: Vec::new(),
                modifies: Vec::new(),
                has_no_trap: false,
                clause_kind: "law".to_owned(),
                signature_fp: canonical_proposition_fp(
                    "sig",
                    &format!("law::{}({})", law.name, params_str.join(",")),
                ),
                model_domain_fp: model_domain_fp.clone(),
                quantifier_shape_fp,
                supports_auto_compat: false,
                clause_payload: None,
                spec_lets: Vec::new(),
                spec_vars: Vec::new(),
            },
        );
    }

    for p in &spec.protocols {
        let id = format!("protocol::{}", p.name);
        let pmap = build_decl_param_map(&p.params);
        let params_str: Vec<String> = p
            .params
            .iter()
            .enumerate()
            .map(|(idx, (_, t))| format!("{}:{t}", canonical_param_name(idx)))
            .collect();
        let canon_clauses = canonicalize_spec_clauses_with_lets(&p.clauses, &pmap);
        let clauses_str: Vec<String> = canon_clauses.iter().map(format_clause_canonical).collect();
        let payload = format!(
            "params=[{}]|clauses=[{}]",
            params_str.join(","),
            clauses_str.join(";")
        );
        let mut reqs = Vec::new();
        let mut stables = Vec::new();
        for cl in &canon_clauses {
            match cl {
                FormalClause::Requires(e) => reqs.push(e.clone()),
                FormalClause::Stable(e) => stables.push(e.clone()),
                _ => {}
            }
        }
        let precondition_fp = canonical_precondition_fp(&reqs, &stables, &[]);
        let quantifier_shape_fp = compute_quantifier_shape_fp(&reqs, &[]);
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: p.name.clone(),
                block_id: None,
                is_public: p.is_public,
                target_is_public: Some(p.is_public),
                proposition_fp: canonical_proposition_fp("protocol", &payload),
                precondition_fp,
                requires: reqs,
                ensures: Vec::new(),
                stables,
                modifies: Vec::new(),
                has_no_trap: false,
                clause_kind: "protocol".to_owned(),
                signature_fp: canonical_proposition_fp(
                    "sig",
                    &format!("protocol::{}({})", p.name, params_str.join(",")),
                ),
                model_domain_fp: model_domain_fp.clone(),
                quantifier_shape_fp,
                supports_auto_compat: false,
                clause_payload: None,
                spec_lets: Vec::new(),
                spec_vars: Vec::new(),
            },
        );
    }

    for inv in &spec.invs {
        let target = inv.target.join(".");
        let id = format!("inv::{target}");
        let clauses_str: Vec<String> =
            canonicalize_spec_clauses_with_lets(&inv.clauses, &empty_pmap)
                .iter()
                .map(format_clause_canonical)
                .collect();
        let quantifier_shape_fp = compute_quantifier_shape_fp(&[], &[]);
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: target.clone(),
                block_id: None,
                is_public: inv.is_public,
                target_is_public: lookup_target_visibility(spec, &target, None),
                proposition_fp: canonical_proposition_fp("inv", &clauses_str.join(";")),
                precondition_fp: empty_pre_fp.clone(),
                requires: Vec::new(),
                ensures: Vec::new(),
                stables: Vec::new(),
                modifies: Vec::new(),
                has_no_trap: false,
                clause_kind: "inv".to_owned(),
                signature_fp: canonical_proposition_fp("sig", &format!("inv::{target}")),
                model_domain_fp: model_domain_fp.clone(),
                quantifier_shape_fp,
                supports_auto_compat: false,
                clause_payload: None,
                spec_lets: Vec::new(),
                spec_vars: Vec::new(),
            },
        );
    }

    for (idx, pf) in spec.proofs.iter().enumerate() {
        let target = pf.target.join(".");
        let id = format!("proof::{target}::{idx}");
        let clauses_str: Vec<String> =
            canonicalize_spec_clauses_with_lets(&pf.clauses, &empty_pmap)
                .iter()
                .map(format_clause_canonical)
                .collect();
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: target.clone(),
                block_id: None,
                is_public: false,
                target_is_public: lookup_target_visibility(spec, &target, None),
                proposition_fp: canonical_proposition_fp(
                    "proof",
                    &format!("clauses=[{}]|steps={:?}", clauses_str.join(";"), pf.steps),
                ),
                precondition_fp: empty_pre_fp.clone(),
                requires: Vec::new(),
                ensures: Vec::new(),
                stables: Vec::new(),
                modifies: Vec::new(),
                has_no_trap: false,
                clause_kind: "proof".to_owned(),
                signature_fp: canonical_proposition_fp("sig", &format!("proof::{target}")),
                model_domain_fp: model_domain_fp.clone(),
                quantifier_shape_fp: compute_quantifier_shape_fp(&[], &[]),
                supports_auto_compat: false,
                clause_payload: None,
                spec_lets: Vec::new(),
                spec_vars: Vec::new(),
            },
        );
    }

    for ib in &spec.impl_bindings {
        if let Some(tc) = spec
            .trait_contracts
            .iter()
            .find(|t| t.trait_name == ib.trait_name)
        {
            let id = format!("trait_impl::{}::{}", ib.trait_name, ib.target_type);
            let spec_strs: Vec<String> = tc
                .method_specs
                .iter()
                .map(|sp| {
                    let cls: Vec<String> =
                        canonicalize_spec_clauses_with_lets(&sp.clauses, &empty_pmap)
                            .iter()
                            .map(format_clause_canonical)
                            .collect();
                    format!("{}[{}]", sp.target.join("."), cls.join(";"))
                })
                .collect();
            let law_strs: Vec<String> = tc
                .laws
                .iter()
                .map(|lw| {
                    let lpmap = build_decl_param_map(&lw.params);
                    let cprop = canonicalize_formal_expr_with_result_mode(&lw.prop, &lpmap, false);
                    format!("{}:{}", lw.name, format_formal_expr(&cprop))
                })
                .collect();
            let payload = format!(
                "trait={}|type={}|specs=[{}]|laws=[{}]",
                ib.trait_name,
                ib.target_type,
                spec_strs.join(";"),
                law_strs.join(";")
            );
            out.insert(
                id.clone(),
                ObligationSpecMeta {
                    obligation_id: id,
                    target: ib.trait_name.clone(),
                    block_id: None,
                    is_public: false,
                    target_is_public: lookup_target_visibility(spec, &ib.trait_name, None),
                    proposition_fp: canonical_proposition_fp("trait_impl", &payload),
                    precondition_fp: empty_pre_fp.clone(),
                    requires: Vec::new(),
                    ensures: Vec::new(),
                    stables: Vec::new(),
                    modifies: Vec::new(),
                    has_no_trap: false,
                    clause_kind: "trait_impl".to_owned(),
                    signature_fp: canonical_proposition_fp(
                        "sig",
                        &format!("trait_impl::{}::{}", ib.trait_name, ib.target_type),
                    ),
                    model_domain_fp: model_domain_fp.clone(),
                    quantifier_shape_fp: compute_quantifier_shape_fp(&[], &[]),
                    supports_auto_compat: false,
                    clause_payload: None,
                    spec_lets: Vec::new(),
                    spec_vars: Vec::new(),
                },
            );
        }
    }

    for sp in &spec.specs {
        let target = sp.target.join(".");
        let target_is_public = lookup_target_visibility(spec, &target, Some(&sp.target));
        let mut requires = Vec::new();
        let mut stables = Vec::new();
        let mut modifies = Vec::new();
        let mut spec_lets = Vec::new();
        let mut spec_vars = Vec::new();
        let mut block_has_no_trap = false;
        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => requires.push(e.clone()),
                FormalClause::Stable(e) => stables.push(e.clone()),
                FormalClause::Modifies(e) => modifies.push(e.clone()),
                FormalClause::GhostLet { name, value } => {
                    spec_lets.push((name.clone(), value.clone()));
                }
                FormalClause::GhostVar { name, value } => {
                    spec_vars.push((name.clone(), value.clone()));
                }
                FormalClause::NoTrap => block_has_no_trap = true,
                _ => {}
            }
        }
        let init_let_envs = build_spec_let_envs(&spec_lets, &empty_pmap);
        let precondition_fp = canonical_precondition_fp_with_bindings(
            &requires,
            &stables,
            &modifies,
            &init_let_envs.canon_entry,
            &spec_vars,
        );

        if spec.extern_fns.contains(&target) {
            let id = format!("ffi_assumption::{target}");
            let mut pmap = BTreeMap::new();
            if let Some(eparams) = spec.extern_fn_params.get(&target) {
                for (idx, pname) in eparams.iter().enumerate() {
                    if !pname.is_empty() {
                        pmap.insert(pname.clone(), canonical_param_name(idx));
                    }
                }
            }
            let let_envs = build_spec_let_envs(&spec_lets, &pmap);
            let ctx = CanonCtx {
                param_map: &pmap,
                let_env_entry: &let_envs.entry_env,
                let_env_post: &let_envs.post_env,
            };
            let empty_bound = BTreeMap::new();
            let canon_requires: Vec<FormalExpr> = requires
                .iter()
                .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
                .collect();
            let canon_stables: Vec<FormalExpr> = stables
                .iter()
                .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
                .collect();
            let canon_modifies: Vec<FormalExpr> = modifies
                .iter()
                .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
                .collect();
            let canon_vars: Vec<(String, FormalExpr)> = spec_vars
                .iter()
                .map(|(n, v)| {
                    (
                        n.clone(),
                        canonicalize_formal_expr_inner(v, &ctx, &empty_bound, 0, false),
                    )
                })
                .collect();
            let cls: Vec<String> = canonicalize_spec_clauses_with_lets(&sp.clauses, &pmap)
                .iter()
                .map(format_clause_canonical)
                .collect();
            out.insert(
                id.clone(),
                ObligationSpecMeta {
                    obligation_id: id,
                    target: target.clone(),
                    block_id: Some(sp.block_id),
                    is_public: sp.is_public,
                    target_is_public,
                    proposition_fp: canonical_proposition_fp("ffi_assumption", &cls.join(";")),
                    precondition_fp: canonical_precondition_fp_with_bindings(
                        &canon_requires,
                        &canon_stables,
                        &canon_modifies,
                        &let_envs.canon_entry,
                        &canon_vars,
                    ),
                    requires: canon_requires,
                    ensures: Vec::new(),
                    stables: canon_stables,
                    modifies: canon_modifies,
                    has_no_trap: block_has_no_trap,
                    clause_kind: "ffi_assumption".to_owned(),
                    signature_fp: canonical_proposition_fp(
                        "sig",
                        &format!("ffi_assumption::{target}"),
                    ),
                    model_domain_fp: model_domain_fp.clone(),
                    quantifier_shape_fp: compute_quantifier_shape_fp(&[], &[]),
                    supports_auto_compat: false,
                    clause_payload: None,
                    spec_lets: spec_lets
                        .iter()
                        .zip(let_envs.canon_entry)
                        .map(|((n, _), e)| (n.clone(), e))
                        .collect(),
                    spec_vars: canon_vars,
                },
            );
            continue;
        }

        let has_ghost_vars = !spec_vars.is_empty();
        let mut push_clause =
            |id: String,
             clause_kind: &str,
             prop_payload: &str,
             clause_ensures: Vec<FormalExpr>,
             has_no_trap: bool,
             supports_auto_compat: bool,
             clause_payload: Option<ClauseAstPayload>| {
                let proposition_fp = canonical_proposition_fp(clause_kind, prop_payload);
                let quantifier_shape_fp = compute_quantifier_shape_fp(&requires, &clause_ensures);
                let signature_fp = format!("{clause_kind}::{target}");
                out.insert(
                    id.clone(),
                    ObligationSpecMeta {
                        obligation_id: id,
                        target: target.clone(),
                        block_id: Some(sp.block_id),
                        is_public: sp.is_public,
                        target_is_public,
                        proposition_fp,
                        precondition_fp: precondition_fp.clone(),
                        requires: requires.clone(),
                        ensures: clause_ensures,
                        stables: stables.clone(),
                        modifies: modifies.clone(),
                        has_no_trap,
                        clause_kind: clause_kind.to_owned(),
                        signature_fp,
                        model_domain_fp: model_domain_fp.clone(),
                        quantifier_shape_fp,
                        supports_auto_compat: supports_auto_compat && !has_ghost_vars,
                        clause_payload,
                        spec_lets: spec_lets.clone(),
                        spec_vars: spec_vars.clone(),
                    },
                );
            };

        let mut ens_idx = 0usize;
        let mut cancel_idx = 0usize;
        let mut after_idx = 0usize;
        let mut dec_idx = 0usize;
        let mut mod_idx = 0usize;
        for cl in &sp.clauses {
            match cl {
                FormalClause::NoTrap => {
                    push_clause(
                        spec_clause_key(spec, sp, "no_trap"),
                        "spec_clause::no_trap",
                        "no_trap",
                        Vec::new(),
                        true,
                        true,
                        None,
                    );
                }
                FormalClause::NoAlloc => {
                    push_clause(
                        spec_clause_key(spec, sp, "no_alloc"),
                        "spec_clause::no_alloc",
                        "no_alloc",
                        Vec::new(),
                        block_has_no_trap,
                        true,
                        None,
                    );
                }
                FormalClause::NoOom => {
                    push_clause(
                        spec_clause_key(spec, sp, "no_oom"),
                        "spec_clause::no_oom",
                        "no_oom",
                        Vec::new(),
                        block_has_no_trap,
                        true,
                        None,
                    );
                }
                FormalClause::Ensures(expr) => {
                    let formatted = format_formal_expr(expr);
                    push_clause(
                        spec_clause_key(spec, sp, &format!("ensures_{ens_idx}")),
                        "spec_clause::ensures",
                        &formatted,
                        vec![expr.clone()],
                        block_has_no_trap,
                        true,
                        None,
                    );
                    ens_idx += 1;
                }
                FormalClause::EnsuresCancel(expr) => {
                    let formatted = format_formal_expr(expr);
                    push_clause(
                        spec_clause_key(spec, sp, &format!("ensures_cancel_{cancel_idx}")),
                        "spec_clause::ensures_cancel",
                        &formatted,
                        vec![expr.clone()],
                        block_has_no_trap,
                        true,
                        None,
                    );
                    cancel_idx += 1;
                }
                FormalClause::Satisfies {
                    target: cb,
                    protocol,
                    args,
                } => {
                    let a: Vec<String> = args
                        .iter()
                        .map(|(k, v)| format!("{k}={}", format_formal_expr(v)))
                        .collect();
                    push_clause(
                        spec_clause_key(spec, sp, &format!("satisfies_{cb}_{protocol}")),
                        "spec_clause::satisfies",
                        &format!("{cb}:{protocol}({})", a.join(", ")),
                        Vec::new(),
                        block_has_no_trap,
                        false,
                        Some(ClauseAstPayload::Satisfies {
                            target: cb.clone(),
                            protocol: protocol.clone(),
                            args: args.clone(),
                        }),
                    );
                }
                FormalClause::After(ac) => {
                    push_clause(
                        spec_clause_key(spec, sp, &format!("after_{after_idx}")),
                        "spec_clause::after",
                        &format_after_clause(ac),
                        Vec::new(),
                        block_has_no_trap,
                        false,
                        Some(ClauseAstPayload::After(ac.clone())),
                    );
                    after_idx += 1;
                }
                FormalClause::Decreases(expr) => {
                    push_clause(
                        spec_clause_key(spec, sp, &format!("decreases_{dec_idx}")),
                        "spec_clause::decreases",
                        &format_formal_expr(expr),
                        Vec::new(),
                        block_has_no_trap,
                        false,
                        Some(ClauseAstPayload::Expr(expr.clone())),
                    );
                    dec_idx += 1;
                }
                FormalClause::Terminates => {
                    push_clause(
                        spec_clause_key(spec, sp, "terminates"),
                        "spec_clause::terminates",
                        "terminates",
                        Vec::new(),
                        block_has_no_trap,
                        true,
                        None,
                    );
                }
                FormalClause::Modifies(expr) => {
                    push_clause(
                        spec_clause_key(spec, sp, &format!("modifies_{mod_idx}")),
                        "spec_clause::modifies",
                        &format_formal_expr(expr),
                        Vec::new(),
                        block_has_no_trap,
                        false,
                        Some(ClauseAstPayload::Expr(expr.clone())),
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
        let fn_target_is_public = lookup_target_visibility(spec, fn_name, None);
        for (idx, rec) in recs.iter().enumerate() {
            let entry = match &rec.node {
                FormalStmtNode::Assert(e) => Some((
                    format!("stmt::{fn_name}::assert_{idx}"),
                    "stmt::assert",
                    format_formal_expr(e),
                    Some(ClauseAstPayload::Expr(e.clone())),
                )),
                FormalStmtNode::Invariant(e) => Some((
                    format!("stmt::{fn_name}::invariant_{idx}"),
                    "stmt::invariant",
                    format_formal_expr(e),
                    Some(ClauseAstPayload::Expr(e.clone())),
                )),
                FormalStmtNode::Proof(steps) => Some((
                    format!("stmt::{fn_name}::proof_{idx}"),
                    "stmt::proof",
                    format!("{steps:?}"),
                    None,
                )),
                FormalStmtNode::Decreases(e) => Some((
                    format!("stmt::{fn_name}::decreases_{idx}"),
                    "stmt::decreases",
                    format_formal_expr(e),
                    Some(ClauseAstPayload::Expr(e.clone())),
                )),
                FormalStmtNode::Ghost(gs) if ghost_has_assert(gs) => {
                    let s: Vec<String> = gs.iter().map(format_ghost_stmt).collect();
                    Some((
                        format!("stmt::{fn_name}::ghost_assert_{idx}"),
                        "stmt::ghost_assert",
                        s.join("; "),
                        Some(ClauseAstPayload::GhostStmts(gs.clone())),
                    ))
                }
                FormalStmtNode::Ghost(_) | FormalStmtNode::Reason(_) => None,
            };
            if let Some((id, kind, payload, clause_payload)) = entry {
                out.insert(
                    id.clone(),
                    ObligationSpecMeta {
                        obligation_id: id,
                        target: fn_name.clone(),
                        block_id: None,
                        is_public: false,
                        target_is_public: fn_target_is_public,
                        proposition_fp: canonical_proposition_fp(kind, &payload),
                        precondition_fp: empty_pre_fp.clone(),
                        requires: Vec::new(),
                        ensures: Vec::new(),
                        stables: Vec::new(),
                        modifies: Vec::new(),
                        has_no_trap: false,
                        clause_kind: kind.to_owned(),
                        signature_fp: format!("{kind}::{fn_name}"),
                        model_domain_fp: model_domain_fp.clone(),
                        quantifier_shape_fp: compute_quantifier_shape_fp(&[], &[]),
                        supports_auto_compat: false,
                        clause_payload,
                        spec_lets: Vec::new(),
                        spec_vars: Vec::new(),
                    },
                );
            }
        }
    }

    out
}

fn fp_foreign_decl_sig(fd: &zil_ir::body::ForeignDecl, ir: &zil_ir::body::Module) -> String {
    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.foreign_sig.v1");
    fp_len_str(&mut b, &fd.symbol);
    fp_len_str(&mut b, &format!("{:?}", fd.abi));
    b.update(&(fd.params.len() as u64).to_le_bytes());
    for &p in &fd.params {
        fp_len_str(&mut b, &format!("{:?}", ir.tys.kind(p)));
    }
    fp_len_str(&mut b, &format!("{:?}", ir.tys.kind(fd.result)));
    b.digest().to_hex()
}

/// Thin compatibility wrapper calling [`attach_ir_signatures_and_deps`] with an empty [`SpecModule`].
pub fn attach_ir_signatures(
    meta: &mut BTreeMap<String, ObligationSpecMeta>,
    ir: &zil_ir::body::Module,
) {
    attach_ir_signatures_and_deps(meta, ir, &SpecModule::default());
}

/// Binds real Layer-1 Body-IR function signature fingerprints, capture-avoiding positional
/// canonical bindings (`__zil_fp_{i}` function parameters including parameters named `result`,
/// `__zil_qb_{d}` De Bruijn local binders, `__zil_u_*` escaped reserved identifiers, spec-local
/// `let`/`var` bindings), AND per-obligation exact transitive semantic dependency fingerprints
/// (`model_domain_fp`) onto [`ObligationSpecMeta`] entries so:
/// 1. Parameter/return type changes always alter `signature_fp` and `proposition_fp`.
/// 2. Swapping parameter order (including `(result: i32, x: i32)` -> `(x: i32, result: i32)`)
///    always alters positional `requires`/`ensures`/`stables`/`modifies`, `precondition_fp`, and
///    `proposition_fp`.
/// 3. User quantifier/lambda binders (even if named `__zil_param_0`, `__zil_fp_0`, or `result`)
///    can NEVER capture or collide with positional function parameters or the implicit return value.
/// 4. Benign alpha-renaming of parameters, spec-local `let`s, model parameters, and/or quantifier
///    binders preserves identical canonical contracts and fingerprints.
/// 5. Every obligation hashes ONLY the exact transitive semantic dependency closure referenced by
///    THIS obligation's contract (ordinary functions, methods, `#model` functions, transitive
///    callees, ADTs + `#inv`, foreign declarations, dynamic dispatch targets, protocols) — NEVER
///    a coarse whole-module hash.
pub fn attach_ir_signatures_and_deps(
    meta: &mut BTreeMap<String, ObligationSpecMeta>,
    ir: &zil_ir::body::Module,
    spec: &SpecModule,
) {
    let mut exact_fns: BTreeMap<&str, (usize, String, BTreeMap<String, String>)> = BTreeMap::new();
    let mut short_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut short_fns: BTreeMap<&str, (usize, String, BTreeMap<String, String>)> = BTreeMap::new();
    let mut fn_param_maps: Vec<BTreeMap<String, String>> = Vec::with_capacity(ir.functions.len());

    for (fn_idx, func) in ir.functions.iter().enumerate() {
        let sig_hex = crate::reuse::fp_ir_fn_sig(func, ir).to_hex();
        let mut param_map = BTreeMap::new();
        for (idx, ld) in func
            .body
            .locals
            .iter()
            .take(func.body.param_count as usize)
            .enumerate()
        {
            if let Some(name) = ld.name.as_deref()
                && !name.is_empty()
            {
                param_map.insert(name.to_owned(), canonical_param_name(idx));
            }
        }
        fn_param_maps.push(param_map.clone());
        let info = (fn_idx, sig_hex, param_map);
        exact_fns.insert(func.name.as_str(), info.clone());
        if let Some(short) = func.name.split(['.', ':']).next_back() {
            *short_counts.entry(short).or_insert(0) += 1;
            short_fns.insert(short, info);
        }
    }

    let mut exact_foreigns: BTreeMap<&str, String> = BTreeMap::new();
    let mut short_foreign_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut short_foreigns: BTreeMap<&str, String> = BTreeMap::new();
    for fd in &ir.foreigns {
        let sig_hex = fp_foreign_decl_sig(fd, ir);
        exact_foreigns.insert(fd.symbol.as_str(), sig_hex.clone());
        if let Some(short) = fd.symbol.split(['.', ':']).next_back() {
            *short_foreign_counts.entry(short).or_insert(0) += 1;
            short_foreigns.insert(short, sig_hex);
        }
    }

    let mut resolved_targets: BTreeMap<String, Option<usize>> = BTreeMap::new();

    for (ob_id, m) in meta.iter_mut() {
        if m.clause_kind == "ffi_assumption" {
            let f_sig = exact_foreigns.get(m.target.as_str()).or_else(|| {
                let short = m.target.split(['.', ':']).next_back()?;
                if short_foreign_counts.get(short) == Some(&1) {
                    short_foreigns.get(short)
                } else {
                    None
                }
            });
            if let Some(sig_hex) = f_sig {
                m.signature_fp = format!("{}::{sig_hex}", m.clause_kind);
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|{}", m.proposition_fp),
                );
            }
            resolved_targets.insert(ob_id.clone(), None);
            continue;
        }

        if matches!(
            m.clause_kind.as_str(),
            "lemma" | "law" | "protocol" | "inv" | "trait_impl" | "model"
        ) {
            resolved_targets.insert(ob_id.clone(), None);
            continue;
        }

        let resolved_info = m
            .block_id
            .and_then(|bid| spec.specs.get(bid))
            .and_then(|sp| {
                let unqualified_mod = spec
                    .spec_unqualified_module
                    .get(&sp.target)
                    .map(Vec::as_slice);
                crate::verify::resolve_ir_function_in_module(ir, &sp.target, unqualified_mod)
                    .ok()
                    .and_then(|(_, func)| exact_fns.get(func.name.as_str()))
            })
            .or_else(|| {
                crate::verify::resolve_ir_function(ir, std::slice::from_ref(&m.target))
                    .ok()
                    .and_then(|(_, func)| exact_fns.get(func.name.as_str()))
            })
            .or_else(|| exact_fns.get(m.target.as_str()))
            .or_else(|| {
                if short_counts.get(m.target.as_str()) == Some(&1) {
                    short_fns.get(m.target.as_str())
                } else {
                    None
                }
            });

        let Some((fn_idx, sig_hex, param_map)) = resolved_info else {
            resolved_targets.insert(ob_id.clone(), None);
            continue;
        };
        resolved_targets.insert(ob_id.clone(), Some(*fn_idx));

        m.signature_fp = format!("{}::{sig_hex}", m.clause_kind);

        let let_envs = build_spec_let_envs(&m.spec_lets, param_map);
        let ctx = CanonCtx {
            param_map,
            let_env_entry: &let_envs.entry_env,
            let_env_post: &let_envs.post_env,
        };
        let empty_bound = BTreeMap::new();

        let canon_vars: Vec<(String, FormalExpr)> = m
            .spec_vars
            .iter()
            .map(|(n, v)| {
                (
                    n.clone(),
                    canonicalize_formal_expr_inner(v, &ctx, &empty_bound, 0, false),
                )
            })
            .collect();
        m.spec_lets = m
            .spec_lets
            .iter()
            .zip(let_envs.canon_entry.iter())
            .map(|((n, _), ce)| (n.clone(), ce.clone()))
            .collect();
        m.spec_vars = canon_vars.clone();

        m.requires = m
            .requires
            .iter()
            .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
            .collect();
        m.ensures = m
            .ensures
            .iter()
            .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, true))
            .collect();
        m.stables = m
            .stables
            .iter()
            .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
            .collect();
        m.modifies = m
            .modifies
            .iter()
            .map(|e| canonicalize_formal_expr_inner(e, &ctx, &empty_bound, 0, false))
            .collect();

        m.precondition_fp = canonical_precondition_fp_with_bindings(
            &m.requires,
            &m.stables,
            &m.modifies,
            &let_envs.canon_entry,
            &canon_vars,
        );
        m.quantifier_shape_fp = compute_quantifier_shape_fp(&m.requires, &m.ensures);

        let bindings_suffix_entry = format_spec_bindings_suffix(&let_envs.canon_entry, &canon_vars);
        let bindings_suffix_post = format_spec_bindings_suffix(&let_envs.canon_post, &canon_vars);

        match m.clause_kind.as_str() {
            "spec_clause::ensures" | "spec_clause::ensures_cancel" => {
                let ens_payload: Vec<String> = m.ensures.iter().map(format_formal_expr).collect();
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!(
                        "sig={sig_hex}|{}{bindings_suffix_post}",
                        ens_payload.join(";")
                    ),
                );
            }
            "spec_clause::no_trap" => {
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|no_trap{bindings_suffix_entry}"),
                );
            }
            "spec_clause::no_alloc" => {
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|no_alloc{bindings_suffix_entry}"),
                );
            }
            "spec_clause::no_oom" => {
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|no_oom{bindings_suffix_entry}"),
                );
            }
            "spec_clause::terminates" => {
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|terminates{bindings_suffix_entry}"),
                );
            }
            _ => {
                if let Some(payload) = m.clause_payload.take() {
                    let (canon_payload, formatted) = match payload {
                        ClauseAstPayload::Expr(e) => {
                            let ce =
                                canonicalize_formal_expr_inner(&e, &ctx, &empty_bound, 0, false);
                            let s = format_formal_expr(&ce);
                            (ClauseAstPayload::Expr(ce), s)
                        }
                        ClauseAstPayload::Satisfies {
                            target,
                            protocol,
                            args,
                        } => {
                            let c_target =
                                canonicalize_ident(&target, param_map, &empty_bound, false);
                            let c_args: Vec<(String, FormalExpr)> = args
                                .iter()
                                .map(|(k, v)| {
                                    (
                                        k.clone(),
                                        canonicalize_formal_expr_inner(
                                            v,
                                            &ctx,
                                            &empty_bound,
                                            0,
                                            false,
                                        ),
                                    )
                                })
                                .collect();
                            let formatted_args: Vec<String> = c_args
                                .iter()
                                .map(|(k, v)| format!("{k}={}", format_formal_expr(v)))
                                .collect();
                            let s = format!("{c_target}:{protocol}({})", formatted_args.join(", "));
                            (
                                ClauseAstPayload::Satisfies {
                                    target: c_target,
                                    protocol,
                                    args: c_args,
                                },
                                s,
                            )
                        }
                        ClauseAstPayload::After(ac) => {
                            let c_ac = canonicalize_after_clause_with_ctx(&ac, &ctx);
                            let s = format_after_clause(&c_ac);
                            (ClauseAstPayload::After(c_ac), s)
                        }
                        ClauseAstPayload::GhostStmts(gs) => {
                            let c_gs: Vec<GhostStmt> = gs
                                .iter()
                                .map(|st| canonicalize_ghost_stmt_with_ctx(st, &ctx))
                                .collect();
                            let s: Vec<String> = c_gs.iter().map(format_ghost_stmt).collect();
                            (ClauseAstPayload::GhostStmts(c_gs), s.join("; "))
                        }
                    };
                    m.proposition_fp = canonical_proposition_fp(
                        &m.clause_kind,
                        &format!("sig={sig_hex}|{formatted}{bindings_suffix_entry}"),
                    );
                    m.clause_payload = Some(canon_payload);
                } else {
                    m.proposition_fp = canonical_proposition_fp(
                        &m.clause_kind,
                        &format!("sig={sig_hex}|{}{bindings_suffix_entry}", m.proposition_fp),
                    );
                }
            }
        }
    }

    // Second pass: compute exact fine-grained per-obligation transitive semantic dependency
    // closure (zero whole-repo hashing!).
    let mut dep_index = ContractDepIndex::build(ir, spec, fn_param_maps);
    for (ob_id, m) in meta.iter_mut() {
        let target_fn_idx = resolved_targets.get(ob_id).copied().flatten();
        m.model_domain_fp =
            compute_obligation_contract_deps_fp(m, target_fn_idx, ir, spec, &mut dep_index);
    }
}

// ============================================================================
// Per-Obligation Fine-Grained Transitive Semantic Dependency Closure
// ============================================================================

struct ContractDepIndex<'a> {
    all_models: Vec<&'a ModelFnDecl>,
    models_by_exact: BTreeMap<&'a str, Vec<usize>>,
    models_by_short: BTreeMap<&'a str, Vec<usize>>,
    ir_fn_by_exact: BTreeMap<&'a str, usize>,
    ir_fn_by_short: BTreeMap<&'a str, Vec<usize>>,
    ir_methods_by_name: BTreeMap<&'a str, Vec<usize>>,
    ir_methods_by_adt_and_name: BTreeMap<(&'a str, &'a str), Vec<usize>>,
    foreign_by_exact: BTreeMap<&'a str, usize>,
    foreign_by_short: BTreeMap<&'a str, Vec<usize>>,
    specs_by_fn_idx: BTreeMap<usize, Vec<&'a SpecDecl>>,
    invs_by_adt: BTreeMap<String, Vec<&'a InvDecl>>,
    protocols_by_name: BTreeMap<&'a str, Vec<usize>>,
    adts_by_name: BTreeMap<String, Vec<zil_ir::body::AdtId>>,
    closure_fn_by_id: BTreeMap<zil_ir::body::ClosureId, usize>,
    fn_param_maps: Vec<BTreeMap<String, String>>,
    fn_sem_fp_cache: Vec<Option<String>>,
}

impl<'a> ContractDepIndex<'a> {
    fn build(
        ir: &'a zil_ir::body::Module,
        spec: &'a SpecModule,
        fn_param_maps: Vec<BTreeMap<String, String>>,
    ) -> Self {
        let mut all_models: Vec<&'a ModelFnDecl> = spec.models.iter().collect();
        for tc in &spec.trait_contracts {
            all_models.extend(tc.models.iter());
        }
        for ib in &spec.impl_bindings {
            all_models.extend(ib.models.iter());
        }

        let mut models_by_exact: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        let mut models_by_short: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        for (idx, m) in all_models.iter().enumerate() {
            models_by_exact
                .entry(m.name.as_str())
                .or_default()
                .push(idx);
            let short = m.name.rsplit(['.', ':']).next().unwrap_or(m.name.as_str());
            models_by_short.entry(short).or_default().push(idx);
        }

        let mut ir_fn_by_exact: BTreeMap<&'a str, usize> = BTreeMap::new();
        let mut ir_fn_by_short: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        let mut ir_methods_by_name: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        let mut ir_methods_by_adt_and_name: BTreeMap<(&'a str, &'a str), Vec<usize>> =
            BTreeMap::new();
        let mut closure_fn_by_id: BTreeMap<zil_ir::body::ClosureId, usize> = BTreeMap::new();
        for (idx, func) in ir.functions.iter().enumerate() {
            ir_fn_by_exact.insert(func.name.as_str(), idx);
            if let Some(cid) = func.body.closure {
                closure_fn_by_id.insert(cid, idx);
            }
            let segs: Vec<&str> = func
                .name
                .split(['.', ':'])
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(&short) = segs.last() {
                ir_fn_by_short.entry(short).or_default().push(idx);
            }
            if segs.len() >= 2 {
                let method = segs[segs.len() - 1];
                let owner = segs[segs.len() - 2];
                ir_methods_by_name.entry(method).or_default().push(idx);
                ir_methods_by_adt_and_name
                    .entry((owner, method))
                    .or_default()
                    .push(idx);
            }
        }

        let mut foreign_by_exact: BTreeMap<&'a str, usize> = BTreeMap::new();
        let mut foreign_by_short: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        for (idx, fd) in ir.foreigns.iter().enumerate() {
            foreign_by_exact.insert(fd.symbol.as_str(), idx);
            if let Some(short) = fd.symbol.split(['.', ':']).next_back() {
                foreign_by_short.entry(short).or_default().push(idx);
            }
        }

        let mut specs_by_fn_idx: BTreeMap<usize, Vec<&'a SpecDecl>> = BTreeMap::new();
        for sp in &spec.specs {
            let target = sp.target.join(".");
            if spec.extern_fns.contains(&target) {
                continue;
            }
            let unqualified_mod = spec
                .spec_unqualified_module
                .get(&sp.target)
                .map(Vec::as_slice);
            let resolved =
                crate::verify::resolve_ir_function_in_module(ir, &sp.target, unqualified_mod)
                    .ok()
                    .map(|(fi, _)| fi)
                    .or_else(|| ir_fn_by_exact.get(target.as_str()).copied())
                    .or_else(|| {
                        let short = target.split(['.', ':']).next_back()?;
                        let v = ir_fn_by_short.get(short)?;
                        if v.len() == 1 { Some(v[0]) } else { None }
                    });
            if let Some(fi) = resolved {
                specs_by_fn_idx.entry(fi).or_default().push(sp);
            }
        }

        let mut invs_by_adt: BTreeMap<String, Vec<&'a InvDecl>> = BTreeMap::new();
        for inv in &spec.invs {
            let full = inv.target.join(".");
            invs_by_adt.entry(full.clone()).or_default().push(inv);
            if let Some(short) = inv.target.last()
                && short.as_str() != full.as_str()
            {
                invs_by_adt.entry(short.clone()).or_default().push(inv);
            }
        }

        let mut protocols_by_name: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
        for (idx, p) in spec.protocols.iter().enumerate() {
            protocols_by_name
                .entry(p.name.as_str())
                .or_default()
                .push(idx);
            if let Some(short) = p.name.rsplit(['.', ':']).next()
                && short != p.name.as_str()
            {
                protocols_by_name.entry(short).or_default().push(idx);
            }
        }

        let mut adts_by_name: BTreeMap<String, Vec<zil_ir::body::AdtId>> = BTreeMap::new();
        for idx in 0..ir.tys.adt_count() {
            let aid = zil_ir::body::AdtId::from_index(idx);
            let adt = ir.tys.adt(aid);
            adts_by_name.entry(adt.name.clone()).or_default().push(aid);
            if let Some(short) = adt.name.rsplit(['.', ':']).next()
                && short != adt.name.as_str()
            {
                adts_by_name.entry(short.to_owned()).or_default().push(aid);
            }
        }

        let fn_sem_fp_cache = vec![None; ir.functions.len()];

        Self {
            all_models,
            models_by_exact,
            models_by_short,
            ir_fn_by_exact,
            ir_fn_by_short,
            ir_methods_by_name,
            ir_methods_by_adt_and_name,
            foreign_by_exact,
            foreign_by_short,
            specs_by_fn_idx,
            invs_by_adt,
            protocols_by_name,
            adts_by_name,
            closure_fn_by_id,
            fn_param_maps,
            fn_sem_fp_cache,
        }
    }

    fn fn_semantics_fp_hex(&mut self, fn_idx: usize, ir: &zil_ir::body::Module) -> String {
        if let Some(cached) = &self.fn_sem_fp_cache[fn_idx] {
            return cached.clone();
        }
        let hex = crate::reuse::fp_ir_fn_semantics_alpha_free(&ir.functions[fn_idx], ir).to_hex();
        self.fn_sem_fp_cache[fn_idx] = Some(hex.clone());
        hex
    }
}

fn is_pure_builtin_free_call(name: &str) -> bool {
    matches!(
        name,
        "empty"
            | "len"
            | "is_nan"
            | "is_finite"
            | "is_infinite"
            | "is_subnormal"
            | "is_normal"
            | "signbit"
            | "abs"
            | "min"
            | "max"
    )
}

fn is_pure_builtin_seq_method(name: &str) -> bool {
    matches!(
        name,
        "seq"
            | "view"
            | "len"
            | "is_empty"
            | "head"
            | "tail"
            | "prefix_of"
            | "is_prefix_of"
            | "filter"
            | "map"
            | "empty"
    )
}

/// Returns `true` ONLY for canonicalized local value identifiers (`__zil_fp_{i}` parameters and
/// `__zil_qb_{d}` quantifier/lambda/`after` binders). NEVER use this to filter syntactic call
/// targets (`FormalExpr::Call.callee`, `AfterClause.callee`, or `DepWorklists.pending_calls`),
/// because user functions and `#model`s may legitimately be named `result`, `__zil_fp_0`,
/// `__zil_qb_0`, etc., and have distinct syntactic/semantic identity from local value bindings.
fn is_canonical_local_binder_ident(name: &str) -> bool {
    name.starts_with("__zil_fp_") || name.starts_with("__zil_qb_")
}

fn unescape_reserved_ident(name: &str) -> &str {
    name.strip_prefix("__zil_u_").unwrap_or(name)
}

fn extract_static_ident_path(expr: &FormalExpr) -> Option<String> {
    match expr {
        FormalExpr::Ident(n) if !is_canonical_local_binder_ident(n) => {
            Some(unescape_reserved_ident(n).to_owned())
        }
        FormalExpr::Field { base, name } => {
            let prefix = extract_static_ident_path(base)?;
            Some(format!("{prefix}.{name}"))
        }
        _ => None,
    }
}

fn resolve_named_adts_from_ty_str(
    ty_str: &str,
    index: &ContractDepIndex<'_>,
    out: &mut Vec<zil_ir::body::AdtId>,
) {
    let trimmed = ty_str
        .trim()
        .trim_end_matches(['^', '~'])
        .split('@')
        .next()
        .unwrap_or("")
        .trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(ids) = index.adts_by_name.get(trimmed) {
        out.extend(ids.iter().copied());
        return;
    }
    let short = trimmed.rsplit(['.', ':']).next().unwrap_or(trimmed);
    if let Some(ids) = index.adts_by_name.get(short) {
        out.extend(ids.iter().copied());
    }
}

fn resolve_formal_expr_ty(
    expr: &FormalExpr,
    ty_env: &BTreeMap<String, zil_ir::body::TyId>,
    ir: &zil_ir::body::Module,
) -> Option<zil_ir::body::TyId> {
    match expr {
        FormalExpr::Ident(n) => ty_env.get(n).copied(),
        FormalExpr::Deref(inner) | FormalExpr::Old(inner) | FormalExpr::Final(inner) => {
            let inner_ty = resolve_formal_expr_ty(inner, ty_env, ir)?;
            match ir.tys.get(inner_ty) {
                Some(
                    zil_ir::body::TyKind::Ref { pointee, .. }
                    | zil_ir::body::TyKind::ScopePtr { pointee, .. }
                    | zil_ir::body::TyKind::RawPtr { pointee, .. },
                ) => Some(*pointee),
                _ => Some(inner_ty),
            }
        }
        FormalExpr::Field { base, name } => {
            let base_ty = resolve_formal_expr_ty(base, ty_env, ir)?;
            let adt_id = crate::verify::peel_adt_id(&ir.tys, base_ty)?;
            let adt = ir.tys.adt(adt_id);
            if adt.variants.len() == 1 {
                adt.variants[0]
                    .fields
                    .iter()
                    .find(|f| f.name == *name)
                    .map(|f| f.ty)
            } else {
                None
            }
        }
        _ => None,
    }
}

struct DepWorklists {
    pending_calls: Vec<String>,
    pending_methods: Vec<(Option<zil_ir::body::AdtId>, String)>,
    pending_ir_fns: Vec<usize>,
    pending_models: Vec<usize>,
    pending_adts: Vec<zil_ir::body::AdtId>,
    pending_foreigns: Vec<usize>,
    pending_protocols: Vec<usize>,
    pending_dyns: Vec<zil_ir::body::DynId>,
}

impl DepWorklists {
    fn new() -> Self {
        Self {
            pending_calls: Vec::new(),
            pending_methods: Vec::new(),
            pending_ir_fns: Vec::new(),
            pending_models: Vec::new(),
            pending_adts: Vec::new(),
            pending_foreigns: Vec::new(),
            pending_protocols: Vec::new(),
            pending_dyns: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.pending_calls.is_empty()
            && self.pending_methods.is_empty()
            && self.pending_ir_fns.is_empty()
            && self.pending_models.is_empty()
            && self.pending_adts.is_empty()
            && self.pending_foreigns.is_empty()
            && self.pending_protocols.is_empty()
            && self.pending_dyns.is_empty()
    }
}

fn collect_refs_from_formal_expr(
    expr: &FormalExpr,
    ty_env: &BTreeMap<String, zil_ir::body::TyId>,
    ir: &zil_ir::body::Module,
    index: &ContractDepIndex<'_>,
    wl: &mut DepWorklists,
) {
    match expr {
        FormalExpr::Bool(_)
        | FormalExpr::Int(_)
        | FormalExpr::Str(_)
        | FormalExpr::Ident(_)
        | FormalExpr::EmptySeq => {}
        FormalExpr::ListLit(xs) => {
            for x in xs {
                collect_refs_from_formal_expr(x, ty_env, ir, index, wl);
            }
        }
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. }
        | FormalExpr::Lambda { body: expr, .. } => {
            collect_refs_from_formal_expr(expr, ty_env, ir, index, wl);
        }
        FormalExpr::Cast { expr, ty } => {
            collect_refs_from_formal_expr(expr, ty_env, ir, index, wl);
            resolve_named_adts_from_ty_str(ty, index, &mut wl.pending_adts);
        }
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_refs_from_formal_expr(lhs, ty_env, ir, index, wl);
            collect_refs_from_formal_expr(rhs, ty_env, ir, index, wl);
        }
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_refs_from_formal_expr(cond, ty_env, ir, index, wl);
            collect_refs_from_formal_expr(then_br, ty_env, ir, index, wl);
            collect_refs_from_formal_expr(else_br, ty_env, ir, index, wl);
        }
        FormalExpr::Slice { base, start, end } => {
            collect_refs_from_formal_expr(base, ty_env, ir, index, wl);
            if let Some(s) = start {
                collect_refs_from_formal_expr(s, ty_env, ir, index, wl);
            }
            if let Some(e) = end {
                collect_refs_from_formal_expr(e, ty_env, ir, index, wl);
            }
        }
        FormalExpr::Call { callee, args } => {
            for a in args {
                collect_refs_from_formal_expr(a, ty_env, ir, index, wl);
            }
            wl.pending_calls.push(callee.clone());
        }
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => {
            collect_refs_from_formal_expr(receiver, ty_env, ir, index, wl);
            for a in args {
                collect_refs_from_formal_expr(a, ty_env, ir, index, wl);
            }
            if let Some(recv_ty) = resolve_formal_expr_ty(receiver, ty_env, ir)
                && let Some(adt_id) = crate::verify::peel_adt_id(&ir.tys, recv_ty)
            {
                wl.pending_adts.push(adt_id);
                wl.pending_methods.push((Some(adt_id), method.clone()));
            } else if let Some(path) = extract_static_ident_path(receiver) {
                if path == "Seq" && method == "empty" && args.is_empty() {
                    return;
                }
                let qual = format!("{path}.{method}");
                let qual_resolved = index.models_by_exact.contains_key(qual.as_str())
                    || index.ir_fn_by_exact.contains_key(qual.as_str())
                    || index.foreign_by_exact.contains_key(qual.as_str())
                    || crate::verify::resolve_ir_function(ir, std::slice::from_ref(&qual)).is_ok();
                if qual_resolved {
                    wl.pending_calls.push(qual);
                } else if let Some(adts) = index.adts_by_name.get(&path) {
                    for &aid in adts {
                        wl.pending_adts.push(aid);
                        wl.pending_methods.push((Some(aid), method.clone()));
                    }
                } else if !is_pure_builtin_seq_method(method) {
                    wl.pending_methods.push((None, method.clone()));
                }
            } else if !is_pure_builtin_seq_method(method) {
                wl.pending_methods.push((None, method.clone()));
            }
        }
        FormalExpr::Quant { ty, body, .. } => {
            resolve_named_adts_from_ty_str(ty, index, &mut wl.pending_adts);
            collect_refs_from_formal_expr(body, ty_env, ir, index, wl);
        }
    }
}

fn collect_refs_from_ghost_stmt(
    st: &GhostStmt,
    ty_env: &BTreeMap<String, zil_ir::body::TyId>,
    ir: &zil_ir::body::Module,
    index: &ContractDepIndex<'_>,
    wl: &mut DepWorklists,
) {
    match st {
        GhostStmt::Assign { value, .. }
        | GhostStmt::OrAssign { value, .. }
        | GhostStmt::AddAssign { value, .. }
        | GhostStmt::Assert(value)
        | GhostStmt::Consume(value) => {
            collect_refs_from_formal_expr(value, ty_env, ir, index, wl);
        }
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => {
            collect_refs_from_formal_expr(cond, ty_env, ir, index, wl);
            for s in then_stmts {
                collect_refs_from_ghost_stmt(s, ty_env, ir, index, wl);
            }
            for s in else_stmts {
                collect_refs_from_ghost_stmt(s, ty_env, ir, index, wl);
            }
        }
    }
}

fn collect_refs_from_formal_clause(
    cl: &FormalClause,
    ty_env: &BTreeMap<String, zil_ir::body::TyId>,
    ir: &zil_ir::body::Module,
    index: &ContractDepIndex<'_>,
    wl: &mut DepWorklists,
) {
    match cl {
        FormalClause::Requires(e)
        | FormalClause::Ensures(e)
        | FormalClause::EnsuresCancel(e)
        | FormalClause::Invariant(e)
        | FormalClause::Decreases(e)
        | FormalClause::Modifies(e)
        | FormalClause::Stable(e)
        | FormalClause::GhostLet { value: e, .. }
        | FormalClause::GhostVar { value: e, .. } => {
            collect_refs_from_formal_expr(e, ty_env, ir, index, wl);
        }
        FormalClause::After(ac) => {
            wl.pending_calls.push(ac.callee.clone());
            for st in &ac.stmts {
                collect_refs_from_ghost_stmt(st, ty_env, ir, index, wl);
            }
        }
        FormalClause::Satisfies { protocol, args, .. } => {
            if let Some(pidxs) = index.protocols_by_name.get(protocol.as_str()) {
                wl.pending_protocols.extend(pidxs.iter().copied());
            }
            for (_, v) in args {
                collect_refs_from_formal_expr(v, ty_env, ir, index, wl);
            }
        }
        FormalClause::Terminates
        | FormalClause::NoTrap
        | FormalClause::NoAlloc
        | FormalClause::NoOom
        | FormalClause::Reason(_)
        | FormalClause::ProofBlock(_) => {}
    }
}

fn build_fn_canonical_ty_env(
    func: &zil_ir::body::Function,
) -> BTreeMap<String, zil_ir::body::TyId> {
    let mut ty_env = BTreeMap::new();
    let pcount = func.body.param_count as usize;
    for idx in 0..pcount {
        if let Some(ty) = func
            .sig
            .params
            .get(idx)
            .copied()
            .or_else(|| func.body.locals.get(idx).map(|l| l.ty))
        {
            ty_env.insert(canonical_param_name(idx), ty);
        }
    }
    ty_env.insert("result".to_owned(), func.sig.result);
    ty_env
}

fn build_decl_ty_env(
    params: &[(String, String)],
    ir: &zil_ir::body::Module,
    index: &ContractDepIndex<'_>,
) -> BTreeMap<String, zil_ir::body::TyId> {
    let mut ty_env = BTreeMap::new();
    for (idx, (_, ty_str)) in params.iter().enumerate() {
        let mut adts = Vec::new();
        resolve_named_adts_from_ty_str(ty_str, index, &mut adts);
        if adts.len() == 1 {
            // Find any TyId matching that ADT in the module's type table for receiver resolution.
            let target_adt = adts[0];
            for func in &ir.functions {
                for &p in func
                    .sig
                    .params
                    .iter()
                    .chain(std::iter::once(&func.sig.result))
                {
                    if crate::verify::peel_adt_id(&ir.tys, p) == Some(target_adt) {
                        ty_env.insert(canonical_param_name(idx), p);
                        break;
                    }
                }
                if ty_env.contains_key(&canonical_param_name(idx)) {
                    break;
                }
            }
        }
    }
    ty_env
}

fn enqueue_ty_adts_and_dyns(
    ty: zil_ir::body::TyId,
    ir: &zil_ir::body::Module,
    wl: &mut DepWorklists,
) {
    let mut adts = BTreeSet::new();
    crate::reuse::collect_adts_in_ty_pub(ty, ir, &mut adts);
    wl.pending_adts.extend(adts);
    let mut dyns = BTreeSet::new();
    crate::reuse::collect_dyns_in_ty_pub(ty, ir, &mut dyns);
    wl.pending_dyns.extend(dyns);
}

fn owner_module_prefix(target: &str) -> Option<&str> {
    target.rfind('.').map(|pos| &target[..pos])
}

/// Computes an exact, fine-grained, deterministic SHA-256 fingerprint of the complete transitive
/// semantic dependency closure referenced by `m`'s contract (NEVER whole-module hashing).
fn compute_obligation_contract_deps_fp(
    m: &ObligationSpecMeta,
    target_fn_idx: Option<usize>,
    ir: &zil_ir::body::Module,
    spec: &SpecModule,
    index: &mut ContractDepIndex<'_>,
) -> String {
    use zil_ir::body::{
        AggregateKind, Callee, InstructionKind, Operand, PlaceRoot, Rvalue, Terminator, TyKind,
    };

    let mut wl = DepWorklists::new();
    let owner_mod = owner_module_prefix(&m.target);

    // Step 1: Build receiver type environment and collect direct references from THIS obligation.
    let target_ty_env = if let Some(fi) = target_fn_idx {
        let func = &ir.functions[fi];
        for &p in &func.sig.params {
            enqueue_ty_adts_and_dyns(p, ir, &mut wl);
        }
        enqueue_ty_adts_and_dyns(func.sig.result, ir, &mut wl);
        build_fn_canonical_ty_env(func)
    } else {
        BTreeMap::new()
    };

    for e in &m.requires {
        collect_refs_from_formal_expr(e, &target_ty_env, ir, index, &mut wl);
    }
    for e in &m.ensures {
        collect_refs_from_formal_expr(e, &target_ty_env, ir, index, &mut wl);
    }
    for e in &m.stables {
        collect_refs_from_formal_expr(e, &target_ty_env, ir, index, &mut wl);
    }
    for e in &m.modifies {
        collect_refs_from_formal_expr(e, &target_ty_env, ir, index, &mut wl);
    }
    if let Some(payload) = &m.clause_payload {
        match payload {
            ClauseAstPayload::Expr(e) => {
                collect_refs_from_formal_expr(e, &target_ty_env, ir, index, &mut wl);
            }
            ClauseAstPayload::Satisfies { protocol, args, .. } => {
                if let Some(pidxs) = index.protocols_by_name.get(protocol.as_str()) {
                    wl.pending_protocols.extend(pidxs.iter().copied());
                }
                for (_, v) in args {
                    collect_refs_from_formal_expr(v, &target_ty_env, ir, index, &mut wl);
                }
            }
            ClauseAstPayload::After(ac) => {
                wl.pending_calls.push(ac.callee.clone());
                for st in &ac.stmts {
                    collect_refs_from_ghost_stmt(st, &target_ty_env, ir, index, &mut wl);
                }
            }
            ClauseAstPayload::GhostStmts(gs) => {
                for st in gs {
                    collect_refs_from_ghost_stmt(st, &target_ty_env, ir, index, &mut wl);
                }
            }
        }
    }

    // Declaration-specific contract expressions not mirrored in requires/ensures/clause_payload.
    match m.clause_kind.as_str() {
        k if k.starts_with("spec_clause::") => {
            for (_, v) in &m.spec_lets {
                collect_refs_from_formal_expr(v, &target_ty_env, ir, index, &mut wl);
            }
            for (_, v) in &m.spec_vars {
                collect_refs_from_formal_expr(v, &target_ty_env, ir, index, &mut wl);
            }
        }
        "model" => {
            let matched_model: Option<&ModelFnDecl> = spec
                .models
                .iter()
                .find(|md| format!("model::{}", md.name) == m.obligation_id)
                .or_else(|| {
                    spec.trait_contracts.iter().find_map(|tc| {
                        tc.models.iter().find(|md| {
                            format!("model::trait::{}::{}", tc.trait_name, md.name)
                                == m.obligation_id
                        })
                    })
                })
                .or_else(|| {
                    spec.impl_bindings.iter().find_map(|ib| {
                        ib.models.iter().find(|md| {
                            format!(
                                "model::impl::{}::{}::{}",
                                ib.trait_name, ib.target_type, md.name
                            ) == m.obligation_id
                        })
                    })
                });
            if let Some(md) = matched_model {
                let pmap = build_decl_param_map(&md.params);
                let m_ty_env = build_decl_ty_env(&md.params, ir, index);
                for (_, pt) in &md.params {
                    resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
                }
                if let Some(rt) = &md.return_ty {
                    resolve_named_adts_from_ty_str(rt, index, &mut wl.pending_adts);
                }
                if let Some(body) = &md.body {
                    let cb = canonicalize_formal_expr_with_result_mode(body, &pmap, false);
                    collect_refs_from_formal_expr(&cb, &m_ty_env, ir, index, &mut wl);
                }
            }
        }
        "ffi_assumption" => {
            if let Some(&for_idx) = index.foreign_by_exact.get(m.target.as_str()) {
                wl.pending_foreigns.push(for_idx);
            } else if let Some(short) = m.target.split(['.', ':']).next_back()
                && let Some(v) = index.foreign_by_short.get(short)
            {
                wl.pending_foreigns.extend(v.iter().copied());
            }
            if let Some(bid) = m.block_id
                && let Some(sp) = spec.specs.get(bid)
            {
                for cl in &sp.clauses {
                    collect_refs_from_formal_clause(cl, &target_ty_env, ir, index, &mut wl);
                }
            }
        }
        "lemma" => {
            if let Some(l) = spec
                .lemmas
                .iter()
                .find(|l| format!("lemma::{}", l.name) == m.obligation_id)
            {
                let pmap = build_decl_param_map(&l.params);
                let l_ty_env = build_decl_ty_env(&l.params, ir, index);
                for (_, pt) in &l.params {
                    resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
                }
                if let Some(rt) = &l.return_ty {
                    resolve_named_adts_from_ty_str(rt, index, &mut wl.pending_adts);
                }
                if let Some(dec) = &l.decreases {
                    let cd = canonicalize_formal_expr_with_result_mode(dec, &pmap, false);
                    collect_refs_from_formal_expr(&cd, &l_ty_env, ir, index, &mut wl);
                }
                if let Some(body) = &l.body_expr {
                    let cb = canonicalize_formal_expr_with_result_mode(body, &pmap, false);
                    collect_refs_from_formal_expr(&cb, &l_ty_env, ir, index, &mut wl);
                }
            }
        }
        "law" => {
            if let Some(law) = spec
                .laws
                .iter()
                .find(|lw| format!("lemma::law::{}", lw.name) == m.obligation_id)
            {
                let pmap = build_decl_param_map(&law.params);
                let l_ty_env = build_decl_ty_env(&law.params, ir, index);
                for (_, pt) in &law.params {
                    resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
                }
                let cp = canonicalize_formal_expr_with_result_mode(&law.prop, &pmap, false);
                collect_refs_from_formal_expr(&cp, &l_ty_env, ir, index, &mut wl);
            }
        }
        "protocol" => {
            if let Some(p) = spec
                .protocols
                .iter()
                .find(|p| format!("protocol::{}", p.name) == m.obligation_id)
            {
                let pmap = build_decl_param_map(&p.params);
                let p_ty_env = build_decl_ty_env(&p.params, ir, index);
                for (_, pt) in &p.params {
                    resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
                }
                for ccl in canonicalize_spec_clauses_with_lets(&p.clauses, &pmap) {
                    collect_refs_from_formal_clause(&ccl, &p_ty_env, ir, index, &mut wl);
                }
            }
        }
        "inv" => {
            if let Some(inv) = spec
                .invs
                .iter()
                .find(|inv| format!("inv::{}", inv.target.join(".")) == m.obligation_id)
            {
                let target_str = inv.target.join(".");
                resolve_named_adts_from_ty_str(&target_str, index, &mut wl.pending_adts);
                let empty_pmap = BTreeMap::new();
                for ccl in canonicalize_spec_clauses_with_lets(&inv.clauses, &empty_pmap) {
                    collect_refs_from_formal_clause(&ccl, &target_ty_env, ir, index, &mut wl);
                }
            }
        }
        "proof" => {
            for (idx, pf) in spec.proofs.iter().enumerate() {
                if format!("proof::{}::{idx}", pf.target.join(".")) == m.obligation_id {
                    let empty_pmap = BTreeMap::new();
                    for ccl in canonicalize_spec_clauses_with_lets(&pf.clauses, &empty_pmap) {
                        collect_refs_from_formal_clause(&ccl, &target_ty_env, ir, index, &mut wl);
                    }
                }
            }
        }
        "trait_impl" => {
            for ib in &spec.impl_bindings {
                if format!("trait_impl::{}::{}", ib.trait_name, ib.target_type) == m.obligation_id {
                    resolve_named_adts_from_ty_str(&ib.target_type, index, &mut wl.pending_adts);
                    for md in &ib.models {
                        let mpmap = build_decl_param_map(&md.params);
                        let m_ty_env = build_decl_ty_env(&md.params, ir, index);
                        if let Some(body) = &md.body {
                            let cb = canonicalize_formal_expr_with_result_mode(body, &mpmap, false);
                            collect_refs_from_formal_expr(&cb, &m_ty_env, ir, index, &mut wl);
                        }
                    }
                    if let Some(tc) = spec
                        .trait_contracts
                        .iter()
                        .find(|t| t.trait_name == ib.trait_name)
                    {
                        for sp in &tc.method_specs {
                            for cl in &sp.clauses {
                                collect_refs_from_formal_clause(
                                    cl,
                                    &target_ty_env,
                                    ir,
                                    index,
                                    &mut wl,
                                );
                            }
                        }
                        for lw in &tc.laws {
                            let lpmap = build_decl_param_map(&lw.params);
                            let l_ty_env = build_decl_ty_env(&lw.params, ir, index);
                            let cp =
                                canonicalize_formal_expr_with_result_mode(&lw.prop, &lpmap, false);
                            collect_refs_from_formal_expr(&cp, &l_ty_env, ir, index, &mut wl);
                        }
                        for md in &tc.models {
                            let mpmap = build_decl_param_map(&md.params);
                            let m_ty_env = build_decl_ty_env(&md.params, ir, index);
                            if let Some(body) = &md.body {
                                let cb =
                                    canonicalize_formal_expr_with_result_mode(body, &mpmap, false);
                                collect_refs_from_formal_expr(&cb, &m_ty_env, ir, index, &mut wl);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    // Step 2: Exact transitive closure via BFS/DFS worklist.
    let mut visited_models: BTreeSet<usize> = BTreeSet::new();
    let mut visited_ir_fns: BTreeSet<usize> = BTreeSet::new();
    let mut visited_adts: BTreeSet<u32> = BTreeSet::new();
    let mut visited_foreigns: BTreeSet<usize> = BTreeSet::new();
    let mut visited_protocols: BTreeSet<usize> = BTreeSet::new();
    let mut visited_dyns: BTreeSet<u32> = BTreeSet::new();
    let mut unresolved_callees: BTreeSet<String> = BTreeSet::new();
    let mut dynamic_markers: BTreeSet<String> = BTreeSet::new();
    let mut entries: BTreeMap<(&'static str, String), String> = BTreeMap::new();

    while !wl.is_empty() {
        // 2a. Resolve free / qualified calls (never filter syntactic call targets by local-binder names).
        while let Some(callee) = wl.pending_calls.pop() {
            let mut matched_any = false;

            // 1. Check `#model` functions (exact -> module-prefixed -> short).
            if let Some(midxs) = index.models_by_exact.get(callee.as_str()) {
                wl.pending_models.extend(midxs.iter().copied());
                matched_any = true;
            } else if let Some(mp) = owner_mod
                && let Some(midxs) = index.models_by_exact.get(format!("{mp}.{callee}").as_str())
            {
                wl.pending_models.extend(midxs.iter().copied());
                matched_any = true;
            } else {
                let short = callee.rsplit(['.', ':']).next().unwrap_or(callee.as_str());
                if let Some(midxs) = index.models_by_short.get(short) {
                    wl.pending_models.extend(midxs.iter().copied());
                    matched_any = true;
                }
            }

            // 2. Check ordinary IR functions (exact -> module-prefixed -> resolve_ir_function -> short).
            if let Some(&fi) = index.ir_fn_by_exact.get(callee.as_str()) {
                wl.pending_ir_fns.push(fi);
                matched_any = true;
            } else if let Some(mp) = owner_mod
                && let Some(&fi) = index.ir_fn_by_exact.get(format!("{mp}.{callee}").as_str())
            {
                wl.pending_ir_fns.push(fi);
                matched_any = true;
            } else if let Ok((fi, _)) =
                crate::verify::resolve_ir_function(ir, std::slice::from_ref(&callee))
            {
                wl.pending_ir_fns.push(fi);
                matched_any = true;
            } else {
                let short = callee.rsplit(['.', ':']).next().unwrap_or(callee.as_str());
                if let Some(fis) = index.ir_fn_by_short.get(short) {
                    wl.pending_ir_fns.extend(fis.iter().copied());
                    matched_any = true;
                }
            }

            // 3. Check foreign declarations.
            if let Some(&for_idx) = index.foreign_by_exact.get(callee.as_str()) {
                wl.pending_foreigns.push(for_idx);
                matched_any = true;
            } else if let Some(short) = callee.split(['.', ':']).next_back()
                && let Some(fidxs) = index.foreign_by_short.get(short)
            {
                wl.pending_foreigns.extend(fidxs.iter().copied());
                matched_any = true;
            }

            if !matched_any && !is_pure_builtin_free_call(&callee) {
                unresolved_callees.insert(callee);
            }
        }

        // 2b. Resolve method calls (receiver-ADT-scoped when known, else method-name-scoped).
        while let Some((opt_adt, method)) = wl.pending_methods.pop() {
            let mut matched_any = false;
            if let Some(adt_id) = opt_adt {
                let adt = ir.tys.adt(adt_id);
                let adt_short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                if let Some(fis) = index
                    .ir_methods_by_adt_and_name
                    .get(&(adt_short, method.as_str()))
                {
                    wl.pending_ir_fns.extend(fis.iter().copied());
                    matched_any = true;
                }
                if adt_short != adt.name.as_str()
                    && let Some(fis) = index
                        .ir_methods_by_adt_and_name
                        .get(&(adt.name.as_str(), method.as_str()))
                {
                    wl.pending_ir_fns.extend(fis.iter().copied());
                    matched_any = true;
                }
                let m_qual_short = format!("{adt_short}.{method}");
                if let Some(midxs) = index.models_by_exact.get(m_qual_short.as_str()) {
                    wl.pending_models.extend(midxs.iter().copied());
                    matched_any = true;
                }
                if !matched_any && !is_pure_builtin_seq_method(&method) {
                    if let Some(midxs) = index.models_by_short.get(method.as_str()) {
                        wl.pending_models.extend(midxs.iter().copied());
                        matched_any = true;
                    }
                    if !matched_any && let Some(fis) = index.ir_methods_by_name.get(method.as_str())
                    {
                        wl.pending_ir_fns.extend(fis.iter().copied());
                        matched_any = true;
                    }
                }
            } else if !is_pure_builtin_seq_method(&method) {
                if let Some(fis) = index.ir_methods_by_name.get(method.as_str()) {
                    wl.pending_ir_fns.extend(fis.iter().copied());
                    matched_any = true;
                }
                if let Some(midxs) = index.models_by_short.get(method.as_str()) {
                    wl.pending_models.extend(midxs.iter().copied());
                    matched_any = true;
                }
            }
            if !matched_any && !is_pure_builtin_seq_method(&method) {
                unresolved_callees.insert(format!("method::{method}"));
            }
        }

        // 2c. Process reached `#model` functions (alpha-invariant over model's own param names!).
        while let Some(model_idx) = wl.pending_models.pop() {
            if !visited_models.insert(model_idx) {
                continue;
            }
            let model = index.all_models[model_idx];
            let model_pmap = build_decl_param_map(&model.params);
            let model_ty_env = build_decl_ty_env(&model.params, ir, index);
            for (_, pt) in &model.params {
                resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
            }
            if let Some(rt) = &model.return_ty {
                resolve_named_adts_from_ty_str(rt, index, &mut wl.pending_adts);
            }

            let mut b = FingerprintBuilder::new();
            fp_len_str(&mut b, "zil.contract_dep.model.v1");
            fp_len_str(&mut b, &model.name);
            b.update(&[u8::from(model.is_public)]);
            b.update(&(model.generics.len() as u64).to_le_bytes());
            for g in &model.generics {
                fp_len_str(&mut b, g);
            }
            b.update(&(model.params.len() as u64).to_le_bytes());
            for (idx, (_, pt)) in model.params.iter().enumerate() {
                // Hash positional canonical param name + declared type (alpha-invariant!).
                fp_len_str(&mut b, &canonical_param_name(idx));
                fp_len_str(&mut b, pt);
            }
            fp_len_str(&mut b, model.return_ty.as_deref().unwrap_or(""));
            match &model.body {
                Some(body) => {
                    b.update(&[1]);
                    let canon_body =
                        canonicalize_formal_expr_with_result_mode(body, &model_pmap, false);
                    fp_len_str(&mut b, &format_formal_expr(&canon_body));
                    collect_refs_from_formal_expr(&canon_body, &model_ty_env, ir, index, &mut wl);
                }
                None => b.update(&[0]),
            }
            entries.insert(("model", model.name.clone()), b.digest().to_hex());
        }

        // 2d. Process reached ordinary IR functions & methods (transitively through Body IR!).
        while let Some(fn_idx) = wl.pending_ir_fns.pop() {
            if fn_idx >= ir.functions.len() || !visited_ir_fns.insert(fn_idx) {
                continue;
            }
            let func = &ir.functions[fn_idx];
            let sem_fp = index.fn_semantics_fp_hex(fn_idx, ir);
            let vis = lookup_target_visibility(spec, &func.name, None);

            let mut b = FingerprintBuilder::new();
            fp_len_str(&mut b, "zil.contract_dep.ir_fn.v1");
            fp_len_str(&mut b, &func.name);
            b.update(&[match vis {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            }]);
            fp_len_str(&mut b, &sem_fp);

            // Include canonicalized `#spec` blocks attached to this helper function, and walk their
            // clauses transitively in case the helper's contract depends on further callees/models.
            let mut spec_entries: Vec<String> = Vec::new();
            if let Some(specs) = index.specs_by_fn_idx.get(&fn_idx) {
                let pmap = &index.fn_param_maps[fn_idx];
                let helper_ty_env = build_fn_canonical_ty_env(func);
                for sp in specs {
                    let canon_clauses = canonicalize_spec_clauses_with_lets(&sp.clauses, pmap);
                    let mut cls: Vec<String> = Vec::with_capacity(canon_clauses.len());
                    for ccl in &canon_clauses {
                        collect_refs_from_formal_clause(ccl, &helper_ty_env, ir, index, &mut wl);
                        cls.push(format_clause_canonical(ccl));
                    }
                    spec_entries.push(format!("pub={}|[{}]", sp.is_public, cls.join(";")));
                }
            }
            spec_entries.sort();
            b.update(&(spec_entries.len() as u64).to_le_bytes());
            for se in &spec_entries {
                fp_len_str(&mut b, se);
            }
            entries.insert(("ir_fn", func.name.clone()), b.digest().to_hex());

            // Collect ADTs & Dyn traits from this function's signature and locals.
            for &p in &func.sig.params {
                enqueue_ty_adts_and_dyns(p, ir, &mut wl);
            }
            enqueue_ty_adts_and_dyns(func.sig.result, ir, &mut wl);
            for ld in &func.body.locals {
                enqueue_ty_adts_and_dyns(ld.ty, ir, &mut wl);
            }

            // Walk Body IR blocks to follow EVERY direct, closure, fn-ref, foreign, and dynamic callee!
            for blk in &func.body.blocks {
                for inst in &blk.instructions {
                    if let InstructionKind::Assign { value, .. } = &inst.kind {
                        match value {
                            Rvalue::FnRef(fid) => {
                                if fid.index() < ir.functions.len() {
                                    wl.pending_ir_fns.push(fid.index());
                                }
                            }
                            Rvalue::ForeignFnRef(fid) => {
                                if fid.index() < ir.foreigns.len() {
                                    wl.pending_foreigns.push(fid.index());
                                }
                            }
                            Rvalue::Aggregate {
                                kind: AggregateKind::Closure { def, .. },
                                ..
                            } => {
                                if let Some(&cf_idx) = index.closure_fn_by_id.get(def) {
                                    wl.pending_ir_fns.push(cf_idx);
                                }
                            }
                            Rvalue::UnsizeDyn { to, .. } | Rvalue::PtrCast { to, .. } => {
                                enqueue_ty_adts_and_dyns(*to, ir, &mut wl);
                            }
                            _ => {}
                        }
                    }
                }
                if let Terminator::Call { callee, .. } = &blk.terminator {
                    match callee {
                        Callee::Direct(fid) => {
                            if fid.index() < ir.functions.len() {
                                wl.pending_ir_fns.push(fid.index());
                            }
                        }
                        Callee::Foreign(for_id) => {
                            if for_id.index() < ir.foreigns.len() {
                                wl.pending_foreigns.push(for_id.index());
                            }
                        }
                        Callee::Closure { closure, .. } => {
                            let mut resolved_closure = false;
                            if let PlaceRoot::Local(loc) = closure.root
                                && let Some(ld) = func.body.locals.get(loc.index())
                                && let Some(TyKind::Closure { def, .. }) = ir.tys.get(ld.ty)
                                && let Some(&cf_idx) = index.closure_fn_by_id.get(def)
                            {
                                wl.pending_ir_fns.push(cf_idx);
                                resolved_closure = true;
                            }
                            if !resolved_closure {
                                dynamic_markers
                                    .insert(format!("dynamic_call_dep::closure::{}", func.name));
                            }
                        }
                        Callee::Indirect(op) => {
                            let ty_hex = match op {
                                Operand::Copy(p) | Operand::Move(p) => {
                                    if let PlaceRoot::Local(loc) = p.root
                                        && let Some(ld) = func.body.locals.get(loc.index())
                                    {
                                        crate::reuse::fp_ty_structural_pub(ld.ty, ir).to_hex()
                                    } else {
                                        "unknown".to_owned()
                                    }
                                }
                                _ => "const".to_owned(),
                            };
                            dynamic_markers.insert(format!(
                                "dynamic_call_dep::indirect::{}::{ty_hex}",
                                func.name
                            ));
                        }
                        Callee::DynSlot { object, slot } => {
                            let ty_hex = match object {
                                Operand::Copy(p) | Operand::Move(p) => {
                                    if let PlaceRoot::Local(loc) = p.root
                                        && let Some(ld) = func.body.locals.get(loc.index())
                                    {
                                        enqueue_ty_adts_and_dyns(ld.ty, ir, &mut wl);
                                        crate::reuse::fp_ty_structural_pub(ld.ty, ir).to_hex()
                                    } else {
                                        "unknown".to_owned()
                                    }
                                }
                                _ => "const".to_owned(),
                            };
                            dynamic_markers.insert(format!(
                                "dynamic_call_dep::dyn_slot::{}::{slot}::{ty_hex}",
                                func.name
                            ));
                        }
                        Callee::Intrinsic(_) => {}
                    }
                }
            }
        }

        // 2e. Process reached foreign declarations.
        while let Some(for_idx) = wl.pending_foreigns.pop() {
            if for_idx >= ir.foreigns.len() || !visited_foreigns.insert(for_idx) {
                continue;
            }
            let fd = &ir.foreigns[for_idx];
            let mut b = FingerprintBuilder::new();
            fp_len_str(&mut b, "zil.contract_dep.foreign.v1");
            fp_len_str(
                &mut b,
                &crate::reuse::fp_foreign_decl_structural(fd, ir).to_hex(),
            );
            let mut ext_specs: Vec<String> = Vec::new();
            for sp in &spec.specs {
                let t = sp.target.join(".");
                let short = sp.target.last().map(String::as_str).unwrap_or("");
                if t == fd.symbol || short == fd.symbol {
                    let mut pmap = BTreeMap::new();
                    if let Some(eparams) = spec.extern_fn_params.get(&t) {
                        for (idx, pn) in eparams.iter().enumerate() {
                            if !pn.is_empty() {
                                pmap.insert(pn.clone(), canonical_param_name(idx));
                            }
                        }
                    }
                    let cls: Vec<String> = canonicalize_spec_clauses_with_lets(&sp.clauses, &pmap)
                        .iter()
                        .map(format_clause_canonical)
                        .collect();
                    ext_specs.push(format!("pub={}|[{}]", sp.is_public, cls.join(";")));
                }
            }
            ext_specs.sort();
            b.update(&(ext_specs.len() as u64).to_le_bytes());
            for es in &ext_specs {
                fp_len_str(&mut b, es);
            }
            entries.insert(("foreign", fd.symbol.clone()), b.digest().to_hex());

            for &p in &fd.params {
                enqueue_ty_adts_and_dyns(p, ir, &mut wl);
            }
            enqueue_ty_adts_and_dyns(fd.result, ir, &mut wl);
        }

        // 2f. Process reached ADTs and any `#inv` targeting those ADTs.
        while let Some(adt_id) = wl.pending_adts.pop() {
            if !visited_adts.insert(adt_id.0) {
                continue;
            }
            let adt = ir.tys.adt(adt_id);
            let adt_fp = crate::reuse::fp_adt_def_structural(adt_id, ir).to_hex();
            let mut b = FingerprintBuilder::new();
            fp_len_str(&mut b, "zil.contract_dep.adt.v1");
            fp_len_str(&mut b, &adt_fp);

            let adt_short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
            let mut inv_entries: Vec<String> = Vec::new();
            let empty_pmap = BTreeMap::new();
            let empty_ty_env = BTreeMap::new();
            let mut seen_inv_ptrs: BTreeSet<usize> = BTreeSet::new();
            for key in [adt.name.as_str(), adt_short] {
                if let Some(invs) = index.invs_by_adt.get(key) {
                    for inv in invs {
                        let ptr = (*inv) as *const InvDecl as usize;
                        if !seen_inv_ptrs.insert(ptr) {
                            continue;
                        }
                        let canon_clauses =
                            canonicalize_spec_clauses_with_lets(&inv.clauses, &empty_pmap);
                        let mut cls = Vec::with_capacity(canon_clauses.len());
                        for ccl in &canon_clauses {
                            collect_refs_from_formal_clause(ccl, &empty_ty_env, ir, index, &mut wl);
                            cls.push(format_clause_canonical(ccl));
                        }
                        inv_entries.push(format!("pub={}|[{}]", inv.is_public, cls.join(";")));
                    }
                }
            }
            inv_entries.sort();
            b.update(&(inv_entries.len() as u64).to_le_bytes());
            for ie in &inv_entries {
                fp_len_str(&mut b, ie);
            }
            entries.insert(("adt", adt.name.clone()), b.digest().to_hex());

            for v in &adt.variants {
                for f in &v.fields {
                    enqueue_ty_adts_and_dyns(f.ty, ir, &mut wl);
                }
            }
        }

        // 2g. Process reached `dyn` traits and their concrete `DynImpl` method implementations.
        while let Some(dyn_id) = wl.pending_dyns.pop() {
            if !visited_dyns.insert(dyn_id.0) {
                continue;
            }
            let dname = ir
                .tys
                .get_dyn(dyn_id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| format!("dyn#{}", dyn_id.0));
            let d_fp = crate::reuse::fp_dyn_def_structural(dyn_id, ir).to_hex();
            entries.insert(("dyn", dname), d_fp);

            for di in &ir.dyn_impls {
                if di.dyn_id != dyn_id {
                    continue;
                }
                enqueue_ty_adts_and_dyns(di.concrete_ty, ir, &mut wl);
                for fid in &di.methods {
                    if fid.index() < ir.functions.len() {
                        wl.pending_ir_fns.push(fid.index());
                    }
                }
            }
        }

        // 2h. Process reached `#protocol` declarations.
        while let Some(proto_idx) = wl.pending_protocols.pop() {
            if proto_idx >= spec.protocols.len() || !visited_protocols.insert(proto_idx) {
                continue;
            }
            let p = &spec.protocols[proto_idx];
            let pmap = build_decl_param_map(&p.params);
            let p_ty_env = build_decl_ty_env(&p.params, ir, index);
            for (_, pt) in &p.params {
                resolve_named_adts_from_ty_str(pt, index, &mut wl.pending_adts);
            }
            let mut b = FingerprintBuilder::new();
            fp_len_str(&mut b, "zil.contract_dep.protocol.v1");
            fp_len_str(&mut b, &p.name);
            b.update(&[u8::from(p.is_public)]);
            b.update(&(p.params.len() as u64).to_le_bytes());
            for (idx, (_, pt)) in p.params.iter().enumerate() {
                fp_len_str(&mut b, &canonical_param_name(idx));
                fp_len_str(&mut b, pt);
            }
            let canon_clauses = canonicalize_spec_clauses_with_lets(&p.clauses, &pmap);
            b.update(&(canon_clauses.len() as u64).to_le_bytes());
            for ccl in &canon_clauses {
                collect_refs_from_formal_clause(ccl, &p_ty_env, ir, index, &mut wl);
                fp_len_str(&mut b, &format_clause_canonical(ccl));
            }
            entries.insert(("protocol", p.name.clone()), b.digest().to_hex());
        }
    }

    for u in unresolved_callees {
        entries.insert(("unresolved", u), "unresolved".to_owned());
    }
    for dm in dynamic_markers {
        entries.insert(("dynamic", dm), "dynamic".to_owned());
    }

    // Step 3: Deterministic sorted SHA-256 digest of THIS obligation's dependency closure.
    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.contract_deps.v1");
    b.update(&(entries.len() as u64).to_le_bytes());
    for ((kind, id), hash) in &entries {
        fp_len_str(&mut b, kind);
        fp_len_str(&mut b, id);
        fp_len_str(&mut b, hash);
    }
    b.digest().to_hex()
}
