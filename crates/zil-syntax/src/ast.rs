//! Unverified, source-shaped named semantic AST (`zil_scope.md §2.5`, `zil_async.md §2`).
//!
//! No node in this module grants a capability. `Span` always refers to the original
//! UTF-8 byte range. Surface syntax symbols live solely in `crate::syntax_table`;
//! downstream stages consume only these named AST nodes.

use zil_base::{ModuleId, Span};

#[derive(Clone, Debug, PartialEq)]
pub struct Module {
    pub id: ModuleId,
    pub items: Vec<Item>,
    pub span: Span,
    /// True iff parsing encountered any formal directive or contextual `ghost` modifier;
    /// allows zero-overhead fast path when false.
    pub has_formal_or_ghost: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub kind: ItemKind,
    pub attributes: Vec<Attribute>,
    pub public: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ItemKind {
    Import(Import),
    Function(Function),
    Aggregate(Aggregate),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplBlock),
    TypeAlias(TypeAlias),
    Const(ConstDecl),
    Extern {
        abi: String,
        trusted: bool,
        function: Function,
    },
    Meta(MetaItem),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub syntax: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    /// Request-local original/specialized Source owner. Parser and raw CTAST
    /// leave this absent; only the actual specialization ledger consumes it.
    pub semantic: SemanticContextMarker,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeRef>,
    pub where_clause: Vec<BoundClause>,
    /// `with ...` contract (`Contract` node from `spec/scope.md §2.5`, `spec/async.md §2`).
    pub with_contract: Option<Contract>,
    pub body: FunctionBody,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FunctionBody {
    Block(Block),
    Expression(Expr),
    Declaration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub mutable: bool,
    pub ghost: bool,
    pub name: String,
    pub ty: TypeRef,
    pub attributes: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GenericParam {
    pub name: String,
    pub kind: GenericParamKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GenericParamKind {
    Type(Vec<TypeRef>),
    /// `ScopeParam{s}` (`<@s>`).
    Scope,
    Const(TypeRef),
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoundClause {
    pub subject: BoundSubject,
    pub bounds: Vec<TypeRef>,
    pub scope_bound: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BoundSubject {
    Type(TypeRef),
    Scope(String),
}

/// Scope target reference (`p`, `self`, `self.live`) used in `T@p`, `x@p`, `@g { ... }`, `go@s`, `<@s>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScopeRef {
    pub path: Vec<String>,
}

impl ScopeRef {
    pub fn single(name: impl Into<String>) -> Self {
        Self {
            path: vec![name.into()],
        }
    }
    pub fn as_single_name(&self) -> Option<&str> {
        (self.path.len() == 1).then(|| self.path[0].as_str())
    }
}

/// Borrow source reference (`a`, `self.src`, `(a, b)`) used in `Ref{ty, unique, source}`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SourceRef {
    Path(Vec<String>),
    Set(Vec<SourceRef>),
}

impl SourceRef {
    pub fn single(name: impl Into<String>) -> Self {
        Self::Path(vec![name.into()])
    }
    pub fn as_single_name(&self) -> Option<&str> {
        match self {
            Self::Path(path) if path.len() == 1 => Some(path[0].as_str()),
            _ => None,
        }
    }
}

/// Compact/native addressing mode for `ScopeStruct` (`struct @S`, `struct @S: u32`, `struct @S: u16`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScopeAddr {
    Native,
    U32,
    U16,
}

/// ZIL 2.0 `Contract` (`with ...`) attached to functions and function types.
#[derive(Clone, Debug, PartialEq)]
pub struct Contract {
    pub items: Vec<ContractItem>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContractItem {
    /// `with sync` (`Contract{sync}`).
    Sync(Span),
    /// `with trust` (`Contract{trust}`).
    Trust(Span),
    /// `with @p^`, `with @p~`, `with @p{T.f~, T.g^, @}`, `with self{stats~, _^}`.
    Access(Access),
}

/// `Access{scope, mode}` (`zil_scope.md §2.5, §7.3`).
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub scope: AccessTarget,
    pub mode: AccessMode,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessTarget {
    Scope(ScopeRef),
    SelfReceiver,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccessMode {
    Read,
    Write,
    Fields(Vec<FieldAccess>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldAccess {
    /// `@` placement permission inside `@p{ ..., @ }`.
    Place(Span),
    /// Field path (`T.f~`, `T.g^`, `stats~`, `_^`, `_~`).
    Field {
        path: Vec<String>,
        wildcard: bool,
        unique: bool,
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypeRef {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TypeKind {
    Named {
        path: Vec<String>,
        args: Vec<GenericArg>,
    },
    /// `Ref{ty, unique, source}` (`T^`, `T^p`, `T~`, `T~p`).
    Ref {
        ty: Box<TypeRef>,
        unique: bool,
        source: Option<SourceRef>,
    },
    /// `ScopePtr{ty, scope}` (`T@`, `T@p`).
    ScopePtr {
        ty: Box<TypeRef>,
        scope: Option<ScopeRef>,
    },
    /// `RawPtr{ty, write}` (`T^&`, `T~&`).
    RawPtr {
        ty: Box<TypeRef>,
        write: bool,
    },
    Tuple(Vec<TypeRef>),
    Group(Box<TypeRef>),
    Array {
        element: Box<TypeRef>,
        length: Option<Box<Expr>>,
    },
    Function {
        params: Vec<TypeRef>,
        result: Box<TypeRef>,
        contract: Option<Contract>,
    },
    ForeignFunction {
        abi: String,
        params: Vec<TypeRef>,
        result: Box<TypeRef>,
    },
    /// `Optional{ty}` (`T?`).
    Optional {
        ty: Box<TypeRef>,
    },
    /// `ErrorUnion{ok, err}` (`T!E`).
    ErrorUnion {
        ok: Box<TypeRef>,
        err: Box<TypeRef>,
    },
    Union(Vec<TypeRef>),
    Dyn {
        path: Vec<String>,
        args: Vec<GenericArg>,
        /// Explicit closed binding/finite slot list; never inferred from uses.
        bindings: Vec<DynBinding>,
    },
    /// `ForScope{scope, ty}` (`for<@a> T`).
    ForScope {
        scope: String,
        ty: Box<TypeRef>,
    },
    /// Relaxed trait bound (`?Linear`) allowed only in generic/where bound lists (`spec/scope.md §5.1`).
    Relaxed(Box<TypeRef>),
    /// Unified callable protocol (`Fn^(A) -> R`, `Fn~(A) -> R`, `Fn(A) -> R`).
    Callable {
        mode: CallableMode,
        params: Vec<TypeRef>,
        result: Box<TypeRef>,
    },
    /// Prefix anonymous static trait bound (`#Trait`, `#A + B`, `#Fn~(A) -> R`).
    AnonymousBound(Vec<TypeRef>),
    /// Wildcard return type `_` in callable protocol bounds (`Fn~(A) -> _`, bound to `F.Output`).
    Wildcard,
    MetaEval(Box<Expr>),
    MetaSplice(Box<Expr>),
    MetaBlock(Block),
}

/// Calling capability of a unified `Fn` protocol (`spec/traits.md §2.1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallableMode {
    /// `Fn^(A) -> R`: shared repeatable call (corresponds to `self^`).
    Shared,
    /// `Fn~(A) -> R`: exclusive repeatable call (corresponds to `self~`).
    Exclusive,
    /// `Fn(A) -> R`: consuming call (corresponds to `self`).
    Once,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DynBinding {
    pub kind: DynBindingKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
// Variants are parser output consumed once; boxing would ripple through the parser.
#[allow(clippy::large_enum_variant)]
pub enum DynBindingKind {
    Type {
        member: Vec<String>,
        value: TypeRef,
    },
    Constant {
        member: Vec<String>,
        ty: TypeRef,
        value: Expr,
    },
    Method {
        member: Vec<String>,
        arguments: Vec<GenericArg>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum GenericArg {
    /// Explicit scope actual (`@a`, `@self.live`), resolved against its lexical declaration.
    Scope(ScopeRef),
    Type(TypeRef),
    Const(Expr),
    /// A trait-application premise, never an ordinary Type/Const/Scope actual.
    /// Only type equations and explicitly typed constant equations are legal.
    AssociatedBinding(DynBinding),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateKind {
    Struct,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Aggregate {
    pub kind: AggregateKind,
    /// `Some(addr)` marks `ScopeStruct{S, addr}` (`struct @S`, `struct @S: u32`, `struct @S: u16`).
    pub scope_addr: Option<ScopeAddr>,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub fields: Vec<Field>,
    pub methods: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: TypeRef,
    pub default: Option<Expr>,
    pub public: bool,
    pub ghost: bool,
    pub attributes: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnumDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<Variant>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub name: String,
    pub fields: VariantFields,
    pub attributes: Vec<Attribute>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VariantFields {
    Unit,
    Tuple(Vec<VariantTupleField>),
    Record(Vec<Field>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct VariantTupleField {
    pub ty: TypeRef,
    pub span: Span,
}
impl std::ops::Deref for VariantTupleField {
    type Target = TypeRef;
    fn deref(&self) -> &TypeRef {
        &self.ty
    }
}
impl std::ops::DerefMut for VariantTupleField {
    fn deref_mut(&mut self) -> &mut TypeRef {
        &mut self.ty
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TraitDecl {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub bounds: Vec<TypeRef>,
    pub members: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImplBlock {
    pub generics: Vec<GenericParam>,
    /// True for negative capability impls (`impl !Send for S {}`, `impl !Share for S {}`).
    pub negative: bool,
    pub trait_type: Option<TypeRef>,
    pub target: TypeRef,
    pub receiver_default: Option<Param>,
    pub where_clause: Vec<BoundClause>,
    pub members: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TypeAlias {
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub bounds: Vec<TypeRef>,
    pub value: Option<TypeRef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConstDecl {
    pub name: String,
    pub ty: Option<TypeRef>,
    pub value: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub path: Vec<String>,
    pub arguments: Vec<Expr>,
    pub string_value: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub statements: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
    /// Request-local production token; absent in parsed/original syntax.
    pub semantic: SemanticContextMarker,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StmtKind {
    /// Redundant standalone/consecutive semicolon (`;`).
    Empty,
    Binding {
        mutable: bool,
        pattern: Pattern,
        ty: Option<TypeRef>,
        value: Expr,
    },
    /// Canonical explicit discard statement `_ = expr;`.
    Discard(Expr),
    Defer(Block),
    Assign {
        target: Expr,
        op: AssignOp,
        value: Expr,
    },
    /// `CoalesceAssign{target, value}` (`a ??= v;`).
    CoalesceAssign {
        target: Expr,
        value: Expr,
    },
    /// `XorAssign{target, value}` (`a |^= v;`).
    XorAssign {
        target: Expr,
        value: Expr,
    },
    /// Expression statement (`expr;` with `has_semi = true`, or block-headed
    /// mid-block statement without `;` with `has_semi = false`).
    Expression {
        expr: Expr,
        has_semi: bool,
    },
    Meta(MetaStatement),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Expression(Expr),
    Let { pattern: Pattern, value: Expr },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Set,
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    BitAnd,
    BitOr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PatternKind {
    Name(String),
    Wildcard,
    Literal(Literal),
    /// Borrow-binding pattern `p^` (`unique = false`) / `p~` (`unique = true`).
    BindRef {
        unique: bool,
        pattern: Box<Pattern>,
    },
    /// Non-empty optional pattern `p?` (`zil_scope.md §2.3`).
    BindSome {
        pattern: Box<Pattern>,
    },
    /// Dereference pattern matching through a reference scrutinee.
    Deref {
        mutable: bool,
        pattern: Box<Pattern>,
    },
    /// Explicit `.ok(pattern)` / `.err(pattern)` ErrorUnion tag selection.
    /// Ordinary type, active-tag, place and ownership checks still apply.
    ErrorArm {
        is_error: bool,
        pattern: Box<Pattern>,
    },
    Tuple(Vec<Pattern>),
    Constructor {
        path: Vec<String>,
        arguments: Vec<Pattern>,
        has_parens: bool,
    },
    RecordConstructor {
        path: Vec<String>,
        fields: Vec<RecordPatternField>,
        rest: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordPatternField {
    pub name: String,
    pub pattern: Pattern,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
    /// A linear owner/role event bundle consumed at the real Core emission.
    /// This transport token is never a semantic or Source-fidelity proof.
    pub semantic: SemanticContextMarker,
}

/// General expression/declaration production address. Syntax equality ignores
/// request-local transport, so every consumer must check the raw ledger slot.
#[derive(Clone, Copy, Debug)]
pub struct SemanticContextMarker(u32);
impl Default for SemanticContextMarker {
    fn default() -> Self {
        Self(u32::MAX)
    }
}
impl SemanticContextMarker {
    pub fn untrusted(index: u32) -> Self {
        Self(index)
    }
    pub fn raw_index(self) -> Option<u32> {
        (self.0 != u32::MAX).then_some(self.0)
    }
}
impl PartialEq for SemanticContextMarker {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// A request-local relocation reference, not source syntax or a semantic claim.
/// Only a matching elaboration ledger may consume it. Incoming raw references
/// must be cleared and rebuilt; cloning is not a second context production.
/// Syntax equality deliberately ignores this transport detail. Consumers must
/// compare `raw_index()` and validate the actual ledger, never compare markers.
#[derive(Clone, Copy, Debug)]
pub struct ClosureContextMarker(u32);
impl Default for ClosureContextMarker {
    fn default() -> Self {
        Self(u32::MAX)
    }
}
impl ClosureContextMarker {
    /// MAX is the absent sentinel, never a valid ledger slot. Interpreting an
    /// absent marker grants no authority; all actual contexts are reproduced.
    pub fn untrusted(index: u32) -> Self {
        Self(index)
    }
    pub fn raw_index(self) -> Option<u32> {
        (self.0 != u32::MAX).then_some(self.0)
    }
}
impl PartialEq for ClosureContextMarker {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// Single step in an `OptionalChain{expr, postfix}` (`zil_scope.md §2.5, §2.6`).
#[derive(Clone, Debug, PartialEq)]
pub enum ChainStep {
    /// `?.f` or `.f` inside a short-circuiting chain (`optional = true` for `?.`).
    Member {
        member: MemberName,
        optional: bool,
        span: Span,
    },
    /// `?[i]` or `[i]` inside a short-circuiting chain (`optional = true` for `?[`).
    Index {
        index: Box<Expr>,
        optional: bool,
        span: Span,
    },
    /// `[start..end]`, `[start..=end]`, `?[start..end]`, `?[start..=end]` slice inside a chain.
    Slice {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
        optional: bool,
        span: Span,
    },
    /// `(args)` or `?(args)` call inside a chain (`optional = true` for `?(`).
    Call {
        arguments: Vec<Argument>,
        optional: bool,
        span: Span,
    },
    /// `.<>` type application inside a chain.
    TypeApply {
        arguments: Vec<GenericArg>,
        span: Span,
    },
    /// `:>` checked numeric cast inside a chain (`a?.n:>u8`).
    NumericCast {
        target: String,
        target_span: Span,
        span: Span,
    },
    /// `!` propagate inside a chain (`a?.b()!.c`).
    Propagate { span: Span },
    /// `.*` dereference inside a chain.
    Deref { span: Span },
    /// `^` / `~` borrow inside a chain.
    Borrow { unique: bool, span: Span },
    /// `.^&` / `.~&` raw addr-of inside a chain.
    AddrOf { write: bool, span: Span },
    /// `@` / `@p` placement inside a chain.
    Place { scope: Option<ScopeRef>, span: Span },
}

/// Body of `Go{scope, body}` (`zil_async.md §2`).
#[derive(Clone, Debug, PartialEq)]
pub enum GoBody {
    Expr(Box<Expr>),
    Block(Block),
}

/// Arm of `Select{arms}` (`zil_async.md §2, §7`).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectArm {
    pub pattern: Pattern,
    pub candidate: Expr,
    pub handler: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Literal(Literal),
    Name(String),
    ReceiverMember(String),
    Group(Box<Expr>),
    /// Generated value type context. Source parsing does not create this form;
    /// ordinary expansion and semantic kernels still check the full candidate.
    Ascribed {
        ty: TypeRef,
        value: Box<Expr>,
    },
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    /// `Not{expr}` (`!x`: boolean logical NOT and integer bitwise NOT).
    Not {
        expr: Box<Expr>,
    },
    /// `Neg{expr}` (`-x`).
    Neg {
        expr: Box<Expr>,
    },
    /// `Borrow{expr, unique}` (`x^` / `x~`).
    Borrow {
        expr: Box<Expr>,
        unique: bool,
    },
    /// `Deref{expr}` (`x.*`).
    Deref {
        expr: Box<Expr>,
    },
    /// `Place{expr, scope}` (`x@` / `x@p`).
    Place {
        expr: Box<Expr>,
        scope: Option<ScopeRef>,
    },
    /// `AddrOf{expr, write}` (`x.^&` / `x.~&`).
    AddrOf {
        expr: Box<Expr>,
        write: bool,
    },
    /// `Propagate{expr}` (`x!`).
    Propagate {
        expr: Box<Expr>,
    },
    /// `OptionalChain{expr, postfix}` (`x?.f`, `x?.m(a)`, `x?[i]`, `a?.b()!.c`).
    OptionalChain {
        expr: Box<Expr>,
        postfix: Vec<ChainStep>,
    },
    /// `Coalesce{expr, else_expr}` (`x ?? d`).
    Coalesce {
        expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    /// `Xor{left, right}` (`a |^ b`).
    Xor {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Pipeline {
        input: Box<Expr>,
        target: Box<Expr>,
    },
    /// Postfix `value match { pat => body, ... }` expression (`Pipeline` precedence, left-associative).
    Match {
        value: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Member {
        object: Box<Expr>,
        member: MemberName,
    },
    TypeApply {
        callee: Box<Expr>,
        arguments: Vec<GenericArg>,
    },
    /// Checked numeric conversion postfix (`x:>i64`, `a?.n:>u8`).
    NumericCast {
        expr: Box<Expr>,
        target: String,
        target_span: Span,
    },
    Call {
        callee: Box<Expr>,
        arguments: Vec<Argument>,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Slice {
        object: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// Repeat array literal `[value; length]`.
    ArrayRepeat {
        value: Box<Expr>,
        length: Box<Expr>,
    },
    Record {
        ty: Option<Box<Expr>>,
        base: Option<Box<Expr>>,
        fields: Vec<RecordField>,
    },
    Closure {
        context: ClosureContextMarker,
        move_capture: bool,
        params: Vec<ClosureParam>,
        return_type: Option<TypeRef>,
        body: Box<Expr>,
    },
    /// Unified `if` / `if let` expression (`if cond { ... } [else { ... } | else if ...]`).
    If {
        condition: Box<Condition>,
        then_body: Block,
        else_body: Option<Box<Expr>>,
    },
    /// `while` / `while let` expression (evaluates to `()`).
    While {
        label: Option<String>,
        condition: Box<Condition>,
        body: Block,
    },
    /// `for` expression (evaluates to `()`).
    For {
        label: Option<String>,
        pattern: Pattern,
        iterable: Box<Expr>,
        body: Block,
    },
    /// `loop` expression (evaluates to `!` if no `break`, else join of `break` values).
    Loop {
        label: Option<String>,
        body: Block,
    },
    /// `unsafe { ... }` expression.
    Unsafe(Block),
    /// `Merge{label, scope, body}` (`@g { ... }`, `name: @g { ... }`).
    Merge {
        label: Option<String>,
        scope: ScopeRef,
        body: Block,
    },
    /// `Go{scope, body}` (`go f(a)`, `go { ... }`, `go@s f(a)`, `go@s { ... }`).
    Go {
        scope: Option<ScopeRef>,
        body: GoBody,
    },
    /// `Select{arms}` (`select { p = e => h, ... }`).
    Select {
        arms: Vec<SelectArm>,
    },
    /// `SyncBlock{block}` (`sync { ... }`).
    SyncBlock {
        block: Block,
    },
    /// `SerialBlock{scope, body}` (`serial @w { ... }`, `spec/async.md §2, §13`).
    SerialBlock {
        scope: ScopeRef,
        body: Block,
    },
    /// Bare or labeled block expression (`{ ... }`, `outer: { ... }`).
    Block {
        label: Option<String>,
        block: Block,
    },
    /// Diverging control expressions (`return [expr]`, `break [:label] [expr]`, `continue [:label]`).
    Return(Option<Box<Expr>>),
    Break {
        label: Option<String>,
        value: Option<Box<Expr>>,
    },
    Continue(Option<String>),
    MetaEval(Box<Expr>),
    MetaSplice(Box<Expr>),
    Quote {
        category: SyntaxCategory,
        template: QuoteTemplate,
    },
    MetaBlock {
        label: Option<String>,
        block: Block,
    },
    /// `SyntaxExt{path, tree}` (`#name { ... }`).
    SyntaxExt {
        path: Vec<String>,
        tree: TokenTree,
    },
}

/// CT syntax categories are not ordinary runtime types or verification tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxCategory {
    Expr,
    Type,
    StmtList,
    ItemList,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteNameNamespace {
    Value,
    Type,
    Member,
    Module,
    Label,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteNameRole {
    Binding,
    Reference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteHoleKind {
    Expr,
    Type,
    StmtList,
    ItemList,
    Ident {
        namespace: QuoteNameNamespace,
        role: QuoteNameRole,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuoteHole {
    pub kind: QuoteHoleKind,
    pub value: Box<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuoteTemplate {
    pub tree: QuoteTokenTree,
    pub holes: Vec<QuoteHole>,
    /// Literal identifier tokens only, excluding this layer's hole expressions.
    /// These are exact source sites, not a scope or binding proof.
    pub name_sites: Vec<QuoteNameSite>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuoteNameSite {
    pub span: Span,
    pub token_index: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuoteTokenTree {
    pub delimiter: Delimiter,
    pub children: Vec<QuoteTokenTreeEntry>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QuoteTokenTreeEntry {
    Token {
        text: String,
        span: Span,
    },
    Tree(QuoteTokenTree),
    /// Index into this quote layer's QuoteTemplate::holes.
    Hole {
        index: u32,
        span: Span,
    },
}

/// Literal spelling is retained verbatim, including quotes and escape sequences.
/// Numeric interpretation and the expected type belong to zil-typeck.
#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    Integer(String),
    Float(String),
    String(String),
    Char(String),
    ByteChar(String),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Multiply,
    Divide,
    Remainder,
    MultiplyWrapping,
    Add,
    Subtract,
    AddWrapping,
    SubtractWrapping,
    ShiftLeft,
    ShiftRight,
    BitAnd,
    BitOr,
    Range,
    RangeInclusive,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MemberName {
    Name(String),
    /// Materialized reflected member, never constructed by source parsing.
    /// The owner remains an ordinary untrusted type constraint.
    Constrained {
        name: String,
        owner: Box<TypeRef>,
    },
    TupleIndex(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Argument {
    pub spread: bool,
    pub ghost: bool,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordField {
    pub name: String,
    pub value: Option<Expr>,
    pub ghost: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClosureParam {
    pub name: String,
    pub ty: Option<TypeRef>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenTree {
    pub delimiter: Delimiter,
    pub children: Vec<TokenTreeEntry>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delimiter {
    Parenthesis,
    Bracket,
    Brace,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenTreeEntry {
    Token { text: String, span: Span },
    Tree(TokenTree),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalItemKind {
    Spec,
    Inv,
    Model,
    Lemma,
    Law,
    Protocol,
    Proof,
    Axiom,
    GhostStruct,
}

impl FormalItemKind {
    pub fn keyword(self) -> &'static str {
        match self {
            FormalItemKind::Spec => "spec",
            FormalItemKind::Inv => "inv",
            FormalItemKind::Model => "model",
            FormalItemKind::Lemma => "lemma",
            FormalItemKind::Law => "law",
            FormalItemKind::Protocol => "protocol",
            FormalItemKind::Proof => "proof",
            FormalItemKind::Axiom => "axiom",
            FormalItemKind::GhostStruct => "ghost",
        }
    }
}

/// Provenance of a formal declaration (inline in `.zil` source vs `.zilp` sidecar file).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FormalOrigin {
    #[default]
    Inline,
    Sidecar(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormalItem {
    pub kind: FormalItemKind,
    pub raw: String,
    pub public: bool,
    pub origin: FormalOrigin,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormalStmtKind {
    Proof,
    Invariant,
    Assert,
    Reason,
    Decreases,
    Ghost,
}

impl FormalStmtKind {
    pub fn keyword(self) -> &'static str {
        match self {
            FormalStmtKind::Proof => "proof",
            FormalStmtKind::Invariant => "invariant",
            FormalStmtKind::Assert => "assert",
            FormalStmtKind::Reason => "reason",
            FormalStmtKind::Decreases => "decreases",
            FormalStmtKind::Ghost => "ghost",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormalStmt {
    pub kind: FormalStmtKind,
    pub raw: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MetaItem {
    If {
        condition: Expr,
        then_items: Vec<Item>,
        else_items: Vec<Item>,
    },
    For {
        binding: String,
        iterable: Expr,
        items: Vec<Item>,
    },
    Emit(Expr),
    /// Formal specification anchor (`[pub] #spec [assume] [name] { ... }`).
    Spec {
        name: Option<String>,
        assume: bool,
        body: TokenTree,
        span: Span,
    },
    /// Private formal proof anchor (`#proof [name] { ... }`); never alters runtime ABI.
    Proof {
        name: Option<String>,
        body: TokenTree,
        span: Span,
    },
    /// Rich formal declaration (`#model`, `#lemma`, `#law`, `#protocol`, `#inv`, `#axiom`,
    /// `#ghost`, or parameterized `#spec`/`#proof`).
    Formal(FormalItem),
}

#[derive(Clone, Debug, PartialEq)]
pub enum MetaStatement {
    If {
        condition: Expr,
        then_body: Block,
        else_body: Option<Block>,
    },
    For {
        binding: String,
        iterable: Expr,
        body: Block,
    },
    Emit(Expr),
    Formal(FormalStmt),
}
