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

pub use crate::ast::FormalOrigin;
use crate::ast::{
    self, Aggregate, Argument, Block, EnumDecl, Expr, ExprKind, Field, Function, FunctionBody,
    ImplBlock, Item, ItemKind, MetaItem, MetaStatement, Module, Param, RecordField, Stmt, StmtKind,
    TraitDecl, Variant, VariantFields,
};
pub use crate::formal_int::FormalInt;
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
    WrappingNeg,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    WrappingAdd,
    WrappingSub,
    WrappingMul,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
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
    Int(FormalInt),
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
    Cast {
        expr: Box<FormalExpr>,
        ty: String,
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
    Terminates,
    Modifies(FormalExpr),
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
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub block_id: usize,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InvDecl {
    pub target: Vec<String>,
    pub clauses: Vec<FormalClause>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelFnDecl {
    pub name: String,
    pub generics: Vec<String>,
    pub params: Vec<(String, String)>,
    pub return_ty: Option<String>,
    pub body: Option<FormalExpr>,
    pub is_public: bool,
    pub origin: FormalOrigin,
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
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LawDecl {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub prop: FormalExpr,
    pub proof: Vec<ProofStep>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolDecl {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub clauses: Vec<FormalClause>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProofDecl {
    pub target: Vec<String>,
    pub clauses: Vec<FormalClause>,
    pub steps: Vec<ProofStep>,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AxiomDecl {
    pub reason: String,
    pub name: String,
    pub params: Vec<(String, String)>,
    pub prop: FormalExpr,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GhostStructDecl {
    pub linear: bool,
    pub name: String,
    pub fields: Vec<(String, String)>,
    pub is_public: bool,
    pub origin: FormalOrigin,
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

// ---- Spanned Formal AST (single parser source of truth for prover & IDE) ----

/// A parsed formal identifier carrying its exact UTF-8 source byte [`Span`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpannedIdent {
    pub name: String,
    pub span: Span,
}

/// A parsed formal type text together with every identifier token span inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpannedTypeText {
    pub text: String,
    pub idents: Vec<SpannedIdent>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedFormalExpr {
    Bool(bool, Span),
    Int(FormalInt, Span),
    Str(String, Span),
    Ident(SpannedIdent),
    EmptySeq(Span),
    ListLit(Vec<SpannedFormalExpr>),
    Unary {
        op: FormalUnOp,
        expr: Box<SpannedFormalExpr>,
    },
    Binary {
        op: FormalBinOp,
        lhs: Box<SpannedFormalExpr>,
        rhs: Box<SpannedFormalExpr>,
    },
    Cast {
        expr: Box<SpannedFormalExpr>,
        ty: SpannedTypeText,
    },
    If {
        cond: Box<SpannedFormalExpr>,
        then_br: Box<SpannedFormalExpr>,
        else_br: Box<SpannedFormalExpr>,
    },
    Field {
        base: Box<SpannedFormalExpr>,
        name: SpannedIdent,
    },
    Deref(Box<SpannedFormalExpr>),
    Index {
        base: Box<SpannedFormalExpr>,
        index: Box<SpannedFormalExpr>,
    },
    Slice {
        base: Box<SpannedFormalExpr>,
        start: Option<Box<SpannedFormalExpr>>,
        end: Option<Box<SpannedFormalExpr>>,
    },
    Call {
        callee: SpannedIdent,
        args: Vec<SpannedFormalExpr>,
    },
    MethodCall {
        receiver: Box<SpannedFormalExpr>,
        method: SpannedIdent,
        args: Vec<SpannedFormalExpr>,
    },
    Lambda {
        params: Vec<SpannedIdent>,
        body: Box<SpannedFormalExpr>,
    },
    Old(Box<SpannedFormalExpr>),
    Final(Box<SpannedFormalExpr>),
    Contribution(Box<SpannedFormalExpr>),
    Quant {
        kind: FormalQuant,
        var: SpannedIdent,
        ty: SpannedTypeText,
        body: Box<SpannedFormalExpr>,
    },
}

impl SpannedFormalExpr {
    pub fn into_unspanned(self) -> FormalExpr {
        match self {
            Self::Bool(b, _) => FormalExpr::Bool(b),
            Self::Int(v, _) => FormalExpr::Int(v),
            Self::Str(s, _) => FormalExpr::Str(s),
            Self::Ident(id) => FormalExpr::Ident(id.name),
            Self::EmptySeq(_) => FormalExpr::EmptySeq,
            Self::ListLit(xs) => {
                FormalExpr::ListLit(xs.into_iter().map(Self::into_unspanned).collect())
            }
            Self::Unary { op, expr } => FormalExpr::Unary {
                op,
                expr: Box::new(expr.into_unspanned()),
            },
            Self::Binary { op, lhs, rhs } => FormalExpr::Binary {
                op,
                lhs: Box::new(lhs.into_unspanned()),
                rhs: Box::new(rhs.into_unspanned()),
            },
            Self::Cast { expr, ty } => FormalExpr::Cast {
                expr: Box::new(expr.into_unspanned()),
                ty: ty.text,
            },
            Self::If {
                cond,
                then_br,
                else_br,
            } => FormalExpr::If {
                cond: Box::new(cond.into_unspanned()),
                then_br: Box::new(then_br.into_unspanned()),
                else_br: Box::new(else_br.into_unspanned()),
            },
            Self::Field { base, name } => FormalExpr::Field {
                base: Box::new(base.into_unspanned()),
                name: name.name,
            },
            Self::Deref(inner) => FormalExpr::Deref(Box::new(inner.into_unspanned())),
            Self::Index { base, index } => FormalExpr::Index {
                base: Box::new(base.into_unspanned()),
                index: Box::new(index.into_unspanned()),
            },
            Self::Slice { base, start, end } => FormalExpr::Slice {
                base: Box::new(base.into_unspanned()),
                start: start.map(|x| Box::new(x.into_unspanned())),
                end: end.map(|x| Box::new(x.into_unspanned())),
            },
            Self::Call { callee, args } => FormalExpr::Call {
                callee: callee.name,
                args: args.into_iter().map(Self::into_unspanned).collect(),
            },
            Self::MethodCall {
                receiver,
                method,
                args,
            } => FormalExpr::MethodCall {
                receiver: Box::new(receiver.into_unspanned()),
                method: method.name,
                args: args.into_iter().map(Self::into_unspanned).collect(),
            },
            Self::Lambda { params, body } => FormalExpr::Lambda {
                params: params.into_iter().map(|p| p.name).collect(),
                body: Box::new(body.into_unspanned()),
            },
            Self::Old(inner) => FormalExpr::Old(Box::new(inner.into_unspanned())),
            Self::Final(inner) => FormalExpr::Final(Box::new(inner.into_unspanned())),
            Self::Contribution(inner) => FormalExpr::Contribution(Box::new(inner.into_unspanned())),
            Self::Quant {
                kind,
                var,
                ty,
                body,
            } => FormalExpr::Quant {
                kind,
                var: var.name,
                ty: ty.text,
                body: Box::new(body.into_unspanned()),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedGhostStmt {
    Assign {
        target: SpannedIdent,
        value: SpannedFormalExpr,
    },
    OrAssign {
        target: SpannedIdent,
        value: SpannedFormalExpr,
    },
    AddAssign {
        target: SpannedIdent,
        value: SpannedFormalExpr,
    },
    Assert(SpannedFormalExpr),
    Consume(SpannedFormalExpr),
    If {
        cond: SpannedFormalExpr,
        then_stmts: Vec<SpannedGhostStmt>,
        else_stmts: Vec<SpannedGhostStmt>,
    },
}

impl SpannedGhostStmt {
    pub fn into_unspanned(self) -> GhostStmt {
        match self {
            Self::Assign { target, value } => GhostStmt::Assign {
                target: target.name,
                value: value.into_unspanned(),
            },
            Self::OrAssign { target, value } => GhostStmt::OrAssign {
                target: target.name,
                value: value.into_unspanned(),
            },
            Self::AddAssign { target, value } => GhostStmt::AddAssign {
                target: target.name,
                value: value.into_unspanned(),
            },
            Self::Assert(e) => GhostStmt::Assert(e.into_unspanned()),
            Self::Consume(e) => GhostStmt::Consume(e.into_unspanned()),
            Self::If {
                cond,
                then_stmts,
                else_stmts,
            } => GhostStmt::If {
                cond: cond.into_unspanned(),
                then_stmts: then_stmts.into_iter().map(Self::into_unspanned).collect(),
                else_stmts: else_stmts.into_iter().map(Self::into_unspanned).collect(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedAfterClause {
    pub phase: AfterPhase,
    pub callee: SpannedIdent,
    pub args: Vec<SpannedIdent>,
    pub ret: Option<SpannedIdent>,
    pub stmts: Vec<SpannedGhostStmt>,
}

impl SpannedAfterClause {
    pub fn into_unspanned(self) -> AfterClause {
        AfterClause {
            phase: self.phase,
            callee: self.callee.name,
            args: self.args.into_iter().map(|a| a.name).collect(),
            ret: self.ret.map(|r| r.name),
            stmts: self
                .stmts
                .into_iter()
                .map(SpannedGhostStmt::into_unspanned)
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedProofStep {
    Refl,
    Smt,
    Induct {
        var: SpannedIdent,
        base: Vec<SpannedProofStep>,
        step: Vec<SpannedProofStep>,
    },
    Cases {
        expr: SpannedFormalExpr,
        branches: Vec<(String, Vec<SpannedProofStep>)>,
    },
    Rw {
        lemma: SpannedIdent,
        reverse: bool,
    },
    Apply {
        lemma: SpannedIdent,
        args: Vec<SpannedFormalExpr>,
    },
    UseIh {
        args: Vec<SpannedFormalExpr>,
    },
    Have {
        name: SpannedIdent,
        prop: SpannedFormalExpr,
        by: Vec<SpannedProofStep>,
    },
    Calc(Vec<SpannedFormalExpr>),
    Consume(SpannedFormalExpr),
    Assert(SpannedFormalExpr),
}

impl SpannedProofStep {
    pub fn into_unspanned(self) -> ProofStep {
        match self {
            Self::Refl => ProofStep::Refl,
            Self::Smt => ProofStep::Smt,
            Self::Induct { var, base, step } => ProofStep::Induct {
                var: var.name,
                base: base.into_iter().map(Self::into_unspanned).collect(),
                step: step.into_iter().map(Self::into_unspanned).collect(),
            },
            Self::Cases { expr, branches } => ProofStep::Cases {
                expr: expr.into_unspanned(),
                branches: branches
                    .into_iter()
                    .map(|(l, bs)| (l, bs.into_iter().map(Self::into_unspanned).collect()))
                    .collect(),
            },
            Self::Rw { lemma, reverse } => ProofStep::Rw {
                lemma: lemma.name,
                reverse,
            },
            Self::Apply { lemma, args } => ProofStep::Apply {
                lemma: lemma.name,
                args: args
                    .into_iter()
                    .map(SpannedFormalExpr::into_unspanned)
                    .collect(),
            },
            Self::UseIh { args } => ProofStep::UseIh {
                args: args
                    .into_iter()
                    .map(SpannedFormalExpr::into_unspanned)
                    .collect(),
            },
            Self::Have { name, prop, by } => ProofStep::Have {
                name: name.name,
                prop: prop.into_unspanned(),
                by: by.into_iter().map(Self::into_unspanned).collect(),
            },
            Self::Calc(xs) => ProofStep::Calc(
                xs.into_iter()
                    .map(SpannedFormalExpr::into_unspanned)
                    .collect(),
            ),
            Self::Consume(e) => ProofStep::Consume(e.into_unspanned()),
            Self::Assert(e) => ProofStep::Assert(e.into_unspanned()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedFormalClause {
    Requires(SpannedFormalExpr),
    Ensures(SpannedFormalExpr),
    EnsuresCancel(SpannedFormalExpr),
    Invariant(SpannedFormalExpr),
    Decreases(SpannedFormalExpr),
    Terminates,
    Modifies(SpannedFormalExpr),
    NoTrap,
    NoAlloc,
    NoOom,
    Stable(SpannedFormalExpr),
    Reason(String),
    GhostLet {
        name: SpannedIdent,
        value: SpannedFormalExpr,
    },
    GhostVar {
        name: SpannedIdent,
        value: SpannedFormalExpr,
    },
    After(SpannedAfterClause),
    Satisfies {
        target: SpannedIdent,
        protocol: SpannedIdent,
        args: Vec<(Option<SpannedIdent>, String, SpannedFormalExpr)>,
    },
    ProofBlock(Vec<SpannedProofStep>),
}

impl SpannedFormalClause {
    pub fn into_unspanned(self) -> FormalClause {
        match self {
            Self::Requires(e) => FormalClause::Requires(e.into_unspanned()),
            Self::Ensures(e) => FormalClause::Ensures(e.into_unspanned()),
            Self::EnsuresCancel(e) => FormalClause::EnsuresCancel(e.into_unspanned()),
            Self::Invariant(e) => FormalClause::Invariant(e.into_unspanned()),
            Self::Decreases(e) => FormalClause::Decreases(e.into_unspanned()),
            Self::Terminates => FormalClause::Terminates,
            Self::Modifies(e) => FormalClause::Modifies(e.into_unspanned()),
            Self::NoTrap => FormalClause::NoTrap,
            Self::NoAlloc => FormalClause::NoAlloc,
            Self::NoOom => FormalClause::NoOom,
            Self::Stable(e) => FormalClause::Stable(e.into_unspanned()),
            Self::Reason(s) => FormalClause::Reason(s),
            Self::GhostLet { name, value } => FormalClause::GhostLet {
                name: name.name,
                value: value.into_unspanned(),
            },
            Self::GhostVar { name, value } => FormalClause::GhostVar {
                name: name.name,
                value: value.into_unspanned(),
            },
            Self::After(a) => FormalClause::After(a.into_unspanned()),
            Self::Satisfies {
                target,
                protocol,
                args,
            } => FormalClause::Satisfies {
                target: target.name,
                protocol: protocol.name,
                args: args
                    .into_iter()
                    .map(|(_, k, v)| (k, v.into_unspanned()))
                    .collect(),
            },
            Self::ProofBlock(steps) => FormalClause::ProofBlock(
                steps
                    .into_iter()
                    .map(SpannedProofStep::into_unspanned)
                    .collect(),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedSpecDecl {
    pub target: Vec<SpannedIdent>,
    pub assume: bool,
    pub clauses: Vec<SpannedFormalClause>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub block_id: usize,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedInvDecl {
    pub target: Vec<SpannedIdent>,
    pub clauses: Vec<SpannedFormalClause>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedModelFnDecl {
    pub name: SpannedIdent,
    pub generics: Vec<SpannedIdent>,
    pub params: Vec<(SpannedIdent, SpannedTypeText)>,
    pub return_ty: Option<SpannedTypeText>,
    pub body: Option<SpannedFormalExpr>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedLemmaDecl {
    pub name: SpannedIdent,
    pub generics: Vec<SpannedIdent>,
    pub params: Vec<(SpannedIdent, SpannedTypeText)>,
    pub return_ty: Option<SpannedTypeText>,
    pub decreases: Option<SpannedFormalExpr>,
    pub requires: Vec<SpannedFormalExpr>,
    pub ensures: Vec<SpannedFormalExpr>,
    pub proof: Vec<SpannedProofStep>,
    pub body_expr: Option<SpannedFormalExpr>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedLawDecl {
    pub name: SpannedIdent,
    pub params: Vec<(SpannedIdent, SpannedTypeText)>,
    pub prop: SpannedFormalExpr,
    pub proof: Vec<SpannedProofStep>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedProtocolDecl {
    pub name: SpannedIdent,
    pub params: Vec<(SpannedIdent, SpannedTypeText)>,
    pub clauses: Vec<SpannedFormalClause>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedProofDecl {
    pub target: Vec<SpannedIdent>,
    pub clauses: Vec<SpannedFormalClause>,
    pub steps: Vec<SpannedProofStep>,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedAxiomDecl {
    pub reason: String,
    pub name: SpannedIdent,
    pub params: Vec<(SpannedIdent, SpannedTypeText)>,
    pub prop: SpannedFormalExpr,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpannedGhostStructDecl {
    pub linear: bool,
    pub name: SpannedIdent,
    pub fields: Vec<(SpannedIdent, SpannedTypeText)>,
    pub is_public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedFormalDecl {
    Spec(SpannedSpecDecl),
    Inv(SpannedInvDecl),
    Model(SpannedModelFnDecl),
    Lemma(SpannedLemmaDecl),
    Law(SpannedLawDecl),
    Protocol(SpannedProtocolDecl),
    Proof(SpannedProofDecl),
    Axiom(SpannedAxiomDecl),
    GhostStruct(SpannedGhostStructDecl),
}

impl SpannedFormalDecl {
    pub fn into_unspanned(self) -> FormalDecl {
        match self {
            Self::Spec(s) => FormalDecl::Spec(SpecDecl {
                target: s.target.into_iter().map(|t| t.name).collect(),
                clauses: s
                    .clauses
                    .into_iter()
                    .map(SpannedFormalClause::into_unspanned)
                    .collect(),
                is_public: s.is_public,
                origin: s.origin,
                block_id: s.block_id,
                span: s.span,
            }),
            Self::Inv(iv) => FormalDecl::Inv(InvDecl {
                target: iv.target.into_iter().map(|t| t.name).collect(),
                clauses: iv
                    .clauses
                    .into_iter()
                    .map(SpannedFormalClause::into_unspanned)
                    .collect(),
                is_public: iv.is_public,
                origin: iv.origin,
                span: iv.span,
            }),
            Self::Model(m) => FormalDecl::Model(ModelFnDecl {
                name: m.name.name,
                generics: m.generics.into_iter().map(|g| g.name).collect(),
                params: m
                    .params
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                return_ty: m.return_ty.map(|t| t.text),
                body: m.body.map(SpannedFormalExpr::into_unspanned),
                is_public: m.is_public,
                origin: m.origin,
                span: m.span,
            }),
            Self::Lemma(l) => FormalDecl::Lemma(LemmaDecl {
                name: l.name.name,
                generics: l.generics.into_iter().map(|g| g.name).collect(),
                params: l
                    .params
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                return_ty: l.return_ty.map(|t| t.text),
                decreases: l.decreases.map(SpannedFormalExpr::into_unspanned),
                requires: l
                    .requires
                    .into_iter()
                    .map(SpannedFormalExpr::into_unspanned)
                    .collect(),
                ensures: l
                    .ensures
                    .into_iter()
                    .map(SpannedFormalExpr::into_unspanned)
                    .collect(),
                proof: l
                    .proof
                    .into_iter()
                    .map(SpannedProofStep::into_unspanned)
                    .collect(),
                body_expr: l.body_expr.map(SpannedFormalExpr::into_unspanned),
                is_public: l.is_public,
                origin: l.origin,
                span: l.span,
            }),
            Self::Law(l) => FormalDecl::Law(LawDecl {
                name: l.name.name,
                params: l
                    .params
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                prop: l.prop.into_unspanned(),
                proof: l
                    .proof
                    .into_iter()
                    .map(SpannedProofStep::into_unspanned)
                    .collect(),
                is_public: l.is_public,
                origin: l.origin,
                span: l.span,
            }),
            Self::Protocol(p) => FormalDecl::Protocol(ProtocolDecl {
                name: p.name.name,
                params: p
                    .params
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                clauses: p
                    .clauses
                    .into_iter()
                    .map(SpannedFormalClause::into_unspanned)
                    .collect(),
                is_public: p.is_public,
                origin: p.origin,
                span: p.span,
            }),
            Self::Proof(p) => FormalDecl::Proof(ProofDecl {
                target: p.target.into_iter().map(|t| t.name).collect(),
                clauses: p
                    .clauses
                    .into_iter()
                    .map(SpannedFormalClause::into_unspanned)
                    .collect(),
                steps: p
                    .steps
                    .into_iter()
                    .map(SpannedProofStep::into_unspanned)
                    .collect(),
                origin: p.origin,
                span: p.span,
            }),
            Self::Axiom(a) => FormalDecl::Axiom(AxiomDecl {
                reason: a.reason,
                name: a.name.name,
                params: a
                    .params
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                prop: a.prop.into_unspanned(),
                is_public: a.is_public,
                origin: a.origin,
                span: a.span,
            }),
            Self::GhostStruct(g) => FormalDecl::GhostStruct(GhostStructDecl {
                linear: g.linear,
                name: g.name.name,
                fields: g
                    .fields
                    .into_iter()
                    .map(|(n, ty)| (n.name, ty.text))
                    .collect(),
                is_public: g.is_public,
                origin: g.origin,
                span: g.span,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SpannedFormalStmtNode {
    Proof(Vec<SpannedProofStep>),
    Invariant(SpannedFormalExpr),
    Assert(SpannedFormalExpr),
    Reason(String),
    Decreases(SpannedFormalExpr),
    Ghost(Vec<SpannedGhostStmt>),
}

impl SpannedFormalStmtNode {
    pub fn into_unspanned(self) -> FormalStmtNode {
        match self {
            Self::Proof(steps) => FormalStmtNode::Proof(
                steps
                    .into_iter()
                    .map(SpannedProofStep::into_unspanned)
                    .collect(),
            ),
            Self::Invariant(e) => FormalStmtNode::Invariant(e.into_unspanned()),
            Self::Assert(e) => FormalStmtNode::Assert(e.into_unspanned()),
            Self::Reason(s) => FormalStmtNode::Reason(s),
            Self::Decreases(e) => FormalStmtNode::Decreases(e.into_unspanned()),
            Self::Ghost(stmts) => FormalStmtNode::Ghost(
                stmts
                    .into_iter()
                    .map(SpannedGhostStmt::into_unspanned)
                    .collect(),
            ),
        }
    }
}

// ---- Lazy On-Demand Formal Parser (called ONLY by `zil-prove` & refactor) ---

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Int(FormalInt),
    Str(String),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonGt,
    Semi,
    Dot,
    DotDot,
    Arrow,
    FatArrow,
    DoubleArrow,
    Iff,
    PlusPlus,
    PlusPercent,
    MinusPercent,
    StarPercent,
    LtLt,
    GtGt,
    PipeCaret,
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
    Amp,
    Eof,
}

#[derive(Clone, Debug)]
struct SpannedTok {
    tok: Tok,
    span: Span,
}

fn lex_formal_spanned(
    src: &str,
    file_id: zil_base::FileId,
    base_offset: usize,
) -> Result<Vec<SpannedTok>, FormalParseError> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    let mk_span = |s: usize, e: usize| Span::new(file_id, base_offset + s, base_offset + e);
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
        // Block comment (strict: must be terminated)
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut closed = false;
            while i + 1 < n {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(FormalParseError {
                    message: "unterminated block comment in formal syntax".to_owned(),
                    span: mk_span(start, n),
                });
            }
            continue;
        }
        // String literal (strict: must be terminated)
        if b == b'"' {
            let start = i;
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < n {
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 1;
                    match bytes[i] {
                        b'n' => s.push('\n'),
                        b't' => s.push('\t'),
                        b'r' => s.push('\r'),
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        other => s.push(other as char),
                    }
                    i += 1;
                } else if let Some(ch) = src[i..].chars().next() {
                    s.push(ch);
                    i += ch.len_utf8();
                } else {
                    break;
                }
            }
            if !closed {
                return Err(FormalParseError {
                    message: "unterminated string literal in formal syntax".to_owned(),
                    span: mk_span(start, n),
                });
            }
            out.push(SpannedTok {
                tok: Tok::Str(s),
                span: mk_span(start, i),
            });
            continue;
        }
        // Exact arbitrary-precision integer literal (decimal, 0x, 0b, 0o with `_` separators).
        // Captures any trailing alphanumeric characters so malformed literals / unknown suffixes
        // fail closed instead of silently splitting into adjacent tokens.
        if b.is_ascii_digit() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let raw = &src[start..i];
            let v = FormalInt::parse_literal(raw).map_err(|msg| FormalParseError {
                message: msg,
                span: mk_span(start, i),
            })?;
            out.push(SpannedTok {
                tok: Tok::Int(v),
                span: mk_span(start, i),
            });
            continue;
        }
        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(SpannedTok {
                tok: Tok::Ident(src[start..i].to_owned()),
                span: mk_span(start, i),
            });
            continue;
        }
        // Three-char operators
        if i + 2 < n {
            let start = i;
            match &src[i..i + 3] {
                "==>" => {
                    i += 3;
                    out.push(SpannedTok {
                        tok: Tok::DoubleArrow,
                        span: mk_span(start, i),
                    });
                    continue;
                }
                "<=>" => {
                    i += 3;
                    out.push(SpannedTok {
                        tok: Tok::Iff,
                        span: mk_span(start, i),
                    });
                    continue;
                }
                _ => {}
            }
        }
        // Two-char operators
        if i + 1 < n {
            let start = i;
            let two = match &src[i..i + 2] {
                "->" => Some(Tok::Arrow),
                "=>" => Some(Tok::FatArrow),
                "++" => Some(Tok::PlusPlus),
                "+%" => Some(Tok::PlusPercent),
                "-%" => Some(Tok::MinusPercent),
                "*%" => Some(Tok::StarPercent),
                "<<" => Some(Tok::LtLt),
                ">>" => Some(Tok::GtGt),
                ":>" => Some(Tok::ColonGt),
                "|^" => Some(Tok::PipeCaret),
                "+=" => Some(Tok::PlusEq),
                "|=" => Some(Tok::PipeEq),
                "==" => Some(Tok::EqEq),
                "!=" => Some(Tok::BangEq),
                "<=" => Some(Tok::LtEq),
                ">=" => Some(Tok::GtEq),
                "&&" => Some(Tok::AndAnd),
                "||" => Some(Tok::OrOr),
                ".." => Some(Tok::DotDot),
                _ => None,
            };
            if let Some(tok) = two {
                i += 2;
                out.push(SpannedTok {
                    tok,
                    span: mk_span(start, i),
                });
                continue;
            }
        }
        let start = i;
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
            b'&' => Tok::Amp,
            _ => {
                let ch = src[i..].chars().next().unwrap_or(b as char);
                let end = i + ch.len_utf8();
                return Err(FormalParseError {
                    message: format!("unexpected character `{ch}` in formal syntax"),
                    span: mk_span(start, end),
                });
            }
        };
        i += 1;
        out.push(SpannedTok {
            tok,
            span: mk_span(start, i),
        });
    }
    out.push(SpannedTok {
        tok: Tok::Eof,
        span: mk_span(n, n),
    });
    Ok(out)
}

fn is_clause_starter_keyword(s: &str) -> bool {
    matches!(
        s,
        "requires"
            | "ensures"
            | "ensures_cancel"
            | "invariant"
            | "decreases"
            | "terminates"
            | "modifies"
            | "no_trap"
            | "no_alloc"
            | "no_oom"
            | "stable"
            | "let"
            | "var"
            | "ghost"
            | "after"
            | "after_body"
            | "after_cleanup"
    )
}

struct FParser {
    toks: Vec<SpannedTok>,
    pos: usize,
    _span: Span,
    eof: SpannedTok,
}

impl FParser {
    fn new(src: &str, span: Span) -> Result<Self, FormalParseError> {
        Self::new_spanned(src, span.file, span.start, span)
    }
    fn new_spanned(
        src: &str,
        file_id: zil_base::FileId,
        base_offset: usize,
        span: Span,
    ) -> Result<Self, FormalParseError> {
        let toks = lex_formal_spanned(src, file_id, base_offset)?;
        let eof_span = toks.last().map(|t| t.span).unwrap_or(span);
        Ok(Self {
            toks,
            pos: 0,
            _span: span,
            eof: SpannedTok {
                tok: Tok::Eof,
                span: eof_span,
            },
        })
    }
    fn peek_spanned(&self) -> &SpannedTok {
        self.toks.get(self.pos).unwrap_or(&self.eof)
    }
    fn peek(&self) -> &Tok {
        &self.peek_spanned().tok
    }
    fn peek_at(&self, off: usize) -> &Tok {
        self.toks
            .get(self.pos + off)
            .map(|t| &t.tok)
            .unwrap_or(&Tok::Eof)
    }
    fn bump_spanned(&mut self) -> SpannedTok {
        let t = self.peek_spanned().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn bump(&mut self) -> Tok {
        self.bump_spanned().tok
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
            span: self.peek_spanned().span,
        }
    }
    fn expect(&mut self, t: &Tok) -> Result<(), FormalParseError> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(self.err(format!("expected {t:?}, found {:?}", self.peek())))
        }
    }
    fn expect_eof(&mut self) -> Result<(), FormalParseError> {
        let _ = self.eat(&Tok::Semi);
        if *self.peek() == Tok::Eof {
            Ok(())
        } else {
            Err(self.err(format!(
                "unexpected trailing token {:?} in formal syntax",
                self.peek()
            )))
        }
    }
    fn expect_ident(&mut self) -> Result<SpannedIdent, FormalParseError> {
        let st = self.bump_spanned();
        match st.tok {
            Tok::Ident(name) => Ok(SpannedIdent {
                name,
                span: st.span,
            }),
            other => Err(FormalParseError {
                message: format!("expected identifier, found {other:?}"),
                span: st.span,
            }),
        }
    }
    fn parse_path(&mut self) -> Result<Vec<SpannedIdent>, FormalParseError> {
        let mut p = vec![self.expect_ident()?];
        while self.eat(&Tok::Dot) {
            p.push(self.expect_ident()?);
        }
        Ok(p)
    }
    fn parse_generics(&mut self) -> Result<Vec<SpannedIdent>, FormalParseError> {
        if !self.eat(&Tok::Lt) {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut depth = 1usize;
        while depth > 0 && !matches!(self.peek(), Tok::Eof) {
            let st = self.bump_spanned();
            match st.tok {
                Tok::Lt => depth += 1,
                Tok::Gt => depth -= 1,
                Tok::GtGt => {
                    if depth >= 2 {
                        depth -= 2;
                    } else {
                        return Err(FormalParseError {
                            message: "unexpected `>>` in generic parameter list".to_owned(),
                            span: st.span,
                        });
                    }
                }
                Tok::Ident(name) if depth == 1 => out.push(SpannedIdent {
                    name,
                    span: st.span,
                }),
                Tok::Comma | Tok::Colon | Tok::Plus | Tok::At | Tok::Caret | Tok::Tilde => {}
                Tok::Ident(_) if depth > 1 => {}
                other => {
                    return Err(FormalParseError {
                        message: format!("unexpected token {other:?} in generic parameter list"),
                        span: st.span,
                    });
                }
            }
        }
        if depth != 0 {
            return Err(self.err("unclosed `<` in generic parameter list"));
        }
        Ok(out)
    }
    fn parse_type_text(&mut self) -> Result<SpannedTypeText, FormalParseError> {
        let mut s = String::new();
        let mut idents = Vec::new();
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        while !matches!(self.peek(), Tok::Eof) {
            if angle == 0
                && paren == 0
                && bracket == 0
                && matches!(
                    self.peek(),
                    Tok::Comma
                        | Tok::RParen
                        | Tok::RBracket
                        | Tok::RBrace
                        | Tok::LBrace
                        | Tok::Semi
                        | Tok::Eq
                        | Tok::FatArrow
                        | Tok::Gt
                        | Tok::GtGt
                )
            {
                break;
            }
            let st = self.bump_spanned();
            match st.tok {
                Tok::Ident(id) => {
                    s.push_str(&id);
                    idents.push(SpannedIdent {
                        name: id,
                        span: st.span,
                    });
                }
                Tok::Int(v) => s.push_str(&v.to_string()),
                Tok::Lt => {
                    angle += 1;
                    s.push('<');
                }
                Tok::Gt => {
                    if angle == 0 {
                        return Err(FormalParseError {
                            message: "unexpected `>` in formal type".to_owned(),
                            span: st.span,
                        });
                    }
                    angle -= 1;
                    s.push('>');
                }
                Tok::GtGt => {
                    if angle < 2 {
                        return Err(FormalParseError {
                            message: "unexpected `>>` in formal type".to_owned(),
                            span: st.span,
                        });
                    }
                    angle -= 2;
                    s.push_str(">>");
                }
                Tok::LParen => {
                    paren += 1;
                    s.push('(');
                }
                Tok::RParen => {
                    if paren == 0 {
                        return Err(FormalParseError {
                            message: "unexpected `)` in formal type".to_owned(),
                            span: st.span,
                        });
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
                        return Err(FormalParseError {
                            message: "unexpected `]` in formal type".to_owned(),
                            span: st.span,
                        });
                    }
                    bracket -= 1;
                    s.push(']');
                }
                Tok::Dot => s.push('.'),
                Tok::Comma => s.push_str(", "),
                Tok::Semi => s.push_str("; "),
                Tok::Caret => s.push('^'),
                Tok::Tilde => s.push('~'),
                Tok::At => s.push('@'),
                Tok::Amp => s.push('&'),
                Tok::Arrow => s.push_str(" -> "),
                Tok::Colon => s.push_str(": "),
                Tok::EqEq if angle > 0 => s.push_str(" == "),
                Tok::BangEq if angle > 0 => s.push_str(" != "),
                Tok::LtEq if angle > 0 => s.push_str(" <= "),
                Tok::GtEq if angle > 0 => s.push_str(" >= "),
                Tok::PlusPlus if angle > 0 => s.push_str(" ++ "),
                Tok::Plus if angle > 0 => s.push_str(" + "),
                Tok::Minus if angle > 0 => s.push_str(" - "),
                Tok::Star => s.push('*'),
                other => {
                    return Err(FormalParseError {
                        message: format!("unexpected token {other:?} in formal type"),
                        span: st.span,
                    });
                }
            }
        }
        if angle != 0 || paren != 0 || bracket != 0 {
            return Err(self.err("unclosed delimiter in formal type"));
        }
        let text = s.trim().to_owned();
        if text.is_empty()
            || (idents.is_empty() && !text.starts_with('(') && !text.starts_with('['))
        {
            return Err(self.err("expected formal type, found invalid or empty type"));
        }
        Ok(SpannedTypeText { text, idents })
    }
    fn parse_params(&mut self) -> Result<Vec<(SpannedIdent, SpannedTypeText)>, FormalParseError> {
        let mut out = Vec::new();
        if !self.eat(&Tok::LParen) {
            return Ok(out);
        }
        while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
            let _ghost = self.eat_kw("ghost");
            let name = self.expect_ident()?;
            let ty = if self.eat(&Tok::Colon) {
                self.parse_type_text()?
            } else {
                let mut suffix = String::from("Self");
                if self.eat(&Tok::Caret) {
                    suffix.push('^');
                } else if self.eat(&Tok::Tilde) {
                    suffix.push('~');
                }
                SpannedTypeText {
                    text: suffix,
                    idents: Vec::new(),
                }
            };
            out.push((name, ty));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect(&Tok::RParen)?;
        Ok(out)
    }

    /// Returns true when the token immediately after a `^` or `~` CANNOT begin an
    /// expression operand, so `^`/`~` is unambiguously a postfix borrow suffix
    /// (e.g. `req.query^`, `xs~`, `xs^.len()`) rather than binary `a ^ b`.
    fn next_is_postfix_borrow_boundary(&self) -> bool {
        match self.peek_at(1) {
            Tok::Eof
            | Tok::RParen
            | Tok::RBracket
            | Tok::RBrace
            | Tok::Comma
            | Tok::Semi
            | Tok::Dot
            | Tok::DotDot
            | Tok::Colon
            | Tok::ColonGt
            | Tok::Hash
            | Tok::Eq
            | Tok::EqEq
            | Tok::BangEq
            | Tok::Lt
            | Tok::LtEq
            | Tok::Gt
            | Tok::GtEq
            | Tok::AndAnd
            | Tok::OrOr
            | Tok::DoubleArrow
            | Tok::FatArrow
            | Tok::Iff
            | Tok::PlusPlus
            | Tok::Plus
            | Tok::PlusPercent
            | Tok::Star
            | Tok::StarPercent
            | Tok::Slash
            | Tok::Percent
            | Tok::Pipe
            | Tok::PipeCaret
            | Tok::Amp
            | Tok::LtLt
            | Tok::GtGt => true,
            Tok::Ident(s) => is_clause_starter_keyword(s),
            _ => false,
        }
    }

    // ---- Expressions (matching ZIL's expression precedence) -----------------
    fn parse_expr(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        self.parse_quant_or_if()
    }
    fn parse_quant_or_if(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        if self.eat_kw("forall") || self.eat_kw("exists") {
            let kind = if matches!(
                self.toks.get(self.pos.saturating_sub(1)).map(|t| &t.tok),
                Some(Tok::Ident(s)) if s == "forall"
            ) {
                FormalQuant::Forall
            } else {
                FormalQuant::Exists
            };
            let var = self.expect_ident()?;
            let ty = if self.eat(&Tok::Colon) {
                self.parse_type_text()?
            } else {
                SpannedTypeText {
                    text: "Any".to_owned(),
                    idents: Vec::new(),
                }
            };
            let _ = self.eat(&Tok::FatArrow) || self.eat(&Tok::Dot) || self.eat(&Tok::Comma);
            let body = self.parse_expr()?;
            return Ok(SpannedFormalExpr::Quant {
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
            return Ok(SpannedFormalExpr::If {
                cond: Box::new(cond),
                then_br: Box::new(then_br),
                else_br: Box::new(else_br),
            });
        }
        // Single-param lambda `x => expr`
        if let Tok::Ident(_) = self.peek()
            && *self.peek_at(1) == Tok::FatArrow
        {
            let p = self.expect_ident()?;
            self.bump();
            let body = self.parse_expr()?;
            return Ok(SpannedFormalExpr::Lambda {
                params: vec![p],
                body: Box::new(body),
            });
        }
        self.parse_iff()
    }
    fn parse_iff(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_implies()?;
        while self.eat(&Tok::Iff) {
            let rhs = self.parse_implies()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::Iff,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_implies(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let lhs = self.parse_or()?;
        if self.eat(&Tok::DoubleArrow) || self.eat(&Tok::FatArrow) {
            let rhs = self.parse_implies()?;
            return Ok(SpannedFormalExpr::Binary {
                op: FormalBinOp::Implies,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        Ok(lhs)
    }
    fn parse_or(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_and()?;
        while self.eat(&Tok::OrOr) {
            let rhs = self.parse_and()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_and(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_cmp()?;
        while self.eat(&Tok::AndAnd) {
            let rhs = self.parse_cmp()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_cmp(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_bitor()?;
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
            let rhs = self.parse_bitor()?;
            lhs = SpannedFormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_bitor(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_bitxor()?;
        while self.eat(&Tok::Pipe) {
            let rhs = self.parse_bitxor()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::BitOr,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_bitxor(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_bitand()?;
        while self.eat(&Tok::Caret) || self.eat(&Tok::PipeCaret) {
            let rhs = self.parse_bitand()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::BitXor,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_bitand(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_shift()?;
        while self.eat(&Tok::Amp) {
            let rhs = self.parse_shift()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::BitAnd,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_shift(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Tok::LtLt => FormalBinOp::Shl,
                Tok::GtGt => FormalBinOp::Shr,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_concat()?;
            lhs = SpannedFormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_concat(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_add()?;
        while self.eat(&Tok::PlusPlus) {
            let rhs = self.parse_add()?;
            lhs = SpannedFormalExpr::Binary {
                op: FormalBinOp::Concat,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_add(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => FormalBinOp::Add,
                Tok::Minus => FormalBinOp::Sub,
                Tok::PlusPercent => FormalBinOp::WrappingAdd,
                Tok::MinusPercent => FormalBinOp::WrappingSub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = SpannedFormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_mul(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => FormalBinOp::Mul,
                Tok::Slash => FormalBinOp::Div,
                Tok::Percent => FormalBinOp::Mod,
                Tok::StarPercent => FormalBinOp::WrappingMul,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = SpannedFormalExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        if self.eat(&Tok::Bang) {
            let e = self.parse_unary()?;
            return Ok(SpannedFormalExpr::Unary {
                op: FormalUnOp::Not,
                expr: Box::new(e),
            });
        }
        if self.eat(&Tok::Minus) {
            let e = self.parse_unary()?;
            return Ok(SpannedFormalExpr::Unary {
                op: FormalUnOp::Neg,
                expr: Box::new(e),
            });
        }
        if self.eat(&Tok::MinusPercent) {
            let e = self.parse_unary()?;
            return Ok(SpannedFormalExpr::Unary {
                op: FormalUnOp::WrappingNeg,
                expr: Box::new(e),
            });
        }
        if self.eat(&Tok::Tilde) {
            let e = self.parse_unary()?;
            return Ok(SpannedFormalExpr::Unary {
                op: FormalUnOp::BitNot,
                expr: Box::new(e),
            });
        }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let mut base = self.parse_primary()?;
        loop {
            if self.eat(&Tok::Dot) {
                if self.eat(&Tok::Star) {
                    // `p.*` deref projection in logic view
                    base = SpannedFormalExpr::Deref(Box::new(base));
                    continue;
                }
                let st = self.bump_spanned();
                let member = match st.tok {
                    Tok::Ident(name) => SpannedIdent {
                        name,
                        span: st.span,
                    },
                    Tok::Int(idx) => SpannedIdent {
                        name: idx.to_string(),
                        span: st.span,
                    },
                    other => {
                        return Err(FormalParseError {
                            message: format!("expected member, found {other:?}"),
                            span: st.span,
                        });
                    }
                };
                if self.eat(&Tok::LParen) {
                    let args = self.parse_expr_list(&Tok::RParen)?;
                    base = SpannedFormalExpr::MethodCall {
                        receiver: Box::new(base),
                        method: member,
                        args,
                    };
                } else {
                    base = SpannedFormalExpr::Field {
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
                    base = SpannedFormalExpr::Slice {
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
                        base = SpannedFormalExpr::Slice {
                            base: Box::new(base),
                            start: Some(Box::new(first)),
                            end,
                        };
                    } else {
                        self.expect(&Tok::RBracket)?;
                        base = SpannedFormalExpr::Index {
                            base: Box::new(base),
                            index: Box::new(first),
                        };
                    }
                }
            } else if self.eat(&Tok::ColonGt) {
                let target_id = self.expect_ident()?;
                let ty = SpannedTypeText {
                    text: target_id.name.clone(),
                    idents: vec![target_id],
                };
                base = SpannedFormalExpr::Cast {
                    expr: Box::new(base),
                    ty,
                };
            } else if matches!(self.peek(), Tok::Caret | Tok::Tilde)
                && self.next_is_postfix_borrow_boundary()
            {
                // Borrow suffix in formal expressions (e.g. `req.query^`) is logically transparent,
                // while `a ^ b` remains binary `BitXor`!
                self.bump();
                continue;
            } else {
                break;
            }
        }
        Ok(base)
    }
    fn parse_primary(&mut self) -> Result<SpannedFormalExpr, FormalParseError> {
        let peek = self.peek_spanned().clone();
        match peek.tok {
            Tok::Int(v) => {
                self.bump();
                Ok(SpannedFormalExpr::Int(v, peek.span))
            }
            Tok::Str(s) => {
                self.bump();
                Ok(SpannedFormalExpr::Str(s, peek.span))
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
                    return Ok(SpannedFormalExpr::EmptySeq(peek.span));
                }
                let elems = self.parse_expr_list(&Tok::RBracket)?;
                Ok(SpannedFormalExpr::ListLit(elems))
            }
            Tok::Ident(name) => {
                self.bump();
                let id_span = peek.span;
                match name.as_str() {
                    "true" => Ok(SpannedFormalExpr::Bool(true, id_span)),
                    "false" => Ok(SpannedFormalExpr::Bool(false, id_span)),
                    "old" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(SpannedFormalExpr::Old(Box::new(inner)))
                    }
                    "final" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(SpannedFormalExpr::Final(Box::new(inner)))
                    }
                    "contribution" if self.eat(&Tok::LParen) => {
                        let inner = self.parse_expr()?;
                        self.expect(&Tok::RParen)?;
                        Ok(SpannedFormalExpr::Contribution(Box::new(inner)))
                    }
                    "empty" if self.eat(&Tok::LParen) => {
                        self.expect(&Tok::RParen)?;
                        Ok(SpannedFormalExpr::EmptySeq(id_span))
                    }
                    _ => {
                        let ident = SpannedIdent {
                            name,
                            span: id_span,
                        };
                        if self.eat(&Tok::LParen) {
                            let args = self.parse_expr_list(&Tok::RParen)?;
                            Ok(SpannedFormalExpr::Call {
                                callee: ident,
                                args,
                            })
                        } else {
                            Ok(SpannedFormalExpr::Ident(ident))
                        }
                    }
                }
            }
            other => Err(self.err(format!("unexpected token in formal expression: {other:?}"))),
        }
    }
    fn parse_expr_list(&mut self, close: &Tok) -> Result<Vec<SpannedFormalExpr>, FormalParseError> {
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
    fn parse_clauses_in_braces(
        &mut self,
        allow_bare_prop: bool,
    ) -> Result<Vec<SpannedFormalClause>, FormalParseError> {
        self.expect(&Tok::LBrace)?;
        let mut out = Vec::new();
        while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
            if self.eat(&Tok::Semi) {
                continue;
            }
            out.push(self.parse_clause(allow_bare_prop)?);
            let _ = self.eat(&Tok::Semi);
        }
        self.expect(&Tok::RBrace)?;
        Ok(out)
    }
    fn parse_clause(
        &mut self,
        allow_bare_prop: bool,
    ) -> Result<SpannedFormalClause, FormalParseError> {
        if self.eat(&Tok::Hash) {
            if self.eat_kw("reason") {
                let text = match self.bump() {
                    Tok::Str(s) => s,
                    Tok::Ident(s) => s,
                    other => {
                        return Err(self.err(format!(
                            "expected string or identifier after `#reason`, found {other:?}"
                        )));
                    }
                };
                return Ok(SpannedFormalClause::Reason(text));
            }
            if self.eat_kw("proof") {
                let steps = self.parse_proof_block()?;
                return Ok(SpannedFormalClause::ProofBlock(steps));
            }
            return Err(self.err("expected `#reason` or `#proof` inside formal block"));
        }
        if self.eat_kw("requires") {
            return Ok(SpannedFormalClause::Requires(self.parse_expr()?));
        }
        if self.eat_kw("ensures_cancel") {
            return Ok(SpannedFormalClause::EnsuresCancel(self.parse_expr()?));
        }
        if self.eat_kw("ensures") {
            // Check `ensures <target> satisfies <Proto>(k: v, ...)`
            if matches!(self.peek(), Tok::Ident(_))
                && matches!(self.peek_at(1), Tok::Ident(s) if s == "satisfies")
            {
                let target = self.expect_ident()?;
                self.bump();
                let protocol = self.expect_ident()?;
                let mut args = Vec::new();
                if self.eat(&Tok::LParen) {
                    while !matches!(self.peek(), Tok::RParen | Tok::Eof) {
                        if matches!(self.peek(), Tok::Ident(_)) && *self.peek_at(1) == Tok::Colon {
                            let k = self.expect_ident()?;
                            self.bump();
                            let v = self.parse_expr()?;
                            let kname = k.name.clone();
                            args.push((Some(k), kname, v));
                        } else {
                            let v = self.parse_expr()?;
                            let kname = format!("arg{}", args.len());
                            args.push((None, kname, v));
                        }
                        if !self.eat(&Tok::Comma) {
                            break;
                        }
                    }
                    self.expect(&Tok::RParen)?;
                }
                return Ok(SpannedFormalClause::Satisfies {
                    target,
                    protocol,
                    args,
                });
            }
            return Ok(SpannedFormalClause::Ensures(self.parse_expr()?));
        }
        if self.eat_kw("invariant") {
            return Ok(SpannedFormalClause::Invariant(self.parse_expr()?));
        }
        if self.eat_kw("decreases") {
            return Ok(SpannedFormalClause::Decreases(self.parse_expr()?));
        }
        if self.eat_kw("terminates") {
            return Ok(SpannedFormalClause::Terminates);
        }
        if self.eat_kw("modifies") {
            return Ok(SpannedFormalClause::Modifies(self.parse_expr()?));
        }
        if self.eat_kw("no_trap") {
            return Ok(SpannedFormalClause::NoTrap);
        }
        if self.eat_kw("no_alloc") {
            return Ok(SpannedFormalClause::NoAlloc);
        }
        if self.eat_kw("no_oom") {
            return Ok(SpannedFormalClause::NoOom);
        }
        if self.eat_kw("stable") {
            return Ok(SpannedFormalClause::Stable(self.parse_expr()?));
        }
        if self.eat_kw("ghost") {
            if self.eat_kw("let") {
                let name = self.expect_ident()?;
                self.expect(&Tok::Eq)?;
                let value = self.parse_expr()?;
                return Ok(SpannedFormalClause::GhostLet { name, value });
            }
            if self.eat_kw("var") {
                let name = self.expect_ident()?;
                self.expect(&Tok::Eq)?;
                let value = self.parse_expr()?;
                return Ok(SpannedFormalClause::GhostVar { name, value });
            }
            return Err(self.err("expected `let` or `var` after `ghost` in formal clause"));
        }
        if self.eat_kw("let") {
            let name = self.expect_ident()?;
            self.expect(&Tok::Eq)?;
            let value = self.parse_expr()?;
            return Ok(SpannedFormalClause::GhostLet { name, value });
        }
        if self.eat_kw("var") {
            let name = self.expect_ident()?;
            self.expect(&Tok::Eq)?;
            let value = self.parse_expr()?;
            return Ok(SpannedFormalClause::GhostVar { name, value });
        }
        if self.eat_kw("after") || self.eat_kw("after_body") || self.eat_kw("after_cleanup") {
            let prev = self.toks.get(self.pos.saturating_sub(1)).map(|t| &t.tok);
            let mut phase = match prev {
                Some(Tok::Ident(s)) if s == "after_body" => AfterPhase::Body,
                Some(Tok::Ident(s)) if s == "after_cleanup" => AfterPhase::Cleanup,
                _ => AfterPhase::All,
            };
            if self.eat(&Tok::LBracket) {
                let _ = self.eat_kw("phase");
                let _ = self.eat(&Tok::Eq);
                let p = self.expect_ident()?;
                phase = match p.name.as_str() {
                    "body" => AfterPhase::Body,
                    "cleanup" => AfterPhase::Cleanup,
                    "all" => AfterPhase::All,
                    other => {
                        return Err(FormalParseError {
                            message: format!(
                                "unknown `after` phase `{other}` (expected `body`, `cleanup`, or `all`)"
                            ),
                            span: p.span,
                        });
                    }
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
            return Ok(SpannedFormalClause::After(SpannedAfterClause {
                phase,
                callee,
                args,
                ret,
                stmts,
            }));
        }
        if allow_bare_prop {
            // Bare proposition expression is valid ONLY inside `#inv { ... }`.
            return Ok(SpannedFormalClause::Ensures(self.parse_expr()?));
        }
        Err(self.err(format!(
            "expected formal clause keyword (`requires`, `ensures`, `no_trap`, `no_alloc`, `no_oom`, `invariant`, `stable`, `decreases`, `terminates`, `modifies`, `let`, `var`, `ghost`, `after`, `#proof`, `#reason`), found {:?}",
            self.peek()
        )))
    }

    fn parse_ghost_block(&mut self) -> Result<Vec<SpannedGhostStmt>, FormalParseError> {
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

    fn parse_ghost_stmt(&mut self) -> Result<SpannedGhostStmt, FormalParseError> {
        if self.eat_kw("assert") {
            return Ok(SpannedGhostStmt::Assert(self.parse_expr()?));
        }
        if self.eat_kw("consume") {
            return Ok(SpannedGhostStmt::Consume(self.parse_expr()?));
        }
        if self.eat_kw("if") {
            let cond = self.parse_expr()?;
            let then_stmts = self.parse_ghost_block()?;
            let else_stmts = if self.eat_kw("else") {
                self.parse_ghost_block()?
            } else {
                Vec::new()
            };
            return Ok(SpannedGhostStmt::If {
                cond,
                then_stmts,
                else_stmts,
            });
        }
        let target = self.expect_ident()?;
        if self.eat(&Tok::Eq) {
            Ok(SpannedGhostStmt::Assign {
                target,
                value: self.parse_expr()?,
            })
        } else if self.eat(&Tok::PipeEq) {
            Ok(SpannedGhostStmt::OrAssign {
                target,
                value: self.parse_expr()?,
            })
        } else if self.eat(&Tok::PlusEq) {
            Ok(SpannedGhostStmt::AddAssign {
                target,
                value: self.parse_expr()?,
            })
        } else {
            Err(self.err(format!(
                "expected assignment after `{}` in ghost block",
                target.name
            )))
        }
    }

    // ---- Proof Tactics ------------------------------------------------------
    fn parse_proof_block(&mut self) -> Result<Vec<SpannedProofStep>, FormalParseError> {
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

    fn parse_proof_step(&mut self) -> Result<SpannedProofStep, FormalParseError> {
        if self.eat_kw("refl") {
            return Ok(SpannedProofStep::Refl);
        }
        if self.eat_kw("smt") {
            return Ok(SpannedProofStep::Smt);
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
            return Ok(SpannedProofStep::Induct { var, base, step });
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
            return Ok(SpannedProofStep::Cases { expr, branches });
        }
        if self.eat_kw("rw") {
            let reverse = self.eat(&Tok::Arrow) || self.eat(&Tok::Minus);
            let lemma = self.expect_ident()?;
            return Ok(SpannedProofStep::Rw { lemma, reverse });
        }
        if self.eat_kw("apply") {
            let lemma = self.expect_ident()?;
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(SpannedProofStep::Apply { lemma, args });
        }
        if self.eat_kw("ih") {
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(SpannedProofStep::UseIh { args });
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
                vec![SpannedProofStep::Smt]
            };
            return Ok(SpannedProofStep::Have { name, prop, by });
        }
        if self.eat_kw("calc") {
            self.expect(&Tok::LBrace)?;
            let mut chain = Vec::new();
            while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                chain.push(self.parse_expr()?);
                let _ = self.eat(&Tok::Semi);
            }
            self.expect(&Tok::RBrace)?;
            return Ok(SpannedProofStep::Calc(chain));
        }
        if self.eat_kw("consume") {
            return Ok(SpannedProofStep::Consume(self.parse_expr()?));
        }
        if self.eat_kw("assert") {
            return Ok(SpannedProofStep::Assert(self.parse_expr()?));
        }
        // Allow `lemma_name(args)` call as `Apply`
        if matches!(self.peek(), Tok::Ident(_)) {
            let lemma = self.expect_ident()?;
            let args = if self.eat(&Tok::LParen) {
                self.parse_expr_list(&Tok::RParen)?
            } else {
                Vec::new()
            };
            return Ok(SpannedProofStep::Apply { lemma, args });
        }
        Err(self.err(format!("unexpected proof step token: {:?}", self.peek())))
    }

    fn parse_item_kind(
        &mut self,
        kind: ast::FormalItemKind,
        assume: bool,
        is_public: bool,
        origin: FormalOrigin,
        span: Span,
    ) -> Result<SpannedFormalDecl, FormalParseError> {
        match kind {
            ast::FormalItemKind::Spec => {
                let target = if *self.peek() == Tok::LBrace {
                    Vec::new()
                } else {
                    self.parse_path()?
                };
                let clauses = self.parse_clauses_in_braces(false)?;
                Ok(SpannedFormalDecl::Spec(SpannedSpecDecl {
                    target,
                    assume,
                    clauses,
                    is_public,
                    origin,
                    block_id: 0,
                    span,
                }))
            }
            ast::FormalItemKind::Inv => {
                let target = self.parse_path()?;
                let clauses = self.parse_clauses_in_braces(true)?;
                Ok(SpannedFormalDecl::Inv(SpannedInvDecl {
                    target,
                    clauses,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Model => {
                let _ = self.eat_kw("fn");
                let name = self.expect_ident()?;
                let generics = self.parse_generics()?;
                let params = self.parse_params()?;
                let return_ty = if self.eat(&Tok::Arrow) {
                    Some(self.parse_type_text()?)
                } else {
                    None
                };
                let body = if self.eat(&Tok::LBrace) {
                    let expr = self.parse_expr()?;
                    self.expect(&Tok::RBrace)?;
                    Some(expr)
                } else if self.eat(&Tok::FatArrow) {
                    Some(self.parse_expr()?)
                } else {
                    let _ = self.eat(&Tok::Semi);
                    None
                };
                Ok(SpannedFormalDecl::Model(SpannedModelFnDecl {
                    name,
                    generics,
                    params,
                    return_ty,
                    body,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Lemma => {
                let _ = self.eat_kw("fn");
                let name = self.expect_ident()?;
                let generics = self.parse_generics()?;
                let params = self.parse_params()?;
                let return_ty = if self.eat(&Tok::Arrow) {
                    Some(self.parse_type_text()?)
                } else {
                    None
                };
                let mut decreases = None;
                let mut requires = Vec::new();
                let mut ensures = Vec::new();
                let mut proof = Vec::new();
                let mut body_expr = None;
                if *self.peek() == Tok::LBrace {
                    let looks_structured = matches!(
                        self.peek_at(1),
                        Tok::Ident(s) if is_clause_starter_keyword(s)
                    ) || *self.peek_at(1) == Tok::Hash;
                    if looks_structured {
                        let clauses = self.parse_clauses_in_braces(false)?;
                        for c in clauses {
                            match c {
                                SpannedFormalClause::Decreases(e) => decreases = Some(e),
                                SpannedFormalClause::Requires(e) => requires.push(e),
                                SpannedFormalClause::Ensures(e) => ensures.push(e),
                                SpannedFormalClause::ProofBlock(steps) => proof.extend(steps),
                                _ => {}
                            }
                        }
                    } else {
                        self.expect(&Tok::LBrace)?;
                        if !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                            body_expr = Some(self.parse_expr()?);
                        }
                        self.expect(&Tok::RBrace)?;
                    }
                }
                Ok(SpannedFormalDecl::Lemma(SpannedLemmaDecl {
                    name,
                    generics,
                    params,
                    return_ty,
                    decreases,
                    requires,
                    ensures,
                    proof,
                    body_expr,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Law => {
                let name = self.expect_ident()?;
                let params = self.parse_params()?;
                let mut proof = Vec::new();
                let prop = if self.eat(&Tok::Colon) {
                    self.parse_expr()?
                } else if *self.peek() == Tok::LBrace {
                    self.expect(&Tok::LBrace)?;
                    let _ = self.eat_kw("ensures");
                    let e = self.parse_expr()?;
                    if self.eat(&Tok::Hash) && self.eat_kw("proof") {
                        proof = self.parse_proof_block()?;
                    }
                    self.expect(&Tok::RBrace)?;
                    e
                } else {
                    self.parse_expr()?
                };
                Ok(SpannedFormalDecl::Law(SpannedLawDecl {
                    name,
                    params,
                    prop,
                    proof,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Protocol => {
                let name = self.expect_ident()?;
                let _generics = self.parse_generics()?;
                let params = self.parse_params()?;
                let clauses = self.parse_clauses_in_braces(false)?;
                Ok(SpannedFormalDecl::Protocol(SpannedProtocolDecl {
                    name,
                    params,
                    clauses,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Proof => {
                let target = if *self.peek() == Tok::LBrace {
                    Vec::new()
                } else {
                    self.parse_path()?
                };
                let looks_like_clauses = matches!(
                    self.peek_at(1),
                    Tok::Ident(s) if is_clause_starter_keyword(s)
                ) || *self.peek_at(1) == Tok::Hash
                    || *self.peek_at(1) == Tok::RBrace;
                let mut steps = Vec::new();
                let mut kept = Vec::new();
                if looks_like_clauses {
                    let clauses = self.parse_clauses_in_braces(false)?;
                    for c in clauses {
                        if let SpannedFormalClause::ProofBlock(s) = c {
                            steps.extend(s);
                        } else {
                            kept.push(c);
                        }
                    }
                } else {
                    steps = self.parse_proof_block()?;
                }
                Ok(SpannedFormalDecl::Proof(SpannedProofDecl {
                    target,
                    clauses: kept,
                    steps,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::Axiom => {
                let reason = if let Tok::Str(s) = self.peek().clone() {
                    self.bump();
                    s
                } else if self.eat(&Tok::LParen) {
                    let s = match self.bump() {
                        Tok::Str(s) => s,
                        Tok::Ident(s) => s,
                        other => {
                            return Err(self.err(format!(
                                "expected axiom reason string or identifier, found {other:?}"
                            )));
                        }
                    };
                    self.expect(&Tok::RParen)?;
                    s
                } else {
                    "external axiom".to_owned()
                };
                let _ = self.eat_kw("fn");
                let name = self.expect_ident()?;
                let params = self.parse_params()?;
                let prop = if self.eat(&Tok::Colon) || self.eat(&Tok::Arrow) {
                    self.parse_expr()?
                } else if *self.peek() == Tok::LBrace {
                    self.expect(&Tok::LBrace)?;
                    let _ = self.eat_kw("ensures");
                    let e = self.parse_expr()?;
                    self.expect(&Tok::RBrace)?;
                    e
                } else {
                    SpannedFormalExpr::Bool(true, span)
                };
                Ok(SpannedFormalDecl::Axiom(SpannedAxiomDecl {
                    reason,
                    name,
                    params,
                    prop,
                    is_public,
                    origin,
                    span,
                }))
            }
            ast::FormalItemKind::GhostStruct => {
                let linear = self.eat_kw("linear");
                let _ = self.eat_kw("struct");
                let name = self.expect_ident()?;
                let mut fields = Vec::new();
                if self.eat(&Tok::LBrace) {
                    while !matches!(self.peek(), Tok::RBrace | Tok::Eof) {
                        if self.eat(&Tok::Semi) {
                            continue;
                        }
                        let fname = self.expect_ident()?;
                        self.expect(&Tok::Colon)?;
                        let fty = self.parse_type_text()?;
                        fields.push((fname, fty));
                        let _ = self.eat(&Tok::Semi) || self.eat(&Tok::Comma);
                    }
                    self.expect(&Tok::RBrace)?;
                }
                Ok(SpannedFormalDecl::GhostStruct(SpannedGhostStructDecl {
                    linear,
                    name,
                    fields,
                    is_public,
                    origin,
                    span,
                }))
            }
        }
    }

    fn parse_stmt_kind(
        &mut self,
        kind: ast::FormalStmtKind,
        _raw_fallback: &str,
    ) -> Result<SpannedFormalStmtNode, FormalParseError> {
        match kind {
            ast::FormalStmtKind::Proof => {
                let steps = if *self.peek() == Tok::LBrace {
                    self.parse_proof_block()?
                } else {
                    vec![self.parse_proof_step()?]
                };
                Ok(SpannedFormalStmtNode::Proof(steps))
            }
            ast::FormalStmtKind::Invariant => {
                Ok(SpannedFormalStmtNode::Invariant(self.parse_expr()?))
            }
            ast::FormalStmtKind::Assert => Ok(SpannedFormalStmtNode::Assert(self.parse_expr()?)),
            ast::FormalStmtKind::Reason => {
                let st = self.bump_spanned();
                let text = match st.tok {
                    Tok::Str(s) => s,
                    Tok::Ident(s) => s,
                    other => {
                        return Err(FormalParseError {
                            message: format!(
                                "expected string or identifier in `#reason`, found {other:?}"
                            ),
                            span: st.span,
                        });
                    }
                };
                Ok(SpannedFormalStmtNode::Reason(text))
            }
            ast::FormalStmtKind::Decreases => {
                Ok(SpannedFormalStmtNode::Decreases(self.parse_expr()?))
            }
            ast::FormalStmtKind::Ghost => {
                let stmts = if *self.peek() == Tok::LBrace {
                    self.parse_ghost_block()?
                } else {
                    vec![self.parse_ghost_stmt()?]
                };
                Ok(SpannedFormalStmtNode::Ghost(stmts))
            }
        }
    }
}

/// Skips leading `#` + formal directive keyword (and optional `assume`) inside
/// `source_text[span.start..span.end]`, returning `(payload_start, payload_slice)`
/// whose byte offsets align 1-to-1 with `source_text`.
fn formal_payload_slice(source_text: &str, span: Span, skip_assume: bool) -> Option<(usize, &str)> {
    let slice = source_text.get(span.start..span.end)?;
    let bytes = slice.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let skip_ws_comments = |idx: &mut usize| {
        while *idx < n {
            if bytes[*idx].is_ascii_whitespace() {
                *idx += 1;
            } else if bytes[*idx] == b'/' && *idx + 1 < n && bytes[*idx + 1] == b'/' {
                *idx += 2;
                while *idx < n && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
            } else if bytes[*idx] == b'/' && *idx + 1 < n && bytes[*idx + 1] == b'*' {
                *idx += 2;
                while *idx + 1 < n && !(bytes[*idx] == b'*' && bytes[*idx + 1] == b'/') {
                    *idx += 1;
                }
                *idx = (*idx + 2).min(n);
            } else {
                break;
            }
        }
    };
    skip_ws_comments(&mut i);
    if i < n && bytes[i] == b'#' {
        i += 1;
        skip_ws_comments(&mut i);
    }
    // Skip directive keyword (`spec`, `inv`, `lemma`, `assert`, `invariant`, etc.)
    if i < n && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if skip_assume {
        skip_ws_comments(&mut i);
        let kw_start = i;
        while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        if &slice[kw_start..i] != "assume" {
            i = kw_start;
        }
    }
    let payload_start = span.start + i;
    let payload = source_text.get(payload_start..span.end)?;
    Some((payload_start, payload))
}

/// Lazily parses one `ast::FormalItem` into its named semantic `FormalDecl`.
/// Called ONLY by `zil-prove`; never invoked during normal `zil check`/`zil build`.
pub fn parse_formal_item(item: &ast::FormalItem) -> Result<FormalDecl, FormalParseError> {
    let mut p = FParser::new(&item.raw, item.span)?;
    let decl = p.parse_item_kind(
        item.kind,
        false,
        item.public,
        item.origin.clone(),
        item.span,
    )?;
    p.expect_eof()?;
    Ok(decl.into_unspanned())
}

/// Lazily parses one `ast::FormalStmt` inside a function body into its named AST.
pub fn parse_formal_stmt(stmt: &ast::FormalStmt) -> Result<FormalStmtNode, FormalParseError> {
    let mut p = FParser::new(&stmt.raw, stmt.span)?;
    let node = p.parse_stmt_kind(stmt.kind, &stmt.raw)?;
    p.expect_eof()?;
    Ok(node.into_unspanned())
}

/// Parses one `MetaItem` (`#spec`, `#inv`, `#model`, `#lemma`, `#law`, `#protocol`,
/// `#proof`, `#axiom`, `#ghost`) directly from `source_text` using the exact same
/// formal parser as `zil-prove`, preserving verbatim UTF-8 byte spans in `file_id`.
pub fn parse_formal_meta_item_spanned(
    file_id: zil_base::FileId,
    source_text: &str,
    meta: &MetaItem,
) -> Option<Result<SpannedFormalDecl, FormalParseError>> {
    let is_public = match meta {
        MetaItem::Formal(f) => f.public,
        _ => false,
    };
    let origin = match meta {
        MetaItem::Formal(f) => f.origin.clone(),
        _ => FormalOrigin::Inline,
    };
    parse_formal_meta_item_spanned_with_meta(file_id, source_text, meta, is_public, origin)
}

/// Parses one `MetaItem` into a spanned formal declaration while preserving explicit
/// visibility (`pub`) and provenance (`Inline` vs `Sidecar(path)`).
pub fn parse_formal_meta_item_spanned_with_meta(
    file_id: zil_base::FileId,
    source_text: &str,
    meta: &MetaItem,
    is_public: bool,
    origin: FormalOrigin,
) -> Option<Result<SpannedFormalDecl, FormalParseError>> {
    let (kind, assume, span) = match meta {
        MetaItem::Formal(f) => (f.kind, false, f.span),
        MetaItem::Spec { assume, span, .. } => (ast::FormalItemKind::Spec, *assume, *span),
        MetaItem::Proof { span, .. } => (ast::FormalItemKind::Proof, false, *span),
        MetaItem::If { .. } | MetaItem::For { .. } | MetaItem::Emit(_) => return None,
    };
    let Some((payload_start, payload)) = formal_payload_slice(source_text, span, assume) else {
        return Some(Err(FormalParseError {
            message: "formal declaration span out of source bounds".into(),
            span,
        }));
    };
    let mut p = match FParser::new_spanned(payload, file_id, payload_start, span) {
        Ok(p) => p,
        Err(e) => return Some(Err(e)),
    };
    let decl = match p.parse_item_kind(kind, assume, is_public, origin, span) {
        Ok(d) => d,
        Err(e) => return Some(Err(e)),
    };
    if let Err(e) = p.expect_eof() {
        return Some(Err(e));
    }
    Some(Ok(decl))
}

/// Parses one inline function-body `ast::FormalStmt` (`#assert`, `#invariant`,
/// `#decreases`, `#proof`, `#ghost`, `#reason`) directly from `source_text` using
/// the exact same formal parser as `zil-prove`, preserving verbatim UTF-8 byte spans.
pub fn parse_formal_stmt_spanned(
    file_id: zil_base::FileId,
    source_text: &str,
    stmt: &ast::FormalStmt,
) -> Result<SpannedFormalStmtNode, FormalParseError> {
    let (payload_start, payload) =
        formal_payload_slice(source_text, stmt.span, false).ok_or_else(|| FormalParseError {
            message: "formal statement span out of source bounds".into(),
            span: stmt.span,
        })?;
    let mut p = FParser::new_spanned(payload, file_id, payload_start, stmt.span)?;
    let node = p.parse_stmt_kind(stmt.kind, &stmt.raw)?;
    p.expect_eof()?;
    Ok(node)
}

/// Converts a parsed `MetaItem` (either rich `MetaItem::Formal` or 0.10 anchor
/// `MetaItem::Spec` / `MetaItem::Proof`) into its canonical `FormalItem` representation
/// using the module's raw source text when available.
pub fn meta_item_to_formal_item(meta: &MetaItem, source_text: &str) -> Option<ast::FormalItem> {
    let (public, origin) = match meta {
        MetaItem::Formal(f) => (f.public, f.origin.clone()),
        _ => (false, FormalOrigin::Inline),
    };
    meta_item_to_formal_item_with_meta(meta, public, origin, source_text)
}

/// Converts a parsed `MetaItem` into a canonical `FormalItem` while explicitly attaching
/// item visibility (`item.public`) and provenance (`FormalOrigin`).
pub fn meta_item_to_formal_item_with_meta(
    meta: &MetaItem,
    public: bool,
    origin: FormalOrigin,
    source_text: &str,
) -> Option<ast::FormalItem> {
    match meta {
        MetaItem::Formal(f) => Some(ast::FormalItem {
            kind: f.kind,
            raw: f.raw.clone(),
            public: public || f.public,
            origin,
            span: f.span,
        }),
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
                    public,
                    origin,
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
                    public,
                    origin,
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
                public,
                origin,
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

/// Parses a `.zilp` proof sidecar file into its `FormalItem` declarations,
/// preserving `public` visibility and `FormalOrigin::Sidecar(source.path)`.
/// Sidecar files MUST contain only formal items (never runtime functions/structs/externs/axioms
/// — orphan/axiom restriction is enforced by `zil-prove`).
pub fn parse_zilp_source(
    source: &zil_base::SourceUnit,
) -> Result<Vec<ast::FormalItem>, Vec<zil_base::Diagnostic>> {
    let parsed = crate::parse(source);
    if !parsed.is_ok() {
        return Err(parsed.diagnostics);
    }
    let sidecar_origin = FormalOrigin::Sidecar(source.path.clone());
    let mut out = Vec::new();
    for item in parsed.module.items {
        if let ItemKind::Meta(meta) = &item.kind
            && let Some(f) = meta_item_to_formal_item_with_meta(
                meta,
                item.public,
                sidecar_origin.clone(),
                &source.text,
            )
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

/// Parses a `.zilp` proof sidecar file directly into spanned formal declarations
/// with exact UTF-8 byte spans in `source.file_id`, preserving `public` visibility
/// and `FormalOrigin::Sidecar(source.path)`.
pub fn parse_zilp_source_spanned(
    source: &zil_base::SourceUnit,
) -> Result<Vec<SpannedFormalDecl>, Vec<zil_base::Diagnostic>> {
    let parsed = crate::parse(source);
    if !parsed.is_ok() {
        return Err(parsed.diagnostics);
    }
    let sidecar_origin = FormalOrigin::Sidecar(source.path.clone());
    let mut out = Vec::new();
    for item in parsed.module.items {
        if let ItemKind::Meta(meta) = &item.kind
            && let Some(res) = parse_formal_meta_item_spanned_with_meta(
                source.file_id,
                &source.text,
                meta,
                item.public,
                sidecar_origin.clone(),
            )
        {
            match res {
                Ok(decl) => {
                    out.push(decl);
                    continue;
                }
                Err(e) => {
                    return Err(vec![zil_base::Diagnostic::error(
                        zil_base::Phase::Parse,
                        "E-PROVE-SIDECAR-PARSE",
                        Some(e.span),
                        e.message,
                    )]);
                }
            }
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
