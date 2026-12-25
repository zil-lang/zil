//! Forward CFG provenance verification for `ScopedCallback` (`c_with_callback`),
//! indirect/foreign call targets, and FFI drop boundaries.

use zil_ir::body::{FnId, Module};

use crate::{CheckError, CheckErrorKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prov<T> {
    Bot,
    Exact(T),
    Top,
}

impl<T: Copy + Eq> Prov<T> {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Bot, x) | (x, Self::Bot) => x,
            (Self::Exact(a), Self::Exact(b)) if a == b => Self::Exact(a),
            (Self::Exact(_), Self::Exact(_))
            | (Self::Top, Self::Exact(_) | Self::Top)
            | (Self::Exact(_), Self::Top) => Self::Top,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProvState {
    fn_ref: Vec<Prov<FnId>>,
    foreign_ref: Vec<Prov<zil_ir::body::ForeignId>>,
    task_transfer: Vec<Prov<bool>>,
}

impl ProvState {
    fn bottom(n: usize) -> Self {
        Self {
            fn_ref: vec![Prov::Bot; n],
            foreign_ref: vec![Prov::Bot; n],
            task_transfer: vec![Prov::Bot; n],
        }
    }

    fn entry(n: usize, param_count: usize) -> Self {
        let mut s = Self::bottom(n);
        for i in 0..param_count.min(n) {
            s.fn_ref[i] = Prov::Top;
            s.foreign_ref[i] = Prov::Top;
            s.task_transfer[i] = Prov::Top;
        }
        s
    }

    fn kill(&mut self, l: zil_ir::body::Local) {
        let i = l.index();
        if i < self.fn_ref.len() {
            self.fn_ref[i] = Prov::Top;
            self.foreign_ref[i] = Prov::Top;
            self.task_transfer[i] = Prov::Top;
        }
    }

    fn clear(&mut self, l: zil_ir::body::Local) {
        let i = l.index();
        if i < self.fn_ref.len() {
            self.fn_ref[i] = Prov::Bot;
            self.foreign_ref[i] = Prov::Bot;
            self.task_transfer[i] = Prov::Bot;
        }
    }

    fn join_from(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for i in 0..self.fn_ref.len() {
            let nf = self.fn_ref[i].join(other.fn_ref[i]);
            if nf != self.fn_ref[i] {
                self.fn_ref[i] = nf;
                changed = true;
            }
            let nfor = self.foreign_ref[i].join(other.foreign_ref[i]);
            if nfor != self.foreign_ref[i] {
                self.foreign_ref[i] = nfor;
                changed = true;
            }
            let nt = self.task_transfer[i].join(other.task_transfer[i]);
            if nt != self.task_transfer[i] {
                self.task_transfer[i] = nt;
                changed = true;
            }
        }
        changed
    }

    fn exact_foreign(&self, op: &zil_ir::body::Operand) -> Option<zil_ir::body::ForeignId> {
        use zil_ir::body::{Operand, PlaceRoot};
        let (Operand::Copy(p) | Operand::Move(p)) = op else {
            return None;
        };
        if !p.projections.is_empty() {
            return None;
        }
        let PlaceRoot::Local(l) = p.root else {
            return None;
        };
        match self.foreign_ref.get(l.index()).copied() {
            Some(Prov::Exact(fid)) => Some(fid),
            Some(Prov::Bot | Prov::Top) | None => None,
        }
    }
}

/// Identifies locals that are solely produced by `&mut place` and consumed
/// exclusively as direct arguments to `TaskPoll`, `TaskRequestCancel`, or
/// `TaskPollClose`. Because those intrinsics never replace the underlying
/// task's worker function, taking such an exclusive borrow preserves the
/// borrowed local's `task_transfer` provenance; every other `&mut` borrow
/// conservatively kills provenance.
fn compute_task_ops_only_refs(body: &zil_ir::body::Body) -> Vec<bool> {
    use zil_ir::body::{
        Callee, InstructionKind, Mutability, Operand, Place, PlaceRoot, Rvalue, Terminator,
    };

    let n = body.locals.len();
    let mut eligible = vec![true; n];
    for slot in eligible.iter_mut().take(body.param_count as usize) {
        *slot = false;
    }
    let disqualify_place = |p: &Place, eligible: &mut [bool]| {
        if let PlaceRoot::Local(l) = p.root
            && let Some(slot) = eligible.get_mut(l.index())
        {
            *slot = false;
        }
    };
    let disqualify_op = |op: &Operand, eligible: &mut [bool]| match op {
        Operand::Copy(p) | Operand::Move(p) => disqualify_place(p, eligible),
        Operand::Const(_) | Operand::Pooled(_) => {}
    };

    for block in &body.blocks {
        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    let is_direct_mut_ref = dest.projections.is_empty()
                        && matches!(
                            value,
                            Rvalue::Ref {
                                mutability: Mutability::Exclusive,
                                ..
                            }
                        );
                    if !is_direct_mut_ref {
                        disqualify_place(dest, &mut eligible);
                    }
                    match value {
                        Rvalue::Use(op)
                        | Rvalue::Unary { operand: op, .. }
                        | Rvalue::Convert { operand: op, .. }
                        | Rvalue::PtrCast { operand: op, .. }
                        | Rvalue::UnsizeDyn { operand: op, .. }
                        | Rvalue::ErrorUnion { value: op, .. } => {
                            disqualify_op(op, &mut eligible);
                        }
                        Rvalue::Binary { lhs, rhs, .. }
                        | Rvalue::PtrAdd {
                            ptr: lhs,
                            count: rhs,
                        } => {
                            disqualify_op(lhs, &mut eligible);
                            disqualify_op(rhs, &mut eligible);
                        }
                        Rvalue::Aggregate { operands, .. } => {
                            for f in operands {
                                disqualify_op(f, &mut eligible);
                            }
                        }
                        Rvalue::Ref { place, .. }
                        | Rvalue::Reserve { place, .. }
                        | Rvalue::SliceRef { place, .. }
                        | Rvalue::AddrOf { place, .. }
                        | Rvalue::Len(place)
                        | Rvalue::Discriminant(place)
                        | Rvalue::ErrorArm(place) => {
                            disqualify_place(place, &mut eligible);
                        }
                        Rvalue::FnRef(_) | Rvalue::ForeignFnRef(_) | Rvalue::StaticUtf(_) => {}
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    disqualify_place(place, &mut eligible);
                    disqualify_op(value, &mut eligible);
                    if let Some(slot) = eligible.get_mut(old.index()) {
                        *slot = false;
                    }
                }
                InstructionKind::Swap { left, right } => {
                    disqualify_place(left, &mut eligible);
                    disqualify_place(right, &mut eligible);
                }
                InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                    if !place.projections.is_empty() {
                        disqualify_place(place, &mut eligible);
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
        match &block.terminator {
            Terminator::Call {
                callee, args, dest, ..
            } => {
                disqualify_place(dest, &mut eligible);
                match callee {
                    Callee::Indirect(op) | Callee::DynSlot { object: op, .. } => {
                        disqualify_op(op, &mut eligible);
                    }
                    Callee::Closure { closure, .. } => {
                        disqualify_place(closure, &mut eligible);
                    }
                    Callee::Direct(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => {}
                }
                for arg in args {
                    disqualify_op(arg, &mut eligible);
                }
            }
            Terminator::Return { value } => {
                disqualify_op(value, &mut eligible);
            }
            Terminator::Assert { cond, .. } => {
                disqualify_op(cond, &mut eligible);
            }
            Terminator::Switch { discr, .. } => {
                disqualify_op(discr, &mut eligible);
            }
            Terminator::Goto { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }
    eligible
}

fn step_provenance_inst(
    state: &mut ProvState,
    kind: &zil_ir::body::InstructionKind,
    task_ops_only_refs: &[bool],
) {
    use zil_ir::body::{InstructionKind, Mutability, Operand, PlaceRoot, Projection, Rvalue};
    match kind {
        InstructionKind::Assign { dest, value } => {
            if let Rvalue::Ref {
                mutability: Mutability::Exclusive,
                place,
                ..
            } = value
                && let PlaceRoot::Local(rl) = place.root
            {
                let preserves_task_identity = dest.projections.is_empty()
                    && matches!(
                        dest.root,
                        PlaceRoot::Local(dl)
                        if task_ops_only_refs.get(dl.index()).copied().unwrap_or(false)
                    );
                if !preserves_task_identity {
                    state.kill(rl);
                }
            }
            let PlaceRoot::Local(dl) = dest.root else {
                return;
            };
            if !dest.projections.is_empty() {
                state.kill(dl);
                return;
            }
            let di = dl.index();
            match value {
                Rvalue::FnRef(fid) => {
                    state.fn_ref[di] = Prov::Exact(*fid);
                    state.foreign_ref[di] = Prov::Top;
                    state.task_transfer[di] = Prov::Top;
                }
                Rvalue::ForeignFnRef(for_id) => {
                    state.fn_ref[di] = Prov::Top;
                    state.foreign_ref[di] = Prov::Exact(*for_id);
                    state.task_transfer[di] = Prov::Top;
                }
                Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) => {
                    if let PlaceRoot::Local(sl) = src.root {
                        let si = sl.index();
                        if src.projections.is_empty() {
                            state.fn_ref[di] = state.fn_ref[si];
                            state.foreign_ref[di] = state.foreign_ref[si];
                            state.task_transfer[di] = state.task_transfer[si];
                        } else if matches!(src.projections.as_slice(), [Projection::ErrorArm(true)])
                        {
                            state.fn_ref[di] = Prov::Top;
                            state.foreign_ref[di] = Prov::Top;
                            state.task_transfer[di] = state.task_transfer[si];
                        } else {
                            state.kill(dl);
                        }
                    } else {
                        state.kill(dl);
                    }
                }
                Rvalue::ErrorUnion {
                    ok: true,
                    value: Operand::Copy(src) | Operand::Move(src),
                    ..
                } => {
                    if let PlaceRoot::Local(sl) = src.root
                        && src.projections.is_empty()
                    {
                        state.fn_ref[di] = Prov::Top;
                        state.foreign_ref[di] = Prov::Top;
                        state.task_transfer[di] = state.task_transfer[sl.index()];
                    } else {
                        state.kill(dl);
                    }
                }
                Rvalue::Use(_)
                | Rvalue::ErrorUnion { .. }
                | Rvalue::Ref { .. }
                | Rvalue::Reserve { .. }
                | Rvalue::SliceRef { .. }
                | Rvalue::AddrOf { .. }
                | Rvalue::PtrCast { .. }
                | Rvalue::PtrAdd { .. }
                | Rvalue::UnsizeDyn { .. }
                | Rvalue::Aggregate { .. }
                | Rvalue::Unary { .. }
                | Rvalue::Binary { .. }
                | Rvalue::Convert { .. }
                | Rvalue::Len(_)
                | Rvalue::Discriminant(_)
                | Rvalue::ErrorArm(_)
                | Rvalue::StaticUtf(_) => state.kill(dl),
            }
        }
        InstructionKind::Replace { place, value, old } => {
            let oi = old.index();
            if place.projections.is_empty()
                && let PlaceRoot::Local(pl) = place.root
            {
                let pi = pl.index();
                state.fn_ref[oi] = state.fn_ref[pi];
                state.foreign_ref[oi] = state.foreign_ref[pi];
                state.task_transfer[oi] = state.task_transfer[pi];
                if let Operand::Copy(src) | Operand::Move(src) = value
                    && src.projections.is_empty()
                    && let PlaceRoot::Local(sl) = src.root
                {
                    let si = sl.index();
                    state.fn_ref[pi] = state.fn_ref[si];
                    state.foreign_ref[pi] = state.foreign_ref[si];
                    state.task_transfer[pi] = state.task_transfer[si];
                } else {
                    state.kill(pl);
                }
            } else {
                state.kill(*old);
                if let PlaceRoot::Local(pl) = place.root {
                    state.kill(pl);
                }
            }
        }
        InstructionKind::Swap { left, right } => {
            if left.projections.is_empty()
                && right.projections.is_empty()
                && let (PlaceRoot::Local(ll), PlaceRoot::Local(rl)) = (left.root, right.root)
            {
                let li = ll.index();
                let ri = rl.index();
                state.fn_ref.swap(li, ri);
                state.foreign_ref.swap(li, ri);
                state.task_transfer.swap(li, ri);
            } else {
                if let PlaceRoot::Local(ll) = left.root {
                    state.kill(ll);
                }
                if let PlaceRoot::Local(rl) = right.root {
                    state.kill(rl);
                }
            }
        }
        InstructionKind::StorageLive(l) => state.clear(*l),
        InstructionKind::StorageDead(l) => state.kill(*l),
        InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
            if let PlaceRoot::Local(l) = place.root {
                state.kill(l);
            }
        }
        InstructionKind::ScopeEnter(_)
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

pub(crate) fn verify_fn_provenance(
    module: &Module,
    fn_id: FnId,
    func: &zil_ir::body::Function,
    transfer_reachable: bool,
) -> Result<(), CheckError> {
    use zil_ir::body::{Callee, IntrinsicOp, PlaceRoot, Terminator};

    let n_blocks = func.body.blocks.len();
    if n_blocks == 0 {
        return Ok(());
    }
    let needs_provenance = func.body.blocks.iter().any(|b| match &b.terminator {
        Terminator::Call {
            callee: Callee::Intrinsic(IntrinsicOp::ScopedCallback),
            ..
        } => true,
        Terminator::Call { .. }
        | Terminator::Goto { .. }
        | Terminator::Switch { .. }
        | Terminator::Return { .. }
        | Terminator::Assert { .. }
        | Terminator::Unreachable
        | Terminator::Trap(_) => false,
    });
    if !needs_provenance {
        return Ok(());
    }
    let _ = transfer_reachable;
    let n_locals = func.body.locals.len();
    let fail = |reason: &'static str| CheckError {
        function: fn_id,
        kind: CheckErrorKind::CertificateShape(reason),
    };

    let task_ops_only_refs = compute_task_ops_only_refs(&func.body);

    // 1. Forward fixed-point lattice propagation over the CFG.
    let mut in_states: Vec<Option<ProvState>> = vec![None; n_blocks];
    in_states[0] = Some(ProvState::entry(n_locals, func.body.param_count as usize));
    let mut worklist: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    worklist.push_back(0);

    let propagate = |succ: usize,
                     out: &ProvState,
                     in_states: &mut [Option<ProvState>],
                     worklist: &mut std::collections::VecDeque<usize>| {
        if succ >= n_blocks {
            return;
        }
        match &mut in_states[succ] {
            None => {
                in_states[succ] = Some(out.clone());
                worklist.push_back(succ);
            }
            Some(existing) => {
                if existing.join_from(out) {
                    worklist.push_back(succ);
                }
            }
        }
    };

    while let Some(bi) = worklist.pop_front() {
        let Some(mut state) = in_states[bi].clone() else {
            continue;
        };
        let block = &func.body.blocks[bi];
        for inst in &block.instructions {
            step_provenance_inst(&mut state, &inst.kind, &task_ops_only_refs);
        }
        match &block.terminator {
            Terminator::Goto { target } => {
                propagate(target.index(), &state, &mut in_states, &mut worklist);
            }
            Terminator::Switch {
                arms, otherwise, ..
            } => {
                for (_, t) in arms {
                    propagate(t.index(), &state, &mut in_states, &mut worklist);
                }
                propagate(otherwise.index(), &state, &mut in_states, &mut worklist);
            }
            Terminator::Assert { target, .. } => {
                propagate(target.index(), &state, &mut in_states, &mut worklist);
            }
            Terminator::Call {
                dest,
                target,
                cancel,
                ..
            } => {
                let mut normal_out = state.clone();
                if let PlaceRoot::Local(dl) = dest.root {
                    normal_out.kill(dl);
                }
                propagate(target.index(), &normal_out, &mut in_states, &mut worklist);
                if let Some(c) = cancel {
                    let mut cancel_out = state;
                    if let PlaceRoot::Local(dl) = dest.root {
                        cancel_out.kill(dl);
                    }
                    propagate(c.index(), &cancel_out, &mut in_states, &mut worklist);
                }
            }
            Terminator::Return { .. } | Terminator::Unreachable | Terminator::Trap(_) => {}
        }
    }

    // 2. Verify every reachable call site against the converged per-path provenance state.
    for (bi, block) in func.body.blocks.iter().enumerate() {
        let Some(mut state) = in_states[bi].clone() else {
            continue;
        };
        for inst in &block.instructions {
            step_provenance_inst(&mut state, &inst.kind, &task_ops_only_refs);
        }
        let Terminator::Call { callee, args, .. } = &block.terminator else {
            continue;
        };
        match callee {
            Callee::Intrinsic(IntrinsicOp::ScopedCallback) => {
                use zil_ir::body::{ForeignAbi, IntTy, OpaqueTy, TyKind};
                for slot_idx in [0usize, 1usize] {
                    let Some(arg) = args.get(slot_idx) else {
                        return Err(fail(
                            "c_with_callback missing register/close provider argument",
                        ));
                    };
                    let Some(for_id) = state.exact_foreign(arg) else {
                        return Err(fail(
                            "c_with_callback requires path-unique statically known extern callback provider",
                        ));
                    };
                    let Some(fdecl) = module.foreigns.get(for_id.index()) else {
                        return Err(fail("c_with_callback references unknown ForeignId"));
                    };
                    if fdecl.abi != ForeignAbi::C {
                        return Err(fail("c_with_callback provider must use C ABI"));
                    }
                    let is_handle = |tid| {
                        matches!(
                            module.tys.get(tid),
                            Some(TyKind::Opaque(OpaqueTy::ForeignHandle))
                        )
                    };
                    if slot_idx == 0 {
                        let reg_ok = fdecl.params.len() == 2
                            && is_handle(fdecl.params[1])
                            && is_handle(fdecl.result)
                            && matches!(
                                module.tys.get(fdecl.params[0]),
                                Some(TyKind::Opaque(OpaqueTy::ForeignCallback { params, result }))
                                    if params.len() == 2
                                        && is_handle(params[0])
                                        && matches!(module.tys.get(params[1]), Some(TyKind::Int(IntTy::I32)))
                                        && matches!(module.tys.get(*result), Some(TyKind::Int(IntTy::I64)))
                            );
                        if !reg_ok {
                            return Err(fail(
                                "c_with_callback register provider signature mismatch",
                            ));
                        }
                    } else {
                        let close_ok = fdecl.params.len() == 1
                            && is_handle(fdecl.params[0])
                            && matches!(module.tys.get(fdecl.result), Some(TyKind::Unit));
                        if !close_ok {
                            return Err(fail("c_with_callback close provider signature mismatch"));
                        }
                    }
                }
            }
            Callee::Foreign(_) => {}
            Callee::Direct(_)
            | Callee::Indirect(_)
            | Callee::Closure { .. }
            | Callee::DynSlot { .. }
            | Callee::Intrinsic(_) => {}
        }
    }
    Ok(())
}
