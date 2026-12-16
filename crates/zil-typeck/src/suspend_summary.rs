//! Intra-module AST-aware conservative suspend reachability summary.
//!
//! Used by `incremental.rs` (export signature fingerprinting) and
//! `effective_sig.rs` (cross-package `may_suspend` extraction). Unlike raw
//! identifier scanning, this walker tracks local/parameter/receiver types,
//! `Box<dyn Trait>`, generic trait bounds, and intra-module callable parameter
//! invocation so unrelated same-named methods do not false-positive and generic
//! or closure forwarding is preserved.

use std::collections::{HashMap, HashSet};
use zil_syntax::ast;

/// Intra-module conservative transitive suspend reachability summary.
///
/// Keyed by AST function node pointer (`*const ast::Function as usize`) valid
/// for the lifetime of `&ast::Module`.
#[derive(Default)]
pub(crate) struct ModuleSuspendSummary {
    suspending_fns: HashSet<usize>,
}

impl ModuleSuspendSummary {
    pub(crate) fn may_suspend(&self, f: &ast::Function) -> bool {
        self.suspending_fns
            .contains(&(f as *const ast::Function as usize))
    }
}

pub(crate) fn extract_type_tail(ty: &ast::TypeRef) -> Option<&str> {
    match &ty.kind {
        ast::TypeKind::Named { path, args } => {
            let last = path.last()?.as_str();
            if last == "Box"
                && let Some(ast::GenericArg::Type(inner)) = args.first()
            {
                return extract_type_tail(inner);
            }
            Some(last)
        }
        ast::TypeKind::Dyn { path, .. } => path.last().map(String::as_str),
        ast::TypeKind::Ref { ty: target, .. }
        | ast::TypeKind::ScopePtr { ty: target, .. }
        | ast::TypeKind::RawPtr { ty: target, .. }
        | ast::TypeKind::Group(target)
        | ast::TypeKind::Optional { ty: target }
        | ast::TypeKind::Relaxed(target) => extract_type_tail(target),
        ast::TypeKind::ErrorUnion { ok, .. } => extract_type_tail(ok),
        ast::TypeKind::Array { .. }
        | ast::TypeKind::Tuple(_)
        | ast::TypeKind::Function { .. }
        | ast::TypeKind::ForeignFunction { .. }
        | ast::TypeKind::Union(_)
        | ast::TypeKind::ForScope { .. }
        | ast::TypeKind::Impl(_)
        | ast::TypeKind::MetaEval(_)
        | ast::TypeKind::MetaSplice(_)
        | ast::TypeKind::MetaBlock(_) => None,
    }
}

#[derive(Clone, Debug)]
enum AstCallTarget<'a> {
    Free(&'a str),
    Qualified { owner: &'a str, method: &'a str },
    UnresolvedMethod(&'a str),
}

#[derive(Clone)]
struct RecordedCall<'a> {
    target: AstCallTarget<'a>,
    /// `(arg_index, param_index_of_caller)` when caller forwards a parameter.
    forwarded_params: Vec<(usize, usize)>,
    /// `(arg_index, closure_expr)` when caller passes a closure literal as arg.
    closure_args: Vec<(usize, &'a ast::Expr)>,
}

struct ArgMeta<'a> {
    forwarded: Vec<(usize, usize)>,
    closures: Vec<(usize, &'a ast::Expr)>,
}

struct FnCallInfo<'a> {
    calls: Vec<RecordedCall<'a>>,
    direct_invoked_params: Vec<usize>,
}

fn collect_ast_fn_calls<'a>(f: &'a ast::Function, owner: Option<&'a str>) -> FnCallInfo<'a> {
    let mut var_types: HashMap<&'a str, &'a str> = HashMap::new();
    let mut param_indices: HashMap<&'a str, usize> = HashMap::new();
    let mut generic_trait_bounds: HashMap<&'a str, Vec<&'a str>> = HashMap::new();

    for gp in &f.generics {
        if let ast::GenericParamKind::Type(bounds) = &gp.kind {
            let mut bnames = Vec::new();
            for b in bounds {
                if let Some(t) = extract_type_tail(b) {
                    bnames.push(t);
                }
            }
            if !bnames.is_empty() {
                generic_trait_bounds.insert(gp.name.as_str(), bnames);
            }
        }
    }
    for clause in &f.where_clause {
        if let ast::BoundSubject::Type(tref) = &clause.subject
            && let Some(tname) = extract_type_tail(tref)
        {
            for b in &clause.bounds {
                if let Some(bname) = extract_type_tail(b) {
                    generic_trait_bounds.entry(tname).or_default().push(bname);
                }
            }
        }
    }
    if let Some(o) = owner {
        var_types.insert("self", o);
    }
    for (pidx, p) in f.params.iter().enumerate() {
        param_indices.insert(p.name.as_str(), pidx);
        if let Some(t) = extract_type_tail(&p.ty) {
            let resolved = if t == "Self" { owner.unwrap_or(t) } else { t };
            var_types.insert(p.name.as_str(), resolved);
        }
    }

    let mut info = FnCallInfo {
        calls: Vec::new(),
        direct_invoked_params: Vec::new(),
    };
    let mut w = CallWalker {
        var_types,
        param_indices,
        generic_trait_bounds: &generic_trait_bounds,
        owner,
        info: &mut info,
    };
    match &f.body {
        ast::FunctionBody::Block(b) => w.walk_block(b),
        ast::FunctionBody::Expression(e) => w.walk_expr(e),
        ast::FunctionBody::Declaration => {}
    }
    info
}

fn collect_closure_calls<'a>(
    closure: &'a ast::Expr,
    owner: Option<&'a str>,
    generic_trait_bounds: &HashMap<&'a str, Vec<&'a str>>,
) -> Vec<AstCallTarget<'a>> {
    let ast::ExprKind::Closure { params, body, .. } = &closure.kind else {
        return Vec::new();
    };
    let mut var_types: HashMap<&'a str, &'a str> = HashMap::new();
    for p in params {
        if let Some(tref) = &p.ty
            && let Some(t) = extract_type_tail(tref)
        {
            var_types.insert(p.name.as_str(), t);
        }
    }
    let mut info = FnCallInfo {
        calls: Vec::new(),
        direct_invoked_params: Vec::new(),
    };
    let mut w = CallWalker {
        var_types,
        param_indices: HashMap::new(),
        generic_trait_bounds,
        owner,
        info: &mut info,
    };
    w.walk_arrow(body);
    info.calls.into_iter().map(|c| c.target).collect()
}

struct CallWalker<'a, 'b> {
    var_types: HashMap<&'a str, &'a str>,
    param_indices: HashMap<&'a str, usize>,
    generic_trait_bounds: &'b HashMap<&'a str, Vec<&'a str>>,
    owner: Option<&'a str>,
    info: &'b mut FnCallInfo<'a>,
}

impl<'a> CallWalker<'a, '_> {
    fn base_param_index(&self, e: &'a ast::Expr) -> Option<usize> {
        match &e.kind {
            ast::ExprKind::Name(n) => self.param_indices.get(n.as_str()).copied(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x } => self.base_param_index(x),
            ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    fn expr_owner(&self, e: &'a ast::Expr) -> Option<&'a str> {
        match &e.kind {
            ast::ExprKind::Name(n) => self.var_types.get(n.as_str()).copied(),
            ast::ExprKind::Group(x)
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x } => self.expr_owner(x),
            ast::ExprKind::Record { ty: Some(t), .. } => {
                if let ast::ExprKind::Name(n) = &t.kind {
                    Some(n.as_str())
                } else if let ast::ExprKind::TypeApply { callee, .. } = &t.kind
                    && let ast::ExprKind::Name(n) = &callee.kind
                {
                    Some(n.as_str())
                } else {
                    None
                }
            }
            ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::Record { ty: None, .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    fn push_call(
        &mut self,
        target: AstCallTarget<'a>,
        forwarded_params: Vec<(usize, usize)>,
        closure_args: Vec<(usize, &'a ast::Expr)>,
    ) {
        self.info.calls.push(RecordedCall {
            target,
            forwarded_params,
            closure_args,
        });
    }

    fn record_method_call(
        &mut self,
        obj: &'a ast::Expr,
        method: &'a str,
        forwarded_params: Vec<(usize, usize)>,
        closure_args: Vec<(usize, &'a ast::Expr)>,
    ) {
        if let Some(o) = self.expr_owner(obj) {
            if let Some(bounds) = self.generic_trait_bounds.get(o) {
                for &tr in bounds {
                    self.push_call(
                        AstCallTarget::Qualified { owner: tr, method },
                        forwarded_params.clone(),
                        closure_args.clone(),
                    );
                }
            } else {
                self.push_call(
                    AstCallTarget::Qualified { owner: o, method },
                    forwarded_params,
                    closure_args,
                );
            }
        } else if let ast::ExprKind::Name(static_owner) = &obj.kind {
            self.push_call(
                AstCallTarget::Qualified {
                    owner: static_owner.as_str(),
                    method,
                },
                forwarded_params,
                closure_args,
            );
        } else if let ast::ExprKind::TypeApply { callee, .. } = &obj.kind
            && let ast::ExprKind::Name(static_owner) = &callee.kind
        {
            self.push_call(
                AstCallTarget::Qualified {
                    owner: static_owner.as_str(),
                    method,
                },
                forwarded_params,
                closure_args,
            );
        } else {
            self.push_call(
                AstCallTarget::UnresolvedMethod(method),
                forwarded_params,
                closure_args,
            );
        }
    }

    fn collect_arg_meta(&self, arguments: &'a [ast::Argument], arg_offset: usize) -> ArgMeta<'a> {
        let mut forwarded = Vec::new();
        let mut closures = Vec::new();
        for (i, a) in arguments.iter().enumerate() {
            if let Some(pidx) = self.base_param_index(&a.value) {
                forwarded.push((i + arg_offset, pidx));
            }
            let inner = if let ast::ExprKind::Borrow { expr, .. } = &a.value.kind {
                expr.as_ref()
            } else {
                &a.value
            };
            if matches!(inner.kind, ast::ExprKind::Closure { .. }) {
                closures.push((i + arg_offset, inner));
            }
        }
        ArgMeta {
            forwarded,
            closures,
        }
    }

    fn walk_block(&mut self, b: &'a ast::Block) {
        for s in &b.statements {
            self.walk_stmt(s);
        }
    }

    fn walk_cond(&mut self, c: &'a ast::Condition) {
        match c {
            ast::Condition::Expression(e) => self.walk_expr(e),
            ast::Condition::Let { value, .. } => self.walk_expr(value),
        }
    }

    fn walk_arrow(&mut self, a: &'a ast::ArrowBody) {
        match a {
            ast::ArrowBody::Expression(e) => self.walk_expr(e),
            ast::ArrowBody::Block(b) => self.walk_block(b),
        }
    }

    fn walk_stmt(&mut self, s: &'a ast::Stmt) {
        match &s.kind {
            ast::StmtKind::Binding {
                pattern, ty, value, ..
            } => {
                self.walk_expr(value);
                if let ast::PatternKind::Name(n) = &pattern.kind {
                    if let Some(tref) = ty
                        && let Some(t) = extract_type_tail(tref)
                    {
                        let resolved = if t == "Self" {
                            self.owner.unwrap_or(t)
                        } else {
                            t
                        };
                        self.var_types.insert(n.as_str(), resolved);
                    } else if let Some(o) = self.expr_owner(value) {
                        self.var_types.insert(n.as_str(), o);
                    }
                    if let Some(pidx) = self.base_param_index(value) {
                        self.param_indices.insert(n.as_str(), pidx);
                    }
                }
            }
            ast::StmtKind::Yield(v) | ast::StmtKind::Expression(v) => self.walk_expr(v),
            ast::StmtKind::Return(opt) => {
                if let Some(v) = opt {
                    self.walk_expr(v);
                }
            }
            ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => {}
            ast::StmtKind::Defer(b)
            | ast::StmtKind::Unsafe(b)
            | ast::StmtKind::Loop { body: b, .. } => self.walk_block(b),
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => {
                self.walk_cond(condition);
                self.walk_block(then_body);
                if let Some(eb) = else_body {
                    match eb {
                        ast::ElseBranch::Block(b) => self.walk_block(b),
                        ast::ElseBranch::If(st) => self.walk_stmt(st),
                    }
                }
            }
            ast::StmtKind::While {
                condition, body, ..
            } => {
                self.walk_cond(condition);
                self.walk_block(body);
            }
            ast::StmtKind::For { iterable, body, .. } => {
                self.walk_expr(iterable);
                self.record_method_call(iterable, "next", Vec::new(), Vec::new());
                self.record_method_call(iterable, "close", Vec::new(), Vec::new());
                self.walk_block(body);
            }
            ast::StmtKind::Match { value, arms } => {
                self.walk_expr(value);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.walk_expr(g);
                    }
                    self.walk_arrow(&a.body);
                }
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::CoalesceAssign { target, value }
            | ast::StmtKind::XorAssign { target, value } => {
                self.walk_expr(target);
                self.walk_expr(value);
            }
        }
    }

    fn walk_expr(&mut self, e: &'a ast::Expr) {
        match &e.kind {
            ast::ExprKind::Closure { .. } | ast::ExprKind::Go { .. } => {}
            ast::ExprKind::Select { arms } => {
                for a in arms {
                    self.walk_expr(&a.candidate);
                    self.walk_arrow(&a.handler);
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                let unwrapped = if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee.kind
                {
                    inner.as_ref()
                } else {
                    callee.as_ref()
                };
                if let ast::ExprKind::Name(n) = &unwrapped.kind {
                    if let Some(&pidx) = self.param_indices.get(n.as_str()) {
                        self.info.direct_invoked_params.push(pidx);
                    } else if !self.var_types.contains_key(n.as_str()) {
                        let meta = self.collect_arg_meta(arguments, 0);
                        self.push_call(
                            AstCallTarget::Free(n.as_str()),
                            meta.forwarded,
                            meta.closures,
                        );
                    }
                } else if let ast::ExprKind::Member {
                    object,
                    member: ast::MemberName::Name(m),
                } = &unwrapped.kind
                {
                    let meta = self.collect_arg_meta(arguments, 1);
                    self.record_method_call(object, m.as_str(), meta.forwarded, meta.closures);
                    self.walk_expr(object);
                } else {
                    self.walk_expr(callee);
                }
                for a in arguments {
                    self.walk_expr(&a.value);
                }
            }
            ast::ExprKind::Group(x)
            | ast::ExprKind::Ascribed { value: x, .. }
            | ast::ExprKind::Not { expr: x }
            | ast::ExprKind::Neg { expr: x }
            | ast::ExprKind::Borrow { expr: x, .. }
            | ast::ExprKind::Deref { expr: x }
            | ast::ExprKind::Place { expr: x, .. }
            | ast::ExprKind::AddrOf { expr: x, .. }
            | ast::ExprKind::Propagate { expr: x }
            | ast::ExprKind::TypeApply { callee: x, .. }
            | ast::ExprKind::Member { object: x, .. }
            | ast::ExprKind::MetaEval(x)
            | ast::ExprKind::MetaSplice(x) => self.walk_expr(x),
            ast::ExprKind::Binary { left, right, .. }
            | ast::ExprKind::Xor { left, right }
            | ast::ExprKind::Coalesce {
                expr: left,
                else_expr: right,
            }
            | ast::ExprKind::Pipeline {
                input: left,
                target: right,
            }
            | ast::ExprKind::Index {
                object: left,
                index: right,
            } => {
                self.walk_expr(left);
                self.walk_expr(right);
            }
            ast::ExprKind::Slice { object, start, end } => {
                self.walk_expr(object);
                if let Some(s) = start {
                    self.walk_expr(s);
                }
                if let Some(en) = end {
                    self.walk_expr(en);
                }
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                self.walk_expr(expr);
                let mut pending_member: Option<&'a str> = None;
                for (si, st) in postfix.iter().enumerate() {
                    match st {
                        ast::ChainStep::Member {
                            member: ast::MemberName::Name(m),
                            ..
                        } => {
                            pending_member = Some(m.as_str());
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            if let Some(m) = pending_member.take() {
                                let meta = self.collect_arg_meta(arguments, 1);
                                if si == 1 {
                                    self.record_method_call(expr, m, meta.forwarded, meta.closures);
                                } else {
                                    self.push_call(
                                        AstCallTarget::UnresolvedMethod(m),
                                        meta.forwarded,
                                        meta.closures,
                                    );
                                }
                            }
                            for a in arguments {
                                self.walk_expr(&a.value);
                            }
                        }
                        ast::ChainStep::Index { index, .. } => {
                            pending_member = None;
                            self.walk_expr(index);
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            pending_member = None;
                            if let Some(s) = start {
                                self.walk_expr(s);
                            }
                            if let Some(en) = end {
                                self.walk_expr(en);
                            }
                        }
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::TypeApply { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. } => {
                            if !matches!(st, ast::ChainStep::TypeApply { .. }) {
                                pending_member = None;
                            }
                        }
                    }
                }
            }
            ast::ExprKind::If {
                condition,
                then_value,
                else_value,
            } => {
                self.walk_expr(condition);
                self.walk_expr(then_value);
                self.walk_expr(else_value);
            }
            ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
                for x in xs {
                    self.walk_expr(x);
                }
            }
            ast::ExprKind::Record {
                ty, base, fields, ..
            } => {
                if let Some(t) = ty {
                    self.walk_expr(t);
                }
                if let Some(b) = base {
                    self.walk_expr(b);
                }
                for f in fields {
                    if let Some(v) = &f.value {
                        self.walk_expr(v);
                    }
                }
            }
            ast::ExprKind::Merge { body: block, .. }
            | ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::Block { block, .. }
            | ast::ExprKind::MetaBlock(block) => self.walk_block(block),
            ast::ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.walk_expr(x);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }
}

fn arrow_directly_suspends(a: &ast::ArrowBody) -> bool {
    match a {
        ast::ArrowBody::Expression(e) => expr_directly_suspends(e),
        ast::ArrowBody::Block(b) => block_directly_suspends(b),
    }
}

fn block_directly_suspends(b: &ast::Block) -> bool {
    b.statements.iter().any(stmt_directly_suspends)
}

fn cond_directly_suspends(c: &ast::Condition) -> bool {
    match c {
        ast::Condition::Expression(e) => expr_directly_suspends(e),
        ast::Condition::Let { value, .. } => expr_directly_suspends(value),
    }
}

fn stmt_directly_suspends(s: &ast::Stmt) -> bool {
    match &s.kind {
        ast::StmtKind::Binding { value, .. }
        | ast::StmtKind::Yield(value)
        | ast::StmtKind::Expression(value) => expr_directly_suspends(value),
        ast::StmtKind::Return(opt) => opt.as_ref().is_some_and(expr_directly_suspends),
        ast::StmtKind::Break(_) | ast::StmtKind::Continue(_) | ast::StmtKind::Meta(_) => false,
        ast::StmtKind::Defer(b)
        | ast::StmtKind::Unsafe(b)
        | ast::StmtKind::Loop { body: b, .. } => block_directly_suspends(b),
        ast::StmtKind::If {
            condition,
            then_body,
            else_body,
        } => {
            cond_directly_suspends(condition)
                || block_directly_suspends(then_body)
                || else_body.as_ref().is_some_and(|eb| match eb {
                    ast::ElseBranch::Block(b) => block_directly_suspends(b),
                    ast::ElseBranch::If(st) => stmt_directly_suspends(st),
                })
        }
        ast::StmtKind::While {
            condition, body, ..
        } => cond_directly_suspends(condition) || block_directly_suspends(body),
        ast::StmtKind::For { iterable, body, .. } => {
            expr_directly_suspends(iterable) || block_directly_suspends(body)
        }
        ast::StmtKind::Match { value, arms } => {
            expr_directly_suspends(value)
                || arms.iter().any(|a| {
                    a.guard.as_ref().is_some_and(expr_directly_suspends)
                        || arrow_directly_suspends(&a.body)
                })
        }
        ast::StmtKind::Assign { target, value, .. }
        | ast::StmtKind::CoalesceAssign { target, value }
        | ast::StmtKind::XorAssign { target, value } => {
            expr_directly_suspends(target) || expr_directly_suspends(value)
        }
    }
}

fn expr_directly_suspends(e: &ast::Expr) -> bool {
    match &e.kind {
        // `select` and `go` (implicit task-scope wait at scope exit) suspend.
        ast::ExprKind::Select { .. } | ast::ExprKind::Go { .. } => true,
        // Closures do not suspend the enclosing function merely by being constructed.
        ast::ExprKind::Closure { .. } => false,
        ast::ExprKind::Call { callee, arguments } => {
            let direct_name = if let ast::ExprKind::Name(n) = &callee.kind {
                Some(n.as_str())
            } else if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee.kind {
                if let ast::ExprKind::Name(n) = &inner.kind {
                    Some(n.as_str())
                } else if let ast::ExprKind::Member {
                    member: ast::MemberName::Name(n),
                    ..
                } = &inner.kind
                {
                    Some(n.as_str())
                } else {
                    None
                }
            } else if let ast::ExprKind::Member {
                member: ast::MemberName::Name(n),
                ..
            } = &callee.kind
            {
                Some(n.as_str())
            } else {
                None
            };
            if matches!(
                direct_name,
                Some(
                    "yield_now"
                        | "blocking"
                        | "suspend"
                        | "async_io_wait"
                        | "async_try_join"
                        | "async_sleep_until"
                        | "async_wait_i32"
                        | "async_wait_i64"
                        | "async_wait_task_scope"
                        | "sleep_until_ns"
                        | "sleep_ns"
                        | "sleep_ms"
                        | "sleep"
                        | "sleep_until"
                        | "wait"
                        | "cancel"
                )
            ) {
                return true;
            }
            expr_directly_suspends(callee)
                || arguments.iter().any(|a| expr_directly_suspends(&a.value))
        }
        ast::ExprKind::Group(x)
        | ast::ExprKind::Ascribed { value: x, .. }
        | ast::ExprKind::Not { expr: x }
        | ast::ExprKind::Neg { expr: x }
        | ast::ExprKind::Borrow { expr: x, .. }
        | ast::ExprKind::Deref { expr: x }
        | ast::ExprKind::Place { expr: x, .. }
        | ast::ExprKind::AddrOf { expr: x, .. }
        | ast::ExprKind::Propagate { expr: x }
        | ast::ExprKind::TypeApply { callee: x, .. }
        | ast::ExprKind::Member { object: x, .. }
        | ast::ExprKind::MetaEval(x)
        | ast::ExprKind::MetaSplice(x) => expr_directly_suspends(x),
        ast::ExprKind::Binary { left, right, .. }
        | ast::ExprKind::Xor { left, right }
        | ast::ExprKind::Coalesce {
            expr: left,
            else_expr: right,
        }
        | ast::ExprKind::Pipeline {
            input: left,
            target: right,
        }
        | ast::ExprKind::Index {
            object: left,
            index: right,
        } => expr_directly_suspends(left) || expr_directly_suspends(right),
        ast::ExprKind::Slice { object, start, end } => {
            expr_directly_suspends(object)
                || start.as_deref().is_some_and(expr_directly_suspends)
                || end.as_deref().is_some_and(expr_directly_suspends)
        }
        ast::ExprKind::OptionalChain { expr, postfix } => {
            expr_directly_suspends(expr)
                || postfix.iter().any(|st| match st {
                    ast::ChainStep::Call { arguments, .. } => {
                        arguments.iter().any(|a| expr_directly_suspends(&a.value))
                    }
                    ast::ChainStep::Index { index, .. } => expr_directly_suspends(index),
                    ast::ChainStep::Slice { start, end, .. } => {
                        start.as_deref().is_some_and(expr_directly_suspends)
                            || end.as_deref().is_some_and(expr_directly_suspends)
                    }
                    ast::ChainStep::Member { .. }
                    | ast::ChainStep::TypeApply { .. }
                    | ast::ChainStep::Propagate { .. }
                    | ast::ChainStep::Deref { .. }
                    | ast::ChainStep::Borrow { .. }
                    | ast::ChainStep::AddrOf { .. }
                    | ast::ChainStep::Place { .. } => false,
                })
        }
        ast::ExprKind::If {
            condition,
            then_value,
            else_value,
        } => {
            expr_directly_suspends(condition)
                || expr_directly_suspends(then_value)
                || expr_directly_suspends(else_value)
        }
        ast::ExprKind::Tuple(xs) | ast::ExprKind::Array(xs) => {
            xs.iter().any(expr_directly_suspends)
        }
        ast::ExprKind::Record {
            ty, base, fields, ..
        } => {
            ty.as_deref().is_some_and(expr_directly_suspends)
                || base.as_deref().is_some_and(expr_directly_suspends)
                || fields
                    .iter()
                    .any(|f| f.value.as_ref().is_some_and(expr_directly_suspends))
        }
        ast::ExprKind::Merge { body: block, .. }
        | ast::ExprKind::SyncBlock { block }
        | ast::ExprKind::Block { block, .. }
        | ast::ExprKind::MetaBlock(block) => block_directly_suspends(block),
        ast::ExprKind::Return(opt) => opt.as_deref().is_some_and(expr_directly_suspends),
        ast::ExprKind::Literal(_)
        | ast::ExprKind::Name(_)
        | ast::ExprKind::ReceiverMember(_)
        | ast::ExprKind::Break(_)
        | ast::ExprKind::Continue(_)
        | ast::ExprKind::Quote { .. }
        | ast::ExprKind::SyntaxExt { .. } => false,
    }
}

fn fn_directly_suspends(f: &ast::Function) -> bool {
    match &f.body {
        ast::FunctionBody::Block(b) => block_directly_suspends(b),
        ast::FunctionBody::Expression(e) => expr_directly_suspends(e),
        ast::FunctionBody::Declaration => false,
    }
}

pub(crate) fn compute_module_suspend_summary(
    ast_mod: &ast::Module,
    _src: &str,
) -> ModuleSuspendSummary {
    let mut fns: Vec<(Option<&str>, &ast::Function)> = Vec::new();
    for item in &ast_mod.items {
        match &item.kind {
            ast::ItemKind::Function(f) => fns.push((None, f)),
            ast::ItemKind::Aggregate(agg) => {
                for m in &agg.methods {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push((Some(agg.name.as_str()), f));
                    }
                }
            }
            ast::ItemKind::Impl(imp) => {
                let owner = extract_type_tail(&imp.target);
                for m in &imp.members {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push((owner, f));
                    }
                }
            }
            ast::ItemKind::Trait(tr) => {
                for m in &tr.members {
                    if let ast::ItemKind::Function(f) = &m.kind {
                        fns.push((Some(tr.name.as_str()), f));
                    }
                }
            }
            ast::ItemKind::Import(_)
            | ast::ItemKind::Enum(_)
            | ast::ItemKind::TypeAlias(_)
            | ast::ItemKind::Const(_)
            | ast::ItemKind::Extern { .. }
            | ast::ItemKind::Meta(_) => {}
        }
    }

    let count = fns.len();
    let mut top_by_name: HashMap<&str, Vec<usize>> = HashMap::with_capacity(count);
    let mut method_by_owner: HashMap<(&str, &str), Vec<usize>> = HashMap::with_capacity(count);
    let mut method_by_name: HashMap<&str, Vec<usize>> = HashMap::with_capacity(count);
    for (idx, &(owner, f)) in fns.iter().enumerate() {
        if let Some(o) = owner {
            method_by_owner
                .entry((o, f.name.as_str()))
                .or_default()
                .push(idx);
            method_by_name.entry(f.name.as_str()).or_default().push(idx);
        } else {
            top_by_name.entry(f.name.as_str()).or_default().push(idx);
        }
    }

    fn resolve_callees<'m, 's>(
        target: &AstCallTarget<'s>,
        top_by_name: &'m HashMap<&'s str, Vec<usize>>,
        method_by_owner: &'m HashMap<(&'s str, &'s str), Vec<usize>>,
        method_by_name: &'m HashMap<&'s str, Vec<usize>>,
    ) -> Option<&'m Vec<usize>> {
        match *target {
            AstCallTarget::Free(name) => top_by_name.get(name),
            AstCallTarget::Qualified { owner, method } => method_by_owner.get(&(owner, method)),
            AstCallTarget::UnresolvedMethod(m) => method_by_name.get(m),
        }
    }

    let mut may_suspend = vec![false; count];
    let mut worklist: Vec<usize> = Vec::new();
    let mut callers_of: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut fn_infos: Vec<FnCallInfo<'_>> = Vec::with_capacity(count);
    let mut invokes_param: Vec<HashSet<usize>> = vec![HashSet::new(); count];

    for (caller_idx, &(owner, f)) in fns.iter().enumerate() {
        if matches!(f.body, ast::FunctionBody::Declaration) {
            let is_sync = f.with_contract.as_ref().is_some_and(|c| {
                c.items
                    .iter()
                    .any(|it| matches!(it, ast::ContractItem::Sync(_)))
            });
            if !is_sync {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
            fn_infos.push(FnCallInfo {
                calls: Vec::new(),
                direct_invoked_params: Vec::new(),
            });
            continue;
        }
        if fn_directly_suspends(f) {
            may_suspend[caller_idx] = true;
            worklist.push(caller_idx);
        }
        let info = collect_ast_fn_calls(f, owner);
        for &pidx in &info.direct_invoked_params {
            invokes_param[caller_idx].insert(pidx);
        }
        for call in &info.calls {
            if let Some(list) = resolve_callees(
                &call.target,
                &top_by_name,
                &method_by_owner,
                &method_by_name,
            ) {
                for &callee_idx in list {
                    if callee_idx != caller_idx {
                        callers_of[callee_idx].push(caller_idx);
                    }
                }
            }
        }
        fn_infos.push(info);
    }

    // Propagate intra-module callable parameter invocation across forwarding chains.
    loop {
        let mut changed = false;
        for (caller_idx, info) in fn_infos.iter().enumerate() {
            for call in &info.calls {
                if call.forwarded_params.is_empty() {
                    continue;
                }
                if let Some(list) = resolve_callees(
                    &call.target,
                    &top_by_name,
                    &method_by_owner,
                    &method_by_name,
                ) {
                    for &callee_idx in list {
                        for &(arg_pos, caller_pidx) in &call.forwarded_params {
                            if invokes_param[callee_idx].contains(&arg_pos)
                                && invokes_param[caller_idx].insert(caller_pidx)
                            {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // First fixpoint pass on direct + intra-module calls.
    while let Some(callee_idx) = worklist.pop() {
        for &caller_idx in &callers_of[callee_idx] {
            if !may_suspend[caller_idx] {
                may_suspend[caller_idx] = true;
                worklist.push(caller_idx);
            }
        }
    }

    // Check closures passed into parameters that the callee invokes.
    let empty_bounds = HashMap::new();
    let mut closure_seeded = true;
    while closure_seeded {
        closure_seeded = false;
        for (caller_idx, info) in fn_infos.iter().enumerate() {
            if may_suspend[caller_idx] {
                continue;
            }
            let owner = fns[caller_idx].0;
            'call_loop: for call in &info.calls {
                if call.closure_args.is_empty() {
                    continue;
                }
                let Some(list) = resolve_callees(
                    &call.target,
                    &top_by_name,
                    &method_by_owner,
                    &method_by_name,
                ) else {
                    continue;
                };
                for &(arg_pos, cl_expr) in &call.closure_args {
                    let callee_invokes = list
                        .iter()
                        .any(|&callee_idx| invokes_param[callee_idx].contains(&arg_pos));
                    if !callee_invokes {
                        continue;
                    }
                    let ast::ExprKind::Closure { body, .. } = &cl_expr.kind else {
                        continue;
                    };
                    let mut cl_suspends = arrow_directly_suspends(body);
                    if !cl_suspends {
                        let cl_calls = collect_closure_calls(cl_expr, owner, &empty_bounds);
                        for t in &cl_calls {
                            if let Some(targets) =
                                resolve_callees(t, &top_by_name, &method_by_owner, &method_by_name)
                                && targets.iter().any(|&ti| may_suspend[ti])
                            {
                                cl_suspends = true;
                                break;
                            }
                        }
                    }
                    if cl_suspends {
                        may_suspend[caller_idx] = true;
                        worklist.push(caller_idx);
                        closure_seeded = true;
                        break 'call_loop;
                    }
                }
            }
        }
        while let Some(callee_idx) = worklist.pop() {
            for &caller_idx in &callers_of[callee_idx] {
                if !may_suspend[caller_idx] {
                    may_suspend[caller_idx] = true;
                    worklist.push(caller_idx);
                }
            }
        }
    }

    let mut suspending_fns = HashSet::new();
    for (idx, &(_, f)) in fns.iter().enumerate() {
        if may_suspend[idx] {
            suspending_fns.insert((f as *const ast::Function) as usize);
        }
    }
    ModuleSuspendSummary { suspending_fns }
}
