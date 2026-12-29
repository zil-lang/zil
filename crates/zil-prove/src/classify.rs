//! Composable `Value` / `View` / `Exec` semantic classifier and 4 independent
//! resource/trap flags (`no_arith_trap`, `no_alloc`, `no_oom`, `no_heap`) over
//! real `VerifiedModule` Body IR.
//!
//! Never conflates allocation, OOM, arithmetic overflow traps, or `--no-heap`.
//! Automatically detects checked integer overflow hazards (e.g. `search.zil:54`
//! `5 + digits.len()` and `search.zil:122` `cursor + step`) directly from Body IR!

use crate::numeric_ops::{BinOpNormalGuard, ConvertCheck, ConvertNormalGuard, UnOpNormalGuard};
use zil_base::Span;
use zil_check::VerifiedModule;
use zil_ir::body::{
    BinOp, Callee, ConstValue, Function, InstructionKind, IntrinsicOp, OpLocation, Operand, Place,
    Projection, Rvalue, Terminator, TrapKind, TyKind, TyTable, UnOp,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithTrapKind {
    Binary(BinOp),
    UnaryNeg,
    Convert,
    UnsupportedConvert,
    SliceBounds,
    IndexBounds,
    Assert,
    Trap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArithTrapSite {
    pub function: String,
    pub location: OpLocation,
    pub kind: ArithTrapKind,
    pub op: Option<BinOp>,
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
    /// Exact Body IR checked arithmetic / conversion / bounds / trap sites that carry a `no_trap` proof obligation.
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

    let push_site = |sites: &mut Vec<ArithTrapSite>,
                     bi: usize,
                     instruction: Option<u32>,
                     kind: ArithTrapKind,
                     op: Option<BinOp>,
                     span: Span,
                     description: String| {
        sites.push(ArithTrapSite {
            function: func.name.clone(),
            location: OpLocation {
                block: zil_ir::body::BlockId::from_index(bi),
                instruction,
            },
            kind,
            op,
            span,
            description,
        });
    };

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
                    if place_has_index_proj(dest) || rvalue_has_index_proj(rvalue) {
                        push_site(
                            &mut arith_trap_sites,
                            bi,
                            Some(ii as u32),
                            ArithTrapKind::IndexBounds,
                            None,
                            inst.span,
                            format!(
                                "checked index projection in `{}` requires bounds proof",
                                func.name
                            ),
                        );
                    }
                    match rvalue {
                        Rvalue::Binary { op, lhs, rhs } => {
                            let dest_tk = resolve_place_ty(func, dest, tys)
                                .and_then(|ty| tys.get(ty).cloned());
                            let lhs_tk = resolve_operand_ty_kind(func, lhs, tys);
                            let rhs_tk = resolve_operand_ty_kind(func, rhs, tys);
                            let is_float = matches!(dest_tk, Some(TyKind::Float(_)))
                                || matches!(lhs_tk, Some(TyKind::Float(_)))
                                || matches!(rhs_tk, Some(TyKind::Float(_)));
                            let int_ty = match (&dest_tk, &lhs_tk, &rhs_tk) {
                                (Some(TyKind::Int(i)), _, _)
                                | (_, Some(TyKind::Int(i)), _)
                                | (_, _, Some(TyKind::Int(i))) => Some(*i),
                                _ => None,
                            };
                            if !is_float {
                                let traps = match int_ty {
                                    Some(ity) => {
                                        BinOpNormalGuard::for_int_binop(*op, ity, 64).is_some()
                                    }
                                    None => op.may_trap(),
                                };
                                if traps {
                                    push_site(
                                        &mut arith_trap_sites,
                                        bi,
                                        Some(ii as u32),
                                        ArithTrapKind::Binary(*op),
                                        Some(*op),
                                        inst.span,
                                        format!(
                                            "checked integer `{op:?}` in `{}` requires non-overflow proof",
                                            func.name
                                        ),
                                    );
                                }
                            }
                        }
                        Rvalue::Unary { op, operand } => {
                            if matches!(op, UnOp::Neg) {
                                let dest_tk = resolve_place_ty(func, dest, tys)
                                    .and_then(|ty| tys.get(ty).cloned());
                                let op_tk = resolve_operand_ty_kind(func, operand, tys);
                                let is_float = matches!(dest_tk, Some(TyKind::Float(_)))
                                    || matches!(op_tk, Some(TyKind::Float(_)));
                                let int_ty = match (&dest_tk, &op_tk) {
                                    (Some(TyKind::Int(i)), _) | (_, Some(TyKind::Int(i))) => {
                                        Some(*i)
                                    }
                                    _ => None,
                                };
                                if !is_float {
                                    let traps = match int_ty {
                                        Some(ity) => {
                                            UnOpNormalGuard::for_int_unop(*op, ity, 64).is_some()
                                        }
                                        None => true,
                                    };
                                    if traps {
                                        push_site(
                                            &mut arith_trap_sites,
                                            bi,
                                            Some(ii as u32),
                                            ArithTrapKind::UnaryNeg,
                                            None,
                                            inst.span,
                                            format!(
                                                "checked signed unary `Neg` in `{}` requires `operand != MIN` proof",
                                                func.name
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        Rvalue::Convert { operand, to } => {
                            let src_tk = resolve_operand_ty_kind(func, operand, tys);
                            let dst_tk = tys.get(*to).cloned().or_else(|| {
                                resolve_place_ty(func, dest, tys).and_then(|t| tys.get(t).cloned())
                            });
                            match ConvertNormalGuard::classify(src_tk.as_ref(), dst_tk.as_ref(), 64)
                            {
                                ConvertCheck::NoTrap => {}
                                ConvertCheck::Checked(_) => {
                                    push_site(
                                        &mut arith_trap_sites,
                                        bi,
                                        Some(ii as u32),
                                        ArithTrapKind::Convert,
                                        None,
                                        inst.span,
                                        format!(
                                            "checked `Convert` in `{}` requires conversion guard proof",
                                            func.name
                                        ),
                                    );
                                }
                                ConvertCheck::Unsupported => {
                                    push_site(
                                        &mut arith_trap_sites,
                                        bi,
                                        Some(ii as u32),
                                        ArithTrapKind::UnsupportedConvert,
                                        None,
                                        inst.span,
                                        format!(
                                            "unmodeled `Convert` in `{}` fails closed as trap risk",
                                            func.name
                                        ),
                                    );
                                }
                            }
                        }
                        Rvalue::SliceRef { start, end, .. } if start.is_some() || end.is_some() => {
                            push_site(
                                &mut arith_trap_sites,
                                bi,
                                Some(ii as u32),
                                ArithTrapKind::SliceBounds,
                                None,
                                inst.span,
                                format!(
                                    "checked sub-slice in `{}` requires bounds proof",
                                    func.name
                                ),
                            );
                        }
                        _ => {}
                    }
                }
                InstructionKind::Replace { place, value, .. } => {
                    if place.first_deref().is_some() {
                        has_external_write = true;
                    }
                    if place_has_index_proj(place) || operand_has_index_proj(value) {
                        push_site(
                            &mut arith_trap_sites,
                            bi,
                            Some(ii as u32),
                            ArithTrapKind::IndexBounds,
                            None,
                            inst.span,
                            format!(
                                "checked index projection in `Replace` in `{}` requires bounds proof",
                                func.name
                            ),
                        );
                    }
                }
                InstructionKind::Swap { left, right } => {
                    if left.first_deref().is_some() || right.first_deref().is_some() {
                        has_external_write = true;
                    }
                    if place_has_index_proj(left) || place_has_index_proj(right) {
                        push_site(
                            &mut arith_trap_sites,
                            bi,
                            Some(ii as u32),
                            ArithTrapKind::IndexBounds,
                            None,
                            inst.span,
                            format!(
                                "checked index projection in `Swap` in `{}` requires bounds proof",
                                func.name
                            ),
                        );
                    }
                }
                _ => {}
            }
        }

        match &block.terminator {
            Terminator::Assert { .. } => {
                push_site(
                    &mut arith_trap_sites,
                    bi,
                    None,
                    ArithTrapKind::Assert,
                    None,
                    block.terminator_span,
                    format!(
                        "`Assert` terminator in `{}` requires non-trap proof",
                        func.name
                    ),
                );
            }
            Terminator::Trap(kind) if *kind != TrapKind::Cancel => {
                push_site(
                    &mut arith_trap_sites,
                    bi,
                    None,
                    ArithTrapKind::Trap,
                    None,
                    block.terminator_span,
                    format!("`Trap({kind:?})` terminator in `{}` may trap", func.name),
                );
            }
            Terminator::Call { callee, .. } => match callee {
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
            },
            _ => {}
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

fn place_has_index_proj(place: &Place) -> bool {
    place
        .projections
        .iter()
        .any(|p| matches!(p, Projection::Index(_) | Projection::ConstIndex(_)))
}

fn operand_has_index_proj(op: &Operand) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) => place_has_index_proj(p),
        Operand::Const(_) | Operand::Pooled(_) => false,
    }
}

fn rvalue_has_index_proj(rvalue: &Rvalue) -> bool {
    match rvalue {
        Rvalue::Use(op)
        | Rvalue::PtrCast { operand: op, .. }
        | Rvalue::UnsizeDyn { operand: op, .. }
        | Rvalue::ErrorUnion { value: op, .. }
        | Rvalue::Unary { operand: op, .. }
        | Rvalue::Convert { operand: op, .. } => operand_has_index_proj(op),
        Rvalue::Binary { lhs, rhs, .. } => {
            operand_has_index_proj(lhs) || operand_has_index_proj(rhs)
        }
        Rvalue::PtrAdd { ptr, count } => {
            operand_has_index_proj(ptr) || operand_has_index_proj(count)
        }
        Rvalue::Aggregate { operands, .. } => operands.iter().any(operand_has_index_proj),
        Rvalue::Ref { place, .. }
        | Rvalue::Reserve { place, .. }
        | Rvalue::AddrOf { place, .. }
        | Rvalue::Discriminant(place)
        | Rvalue::ErrorArm(place)
        | Rvalue::Len(place) => place_has_index_proj(place),
        Rvalue::SliceRef {
            place, start, end, ..
        } => {
            place_has_index_proj(place)
                || start.as_ref().is_some_and(operand_has_index_proj)
                || end.as_ref().is_some_and(operand_has_index_proj)
        }
        Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => false,
    }
}

fn resolve_operand_ty_kind(func: &Function, op: &Operand, tys: &TyTable) -> Option<TyKind> {
    match op {
        Operand::Const(ConstValue::Int { ty, .. }) => Some(TyKind::Int(*ty)),
        Operand::Const(ConstValue::Float { ty, .. }) => Some(TyKind::Float(*ty)),
        Operand::Const(ConstValue::Bool(_)) => Some(TyKind::Bool),
        Operand::Const(ConstValue::Unit) => Some(TyKind::Unit),
        Operand::Copy(p) | Operand::Move(p) => {
            resolve_place_ty(func, p, tys).and_then(|t| tys.get(t).cloned())
        }
        Operand::Pooled(_) => None,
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
