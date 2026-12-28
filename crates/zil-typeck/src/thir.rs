//! Typed, name-resolved function bodies.
//!
//! Every expression carries its (inference) type; after
//! [`crate::infer`] finishes, every type is zonked to a closed form that
//! may still mention the declaration's own `Param`s. Place expressions are
//! `Local`, `Field`, `TupleField`, `Index` and `Deref`; every other kind is
//! a value expression.

use crate::ty::{AdtRef, ClosureRef, ScopeAddrSpec, TraitRef, Ty};
use zil_base::Span;
use zil_ir::body::{BinOp, ClosureCallMode, ClosureKind, IntrinsicOp, UnOp};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalId(pub u32);

/// Identifies the backing `ScopeArena` storage for a placement, compact dereference,
/// or callee scope argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScopeTarget {
    /// A local holding an owned `OpaqueKind::ScopeArena` (lexical block, iteration, or fn arena).
    LocalArena(LocalId),
    /// A `struct @S` local (by value, `&S`, or `&mut S`) whose final field is `__scope_arena`.
    StructLocal {
        local: LocalId,
        adt: AdtRef,
        /// `true` if `local` has type `&S` / `&mut S` and must be dereferenced first.
        is_ref: bool,
    },
    /// Hidden `&mut ScopeArena` / `&ScopeArena` parameter for the enclosing function's `u32`-th scope parameter.
    ParamArena(u32),
}

/// Identifies the target `AsyncTaskScope` for `go` / `go@s` (`zil_async.md §4.1, §4.2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskScopeTarget {
    /// Local holding an owned `OpaqueKind::AsyncTaskScope`.
    Local(LocalId),
    /// Hidden `&mut AsyncTaskScope` parameter for the enclosing function's `u32`-th scope parameter.
    Param(u32),
}

/// One candidate/handler arm of `select { p = e => h, ... }` (`zil_async.md §7`).
#[derive(Clone, Debug)]
pub struct ThirSelectArm {
    pub closure: ClosureRef,
    pub captures: Vec<Expr>,
    pub cand_ty: Ty,
    pub pat: Pat,
    pub handler: Expr,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FnRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForeignRef(pub u32);

#[derive(Clone, Debug)]
pub struct LocalInfo {
    pub name: String,
    pub ty: Ty,
    pub mutable: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ThirClosure {
    pub kind: ClosureKind,
    /// Types of the captured environment fields (in capture order).
    pub capture_tys: Vec<Ty>,
    pub locals: Vec<LocalInfo>,
    pub params: Vec<LocalId>,
    pub param_tys: Vec<Ty>,
    pub result: Ty,
    pub body: Expr,
}

#[derive(Clone, Debug)]
pub struct ThirFn {
    pub locals: Vec<LocalInfo>,
    pub params: Vec<LocalId>,
    pub body: Expr,
    pub closures: Vec<ThirClosure>,
    /// If this function returns `#Fn^/#Fn~/#Fn`, the concrete closure it returns.
    pub opaque_return: Option<ClosureRef>,
    /// If this function returns a non-callable `#Trait`, the concrete type it returns.
    pub opaque_return_ty: Option<Ty>,
}

/// Single-rounded IEEE binary32/binary64 representations of a float literal,
/// parsed directly from the decimal source spelling via `zil_base::numeric`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloatLit {
    pub f64_bits: Option<u64>,
    pub f32_bits: Option<u32>,
}

impl FloatLit {
    pub const ZERO: Self = Self {
        f64_bits: Some(0),
        f32_bits: Some(0),
    };

    pub const fn negate(self) -> Self {
        Self {
            f64_bits: match self.f64_bits {
                Some(bits) => Some(bits ^ 0x8000_0000_0000_0000),
                None => None,
            },
            f32_bits: match self.f32_bits {
                Some(bits) => Some(bits ^ 0x8000_0000),
                None => None,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lit {
    Unit,
    Bool(bool),
    /// Mathematical value; range-checked against the zonked type.
    Int(i128),
    /// Directly single-rounded IEEE bits for `f64` and `f32`.
    Float(FloatLit),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Lit(Lit),
    /// Reference to the n-th `const` generic parameter of the enclosing function.
    ConstGeneric(u32),
    /// Static UTF-8 byte slice literal (`&[u8]`).
    StaticUtf(Vec<u8>),
    Local(LocalId),
    /// The n-th captured environment field inside a closure body.
    Capture(u32),
    Field {
        base: Box<Expr>,
        adt: AdtRef,
        variant: u32,
        field: u32,
        args: Vec<Ty>,
    },
    TupleField {
        base: Box<Expr>,
        index: u32,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// `*base`: the target of an address, `Managed` carrier or `Desc`.
    /// Automatic dereference of a member or index base produces the same node.
    Deref(Box<Expr>),
    /// Dereference of a `ScopePtr` (`h.*`, `h.f`). Lowers to `Projection::Deref`
    /// for `Native` scopes and `Projection::CompactDeref(arena_local)` for `U32`/`U16`.
    ScopeDeref {
        ptr: Box<Expr>,
        arena: Option<ScopeTarget>,
        addr: ScopeAddrSpec,
    },
    /// Create a fresh backing `ScopeArena` for a lexical scope, loop iteration, or `struct @S`.
    ScopeArenaNew {
        addr: ScopeAddrSpec,
    },
    /// Reset a loop iteration's `ScopeArena` before the next iteration.
    ScopeArenaReset {
        target: ScopeTarget,
    },
    /// Place `value` into `target`, returning `T@target` (traps on OOM / full compact window).
    ScopePlace {
        target: ScopeTarget,
        addr: ScopeAddrSpec,
        value: Box<Expr>,
    },
    /// Fallible placement `try_place(target, value)` returning `T@target!AllocError<T>`.
    ScopeTryPlace {
        target: ScopeTarget,
        addr: ScopeAddrSpec,
        value: Box<Expr>,
    },
    /// Infallible zero-allocation unsizing coercion from concrete pointer (`T@p`, `T^`, `T~`)
    /// to dynamic fat pointer (`dyn Trait@p`, `dyn Trait^`, `dyn Trait~`, `(dyn Fn^/Fn~)@p`).
    UnsizeDyn {
        expr: Box<Expr>,
        concrete_ty: Ty,
    },
    /// `Pool.new()` -> `Pool<T>`.
    PoolNew,
    /// `pool.put(value)` -> `Key<@pool>`.
    PoolPut {
        pool: Box<Expr>,
        value: Box<Expr>,
    },
    /// `pool.get(key)` / `pool.get_mut(key)` -> `Option<T^>` / `Option<T~>`.
    PoolGet {
        pool: Box<Expr>,
        key: Box<Expr>,
        mutable: bool,
    },
    /// `pool.remove(key)` -> `Option<T>`.
    PoolRemove {
        pool: Box<Expr>,
        key: Box<Expr>,
    },
    /// `pool.len()` -> `usize`.
    PoolLen {
        pool: Box<Expr>,
    },
    /// Staged merge block `@g { ... }` / `lane: @g { ... }` (`zil_scope.md §8.2`).
    /// Normal completion commits `lane_local` into `target` and promotes the block result;
    /// any early exit crossing the block drops inner locals then rolls back `lane_local`.
    ScopeMerge {
        target: ScopeTarget,
        lane_local: LocalId,
        addr: ScopeAddrSpec,
        body: Box<Expr>,
    },
    /// Wrapper around a `for` loop body that invokes `close_fn(iter_local)` on every
    /// control-flow exit (`natural end`, `break`, `return`, `!`, outer `continue`; `zil_scope.md §5.1`).
    /// When `close_fn` is `None`, the concrete monomorphized iterator type (including generic
    /// type parameters and adapter wrappers such as `Map`/`Filter`) is inspected at lowering
    /// time to resolve any direct or upstream `close(self)` method.
    ForClose {
        iter_local: LocalId,
        iter_ty: Ty,
        close_fn: Option<FnRef>,
        args: Vec<Ty>,
        scope_addrs: Vec<ScopeAddrSpec>,
        body: Box<Expr>,
    },
    /// `Cell.new(value)` -> `Cell<T>`.
    CellNew {
        value: Box<Expr>,
    },
    /// `cell.get()` -> `T` (`T: Copy`).
    CellGet {
        cell: Box<Expr>,
    },
    /// `cell.set(value)` -> `()`.
    CellSet {
        cell: Box<Expr>,
        value: Box<Expr>,
    },
    /// `cell.replace(value)` -> `T`.
    CellReplace {
        cell: Box<Expr>,
        value: Box<Expr>,
    },
    /// `&place` / `&mut place`. A value operand is materialised in a
    /// temporary first. `two_phase` is true only for compiler-inserted mutable
    /// method-receiver borrows (`spec/scope.md §7.4`), which reserve the receiver
    /// via `Rvalue::Reserve` across subsequent argument evaluation and activate
    /// `Rvalue::Ref(Exclusive)` immediately before the call.
    Borrow {
        mutable: bool,
        place: Box<Expr>,
        two_phase: bool,
    },
    /// `place.^&` / `place.~&`: raw pointer without borrow loan (`zil_scope.md §4.4`).
    AddrOf {
        write: bool,
        place: Box<Expr>,
    },
    /// Raw pointer / reference conversion (`T~& -> T^&`, `T^ -> T^&`, `p.addr()`, `cast_mut`, `cast`).
    PtrCast {
        operand: Box<Expr>,
    },
    /// Unsafe raw pointer element offset (`p.add(n)`).
    PtrAdd {
        ptr: Box<Expr>,
        count: Box<Expr>,
    },
    /// `unsafe { ... }` block emitted with balanced `UnsafeEnter`/`UnsafeExit` instructions.
    UnsafeBlock(Box<Expr>),
    /// `sync { ... }` non-suspending block emitted with balanced `SyncEnter`/`SyncExit` instructions (`zil_async.md §3.2`).
    SyncBlock(Box<Expr>),
    /// `serial @w { ... }` lexical serial scope executor block (`spec/async.md §13`).
    SerialBlock {
        target: ScopeTarget,
        body: Box<Expr>,
    },
    /// Create a fresh `AsyncTaskScope` local for a lexical task scope (`zil_async.md §4.1`).
    TaskScopeNew,
    /// `go f(a)` / `go { ... }` / `go@s ...`: spawn a structured child task into `scope` (`zil_async.md §4.1`).
    Go {
        scope: TaskScopeTarget,
        closure: ClosureRef,
        captures: Vec<Expr>,
    },
    /// `t.wait()` -> `T` (`zil_async.md §4.3`).
    TaskWait(Box<Expr>),
    /// `t.cancel()` -> `Option<T>` (`zil_async.md §4.3`).
    TaskCancel(Box<Expr>),
    /// `task.try_reserve(f)` / `grp.try_reserve(f)` -> `Option<AsyncTaskReservation>` (`spec/async.md §4.5`).
    TaskTryReserve {
        scope: TaskScopeTarget,
        group: Option<Box<Expr>>,
    },
    /// `start(args...)`: consume reservation and launch child task into `scope` (`spec/async.md §4.5`).
    TaskReserveStart {
        scope: TaskScopeTarget,
        reservation: Box<Expr>,
        closure: ClosureRef,
        captures: Vec<Expr>,
    },
    /// `select { p = e => h, ... }` (`zil_async.md §7`).
    Select {
        arms: Vec<ThirSelectArm>,
    },
    /// `&place[start..end]` / `&mut place[start..end]` (or inclusive `..=`).
    SliceBorrow {
        mutable: bool,
        place: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// `seq.len() -> i64`.
    Len(Box<Expr>),
    Unary {
        op: UnOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Short-circuit `&&` (`and = true`) or `||`.
    Logical {
        and: bool,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Convert {
        operand: Box<Expr>,
    },
    FnRef {
        func: FnRef,
        type_args: Vec<Ty>,
    },
    ForeignRef(ForeignRef),
    Call {
        callee: FnRef,
        type_args: Vec<Ty>,
        /// Per-region `ScopeAddrSpec` specialization for callee's `region_params` (empty = all `Native`).
        scope_addrs: Vec<ScopeAddrSpec>,
        /// Hidden arena arguments `(callee_region_idx, target, mutable)` for placing / compact scope params
        /// determined by flow-sensitive use-point reaching provenance.
        scope_args: Vec<(u32, ScopeTarget, bool)>,
        /// Callee scope parameter indices whose conservative whole-function alias provenance is `Unknown`
        /// (must collapse to aliased `$seq_...` even when a valid use-point compact arena base exists).
        scope_alias_unknown: Vec<u32>,
        /// Hidden `&mut AsyncTaskScope` arguments `(callee_region_idx, target)` for cross-function `go@s`.
        task_scope_args: Vec<(u32, TaskScopeTarget)>,
        args: Vec<Expr>,
    },
    IndirectCall {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    Closure {
        id: ClosureRef,
        captures: Vec<Expr>,
    },
    ClosureFnRef(ClosureRef),
    ClosureCall {
        closure: Box<Expr>,
        mode: ClosureCallMode,
        args: Vec<Expr>,
    },
    TraitCall {
        trait_ref: TraitRef,
        trait_args: Vec<Ty>,
        method_args: Vec<Ty>,
        self_ty: Ty,
        method: String,
        args: Vec<Expr>,
    },
    DynCall {
        object: Box<Expr>,
        slot: u32,
        args: Vec<Expr>,
    },
    ForeignCall {
        callee: ForeignRef,
        args: Vec<Expr>,
    },
    Intrinsic {
        op: IntrinsicOp,
        args: Vec<Expr>,
    },
    /// A Record/Package value or an Enum variant; `fields` are in declaration
    /// (layout) order, while `eval_order` (when non-empty) records the exact
    /// source evaluation order (explicit fields in source order, followed by
    /// omitted defaults/spread fields in declaration order).
    Adt {
        adt: AdtRef,
        variant: u32,
        args: Vec<Ty>,
        fields: Vec<Expr>,
        eval_order: Vec<u32>,
    },
    /// Inject a value into the success (`ok = true`) or error (`ok = false`)
    /// arm of an error union.
    ErrorInject {
        ok: bool,
        value: Box<Expr>,
    },
    /// Inject a value into an anonymous union `A | B`.
    UnionInject {
        value: Box<Expr>,
    },
    /// `expr?`: unwrap success or return error early.
    Try(Box<Expr>),
    /// `#(expr)`: compile-time evaluation.
    CtEval(Box<Expr>),
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    /// `[v; N]` where `N` is a const generic parameter (`TyData::ArrayConst`),
    /// expanded into `N` copies of the evaluated `Copy` value during monomorphization.
    ArrayRepeat(Box<Expr>),
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        otherwise: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<Arm>,
    },
    Block(Vec<Stmt>),
    /// Labeled block `outer: { ... }` that can be exited with `break :outer [value];`.
    LabeledBlock(Box<Expr>),
    Loop(Box<Expr>),
    While {
        cond: Box<Expr>,
        body: Box<Expr>,
    },
    Break(usize, Option<Box<Expr>>),
    Continue(usize),
    Return(Option<Box<Expr>>),
    /// `place = value`, or `place = place op value` for a compound
    /// assignment (the place is evaluated once).
    Assign {
        place: Box<Expr>,
        op: Option<BinOp>,
        value: Box<Expr>,
    },
    /// `swap(a, b)`: in-place exchange of two mutable places (`zil_scope.md §2.3`).
    Swap {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `replace(p, v)` / `take(p)`: replace mutable place `p` with `v` and return old value (`zil_scope.md §2.3`).
    Replace {
        place: Box<Expr>,
        value: Box<Expr>,
    },
    /// Unconditional runtime trap/abort (`Never` type), e.g. from `.unwrap()` on `None`/`.err`.
    Trap,
}

/// Whether an expression denotes a place (storage) rather than a value.
pub fn is_place(kind: &ExprKind) -> bool {
    match kind {
        ExprKind::Local(_)
        | ExprKind::Capture(_)
        | ExprKind::Field { .. }
        | ExprKind::TupleField { .. }
        | ExprKind::Index { .. }
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. } => true,
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
        | ExprKind::UnsizeDyn { .. }
        | ExprKind::ScopeMerge { .. }
        | ExprKind::ForClose { .. }
        | ExprKind::PoolNew
        | ExprKind::PoolPut { .. }
        | ExprKind::PoolGet { .. }
        | ExprKind::PoolRemove { .. }
        | ExprKind::PoolLen { .. }
        | ExprKind::CellNew { .. }
        | ExprKind::CellGet { .. }
        | ExprKind::CellSet { .. }
        | ExprKind::CellReplace { .. }
        | ExprKind::Borrow { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::PtrAdd { .. }
        | ExprKind::UnsafeBlock(_)
        | ExprKind::SyncBlock(_)
        | ExprKind::SerialBlock { .. }
        | ExprKind::TaskScopeNew
        | ExprKind::Go { .. }
        | ExprKind::TaskWait(_)
        | ExprKind::TaskCancel(_)
        | ExprKind::TaskTryReserve { .. }
        | ExprKind::TaskReserveStart { .. }
        | ExprKind::Select { .. }
        | ExprKind::SliceBorrow { .. }
        | ExprKind::Len(_)
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. }
        | ExprKind::Logical { .. }
        | ExprKind::Convert { .. }
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::Call { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::Closure { .. }
        | ExprKind::ClosureFnRef(_)
        | ExprKind::ClosureCall { .. }
        | ExprKind::TraitCall { .. }
        | ExprKind::DynCall { .. }
        | ExprKind::ForeignCall { .. }
        | ExprKind::Intrinsic { .. }
        | ExprKind::Adt { .. }
        | ExprKind::ErrorInject { .. }
        | ExprKind::UnionInject { .. }
        | ExprKind::Try(_)
        | ExprKind::CtEval(_)
        | ExprKind::Tuple(_)
        | ExprKind::Array(_)
        | ExprKind::ArrayRepeat(_)
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Block(_)
        | ExprKind::LabeledBlock(_)
        | ExprKind::Loop(_)
        | ExprKind::While { .. }
        | ExprKind::Break(_, _)
        | ExprKind::Continue(_)
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. }
        | ExprKind::Trap => false,
    }
}

#[derive(Clone, Debug)]
pub enum Stmt {
    /// `let`/`var`: evaluate `init`, then bind by an irrefutable pattern.
    Let {
        pattern: Pat,
        init: Expr,
    },
    Expr(Expr),
    /// `defer { ... }`: evaluate block in LIFO order on every exit from the enclosing scope.
    Defer(Expr),
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub pattern: Pat,
    pub guard: Option<Box<Expr>>,
    /// Maps pattern locals that are non-Copy or `ref mut` to their guard-scope
    /// shared-reference (`&T`) locals so guard evaluation never consumes or
    /// mutably borrows the scrutinee before the guard succeeds.
    pub guard_refs: Vec<(LocalId, LocalId)>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Pat {
    pub kind: PatKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatKind {
    Wild,
    Binding(LocalId),
    /// `ref x` (`mutable = false`) or `ref mut x` (`mutable = true`).
    RefBinding {
        local: LocalId,
        mutable: bool,
    },
    /// Dereference pattern `&pat` / `&mut pat`: projects `Projection::Deref` onto
    /// the scrutinee place and matches the inner pattern against the pointee.
    Deref(Box<Pat>),
    Lit(Lit),
    Tuple(Vec<Pat>),
    /// A variant of an Enum, or the single variant of a Record/Package;
    /// one sub-pattern per declared field in declaration order.
    Adt {
        adt: AdtRef,
        variant: u32,
        args: Vec<Ty>,
        fields: Vec<Pat>,
    },
    /// `.ok(inner)` (`ok = true`) or `.err(inner)` (`ok = false`).
    ErrorArm {
        ok: bool,
        inner: Box<Pat>,
    },
    /// `Type(inner)` arm of an anonymous union `A | B`.
    UnionArm {
        member_ty: Ty,
        inner: Box<Pat>,
    },
}
