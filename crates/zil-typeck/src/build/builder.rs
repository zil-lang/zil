use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PlaceRootId {
    Local(LocalId),
    Capture(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum NestedMutAccessKind {
    ClosureCall,
    PoolMut,
}

impl<'m, 'c, 'a, 'e> Builder<'m, 'c, 'a, 'e> {
    pub(super) fn new(
        mono: &'m mut Mono<'c, 'a, 'e>,
        owner_fn: FnRef,
        thir: &ThirFn,
        subst: Vec<Ty>,
        scope_addrs: Vec<ScopeAddr>,
        scope_eq: Vec<u32>,
        sig: FnSig,
    ) -> Self {
        let mut b = Builder {
            mono,
            owner_fn,
            subst,
            scope_addrs,
            scope_eq,
            param_scope_arenas: HashMap::new(),
            param_task_scopes: HashMap::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            cur: BlockId(0),
            map: vec![None; thir.locals.len()],
            frames: vec![Frame {
                task_scope: None,
                cleanups: Vec::new(),
                temps: Vec::new(),
            }],
            loops: Vec::new(),
            ret: None,
            sig,
            locals_info: Vec::new(),
            param_locals: Vec::new(),
            captures: Vec::new(),
            closure_id: None,
            auto_drops: HashSet::new(),
            eval_relations: Vec::new(),
            failed: false,
            reported_exhaustive: false,
            in_defer_unwind: false,
        };
        b.cur = b.new_block(Span::default());
        b
    }

    pub(super) fn resolve_scope_addr(&self, spec: ScopeAddrSpec) -> ScopeAddr {
        resolve_scope_addr_spec(spec, &self.scope_addrs)
    }

    pub(super) fn record_eval(&mut self, parent_span: Span, ordinal: u32) {
        let len = self.blocks[self.cur.index()].instructions.len();
        if let Some(last) = len.checked_sub(1) {
            let at = OpLocation {
                block: self.cur,
                instruction: Some(last as u32),
            };
            self.eval_relations.push(SourceRelation::Evaluation {
                node: NodeId(u32::try_from(parent_span.start).unwrap_or(u32::MAX)),
                ordinal,
                at,
            });
        }
    }

    /// True when evaluating `e` cannot mutate any local variable or memory
    /// (pure reads/constants/arithmetic), so earlier operands do not need to be
    /// snapshotted before evaluating `e`.
    pub(super) fn expr_is_pure_read(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_) => true,
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. }
            | ExprKind::Unary { operand: base, .. }
            | ExprKind::Convert { operand: base }
            | ExprKind::PtrCast { operand: base }
            | ExprKind::Len(base) => Self::expr_is_pure_read(base),
            ExprKind::Binary { lhs, rhs, .. } => {
                Self::expr_is_pure_read(lhs) && Self::expr_is_pure_read(rhs)
            }
            ExprKind::Index { base, index } => {
                Self::expr_is_pure_read(base) && Self::expr_is_pure_read(index)
            }
            ExprKind::PtrAdd { ptr, count } => {
                Self::expr_is_pure_read(ptr) && Self::expr_is_pure_read(count)
            }
            ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::ScopePlace { .. }
            | ExprKind::ScopeTryPlace { .. }
            | ExprKind::UnsizeDyn { .. }
            | ExprKind::PoolNew
            | ExprKind::PoolPut { .. }
            | ExprKind::PoolGet { .. }
            | ExprKind::PoolRemove { .. }
            | ExprKind::PoolLen { .. }
            | ExprKind::ForClose { .. }
            | ExprKind::CellNew { .. }
            | ExprKind::CellGet { .. }
            | ExprKind::CellSet { .. }
            | ExprKind::CellReplace { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Call { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::Closure { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Block(_)
            | ExprKind::LabeledBlock(_)
            | ExprKind::UnsafeBlock(_)
            | ExprKind::SyncBlock(_)
            | ExprKind::ScopeMerge { .. }
            | ExprKind::SerialBlock { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Select { .. }
            | ExprKind::While { .. }
            | ExprKind::Loop(_)
            | ExprKind::Break(..)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => false,
        }
    }

    /// True when evaluating `e` can neither mutate storage nor move out of an existing place.
    /// Keeps operand evaluation strictly linear (`O(n)`) while guaranteeing that earlier
    /// `Copy` reads (e.g. `triple(g.n, g, 0)`) are snapshotted before any later `Move`.
    pub(super) fn expr_is_pure_non_moving_read(&mut self, e: &Expr) -> bool {
        if !Self::expr_is_pure_read(e) {
            return false;
        }
        if is_place(&e.kind) {
            let ty = self.ty(e.ty, e.span);
            if self.class(ty) != ValueClass::Copy {
                return false;
            }
        }
        true
    }

    pub(super) fn snapshot_operand(&mut self, expr: &Expr, op: Operand) -> Operand {
        match op {
            Operand::Const(_) | Operand::Pooled(_) => op,
            Operand::Copy(_) => {
                let ty = self.ty(expr.ty, expr.span);
                let t = self.temp(ty);
                self.assign(Place::local(t), Rvalue::Use(op), expr.span);
                Operand::Copy(Place::local(t))
            }
            Operand::Move(_) => {
                let ty = self.ty(expr.ty, expr.span);
                let t = self.temp(ty);
                self.assign(Place::local(t), Rvalue::Use(op), expr.span);
                Operand::Move(Place::local(t))
            }
        }
    }

    fn eval_operands_inner(&mut self, exprs: &[Expr], record_span: Option<Span>) -> Vec<Operand> {
        let last_effect = exprs
            .iter()
            .rposition(|e| !self.expr_is_pure_non_moving_read(e));
        let mut out = Vec::with_capacity(exprs.len());
        for (i, expr) in exprs.iter().enumerate() {
            let mut op = self.operand(expr);
            let later_exists = i + 1 < exprs.len();
            let later_may_effect = last_effect.is_some_and(|m| m > i);
            if is_place(&expr.kind)
                && (later_may_effect || (later_exists && matches!(op, Operand::Move(_))))
            {
                op = self.snapshot_operand(expr, op);
            }
            out.push(op);
            if let Some(parent_span) = record_span {
                self.record_eval(parent_span, i as u32);
            }
        }
        out
    }

    /// Evaluates `exprs` in the permutation given by `eval_order`, scattering the resulting
    /// operands back into layout/declaration order (`0..exprs.len()`).
    pub(super) fn eval_operands_ordered(
        &mut self,
        parent_span: Span,
        exprs: &[Expr],
        eval_order: &[u32],
    ) -> Vec<Operand> {
        if eval_order.is_empty() || eval_order.len() != exprs.len() {
            return self.eval_operands(parent_span, exprs);
        }
        let last_effect = eval_order
            .iter()
            .rposition(|&idx| !self.expr_is_pure_non_moving_read(&exprs[idx as usize]));
        let mut slots: Vec<Option<Operand>> = vec![None; exprs.len()];
        for (step, &slot_idx) in eval_order.iter().enumerate() {
            let expr = &exprs[slot_idx as usize];
            let mut op = self.operand(expr);
            let later_exists = step + 1 < eval_order.len();
            let later_may_effect = last_effect.is_some_and(|m| m > step);
            if is_place(&expr.kind)
                && (later_may_effect || (later_exists && matches!(op, Operand::Move(_))))
            {
                op = self.snapshot_operand(expr, op);
            }
            slots[slot_idx as usize] = Some(op);
            self.record_eval(parent_span, step as u32);
        }
        slots
            .into_iter()
            .map(|s| s.expect("every record field evaluated once"))
            .collect()
    }

    pub(super) fn eval_operand_before(&mut self, expr: &Expr, later: &[Expr]) -> Operand {
        let op = self.operand(expr);
        let later_exists = !later.is_empty();
        let later_may_effect = later.iter().any(|e| !self.expr_is_pure_non_moving_read(e));
        if is_place(&expr.kind)
            && (later_may_effect || (later_exists && matches!(op, Operand::Move(_))))
        {
            self.snapshot_operand(expr, op)
        } else {
            op
        }
    }

    pub(super) fn eval_operands(&mut self, parent_span: Span, exprs: &[Expr]) -> Vec<Operand> {
        self.eval_operands_inner(exprs, Some(parent_span))
    }

    pub(super) fn eval_operands_plain(&mut self, exprs: &[Expr]) -> Vec<Operand> {
        self.eval_operands_inner(exprs, None)
    }

    pub(super) fn tys(&self) -> &zil_ir::body::TyTable {
        &self.mono.module.tys
    }

    fn owner_scope_addr_specs(&self) -> Vec<ScopeAddrSpec> {
        let n = self.mono.items.func(self.owner_fn).region_params.len();
        let len = n.max(self.scope_addrs.len());
        if len == 0 {
            return Vec::new();
        }
        (0..len)
            .map(|i| {
                ScopeAddrSpec::Concrete(
                    self.scope_addrs
                        .get(i)
                        .copied()
                        .unwrap_or(ScopeAddr::Native),
                )
            })
            .collect()
    }

    pub(super) fn ty(&mut self, ty: Ty, span: Span) -> TyId {
        let mut t = self.mono.types.subst(ty, &self.subst);
        let specs = self.owner_scope_addr_specs();
        if !specs.is_empty() {
            t = self.mono.types.subst_scope_addrs(t, &specs);
        }
        if !self.scope_addrs.is_empty() || !self.scope_eq.is_empty() {
            t = self.mono.types.bind_closure_owner_scope_ctx(
                t,
                self.owner_fn,
                &self.scope_addrs,
                &self.scope_eq,
            );
        }
        match self.mono.lower_ty(t, span) {
            Some(t) => t,
            None => {
                self.failed = true;
                self.mono.module.tys.intern(TyKind::Unit)
            }
        }
    }

    pub(super) fn closed(&mut self, ty: Ty) -> Ty {
        let mut t = self.mono.types.subst(ty, &self.subst);
        let specs = self.owner_scope_addr_specs();
        if !specs.is_empty() {
            t = self.mono.types.subst_scope_addrs(t, &specs);
        }
        if !self.scope_addrs.is_empty() || !self.scope_eq.is_empty() {
            t = self.mono.types.bind_closure_owner_scope_ctx(
                t,
                self.owner_fn,
                &self.scope_addrs,
                &self.scope_eq,
            );
        }
        let t = self.mono.resolve_opaque_ty(t);
        self.mono.items.normalize_ty(t, self.mono.types)
    }

    pub(super) fn append_compact_closure_arena_captures(
        &mut self,
        operands: &mut Vec<Operand>,
        span: Span,
    ) {
        let owner_region_count = self.mono.items.func(self.owner_fn).region_params.len() as u32;
        for (r_idx, _addr) in compact_closure_arena_regions(owner_region_count, &self.scope_addrs) {
            let op = self.scope_target_ref_operand(ScopeTarget::ParamArena(r_idx), false, span);
            operands.push(op);
        }
    }

    pub(super) fn new_block(&mut self, span: Span) -> BlockId {
        let id = BlockId::from_index(self.blocks.len());
        self.blocks.push(Block {
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
            terminator_span: span,
        });
        id
    }

    pub(super) fn push(&mut self, kind: InstructionKind, span: Span) {
        self.blocks[self.cur.index()]
            .instructions
            .push(Instruction { kind, span });
    }

    /// Ends the current block; code after it lands in a fresh block that is
    /// pruned unless something jumps to it.
    pub(super) fn terminate(&mut self, term: Terminator, span: Span) {
        let block = &mut self.blocks[self.cur.index()];
        block.terminator = term;
        block.terminator_span = span;
        self.cur = self.new_block(span);
    }

    pub(super) fn goto(&mut self, target: BlockId, span: Span) {
        self.terminate(Terminator::Goto { target }, span);
    }

    pub(super) fn temp(&mut self, ty: TyId) -> Local {
        let l = Local::from_index(self.locals.len());
        self.locals.push(LocalDecl { ty, name: None });
        if self.needs_cleanup(ty)
            && let Some(f) = self.frames.last_mut()
        {
            f.temps.push(l);
        }
        l
    }

    pub(super) fn class(&self, ty: TyId) -> ValueClass {
        self.tys().class(ty, &ParamEnv::default())
    }

    pub(super) fn use_place(&self, place: Place, ty: TyId) -> Operand {
        match self.class(ty) {
            ValueClass::Copy => Operand::Copy(place),
            ValueClass::Affine | ValueClass::NotValue => Operand::Move(place),
        }
    }

    pub(super) fn bind_local(&mut self, l: LocalId, info: &LocalInfo) -> Local {
        let ty = self.ty(info.ty, info.span);
        let local = Local::from_index(self.locals.len());
        self.locals.push(LocalDecl {
            ty,
            name: Some(info.name.clone()),
        });
        self.map[l.0 as usize] = Some(local);
        local
    }

    pub(super) fn local(&self, l: LocalId) -> Local {
        // Every THIR local is bound before use by construction of the
        // builder (parameters on entry, patterns before their scope).
        self.map[l.0 as usize].unwrap_or(Local(u32::MAX))
    }

    pub(super) fn enter_frame(&mut self) {
        self.frames.push(Frame {
            task_scope: None,
            cleanups: Vec::new(),
            temps: Vec::new(),
        });
    }

    pub(super) fn task_scope_target_ref_operand(
        &mut self,
        target: TaskScopeTarget,
        span: Span,
    ) -> Operand {
        match target {
            TaskScopeTarget::Local(lid) => {
                let local = self.local(lid);
                let pointee = self.locals[local.index()].ty;
                let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                    region: Region::Static,
                    mutability: Mutability::Exclusive,
                    pointee,
                });
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: Place::local(local),
                    },
                    span,
                );
                Operand::Move(Place::local(tmp))
            }
            TaskScopeTarget::Param(r_idx) => {
                let Some(&param_local) = self.param_task_scopes.get(&r_idx) else {
                    self.failed = true;
                    return Operand::Const(ConstValue::Unit);
                };
                let ref_ty = self.locals[param_local.index()].ty;
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Exclusive,
                        place: Place::local(param_local).deref(),
                    },
                    span,
                );
                Operand::Move(Place::local(tmp))
            }
        }
    }

    pub(super) fn emit_task_scope_exit(&mut self, ts_local: Local, cancel: bool, span: Span) {
        let pointee = self.locals[ts_local.index()].ty;
        let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            pointee,
        });
        let sref = self.temp(ref_ty);
        self.assign(
            Place::local(sref),
            Rvalue::Ref {
                region: Region::Static,
                mutability: Mutability::Exclusive,
                place: Place::local(ts_local),
            },
            span,
        );
        let unit_ty = self.mono.module.tys.intern(TyKind::Unit);
        let dummy = self.temp(unit_ty);
        let next = self.new_block(span);
        let op = if cancel {
            IntrinsicOp::TaskScopeCancelWait
        } else {
            IntrinsicOp::TaskScopeWait
        };
        let cancel_blk = if !cancel && !self.in_defer_unwind {
            Some(self.build_cancel_block(span))
        } else {
            None
        };
        self.terminate(
            Terminator::Call {
                callee: Callee::Intrinsic(op),
                args: vec![Operand::Move(Place::local(sref))],
                dest: Place::local(dummy),
                target: next,
                cancel: cancel_blk,
            },
            span,
        );
        self.cur = next;
    }

    pub(super) fn needs_cleanup(&self, ty: TyId) -> bool {
        self.tys().needs_cleanup(ty, &ParamEnv::default())
    }

    pub(super) fn push_auto_drop(&mut self, local: Local, span: Span) {
        let ty = self.locals[local.index()].ty;
        if self.needs_cleanup(ty) {
            let idx = self.blocks[self.cur.index()].instructions.len();
            self.push(
                InstructionKind::Drop {
                    place: Place::local(local),
                },
                span,
            );
            self.auto_drops.insert((self.cur, idx));
        }
    }

    pub(super) fn emit_merge_rollback(
        &mut self,
        target: ScopeTarget,
        lane_local: Local,
        addr: ScopeAddr,
        span: Span,
    ) {
        let arena_op = self.scope_target_ref_operand(target, true, span);
        let unit_ty = self.mono.module.tys.intern(TyKind::Unit);
        let dummy = self.temp(unit_ty);
        let next = self.new_block(span);
        self.terminate(
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::ScopeMergeRollback { addr }),
                args: vec![arena_op, Operand::Move(Place::local(lane_local))],
                dest: Place::local(dummy),
                target: next,
                cancel: None,
            },
            span,
        );
        self.cur = next;
        self.push(InstructionKind::StorageDead(lane_local), span);
    }

    pub(super) fn resolve_for_close_plan(&mut self, ty: Ty, span: Span) -> Option<ForClosePlan> {
        let closed_ty = self.closed(ty);
        // `spec/async.md §8`: `for` auto-closes an owned iterator if and only if its
        // concrete type implements canonical `std.iter.Close` (including conditional
        // adapter impls such as `impl<...> Close for Map<I, O, F> where I: Close`).
        match self
            .mono
            .items
            .resolve_std_iter_close_checked(closed_ty, &[], self.mono.types)
        {
            crate::items::TraitMatchOutcome::Matched((close_fn, args)) => Some(ForClosePlan {
                close_fn,
                args,
                scope_addrs: Vec::new(),
            }),
            crate::items::TraitMatchOutcome::NotMatched => None,
            crate::items::TraitMatchOutcome::DepthExceeded => {
                self.mono.diags.push(diag::limit(
                    "trait resolution depth limit exceeded while resolving `std.iter.Close` for monomorphized `for` loop iterator",
                    span,
                ));
                self.failed = true;
                None
            }
        }
    }

    pub(super) fn emit_for_close(
        &mut self,
        iter_local: Local,
        plan: &ForClosePlan,
        cancel_frame_limit: usize,
        span: Span,
    ) {
        let closed: Vec<Ty> = plan.args.iter().map(|t| self.closed(*t)).collect();
        let closed_scope_addrs: Vec<ScopeAddr> = plan
            .scope_addrs
            .iter()
            .map(|a| self.resolve_scope_addr(*a))
            .collect();
        let Some(f) = self.mono.instance_scoped_with_sharing(
            plan.close_fn,
            closed,
            closed_scope_addrs,
            &[],
            &self.scope_eq,
            &[],
            None,
            span,
        ) else {
            self.failed = true;
            return;
        };
        let unit_ty = self.mono.module.tys.intern(TyKind::Unit);
        let dummy = self.temp(unit_ty);
        let next = self.new_block(span);
        // Conservatively emit a cancel edge for any non-defer `close(self)`;
        // `prune_non_suspending_cancel_edges` strips it if `f` does not suspend.
        let cancel = if !self.in_defer_unwind {
            Some(self.build_cancel_block_below(cancel_frame_limit, span))
        } else {
            None
        };
        self.terminate(
            Terminator::Call {
                callee: Callee::Direct(f),
                args: vec![Operand::Move(Place::local(iter_local))],
                dest: Place::local(dummy),
                target: next,
                cancel,
            },
            span,
        );
        self.cur = next;
    }

    fn is_async_task_local(&self, local: Local) -> bool {
        matches!(
            self.tys().kind(self.locals[local.index()].ty),
            TyKind::Opaque(OpaqueTy::AsyncTask { .. })
        )
    }

    pub(super) fn exit_frame(&mut self, span: Span) {
        let has_ts = self.frames.last().and_then(|f| f.task_scope);
        let mut hoisted_tasks: HashSet<Local> = HashSet::new();
        if let Some(ts) = has_ts {
            if let Some(frame) = self.frames.last() {
                let task_temps: Vec<Local> = frame
                    .temps
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&l| self.is_async_task_local(l))
                    .collect();
                let task_locals: Vec<Local> = frame
                    .cleanups
                    .iter()
                    .rev()
                    .filter_map(|item| {
                        if let FrameCleanup::Local(l) = item
                            && self.is_async_task_local(*l)
                        {
                            Some(*l)
                        } else {
                            None
                        }
                    })
                    .collect();
                for t in task_temps {
                    self.push_auto_drop(t, span);
                    hoisted_tasks.insert(t);
                }
                for l in task_locals {
                    self.push_auto_drop(l, span);
                    self.push(InstructionKind::StorageDead(l), span);
                    hoisted_tasks.insert(l);
                }
            }
            self.emit_task_scope_exit(ts, false, span);
        }
        if let Some(frame) = self.frames.pop() {
            let remaining_frames = self.frames.len();
            for t in frame.temps.into_iter().rev() {
                if !hoisted_tasks.contains(&t) {
                    self.push_auto_drop(t, span);
                }
            }
            for item in frame.cleanups.into_iter().rev() {
                match item {
                    FrameCleanup::Local(l) => {
                        if !hoisted_tasks.contains(&l) {
                            self.push_auto_drop(l, span);
                            self.push(InstructionKind::StorageDead(l), span);
                        }
                    }
                    FrameCleanup::TaskScopeDrop(l) => {
                        self.push_auto_drop(l, span);
                        self.push(InstructionKind::StorageDead(l), span);
                    }
                    FrameCleanup::Defer(e) => {
                        self.effect(&e);
                    }
                    FrameCleanup::UnsafeExit => {
                        self.push(InstructionKind::UnsafeExit, span);
                    }
                    FrameCleanup::SyncExit => {
                        self.push(InstructionKind::SyncExit, span);
                    }
                    FrameCleanup::SerialExit(exec) => {
                        self.push(InstructionKind::SerialExit { exec }, span);
                    }
                    FrameCleanup::MergeRollback { .. } => {}
                    FrameCleanup::ForClose { iter_local, plan } => {
                        self.emit_for_close(iter_local, &plan, remaining_frames, span);
                    }
                }
            }
        }
    }

    /// Storage ends for every frame deeper than `depth`, without popping
    /// them (a jump out of nested scopes). When unwinding to depth 0 (function
    /// exit), owning parameters are also dropped in reverse order.
    pub(super) fn build_cancel_block(&mut self, span: Span) -> BlockId {
        self.build_cancel_block_below(self.frames.len(), span)
    }

    pub(super) fn build_cancel_block_below(&mut self, frame_limit: usize, span: Span) -> BlockId {
        let cancel_blk = self.new_block(span);
        let saved = self.cur;
        self.cur = cancel_blk;
        self.unwind_to_range(0, frame_limit, true, true, span);
        if let Some(r) = self.ret {
            self.push_auto_drop(r, span);
        }
        self.terminate(Terminator::Trap(zil_ir::body::TrapKind::Cancel), span);
        self.cur = saved;
        cancel_blk
    }

    pub(super) fn unwind_to(&mut self, depth: usize, span: Span) {
        self.unwind_to_range(depth, self.frames.len(), false, false, span);
    }

    pub(super) fn unwind_to_failure(&mut self, depth: usize, span: Span) {
        self.unwind_to_range(depth, self.frames.len(), false, true, span);
    }

    pub(super) fn unwind_to_range(
        &mut self,
        depth: usize,
        upper: usize,
        is_cancel: bool,
        cancel_tasks: bool,
        span: Span,
    ) {
        let upper = upper.min(self.frames.len());
        let depth = depth.min(upper);
        let frames: Vec<_> = (depth..upper)
            .rev()
            .map(|idx| {
                let f = &self.frames[idx];
                (idx, f.task_scope, f.temps.clone(), f.cleanups.clone())
            })
            .collect();
        for (frame_idx, task_scope, temps, cleanups) in frames {
            let mut hoisted_tasks: HashSet<Local> = HashSet::new();
            if let Some(ts) = task_scope {
                for &t in temps.iter().rev() {
                    if self.is_async_task_local(t) {
                        self.push_auto_drop(t, span);
                        hoisted_tasks.insert(t);
                    }
                }
                for item in cleanups.iter().rev() {
                    if let FrameCleanup::Local(l) = item
                        && self.is_async_task_local(*l)
                    {
                        self.push_auto_drop(*l, span);
                        self.push(InstructionKind::StorageDead(*l), span);
                        hoisted_tasks.insert(*l);
                    }
                }
                let saved_defer = self.in_defer_unwind;
                self.in_defer_unwind = true;
                self.emit_task_scope_exit(ts, cancel_tasks, span);
                self.in_defer_unwind = saved_defer;
            }
            for t in temps.into_iter().rev() {
                if !hoisted_tasks.contains(&t) {
                    self.push_auto_drop(t, span);
                }
            }
            for item in cleanups.into_iter().rev() {
                match item {
                    FrameCleanup::Local(l) => {
                        if !hoisted_tasks.contains(&l) {
                            self.push_auto_drop(l, span);
                            self.push(InstructionKind::StorageDead(l), span);
                        }
                    }
                    FrameCleanup::TaskScopeDrop(l) => {
                        self.push_auto_drop(l, span);
                        self.push(InstructionKind::StorageDead(l), span);
                    }
                    FrameCleanup::Defer(e) => {
                        if !self.in_defer_unwind {
                            self.in_defer_unwind = true;
                            self.effect(&e);
                            self.in_defer_unwind = false;
                        }
                    }
                    FrameCleanup::UnsafeExit => {
                        self.push(InstructionKind::UnsafeExit, span);
                    }
                    FrameCleanup::SyncExit => {
                        self.push(InstructionKind::SyncExit, span);
                    }
                    FrameCleanup::SerialExit(exec) => {
                        self.push(InstructionKind::SerialExit { exec }, span);
                    }
                    FrameCleanup::MergeRollback {
                        target,
                        lane_local,
                        addr,
                    } => {
                        self.emit_merge_rollback(target, lane_local, addr, span);
                    }
                    FrameCleanup::ForClose { iter_local, plan } => {
                        if !is_cancel {
                            self.emit_for_close(iter_local, &plan, frame_idx, span);
                        }
                    }
                }
            }
        }
        if depth == 0 {
            let params: Vec<Local> = self.param_locals.iter().rev().copied().collect();
            for p in params {
                if p == Local(0)
                    && let FnRole::Abandon(role_adt) | FnRole::LinearMethod(role_adt) =
                        self.sig.role
                    && let Some(&TyKind::Adt { adt, args }) =
                        self.tys().get(self.locals[p.index()].ty)
                    && adt == role_adt
                {
                    let fields: Vec<(FieldRef, TyId)> = {
                        let tys = self.tys();
                        let def = tys.adt(adt);
                        let variant = VariantIdx(0);
                        def.variant(variant)
                            .map(|v| {
                                (0..v.fields.len())
                                    .filter_map(|fi| {
                                        let field = FieldIdx::from_index(fi);
                                        let fty = tys.field_ty(adt, variant, field, args)?;
                                        Some((
                                            FieldRef {
                                                adt,
                                                variant,
                                                field,
                                                args,
                                            },
                                            fty,
                                        ))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    for (fref, fty) in fields.into_iter().rev() {
                        if self.needs_cleanup(fty) {
                            let idx = self.blocks[self.cur.index()].instructions.len();
                            self.push(
                                InstructionKind::Drop {
                                    place: Place::local(p).field(fref),
                                },
                                span,
                            );
                            self.auto_drops.insert((self.cur, idx));
                        }
                    }
                    continue;
                }
                self.push_auto_drop(p, span);
            }
            if let Some(cid) = self.closure_id
                && self
                    .tys()
                    .closure(cid)
                    .is_some_and(|c| c.kind == zil_ir::body::ClosureKind::FnOnce)
            {
                for ci in (0..self.captures.len()).rev() {
                    let ty = self.captures[ci];
                    if self.needs_cleanup(ty) {
                        let idx = self.blocks[self.cur.index()].instructions.len();
                        self.push(
                            InstructionKind::Drop {
                                place: Place::capture(ci as u32),
                            },
                            span,
                        );
                        self.auto_drops.insert((self.cur, idx));
                    }
                }
            }
        }
    }

    pub(super) fn declare(&mut self, l: Local, span: Span) {
        self.push(InstructionKind::StorageLive(l), span);
        let is_task_scope = matches!(
            self.tys().kind(self.locals[l.index()].ty),
            TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. })
        );
        if let Some(f) = self.frames.last_mut() {
            if is_task_scope {
                f.task_scope = Some(l);
                f.cleanups.push(FrameCleanup::TaskScopeDrop(l));
            } else {
                f.cleanups.push(FrameCleanup::Local(l));
            }
        }
    }

    pub(super) fn function(&mut self, thir: &ThirFn) {
        // Parameters are locals 0..n and live on entry.
        for (i, p) in thir.params.iter().enumerate() {
            let info = &thir.locals[p.0 as usize];
            let ty = self.sig.params.get(i).copied().unwrap_or(self.sig.result);
            let local = Local::from_index(self.locals.len());
            self.locals.push(LocalDecl {
                ty,
                name: Some(info.name.clone()),
            });
            self.map[p.0 as usize] = Some(local);
            self.param_locals.push(local);
        }
        // Bind hidden scope-arena and task-scope parameters appended by `instance_scoped`.
        if self.sig.params.len() > thir.params.len() {
            let decl = self.mono.items.func(self.owner_fn);
            let region_count = decl.region_params.len() as u32;
            let placing = decl.placing_scope_params.clone();
            let task_scopes = decl.task_scope_params.clone();
            let mut next_param = thir.params.len();
            for r_idx in 0..region_count {
                let addr = self
                    .scope_addrs
                    .get(r_idx as usize)
                    .copied()
                    .unwrap_or(ScopeAddr::Native);
                if (placing.contains(&r_idx) || addr != ScopeAddr::Native)
                    && let Some(&ty) = self.sig.params.get(next_param)
                {
                    let local = Local::from_index(self.locals.len());
                    self.locals.push(LocalDecl {
                        ty,
                        name: Some(format!("__scope_arena_{r_idx}")),
                    });
                    self.param_locals.push(local);
                    self.param_scope_arenas.insert(r_idx, local);
                    next_param += 1;
                }
            }
            for r_idx in task_scopes {
                if let Some(&ty) = self.sig.params.get(next_param) {
                    let local = Local::from_index(self.locals.len());
                    self.locals.push(LocalDecl {
                        ty,
                        name: Some(format!("__task_scope_param_{r_idx}")),
                    });
                    self.param_locals.push(local);
                    self.param_task_scopes.insert(r_idx, local);
                    next_param += 1;
                }
            }
        }
        let unit = self.tys().lookup(&TyKind::Unit);
        if Some(self.sig.result) != unit {
            let r = Local::from_index(self.locals.len());
            self.locals.push(LocalDecl {
                ty: self.sig.result,
                name: None,
            });
            self.ret = Some(r);
        }
        if self.closure_id.is_some() {
            let owner_region_count = self.mono.items.func(self.owner_fn).region_params.len() as u32;
            let compact_regions =
                compact_closure_arena_regions(owner_region_count, &self.scope_addrs);
            if !compact_regions.is_empty() && self.captures.len() >= compact_regions.len() {
                let base = self.captures.len() - compact_regions.len();
                for (k, (r_idx, _addr)) in compact_regions.iter().enumerate() {
                    let cap_idx = (base + k) as u32;
                    let ty = self.captures[cap_idx as usize];
                    let local = self.temp(ty);
                    self.assign(
                        Place::local(local),
                        Rvalue::Use(Operand::Copy(Place::capture(cap_idx))),
                        thir.body.span,
                    );
                    self.param_scope_arenas.insert(*r_idx, local);
                }
            }
        }
        self.locals_info = thir.locals.clone();
        self.effect(&thir.body);
        let span = thir.body.span;
        if self.ret.is_none() {
            self.unwind_to(0, span);
            self.terminate(
                Terminator::Return {
                    value: Operand::Const(ConstValue::Unit),
                },
                span,
            );
        } else {
            self.terminate(Terminator::Unreachable, span);
        }
    }

    pub(super) fn finish(mut self) -> (Body, Vec<SourceRelation>) {
        if self.failed {
            self.blocks.clear();
            self.eval_relations.clear();
        }
        let mut body = Body {
            param_count: self.sig.params.len() as u32,
            locals: std::mem::take(&mut self.locals),
            captures: std::mem::take(&mut self.captures),
            closure: self.closure_id,
            result: self.sig.result,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: std::mem::take(&mut self.blocks),
        };
        let mut eval_rels = Vec::new();
        if !self.failed {
            crate::drop_elab::elaborate(&mut body, &mut self.mono.module.tys, &self.auto_drops);
            let (blocks, remap) = prune(body.blocks);
            body.blocks = blocks;
            for rel in self.eval_relations {
                if let SourceRelation::Evaluation { node, ordinal, at } = rel
                    && let Some(&new_block) = remap.get(at.block.index())
                    && new_block.0 != u32::MAX
                {
                    let max_inst = body.blocks[new_block.index()].instructions.len();
                    let instruction = at.instruction.and_then(|idx| {
                        if max_inst == 0 {
                            None
                        } else {
                            Some(idx.min((max_inst - 1) as u32))
                        }
                    });
                    eval_rels.push(SourceRelation::Evaluation {
                        node,
                        ordinal,
                        at: OpLocation {
                            block: new_block,
                            instruction,
                        },
                    });
                }
            }
        }
        (body, eval_rels)
    }

    // ---- constants ---------------------------------------------------------

    pub(super) fn constant(&mut self, lit: Lit, ty: TyId, span: Span) -> Operand {
        let c = match (lit, self.tys().kind(ty).clone()) {
            (Lit::Unit, _) => ConstValue::Unit,
            (Lit::Bool(b), _) => ConstValue::Bool(b),
            (Lit::Int(v), TyKind::Int(t)) => ConstValue::Int {
                ty: t,
                bits: literal::int_bits(v, t, POINTER_BITS),
            },
            (Lit::Float(v), TyKind::Float(FloatTy::F64)) => ConstValue::Float {
                ty: FloatTy::F64,
                bits: v.to_bits(),
            },
            (Lit::Float(v), TyKind::Float(FloatTy::F32)) => ConstValue::Float {
                ty: FloatTy::F32,
                bits: u64::from((v as f32).to_bits()),
            },
            (Lit::Int(_) | Lit::Float(_), _) => {
                self.mono.diags.push(diag::error(
                    diag::TYPE_MISMATCH,
                    span,
                    "internal: literal of a non-numeric type",
                ));
                self.failed = true;
                ConstValue::Unit
            }
        };
        Operand::Const(c)
    }

    // ---- places, operands, rvalues ----------------------------------------

    pub(super) fn place_adt_id_and_args(&self, place: &Place) -> Option<(AdtId, ArgsId)> {
        let mut ty = match place.root {
            zil_ir::body::PlaceRoot::Local(l) => self.locals.get(l.index())?.ty,
            zil_ir::body::PlaceRoot::Capture(i) => *self.captures.get(i as usize)?,
        };
        for proj in &place.projections {
            ty = match proj {
                Projection::Deref => {
                    if let TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. } = *self.tys().get(ty)?
                    {
                        pointee
                    } else {
                        return None;
                    }
                }
                Projection::CompactDeref(_) => {
                    if let TyKind::ScopePtr { pointee, .. } = *self.tys().get(ty)? {
                        pointee
                    } else {
                        return None;
                    }
                }
                Projection::Field(f) => self.tys().field_ty(f.adt, f.variant, f.field, f.args)?,
                Projection::TupleField(i) => {
                    if let TyKind::Tuple(ts) = self.tys().get(ty)? {
                        *ts.get(*i as usize)?
                    } else {
                        return None;
                    }
                }
                Projection::Index(_) | Projection::ConstIndex(_) => {
                    if let TyKind::Array { element, .. } | TyKind::Slice(element) =
                        *self.tys().get(ty)?
                    {
                        element
                    } else {
                        return None;
                    }
                }
                Projection::ErrorArm(is_ok) => {
                    if let TyKind::ErrorUnion { ok, err } = *self.tys().get(ty)? {
                        if *is_ok { ok } else { err }
                    } else {
                        return None;
                    }
                }
            };
        }
        if let TyKind::Adt { adt, args } = *self.tys().get(ty)? {
            Some((adt, args))
        } else {
            None
        }
    }

    pub(super) fn scope_target_ref_operand(
        &mut self,
        target: ScopeTarget,
        mutable: bool,
        span: Span,
    ) -> Operand {
        let mutability = if mutable {
            Mutability::Exclusive
        } else {
            Mutability::Shared
        };
        match target {
            ScopeTarget::LocalArena(lid) => {
                let local = self.local(lid);
                let arena_ty = self.locals[local.index()].ty;
                let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                    region: Region::Static,
                    mutability,
                    pointee: arena_ty,
                });
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region: Region::Static,
                        mutability,
                        place: Place::local(local),
                    },
                    span,
                );
                self.use_place(Place::local(tmp), ref_ty)
            }
            ScopeTarget::StructLocal { local, adt, is_ref } => {
                let base_local = self.local(local);
                let mut place = Place::local(base_local);
                if is_ref {
                    place.projections.push(Projection::Deref);
                }
                let arena_field = self
                    .mono
                    .items
                    .adt(adt)
                    .variants
                    .first()
                    .and_then(|v| v.fields.len().checked_sub(1))
                    .unwrap_or(0) as u32;
                let Some(fref) = self.field_ref(&place, adt, 0, arena_field, &[], span) else {
                    self.failed = true;
                    return Operand::Const(ConstValue::Unit);
                };
                let arena_ty = self
                    .tys()
                    .field_ty(fref.adt, fref.variant, fref.field, fref.args)
                    .unwrap_or_else(|| self.mono.module.tys.intern(TyKind::Unit));
                place.projections.push(Projection::Field(fref));
                let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                    region: Region::Static,
                    mutability,
                    pointee: arena_ty,
                });
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region: Region::Static,
                        mutability,
                        place,
                    },
                    span,
                );
                self.use_place(Place::local(tmp), ref_ty)
            }
            ScopeTarget::ParamArena(r_idx) => {
                let Some(&param_local) = self.param_scope_arenas.get(&r_idx) else {
                    self.failed = true;
                    return Operand::Const(ConstValue::Unit);
                };
                let param_ty = self.locals[param_local.index()].ty;
                let TyKind::Ref {
                    region,
                    mutability: param_mut,
                    pointee: arena_ty,
                } = *self.tys().kind(param_ty)
                else {
                    self.failed = true;
                    return Operand::Const(ConstValue::Unit);
                };
                if !mutable && param_mut == Mutability::Shared {
                    return Operand::Copy(Place::local(param_local));
                }
                let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                    region,
                    mutability,
                    pointee: arena_ty,
                });
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region,
                        mutability,
                        place: Place::local(param_local).deref(),
                    },
                    span,
                );
                self.use_place(Place::local(tmp), ref_ty)
            }
        }
    }

    pub(super) fn scope_target_arena_local(&mut self, target: ScopeTarget, span: Span) -> Local {
        match target {
            ScopeTarget::LocalArena(lid) => self.local(lid),
            ScopeTarget::ParamArena(r_idx) => {
                if let Some(&l) = self.param_scope_arenas.get(&r_idx) {
                    l
                } else {
                    self.failed = true;
                    Local(0)
                }
            }
            ScopeTarget::StructLocal { local, adt, is_ref } => {
                let base_local = self.local(local);
                let mut place = Place::local(base_local);
                if is_ref {
                    place.projections.push(Projection::Deref);
                }
                let arena_field = self
                    .mono
                    .items
                    .adt(adt)
                    .variants
                    .first()
                    .and_then(|v| v.fields.len().checked_sub(1))
                    .unwrap_or(0) as u32;
                let Some(fref) = self.field_ref(&place, adt, 0, arena_field, &[], span) else {
                    self.failed = true;
                    return base_local;
                };
                let arena_ty = self
                    .tys()
                    .field_ty(fref.adt, fref.variant, fref.field, fref.args)
                    .unwrap_or_else(|| self.mono.module.tys.intern(TyKind::Unit));
                place.projections.push(Projection::Field(fref));
                let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                    region: Region::Static,
                    mutability: Mutability::Shared,
                    pointee: arena_ty,
                });
                let tmp = self.temp(ref_ty);
                self.assign(
                    Place::local(tmp),
                    Rvalue::Ref {
                        region: Region::Static,
                        mutability: Mutability::Shared,
                        place,
                    },
                    span,
                );
                tmp
            }
        }
    }

    pub(super) fn pool_ref_operand(
        &mut self,
        pool_expr: &Expr,
        mutable: bool,
        span: Span,
    ) -> Operand {
        let mutability = if mutable {
            Mutability::Exclusive
        } else {
            Mutability::Shared
        };
        let ty = self.ty(pool_expr.ty, pool_expr.span);
        if let TyKind::Ref {
            region,
            mutability: pm,
            pointee,
        } = self.tys().kind(ty).clone()
        {
            if !mutable && pm == Mutability::Shared {
                return self.operand(pool_expr);
            }
            let p = self.place(pool_expr).deref();
            let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                region,
                mutability,
                pointee,
            });
            let tmp = self.temp(ref_ty);
            self.assign(
                Place::local(tmp),
                Rvalue::Ref {
                    region,
                    mutability,
                    place: p,
                },
                span,
            );
            self.use_place(Place::local(tmp), ref_ty)
        } else {
            let p = self.place(pool_expr);
            let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
                region: Region::Static,
                mutability,
                pointee: ty,
            });
            let tmp = self.temp(ref_ty);
            self.assign(
                Place::local(tmp),
                Rvalue::Ref {
                    region: Region::Static,
                    mutability,
                    place: p,
                },
                span,
            );
            self.use_place(Place::local(tmp), ref_ty)
        }
    }

    fn pool_receiver_place(e: &Expr) -> &Expr {
        if let ExprKind::Borrow { place, .. } = &e.kind {
            place.as_ref()
        } else {
            e
        }
    }

    /// Evaluates a `Pool` method receiver BEFORE its argument (`_zil_design.md §5.1`,
    /// `spec/scope.md §7.4`), keeping receiver identity pinned while deferring write
    /// borrow activation until right before the call.
    pub(super) fn eval_pool_receiver_and_arg(
        &mut self,
        pool_expr: &Expr,
        arg_expr: &Expr,
        mutable: bool,
        span: Span,
    ) -> (Operand, Operand) {
        let mutability = if mutable {
            Mutability::Exclusive
        } else {
            Mutability::Shared
        };
        let arg_may_effect = !self.expr_is_pure_non_moving_read(arg_expr);
        let (target_expr, deref_target, region, pointee_ty) =
            if let ExprKind::Borrow { place, .. } = &pool_expr.kind {
                let outer_ty = self.ty(pool_expr.ty, pool_expr.span);
                let reg = if let TyKind::Ref { region, .. } = self.tys().kind(outer_ty) {
                    *region
                } else {
                    Region::Static
                };
                let inner_ty = self.ty(place.ty, place.span);
                (place.as_ref(), false, reg, inner_ty)
            } else {
                let ty = self.ty(pool_expr.ty, pool_expr.span);
                match self.tys().kind(ty).clone() {
                    TyKind::Ref {
                        region,
                        mutability: pm,
                        pointee,
                    } => {
                        if !mutable && pm == Mutability::Shared {
                            let pool_op =
                                self.eval_operand_before(pool_expr, std::slice::from_ref(arg_expr));
                            let arg_op = self.operand(arg_expr);
                            return (pool_op, arg_op);
                        }
                        (pool_expr, true, region, pointee)
                    }
                    TyKind::Unit
                    | TyKind::Bool
                    | TyKind::Never
                    | TyKind::Int(_)
                    | TyKind::Float(_)
                    | TyKind::Adt { .. }
                    | TyKind::Tuple(_)
                    | TyKind::Array { .. }
                    | TyKind::Slice(_)
                    | TyKind::ScopePtr { .. }
                    | TyKind::RawPtr { .. }
                    | TyKind::ErrorUnion { .. }
                    | TyKind::FnPtr { .. }
                    | TyKind::Closure { .. }
                    | TyKind::Dyn { .. }
                    | TyKind::BoxDyn { .. }
                    | TyKind::Opaque(_)
                    | TyKind::Param(_) => (pool_expr, false, Region::Static, ty),
                }
            };
        let mut pin_anchors = Vec::new();
        let p = if is_place(&target_expr.kind) {
            let allow_nested = mutable
                && self.args_allow_nested_mut_access(
                    target_expr,
                    std::slice::from_ref(arg_expr),
                    NestedMutAccessKind::PoolMut,
                );
            let pin = arg_may_effect && !allow_nested;
            let base = self.place_pinned_with_anchors(target_expr, pin, &mut pin_anchors);
            if pin {
                if !self.is_immutable_local(target_expr) {
                    let base_ty = self.ty(target_expr.ty, target_expr.span);
                    self.pin_slot_shared(&base, base_ty, target_expr.span, &mut pin_anchors);
                }
                if deref_target {
                    let derefed = base.clone().deref();
                    self.pin_slot_shared(&derefed, pointee_ty, target_expr.span, &mut pin_anchors);
                    derefed
                } else {
                    base
                }
            } else if deref_target {
                base.deref()
            } else {
                base
            }
        } else if deref_target {
            self.place(target_expr).deref()
        } else {
            self.place(target_expr)
        };
        let arg_op = self.operand(arg_expr);
        self.release_pin_anchors(&pin_anchors, span);
        let ref_ty = self.mono.module.tys.intern(TyKind::Ref {
            region,
            mutability,
            pointee: pointee_ty,
        });
        let tmp = self.temp(ref_ty);
        self.assign(
            Place::local(tmp),
            Rvalue::Ref {
                region,
                mutability,
                place: p,
            },
            span,
        );
        (self.use_place(Place::local(tmp), ref_ty), arg_op)
    }

    fn place_root_id(e: &Expr) -> Option<PlaceRootId> {
        match &e.kind {
            ExprKind::Local(l) => Some(PlaceRootId::Local(*l)),
            ExprKind::Capture(c) => Some(PlaceRootId::Capture(*c)),
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. } => Self::place_root_id(base),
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
            | ExprKind::Trap => None,
        }
    }

    fn visit_place_indices(
        &mut self,
        place: &Expr,
        root: PlaceRootId,
        kind: NestedMutAccessKind,
        has_nested: &mut bool,
        has_invalidation: &mut bool,
    ) {
        match &place.kind {
            ExprKind::Index { base, index } => {
                self.visit_place_indices(base, root, kind, has_nested, has_invalidation);
                self.visit_nested_mut_expr(index, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. } => {
                self.visit_place_indices(base, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Local(_) | ExprKind::Capture(_) => {}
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
            | ExprKind::Trap => {
                self.visit_nested_mut_expr(place, root, kind, has_nested, has_invalidation);
            }
        }
    }

    fn visit_nested_mut_expr(
        &mut self,
        e: &Expr,
        root: PlaceRootId,
        kind: NestedMutAccessKind,
        has_nested: &mut bool,
        has_invalidation: &mut bool,
    ) {
        if *has_invalidation {
            return;
        }
        match &e.kind {
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                if kind == NestedMutAccessKind::ClosureCall
                    && *mode == zil_ir::body::ClosureCallMode::Mut
                    && Self::place_root_id(closure) == Some(root)
                {
                    *has_nested = true;
                    self.visit_place_indices(closure, root, kind, has_nested, has_invalidation);
                } else {
                    self.visit_nested_mut_expr(closure, root, kind, has_nested, has_invalidation);
                }
                for a in args {
                    self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::PoolPut { pool, value } => {
                let pool_place = Self::pool_receiver_place(pool);
                if kind == NestedMutAccessKind::PoolMut
                    && Self::place_root_id(pool_place) == Some(root)
                {
                    *has_nested = true;
                    self.visit_place_indices(pool_place, root, kind, has_nested, has_invalidation);
                } else {
                    self.visit_nested_mut_expr(
                        pool_place,
                        root,
                        kind,
                        has_nested,
                        has_invalidation,
                    );
                }
                self.visit_nested_mut_expr(value, root, kind, has_nested, has_invalidation);
            }
            ExprKind::PoolRemove { pool, key } => {
                let pool_place = Self::pool_receiver_place(pool);
                if kind == NestedMutAccessKind::PoolMut
                    && Self::place_root_id(pool_place) == Some(root)
                {
                    *has_nested = true;
                    self.visit_place_indices(pool_place, root, kind, has_nested, has_invalidation);
                } else {
                    self.visit_nested_mut_expr(
                        pool_place,
                        root,
                        kind,
                        has_nested,
                        has_invalidation,
                    );
                }
                self.visit_nested_mut_expr(key, root, kind, has_nested, has_invalidation);
            }
            ExprKind::PoolGet { pool, key, mutable } => {
                let pool_place = Self::pool_receiver_place(pool);
                if *mutable
                    && kind == NestedMutAccessKind::PoolMut
                    && Self::place_root_id(pool_place) == Some(root)
                {
                    *has_nested = true;
                    self.visit_place_indices(pool_place, root, kind, has_nested, has_invalidation);
                } else {
                    self.visit_place_indices(pool_place, root, kind, has_nested, has_invalidation);
                }
                self.visit_nested_mut_expr(key, root, kind, has_nested, has_invalidation);
            }
            ExprKind::PoolLen { pool } => {
                let pool_place = Self::pool_receiver_place(pool);
                self.visit_place_indices(pool_place, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                if Self::place_root_id(place) == Some(root) {
                    *has_invalidation = true;
                    return;
                }
                self.visit_place_indices(place, root, kind, has_nested, has_invalidation);
                self.visit_nested_mut_expr(value, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Swap { left, right } => {
                if Self::place_root_id(left) == Some(root)
                    || Self::place_root_id(right) == Some(root)
                {
                    *has_invalidation = true;
                    return;
                }
                self.visit_place_indices(left, root, kind, has_nested, has_invalidation);
                self.visit_place_indices(right, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Borrow { mutable, place } => {
                if *mutable && Self::place_root_id(place) == Some(root) {
                    *has_invalidation = true;
                    return;
                }
                self.visit_place_indices(place, root, kind, has_nested, has_invalidation);
            }
            ExprKind::AddrOf { write, place } => {
                if *write && Self::place_root_id(place) == Some(root) {
                    *has_invalidation = true;
                    return;
                }
                self.visit_place_indices(place, root, kind, has_nested, has_invalidation);
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
                ..
            } => {
                if *mutable && Self::place_root_id(place) == Some(root) {
                    *has_invalidation = true;
                    return;
                }
                self.visit_place_indices(place, root, kind, has_nested, has_invalidation);
                if let Some(s) = start {
                    self.visit_nested_mut_expr(s, root, kind, has_nested, has_invalidation);
                }
                if let Some(en) = end {
                    self.visit_nested_mut_expr(en, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::Len(inner) => {
                self.visit_place_indices(inner, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. } => {
                if Self::place_root_id(e) == Some(root) {
                    let ty = self.ty(e.ty, e.span);
                    if self.class(ty) != ValueClass::Copy {
                        *has_invalidation = true;
                        return;
                    }
                }
                self.visit_place_indices(e, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { init, .. } | Stmt::Expr(init) | Stmt::Defer(init) => {
                            self.visit_nested_mut_expr(
                                init,
                                root,
                                kind,
                                has_nested,
                                has_invalidation,
                            );
                        }
                    }
                }
            }
            ExprKind::LabeledBlock(inner)
            | ExprKind::Loop(inner)
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner }
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::Try(inner)
            | ExprKind::CtEval(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner) => {
                self.visit_nested_mut_expr(inner, root, kind, has_nested, has_invalidation);
            }
            ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::While { cond: a, body: b } => {
                self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                self.visit_nested_mut_expr(b, root, kind, has_nested, has_invalidation);
            }
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                self.visit_nested_mut_expr(reservation, root, kind, has_nested, has_invalidation);
                for a in captures {
                    self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                self.visit_nested_mut_expr(callee, root, kind, has_nested, has_invalidation);
                for a in args {
                    self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::DynCall { object, args, .. } => {
                self.visit_nested_mut_expr(object, root, kind, has_nested, has_invalidation);
                for a in args {
                    self.visit_nested_mut_expr(a, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.visit_nested_mut_expr(cond, root, kind, has_nested, has_invalidation);
                self.visit_nested_mut_expr(then, root, kind, has_nested, has_invalidation);
                if let Some(o) = otherwise {
                    self.visit_nested_mut_expr(o, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.visit_nested_mut_expr(scrutinee, root, kind, has_nested, has_invalidation);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.visit_nested_mut_expr(g, root, kind, has_nested, has_invalidation);
                    }
                    self.visit_nested_mut_expr(&arm.body, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        self.visit_nested_mut_expr(c, root, kind, has_nested, has_invalidation);
                    }
                    self.visit_nested_mut_expr(
                        &arm.handler,
                        root,
                        kind,
                        has_nested,
                        has_invalidation,
                    );
                }
            }
            ExprKind::Return(opt) | ExprKind::Break(_, opt) => {
                if let Some(v) = opt {
                    self.visit_nested_mut_expr(v, root, kind, has_nested, has_invalidation);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }

    /// True iff `args` performs a legitimate nested mutable call on `receiver` (such as
    /// `c(c(1))`, `f(f(x))`, or `pool.remove(pool.put(v))`) without rebinding, overwriting,
    /// moving, swapping, or taking an exclusive borrow of `receiver` or its root container.
    /// In all other cases, the caller keeps a shared slot pin live across `args` so any
    /// rebind or invalidation of the selected receiver is rejected by the borrow solver.
    pub(super) fn args_allow_nested_mut_access(
        &mut self,
        receiver: &Expr,
        args: &[Expr],
        kind: NestedMutAccessKind,
    ) -> bool {
        let Some(root) = Self::place_root_id(receiver) else {
            return false;
        };
        let mut has_nested = false;
        let mut has_invalidation = false;
        for a in args {
            self.visit_nested_mut_expr(a, root, kind, &mut has_nested, &mut has_invalidation);
            if has_invalidation {
                return false;
            }
        }
        has_nested && !has_invalidation
    }

    pub(super) fn field_ref(
        &mut self,
        base_place: &Place,
        adt: AdtRef,
        variant: u32,
        field: u32,
        args: &[Ty],
        span: Span,
    ) -> Option<FieldRef> {
        if let Some((adt_id, args_id)) = self.place_adt_id_and_args(base_place) {
            return Some(FieldRef {
                adt: adt_id,
                variant: VariantIdx(variant),
                field: FieldIdx(field),
                args: args_id,
            });
        }
        let closed: Vec<Ty> = args.iter().map(|a| self.closed(*a)).collect();
        let adt_id = self.mono.adt_id_for(adt, &closed, span)?;
        let reg_n = self.mono.items.adt(adt).region_params as usize;
        let args_id = self
            .mono
            .args_id_with_regions(&closed, &vec![None; reg_n], span)?;
        Some(FieldRef {
            adt: adt_id,
            variant: VariantIdx(variant),
            field: FieldIdx(field),
            args: args_id,
        })
    }

    pub(super) fn is_immutable_local(&self, e: &Expr) -> bool {
        matches!(
            &e.kind,
            ExprKind::Local(l)
                if self
                    .locals_info
                    .get(l.0 as usize)
                    .is_some_and(|info| !info.mutable)
        )
    }

    pub(super) fn pin_slot_shared(
        &mut self,
        p: &Place,
        place_ty: TyId,
        span: Span,
        anchors: &mut Vec<Local>,
    ) {
        let pin_ref_ty = self.mono.module.tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            pointee: place_ty,
        });
        let pin_local = self.temp(pin_ref_ty);
        self.assign(
            Place::local(pin_local),
            Rvalue::Ref {
                region: Region::Static,
                mutability: Mutability::Shared,
                place: p.clone(),
            },
            span,
        );
        anchors.push(pin_local);
    }

    pub(super) fn release_pin_anchors(&mut self, anchors: &[Local], span: Span) {
        for &pin_local in anchors.iter().rev() {
            let pin_ty = self.locals[pin_local.index()].ty;
            let keep = self.temp(pin_ty);
            self.assign(
                Place::local(keep),
                Rvalue::Use(Operand::Copy(Place::local(pin_local))),
                span,
            );
            self.push(InstructionKind::StorageDead(keep), span);
            self.push(InstructionKind::StorageDead(pin_local), span);
        }
    }

    pub(super) fn place(&mut self, e: &Expr) -> Place {
        let mut anchors = Vec::new();
        let p = self.place_pinned_with_anchors(e, false, &mut anchors);
        self.release_pin_anchors(&anchors, e.span);
        p
    }

    pub(super) fn place_pinned_with_anchors(
        &mut self,
        e: &Expr,
        pin: bool,
        anchors: &mut Vec<Local>,
    ) -> Place {
        match &e.kind {
            ExprKind::Local(l) => Place::local(self.local(*l)),
            ExprKind::Capture(i) => Place::capture(*i),
            ExprKind::Field {
                base,
                adt,
                variant,
                field,
                args,
            } => {
                let mut p = self.place_pinned_with_anchors(base, pin, anchors);
                match self.field_ref(&p, *adt, *variant, *field, args, e.span) {
                    Some(f) => p.projections.push(Projection::Field(f)),
                    None => self.failed = true,
                }
                p
            }
            ExprKind::TupleField { base, index } => {
                let mut p = self.place_pinned_with_anchors(base, pin, anchors);
                p.projections.push(Projection::TupleField(*index));
                p
            }
            ExprKind::Index { base, index } => {
                let index_may_mutate = !Self::expr_is_pure_read(index);
                if pin {
                    let mut p = self.place_pinned_with_anchors(base, true, anchors);
                    let i = self.index_local(index);
                    p.projections.push(Projection::Index(i));
                    p
                } else if index_may_mutate {
                    let mut idx_anchors = Vec::new();
                    let mut p = self.place_pinned_with_anchors(base, true, &mut idx_anchors);
                    let i = self.index_local(index);
                    self.release_pin_anchors(&idx_anchors, e.span);
                    p.projections.push(Projection::Index(i));
                    p
                } else {
                    let mut p = self.place_pinned_with_anchors(base, false, anchors);
                    let i = self.index_local(index);
                    p.projections.push(Projection::Index(i));
                    p
                }
            }
            // Pin the target pointer slot without prematurely taking an exclusive borrow
            // over the whole dereferenced object: Copy pointers (`RawPtr`, `Ref(Shared)`)
            // snapshot directly, while mutable `Ref(Exclusive)` slots take a `Shared` slot
            // pin anchored until right before the final write/access (allowing pure reads
            // of sibling fields/target like `p.a += f(p.b)` and `p += f(p.*)` while still
            // rejecting slot rebinds like `p = y~` with `LoanConflict`).
            ExprKind::Deref(base) => {
                let p = self.place_pinned_with_anchors(base, pin, anchors);
                if pin && !self.is_immutable_local(base) {
                    let base_ty = self.ty(base.ty, base.span);
                    match self.tys().kind(base_ty).clone() {
                        TyKind::RawPtr { .. }
                        | TyKind::Ref {
                            mutability: Mutability::Shared,
                            ..
                        } => {
                            let t = self.temp(base_ty);
                            self.assign(Place::local(t), Rvalue::Use(Operand::Copy(p)), base.span);
                            Place::local(t).deref()
                        }
                        TyKind::Ref {
                            mutability: Mutability::Exclusive,
                            ..
                        } => {
                            self.pin_slot_shared(&p, base_ty, base.span, anchors);
                            p.deref()
                        }
                        TyKind::Unit
                        | TyKind::Bool
                        | TyKind::Never
                        | TyKind::Int(_)
                        | TyKind::Float(_)
                        | TyKind::Adt { .. }
                        | TyKind::Tuple(_)
                        | TyKind::Array { .. }
                        | TyKind::Slice(_)
                        | TyKind::ScopePtr { .. }
                        | TyKind::ErrorUnion { .. }
                        | TyKind::FnPtr { .. }
                        | TyKind::Closure { .. }
                        | TyKind::Dyn { .. }
                        | TyKind::BoxDyn { .. }
                        | TyKind::Opaque(_)
                        | TyKind::Param(_) => p.deref(),
                    }
                } else {
                    p.deref()
                }
            }
            ExprKind::ScopeDeref { ptr, arena, addr } => {
                let mut p = self.place_pinned_with_anchors(ptr, pin, anchors);
                if pin && !self.is_immutable_local(ptr) {
                    let ptr_ty = self.ty(ptr.ty, ptr.span);
                    let t = self.temp(ptr_ty);
                    self.assign(Place::local(t), Rvalue::Use(Operand::Copy(p)), ptr.span);
                    p = Place::local(t);
                }
                let resolved = self.resolve_scope_addr(*addr);
                if resolved == ScopeAddr::Native {
                    p.projections.push(Projection::Deref);
                } else if let Some(target) = arena {
                    let arena_local = self.scope_target_arena_local(*target, e.span);
                    p.projections.push(Projection::CompactDeref(arena_local));
                } else {
                    self.failed = true;
                }
                p
            }
            ExprKind::ScopeArenaNew { .. }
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
            | ExprKind::ForeignCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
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
            | ExprKind::Adt { .. }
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
            | ExprKind::Trap => {
                let ty = self.ty(e.ty, e.span);
                let t = self.temp(ty);
                self.into(Place::local(t), e);
                Place::local(t)
            }
        }
    }

    /// The `usize` local an index projection reads. A narrower unsigned
    /// index is converted with the checked conversion. Always snapshots into
    /// a fresh temporary so subsequent side effects (e.g. `a[i] = { i = 1; v }`
    /// or `a[i..={ i = 1; 1 }]^`) cannot mutate the already-evaluated index.
    pub(super) fn index_local(&mut self, index: &Expr) -> Local {
        let usize_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
        let ity = self.ty(index.ty, index.span);
        let value = self.operand(index);
        let t = self.temp(usize_ty);
        let rv = if ity == usize_ty {
            Rvalue::Use(value)
        } else {
            Rvalue::Convert {
                operand: value,
                to: usize_ty,
            }
        };
        self.push(
            InstructionKind::Assign {
                dest: Place::local(t),
                value: rv,
            },
            index.span,
        );
        t
    }

    pub(super) fn operand(&mut self, e: &Expr) -> Operand {
        if let ExprKind::Lit(l) = &e.kind {
            let ty = self.ty(e.ty, e.span);
            return self.constant(*l, ty, e.span);
        }
        if let ExprKind::ConstGeneric(idx) = &e.kind {
            let ty = self.ty(e.ty, e.span);
            let val = self
                .subst
                .get(*idx as usize)
                .and_then(|&t| {
                    if let TyData::ConstU32(n) = self.mono.types.data(t) {
                        Some(*n)
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            return self.constant(Lit::Int(val as i128), ty, e.span);
        }
        let ty = self.ty(e.ty, e.span);
        let p = self.place(e);
        if matches!(
            self.tys().kind(ty),
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                ..
            }
        ) && p
            .projections
            .iter()
            .any(|pr| matches!(pr, Projection::Deref))
        {
            let mut derefed = p;
            derefed.projections.push(Projection::Deref);
            let tmp = self.temp(ty);
            self.assign(
                Place::local(tmp),
                Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Exclusive,
                    place: derefed,
                },
                e.span,
            );
            return Operand::Move(Place::local(tmp));
        }
        self.use_place(p, ty)
    }

    pub(super) fn rvalue(&mut self, e: &Expr) -> Rvalue {
        match &e.kind {
            ExprKind::Unary { op, operand } => Rvalue::Unary {
                op: *op,
                operand: self.operand(operand),
            },
            ExprKind::Binary { op, lhs, rhs } => {
                let lhs = self.eval_operand_before(lhs, std::slice::from_ref(rhs.as_ref()));
                self.record_eval(e.span, 0);
                let rhs = self.operand(rhs);
                self.record_eval(e.span, 1);
                Rvalue::Binary { op: *op, lhs, rhs }
            }
            ExprKind::Convert { operand } => {
                let operand = self.operand(operand);
                let to = self.ty(e.ty, e.span);
                Rvalue::Convert { operand, to }
            }
            ExprKind::AddrOf { write, place } => Rvalue::AddrOf {
                write: *write,
                place: self.place(place),
            },
            ExprKind::PtrCast { operand } => {
                let operand = self.operand(operand);
                let to = self.ty(e.ty, e.span);
                Rvalue::PtrCast { operand, to }
            }
            ExprKind::PtrAdd { ptr, count } => {
                let ptr = self.eval_operand_before(ptr, std::slice::from_ref(count.as_ref()));
                let count = self.operand(count);
                Rvalue::PtrAdd { ptr, count }
            }
            ExprKind::Adt {
                adt,
                variant,
                args,
                fields,
                eval_order,
            } => {
                let closed: Vec<Ty> = args.iter().map(|a| self.closed(*a)).collect();
                let closed_e_ty = self.closed(e.ty);
                let resolved_scope_addrs: Vec<ScopeAddr> =
                    if let TyData::Adt { scope_addrs, .. } = self.mono.types.data(closed_e_ty) {
                        scope_addrs
                            .iter()
                            .map(|s| self.resolve_scope_addr(*s))
                            .collect()
                    } else {
                        Vec::new()
                    };
                let operands = self.eval_operands_ordered(e.span, fields, eval_order);
                let Some(adt_id) =
                    self.mono
                        .adt_id_for_scoped(*adt, &closed, &resolved_scope_addrs, e.span)
                else {
                    self.failed = true;
                    return Rvalue::Use(Operand::Const(ConstValue::Unit));
                };
                let tid = self.ty(e.ty, e.span);
                let args_id = if let Some(TyKind::Adt { adt: a, args }) = self.tys().get(tid)
                    && *a == adt_id
                {
                    Some(*args)
                } else {
                    let reg_n = self.mono.items.adt(*adt).region_params as usize;
                    self.mono
                        .args_id_with_regions(&closed, &vec![None; reg_n], e.span)
                };
                let Some(args) = args_id else {
                    self.failed = true;
                    return Rvalue::Use(Operand::Const(ConstValue::Unit));
                };
                let adt = adt_id;
                Rvalue::Aggregate {
                    kind: AggregateKind::Adt {
                        adt,
                        variant: VariantIdx(*variant),
                        args,
                    },
                    operands,
                }
            }
            ExprKind::Tuple(items) => Rvalue::Aggregate {
                kind: AggregateKind::Tuple,
                operands: self.eval_operands(e.span, items),
            },
            ExprKind::Array(items) => {
                let ty = self.ty(e.ty, e.span);
                let element = if let TyKind::Array { element, .. } = self.tys().kind(ty) {
                    *element
                } else {
                    self.failed = true;
                    self.mono.module.tys.intern(TyKind::Unit)
                };
                Rvalue::Aggregate {
                    kind: AggregateKind::Array { element },
                    operands: self.eval_operands(e.span, items),
                }
            }
            ExprKind::ArrayRepeat(item) => {
                const MAX_REPEAT_LEN: u32 = 65_536;
                let ty = self.ty(e.ty, e.span);
                if let TyKind::Array { element, length } = *self.tys().kind(ty) {
                    if length > MAX_REPEAT_LEN {
                        self.mono.diags.push(diag::error(
                            diag::ARRAY_LENGTH,
                            e.span,
                            format!(
                                "array repeat length {length} exceeds maximum capacity {MAX_REPEAT_LEN}"
                            ),
                        ));
                        self.failed = true;
                        Rvalue::Aggregate {
                            kind: AggregateKind::Array { element },
                            operands: Vec::new(),
                        }
                    } else {
                        let op = self.operand(item);
                        Rvalue::Aggregate {
                            kind: AggregateKind::Array { element },
                            operands: vec![op; length as usize],
                        }
                    }
                } else {
                    self.failed = true;
                    let element = self.mono.module.tys.intern(TyKind::Unit);
                    Rvalue::Aggregate {
                        kind: AggregateKind::Array { element },
                        operands: Vec::new(),
                    }
                }
            }
            ExprKind::Borrow { mutable, place } => {
                let place = self.place(place);
                let mutability = if *mutable {
                    Mutability::Exclusive
                } else {
                    Mutability::Shared
                };
                let ref_ty = self.ty(e.ty, e.span);
                if let Some(&TyKind::Ref { pointee, .. }) = self.mono.module.tys.get(ref_ty) {
                    self.mono.module.tys.intern(TyKind::Ref {
                        region: Region::Static,
                        mutability,
                        pointee,
                    });
                }
                Rvalue::Ref {
                    region: Region::Static,
                    mutability,
                    place,
                }
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
                inclusive,
            } => {
                let bounds_may_mutate = start.as_ref().is_some_and(|s| !Self::expr_is_pure_read(s))
                    || end.as_ref().is_some_and(|e| !Self::expr_is_pure_read(e));
                let mut pin_anchors = Vec::new();
                let place =
                    self.place_pinned_with_anchors(place, bounds_may_mutate, &mut pin_anchors);
                let start = start
                    .as_ref()
                    .map(|s| Operand::Copy(Place::local(self.index_local(s))));
                let end = if *inclusive {
                    if let Some(hi_expr) = end.as_ref() {
                        // Inclusive slice `a[lo..=hi]`: verify `hi < len` BEFORE adding 1
                        // so `hi == usize::MAX` always traps on bounds and never overflows.
                        let usize_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
                        let bool_ty = self.mono.module.tys.intern(TyKind::Bool);
                        let hi_local = self.index_local(hi_expr);
                        let len_local = self.temp(usize_ty);
                        self.assign(Place::local(len_local), Rvalue::Len(place.clone()), e.span);
                        let ok_local = self.temp(bool_ty);
                        self.assign(
                            Place::local(ok_local),
                            Rvalue::Binary {
                                op: zil_ir::body::BinOp::Lt,
                                lhs: Operand::Copy(Place::local(hi_local)),
                                rhs: Operand::Copy(Place::local(len_local)),
                            },
                            e.span,
                        );
                        let ok_bb = self.new_block(e.span);
                        self.terminate(
                            Terminator::Assert {
                                cond: Operand::Copy(Place::local(ok_local)),
                                expected: true,
                                target: ok_bb,
                                trap: zil_ir::body::TrapKind::Bounds,
                            },
                            e.span,
                        );
                        self.cur = ok_bb;
                        let end_excl = self.temp(usize_ty);
                        self.assign(
                            Place::local(end_excl),
                            Rvalue::Binary {
                                op: zil_ir::body::BinOp::WrappingAdd,
                                lhs: Operand::Copy(Place::local(hi_local)),
                                rhs: Operand::Const(ConstValue::Int {
                                    ty: IntTy::Usize,
                                    bits: 1,
                                }),
                            },
                            e.span,
                        );
                        Some(Operand::Copy(Place::local(end_excl)))
                    } else {
                        None
                    }
                } else {
                    end.as_ref()
                        .map(|e| Operand::Copy(Place::local(self.index_local(e))))
                };
                self.release_pin_anchors(&pin_anchors, e.span);
                Rvalue::SliceRef {
                    region: Region::Static,
                    mutability: if *mutable {
                        Mutability::Exclusive
                    } else {
                        Mutability::Shared
                    },
                    place,
                    start,
                    end,
                }
            }
            ExprKind::Closure { id, captures } => {
                let mut operands = self.eval_operands_plain(captures);
                self.append_compact_closure_arena_captures(&mut operands, e.span);
                let Some(def) = self.mono.ensure_closure_scoped(
                    self.owner_fn,
                    self.subst.clone(),
                    &self.scope_addrs,
                    &self.scope_eq,
                    *id,
                    e.span,
                ) else {
                    self.failed = true;
                    return Rvalue::Use(Operand::Const(ConstValue::Unit));
                };
                let Some(args) = self.mono.args_id(&[], e.span) else {
                    self.failed = true;
                    return Rvalue::Use(Operand::Const(ConstValue::Unit));
                };
                Rvalue::Aggregate {
                    kind: AggregateKind::Closure { def, args },
                    operands,
                }
            }
            ExprKind::ClosureFnRef(id) => {
                match self.mono.ensure_closure_fn_scoped(
                    self.owner_fn,
                    self.subst.clone(),
                    &self.scope_addrs,
                    &self.scope_eq,
                    *id,
                    e.span,
                ) {
                    Some(fn_id) => Rvalue::FnRef(fn_id),
                    None => {
                        self.failed = true;
                        Rvalue::Use(Operand::Const(ConstValue::Unit))
                    }
                }
            }
            ExprKind::FnRef { func, type_args } => {
                let closed: Vec<Ty> = type_args.iter().map(|a| self.closed(*a)).collect();
                match self.mono.instance_scoped_with_sharing(
                    *func,
                    closed,
                    Vec::new(),
                    &[],
                    &self.scope_eq,
                    &[],
                    None,
                    e.span,
                ) {
                    Some(id) => Rvalue::FnRef(id),
                    None => {
                        self.failed = true;
                        Rvalue::Use(Operand::Const(ConstValue::Unit))
                    }
                }
            }
            ExprKind::ForeignRef(f) => Rvalue::ForeignFnRef(ForeignId(f.0)),
            ExprKind::ErrorInject { ok, value } => {
                let ty = self.ty(e.ty, e.span);
                Rvalue::ErrorUnion {
                    ok: *ok,
                    value: self.operand(value),
                    ty,
                }
            }
            ExprKind::StaticUtf(bytes) => {
                let id = StaticId(self.mono.module.statics.len() as u32);
                self.mono.module.statics.push(bytes.clone());
                Rvalue::StaticUtf(id)
            }
            ExprKind::Lit(_)
            | ExprKind::Len(_)
            | ExprKind::UnionInject { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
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
            | ExprKind::Logical { .. }
            | ExprKind::Call { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(_)
            | ExprKind::LabeledBlock(_)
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
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => Rvalue::Use(self.operand(e)),
        }
    }

    // ---- into a destination ------------------------------------------------
}
