use super::*;

#[derive(Clone, Copy)]
enum WitnessPat<'t> {
    Wild,
    Pat(&'t Pat),
}

impl WitnessPat<'_> {
    fn is_wild(self) -> bool {
        match self {
            Self::Wild => true,
            Self::Pat(pat) => match &pat.kind {
                PatKind::Wild | PatKind::Binding(_) | PatKind::RefBinding { .. } => true,
                PatKind::Deref(_)
                | PatKind::Lit(_)
                | PatKind::Tuple(_)
                | PatKind::Adt { .. }
                | PatKind::ErrorArm { .. }
                | PatKind::UnionArm { .. } => false,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum MatchWitness {
    Wild,
    Bool(bool),
    Tuple(Vec<MatchWitness>),
    Deref {
        mutable: bool,
        inner: Box<MatchWitness>,
    },
    ErrorArm {
        ok: bool,
        inner: Box<MatchWitness>,
    },
    UnionArm {
        member_ty: Ty,
        inner: Box<MatchWitness>,
    },
    EnumVariant {
        adt: AdtRef,
        variant: u32,
        fields: Vec<MatchWitness>,
    },
    Record {
        adt: AdtRef,
        fields: Vec<MatchWitness>,
    },
}

impl<'m, 'c, 'a, 'e> Builder<'m, 'c, 'a, 'e> {
    pub(super) fn assign(&mut self, dest: Place, value: Rvalue, span: Span) {
        self.push(InstructionKind::Assign { dest, value }, span);
    }

    pub(super) fn into(&mut self, dest: Place, e: &Expr) {
        let span = e.span;
        match &e.kind {
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let (t, f) = self.branch(cond);
                let join = self.new_block(span);
                self.cur = t;
                self.into(dest.clone(), then);
                self.goto(join, span);
                self.cur = f;
                match otherwise {
                    Some(o) => self.into(dest, o),
                    None => self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span),
                }
                self.goto(join, span);
                self.cur = join;
            }
            ExprKind::Logical { and, lhs, rhs } => {
                let (t, f) = self.branch(lhs);
                let join = self.new_block(span);
                let (eval_rhs, short) = if *and { (t, f) } else { (f, t) };
                self.cur = short;
                self.assign(
                    dest.clone(),
                    Rvalue::Use(Operand::Const(ConstValue::Bool(!*and))),
                    span,
                );
                self.goto(join, span);
                self.cur = eval_rhs;
                let v = self.operand(rhs);
                self.assign(dest, Rvalue::Use(v), span);
                self.goto(join, span);
                self.cur = join;
            }
            ExprKind::Call {
                callee,
                type_args,
                scope_addrs,
                scope_args,
                scope_alias_unknown,
                task_scope_args,
                args,
            } => {
                let closed: Vec<Ty> = type_args.iter().map(|a| self.closed(*a)).collect();
                let mut operands = self.eval_operands_plain(args);
                let decl = self.mono.items.func(*callee);
                let callee_regions = decl.region_params.len() as u32;
                let callee_placing = decl.placing_scope_params.clone();
                let callee_task_scopes = decl.task_scope_params.clone();
                let closed_arg_tys: Vec<Ty> = if callee_regions > 0 {
                    args.iter().map(|a| self.closed(a.ty)).collect()
                } else {
                    Vec::new()
                };
                let scope_arg_pairs: Vec<(u32, ScopeTarget)> = if callee_regions > 0 {
                    scope_args
                        .iter()
                        .map(|&(r, target, _)| (r, target))
                        .collect()
                } else {
                    Vec::new()
                };
                let resolved_scope = resolve_call_scope_context(
                    self.mono.items,
                    self.mono.types,
                    self.mono.limits,
                    self.owner_fn,
                    &self.scope_addrs,
                    &self.scope_eq,
                    *callee,
                    &closed,
                    &closed_arg_tys,
                    scope_addrs,
                    &scope_arg_pairs,
                    scope_alias_unknown,
                );
                for r_idx in 0..callee_regions {
                    let addr = resolved_scope
                        .closed_scope_addrs
                        .get(r_idx as usize)
                        .copied()
                        .unwrap_or(ScopeAddr::Native);
                    let placing = callee_placing.contains(&r_idx);
                    if placing || addr != ScopeAddr::Native {
                        if let Some(&(_, target, _)) =
                            scope_args.iter().find(|(r, _, _)| *r == r_idx)
                        {
                            let arena_op = self.scope_target_ref_operand(target, placing, span);
                            operands.push(arena_op);
                        } else {
                            let scope_name = decl
                                .region_params
                                .get(r_idx as usize)
                                .map(String::as_str)
                                .unwrap_or("_");
                            self.mono.diags.push(diag::error(
                                diag::TYPE_ARGUMENT,
                                span,
                                format!(
                                    "call to `{}` requires a concrete scope argument for `@{scope_name}`",
                                    decl.name
                                ),
                            ));
                            self.failed = true;
                            return;
                        }
                    }
                }
                for r_idx in callee_task_scopes {
                    if let Some(&(_, target)) = task_scope_args.iter().find(|(r, _)| *r == r_idx) {
                        let ts_op = self.task_scope_target_ref_operand(target, span);
                        operands.push(ts_op);
                    } else {
                        let scope_name = decl
                            .region_params
                            .get(r_idx as usize)
                            .map(String::as_str)
                            .unwrap_or("_");
                        self.mono.diags.push(diag::error(
                            diag::TYPE_ARGUMENT,
                            span,
                            format!(
                                "call to `{}` requires a task scope argument for `@{scope_name}`",
                                decl.name
                            ),
                        ));
                        self.failed = true;
                        return;
                    }
                }
                let Some(f) = self.mono.instance_scoped_with_sharing(
                    *callee,
                    closed,
                    resolved_scope.closed_scope_addrs,
                    &resolved_scope.callee_scope_eq,
                    &self.scope_eq,
                    &resolved_scope.seeded_region_map,
                    resolved_scope.unshared_tag,
                    span,
                ) else {
                    self.failed = true;
                    return;
                };
                let target = self.new_block(span);
                let callee_suspends = self
                    .mono
                    .fn_susp
                    .get(callee.0 as usize)
                    .copied()
                    .unwrap_or(false);
                let cancel = if callee_suspends && !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Direct(f),
                        args: operands,
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::ScopeArenaNew { addr } => {
                let addr = self.resolve_scope_addr(*addr);
                let _ = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
                let _ = self
                    .mono
                    .module
                    .tys
                    .intern(TyKind::Opaque(OpaqueTy::ScopeArena { addr }));
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaNew { addr }),
                        args: vec![Operand::Const(ConstValue::Int {
                            ty: IntTy::Usize,
                            bits: 0,
                        })],
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::ScopeArenaReset { target } => {
                let _ = self.mono.module.tys.intern(TyKind::Unit);
                let arena_op = self.scope_target_ref_operand(*target, true, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeArenaReset),
                        args: vec![arena_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::ScopePlace {
                target,
                addr,
                value,
            } => {
                let addr = self.resolve_scope_addr(*addr);
                let val_op = self.operand(value);
                let arena_op = self.scope_target_ref_operand(*target, true, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopePlace { addr }),
                        args: vec![arena_op, val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::ScopeTryPlace {
                target,
                addr,
                value,
            } => {
                let addr = self.resolve_scope_addr(*addr);
                let val_op = self.operand(value);
                let arena_op = self.scope_target_ref_operand(*target, true, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeTryPlace { addr }),
                        args: vec![arena_op, val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::UnsizeDyn { expr, concrete_ty } => {
                let closed_to = self.closed(e.ty);
                let closed_concrete = self.closed(*concrete_ty);
                let target_pointee = if let TyData::ScopePtr { pointee, .. }
                | TyData::Ref { pointee, .. } =
                    self.mono.types.data(closed_to).clone()
                {
                    Some(self.closed(pointee))
                } else {
                    None
                };
                if let Some(pt) = target_pointee {
                    if let TyData::Dyn {
                        trait_ref: tr,
                        trait_args,
                        assoc_bindings,
                        ..
                    } = self.mono.types.data(pt).clone()
                    {
                        self.mono.ensure_dyn_impl(
                            tr,
                            &trait_args,
                            &assoc_bindings,
                            closed_concrete,
                            span,
                        );
                    } else if let TyData::DynCallable {
                        kind,
                        params,
                        result,
                    } = self.mono.types.data(pt).clone()
                    {
                        self.mono.ensure_dyn_callable_impl(
                            kind,
                            &params,
                            result,
                            closed_concrete,
                            span,
                        );
                    }
                }
                let op = self.operand(expr);
                let to_ir = self.ty(e.ty, span);
                self.assign(
                    dest,
                    Rvalue::UnsizeDyn {
                        operand: op,
                        to: to_ir,
                    },
                    span,
                );
            }
            ExprKind::PoolNew => {
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::PoolNew),
                        args: Vec::new(),
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::PoolPut { pool, value } => {
                let (pool_op, val_op) = self.eval_pool_receiver_and_arg(pool, value, true, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::PoolPut),
                        args: vec![pool_op, val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::PoolGet { pool, key, mutable } => {
                let (pool_op, key_op) = self.eval_pool_receiver_and_arg(pool, key, *mutable, span);
                let mutability = if *mutable {
                    Mutability::Exclusive
                } else {
                    Mutability::Shared
                };
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::PoolGet { mutability }),
                        args: vec![pool_op, key_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::PoolRemove { pool, key } => {
                let (pool_op, key_op) = self.eval_pool_receiver_and_arg(pool, key, true, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::PoolRemove),
                        args: vec![pool_op, key_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::PoolLen { pool } => {
                let _ = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
                let pool_op = self.pool_ref_operand(pool, false, span);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::PoolLen),
                        args: vec![pool_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::ScopeMerge {
                target,
                lane_local,
                addr,
                body,
            } => {
                let ir_addr = self.resolve_scope_addr(*addr);
                let lane_info = self.locals_info[lane_local.0 as usize].clone();
                let lane = self.bind_local(*lane_local, &lane_info);
                self.push(InstructionKind::StorageLive(lane), span);
                let begin_arena_op = self.scope_target_ref_operand(*target, true, span);
                let body_start = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::ScopeMergeBegin { addr: ir_addr }),
                        args: vec![begin_arena_op],
                        dest: Place::local(lane),
                        target: body_start,
                        cancel: None,
                    },
                    span,
                );
                self.cur = body_start;
                let res_ty = self.ty(e.ty, span);
                let res_local = self.temp(res_ty);
                self.enter_frame();
                if let Some(f) = self.frames.last_mut() {
                    f.cleanups.push(FrameCleanup::MergeRollback {
                        target: *target,
                        lane_local: lane,
                        addr: ir_addr,
                    });
                }
                self.into(Place::local(res_local), body);
                self.exit_frame(span);
                let body_ty = self.closed(body.ty);
                let is_never = self.mono.types.is_never(body_ty);
                if !is_never {
                    let commit_arena_op = self.scope_target_ref_operand(*target, true, span);
                    let next = self.new_block(span);
                    self.terminate(
                        Terminator::Call {
                            callee: Callee::Intrinsic(IntrinsicOp::ScopeMergeCommit {
                                addr: ir_addr,
                            }),
                            args: vec![
                                commit_arena_op,
                                Operand::Move(Place::local(lane)),
                                Operand::Move(Place::local(res_local)),
                            ],
                            dest,
                            target: next,
                            cancel: None,
                        },
                        span,
                    );
                    self.cur = next;
                    self.push(InstructionKind::StorageDead(lane), span);
                }
            }
            ExprKind::ForClose {
                iter_local,
                iter_ty,
                close_fn,
                args,
                scope_addrs,
                body,
            } => {
                let it = self.local(*iter_local);
                let plan = if let Some(cf) = *close_fn {
                    Some(ForClosePlan {
                        close_fn: cf,
                        args: args.clone(),
                        scope_addrs: scope_addrs.clone(),
                    })
                } else {
                    self.resolve_for_close_plan(*iter_ty, span)
                };
                self.enter_frame();
                if let Some(plan) = plan
                    && let Some(f) = self.frames.last_mut()
                {
                    f.cleanups.push(FrameCleanup::ForClose {
                        iter_local: it,
                        plan,
                    });
                }
                self.effect(body);
                self.exit_frame(span);
                let unit_ty = self.mono.module.tys.intern(TyKind::Unit);
                if self.ty(e.ty, span) == unit_ty {
                    self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
                }
            }
            ExprKind::CellNew { value } => {
                let val_op = self.operand(value);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::CellNew),
                        args: vec![val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::CellGet { cell } => {
                let cell_op = self.operand(cell);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::CellGet),
                        args: vec![cell_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::CellSet { cell, value } => {
                let cell_op = self.eval_operand_before(cell, std::slice::from_ref(value.as_ref()));
                let val_op = self.operand(value);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::CellSet),
                        args: vec![cell_op, val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::CellReplace { cell, value } => {
                let cell_op = self.eval_operand_before(cell, std::slice::from_ref(value.as_ref()));
                let val_op = self.operand(value);
                let next = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::CellReplace),
                        args: vec![cell_op, val_op],
                        dest,
                        target: next,
                        cancel: None,
                    },
                    span,
                );
                self.cur = next;
            }
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                let cl_ty = self.closed(closure.ty);
                let mut inner_ty = cl_ty;
                let mut deref_count = 0usize;
                let mut all_mut = true;
                while let TyData::Ref {
                    mutable, pointee, ..
                } = *self.mono.types.data(inner_ty)
                {
                    deref_count += 1;
                    all_mut &= mutable;
                    inner_ty = self.mono.types.shallow(pointee);
                }
                if matches!(self.mono.types.data(inner_ty), TyData::FnPtr { .. }) {
                    let args_may_mutate =
                        args.iter().any(|a| !self.expr_is_pure_non_moving_read(a));
                    let mut target_fn = if deref_count == 0 {
                        self.eval_operand_before(closure, args)
                    } else {
                        let mut place = self.place(closure);
                        for _ in 0..deref_count {
                            place.projections.push(Projection::Deref);
                        }
                        Operand::Copy(place)
                    };
                    if args_may_mutate && deref_count > 0 {
                        let fn_ty = self.ty(inner_ty, closure.span);
                        let t = self.temp(fn_ty);
                        self.assign(Place::local(t), Rvalue::Use(target_fn), closure.span);
                        target_fn = Operand::Copy(Place::local(t));
                    }
                    let operands = self.eval_operands_plain(args);
                    let target = self.new_block(span);
                    self.terminate(
                        Terminator::Call {
                            callee: Callee::Indirect(target_fn),
                            args: operands,
                            dest,
                            target,
                            cancel: None,
                        },
                        span,
                    );
                    self.cur = target;
                    return;
                }
                let effective_mode = if deref_count > 0 {
                    // Never emit `ClosureCallMode::Once` through a reference; clamp to
                    // `Shared` or `Mut` matching the underlying closure capability and borrow mutability.
                    let inner_kind = match self.mono.types.data(inner_ty) {
                        TyData::Closure { kind, .. } | TyData::ImplCallable { kind, .. } => {
                            Some(*kind)
                        }
                        TyData::Unit
                        | TyData::Bool
                        | TyData::Never
                        | TyData::Int(_)
                        | TyData::Float(_)
                        | TyData::Adt { .. }
                        | TyData::Tuple(_)
                        | TyData::Union { .. }
                        | TyData::Array { .. }
                        | TyData::Slice(_)
                        | TyData::Ref { .. }
                        | TyData::ScopePtr { .. }
                        | TyData::RawPtr { .. }
                        | TyData::Opaque(_)
                        | TyData::ErrorUnion { .. }
                        | TyData::FnPtr { .. }
                        | TyData::OpaqueReturn { .. }
                        | TyData::Dyn { .. }
                        | TyData::DynCallable { .. }
                        | TyData::BoxDyn { .. }
                        | TyData::Param(_)
                        | TyData::SelfParam
                        | TyData::Assoc { .. }
                        | TyData::ArrayConst { .. }
                        | TyData::ConstParam(_)
                        | TyData::ConstU32(_)
                        | TyData::Type
                        | TyData::Var(_)
                        | TyData::Error => None,
                    };
                    if !all_mut || inner_kind == Some(zil_ir::body::ClosureKind::Fn) {
                        zil_ir::body::ClosureCallMode::Shared
                    } else {
                        match *mode {
                            zil_ir::body::ClosureCallMode::Shared => {
                                zil_ir::body::ClosureCallMode::Shared
                            }
                            zil_ir::body::ClosureCallMode::Mut
                            | zil_ir::body::ClosureCallMode::Once => {
                                zil_ir::body::ClosureCallMode::Mut
                            }
                        }
                    }
                } else {
                    *mode
                };
                // Strict left-to-right evaluation (`_zil_design.md §5.1`, `spec/scope.md §7.4`):
                // evaluate the closure callee BEFORE evaluating its arguments, holding a ghost
                // `Rvalue::Reserve` loan across effecting arguments so the borrow solver decides
                // target-invalidation vs disjoint-field/nested-`Fn~` conflicts from real place
                // and `(scope, type, field)` relations.
                let args_may_effect = args.iter().any(|a| !self.expr_is_pure_non_moving_read(a));
                let mut pin_anchors = Vec::new();
                let place = if deref_count == 0
                    && effective_mode == zil_ir::body::ClosureCallMode::Once
                    && is_place(&closure.kind)
                {
                    match self.eval_operand_before(closure, args) {
                        Operand::Copy(p) | Operand::Move(p) => p,
                        Operand::Const(c) => {
                            let cty = self.ty(closure.ty, closure.span);
                            let t = self.temp(cty);
                            self.assign(
                                Place::local(t),
                                Rvalue::Use(Operand::Const(c)),
                                closure.span,
                            );
                            Place::local(t)
                        }
                        Operand::Pooled(c) => {
                            let cty = self.ty(closure.ty, closure.span);
                            let t = self.temp(cty);
                            self.assign(
                                Place::local(t),
                                Rvalue::Use(Operand::Pooled(c)),
                                closure.span,
                            );
                            Place::local(t)
                        }
                    }
                } else {
                    let pin_callee = args_may_effect && is_place(&closure.kind);
                    let mut p =
                        self.place_pinned_with_anchors(closure, pin_callee, &mut pin_anchors);
                    if pin_callee {
                        if deref_count == 0 {
                            let cty = self.ty(closure.ty, closure.span);
                            self.reserve_place(&p, cty, closure.span, &mut pin_anchors);
                        } else {
                            if !self.is_immutable_local(closure) {
                                let cty = self.ty(closure.ty, closure.span);
                                self.reserve_place(&p, cty, closure.span, &mut pin_anchors);
                            }
                            let mut cur_ty = cl_ty;
                            for _ in 0..deref_count {
                                p.projections.push(Projection::Deref);
                                if let TyData::Ref { pointee, .. } = *self.mono.types.data(cur_ty) {
                                    cur_ty = self.mono.types.shallow(pointee);
                                }
                                let step_ty = self.ty(cur_ty, closure.span);
                                self.reserve_place(&p, step_ty, closure.span, &mut pin_anchors);
                            }
                        }
                    } else {
                        for _ in 0..deref_count {
                            p.projections.push(Projection::Deref);
                        }
                    }
                    p
                };
                let operands = self.eval_operands_plain(args);
                self.release_pin_anchors(&pin_anchors, span);
                let target = self.new_block(span);
                let closure_suspends = resolve_closure_for_suspend(self.mono.types, cl_ty)
                    .is_some_and(|(o, i)| {
                        self.mono
                            .cl_susp
                            .get(o)
                            .and_then(|v| v.get(i))
                            .copied()
                            .unwrap_or(false)
                    });
                let cancel = if closure_suspends && !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Closure {
                            closure: place,
                            mode: effective_mode,
                        },
                        args: operands,
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::TraitCall {
                trait_ref,
                trait_args,
                method_args,
                self_ty,
                method,
                args,
            } => {
                let closed_self = self.closed(*self_ty);
                let closed_args: Vec<Ty> = trait_args.iter().map(|a| self.closed(*a)).collect();
                let closed_method_args: Vec<Ty> =
                    method_args.iter().map(|a| self.closed(*a)).collect();
                let mut found: Option<(FnRef, Vec<Ty>)> = None;
                let impls = self.mono.items.trait_impls.clone();
                for imp in &impls {
                    if imp.trait_ref != *trait_ref {
                        continue;
                    }
                    let Some(impl_args) =
                        self.mono
                            .items
                            .match_impl(imp, closed_self, self.mono.types)
                    else {
                        continue;
                    };
                    let imp_targs: Vec<Ty> = imp
                        .trait_args
                        .iter()
                        .map(|t| {
                            let s = self.mono.types.subst(*t, &impl_args);
                            self.mono.items.normalize_ty(s, self.mono.types)
                        })
                        .collect();
                    if imp_targs != closed_args {
                        continue;
                    }
                    if let Some((_, fn_ref)) = imp.methods.iter().find(|(n, _)| n == method) {
                        found = Some((*fn_ref, impl_args));
                        break;
                    }
                }
                let Some((fn_ref, mut full_args)) = found else {
                    self.failed = true;
                    return;
                };
                full_args.extend(closed_method_args);
                let operands = self.eval_operands_plain(args);
                let Some(f) = self.mono.instance_scoped_with_sharing(
                    fn_ref,
                    full_args,
                    Vec::new(),
                    &[],
                    &self.scope_eq,
                    &[],
                    None,
                    span,
                ) else {
                    self.failed = true;
                    return;
                };
                let target = self.new_block(span);
                let callee_suspends = self
                    .mono
                    .fn_susp
                    .get(fn_ref.0 as usize)
                    .copied()
                    .unwrap_or(false);
                let cancel = if callee_suspends && !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Direct(f),
                        args: operands,
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::DynCall { object, slot, args } => {
                let obj_ty = self.ty(object.ty, object.span);
                let slot_sync_only = {
                    let mut cur = obj_ty;
                    let mut sync = false;
                    for _ in 0..4 {
                        if let Some(TyKind::Ref { pointee, .. }) = self.mono.module.tys.get(cur) {
                            cur = *pointee;
                        } else if let Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) =
                            self.mono.module.tys.get(cur)
                        {
                            sync = self
                                .mono
                                .module
                                .tys
                                .get_dyn(*def)
                                .and_then(|d| d.slots.get(*slot as usize))
                                .is_some_and(|s| s.sync_only);
                            break;
                        } else {
                            break;
                        }
                    }
                    sync
                };
                let (obj, operands) = self.eval_receiver_and_args(object, args);
                let target = self.new_block(span);
                let cancel = if !self.in_defer_unwind && !slot_sync_only {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::DynSlot {
                            object: obj,
                            slot: *slot,
                        },
                        args: operands,
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::IndirectCall { callee, args } => {
                let target_fn = self.eval_operand_before(callee, args);
                let operands = self.eval_operands_plain(args);
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Indirect(target_fn),
                        args: operands,
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::Len(inner) => {
                let place = self.place(inner);
                let usize_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::Usize));
                let i64_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I64));
                let raw = self.temp(usize_ty);
                self.assign(Place::local(raw), Rvalue::Len(place), span);
                self.assign(
                    dest,
                    Rvalue::Convert {
                        operand: Operand::Copy(Place::local(raw)),
                        to: i64_ty,
                    },
                    span,
                );
            }
            ExprKind::ForeignCall { callee, args } => {
                let operands = self.eval_operands_plain(args);
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Foreign(ForeignId(callee.0)),
                        args: operands,
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::Intrinsic { op, args } => {
                if *op == IntrinsicOp::BoxDynCreate
                    && let [arg0] = args.as_slice()
                {
                    let closed_ret = self.closed(e.ty);
                    if let TyData::ErrorUnion { ok, .. } = *self.mono.types.data(closed_ret)
                        && let TyData::BoxDyn {
                            trait_ref: tr,
                            trait_args,
                            assoc_bindings,
                            ..
                        } = self.mono.types.data(ok).clone()
                    {
                        let closed_concrete = self.closed(arg0.ty);
                        self.mono.ensure_dyn_impl(
                            tr,
                            &trait_args,
                            &assoc_bindings,
                            closed_concrete,
                            span,
                        );
                    }
                }
                let operands = self.eval_operands_plain(args);
                let target = self.new_block(span);
                let cancel = if matches!(
                    op,
                    IntrinsicOp::YieldNow
                        | IntrinsicOp::AsyncBlocking
                        | IntrinsicOp::AsyncSleepUntil
                        | IntrinsicOp::AsyncWaitI32
                        | IntrinsicOp::AsyncWaitI64
                        | IntrinsicOp::AsyncWaitTaskScope
                        | IntrinsicOp::AsyncIoWait
                        | IntrinsicOp::TryJoin
                ) && !self.in_defer_unwind
                {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(*op),
                        args: operands,
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::Try(inner) => {
                let is_temp = !is_place(&inner.kind);
                let src = self.place(inner);
                let inner_ty = self.ty(inner.ty, inner.span);
                if let TyKind::ErrorUnion {
                    ok: ok_ty,
                    err: err_ty,
                } = self.tys().kind(inner_ty).clone()
                {
                    let bool_ty = self.mono.module.tys.intern(TyKind::Bool);
                    let tag = self.temp(bool_ty);
                    self.assign(Place::local(tag), Rvalue::ErrorArm(src.clone()), span);
                    let ok_bb = self.new_block(span);
                    let err_bb = self.new_block(span);
                    self.terminate(
                        Terminator::Switch {
                            discr: Operand::Copy(Place::local(tag)),
                            arms: vec![(1, ok_bb)],
                            otherwise: err_bb,
                        },
                        span,
                    );
                    // Error arm: extract error payload, auto-inject into union if needed, settle temp, wrap into enclosing error union, unwind and return.
                    self.cur = err_bb;
                    let err_place = src.clone().project(Projection::ErrorArm(false));
                    if let Some(r) = self.ret {
                        let ret_err_ty = if let TyKind::ErrorUnion { err, .. } =
                            self.tys().kind(self.sig.result)
                        {
                            Some(*err)
                        } else {
                            None
                        };
                        let injected_err = if ret_err_ty == Some(err_ty) {
                            self.use_place(err_place, err_ty)
                        } else if let Some(ret_err_ty) = ret_err_ty
                            && let TyKind::Adt {
                                adt: ret_err_adt,
                                args: ret_err_args,
                            } = *self.tys().kind(ret_err_ty)
                        {
                            let direct_variant = self
                                .tys()
                                .adt(ret_err_adt)
                                .variants
                                .iter()
                                .position(|v| v.fields.len() == 1 && v.fields[0].ty == err_ty);
                            if let Some(v_idx) = direct_variant {
                                let err_val = self.use_place(err_place, err_ty);
                                let u_tmp = self.temp(ret_err_ty);
                                self.assign(
                                    Place::local(u_tmp),
                                    Rvalue::Aggregate {
                                        kind: AggregateKind::Adt {
                                            adt: ret_err_adt,
                                            variant: VariantIdx(v_idx as u32),
                                            args: ret_err_args,
                                        },
                                        operands: vec![err_val],
                                    },
                                    span,
                                );
                                self.use_place(Place::local(u_tmp), ret_err_ty)
                            } else if let TyKind::Adt {
                                adt: src_err_adt,
                                args: src_err_args,
                            } = *self.tys().kind(err_ty)
                            {
                                let src_variants: Vec<TyId> = self
                                    .tys()
                                    .adt(src_err_adt)
                                    .variants
                                    .iter()
                                    .filter_map(|v| (v.fields.len() == 1).then_some(v.fields[0].ty))
                                    .collect();
                                let dst_variants: Vec<TyId> = self
                                    .tys()
                                    .adt(ret_err_adt)
                                    .variants
                                    .iter()
                                    .filter_map(|v| (v.fields.len() == 1).then_some(v.fields[0].ty))
                                    .collect();
                                if src_variants.len() == self.tys().adt(src_err_adt).variants.len()
                                    && src_variants.iter().all(|st| dst_variants.contains(st))
                                {
                                    let u_tmp = self.temp(ret_err_ty);
                                    let i32_ty =
                                        self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                                    let d_tag = self.temp(i32_ty);
                                    self.assign(
                                        Place::local(d_tag),
                                        Rvalue::Discriminant(err_place.clone()),
                                        span,
                                    );
                                    let join_bb = self.new_block(span);
                                    let mut arms = Vec::with_capacity(src_variants.len());
                                    let mut arm_bbs = Vec::with_capacity(src_variants.len());
                                    for (sv_i, &sv_ty) in src_variants.iter().enumerate() {
                                        let bb = self.new_block(span);
                                        let dv_i = dst_variants
                                            .iter()
                                            .position(|&dt| dt == sv_ty)
                                            .unwrap_or(0);
                                        arms.push((sv_i as u128, bb));
                                        arm_bbs.push((sv_i, dv_i, sv_ty, bb));
                                    }
                                    let trap_bb = self.new_block(span);
                                    self.terminate(
                                        Terminator::Switch {
                                            discr: Operand::Copy(Place::local(d_tag)),
                                            arms,
                                            otherwise: trap_bb,
                                        },
                                        span,
                                    );
                                    self.cur = trap_bb;
                                    self.terminate(
                                        Terminator::Trap(zil_ir::body::TrapKind::Explicit),
                                        span,
                                    );
                                    for (sv_i, dv_i, sv_ty, bb) in arm_bbs {
                                        self.cur = bb;
                                        let mut fp = err_place.clone();
                                        fp.projections.push(Projection::Field(FieldRef {
                                            adt: src_err_adt,
                                            variant: VariantIdx(sv_i as u32),
                                            field: FieldIdx(0),
                                            args: src_err_args,
                                        }));
                                        let fv = self.use_place(fp, sv_ty);
                                        self.assign(
                                            Place::local(u_tmp),
                                            Rvalue::Aggregate {
                                                kind: AggregateKind::Adt {
                                                    adt: ret_err_adt,
                                                    variant: VariantIdx(dv_i as u32),
                                                    args: ret_err_args,
                                                },
                                                operands: vec![fv],
                                            },
                                            span,
                                        );
                                        self.goto(join_bb, span);
                                    }
                                    self.cur = join_bb;
                                    self.use_place(Place::local(u_tmp), ret_err_ty)
                                } else {
                                    self.failed = true;
                                    self.use_place(err_place, err_ty)
                                }
                            } else {
                                self.failed = true;
                                self.use_place(err_place, err_ty)
                            }
                        } else {
                            self.use_place(err_place, err_ty)
                        };
                        self.assign(
                            Place::local(r),
                            Rvalue::ErrorUnion {
                                ok: false,
                                value: injected_err,
                                ty: self.sig.result,
                            },
                            span,
                        );
                    }
                    if is_temp && let Some(tl) = src.as_local() {
                        self.push(InstructionKind::StorageDead(tl), span);
                    }
                    self.unwind_to_failure(0, span);
                    let ret_op = match self.ret {
                        Some(r) => self.use_place(Place::local(r), self.sig.result),
                        None => Operand::Const(ConstValue::Unit),
                    };
                    self.terminate(Terminator::Return { value: ret_op }, span);
                    // Success arm: extract ok payload into `dest` and settle the temp immediately.
                    self.cur = ok_bb;
                    let ok_place = src.clone().project(Projection::ErrorArm(true));
                    let ok_val = self.use_place(ok_place, ok_ty);
                    self.assign(dest, Rvalue::Use(ok_val), span);
                    if is_temp && let Some(tl) = src.as_local() {
                        self.push(InstructionKind::StorageDead(tl), span);
                    }
                } else if matches!(self.tys().kind(inner_ty), TyKind::Adt { .. }) {
                    let t = self.mono.types.subst(inner.ty, &self.subst);
                    let closed = self.mono.items.normalize_ty(t, self.mono.types);
                    let closed = self.mono.types.shallow(closed);
                    let TyData::Adt {
                        adt: AdtRef(0),
                        args,
                        ..
                    } = self.mono.types.data(closed).clone()
                    else {
                        self.failed = true;
                        return;
                    };
                    if args.len() != 1 {
                        self.failed = true;
                        return;
                    }
                    let ok_ty = self.ty(args[0], inner.span);
                    let i32_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                    let tag = self.temp(i32_ty);
                    self.assign(Place::local(tag), Rvalue::Discriminant(src.clone()), span);
                    let ok_bb = self.new_block(span);
                    let none_bb = self.new_block(span);
                    self.terminate(
                        Terminator::Switch {
                            discr: Operand::Copy(Place::local(tag)),
                            arms: vec![(1, ok_bb)],
                            otherwise: none_bb,
                        },
                        span,
                    );
                    // None arm: return Option.None (or .ok(Option.None) for U?!E).
                    self.cur = none_bb;
                    if let Some(r) = self.ret {
                        if let TyKind::Adt {
                            adt: ret_adt,
                            args: ret_args,
                        } = *self.tys().kind(self.sig.result)
                        {
                            self.assign(
                                Place::local(r),
                                Rvalue::Aggregate {
                                    kind: AggregateKind::Adt {
                                        adt: ret_adt,
                                        variant: VariantIdx(0),
                                        args: ret_args,
                                    },
                                    operands: Vec::new(),
                                },
                                span,
                            );
                        } else if let TyKind::ErrorUnion { ok: ret_ok_ty, .. } =
                            *self.tys().kind(self.sig.result)
                        {
                            if let TyKind::Adt {
                                adt: ret_adt,
                                args: ret_args,
                            } = *self.tys().kind(ret_ok_ty)
                            {
                                let none_tmp = self.temp(ret_ok_ty);
                                self.assign(
                                    Place::local(none_tmp),
                                    Rvalue::Aggregate {
                                        kind: AggregateKind::Adt {
                                            adt: ret_adt,
                                            variant: VariantIdx(0),
                                            args: ret_args,
                                        },
                                        operands: Vec::new(),
                                    },
                                    span,
                                );
                                let none_op = self.use_place(Place::local(none_tmp), ret_ok_ty);
                                self.assign(
                                    Place::local(r),
                                    Rvalue::ErrorUnion {
                                        ok: true,
                                        value: none_op,
                                        ty: self.sig.result,
                                    },
                                    span,
                                );
                            } else {
                                self.failed = true;
                                return;
                            }
                        } else {
                            self.failed = true;
                            return;
                        }
                    }
                    if is_temp && let Some(tl) = src.as_local() {
                        self.push(InstructionKind::StorageDead(tl), span);
                    }
                    self.unwind_to_failure(0, span);
                    let ret_op = match self.ret {
                        Some(r) => self.use_place(Place::local(r), self.sig.result),
                        None => Operand::Const(ConstValue::Unit),
                    };
                    self.terminate(Terminator::Return { value: ret_op }, span);
                    // Some arm: extract payload field 0 into `dest` and settle temp.
                    self.cur = ok_bb;
                    let mut ok_place = src.clone();
                    match self.field_ref(&src, AdtRef(0), 1, 0, &args, span) {
                        Some(f) => ok_place.projections.push(Projection::Field(f)),
                        None => {
                            self.failed = true;
                            return;
                        }
                    }
                    let ok_val = self.use_place(ok_place, ok_ty);
                    self.assign(dest, Rvalue::Use(ok_val), span);
                    if is_temp && let Some(tl) = src.as_local() {
                        self.push(InstructionKind::StorageDead(tl), span);
                    }
                } else {
                    self.failed = true;
                }
            }
            ExprKind::CtEval(inner) => {
                let ty = self.ty(e.ty, span);
                if let Some(val) = self.eval_ct(inner, e.ty, span) {
                    self.emit_ct_value(dest, &val, ty, span);
                }
            }
            ExprKind::UnsafeBlock(inner) => {
                self.enter_frame();
                self.push(InstructionKind::UnsafeEnter, span);
                if let Some(f) = self.frames.last_mut() {
                    f.cleanups.push(FrameCleanup::UnsafeExit);
                }
                self.into(dest, inner);
                self.exit_frame(span);
            }
            ExprKind::SyncBlock(inner) => {
                self.enter_frame();
                self.push(InstructionKind::SyncEnter, span);
                if let Some(f) = self.frames.last_mut() {
                    f.cleanups.push(FrameCleanup::SyncExit);
                }
                self.into(dest, inner);
                self.exit_frame(span);
            }
            ExprKind::SerialBlock { target, body } => {
                self.emit_serial_block(Some(dest), *target, body, span);
            }
            ExprKind::TaskScopeNew => {
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::TaskScopeNew),
                        args: Vec::new(),
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::Go {
                scope,
                closure,
                captures,
            } => {
                let mut cap_ops = self.eval_operands_plain(captures);
                self.append_compact_closure_arena_captures(&mut cap_ops, span);
                let Some(def) = self.mono.ensure_closure_scoped(
                    self.owner_fn,
                    self.subst.clone(),
                    &self.scope_addrs,
                    &self.scope_eq,
                    *closure,
                    span,
                ) else {
                    self.failed = true;
                    return;
                };
                let Some(args) = self.mono.args_id(&[], span) else {
                    self.failed = true;
                    return;
                };
                let cl_ty = self.mono.module.tys.intern(TyKind::Closure { def, args });
                let cl_tmp = self.temp(cl_ty);
                self.assign(
                    Place::local(cl_tmp),
                    Rvalue::Aggregate {
                        kind: AggregateKind::Closure { def, args },
                        operands: cap_ops,
                    },
                    span,
                );
                let sref = self.task_scope_target_ref_operand(*scope, span);
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::GoSpawn),
                        args: vec![sref, Operand::Move(Place::local(cl_tmp))],
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::TaskWait(inner) => {
                let task_op = self.operand(inner);
                let target = self.new_block(span);
                let cancel = if !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::TaskWait),
                        args: vec![task_op],
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::TaskCancel(inner) => {
                let task_op = self.operand(inner);
                let target = self.new_block(span);
                let cancel = if !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::TaskCancel),
                        args: vec![task_op],
                        dest,
                        target,
                        cancel,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::TaskTryReserve { scope, group } => {
                let sref = self.task_scope_target_ref_operand(*scope, span);
                let mut call_args = vec![sref];
                if let Some(grp) = group {
                    call_args.push(self.operand(grp));
                }
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::TaskTryReserve),
                        args: call_args,
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::TaskReserveStart {
                scope,
                reservation,
                closure,
                captures,
            } => {
                // Evaluate task arguments BEFORE moving the reservation (`spec/async.md §4.5.5`):
                // if argument evaluation returns early or propagates `!`, `drop_elab` drops
                // the unconsumed reservation synchronously and returns the reserved slot.
                let mut cap_ops = self.eval_operands_plain(captures);
                self.append_compact_closure_arena_captures(&mut cap_ops, span);
                let res_op = self.operand(reservation);
                let Some(def) = self.mono.ensure_closure_scoped(
                    self.owner_fn,
                    self.subst.clone(),
                    &self.scope_addrs,
                    &self.scope_eq,
                    *closure,
                    span,
                ) else {
                    self.failed = true;
                    return;
                };
                let Some(args) = self.mono.args_id(&[], span) else {
                    self.failed = true;
                    return;
                };
                let cl_ty = self.mono.module.tys.intern(TyKind::Closure { def, args });
                let cl_tmp = self.temp(cl_ty);
                self.assign(
                    Place::local(cl_tmp),
                    Rvalue::Aggregate {
                        kind: AggregateKind::Closure { def, args },
                        operands: cap_ops,
                    },
                    span,
                );
                let sref = self.task_scope_target_ref_operand(*scope, span);
                let target = self.new_block(span);
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::TaskReserveStart),
                        args: vec![sref, res_op, Operand::Move(Place::local(cl_tmp))],
                        dest,
                        target,
                        cancel: None,
                    },
                    span,
                );
                self.cur = target;
            }
            ExprKind::Select { arms } => {
                let mut cand_ops = Vec::with_capacity(arms.len());
                let mut arm_ret_tys = Vec::with_capacity(arms.len());
                for arm in arms {
                    let mut cap_ops = self.eval_operands_plain(&arm.captures);
                    self.append_compact_closure_arena_captures(&mut cap_ops, arm.span);
                    let Some(def) = self.mono.ensure_closure_scoped(
                        self.owner_fn,
                        self.subst.clone(),
                        &self.scope_addrs,
                        &self.scope_eq,
                        arm.closure,
                        arm.span,
                    ) else {
                        self.failed = true;
                        return;
                    };
                    let Some(args) = self.mono.args_id(&[], arm.span) else {
                        self.failed = true;
                        return;
                    };
                    let cl_ty = self.mono.module.tys.intern(TyKind::Closure { def, args });
                    let cl_tmp = self.temp(cl_ty);
                    self.assign(
                        Place::local(cl_tmp),
                        Rvalue::Aggregate {
                            kind: AggregateKind::Closure { def, args },
                            operands: cap_ops,
                        },
                        arm.span,
                    );
                    cand_ops.push(Operand::Move(Place::local(cl_tmp)));
                    arm_ret_tys.push(self.ty(arm.cand_ty, arm.span));
                }
                let outcome_adt = self.mono.select_outcome_adt(&arm_ret_tys);
                let Some(empty_args) = self.mono.args_id(&[], span) else {
                    self.failed = true;
                    return;
                };
                let outcome_ty = self.mono.module.tys.intern(TyKind::Adt {
                    adt: outcome_adt,
                    args: empty_args,
                });
                let outcome_tmp = self.temp(outcome_ty);
                let dispatch_bb = self.new_block(span);
                let cancel = if !self.in_defer_unwind {
                    Some(self.build_cancel_block(span))
                } else {
                    None
                };
                self.terminate(
                    Terminator::Call {
                        callee: Callee::Intrinsic(IntrinsicOp::SelectRace),
                        args: cand_ops,
                        dest: Place::local(outcome_tmp),
                        target: dispatch_bb,
                        cancel,
                    },
                    span,
                );
                self.cur = dispatch_bb;
                let i32_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                let tag = self.temp(i32_ty);
                self.assign(
                    Place::local(tag),
                    Rvalue::Discriminant(Place::local(outcome_tmp)),
                    span,
                );
                let mut switch_arms = Vec::with_capacity(arms.len());
                let mut arm_bbs = Vec::with_capacity(arms.len());
                for (i, arm) in arms.iter().enumerate() {
                    let bb = self.new_block(arm.span);
                    switch_arms.push((i as u128, bb));
                    arm_bbs.push(bb);
                }
                let unreach = self.new_block(span);
                self.terminate(
                    Terminator::Switch {
                        discr: Operand::Copy(Place::local(tag)),
                        arms: switch_arms,
                        otherwise: unreach,
                    },
                    span,
                );
                self.cur = unreach;
                self.terminate(Terminator::Unreachable, span);

                let join = self.new_block(span);
                for (i, (arm, bb)) in arms.iter().zip(arm_bbs).enumerate() {
                    self.cur = bb;
                    self.enter_frame();
                    let field_place = Place::local(outcome_tmp).field(FieldRef {
                        adt: outcome_adt,
                        variant: VariantIdx::from_index(i),
                        field: FieldIdx(0),
                        args: empty_args,
                    });
                    self.bind_irrefutable(&arm.pat, field_place);
                    self.into(dest.clone(), &arm.handler);
                    self.exit_frame(arm.span);
                    self.goto(join, arm.span);
                }
                self.cur = join;
            }
            ExprKind::Block(stmts) => {
                self.enter_frame();
                let e_ty = self.ty(e.ty, span);
                let is_unit = Some(e_ty) == self.tys().lookup(&TyKind::Unit);
                let is_never = Some(e_ty) == self.tys().lookup(&TyKind::Never);
                let last_idx = stmts.len().saturating_sub(1);
                for (i, s) in stmts.iter().enumerate() {
                    match s {
                        Stmt::Let { pattern, init } => self.let_stmt(pattern, init),
                        Stmt::Expr(x) if i == last_idx && !is_unit && !is_never => {
                            self.into(dest.clone(), x)
                        }
                        Stmt::Expr(x) => self.discard_expr(x),
                        Stmt::Defer(x) => {
                            if let Some(f) = self.frames.last_mut() {
                                f.cleanups.push(FrameCleanup::Defer(x.clone()));
                            }
                        }
                    }
                }
                if is_unit {
                    self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
                }
                self.exit_frame(span);
            }
            ExprKind::LabeledBlock(body) => {
                let exit = self.new_block(span);
                self.loops.push(LoopFrame {
                    break_to: exit,
                    continue_to: None,
                    dest: Some(dest.clone()),
                    depth: self.frames.len(),
                });
                self.into(dest, body);
                self.loops.pop();
                self.goto(exit, span);
                self.cur = exit;
            }
            ExprKind::Loop(body) => {
                let head = self.new_block(span);
                let exit = self.new_block(span);
                self.goto(head, span);
                self.cur = head;
                self.loops.push(LoopFrame {
                    break_to: exit,
                    continue_to: Some(head),
                    dest: Some(dest),
                    depth: self.frames.len(),
                });
                self.enter_frame();
                self.effect(body);
                self.exit_frame(span);
                self.loops.pop();
                self.goto(head, span);
                self.cur = exit;
            }
            ExprKind::Match { scrutinee, arms } => {
                let unit = self.tys().lookup(&TyKind::Unit);
                if Some(self.ty(e.ty, span)) == unit {
                    self.lower_match(scrutinee, arms, None, span);
                    self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
                } else {
                    self.lower_match(scrutinee, arms, Some(dest), span);
                }
            }
            ExprKind::Trap => {
                self.terminate(Terminator::Trap(zil_ir::body::TrapKind::Explicit), span);
            }
            ExprKind::While { .. }
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. } => {
                self.effect(e);
                let unit = self.tys().lookup(&TyKind::Unit);
                if Some(self.ty(e.ty, span)) == unit {
                    self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
                }
            }
            ExprKind::Replace { place, value } => {
                let ty = self.ty(place.ty, place.span);
                let mut pin_anchors = Vec::new();
                let value_may_effect = !self.expr_is_pure_non_moving_read(value);
                let p = self.place_pinned_with_anchors(place, value_may_effect, &mut pin_anchors);
                let rv = self.rvalue(value);
                let v = self.temp(ty);
                self.assign(Place::local(v), rv, span);
                self.release_pin_anchors(&pin_anchors, span);
                if let Some(dl) = dest.as_local() {
                    self.push(
                        InstructionKind::Replace {
                            place: p,
                            value: Operand::Move(Place::local(v)),
                            old: dl,
                        },
                        span,
                    );
                } else {
                    let old = self.temp(ty);
                    self.push(
                        InstructionKind::Replace {
                            place: p,
                            value: Operand::Move(Place::local(v)),
                            old,
                        },
                        span,
                    );
                    self.assign(dest, Rvalue::Use(Operand::Move(Place::local(old))), span);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::PtrAdd { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ErrorInject { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Adt { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat(_) => {
                let rv = self.rvalue(e);
                self.assign(dest, rv, span);
            }
            ExprKind::UnionInject { value } => {
                let union_ty = self.closed(e.ty);
                let src_closed = self.closed(value.ty);
                let val_ty = self.ty(value.ty, value.span);
                let TyData::Union { members, dedup } = self.mono.types.data(union_ty).clone()
                else {
                    self.failed = true;
                    return;
                };
                let Some(lowered) = self.mono.lower_union(&members, dedup, span) else {
                    self.failed = true;
                    return;
                };
                let find_union_member = |tys: &zil_ir::body::TyTable,
                                         members: &[TyId],
                                         target: TyId|
                 -> Option<usize> {
                    if let Some(pos) = members.iter().position(|&m| m == target) {
                        return Some(pos);
                    }
                    let mut matches = members
                        .iter()
                        .enumerate()
                        .filter(|&(_, &m)| tys.same_erased_region(m, target))
                        .map(|(i, _)| i);
                    let first = matches.next()?;
                    if matches.next().is_some() {
                        None
                    } else {
                        Some(first)
                    }
                };
                match lowered {
                    UnionLowered::Single(single_ty)
                        if single_ty == val_ty
                            || self.mono.module.tys.same_erased_region(single_ty, val_ty) =>
                    {
                        self.into(dest, value);
                    }
                    UnionLowered::Adt {
                        adt: dst_adt,
                        args: dst_args,
                        member_tys: dst_member_ids,
                    } => {
                        let union_ir_ty = self.ty(e.ty, span);
                        if val_ty == union_ir_ty
                            || self.mono.module.tys.same_erased_region(val_ty, union_ir_ty)
                        {
                            self.into(dest, value);
                        } else if let Some(variant) =
                            find_union_member(&self.mono.module.tys, &dst_member_ids, val_ty)
                        {
                            let op = self.operand(value);
                            self.assign(
                                dest,
                                Rvalue::Aggregate {
                                    kind: AggregateKind::Adt {
                                        adt: dst_adt,
                                        variant: VariantIdx(variant as u32),
                                        args: dst_args,
                                    },
                                    operands: vec![op],
                                },
                                span,
                            );
                        } else if let TyData::Union {
                            members: src_members,
                            dedup: src_dedup,
                        } = self.mono.types.data(src_closed).clone()
                            && let Some(UnionLowered::Adt {
                                adt: src_adt,
                                args: src_args,
                                member_tys: src_member_ids,
                            }) = self.mono.lower_union(&src_members, src_dedup, value.span)
                        {
                            // Widen a sub-union (e.g. `E = B | C` into `A | B | C`) by switching
                            // on the source discriminant and re-tagging each variant payload.
                            let src_place = self.place(value);
                            let i32_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                            let tag = self.temp(i32_ty);
                            self.assign(
                                Place::local(tag),
                                Rvalue::Discriminant(src_place.clone()),
                                span,
                            );
                            let join = self.new_block(span);
                            let unreachable = self.new_block(span);
                            let mut switch_arms = Vec::with_capacity(src_member_ids.len());
                            let mut arm_info = Vec::with_capacity(src_member_ids.len());
                            for (src_v, &src_member_ty) in src_member_ids.iter().enumerate() {
                                let Some(dst_v) = find_union_member(
                                    &self.mono.module.tys,
                                    &dst_member_ids,
                                    src_member_ty,
                                ) else {
                                    self.failed = true;
                                    return;
                                };
                                let bb = self.new_block(span);
                                switch_arms.push((src_v as u128, bb));
                                arm_info.push((bb, src_v as u32, dst_v as u32, src_member_ty));
                            }
                            self.terminate(
                                Terminator::Switch {
                                    discr: Operand::Copy(Place::local(tag)),
                                    arms: switch_arms,
                                    otherwise: unreachable,
                                },
                                span,
                            );
                            for (bb, src_v, dst_v, src_member_ty) in arm_info {
                                self.cur = bb;
                                let mut sub = src_place.clone();
                                sub.projections.push(Projection::Field(FieldRef {
                                    adt: src_adt,
                                    variant: VariantIdx(src_v),
                                    field: FieldIdx(0),
                                    args: src_args,
                                }));
                                let op = self.use_place(sub, src_member_ty);
                                self.assign(
                                    dest.clone(),
                                    Rvalue::Aggregate {
                                        kind: AggregateKind::Adt {
                                            adt: dst_adt,
                                            variant: VariantIdx(dst_v),
                                            args: dst_args,
                                        },
                                        operands: vec![op],
                                    },
                                    span,
                                );
                                self.goto(join, span);
                            }
                            self.cur = join;
                        } else {
                            self.failed = true;
                        }
                    }
                    UnionLowered::Single(_) => {
                        self.failed = true;
                    }
                }
            }
        }
    }

    pub(super) fn is_ct_escapable(&mut self, ty: Ty, depth: u32) -> bool {
        if depth > 64 {
            return false;
        }
        let ty = self.mono.items.normalize_ty(ty, self.mono.types);
        let data = self.mono.types.data(self.mono.types.shallow(ty)).clone();
        match data {
            TyData::Unit
            | TyData::Bool
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::FnPtr { .. } => true,
            TyData::Tuple(items) => items.iter().all(|t| self.is_ct_escapable(*t, depth + 1)),
            TyData::Array { element, .. } => self.is_ct_escapable(element, depth + 1),
            TyData::ErrorUnion { ok, err } => {
                self.is_ct_escapable(ok, depth + 1) && self.is_ct_escapable(err, depth + 1)
            }
            TyData::Adt { adt, args, .. } => {
                let decl = self.mono.items.adt(adt);
                match decl.kind {
                    AdtKind::Record | AdtKind::Enum => {
                        let fields: Vec<Ty> = decl
                            .variants
                            .iter()
                            .flat_map(|v| v.fields.iter().map(|f| f.ty))
                            .collect();
                        fields.into_iter().all(|f| {
                            let ft = self.mono.types.subst(f, &args);
                            self.is_ct_escapable(ft, depth + 1)
                        })
                    }
                }
            }
            TyData::Type
            | TyData::Never
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::Union { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::ArrayConst { .. }
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::Var(_)
            | TyData::Error => false,
        }
    }

    pub(super) fn eval_ct(&mut self, inner: &Expr, result_ty: Ty, span: Span) -> Option<CtValue> {
        if self.mono.ct.is_none() {
            self.mono
                .diags
                .push(diag::unsupported("compile-time evaluation", span));
            self.failed = true;
            return None;
        }
        let closed_ty = self.closed(result_ty);
        if !self.mono.is_ct_eval && !self.is_ct_escapable(closed_ty, 0) {
            self.mono.diags.push(diag::error(
                diag::RESOURCE_TYPE,
                span,
                "non-serializable or owning value cannot escape from compile-time evaluation to runtime",
            ));
            self.failed = true;
            return None;
        }
        let subst = self.subst.clone();
        let ct_handle = self.mono.ct.take();
        let seeded_susp = self.mono.seeded_fn_susp.clone();
        let reused_fns = self.mono.reused_fns.clone();
        let mut ct_mono = Mono::new_with_store(
            self.mono.items,
            self.mono.types,
            self.mono.thir.reborrow(),
            seeded_susp,
            reused_fns,
            self.mono.diags,
            self.mono.limits,
            ct_handle,
        );
        ct_mono.is_ct_eval = true;
        ct_mono.lower_foreigns();
        let Some(result) = ct_mono.lower_ty(closed_ty, span) else {
            let reinferred = ct_mono.reinferred_roots;
            let ct_fn_susp = std::mem::take(&mut ct_mono.fn_susp);
            let ct_cl_susp = std::mem::take(&mut ct_mono.cl_susp);
            self.mono.ct = ct_mono.ct.take();
            drop(ct_mono);
            if reinferred > 0 {
                self.mono.fn_susp = ct_fn_susp;
                self.mono.cl_susp = ct_cl_susp;
                self.mono.reinferred_roots += reinferred;
            }
            self.failed = true;
            return None;
        };
        let sig = FnSig {
            params: Vec::new(),
            result,
            type_params: 0,
            region_params: 0,
            role: FnRole::Normal,
            resume_mode: ResumeMode::Local,
            state_contracts: Vec::new(),
        };
        let body_expr = if ct_mono.types.is_never(inner.ty) {
            inner.clone()
        } else {
            Expr {
                kind: ExprKind::Return(Some(Box::new(inner.clone()))),
                ty: inner.ty,
                span,
            }
        };
        let synthetic_thir = ThirFn {
            locals: self.locals_info.clone(),
            params: Vec::new(),
            body: body_expr,
            closures: Vec::new(),
            opaque_return: None,
            opaque_return_ty: None,
        };
        let mut b = Builder::new(
            &mut ct_mono,
            self.owner_fn,
            &synthetic_thir,
            subst,
            self.scope_addrs.clone(),
            self.scope_eq.clone(),
            sig.clone(),
        );
        b.function(&synthetic_thir);
        let failed = b.failed;
        let (body, _) = b.finish();
        if failed {
            let reinferred = ct_mono.reinferred_roots;
            let ct_fn_susp = std::mem::take(&mut ct_mono.fn_susp);
            let ct_cl_susp = std::mem::take(&mut ct_mono.cl_susp);
            self.mono.ct = ct_mono.ct.take();
            drop(ct_mono);
            if reinferred > 0 {
                self.mono.fn_susp = ct_fn_susp;
                self.mono.cl_susp = ct_cl_susp;
                self.mono.reinferred_roots += reinferred;
            }
            self.failed = true;
            return None;
        }
        let entry = FnId::from_index(ct_mono.module.functions.len());
        ct_mono.module.functions.push(Function {
            name: "$ct_eval".to_string(),
            sig,
            body,
        });
        ct_mono.run();
        let ct_module = std::mem::take(&mut ct_mono.module);
        let reinferred = ct_mono.reinferred_roots;
        let ct_fn_susp = std::mem::take(&mut ct_mono.fn_susp);
        let ct_cl_susp = std::mem::take(&mut ct_mono.cl_susp);
        self.mono.ct = ct_mono.ct.take();
        drop(ct_mono);
        if reinferred > 0 {
            self.mono.fn_susp = ct_fn_susp;
            self.mono.cl_susp = ct_cl_susp;
            self.mono.reinferred_roots += reinferred;
        }
        let evaluator = self.mono.ct.as_deref_mut()?;
        match evaluator.eval(ct_module, entry, span) {
            Ok(v) => Some(v),
            Err(d) => {
                self.mono.diags.push(d);
                self.failed = true;
                None
            }
        }
    }

    pub(super) fn emit_ct_value(&mut self, dest: Place, val: &CtValue, ty: TyId, span: Span) {
        match val {
            CtValue::Unit => {
                self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
            }
            CtValue::Bool(b) => {
                self.assign(
                    dest,
                    Rvalue::Use(Operand::Const(ConstValue::Bool(*b))),
                    span,
                );
            }
            CtValue::Int { ty: ity, bits } => {
                self.assign(
                    dest,
                    Rvalue::Use(Operand::Const(ConstValue::Int {
                        ty: *ity,
                        bits: *bits,
                    })),
                    span,
                );
            }
            CtValue::Float { ty: fty, bits } => {
                self.assign(
                    dest,
                    Rvalue::Use(Operand::Const(ConstValue::Float {
                        ty: *fty,
                        bits: *bits,
                    })),
                    span,
                );
            }
            CtValue::Aggregate { variant, fields } => {
                let kind_ty = self.tys().kind(ty).clone();
                match kind_ty {
                    TyKind::Tuple(elem_tys) => {
                        let mut ops = Vec::with_capacity(fields.len());
                        for (f, ft) in fields.iter().zip(elem_tys) {
                            ops.push(self.emit_ct_operand(f, ft, span));
                        }
                        self.assign(
                            dest,
                            Rvalue::Aggregate {
                                kind: AggregateKind::Tuple,
                                operands: ops,
                            },
                            span,
                        );
                    }
                    TyKind::Array { element, .. } => {
                        let mut ops = Vec::with_capacity(fields.len());
                        for f in fields {
                            ops.push(self.emit_ct_operand(f, element, span));
                        }
                        self.assign(
                            dest,
                            Rvalue::Aggregate {
                                kind: AggregateKind::Array { element },
                                operands: ops,
                            },
                            span,
                        );
                    }
                    TyKind::Adt { adt, args } => {
                        let v_idx = VariantIdx(variant.unwrap_or(0));
                        let mut ops = Vec::with_capacity(fields.len());
                        for (i, f) in fields.iter().enumerate() {
                            let ft = self
                                .tys()
                                .field_ty(adt, v_idx, FieldIdx::from_index(i), args)
                                .unwrap_or_else(|| self.mono.module.tys.intern(TyKind::Unit));
                            ops.push(self.emit_ct_operand(f, ft, span));
                        }
                        self.assign(
                            dest,
                            Rvalue::Aggregate {
                                kind: AggregateKind::Adt {
                                    adt,
                                    variant: v_idx,
                                    args,
                                },
                                operands: ops,
                            },
                            span,
                        );
                    }
                    TyKind::Unit
                    | TyKind::Bool
                    | TyKind::Never
                    | TyKind::Int(_)
                    | TyKind::Float(_)
                    | TyKind::Slice(_)
                    | TyKind::Ref { .. }
                    | TyKind::ScopePtr { .. }
                    | TyKind::RawPtr { .. }
                    | TyKind::ErrorUnion { .. }
                    | TyKind::FnPtr { .. }
                    | TyKind::Closure { .. }
                    | TyKind::Dyn { .. }
                    | TyKind::BoxDyn { .. }
                    | TyKind::Param(_)
                    | TyKind::Opaque(_) => {
                        self.failed = true;
                    }
                }
            }
            CtValue::ErrorUnion { ok, payload } => {
                let TyKind::ErrorUnion {
                    ok: ok_ty,
                    err: err_ty,
                } = self.tys().kind(ty).clone()
                else {
                    self.failed = true;
                    return;
                };
                let arm_ty = if *ok { ok_ty } else { err_ty };
                let op = self.emit_ct_operand(payload, arm_ty, span);
                self.assign(
                    dest,
                    Rvalue::ErrorUnion {
                        ok: *ok,
                        value: op,
                        ty,
                    },
                    span,
                );
            }
        }
    }

    pub(super) fn emit_ct_operand(&mut self, val: &CtValue, ty: TyId, span: Span) -> Operand {
        match val {
            CtValue::Unit => Operand::Const(ConstValue::Unit),
            CtValue::Bool(b) => Operand::Const(ConstValue::Bool(*b)),
            CtValue::Int { ty: ity, bits } => Operand::Const(ConstValue::Int {
                ty: *ity,
                bits: *bits,
            }),
            CtValue::Float { ty: fty, bits } => Operand::Const(ConstValue::Float {
                ty: *fty,
                bits: *bits,
            }),
            CtValue::Aggregate { .. } | CtValue::ErrorUnion { .. } => {
                let t = self.temp(ty);
                self.emit_ct_value(Place::local(t), val, ty, span);
                self.use_place(Place::local(t), ty)
            }
        }
    }

    /// Evaluates a boolean and returns the (true, false) successor blocks.
    pub(super) fn branch(&mut self, cond: &Expr) -> (BlockId, BlockId) {
        let t = self.new_block(cond.span);
        let f = self.new_block(cond.span);
        self.branch_to(cond, t, f);
        (t, f)
    }

    fn branch_to(&mut self, cond: &Expr, t: BlockId, f: BlockId) {
        if let ExprKind::Logical { and, lhs, rhs } = &cond.kind {
            if *and {
                let lhs_t = self.new_block(cond.span);
                self.branch_to(lhs, lhs_t, f);
                self.cur = lhs_t;
                self.branch_to(rhs, t, f);
            } else {
                let lhs_f = self.new_block(cond.span);
                self.branch_to(lhs, t, lhs_f);
                self.cur = lhs_f;
                self.branch_to(rhs, t, f);
            }
            return;
        }
        let c = self.operand(cond);
        self.terminate(
            Terminator::Switch {
                discr: c,
                arms: vec![(0, f)],
                otherwise: t,
            },
            cond.span,
        );
    }

    // ---- statements --------------------------------------------------------

    pub(super) fn effect(&mut self, e: &Expr) {
        let span = e.span;
        match &e.kind {
            ExprKind::UnsafeBlock(inner) => {
                self.enter_frame();
                self.push(InstructionKind::UnsafeEnter, span);
                if let Some(f) = self.frames.last_mut() {
                    f.cleanups.push(FrameCleanup::UnsafeExit);
                }
                self.effect(inner);
                self.exit_frame(span);
            }
            ExprKind::SyncBlock(inner) => {
                self.enter_frame();
                self.push(InstructionKind::SyncEnter, span);
                if let Some(f) = self.frames.last_mut() {
                    f.cleanups.push(FrameCleanup::SyncExit);
                }
                self.effect(inner);
                self.exit_frame(span);
            }
            ExprKind::SerialBlock { target, body } => {
                self.emit_serial_block(None, *target, body, span);
            }
            ExprKind::Block(stmts) => {
                self.enter_frame();
                for s in stmts {
                    match s {
                        Stmt::Let { pattern, init } => self.let_stmt(pattern, init),
                        Stmt::Expr(x) => self.discard_expr(x),
                        Stmt::Defer(x) => {
                            if let Some(f) = self.frames.last_mut() {
                                f.cleanups.push(FrameCleanup::Defer(x.clone()));
                            }
                        }
                    }
                }
                self.exit_frame(span);
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let (t, f) = self.branch(cond);
                let join = self.new_block(span);
                self.cur = t;
                self.effect(then);
                self.goto(join, span);
                self.cur = f;
                if let Some(o) = otherwise {
                    self.effect(o);
                }
                self.goto(join, span);
                self.cur = join;
            }
            ExprKind::Match { scrutinee, arms } => self.lower_match(scrutinee, arms, None, span),
            ExprKind::LabeledBlock(body) => {
                let ty = self.ty(e.ty, span);
                if self.needs_cleanup(ty) {
                    let t = self.temp(ty);
                    self.into(Place::local(t), e);
                    self.push(
                        InstructionKind::Drop {
                            place: Place::local(t),
                        },
                        span,
                    );
                } else {
                    let exit = self.new_block(span);
                    self.loops.push(LoopFrame {
                        break_to: exit,
                        continue_to: None,
                        dest: None,
                        depth: self.frames.len(),
                    });
                    self.effect(body);
                    self.loops.pop();
                    self.goto(exit, span);
                    self.cur = exit;
                }
            }
            ExprKind::Loop(body) => {
                let ty = self.ty(e.ty, span);
                if self.needs_cleanup(ty) {
                    let t = self.temp(ty);
                    self.into(Place::local(t), e);
                    self.push(
                        InstructionKind::Drop {
                            place: Place::local(t),
                        },
                        span,
                    );
                } else {
                    let head = self.new_block(span);
                    let exit = self.new_block(span);
                    self.goto(head, span);
                    self.cur = head;
                    self.loops.push(LoopFrame {
                        break_to: exit,
                        continue_to: Some(head),
                        dest: None,
                        depth: self.frames.len(),
                    });
                    self.enter_frame();
                    self.effect(body);
                    self.exit_frame(span);
                    self.loops.pop();
                    self.goto(head, span);
                    self.cur = exit;
                }
            }
            ExprKind::While { cond, body } => {
                let head = self.new_block(span);
                let exit = self.new_block(span);
                self.goto(head, span);
                self.cur = head;
                let (t, f) = self.branch(cond);
                self.cur = f;
                self.goto(exit, span);
                self.cur = t;
                self.loops.push(LoopFrame {
                    break_to: exit,
                    continue_to: Some(head),
                    dest: None,
                    depth: self.frames.len(),
                });
                self.effect(body);
                self.loops.pop();
                self.goto(head, span);
                self.cur = exit;
            }
            ExprKind::Trap => {
                self.terminate(Terminator::Trap(zil_ir::body::TrapKind::Explicit), span);
            }
            ExprKind::Break(up, val_opt) => {
                let Some(idx) = self.loops.len().checked_sub(1 + *up) else {
                    self.failed = true;
                    return;
                };
                let frame = self.loops[idx].clone();
                match (val_opt.as_deref(), frame.dest) {
                    (Some(val), Some(dest)) => self.into(dest, val),
                    (Some(val), None) => self.discard_expr(val),
                    (None, Some(dest)) => {
                        self.assign(dest, Rvalue::Use(Operand::Const(ConstValue::Unit)), span);
                    }
                    (None, None) => {}
                }
                self.unwind_to(frame.depth, span);
                self.goto(frame.break_to, span);
            }
            ExprKind::Continue(up) => {
                let Some(idx) = self.loops.len().checked_sub(1 + *up) else {
                    self.failed = true;
                    return;
                };
                let frame = self.loops[idx].clone();
                let Some(target) = frame.continue_to else {
                    self.failed = true;
                    return;
                };
                self.unwind_to(frame.depth, span);
                self.goto(target, span);
            }
            ExprKind::Return(value) => {
                let is_failure = value.as_deref().is_some_and(is_statically_failure_return);
                if let Some(v) = value {
                    if let Some(r) = self.ret {
                        self.into(Place::local(r), v);
                    } else {
                        self.discard_expr(v);
                    }
                }
                if is_failure {
                    self.unwind_to_failure(0, span);
                } else {
                    self.unwind_to(0, span);
                }
                let operand = match self.ret {
                    Some(r) => {
                        let ty = self.sig.result;
                        self.use_place(Place::local(r), ty)
                    }
                    None => Operand::Const(ConstValue::Unit),
                };
                self.terminate(Terminator::Return { value: operand }, span);
            }
            ExprKind::Assign { place, op, value } => {
                let ty = self.ty(place.ty, place.span);
                let rhs_may_mutate = !self.expr_is_pure_non_moving_read(value);
                let mut pin_anchors = Vec::new();
                let p = self.place_pinned_with_anchors(place, rhs_may_mutate, &mut pin_anchors);
                let rv = match op {
                    Some(op) => {
                        let lhs_tmp = self.temp(ty);
                        self.assign(
                            Place::local(lhs_tmp),
                            Rvalue::Use(Operand::Copy(p.clone())),
                            place.span,
                        );
                        let rhs = self.operand(value);
                        Rvalue::Binary {
                            op: *op,
                            lhs: Operand::Copy(Place::local(lhs_tmp)),
                            rhs,
                        }
                    }
                    None => self.rvalue(value),
                };
                self.release_pin_anchors(&pin_anchors, span);
                if !self.needs_cleanup(ty) {
                    self.assign(p, rv, span);
                } else if p.first_deref().is_some() {
                    let v = self.temp(ty);
                    self.assign(Place::local(v), rv, span);
                    let old = self.temp(ty);
                    self.push(
                        InstructionKind::Replace {
                            place: p,
                            value: Operand::Move(Place::local(v)),
                            old,
                        },
                        span,
                    );
                    self.push(
                        InstructionKind::Drop {
                            place: Place::local(old),
                        },
                        span,
                    );
                } else {
                    let v = self.temp(ty);
                    self.assign(Place::local(v), rv, span);
                    let idx = self.blocks[self.cur.index()].instructions.len();
                    self.push(InstructionKind::Drop { place: p.clone() }, span);
                    self.auto_drops.insert((self.cur, idx));
                    self.assign(p, Rvalue::Use(Operand::Move(Place::local(v))), span);
                }
            }
            ExprKind::Swap { left, right } => {
                let mut pin_anchors = Vec::new();
                let right_may_effect = !self.expr_is_pure_non_moving_read(right);
                let lp = self.place_pinned_with_anchors(left, right_may_effect, &mut pin_anchors);
                let rp = self.place(right);
                self.release_pin_anchors(&pin_anchors, span);
                self.push(
                    InstructionKind::Swap {
                        left: lp,
                        right: rp,
                    },
                    span,
                );
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_) => {}
            ExprKind::Field { .. }
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::Deref(_)
            | ExprKind::ScopeDeref { .. }
                if self.is_existing_place(e) =>
            {
                let _ = self.place(e);
            }
            ExprKind::Call { .. }
            | ExprKind::Replace { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ClosureCall { .. }
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ForeignCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Logical { .. }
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
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::Select { .. }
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
            | ExprKind::UnsizeDyn { .. }
            | ExprKind::PtrAdd { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Convert { .. }
            | ExprKind::Adt { .. }
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::ArrayRepeat(_) => {
                // Evaluated for its side effects/checks; the value is discarded.
                let ty = self.ty(e.ty, span);
                let t = self.temp(ty);
                self.into(Place::local(t), e);
                if self.needs_cleanup(ty) {
                    self.push(
                        InstructionKind::Drop {
                            place: Place::local(t),
                        },
                        span,
                    );
                }
            }
        }
    }

    fn is_existing_place(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Local(_) | ExprKind::Capture(_) => true,
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Index { base, .. } => self.is_existing_place(base),
            ExprKind::Deref(base) | ExprKind::ScopeDeref { ptr: base, .. } => {
                if self.is_existing_place(base) {
                    true
                } else {
                    let bty = self.ty(base.ty, base.span);
                    !self.needs_cleanup(bty)
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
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
            | ExprKind::ScopeMerge { .. }
            | ExprKind::ForClose { .. }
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
            | ExprKind::Break(..)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => false,
        }
    }

    pub(super) fn discard_expr(&mut self, e: &Expr) {
        let span = e.span;
        self.enter_frame();
        if self.is_existing_place(e) {
            let _ = self.place(e);
        } else {
            let ty = self.ty(e.ty, span);
            if !matches!(self.tys().kind(ty), TyKind::Unit | TyKind::Never) {
                let t = Local::from_index(self.locals.len());
                self.locals.push(LocalDecl { ty, name: None });
                self.into(Place::local(t), e);
                self.push_auto_drop(t, span);
            } else {
                self.effect(e);
            }
        }
        self.exit_frame(span);
    }

    pub(super) fn let_stmt(&mut self, pattern: &Pat, init: &Expr) {
        if matches!(pattern.kind, PatKind::Wild) {
            self.discard_expr(init);
            return;
        }
        if let PatKind::Binding(l) = pattern.kind {
            let info = self.locals_info[l.0 as usize].clone();
            let local = self.bind_local(l, &info);
            self.declare(local, pattern.span);
            self.into(Place::local(local), init);
            return;
        }
        let source = self.place(init);
        self.bind_irrefutable(pattern, source);
    }

    pub(super) fn bind_irrefutable(&mut self, pattern: &Pat, source: Place) {
        let rows = vec![Row {
            cols: vec![(source, pattern)],
            bindings: Vec::new(),
            arm: 0,
        }];
        // An irrefutable pattern simplifies to bindings only.
        let mut rows = rows;
        self.simplify(&mut rows);
        let row = rows.pop();
        if let Some(row) = row {
            for (local, place, ref_mut) in row.bindings {
                self.declare(local, pattern.span);
                let rv = match ref_mut {
                    Some(mutability) => Rvalue::Ref {
                        region: Region::Static,
                        mutability,
                        place,
                    },
                    None => {
                        let ty = self.locals[local.index()].ty;
                        Rvalue::Use(self.use_place(place, ty))
                    }
                };
                self.assign(Place::local(local), rv, pattern.span);
            }
        }
    }

    // ---- match -------------------------------------------------------------

    pub(super) fn lower_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[Arm],
        dest: Option<Place>,
        span: Span,
    ) {
        self.enter_frame();
        let source = self.place(scrutinee);
        let match_temps = self
            .frames
            .last()
            .map(|f| f.temps.clone())
            .unwrap_or_default();
        let arm_blocks: Vec<BlockId> = arms.iter().map(|a| self.new_block(a.span)).collect();
        let join = self.new_block(span);
        let rows: Vec<Row<'_>> = arms
            .iter()
            .enumerate()
            .map(|(i, a)| Row {
                cols: vec![(source.clone(), &a.pattern)],
                bindings: Vec::new(),
                arm: i,
            })
            .collect();
        let mut arm_bindings: Vec<Vec<Local>> = vec![Vec::new(); arms.len()];
        let prev_reported_exhaustive = std::mem::replace(&mut self.reported_exhaustive, false);
        self.decide(
            rows,
            scrutinee.ty,
            arms,
            &arm_blocks,
            &mut arm_bindings,
            span,
        );
        self.reported_exhaustive = prev_reported_exhaustive;
        self.frames.pop();
        for (i, arm) in arms.iter().enumerate() {
            self.cur = arm_blocks[i];
            for t in match_temps.iter().rev().copied() {
                self.push_auto_drop(t, arm.span);
                self.push(InstructionKind::StorageDead(t), arm.span);
            }
            self.enter_frame();
            if let Some(f) = self.frames.last_mut() {
                f.cleanups = arm_bindings[i]
                    .iter()
                    .rev()
                    .copied()
                    .map(FrameCleanup::Local)
                    .collect();
            }
            match &dest {
                Some(d) => self.into(d.clone(), &arm.body),
                None => self.effect(&arm.body),
            }
            self.exit_frame(arm.span);
            self.goto(join, arm.span);
        }
        self.cur = join;
    }

    /// Expands irrefutable structure: wildcards vanish, bindings are
    /// recorded, tuples and single-variant records become sub-columns.
    pub(super) fn simplify<'t>(&mut self, rows: &mut [Row<'t>]) {
        for row in rows.iter_mut() {
            let mut out = Vec::new();
            let mut work: VecDeque<(Place, &'t Pat)> = row.cols.drain(..).collect();
            while let Some((place, pat)) = work.pop_front() {
                match &pat.kind {
                    PatKind::Wild => {}
                    PatKind::Binding(l) => {
                        let local = match self.map[l.0 as usize] {
                            Some(local) => local,
                            None => {
                                let info = self.locals_info[l.0 as usize].clone();
                                self.bind_local(*l, &info)
                            }
                        };
                        row.bindings.push((local, place, None));
                    }
                    PatKind::RefBinding { local: l, mutable } => {
                        let local = match self.map[l.0 as usize] {
                            Some(local) => local,
                            None => {
                                let info = self.locals_info[l.0 as usize].clone();
                                self.bind_local(*l, &info)
                            }
                        };
                        let m = if *mutable {
                            Mutability::Exclusive
                        } else {
                            Mutability::Shared
                        };
                        row.bindings.push((local, place, Some(m)));
                    }
                    PatKind::Deref(inner) => {
                        let mut sub = place.clone();
                        sub.projections.push(Projection::Deref);
                        work.push_back((sub, inner.as_ref()));
                    }
                    PatKind::Tuple(items) => {
                        for (i, p) in items.iter().enumerate() {
                            let mut sub = place.clone();
                            sub.projections.push(Projection::TupleField(i as u32));
                            work.push_back((sub, p));
                        }
                    }
                    PatKind::Adt {
                        adt,
                        variant,
                        args,
                        fields,
                    } if self.mono.items.adt(*adt).kind != AdtKind::Enum => {
                        for (i, p) in fields.iter().enumerate() {
                            let mut sub = place.clone();
                            match self.field_ref(&place, *adt, *variant, i as u32, args, pat.span) {
                                Some(f) => sub.projections.push(Projection::Field(f)),
                                None => self.failed = true,
                            }
                            work.push_back((sub, p));
                        }
                    }
                    PatKind::Lit(_)
                    | PatKind::Adt { .. }
                    | PatKind::ErrorArm { .. }
                    | PatKind::UnionArm { .. } => out.push((place, pat)),
                }
            }
            row.cols = out;
        }
    }

    #[cold]
    #[inline(never)]
    fn is_uninhabited_witness_ty(&mut self, ty: Ty) -> bool {
        let closed = self.closed(ty);
        match self.mono.types.data(closed) {
            TyData::Never => true,
            TyData::Adt { adt, .. } => {
                let decl = self.mono.items.adt(*adt);
                decl.kind == AdtKind::Enum && decl.variants.is_empty()
            }
            TyData::Unit
            | TyData::Bool
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::ErrorUnion { .. }
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => false,
        }
    }

    #[cold]
    #[inline(never)]
    fn uncovered_witnesses<'t>(
        &mut self,
        col_tys: &[Ty],
        rows: &[Vec<WitnessPat<'t>>],
        limit: usize,
        depth: u32,
    ) -> Vec<Vec<MatchWitness>> {
        if limit == 0 {
            return Vec::new();
        }
        if col_tys.is_empty() {
            return if rows.is_empty() {
                vec![Vec::new()]
            } else {
                Vec::new()
            };
        }
        if depth >= 32 {
            return if rows.is_empty() {
                vec![vec![MatchWitness::Wild; col_tys.len()]]
            } else {
                Vec::new()
            };
        }

        let ty0 = self.closed(col_tys[0]);
        if self.is_uninhabited_witness_ty(ty0) {
            return Vec::new();
        }

        if rows.is_empty() && depth > 0 {
            for &ct in &col_tys[1..] {
                if self.is_uninhabited_witness_ty(ct) {
                    return Vec::new();
                }
            }
            return vec![vec![MatchWitness::Wild; col_tys.len()]];
        }

        if !rows.is_empty() && rows.iter().all(|r| r[0].is_wild()) {
            let rest_rows: Vec<Vec<WitnessPat<'t>>> =
                rows.iter().map(|r| r[1..].to_vec()).collect();
            let sub = self.uncovered_witnesses(&col_tys[1..], &rest_rows, limit, depth + 1);
            return sub
                .into_iter()
                .map(|mut w| {
                    w.insert(0, MatchWitness::Wild);
                    w
                })
                .collect();
        }

        let rest_tys = &col_tys[1..];
        let td = self.mono.types.data(ty0).clone();
        match td {
            TyData::Adt { adt, args, .. } => {
                let kind = self.mono.items.adt(adt).kind;
                match kind {
                    AdtKind::Enum => {
                        let variant_field_templates: Vec<Vec<Ty>> = self
                            .mono
                            .items
                            .adt(adt)
                            .variants
                            .iter()
                            .map(|v| v.fields.iter().map(|f| f.ty).collect())
                            .collect();
                        let mut out = Vec::new();
                        for (v_idx, field_templates) in
                            variant_field_templates.into_iter().enumerate()
                        {
                            if out.len() >= limit {
                                break;
                            }
                            let field_tys: Vec<Ty> = field_templates
                                .into_iter()
                                .map(|ft| {
                                    let sub = self.mono.types.subst(ft, &args);
                                    self.closed(sub)
                                })
                                .collect();
                            let arity = field_tys.len();
                            let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                            sub_tys.extend_from_slice(&field_tys);
                            sub_tys.extend_from_slice(rest_tys);

                            let mut sub_rows = Vec::new();
                            for row in rows {
                                match row[0] {
                                    p if p.is_wild() => {
                                        let mut nr = Vec::with_capacity(arity + rest_tys.len());
                                        nr.resize(arity, WitnessPat::Wild);
                                        nr.extend_from_slice(&row[1..]);
                                        sub_rows.push(nr);
                                    }
                                    WitnessPat::Pat(pat) => {
                                        if let PatKind::Adt {
                                            variant, fields, ..
                                        } = &pat.kind
                                            && *variant as usize == v_idx
                                        {
                                            let mut nr = Vec::with_capacity(arity + rest_tys.len());
                                            for i in 0..arity {
                                                nr.push(
                                                    fields
                                                        .get(i)
                                                        .map_or(WitnessPat::Wild, WitnessPat::Pat),
                                                );
                                            }
                                            nr.extend_from_slice(&row[1..]);
                                            sub_rows.push(nr);
                                        }
                                    }
                                    WitnessPat::Wild => {}
                                }
                            }

                            let sub_w = self.uncovered_witnesses(
                                &sub_tys,
                                &sub_rows,
                                limit - out.len(),
                                depth + 1,
                            );
                            for mut w in sub_w {
                                let rest_w = w.split_off(arity);
                                let mut full = Vec::with_capacity(1 + rest_w.len());
                                full.push(MatchWitness::EnumVariant {
                                    adt,
                                    variant: v_idx as u32,
                                    fields: w,
                                });
                                full.extend(rest_w);
                                out.push(full);
                                if out.len() >= limit {
                                    break;
                                }
                            }
                        }
                        out
                    }
                    AdtKind::Record => {
                        if rows.is_empty() {
                            return vec![vec![MatchWitness::Wild; col_tys.len()]];
                        }
                        let user_fields = self.mono.items.adt(adt).user_field_count(0);
                        let field_templates: Vec<Ty> = self
                            .mono
                            .items
                            .adt(adt)
                            .variants
                            .first()
                            .map(|v| v.fields.iter().take(user_fields).map(|f| f.ty).collect())
                            .unwrap_or_default();
                        let field_tys: Vec<Ty> = field_templates
                            .into_iter()
                            .map(|ft| {
                                let sub = self.mono.types.subst(ft, &args);
                                self.closed(sub)
                            })
                            .collect();
                        let arity = field_tys.len();
                        let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                        sub_tys.extend_from_slice(&field_tys);
                        sub_tys.extend_from_slice(rest_tys);

                        let mut sub_rows = Vec::new();
                        for row in rows {
                            match row[0] {
                                p if p.is_wild() => {
                                    let mut nr = Vec::with_capacity(arity + rest_tys.len());
                                    nr.resize(arity, WitnessPat::Wild);
                                    nr.extend_from_slice(&row[1..]);
                                    sub_rows.push(nr);
                                }
                                WitnessPat::Pat(pat) => {
                                    if let PatKind::Adt { fields, .. } = &pat.kind {
                                        let mut nr = Vec::with_capacity(arity + rest_tys.len());
                                        for i in 0..arity {
                                            nr.push(
                                                fields
                                                    .get(i)
                                                    .map_or(WitnessPat::Wild, WitnessPat::Pat),
                                            );
                                        }
                                        nr.extend_from_slice(&row[1..]);
                                        sub_rows.push(nr);
                                    }
                                }
                                WitnessPat::Wild => {}
                            }
                        }

                        let sub_w = self.uncovered_witnesses(&sub_tys, &sub_rows, limit, depth + 1);
                        sub_w
                            .into_iter()
                            .map(|mut w| {
                                let rest_w = w.split_off(arity);
                                let head = if w.iter().all(|fw| matches!(fw, MatchWitness::Wild)) {
                                    MatchWitness::Wild
                                } else {
                                    MatchWitness::Record { adt, fields: w }
                                };
                                let mut full = Vec::with_capacity(1 + rest_w.len());
                                full.push(head);
                                full.extend(rest_w);
                                full
                            })
                            .collect()
                    }
                }
            }
            TyData::Tuple(elems) => {
                if rows.is_empty() {
                    return vec![vec![MatchWitness::Wild; col_tys.len()]];
                }
                let elem_tys: Vec<Ty> = elems.into_iter().map(|e| self.closed(e)).collect();
                let arity = elem_tys.len();
                let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                sub_tys.extend_from_slice(&elem_tys);
                sub_tys.extend_from_slice(rest_tys);

                let mut sub_rows = Vec::new();
                for row in rows {
                    match row[0] {
                        p if p.is_wild() => {
                            let mut nr = Vec::with_capacity(arity + rest_tys.len());
                            nr.resize(arity, WitnessPat::Wild);
                            nr.extend_from_slice(&row[1..]);
                            sub_rows.push(nr);
                        }
                        WitnessPat::Pat(pat) => {
                            if let PatKind::Tuple(ps) = &pat.kind {
                                let mut nr = Vec::with_capacity(arity + rest_tys.len());
                                for i in 0..arity {
                                    nr.push(ps.get(i).map_or(WitnessPat::Wild, WitnessPat::Pat));
                                }
                                nr.extend_from_slice(&row[1..]);
                                sub_rows.push(nr);
                            }
                        }
                        WitnessPat::Wild => {}
                    }
                }

                let sub_w = self.uncovered_witnesses(&sub_tys, &sub_rows, limit, depth + 1);
                sub_w
                    .into_iter()
                    .map(|mut w| {
                        let rest_w = w.split_off(arity);
                        let head = if !w.is_empty()
                            && w.iter().all(|ew| matches!(ew, MatchWitness::Wild))
                        {
                            MatchWitness::Wild
                        } else {
                            MatchWitness::Tuple(w)
                        };
                        let mut full = Vec::with_capacity(1 + rest_w.len());
                        full.push(head);
                        full.extend(rest_w);
                        full
                    })
                    .collect()
            }
            TyData::Ref {
                mutable, pointee, ..
            } => {
                let inner_ty = self.closed(pointee);
                let mut sub_tys = Vec::with_capacity(1 + rest_tys.len());
                sub_tys.push(inner_ty);
                sub_tys.extend_from_slice(rest_tys);

                let mut sub_rows = Vec::new();
                for row in rows {
                    match row[0] {
                        p if p.is_wild() => {
                            let mut nr = Vec::with_capacity(1 + rest_tys.len());
                            nr.push(WitnessPat::Wild);
                            nr.extend_from_slice(&row[1..]);
                            sub_rows.push(nr);
                        }
                        WitnessPat::Pat(pat) => {
                            if let PatKind::Deref(inner) = &pat.kind {
                                let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                nr.push(WitnessPat::Pat(inner.as_ref()));
                                nr.extend_from_slice(&row[1..]);
                                sub_rows.push(nr);
                            }
                        }
                        WitnessPat::Wild => {}
                    }
                }

                let sub_w = self.uncovered_witnesses(&sub_tys, &sub_rows, limit, depth + 1);
                sub_w
                    .into_iter()
                    .map(|mut w| {
                        let rest_w = w.split_off(1);
                        let inner = w.pop().unwrap_or(MatchWitness::Wild);
                        let head = if matches!(inner, MatchWitness::Wild) {
                            MatchWitness::Wild
                        } else {
                            MatchWitness::Deref {
                                mutable,
                                inner: Box::new(inner),
                            }
                        };
                        let mut full = Vec::with_capacity(1 + rest_w.len());
                        full.push(head);
                        full.extend(rest_w);
                        full
                    })
                    .collect()
            }
            TyData::Bool => {
                let mut out = Vec::new();
                for b in [true, false] {
                    if out.len() >= limit {
                        break;
                    }
                    let mut sub_rows = Vec::new();
                    for row in rows {
                        match row[0] {
                            p if p.is_wild() => sub_rows.push(row[1..].to_vec()),
                            WitnessPat::Pat(pat) => {
                                if let PatKind::Lit(Lit::Bool(lb)) = pat.kind
                                    && lb == b
                                {
                                    sub_rows.push(row[1..].to_vec());
                                }
                            }
                            WitnessPat::Wild => {}
                        }
                    }
                    let sub_w =
                        self.uncovered_witnesses(rest_tys, &sub_rows, limit - out.len(), depth + 1);
                    for mut w in sub_w {
                        w.insert(0, MatchWitness::Bool(b));
                        out.push(w);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
                out
            }
            TyData::ErrorUnion { ok, err } => {
                let mut out = Vec::new();
                for (arm_ok, payload_ty) in [(true, ok), (false, err)] {
                    if out.len() >= limit {
                        break;
                    }
                    let closed_payload = self.closed(payload_ty);
                    let mut sub_tys = Vec::with_capacity(1 + rest_tys.len());
                    sub_tys.push(closed_payload);
                    sub_tys.extend_from_slice(rest_tys);

                    let mut sub_rows = Vec::new();
                    for row in rows {
                        match row[0] {
                            p if p.is_wild() => {
                                let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                nr.push(WitnessPat::Wild);
                                nr.extend_from_slice(&row[1..]);
                                sub_rows.push(nr);
                            }
                            WitnessPat::Pat(pat) => {
                                if let PatKind::ErrorArm { ok: p_ok, inner } = &pat.kind
                                    && *p_ok == arm_ok
                                {
                                    let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                    nr.push(WitnessPat::Pat(inner.as_ref()));
                                    nr.extend_from_slice(&row[1..]);
                                    sub_rows.push(nr);
                                }
                            }
                            WitnessPat::Wild => {}
                        }
                    }

                    let sub_w =
                        self.uncovered_witnesses(&sub_tys, &sub_rows, limit - out.len(), depth + 1);
                    for mut w in sub_w {
                        let rest_w = w.split_off(1);
                        let inner = w.pop().unwrap_or(MatchWitness::Wild);
                        let mut full = Vec::with_capacity(1 + rest_w.len());
                        full.push(MatchWitness::ErrorArm {
                            ok: arm_ok,
                            inner: Box::new(inner),
                        });
                        full.extend(rest_w);
                        out.push(full);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
                out
            }
            TyData::Union { members, .. } => {
                let mut out = Vec::new();
                for m in members {
                    if out.len() >= limit {
                        break;
                    }
                    let m_closed = self.closed(m);
                    let mut sub_tys = Vec::with_capacity(1 + rest_tys.len());
                    sub_tys.push(m_closed);
                    sub_tys.extend_from_slice(rest_tys);

                    let mut sub_rows = Vec::new();
                    for row in rows {
                        match row[0] {
                            p if p.is_wild() => {
                                let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                nr.push(WitnessPat::Wild);
                                nr.extend_from_slice(&row[1..]);
                                sub_rows.push(nr);
                            }
                            WitnessPat::Pat(pat) => {
                                if let PatKind::UnionArm { member_ty, inner } = &pat.kind {
                                    let mt_closed = self.closed(*member_ty);
                                    if mt_closed == m_closed {
                                        let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                        nr.push(WitnessPat::Pat(inner.as_ref()));
                                        nr.extend_from_slice(&row[1..]);
                                        sub_rows.push(nr);
                                    } else if let TyData::Union {
                                        members: sub_members,
                                        ..
                                    } = self.mono.types.data(mt_closed).clone()
                                    {
                                        let contains_member = sub_members
                                            .iter()
                                            .any(|&sm| self.closed(sm) == m_closed);
                                        if contains_member {
                                            if WitnessPat::Pat(inner.as_ref()).is_wild() {
                                                let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                                nr.push(WitnessPat::Wild);
                                                nr.extend_from_slice(&row[1..]);
                                                sub_rows.push(nr);
                                            } else if let PatKind::UnionArm {
                                                member_ty: inner_mt,
                                                inner: inner2,
                                            } = &inner.kind
                                                && self.closed(*inner_mt) == m_closed
                                            {
                                                let mut nr = Vec::with_capacity(1 + rest_tys.len());
                                                nr.push(WitnessPat::Pat(inner2.as_ref()));
                                                nr.extend_from_slice(&row[1..]);
                                                sub_rows.push(nr);
                                            }
                                        }
                                    }
                                }
                            }
                            WitnessPat::Wild => {}
                        }
                    }

                    let sub_w =
                        self.uncovered_witnesses(&sub_tys, &sub_rows, limit - out.len(), depth + 1);
                    for mut w in sub_w {
                        let rest_w = w.split_off(1);
                        let inner = w.pop().unwrap_or(MatchWitness::Wild);
                        let mut full = Vec::with_capacity(1 + rest_w.len());
                        full.push(MatchWitness::UnionArm {
                            member_ty: m_closed,
                            inner: Box::new(inner),
                        });
                        full.extend(rest_w);
                        out.push(full);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
                out
            }
            TyData::Unit => {
                let mut sub_rows = Vec::new();
                for row in rows {
                    let matches_unit = match row[0] {
                        p if p.is_wild() => true,
                        WitnessPat::Pat(pat) => match &pat.kind {
                            PatKind::Lit(Lit::Unit) => true,
                            PatKind::Tuple(ps) if ps.is_empty() => true,
                            PatKind::Wild
                            | PatKind::Binding(_)
                            | PatKind::RefBinding { .. }
                            | PatKind::Deref(_)
                            | PatKind::Lit(_)
                            | PatKind::Tuple(_)
                            | PatKind::Adt { .. }
                            | PatKind::ErrorArm { .. }
                            | PatKind::UnionArm { .. } => false,
                        },
                        WitnessPat::Wild => true,
                    };
                    if matches_unit {
                        sub_rows.push(row[1..].to_vec());
                    }
                }
                let sub_w = self.uncovered_witnesses(rest_tys, &sub_rows, limit, depth + 1);
                sub_w
                    .into_iter()
                    .map(|mut w| {
                        w.insert(0, MatchWitness::Tuple(Vec::new()));
                        w
                    })
                    .collect()
            }
            TyData::Never => Vec::new(),
            TyData::Int(_)
            | TyData::Float(_)
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::ScopePtr { .. }
            | TyData::RawPtr { .. }
            | TyData::Opaque(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::OpaqueReturn { .. }
            | TyData::Dyn { .. }
            | TyData::DynCallable { .. }
            | TyData::BoxDyn { .. }
            | TyData::Param(_)
            | TyData::SelfParam
            | TyData::Assoc { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => {
                // Open/infinite domain: only wildcard rows cover unseen values.
                let default_rows: Vec<Vec<WitnessPat<'t>>> = rows
                    .iter()
                    .filter(|r| r[0].is_wild())
                    .map(|r| r[1..].to_vec())
                    .collect();
                let sub_w = self.uncovered_witnesses(rest_tys, &default_rows, limit, depth + 1);
                sub_w
                    .into_iter()
                    .map(|mut w| {
                        w.insert(0, MatchWitness::Wild);
                        w
                    })
                    .collect()
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn format_match_witness(
        &self,
        witness: &MatchWitness,
        cur_mod: crate::items::ModIdx,
    ) -> String {
        match witness {
            MatchWitness::Wild => "_".to_string(),
            MatchWitness::Bool(true) => "true".to_string(),
            MatchWitness::Bool(false) => "false".to_string(),
            MatchWitness::Tuple(elems) => {
                if elems.is_empty() {
                    "()".to_string()
                } else if elems.len() == 1 {
                    format!("({},)", self.format_match_witness(&elems[0], cur_mod))
                } else {
                    let parts: Vec<String> = elems
                        .iter()
                        .map(|e| self.format_match_witness(e, cur_mod))
                        .collect();
                    format!("({})", parts.join(", "))
                }
            }
            MatchWitness::Deref { mutable, inner } => {
                let inner_s = self.format_match_witness(inner, cur_mod);
                let suffix = if *mutable { "~" } else { "^" };
                format!("{inner_s}{suffix}")
            }
            MatchWitness::ErrorArm { ok, inner } => {
                let inner_s = self.format_match_witness(inner, cur_mod);
                if *ok {
                    format!(".ok({inner_s})")
                } else {
                    format!(".err({inner_s})")
                }
            }
            MatchWitness::UnionArm { member_ty, inner } => {
                let ty_name = match self.mono.types.data(*member_ty) {
                    TyData::Adt { adt, .. } => self.mono.items.format_adt_in_module(cur_mod, *adt),
                    TyData::Unit
                    | TyData::Bool
                    | TyData::Never
                    | TyData::Int(_)
                    | TyData::Float(_)
                    | TyData::Tuple(_)
                    | TyData::Union { .. }
                    | TyData::Array { .. }
                    | TyData::ArrayConst { .. }
                    | TyData::Slice(_)
                    | TyData::Ref { .. }
                    | TyData::ScopePtr { .. }
                    | TyData::RawPtr { .. }
                    | TyData::Opaque(_)
                    | TyData::ErrorUnion { .. }
                    | TyData::FnPtr { .. }
                    | TyData::Closure { .. }
                    | TyData::ImplCallable { .. }
                    | TyData::OpaqueReturn { .. }
                    | TyData::Dyn { .. }
                    | TyData::DynCallable { .. }
                    | TyData::BoxDyn { .. }
                    | TyData::Param(_)
                    | TyData::SelfParam
                    | TyData::Assoc { .. }
                    | TyData::ConstParam(_)
                    | TyData::ConstU32(_)
                    | TyData::Type
                    | TyData::Var(_)
                    | TyData::Error => {
                        crate::ty_fmt::format_ty(self.mono.items, self.mono.types, *member_ty, &[])
                    }
                };
                let inner_s = self.format_match_witness(inner, cur_mod);
                format!("{ty_name}({inner_s})")
            }
            MatchWitness::EnumVariant {
                adt,
                variant,
                fields,
            } => {
                let decl = self.mono.items.adt(*adt);
                let v = &decl.variants[*variant as usize];
                if *adt == AdtRef(0) {
                    if v.name == "Some" {
                        let inner_s = fields.first().map_or_else(
                            || "_".to_string(),
                            |f| self.format_match_witness(f, cur_mod),
                        );
                        return format!("Some({inner_s})");
                    }
                    return v.name.clone();
                }
                let adt_name = self.mono.items.format_adt_in_module(cur_mod, *adt);
                match v.shape {
                    crate::items::VariantShape::Unit => format!("{adt_name}.{}", v.name),
                    crate::items::VariantShape::Tuple => {
                        let args: Vec<String> = fields
                            .iter()
                            .map(|f| self.format_match_witness(f, cur_mod))
                            .collect();
                        format!("{adt_name}.{}({})", v.name, args.join(", "))
                    }
                    crate::items::VariantShape::Record => {
                        if fields.iter().all(|f| matches!(f, MatchWitness::Wild)) {
                            format!("{adt_name}.{} {{ .. }}", v.name)
                        } else {
                            let mut parts = Vec::new();
                            let mut has_wild = false;
                            for (fdecl, fw) in v.fields.iter().zip(fields.iter()) {
                                if matches!(fw, MatchWitness::Wild) {
                                    has_wild = true;
                                } else {
                                    parts.push(format!(
                                        "{}: {}",
                                        fdecl.name,
                                        self.format_match_witness(fw, cur_mod)
                                    ));
                                }
                            }
                            if has_wild {
                                parts.push("..".to_string());
                            }
                            format!("{adt_name}.{} {{ {} }}", v.name, parts.join(", "))
                        }
                    }
                }
            }
            MatchWitness::Record { adt, fields } => {
                let decl = self.mono.items.adt(*adt);
                let v = &decl.variants[0];
                let adt_name = self.mono.items.format_adt_in_module(cur_mod, *adt);
                match v.shape {
                    crate::items::VariantShape::Unit => adt_name,
                    crate::items::VariantShape::Tuple => {
                        let args: Vec<String> = fields
                            .iter()
                            .map(|f| self.format_match_witness(f, cur_mod))
                            .collect();
                        format!("{adt_name}({})", args.join(", "))
                    }
                    crate::items::VariantShape::Record => {
                        if fields.iter().all(|f| matches!(f, MatchWitness::Wild)) {
                            format!("{adt_name} {{ .. }}")
                        } else {
                            let mut parts = Vec::new();
                            let mut has_wild = false;
                            for (fdecl, fw) in v.fields.iter().zip(fields.iter()) {
                                if matches!(fw, MatchWitness::Wild) {
                                    has_wild = true;
                                } else {
                                    parts.push(format!(
                                        "{}: {}",
                                        fdecl.name,
                                        self.format_match_witness(fw, cur_mod)
                                    ));
                                }
                            }
                            if has_wild {
                                parts.push("..".to_string());
                            }
                            format!("{adt_name} {{ {} }}", parts.join(", "))
                        }
                    }
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn report_nonexhaustive_match(&mut self, scrutinee_ty: Ty, match_arms: &[Arm], span: Span) {
        const MAX_WITNESSES: usize = 16;

        let closed_ty = self.closed(scrutinee_ty);
        let cur_mod = self.mono.items.func(self.owner_fn).module;
        let has_guards = match_arms.iter().any(|a| a.guard.is_some());

        // Locate enum declaration for `DefinedHere` relation (unwrap ref scrutinees too).
        let enum_decl_rel: Option<(Span, String)> = {
            let mut inner_ty = closed_ty;
            while let TyData::Ref { pointee, .. } = *self.mono.types.data(inner_ty) {
                inner_ty = self.closed(pointee);
            }
            if let TyData::Adt { adt, .. } = *self.mono.types.data(inner_ty)
                && self.mono.items.adt(adt).kind == AdtKind::Enum
            {
                let decl = self.mono.items.adt(adt);
                (decl.span != Span::default()).then(|| (decl.span, decl.name.clone()))
            } else {
                None
            }
        };

        // Guarded arms can fail at runtime and never guarantee exhaustiveness coverage.
        let unguarded_rows: Vec<Vec<WitnessPat<'_>>> = match_arms
            .iter()
            .filter(|a| a.guard.is_none())
            .map(|a| vec![WitnessPat::Pat(&a.pattern)])
            .collect();

        let witnesses =
            self.uncovered_witnesses(&[closed_ty], &unguarded_rows, MAX_WITNESSES + 1, 0);
        let truncated = witnesses.len() > MAX_WITNESSES;
        let mut missing_items: Vec<String> = witnesses
            .into_iter()
            .take(MAX_WITNESSES)
            .filter_map(|row| row.into_iter().next())
            .map(|w| self.format_match_witness(&w, cur_mod))
            .collect();
        if missing_items.is_empty() {
            missing_items.push("_".to_string());
        }

        let msg = if missing_items.len() == 1 && missing_items[0] == "_" {
            "non-exhaustive `match`: the patterns do not cover every value (missing `_`)"
                .to_string()
        } else {
            let formatted = missing_items
                .iter()
                .map(|m| format!("`{m}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("non-exhaustive `match`: missing patterns {formatted}")
        };

        let mut d = diag::error(diag::MATCH_NONEXHAUSTIVE, span, msg)
            .with_reason("missing_match_arms")
            .with_origin(zil_base::DiagnosticOrigin::RootCause)
            .with_missing_items(missing_items);
        if let Some((decl_span, decl_name)) = enum_decl_rel {
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(decl_span),
                None,
                format!("enum `{decl_name}` declared here"),
            );
        }
        if has_guards {
            d = d.with_note("match arms with `if` guards do not guarantee exhaustiveness");
        }
        if truncated {
            d = d.with_note("additional uncovered patterns were omitted");
        }
        self.mono.diags.push(d);
    }

    pub(super) fn decide<'t>(
        &mut self,
        mut rows: Vec<Row<'t>>,
        scrutinee_ty: Ty,
        match_arms: &[Arm],
        arm_blocks: &[BlockId],
        arm_bindings: &mut [Vec<Local>],
        span: Span,
    ) {
        self.simplify(&mut rows);
        let Some(first) = rows.first().cloned() else {
            if !self.reported_exhaustive {
                self.reported_exhaustive = true;
                self.report_nonexhaustive_match(scrutinee_ty, match_arms, span);
            }
            self.failed = true;
            self.terminate(Terminator::Unreachable, span);
            return;
        };
        let Some((test_place, test_pat)) = first.cols.first().cloned() else {
            // Leaf: bind and enter the arm (or evaluate guard and fall through on false).
            if let Some(guard) = &match_arms[first.arm].guard {
                let mut guard_ref_map: HashMap<Local, Local> = HashMap::new();
                for &(arm_lid, guard_lid) in &match_arms[first.arm].guard_refs {
                    let arm_mir = self.local(arm_lid);
                    let guard_mir = match self.map[guard_lid.0 as usize] {
                        Some(local) => local,
                        None => {
                            let info = self.locals_info[guard_lid.0 as usize].clone();
                            self.bind_local(guard_lid, &info)
                        }
                    };
                    guard_ref_map.insert(arm_mir, guard_mir);
                }

                // 1. Bind guard-scope locals without moving non-Copy values or
                //    creating exclusive borrows of the scrutinee.
                let mut guard_only_locals = Vec::new();
                let mut copy_bound_locals = Vec::new();
                let mut deferred_arm_bindings = Vec::new();
                for (local, place, ref_mut) in first.bindings {
                    if !arm_bindings[first.arm].contains(&local) {
                        arm_bindings[first.arm].push(local);
                    }
                    if let Some(&guard_local) = guard_ref_map.get(&local) {
                        self.push(InstructionKind::StorageLive(guard_local), span);
                        guard_only_locals.push(guard_local);
                        self.assign(
                            Place::local(guard_local),
                            Rvalue::Ref {
                                region: Region::Static,
                                mutability: Mutability::Shared,
                                place: place.clone(),
                            },
                            span,
                        );
                        deferred_arm_bindings.push((local, place, ref_mut));
                    } else {
                        self.push(InstructionKind::StorageLive(local), span);
                        copy_bound_locals.push(local);
                        let rv = match ref_mut {
                            Some(mutability) => Rvalue::Ref {
                                region: Region::Static,
                                mutability,
                                place,
                            },
                            None => {
                                let ty = self.locals[local.index()].ty;
                                Rvalue::Use(self.use_place(place, ty))
                            }
                        };
                        self.assign(Place::local(local), rv, span);
                    }
                }

                // 2. Evaluate the guard in its own temp frame so any temporaries
                //    created during guard evaluation are cleaned up on both branches.
                self.enter_frame();
                let cond = self.operand(guard);
                let guard_temps = self.frames.pop().map(|f| f.temps).unwrap_or_default();

                let then_bb = self.new_block(guard.span);
                let else_bb = self.new_block(guard.span);
                self.terminate(
                    Terminator::Switch {
                        discr: cond,
                        arms: vec![(1, then_bb)],
                        otherwise: else_bb,
                    },
                    guard.span,
                );

                // 3. True branch: clean up guard temps, end guard-only shared
                //    borrows, then perform the real by-value / ref-mut bindings
                //    and enter the arm body.
                self.cur = then_bb;
                for t in guard_temps.iter().rev().copied() {
                    self.push_auto_drop(t, guard.span);
                    self.push(InstructionKind::StorageDead(t), guard.span);
                }
                for local in guard_only_locals.iter().rev().copied() {
                    self.push(InstructionKind::StorageDead(local), guard.span);
                }
                for (local, place, ref_mut) in deferred_arm_bindings {
                    self.push(InstructionKind::StorageLive(local), span);
                    let rv = match ref_mut {
                        Some(mutability) => Rvalue::Ref {
                            region: Region::Static,
                            mutability,
                            place,
                        },
                        None => {
                            let ty = self.locals[local.index()].ty;
                            Rvalue::Use(self.use_place(place, ty))
                        }
                    };
                    self.assign(Place::local(local), rv, span);
                }
                self.goto(arm_blocks[first.arm], span);

                // 4. False branch: clean up guard temps, guard-only shared
                //    borrows, and any Copy bindings created for the guard,
                //    leaving the scrutinee intact for subsequent arms.
                self.cur = else_bb;
                for t in guard_temps.into_iter().rev() {
                    self.push_auto_drop(t, guard.span);
                    self.push(InstructionKind::StorageDead(t), guard.span);
                }
                for local in guard_only_locals.into_iter().rev() {
                    self.push(InstructionKind::StorageDead(local), guard.span);
                }
                for local in copy_bound_locals.into_iter().rev() {
                    self.push(InstructionKind::StorageDead(local), guard.span);
                }
                self.decide(
                    rows[1..].to_vec(),
                    scrutinee_ty,
                    match_arms,
                    arm_blocks,
                    arm_bindings,
                    span,
                );
            } else {
                for (local, place, ref_mut) in first.bindings {
                    self.push(InstructionKind::StorageLive(local), span);
                    if !arm_bindings[first.arm].contains(&local) {
                        arm_bindings[first.arm].push(local);
                    }
                    let rv = match ref_mut {
                        Some(mutability) => Rvalue::Ref {
                            region: Region::Static,
                            mutability,
                            place,
                        },
                        None => {
                            let ty = self.locals[local.index()].ty;
                            Rvalue::Use(self.use_place(place, ty))
                        }
                    };
                    self.assign(Place::local(local), rv, span);
                }
                self.goto(arm_blocks[first.arm], span);
            }
            return;
        };
        match &test_pat.kind {
            PatKind::Adt { adt, args, .. } => {
                let adt = *adt;
                let args = args.clone();
                let count = self.mono.items.adt(adt).variants.len() as u32;
                let i32_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                let tag = self.temp(i32_ty);
                self.assign(
                    Place::local(tag),
                    Rvalue::Discriminant(test_place.clone()),
                    span,
                );
                let mut mentioned = vec![false; count as usize];
                for row in &rows {
                    for (p, pat) in &row.cols {
                        if *p == test_place
                            && let PatKind::Adt { variant, .. } = &pat.kind
                            && (*variant as usize) < mentioned.len()
                        {
                            mentioned[*variant as usize] = true;
                        }
                    }
                }
                let unmentioned_count = mentioned.iter().filter(|&&m| !m).count();
                let use_otherwise = unmentioned_count >= 2;
                let mut targets = Vec::new();
                let mut specialized = Vec::new();
                for v in 0..count {
                    if use_otherwise && !mentioned[v as usize] {
                        continue;
                    }
                    let mut sub_rows = Vec::new();
                    for row in &rows {
                        let mut row = row.clone();
                        match row.cols.iter().position(|(p, _)| *p == test_place) {
                            None => sub_rows.push(row),
                            Some(k) => {
                                let (_, pat) = row.cols.remove(k);
                                if let PatKind::Adt {
                                    variant, fields, ..
                                } = &pat.kind
                                    && *variant == v
                                {
                                    for (i, fp) in fields.iter().enumerate() {
                                        let mut sub = test_place.clone();
                                        match self.field_ref(
                                            &test_place,
                                            adt,
                                            v,
                                            i as u32,
                                            &args,
                                            span,
                                        ) {
                                            Some(f) => sub.projections.push(Projection::Field(f)),
                                            None => self.failed = true,
                                        }
                                        row.cols.insert(k + i, (sub, fp));
                                    }
                                    sub_rows.push(row);
                                }
                            }
                        }
                    }
                    let bb = self.new_block(span);
                    targets.push((u128::from(v), bb));
                    specialized.push((bb, sub_rows));
                }
                let otherwise = self.new_block(span);
                self.terminate(
                    Terminator::Switch {
                        discr: Operand::Copy(Place::local(tag)),
                        arms: targets,
                        otherwise,
                    },
                    span,
                );
                for (bb, sub_rows) in specialized {
                    self.cur = bb;
                    self.decide(
                        sub_rows,
                        scrutinee_ty,
                        match_arms,
                        arm_blocks,
                        arm_bindings,
                        span,
                    );
                }
                if use_otherwise {
                    let default_rows: Vec<Row<'t>> = rows
                        .iter()
                        .filter(|r| !r.cols.iter().any(|(p, _)| *p == test_place))
                        .cloned()
                        .collect();
                    self.cur = otherwise;
                    self.decide(
                        default_rows,
                        scrutinee_ty,
                        match_arms,
                        arm_blocks,
                        arm_bindings,
                        span,
                    );
                }
            }
            PatKind::Lit(_) => {
                let ty = self.ty(test_pat.ty, test_pat.span);
                let is_bool = matches!(self.tys().kind(ty), TyKind::Bool);
                if matches!(self.tys().kind(ty), TyKind::Float(_)) {
                    self.mono
                        .diags
                        .push(diag::unsupported("float literal patterns", test_pat.span));
                    self.failed = true;
                    return;
                }
                let mut values: Vec<u128> = Vec::new();
                for row in &rows {
                    for (p, pat) in &row.cols {
                        if *p == test_place
                            && let PatKind::Lit(l) = &pat.kind
                        {
                            let v = self.lit_bits(*l, ty);
                            if !values.contains(&v) {
                                values.push(v);
                            }
                        }
                    }
                }
                let specialize = |rows: &[Row<'t>], value: Option<u128>, b: &Self| {
                    rows.iter()
                        .filter_map(|row| {
                            let mut row = row.clone();
                            match row.cols.iter().position(|(p, _)| *p == test_place) {
                                None => Some(row),
                                Some(k) => {
                                    let (_, pat) = row.cols.remove(k);
                                    match (&pat.kind, value) {
                                        (PatKind::Lit(l), Some(v)) if b.lit_bits(*l, ty) == v => {
                                            Some(row)
                                        }
                                        _ => None,
                                    }
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                };
                let mut arms = Vec::new();
                let mut pending = Vec::new();
                let both_bools = is_bool && values.contains(&0) && values.contains(&1);
                let listed: Vec<u128> = if both_bools { vec![1] } else { values.clone() };
                for v in &listed {
                    let bb = self.new_block(span);
                    arms.push((*v, bb));
                    pending.push((bb, specialize(&rows, Some(*v), self)));
                }
                let otherwise = self.new_block(span);
                let default_rows = if both_bools {
                    specialize(&rows, Some(0), self)
                } else {
                    specialize(&rows, None, self)
                };
                pending.push((otherwise, default_rows));
                self.terminate(
                    Terminator::Switch {
                        discr: Operand::Copy(test_place.clone()),
                        arms,
                        otherwise,
                    },
                    span,
                );
                for (bb, sub_rows) in pending {
                    self.cur = bb;
                    self.decide(
                        sub_rows,
                        scrutinee_ty,
                        match_arms,
                        arm_blocks,
                        arm_bindings,
                        span,
                    );
                }
            }
            PatKind::ErrorArm { .. } => {
                let bool_ty = self.mono.module.tys.intern(TyKind::Bool);
                let tag = self.temp(bool_ty);
                self.assign(
                    Place::local(tag),
                    Rvalue::ErrorArm(test_place.clone()),
                    span,
                );
                let mut targets = Vec::new();
                let mut specialized = Vec::new();
                for arm_ok in [false, true] {
                    let mut sub_rows = Vec::new();
                    for row in &rows {
                        let mut row = row.clone();
                        match row.cols.iter().position(|(p, _)| *p == test_place) {
                            None => sub_rows.push(row),
                            Some(k) => {
                                let (_, pat) = row.cols.remove(k);
                                if let PatKind::ErrorArm { ok, inner } = &pat.kind
                                    && *ok == arm_ok
                                {
                                    let sub =
                                        test_place.clone().project(Projection::ErrorArm(arm_ok));
                                    row.cols.insert(k, (sub, inner.as_ref()));
                                    sub_rows.push(row);
                                }
                            }
                        }
                    }
                    let bb = self.new_block(span);
                    targets.push((u128::from(arm_ok), bb));
                    specialized.push((bb, sub_rows));
                }
                let unreachable = self.new_block(span);
                self.terminate(
                    Terminator::Switch {
                        discr: Operand::Copy(Place::local(tag)),
                        arms: targets,
                        otherwise: unreachable,
                    },
                    span,
                );
                for (bb, sub_rows) in specialized {
                    self.cur = bb;
                    self.decide(
                        sub_rows,
                        scrutinee_ty,
                        match_arms,
                        arm_blocks,
                        arm_bindings,
                        span,
                    );
                }
            }
            PatKind::UnionArm { .. } => {
                let union_ty = self.closed(test_pat.ty);
                let TyData::Union { members, dedup } = self.mono.types.data(union_ty).clone()
                else {
                    self.failed = true;
                    self.terminate(Terminator::Unreachable, span);
                    return;
                };
                let Some(lowered) = self.mono.lower_union(&members, dedup, span) else {
                    self.failed = true;
                    self.terminate(Terminator::Unreachable, span);
                    return;
                };
                let (adt, union_args, member_ids) = match lowered {
                    UnionLowered::Single(single_ty) => {
                        let mut sub_rows = Vec::new();
                        for row in &rows {
                            let mut row = row.clone();
                            match row.cols.iter().position(|(p, _)| *p == test_place) {
                                None => sub_rows.push(row),
                                Some(k) => {
                                    let (_, pat) = row.cols.remove(k);
                                    if let PatKind::UnionArm { member_ty, inner } = &pat.kind {
                                        let m_id = self.ty(*member_ty, pat.span);
                                        if m_id == single_ty
                                            || self
                                                .mono
                                                .module
                                                .tys
                                                .same_erased_region(m_id, single_ty)
                                        {
                                            row.cols
                                                .insert(k, (test_place.clone(), inner.as_ref()));
                                            sub_rows.push(row);
                                        }
                                    }
                                }
                            }
                        }
                        self.decide(
                            sub_rows,
                            scrutinee_ty,
                            match_arms,
                            arm_blocks,
                            arm_bindings,
                            span,
                        );
                        return;
                    }
                    UnionLowered::Adt {
                        adt,
                        args,
                        member_tys,
                    } => (adt, args, member_tys),
                };
                let count = member_ids.len() as u32;
                let i32_ty = self.mono.module.tys.intern(TyKind::Int(IntTy::I32));
                let tag = self.temp(i32_ty);
                self.assign(
                    Place::local(tag),
                    Rvalue::Discriminant(test_place.clone()),
                    span,
                );
                let mut targets = Vec::new();
                let mut specialized = Vec::new();
                for v in 0..count {
                    let expected_member_id = member_ids[v as usize];
                    let mut sub_rows = Vec::new();
                    let mut pending_rebuilds: Vec<(AdtId, ArgsId, u32, Local)> = Vec::new();
                    let mut variant_covered = false;
                    for row in &rows {
                        if variant_covered {
                            break;
                        }
                        let mut row = row.clone();
                        match row.cols.iter().position(|(p, _)| *p == test_place) {
                            None => sub_rows.push(row),
                            Some(k) => {
                                let (_, pat) = row.cols.remove(k);
                                if let PatKind::UnionArm { member_ty, inner } = &pat.kind {
                                    let m_id = self.ty(*member_ty, pat.span);
                                    let is_unconditional = row.cols.is_empty()
                                        && match_arms[row.arm].guard.is_none()
                                        && matches!(
                                            inner.kind,
                                            PatKind::Wild
                                                | PatKind::Binding(_)
                                                | PatKind::RefBinding { .. }
                                        );
                                    let matches_expected = m_id == expected_member_id
                                        || (!member_ids.contains(&m_id)
                                            && self
                                                .mono
                                                .module
                                                .tys
                                                .same_erased_region(m_id, expected_member_id));
                                    if matches_expected {
                                        let mut sub = test_place.clone();
                                        sub.projections.push(Projection::Field(FieldRef {
                                            adt,
                                            variant: VariantIdx(v),
                                            field: FieldIdx(0),
                                            args: union_args,
                                        }));
                                        row.cols.insert(k, (sub, inner.as_ref()));
                                        sub_rows.push(row);
                                        if is_unconditional {
                                            variant_covered = true;
                                        }
                                    } else {
                                        let closed_m = self.closed(*member_ty);
                                        if let TyData::Union {
                                            members: sub_members,
                                            dedup: sub_dedup,
                                        } = self.mono.types.data(closed_m).clone()
                                            && let Some(UnionLowered::Adt {
                                                adt: sub_adt,
                                                args: sub_args,
                                                member_tys: sub_member_ids,
                                            }) = self.mono.lower_union(
                                                &sub_members,
                                                sub_dedup,
                                                pat.span,
                                            )
                                            && let Some(sub_v) = sub_member_ids
                                                .iter()
                                                .position(|&sm| sm == expected_member_id)
                                                .or_else(|| {
                                                    sub_member_ids.iter().position(|&sm| {
                                                        self.mono.module.tys.same_erased_region(
                                                            sm,
                                                            expected_member_id,
                                                        )
                                                    })
                                                })
                                        {
                                            if !matches!(inner.kind, PatKind::Wild) {
                                                let sub_tmp = if let Some(&(_, _, _, existing)) =
                                                    pending_rebuilds.iter().find(
                                                        |&&(sa, sargs, sv, _)| {
                                                            sa == sub_adt
                                                                && sargs == sub_args
                                                                && sv == sub_v as u32
                                                        },
                                                    ) {
                                                    existing
                                                } else {
                                                    let tmp = self.temp(m_id);
                                                    pending_rebuilds.push((
                                                        sub_adt,
                                                        sub_args,
                                                        sub_v as u32,
                                                        tmp,
                                                    ));
                                                    tmp
                                                };
                                                row.cols.insert(
                                                    k,
                                                    (Place::local(sub_tmp), inner.as_ref()),
                                                );
                                            }
                                            sub_rows.push(row);
                                            if is_unconditional {
                                                variant_covered = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let bb = self.new_block(span);
                    targets.push((u128::from(v), bb));
                    specialized.push((bb, v, expected_member_id, pending_rebuilds, sub_rows));
                }
                let unreachable = self.new_block(span);
                self.terminate(
                    Terminator::Switch {
                        discr: Operand::Copy(Place::local(tag)),
                        arms: targets,
                        otherwise: unreachable,
                    },
                    span,
                );
                for (bb, v, expected_member_id, pending_rebuilds, sub_rows) in specialized {
                    self.cur = bb;
                    for (sub_adt, sub_args, sub_v, sub_tmp) in pending_rebuilds {
                        let mut sub_field = test_place.clone();
                        sub_field.projections.push(Projection::Field(FieldRef {
                            adt,
                            variant: VariantIdx(v),
                            field: FieldIdx(0),
                            args: union_args,
                        }));
                        let fv = self.use_place(sub_field, expected_member_id);
                        self.assign(
                            Place::local(sub_tmp),
                            Rvalue::Aggregate {
                                kind: AggregateKind::Adt {
                                    adt: sub_adt,
                                    variant: VariantIdx(sub_v),
                                    args: sub_args,
                                },
                                operands: vec![fv],
                            },
                            span,
                        );
                    }
                    self.decide(
                        sub_rows,
                        scrutinee_ty,
                        match_arms,
                        arm_blocks,
                        arm_bindings,
                        span,
                    );
                }
            }
            PatKind::Wild
            | PatKind::Binding(_)
            | PatKind::RefBinding { .. }
            | PatKind::Deref(_)
            | PatKind::Tuple(_) => {
                // `simplify` removed these columns.
                self.failed = true;
            }
        }
    }

    pub(super) fn lit_bits(&self, lit: Lit, ty: TyId) -> u128 {
        match (lit, self.tys().kind(ty)) {
            (Lit::Bool(b), _) => u128::from(b),
            (Lit::Int(v), TyKind::Int(t)) => {
                literal::int_bits(v, *t, self.mono.limits.target.layout().pointer_bits())
            }
            (Lit::Unit | Lit::Int(_) | Lit::Float(_), _) => 0,
        }
    }

    pub(super) fn emit_serial_block(
        &mut self,
        dest: Option<Place>,
        target: ScopeTarget,
        body: &Expr,
        span: Span,
    ) {
        let scope_local = match target {
            ScopeTarget::LocalArena(lid) => self.local(lid),
            ScopeTarget::StructLocal { local, .. } => self.local(local),
            ScopeTarget::ParamArena(r_idx) => {
                if let Some(&l) = self.param_scope_arenas.get(&r_idx) {
                    l
                } else {
                    self.failed = true;
                    return;
                }
            }
        };
        let exec_ty = self
            .mono
            .module
            .tys
            .intern(TyKind::Opaque(zil_ir::body::OpaqueTy::SerialExec));
        self.enter_frame();
        let exec_local = Local::from_index(self.locals.len());
        self.locals.push(LocalDecl {
            ty: exec_ty,
            name: None,
        });
        self.push(InstructionKind::StorageLive(exec_local), span);
        if let Some(f) = self.frames.last_mut() {
            f.cleanups.push(FrameCleanup::Local(exec_local));
        }
        let after_new = self.new_block(span);
        self.terminate(
            Terminator::Call {
                callee: Callee::Intrinsic(IntrinsicOp::SerialExecNew),
                args: Vec::new(),
                dest: Place::local(exec_local),
                target: after_new,
                cancel: None,
            },
            span,
        );
        self.cur = after_new;
        self.push(
            InstructionKind::SerialEnter {
                exec: exec_local,
                scope: scope_local,
            },
            span,
        );
        if let Some(f) = self.frames.last_mut() {
            f.cleanups.push(FrameCleanup::SerialExit(exec_local));
        }
        self.enter_frame();
        match dest {
            Some(d) => self.into(d, body),
            None => self.effect(body),
        }
        self.exit_frame(span);
        self.exit_frame(span);
    }
}

/// Returns `true` when `expr` is statically known to construct an error or `Option.None`
/// return value (`zil_async.md §5.1`: failure exits cancel and wait tasks in exited scopes).
fn is_statically_failure_return(expr: &Expr) -> bool {
    if let ExprKind::ErrorInject { ok, value, .. } = &expr.kind {
        return !*ok || is_statically_failure_return(value);
    }
    matches!(
        &expr.kind,
        ExprKind::Adt {
            adt: AdtRef(0),
            variant: 0,
            ..
        }
    )
}
