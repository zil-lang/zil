//! Interned types and nominal declarations.
//!
//! The table is an immutable snapshot for every consumer except its producer
//! (typeck). Consumers that need a substituted type call
//! [`TyTable::subst_lookup`]; a type the producer did not intern is a
//! structural defect of the candidate and must be rejected, never invented.

use super::ids::{AdtId, ArgsId, ClosureId, DynId, FieldIdx, RegionVid, TyId, VariantIdx};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IntTy {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntTy {
    pub const fn format(self) -> zil_base::numeric::IntFormat {
        match self {
            IntTy::I8 => zil_base::numeric::IntFormat::I8,
            IntTy::I16 => zil_base::numeric::IntFormat::I16,
            IntTy::I32 => zil_base::numeric::IntFormat::I32,
            IntTy::I64 => zil_base::numeric::IntFormat::I64,
            IntTy::Isize => zil_base::numeric::IntFormat::Isize,
            IntTy::U8 => zil_base::numeric::IntFormat::U8,
            IntTy::U16 => zil_base::numeric::IntFormat::U16,
            IntTy::U32 => zil_base::numeric::IntFormat::U32,
            IntTy::U64 => zil_base::numeric::IntFormat::U64,
            IntTy::Usize => zil_base::numeric::IntFormat::Usize,
        }
    }
    pub const fn signed(self) -> bool {
        self.format().signed()
    }
    /// Width in bits for a target with `pointer_bits`.
    pub const fn bits(self, pointer_bits: u32) -> u32 {
        self.format().bits(pointer_bits)
    }
    /// Resolved numeric specification for a target with `pointer_bits`.
    pub const fn spec(self, pointer_bits: u32) -> zil_base::numeric::IntSpec {
        self.format().spec(pointer_bits)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FloatTy {
    F32,
    F64,
}

impl FloatTy {
    pub const fn format(self) -> zil_base::numeric::FloatFormat {
        match self {
            FloatTy::F32 => zil_base::numeric::FloatFormat::F32,
            FloatTy::F64 => zil_base::numeric::FloatFormat::F64,
        }
    }
}

/// Access mode of an address window (`&T` / `&mut T`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mutability {
    Shared,
    Exclusive,
}

/// A region is a first-class parameter. `Var` is a solver variable whose
/// solution is part of the certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Region {
    Static,
    /// The n-th region parameter of the enclosing signature or declaration.
    Param(u32),
    Var(RegionVid),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SyncCellKind {
    I32,
    I64,
    Usize,
}

/// Addressing representation of a scope (`zil_scope.md §3.3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ScopeAddr {
    #[default]
    Native,
    U32,
    U16,
}

impl ScopeAddr {
    /// Minimum guaranteed base alignment for this addressing mode (`zil_scope.md §3.3`).
    pub const fn base_align(self) -> Option<usize> {
        match self {
            ScopeAddr::Native => None,
            ScopeAddr::U32 => Some(4096),
            ScopeAddr::U16 => Some(64),
        }
    }

    /// Maximum address window size in bytes for compact scopes (`zil_scope.md §3.3`).
    pub const fn max_window_bytes(self) -> Option<u64> {
        match self {
            ScopeAddr::Native => None,
            ScopeAddr::U32 => Some(1u64 << 32),
            ScopeAddr::U16 => Some(1u64 << 16),
        }
    }

    pub const fn is_compact(self) -> bool {
        !matches!(self, ScopeAddr::Native)
    }
}

/// Sealed runtime-provided payloads. They are only reachable through the
/// carrier/descriptor/address forms their protocol permits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpaqueTy {
    Mutex {
        payload: TyId,
    },
    MutexGuard {
        payload: TyId,
        region: Region,
    },
    ForeignHandle,
    CWideString,
    /// Opaque C void target (`c_void`), valid only behind `RawPtr` (`c_void^&` / `c_void~&`).
    CVoid,
    ForeignCallback {
        params: Vec<TyId>,
        result: TyId,
    },
    SyncCell(SyncCellKind),
    /// Runtime segmented or compact arena owned by a lexical/iteration scope or `struct @S` (`spec/scope.md §3`).
    ScopeArena {
        addr: ScopeAddr,
    },
    /// Generational slot pool `Pool<T>` (`spec/scope.md §8.3`).
    Pool {
        element: TyId,
    },
    /// Generational handle `Key<@p>` bound to a `Pool<T>` scope (`spec/scope.md §8.3`).
    PoolKey {
        region: Region,
    },
    /// Single-threaded interior-mutability cell `Cell<T>` (`Send` if `T: Send`, `!Share`; `spec/scope.md §5, §12`).
    Cell {
        inner: TyId,
    },
    /// First-class owned contiguous growable vector `Vec<T>` (`spec/scope.md §5`).
    Vec {
        element: TyId,
    },
    /// O(1) owning forward consumption cursor over a `Vec<T>`'s storage (`{ ptr, head, len }`).
    VecIntoIter {
        element: TyId,
    },
    /// Lexical structured-concurrency task scope (`spec/async.md §4.1, §5.1`).
    AsyncTaskScope {
        region: Region,
    },
    /// Structured-concurrency task handle `Task<@s, T>` (`spec/async.md §4.3`).
    AsyncTask {
        region: Region,
        result: TyId,
    },
    /// Bounded-capacity task group `task.Group` (`spec/async.md §4.5–§4.6`).
    AsyncTaskGroup,
    /// One-shot affine `SyncOnly` task start reservation (`spec/async.md §4.5`).
    AsyncTaskReservation {
        region: Region,
        result: TyId,
    },
    /// Lexical serial scope executor handle (`serial @w { ... }`, `spec/async.md §13`).
    SerialExec,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TyKind {
    Unit,
    Bool,
    Never,
    Int(IntTy),
    Float(FloatTy),
    /// A nominal struct (`Record`) or `Enum` instance.
    Adt {
        adt: AdtId,
        args: ArgsId,
    },
    Tuple(Vec<TyId>),
    Array {
        element: TyId,
        length: u32,
    },
    /// Unsized; only legal as the pointee of an address.
    Slice(TyId),
    /// `T^` / `T~`: safe borrowed pointer with region provenance.
    Ref {
        region: Region,
        mutability: Mutability,
        pointee: TyId,
    },
    /// `T@` / `T@p`: copyable non-null scope pointer (`spec/scope.md §3, §4.1`).
    ScopePtr {
        region: Region,
        addr: ScopeAddr,
        pointee: TyId,
    },
    /// `T^&` / `T~&`: non-null copyable raw pointer (`spec/scope.md §4.4`).
    RawPtr {
        write: bool,
        pointee: TyId,
    },
    ErrorUnion {
        ok: TyId,
        err: TyId,
    },
    FnPtr {
        params: Vec<TyId>,
        result: TyId,
    },
    Closure {
        def: ClosureId,
        args: ArgsId,
    },
    /// Unsized dynamic pointee.
    Dyn {
        def: DynId,
        regions: Vec<Region>,
    },
    /// Owned heap-allocated trait object (`Box<dyn Trait[, Context]>`).
    BoxDyn {
        def: DynId,
        regions: Vec<Region>,
        context: Option<TyId>,
    },
    /// The n-th type parameter of the enclosing generic scope.
    Param(u32),
    Opaque(OpaqueTy),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdtKind {
    /// Nominal `struct` record.
    Record,
    /// Tagged union; variants in declaration order.
    Enum,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    /// Declared type; may mention the declaration's `Param`s.
    pub ty: TyId,
    /// When this struct field mentions `@self.<pool_field>`, records the sibling `Pool` field index.
    pub self_pool_field: Option<FieldIdx>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantDef {
    pub name: String,
    pub fields: Vec<FieldDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdtDef {
    /// Canonical module-qualified name; used for diagnostics only.
    pub name: String,
    pub kind: AdtKind,
    pub type_params: u32,
    pub region_params: u32,
    /// Records, packages and resources have exactly one variant.
    pub variants: Vec<VariantDef>,
    /// A checked user `SyncDrop`. Partial moves out of such a value are
    /// rejected unless decomposed through a checked protocol.
    pub user_drop: bool,
    /// `Some(addr)` when declared as `struct @S`, `struct @S: u32`, or `struct @S: u16` (`zil_scope.md §3.1, §3.3`).
    pub scope_addr: Option<ScopeAddr>,
    /// True when declared with `impl Linear for S { fn abandon(self) { ... } }` (`zil_scope.md §5.1`).
    pub is_linear: bool,
    /// True when declared with `impl !Send for S {}` (`zil_scope.md §5, §9`).
    pub not_send: bool,
    /// True when declared with `impl !Share for S {}` (`zil_scope.md §5, §9`).
    pub not_share: bool,
    /// Explicit minimum alignment in bytes from `#[align(N)]` (power of two, `<= 1 << 29`).
    pub min_align: Option<u32>,
}

impl AdtDef {
    pub fn variant(&self, variant: VariantIdx) -> Option<&VariantDef> {
        self.variants.get(variant.index())
    }
    pub fn field(&self, variant: VariantIdx, field: FieldIdx) -> Option<&FieldDef> {
        self.variant(variant)?.fields.get(field.index())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClosureKind {
    Fn,
    FnMut,
    FnOnce,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosureDef {
    pub kind: ClosureKind,
    pub type_params: u32,
    /// Environment fields in capture order; may mention `Param`s.
    pub captures: Vec<TyId>,
    pub params: Vec<TyId>,
    pub result: TyId,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeAccessContract {
    pub scope_region: u32,
    /// `true` when reading any object/field in this scope is permitted
    /// (`with @a^`, `with @a~`, or wildcard `_^` / `_~`).
    pub read_all: bool,
    /// `true` when writing any object/field in this scope is permitted
    /// (`with @a~` or wildcard `_~`).
    pub write_all: bool,
    /// `true` for scope placement (`with @a~` or `@`).
    pub place: bool,
    /// Sorted, deduplicated canonical field paths granted read access when `!read_all`
    /// (e.g. `["main.Node", "right"]` from `with @a{Node.right^}`).
    /// Every path in `write_fields` also implicitly permits reading the same path.
    pub read_fields: Vec<Vec<String>>,
    /// Sorted, deduplicated canonical field paths granted exclusive write when `!write_all`
    /// (e.g. `["main.Node", "left"]` from `with @a{Node.left~}`).
    pub write_fields: Vec<Vec<String>>,
}

impl ScopeAccessContract {
    /// Zero permissions (`read_all = false`, `write_all = false`, `place = false`,
    /// no field paths) — the default for omitted scope permissions on bodyless
    /// interfaces (`spec/scope.md §7.3`).
    pub fn none(scope_region: u32) -> Self {
        Self {
            scope_region,
            read_all: false,
            write_all: false,
            place: false,
            read_fields: Vec::new(),
            write_fields: Vec::new(),
        }
    }

    pub fn read_only(scope_region: u32) -> Self {
        Self {
            scope_region,
            read_all: true,
            write_all: false,
            place: false,
            read_fields: Vec::new(),
            write_fields: Vec::new(),
        }
    }

    pub fn full_write(scope_region: u32) -> Self {
        Self {
            scope_region,
            read_all: true,
            write_all: true,
            place: true,
            read_fields: Vec::new(),
            write_fields: Vec::new(),
        }
    }
}

/// Backward-compatible alias for [`ScopeAccessContract`] on `DynSlotSig`.
pub type DynScopeContract = ScopeAccessContract;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynSlotSig {
    pub name: String,
    pub receiver: Option<Mutability>,
    pub params: Vec<TyId>,
    pub result: TyId,
    /// `true` when the trait method declares `with sync` (guaranteed non-suspending,
    /// direct ABI). `false` by default for bodyless ZIL trait methods (`spec/async.md §3.2`),
    /// which use the resumable vtable slot ABI `(start, poll, drop)`.
    pub sync_only: bool,
    /// Declared `with @p^` / `with @p~` / `with @p{...}` contracts on this trait slot
    /// (`spec/traits.md §6`), independently verified on every `DynImpl`.
    pub scope_contracts: Vec<ScopeAccessContract>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynDef {
    pub name: String,
    pub trait_args: Vec<TyId>,
    pub slots: Vec<DynSlotSig>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenericArgs {
    pub tys: Vec<TyId>,
    pub regions: Vec<Region>,
}

/// Ownership class of a value type under a parameter environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueClass {
    /// Structurally copyable; reads leave the source initialized.
    Copy,
    /// Moved by use; the source becomes uninitialized.
    Affine,
    /// Not a value type (unsized pointee or resource payload).
    NotValue,
}

/// Bounds of the type parameters in scope. Only `Copy` matters to the
/// structural class; other bounds are typeck facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamEnv {
    pub copy_params: Vec<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct TyTable {
    kinds: Vec<TyKind>,
    by_kind: HashMap<TyKind, TyId>,
    args: Vec<GenericArgs>,
    by_args: HashMap<GenericArgs, ArgsId>,
    adts: Vec<AdtDef>,
    closures: Vec<ClosureDef>,
    dyns: Vec<DynDef>,
}

pub struct TyTableParts<'a> {
    pub kinds: &'a [TyKind],
    pub args: &'a [GenericArgs],
    pub adts: &'a [AdtDef],
    pub closures: &'a [ClosureDef],
    pub dyns: &'a [DynDef],
}

impl TyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw_parts(&self) -> TyTableParts<'_> {
        TyTableParts {
            kinds: &self.kinds,
            args: &self.args,
            adts: &self.adts,
            closures: &self.closures,
            dyns: &self.dyns,
        }
    }

    pub fn from_raw_parts(
        kinds: Vec<TyKind>,
        args: Vec<GenericArgs>,
        adts: Vec<AdtDef>,
        closures: Vec<ClosureDef>,
        dyns: Vec<DynDef>,
    ) -> Self {
        let mut by_kind = HashMap::with_capacity(kinds.len());
        for (i, k) in kinds.iter().enumerate() {
            by_kind.insert(k.clone(), TyId::from_index(i));
        }
        let mut by_args = HashMap::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            by_args.insert(a.clone(), ArgsId::from_index(i));
        }
        Self {
            kinds,
            by_kind,
            args,
            by_args,
            adts,
            closures,
            dyns,
        }
    }

    // ---- producer interface -------------------------------------------------

    pub fn intern(&mut self, kind: TyKind) -> TyId {
        if let Some(id) = self.by_kind.get(&kind) {
            return *id;
        }
        let id = TyId::from_index(self.kinds.len());
        self.kinds.push(kind.clone());
        self.by_kind.insert(kind, id);
        id
    }
    pub fn intern_args(&mut self, args: GenericArgs) -> ArgsId {
        if let Some(id) = self.by_args.get(&args) {
            return *id;
        }
        let id = ArgsId::from_index(self.args.len());
        self.args.push(args.clone());
        self.by_args.insert(args, id);
        id
    }
    pub fn add_adt(&mut self, def: AdtDef) -> AdtId {
        let id = AdtId::from_index(self.adts.len());
        self.adts.push(def);
        id
    }
    /// Declarations may be recursive; the producer reserves the id first.
    pub fn set_adt(&mut self, id: AdtId, def: AdtDef) {
        self.adts[id.index()] = def;
    }
    pub fn add_closure(&mut self, def: ClosureDef) -> ClosureId {
        let id = ClosureId::from_index(self.closures.len());
        self.closures.push(def);
        id
    }
    pub fn add_dyn(&mut self, def: DynDef) -> DynId {
        let id = DynId::from_index(self.dyns.len());
        self.dyns.push(def);
        id
    }
    pub fn dyn_def(&self, id: DynId) -> &DynDef {
        &self.dyns[id.index()]
    }
    pub fn get_dyn(&self, id: DynId) -> Option<&DynDef> {
        self.dyns.get(id.index())
    }
    pub fn get_dyn_mut(&mut self, id: DynId) -> Option<&mut DynDef> {
        self.dyns.get_mut(id.index())
    }
    /// Interns `ty` with `args` substituted for declaration parameters.
    pub fn subst(&mut self, ty: TyId, args: ArgsId) -> TyId {
        let kind = self.kind(ty).clone();
        let a = self.args(args).clone();
        let kind = match kind {
            TyKind::Param(i) => return a.tys.get(i as usize).copied().unwrap_or(ty),
            TyKind::Unit | TyKind::Bool | TyKind::Never | TyKind::Int(_) | TyKind::Float(_) => {
                return ty;
            }
            TyKind::Adt { adt, args: inner } => {
                let inner = self.subst_args(inner, args);
                return self.intern(TyKind::Adt { adt, args: inner });
            }
            TyKind::Closure { def, args: inner } => {
                let inner = self.subst_args(inner, args);
                return self.intern(TyKind::Closure { def, args: inner });
            }
            other @ (TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Opaque(_)) => other,
        };
        let mut map = |t: TyId| self.subst(t, args);
        let kind = map_kind(kind, &mut map, &mut |r| subst_region(r, &a));
        self.intern(kind)
    }

    /// Interns `inner` with every component substituted by `outer`.
    pub fn subst_args(&mut self, inner: ArgsId, outer: ArgsId) -> ArgsId {
        let GenericArgs { tys, regions } = self.args(inner).clone();
        let o = self.args(outer).clone();
        let tys = tys.into_iter().map(|t| self.subst(t, outer)).collect();
        let regions = regions.into_iter().map(|r| subst_region(r, &o)).collect();
        self.intern_args(GenericArgs { tys, regions })
    }

    /// Replaces every `Region` occurrence inside `ty` with a fresh positional
    /// `Region::Param(idx)` in deterministic traversal order, appending each
    /// replaced concrete region to `regions`.
    ///
    /// Guarantees `self.subst(abstracted, GenericArgs { tys: [], regions }) == ty`.
    pub fn abstract_regions(&mut self, ty: TyId, regions: &mut Vec<Region>) -> TyId {
        let push_region = |r: Region, out: &mut Vec<Region>| -> Region {
            let idx = out.len() as u32;
            out.push(r);
            Region::Param(idx)
        };
        let kind = self.kind(ty).clone();
        let mapped = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Param(_) => return ty,
            TyKind::Adt { adt, args } => {
                let args = self.abstract_args_regions(args, regions);
                TyKind::Adt { adt, args }
            }
            TyKind::Closure { def, args } => {
                let args = self.abstract_args_regions(args, regions);
                TyKind::Closure { def, args }
            }
            TyKind::Tuple(items) => TyKind::Tuple(
                items
                    .into_iter()
                    .map(|t| self.abstract_regions(t, regions))
                    .collect(),
            ),
            TyKind::Array { element, length } => TyKind::Array {
                element: self.abstract_regions(element, regions),
                length,
            },
            TyKind::Slice(element) => TyKind::Slice(self.abstract_regions(element, regions)),
            TyKind::Ref {
                region,
                mutability,
                pointee,
            } => {
                let region = push_region(region, regions);
                let pointee = self.abstract_regions(pointee, regions);
                TyKind::Ref {
                    region,
                    mutability,
                    pointee,
                }
            }
            TyKind::ScopePtr {
                region,
                addr,
                pointee,
            } => {
                let region = push_region(region, regions);
                let pointee = self.abstract_regions(pointee, regions);
                TyKind::ScopePtr {
                    region,
                    addr,
                    pointee,
                }
            }
            TyKind::RawPtr { write, pointee } => TyKind::RawPtr {
                write,
                pointee: self.abstract_regions(pointee, regions),
            },
            TyKind::ErrorUnion { ok, err } => TyKind::ErrorUnion {
                ok: self.abstract_regions(ok, regions),
                err: self.abstract_regions(err, regions),
            },
            TyKind::FnPtr { params, result } => TyKind::FnPtr {
                params: params
                    .into_iter()
                    .map(|p| self.abstract_regions(p, regions))
                    .collect(),
                result: self.abstract_regions(result, regions),
            },
            TyKind::Dyn { def, regions: regs } => TyKind::Dyn {
                def,
                regions: regs.into_iter().map(|r| push_region(r, regions)).collect(),
            },
            TyKind::BoxDyn {
                def,
                regions: regs,
                context,
            } => {
                let regs = regs.into_iter().map(|r| push_region(r, regions)).collect();
                let context = context.map(|c| self.abstract_regions(c, regions));
                TyKind::BoxDyn {
                    def,
                    regions: regs,
                    context,
                }
            }
            TyKind::Opaque(opaque) => TyKind::Opaque(match opaque {
                OpaqueTy::ForeignHandle => OpaqueTy::ForeignHandle,
                OpaqueTy::CWideString => OpaqueTy::CWideString,
                OpaqueTy::CVoid => OpaqueTy::CVoid,
                OpaqueTy::SyncCell(k) => OpaqueTy::SyncCell(k),
                OpaqueTy::ScopeArena { addr } => OpaqueTy::ScopeArena { addr },
                OpaqueTy::AsyncTaskGroup => OpaqueTy::AsyncTaskGroup,
                OpaqueTy::SerialExec => OpaqueTy::SerialExec,
                OpaqueTy::Pool { element } => OpaqueTy::Pool {
                    element: self.abstract_regions(element, regions),
                },
                OpaqueTy::Vec { element } => OpaqueTy::Vec {
                    element: self.abstract_regions(element, regions),
                },
                OpaqueTy::VecIntoIter { element } => OpaqueTy::VecIntoIter {
                    element: self.abstract_regions(element, regions),
                },
                OpaqueTy::Cell { inner } => OpaqueTy::Cell {
                    inner: self.abstract_regions(inner, regions),
                },
                OpaqueTy::Mutex { payload } => OpaqueTy::Mutex {
                    payload: self.abstract_regions(payload, regions),
                },
                OpaqueTy::PoolKey { region } => OpaqueTy::PoolKey {
                    region: push_region(region, regions),
                },
                OpaqueTy::AsyncTaskScope { region } => OpaqueTy::AsyncTaskScope {
                    region: push_region(region, regions),
                },
                OpaqueTy::AsyncTask { region, result } => {
                    let region = push_region(region, regions);
                    let result = self.abstract_regions(result, regions);
                    OpaqueTy::AsyncTask { region, result }
                }
                OpaqueTy::AsyncTaskReservation { region, result } => {
                    let region = push_region(region, regions);
                    let result = self.abstract_regions(result, regions);
                    OpaqueTy::AsyncTaskReservation { region, result }
                }
                OpaqueTy::MutexGuard { payload, region } => {
                    let payload = self.abstract_regions(payload, regions);
                    let region = push_region(region, regions);
                    OpaqueTy::MutexGuard { payload, region }
                }
                OpaqueTy::ForeignCallback { params, result } => OpaqueTy::ForeignCallback {
                    params: params
                        .into_iter()
                        .map(|p| self.abstract_regions(p, regions))
                        .collect(),
                    result: self.abstract_regions(result, regions),
                },
            }),
        };
        self.intern(mapped)
    }

    fn abstract_args_regions(&mut self, args: ArgsId, out: &mut Vec<Region>) -> ArgsId {
        let GenericArgs { tys, regions } = self.args(args).clone();
        let tys = tys
            .into_iter()
            .map(|t| self.abstract_regions(t, out))
            .collect();
        let regions = regions
            .into_iter()
            .map(|r| {
                let idx = out.len() as u32;
                out.push(r);
                Region::Param(idx)
            })
            .collect();
        self.intern_args(GenericArgs { tys, regions })
    }

    // ---- consumer interface -------------------------------------------------

    pub fn kind(&self, ty: TyId) -> &TyKind {
        &self.kinds[ty.index()]
    }
    pub fn get(&self, ty: TyId) -> Option<&TyKind> {
        self.kinds.get(ty.index())
    }
    pub fn lookup(&self, kind: &TyKind) -> Option<TyId> {
        self.by_kind.get(kind).copied()
    }
    pub fn args(&self, args: ArgsId) -> &GenericArgs {
        &self.args[args.index()]
    }
    pub fn get_args(&self, args: ArgsId) -> Option<&GenericArgs> {
        self.args.get(args.index())
    }
    pub fn adt(&self, adt: AdtId) -> &AdtDef {
        &self.adts[adt.index()]
    }
    pub fn get_adt(&self, adt: AdtId) -> Option<&AdtDef> {
        self.adts.get(adt.index())
    }
    pub fn adt_count(&self) -> usize {
        self.adts.len()
    }
    /// The declaration kind of a nominal type; `None` for every structural type.
    pub fn adt_kind(&self, ty: TyId) -> Option<AdtKind> {
        let TyKind::Adt { adt, .. } = self.get(ty)? else {
            return None;
        };
        self.get_adt(*adt).map(|d| d.kind)
    }
    pub fn closure(&self, def: ClosureId) -> Option<&ClosureDef> {
        self.closures.get(def.index())
    }
    pub fn len(&self) -> usize {
        self.kinds.len()
    }
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Substitution without interning. `None` means the candidate did not
    /// intern a type it uses, which consumers reject.
    pub fn subst_lookup(&self, ty: TyId, args: ArgsId) -> Option<TyId> {
        let a = self.get_args(args)?;
        let kind = match self.get(ty)?.clone() {
            TyKind::Param(i) => return a.tys.get(i as usize).copied(),
            TyKind::Unit | TyKind::Bool | TyKind::Never | TyKind::Int(_) | TyKind::Float(_) => {
                return Some(ty);
            }
            TyKind::Adt { adt, args: inner } => {
                let inner = self.subst_args_lookup(inner, args)?;
                return self.lookup(&TyKind::Adt { adt, args: inner });
            }
            TyKind::Closure { def, args: inner } => {
                let inner = self.subst_args_lookup(inner, args)?;
                return self.lookup(&TyKind::Closure { def, args: inner });
            }
            other @ (TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Opaque(_)) => other,
        };
        let mut failed = false;
        let mut map = |t: TyId| match self.subst_lookup(t, args) {
            Some(t) => t,
            None => {
                failed = true;
                t
            }
        };
        let kind = map_kind(kind, &mut map, &mut |r| subst_region(r, a));
        if failed { None } else { self.lookup(&kind) }
    }

    pub fn subst_args_lookup(&self, inner: ArgsId, outer: ArgsId) -> Option<ArgsId> {
        let i = self.get_args(inner)?;
        let o = self.get_args(outer)?;
        let mut tys = Vec::with_capacity(i.tys.len());
        for t in &i.tys {
            tys.push(self.subst_lookup(*t, outer)?);
        }
        let regions = i.regions.iter().map(|r| subst_region(*r, o)).collect();
        self.by_args.get(&GenericArgs { tys, regions }).copied()
    }

    /// Declared type of `field` of `variant` instantiated at `args`.
    pub fn field_ty(
        &self,
        adt: AdtId,
        variant: VariantIdx,
        field: FieldIdx,
        args: ArgsId,
    ) -> Option<TyId> {
        let declared = self.get_adt(adt)?.field(variant, field)?.ty;
        self.subst_lookup(declared, args)
    }

    /// True if `adt` is the built-in `Option<T>` enum (`None` / `Some(T)`).
    pub fn is_option_adt(&self, adt: AdtId) -> bool {
        self.get_adt(adt)
            .is_some_and(|d| d.kind == AdtKind::Enum && d.name == "Option" && d.variants.len() == 2)
    }

    /// Structural ownership class. Unknown or malformed types are `NotValue`
    /// so that every consumer treats them as unusable.
    pub fn class(&self, ty: TyId, env: &ParamEnv) -> ValueClass {
        self.class_depth(ty, env, 0)
    }

    fn class_depth(&self, ty: TyId, env: &ParamEnv, depth: u32) -> ValueClass {
        const LIMIT: u32 = 128;
        if depth > LIMIT {
            return ValueClass::NotValue;
        }
        let Some(kind) = self.get(ty) else {
            return ValueClass::NotValue;
        };
        let all = |tys: &mut dyn Iterator<Item = TyId>| -> ValueClass {
            let mut class = ValueClass::Copy;
            for t in tys {
                match self.class_depth(t, env, depth + 1) {
                    ValueClass::Copy => {}
                    ValueClass::Affine => class = ValueClass::Affine,
                    ValueClass::NotValue => return ValueClass::NotValue,
                }
            }
            class
        };
        match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. } => ValueClass::Copy,
            TyKind::Ref {
                mutability: Mutability::Shared,
                ..
            } => ValueClass::Copy,
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                ..
            } => ValueClass::Affine,
            TyKind::BoxDyn { .. } => ValueClass::Affine,
            TyKind::Slice(_) | TyKind::Dyn { .. } => ValueClass::NotValue,
            TyKind::Param(i) => {
                if env.copy_params.get(*i as usize).copied().unwrap_or(false) {
                    ValueClass::Copy
                } else {
                    ValueClass::Affine
                }
            }
            TyKind::Tuple(items) => all(&mut items.iter().copied()),
            TyKind::Array { element, .. } => all(&mut std::iter::once(*element)),
            TyKind::ErrorUnion { ok, err } => all(&mut [*ok, *err].into_iter()),
            TyKind::Adt { adt, args } => {
                let Some(def) = self.get_adt(*adt) else {
                    return ValueClass::NotValue;
                };
                match def.kind {
                    AdtKind::Record | AdtKind::Enum => {
                        if def.user_drop || def.is_linear || def.scope_addr.is_some() {
                            return ValueClass::Affine;
                        }
                        let mut fields = Vec::new();
                        for variant in &def.variants {
                            for field in &variant.fields {
                                match self.subst_lookup(field.ty, *args) {
                                    Some(t) => fields.push(t),
                                    None => return ValueClass::NotValue,
                                }
                            }
                        }
                        all(&mut fields.into_iter())
                    }
                }
            }
            TyKind::Closure { def, args } => {
                let Some(closure) = self.closure(*def) else {
                    return ValueClass::NotValue;
                };
                let mut captures = Vec::new();
                for c in &closure.captures {
                    match self.subst_lookup(*c, *args) {
                        Some(t) => captures.push(t),
                        None => return ValueClass::NotValue,
                    }
                }
                match (closure.kind, all(&mut captures.into_iter())) {
                    (_, ValueClass::NotValue) => ValueClass::NotValue,
                    (ClosureKind::FnOnce, _) => ValueClass::Affine,
                    (ClosureKind::Fn | ClosureKind::FnMut, class) => class,
                }
            }
            TyKind::Opaque(opaque) => match opaque {
                OpaqueTy::ForeignHandle
                | OpaqueTy::CWideString
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::PoolKey { .. } => ValueClass::Copy,
                OpaqueTy::Mutex { .. }
                | OpaqueTy::MutexGuard { .. }
                | OpaqueTy::SyncCell(_)
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::Pool { .. }
                | OpaqueTy::Vec { .. }
                | OpaqueTy::VecIntoIter { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTask { .. }
                | OpaqueTy::AsyncTaskGroup
                | OpaqueTy::AsyncTaskReservation { .. }
                | OpaqueTy::SerialExec => ValueClass::Affine,
                OpaqueTy::Cell { inner } => self.class_depth(*inner, env, depth + 1),
                OpaqueTy::CVoid => ValueClass::NotValue,
            },
        }
    }

    /// Whether ending the lifetime of an initialized value of `ty` carries a
    /// cleanup obligation (as opposed to merely forgetting bits).
    ///
    /// Compositional over structural types and closures: an exclusive address
    /// `&mut T` is affine (cannot be duplicated) but carries no cleanup
    /// obligation, so a tuple, enum, error union or closure whose only affine
    /// fields are `&mut` borrows likewise carries no cleanup obligation.
    pub fn needs_cleanup(&self, ty: TyId, env: &ParamEnv) -> bool {
        let mut visiting = Vec::new();
        self.needs_cleanup_in(ty, env, &mut visiting)
    }

    fn needs_cleanup_in(&self, ty: TyId, env: &ParamEnv, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return true;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Ref { .. } => false,
            TyKind::BoxDyn { .. } | TyKind::Slice(_) | TyKind::Dyn { .. } => true,
            TyKind::Tuple(items) => items
                .iter()
                .any(|t| self.needs_cleanup_in(*t, env, visiting)),
            TyKind::Array { element, .. } => self.needs_cleanup_in(*element, env, visiting),
            TyKind::ErrorUnion { ok, err } => {
                self.needs_cleanup_in(*ok, env, visiting)
                    || self.needs_cleanup_in(*err, env, visiting)
            }
            TyKind::Closure { def, args } => match self.closure(*def) {
                None => true,
                Some(c) => c
                    .captures
                    .iter()
                    .any(|cap| match self.subst_lookup(*cap, *args) {
                        Some(t) => self.needs_cleanup_in(t, env, visiting),
                        None => true,
                    }),
            },
            TyKind::Adt { adt, args } => match self.get_adt(*adt) {
                None => true,
                Some(def) => match def.kind {
                    AdtKind::Record | AdtKind::Enum => {
                        def.user_drop
                            || def.is_linear
                            || def.scope_addr.is_some()
                            || def.variants.iter().enumerate().any(|(v, variant)| {
                                (0..variant.fields.len()).any(|f| {
                                    match self.field_ty(
                                        *adt,
                                        VariantIdx::from_index(v),
                                        FieldIdx::from_index(f),
                                        *args,
                                    ) {
                                        Some(t) => self.needs_cleanup_in(t, env, visiting),
                                        None => true,
                                    }
                                })
                            })
                    }
                },
            },
            TyKind::Opaque(OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. }) => false,
            TyKind::Opaque(OpaqueTy::Cell { inner }) => {
                self.needs_cleanup_in(*inner, env, visiting)
            }
            TyKind::Opaque(
                OpaqueTy::ScopeArena { .. }
                | OpaqueTy::Pool { .. }
                | OpaqueTy::Vec { .. }
                | OpaqueTy::VecIntoIter { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTask { .. }
                | OpaqueTy::AsyncTaskGroup
                | OpaqueTy::AsyncTaskReservation { .. }
                | OpaqueTy::SerialExec,
            ) => true,
            TyKind::Param(_) | TyKind::Opaque(_) => self.class(ty, env) != ValueClass::Copy,
        };
        visiting.pop();
        result
    }

    /// True if `ty` is a linear type (`impl Linear` or structurally contains a linear value; `spec/scope.md §5.1`).
    pub fn is_linear(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.is_linear_in(ty, &mut visiting)
    }

    fn is_linear_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return false;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Ref { .. }
            | TyKind::Slice(_)
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_) => false,
            TyKind::Tuple(items) => items.iter().any(|t| self.is_linear_in(*t, visiting)),
            TyKind::Array { element, .. } => self.is_linear_in(*element, visiting),
            TyKind::ErrorUnion { ok, err } => {
                self.is_linear_in(*ok, visiting) || self.is_linear_in(*err, visiting)
            }
            TyKind::Closure { def, args } => self.closure(*def).is_some_and(|c| {
                c.captures.iter().any(|cap| {
                    self.subst_lookup(*cap, *args)
                        .is_some_and(|t| self.is_linear_in(t, visiting))
                })
            }),
            TyKind::Adt { adt, args } => self.get_adt(*adt).is_some_and(|def| {
                def.is_linear
                    || def.variants.iter().enumerate().any(|(v, variant)| {
                        (0..variant.fields.len()).any(|f| {
                            self.field_ty(
                                *adt,
                                VariantIdx::from_index(v),
                                FieldIdx::from_index(f),
                                *args,
                            )
                            .is_some_and(|t| self.is_linear_in(t, visiting))
                        })
                    })
            }),
            TyKind::Opaque(o) => match o {
                OpaqueTy::Cell { inner } => self.is_linear_in(*inner, visiting),
                OpaqueTy::Pool { element }
                | OpaqueTy::Vec { element }
                | OpaqueTy::VecIntoIter { element } => self.is_linear_in(*element, visiting),
                OpaqueTy::Mutex { payload } => self.is_linear_in(*payload, visiting),
                OpaqueTy::MutexGuard { .. }
                | OpaqueTy::ForeignHandle
                | OpaqueTy::CWideString
                | OpaqueTy::CVoid
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::SyncCell(_)
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::PoolKey { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTask { .. }
                | OpaqueTy::AsyncTaskGroup
                | OpaqueTy::AsyncTaskReservation { .. }
                | OpaqueTy::SerialExec => false,
            },
        };
        visiting.pop();
        result
    }

    /// True if `ty` satisfies `Send` (safe to transfer ownership across threads; `spec/scope.md §5, §9`).
    pub fn is_send(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.is_send_in(ty, &mut visiting)
    }

    fn is_send_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return true;
        }
        let Some(kind) = self.get(ty) else {
            return false;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. } => true,
            TyKind::RawPtr { .. } => false,
            TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            } => self.is_share_in(*pointee, visiting),
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee,
                ..
            } => self.is_send_in(*pointee, visiting),
            TyKind::Slice(inner) | TyKind::Array { element: inner, .. } => {
                self.is_send_in(*inner, visiting)
            }
            TyKind::Tuple(items) => items.iter().all(|t| self.is_send_in(*t, visiting)),
            TyKind::ErrorUnion { ok, err } => {
                self.is_send_in(*ok, visiting) && self.is_send_in(*err, visiting)
            }
            TyKind::Closure { def, args } => self.closure(*def).is_some_and(|c| {
                c.captures.iter().all(|cap| {
                    self.subst_lookup(*cap, *args)
                        .is_some_and(|t| self.is_send_in(t, visiting))
                })
            }),
            TyKind::Adt { adt, args } => self.get_adt(*adt).is_some_and(|def| {
                !def.not_send
                    && def.variants.iter().enumerate().all(|(v, variant)| {
                        (0..variant.fields.len()).all(|f| {
                            self.field_ty(
                                *adt,
                                VariantIdx::from_index(v),
                                FieldIdx::from_index(f),
                                *args,
                            )
                            .is_some_and(|t| self.is_send_in(t, visiting))
                        })
                    })
            }),
            TyKind::Opaque(o) => match o {
                OpaqueTy::Cell { inner } => self.is_send_in(*inner, visiting),
                OpaqueTy::Pool { element }
                | OpaqueTy::Vec { element }
                | OpaqueTy::VecIntoIter { element } => self.is_send_in(*element, visiting),
                OpaqueTy::Mutex { payload } => self.is_send_in(*payload, visiting),
                OpaqueTy::AsyncTask { result, .. } => self.is_send_in(*result, visiting),
                OpaqueTy::MutexGuard { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTaskReservation { .. }
                | OpaqueTy::SerialExec
                | OpaqueTy::ForeignHandle => false,
                OpaqueTy::CWideString
                | OpaqueTy::CVoid
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::SyncCell(_)
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::PoolKey { .. }
                | OpaqueTy::AsyncTaskGroup => true,
            },
            TyKind::Dyn { .. } | TyKind::BoxDyn { .. } | TyKind::Param(_) => true,
        };
        visiting.pop();
        result
    }

    /// True if `ty` satisfies `Share` (safe to share `&T` across threads; `spec/scope.md §5, §9`).
    pub fn is_share(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.is_share_in(ty, &mut visiting)
    }

    fn is_share_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return true;
        }
        let Some(kind) = self.get(ty) else {
            return false;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. } => true,
            TyKind::RawPtr { .. } => false,
            TyKind::Ref { pointee, .. } => self.is_share_in(*pointee, visiting),
            TyKind::Slice(inner) | TyKind::Array { element: inner, .. } => {
                self.is_share_in(*inner, visiting)
            }
            TyKind::Tuple(items) => items.iter().all(|t| self.is_share_in(*t, visiting)),
            TyKind::ErrorUnion { ok, err } => {
                self.is_share_in(*ok, visiting) && self.is_share_in(*err, visiting)
            }
            TyKind::Closure { def, args } => self.closure(*def).is_some_and(|c| {
                c.captures.iter().all(|cap| {
                    self.subst_lookup(*cap, *args)
                        .is_some_and(|t| self.is_share_in(t, visiting))
                })
            }),
            TyKind::Adt { adt, args } => self.get_adt(*adt).is_some_and(|def| {
                !def.not_share
                    && !(def.not_send && self.class(ty, &ParamEnv::default()) == ValueClass::Copy)
                    && def.variants.iter().enumerate().all(|(v, variant)| {
                        (0..variant.fields.len()).all(|f| {
                            self.field_ty(
                                *adt,
                                VariantIdx::from_index(v),
                                FieldIdx::from_index(f),
                                *args,
                            )
                            .is_some_and(|t| self.is_share_in(t, visiting))
                        })
                    })
            }),
            TyKind::Opaque(o) => match o {
                OpaqueTy::Cell { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTask { .. }
                | OpaqueTy::AsyncTaskReservation { .. }
                | OpaqueTy::SerialExec
                | OpaqueTy::ForeignHandle => false,
                OpaqueTy::Pool { element }
                | OpaqueTy::Vec { element }
                | OpaqueTy::VecIntoIter { element } => self.is_share_in(*element, visiting),
                OpaqueTy::Mutex { payload } => self.is_send_in(*payload, visiting),
                OpaqueTy::MutexGuard { payload, .. } => self.is_share_in(*payload, visiting),
                OpaqueTy::CWideString
                | OpaqueTy::CVoid
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::SyncCell(_)
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::PoolKey { .. }
                | OpaqueTy::AsyncTaskGroup => true,
            },
            TyKind::Dyn { .. } | TyKind::BoxDyn { .. } | TyKind::Param(_) => true,
        };
        visiting.pop();
        result
    }

    /// Whether a value of `ty` may contain an address or descriptor, i.e.
    /// may keep a loan alive. Unknown structure (parameters, opaque and
    /// erased types, uninterned substitutions) answers `true`.
    pub fn holds_address(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.holds_address_in(ty, &mut visiting)
    }

    fn holds_address_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            // A recursive occurrence adds nothing beyond its other fields.
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return true;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. } => false,
            TyKind::BoxDyn { context, .. } => {
                context.is_some_and(|c| self.holds_address_in(c, visiting))
            }
            TyKind::Ref { .. } | TyKind::ScopePtr { .. } => true,
            TyKind::Opaque(
                OpaqueTy::PoolKey { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTask { .. }
                | OpaqueTy::AsyncTaskReservation { .. },
            ) => true,
            TyKind::Opaque(o) => match opaque_contents(o) {
                Some(parts) => parts.iter().any(|t| self.holds_address_in(*t, visiting)),
                None => true,
            },
            TyKind::Closure { def, args } => match self.closure(*def) {
                None => true,
                Some(c) => c
                    .captures
                    .iter()
                    .any(|cap| match self.subst_lookup(*cap, *args) {
                        Some(t) => self.holds_address_in(t, visiting),
                        None => true,
                    }),
            },
            TyKind::Dyn { .. } | TyKind::Param(_) => true,
            TyKind::Tuple(items) => items.iter().any(|t| self.holds_address_in(*t, visiting)),
            TyKind::Array { element, .. } | TyKind::Slice(element) => {
                self.holds_address_in(*element, visiting)
            }
            TyKind::ErrorUnion { ok, err } => {
                self.holds_address_in(*ok, visiting) || self.holds_address_in(*err, visiting)
            }
            TyKind::Adt { adt, args } => match self.get_adt(*adt) {
                None => true,
                Some(def) => def.variants.iter().enumerate().any(|(v, variant)| {
                    (0..variant.fields.len()).any(|f| {
                        match self.field_ty(
                            *adt,
                            VariantIdx::from_index(v),
                            FieldIdx::from_index(f),
                            *args,
                        ) {
                            Some(t) => self.holds_address_in(t, visiting),
                            None => true,
                        }
                    })
                }),
            },
        };
        visiting.pop();
        result
    }

    /// Whether a value of `ty` grants write access to storage that may hold
    /// addresses (so a callee receiving it can store a loan there).
    /// Unknown structure answers `true`.
    pub fn may_store_address(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.may_store_address_in(ty, &mut visiting)
    }

    fn may_store_address_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return true;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. } => false,
            TyKind::BoxDyn { context, .. } => {
                context.is_some_and(|c| self.may_store_address_in(c, visiting))
            }
            TyKind::Opaque(
                OpaqueTy::Cell { inner: t }
                | OpaqueTy::Mutex { payload: t }
                | OpaqueTy::MutexGuard { payload: t, .. },
            ) => self.holds_address(*t) || self.may_store_address_in(*t, visiting),
            TyKind::Opaque(o) => match opaque_contents(o) {
                Some(parts) => parts
                    .iter()
                    .any(|t| self.may_store_address_in(*t, visiting)),
                None => true,
            },
            TyKind::Closure { def, args } => match self.closure(*def) {
                None => true,
                Some(c) => c
                    .captures
                    .iter()
                    .any(|cap| match self.subst_lookup(*cap, *args) {
                        Some(t) => self.may_store_address_in(t, visiting),
                        None => true,
                    }),
            },
            TyKind::Dyn { .. } | TyKind::Param(_) => true,
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee,
                ..
            }
            | TyKind::ScopePtr { pointee, .. } => {
                self.holds_address(*pointee) || self.may_store_address_in(*pointee, visiting)
            }
            TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            } => self.may_store_address_in(*pointee, visiting),
            TyKind::Tuple(items) => items
                .iter()
                .any(|t| self.may_store_address_in(*t, visiting)),
            TyKind::Array { element, .. } | TyKind::Slice(element) => {
                self.may_store_address_in(*element, visiting)
            }
            TyKind::ErrorUnion { ok, err } => {
                self.may_store_address_in(*ok, visiting)
                    || self.may_store_address_in(*err, visiting)
            }
            TyKind::Adt { adt, args } => match self.get_adt(*adt) {
                None => true,
                Some(def) => def.variants.iter().enumerate().any(|(v, variant)| {
                    (0..variant.fields.len()).any(|f| {
                        match self.field_ty(
                            *adt,
                            VariantIdx::from_index(v),
                            FieldIdx::from_index(f),
                            *args,
                        ) {
                            Some(t) => self.may_store_address_in(t, visiting),
                            None => true,
                        }
                    })
                }),
            },
        };
        visiting.pop();
        result
    }

    /// True if values of `ty` contain an exclusive reference (`T~`), granting
    /// write/mutation permission to an external target. Used by `BoxDynCreate`
    /// to reject erasing an exclusive provider into a shared-only `Context`.
    pub fn holds_exclusive_ref(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.holds_exclusive_ref_in(ty, &mut visiting)
    }

    fn holds_exclusive_ref_in(&self, ty: TyId, visiting: &mut Vec<TyId>) -> bool {
        if visiting.contains(&ty) {
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return true;
        };
        visiting.push(ty);
        let result = match kind {
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. } => false,
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                ..
            } => true,
            TyKind::Ref {
                mutability: Mutability::Shared,
                pointee,
                ..
            } => self.holds_exclusive_ref_in(*pointee, visiting),
            TyKind::BoxDyn { context, .. } => {
                context.is_some_and(|c| self.holds_exclusive_ref_in(c, visiting))
            }
            TyKind::Opaque(o) => match opaque_contents(o) {
                Some(parts) => parts
                    .iter()
                    .any(|t| self.holds_exclusive_ref_in(*t, visiting)),
                None => true,
            },
            TyKind::Closure { def, args } => match self.closure(*def) {
                None => true,
                Some(c) => c
                    .captures
                    .iter()
                    .any(|cap| match self.subst_lookup(*cap, *args) {
                        Some(t) => self.holds_exclusive_ref_in(t, visiting),
                        None => true,
                    }),
            },
            TyKind::Dyn { .. } | TyKind::Param(_) => true,
            TyKind::Tuple(items) => items
                .iter()
                .any(|t| self.holds_exclusive_ref_in(*t, visiting)),
            TyKind::Array { element, .. } | TyKind::Slice(element) => {
                self.holds_exclusive_ref_in(*element, visiting)
            }
            TyKind::ErrorUnion { ok, err } => {
                self.holds_exclusive_ref_in(*ok, visiting)
                    || self.holds_exclusive_ref_in(*err, visiting)
            }
            TyKind::Adt { adt, args } => match self.get_adt(*adt) {
                None => true,
                Some(def) => def.variants.iter().enumerate().any(|(v, variant)| {
                    (0..variant.fields.len()).any(|f| {
                        match self.field_ty(*adt, VariantIdx(v as u32), FieldIdx(f as u32), *args) {
                            Some(ft) => self.holds_exclusive_ref_in(ft, visiting),
                            None => true,
                        }
                    })
                }),
            },
        };
        visiting.pop();
        result
    }

    /// Every distinct `Region::Param(r)` occurring in `ty`.
    pub fn regions_in(&self, ty: TyId) -> Vec<u32> {
        let mut out = Vec::new();
        let mut visiting = Vec::new();
        self.collect_regions_in(ty, &mut out, &mut visiting);
        out
    }

    fn collect_regions_in(&self, ty: TyId, out: &mut Vec<u32>, visiting: &mut Vec<TyId>) {
        if visiting.contains(&ty) {
            return;
        }
        let Some(kind) = self.get(ty) else {
            return;
        };
        visiting.push(ty);
        match kind {
            TyKind::Ref {
                region: Region::Param(r),
                pointee,
                ..
            }
            | TyKind::ScopePtr {
                region: Region::Param(r),
                pointee,
                ..
            } => {
                if !out.contains(r) {
                    out.push(*r);
                }
                self.collect_regions_in(*pointee, out, visiting);
            }
            TyKind::Ref { pointee, .. }
            | TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. }
            | TyKind::Array {
                element: pointee, ..
            }
            | TyKind::Slice(pointee) => self.collect_regions_in(*pointee, out, visiting),
            TyKind::Tuple(items) => {
                for t in items {
                    self.collect_regions_in(*t, out, visiting);
                }
            }
            TyKind::ErrorUnion { ok, err } => {
                self.collect_regions_in(*ok, out, visiting);
                self.collect_regions_in(*err, out, visiting);
            }
            TyKind::Adt { args, .. } => {
                if let Some(a) = self.get_args(*args) {
                    for r in &a.regions {
                        if let Region::Param(idx) = r
                            && !out.contains(idx)
                        {
                            out.push(*idx);
                        }
                    }
                    for t in &a.tys {
                        self.collect_regions_in(*t, out, visiting);
                    }
                }
            }
            TyKind::FnPtr { params, result } => {
                for p in params {
                    self.collect_regions_in(*p, out, visiting);
                }
                self.collect_regions_in(*result, out, visiting);
            }
            TyKind::Closure { def, args } => {
                if let Some(c) = self.closure(*def) {
                    for cap in &c.captures {
                        if let Some(t) = self.subst_lookup(*cap, *args) {
                            self.collect_regions_in(t, out, visiting);
                        }
                    }
                }
            }
            TyKind::Opaque(o) => {
                if let OpaqueTy::MutexGuard {
                    region: Region::Param(r),
                    ..
                }
                | OpaqueTy::PoolKey {
                    region: Region::Param(r),
                } = o
                    && !out.contains(r)
                {
                    out.push(*r);
                }
                if let Some(parts) = opaque_contents(o) {
                    for p in parts {
                        self.collect_regions_in(p, out, visiting);
                    }
                }
            }
            TyKind::Dyn { regions, .. } => {
                for r in regions {
                    if let Region::Param(idx) = r
                        && !out.contains(idx)
                    {
                        out.push(*idx);
                    }
                }
            }
            TyKind::BoxDyn {
                regions, context, ..
            } => {
                for r in regions {
                    if let Region::Param(idx) = r
                        && !out.contains(idx)
                    {
                        out.push(*idx);
                    }
                }
                if let Some(c) = context {
                    self.collect_regions_in(*c, out, visiting);
                }
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Param(_) => {}
        }
        visiting.pop();
    }

    /// True if `ty` contains any reference or guard carrying `Region::Static`
    /// (unannotated / invocation-scoped lifetime rather than an explicit
    /// `Region::Param`).
    pub fn has_unannotated_ref(&self, ty: TyId) -> bool {
        let mut visiting = Vec::new();
        self.walk_has_unannotated_ref(ty, None, None, &mut visiting)
    }

    /// True if a `DynSlotSig::result` returns references exclusively bound to
    /// explicit trait lifetime parameters (`Region::Param`), never to `&self`
    /// (`Region::Static`).
    pub fn dyn_slot_has_fixed_regions(&self, result: TyId) -> bool {
        !self.regions_in(result).is_empty() && !self.has_unannotated_ref(result)
    }

    fn walk_has_unannotated_ref(
        &self,
        ty: TyId,
        type_env: Option<&[TyId]>,
        region_env: Option<&[Region]>,
        visiting: &mut Vec<TyId>,
    ) -> bool {
        if visiting.contains(&ty) {
            return false;
        }
        let Some(kind) = self.get(ty) else {
            return true;
        };
        let resolve_region = |r: Region| -> Region {
            match (r, region_env) {
                (Region::Param(i), Some(env)) => {
                    env.get(i as usize).copied().unwrap_or(Region::Static)
                }
                _ => r,
            }
        };
        visiting.push(ty);
        let found = match kind {
            TyKind::Ref {
                region, pointee, ..
            } => {
                resolve_region(*region) == Region::Static
                    || self.walk_has_unannotated_ref(*pointee, type_env, region_env, visiting)
            }
            TyKind::ScopePtr { pointee, .. }
            | TyKind::RawPtr { pointee, .. }
            | TyKind::Array {
                element: pointee, ..
            }
            | TyKind::Slice(pointee) => {
                self.walk_has_unannotated_ref(*pointee, type_env, region_env, visiting)
            }
            TyKind::Tuple(items) => items
                .iter()
                .any(|t| self.walk_has_unannotated_ref(*t, type_env, region_env, visiting)),
            TyKind::ErrorUnion { ok, err } => {
                self.walk_has_unannotated_ref(*ok, type_env, region_env, visiting)
                    || self.walk_has_unannotated_ref(*err, type_env, region_env, visiting)
            }
            TyKind::Adt { adt, args } => {
                let Some(def) = self.get_adt(*adt) else {
                    visiting.pop();
                    return true;
                };
                let Some(a) = self.get_args(*args) else {
                    visiting.pop();
                    return true;
                };
                let child_regions: Vec<Region> =
                    a.regions.iter().map(|r| resolve_region(*r)).collect();
                let child_tys: Vec<TyId> = a
                    .tys
                    .iter()
                    .map(|t| match (self.get(*t), type_env) {
                        (Some(TyKind::Param(i)), Some(tenv)) => {
                            tenv.get(*i as usize).copied().unwrap_or(*t)
                        }
                        _ => *t,
                    })
                    .collect();
                def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        self.walk_has_unannotated_ref(
                            f.ty,
                            Some(&child_tys),
                            Some(&child_regions),
                            visiting,
                        )
                    })
                })
            }
            TyKind::Closure { def, args } => {
                let Some(c) = self.closure(*def) else {
                    visiting.pop();
                    return true;
                };
                let Some(a) = self.get_args(*args) else {
                    visiting.pop();
                    return true;
                };
                let child_regions: Vec<Region> =
                    a.regions.iter().map(|r| resolve_region(*r)).collect();
                c.captures.iter().any(|cap| {
                    self.walk_has_unannotated_ref(
                        *cap,
                        Some(&a.tys),
                        Some(&child_regions),
                        visiting,
                    )
                })
            }
            TyKind::Opaque(o) => {
                let guard_static = matches!(
                    o,
                    OpaqueTy::MutexGuard { region, .. } if resolve_region(*region) == Region::Static
                );
                guard_static
                    || opaque_contents(o).is_some_and(|parts| {
                        parts.iter().any(|p| {
                            self.walk_has_unannotated_ref(*p, type_env, region_env, visiting)
                        })
                    })
            }
            TyKind::Dyn { regions, .. } => {
                regions.iter().any(|r| resolve_region(*r) == Region::Static)
            }
            TyKind::BoxDyn {
                regions, context, ..
            } => {
                regions.iter().any(|r| resolve_region(*r) == Region::Static)
                    || context.is_some_and(|c| {
                        self.walk_has_unannotated_ref(c, type_env, region_env, visiting)
                    })
            }
            TyKind::Param(i) => type_env
                .and_then(|env| env.get(*i as usize).copied())
                .is_some_and(|t| self.walk_has_unannotated_ref(t, None, region_env, visiting)),
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::FnPtr { .. } => false,
        };
        visiting.pop();
        found
    }

    /// Structural type equality modulo `Region` annotations on references and guards.
    pub fn same_erased_region(&self, a: TyId, b: TyId) -> bool {
        if a == b {
            return true;
        }
        let (Some(ka), Some(kb)) = (self.get(a), self.get(b)) else {
            return false;
        };
        match (ka, kb) {
            (
                TyKind::Ref {
                    mutability: ma,
                    pointee: pa,
                    ..
                },
                TyKind::Ref {
                    mutability: mb,
                    pointee: pb,
                    ..
                },
            ) => ma == mb && self.same_erased_region(*pa, *pb),
            (
                TyKind::ScopePtr {
                    addr: aa,
                    pointee: pa,
                    ..
                },
                TyKind::ScopePtr {
                    addr: ab,
                    pointee: pb,
                    ..
                },
            ) => aa == ab && self.same_erased_region(*pa, *pb),
            (
                TyKind::RawPtr {
                    write: wa,
                    pointee: pa,
                },
                TyKind::RawPtr {
                    write: wb,
                    pointee: pb,
                },
            ) => wa == wb && self.same_erased_region(*pa, *pb),
            (
                TyKind::Adt {
                    adt: aa,
                    args: args_a,
                },
                TyKind::Adt {
                    adt: ab,
                    args: args_b,
                },
            ) => {
                if aa != ab {
                    return false;
                }
                let (Some(ga), Some(gb)) = (self.get_args(*args_a), self.get_args(*args_b)) else {
                    return false;
                };
                ga.tys.len() == gb.tys.len()
                    && ga
                        .tys
                        .iter()
                        .zip(&gb.tys)
                        .all(|(x, y)| self.same_erased_region(*x, *y))
            }
            (TyKind::Tuple(xs), TyKind::Tuple(ys)) => {
                xs.len() == ys.len()
                    && xs
                        .iter()
                        .zip(ys)
                        .all(|(x, y)| self.same_erased_region(*x, *y))
            }
            (
                TyKind::Array {
                    element: ea,
                    length: la,
                },
                TyKind::Array {
                    element: eb,
                    length: lb,
                },
            ) => la == lb && self.same_erased_region(*ea, *eb),
            (TyKind::Slice(ea), TyKind::Slice(eb)) => self.same_erased_region(*ea, *eb),
            (TyKind::ErrorUnion { ok: oa, err: ea }, TyKind::ErrorUnion { ok: ob, err: eb }) => {
                self.same_erased_region(*oa, *ob) && self.same_erased_region(*ea, *eb)
            }
            (
                TyKind::FnPtr {
                    params: pa,
                    result: ra,
                },
                TyKind::FnPtr {
                    params: pb,
                    result: rb,
                },
            ) => {
                pa.len() == pb.len()
                    && pa
                        .iter()
                        .zip(pb)
                        .all(|(x, y)| self.same_erased_region(*x, *y))
                    && self.same_erased_region(*ra, *rb)
            }
            (
                TyKind::Opaque(OpaqueTy::MutexGuard { payload: pa, .. }),
                TyKind::Opaque(OpaqueTy::MutexGuard { payload: pb, .. }),
            ) => self.same_erased_region(*pa, *pb),
            (
                TyKind::Opaque(OpaqueTy::ScopeArena { addr: aa }),
                TyKind::Opaque(OpaqueTy::ScopeArena { addr: ab }),
            ) => aa == ab,
            (
                TyKind::Opaque(OpaqueTy::Pool { element: ea }),
                TyKind::Opaque(OpaqueTy::Pool { element: eb }),
            )
            | (
                TyKind::Opaque(OpaqueTy::Vec { element: ea }),
                TyKind::Opaque(OpaqueTy::Vec { element: eb }),
            )
            | (
                TyKind::Opaque(OpaqueTy::VecIntoIter { element: ea }),
                TyKind::Opaque(OpaqueTy::VecIntoIter { element: eb }),
            ) => self.same_erased_region(*ea, *eb),
            (
                TyKind::Opaque(OpaqueTy::PoolKey { .. }),
                TyKind::Opaque(OpaqueTy::PoolKey { .. }),
            )
            | (
                TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }),
                TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }),
            ) => true,
            (
                TyKind::Opaque(OpaqueTy::AsyncTask { result: ra, .. }),
                TyKind::Opaque(OpaqueTy::AsyncTask { result: rb, .. }),
            ) => self.same_erased_region(*ra, *rb),
            (
                TyKind::Opaque(OpaqueTy::AsyncTaskGroup),
                TyKind::Opaque(OpaqueTy::AsyncTaskGroup),
            )
            | (TyKind::Opaque(OpaqueTy::SerialExec), TyKind::Opaque(OpaqueTy::SerialExec)) => true,
            (
                TyKind::Opaque(OpaqueTy::AsyncTaskReservation { result: ra, .. }),
                TyKind::Opaque(OpaqueTy::AsyncTaskReservation { result: rb, .. }),
            ) => self.same_erased_region(*ra, *rb),
            (
                TyKind::Opaque(OpaqueTy::Cell { inner: ia }),
                TyKind::Opaque(OpaqueTy::Cell { inner: ib }),
            ) => self.same_erased_region(*ia, *ib),
            (TyKind::Dyn { def: da, .. }, TyKind::Dyn { def: db, .. }) => da == db,
            (
                TyKind::BoxDyn {
                    def: da,
                    context: ca,
                    ..
                },
                TyKind::BoxDyn {
                    def: db,
                    context: cb,
                    ..
                },
            ) => {
                da == db
                    && match (ca, cb) {
                        (None, None) => true,
                        (Some(a), Some(b)) => self.same_erased_region(*a, *b),
                        (None, Some(_)) | (Some(_), None) => false,
                    }
            }
            (
                TyKind::Closure {
                    def: da,
                    args: args_a,
                },
                TyKind::Closure {
                    def: db,
                    args: args_b,
                },
            ) => {
                if da != db {
                    return false;
                }
                let (Some(ga), Some(gb)) = (self.get_args(*args_a), self.get_args(*args_b)) else {
                    return false;
                };
                ga.tys.len() == gb.tys.len()
                    && ga
                        .tys
                        .iter()
                        .zip(&gb.tys)
                        .all(|(x, y)| self.same_erased_region(*x, *y))
            }
            _ => false,
        }
    }

    /// Looks up `kind`, falling back to any already-interned type that differs
    /// only in region annotations.
    pub fn lookup_erased(&self, kind: &TyKind) -> Option<TyId> {
        if let Some(id) = self.lookup(kind) {
            return Some(id);
        }
        match kind {
            TyKind::Ref {
                mutability,
                pointee,
                ..
            } => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::Ref {
                        mutability: m,
                        pointee: p,
                        ..
                    } = k
                        && *m == *mutability
                        && self.same_erased_region(*p, *pointee)
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::ScopePtr { addr, pointee, .. } => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::ScopePtr {
                        addr: a,
                        pointee: p,
                        ..
                    } = k
                        && *a == *addr
                        && self.same_erased_region(*p, *pointee)
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::RawPtr { write, pointee } => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::RawPtr {
                        write: w,
                        pointee: p,
                    } = k
                        && *w == *write
                        && self.same_erased_region(*p, *pointee)
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Tuple(items) => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::Tuple(other) = k
                        && other.len() == items.len()
                        && other
                            .iter()
                            .zip(items)
                            .all(|(a, b)| self.same_erased_region(*a, *b))
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Adt { adt, args } => {
                let want = self.get_args(*args)?;
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::Adt {
                        adt: a,
                        args: other_args,
                    } = k
                        && *a == *adt
                        && let Some(got) = self.get_args(*other_args)
                        && got.tys.len() == want.tys.len()
                        && got
                            .tys
                            .iter()
                            .zip(&want.tys)
                            .all(|(x, y)| self.same_erased_region(*x, *y))
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Opaque(OpaqueTy::PoolKey { .. }) => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if matches!(k, TyKind::Opaque(OpaqueTy::PoolKey { .. })) {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }) => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if matches!(k, TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. })) {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Opaque(OpaqueTy::AsyncTask { result, .. }) => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::Opaque(OpaqueTy::AsyncTask { result: r, .. }) = k
                        && self.same_erased_region(*r, *result)
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Opaque(OpaqueTy::AsyncTaskReservation { result, .. }) => {
                for (i, k) in self.kinds.iter().enumerate() {
                    if let TyKind::Opaque(OpaqueTy::AsyncTaskReservation { result: r, .. }) = k
                        && self.same_erased_region(*r, *result)
                    {
                        return Some(TyId::from_index(i));
                    }
                }
                None
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Closure { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => None,
        }
    }
}

fn subst_region(region: Region, args: &GenericArgs) -> Region {
    match region {
        Region::Param(i) => args.regions.get(i as usize).copied().unwrap_or(region),
        Region::Static | Region::Var(_) => region,
    }
}

/// Rebuilds one level of `kind` with `ty` applied to every child type and
/// `region` applied to every region. Exhaustive: a new constructor must
/// decide how substitution traverses it.
pub fn map_kind(
    kind: TyKind,
    ty: &mut dyn FnMut(TyId) -> TyId,
    region: &mut dyn FnMut(Region) -> Region,
) -> TyKind {
    match kind {
        TyKind::Unit => TyKind::Unit,
        TyKind::Bool => TyKind::Bool,
        TyKind::Never => TyKind::Never,
        TyKind::Int(i) => TyKind::Int(i),
        TyKind::Float(f) => TyKind::Float(f),
        TyKind::Dyn { def, regions } => TyKind::Dyn {
            def,
            regions: regions.into_iter().map(&mut *region).collect(),
        },
        TyKind::BoxDyn {
            def,
            regions,
            context,
        } => TyKind::BoxDyn {
            def,
            regions: regions.into_iter().map(&mut *region).collect(),
            context: context.map(&mut *ty),
        },
        TyKind::Param(i) => TyKind::Param(i),
        // Nominal argument lists are interned separately; substitution
        // handles them before calling this one-level map.
        TyKind::Adt { adt, args } => TyKind::Adt { adt, args },
        TyKind::Closure { def, args } => TyKind::Closure { def, args },
        TyKind::Tuple(items) => TyKind::Tuple(items.into_iter().map(&mut *ty).collect()),
        TyKind::Array { element, length } => TyKind::Array {
            element: ty(element),
            length,
        },
        TyKind::Slice(element) => TyKind::Slice(ty(element)),
        TyKind::Ref {
            region: r,
            mutability,
            pointee,
        } => TyKind::Ref {
            region: region(r),
            mutability,
            pointee: ty(pointee),
        },
        TyKind::ScopePtr {
            region: r,
            addr,
            pointee,
        } => TyKind::ScopePtr {
            region: region(r),
            addr,
            pointee: ty(pointee),
        },
        TyKind::RawPtr { write, pointee } => TyKind::RawPtr {
            write,
            pointee: ty(pointee),
        },
        TyKind::ErrorUnion { ok, err } => TyKind::ErrorUnion {
            ok: ty(ok),
            err: ty(err),
        },
        TyKind::FnPtr { params, result } => TyKind::FnPtr {
            params: params.into_iter().map(&mut *ty).collect(),
            result: ty(result),
        },
        TyKind::Opaque(opaque) => TyKind::Opaque(match opaque {
            OpaqueTy::ForeignHandle => OpaqueTy::ForeignHandle,
            OpaqueTy::CWideString => OpaqueTy::CWideString,
            OpaqueTy::CVoid => OpaqueTy::CVoid,
            OpaqueTy::SyncCell(k) => OpaqueTy::SyncCell(k),
            OpaqueTy::ScopeArena { addr } => OpaqueTy::ScopeArena { addr },
            OpaqueTy::Pool { element } => OpaqueTy::Pool {
                element: ty(element),
            },
            OpaqueTy::Vec { element } => OpaqueTy::Vec {
                element: ty(element),
            },
            OpaqueTy::VecIntoIter { element } => OpaqueTy::VecIntoIter {
                element: ty(element),
            },
            OpaqueTy::PoolKey { region: r } => OpaqueTy::PoolKey { region: region(r) },
            OpaqueTy::AsyncTaskScope { region: r } => {
                OpaqueTy::AsyncTaskScope { region: region(r) }
            }
            OpaqueTy::AsyncTask { region: r, result } => OpaqueTy::AsyncTask {
                region: region(r),
                result: ty(result),
            },
            OpaqueTy::AsyncTaskGroup => OpaqueTy::AsyncTaskGroup,
            OpaqueTy::SerialExec => OpaqueTy::SerialExec,
            OpaqueTy::AsyncTaskReservation { region: r, result } => {
                OpaqueTy::AsyncTaskReservation {
                    region: region(r),
                    result: ty(result),
                }
            }
            OpaqueTy::Cell { inner } => OpaqueTy::Cell { inner: ty(inner) },
            OpaqueTy::Mutex { payload } => OpaqueTy::Mutex {
                payload: ty(payload),
            },
            OpaqueTy::MutexGuard { payload, region: r } => OpaqueTy::MutexGuard {
                payload: ty(payload),
                region: region(r),
            },
            OpaqueTy::ForeignCallback { params, result } => OpaqueTy::ForeignCallback {
                params: params.into_iter().map(&mut *ty).collect(),
                result: ty(result),
            },
        }),
    }
}

/// The values an opaque runtime object owns, when its structure is fixed by
/// the language. `None` when unknown, which every address predicate reads as
/// "may hold an address".
fn opaque_contents(o: &OpaqueTy) -> Option<Vec<TyId>> {
    match o {
        OpaqueTy::ForeignHandle
        | OpaqueTy::CVoid
        | OpaqueTy::ForeignCallback { .. }
        | OpaqueTy::SyncCell(_)
        | OpaqueTy::ScopeArena { .. }
        | OpaqueTy::PoolKey { .. }
        | OpaqueTy::AsyncTaskScope { .. }
        | OpaqueTy::AsyncTaskGroup
        | OpaqueTy::SerialExec => Some(Vec::new()),
        OpaqueTy::Pool { element }
        | OpaqueTy::Vec { element }
        | OpaqueTy::VecIntoIter { element } => Some(vec![*element]),
        OpaqueTy::AsyncTask { result, .. } | OpaqueTy::AsyncTaskReservation { result, .. } => {
            Some(vec![*result])
        }
        OpaqueTy::Cell { inner } => Some(vec![*inner]),
        OpaqueTy::Mutex { payload } | OpaqueTy::MutexGuard { payload, .. } => Some(vec![*payload]),
        OpaqueTy::CWideString => None,
    }
}
