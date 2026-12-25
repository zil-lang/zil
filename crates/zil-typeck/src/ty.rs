//! typeck-internal types with inference variables.
//!
//! These types never leave the crate: after inference every type is
//! resolved ("zonked") to a closed form and interned into the body
//! `TyTable` by the builder. The constructors mirror the subset of
//! `body::TyKind` that Source can currently name; a construct that has no
//! internal form yet is reported as `Unsupported`, never approximated.

use crate::thir::FnRef;
use std::collections::HashMap;
use zil_ir::body::{ClosureKind, FloatTy, IntTy, ScopeAddr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ty(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AdtRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClosureRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TraitRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarId(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeAddrVarId(u32);

/// Scope addressing representation during type inference and specialization.
///
/// Ordinary structs with bare `T@` fields and generic `<@r>` functions are
/// polymorphic over whether the target scope uses native pointers (`Native`)
/// or compact offsets (`U32` / `U16`); monomorphization instantiates concrete
/// `ScopeAddr` values into body IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeAddrSpec {
    Concrete(ScopeAddr),
    /// Inherits the addressing mode of the enclosing declaration's `n`-th scope parameter.
    Param(u32),
    /// Inference variable resolved from placement target / expected type (defaults to `Native`).
    Var(ScopeAddrVarId),
}

impl ScopeAddrSpec {
    pub const NATIVE: Self = Self::Concrete(ScopeAddr::Native);

    pub fn is_native_concrete(self) -> bool {
        matches!(self, Self::Concrete(ScopeAddr::Native))
    }

    #[allow(dead_code)]
    pub fn as_concrete(self) -> Option<ScopeAddr> {
        match self {
            Self::Concrete(a) => Some(a),
            Self::Param(_) | Self::Var(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VarKind {
    General,
    /// Unsuffixed integer literal; defaults to `i32`.
    Int,
    /// Unsuffixed float literal; defaults to `f64`.
    Float,
}

/// Built-in opaque runtime objects known to typeck.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OpaqueKind {
    Mutex(Ty),
    MutexGuard(Ty),
    ForeignHandle,
    CVoid,
    ForeignCallback {
        params: Vec<Ty>,
        result: Ty,
    },
    SyncCell(zil_ir::body::SyncCellKind),
    /// Backing slot storage for a lexical scope, iteration scope, or `struct @S`.
    ScopeArena(ScopeAddrSpec),
    /// Generational slot pool `Pool<T>`.
    Pool(Ty),
    /// Generational handle `Key<@p>` bound to a specific `Pool<T>` instance.
    PoolKey(Option<u32>),
    /// Single-threaded interior-mutability cell `Cell<T>` (`Send` if `T: Send`, `!Share`).
    Cell(Ty),
    /// First-class owned growable array `Vec<T>` (value-owned, no legacy Desc wrapper).
    Vec(Ty),
    /// O(1) owning forward consumption cursor over a `Vec<T>`'s storage.
    VecIntoIter(Ty),
    /// Structured-concurrency task scope (`zil_async.md §4.1, §5.1`).
    AsyncTaskScope(Option<u32>),
    /// Structured-concurrency task handle `Task<@s, T>` (`zil_async.md §4.3`).
    AsyncTask {
        region: Option<u32>,
        result: Ty,
    },
    /// Bounded task launch group `TaskGroup` / `task.Group` (`spec/async.md §4.6`).
    AsyncTaskGroup,
    /// One-shot launch reservation returned by `try_reserve(f)` (`spec/async.md §4.5`).
    AsyncTaskReservation {
        region: Option<u32>,
        target_fn: FnRef,
        type_args: Vec<Ty>,
        params: Vec<Ty>,
        result: Ty,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TyData {
    Unit,
    Bool,
    Never,
    Int(IntTy),
    Float(FloatTy),
    Adt {
        adt: AdtRef,
        args: Vec<Ty>,
        regions: Vec<Option<u32>>,
        /// Per-region addressing specialization; empty means all `Concrete(Native)`.
        scope_addrs: Vec<ScopeAddrSpec>,
    },
    Tuple(Vec<Ty>),
    /// Anonymous tagged sum `A | B`: flattened, canonically sorted.
    /// `dedup` is `true` only for chain-synthesized error unions containing unresolved
    /// generic/inference members where monomorphization may collapse identical errors;
    /// explicit written unions (`dedup: false`) always reject duplicate members.
    Union {
        members: Vec<Ty>,
        dedup: bool,
    },
    Array {
        element: Ty,
        length: u32,
    },
    Slice(Ty),
    /// Safe borrowed pointer `T^` / `T~`.
    Ref {
        region: Option<u32>,
        mutable: bool,
        pointee: Ty,
    },
    /// Scope pointer `T@` / `T@p`.
    ScopePtr {
        scope: Option<u32>,
        addr: ScopeAddrSpec,
        pointee: Ty,
    },
    /// Raw pointer `T^&` / `T~&` (`zil_scope.md §4.4`).
    RawPtr {
        write: bool,
        pointee: Ty,
    },
    /// Owning responsibility carrier of a resource or built-in opaque object.
    /// Non-owning descriptor of a resource or built-in opaque object.
    Opaque(OpaqueKind),
    /// `E!T`: `ok` is the success arm `T`, `err` is the error arm `E`.
    ErrorUnion {
        ok: Ty,
        err: Ty,
    },
    /// `fn(P...) -> R [with sync, trust]`: non-capturing function pointer.
    FnPtr {
        params: Vec<Ty>,
        result: Ty,
        requires_trust: bool,
        sync_only: bool,
    },
    /// A unique closure expression inside `owner`.
    Closure {
        owner: FnRef,
        id: ClosureRef,
        owner_args: Vec<Ty>,
        owner_scope_addrs: Vec<ScopeAddr>,
        owner_scope_eq: Vec<u32>,
        kind: ClosureKind,
        params: Vec<Ty>,
        result: Ty,
    },
    /// Return-position `#Fn^/#Fn~/#Fn` of `owner`.
    ImplCallable {
        owner: FnRef,
        owner_args: Vec<Ty>,
        owner_scope_addrs: Vec<ScopeAddr>,
        owner_scope_eq: Vec<u32>,
        kind: ClosureKind,
        params: Vec<Ty>,
        result: Ty,
    },
    /// Return-position non-callable `#Trait` of `owner`.
    /// Declared bounds live on `FnDecl::opaque_return_bounds`.
    OpaqueReturn {
        owner: FnRef,
        owner_args: Vec<Ty>,
    },
    /// `dyn Trait<Args, Assoc = T>` unsized pointee.
    Dyn {
        trait_ref: TraitRef,
        trait_args: Vec<Ty>,
        trait_regions: Vec<Option<u32>>,
        assoc_bindings: Vec<(String, Ty)>,
    },
    /// Built-in callable trait object unsized pointee (`dyn Fn^(A) -> R`, `dyn Fn~(A) -> R`, `dyn Fn(A) -> R`).
    DynCallable {
        kind: ClosureKind,
        params: Vec<Ty>,
        result: Ty,
    },
    /// `Box<dyn Trait<Args, Assoc = T>>` or `Box<dyn Trait<Args, Assoc = T>, Context<@a>>` owned trait object.
    BoxDyn {
        trait_ref: TraitRef,
        trait_args: Vec<Ty>,
        trait_regions: Vec<Option<u32>>,
        assoc_bindings: Vec<(String, Ty)>,
        context: Option<Ty>,
    },
    /// The n-th type parameter of the enclosing generic declaration.
    Param(u32),
    /// `Self` inside a trait method signature.
    SelfParam,
    /// Associated type projection (`I.Item`, `M.Output`, `Self.Item`).
    Assoc {
        base: Ty,
        trait_ref: Option<TraitRef>,
        name: String,
    },
    /// Fixed-size array whose length is a const generic parameter or inference variable.
    ArrayConst {
        element: Ty,
        length: Ty,
    },
    /// The n-th generic parameter when it is a `const` integer parameter.
    ConstParam(u32),
    /// Concrete instantiated integer const generic argument.
    ConstU32(u32),
    /// Compile-time first-class `Type` value (carries real interned `Ty` identity).
    Type,
    Var(VarId),
    /// Already diagnosed; unifies with everything to avoid cascades.
    Error,
}

#[derive(Default)]
pub struct Types {
    data: Vec<TyData>,
    by_data: HashMap<TyData, Ty>,
    vars: Vec<(VarKind, Option<Ty>)>,
    scope_addr_vars: Vec<Option<ScopeAddrSpec>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Mismatch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnionError {
    TooFew,
    Duplicate(Ty),
}

fn int_rank(i: IntTy) -> u8 {
    match i {
        IntTy::I8 => 0,
        IntTy::I16 => 1,
        IntTy::I32 => 2,
        IntTy::I64 => 3,
        IntTy::Isize => 4,
        IntTy::U8 => 5,
        IntTy::U16 => 6,
        IntTy::U32 => 7,
        IntTy::U64 => 8,
        IntTy::Usize => 9,
    }
}

fn float_rank(f: FloatTy) -> u8 {
    match f {
        FloatTy::F32 => 0,
        FloatTy::F64 => 1,
    }
}

fn closure_kind_rank(k: ClosureKind) -> u8 {
    match k {
        ClosureKind::Fn => 0,
        ClosureKind::FnMut => 1,
        ClosureKind::FnOnce => 2,
    }
}

fn sync_cell_rank(k: zil_ir::body::SyncCellKind) -> u8 {
    match k {
        zil_ir::body::SyncCellKind::I32 => 0,
        zil_ir::body::SyncCellKind::I64 => 1,
        zil_ir::body::SyncCellKind::Usize => 2,
    }
}

fn ty_data_rank(d: &TyData) -> u8 {
    match d {
        TyData::Unit => 0,
        TyData::Bool => 1,
        TyData::Never => 2,
        TyData::Int(_) => 3,
        TyData::Float(_) => 4,
        TyData::Adt { .. } => 5,
        TyData::Tuple(_) => 6,
        TyData::Union { .. } => 7,
        TyData::Array { .. } => 8,
        TyData::Slice(_) => 9,
        TyData::Ref { .. } => 10,
        TyData::ScopePtr { .. } => 30,
        TyData::RawPtr { .. } => 29,
        TyData::Opaque(_) => 13,
        TyData::ErrorUnion { .. } => 14,
        TyData::FnPtr { .. } => 15,
        TyData::Closure { .. } => 16,
        TyData::ImplCallable { .. } => 17,
        TyData::OpaqueReturn { .. } => 31,
        TyData::Dyn { .. } => 18,
        TyData::DynCallable { .. } => 32,
        TyData::BoxDyn { .. } => 19,
        TyData::Param(_) => 20,
        TyData::SelfParam => 21,
        TyData::Assoc { .. } => 22,
        TyData::ArrayConst { .. } => 23,
        TyData::ConstParam(_) => 24,
        TyData::ConstU32(_) => 25,
        TyData::Type => 26,
        TyData::Var(_) => 27,
        TyData::Error => 28,
    }
}

fn opaque_rank(o: &OpaqueKind) -> u8 {
    match o {
        OpaqueKind::Mutex(_) => 2,
        OpaqueKind::MutexGuard(_) => 3,
        OpaqueKind::ForeignHandle => 7,
        OpaqueKind::ForeignCallback { .. } => 8,
        OpaqueKind::SyncCell(_) => 9,
        OpaqueKind::CVoid => 10,
        OpaqueKind::ScopeArena(_) => 11,
        OpaqueKind::Pool(_) => 12,
        OpaqueKind::PoolKey(_) => 13,
        OpaqueKind::Cell(_) => 14,
        OpaqueKind::Vec(_) => 15,
        OpaqueKind::AsyncTaskScope(_) => 16,
        OpaqueKind::AsyncTask { .. } => 17,
        OpaqueKind::AsyncTaskGroup => 18,
        OpaqueKind::AsyncTaskReservation { .. } => 19,
        OpaqueKind::VecIntoIter(_) => 20,
    }
}

fn canonicalize_scope_addrs(addrs: Vec<ScopeAddrSpec>) -> Vec<ScopeAddrSpec> {
    if addrs.iter().all(|a| a.is_native_concrete()) {
        Vec::new()
    } else {
        addrs
    }
}

impl Types {
    pub fn var_kind(&self, id: VarId) -> VarKind {
        self.vars[id.0 as usize].0
    }

    pub fn intern(&mut self, mut data: TyData) -> Ty {
        if let TyData::Adt { scope_addrs, .. } = &mut data
            && !scope_addrs.is_empty()
            && scope_addrs.iter().all(|a| a.is_native_concrete())
        {
            scope_addrs.clear();
        }
        if let Some(t) = self.by_data.get(&data) {
            return *t;
        }
        let t = Ty(self.data.len() as u32);
        self.data.push(data.clone());
        self.by_data.insert(data, t);
        t
    }

    pub fn intern_adt(&mut self, adt: AdtRef, args: Vec<Ty>, regions: Vec<Option<u32>>) -> Ty {
        self.intern(TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs: Vec::new(),
        })
    }

    pub fn intern_adt_scoped(
        &mut self,
        adt: AdtRef,
        args: Vec<Ty>,
        regions: Vec<Option<u32>>,
        scope_addrs: Vec<ScopeAddrSpec>,
    ) -> Ty {
        self.intern(TyData::Adt {
            adt,
            args,
            regions,
            scope_addrs: canonicalize_scope_addrs(scope_addrs),
        })
    }

    pub fn fresh_scope_addr(&mut self) -> ScopeAddrSpec {
        let id = ScopeAddrVarId(self.scope_addr_vars.len() as u32);
        self.scope_addr_vars.push(None);
        ScopeAddrSpec::Var(id)
    }

    pub fn shallow_scope_addr(&self, mut s: ScopeAddrSpec) -> ScopeAddrSpec {
        while let ScopeAddrSpec::Var(id) = s {
            match self.scope_addr_vars[id.0 as usize] {
                Some(next) => s = next,
                None => break,
            }
        }
        s
    }

    pub fn unify_scope_addr(&mut self, a: ScopeAddrSpec, b: ScopeAddrSpec) -> Result<(), Mismatch> {
        let a = self.shallow_scope_addr(a);
        let b = self.shallow_scope_addr(b);
        if a == b {
            return Ok(());
        }
        match (a, b) {
            (ScopeAddrSpec::Var(v), other) => {
                self.scope_addr_vars[v.0 as usize] = Some(other);
                Ok(())
            }
            (other, ScopeAddrSpec::Var(v)) => {
                self.scope_addr_vars[v.0 as usize] = Some(other);
                Ok(())
            }
            _ => Err(Mismatch),
        }
    }

    pub fn zonk_scope_addr(&mut self, s: ScopeAddrSpec) -> ScopeAddrSpec {
        let s = self.shallow_scope_addr(s);
        match s {
            ScopeAddrSpec::Var(v) => {
                self.scope_addr_vars[v.0 as usize] = Some(ScopeAddrSpec::NATIVE);
                ScopeAddrSpec::NATIVE
            }
            other @ (ScopeAddrSpec::Concrete(_) | ScopeAddrSpec::Param(_)) => other,
        }
    }

    pub fn subst_scope_addr(&self, s: ScopeAddrSpec, addr_map: &[ScopeAddrSpec]) -> ScopeAddrSpec {
        match self.shallow_scope_addr(s) {
            ScopeAddrSpec::Param(i) => addr_map
                .get(i as usize)
                .copied()
                .map(|m| self.shallow_scope_addr(m))
                .unwrap_or(ScopeAddrSpec::NATIVE),
            other @ (ScopeAddrSpec::Concrete(_) | ScopeAddrSpec::Var(_)) => other,
        }
    }

    pub fn data(&self, ty: Ty) -> &TyData {
        &self.data[ty.0 as usize]
    }
    pub fn len(&self) -> usize {
        self.data.len()
    }
    pub fn unit(&mut self) -> Ty {
        self.intern(TyData::Unit)
    }
    pub fn meta_type(&mut self) -> Ty {
        self.intern(TyData::Type)
    }
    pub fn bool(&mut self) -> Ty {
        self.intern(TyData::Bool)
    }
    pub fn never(&mut self) -> Ty {
        self.intern(TyData::Never)
    }
    pub fn error(&mut self) -> Ty {
        self.intern(TyData::Error)
    }

    pub fn is_error(&self, ty: Ty) -> bool {
        matches!(self.data(self.shallow(ty)), TyData::Error)
    }
    pub fn int(&mut self, i: IntTy) -> Ty {
        self.intern(TyData::Int(i))
    }
    pub fn fresh(&mut self, kind: VarKind) -> Ty {
        let v = VarId(self.vars.len() as u32);
        self.vars.push((kind, None));
        self.intern(TyData::Var(v))
    }

    /// Follows variable bindings at the top level only.
    pub fn shallow(&self, mut ty: Ty) -> Ty {
        while let TyData::Var(v) = self.data(ty) {
            match self.vars[v.0 as usize].1 {
                Some(t) => ty = t,
                None => break,
            }
        }
        ty
    }

    /// Deterministic total order over complete type identity (independent of
    /// interning order or source spelling).
    pub fn cmp_ty(&self, a: Ty, b: Ty) -> std::cmp::Ordering {
        self.cmp_ty_depth(a, b, 0)
    }

    fn cmp_ty_slice(&self, xs: &[Ty], ys: &[Ty], depth: u32) -> std::cmp::Ordering {
        xs.len().cmp(&ys.len()).then_with(|| {
            for (&x, &y) in xs.iter().zip(ys.iter()) {
                let ord = self.cmp_ty_depth(x, y, depth + 1);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        })
    }

    fn cmp_opt_ty(&self, a: Option<Ty>, b: Option<Ty>, depth: u32) -> std::cmp::Ordering {
        match (a, b) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Less,
            (Some(_), None) => std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => self.cmp_ty_depth(x, y, depth + 1),
        }
    }

    fn cmp_ty_depth(&self, a: Ty, b: Ty, depth: u32) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let a = self.shallow(a);
        let b = self.shallow(b);
        if a == b || depth > 64 {
            return a.cmp(&b);
        }
        let da = self.data(a);
        let db = self.data(b);
        let ra = ty_data_rank(da);
        let rb = ty_data_rank(db);
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (da, db) {
            (TyData::Unit, TyData::Unit)
            | (TyData::Bool, TyData::Bool)
            | (TyData::Never, TyData::Never)
            | (TyData::SelfParam, TyData::SelfParam)
            | (TyData::Type, TyData::Type)
            | (TyData::Error, TyData::Error) => Ordering::Equal,
            (TyData::Int(x), TyData::Int(y)) => int_rank(*x).cmp(&int_rank(*y)),
            (TyData::Float(x), TyData::Float(y)) => float_rank(*x).cmp(&float_rank(*y)),
            (
                TyData::Adt {
                    adt: a1,
                    args: args1,
                    regions: r1,
                    scope_addrs: s1,
                },
                TyData::Adt {
                    adt: a2,
                    args: args2,
                    regions: r2,
                    scope_addrs: s2,
                },
            ) => a1
                .cmp(a2)
                .then_with(|| self.cmp_ty_slice(args1, args2, depth))
                .then_with(|| r1.cmp(r2))
                .then_with(|| s1.cmp(s2)),
            (TyData::Tuple(xs), TyData::Tuple(ys))
            | (TyData::Union { members: xs, .. }, TyData::Union { members: ys, .. }) => {
                self.cmp_ty_slice(xs, ys, depth)
            }
            (
                TyData::Array {
                    element: e1,
                    length: l1,
                },
                TyData::Array {
                    element: e2,
                    length: l2,
                },
            ) => self
                .cmp_ty_depth(*e1, *e2, depth + 1)
                .then_with(|| l1.cmp(l2)),
            (TyData::Slice(e1), TyData::Slice(e2)) => self.cmp_ty_depth(*e1, *e2, depth + 1),
            (
                TyData::Ref {
                    region: r1,
                    mutable: m1,
                    pointee: p1,
                },
                TyData::Ref {
                    region: r2,
                    mutable: m2,
                    pointee: p2,
                },
            ) => m1
                .cmp(m2)
                .then_with(|| self.cmp_ty_depth(*p1, *p2, depth + 1))
                .then_with(|| r1.cmp(r2)),
            (
                TyData::ScopePtr {
                    scope: s1,
                    addr: a1,
                    pointee: p1,
                },
                TyData::ScopePtr {
                    scope: s2,
                    addr: a2,
                    pointee: p2,
                },
            ) => self
                .shallow_scope_addr(*a1)
                .cmp(&self.shallow_scope_addr(*a2))
                .then_with(|| self.cmp_ty_depth(*p1, *p2, depth + 1))
                .then_with(|| s1.cmp(s2)),
            (
                TyData::RawPtr {
                    write: w1,
                    pointee: p1,
                },
                TyData::RawPtr {
                    write: w2,
                    pointee: p2,
                },
            ) => w1
                .cmp(w2)
                .then_with(|| self.cmp_ty_depth(*p1, *p2, depth + 1)),
            (TyData::Opaque(o1), TyData::Opaque(o2)) => {
                let ro1 = opaque_rank(o1);
                let ro2 = opaque_rank(o2);
                if ro1 != ro2 {
                    return ro1.cmp(&ro2);
                }
                match (o1, o2) {
                    (OpaqueKind::ForeignHandle, OpaqueKind::ForeignHandle)
                    | (OpaqueKind::CVoid, OpaqueKind::CVoid) => Ordering::Equal,
                    (OpaqueKind::Mutex(e1), OpaqueKind::Mutex(e2))
                    | (OpaqueKind::MutexGuard(e1), OpaqueKind::MutexGuard(e2))
                    | (OpaqueKind::Pool(e1), OpaqueKind::Pool(e2))
                    | (OpaqueKind::Vec(e1), OpaqueKind::Vec(e2))
                    | (OpaqueKind::VecIntoIter(e1), OpaqueKind::VecIntoIter(e2))
                    | (OpaqueKind::Cell(e1), OpaqueKind::Cell(e2)) => {
                        self.cmp_ty_depth(*e1, *e2, depth + 1)
                    }
                    (OpaqueKind::ScopeArena(a1), OpaqueKind::ScopeArena(a2)) => self
                        .shallow_scope_addr(*a1)
                        .cmp(&self.shallow_scope_addr(*a2)),
                    (OpaqueKind::PoolKey(r1), OpaqueKind::PoolKey(r2))
                    | (OpaqueKind::AsyncTaskScope(r1), OpaqueKind::AsyncTaskScope(r2)) => {
                        r1.cmp(r2)
                    }
                    (
                        OpaqueKind::AsyncTask {
                            region: reg1,
                            result: res1,
                        },
                        OpaqueKind::AsyncTask {
                            region: reg2,
                            result: res2,
                        },
                    ) => reg1
                        .cmp(reg2)
                        .then_with(|| self.cmp_ty_depth(*res1, *res2, depth + 1)),
                    (
                        OpaqueKind::ForeignCallback {
                            params: p1,
                            result: r1,
                        },
                        OpaqueKind::ForeignCallback {
                            params: p2,
                            result: r2,
                        },
                    ) => self
                        .cmp_ty_slice(p1, p2, depth)
                        .then_with(|| self.cmp_ty_depth(*r1, *r2, depth + 1)),
                    (OpaqueKind::SyncCell(k1), OpaqueKind::SyncCell(k2)) => {
                        sync_cell_rank(*k1).cmp(&sync_cell_rank(*k2))
                    }
                    _ => unreachable!("same opaque_rank"),
                }
            }
            (TyData::ErrorUnion { ok: o1, err: e1 }, TyData::ErrorUnion { ok: o2, err: e2 }) => {
                self.cmp_ty_depth(*o1, *o2, depth + 1)
                    .then_with(|| self.cmp_ty_depth(*e1, *e2, depth + 1))
            }
            (
                TyData::FnPtr {
                    params: p1,
                    result: r1,
                    requires_trust: t1,
                    sync_only: s1,
                },
                TyData::FnPtr {
                    params: p2,
                    result: r2,
                    requires_trust: t2,
                    sync_only: s2,
                },
            ) => self
                .cmp_ty_slice(p1, p2, depth)
                .then_with(|| self.cmp_ty_depth(*r1, *r2, depth + 1))
                .then_with(|| t1.cmp(t2))
                .then_with(|| s1.cmp(s2)),
            (
                TyData::Closure {
                    owner: o1,
                    id: id1,
                    owner_args: oa1,
                    owner_scope_addrs: sa1,
                    owner_scope_eq: seq1,
                    kind: k1,
                    params: p1,
                    result: r1,
                },
                TyData::Closure {
                    owner: o2,
                    id: id2,
                    owner_args: oa2,
                    owner_scope_addrs: sa2,
                    owner_scope_eq: seq2,
                    kind: k2,
                    params: p2,
                    result: r2,
                },
            ) => {
                o1.0.cmp(&o2.0)
                    .then_with(|| id1.cmp(id2))
                    .then_with(|| closure_kind_rank(*k1).cmp(&closure_kind_rank(*k2)))
                    .then_with(|| sa1.cmp(sa2))
                    .then_with(|| seq1.cmp(seq2))
                    .then_with(|| self.cmp_ty_slice(oa1, oa2, depth))
                    .then_with(|| self.cmp_ty_slice(p1, p2, depth))
                    .then_with(|| self.cmp_ty_depth(*r1, *r2, depth + 1))
            }
            (
                TyData::ImplCallable {
                    owner: o1,
                    owner_args: oa1,
                    owner_scope_addrs: sa1,
                    owner_scope_eq: seq1,
                    kind: k1,
                    params: p1,
                    result: r1,
                },
                TyData::ImplCallable {
                    owner: o2,
                    owner_args: oa2,
                    owner_scope_addrs: sa2,
                    owner_scope_eq: seq2,
                    kind: k2,
                    params: p2,
                    result: r2,
                },
            ) => {
                o1.0.cmp(&o2.0)
                    .then_with(|| closure_kind_rank(*k1).cmp(&closure_kind_rank(*k2)))
                    .then_with(|| sa1.cmp(sa2))
                    .then_with(|| seq1.cmp(seq2))
                    .then_with(|| self.cmp_ty_slice(oa1, oa2, depth))
                    .then_with(|| self.cmp_ty_slice(p1, p2, depth))
                    .then_with(|| self.cmp_ty_depth(*r1, *r2, depth + 1))
            }
            (
                TyData::OpaqueReturn {
                    owner: o1,
                    owner_args: oa1,
                },
                TyData::OpaqueReturn {
                    owner: o2,
                    owner_args: oa2,
                },
            ) => {
                o1.0.cmp(&o2.0)
                    .then_with(|| self.cmp_ty_slice(oa1, oa2, depth))
            }
            (
                TyData::Dyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                },
                TyData::Dyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                },
            ) => t1
                .cmp(t2)
                .then_with(|| self.cmp_ty_slice(a1, a2, depth))
                .then_with(|| r1.cmp(r2))
                .then_with(|| self.cmp_assoc_bindings(b1, b2, depth)),
            (
                TyData::DynCallable {
                    kind: k1,
                    params: p1,
                    result: r1,
                },
                TyData::DynCallable {
                    kind: k2,
                    params: p2,
                    result: r2,
                },
            ) => closure_kind_rank(*k1)
                .cmp(&closure_kind_rank(*k2))
                .then_with(|| self.cmp_ty_slice(p1, p2, depth))
                .then_with(|| self.cmp_ty_depth(*r1, *r2, depth + 1)),
            (
                TyData::BoxDyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                    context: c1,
                },
                TyData::BoxDyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                    context: c2,
                },
            ) => t1
                .cmp(t2)
                .then_with(|| self.cmp_ty_slice(a1, a2, depth))
                .then_with(|| r1.cmp(r2))
                .then_with(|| self.cmp_assoc_bindings(b1, b2, depth))
                .then_with(|| self.cmp_opt_ty(*c1, *c2, depth)),
            (TyData::Param(i), TyData::Param(j))
            | (TyData::ConstParam(i), TyData::ConstParam(j))
            | (TyData::ConstU32(i), TyData::ConstU32(j)) => i.cmp(j),
            (
                TyData::Assoc {
                    base: b1,
                    trait_ref: t1,
                    name: n1,
                },
                TyData::Assoc {
                    base: b2,
                    trait_ref: t2,
                    name: n2,
                },
            ) => self
                .cmp_ty_depth(*b1, *b2, depth + 1)
                .then_with(|| t1.cmp(t2))
                .then_with(|| n1.cmp(n2)),
            (
                TyData::ArrayConst {
                    element: e1,
                    length: l1,
                },
                TyData::ArrayConst {
                    element: e2,
                    length: l2,
                },
            ) => self
                .cmp_ty_depth(*e1, *e2, depth + 1)
                .then_with(|| self.cmp_ty_depth(*l1, *l2, depth + 1)),
            (TyData::Var(v1), TyData::Var(v2)) => v1.cmp(v2),
            _ => unreachable!("same ty_data_rank"),
        }
    }

    fn cmp_assoc_bindings(
        &self,
        a: &[(String, Ty)],
        b: &[(String, Ty)],
        depth: u32,
    ) -> std::cmp::Ordering {
        for ((n1, t1), (n2, t2)) in a.iter().zip(b.iter()) {
            let ord = n1
                .cmp(n2)
                .then_with(|| self.cmp_ty_depth(*t1, *t2, depth + 1));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        a.len().cmp(&b.len())
    }

    fn flatten_union_members(&self, members: Vec<Ty>) -> Vec<Ty> {
        let mut flat = Vec::with_capacity(members.len());
        let mut stack: Vec<Ty> = members.into_iter().rev().collect();
        while let Some(m) = stack.pop() {
            let m = self.shallow(m);
            if let TyData::Union { members: inner, .. } = self.data(m) {
                for &sub in inner.iter().rev() {
                    stack.push(sub);
                }
            } else {
                flat.push(m);
            }
        }
        flat
    }

    /// Canonicalizes an anonymous union `A | B`: flattens nested unions, sorts
    /// members by complete type identity, and rejects duplicate members or `< 2`
    /// members.
    pub fn make_union(&mut self, members: Vec<Ty>) -> Result<Ty, UnionError> {
        let mut flat = self.flatten_union_members(members);
        flat.sort_by(|&a, &b| self.cmp_ty(a, b));
        for w in flat.windows(2) {
            if self.cmp_ty(w[0], w[1]) == std::cmp::Ordering::Equal {
                return Err(UnionError::Duplicate(w[0]));
            }
        }
        if flat.len() < 2 {
            return Err(UnionError::TooFew);
        }
        Ok(self.intern(TyData::Union {
            members: flat,
            dedup: false,
        }))
    }

    /// Flattens and canonically sorts a union after substitution/zonking while
    /// preserving its `dedup` origin flag (explicit written unions keep `dedup: false`
    /// so collapsed generic instantiations like `T | i32` with `T = i32` are rejected;
    /// chain-synthesized error unions keep `dedup: true`).
    pub fn canonicalize_union_raw(&mut self, members: Vec<Ty>, dedup: bool) -> Ty {
        let mut flat = self.flatten_union_members(members);
        flat.sort_by(|&a, &b| self.cmp_ty(a, b));
        self.intern(TyData::Union {
            members: flat,
            dedup,
        })
    }

    /// Canonicalizes error types collected along an optional/error chain:
    /// flattens nested unions, sorts by complete nominal/structural type identity,
    /// deduplicates identical members, returns `None` for 0, `Some(E)` for 1,
    /// and `Some(Union { members, dedup })` for >= 2. Written `E | E` still goes
    /// through `make_union` (`dedup: false`) and stays rejected.
    pub fn canonicalize_chain_errors(&mut self, members: Vec<Ty>) -> Option<Ty> {
        let mut flat = self.flatten_union_members(members);
        flat.sort_by(|&a, &b| self.cmp_ty(a, b));
        let mut deduped: Vec<Ty> = Vec::with_capacity(flat.len());
        for ty in flat {
            if deduped
                .last()
                .is_none_or(|&prev| self.cmp_ty(prev, ty) != std::cmp::Ordering::Equal)
            {
                deduped.push(ty);
            }
        }
        match deduped.len() {
            0 => None,
            1 => Some(deduped[0]),
            _ => {
                let dedup = deduped.iter().any(|&t| self.contains_unresolved_type(t));
                Some(self.intern(TyData::Union {
                    members: deduped,
                    dedup,
                }))
            }
        }
    }

    pub fn is_never(&self, ty: Ty) -> bool {
        matches!(self.data(self.shallow(ty)), TyData::Never)
    }

    /// Probes whether `a` and `b` can unify without mutating inference state.
    pub fn can_unify(&mut self, a: Ty, b: Ty) -> bool {
        let saved = self.vars.clone();
        let saved_addrs = self.scope_addr_vars.clone();
        let ok = self.unify(a, b).is_ok();
        self.vars = saved;
        self.scope_addr_vars = saved_addrs;
        ok
    }

    fn occurs(&self, v: VarId, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match self.data(ty) {
            TyData::Var(w) => *w == v,
            TyData::Adt { args, .. } => args.iter().any(|t| self.occurs(v, *t)),
            TyData::Tuple(items) | TyData::Union { members: items, .. } => {
                items.iter().any(|t| self.occurs(v, *t))
            }
            TyData::Array { element, .. } | TyData::Slice(element) => self.occurs(v, *element),
            TyData::ArrayConst { element, length } => {
                self.occurs(v, *element) || self.occurs(v, *length)
            }
            TyData::Ref { pointee, .. }
            | TyData::ScopePtr { pointee, .. }
            | TyData::RawPtr { pointee, .. } => self.occurs(v, *pointee),
            TyData::Opaque(
                OpaqueKind::Mutex(elem)
                | OpaqueKind::MutexGuard(elem)
                | OpaqueKind::Pool(elem)
                | OpaqueKind::Vec(elem)
                | OpaqueKind::VecIntoIter(elem)
                | OpaqueKind::Cell(elem)
                | OpaqueKind::AsyncTask { result: elem, .. },
            ) => self.occurs(v, *elem),
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                params.iter().any(|t| self.occurs(v, *t)) || self.occurs(v, *result)
            }
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                type_args,
                params,
                result,
                ..
            }) => {
                type_args.iter().any(|t| self.occurs(v, *t))
                    || params.iter().any(|t| self.occurs(v, *t))
                    || self.occurs(v, *result)
            }
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => false,
            TyData::ErrorUnion { ok, err } => self.occurs(v, *ok) || self.occurs(v, *err),
            TyData::FnPtr { params, result, .. } => {
                params.iter().any(|t| self.occurs(v, *t)) || self.occurs(v, *result)
            }
            TyData::Closure {
                owner_args,
                params,
                result,
                ..
            }
            | TyData::ImplCallable {
                owner_args,
                params,
                result,
                ..
            } => {
                owner_args.iter().any(|t| self.occurs(v, *t))
                    || params.iter().any(|t| self.occurs(v, *t))
                    || self.occurs(v, *result)
            }
            TyData::OpaqueReturn { owner_args, .. } => {
                owner_args.iter().any(|t| self.occurs(v, *t))
            }
            TyData::Assoc { base, .. } => self.occurs(v, *base),
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Error => false,
            TyData::Dyn {
                trait_args,
                assoc_bindings,
                ..
            } => {
                trait_args.iter().any(|t| self.occurs(v, *t))
                    || assoc_bindings.iter().any(|(_, t)| self.occurs(v, *t))
            }
            TyData::DynCallable { params, result, .. } => {
                params.iter().any(|t| self.occurs(v, *t)) || self.occurs(v, *result)
            }
            TyData::BoxDyn {
                trait_args,
                assoc_bindings,
                context,
                ..
            } => {
                trait_args.iter().any(|t| self.occurs(v, *t))
                    || assoc_bindings.iter().any(|(_, t)| self.occurs(v, *t))
                    || context.is_some_and(|c| self.occurs(v, c))
            }
        }
    }

    fn bind(&mut self, v: VarId, ty: Ty) -> Result<(), Mismatch> {
        let (kind, _) = self.vars[v.0 as usize];
        let target = self.data(ty).clone();
        let ok = match (kind, target) {
            (VarKind::General, _) => true,
            (VarKind::Int, TyData::Int(_)) | (VarKind::Float, TyData::Float(_)) => true,
            (_, TyData::Error) => true,
            (VarKind::Int | VarKind::Float, TyData::Var(w)) => {
                // A literal variable unified with a general one transfers
                // its kind; two literal kinds must agree.
                let (wk, _) = self.vars[w.0 as usize];
                match wk {
                    VarKind::General => {
                        self.vars[w.0 as usize] = (kind, None);
                        true
                    }
                    VarKind::Int | VarKind::Float => wk == kind,
                }
            }
            (VarKind::Int | VarKind::Float, _) => false,
        };
        if !ok || self.occurs(v, ty) {
            return Err(Mismatch);
        }
        self.vars[v.0 as usize].1 = Some(ty);
        Ok(())
    }

    /// Equality constraint.
    pub fn unify(&mut self, a: Ty, b: Ty) -> Result<(), Mismatch> {
        let a = self.shallow(a);
        let b = self.shallow(b);
        if a == b {
            return Ok(());
        }
        match (self.data(a).clone(), self.data(b).clone()) {
            (TyData::Error, _) | (_, TyData::Error) => Ok(()),
            (TyData::Var(v), _) => self.bind(v, b),
            (_, TyData::Var(v)) => self.bind(v, a),
            (
                TyData::Adt {
                    adt: x,
                    args: xa,
                    regions: rx,
                    scope_addrs: sx,
                },
                TyData::Adt {
                    adt: y,
                    args: ya,
                    regions: ry,
                    scope_addrs: sy,
                },
            ) if x == y
                && rx.iter().zip(&ry).all(|(a, b)| match (a, b) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                }) =>
            {
                let n = sx.len().max(sy.len());
                for i in 0..n {
                    let ax = sx.get(i).copied().unwrap_or(ScopeAddrSpec::NATIVE);
                    let ay = sy.get(i).copied().unwrap_or(ScopeAddrSpec::NATIVE);
                    self.unify_scope_addr(ax, ay)?;
                }
                self.unify_all(&xa, &ya)
            }
            (TyData::Tuple(xs), TyData::Tuple(ys)) => self.unify_all(&xs, &ys),
            (
                TyData::Array {
                    element: x,
                    length: n,
                },
                TyData::Array {
                    element: y,
                    length: m,
                },
            ) if n == m => self.unify(x, y),
            (
                TyData::ArrayConst {
                    element: x,
                    length: l,
                },
                TyData::Array {
                    element: y,
                    length: m,
                },
            )
            | (
                TyData::Array {
                    element: y,
                    length: m,
                },
                TyData::ArrayConst {
                    element: x,
                    length: l,
                },
            ) => {
                self.unify(x, y)?;
                let cm = self.intern(TyData::ConstU32(m));
                self.unify(l, cm)
            }
            (
                TyData::ArrayConst {
                    element: x,
                    length: l1,
                },
                TyData::ArrayConst {
                    element: y,
                    length: l2,
                },
            ) => {
                self.unify(x, y)?;
                self.unify(l1, l2)
            }
            (
                TyData::Ref {
                    region: r1,
                    mutable: m1,
                    pointee: x,
                },
                TyData::Ref {
                    region: r2,
                    mutable: m2,
                    pointee: y,
                },
            ) if m1 == m2
                && match (r1, r2) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                } =>
            {
                self.unify(x, y)
            }
            (
                TyData::ScopePtr {
                    scope: s1,
                    addr: a1,
                    pointee: x,
                },
                TyData::ScopePtr {
                    scope: s2,
                    addr: a2,
                    pointee: y,
                },
            ) if match (s1, s2) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            } =>
            {
                self.unify_scope_addr(a1, a2)?;
                self.unify(x, y)
            }
            (
                TyData::RawPtr {
                    write: w1,
                    pointee: x,
                },
                TyData::RawPtr {
                    write: w2,
                    pointee: y,
                },
            ) if w1 == w2 => self.unify(x, y),
            (TyData::Slice(x), TyData::Slice(y)) => self.unify(x, y),
            (TyData::Opaque(OpaqueKind::Mutex(x)), TyData::Opaque(OpaqueKind::Mutex(y)))
            | (
                TyData::Opaque(OpaqueKind::MutexGuard(x)),
                TyData::Opaque(OpaqueKind::MutexGuard(y)),
            )
            | (TyData::Opaque(OpaqueKind::Pool(x)), TyData::Opaque(OpaqueKind::Pool(y)))
            | (TyData::Opaque(OpaqueKind::Vec(x)), TyData::Opaque(OpaqueKind::Vec(y)))
            | (
                TyData::Opaque(OpaqueKind::VecIntoIter(x)),
                TyData::Opaque(OpaqueKind::VecIntoIter(y)),
            )
            | (TyData::Opaque(OpaqueKind::Cell(x)), TyData::Opaque(OpaqueKind::Cell(y))) => {
                self.unify(x, y)
            }
            (
                TyData::Opaque(OpaqueKind::ScopeArena(a1)),
                TyData::Opaque(OpaqueKind::ScopeArena(a2)),
            ) => self.unify_scope_addr(a1, a2),
            (TyData::Opaque(OpaqueKind::PoolKey(r1)), TyData::Opaque(OpaqueKind::PoolKey(r2)))
            | (
                TyData::Opaque(OpaqueKind::AsyncTaskScope(r1)),
                TyData::Opaque(OpaqueKind::AsyncTaskScope(r2)),
            ) if match (r1, r2) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            } =>
            {
                Ok(())
            }
            (
                TyData::Opaque(OpaqueKind::AsyncTask {
                    region: r1,
                    result: res1,
                }),
                TyData::Opaque(OpaqueKind::AsyncTask {
                    region: r2,
                    result: res2,
                }),
            ) if match (r1, r2) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            } =>
            {
                self.unify(res1, res2)
            }
            (
                TyData::OpaqueReturn {
                    owner: o1,
                    owner_args: a1,
                },
                TyData::OpaqueReturn {
                    owner: o2,
                    owner_args: a2,
                },
            ) if o1 == o2 => self.unify_all(&a1, &a2),
            (
                TyData::Dyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                },
                TyData::Dyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                },
            ) => {
                if t1 != t2
                    || a1.len() != a2.len()
                    || b1.len() != b2.len()
                    || !r1.iter().zip(&r2).all(|(x, y)| match (x, y) {
                        (Some(x), Some(y)) => x == y,
                        _ => true,
                    })
                {
                    return Err(Mismatch);
                }
                for (x, y) in a1.into_iter().zip(a2) {
                    self.unify(x, y)?;
                }
                for ((n1, x), (n2, y)) in b1.into_iter().zip(b2) {
                    if n1 != n2 {
                        return Err(Mismatch);
                    }
                    self.unify(x, y)?;
                }
                Ok(())
            }
            (
                TyData::DynCallable {
                    kind: k1,
                    params: p1,
                    result: r1,
                },
                TyData::DynCallable {
                    kind: k2,
                    params: p2,
                    result: r2,
                },
            ) => {
                if k1 != k2 || p1.len() != p2.len() {
                    return Err(Mismatch);
                }
                self.unify_all(&p1, &p2)?;
                self.unify(r1, r2)
            }
            (
                TyData::BoxDyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                    context: c1,
                },
                TyData::BoxDyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                    context: c2,
                },
            ) => {
                if t1 != t2
                    || a1.len() != a2.len()
                    || b1.len() != b2.len()
                    || !r1.iter().zip(&r2).all(|(x, y)| match (x, y) {
                        (Some(x), Some(y)) => x == y,
                        _ => true,
                    })
                {
                    return Err(Mismatch);
                }
                for (x, y) in a1.into_iter().zip(a2) {
                    self.unify(x, y)?;
                }
                for ((n1, x), (n2, y)) in b1.into_iter().zip(b2) {
                    if n1 != n2 {
                        return Err(Mismatch);
                    }
                    self.unify(x, y)?;
                }
                match (c1, c2) {
                    (None, None) => Ok(()),
                    (Some(a), Some(b)) => self.unify(a, b),
                    (None, Some(_)) | (Some(_), None) => Err(Mismatch),
                }
            }
            (
                TyData::Opaque(OpaqueKind::ForeignCallback {
                    params: p1,
                    result: r1,
                }),
                TyData::Opaque(OpaqueKind::ForeignCallback {
                    params: p2,
                    result: r2,
                }),
            ) => {
                self.unify_all(&p1, &p2)?;
                self.unify(r1, r2)
            }
            (
                TyData::FnPtr {
                    params: p1,
                    result: r1,
                    requires_trust: t1,
                    sync_only: s1,
                },
                TyData::FnPtr {
                    params: p2,
                    result: r2,
                    requires_trust: t2,
                    sync_only: s2,
                },
            ) => {
                if t1 != t2 || s1 != s2 {
                    return Err(Mismatch);
                }
                self.unify_all(&p1, &p2)?;
                self.unify(r1, r2)
            }
            (TyData::Union { members: xs, .. }, TyData::Union { members: ys, .. }) => {
                self.unify_all(&xs, &ys)
            }
            (TyData::ErrorUnion { ok: o1, err: e1 }, TyData::ErrorUnion { ok: o2, err: e2 }) => {
                self.unify(o1, o2)?;
                self.unify(e1, e2)
            }
            (
                TyData::Assoc {
                    base: b1,
                    trait_ref: t1,
                    name: n1,
                },
                TyData::Assoc {
                    base: b2,
                    trait_ref: t2,
                    name: n2,
                },
            ) if n1 == n2 && (t1 == t2 || t1.is_none() || t2.is_none()) => self.unify(b1, b2),
            _ => Err(Mismatch),
        }
    }

    fn unify_all(&mut self, xs: &[Ty], ys: &[Ty]) -> Result<(), Mismatch> {
        if xs.len() != ys.len() {
            return Err(Mismatch);
        }
        for (x, y) in xs.iter().zip(ys) {
            self.unify(*x, *y)?;
        }
        Ok(())
    }

    /// Coercion site: `found` flows into a slot of type `expected`. The
    /// only coercion is from `Never`.
    pub fn coerce(&mut self, found: Ty, expected: Ty) -> Result<(), Mismatch> {
        if self.is_never(found) {
            return Ok(());
        }
        self.unify(found, expected)
    }

    /// Deep resolution. Literal variables take their default type; an
    /// unconstrained general variable is returned as `None`.
    pub fn zonk(&mut self, ty: Ty) -> Option<Ty> {
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        Some(match data {
            TyData::Var(v) => match self.vars[v.0 as usize].0 {
                VarKind::General => return None,
                VarKind::Int => {
                    let t = self.int(IntTy::I32);
                    self.vars[v.0 as usize].1 = Some(t);
                    t
                }
                VarKind::Float => {
                    let t = self.intern(TyData::Float(FloatTy::F64));
                    self.vars[v.0 as usize].1 = Some(t);
                    t
                }
            },
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let scope_addrs = scope_addrs
                    .into_iter()
                    .map(|s| self.zonk_scope_addr(s))
                    .collect();
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.zonk(element)?;
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.zonk(element)?;
                let length = self.zonk(length)?;
                if let TyData::ConstU32(n) = *self.data(length) {
                    self.intern(TyData::Array { element, length: n })
                } else {
                    self.intern(TyData::ArrayConst { element, length })
                }
            }
            TyData::Slice(element) => {
                let element = self.zonk(element)?;
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.zonk(pointee)?;
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let addr = self.zonk_scope_addr(addr);
                let pointee = self.zonk(pointee)?;
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.zonk(pointee)?;
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(OpaqueKind::Mutex(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::Mutex(elem)))
            }
            TyData::Opaque(OpaqueKind::MutexGuard(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)))
            }
            TyData::Opaque(OpaqueKind::Pool(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::Pool(elem)))
            }
            TyData::Opaque(OpaqueKind::Vec(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::Vec(elem)))
            }
            TyData::Opaque(OpaqueKind::VecIntoIter(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem)))
            }
            TyData::Opaque(OpaqueKind::Cell(elem)) => {
                let elem = self.zonk(elem)?;
                self.intern(TyData::Opaque(OpaqueKind::Cell(elem)))
            }
            TyData::Opaque(OpaqueKind::ScopeArena(addr)) => {
                let addr = self.zonk_scope_addr(addr);
                self.intern(TyData::Opaque(OpaqueKind::ScopeArena(addr)))
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                let params = params
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                    params,
                    result,
                }))
            }
            TyData::Opaque(OpaqueKind::AsyncTask { region, result }) => {
                let result = self.zonk(result)?;
                self.intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }))
            }
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            }) => {
                let type_args = type_args
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let params = params
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                }))
            }
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => ty,
            TyData::ErrorUnion { ok, err } => {
                let ok = self.zonk(ok)?;
                let err = self.zonk(err)?;
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let params = params
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let params = params
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.zonk(*t))
                    .collect::<Option<Vec<_>>>()?;
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.zonk(base)?;
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Error => ty,
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.zonk(t))
                    .collect::<Option<Vec<_>>>()?;
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| Some((n, self.zonk(t)?)))
                    .collect::<Option<Vec<_>>>()?;
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.zonk(t))
                    .collect::<Option<Vec<_>>>()?;
                let result = self.zonk(result)?;
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.zonk(t))
                    .collect::<Option<Vec<_>>>()?;
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| Some((n, self.zonk(t)?)))
                    .collect::<Option<Vec<_>>>()?;
                let context = match context {
                    Some(c) => Some(self.zonk(c)?),
                    None => None,
                };
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
        })
    }

    /// Replaces `Param(i)` with `args[i]` and `SelfParam` with `self_ty`.
    pub fn subst_with_self(&mut self, ty: Ty, args: &[Ty], self_ty: Ty) -> Ty {
        let data = self.data(ty).clone();
        match data {
            TyData::SelfParam => self_ty,
            TyData::Param(i) | TyData::ConstParam(i) => args.get(i as usize).copied().unwrap_or(ty),
            TyData::Adt {
                adt,
                args: inner,
                regions,
                scope_addrs,
            } => {
                let inner = inner
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                self.intern(TyData::Adt {
                    adt,
                    args: inner,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.subst_with_self(element, args, self_ty);
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.subst_with_self(element, args, self_ty);
                let length = self.subst_with_self(length, args, self_ty);
                if let TyData::ConstU32(n) = *self.data(length) {
                    self.intern(TyData::Array { element, length: n })
                } else {
                    self.intern(TyData::ArrayConst { element, length })
                }
            }
            TyData::Slice(element) => {
                let element = self.subst_with_self(element, args, self_ty);
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.subst_with_self(pointee, args, self_ty);
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let pointee = self.subst_with_self(pointee, args, self_ty);
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.subst_with_self(pointee, args, self_ty);
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(OpaqueKind::Mutex(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::Mutex(elem)))
            }
            TyData::Opaque(OpaqueKind::MutexGuard(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)))
            }
            TyData::Opaque(OpaqueKind::Pool(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::Pool(elem)))
            }
            TyData::Opaque(OpaqueKind::Vec(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::Vec(elem)))
            }
            TyData::Opaque(OpaqueKind::VecIntoIter(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem)))
            }
            TyData::Opaque(OpaqueKind::Cell(elem)) => {
                let elem = self.subst_with_self(elem, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::Cell(elem)))
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                let params = params
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                    params,
                    result,
                }))
            }
            TyData::Opaque(OpaqueKind::AsyncTask { region, result }) => {
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }))
            }
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            }) => {
                let type_args = type_args
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                }))
            }
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => ty,
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst_with_self(ok, args, self_ty);
                let err = self.subst_with_self(err, args, self_ty);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_with_self(*t, args, self_ty))
                    .collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.subst_with_self(base, args, self_ty);
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Var(_)
            | TyData::Error => ty,
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_with_self(t, args, self_ty))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_with_self(t, args, self_ty)))
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.subst_with_self(t, args, self_ty))
                    .collect();
                let result = self.subst_with_self(result, args, self_ty);
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_with_self(t, args, self_ty))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_with_self(t, args, self_ty)))
                    .collect();
                let context = context.map(|c| self.subst_with_self(c, args, self_ty));
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
        }
    }

    /// Replaces `Param(i)` with `args[i]`.
    pub fn subst(&mut self, ty: Ty, args: &[Ty]) -> Ty {
        let data = self.data(ty).clone();
        match data {
            TyData::Param(i) | TyData::ConstParam(i) => args.get(i as usize).copied().unwrap_or(ty),
            TyData::Adt {
                adt,
                args: inner,
                regions,
                scope_addrs,
            } => {
                let inner = inner.iter().map(|t| self.subst(*t, args)).collect();
                self.intern(TyData::Adt {
                    adt,
                    args: inner,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items.iter().map(|t| self.subst(*t, args)).collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items.iter().map(|t| self.subst(*t, args)).collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.subst(element, args);
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.subst(element, args);
                let length = self.subst(length, args);
                if let TyData::ConstU32(n) = *self.data(length) {
                    self.intern(TyData::Array { element, length: n })
                } else {
                    self.intern(TyData::ArrayConst { element, length })
                }
            }
            TyData::Slice(element) => {
                let element = self.subst(element, args);
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.subst(pointee, args);
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let pointee = self.subst(pointee, args);
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.subst(pointee, args);
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(OpaqueKind::Mutex(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::Mutex(elem)))
            }
            TyData::Opaque(OpaqueKind::MutexGuard(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)))
            }
            TyData::Opaque(OpaqueKind::Pool(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::Pool(elem)))
            }
            TyData::Opaque(OpaqueKind::Vec(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::Vec(elem)))
            }
            TyData::Opaque(OpaqueKind::VecIntoIter(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem)))
            }
            TyData::Opaque(OpaqueKind::Cell(elem)) => {
                let elem = self.subst(elem, args);
                self.intern(TyData::Opaque(OpaqueKind::Cell(elem)))
            }
            TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) => {
                let params = params.iter().map(|t| self.subst(*t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                    params,
                    result,
                }))
            }
            TyData::Opaque(OpaqueKind::AsyncTask { region, result }) => {
                let result = self.subst(result, args);
                self.intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }))
            }
            TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                region,
                target_fn,
                type_args,
                params,
                result,
            }) => {
                let type_args = type_args.iter().map(|t| self.subst(*t, args)).collect();
                let params = params.iter().map(|t| self.subst(*t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                    region,
                    target_fn,
                    type_args,
                    params,
                    result,
                }))
            }
            TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup,
            ) => ty,
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst(ok, args);
                let err = self.subst(err, args);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params.iter().map(|t| self.subst(*t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args.iter().map(|t| self.subst(*t, args)).collect();
                let params = params.iter().map(|t| self.subst(*t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args.iter().map(|t| self.subst(*t, args)).collect();
                let params = params.iter().map(|t| self.subst(*t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args.iter().map(|t| self.subst(*t, args)).collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.subst(base, args);
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst(t, args))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst(t, args)))
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params.into_iter().map(|t| self.subst(t, args)).collect();
                let result = self.subst(result, args);
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst(t, args))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst(t, args)))
                    .collect();
                let context = context.map(|c| self.subst(c, args));
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
        }
    }

    /// Erases callee-bound region parameter indices (`Some(_)` -> `None`) when
    /// instantiating a callee's signature at a cross-function call site so the
    /// callee's region indices do not collide with the caller's rigid region
    /// parameters. (Local closures in the same function keep their rigid regions.)
    pub fn erase_regions(&mut self, ty: Ty) -> Ty {
        self.subst_regions(ty, &[])
    }

    /// Substitutes region parameter indices `Some(i)` in `ty` with
    /// `region_map.get(i).copied().flatten()`, mapping out-of-range indices to
    /// `None` (erased/invocation-scoped) and preserving `None` as `None`.
    pub fn subst_regions(&mut self, ty: Ty, region_map: &[Option<u32>]) -> Ty {
        let map_reg = |r: Option<u32>| -> Option<u32> {
            r.and_then(|i| region_map.get(i as usize).copied().flatten())
        };
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        match data {
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let regions = regions.into_iter().map(map_reg).collect();
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.subst_regions(element, region_map);
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.subst_regions(element, region_map);
                let length = self.subst_regions(length, region_map);
                self.intern(TyData::ArrayConst { element, length })
            }
            TyData::Slice(element) => {
                let element = self.subst_regions(element, region_map);
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.subst_regions(pointee, region_map);
                self.intern(TyData::Ref {
                    region: map_reg(region),
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let pointee = self.subst_regions(pointee, region_map);
                self.intern(TyData::ScopePtr {
                    scope: map_reg(scope),
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.subst_regions(pointee, region_map);
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(o) => {
                let o = match o {
                    OpaqueKind::Mutex(e) => OpaqueKind::Mutex(self.subst_regions(e, region_map)),
                    OpaqueKind::MutexGuard(e) => {
                        OpaqueKind::MutexGuard(self.subst_regions(e, region_map))
                    }
                    OpaqueKind::Pool(e) => OpaqueKind::Pool(self.subst_regions(e, region_map)),
                    OpaqueKind::Vec(e) => OpaqueKind::Vec(self.subst_regions(e, region_map)),
                    OpaqueKind::VecIntoIter(e) => {
                        OpaqueKind::VecIntoIter(self.subst_regions(e, region_map))
                    }
                    OpaqueKind::Cell(e) => OpaqueKind::Cell(self.subst_regions(e, region_map)),
                    OpaqueKind::PoolKey(r) => OpaqueKind::PoolKey(map_reg(r)),
                    OpaqueKind::AsyncTaskScope(r) => OpaqueKind::AsyncTaskScope(map_reg(r)),
                    OpaqueKind::AsyncTask { region, result } => OpaqueKind::AsyncTask {
                        region: map_reg(region),
                        result: self.subst_regions(result, region_map),
                    },
                    OpaqueKind::AsyncTaskReservation {
                        region,
                        target_fn,
                        type_args,
                        params,
                        result,
                    } => OpaqueKind::AsyncTaskReservation {
                        region: map_reg(region),
                        target_fn,
                        type_args: type_args
                            .iter()
                            .map(|t| self.subst_regions(*t, region_map))
                            .collect(),
                        params: params
                            .iter()
                            .map(|t| self.subst_regions(*t, region_map))
                            .collect(),
                        result: self.subst_regions(result, region_map),
                    },
                    OpaqueKind::ForeignCallback { params, result } => OpaqueKind::ForeignCallback {
                        params: params
                            .iter()
                            .map(|t| self.subst_regions(*t, region_map))
                            .collect(),
                        result: self.subst_regions(result, region_map),
                    },
                    OpaqueKind::ForeignHandle
                    | OpaqueKind::CVoid
                    | OpaqueKind::SyncCell(_)
                    | OpaqueKind::ScopeArena(_)
                    | OpaqueKind::AsyncTaskGroup => o,
                };
                self.intern(TyData::Opaque(o))
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst_regions(ok, region_map);
                let err = self.subst_regions(err, region_map);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let result = self.subst_regions(result, region_map);
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let result = self.subst_regions(result, region_map);
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                let result = self.subst_regions(result, region_map);
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_regions(*t, region_map))
                    .collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.subst_regions(base, region_map);
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_regions(t, region_map))
                    .collect();
                let trait_regions = trait_regions.into_iter().map(map_reg).collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_regions(t, region_map)))
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.subst_regions(t, region_map))
                    .collect();
                let result = self.subst_regions(result, region_map);
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_regions(t, region_map))
                    .collect();
                let trait_regions = trait_regions.into_iter().map(map_reg).collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_regions(t, region_map)))
                    .collect();
                let context = context.map(|c| self.subst_regions(c, region_map));
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
        }
    }

    /// Alpha-canonicalizes region/scope parameter indices (`Some(r)`) across a
    /// slice of closed type arguments for domain-erased generic code sharing.
    ///
    /// Preserves:
    /// - all nominal types, const arguments, and `ScopeAddrSpec` addressing modes
    ///   (`Native` vs `U32` vs `U16`),
    /// - exact region equality/aliasing partitions (collapsing caller regions
    ///   through `caller_scope_eq` and preserving aliasing with callee scope params
    ///   via `seeded_region_map`),
    /// - `None` (local/erased/static) annotations unchanged.
    ///
    /// Also normalizes all-`Concrete(Native)` `Adt.scope_addrs` vectors to empty
    /// so identical native-scope ADTs hash canonically.
    pub fn canonicalize_regions_for_sharing(
        &mut self,
        tys: &[Ty],
        base_region: u32,
        caller_scope_eq: &[u32],
        seeded_region_map: &[(u32, u32)],
    ) -> Vec<Ty> {
        let mut remap: Vec<(u32, u32)> = seeded_region_map.to_vec();
        let mut next_region = base_region;
        for &(_, dst) in &remap {
            next_region = next_region.max(dst.saturating_add(1));
        }
        tys.iter()
            .map(|&t| {
                self.canonicalize_ty_regions_for_sharing(
                    t,
                    caller_scope_eq,
                    &mut remap,
                    &mut next_region,
                )
            })
            .collect()
    }

    fn canonicalize_ty_regions_for_sharing(
        &mut self,
        ty: Ty,
        caller_scope_eq: &[u32],
        remap: &mut Vec<(u32, u32)>,
        next_region: &mut u32,
    ) -> Ty {
        fn map_reg(
            r: Option<u32>,
            caller_scope_eq: &[u32],
            remap: &mut Vec<(u32, u32)>,
            next_region: &mut u32,
        ) -> Option<u32> {
            let i = r?;
            let rep = caller_scope_eq.get(i as usize).copied().unwrap_or(i);
            if let Some(&(_, dst)) = remap.iter().find(|&&(src, _)| src == rep) {
                return Some(dst);
            }
            let dst = *next_region;
            *next_region = next_region.saturating_add(1);
            remap.push((rep, dst));
            Some(dst)
        }
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        match data {
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let regions = regions
                    .into_iter()
                    .map(|r| map_reg(r, caller_scope_eq, remap, next_region))
                    .collect();
                let norm_addrs: Vec<ScopeAddrSpec> = scope_addrs
                    .into_iter()
                    .map(|s| match s {
                        ScopeAddrSpec::Concrete(a) => ScopeAddrSpec::Concrete(a),
                        ScopeAddrSpec::Param(_) | ScopeAddrSpec::Var(_) => ScopeAddrSpec::NATIVE,
                    })
                    .collect();
                let scope_addrs = if norm_addrs.iter().all(|s| s.is_native_concrete()) {
                    Vec::new()
                } else {
                    norm_addrs
                };
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.canonicalize_ty_regions_for_sharing(
                    element,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.canonicalize_ty_regions_for_sharing(
                    element,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                let length = self.canonicalize_ty_regions_for_sharing(
                    length,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::ArrayConst { element, length })
            }
            TyData::Slice(element) => {
                let element = self.canonicalize_ty_regions_for_sharing(
                    element,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let region = map_reg(region, caller_scope_eq, remap, next_region);
                let pointee = self.canonicalize_ty_regions_for_sharing(
                    pointee,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let scope = map_reg(scope, caller_scope_eq, remap, next_region);
                let addr = match addr {
                    ScopeAddrSpec::Concrete(a) => ScopeAddrSpec::Concrete(a),
                    ScopeAddrSpec::Param(_) | ScopeAddrSpec::Var(_) => ScopeAddrSpec::NATIVE,
                };
                let pointee = self.canonicalize_ty_regions_for_sharing(
                    pointee,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.canonicalize_ty_regions_for_sharing(
                    pointee,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(o) => {
                let o = match o {
                    OpaqueKind::Mutex(e) => {
                        OpaqueKind::Mutex(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::MutexGuard(e) => {
                        OpaqueKind::MutexGuard(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::Pool(e) => {
                        OpaqueKind::Pool(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::Vec(e) => {
                        OpaqueKind::Vec(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::VecIntoIter(e) => {
                        OpaqueKind::VecIntoIter(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::Cell(e) => {
                        OpaqueKind::Cell(self.canonicalize_ty_regions_for_sharing(
                            e,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ))
                    }
                    OpaqueKind::PoolKey(r) => {
                        OpaqueKind::PoolKey(map_reg(r, caller_scope_eq, remap, next_region))
                    }
                    OpaqueKind::AsyncTaskScope(r) => {
                        OpaqueKind::AsyncTaskScope(map_reg(r, caller_scope_eq, remap, next_region))
                    }
                    OpaqueKind::AsyncTask { region, result } => OpaqueKind::AsyncTask {
                        region: map_reg(region, caller_scope_eq, remap, next_region),
                        result: self.canonicalize_ty_regions_for_sharing(
                            result,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ),
                    },
                    OpaqueKind::AsyncTaskReservation {
                        region,
                        target_fn,
                        type_args,
                        params,
                        result,
                    } => OpaqueKind::AsyncTaskReservation {
                        region: map_reg(region, caller_scope_eq, remap, next_region),
                        target_fn,
                        type_args: type_args
                            .iter()
                            .map(|t| {
                                self.canonicalize_ty_regions_for_sharing(
                                    *t,
                                    caller_scope_eq,
                                    remap,
                                    next_region,
                                )
                            })
                            .collect(),
                        params: params
                            .iter()
                            .map(|t| {
                                self.canonicalize_ty_regions_for_sharing(
                                    *t,
                                    caller_scope_eq,
                                    remap,
                                    next_region,
                                )
                            })
                            .collect(),
                        result: self.canonicalize_ty_regions_for_sharing(
                            result,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ),
                    },
                    OpaqueKind::ForeignCallback { params, result } => OpaqueKind::ForeignCallback {
                        params: params
                            .iter()
                            .map(|t| {
                                self.canonicalize_ty_regions_for_sharing(
                                    *t,
                                    caller_scope_eq,
                                    remap,
                                    next_region,
                                )
                            })
                            .collect(),
                        result: self.canonicalize_ty_regions_for_sharing(
                            result,
                            caller_scope_eq,
                            remap,
                            next_region,
                        ),
                    },
                    OpaqueKind::ForeignHandle
                    | OpaqueKind::CVoid
                    | OpaqueKind::SyncCell(_)
                    | OpaqueKind::ScopeArena(_)
                    | OpaqueKind::AsyncTaskGroup => o,
                };
                self.intern(TyData::Opaque(o))
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.canonicalize_ty_regions_for_sharing(
                    ok,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                let err = self.canonicalize_ty_regions_for_sharing(
                    err,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let result = self.canonicalize_ty_regions_for_sharing(
                    result,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let params = params
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let result = self.canonicalize_ty_regions_for_sharing(
                    result,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let params = params
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let result = self.canonicalize_ty_regions_for_sharing(
                    result,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            *t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.canonicalize_ty_regions_for_sharing(
                    base,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let trait_regions = trait_regions
                    .into_iter()
                    .map(|r| map_reg(r, caller_scope_eq, remap, next_region))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.canonicalize_ty_regions_for_sharing(
                                t,
                                caller_scope_eq,
                                remap,
                                next_region,
                            ),
                        )
                    })
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let result = self.canonicalize_ty_regions_for_sharing(
                    result,
                    caller_scope_eq,
                    remap,
                    next_region,
                );
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| {
                        self.canonicalize_ty_regions_for_sharing(
                            t,
                            caller_scope_eq,
                            remap,
                            next_region,
                        )
                    })
                    .collect();
                let trait_regions = trait_regions
                    .into_iter()
                    .map(|r| map_reg(r, caller_scope_eq, remap, next_region))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.canonicalize_ty_regions_for_sharing(
                                t,
                                caller_scope_eq,
                                remap,
                                next_region,
                            ),
                        )
                    })
                    .collect();
                let context = context.map(|c| {
                    self.canonicalize_ty_regions_for_sharing(c, caller_scope_eq, remap, next_region)
                });
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
        }
    }

    /// Substitutes `ScopeAddrSpec::Param(i)` occurrences throughout `ty` using `addr_map`.
    pub fn subst_scope_addrs(&mut self, ty: Ty, addr_map: &[ScopeAddrSpec]) -> Ty {
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        match data {
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let scope_addrs = scope_addrs
                    .into_iter()
                    .map(|s| self.subst_scope_addr(s, addr_map))
                    .collect();
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element = self.subst_scope_addrs(element, addr_map);
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.subst_scope_addrs(element, addr_map);
                let length = self.subst_scope_addrs(length, addr_map);
                self.intern(TyData::ArrayConst { element, length })
            }
            TyData::Slice(element) => {
                let element = self.subst_scope_addrs(element, addr_map);
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.subst_scope_addrs(pointee, addr_map);
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let addr = self.subst_scope_addr(addr, addr_map);
                let pointee = self.subst_scope_addrs(pointee, addr_map);
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.subst_scope_addrs(pointee, addr_map);
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::Opaque(o) => {
                let o = match o {
                    OpaqueKind::Mutex(e) => OpaqueKind::Mutex(self.subst_scope_addrs(e, addr_map)),
                    OpaqueKind::MutexGuard(e) => {
                        OpaqueKind::MutexGuard(self.subst_scope_addrs(e, addr_map))
                    }
                    OpaqueKind::Pool(e) => OpaqueKind::Pool(self.subst_scope_addrs(e, addr_map)),
                    OpaqueKind::Vec(e) => OpaqueKind::Vec(self.subst_scope_addrs(e, addr_map)),
                    OpaqueKind::VecIntoIter(e) => {
                        OpaqueKind::VecIntoIter(self.subst_scope_addrs(e, addr_map))
                    }
                    OpaqueKind::Cell(e) => OpaqueKind::Cell(self.subst_scope_addrs(e, addr_map)),
                    OpaqueKind::ScopeArena(a) => {
                        OpaqueKind::ScopeArena(self.subst_scope_addr(a, addr_map))
                    }
                    OpaqueKind::ForeignCallback { params, result } => OpaqueKind::ForeignCallback {
                        params: params
                            .iter()
                            .map(|t| self.subst_scope_addrs(*t, addr_map))
                            .collect(),
                        result: self.subst_scope_addrs(result, addr_map),
                    },
                    OpaqueKind::AsyncTask { region, result } => OpaqueKind::AsyncTask {
                        region,
                        result: self.subst_scope_addrs(result, addr_map),
                    },
                    OpaqueKind::AsyncTaskReservation {
                        region,
                        target_fn,
                        type_args,
                        params,
                        result,
                    } => OpaqueKind::AsyncTaskReservation {
                        region,
                        target_fn,
                        type_args: type_args
                            .iter()
                            .map(|t| self.subst_scope_addrs(*t, addr_map))
                            .collect(),
                        params: params
                            .iter()
                            .map(|t| self.subst_scope_addrs(*t, addr_map))
                            .collect(),
                        result: self.subst_scope_addrs(result, addr_map),
                    },
                    OpaqueKind::ForeignHandle
                    | OpaqueKind::CVoid
                    | OpaqueKind::SyncCell(_)
                    | OpaqueKind::PoolKey(_)
                    | OpaqueKind::AsyncTaskScope(_)
                    | OpaqueKind::AsyncTaskGroup => o,
                };
                self.intern(TyData::Opaque(o))
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst_scope_addrs(ok, addr_map);
                let err = self.subst_scope_addrs(err, addr_map);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let result = self.subst_scope_addrs(result, addr_map);
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Closure {
                owner,
                id,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let result = self.subst_scope_addrs(result, addr_map);
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                owner_scope_addrs,
                owner_scope_eq,
                kind,
                params,
                result,
            } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let params = params
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                let result = self.subst_scope_addrs(result, addr_map);
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .iter()
                    .map(|t| self.subst_scope_addrs(*t, addr_map))
                    .collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base = self.subst_scope_addrs(base, addr_map);
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_scope_addrs(t, addr_map))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_scope_addrs(t, addr_map)))
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.subst_scope_addrs(t, addr_map))
                    .collect();
                let result = self.subst_scope_addrs(result, addr_map);
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_scope_addrs(t, addr_map))
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| (n, self.subst_scope_addrs(t, addr_map)))
                    .collect();
                let context = context.map(|c| self.subst_scope_addrs(c, addr_map));
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
        }
    }

    /// Infers callee-to-caller region bindings by structurally matching a
    /// callee parameter type against an actual caller argument type.
    pub fn collect_region_bindings(
        &self,
        param_ty: Ty,
        arg_ty: Ty,
        bindings: &mut [Option<Option<u32>>],
    ) {
        let record =
            |callee_r: Option<u32>, caller_r: Option<u32>, bindings: &mut [Option<Option<u32>>]| {
                let (Some(cr_idx), Some(caller_idx)) = (callee_r, caller_r) else {
                    return;
                };
                let Some(slot) = bindings.get_mut(cr_idx as usize) else {
                    return;
                };
                match *slot {
                    None => *slot = Some(Some(caller_idx)),
                    Some(Some(prev)) if prev == caller_idx => {}
                    Some(_) => *slot = Some(None),
                }
            };
        let p = self.shallow(param_ty);
        let a = self.shallow(arg_ty);
        match (self.data(p), self.data(a)) {
            (
                TyData::Ref {
                    region: r1,
                    pointee: p1,
                    ..
                },
                TyData::Ref {
                    region: r2,
                    pointee: p2,
                    ..
                },
            ) => {
                record(*r1, *r2, bindings);
                self.collect_region_bindings(*p1, *p2, bindings);
            }
            (
                TyData::ScopePtr {
                    scope: s1,
                    pointee: p1,
                    ..
                },
                TyData::ScopePtr {
                    scope: s2,
                    pointee: p2,
                    ..
                },
            ) => {
                record(*s1, *s2, bindings);
                self.collect_region_bindings(*p1, *p2, bindings);
            }
            (TyData::Opaque(OpaqueKind::PoolKey(r1)), TyData::Opaque(OpaqueKind::PoolKey(r2)))
            | (
                TyData::Opaque(OpaqueKind::AsyncTaskScope(r1)),
                TyData::Opaque(OpaqueKind::AsyncTaskScope(r2)),
            ) => {
                record(*r1, *r2, bindings);
            }
            (
                TyData::Opaque(OpaqueKind::AsyncTask {
                    region: r1,
                    result: res1,
                }),
                TyData::Opaque(OpaqueKind::AsyncTask {
                    region: r2,
                    result: res2,
                }),
            ) => {
                record(*r1, *r2, bindings);
                self.collect_region_bindings(*res1, *res2, bindings);
            }
            (
                TyData::Adt {
                    adt: a1,
                    args: args1,
                    regions: r1,
                    ..
                },
                TyData::Adt {
                    adt: a2,
                    args: args2,
                    regions: r2,
                    ..
                },
            ) if a1 == a2 => {
                for (cr, ar) in r1.iter().zip(r2.iter()) {
                    record(*cr, *ar, bindings);
                }
                for (t1, t2) in args1.iter().zip(args2.iter()) {
                    self.collect_region_bindings(*t1, *t2, bindings);
                }
            }
            (
                TyData::Dyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                },
                TyData::Dyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                },
            ) if t1 == t2 => {
                for (cr, ar) in r1.iter().zip(r2.iter()) {
                    record(*cr, *ar, bindings);
                }
                for (x, y) in a1.iter().zip(a2.iter()) {
                    self.collect_region_bindings(*x, *y, bindings);
                }
                for ((n1, x), (n2, y)) in b1.iter().zip(b2.iter()) {
                    if n1 == n2 {
                        self.collect_region_bindings(*x, *y, bindings);
                    }
                }
            }
            (
                TyData::DynCallable {
                    kind: k1,
                    params: p1,
                    result: r1,
                },
                TyData::DynCallable {
                    kind: k2,
                    params: p2,
                    result: r2,
                },
            ) if k1 == k2 => {
                for (x, y) in p1.iter().zip(p2.iter()) {
                    self.collect_region_bindings(*x, *y, bindings);
                }
                self.collect_region_bindings(*r1, *r2, bindings);
            }
            (
                TyData::BoxDyn {
                    trait_ref: t1,
                    trait_args: a1,
                    trait_regions: r1,
                    assoc_bindings: b1,
                    context: c1,
                },
                TyData::BoxDyn {
                    trait_ref: t2,
                    trait_args: a2,
                    trait_regions: r2,
                    assoc_bindings: b2,
                    context: c2,
                },
            ) if t1 == t2 => {
                for (cr, ar) in r1.iter().zip(r2.iter()) {
                    record(*cr, *ar, bindings);
                }
                for (x, y) in a1.iter().zip(a2.iter()) {
                    self.collect_region_bindings(*x, *y, bindings);
                }
                for ((n1, x), (n2, y)) in b1.iter().zip(b2.iter()) {
                    if n1 == n2 {
                        self.collect_region_bindings(*x, *y, bindings);
                    }
                }
                if let (Some(x), Some(y)) = (*c1, *c2) {
                    self.collect_region_bindings(x, y, bindings);
                }
            }
            (TyData::Tuple(xs), TyData::Tuple(ys)) => {
                for (x, y) in xs.iter().zip(ys.iter()) {
                    self.collect_region_bindings(*x, *y, bindings);
                }
            }
            (TyData::Array { element: e1, .. }, TyData::Array { element: e2, .. })
            | (TyData::Slice(e1), TyData::Slice(e2)) => {
                self.collect_region_bindings(*e1, *e2, bindings);
            }
            (TyData::ErrorUnion { ok: o1, err: e1 }, TyData::ErrorUnion { ok: o2, err: e2 }) => {
                self.collect_region_bindings(*o1, *o2, bindings);
                self.collect_region_bindings(*e1, *e2, bindings);
            }
            (TyData::Opaque(OpaqueKind::Mutex(e1)), TyData::Opaque(OpaqueKind::Mutex(e2)))
            | (
                TyData::Opaque(OpaqueKind::MutexGuard(e1)),
                TyData::Opaque(OpaqueKind::MutexGuard(e2)),
            )
            | (TyData::Opaque(OpaqueKind::Pool(e1)), TyData::Opaque(OpaqueKind::Pool(e2)))
            | (TyData::Opaque(OpaqueKind::Vec(e1)), TyData::Opaque(OpaqueKind::Vec(e2)))
            | (
                TyData::Opaque(OpaqueKind::VecIntoIter(e1)),
                TyData::Opaque(OpaqueKind::VecIntoIter(e2)),
            )
            | (TyData::Opaque(OpaqueKind::Cell(e1)), TyData::Opaque(OpaqueKind::Cell(e2))) => {
                self.collect_region_bindings(*e1, *e2, bindings);
            }
            _ => {}
        }
    }

    /// Returns `true` if `TyData::SelfParam` appears anywhere inside `ty`.
    #[allow(dead_code)]
    pub fn contains_self_param(&self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match self.data(ty) {
            TyData::SelfParam => true,
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::Var(_)
            | TyData::Error => false,
            TyData::Tuple(items) | TyData::Union { members: items, .. } => {
                items.iter().any(|t| self.contains_self_param(*t))
            }
            TyData::Array { element, .. } | TyData::Slice(element) => {
                self.contains_self_param(*element)
            }
            TyData::ArrayConst { element, length } => {
                self.contains_self_param(*element) || self.contains_self_param(*length)
            }
            TyData::Adt { args, .. } => args.iter().any(|t| self.contains_self_param(*t)),
            TyData::Ref { pointee, .. }
            | TyData::ScopePtr { pointee, .. }
            | TyData::RawPtr { pointee, .. } => self.contains_self_param(*pointee),
            TyData::ErrorUnion { ok, err } => {
                self.contains_self_param(*ok) || self.contains_self_param(*err)
            }
            TyData::Opaque(kind) => match kind {
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup => false,
                OpaqueKind::Mutex(t)
                | OpaqueKind::MutexGuard(t)
                | OpaqueKind::Pool(t)
                | OpaqueKind::Vec(t)
                | OpaqueKind::VecIntoIter(t)
                | OpaqueKind::Cell(t)
                | OpaqueKind::AsyncTask { result: t, .. } => self.contains_self_param(*t),
                OpaqueKind::AsyncTaskReservation {
                    type_args,
                    params,
                    result,
                    ..
                } => {
                    type_args.iter().any(|p| self.contains_self_param(*p))
                        || params.iter().any(|p| self.contains_self_param(*p))
                        || self.contains_self_param(*result)
                }
                OpaqueKind::ForeignCallback { params, result } => {
                    params.iter().any(|p| self.contains_self_param(*p))
                        || self.contains_self_param(*result)
                }
            },
            TyData::FnPtr { params, result, .. } => {
                params.iter().any(|p| self.contains_self_param(*p))
                    || self.contains_self_param(*result)
            }
            TyData::Closure { owner_args, .. } | TyData::OpaqueReturn { owner_args, .. } => {
                owner_args.iter().any(|a| self.contains_self_param(*a))
            }
            TyData::ImplCallable {
                owner_args,
                params,
                result,
                ..
            } => {
                owner_args.iter().any(|a| self.contains_self_param(*a))
                    || params.iter().any(|p| self.contains_self_param(*p))
                    || self.contains_self_param(*result)
            }
            TyData::Dyn {
                trait_args,
                assoc_bindings,
                ..
            } => {
                trait_args.iter().any(|a| self.contains_self_param(*a))
                    || assoc_bindings
                        .iter()
                        .any(|(_, t)| self.contains_self_param(*t))
            }
            TyData::DynCallable { params, result, .. } => {
                params.iter().any(|p| self.contains_self_param(*p))
                    || self.contains_self_param(*result)
            }
            TyData::BoxDyn {
                trait_args,
                assoc_bindings,
                context,
                ..
            } => {
                trait_args.iter().any(|a| self.contains_self_param(*a))
                    || assoc_bindings
                        .iter()
                        .any(|(_, t)| self.contains_self_param(*t))
                    || context.is_some_and(|c| self.contains_self_param(c))
            }
            TyData::Assoc { base, .. } => self.contains_self_param(*base),
        }
    }

    /// Returns `true` if `ty` contains any unresolved type parameter, inference variable,
    /// `Self`, associated type projection, or opaque return placeholder whose concrete
    /// identity may later collapse with another error type in a chain-synthesized union.
    pub fn contains_unresolved_type(&self, ty: Ty) -> bool {
        let ty = self.shallow(ty);
        match self.data(ty) {
            TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Assoc { .. }
            | TyData::OpaqueReturn { .. } => true,
            TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Error => false,
            TyData::Tuple(items) | TyData::Union { members: items, .. } => {
                items.iter().any(|t| self.contains_unresolved_type(*t))
            }
            TyData::Array { element, .. } | TyData::Slice(element) => {
                self.contains_unresolved_type(*element)
            }
            TyData::ArrayConst { element, length } => {
                self.contains_unresolved_type(*element) || self.contains_unresolved_type(*length)
            }
            TyData::Adt { args, .. } => args.iter().any(|t| self.contains_unresolved_type(*t)),
            TyData::Ref { pointee, .. }
            | TyData::ScopePtr { pointee, .. }
            | TyData::RawPtr { pointee, .. } => self.contains_unresolved_type(*pointee),
            TyData::ErrorUnion { ok, err } => {
                self.contains_unresolved_type(*ok) || self.contains_unresolved_type(*err)
            }
            TyData::Opaque(kind) => match kind {
                OpaqueKind::ForeignHandle
                | OpaqueKind::CVoid
                | OpaqueKind::SyncCell(_)
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::PoolKey(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskGroup => false,
                OpaqueKind::Mutex(t)
                | OpaqueKind::MutexGuard(t)
                | OpaqueKind::Pool(t)
                | OpaqueKind::Vec(t)
                | OpaqueKind::VecIntoIter(t)
                | OpaqueKind::Cell(t)
                | OpaqueKind::AsyncTask { result: t, .. } => self.contains_unresolved_type(*t),
                OpaqueKind::AsyncTaskReservation {
                    type_args,
                    params,
                    result,
                    ..
                } => {
                    type_args.iter().any(|p| self.contains_unresolved_type(*p))
                        || params.iter().any(|p| self.contains_unresolved_type(*p))
                        || self.contains_unresolved_type(*result)
                }
                OpaqueKind::ForeignCallback { params, result } => {
                    params.iter().any(|p| self.contains_unresolved_type(*p))
                        || self.contains_unresolved_type(*result)
                }
            },
            TyData::FnPtr { params, result, .. } => {
                params.iter().any(|p| self.contains_unresolved_type(*p))
                    || self.contains_unresolved_type(*result)
            }
            TyData::Closure { owner_args, .. } => {
                owner_args.iter().any(|a| self.contains_unresolved_type(*a))
            }
            TyData::ImplCallable {
                owner_args,
                params,
                result,
                ..
            } => {
                owner_args.iter().any(|a| self.contains_unresolved_type(*a))
                    || params.iter().any(|p| self.contains_unresolved_type(*p))
                    || self.contains_unresolved_type(*result)
            }
            TyData::Dyn {
                trait_args,
                assoc_bindings,
                ..
            } => {
                trait_args.iter().any(|a| self.contains_unresolved_type(*a))
                    || assoc_bindings
                        .iter()
                        .any(|(_, t)| self.contains_unresolved_type(*t))
            }
            TyData::DynCallable { params, result, .. } => {
                params.iter().any(|p| self.contains_unresolved_type(*p))
                    || self.contains_unresolved_type(*result)
            }
            TyData::BoxDyn {
                trait_args,
                assoc_bindings,
                context,
                ..
            } => {
                trait_args.iter().any(|a| self.contains_unresolved_type(*a))
                    || assoc_bindings
                        .iter()
                        .any(|(_, t)| self.contains_unresolved_type(*t))
                    || context.is_some_and(|c| self.contains_unresolved_type(c))
            }
        }
    }

    /// Replaces `Self.Assoc` projections (matching `target_self` and `trait_ref`) with
    /// their bound types from `assoc_bindings`.
    pub fn subst_self_assoc(
        &mut self,
        ty: Ty,
        target_self: Ty,
        trait_ref: TraitRef,
        assoc_bindings: &[(String, Ty)],
    ) -> Ty {
        if assoc_bindings.is_empty() {
            return ty;
        }
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        match data {
            TyData::Assoc {
                base,
                trait_ref: tr_opt,
                name,
            } => {
                let base_s = self.shallow(base);
                let target_s = self.shallow(target_self);
                if base_s == target_s
                    && (tr_opt.is_none() || tr_opt == Some(trait_ref))
                    && let Some((_, rhs)) = assoc_bindings.iter().find(|(n, _)| *n == name)
                {
                    return *rhs;
                }
                let new_base = self.subst_self_assoc(base, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::Assoc {
                    base: new_base,
                    trait_ref: tr_opt,
                    name,
                })
            }
            TyData::Tuple(items) => {
                let items = items
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                self.intern(TyData::Tuple(items))
            }
            TyData::Union {
                members: items,
                dedup,
            } => {
                let items = items
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                self.canonicalize_union_raw(items, dedup)
            }
            TyData::Array { element, length } => {
                let element =
                    self.subst_self_assoc(element, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element =
                    self.subst_self_assoc(element, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::ArrayConst { element, length })
            }
            TyData::Slice(element) => {
                let element =
                    self.subst_self_assoc(element, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::Slice(element))
            }
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee =
                    self.subst_self_assoc(pointee, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let pointee =
                    self.subst_self_assoc(pointee, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee =
                    self.subst_self_assoc(pointee, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::ErrorUnion { ok, err } => {
                let ok = self.subst_self_assoc(ok, target_self, trait_ref, assoc_bindings);
                let err = self.subst_self_assoc(err, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                let result = self.subst_self_assoc(result, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::Dyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings: inner_assoc,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                let inner_assoc = inner_assoc
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings),
                        )
                    })
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref: tr,
                    trait_args,
                    trait_regions,
                    assoc_bindings: inner_assoc,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                let result = self.subst_self_assoc(result, target_self, trait_ref, assoc_bindings);
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings: inner_assoc,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings))
                    .collect();
                let inner_assoc = inner_assoc
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.subst_self_assoc(t, target_self, trait_ref, assoc_bindings),
                        )
                    })
                    .collect();
                let context = context
                    .map(|c| self.subst_self_assoc(c, target_self, trait_ref, assoc_bindings));
                self.intern(TyData::BoxDyn {
                    trait_ref: tr,
                    trait_args,
                    trait_regions,
                    assoc_bindings: inner_assoc,
                    context,
                })
            }
            TyData::Opaque(_)
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
        }
    }

    /// Stamps the enclosing owner's canonical `scope_addrs` and `scope_eq` onto
    /// any `TyData::Closure` / `TyData::ImplCallable` owned by `owner_fn` whose
    /// scope context has not yet been bound, so the closure lowers identically
    /// even when passed through generic functions (`id_generic<T>(h)`).
    pub(crate) fn bind_closure_owner_scope_ctx(
        &mut self,
        ty: Ty,
        owner_fn: FnRef,
        scope_addrs: &[ScopeAddr],
        scope_eq: &[u32],
    ) -> Ty {
        let canon_addrs: Vec<ScopeAddr> = if scope_addrs.iter().all(|a| *a == ScopeAddr::Native) {
            Vec::new()
        } else {
            scope_addrs.to_vec()
        };
        let canon_eq: Vec<u32> = if scope_eq.iter().enumerate().all(|(i, &c)| c == i as u32) {
            Vec::new()
        } else {
            scope_eq.to_vec()
        };
        if canon_addrs.is_empty() && canon_eq.is_empty() {
            return ty;
        }
        self.bind_closure_owner_scope_ctx_inner(ty, owner_fn, &canon_addrs, &canon_eq)
    }

    fn bind_closure_owner_scope_ctx_inner(
        &mut self,
        ty: Ty,
        owner_fn: FnRef,
        canon_addrs: &[ScopeAddr],
        canon_eq: &[u32],
    ) -> Ty {
        let ty = self.shallow(ty);
        let data = self.data(ty).clone();
        match data {
            TyData::Closure {
                owner,
                id,
                owner_args,
                mut owner_scope_addrs,
                mut owner_scope_eq,
                kind,
                params,
                result,
            } => {
                if owner == owner_fn && owner_scope_addrs.is_empty() && owner_scope_eq.is_empty() {
                    owner_scope_addrs = canon_addrs.to_vec();
                    owner_scope_eq = canon_eq.to_vec();
                }
                let owner_args = owner_args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let result = self.bind_closure_owner_scope_ctx_inner(
                    result,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::Closure {
                    owner,
                    id,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::ImplCallable {
                owner,
                owner_args,
                mut owner_scope_addrs,
                mut owner_scope_eq,
                kind,
                params,
                result,
            } => {
                if owner == owner_fn && owner_scope_addrs.is_empty() && owner_scope_eq.is_empty() {
                    owner_scope_addrs = canon_addrs.to_vec();
                    owner_scope_eq = canon_eq.to_vec();
                }
                let owner_args = owner_args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let result = self.bind_closure_owner_scope_ctx_inner(
                    result,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::ImplCallable {
                    owner,
                    owner_args,
                    owner_scope_addrs,
                    owner_scope_eq,
                    kind,
                    params,
                    result,
                })
            }
            TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } => {
                let args = args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                self.intern(TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                })
            }
            TyData::Tuple(elems) => {
                let elems = elems
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                self.intern(TyData::Tuple(elems))
            }
            TyData::Array { element, length } => {
                let element = self.bind_closure_owner_scope_ctx_inner(
                    element,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::Array { element, length })
            }
            TyData::ArrayConst { element, length } => {
                let element = self.bind_closure_owner_scope_ctx_inner(
                    element,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::ArrayConst { element, length })
            }
            TyData::Slice(element) => {
                let element = self.bind_closure_owner_scope_ctx_inner(
                    element,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::Slice(element))
            }
            TyData::Ref {
                region,
                mutable,
                pointee,
            } => {
                let pointee = self.bind_closure_owner_scope_ctx_inner(
                    pointee,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::Ref {
                    region,
                    mutable,
                    pointee,
                })
            }
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let pointee = self.bind_closure_owner_scope_ctx_inner(
                    pointee,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                })
            }
            TyData::RawPtr { write, pointee } => {
                let pointee = self.bind_closure_owner_scope_ctx_inner(
                    pointee,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::RawPtr { write, pointee })
            }
            TyData::ErrorUnion { ok, err } => {
                let ok =
                    self.bind_closure_owner_scope_ctx_inner(ok, owner_fn, canon_addrs, canon_eq);
                let err =
                    self.bind_closure_owner_scope_ctx_inner(err, owner_fn, canon_addrs, canon_eq);
                self.intern(TyData::ErrorUnion { ok, err })
            }
            TyData::Union { members, dedup } => {
                let members = members
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                self.intern(TyData::Union { members, dedup })
            }
            TyData::FnPtr {
                params,
                result,
                requires_trust,
                sync_only,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let result = self.bind_closure_owner_scope_ctx_inner(
                    result,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    sync_only,
                })
            }
            TyData::OpaqueReturn { owner, owner_args } => {
                let owner_args = owner_args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                self.intern(TyData::OpaqueReturn { owner, owner_args })
            }
            TyData::Dyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.bind_closure_owner_scope_ctx_inner(
                                t,
                                owner_fn,
                                canon_addrs,
                                canon_eq,
                            ),
                        )
                    })
                    .collect();
                self.intern(TyData::Dyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                })
            }
            TyData::DynCallable {
                kind,
                params,
                result,
            } => {
                let params = params
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let result = self.bind_closure_owner_scope_ctx_inner(
                    result,
                    owner_fn,
                    canon_addrs,
                    canon_eq,
                );
                self.intern(TyData::DynCallable {
                    kind,
                    params,
                    result,
                })
            }
            TyData::BoxDyn {
                trait_ref,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            } => {
                let trait_args = trait_args
                    .into_iter()
                    .map(|t| {
                        self.bind_closure_owner_scope_ctx_inner(t, owner_fn, canon_addrs, canon_eq)
                    })
                    .collect();
                let assoc_bindings = assoc_bindings
                    .into_iter()
                    .map(|(n, t)| {
                        (
                            n,
                            self.bind_closure_owner_scope_ctx_inner(
                                t,
                                owner_fn,
                                canon_addrs,
                                canon_eq,
                            ),
                        )
                    })
                    .collect();
                let context = context.map(|c| {
                    self.bind_closure_owner_scope_ctx_inner(c, owner_fn, canon_addrs, canon_eq)
                });
                self.intern(TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    trait_regions,
                    assoc_bindings,
                    context,
                })
            }
            TyData::Assoc {
                base,
                trait_ref,
                name,
            } => {
                let base =
                    self.bind_closure_owner_scope_ctx_inner(base, owner_fn, canon_addrs, canon_eq);
                self.intern(TyData::Assoc {
                    base,
                    trait_ref,
                    name,
                })
            }
            TyData::Opaque(_)
            | TyData::Unit
            | TyData::Type
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::SelfParam
            | TyData::Var(_)
            | TyData::Error => ty,
        }
    }
}
