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
    self, FormalItem, FormalItemKind, FunctionBody, ItemKind, MetaItem, MetaStatement, Module,
    StmtKind,
};
use zil_syntax::formal::{
    AxiomDecl, FormalBinOp, FormalDecl, FormalExpr, FormalStmtNode, FormalUnOp, GhostStructDecl,
    InvDecl, LawDecl, LemmaDecl, ModelFnDecl, ProofDecl, ProtocolDecl, SpecDecl, parse_formal_item,
    parse_formal_stmt,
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

#[derive(Clone, Debug, PartialEq)]
pub struct FnFormalStmtRecord {
    pub node: FormalStmtNode,
    pub inside_loop: bool,
    /// Program-point path conditions (from enclosing `if`/`match`/`while` conditions and
    /// unmutated straight-line `let`/`var` bindings) that hold at this formal statement!
    pub path_conds: Vec<FormalExpr>,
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
    pub trait_contracts: Vec<TraitContract>,
    pub impl_bindings: Vec<ImplBinding>,
    pub spec_loc: usize,
    pub manual_proof_loc: usize,
    /// Non-empty lines of formal blocks inside primary `.zil` files ONLY (excludes `.zilp` sidecars).
    pub inline_formal_loc: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecError {
    pub message: String,
    pub span: Option<Span>,
}

fn non_empty_lines(raw: &str) -> usize {
    raw.lines().filter(|l| !l.trim().is_empty()).count().max(1)
}

#[derive(Clone, Default)]
struct PathCtx {
    conds: Vec<FormalExpr>,
    locals: BTreeMap<String, FormalExpr>,
}

impl PathCtx {
    fn invalidate_var(&mut self, name: &str) {
        self.locals.remove(name);
        self.locals
            .retain(|_, v| !formal_expr_mentions_ident(v, name));
        self.conds.retain(|c| !formal_expr_mentions_ident(c, name));
    }

    fn invalidate_vars(&mut self, names: &BTreeSet<String>) {
        for n in names {
            self.invalidate_var(n);
        }
    }

    fn snapshot_conds(&self) -> Vec<FormalExpr> {
        let mut out = self.conds.clone();
        for (name, val) in &self.locals {
            out.push(FormalExpr::Binary {
                op: FormalBinOp::Eq,
                lhs: Box::new(FormalExpr::Ident(name.clone())),
                rhs: Box::new(val.clone()),
            });
        }
        out
    }
}

fn formal_expr_mentions_ident(e: &FormalExpr, target: &str) -> bool {
    match e {
        FormalExpr::Ident(n) => n == target,
        FormalExpr::Unary { expr, .. }
        | FormalExpr::Deref(expr)
        | FormalExpr::Old(expr)
        | FormalExpr::Final(expr)
        | FormalExpr::Contribution(expr)
        | FormalExpr::Field { base: expr, .. } => formal_expr_mentions_ident(expr, target),
        FormalExpr::Binary { lhs, rhs, .. }
        | FormalExpr::Index {
            base: lhs,
            index: rhs,
        } => formal_expr_mentions_ident(lhs, target) || formal_expr_mentions_ident(rhs, target),
        FormalExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            formal_expr_mentions_ident(cond, target)
                || formal_expr_mentions_ident(then_br, target)
                || formal_expr_mentions_ident(else_br, target)
        }
        FormalExpr::ListLit(xs) | FormalExpr::Call { args: xs, .. } => {
            xs.iter().any(|x| formal_expr_mentions_ident(x, target))
        }
        FormalExpr::MethodCall { receiver, args, .. } => {
            formal_expr_mentions_ident(receiver, target)
                || args.iter().any(|a| formal_expr_mentions_ident(a, target))
        }
        FormalExpr::Slice { base, start, end } => {
            formal_expr_mentions_ident(base, target)
                || start
                    .as_ref()
                    .is_some_and(|s| formal_expr_mentions_ident(s, target))
                || end
                    .as_ref()
                    .is_some_and(|en| formal_expr_mentions_ident(en, target))
        }
        FormalExpr::Lambda { params, body } => {
            !params.iter().any(|p| p == target) && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Quant { var, body, .. } => {
            var != target && formal_expr_mentions_ident(body, target)
        }
        FormalExpr::Bool(_) | FormalExpr::Int(_) | FormalExpr::Str(_) | FormalExpr::EmptySeq => {
            false
        }
    }
}

fn parse_ast_int_lit(raw: &str) -> Option<i64> {
    let clean: String = raw.chars().filter(|&c| c != '_').collect();
    let trimmed = clean
        .trim_end_matches("i64")
        .trim_end_matches("i32")
        .trim_end_matches("u64")
        .trim_end_matches("u32")
        .trim_end_matches("usize")
        .trim_end_matches("isize");
    trimmed.parse::<i64>().ok()
}

fn ast_lit_to_formal(lit: &ast::Literal) -> Option<FormalExpr> {
    match lit {
        ast::Literal::Bool(b) => Some(FormalExpr::Bool(*b)),
        ast::Literal::Integer(raw) => parse_ast_int_lit(raw).map(FormalExpr::Int),
        _ => None,
    }
}

fn ast_expr_to_formal_opt(
    e: &ast::Expr,
    locals: &BTreeMap<String, FormalExpr>,
) -> Option<FormalExpr> {
    use ast::ExprKind;
    match &e.kind {
        ExprKind::Literal(lit) => ast_lit_to_formal(lit),
        ExprKind::Name(n) => Some(
            locals
                .get(n)
                .cloned()
                .unwrap_or_else(|| FormalExpr::Ident(n.clone())),
        ),
        ExprKind::Group(inner)
        | ExprKind::Deref { expr: inner }
        | ExprKind::Borrow { expr: inner, .. } => ast_expr_to_formal_opt(inner, locals),
        ExprKind::Not { expr } => Some(FormalExpr::Unary {
            op: FormalUnOp::Not,
            expr: Box::new(ast_expr_to_formal_opt(expr, locals)?),
        }),
        ExprKind::Neg { expr } => Some(FormalExpr::Unary {
            op: FormalUnOp::Neg,
            expr: Box::new(ast_expr_to_formal_opt(expr, locals)?),
        }),
        ExprKind::Member { object, member } => {
            let name = match member {
                ast::MemberName::Name(n) | ast::MemberName::Constrained { name: n, .. } => {
                    n.clone()
                }
                ast::MemberName::TupleIndex(i) => i.to_string(),
            };
            Some(FormalExpr::Field {
                base: Box::new(ast_expr_to_formal_opt(object, locals)?),
                name,
            })
        }
        ExprKind::Binary { op, left, right } => {
            let fop = match op {
                ast::BinaryOp::Add => FormalBinOp::Add,
                ast::BinaryOp::Subtract => FormalBinOp::Sub,
                ast::BinaryOp::Multiply => FormalBinOp::Mul,
                ast::BinaryOp::Divide => FormalBinOp::Div,
                ast::BinaryOp::Remainder => FormalBinOp::Mod,
                ast::BinaryOp::Equal => FormalBinOp::Eq,
                ast::BinaryOp::NotEqual => FormalBinOp::Ne,
                ast::BinaryOp::Less => FormalBinOp::Lt,
                ast::BinaryOp::LessEqual => FormalBinOp::Le,
                ast::BinaryOp::Greater => FormalBinOp::Gt,
                ast::BinaryOp::GreaterEqual => FormalBinOp::Ge,
                ast::BinaryOp::And => FormalBinOp::And,
                ast::BinaryOp::Or => FormalBinOp::Or,
                _ => return None,
            };
            Some(FormalExpr::Binary {
                op: fop,
                lhs: Box::new(ast_expr_to_formal_opt(left, locals)?),
                rhs: Box::new(ast_expr_to_formal_opt(right, locals)?),
            })
        }
        _ => None,
    }
}

fn collect_assigned_vars_in_stmts(stmts: &[ast::Stmt], out: &mut BTreeSet<String>) {
    for st in stmts {
        match &st.kind {
            StmtKind::Assign { target, .. }
            | StmtKind::CoalesceAssign { target, .. }
            | StmtKind::XorAssign { target, .. } => {
                if let ast::ExprKind::Name(n) = &target.kind {
                    out.insert(n.clone());
                } else if let ast::ExprKind::Member { object, .. } = &target.kind
                    && let ast::ExprKind::Name(n) = &object.kind
                {
                    out.insert(n.clone());
                }
            }
            StmtKind::If {
                then_body,
                else_body,
                ..
            } => {
                collect_assigned_vars_in_stmts(&then_body.statements, out);
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => {
                            collect_assigned_vars_in_stmts(&b.statements, out);
                        }
                        ast::ElseBranch::If(nested) => {
                            collect_assigned_vars_in_stmts(std::slice::from_ref(nested), out);
                        }
                    }
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::For { body, .. }
            | StmtKind::Loop { body, .. }
            | StmtKind::Defer(body)
            | StmtKind::Unsafe(body) => {
                collect_assigned_vars_in_stmts(&body.statements, out);
            }
            _ => {}
        }
    }
}

fn block_always_returns(stmts: &[ast::Stmt]) -> bool {
    stmts
        .iter()
        .any(|st| matches!(&st.kind, StmtKind::Return(_)))
}

fn collect_fn_body_formals(
    body: &FunctionBody,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    let mut ctx = PathCtx::default();
    match body {
        FunctionBody::Block(b) => {
            collect_stmt_formals(&b.statements, false, &mut ctx, out, proof_loc)
        }
        FunctionBody::Expression(e) => collect_expr_formals(e, false, &ctx, out, proof_loc),
        FunctionBody::Declaration => Ok(()),
    }
}

fn collect_cond_formals(
    cond: &ast::Condition,
    inside_loop: bool,
    ctx: &PathCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    match cond {
        ast::Condition::Expression(e) | ast::Condition::Let { value: e, .. } => {
            collect_expr_formals(e, inside_loop, ctx, out, proof_loc)
        }
    }
}

fn collect_arrow_body_formals(
    body: &ast::ArrowBody,
    inside_loop: bool,
    ctx: &PathCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    match body {
        ast::ArrowBody::Expression(e) => collect_expr_formals(e, inside_loop, ctx, out, proof_loc),
        ast::ArrowBody::Block(b) => {
            let mut bctx = ctx.clone();
            collect_stmt_formals(&b.statements, inside_loop, &mut bctx, out, proof_loc)
        }
        ast::ArrowBody::ValueBlock { block, tail, .. } => {
            let mut bctx = ctx.clone();
            collect_stmt_formals(&block.statements, inside_loop, &mut bctx, out, proof_loc)?;
            collect_expr_formals(tail, inside_loop, &bctx, out, proof_loc)
        }
    }
}

fn collect_expr_formals(
    expr: &ast::Expr,
    inside_loop: bool,
    ctx: &PathCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    use ast::ExprKind;
    match &expr.kind {
        ExprKind::Literal(_)
        | ExprKind::Name(_)
        | ExprKind::ReceiverMember(_)
        | ExprKind::Break(_)
        | ExprKind::Continue(_)
        | ExprKind::SyntaxExt { .. } => Ok(()),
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
        | ExprKind::MetaEval(e)
        | ExprKind::MetaSplice(e) => collect_expr_formals(e, inside_loop, ctx, out, proof_loc),
        ExprKind::Return(opt) => {
            if let Some(e) = opt {
                collect_expr_formals(e, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
            for x in xs {
                collect_expr_formals(x, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::OptionalChain {
            expr: base,
            postfix,
        } => {
            collect_expr_formals(base, inside_loop, ctx, out, proof_loc)?;
            for step in postfix {
                match step {
                    ast::ChainStep::Index { index, .. } => {
                        collect_expr_formals(index, inside_loop, ctx, out, proof_loc)?;
                    }
                    ast::ChainStep::Slice { start, end, .. } => {
                        if let Some(s) = start {
                            collect_expr_formals(s, inside_loop, ctx, out, proof_loc)?;
                        }
                        if let Some(en) = end {
                            collect_expr_formals(en, inside_loop, ctx, out, proof_loc)?;
                        }
                    }
                    ast::ChainStep::Call { arguments, .. } => {
                        for a in arguments {
                            collect_expr_formals(&a.value, inside_loop, ctx, out, proof_loc)?;
                        }
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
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
            collect_expr_formals(l, inside_loop, ctx, out, proof_loc)?;
            collect_expr_formals(r, inside_loop, ctx, out, proof_loc)
        }
        ExprKind::Slice { object, start, end } => {
            collect_expr_formals(object, inside_loop, ctx, out, proof_loc)?;
            if let Some(s) = start {
                collect_expr_formals(s, inside_loop, ctx, out, proof_loc)?;
            }
            if let Some(en) = end {
                collect_expr_formals(en, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Call { callee, arguments } => {
            collect_expr_formals(callee, inside_loop, ctx, out, proof_loc)?;
            for a in arguments {
                collect_expr_formals(&a.value, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Record { ty, base, fields } => {
            if let Some(t) = ty {
                collect_expr_formals(t, inside_loop, ctx, out, proof_loc)?;
            }
            if let Some(b) = base {
                collect_expr_formals(b, inside_loop, ctx, out, proof_loc)?;
            }
            for f in fields {
                if let Some(v) = &f.value {
                    collect_expr_formals(v, inside_loop, ctx, out, proof_loc)?;
                }
            }
            Ok(())
        }
        ExprKind::Match { value, arms } => {
            collect_expr_formals(value, inside_loop, ctx, out, proof_loc)?;
            let scrut_f = ast_expr_to_formal_opt(value, &ctx.locals);
            let mut prev_arm_negs: Vec<FormalExpr> = Vec::new();
            for arm in arms {
                let mut arm_ctx = ctx.clone();
                arm_ctx.conds.extend(prev_arm_negs.iter().cloned());
                if let Some(ref sf) = scrut_f
                    && let ast::PatternKind::Literal(lit) = &arm.pattern.kind
                    && let Some(lf) = ast_lit_to_formal(lit)
                {
                    arm_ctx.conds.push(FormalExpr::Binary {
                        op: FormalBinOp::Eq,
                        lhs: Box::new(sf.clone()),
                        rhs: Box::new(lf.clone()),
                    });
                    if arm.guard.is_none() {
                        prev_arm_negs.push(FormalExpr::Binary {
                            op: FormalBinOp::Ne,
                            lhs: Box::new(sf.clone()),
                            rhs: Box::new(lf),
                        });
                    }
                }
                if let Some(g) = &arm.guard {
                    collect_expr_formals(g, inside_loop, &arm_ctx, out, proof_loc)?;
                    if let Some(gf) = ast_expr_to_formal_opt(g, &arm_ctx.locals) {
                        arm_ctx.conds.push(gf);
                    }
                }
                collect_arrow_body_formals(&arm.body, inside_loop, &arm_ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Closure { body, .. } => {
            // Inside a closure body, start fresh (closure params shadow outer scope and
            // may be invoked under arbitrary call-site arguments).
            let fresh = PathCtx::default();
            collect_arrow_body_formals(body, false, &fresh, out, proof_loc)
        }
        ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_expr_formals(condition, inside_loop, ctx, out, proof_loc)?;
            let cond_f = ast_expr_to_formal_opt(condition, &ctx.locals);
            let mut then_ctx = ctx.clone();
            if let Some(ref cf) = cond_f {
                then_ctx.conds.push(cf.clone());
            }
            collect_expr_formals(then_value, inside_loop, &then_ctx, out, proof_loc)?;
            let mut else_ctx = ctx.clone();
            if let Some(cf) = cond_f {
                else_ctx.conds.push(FormalExpr::Unary {
                    op: FormalUnOp::Not,
                    expr: Box::new(cf),
                });
            }
            collect_expr_formals(else_value, inside_loop, &else_ctx, out, proof_loc)
        }
        ExprKind::Merge { body, .. }
        | ExprKind::SyncBlock { block: body }
        | ExprKind::SerialBlock { body, .. }
        | ExprKind::Block { block: body, .. }
        | ExprKind::MetaBlock(body) => {
            let mut bctx = ctx.clone();
            collect_stmt_formals(&body.statements, inside_loop, &mut bctx, out, proof_loc)
        }
        ExprKind::Go { body, .. } => {
            let mut fresh = PathCtx::default();
            match body {
                ast::GoBody::Expr(e) => collect_expr_formals(e, false, &fresh, out, proof_loc),
                ast::GoBody::Block(b) => {
                    collect_stmt_formals(&b.statements, false, &mut fresh, out, proof_loc)
                }
            }
        }
        ExprKind::Select { arms } => {
            for arm in arms {
                collect_expr_formals(&arm.candidate, inside_loop, ctx, out, proof_loc)?;
                collect_arrow_body_formals(&arm.handler, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
        ExprKind::Quote { template, .. } => {
            for h in &template.holes {
                collect_expr_formals(&h.value, inside_loop, ctx, out, proof_loc)?;
            }
            Ok(())
        }
    }
}

fn collect_stmt_formals(
    stmts: &[ast::Stmt],
    inside_loop: bool,
    ctx: &mut PathCtx,
    out: &mut Vec<FnFormalStmtRecord>,
    proof_loc: &mut usize,
) -> Result<(), SpecError> {
    for st in stmts {
        match &st.kind {
            StmtKind::Meta(MetaStatement::Formal(fs)) => {
                *proof_loc += non_empty_lines(&fs.raw);
                let parsed = parse_formal_stmt(fs).map_err(|e| SpecError {
                    message: format!("failed to parse formal statement: {}", e.message),
                    span: Some(e.span),
                })?;
                out.push(FnFormalStmtRecord {
                    node: parsed,
                    inside_loop,
                    path_conds: ctx.snapshot_conds(),
                });
            }
            StmtKind::Meta(MetaStatement::If {
                condition,
                then_body,
                else_body,
            }) => {
                collect_expr_formals(condition, inside_loop, ctx, out, proof_loc)?;
                let mut tctx = ctx.clone();
                collect_stmt_formals(
                    &then_body.statements,
                    inside_loop,
                    &mut tctx,
                    out,
                    proof_loc,
                )?;
                if let Some(eb) = else_body {
                    let mut ectx = ctx.clone();
                    collect_stmt_formals(&eb.statements, inside_loop, &mut ectx, out, proof_loc)?;
                }
            }
            StmtKind::Meta(MetaStatement::For { iterable, body, .. }) => {
                collect_expr_formals(iterable, inside_loop, ctx, out, proof_loc)?;
                let mut mutated = BTreeSet::new();
                collect_assigned_vars_in_stmts(&body.statements, &mut mutated);
                ctx.invalidate_vars(&mutated);
                let mut lctx = ctx.clone();
                collect_stmt_formals(&body.statements, true, &mut lctx, out, proof_loc)?;
            }
            StmtKind::Meta(MetaStatement::Emit(e)) => {
                collect_expr_formals(e, inside_loop, ctx, out, proof_loc)?;
            }
            StmtKind::Binding { pattern, value, .. } => {
                collect_expr_formals(value, inside_loop, ctx, out, proof_loc)?;
                if let ast::PatternKind::Name(name) = &pattern.kind {
                    let val_f = ast_expr_to_formal_opt(value, &ctx.locals);
                    ctx.invalidate_var(name);
                    if let Some(vf) = val_f {
                        ctx.locals.insert(name.clone(), vf);
                    }
                }
            }
            StmtKind::Return(opt) => {
                if let Some(e) = opt {
                    collect_expr_formals(e, inside_loop, ctx, out, proof_loc)?;
                }
            }
            StmtKind::Yield(e) | StmtKind::Expression(e) => {
                collect_expr_formals(e, inside_loop, ctx, out, proof_loc)?;
            }
            StmtKind::Break(_) | StmtKind::Continue(_) => {}
            StmtKind::Assign { target, value, .. }
            | StmtKind::CoalesceAssign { target, value }
            | StmtKind::XorAssign { target, value } => {
                collect_expr_formals(target, inside_loop, ctx, out, proof_loc)?;
                collect_expr_formals(value, inside_loop, ctx, out, proof_loc)?;
                if let ast::ExprKind::Name(name) = &target.kind {
                    let is_plain_assign = matches!(
                        &st.kind,
                        StmtKind::Assign {
                            op: ast::AssignOp::Set,
                            ..
                        }
                    );
                    let val_f = if is_plain_assign {
                        ast_expr_to_formal_opt(value, &ctx.locals)
                    } else {
                        None
                    };
                    ctx.invalidate_var(name);
                    if let Some(vf) = val_f
                        && !formal_expr_mentions_ident(&vf, name)
                    {
                        ctx.locals.insert(name.clone(), vf);
                    }
                } else if let ast::ExprKind::Member { object, .. } = &target.kind
                    && let ast::ExprKind::Name(name) = &object.kind
                {
                    ctx.invalidate_var(name);
                }
            }
            StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                collect_cond_formals(condition, inside_loop, ctx, out, proof_loc)?;
                let cond_f = match condition {
                    ast::Condition::Expression(e) => ast_expr_to_formal_opt(e, &ctx.locals),
                    ast::Condition::Let { .. } => None,
                };
                let mut then_ctx = ctx.clone();
                if let Some(ref cf) = cond_f {
                    then_ctx.conds.push(cf.clone());
                }
                collect_stmt_formals(
                    &then_body.statements,
                    inside_loop,
                    &mut then_ctx,
                    out,
                    proof_loc,
                )?;
                let mut else_ctx = ctx.clone();
                if let Some(ref cf) = cond_f {
                    else_ctx.conds.push(FormalExpr::Unary {
                        op: FormalUnOp::Not,
                        expr: Box::new(cf.clone()),
                    });
                }
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => {
                            collect_stmt_formals(
                                &b.statements,
                                inside_loop,
                                &mut else_ctx,
                                out,
                                proof_loc,
                            )?;
                        }
                        ast::ElseBranch::If(nested) => {
                            collect_stmt_formals(
                                std::slice::from_ref(nested),
                                inside_loop,
                                &mut else_ctx,
                                out,
                                proof_loc,
                            )?;
                        }
                    }
                }
                // After `if`, havoc any variables mutated in either branch; if `then` unconditionally
                // returns and there is no `else`, `!cond` holds after the `if`!
                let mut mutated = BTreeSet::new();
                collect_assigned_vars_in_stmts(&then_body.statements, &mut mutated);
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => {
                            collect_assigned_vars_in_stmts(&b.statements, &mut mutated);
                        }
                        ast::ElseBranch::If(nested) => {
                            collect_assigned_vars_in_stmts(
                                std::slice::from_ref(nested),
                                &mut mutated,
                            );
                        }
                    }
                }
                ctx.invalidate_vars(&mutated);
                if else_body.is_none()
                    && block_always_returns(&then_body.statements)
                    && let Some(cf) = cond_f
                {
                    ctx.conds.push(FormalExpr::Unary {
                        op: FormalUnOp::Not,
                        expr: Box::new(cf),
                    });
                }
            }
            StmtKind::While {
                condition, body, ..
            } => {
                let mut mutated = BTreeSet::new();
                collect_assigned_vars_in_stmts(&body.statements, &mut mutated);
                ctx.invalidate_vars(&mutated);
                collect_cond_formals(condition, inside_loop, ctx, out, proof_loc)?;
                let mut lctx = ctx.clone();
                if let ast::Condition::Expression(e) = condition
                    && let Some(cf) = ast_expr_to_formal_opt(e, &lctx.locals)
                {
                    lctx.conds.push(cf);
                }
                collect_stmt_formals(&body.statements, true, &mut lctx, out, proof_loc)?;
            }
            StmtKind::For { iterable, body, .. } => {
                collect_expr_formals(iterable, inside_loop, ctx, out, proof_loc)?;
                let mut mutated = BTreeSet::new();
                collect_assigned_vars_in_stmts(&body.statements, &mut mutated);
                ctx.invalidate_vars(&mutated);
                let mut lctx = ctx.clone();
                collect_stmt_formals(&body.statements, true, &mut lctx, out, proof_loc)?;
            }
            StmtKind::Loop { body, .. } => {
                let mut mutated = BTreeSet::new();
                collect_assigned_vars_in_stmts(&body.statements, &mut mutated);
                ctx.invalidate_vars(&mutated);
                let mut lctx = ctx.clone();
                collect_stmt_formals(&body.statements, true, &mut lctx, out, proof_loc)?;
            }
            StmtKind::Defer(body) | StmtKind::Unsafe(body) => {
                let mut bctx = ctx.clone();
                collect_stmt_formals(&body.statements, inside_loop, &mut bctx, out, proof_loc)?;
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
                if let Err(e) =
                    collect_fn_body_formals(&f.body, &mut recs, &mut sm.manual_proof_loc)
                {
                    errs.push(e);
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
                            if let Err(e) = collect_fn_body_formals(
                                &f.body,
                                &mut recs,
                                &mut sm.manual_proof_loc,
                            ) {
                                errs.push(e);
                            }
                            if !recs.is_empty() {
                                let nodes = recs.iter().map(|r| r.node.clone()).collect();
                                sm.fn_stmts.insert(qname.clone(), nodes);
                                sm.fn_stmt_records.insert(qname, recs);
                            }
                        }
                        ItemKind::Meta(MetaItem::Formal(fi)) => {
                            if let Err(e) = push_formal_item(&mut sm, fi, Some(&a.name)) {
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
                    if let ItemKind::Meta(MetaItem::Formal(fi)) = &m.kind {
                        match parse_formal_item(fi) {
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
                            if let Err(e) = collect_fn_body_formals(
                                &f.body,
                                &mut recs,
                                &mut sm.manual_proof_loc,
                            ) {
                                errs.push(e);
                            }
                            if !recs.is_empty() {
                                let nodes = recs.iter().map(|r| r.node.clone()).collect();
                                sm.fn_stmts.insert(qname.clone(), nodes);
                                sm.fn_stmt_records.insert(qname, recs);
                            }
                        }
                        ItemKind::Meta(MetaItem::Formal(fi)) => match parse_formal_item(fi) {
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
                                if let Err(e) = push_formal_item(&mut sm, fi, Some(&target_type)) {
                                    errs.push(e);
                                }
                            }
                            Err(e) => errs.push(SpecError {
                                message: e.message,
                                span: Some(e.span),
                            }),
                        },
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
            ItemKind::Meta(MetaItem::Formal(fi)) => {
                if let Err(e) = push_formal_item(&mut sm, fi, None) {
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
                if !sm.declared_items.contains(&target_key)
                    && !pf
                        .target
                        .last()
                        .is_some_and(|t| sm.declared_items.contains(t))
                {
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
                if !sm.declared_items.contains(&target_key)
                    && !sp
                        .target
                        .last()
                        .is_some_and(|t| sm.declared_items.contains(t))
                {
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
    let expected =
        lower_spec_module(&spec.module_name, ast_mod, sidecar_items).map_err(|errs| SpecError {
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

/// Pre-registers EVERY formal verification obligation parsed into `SpecIR` as
/// `ObligationStatus::Unproved` in `TrustLedger` BEFORE any verifier pass runs.
///
/// Soundness guarantee (P0-2): no parsed `#spec` clause (`no_trap`, `no_alloc`, `no_oom`,
/// `ensures`, `ensures_cancel`, `satisfies`, `after`, `decreases`), `#lemma`, `#protocol`,
/// `#law`, `#inv`, or function-body formal statement (`#assert`, `#proof`, `#invariant`,
/// `#decreases`, `#ghost { assert ... }`) can EVER be silently dropped to yield `Proved`.
pub fn preregister_spec_obligations(spec: &SpecModule, ledger: &mut crate::ledger::TrustLedger) {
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
    for sp in &spec.specs {
        let target = sp.target.join(".");
        let short = sp.target.last().cloned().unwrap_or_else(|| target.clone());
        if spec.extern_fns.contains(&target) || spec.extern_fns.contains(&short) {
            ledger.preregister_obligation(
                format!("ffi_assumption::{short}"),
                "unsafe-ffi",
                format!("pre-registered extern FFI `#spec {short}`"),
            );
            continue;
        }
        let mut ens_idx = 0usize;
        let mut cancel_idx = 0usize;
        let mut after_idx = 0usize;
        let mut dec_idx = 0usize;
        for cl in &sp.clauses {
            match cl {
                FormalClause::NoTrap => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::no_trap"),
                        "no-trap-arith",
                        format!("pre-registered `no_trap` on `{target}`"),
                    );
                }
                FormalClause::NoAlloc => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::no_alloc"),
                        "effect-contract",
                        format!("pre-registered `no_alloc` on `{target}`"),
                    );
                }
                FormalClause::NoOom => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::no_oom"),
                        "effect-contract",
                        format!("pre-registered `no_oom` on `{target}`"),
                    );
                }
                FormalClause::Ensures(_) => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::ensures_{ens_idx}"),
                        "spec-verify",
                        format!("pre-registered `ensures` #{ens_idx} on `{target}`"),
                    );
                    ens_idx += 1;
                }
                FormalClause::EnsuresCancel(_) => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::ensures_cancel_{cancel_idx}"),
                        "async-protocol",
                        format!("pre-registered `ensures_cancel` #{cancel_idx} on `{target}`"),
                    );
                    cancel_idx += 1;
                }
                FormalClause::Satisfies {
                    target: cb,
                    protocol,
                    ..
                } => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::satisfies_{cb}_{protocol}"),
                        "async-protocol",
                        format!("pre-registered `{cb} satisfies {protocol}` on `{target}`"),
                    );
                }
                FormalClause::After(_) => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::after_{after_idx}"),
                        "async-protocol",
                        format!("pre-registered `after` observer #{after_idx} on `{target}`"),
                    );
                    after_idx += 1;
                }
                FormalClause::Decreases(_) => {
                    ledger.preregister_obligation(
                        format!("spec_clause::{target}::decreases_{dec_idx}"),
                        "termination",
                        format!("pre-registered `decreases` #{dec_idx} on `{target}`"),
                    );
                    dec_idx += 1;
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
