use super::*;

pub(super) fn ty_is_non_copy(items: &Items, types: &mut crate::ty::Types, ty: Ty) -> bool {
    pub(super) fn walk(items: &Items, types: &mut crate::ty::Types, ty: Ty, depth: u32) -> bool {
        if depth > 32 {
            return true;
        }
        let t = types.shallow(ty);
        match types.data(t).clone() {
            TyData::BoxDyn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::Slice(_) => true,
            TyData::Opaque(
                OpaqueKind::CVoid
                | OpaqueKind::ScopeArena(_)
                | OpaqueKind::Pool(_)
                | OpaqueKind::Vec(_)
                | OpaqueKind::VecIntoIter(_)
                | OpaqueKind::Cell(_)
                | OpaqueKind::Mutex(_)
                | OpaqueKind::MutexGuard(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTask { .. }
                | OpaqueKind::AsyncTaskGroup
                | OpaqueKind::AsyncTaskReservation { .. }
                | OpaqueKind::SyncCell(_),
            ) => true,
            TyData::Adt { adt, args, .. } => {
                let decl = items.adt(adt);
                match decl.kind {
                    AdtKind::Record | AdtKind::Enum => {
                        decl.user_drop
                            || decl.is_linear
                            || decl.scope_addr.is_some()
                            || decl.variants.iter().any(|v| {
                                v.fields.iter().any(|f| {
                                    let fty = types.subst(f.ty, &args);
                                    walk(items, types, fty, depth + 1)
                                })
                            })
                    }
                }
            }
            TyData::Tuple(xs) | TyData::Union { members: xs, .. } => {
                xs.iter().any(|x| walk(items, types, *x, depth + 1))
            }
            TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
                walk(items, types, element, depth + 1)
            }
            TyData::ErrorUnion { ok, err } => {
                walk(items, types, ok, depth + 1) || walk(items, types, err, depth + 1)
            }
            TyData::Closure { kind, .. } | TyData::ImplCallable { kind, .. } => {
                kind != ClosureKind::Fn
            }
            TyData::Ref { mutable: true, .. } => true,
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Ref { mutable: false, .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::FnPtr { .. }
            | TyData::Opaque(
                OpaqueKind::ForeignHandle
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::PoolKey(_),
            )
            | TyData::Param(_)
            | TyData::OpaqueReturn { .. }
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => false,
        }
    }
    walk(items, types, ty, 0)
}

pub(super) fn capture_place_field(expr: &Expr) -> Option<(u32, Option<u32>)> {
    let mut top_field: Option<u32> = None;
    let mut cur = expr;
    loop {
        match &cur.kind {
            ExprKind::Capture(idx) => return Some((*idx, top_field)),
            ExprKind::Field { base, field, .. } => {
                top_field = Some(*field);
                cur = base;
            }
            ExprKind::TupleField { base, index } => {
                top_field = Some(*index);
                cur = base;
            }
            ExprKind::Index { base, .. } => {
                top_field = None;
                cur = base;
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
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
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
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
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Call { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Block(_)
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::LabeledBlock(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. } => return None,
        }
    }
}

/// Returns `Some((cap_idx, opt_field))` only when `expr` directly names a
/// capture (`cap`) or a direct single field of a capture (`cap.f` / `cap.0`).
/// Deeper projections (such as `cap.a.b` or `cap.arr[i]`) return `None`
/// because assigning to a sub-projection does not refill the enclosing field
/// or capture.
pub(super) fn direct_capture_assign_target(expr: &Expr) -> Option<(u32, Option<u32>)> {
    match &expr.kind {
        ExprKind::Capture(idx) => Some((*idx, None)),
        ExprKind::Field { base, field, .. } => match base.kind {
            ExprKind::Capture(idx) => Some((idx, Some(*field))),
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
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
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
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
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Call { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Block(_)
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::LabeledBlock(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. } => None,
        },
        ExprKind::TupleField { base, index } => match base.kind {
            ExprKind::Capture(idx) => Some((idx, Some(*index))),
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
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
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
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
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Call { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Block(_)
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::LabeledBlock(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. } => None,
        },
        ExprKind::Lit(_)
        | ExprKind::ConstGeneric(_)
        | ExprKind::StaticUtf(_)
        | ExprKind::Local(_)
        | ExprKind::FnRef { .. }
        | ExprKind::ForeignRef(_)
        | ExprKind::Adt { .. }
        | ExprKind::ErrorInject { .. }
        | ExprKind::UnionInject { .. }
        | ExprKind::Tuple(_)
        | ExprKind::Array(_)
        | ExprKind::Closure { .. }
        | ExprKind::ClosureFnRef(_)
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. }
        | ExprKind::Logical { .. }
        | ExprKind::Convert { .. }
        | ExprKind::Index { .. }
        | ExprKind::Borrow { .. }
        | ExprKind::AddrOf { .. }
        | ExprKind::PtrCast { .. }
        | ExprKind::UnsizeDyn { .. }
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
        | ExprKind::Deref(_)
        | ExprKind::ScopeDeref { .. }
        | ExprKind::ScopeArenaNew { .. }
        | ExprKind::ScopeArenaReset { .. }
        | ExprKind::ScopePlace { .. }
        | ExprKind::ScopeTryPlace { .. }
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
        | ExprKind::Len(_)
        | ExprKind::ArrayRepeat(_)
        | ExprKind::Call { .. }
        | ExprKind::ForeignCall { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::ClosureCall { .. }
        | ExprKind::TraitCall { .. }
        | ExprKind::DynCall { .. }
        | ExprKind::Intrinsic { .. }
        | ExprKind::Try(_)
        | ExprKind::CtEval(_)
        | ExprKind::Block(_)
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::LabeledBlock(_)
        | ExprKind::Loop(_)
        | ExprKind::While { .. }
        | ExprKind::Break(_, _)
        | ExprKind::Continue(_)
        | ExprKind::Trap
        | ExprKind::Return(_)
        | ExprKind::Assign { .. }
        | ExprKind::Swap { .. }
        | ExprKind::Replace { .. } => None,
    }
}

#[derive(Clone, Default)]
pub(super) struct CaptureMoveState {
    /// Captures or top-level capture fields that may currently be uninitialized
    /// along at least one path reaching the current program point.
    pub(super) uninit: BTreeSet<(u32, Option<u32>)>,
}

#[derive(Default)]
pub(super) struct CaptureMoveResult {
    /// Whole captures moved directly in value position or via `give cap`.
    pub(super) whole_moved: BTreeSet<u32>,
    /// Capture fields (or indexed capture places) ever moved via `give`.
    pub(super) ever_given: BTreeSet<(u32, Option<u32>)>,
    /// Capture fields still uninitialized at an early exit (`return`, `?`,
    /// `break`, `continue`, or `defer`).
    pub(super) escaped_uninit: BTreeSet<(u32, Option<u32>)>,
}

/// Returns `true` if matching `pat` against a place performs at least one
/// by-value binding of a non-`Copy` type (which `build.rs` lowers to
/// `Operand::Move`). `ref`/`ref mut`, `&pat`, literals, and wildcards do not
/// move ownership out of the scrutinee.
pub(super) fn pat_moves_non_copy(items: &Items<'_>, types: &mut Types, pat: &Pat) -> bool {
    match &pat.kind {
        PatKind::Wild | PatKind::Lit(_) | PatKind::RefBinding { .. } | PatKind::Deref(_) => false,
        PatKind::Binding(_) => ty_is_non_copy(items, types, pat.ty),
        PatKind::Tuple(fields) | PatKind::Adt { fields, .. } => {
            fields.iter().any(|f| pat_moves_non_copy(items, types, f))
        }
        PatKind::ErrorArm { inner, .. } | PatKind::UnionArm { inner, .. } => {
            pat_moves_non_copy(items, types, inner)
        }
    }
}

/// Applies the implicit non-`Copy` ownership moves performed when matching
/// `pat` against `scrutinee` onto `state` and `res`.
pub(super) fn apply_pattern_moves(
    items: &Items<'_>,
    types: &mut Types,
    pat: &Pat,
    scrutinee: &Expr,
    state: &mut CaptureMoveState,
    res: &mut CaptureMoveResult,
) {
    if let ExprKind::Capture(ci) = scrutinee.kind {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) | PatKind::RefBinding { .. } | PatKind::Deref(_) => {}
            PatKind::Binding(_) => {
                if ty_is_non_copy(items, types, pat.ty) {
                    res.whole_moved.insert(ci);
                    state.uninit.insert((ci, None));
                }
            }
            PatKind::Tuple(fields) | PatKind::Adt { fields, .. } => {
                for (fi, sub_pat) in fields.iter().enumerate() {
                    if pat_moves_non_copy(items, types, sub_pat) {
                        let pair = (ci, Some(fi as u32));
                        res.ever_given.insert(pair);
                        state.uninit.insert(pair);
                    }
                }
            }
            PatKind::ErrorArm { inner, .. } | PatKind::UnionArm { inner, .. } => {
                if pat_moves_non_copy(items, types, inner) {
                    let pair = (ci, None);
                    res.ever_given.insert(pair);
                    state.uninit.insert(pair);
                }
            }
        }
    } else if let Some(pair) = capture_place_field(scrutinee)
        && pat_moves_non_copy(items, types, pat)
    {
        res.ever_given.insert(pair);
        state.uninit.insert(pair);
    }
}

/// Path-sensitive forward analysis over a closure body to prove whether every
/// capture field move (`give cap.field`, non-Copy value read, or `match`/`let`
/// pattern binding) is refilled along all normal and early-exit paths before
/// the closure can be classified as `FnMut`.
pub(super) fn analyze_capture_moves(
    items: &Items<'_>,
    types: &mut Types,
    expr: &Expr,
) -> (CaptureMoveState, CaptureMoveResult) {
    struct Ctx<'a, 'b> {
        items: &'a Items<'b>,
        types: &'a mut Types,
    }

    pub(super) fn walk_place(
        ctx: &mut Ctx<'_, '_>,
        e: &Expr,
        state: &mut CaptureMoveState,
        res: &mut CaptureMoveResult,
        mut break_uninit: Option<&mut BTreeSet<(u32, Option<u32>)>>,
    ) {
        match &e.kind {
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. } => {
                walk_place(ctx, base, state, res, break_uninit)
            }
            ExprKind::Index { base, index } => {
                walk_place(ctx, base, state, res, break_uninit.as_deref_mut());
                let _ = walk_expr(ctx, index, state, res, break_uninit);
            }
            ExprKind::Capture(_) | ExprKind::Local(_) => {}
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::UnsizeDyn { .. }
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
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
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
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Call { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Block(_)
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::LabeledBlock(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Trap
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. } => {
                let _ = walk_expr(ctx, e, state, res, break_uninit);
            }
        }
    }

    /// Returns `true` if `expr` unconditionally diverges (e.g., `return`,
    /// `break`, `continue`, or all branches of an `if`/`match` diverge).
    pub(super) fn walk_expr(
        ctx: &mut Ctx<'_, '_>,
        expr: &Expr,
        state: &mut CaptureMoveState,
        res: &mut CaptureMoveResult,
        mut break_uninit: Option<&mut BTreeSet<(u32, Option<u32>)>>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Capture(idx) => {
                res.whole_moved.insert(*idx);
                state.uninit.insert((*idx, None));
                false
            }
            ExprKind::Field { base, .. } | ExprKind::TupleField { base, .. } => {
                walk_place(ctx, base, state, res, break_uninit);
                if ty_is_non_copy(ctx.items, ctx.types, expr.ty)
                    && let Some(pair) = capture_place_field(expr)
                {
                    res.ever_given.insert(pair);
                    state.uninit.insert(pair);
                }
                false
            }
            ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. }
            | ExprKind::Borrow { place: base, .. }
            | ExprKind::AddrOf { place: base, .. }
            | ExprKind::Len(base)
            | ExprKind::PoolLen { pool: base } => {
                walk_place(ctx, base, state, res, break_uninit);
                false
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                walk_place(ctx, place, state, res, break_uninit.as_deref_mut());
                if let Some(s) = start {
                    let _ = walk_expr(ctx, s, state, res, break_uninit.as_deref_mut());
                }
                if let Some(e) = end {
                    let _ = walk_expr(ctx, e, state, res, break_uninit);
                }
                false
            }
            ExprKind::Index { base, index } => {
                walk_place(ctx, base, state, res, break_uninit.as_deref_mut());
                let _ = walk_expr(ctx, index, state, res, break_uninit);
                false
            }
            ExprKind::Try(inner) => {
                let div = walk_expr(ctx, inner, state, res, break_uninit);
                // `?` may exit the closure early on the error path.
                res.escaped_uninit.extend(state.uninit.iter().copied());
                div
            }
            ExprKind::TaskWait(inner) | ExprKind::TaskCancel(inner) => {
                if let ExprKind::Capture(idx) = inner.kind {
                    res.whole_moved.insert(idx);
                    state.uninit.insert((idx, None));
                    false
                } else {
                    walk_expr(ctx, inner, state, res, break_uninit)
                }
            }
            ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. } => {
                walk_expr(ctx, inner, state, res, break_uninit)
            }
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::PtrAdd {
                ptr: lhs,
                count: rhs,
            }
            | ExprKind::PoolPut {
                pool: lhs,
                value: rhs,
            }
            | ExprKind::PoolGet {
                pool: lhs,
                key: rhs,
                ..
            }
            | ExprKind::PoolRemove {
                pool: lhs,
                key: rhs,
            }
            | ExprKind::CellSet {
                cell: lhs,
                value: rhs,
            }
            | ExprKind::CellReplace {
                cell: lhs,
                value: rhs,
            } => {
                let l_div = walk_expr(ctx, lhs, state, res, break_uninit.as_deref_mut());
                if l_div {
                    return true;
                }
                walk_expr(ctx, rhs, state, res, break_uninit)
            }
            ExprKind::Logical { lhs, rhs, .. } => {
                if walk_expr(ctx, lhs, state, res, break_uninit.as_deref_mut()) {
                    return true;
                }
                // Short-circuit: `rhs` may or may not execute, so it cannot
                // unconditionally refill a field, but any move in `rhs` may happen.
                let mut rhs_state = state.clone();
                let _ = walk_expr(ctx, rhs, &mut rhs_state, res, break_uninit);
                state.uninit.extend(rhs_state.uninit);
                false
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                walk_place(ctx, place, state, res, break_uninit.as_deref_mut());
                let div = walk_expr(ctx, value, state, res, break_uninit);
                if !div && let Some((ci, opt_field)) = direct_capture_assign_target(place) {
                    if let Some(fi) = opt_field {
                        state.uninit.remove(&(ci, Some(fi)));
                    } else {
                        state.uninit.retain(|(c, _)| *c != ci);
                    }
                }
                div
            }
            ExprKind::Swap { left, right } => {
                walk_place(ctx, left, state, res, break_uninit.as_deref_mut());
                walk_place(ctx, right, state, res, break_uninit);
                false
            }
            ExprKind::Adt { fields, .. } => {
                for f in fields {
                    if walk_expr(ctx, f, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::Tuple(xs) | ExprKind::Array(xs) => {
                for x in xs {
                    if walk_expr(ctx, x, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::ArrayRepeat(x) => walk_expr(ctx, x, state, res, break_uninit),
            ExprKind::Closure { captures, .. } | ExprKind::Go { captures, .. } => {
                for c in captures {
                    if walk_expr(ctx, c, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    walk_expr(ctx, g, state, res, break_uninit)
                } else {
                    false
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                for c in captures {
                    if walk_expr(ctx, c, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                walk_expr(ctx, reservation, state, res, break_uninit)
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        if walk_expr(ctx, c, state, res, break_uninit.as_deref_mut()) {
                            return true;
                        }
                    }
                }
                let mut merged = BTreeSet::new();
                let mut any_normal = false;
                for arm in arms {
                    let mut arm_state = state.clone();
                    if !walk_expr(
                        ctx,
                        &arm.handler,
                        &mut arm_state,
                        res,
                        break_uninit.as_deref_mut(),
                    ) {
                        any_normal = true;
                        merged.extend(arm_state.uninit);
                    }
                }
                if any_normal {
                    state.uninit = merged;
                    false
                } else {
                    true
                }
            }
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Intrinsic { args, .. } => {
                for a in args {
                    if walk_expr(ctx, a, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::IndirectCall { callee, args } => {
                if walk_expr(ctx, callee, state, res, break_uninit.as_deref_mut()) {
                    return true;
                }
                for a in args {
                    if walk_expr(ctx, a, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                if *mode == ClosureCallMode::Once {
                    if walk_expr(ctx, closure, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                } else {
                    walk_place(ctx, closure, state, res, break_uninit.as_deref_mut());
                }
                for a in args {
                    if walk_expr(ctx, a, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::DynCall { object, args, .. } => {
                // `object` is a `Borrow` for `&self`/`&mut self` slots (which
                // delegates to `walk_place`) and a bare value for `self: Self`
                // slots (which moves an `OwnedDyn` capture).
                if walk_expr(ctx, object, state, res, break_uninit.as_deref_mut()) {
                    return true;
                }
                for a in args {
                    if walk_expr(ctx, a, state, res, break_uninit.as_deref_mut()) {
                        return true;
                    }
                }
                false
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => {
                            if matches!(pattern.kind, PatKind::Binding(_)) {
                                if walk_expr(ctx, init, state, res, break_uninit.as_deref_mut()) {
                                    return true;
                                }
                            } else {
                                walk_place(ctx, init, state, res, break_uninit.as_deref_mut());
                                apply_pattern_moves(
                                    ctx.items, ctx.types, pattern, init, state, res,
                                );
                            }
                        }
                        Stmt::Expr(e) => {
                            if walk_expr(ctx, e, state, res, break_uninit.as_deref_mut()) {
                                return true;
                            }
                        }
                        Stmt::Defer(e) => {
                            // `defer` executes on scope exit; analyze conservatively
                            // so moves inside `defer` are recorded without letting
                            // a `defer` prematurely clear `state.uninit`.
                            let mut defer_state = state.clone();
                            let _ = walk_expr(ctx, e, &mut defer_state, res, None);
                            for item in defer_state.uninit {
                                res.escaped_uninit.insert(item);
                                state.uninit.insert(item);
                            }
                        }
                    }
                }
                false
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                if walk_expr(ctx, cond, state, res, break_uninit.as_deref_mut()) {
                    return true;
                }
                let mut then_state = state.clone();
                let then_div =
                    walk_expr(ctx, then, &mut then_state, res, break_uninit.as_deref_mut());
                let mut else_state = state.clone();
                let else_div = if let Some(o) = otherwise {
                    walk_expr(ctx, o, &mut else_state, res, break_uninit)
                } else {
                    false
                };
                match (then_div, else_div) {
                    (true, true) => true,
                    (true, false) => {
                        *state = else_state;
                        false
                    }
                    (false, true) => {
                        *state = then_state;
                        false
                    }
                    (false, false) => {
                        state.uninit = then_state
                            .uninit
                            .into_iter()
                            .chain(else_state.uninit)
                            .collect();
                        false
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                walk_place(ctx, scrutinee, state, res, break_uninit.as_deref_mut());
                if arms.is_empty() {
                    return false;
                }
                let mut merged = BTreeSet::new();
                let mut any_normal = false;
                for arm in arms {
                    let mut arm_state = state.clone();
                    apply_pattern_moves(
                        ctx.items,
                        ctx.types,
                        &arm.pattern,
                        scrutinee,
                        &mut arm_state,
                        res,
                    );
                    let guard_diverges = arm.guard.as_ref().is_some_and(|g| {
                        walk_expr(ctx, g, &mut arm_state, res, break_uninit.as_deref_mut())
                    });
                    if !guard_diverges
                        && !walk_expr(
                            ctx,
                            &arm.body,
                            &mut arm_state,
                            res,
                            break_uninit.as_deref_mut(),
                        )
                    {
                        any_normal = true;
                        merged.extend(arm_state.uninit);
                    }
                }
                if any_normal {
                    state.uninit = merged;
                    false
                } else {
                    true
                }
            }
            ExprKind::While { cond, body } => {
                if walk_expr(ctx, cond, state, res, break_uninit) {
                    return true;
                }
                let mut body_state = state.clone();
                let mut loop_breaks = BTreeSet::new();
                let _ = walk_expr(ctx, body, &mut body_state, res, Some(&mut loop_breaks));
                // Loop body may execute 0 or more times: it cannot unconditionally
                // refill pre-loop uninit fields, and any uninit left by the body
                // or a `break` persists after the loop (where it may still be refilled).
                state.uninit.extend(body_state.uninit);
                state.uninit.extend(loop_breaks);
                false
            }
            ExprKind::LabeledBlock(body) => {
                let mut block_breaks = BTreeSet::new();
                let diverges = walk_expr(ctx, body, state, res, Some(&mut block_breaks));
                if diverges {
                    state.uninit = block_breaks;
                } else {
                    state.uninit.extend(block_breaks);
                }
                false
            }
            ExprKind::Loop(body) => {
                let mut body_state = state.clone();
                let mut loop_breaks = BTreeSet::new();
                let _ = walk_expr(ctx, body, &mut body_state, res, Some(&mut loop_breaks));
                state.uninit.extend(body_state.uninit);
                state.uninit.extend(loop_breaks);
                false
            }
            ExprKind::Return(opt_v) => {
                if let Some(v) = opt_v {
                    let _ = walk_expr(ctx, v, state, res, None);
                }
                res.escaped_uninit.extend(state.uninit.iter().copied());
                true
            }
            ExprKind::Break(up, opt_v) => {
                if let Some(v) = opt_v {
                    let _ = walk_expr(ctx, v, state, res, None);
                }
                if *up == 0
                    && let Some(bu) = break_uninit
                {
                    bu.extend(state.uninit.iter().copied());
                } else {
                    res.escaped_uninit.extend(state.uninit.iter().copied());
                }
                true
            }
            ExprKind::Trap => true,
            ExprKind::Continue(_) => {
                res.escaped_uninit.extend(state.uninit.iter().copied());
                true
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::PoolNew
            | ExprKind::CtEval(_) => false,
        }
    }

    let mut ctx = Ctx { items, types };
    let mut state = CaptureMoveState::default();
    let mut res = CaptureMoveResult::default();
    let _ = walk_expr(&mut ctx, expr, &mut state, &mut res, None);
    (state, res)
}

/// Pre-scans a non-`move` closure AST body to classify free outer variable
/// references as read-only, mutated, moved/consumed, or called.
pub(super) fn scan_closure_usage(params: &[ast::ClosureParam], body: &ast::Expr) -> ClosureUsage {
    pub(super) fn is_bound(bound: &[Vec<String>], name: &str) -> bool {
        bound.iter().any(|s| s.iter().any(|n| n == name))
    }

    pub(super) fn bind_pattern(pat: &ast::Pattern, scope: &mut Vec<String>) {
        match &pat.kind {
            ast::PatternKind::Name(n) => {
                if n != "None" && n != "Some" {
                    scope.push(n.clone());
                }
            }
            ast::PatternKind::BindRef { pattern, .. }
            | ast::PatternKind::BindSome { pattern }
            | ast::PatternKind::Deref { pattern, .. }
            | ast::PatternKind::ErrorArm { pattern, .. } => bind_pattern(pattern, scope),
            ast::PatternKind::Tuple(ps) | ast::PatternKind::Constructor { arguments: ps, .. } => {
                for p in ps {
                    bind_pattern(p, scope);
                }
            }
            ast::PatternKind::RecordConstructor { fields, .. } => {
                for f in fields {
                    bind_pattern(&f.pattern, scope);
                }
            }
            ast::PatternKind::Wildcard | ast::PatternKind::Literal(_) => {}
        }
    }

    /// Extracts `(root_name, has_projection)` for a direct place path without
    /// crossing a `Deref`.
    pub(super) fn root_place_name(expr: &ast::Expr) -> Option<(&str, bool)> {
        match &expr.kind {
            ast::ExprKind::Name(n) => Some((n.as_str(), false)),
            ast::ExprKind::ReceiverMember(_) => Some(("self", true)),
            ast::ExprKind::Group(inner) | ast::ExprKind::Ascribed { value: inner, .. } => {
                root_place_name(inner)
            }
            ast::ExprKind::Member { object, .. }
            | ast::ExprKind::Index { object, .. }
            | ast::ExprKind::Slice { object, .. } => {
                root_place_name(object).map(|(n, _)| (n, true))
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::SyntaxExt { .. } => None,
        }
    }

    pub(super) fn root_place_first_field(expr: &ast::Expr) -> Option<(&str, String)> {
        let mut cur = expr;
        let mut first_field: Option<String> = None;
        loop {
            match &cur.kind {
                ast::ExprKind::Name(n) => return first_field.map(|f| (n.as_str(), f)),
                ast::ExprKind::ReceiverMember(f) => return Some(("self", f.clone())),
                ast::ExprKind::Group(inner) | ast::ExprKind::Ascribed { value: inner, .. } => {
                    cur = inner;
                }
                ast::ExprKind::Member { object, member } => {
                    first_field = Some(match member {
                        ast::MemberName::Name(f) | ast::MemberName::Constrained { name: f, .. } => {
                            f.clone()
                        }
                        ast::MemberName::TupleIndex(i) => i.to_string(),
                    });
                    cur = object;
                }
                ast::ExprKind::Index { object, .. } | ast::ExprKind::Slice { object, .. } => {
                    first_field = None;
                    cur = object;
                }
                ast::ExprKind::Literal(_)
                | ast::ExprKind::Tuple(_)
                | ast::ExprKind::Array(_)
                | ast::ExprKind::Not { .. }
                | ast::ExprKind::Neg { .. }
                | ast::ExprKind::Borrow { .. }
                | ast::ExprKind::Deref { .. }
                | ast::ExprKind::Place { .. }
                | ast::ExprKind::AddrOf { .. }
                | ast::ExprKind::Propagate { .. }
                | ast::ExprKind::OptionalChain { .. }
                | ast::ExprKind::Coalesce { .. }
                | ast::ExprKind::Xor { .. }
                | ast::ExprKind::Binary { .. }
                | ast::ExprKind::Pipeline { .. }
                | ast::ExprKind::Match { .. }
                | ast::ExprKind::TypeApply { .. }
                | ast::ExprKind::NumericCast { .. }
                | ast::ExprKind::Call { .. }
                | ast::ExprKind::ArrayRepeat { .. }
                | ast::ExprKind::Record { .. }
                | ast::ExprKind::Closure { .. }
                | ast::ExprKind::If { .. }
                | ast::ExprKind::While { .. }
                | ast::ExprKind::For { .. }
                | ast::ExprKind::Loop { .. }
                | ast::ExprKind::Unsafe(_)
                | ast::ExprKind::Merge { .. }
                | ast::ExprKind::Go { .. }
                | ast::ExprKind::Select { .. }
                | ast::ExprKind::SyncBlock { .. }
                | ast::ExprKind::SerialBlock { .. }
                | ast::ExprKind::Block { .. }
                | ast::ExprKind::Return(_)
                | ast::ExprKind::Break { .. }
                | ast::ExprKind::Continue(_)
                | ast::ExprKind::MetaEval(_)
                | ast::ExprKind::MetaSplice(_)
                | ast::ExprKind::Quote { .. }
                | ast::ExprKind::MetaBlock { .. }
                | ast::ExprKind::SyntaxExt { .. } => return None,
            }
        }
    }

    pub(super) fn scan_place(
        expr: &ast::Expr,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        scan_place_inner(expr, false, force_move, bound, out);
    }

    pub(super) fn scan_place_inner(
        expr: &ast::Expr,
        from_member: bool,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        match &expr.kind {
            ast::ExprKind::Name(n) => {
                if !is_bound(bound, n) {
                    if !from_member {
                        out.whole_used.insert(n.clone());
                    }
                    if force_move {
                        out.moved.insert(n.clone());
                        out.given.insert(n.clone());
                    }
                }
            }
            ast::ExprKind::Group(inner) | ast::ExprKind::Ascribed { value: inner, .. } => {
                scan_place_inner(inner, from_member, force_move, bound, out);
            }
            ast::ExprKind::Member { object, .. } => {
                scan_place_inner(object, true, force_move, bound, out);
            }
            ast::ExprKind::Index { object, index } => {
                scan_place_inner(object, false, force_move, bound, out);
                scan_expr(index, true, force_move, bound, out);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                scan_place_inner(object, false, force_move, bound, out);
                if let Some(s) = start {
                    scan_expr(s, true, force_move, bound, out);
                }
                if let Some(e) = end {
                    scan_expr(e, true, force_move, bound, out);
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::SyntaxExt { .. } => {
                scan_expr(expr, false, force_move, bound, out);
            }
        }
    }

    pub(super) fn unwrap_callee(mut expr: &ast::Expr) -> &ast::Expr {
        loop {
            match &expr.kind {
                ast::ExprKind::Group(inner)
                | ast::ExprKind::Ascribed { value: inner, .. }
                | ast::ExprKind::TypeApply { callee: inner, .. } => expr = inner,
                ast::ExprKind::Literal(_)
                | ast::ExprKind::Name(_)
                | ast::ExprKind::ReceiverMember(_)
                | ast::ExprKind::Tuple(_)
                | ast::ExprKind::Array(_)
                | ast::ExprKind::ArrayRepeat { .. }
                | ast::ExprKind::Not { .. }
                | ast::ExprKind::Neg { .. }
                | ast::ExprKind::Borrow { .. }
                | ast::ExprKind::Deref { .. }
                | ast::ExprKind::NumericCast { .. }
                | ast::ExprKind::Place { .. }
                | ast::ExprKind::AddrOf { .. }
                | ast::ExprKind::Propagate { .. }
                | ast::ExprKind::OptionalChain { .. }
                | ast::ExprKind::Coalesce { .. }
                | ast::ExprKind::Xor { .. }
                | ast::ExprKind::Binary { .. }
                | ast::ExprKind::Pipeline { .. }
                | ast::ExprKind::Member { .. }
                | ast::ExprKind::Call { .. }
                | ast::ExprKind::Index { .. }
                | ast::ExprKind::Slice { .. }
                | ast::ExprKind::Record { .. }
                | ast::ExprKind::Closure { .. }
                | ast::ExprKind::If { .. }
                | ast::ExprKind::While { .. }
                | ast::ExprKind::For { .. }
                | ast::ExprKind::Loop { .. }
                | ast::ExprKind::Unsafe(_)
                | ast::ExprKind::Match { .. }
                | ast::ExprKind::Merge { .. }
                | ast::ExprKind::Go { .. }
                | ast::ExprKind::Select { .. }
                | ast::ExprKind::SyncBlock { .. }
                | ast::ExprKind::SerialBlock { .. }
                | ast::ExprKind::Block { .. }
                | ast::ExprKind::Return(_)
                | ast::ExprKind::Break { .. }
                | ast::ExprKind::Continue(_)
                | ast::ExprKind::MetaEval(_)
                | ast::ExprKind::MetaSplice(_)
                | ast::ExprKind::Quote { .. }
                | ast::ExprKind::MetaBlock { .. }
                | ast::ExprKind::SyntaxExt { .. } => return expr,
            }
        }
    }

    fn scan_call_invocation(
        callee: &ast::Expr,
        arguments: &[&ast::Expr],
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        let mut skip_first_arg = false;
        match &unwrap_callee(callee).kind {
            ast::ExprKind::Member { object, member } => {
                if let Some((n, has_proj)) = root_place_name(object)
                    && !is_bound(bound, n)
                {
                    if force_move {
                        out.moved.insert(n.to_string());
                    } else if !has_proj {
                        match member {
                            ast::MemberName::Name(mname)
                            | ast::MemberName::Constrained { name: mname, .. } => {
                                out.direct_methods.push((n.to_string(), mname.clone()));
                            }
                            ast::MemberName::TupleIndex(_) => {
                                out.mutated.insert(n.to_string());
                            }
                        }
                    } else {
                        out.mutated.insert(n.to_string());
                    }
                }
                scan_place(object, force_move, bound, out);
            }
            ast::ExprKind::Name(n) => {
                let is_shared_intrinsic = matches!(
                    n.as_str(),
                    "mutex_lock" | "atomic_load" | "atomic_load_ordered"
                );
                let is_mut_intrinsic = matches!(
                    n.as_str(),
                    "mutex_value"
                        | "atomic_store"
                        | "atomic_fetch_add"
                        | "atomic_compare_exchange"
                        | "atomic_store_ordered"
                        | "atomic_fetch_add_ordered"
                        | "atomic_exchange_ordered"
                        | "atomic_compare_exchange_ordered"
                );
                if (is_shared_intrinsic || is_mut_intrinsic) && !arguments.is_empty() {
                    skip_first_arg = true;
                    let first = arguments[0];
                    if is_mut_intrinsic
                        && let Some((root, _)) = root_place_name(first)
                        && !is_bound(bound, root)
                    {
                        if force_move {
                            out.moved.insert(root.to_string());
                        } else {
                            out.mutated.insert(root.to_string());
                        }
                    }
                    scan_place(first, force_move, bound, out);
                } else if !is_bound(bound, n) {
                    if force_move {
                        out.moved.insert(n.clone());
                    } else {
                        out.called.insert(n.clone());
                    }
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Group(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::SyntaxExt { .. } => {
                scan_expr(callee, false, force_move, bound, out);
            }
        }
        for (idx, arg) in arguments.iter().enumerate() {
            if skip_first_arg && idx == 0 {
                continue;
            }
            scan_expr(arg, true, force_move, bound, out);
        }
    }

    pub(super) fn scan_expr(
        expr: &ast::Expr,
        in_value_pos: bool,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        match &expr.kind {
            ast::ExprKind::Name(n) => {
                if !is_bound(bound, n) {
                    out.whole_used.insert(n.clone());
                    if in_value_pos || force_move {
                        out.moved.insert(n.clone());
                    }
                    if force_move {
                        out.given.insert(n.clone());
                    }
                }
            }
            ast::ExprKind::Group(inner) | ast::ExprKind::Ascribed { value: inner, .. } => {
                scan_expr(inner, in_value_pos, force_move, bound, out);
            }
            ast::ExprKind::Borrow {
                expr: operand,
                unique: false,
            } => scan_place(operand, force_move, bound, out),
            ast::ExprKind::Borrow {
                expr: operand,
                unique: true,
            } => {
                if let Some((n, _)) = root_place_name(operand)
                    && !is_bound(bound, n)
                {
                    out.mutated.insert(n.to_string());
                    if let Some((_, f)) = root_place_first_field(operand) {
                        out.mutated_fields.insert((n.to_string(), f));
                    }
                }
                scan_place(operand, force_move, bound, out);
            }
            ast::ExprKind::AddrOf {
                expr: operand,
                write,
            } => {
                if *write
                    && let Some((n, _)) = root_place_name(operand)
                    && !is_bound(bound, n)
                {
                    out.mutated.insert(n.to_string());
                    if let Some((_, f)) = root_place_first_field(operand) {
                        out.mutated_fields.insert((n.to_string(), f));
                    }
                }
                scan_place(operand, force_move, bound, out);
            }
            ast::ExprKind::Place { expr: operand, .. } => {
                scan_expr(operand, true, force_move, bound, out);
            }
            ast::ExprKind::Not { expr: operand }
            | ast::ExprKind::Neg { expr: operand }
            | ast::ExprKind::Deref { expr: operand }
            | ast::ExprKind::NumericCast { expr: operand, .. } => {
                scan_expr(operand, false, force_move, bound, out);
            }
            ast::ExprKind::Binary { left, right, .. } | ast::ExprKind::Xor { left, right } => {
                scan_expr(left, false, force_move, bound, out);
                scan_expr(right, false, force_move, bound, out);
            }
            ast::ExprKind::Coalesce { expr, else_expr } => {
                scan_expr(expr, true, force_move, bound, out);
                scan_expr(else_expr, true, force_move, bound, out);
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                scan_expr(expr, in_value_pos, force_move, bound, out);
                for step in postfix {
                    match step {
                        ast::ChainStep::Member { .. }
                        | ast::ChainStep::Propagate { .. }
                        | ast::ChainStep::Deref { .. }
                        | ast::ChainStep::NumericCast { .. }
                        | ast::ChainStep::Borrow { .. }
                        | ast::ChainStep::AddrOf { .. }
                        | ast::ChainStep::Place { .. }
                        | ast::ChainStep::TypeApply { .. } => {}
                        ast::ChainStep::Index { index, .. } => {
                            scan_expr(index, true, force_move, bound, out);
                        }
                        ast::ChainStep::Slice { start, end, .. } => {
                            if let Some(s) = start {
                                scan_expr(s, true, force_move, bound, out);
                            }
                            if let Some(e) = end {
                                scan_expr(e, true, force_move, bound, out);
                            }
                        }
                        ast::ChainStep::Call { arguments, .. } => {
                            for arg in arguments {
                                scan_expr(&arg.value, true, force_move, bound, out);
                            }
                        }
                    }
                }
            }
            ast::ExprKind::Pipeline { input, target } => {
                // `x |> target` invokes `target` with `x` — unify callee capture analysis
                // with `Call { callee: target, arguments: [input] }` so `(x) => x |> cb`
                // derives the exact same `Fn^`/`Fn~`/`Fn` capture mode as `(x) => cb(x)`.
                scan_call_invocation(target, &[input.as_ref()], force_move, bound, out);
            }
            ast::ExprKind::Member { object, member } => {
                if in_value_pos {
                    let mut segs: Vec<String> = Vec::new();
                    let mut cur = expr;
                    let mut root: Option<&str> = None;
                    loop {
                        match &cur.kind {
                            ast::ExprKind::Name(n) => {
                                root = Some(n.as_str());
                                break;
                            }
                            ast::ExprKind::Group(inner)
                            | ast::ExprKind::Ascribed { value: inner, .. } => {
                                cur = inner;
                            }
                            ast::ExprKind::Member {
                                object: obj,
                                member: m,
                            } => {
                                match m {
                                    ast::MemberName::Name(fname)
                                    | ast::MemberName::Constrained { name: fname, .. } => {
                                        segs.push(fname.clone());
                                    }
                                    ast::MemberName::TupleIndex(ti) => {
                                        segs.push(ti.to_string());
                                    }
                                }
                                cur = obj;
                            }
                            ast::ExprKind::Literal(_)
                            | ast::ExprKind::ReceiverMember(_)
                            | ast::ExprKind::Tuple(_)
                            | ast::ExprKind::Array(_)
                            | ast::ExprKind::ArrayRepeat { .. }
                            | ast::ExprKind::Not { .. }
                            | ast::ExprKind::Neg { .. }
                            | ast::ExprKind::Borrow { .. }
                            | ast::ExprKind::Deref { .. }
                            | ast::ExprKind::NumericCast { .. }
                            | ast::ExprKind::Place { .. }
                            | ast::ExprKind::AddrOf { .. }
                            | ast::ExprKind::Propagate { .. }
                            | ast::ExprKind::OptionalChain { .. }
                            | ast::ExprKind::Coalesce { .. }
                            | ast::ExprKind::Xor { .. }
                            | ast::ExprKind::Binary { .. }
                            | ast::ExprKind::Pipeline { .. }
                            | ast::ExprKind::TypeApply { .. }
                            | ast::ExprKind::Call { .. }
                            | ast::ExprKind::Index { .. }
                            | ast::ExprKind::Slice { .. }
                            | ast::ExprKind::Record { .. }
                            | ast::ExprKind::Closure { .. }
                            | ast::ExprKind::If { .. }
                            | ast::ExprKind::While { .. }
                            | ast::ExprKind::For { .. }
                            | ast::ExprKind::Loop { .. }
                            | ast::ExprKind::Unsafe(_)
                            | ast::ExprKind::Match { .. }
                            | ast::ExprKind::Merge { .. }
                            | ast::ExprKind::Go { .. }
                            | ast::ExprKind::Select { .. }
                            | ast::ExprKind::SyncBlock { .. }
                            | ast::ExprKind::SerialBlock { .. }
                            | ast::ExprKind::Block { .. }
                            | ast::ExprKind::Return(_)
                            | ast::ExprKind::Break { .. }
                            | ast::ExprKind::Continue(_)
                            | ast::ExprKind::MetaEval(_)
                            | ast::ExprKind::MetaSplice(_)
                            | ast::ExprKind::Quote { .. }
                            | ast::ExprKind::MetaBlock { .. }
                            | ast::ExprKind::SyntaxExt { .. } => break,
                        }
                    }
                    if let Some(n) = root
                        && !segs.is_empty()
                        && !is_bound(bound, n)
                    {
                        segs.reverse();
                        out.value_field_paths.push((n.to_string(), segs));
                    }
                }
                let _ = member;
                scan_place_inner(object, true, force_move, bound, out);
            }
            ast::ExprKind::Index { object, index } => {
                scan_place(object, force_move, bound, out);
                scan_expr(index, true, force_move, bound, out);
            }
            ast::ExprKind::Slice {
                object, start, end, ..
            } => {
                scan_place(object, force_move, bound, out);
                if let Some(s) = start {
                    scan_expr(s, true, force_move, bound, out);
                }
                if let Some(e) = end {
                    scan_expr(e, true, force_move, bound, out);
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                let arg_refs: Vec<&ast::Expr> = arguments.iter().map(|a| &a.value).collect();
                scan_call_invocation(callee, &arg_refs, force_move, bound, out);
            }
            ast::ExprKind::TypeApply { callee, .. } => {
                scan_expr(callee, false, force_move, bound, out);
            }
            ast::ExprKind::Propagate { expr: inner } => {
                scan_expr(inner, true, force_move, bound, out);
            }
            ast::ExprKind::Tuple(items) | ast::ExprKind::Array(items) => {
                for it in items {
                    scan_expr(it, true, force_move, bound, out);
                }
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                scan_expr(value, true, force_move, bound, out);
                scan_expr(length, true, force_move, bound, out);
            }
            ast::ExprKind::Record { ty, base, fields } => {
                if let Some(t) = ty {
                    scan_expr(t, false, force_move, bound, out);
                }
                if let Some(b) = base {
                    scan_expr(b, true, force_move, bound, out);
                }
                for f in fields {
                    match &f.value {
                        Some(v) => scan_expr(v, true, force_move, bound, out),
                        None => {
                            if !is_bound(bound, &f.name) {
                                out.moved.insert(f.name.clone());
                            }
                        }
                    }
                }
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => {
                bound.push(Vec::new());
                scan_condition(condition, force_move, bound, out);
                scan_block(then_body, in_value_pos, force_move, bound, out);
                bound.pop();
                if let Some(eb) = else_body {
                    scan_expr(eb, in_value_pos, force_move, bound, out);
                }
            }
            ast::ExprKind::While {
                condition, body, ..
            } => {
                bound.push(Vec::new());
                scan_condition(condition, force_move, bound, out);
                scan_block(body, false, force_move, bound, out);
                bound.pop();
            }
            ast::ExprKind::For {
                pattern,
                iterable,
                body,
                ..
            } => {
                scan_expr(iterable, true, force_move, bound, out);
                bound.push(Vec::new());
                if let Some(scope) = bound.last_mut() {
                    bind_pattern(pattern, scope);
                }
                scan_block(body, false, force_move, bound, out);
                bound.pop();
            }
            ast::ExprKind::Loop { body, .. } => {
                scan_block(body, false, force_move, bound, out);
            }
            ast::ExprKind::Unsafe(block)
            | ast::ExprKind::Merge { body: block, .. }
            | ast::ExprKind::SyncBlock { block }
            | ast::ExprKind::SerialBlock { body: block, .. }
            | ast::ExprKind::Block { block, .. } => {
                scan_block(block, in_value_pos, force_move, bound, out);
            }
            ast::ExprKind::Closure {
                move_capture,
                params,
                body,
                ..
            } => {
                bound.push(params.iter().map(|p| p.name.clone()).collect());
                scan_expr(body, true, force_move || *move_capture, bound, out);
                bound.pop();
            }
            ast::ExprKind::Go { body, .. } => match body {
                ast::GoBody::Expr(ex) => scan_expr(ex, true, force_move, bound, out),
                ast::GoBody::Block(b) => scan_block(b, true, force_move, bound, out),
            },
            ast::ExprKind::Match { value, arms } => {
                scan_place(value, force_move, bound, out);
                for arm in arms {
                    bound.push(Vec::new());
                    if let Some(scope) = bound.last_mut() {
                        bind_pattern(&arm.pattern, scope);
                    }
                    if let Some(g) = &arm.guard {
                        scan_expr(g, false, force_move, bound, out);
                    }
                    scan_expr(&arm.body, in_value_pos, force_move, bound, out);
                    bound.pop();
                }
            }
            ast::ExprKind::Select { arms } => {
                for arm in arms {
                    scan_expr(&arm.candidate, true, force_move, bound, out);
                    bound.push(Vec::new());
                    if let Some(scope) = bound.last_mut() {
                        bind_pattern(&arm.pattern, scope);
                    }
                    scan_expr(&arm.handler, in_value_pos, force_move, bound, out);
                    bound.pop();
                }
            }
            ast::ExprKind::Return(Some(e)) | ast::ExprKind::Break { value: Some(e), .. } => {
                scan_expr(e, true, force_move, bound, out);
            }
            ast::ExprKind::Return(None)
            | ast::ExprKind::Break { value: None, .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::SyntaxExt { .. } => {}
        }
    }

    pub(super) fn scan_condition(
        cond: &ast::Condition,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        match cond {
            ast::Condition::Expression(e) => scan_expr(e, false, force_move, bound, out),
            ast::Condition::Let { pattern, value } => {
                scan_expr(value, false, force_move, bound, out);
                if let Some(scope) = bound.last_mut() {
                    bind_pattern(pattern, scope);
                }
            }
        }
    }

    pub(super) fn scan_stmt(
        stmt: &ast::Stmt,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        match &stmt.kind {
            ast::StmtKind::Empty | ast::StmtKind::Meta(_) => {}
            ast::StmtKind::Binding { pattern, value, .. } => {
                scan_expr(value, true, force_move, bound, out);
                if let Some(scope) = bound.last_mut() {
                    bind_pattern(pattern, scope);
                }
            }
            ast::StmtKind::Discard(e) => {
                scan_expr(e, true, force_move, bound, out);
            }
            ast::StmtKind::Assign { target, value, .. }
            | ast::StmtKind::XorAssign { target, value }
            | ast::StmtKind::CoalesceAssign { target, value } => {
                if let Some((n, _)) = root_place_name(target)
                    && !is_bound(bound, n)
                {
                    if force_move {
                        out.moved.insert(n.to_string());
                    } else {
                        out.mutated.insert(n.to_string());
                        if let Some((_, f)) = root_place_first_field(target) {
                            out.mutated_fields.insert((n.to_string(), f));
                        }
                    }
                }
                scan_place(target, force_move, bound, out);
                scan_expr(value, true, force_move, bound, out);
            }
            ast::StmtKind::Defer(b) => {
                scan_block(b, false, force_move, bound, out);
            }
            ast::StmtKind::Expression { expr: e, .. } => {
                scan_expr(e, false, force_move, bound, out);
            }
        }
    }

    pub(super) fn scan_block(
        block: &ast::Block,
        in_value_pos: bool,
        force_move: bool,
        bound: &mut Vec<Vec<String>>,
        out: &mut ClosureUsage,
    ) {
        bound.push(Vec::new());
        for s in &block.statements {
            scan_stmt(s, force_move, bound, out);
        }
        if let Some(tail) = &block.tail {
            scan_expr(tail, in_value_pos, force_move, bound, out);
        }
        bound.pop();
    }

    let mut out = ClosureUsage::default();
    let mut bound = vec![params.iter().map(|p| p.name.clone()).collect()];
    scan_expr(body, true, false, &mut bound, &mut out);
    out
}

pub(super) fn collect_ref_mut_bindings(pat: &Pat, out: &mut std::collections::HashSet<LocalId>) {
    match &pat.kind {
        PatKind::RefBinding {
            local,
            mutable: true,
        } => {
            out.insert(*local);
        }
        PatKind::Deref(inner)
        | PatKind::ErrorArm { inner, .. }
        | PatKind::UnionArm { inner, .. } => collect_ref_mut_bindings(inner, out),
        PatKind::Tuple(items) => {
            for item in items {
                collect_ref_mut_bindings(item, out);
            }
        }
        PatKind::Adt { fields, .. } => {
            for field in fields {
                collect_ref_mut_bindings(field, out);
            }
        }
        PatKind::Wild
        | PatKind::Binding(_)
        | PatKind::RefBinding { mutable: false, .. }
        | PatKind::Lit(_) => {}
    }
}
