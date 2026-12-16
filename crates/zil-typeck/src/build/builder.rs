use super::*;

impl<'m, 'c, 'a, 'e> Builder<'m, 'c, 'a, 'e> {
    pub(super) fn new(
        mono: &'m mut Mono<'c, 'a, 'e>,
        owner_fn: FnRef,
        thir: &ThirFn,
        subst: Vec<Ty>,
        scope_addrs: Vec<ScopeAddr>,
        sig: FnSig,
    ) -> Self {
        let mut b = Builder {
            mono,
            owner_fn,
            subst,
            scope_addrs,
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

    pub(super) fn eval_operands(&mut self, parent_span: Span, exprs: &[Expr]) -> Vec<Operand> {
        let mut out = Vec::with_capacity(exprs.len());
        for (i, expr) in exprs.iter().enumerate() {
            out.push(self.operand(expr));
            self.record_eval(parent_span, i as u32);
        }
        out
    }

    pub(super) fn tys(&self) -> &zil_ir::body::TyTable {
        &self.mono.module.tys
    }

    pub(super) fn ty(&mut self, ty: Ty, span: Span) -> TyId {
        let mut t = self.mono.types.subst(ty, &self.subst);
        if !self.scope_addrs.is_empty() {
            let specs: Vec<ScopeAddrSpec> = self
                .scope_addrs
                .iter()
                .map(|&a| ScopeAddrSpec::Concrete(a))
                .collect();
            t = self.mono.types.subst_scope_addrs(t, &specs);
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
        if !self.scope_addrs.is_empty() {
            let specs: Vec<ScopeAddrSpec> = self
                .scope_addrs
                .iter()
                .map(|&a| ScopeAddrSpec::Concrete(a))
                .collect();
            t = self.mono.types.subst_scope_addrs(t, &specs);
        }
        self.mono.items.normalize_ty(t, self.mono.types)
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

    pub(super) fn resolve_for_close_plan(&mut self, ty: Ty, depth: u32) -> Option<ForClosePlan> {
        if depth > 16 {
            return None;
        }
        let closed_ty = self.closed(ty);
        let norm = self.mono.items.normalize_ty(closed_ty, self.mono.types);
        let TyData::Adt { adt, args, .. } = self.mono.types.data(norm).clone() else {
            return None;
        };

        let is_consuming_close =
            |items: &Items<'_>, types: &Types, fn_ref: FnRef, gen_len: usize| {
                let decl = items.func(fn_ref);
                decl.params.len() == 1
                    && decl.generics.len() == gen_len
                    && !matches!(
                        types.data(types.shallow(decl.params[0].ty)),
                        TyData::Ref { .. }
                    )
                    && matches!(types.data(types.shallow(decl.result)), TyData::Unit)
            };

        // 1. Direct inline `fn close(self)` on the ADT.
        if let Some(m) = self.mono.items.adt(adt).method_named("close")
            && is_consuming_close(self.mono.items, self.mono.types, m.fn_ref, args.len())
        {
            return Some(ForClosePlan::Direct {
                close_fn: m.fn_ref,
                args,
                scope_addrs: Vec::new(),
            });
        }

        // 2. Direct inherent `impl<...> Target { fn close(self) }`.
        let inherent_impls = self.mono.items.inherent_impls.clone();
        for imp in &inherent_impls {
            if let Some(m) = imp.methods.iter().find(|m| m.name == "close")
                && let Some(impl_args) =
                    self.mono
                        .items
                        .match_inherent_impl(imp, norm, self.mono.types)
                && is_consuming_close(self.mono.items, self.mono.types, m.fn_ref, impl_args.len())
            {
                return Some(ForClosePlan::Direct {
                    close_fn: m.fn_ref,
                    args: impl_args,
                    scope_addrs: Vec::new(),
                });
            }
        }

        // 3. Direct trait `impl<...> Trait for Target { fn close(self) }`.
        let trait_impls = self.mono.items.trait_impls.clone();
        for imp in &trait_impls {
            if let Some((_, fn_ref)) = imp.methods.iter().find(|(n, _)| n == "close")
                && let Some(impl_args) = self.mono.items.match_impl(imp, norm, self.mono.types)
                && is_consuming_close(self.mono.items, self.mono.types, *fn_ref, impl_args.len())
            {
                return Some(ForClosePlan::Direct {
                    close_fn: *fn_ref,
                    args: impl_args,
                    scope_addrs: Vec::new(),
                });
            }
        }

        // 4. Adapter wrapper record struct (e.g. `Map<I, O, F>`, `Filter<I, F>`) without custom
        // `Drop` or scope arena: forward `close(self)` to its wrapped upstream iterator field.
        let adt_decl = self.mono.items.adt(adt);
        if adt_decl.kind == AdtKind::Record
            && !adt_decl.user_drop
            && adt_decl.scope_addr.is_none()
            && adt_decl.variants.len() == 1
        {
            let fields = adt_decl.variants[0].fields.clone();
            // Prefer an explicitly named `input` field first, then scan remaining fields.
            let mut order: Vec<usize> = Vec::with_capacity(fields.len());
            for (i, f) in fields.iter().enumerate() {
                if f.name == "input" {
                    order.push(i);
                }
            }
            for i in 0..fields.len() {
                if !order.contains(&i) {
                    order.push(i);
                }
            }
            for fi in order {
                let fty = self.mono.types.subst(fields[fi].ty, &args);
                if let Some(inner) = self.resolve_for_close_plan(fty, depth + 1) {
                    return Some(ForClosePlan::WrapField {
                        field_idx: fi,
                        inner: Box::new(inner),
                    });
                }
            }
        }

        None
    }

    pub(super) fn emit_for_close(
        &mut self,
        iter_local: Local,
        plan: &ForClosePlan,
        cancel_frame_limit: usize,
        span: Span,
    ) {
        self.emit_for_close_place(Place::local(iter_local), plan, cancel_frame_limit, span);
    }

    fn emit_for_close_place(
        &mut self,
        place: Place,
        plan: &ForClosePlan,
        cancel_frame_limit: usize,
        span: Span,
    ) {
        match plan {
            ForClosePlan::Direct {
                close_fn,
                args,
                scope_addrs,
            } => {
                let closed: Vec<Ty> = args.iter().map(|t| self.closed(*t)).collect();
                let closed_scope_addrs: Vec<ScopeAddr> = scope_addrs
                    .iter()
                    .map(|a| self.resolve_scope_addr(*a))
                    .collect();
                let Some(f) =
                    self.mono
                        .instance_scoped(*close_fn, closed, closed_scope_addrs, span)
                else {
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
                        args: vec![Operand::Move(place)],
                        dest: Place::local(dummy),
                        target: next,
                        cancel,
                    },
                    span,
                );
                self.cur = next;
            }
            ForClosePlan::WrapField { field_idx, inner } => {
                let place_ty = self.place_ty_ir(&place);
                let Some(TyKind::Adt { adt, args }) =
                    place_ty.and_then(|t| self.tys().get(t).cloned())
                else {
                    self.failed = true;
                    return;
                };
                let field_place = place.project(Projection::Field(FieldRef {
                    adt,
                    variant: VariantIdx(0),
                    field: FieldIdx::from_index(*field_idx),
                    args,
                }));
                self.emit_for_close_place(field_place, inner, cancel_frame_limit, span);
            }
        }
    }

    fn place_ty_ir(&self, place: &Place) -> Option<TyId> {
        let mut ty = match place.root {
            zil_ir::body::PlaceRoot::Local(l) => self.locals.get(l.index())?.ty,
            zil_ir::body::PlaceRoot::Capture(c) => *self.captures.get(c as usize)?,
        };
        for proj in &place.projections {
            match *proj {
                Projection::Field(fref) => {
                    ty = self
                        .tys()
                        .field_ty(fref.adt, fref.variant, fref.field, fref.args)?;
                }
                Projection::Deref
                | Projection::CompactDeref(_)
                | Projection::Index(_)
                | Projection::ConstIndex(_)
                | Projection::TupleField(_)
                | Projection::ErrorArm(_) => return None,
            }
        }
        Some(ty)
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

    pub(super) fn place(&mut self, e: &Expr) -> Place {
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
                let mut p = self.place(base);
                match self.field_ref(&p, *adt, *variant, *field, args, e.span) {
                    Some(f) => p.projections.push(Projection::Field(f)),
                    None => self.failed = true,
                }
                p
            }
            ExprKind::TupleField { base, index } => {
                let mut p = self.place(base);
                p.projections.push(Projection::TupleField(*index));
                p
            }
            ExprKind::Index { base, index } => {
                let mut p = self.place(base);
                let i = self.index_local(index);
                p.projections.push(Projection::Index(i));
                p
            }
            // The address itself is read in place; going through it is a
            // projection, not a use of the address value.
            ExprKind::Deref(base) => self.place(base).deref(),
            ExprKind::ScopeDeref { ptr, arena, addr } => {
                let mut p = self.place(ptr);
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
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_)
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
    /// index is converted with the checked conversion.
    pub(super) fn index_local(&mut self, index: &Expr) -> Local {
        let usize_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
        let ity = self.ty(index.ty, index.span);
        if ity == usize_ty
            && let ExprKind::Local(l) = index.kind
        {
            return self.local(l);
        }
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
                let lhs = self.operand(lhs);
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
                let ptr = self.operand(ptr);
                let count = self.operand(count);
                Rvalue::PtrAdd { ptr, count }
            }
            ExprKind::Adt {
                adt,
                variant,
                args,
                fields,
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
                let operands = self.eval_operands(e.span, fields);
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
            } => {
                let place = self.place(place);
                let start = start
                    .as_ref()
                    .map(|s| Operand::Copy(Place::local(self.index_local(s))));
                let end = end
                    .as_ref()
                    .map(|e| Operand::Copy(Place::local(self.index_local(e))));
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
                let operands = captures.iter().map(|c| self.operand(c)).collect();
                let Some(def) =
                    self.mono
                        .ensure_closure(self.owner_fn, self.subst.clone(), *id, e.span)
                else {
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
                match self
                    .mono
                    .ensure_closure_fn(self.owner_fn, self.subst.clone(), *id, e.span)
                {
                    Some(fn_id) => Rvalue::FnRef(fn_id),
                    None => {
                        self.failed = true;
                        Rvalue::Use(Operand::Const(ConstValue::Unit))
                    }
                }
            }
            ExprKind::FnRef { func, type_args } => {
                let closed: Vec<Ty> = type_args.iter().map(|a| self.closed(*a)).collect();
                match self.mono.instance(*func, closed, e.span) {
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
            ExprKind::UnionInject { value } => {
                let union_ty = self.closed(e.ty);
                let val_ty = self.ty(value.ty, value.span);
                if let TyData::Union(members) = self.mono.types.data(union_ty).clone()
                    && let Some((adt, member_ids)) = self.mono.union_adt(&members, e.span)
                    && let Some(variant) = member_ids.iter().position(|&m| m == val_ty)
                    && let Some(args) = self.mono.args_id(&[], e.span)
                {
                    let op = self.operand(value);
                    Rvalue::Aggregate {
                        kind: AggregateKind::Adt {
                            adt,
                            variant: VariantIdx(variant as u32),
                            args,
                        },
                        operands: vec![op],
                    }
                } else {
                    self.failed = true;
                    Rvalue::Use(Operand::Const(ConstValue::Unit))
                }
            }
            ExprKind::StaticUtf(bytes) => {
                let id = StaticId(self.mono.module.statics.len() as u32);
                self.mono.module.statics.push(bytes.clone());
                Rvalue::StaticUtf(id)
            }
            ExprKind::Lit(_)
            | ExprKind::Len(_)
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
            | ExprKind::UnsafeBlock(_)
            | ExprKind::SyncBlock(_)
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::Select { .. }
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_)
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
