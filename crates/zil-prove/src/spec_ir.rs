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

fn compute_model_domain_fp(spec: &SpecModule) -> String {
    let mut all_models: Vec<&ModelFnDecl> = spec.models.iter().collect();
    for tc in &spec.trait_contracts {
        all_models.extend(tc.models.iter());
    }
    for ib in &spec.impl_bindings {
        all_models.extend(ib.models.iter());
    }
    all_models.sort_by(|a, b| a.name.cmp(&b.name));

    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.models.v1");
    b.update(&(all_models.len() as u64).to_le_bytes());
    for m in all_models {
        fp_len_str(&mut b, &m.name);
        b.update(&(m.generics.len() as u64).to_le_bytes());
        for g in &m.generics {
            fp_len_str(&mut b, g);
        }
        b.update(&(m.params.len() as u64).to_le_bytes());
        for (pn, pt) in &m.params {
            fp_len_str(&mut b, pn);
            fp_len_str(&mut b, pt);
        }
        fp_len_str(&mut b, m.return_ty.as_deref().unwrap_or(""));
        match &m.body {
            Some(body) => {
                b.update(&[1]);
                fp_len_str(&mut b, &format_formal_expr(body));
            }
            None => b.update(&[0]),
        }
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

fn canonicalize_ident(
    name: &str,
    param_map: &BTreeMap<String, String>,
    bound_map: &BTreeMap<String, String>,
) -> String {
    if name == "result" {
        name.to_owned()
    } else if let Some(bound) = bound_map.get(name) {
        bound.clone()
    } else if let Some(param) = param_map.get(name) {
        param.clone()
    } else {
        escape_reserved_ident(name)
    }
}

fn canonicalize_formal_expr_inner(
    expr: &FormalExpr,
    param_map: &BTreeMap<String, String>,
    bound_map: &BTreeMap<String, String>,
    binder_depth: usize,
) -> FormalExpr {
    match expr {
        FormalExpr::Bool(b) => FormalExpr::Bool(*b),
        FormalExpr::Int(fi) => FormalExpr::Int(fi.clone()),
        FormalExpr::Str(s) => FormalExpr::Str(s.clone()),
        FormalExpr::Ident(name) => {
            FormalExpr::Ident(canonicalize_ident(name, param_map, bound_map))
        }
        FormalExpr::EmptySeq => FormalExpr::EmptySeq,
        FormalExpr::ListLit(xs) => FormalExpr::ListLit(
            xs.iter()
                .map(|x| canonicalize_formal_expr_inner(x, param_map, bound_map, binder_depth))
                .collect(),
        ),
        FormalExpr::Unary { op, expr } => FormalExpr::Unary {
            op: *op,
            expr: Box::new(canonicalize_formal_expr_inner(
                expr,
                param_map,
                bound_map,
                binder_depth,
            )),
        },
        FormalExpr::Binary { op, lhs, rhs } => FormalExpr::Binary {
            op: *op,
            lhs: Box::new(canonicalize_formal_expr_inner(
                lhs,
                param_map,
                bound_map,
                binder_depth,
            )),
            rhs: Box::new(canonicalize_formal_expr_inner(
                rhs,
                param_map,
                bound_map,
                binder_depth,
            )),
        },
        FormalExpr::Cast { expr, ty } => FormalExpr::Cast {
            expr: Box::new(canonicalize_formal_expr_inner(
                expr,
                param_map,
                bound_map,
                binder_depth,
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
                param_map,
                bound_map,
                binder_depth,
            )),
            then_br: Box::new(canonicalize_formal_expr_inner(
                then_br,
                param_map,
                bound_map,
                binder_depth,
            )),
            else_br: Box::new(canonicalize_formal_expr_inner(
                else_br,
                param_map,
                bound_map,
                binder_depth,
            )),
        },
        FormalExpr::Field { base, name } => FormalExpr::Field {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                param_map,
                bound_map,
                binder_depth,
            )),
            name: name.clone(),
        },
        FormalExpr::Deref(inner) => FormalExpr::Deref(Box::new(canonicalize_formal_expr_inner(
            inner,
            param_map,
            bound_map,
            binder_depth,
        ))),
        FormalExpr::Index { base, index } => FormalExpr::Index {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                param_map,
                bound_map,
                binder_depth,
            )),
            index: Box::new(canonicalize_formal_expr_inner(
                index,
                param_map,
                bound_map,
                binder_depth,
            )),
        },
        FormalExpr::Slice { base, start, end } => FormalExpr::Slice {
            base: Box::new(canonicalize_formal_expr_inner(
                base,
                param_map,
                bound_map,
                binder_depth,
            )),
            start: start.as_deref().map(|s| {
                Box::new(canonicalize_formal_expr_inner(
                    s,
                    param_map,
                    bound_map,
                    binder_depth,
                ))
            }),
            end: end.as_deref().map(|e| {
                Box::new(canonicalize_formal_expr_inner(
                    e,
                    param_map,
                    bound_map,
                    binder_depth,
                ))
            }),
        },
        FormalExpr::Call { callee, args } => FormalExpr::Call {
            callee: callee.clone(),
            args: args
                .iter()
                .map(|a| canonicalize_formal_expr_inner(a, param_map, bound_map, binder_depth))
                .collect(),
        },
        FormalExpr::MethodCall {
            receiver,
            method,
            args,
        } => FormalExpr::MethodCall {
            receiver: Box::new(canonicalize_formal_expr_inner(
                receiver,
                param_map,
                bound_map,
                binder_depth,
            )),
            method: method.clone(),
            args: args
                .iter()
                .map(|a| canonicalize_formal_expr_inner(a, param_map, bound_map, binder_depth))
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
                    param_map,
                    &inner_bound,
                    next_depth,
                )),
            }
        }
        FormalExpr::Old(inner) => FormalExpr::Old(Box::new(canonicalize_formal_expr_inner(
            inner,
            param_map,
            bound_map,
            binder_depth,
        ))),
        FormalExpr::Final(inner) => FormalExpr::Final(Box::new(canonicalize_formal_expr_inner(
            inner,
            param_map,
            bound_map,
            binder_depth,
        ))),
        FormalExpr::Contribution(inner) => FormalExpr::Contribution(Box::new(
            canonicalize_formal_expr_inner(inner, param_map, bound_map, binder_depth),
        )),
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
                    param_map,
                    &inner_bound,
                    binder_depth + 1,
                )),
            }
        }
    }
}

/// Capture-avoiding canonicalization of `expr` using three pairwise-disjoint namespaces:
/// - Function parameters (`param_map`): `__zil_fp_{i}`
/// - Local binders (`Quant`, `Lambda`): `__zil_qb_{d}` (De Bruijn depth `d`, overriding `param_map`)
/// - Free user identifiers starting with `__zil_`: escaped to `__zil_u_{name}`
///
/// NEVER renames `result`, field names (`Field.name`), method names (`MethodCall.method`),
/// or function callee names (`Call.callee`).
pub fn canonicalize_formal_expr_params(
    expr: &FormalExpr,
    param_map: &BTreeMap<String, String>,
) -> FormalExpr {
    canonicalize_formal_expr_inner(expr, param_map, &BTreeMap::new(), 0)
}

fn canonicalize_ghost_stmt_inner(
    st: &GhostStmt,
    param_map: &BTreeMap<String, String>,
    bound_map: &BTreeMap<String, String>,
    binder_depth: usize,
) -> GhostStmt {
    match st {
        GhostStmt::Assign { target, value } => GhostStmt::Assign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(value, param_map, bound_map, binder_depth),
        },
        GhostStmt::OrAssign { target, value } => GhostStmt::OrAssign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(value, param_map, bound_map, binder_depth),
        },
        GhostStmt::AddAssign { target, value } => GhostStmt::AddAssign {
            target: target.clone(),
            value: canonicalize_formal_expr_inner(value, param_map, bound_map, binder_depth),
        },
        GhostStmt::Assert(e) => GhostStmt::Assert(canonicalize_formal_expr_inner(
            e,
            param_map,
            bound_map,
            binder_depth,
        )),
        GhostStmt::Consume(e) => GhostStmt::Consume(canonicalize_formal_expr_inner(
            e,
            param_map,
            bound_map,
            binder_depth,
        )),
        GhostStmt::If {
            cond,
            then_stmts,
            else_stmts,
        } => GhostStmt::If {
            cond: canonicalize_formal_expr_inner(cond, param_map, bound_map, binder_depth),
            then_stmts: then_stmts
                .iter()
                .map(|s| canonicalize_ghost_stmt_inner(s, param_map, bound_map, binder_depth))
                .collect(),
            else_stmts: else_stmts
                .iter()
                .map(|s| canonicalize_ghost_stmt_inner(s, param_map, bound_map, binder_depth))
                .collect(),
        },
    }
}

fn canonicalize_ghost_stmt_params(
    st: &GhostStmt,
    param_map: &BTreeMap<String, String>,
) -> GhostStmt {
    canonicalize_ghost_stmt_inner(st, param_map, &BTreeMap::new(), 0)
}

fn canonicalize_after_clause_params(
    ac: &AfterClause,
    param_map: &BTreeMap<String, String>,
) -> AfterClause {
    let empty_bound = BTreeMap::new();
    let callee = canonicalize_ident(&ac.callee, param_map, &empty_bound);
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
            .map(|s| canonicalize_ghost_stmt_inner(s, param_map, &inner_bound, next_depth))
            .collect(),
    }
}

fn canonicalize_formal_clause_params(
    cl: &FormalClause,
    param_map: &BTreeMap<String, String>,
) -> FormalClause {
    match cl {
        FormalClause::Requires(e) => {
            FormalClause::Requires(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::Ensures(e) => {
            FormalClause::Ensures(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::EnsuresCancel(e) => {
            FormalClause::EnsuresCancel(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::Invariant(e) => {
            FormalClause::Invariant(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::Decreases(e) => {
            FormalClause::Decreases(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::Terminates => FormalClause::Terminates,
        FormalClause::Modifies(e) => {
            FormalClause::Modifies(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::NoTrap => FormalClause::NoTrap,
        FormalClause::NoAlloc => FormalClause::NoAlloc,
        FormalClause::NoOom => FormalClause::NoOom,
        FormalClause::Stable(e) => {
            FormalClause::Stable(canonicalize_formal_expr_params(e, param_map))
        }
        FormalClause::Reason(r) => FormalClause::Reason(r.clone()),
        FormalClause::GhostLet { name, value } => FormalClause::GhostLet {
            name: name.clone(),
            value: canonicalize_formal_expr_params(value, param_map),
        },
        FormalClause::GhostVar { name, value } => FormalClause::GhostVar {
            name: name.clone(),
            value: canonicalize_formal_expr_params(value, param_map),
        },
        FormalClause::After(ac) => {
            FormalClause::After(canonicalize_after_clause_params(ac, param_map))
        }
        FormalClause::Satisfies {
            target,
            protocol,
            args,
        } => {
            let empty_bound = BTreeMap::new();
            FormalClause::Satisfies {
                target: canonicalize_ident(target, param_map, &empty_bound),
                protocol: protocol.clone(),
                args: args
                    .iter()
                    .map(|(k, v)| (k.clone(), canonicalize_formal_expr_params(v, param_map)))
                    .collect(),
            }
        }
        FormalClause::ProofBlock(steps) => FormalClause::ProofBlock(steps.clone()),
    }
}

fn build_decl_param_map(params: &[(String, String)]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (idx, (name, _)) in params.iter().enumerate() {
        if !name.is_empty() && name != "result" {
            map.insert(name.clone(), canonical_param_name(idx));
        }
    }
    map
}

fn canonical_precondition_fp(
    requires: &[FormalExpr],
    stables: &[FormalExpr],
    modifies: &[FormalExpr],
) -> String {
    let mut req_strs: Vec<String> = requires.iter().map(format_formal_expr).collect();
    req_strs.sort();
    let mut stable_strs: Vec<String> = stables.iter().map(format_formal_expr).collect();
    stable_strs.sort();
    let mut mod_strs: Vec<String> = modifies.iter().map(format_formal_expr).collect();
    mod_strs.sort();

    let mut b = FingerprintBuilder::new();
    fp_len_str(&mut b, "zil.spec.pre.v2");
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
    b.digest().to_hex()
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
/// in `spec`, using the exact same obligation keys as [`preregister_spec_obligations`].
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

    let model_domain_fp = compute_model_domain_fp(spec);
    let empty_pre_fp = canonical_precondition_fp(&[], &[], &[]);
    let empty_pmap = BTreeMap::new();
    let mut out = BTreeMap::new();

    for l in &spec.lemmas {
        let id = format!("lemma::{}", l.name);
        let pmap = build_decl_param_map(&l.params);
        let params_str: Vec<String> = l
            .params
            .iter()
            .enumerate()
            .map(|(idx, (_, t))| format!("{}:{t}", canonical_param_name(idx)))
            .collect();
        let canon_requires: Vec<FormalExpr> = l
            .requires
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, &pmap))
            .collect();
        let canon_ensures: Vec<FormalExpr> = l
            .ensures
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, &pmap))
            .collect();
        let ens_strs: Vec<String> = canon_ensures.iter().map(format_formal_expr).collect();
        let dec_str = l
            .decreases
            .as_ref()
            .map(|e| format_formal_expr(&canonicalize_formal_expr_params(e, &pmap)))
            .unwrap_or_default();
        let body_str = l
            .body_expr
            .as_ref()
            .map(|e| format_formal_expr(&canonicalize_formal_expr_params(e, &pmap)))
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
        let canon_prop = canonicalize_formal_expr_params(&law.prop, &pmap);
        let payload = format!(
            "params=[{}]|prop={}",
            params_str.join(","),
            format_formal_expr(&canon_prop)
        );
        let proposition_fp = canonical_proposition_fp("law", &payload);
        let ensures = vec![canon_prop];
        let quantifier_shape_fp = compute_quantifier_shape_fp(&[], &ensures);
        out.insert(
            id.clone(),
            ObligationSpecMeta {
                obligation_id: id,
                target: law.name.clone(),
                block_id: None,
                is_public: law.is_public,
                target_is_public: Some(law.is_public),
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
        let canon_clauses: Vec<FormalClause> = p
            .clauses
            .iter()
            .map(|cl| canonicalize_formal_clause_params(cl, &pmap))
            .collect();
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
            },
        );
    }

    for inv in &spec.invs {
        let target = inv.target.join(".");
        let id = format!("inv::{target}");
        let clauses_str: Vec<String> = inv
            .clauses
            .iter()
            .map(|cl| format_clause_canonical(&canonicalize_formal_clause_params(cl, &empty_pmap)))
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
            },
        );
    }

    for (idx, pf) in spec.proofs.iter().enumerate() {
        let target = pf.target.join(".");
        let id = format!("proof::{target}::{idx}");
        let clauses_str: Vec<String> = pf
            .clauses
            .iter()
            .map(|cl| format_clause_canonical(&canonicalize_formal_clause_params(cl, &empty_pmap)))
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
                    let cls: Vec<String> = sp.clauses.iter().map(format_clause_canonical).collect();
                    format!("{}[{}]", sp.target.join("."), cls.join(";"))
                })
                .collect();
            let law_strs: Vec<String> = tc
                .laws
                .iter()
                .map(|lw| format!("{}:{}", lw.name, format_formal_expr(&lw.prop)))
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
        let mut block_has_no_trap = false;
        for cl in &sp.clauses {
            match cl {
                FormalClause::Requires(e) => requires.push(e.clone()),
                FormalClause::Stable(e) => stables.push(e.clone()),
                FormalClause::Modifies(e) => modifies.push(e.clone()),
                FormalClause::NoTrap => block_has_no_trap = true,
                _ => {}
            }
        }
        let precondition_fp = canonical_precondition_fp(&requires, &stables, &modifies);

        if spec.extern_fns.contains(&target) {
            let id = format!("ffi_assumption::{target}");
            let mut pmap = BTreeMap::new();
            if let Some(eparams) = spec.extern_fn_params.get(&target) {
                for (idx, pname) in eparams.iter().enumerate() {
                    if !pname.is_empty() && pname != "result" {
                        pmap.insert(pname.clone(), canonical_param_name(idx));
                    }
                }
            }
            let canon_requires: Vec<FormalExpr> = requires
                .iter()
                .map(|e| canonicalize_formal_expr_params(e, &pmap))
                .collect();
            let canon_stables: Vec<FormalExpr> = stables
                .iter()
                .map(|e| canonicalize_formal_expr_params(e, &pmap))
                .collect();
            let canon_modifies: Vec<FormalExpr> = modifies
                .iter()
                .map(|e| canonicalize_formal_expr_params(e, &pmap))
                .collect();
            let cls: Vec<String> = sp
                .clauses
                .iter()
                .map(|cl| format_clause_canonical(&canonicalize_formal_clause_params(cl, &pmap)))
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
                    precondition_fp: canonical_precondition_fp(
                        &canon_requires,
                        &canon_stables,
                        &canon_modifies,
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
                },
            );
            continue;
        }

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
                        supports_auto_compat,
                        clause_payload,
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

/// Binds real Layer-1 Body-IR function signature fingerprints AND capture-avoiding positional
/// canonical bindings (`__zil_fp_{i}` function parameters, `__zil_qb_{d}` De Bruijn local binders,
/// `__zil_u_*` escaped reserved identifiers) onto [`ObligationSpecMeta`] entries so:
/// 1. Parameter/return type changes always alter `signature_fp` and `proposition_fp`.
/// 2. Swapping parameter order (e.g. `(a: i32, b: i32)` -> `(b: i32, a: i32)`) always alters
///    positional `requires`/`ensures`/`stables`/`modifies`, `precondition_fp`, and `proposition_fp`.
/// 3. User quantifier/lambda binders (even if named `__zil_param_0` or `__zil_fp_0`) can NEVER
///    capture or collide with positional function parameters.
/// 4. Benign alpha-renaming of parameters and/or quantifier binders preserves identical canonical
///    contracts and fingerprints.
pub fn attach_ir_signatures(
    meta: &mut BTreeMap<String, ObligationSpecMeta>,
    ir: &zil_ir::body::Module,
) {
    let mut exact_fns: BTreeMap<&str, (String, BTreeMap<String, String>)> = BTreeMap::new();
    let mut short_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut short_fns: BTreeMap<&str, (String, BTreeMap<String, String>)> = BTreeMap::new();
    for func in &ir.functions {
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
                && name != "result"
            {
                param_map.insert(name.to_owned(), canonical_param_name(idx));
            }
        }
        let info = (sig_hex, param_map);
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

    for m in meta.values_mut() {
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
            continue;
        }

        if matches!(
            m.clause_kind.as_str(),
            "lemma" | "law" | "protocol" | "inv" | "trait_impl"
        ) {
            continue;
        }

        let resolved_info = crate::verify::resolve_ir_function(ir, std::slice::from_ref(&m.target))
            .ok()
            .and_then(|(_, func)| exact_fns.get(func.name.as_str()))
            .or_else(|| exact_fns.get(m.target.as_str()))
            .or_else(|| {
                if short_counts.get(m.target.as_str()) == Some(&1) {
                    short_fns.get(m.target.as_str())
                } else {
                    None
                }
            });

        let Some((sig_hex, param_map)) = resolved_info else {
            continue;
        };

        m.signature_fp = format!("{}::{sig_hex}", m.clause_kind);

        m.requires = m
            .requires
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, param_map))
            .collect();
        m.ensures = m
            .ensures
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, param_map))
            .collect();
        m.stables = m
            .stables
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, param_map))
            .collect();
        m.modifies = m
            .modifies
            .iter()
            .map(|e| canonicalize_formal_expr_params(e, param_map))
            .collect();

        m.precondition_fp = canonical_precondition_fp(&m.requires, &m.stables, &m.modifies);
        m.quantifier_shape_fp = compute_quantifier_shape_fp(&m.requires, &m.ensures);

        match m.clause_kind.as_str() {
            "spec_clause::ensures" | "spec_clause::ensures_cancel" => {
                let ens_payload: Vec<String> = m.ensures.iter().map(format_formal_expr).collect();
                m.proposition_fp = canonical_proposition_fp(
                    &m.clause_kind,
                    &format!("sig={sig_hex}|{}", ens_payload.join(";")),
                );
            }
            "spec_clause::no_trap" => {
                m.proposition_fp =
                    canonical_proposition_fp(&m.clause_kind, &format!("sig={sig_hex}|no_trap"));
            }
            "spec_clause::no_alloc" => {
                m.proposition_fp =
                    canonical_proposition_fp(&m.clause_kind, &format!("sig={sig_hex}|no_alloc"));
            }
            "spec_clause::no_oom" => {
                m.proposition_fp =
                    canonical_proposition_fp(&m.clause_kind, &format!("sig={sig_hex}|no_oom"));
            }
            "spec_clause::terminates" => {
                m.proposition_fp =
                    canonical_proposition_fp(&m.clause_kind, &format!("sig={sig_hex}|terminates"));
            }
            _ => {
                if let Some(payload) = m.clause_payload.take() {
                    let (canon_payload, formatted) = match payload {
                        ClauseAstPayload::Expr(e) => {
                            let ce = canonicalize_formal_expr_params(&e, param_map);
                            let s = format_formal_expr(&ce);
                            (ClauseAstPayload::Expr(ce), s)
                        }
                        ClauseAstPayload::Satisfies {
                            target,
                            protocol,
                            args,
                        } => {
                            let empty_bound = BTreeMap::new();
                            let c_target = canonicalize_ident(&target, param_map, &empty_bound);
                            let c_args: Vec<(String, FormalExpr)> = args
                                .iter()
                                .map(|(k, v)| {
                                    (k.clone(), canonicalize_formal_expr_params(v, param_map))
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
                            let c_ac = canonicalize_after_clause_params(&ac, param_map);
                            let s = format_after_clause(&c_ac);
                            (ClauseAstPayload::After(c_ac), s)
                        }
                        ClauseAstPayload::GhostStmts(gs) => {
                            let c_gs: Vec<GhostStmt> = gs
                                .iter()
                                .map(|st| canonicalize_ghost_stmt_params(st, param_map))
                                .collect();
                            let s: Vec<String> = c_gs.iter().map(format_ghost_stmt).collect();
                            (ClauseAstPayload::GhostStmts(c_gs), s.join("; "))
                        }
                    };
                    m.proposition_fp = canonical_proposition_fp(
                        &m.clause_kind,
                        &format!("sig={sig_hex}|{formatted}"),
                    );
                    m.clause_payload = Some(canon_payload);
                } else {
                    m.proposition_fp = canonical_proposition_fp(
                        &m.clause_kind,
                        &format!("sig={sig_hex}|{}", m.proposition_fp),
                    );
                }
            }
        }
    }
}
