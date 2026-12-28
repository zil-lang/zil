//! Composable `Value` / `View` / `Exec` semantic classifier and 4 independent
//! resource/trap flags (`no_arith_trap`, `no_alloc`, `no_oom`, `no_heap`) over
//! real `VerifiedModule` Body IR.
//!
//! Never conflates allocation, OOM, arithmetic overflow traps, or `--no-heap`.
//! Automatically detects checked integer overflow hazards (e.g. `search.zil:54`
//! `5 + digits.len()` and `search.zil:122` `cursor + step`) directly from Body IR!

use zil_base::Span;
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, Function, InstructionKind, IntrinsicOp, OpLocation, Rvalue, Terminator, TyKind,
    TyTable,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArithTrapSite {
    pub function: String,
    pub location: OpLocation,
    pub op: BinOp,
    pub span: Span,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FnSemanticProfile {
    pub name: String,
    /// Composable semantic capabilities (a function may simultaneously have View + Exec, etc.)
    pub has_value: bool,
    pub has_view: bool,
    pub has_exec: bool,
    /// Four strictly independent resource/trap properties:
    pub no_arith_trap: bool,
    pub no_alloc: bool,
    pub no_oom: bool,
    pub no_heap: bool,
    /// Exact Body IR checked arithmetic sites that carry an overflow/div-by-zero proof obligation.
    pub arith_trap_sites: Vec<ArithTrapSite>,
    /// Whether the function contains `UnsafeEnter` or `Callee::Foreign`.
    pub uses_unsafe_or_ffi: bool,
    /// Whether the function has async suspension / `YieldNow` / `GoSpawn`.
    pub is_async_suspending: bool,
}

/// Classifies every function in a `VerifiedModule` directly from its real Body IR.
pub fn classify_module(verified: &VerifiedModule) -> Vec<FnSemanticProfile> {
    let m = verified.module();
    m.functions
        .iter()
        .map(|f| classify_function(f, &m.tys))
        .collect()
}

pub fn classify_function(func: &Function, tys: &TyTable) -> FnSemanticProfile {
    let mut has_external_write = false;
    let mut uses_unsafe_or_ffi = false;
    let mut is_async_suspending = false;
    let mut has_alloc = false;
    let mut has_oom_trap = false;
    let mut has_heap_op = false;
    let mut arith_trap_sites = Vec::new();

    // Exclusive reference parameters may mutate caller-owned state.
    for &pty in &func.sig.params {
        if let Some(TyKind::Ref {
            mutability: zil_ir::body::Mutability::Exclusive,
            ..
        }) = tys.get(pty)
        {
            has_external_write = true;
        }
    }

    for (bi, block) in func.body.blocks.iter().enumerate() {
        for (ii, inst) in block.instructions.iter().enumerate() {
            match &inst.kind {
                InstructionKind::UnsafeEnter | InstructionKind::UnsafeExit => {
                    uses_unsafe_or_ffi = true;
                }
                InstructionKind::Assign {
                    dest,
                    value: rvalue,
                } => {
                    if dest.first_deref().is_some() {
                        has_external_write = true;
                    }
                    if matches!(rvalue, Rvalue::PtrAdd { .. } | Rvalue::PtrCast { .. }) {
                        uses_unsafe_or_ffi = true;
                    }
                    if let Rvalue::Binary { op, .. } = rvalue {
                        let is_int = resolve_place_ty(func, dest, tys)
                            .and_then(|ty| tys.get(ty))
                            .is_some_and(|tk| matches!(tk, TyKind::Int(_)));
                        if is_int
                            && matches!(
                                op,
                                BinOp::Add
                                    | BinOp::Sub
                                    | BinOp::Mul
                                    | BinOp::Div
                                    | BinOp::Rem
                                    | BinOp::Shl
                                    | BinOp::Shr
                            )
                        {
                            arith_trap_sites.push(ArithTrapSite {
                                function: func.name.clone(),
                                location: OpLocation {
                                    block: zil_ir::body::BlockId::from_index(bi),
                                    instruction: Some(ii as u32),
                                },
                                op: *op,
                                span: inst.span,
                                description: format!(
                                    "checked integer `{op:?}` in `{}` requires non-overflow proof",
                                    func.name
                                ),
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        if let Terminator::Call { callee, .. } = &block.terminator {
            match callee {
                Callee::Foreign(_) => {
                    uses_unsafe_or_ffi = true;
                    has_external_write = true;
                }
                Callee::Intrinsic(op) => match op {
                    IntrinsicOp::VecNew | IntrinsicOp::VecTryPush => {
                        has_alloc = true;
                        has_heap_op = true;
                    }
                    IntrinsicOp::VecPush | IntrinsicOp::VecReserve => {
                        has_alloc = true;
                        has_oom_trap = true;
                        has_heap_op = true;
                    }
                    IntrinsicOp::CellSet
                    | IntrinsicOp::CellReplace
                    | IntrinsicOp::SyncStore
                    | IntrinsicOp::SyncStoreOrdered(_)
                    | IntrinsicOp::SyncFetchAdd
                    | IntrinsicOp::SyncFetchAddOrdered(_)
                    | IntrinsicOp::SyncExchangeOrdered(_)
                    | IntrinsicOp::SyncCompareExchange
                    | IntrinsicOp::SyncCompareExchangeOrdered { .. } => {
                        has_external_write = true;
                    }
                    IntrinsicOp::YieldNow
                    | IntrinsicOp::GoSpawn
                    | IntrinsicOp::TaskWait
                    | IntrinsicOp::SelectRace
                    | IntrinsicOp::TryJoin
                    | IntrinsicOp::AsyncSleepUntil
                    | IntrinsicOp::AsyncWaitI32
                    | IntrinsicOp::AsyncWaitI64
                    | IntrinsicOp::AsyncIoWait => {
                        is_async_suspending = true;
                    }
                    _ => {}
                },
                Callee::Direct(_)
                | Callee::Indirect(_)
                | Callee::Closure { .. }
                | Callee::DynSlot { .. } => {}
            }
        }
    }

    let no_arith_trap = arith_trap_sites.is_empty();
    let no_alloc = !has_alloc;
    let no_oom = !has_oom_trap;
    let no_heap = !has_heap_op;

    let has_value = !has_external_write
        && !uses_unsafe_or_ffi
        && !is_async_suspending
        && no_arith_trap
        && no_oom;
    let has_view = !uses_unsafe_or_ffi;

    FnSemanticProfile {
        name: func.name.clone(),
        has_value,
        has_view,
        has_exec: true,
        no_arith_trap,
        no_alloc,
        no_oom,
        no_heap,
        arith_trap_sites,
        uses_unsafe_or_ffi,
        is_async_suspending,
    }
}

fn resolve_place_ty(
    func: &Function,
    place: &zil_ir::body::Place,
    tys: &TyTable,
) -> Option<zil_ir::body::TyId> {
    let mut ty = func.body.locals.get(place.root_local_index()?)?.ty;
    for proj in &place.projections {
        match proj {
            zil_ir::body::Projection::Deref => match tys.get(ty)? {
                TyKind::Ref { pointee, .. }
                | TyKind::ScopePtr { pointee, .. }
                | TyKind::RawPtr { pointee, .. } => ty = *pointee,
                _ => return None,
            },
            zil_ir::body::Projection::Field(fr) => {
                // Peel implicit pointer/ref if present before field projection.
                while let Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. },
                ) = tys.get(ty)
                {
                    ty = *pointee;
                }
                let adt = tys.adt(fr.adt);
                let variant = adt.variants.get(fr.variant.0 as usize)?;
                ty = variant.fields.get(fr.field.0 as usize)?.ty;
            }
            zil_ir::body::Projection::Index(_) | zil_ir::body::Projection::ConstIndex(_) => {
                while let Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. },
                ) = tys.get(ty)
                {
                    ty = *pointee;
                }
                match tys.get(ty)? {
                    TyKind::Array { element, .. }
                    | TyKind::Slice(element)
                    | TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { element }) => ty = *element,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(ty)
}

trait PlaceLocalExt {
    fn root_local_index(&self) -> Option<usize>;
}

impl PlaceLocalExt for zil_ir::body::Place {
    fn root_local_index(&self) -> Option<usize> {
        match self.root {
            zil_ir::body::PlaceRoot::Local(l) => Some(l.index()),
            _ => None,
        }
    }
}
