//! Named semantic AST and lazy on-demand parser for ZIL first-class formalization
//! (`#spec`, `#inv`, `#model`, `#lemma`, `#law`, `#protocol`, `#proof`, `#axiom`, `#ghost`).
//!
//! Zero-impact invariant:
//! - Normal compilation (`zil check`, `zil build`) NEVER invokes `parse_formal_item` or
//!   `parse_formal_stmt`. It only calls `strip_formal_and_ghost` when `module.has_formal_or_ghost`
//!   is `true`, erasing all formal items/statements and contextual `ghost` bindings while
//!   preserving every remaining AST node's original `Span` verbatim.
//! - Named-semantics boundary: all surface logic operators (`++`, `=>`, `<=>`, `==`, etc.)
//!   are parsed solely inside `zil-syntax` here; `zil-prove` consumes only named enums.

#![forbid(unsafe_code)]

use crate::ast::{
    self, Aggregate, Argument, Block, EnumDecl, Expr, ExprKind, Field, Function, FunctionBody,
    ImplBlock, Item, ItemKind, MetaItem, MetaStatement, Module, Param, RecordField, Stmt, StmtKind,
    TraitDecl, Variant, VariantFields,
};
use zil_base::Span;

// ---- Named Formal AST -------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalParseError {
    pub message: String,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalUnOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Implies,
    Iff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalQuant {
    Forall,
    Exists,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AfterPhase {
    Body,
    Cleanup,
    All,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormalExpr {
    Bool(bool),
    Int(i64),
    Str(String),
    Ident(String),
    EmptySeq,
    ListLit(Vec<FormalExpr>),
    Unary {
        op: FormalUnOp,
        expr: Box<FormalExpr>,
    },
    Binary {
        op: FormalBinOp,
        lhs: Box<FormalExpr>,
        rhs: Box<FormalExpr>,
    },
    If {
        cond: Box<FormalExpr>,
        then_br: Box<FormalExpr>,
        else_br: Box<FormalExpr>,
    },
    Field {
        base: Box<FormalExpr>,
        name: String,
    },
    Deref(Box<FormalExpr>),
    Index {
        base: Box<FormalExpr>,
        index: Box<FormalExpr>,
    },
    Slice {
        base: Box<FormalExpr>,
        start: Option<Box<FormalExpr>>,
        end: Option<Box<FormalExpr>>,
    },
    Call {
        callee: String,
        args: Vec<FormalExpr>,
    },
    MethodCall {
        receiver: Box<FormalExpr>,
        method: String,
        args: Vec<FormalExpr>,
    },
    Lambda {
        params: Vec<String>,
        body: Box<FormalExpr>,
    },
    Old(Box<FormalExpr>),
    Final(Box<FormalExpr>),
    Contribution(Box<FormalExpr>),
    Quant {
        kind: FormalQuant,
        var: String,
        ty: String,
        body: Box<FormalExpr>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum GhostStmt {
    Assign {
        target: String,
        value: FormalExpr,
    },
    OrAssign {
        target: String,
        value: FormalExpr,
    },
    AddAssign {
        target: String,
        value: FormalExpr,
    },
    Assert(FormalExpr),
    Consume(FormalExpr),
    If {
        cond: FormalExpr,
        then_stmts: Vec<GhostStmt>,
        else_stmts: Vec<GhostStmt>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct AfterClause {
    pub phase: AfterPhase,
    pub callee: String,
    pub args: Vec<String>,
    pub ret: Option<String>,
    pub stmts: Vec<GhostStmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProofStep {
    Refl,
    Smt,
    Induct {
        var: String,
        base: Vec<ProofStep>,
        step: Vec<ProofStep>,
    },
    Cases {
        expr: FormalExpr,
        branches: Vec<(String, Vec<ProofStep>)>,
    },
    Rw {
        lemma: String,
        reverse: bool,
    },
    Apply {
        lemma: String,
        args: Vec<FormalExpr>,
    },
    UseIh {
        args: Vec<FormalExpr>,
    },
    Have {
        name: String,
        prop: FormalExpr,
        by: Vec<ProofStep>,
    },
    Calc(Vec<FormalExpr>),
    Consume(FormalExpr),
    Assert(FormalExpr),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormalClause {
    Requires(FormalExpr),
    Ensures(FormalExpr),
    EnsuresCancel(FormalExpr),
    Invariant(FormalExpr),
    Decreases(FormalExpr),
    NoTrap,
    NoAlloc,
    NoOom,
    Stable(FormalExpr),
    Reason(String),
    GhostLet {
        name: String,
        value: FormalExpr,
    },
    GhostVar {
        name: String,
        value: FormalExpr,
    },
    After(AfterClause),
    Satisfies {
        target: String,
        protocol: String,
        args: Vec<(String, FormalExpr)>,
    },
    ProofBlock(Vec<ProofStep>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpecDecl {
    pub target: Vec<String>,
    pub clauses: Vec<FormalClause>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InvDecl {
    pub target: Vec<String>,
    pub clauses: Vec<FormalClause>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelFnDecl {
    pub name: String,
    pub generics: Vec<String>,
    pub params: Vec<(String, String)>,
    pub return_ty: Option<String>,
    pub body: Option<FormalExpr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LemmaDecl {
    pub name: String,
    pub generics: Vec<String>,
    pub params: Vec<(String, String)>,
    pub return_ty: Option<String>,
    pub decreases: Option<FormalExpr>,
    pub requires: Vec<FormalExpr>,
    pub ensures: Vec<FormalExpr>,
    pub proof: Vec<ProofStep>,
    pub body_expr: Option<FormalExpr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LawDecl {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub prop: FormalExpr,
    pub proof: Vec<ProofStep>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolDecl {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub clauses: Vec<FormalClause>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProofDecl {
    pub target: Vec<String>,
    pub clauses: Vec<FormalClause>,
    pub steps: Vec<ProofStep>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AxiomDecl {
    pub reason: String,
    pub name: String,
    pub params: Vec<(String, String)>,
    pub prop: FormalExpr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GhostStructDecl {
    pub linear: bool,
    pub name: String,
    pub fields: Vec<(String, String)>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormalDecl {
    Spec(SpecDecl),
    Inv(InvDecl),
    Model(ModelFnDecl),
    Lemma(LemmaDecl),
    Law(LawDecl),
    Protocol(ProtocolDecl),
    Proof(ProofDecl),
    Axiom(AxiomDecl),
    GhostStruct(GhostStructDecl),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormalStmtNode {
    Proof(Vec<ProofStep>),
    Invariant(FormalExpr),
    Assert(FormalExpr),
    Reason(String),
    Decreases(FormalExpr),
    Ghost(Vec<GhostStmt>),
}

// ---- Zero-Impact Erasure (`zil-typeck` fast path) ---------------------------

/// Strips every formal declaration/statement and every contextual `ghost`
/// parameter, struct field, call argument, and record-literal field from `module`,
/// preserving exact original `Span`s on every remaining node.
pub fn strip_formal_and_ghost(module: &Module) -> Module {
    if !module.has_formal_or_ghost {
        return module.clone();
    }
    Module {
        id: module.id,
        items: strip_items(&module.items),
        span: module.span,
        has_formal_or_ghost: false,
    }
}

fn strip_items(items: &[Item]) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let ItemKind::Meta(
            MetaItem::Formal(_) | MetaItem::Spec { .. } | MetaItem::Proof { .. },
        ) = &item.kind
        {
            continue;
        }
        out.push(strip_item(item));
    }
    out
}

fn strip_item(item: &Item) -> Item {
    let kind = match &item.kind {
        ItemKind::Import(i) => ItemKind::Import(i.clone()),
        ItemKind::Function(f) => ItemKind::Function(strip_function(f)),
        ItemKind::Aggregate(a) => ItemKind::Aggregate(strip_aggregate(a)),
        ItemKind::Enum(e) => ItemKind::Enum(strip_enum(e)),
        ItemKind::Trait(t) => ItemKind::Trait(strip_trait(t)),
        ItemKind::Impl(i) => ItemKind::Impl(strip_impl(i)),
        ItemKind::TypeAlias(ta) => ItemKind::TypeAlias(ta.clone()),
        ItemKind::Const(c) => ItemKind::Const(ast::ConstDecl {
            name: c.name.clone(),
            ty: c.ty.clone(),
            value: c.value.as_ref().map(strip_expr),
        }),
        ItemKind::Extern {
            abi,
            trusted,
            function,
        } => ItemKind::Extern {
            abi: abi.clone(),
            trusted: *trusted,
            function: strip_function(function),
        },
        ItemKind::Meta(m) => ItemKind::Meta(match m {
            MetaItem::If {
                condition,
                then_items,
                else_items,
            } => MetaItem::If {
                condition: strip_expr(condition),
                then_items: strip_items(then_items),
                else_items: strip_items(else_items),
            },
            MetaItem::For {
                binding,
                iterable,
                items,
            } => MetaItem::For {
                binding: binding.clone(),
                iterable: strip_expr(iterable),
                items: strip_items(items),
            },
            MetaItem::Emit(e) => MetaItem::Emit(strip_expr(e)),
            MetaItem::Spec {
                name,
                assume,
                body,
                span,
            } => MetaItem::Spec {
                name: name.clone(),
                assume: *assume,
                body: body.clone(),
                span: *span,
            },
            MetaItem::Proof { name, body, span } => MetaItem::Proof {
                name: name.clone(),
                body: body.clone(),
                span: *span,
            },
            MetaItem::Formal(f) => MetaItem::Formal(f.clone()),
        }),
    };
    Item {
        kind,
        attributes: item.attributes.clone(),
        public: item.public,
        span: item.span,
    }
}

fn strip_function(f: &Function) -> Function {
    let params: Vec<Param> = f.params.iter().filter(|p| !p.ghost).cloned().collect();
    let body = match &f.body {
        FunctionBody::Block(b) => FunctionBody::Block(strip_block(b)),
        FunctionBody::Expression(e) => FunctionBody::Expression(strip_expr(e)),
        FunctionBody::Declaration => FunctionBody::Declaration,
    };
    Function {
        semantic: f.semantic,
        name: f.name.clone(),
        generics: f.generics.clone(),
        params,
        return_type: f.return_type.clone(),
        where_clause: f.where_clause.clone(),
        with_contract: f.with_contract.clone(),
        body,
        span: f.span,
    }
}

fn strip_aggregate(a: &Aggregate) -> Aggregate {
    let fields: Vec<Field> = a
        .fields
        .iter()
        .filter(|f| !f.ghost)
        .map(|f| Field {
            name: f.name.clone(),
            ty: f.ty.clone(),
            default: f.default.as_ref().map(strip_expr),
            public: f.public,
            ghost: false,
            attributes: f.attributes.clone(),
            span: f.span,
        })
        .collect();
    Aggregate {
        kind: a.kind,
        scope_addr: a.scope_addr,
        name: a.name.clone(),
        generics: a.generics.clone(),
        fields,
        methods: strip_items(&a.methods),
    }
}

fn strip_enum(e: &EnumDecl) -> EnumDecl {
    let variants = e
        .variants
        .iter()
        .map(|v| Variant {
            name: v.name.clone(),
            fields: match &v.fields {
                VariantFields::Unit => VariantFields::Unit,
                VariantFields::Tuple(ts) => VariantFields::Tuple(ts.clone()),
                VariantFields::Record(fs) => VariantFields::Record(
                    fs.iter()
                        .filter(|f| !f.ghost)
                        .map(|f| Field {
                            name: f.name.clone(),
                            ty: f.ty.clone(),
                            default: f.default.as_ref().map(strip_expr),
                            public: f.public,
                            ghost: false,
                            attributes: f.attributes.clone(),
                            span: f.span,
                        })
                        .collect(),
                ),
            },
            attributes: v.attributes.clone(),
            span: v.span,
        })
        .collect();
    EnumDecl {
        name: e.name.clone(),
        generics: e.generics.clone(),
        variants,
    }
}

fn strip_trait(t: &TraitDecl) -> TraitDecl {
    TraitDecl {
        name: t.name.clone(),
        generics: t.generics.clone(),
        bounds: t.bounds.clone(),
        members: strip_items(&t.members),
    }
}

fn strip_impl(i: &ImplBlock) -> ImplBlock {
    ImplBlock {
        generics: i.generics.clone(),
        negative: i.negative,
        trait_type: i.trait_type.clone(),
        target: i.target.clone(),
        receiver_default: i.receiver_default.clone(),
        where_clause: i.where_clause.clone(),
        members: strip_items(&i.members),
    }
}

fn strip_block(b: &Block) -> Block {
    let mut stmts = Vec::with_capacity(b.statements.len());
    for s in &b.statements {
        if let StmtKind::Meta(MetaStatement::Formal(_)) = &s.kind {
            continue;
        }
        stmts.push(strip_stmt(s));
    }
    Block {
        statements: stmts,
        tail: b.tail.as_ref().map(|t| Box::new(strip_expr(t))),
        span: b.span,
    }
}

fn strip_condition(c: &ast::Condition) -> ast::Condition {
    match c {
        ast::Condition::Expression(e) => ast::Condition::Expression(strip_expr(e)),
        ast::Condition::Let { pattern, value } => ast::Condition::Let {
            pattern: pattern.clone(),
            value: strip_expr(value),
        },
    }
}

fn strip_stmt(s: &Stmt) -> Stmt {
    let kind = match &s.kind {
        StmtKind::Empty => StmtKind::Empty,
        StmtKind::Binding {
            mutable,
            pattern,
            ty,
            value,
        } => StmtKind::Binding {
            mutable: *mutable,
            pattern: pattern.clone(),
            ty: ty.clone(),
            value: strip_expr(value),
        },
        StmtKind::Discard(e) => StmtKind::Discard(strip_expr(e)),
        StmtKind::Defer(b) => StmtKind::Defer(strip_block(b)),
        StmtKind::Assign { target, op, value } => StmtKind::Assign {
            target: strip_expr(target),
            op: *op,
            value: strip_expr(value),
        },
        StmtKind::CoalesceAssign { target, value } => StmtKind::CoalesceAssign {
            target: strip_expr(target),
            value: strip_expr(value),
        },
        StmtKind::XorAssign { target, value } => StmtKind::XorAssign {
            target: strip_expr(target),
            value: strip_expr(value),
        },
        StmtKind::Expression { expr, has_semi } => StmtKind::Expression {
            expr: strip_expr(expr),
            has_semi: *has_semi,
        },
        StmtKind::Meta(m) => StmtKind::Meta(match m {
            MetaStatement::If {
                condition,
                then_body,
                else_body,
            } => MetaStatement::If {
                condition: strip_expr(condition),
                then_body: strip_block(then_body),
                else_body: else_body.as_ref().map(strip_block),
            },
            MetaStatement::For {
                binding,
                iterable,
                body,
            } => MetaStatement::For {
                binding: binding.clone(),
                iterable: strip_expr(iterable),
                body: strip_block(body),
            },
            MetaStatement::Emit(e) => MetaStatement::Emit(strip_expr(e)),
            MetaStatement::Formal(f) => MetaStatement::Formal(f.clone()),
        }),
    };
    Stmt {
        kind,
        span: s.span,
        semantic: s.semantic,
    }
}

fn strip_args(args: &[Argument]) -> Vec<Argument> {
    args.iter()
        .filter(|a| !a.ghost)
        .map(|a| Argument {
            spread: a.spread,
            ghost: false,
            value: strip_expr(&a.value),
            span: a.span,
        })
        .collect()
}

fn strip_chain_step(step: &ast::ChainStep) -> ast::ChainStep {
    match step {
        ast::ChainStep::Member {
            member,
            optional,
            span,
        } => ast::ChainStep::Member {
            member: member.clone(),
            optional: *optional,
            span: *span,
        },
        ast::ChainStep::Index {
            index,
            optional,
            span,
        } => ast::ChainStep::Index {
            index: Box::new(strip_expr(index)),
            optional: *optional,
            span: *span,
        },
        ast::ChainStep::Slice {
            start,
            end,
            inclusive,
            optional,
            span,
        } => ast::ChainStep::Slice {
            start: start.as_ref().map(|x| Box::new(strip_expr(x))),
            end: end.as_ref().map(|x| Box::new(strip_expr(x))),
            inclusive: *inclusive,
            optional: *optional,
            span: *span,
        },
        ast::ChainStep::Call {
            arguments,
            optional,
            span,
        } => ast::ChainStep::Call {
            arguments: strip_args(arguments),
            optional: *optional,
            span: *span,
        },
        ast::ChainStep::TypeApply { arguments, span } => ast::ChainStep::TypeApply {
            arguments: arguments.clone(),
            span: *span,
        },
        ast::ChainStep::NumericCast {
            target,
            target_span,
            span,
        } => ast::ChainStep::NumericCast {
            target: target.clone(),
            target_span: *target_span,
            span: *span,
        },
        ast::ChainStep::Propagate { span } => ast::ChainStep::Propagate { span: *span },
        ast::ChainStep::Deref { span } => ast::ChainStep::Deref { span: *span },
        ast::ChainStep::Borrow { unique, span } => ast::ChainStep::Borrow {
            unique: *unique,
            span: *span,
        },
        ast::ChainStep::AddrOf { write, span } => ast::ChainStep::AddrOf {
            write: *write,
            span: *span,
        },
        ast::ChainStep::Place { scope, span } => ast::ChainStep::Place {
            scope: scope.clone(),
            span: *span,
        },
    }
}

fn strip_expr(e: &Expr) -> Expr {
    let kind = match &e.kind {
        ExprKind::Literal(l) => ExprKind::Literal(l.clone()),
        ExprKind::Name(n) => ExprKind::Name(n.clone()),
        ExprKind::ReceiverMember(m) => ExprKind::ReceiverMember(m.clone()),
        ExprKind::Group(inner) => ExprKind::Group(Box::new(strip_expr(inner))),
        ExprKind::Ascribed { ty, value } => ExprKind::Ascribed {
            ty: ty.clone(),
            value: Box::new(strip_expr(value)),
        },
        ExprKind::Tuple(items) => ExprKind::Tuple(items.iter().map(strip_expr).collect()),
        ExprKind::Array(items) => ExprKind::Array(items.iter().map(strip_expr).collect()),
        ExprKind::ArrayRepeat { value, length } => ExprKind::ArrayRepeat {
            value: Box::new(strip_expr(value)),
            length: Box::new(strip_expr(length)),
        },
        ExprKind::Not { expr } => ExprKind::Not {
            expr: Box::new(strip_expr(expr)),
        },
        ExprKind::Neg { expr } => ExprKind::Neg {
            expr: Box::new(strip_expr(expr)),
        },
        ExprKind::Borrow { expr, unique } => ExprKind::Borrow {
            expr: Box::new(strip_expr(expr)),
            unique: *unique,
        },
        ExprKind::Deref { expr } => ExprKind::Deref {
            expr: Box::new(strip_expr(expr)),
        },
        ExprKind::Place { expr, scope } => ExprKind::Place {
            expr: Box::new(strip_expr(expr)),
            scope: scope.clone(),
        },
        ExprKind::AddrOf { expr, write } => ExprKind::AddrOf {
            expr: Box::new(strip_expr(expr)),
            write: *write,
        },
        ExprKind::Propagate { expr } => ExprKind::Propagate {
            expr: Box::new(strip_expr(expr)),
        },
        ExprKind::OptionalChain { expr, postfix } => ExprKind::OptionalChain {
            expr: Box::new(strip_expr(expr)),
            postfix: postfix.iter().map(strip_chain_step).collect(),
        },
        ExprKind::Coalesce { expr, else_expr } => ExprKind::Coalesce {
            expr: Box::new(strip_expr(expr)),
            else_expr: Box::new(strip_expr(else_expr)),
        },
        ExprKind::Xor { left, right } => ExprKind::Xor {
            left: Box::new(strip_expr(left)),
            right: Box::new(strip_expr(right)),
        },
        ExprKind::Binary { op, left, right } => ExprKind::Binary {
            op: *op,
            left: Box::new(strip_expr(left)),
            right: Box::new(strip_expr(right)),
        },
        ExprKind::Pipeline { input, target } => ExprKind::Pipeline {
            input: Box::new(strip_expr(input)),
            target: Box::new(strip_expr(target)),
        },
        ExprKind::Match { value, arms } => ExprKind::Match {
            value: Box::new(strip_expr(value)),
            arms: arms
                .iter()
                .map(|arm| ast::MatchArm {
                    pattern: arm.pattern.clone(),
                    guard: arm.guard.as_ref().map(strip_expr),
                    body: strip_expr(&arm.body),
                    span: arm.span,
                })
                .collect(),
        },
        ExprKind::Member { object, member } => ExprKind::Member {
            object: Box::new(strip_expr(object)),
            member: member.clone(),
        },
        ExprKind::TypeApply { callee, arguments } => ExprKind::TypeApply {
            callee: Box::new(strip_expr(callee)),
            arguments: arguments.clone(),
        },
        ExprKind::NumericCast {
            expr,
            target,
            target_span,
        } => ExprKind::NumericCast {
            expr: Box::new(strip_expr(expr)),
            target: target.clone(),
            target_span: *target_span,
        },
        ExprKind::Call { callee, arguments } => ExprKind::Call {
            callee: Box::new(strip_expr(callee)),
            arguments: strip_args(arguments),
        },
        ExprKind::Index { object, index } => ExprKind::Index {
            object: Box::new(strip_expr(object)),
            index: Box::new(strip_expr(index)),
        },
        ExprKind::Slice {
            object,
            start,
            end,
            inclusive,
        } => ExprKind::Slice {
            object: Box::new(strip_expr(object)),
            start: start.as_ref().map(|x| Box::new(strip_expr(x))),
            end: end.as_ref().map(|x| Box::new(strip_expr(x))),
            inclusive: *inclusive,
        },
        ExprKind::Record { ty, base, fields } => ExprKind::Record {
            ty: ty.as_ref().map(|t| Box::new(strip_expr(t))),
            base: base.as_ref().map(|b| Box::new(strip_expr(b))),
            fields: fields
                .iter()
                .filter(|rf| !rf.ghost)
                .map(|rf| RecordField {
                    name: rf.name.clone(),
                    value: rf.value.as_ref().map(strip_expr),
                    ghost: false,
                    span: rf.span,
                })
                .collect(),
        },
        ExprKind::Closure {
            context,
            move_capture,
            params,
            return_type,
            body,
        } => ExprKind::Closure {
            context: *context,
            move_capture: *move_capture,
            params: params.clone(),
            return_type: return_type.clone(),
            body: Box::new(strip_expr(body)),
        },
        ExprKind::If {
            condition,
            then_body,
            else_body,
        } => ExprKind::If {
            condition: Box::new(strip_condition(condition)),
            then_body: strip_block(then_body),
            else_body: else_body.as_ref().map(|x| Box::new(strip_expr(x))),
        },
        ExprKind::While {
            label,
            condition,
            body,
        } => ExprKind::While {
            label: label.clone(),
            condition: Box::new(strip_condition(condition)),
            body: strip_block(body),
        },
        ExprKind::For {
            label,
            pattern,
            iterable,
            body,
        } => ExprKind::For {
            label: label.clone(),
            pattern: pattern.clone(),
            iterable: Box::new(strip_expr(iterable)),
            body: strip_block(body),
        },
        ExprKind::Loop { label, body } => ExprKind::Loop {
            label: label.clone(),
            body: strip_block(body),
        },
        ExprKind::Unsafe(b) => ExprKind::Unsafe(strip_block(b)),
        ExprKind::Merge { label, scope, body } => ExprKind::Merge {
            label: label.clone(),
            scope: scope.clone(),
            body: strip_block(body),
        },
        ExprKind::Go { scope, body } => ExprKind::Go {
            scope: scope.clone(),
            body: match body {
                ast::GoBody::Expr(ex) => ast::GoBody::Expr(Box::new(strip_expr(ex))),
                ast::GoBody::Block(b) => ast::GoBody::Block(strip_block(b)),
            },
        },
        ExprKind::Select { arms } => ExprKind::Select {
            arms: arms
                .iter()
                .map(|a| ast::SelectArm {
                    pattern: a.pattern.clone(),
                    candidate: strip_expr(&a.candidate),
                    handler: strip_expr(&a.handler),
                    span: a.span,
                })
                .collect(),
        },
        ExprKind::SyncBlock { block } => ExprKind::SyncBlock {
            block: strip_block(block),
        },
        ExprKind::SerialBlock { scope, body } => ExprKind::SerialBlock {
            scope: scope.clone(),
            body: strip_block(body),
        },
        ExprKind::Block { label, block } => ExprKind::Block {
            label: label.clone(),
            block: strip_block(block),
        },
        ExprKind::Return(opt) => ExprKind::Return(opt.as_ref().map(|x| Box::new(strip_expr(x)))),
        ExprKind::Break { label, value } => ExprKind::Break {
            label: label.clone(),
            value: value.as_ref().map(|x| Box::new(strip_expr(x))),
        },
        ExprKind::Continue(l) => ExprKind::Continue(l.clone()),
        ExprKind::MetaEval(inner) => ExprKind::MetaEval(Box::new(strip_expr(inner))),
        ExprKind::MetaSplice(inner) => ExprKind::MetaSplice(Box::new(strip_expr(inner))),
        ExprKind::Quote { category, template } => ExprKind::Quote {
            category: *category,
            template: template.clone(),
        },
        ExprKind::MetaBlock { label, block } => ExprKind::MetaBlock {
            label: label.clone(),
            block: strip_block(block),
        },
        ExprKind::SyntaxExt { path, tree } => ExprKind::SyntaxExt {
            path: path.clone(),
            tree: tree.clone(),
        },
    };
    Expr {
        kind,
        span: e.span,
        semantic: e.semantic,
    }
}

// ---- Lazy On-Demand Formal Parser (called ONLY by `zil-prove`) --------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Int(i64),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Semi,
    Dot,
    DotDot,
    Arrow,
    FatArrow,
    DoubleArrow,
    Iff,
    PlusPlus,
    PlusEq,
    PipeEq,
    EqEq,
    BangEq,
    LtEq,
    GtEq,
    AndAnd,
    OrOr,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    Lt,
    Gt,
    Bang,
    Caret,
    Tilde,
    At,
    Hash,
    Pipe,
    Eof,
}

fn lex_formal(src: &str) -> Vec<Tok> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        // String literal
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            while i < n && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 1;
                    match bytes[i] {
                        b'n' => s.push('\n'),
                        b't' => s.push('\t'),
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        other => s.push(other as char),
                    }
                    i += 1;
                } else {
                    s.push(bytes[i] as char);
                    i += 1;
                }
            }
            if i < n {
                i += 1;
            }
            out.push(Tok::Str(s));
            continue;
        }
        // Integer literal
        if b.is_ascii_digit() {
            let start = i;
            while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
            let raw = src[start..i].replace('_', "");
            let v = raw.parse::<i64>().unwrap_or(0);
            out.push(Tok::Int(v));
            continue;
        }
        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[start..i].to_owned()));
            continue;
        }
        // Three-char operators
        if i + 2 < n {
            match &src[i..i + 3] {
                "==>" => {
                    out.push(Tok::DoubleArrow);
                    i += 3;
                    continue;
                }
                "<=>" => {
                    out.push(Tok::Iff);
                    i += 3;
                    continue;
                }
                _ => {}
            }
        }
        // Two-char operators
        if i + 1 < n {
            match &src[i..i + 2] {
                "->" => {
                    out.push(Tok::Arrow);
                    i += 2;
                    continue;
                }
                "=>" => {
                    out.push(Tok::FatArrow);
                    i += 2;
                    continue;
                }
                "++" => {
                    out.push(Tok::PlusPlus);
                    i += 2;
                    continue;
                }
                "+=" => {
                    out.push(Tok::PlusEq);
                    i += 2;
                    continue;
                }
                "|=" => {
                    out.push(Tok::PipeEq);
                    i += 2;
                    continue;
                }
                "==" => {
                    out.push(Tok::EqEq);
                    i += 2;
                    continue;
                }
                "!=" => {
                    out.push(Tok::BangEq);
                    i += 2;
                    continue;
                }
                "<=" => {
                    out.push(Tok::LtEq);
                    i += 2;
                    continue;
                }
                ">=" => {
                    out.push(Tok::GtEq);
                    i += 2;
                    continue;
                }
                "&&" => {
                    out.push(Tok::AndAnd);
                    i += 2;
                    continue;
                }
                "||" => {
                    out.push(Tok::OrOr);
                    i += 2;
                    continue;
                }
                ".." => {
                    out.push(Tok::DotDot);
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        let tok = match b {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b':' => Tok::Colon,
            b';' => Tok::Semi,
            b'.' => Tok::Dot,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'=' => Tok::Eq,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'!' => Tok::Bang,
            b'^' => Tok::Caret,
            b'~' => Tok::Tilde,
            b'@' => Tok::At,
            b'#' => Tok::Hash,
            b'|' => Tok::Pipe,
            _ => {
                i += 1;
                continue;
            }
        };
        out.push(tok);
        i += 1;
    }
    out.push(Tok::Eof);
    out
}

struct FParser {
    toks: Vec<Tok>,
    pos: usize,
    span: Span,
}

impl FParser {
    fn new(src: &str, span: Span) -> Self {
        Self {
            toks: lex_formal(src),
            pos: 0,
            span,
        }
    }
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }
    fn peek_at(&self, off: usize) -> &Tok {
        self.toks.get(self.pos + off).unwrap_or(&Tok::Eof)
    }
    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if matches!(self.peek(), Tok::Ident(s) if s == kw) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn err(&self, msg: impl Into<String>) -> FormalParseError {
        FormalParseError {
            message: msg.into(),
            span: self.span,
        }
    }
    fn expect(&mut self, t: &Tok) -> Result<(), FormalParseError> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(self.err(format!("expected {t:?}, found {:?}", self.peek())))
        }
    }
    fn expect_ident(&mut self) -> Result<String, FormalParseError> {
        match self.bump() {
            Tok::Ident(s) => Ok(s),
            other => Err(self.err(format!("expected identifier, found {other:?}"))),
        }
    }
    fn parse_path(&mut self) -> Result<Vec<String>, FormalParseError> {
        let mut p = vec![self.expect_ident()?];
        while self.eat(&Tok::Dot) {
            p.push(self.expect_ident()?);
        }
        Ok(p)
    }
    fn parse_generics(&mut self) -> Vec<String> {
        if !self.eat(&Tok::Lt) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut depth = 1usize;
        while depth > 0 && !matches!(self.peek(), Tok::Eof) {
            match self.bump() {
                Tok::Lt => depth += 1,
                Tok::Gt => depth -= 1,
                Tok::Ident(s) if depth == 1 => out.push(s),
                _ => {}
            }
        }
        out
    }
    fn parse_type_text(&mut self) -> String {
        let mut s = String::new();
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        while !matches!(self.peek(), Tok::Eof) {
            if angle == 0
                && paren == 0
                && bracket == 0
                && matches!(
                    self.peek(),
                    Tok::Comma | Tok::RParen | Tok::LBrace | Tok::Semi | Tok::Eq | Tok::FatArrow
                )
            {
                break;
            }
            match self.bump() {
                Tok::Ident(id) => s.push_str(&id),
                Tok::Int(v) => s.push_str(&v.to_string()),
                Tok::Lt => {
                    angle += 1;
                    s.push('<');
                }
                Tok::Gt => {
                    if angle == 0 {
                        break;
                    }
                    angle -= 1;
                    s.push('>');
                }
                Tok::LParen => {
                    paren += 1;
                    s.push('(');
                }
                Tok::RParen => {
                    if paren == 0 {
                        break;
                    }
                    paren -= 1;
                    s.push(')');
                }
                Tok::LBracket => {
                    bracket += 1;
                    s.push('[');
                }
                Tok::RBracket => {
                    if bracket == 0 {
                        break;
                    }
                    bracket -= 1;
                    s.push(']');
                }
                Tok::Dot => s.push('.'),
                Tok::Comma => s.push_str(", "),
                Tok::Caret => s.push('^'),
                Tok::Tilde => s.push('~'),
                Tok::At => s.push('@'),
                Tok::Arrow => s.push_str(" -> "),
                Tok::Colon => s.push_str(": "),
                Tok::EqEq => s.push_str(" == "),
                Tok::BangEq => s.push_str(" != "),
                Tok::LtEq => s.push_str(" <= "),
                Tok::GtEq => s.push_str(" >= "),
                Tok::PlusPlus => s.push_str(" ++ "),
                Tok::Plus => s.push_str(" + "),
                Tok::Minus => s.push_str(" - "),
                Tok::Star => s.push('*'),
                _ => {}
            }
        }
        s.trim().to_owned()
    }
    fn parse_params(&mut self) -> Result<Vec<(String, String)>, FormalParseError> {
        let mut out = Vec::new();
        if !self.eat(&Tok::LParen) {
            return Ok(out);
        }
        while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
            let _ghost = self.eat_kw("ghost");
            let name = self.expect_ident()?;
            let ty = if self.eat(&Tok::Colon) {
                self.parse_type_text()
            } else {
                let mut suffix = String::from("Self");
                if self.eat(&Tok::Caret) {
                    suffix.push('^');
                } else if self.eat(&Tok::Tilde) {
                    suffix.push('~');
                }
                suffix
            };
            out.push((name, ty));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RParen)?;
        Ok(out)
    }

    // ---- Expressions (standard precedence) ----------------------------------
    fn parse_expr(&mut self) -> Result<FormalExpr, FormalParseError> {
        self.parse_quant_or_if()
    }
    fn parse_quant_or_if(&mut self) -> Result<FormalExpr, FormalParseError> {
        if self.eat_kw("forall") || self.eat_kw("exists") {
            let kind = if matches!(self.toks.get(self.pos.saturating_sub(1)), Some(Tok::Ident(s)) if s == "forall")
            {
                FormalQuant::Forall
            } else {
                FormalQuant::Exists
            };
            let var = self.expect_ident()?;
            let ty = if self.eat(&Tok::Colon) {
                self.parse_type_text()
            } else {
                "Any".to_owned()
            };
            let _ = self.eat(&Tok::FatArrow) || self.eat(&Tok::Dot) || self.eat(&Tok::Comma);
            let body = self.parse_expr()?;
            return Ok(FormalExpr::Quant {
                kind,
                var,
                ty,
                body: Box::new(body),
            });
        }
        if self.eat_kw("if") {
            let cond = self.parse_expr()?;
            self.expect(&Tok::LBrace)?;
            let then_br = self.parse_expr()?;
            self.expect(&Tok::RBrace)?;
            self.eat_kw("else");
            self.expect(&Tok::LBrace)?;
            let else_br = self.parse_expr()?;
            self.expect(&Tok::RBrace)?;
            return Ok(FormalExpr::If {
                cond: Box::new(cond),
                then_br: Box::new(then_br),
                else_br: Box::new(else_br),
            });
        }
        // Single-param lambda `x => expr`
        if let Tok::Ident(p) = self.peek().clone()
            && *self.peek_at(1) == Tok::FatArrow
        {
            self.bump();
            self.bump();
            let body = self.parse_expr()?;
            return Ok(FormalExpr::Lambda {
                params: vec![p],
                body: Box::new(body),
            });
        }
        self.parse_iff()
    }
    fn parse_iff(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_implies()?;
        while self.eat(&Tok::Iff) {
            let rhs = self.parse_implies()?;
            lhs = FormalExpr::Binary {
                op: FormalBinOp::Iff,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_implies(&mut self) -> Result<FormalExpr, FormalParseError> {
        let lhs = self.parse_or()?;
        if self.eat(&Tok::DoubleArrow) || self.eat(&Tok::FatArrow) {
            let rhs = self.parse_implies()?;
            return Ok(FormalExpr::Binary {
                op: FormalBinOp::Implies,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        Ok(lhs)
    }
    fn parse_or(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_and()?;
        while self.eat(&Tok::OrOr) {
            let rhs = self.parse_and()?;
            lhs = FormalExpr::Binary {
                op: FormalBinOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_and(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_cmp()?;
        while self.eat(&Tok::AndAnd) {
            let rhs = self.parse_cmp()?;
            lhs = FormalExpr::Binary {
                op: FormalBinOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_cmp(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Tok::EqEq => FormalBinOp::Eq,
                Tok::BangEq => FormalBinOp::Ne,
                Tok::Lt => FormalBinOp::Lt,
                Tok::LtEq => FormalBinOp::Le,
                Tok::Gt => FormalBinOp::Gt,
                Tok::GtEq => FormalBinOp::Ge,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_concat()?;
            lhs = FormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_concat(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_add()?;
        while self.eat(&Tok::PlusPlus) {
            let rhs = self.parse_add()?;
            lhs = FormalExpr::Binary {
                op: FormalBinOp::Concat,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_add(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => FormalBinOp::Add,
                Tok::Minus => FormalBinOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = FormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_mul(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => FormalBinOp::Mul,
                Tok::Slash => FormalBinOp::Div,
                Tok::Percent => FormalBinOp::Mod,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = FormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<FormalExpr, FormalParseError> {
        if self.eat(&Tok::Bang) {
            let e = self.parse_unary()?;
            return Ok(FormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: Box::new(e),
            });
        }
        if self.eat(&Tok::Minus) {
            let e = self.parse_unary()?;
            return Ok(FormalExpr::Unary {
                op: FormalUnOp::Neg,
                expr: Box::new(e),
            });
        }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Result<FormalExpr, FormalParseError> {
        let mut base = self.parse_primary()?;
        loop {
            if self.eat(&Tok::Dot) {
                if self.eat(&Tok::Star) {
                    // `p.*` deref projection in logic view
                    base = FormalExpr::Deref(Box::new(base));
                    continue;
                }
                let member = match self.bump() {
                    Tok::Ident(s) => s,
                    Tok::Int(idx) => idx.to_string(),
                    other => return Err(self.err(format!("expected member, found {other:?}"))),
                };
                if self.eat(&Tok::LParen) {
                    let args = self.parse_expr_list(&Tok::RParen)?;
                    base = FormalExpr::MethodCall {
                        receiver: Box::new(base),
                        method: member,
                        args,
                    };
                } else {
                    base = FormalExpr::Field {
                        base: Box::new(base),
                        name: member,
                    };
                }
            } else if self.eat(&Tok::LBracket) {
                if self.eat(&Tok::DotDot) {
                    let end = if self.eat(&Tok::RBracket) {
                        None
                    } else {
                        let e = self.parse_expr()?;
                        self.expect(&Tok::RBracket)?;
                        Some(Box::new(e))
                    };
                    base = FormalExpr::Slice {
                        base: Box::new(base),
                        start: None,
                        end,
                    };
                } else {
                    let first = self.parse_expr()?;
                    if self.eat(&Tok::DotDot) {
                        let end = if self.eat(&Tok::RBracket) {
                            None
                        } else {
                            let e = self.parse_expr()?;
                            self.expect(&Tok::RBracket)?;
                            Some(Box::new(e))
                        };
                        base = FormalExpr::Slice {
                            base: Box::new(base),
                            start: Some(Box::new(first)),
                            end,
                        };
                    } else {
                        self.expect(&Tok::RBracket)?;
                        base = FormalExpr::Index {
                            base: Box::new(base),
                            index: Box::new(first),
                        };
                    }
                }
            } else if self.eat(&Tok::Caret) || self.eat(&Tok::Tilde) {
                // Borrow suffix in formal expressions (e.g. `req.query^`) is logically transparent.
                continue;
            } else {
                break;
            }
        }
        Ok(base)
    }
    fn parse_primary(&mut self) -> Result<FormalExpr, FormalParseError> {
        match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(FormalExpr::Int(v))
            }
            Tok::Str(s) => {
                self.bump();
                Ok(FormalExpr::Str(s))
            }
            Tok::LParen => {
                self.bump();
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            Tok::LBracket => {
                self.bump();
                if self.eat(&Tok::RBracket) {
                    return Ok(FormalExpr::EmptySeq);
                }
                let elems = self.parse_expr_list(&Tok::RBracket)?;
                Ok(FormalExpr::ListLit(elems))
            }
            Tok::Ident(name) => {
                self.bump();
                match name.as_str() {
                    "true" => Ok(FormalExpr::Bool(true)),
                    "false" => Ok(FormalExpr::Bool(false)),
                    "old" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(FormalExpr::Old(Box::new(inner)))
                    }
                    "final" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(FormalExpr::Final(Box::new(inner)))
                    }
                    "contribution" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(FormalExpr::Contribution(Box::new(inner)))
                    }
                    "empty" if self.eat(&Tok::LParen) => {
                        self.expect(&Tok::RParen)?;
                        Ok(FormalExpr::EmptySeq)
                    }
                    _ => {
                        if self.eat(&Tok::LParen) {
                            let args = self.parse_expr_list(&Tok::RParen)?;
                            Ok(FormalExpr::Call { callee: name, args })
                        } else {
                            Ok(FormalExpr::Ident(name))
                        }
                    }
                }
            }
            other => Err(self.err(format!("unexpected token in formal expression: {other:?}"))),
        }
    }
    fn parse_expr_list(&mut self, close: &Tok) -> Result<Vec<FormalExpr>, FormalParseError> {
        let mut out = Vec::new();
        while self.peek() != close && !matches!(self.peek(), Tok::Eof) {
            out.push(self.parse_expr()?);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(close)?;
        Ok(out)
    }

    // ---- Clauses & Ghost Statements -----------------------------------------
    fn parse_clauses_in_braces(&mut self) -> Result<Vec<FormalClause>, FormalParseError> {
        self.expect(&Tok::LBrace)?;
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            out.push(self.parse_clause()?);
            let _ = self.eat(&Tok::Semi);
        }
        self.expect(&Tok::RBrace)?;
        Ok(out)
    }
    fn parse_clause(&mut self) -> Result<FormalClause, FormalParseError> {
        if self.eat(&Tok::Hash) {
            if self.eat_kw("reason") {
                let text = match self.bump() {
                    Tok::Str(s) => s,
                    Tok::Ident(s) => s,
                    other => format!("{other:?}"),
                };
                return Ok(FormalClause::Reason(text));
            }
            if self.eat_kw("proof") {
                let steps = self.parse_proof_block()?;
                return Ok(FormalClause::ProofBlock(steps));
            }
            return Err(self.err("expected `#reason` or `#proof` inside formal block"));
        }
        if self.eat_kw("requires") {
            return Ok(FormalClause::Requires(self.parse_expr()?));
        }
        if self.eat_kw("ensures_cancel") {
            return Ok(FormalClause::EnsuresCancel(self.parse_expr()?));
        }
        if self.eat_kw("ensures") {
            // Check `ensures <target> satisfies <Proto>(k: v, ...)`
            if let Tok::Ident(target) = self.peek().clone()
                && matches!(self.peek_at(1), Tok::Ident(s) if s == "satisfies")
            {
                self.bump();
                self.bump();
                let protocol = self.expect_ident()?;
                let mut args = Vec::new();
                if self.eat(&Tok::LParen) {
                    while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
                        if let Tok::Ident(k) = self.peek().clone()
                            && *self.peek_at(1) == Tok::Colon
                        {
                            self.bump();
                            self.bump();
                            let v = self.parse_expr()?;
                            args.push((k, v));
                        } else {
                            let v = self.parse_expr()?;
                            args.push((format!("arg{}", args.len()), v));
                        }
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(&Tok::RParen)?;
                }
                return Ok(FormalClause::Satisfies {
                    target,
                    protocol,
                    args,
                });
            }
            return Ok(FormalClause::Ensures(self.parse_expr()?));
        }
        if self.eat_kw("invariant") {
            return Ok(FormalClause::Invariant(self.parse_expr()?));
        }
        if self.eat_kw("decreases") {
            return Ok(FormalClause::Decreases(self.parse_expr()?));
        }
        if self.eat_kw("no_trap") {
            return Ok(FormalClause::NoTrap);
        }
        if self.eat_kw("no_alloc") {
            return Ok(FormalClause::NoAlloc);
        }
        if self.eat_kw("no_oom") {
            return Ok(FormalClause::NoOom);
        }
        if self.eat_kw("stable") {
            return Ok(FormalClause::Stable(self.parse_expr()?));
        }
        if self.eat_kw("let") {
            let name = self.expect_ident()?;
            self.expect(&Tok::Eq)?;
            let value = self.parse_expr()?;
            return Ok(FormalClause::GhostLet { name, value });
        }
        if self.eat_kw("var") {
            let name = self.expect_ident()?;
            self.expect(&Tok::Eq)?;
            let value = self.parse_expr()?;
            return Ok(FormalClause::GhostVar { name, value });
        }
        if self.eat_kw("after") || self.eat_kw("after_body") || self.eat_kw("after_cleanup") {
            let prev = self.toks.get(self.pos.saturating_sub(1)).cloned();
            let mut phase = match prev {
                Some(Tok::Ident(ref s)) if s == "after_body" => AfterPhase::Body,
                Some(Tok::Ident(ref s)) if s == "after_cleanup" => AfterPhase::Cleanup,
                _ => AfterPhase::All,
            };
            if self.eat(&Tok::LBracket) {
                let _ = self.eat_kw("phase");
                let _ = self.eat(&Tok::Eq);
                let p = self.expect_ident()?;
                phase = match p.as_str() {
                    "body" => AfterPhase::Body,
                    "cleanup" => AfterPhase::Cleanup,
                    _ => AfterPhase::All,
                };
                self.expect(&Tok::RBracket)?;
            }
            let callee = self.expect_ident()?;
            let mut args = Vec::new();
            if self.eat(&Tok::LParen) {
                while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
                    args.push(self.expect_ident()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.expect(&Tok::RParen)?;
            }
            let ret = if self.eat(&Tok::Arrow) {
                Some(self.expect_ident()?)
            } else {
                None
            };
            let stmts = self.parse_ghost_block()?;
            return Ok(FormalClause::After(AfterClause {
                phase,
                callee,
                args,
                ret,
                stmts,
            }));
        }
        // Fallback: bare proposition expression treated as `Ensures` (e.g. inside `#inv`)
        Ok(FormalClause::Ensures(self.parse_expr()?))
    }

    fn parse_ghost_block(&mut self) -> Result<Vec<GhostStmt>, FormalParseError> {
        self.expect(&Tok::LBrace)?;
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            out.push(self.parse_ghost_stmt()?);
            let _ = self.eat(&Tok::Semi);
        }
        self.expect(&Tok::RBrace)?;
        Ok(out)
    }

    fn parse_ghost_stmt(&mut self) -> Result<GhostStmt, FormalParseError> {
        if self.eat_kw("assert") {
            return Ok(GhostStmt::Assert(self.parse_expr()?));
        }
        if self.eat_kw("consume") {
            return Ok(GhostStmt::Consume(self.parse_expr()?));
        }
        if self.eat_kw("if") {
            let cond = self.parse_expr()?;
            let then_stmts = self.parse_ghost_block()?;
            let else_stmts = if self.eat_kw("else") {
                self.parse_ghost_block()?
            } else {
                Vec::new()
            };
            return Ok(GhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            });
        }
        let target = self.expect_ident()?;
        if self.eat(&Tok::Eq) {
            Ok(GhostStmt::Assign {
                target,
                value: self.parse_expr()?,
            })
        } else if self.eat(&Tok::PipeEq) {
            Ok(GhostStmt::OrAssign {
                target,
                value: self.parse_expr()?,
            })
        } else if self.eat(&Tok::PlusEq) {
            Ok(GhostStmt::AddAssign {
                target,
                value: self.parse_expr()?,
            })
        } else {
            Err(self.err(format!(
                "expected assignment after `{target}` in ghost block"
            )))
        }
    }

    // ---- Proof Tactics ------------------------------------------------------
    fn parse_proof_block(&mut self) -> Result<Vec<ProofStep>, FormalParseError> {
        self.expect(&Tok::LBrace)?;
        let mut steps = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            steps.push(self.parse_proof_step()?);
            let _ = self.eat(&Tok::Semi);
        }
        self.expect(&Tok::RBrace)?;
        Ok(steps)
    }

    fn parse_proof_step(&mut self) -> Result<ProofStep, FormalParseError> {
        if self.eat_kw("refl") {
            return Ok(ProofStep::Refl);
        }
        if self.eat_kw("smt") {
            return Ok(ProofStep::Smt);
        }
        if self.eat_kw("induct") {
            let var = self.expect_ident()?;
            self.expect(&Tok::LBrace)?;
            let mut base = Vec::new();
            let mut step = Vec::new();
            while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                if self.eat_kw("base") || self.eat_kw("nil") || self.eat_kw("zero") {
                    let _ = self.eat(&Tok::FatArrow) || self.eat(&Tok::Colon);
                    base = if *self.peek() == Tok::LBrace {
                        self.parse_proof_block()?
                    } else {
                        vec![self.parse_proof_step()?]
                    };
                } else if self.eat_kw("step") || self.eat_kw("cons") || self.eat_kw("succ") {
                    let _ = self.eat(&Tok::FatArrow) || self.eat(&Tok::Colon);
                    step = if *self.peek() == Tok::LBrace {
                        self.parse_proof_block()?
                    } else {
                        vec![self.parse_proof_step()?]
                    };
                } else {
                    step.push(self.parse_proof_step()?);
                }
                let _ = self.eat(&Tok::Semi) || self.eat(&Tok::Comma);
            }
            self.expect(&Tok::RBrace)?;
            return Ok(ProofStep::Induct { var, base, step });
        }
        if self.eat_kw("cases") {
            let expr = self.parse_expr()?;
            self.expect(&Tok::LBrace)?;
            let mut branches = Vec::new();
            while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                let label = match self.bump() {
                    Tok::Ident(s) => s,
                    Tok::Int(n) => n.to_string(),
                    other => format!("{other:?}"),
                };
                let _ = self.eat(&Tok::FatArrow) || self.eat(&Tok::Colon);
                let body = if *self.peek() == Tok::LBrace {
                    self.parse_proof_block()?
                } else {
                    vec![self.parse_proof_step()?]
                };
                branches.push((label, body));
                let _ = self.eat(&Tok::Semi) || self.eat(&Tok::Comma);
            }
            self.expect(&Tok::RBrace)?;
            return Ok(ProofStep::Cases { expr, branches });
        }
        if self.eat_kw("rw") {
            let reverse = self.eat(&Tok::Arrow) || self.eat(&Tok::Minus);
            let lemma = self.expect_ident()?;
            return Ok(ProofStep::Rw { lemma, reverse });
        }
        if self.eat_kw("apply") {
            let lemma = self.expect_ident()?;
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(ProofStep::Apply { lemma, args });
        }
        if self.eat_kw("ih") {
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(ProofStep::UseIh { args });
        }
        if self.eat_kw("have") {
            let name = self.expect_ident()?;
            let _ = self.eat(&Tok::Colon);
            let prop = self.parse_expr()?;
            let by = if self.eat_kw("by") {
                if *self.peek() == Tok::LBrace {
                    self.parse_proof_block()?
                } else {
                    vec![self.parse_proof_step()?]
                }
            } else {
                vec![ProofStep::Smt]
            };
            return Ok(ProofStep::Have { name, prop, by });
        }
        if self.eat_kw("calc") {
            self.expect(&Tok::LBrace)?;
            let mut chain = Vec::new();
            while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                chain.push(self.parse_expr()?);
                let _ = self.eat(&Tok::Semi);
            }
            self.expect(&Tok::RBrace)?;
            return Ok(ProofStep::Calc(chain));
        }
        if self.eat_kw("consume") {
            return Ok(ProofStep::Consume(self.parse_expr()?));
        }
        if self.eat_kw("assert") {
            return Ok(ProofStep::Assert(self.parse_expr()?));
        }
        // Allow `lemma_name(args)` call as `Apply`
        if let Tok::Ident(lemma) = self.peek().clone() {
            self.bump();
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(ProofStep::Apply { lemma, args });
        }
        Err(self.err(format!("unexpected proof step token: {:?}", self.peek())))
    }
}

/// Lazily parses one `ast::FormalItem` into its named semantic `FormalDecl`.
/// Called ONLY by `zil-prove`; never invoked during normal `zil check`/`zil build`.
pub fn parse_formal_item(item: &ast::FormalItem) -> Result<FormalDecl, FormalParseError> {
    let mut p = FParser::new(&item.raw, item.span);
    match item.kind {
        ast::FormalItemKind::Spec => {
            let target = p.parse_path()?;
            let clauses = p.parse_clauses_in_braces()?;
            Ok(FormalDecl::Spec(SpecDecl {
                target,
                clauses,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Inv => {
            let target = p.parse_path()?;
            let clauses = p.parse_clauses_in_braces()?;
            Ok(FormalDecl::Inv(InvDecl {
                target,
                clauses,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Model => {
            let _ = p.eat_kw("fn");
            let name = p.expect_ident()?;
            let generics = p.parse_generics();
            let params = p.parse_params()?;
            let return_ty = if p.eat(&Tok::Arrow) {
                Some(p.parse_type_text())
            } else {
                None
            };
            let body = if p.eat(&Tok::LBrace) {
                let expr = p.parse_expr()?;
                p.expect(&Tok::RBrace)?;
                Some(expr)
            } else if p.eat(&Tok::FatArrow) {
                Some(p.parse_expr()?)
            } else {
                let _ = p.eat(&Tok::Semi);
                None
            };
            Ok(FormalDecl::Model(ModelFnDecl {
                name,
                generics,
                params,
                return_ty,
                body,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Lemma => {
            let _ = p.eat_kw("fn");
            let name = p.expect_ident()?;
            let generics = p.parse_generics();
            let params = p.parse_params()?;
            let return_ty = if p.eat(&Tok::Arrow) {
                Some(p.parse_type_text())
            } else {
                None
            };
            let mut decreases = None;
            let mut requires = Vec::new();
            let mut ensures = Vec::new();
            let mut proof = Vec::new();
            let mut body_expr = None;
            if *p.peek() == Tok::LBrace {
                // Distinguish structured clause block (`ensures`/`requires`/`decreases`/`#proof`)
                // from a direct proof-term expression (e.g. recursive `#lemma bad() -> Proof<False> { bad() }`).
                let looks_structured = matches!(
                    p.peek_at(1),
                    Tok::Ident(s) if matches!(
                        s.as_str(),
                        "requires" | "ensures" | "decreases" | "invariant" | "let" | "var"
                    )
                ) || *p.peek_at(1) == Tok::Hash;
                if looks_structured {
                    let clauses = p.parse_clauses_in_braces()?;
                    for c in clauses {
                        match c {
                            FormalClause::Decreases(e) => decreases = Some(e),
                            FormalClause::Requires(e) => requires.push(e),
                            FormalClause::Ensures(e) => ensures.push(e),
                            FormalClause::ProofBlock(steps) => proof.extend(steps),
                            _ => {}
                        }
                    }
                } else {
                    p.expect(&Tok::LBrace)?;
                    if !matches!(p.peek(), Tok::RBrace | Tok::Eof) {
                        body_expr = Some(p.parse_expr()?);
                    }
                    p.expect(&Tok::RBrace)?;
                }
            }
            Ok(FormalDecl::Lemma(LemmaDecl {
                name,
                generics,
                params,
                return_ty,
                decreases,
                requires,
                ensures,
                proof,
                body_expr,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Law => {
            let name = p.expect_ident()?;
            let params = p.parse_params()?;
            let mut proof = Vec::new();
            let prop = if p.eat(&Tok::Colon) {
                p.parse_expr()?
            } else if *p.peek() == Tok::LBrace {
                p.expect(&Tok::LBrace)?;
                let _ = p.eat_kw("ensures");
                let e = p.parse_expr()?;
                if p.eat(&Tok::Hash) && p.eat_kw("proof") {
                    proof = p.parse_proof_block()?;
                }
                p.expect(&Tok::RBrace)?;
                e
            } else {
                p.parse_expr()?
            };
            Ok(FormalDecl::Law(LawDecl {
                name,
                params,
                prop,
                proof,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Protocol => {
            let name = p.expect_ident()?;
            let _generics = p.parse_generics();
            let params = p.parse_params()?;
            let clauses = p.parse_clauses_in_braces()?;
            Ok(FormalDecl::Protocol(ProtocolDecl {
                name,
                params,
                clauses,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Proof => {
            let target = p.parse_path()?;
            let clauses = p.parse_clauses_in_braces()?;
            let mut steps = Vec::new();
            let mut kept = Vec::new();
            for c in clauses {
                if let FormalClause::ProofBlock(s) = c {
                    steps.extend(s);
                } else {
                    kept.push(c);
                }
            }
            Ok(FormalDecl::Proof(ProofDecl {
                target,
                clauses: kept,
                steps,
                span: item.span,
            }))
        }
        ast::FormalItemKind::Axiom => {
            let reason = if let Tok::Str(s) = p.peek().clone() {
                p.bump();
                s
            } else if p.eat(&Tok::LParen) {
                let s = match p.bump() {
                    Tok::Str(s) => s,
                    Tok::Ident(s) => s,
                    _ => "unspecified".to_owned(),
                };
                let _ = p.eat(&Tok::RParen);
                s
            } else {
                "external axiom".to_owned()
            };
            let _ = p.eat_kw("fn");
            let name = p.expect_ident()?;
            let params = p.parse_params()?;
            let prop = if p.eat(&Tok::Colon) || p.eat(&Tok::Arrow) {
                p.parse_expr()?
            } else if *p.peek() == Tok::LBrace {
                p.expect(&Tok::LBrace)?;
                let _ = p.eat_kw("ensures");
                let e = p.parse_expr()?;
                p.expect(&Tok::RBrace)?;
                e
            } else {
                FormalExpr::Bool(true)
            };
            Ok(FormalDecl::Axiom(AxiomDecl {
                reason,
                name,
                params,
                prop,
                span: item.span,
            }))
        }
        ast::FormalItemKind::GhostStruct => {
            let linear = p.eat_kw("linear");
            let _ = p.eat_kw("struct");
            let name = p.expect_ident()?;
            let mut fields = Vec::new();
            if p.eat(&Tok::LBrace) {
                while !matches!(p.peek(), Tok::RBrace | Tok::Eof) {
                    if p.eat(&Tok::Semi) {
                        continue;
                    }
                    let fname = p.expect_ident()?;
                    p.expect(&Tok::Colon)?;
                    let fty = p.parse_type_text();
                    fields.push((fname, fty));
                    let _ = p.eat(&Tok::Semi) || p.eat(&Tok::Comma);
                }
                p.expect(&Tok::RBrace)?;
            }
            Ok(FormalDecl::GhostStruct(GhostStructDecl {
                linear,
                name,
                fields,
                span: item.span,
            }))
        }
    }
}

/// Lazily parses one `ast::FormalStmt` inside a function body into its named AST.
pub fn parse_formal_stmt(stmt: &ast::FormalStmt) -> Result<FormalStmtNode, FormalParseError> {
    let mut p = FParser::new(&stmt.raw, stmt.span);
    match stmt.kind {
        ast::FormalStmtKind::Proof => {
            let steps = if *p.peek() == Tok::LBrace {
                p.parse_proof_block()?
            } else {
                vec![p.parse_proof_step()?]
            };
            Ok(FormalStmtNode::Proof(steps))
        }
        ast::FormalStmtKind::Invariant => Ok(FormalStmtNode::Invariant(p.parse_expr()?)),
        ast::FormalStmtKind::Assert => Ok(FormalStmtNode::Assert(p.parse_expr()?)),
        ast::FormalStmtKind::Reason => {
            let text = match p.bump() {
                Tok::Str(s) => s,
                Tok::Ident(s) => s,
                _ => stmt.raw.trim().to_owned(),
            };
            Ok(FormalStmtNode::Reason(text))
        }
        ast::FormalStmtKind::Decreases => Ok(FormalStmtNode::Decreases(p.parse_expr()?)),
        ast::FormalStmtKind::Ghost => {
            let stmts = if *p.peek() == Tok::LBrace {
                p.parse_ghost_block()?
            } else {
                vec![p.parse_ghost_stmt()?]
            };
            Ok(FormalStmtNode::Ghost(stmts))
        }
    }
}

/// Converts a parsed `MetaItem` (either rich `MetaItem::Formal` or 0.10 anchor
/// `MetaItem::Spec` / `MetaItem::Proof`) into its canonical `FormalItem` representation
/// using the module's raw source text when available.
pub fn meta_item_to_formal_item(meta: &MetaItem, source_text: &str) -> Option<ast::FormalItem> {
    match meta {
        MetaItem::Formal(f) => Some(f.clone()),
        MetaItem::Spec {
            name,
            assume,
            body,
            span,
        } => {
            let body_raw = source_text
                .get(body.span.start..body.span.end)
                .map(str::to_owned)
                .unwrap_or_else(|| render_token_tree(body));
            if *assume {
                let n = name.as_deref().unwrap_or("assumed_spec");
                Some(ast::FormalItem {
                    kind: ast::FormalItemKind::Axiom,
                    raw: format!("\"external #spec assume\" {n}() {body_raw}"),
                    span: *span,
                })
            } else {
                let raw = match name {
                    Some(n) => format!("{n} {body_raw}"),
                    None => body_raw,
                };
                Some(ast::FormalItem {
                    kind: ast::FormalItemKind::Spec,
                    raw,
                    span: *span,
                })
            }
        }
        MetaItem::Proof { name, body, span } => {
            let body_raw = source_text
                .get(body.span.start..body.span.end)
                .map(str::to_owned)
                .unwrap_or_else(|| render_token_tree(body));
            let raw = match name {
                Some(n) => format!("{n} {body_raw}"),
                None => body_raw,
            };
            Some(ast::FormalItem {
                kind: ast::FormalItemKind::Proof,
                raw,
                span: *span,
            })
        }
        MetaItem::If { .. } | MetaItem::For { .. } | MetaItem::Emit(_) => None,
    }
}

fn render_token_tree(tree: &ast::TokenTree) -> String {
    let (open, close) = match tree.delimiter {
        ast::Delimiter::Parenthesis => ('(', ')'),
        ast::Delimiter::Bracket => ('[', ']'),
        ast::Delimiter::Brace => ('{', '}'),
    };
    let mut out = String::new();
    out.push(open);
    for (idx, entry) in tree.children.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        match entry {
            ast::TokenTreeEntry::Token { text, .. } => out.push_str(text),
            ast::TokenTreeEntry::Tree(sub) => out.push_str(&render_token_tree(sub)),
        }
    }
    out.push(close);
    out
}

/// Parses a `.zilp` proof sidecar file into its `FormalItem` declarations.
/// Sidecar files MUST contain only formal items (never runtime functions/structs/externs/axioms
/// — orphan/axiom restriction is enforced by `zil-prove`).
pub fn parse_zilp_source(
    source: &zil_base::SourceUnit,
) -> Result<Vec<ast::FormalItem>, Vec<zil_base::Diagnostic>> {
    let parsed = crate::parse(source);
    if !parsed.is_ok() {
        return Err(parsed.diagnostics);
    }
    let mut out = Vec::new();
    for item in parsed.module.items {
        if let ItemKind::Meta(meta) = &item.kind
            && let Some(f) = meta_item_to_formal_item(meta, &source.text)
        {
            out.push(f);
            continue;
        }
        return Err(vec![zil_base::Diagnostic::error(
            zil_base::Phase::Parse,
            "E-PROVE-SIDECAR-ITEM",
            Some(item.span),
            "`.zilp` sidecar files may only contain `#proof`, `#lemma`, `#spec`, or `#model` formal declarations",
        )]);
    }
    Ok(out)
}

/// Named token categories exposed to downstream refactoring queries over formal
/// declarations without leaking raw lexer `TokenKind` / `Symbol` internals outside `zil-syntax`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormalAtomKind {
    Ident,
    Hash,
    Dot,
    LParen,
    RParen,
    LBrace,
    Colon,
    Arrow,
    FatArrow,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormalAtom<'a> {
    pub kind: FormalAtomKind,
    pub span: Span,
    pub text: &'a str,
}

/// Lexes a formal declaration slice into non-trivia named [`FormalAtom`]s with
/// exact absolute UTF-8 byte spans in `file_id` (never returning comments or trivia).
pub fn scan_formal_atoms<'a>(
    file_id: zil_base::FileId,
    base_offset: usize,
    slice: &'a str,
) -> Vec<FormalAtom<'a>> {
    use crate::token::{Symbol, TokenKind};
    let unit =
        zil_base::SourceUnit::new(file_id, zil_base::ModuleId(0), "<formal>", slice.to_owned());
    let lexed = crate::lexer::lex(&unit);
    let mut out = Vec::with_capacity(lexed.tokens.len());
    for t in lexed.tokens {
        if t.is_trivia() || matches!(t.kind, TokenKind::Newline | TokenKind::Eof) {
            continue;
        }
        let Some(text) = slice.get(t.span.start..t.span.end) else {
            continue;
        };
        let kind = match t.kind {
            TokenKind::Identifier => FormalAtomKind::Ident,
            TokenKind::Symbol(Symbol::Hash) => FormalAtomKind::Hash,
            TokenKind::Symbol(Symbol::Dot) => FormalAtomKind::Dot,
            TokenKind::Symbol(Symbol::LParen) => FormalAtomKind::LParen,
            TokenKind::Symbol(Symbol::RParen) => FormalAtomKind::RParen,
            TokenKind::Symbol(Symbol::LBrace) => FormalAtomKind::LBrace,
            TokenKind::Symbol(Symbol::Colon) => FormalAtomKind::Colon,
            TokenKind::Symbol(Symbol::Arrow) => FormalAtomKind::Arrow,
            TokenKind::Symbol(Symbol::FatArrow) => FormalAtomKind::FatArrow,
            _ => FormalAtomKind::Other,
        };
        out.push(FormalAtom {
            kind,
            span: Span::new(
                file_id,
                base_offset + t.span.start,
                base_offset + t.span.end,
            ),
            text,
        });
    }
    out
}
