//! Exclusive-slice conditional scalar-store if-conversion (`if cond { slice[i] = val }`).
//!
//! Under ZIL's verified borrow discipline (`spec/scope.md §4`), an exclusive slice
//! borrow `[T]~` of a non-interior-mutable primitive scalar `T` guarantees no other
//! thread can read or write any element for the duration of the borrow. When a
//! conditional store `if cond { slice[i] = pure_expr }` is dominated by an earlier
//! bounds-checked access `slice[i]` with unmodified `slice` and `i`, rewriting the
//! diamond to `slice[i] = select(cond, pure_expr, slice[i])` is strictly trap-free
//! and data-race-free, unlocking branchless LLVM SIMD auto-vectorization.

use super::*;
use zil_ir::body::{BlockId, Mutability};

impl<'a> FnEmitter<'a> {
    pub(super) fn try_emit_exclusive_slice_if_convert(
        &mut self,
        cur_bb: usize,
        discr: &Operand,
        arms: &[(u128, BlockId)],
        otherwise: BlockId,
    ) -> Result<bool, BodyEmitError> {
        if self.target == zil_base::ResolvedTarget::Wasm32Unknown
            || self.is_stackless_frame
            || arms.len() != 1
            || self.body.blocks.len() > 256
        {
            return Ok(false);
        }
        if !body_allows_exclusive_if_convert(self.body) {
            return Ok(false);
        }
        let discr_is_bool = operand_ty(self.body, discr)
            .and_then(|t| self.tys().get(t))
            .is_some_and(|k| matches!(k, TyKind::Bool));
        if !discr_is_bool {
            return Ok(false);
        }
        let (then_id, else_id) = match arms[0] {
            (0, e_bb) => (otherwise, e_bb),
            (1, t_bb) => (t_bb, otherwise),
            _ => return Ok(false),
        };
        let then_idx = then_id.0 as usize;
        let else_idx = else_id.0 as usize;
        if then_idx == cur_bb || else_idx == cur_bb || then_idx == else_idx {
            return Ok(false);
        }
        let Some(then_blk) = self.body.blocks.get(then_idx) else {
            return Ok(false);
        };
        let Some(else_blk) = self.body.blocks.get(else_idx) else {
            return Ok(false);
        };
        let (Terminator::Goto { target: then_join }, Terminator::Goto { target: else_join }) =
            (&then_blk.terminator, &else_blk.terminator)
        else {
            return Ok(false);
        };
        if then_join != else_join || then_join.0 as usize == then_idx {
            return Ok(false);
        }
        if !else_blk.instructions.iter().all(|inst| {
            matches!(
                inst.kind,
                InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
            )
        }) {
            return Ok(false);
        }
        if count_predecessors(self.body, then_id) != 1 {
            return Ok(false);
        }

        let mut active: Vec<&InstructionKind> = Vec::new();
        for inst in &then_blk.instructions {
            match &inst.kind {
                InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. } => {}
                InstructionKind::Assign { .. } => active.push(&inst.kind),
                InstructionKind::Drop { .. }
                | InstructionKind::Abandon { .. }
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. }
                | InstructionKind::RegisterDefer { .. } => return Ok(false),
            }
        }
        let Some((last_inst, prefix_insts)) = active.split_last() else {
            return Ok(false);
        };
        let InstructionKind::Assign {
            dest: store_place,
            value: store_rval,
        } = *last_inst
        else {
            return Ok(false);
        };
        let Some((slice_local, idx_use_local)) = match_slice_index_place(store_place) else {
            return Ok(false);
        };
        let Some(elem_ty) = exclusive_scalar_slice_elem(self.body, self.tys(), slice_local) else {
            return Ok(false);
        };
        if !rvalue_is_pure_non_trapping(store_rval, self.body, self.tys(), self.pointer_bits()) {
            return Ok(false);
        }
        let index_origin = resolve_block_index_origin(then_blk, idx_use_local);
        if local_is_assigned_anywhere(self.body, slice_local) {
            return Ok(false);
        }
        if !dominating_slice_index_proves_in_bounds(self.body, cur_bb, slice_local, index_origin) {
            return Ok(false);
        }
        for &pi in prefix_insts {
            let InstructionKind::Assign { dest, value } = pi else {
                return Ok(false);
            };
            if !dest.projections.is_empty() {
                return Ok(false);
            }
            let PlaceRoot::Local(loc) = dest.root else {
                return Ok(false);
            };
            let is_proven_index_convert = loc == idx_use_local
                && matches!(
                    value,
                    Rvalue::Convert {
                        operand: Operand::Copy(src) | Operand::Move(src),
                        to,
                    } if src.projections.is_empty()
                        && src.root == PlaceRoot::Local(index_origin.root)
                        && index_origin.converted_to == Some(*to)
                );
            if !is_proven_index_convert
                && !rvalue_is_pure_non_trapping(value, self.body, self.tys(), self.pointer_bits())
            {
                return Ok(false);
            }
            if local_used_outside_block(self.body, loc, then_idx) {
                return Ok(false);
            }
        }

        let (cond_v, cond_lt, _) = self.emit_operand(discr)?;
        if cond_lt != "i1" {
            return Ok(false);
        }
        for &pi in prefix_insts {
            self.emit_instruction(pi)?;
        }
        let elem_lt = llvm_ty(self.module, elem_ty)?;
        let tmp_slot = self.alloc_entry(&elem_lt);
        self.emit_assign_to_ptr(&tmp_slot, elem_ty, None, store_rval)?;
        let new_v = self.fresh();
        let _ = writeln!(self.out, "  {new_v} = load {elem_lt}, ptr {tmp_slot}");
        let (elem_ptr, _) = self.emit_place_ptr(store_place)?;
        let old_v = self.fresh();
        let sel_v = self.fresh();
        if let Some(tag) = self.place_tbaa_tag(store_place) {
            let _ = writeln!(
                self.out,
                "  {old_v} = load {elem_lt}, ptr {elem_ptr}, !tbaa !{tag}"
            );
            let _ = writeln!(
                self.out,
                "  {sel_v} = select i1 {cond_v}, {elem_lt} {new_v}, {elem_lt} {old_v}"
            );
            let _ = writeln!(
                self.out,
                "  store {elem_lt} {sel_v}, ptr {elem_ptr}, !tbaa !{tag}"
            );
        } else {
            let _ = writeln!(self.out, "  {old_v} = load {elem_lt}, ptr {elem_ptr}");
            let _ = writeln!(
                self.out,
                "  {sel_v} = select i1 {cond_v}, {elem_lt} {new_v}, {elem_lt} {old_v}"
            );
            let _ = writeln!(self.out, "  store {elem_lt} {sel_v}, ptr {elem_ptr}");
        }
        let _ = writeln!(self.out, "  br label %bb{}", then_join.0);
        Ok(true)
    }
}

fn body_allows_exclusive_if_convert(body: &Body) -> bool {
    for block in &body.blocks {
        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::RegisterDefer { .. } => return false,
                InstructionKind::Assign { value, .. } => match value {
                    Rvalue::AddrOf { .. }
                    | Rvalue::PtrCast { .. }
                    | Rvalue::PtrAdd { .. }
                    | Rvalue::UnsizeDyn { .. }
                    | Rvalue::FnRef(_)
                    | Rvalue::ForeignFnRef(_) => return false,
                    Rvalue::Use(_)
                    | Rvalue::Ref { .. }
                    | Rvalue::Reserve { .. }
                    | Rvalue::SliceRef { .. }
                    | Rvalue::Aggregate { .. }
                    | Rvalue::ErrorUnion { .. }
                    | Rvalue::Unary { .. }
                    | Rvalue::Binary { .. }
                    | Rvalue::Convert { .. }
                    | Rvalue::Discriminant(_)
                    | Rvalue::ErrorArm(_)
                    | Rvalue::Len(_)
                    | Rvalue::StaticUtf(_) => {}
                },
                InstructionKind::Drop { .. }
                | InstructionKind::Abandon { .. }
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. }
                | InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. } => {}
            }
        }
        match &block.terminator {
            Terminator::Call { callee, .. } => match callee {
                Callee::Direct(_) | Callee::Intrinsic(_) => {}
                Callee::Indirect(_)
                | Callee::Closure { .. }
                | Callee::DynSlot { .. }
                | Callee::Foreign(_) => return false,
            },
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => {}
        }
    }
    true
}

fn operand_ty(body: &Body, op: &Operand) -> Option<TyId> {
    match op {
        Operand::Copy(p) | Operand::Move(p) => {
            if p.projections.is_empty()
                && let PlaceRoot::Local(loc) = p.root
            {
                body.locals.get(loc.0 as usize).map(|l| l.ty)
            } else {
                None
            }
        }
        Operand::Const(_) | Operand::Pooled(_) => None,
    }
}

fn match_slice_index_place(place: &Place) -> Option<(Local, Local)> {
    let PlaceRoot::Local(slice_loc) = place.root else {
        return None;
    };
    match place.projections.as_slice() {
        [Projection::Index(idx)] | [Projection::Deref, Projection::Index(idx)] => {
            Some((slice_loc, *idx))
        }
        _ => None,
    }
}

fn exclusive_scalar_slice_elem(body: &Body, tys: &TyTable, slice_local: Local) -> Option<TyId> {
    let local_ty = body.locals.get(slice_local.0 as usize)?.ty;
    let Some(TyKind::Ref {
        mutability: Mutability::Exclusive,
        pointee,
        ..
    }) = tys.get(local_ty)
    else {
        return None;
    };
    let Some(TyKind::Slice(elem_ty)) = tys.get(*pointee) else {
        return None;
    };
    match tys.get(*elem_ty)? {
        TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool => Some(*elem_ty),
        TyKind::Unit
        | TyKind::Never
        | TyKind::Ref { .. }
        | TyKind::RawPtr { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::Array { .. }
        | TyKind::Slice(_)
        | TyKind::Tuple(_)
        | TyKind::ErrorUnion { .. }
        | TyKind::Adt { .. }
        | TyKind::Opaque(_)
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Param(_) => None,
    }
}

fn operand_is_pure_plain(op: &Operand) -> bool {
    match op {
        Operand::Const(_) | Operand::Pooled(_) => true,
        Operand::Copy(p) | Operand::Move(p) => {
            p.projections.is_empty() && matches!(p.root, PlaceRoot::Local(_))
        }
    }
}

fn operand_is_float(op: &Operand, body: &Body, tys: &TyTable) -> bool {
    match op {
        Operand::Const(ConstValue::Float { .. }) => true,
        Operand::Copy(p) | Operand::Move(p) => {
            p.projections.is_empty()
                && matches!(
                    p.root,
                    PlaceRoot::Local(loc)
                        if body
                            .locals
                            .get(loc.0 as usize)
                            .and_then(|decl| tys.get(decl.ty))
                            .is_some_and(|k| matches!(k, TyKind::Float(_)))
                )
        }
        Operand::Const(ConstValue::Unit | ConstValue::Bool(_) | ConstValue::Int { .. })
        | Operand::Pooled(_) => false,
    }
}

fn convert_is_statically_infallible(
    operand: &Operand,
    to: TyId,
    body: &Body,
    tys: &TyTable,
    pointer_bits: u32,
) -> bool {
    if !operand_is_pure_plain(operand) {
        return false;
    }
    let Some(TyKind::Int(b)) = tys.get(to) else {
        return false;
    };
    let b_spec = b.spec(pointer_bits);
    match operand {
        Operand::Const(ConstValue::Int { ty, bits }) => {
            let v = ty.spec(pointer_bits).decode_twos_complement(*bits);
            b_spec.contains(v)
        }
        Operand::Copy(p) | Operand::Move(p) => {
            if let PlaceRoot::Local(loc) = p.root
                && p.projections.is_empty()
                && let Some(decl) = body.locals.get(loc.0 as usize)
                && let Some(TyKind::Int(a)) = tys.get(decl.ty)
            {
                a.spec(pointer_bits).can_widen_infallibly_to(b_spec)
            } else {
                false
            }
        }
        Operand::Const(ConstValue::Unit | ConstValue::Bool(_) | ConstValue::Float { .. })
        | Operand::Pooled(_) => false,
    }
}

fn rvalue_is_pure_non_trapping(rv: &Rvalue, body: &Body, tys: &TyTable, pointer_bits: u32) -> bool {
    match rv {
        Rvalue::Use(op) => operand_is_pure_plain(op),
        Rvalue::Unary { op, operand } => match op {
            UnOp::Not | UnOp::WrappingNeg => operand_is_pure_plain(operand),
            UnOp::Neg => operand_is_pure_plain(operand) && operand_is_float(operand, body, tys),
        },
        Rvalue::Binary { op, lhs, rhs } => match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => {
                operand_is_pure_plain(lhs)
                    && operand_is_pure_plain(rhs)
                    && operand_is_float(lhs, body, tys)
            }
            BinOp::WrappingAdd
            | BinOp::WrappingSub
            | BinOp::WrappingMul
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::Eq
            | BinOp::Ne
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge => operand_is_pure_plain(lhs) && operand_is_pure_plain(rhs),
            BinOp::Div | BinOp::Rem | BinOp::Shl | BinOp::Shr => false,
        },
        Rvalue::Convert { operand, to } => {
            convert_is_statically_infallible(operand, *to, body, tys, pointer_bits)
        }
        Rvalue::Ref { .. }
        | Rvalue::Reserve { .. }
        | Rvalue::SliceRef { .. }
        | Rvalue::Aggregate { .. }
        | Rvalue::ErrorUnion { .. }
        | Rvalue::Discriminant(_)
        | Rvalue::ErrorArm(_)
        | Rvalue::Len(_)
        | Rvalue::FnRef(_)
        | Rvalue::ForeignFnRef(_)
        | Rvalue::StaticUtf(_)
        | Rvalue::AddrOf { .. }
        | Rvalue::PtrCast { .. }
        | Rvalue::PtrAdd { .. }
        | Rvalue::UnsizeDyn { .. } => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexOrigin {
    root: Local,
    converted_to: Option<TyId>,
}

fn resolve_block_index_origin(block: &Block, mut target: Local) -> IndexOrigin {
    let mut converted_to: Option<TyId> = None;
    for inst in block.instructions.iter().rev() {
        if let InstructionKind::Assign { dest, value } = &inst.kind
            && dest.projections.is_empty()
            && dest.root == PlaceRoot::Local(target)
        {
            if let Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) = value
                && src.projections.is_empty()
                && let PlaceRoot::Local(src_loc) = src.root
            {
                target = src_loc;
            } else if let Rvalue::Convert {
                operand: Operand::Copy(src) | Operand::Move(src),
                to,
            } = value
                && converted_to.is_none()
                && src.projections.is_empty()
                && let PlaceRoot::Local(src_loc) = src.root
            {
                converted_to = Some(*to);
                target = src_loc;
            } else {
                break;
            }
        }
    }
    IndexOrigin {
        root: target,
        converted_to,
    }
}

fn count_predecessors(body: &Body, target: BlockId) -> usize {
    let mut count = 0usize;
    for blk in &body.blocks {
        for_each_succ(&blk.terminator, |s| {
            if s == target {
                count += 1;
            }
        });
    }
    count
}

fn for_each_succ(term: &Terminator, mut f: impl FnMut(BlockId)) {
    match term {
        Terminator::Goto { target } => f(*target),
        Terminator::Switch {
            arms, otherwise, ..
        } => {
            f(*otherwise);
            for (_, t) in arms {
                f(*t);
            }
        }
        Terminator::Call { target, cancel, .. } => {
            f(*target);
            if let Some(c) = cancel {
                f(*c);
            }
        }
        Terminator::Assert { target, .. } => f(*target),
        Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
    }
}

fn local_is_assigned_anywhere(body: &Body, target: Local) -> bool {
    for blk in &body.blocks {
        if block_assigns_local(blk, target, 0) {
            return true;
        }
    }
    false
}

fn block_assigns_local(blk: &Block, target: Local, from_inst: usize) -> bool {
    for inst in blk.instructions.iter().skip(from_inst) {
        match &inst.kind {
            InstructionKind::Assign { dest, .. } => {
                if dest.projections.is_empty() && dest.root == PlaceRoot::Local(target) {
                    return true;
                }
            }
            InstructionKind::Replace { place, old, .. } => {
                if (place.projections.is_empty() && place.root == PlaceRoot::Local(target))
                    || *old == target
                {
                    return true;
                }
            }
            InstructionKind::Swap { left, right } => {
                if (left.projections.is_empty() && left.root == PlaceRoot::Local(target))
                    || (right.projections.is_empty() && right.root == PlaceRoot::Local(target))
                {
                    return true;
                }
            }
            InstructionKind::Drop { .. }
            | InstructionKind::Abandon { .. }
            | InstructionKind::StorageLive(_)
            | InstructionKind::StorageDead(_)
            | InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit { .. }
            | InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit
            | InstructionKind::SerialEnter { .. }
            | InstructionKind::SerialExit { .. }
            | InstructionKind::RegisterDefer { .. } => {}
        }
    }
    if let Terminator::Call { dest, .. } = &blk.terminator
        && dest.projections.is_empty()
        && dest.root == PlaceRoot::Local(target)
    {
        return true;
    }
    false
}

fn place_mentions_local(place: &Place, target: Local) -> bool {
    if place.root == PlaceRoot::Local(target) {
        return true;
    }
    for proj in &place.projections {
        match proj {
            Projection::Index(l) | Projection::CompactDeref(l) => {
                if *l == target {
                    return true;
                }
            }
            Projection::Field(_)
            | Projection::TupleField(_)
            | Projection::ErrorArm(_)
            | Projection::ConstIndex(_)
            | Projection::Deref => {}
        }
    }
    false
}

fn operand_mentions_local(op: &Operand, target: Local) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) => place_mentions_local(p, target),
        Operand::Const(_) | Operand::Pooled(_) => false,
    }
}

fn rvalue_mentions_local(rv: &Rvalue, target: Local) -> bool {
    match rv {
        Rvalue::Use(op)
        | Rvalue::Unary { operand: op, .. }
        | Rvalue::Convert { operand: op, .. }
        | Rvalue::PtrCast { operand: op, .. }
        | Rvalue::UnsizeDyn { operand: op, .. } => operand_mentions_local(op, target),
        Rvalue::Binary { lhs, rhs, .. } => {
            operand_mentions_local(lhs, target) || operand_mentions_local(rhs, target)
        }
        Rvalue::PtrAdd { ptr, count } => {
            operand_mentions_local(ptr, target) || operand_mentions_local(count, target)
        }
        Rvalue::Ref { place, .. }
        | Rvalue::Reserve { place, .. }
        | Rvalue::AddrOf { place, .. }
        | Rvalue::Discriminant(place)
        | Rvalue::ErrorArm(place)
        | Rvalue::Len(place) => place_mentions_local(place, target),
        Rvalue::SliceRef {
            place, start, end, ..
        } => {
            place_mentions_local(place, target)
                || start
                    .as_ref()
                    .is_some_and(|o| operand_mentions_local(o, target))
                || end
                    .as_ref()
                    .is_some_and(|o| operand_mentions_local(o, target))
        }
        Rvalue::Aggregate { operands, .. } => {
            operands.iter().any(|o| operand_mentions_local(o, target))
        }
        Rvalue::ErrorUnion { value, .. } => operand_mentions_local(value, target),
        Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => false,
    }
}

fn local_used_outside_block(body: &Body, target: Local, skip_bb: usize) -> bool {
    for (bi, blk) in body.blocks.iter().enumerate() {
        if bi == skip_bb {
            continue;
        }
        for inst in &blk.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if place_mentions_local(dest, target) || rvalue_mentions_local(value, target) {
                        return true;
                    }
                }
                InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                    if place_mentions_local(place, target) {
                        return true;
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    if place_mentions_local(place, target)
                        || *old == target
                        || operand_mentions_local(value, target)
                    {
                        return true;
                    }
                }
                InstructionKind::Swap { left, right } => {
                    if place_mentions_local(left, target) || place_mentions_local(right, target) {
                        return true;
                    }
                }
                InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. }
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }
        match &blk.terminator {
            Terminator::Switch { discr, .. }
            | Terminator::Return { value: discr }
            | Terminator::Assert { cond: discr, .. } => {
                if operand_mentions_local(discr, target) {
                    return true;
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                if place_mentions_local(dest, target)
                    || args.iter().any(|a| operand_mentions_local(a, target))
                {
                    return true;
                }
                match callee {
                    Callee::Indirect(op) => {
                        if operand_mentions_local(op, target) {
                            return true;
                        }
                    }
                    Callee::Closure { closure, .. } => {
                        if place_mentions_local(closure, target) {
                            return true;
                        }
                    }
                    Callee::DynSlot { object, .. } => {
                        if operand_mentions_local(object, target) {
                            return true;
                        }
                    }
                    Callee::Direct(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => {}
                }
            }
            Terminator::Goto { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
    false
}

fn dominating_slice_index_proves_in_bounds(
    body: &Body,
    cur_bb: usize,
    slice_local: Local,
    origin: IndexOrigin,
) -> bool {
    let n = body.blocks.len();
    if n == 0 || n > 256 {
        return false;
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (bi, blk) in body.blocks.iter().enumerate() {
        for_each_succ(&blk.terminator, |s| {
            let si = s.0 as usize;
            if si < n {
                preds[si].push(bi);
            }
        });
    }
    let full = [u64::MAX; 4];
    let mut dom = vec![full; n];
    dom[0] = [0; 4];
    dom[0][0] = 1;
    let mut changed = true;
    while changed {
        changed = false;
        for bi in 1..n {
            if preds[bi].is_empty() {
                continue;
            }
            let mut acc = full;
            for &p in &preds[bi] {
                for w in 0..4 {
                    acc[w] &= dom[p][w];
                }
            }
            acc[bi / 64] |= 1u64 << (bi % 64);
            if acc != dom[bi] {
                dom[bi] = acc;
                changed = true;
            }
        }
    }
    for d in 0..n {
        if (dom[cur_bb][d / 64] & (1u64 << (d % 64))) == 0 {
            continue;
        }
        let dblk = &body.blocks[d];
        let Some(access_inst_idx) = block_has_slice_index_read(dblk, slice_local, origin) else {
            continue;
        };
        if block_assigns_local(dblk, origin.root, access_inst_idx + 1) {
            continue;
        }
        if d == cur_bb {
            return true;
        }
        let mut visited = vec![false; n];
        let mut stack = vec![cur_bb];
        visited[cur_bb] = true;
        let mut idx_modified = false;
        while let Some(b) = stack.pop() {
            if b == d {
                continue;
            }
            if block_assigns_local(&body.blocks[b], origin.root, 0) {
                idx_modified = true;
                break;
            }
            for &p in &preds[b] {
                if p != d && !visited[p] {
                    visited[p] = true;
                    stack.push(p);
                }
            }
        }
        if !idx_modified {
            return true;
        }
    }
    false
}

fn block_has_slice_index_read(
    blk: &Block,
    slice_local: Local,
    expected: IndexOrigin,
) -> Option<usize> {
    let mut alias: Vec<(Local, Local, Option<TyId>)> = Vec::new();
    for (ii, inst) in blk.instructions.iter().enumerate() {
        if let InstructionKind::Assign { dest, value } = &inst.kind {
            if let Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) = value
                && let Some((sl, il)) = match_slice_index_place(src)
                && sl == slice_local
            {
                let mut root = il;
                let mut conv: Option<TyId> = None;
                for &(dst, orig, c) in alias.iter().rev() {
                    if dst == root {
                        if let Some(to) = c {
                            if conv.is_some() {
                                break;
                            }
                            conv = Some(to);
                        }
                        root = orig;
                    }
                }
                if root == expected.root && conv == expected.converted_to {
                    return Some(ii);
                }
            }
            if dest.projections.is_empty()
                && let PlaceRoot::Local(dl) = dest.root
            {
                let new_edge = if let Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) = value
                    && src.projections.is_empty()
                    && let PlaceRoot::Local(sl) = src.root
                {
                    Some((dl, sl, None))
                } else if let Rvalue::Convert {
                    operand: Operand::Copy(src) | Operand::Move(src),
                    to,
                } = value
                    && src.projections.is_empty()
                    && let PlaceRoot::Local(sl) = src.root
                {
                    Some((dl, sl, Some(*to)))
                } else {
                    None
                };
                alias.retain(|(d, o, _)| *d != dl && *o != dl);
                if let Some(edge) = new_edge {
                    alias.push(edge);
                }
            }
        }
    }
    None
}
