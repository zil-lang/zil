use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn infer_coalesce(
        &mut self,
        lhs_ast: &ast::Expr,
        rhs_ast: &ast::Expr,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let lhs = self.infer(lhs_ast);
        let lt = self.types.shallow(lhs.ty);
        enum LhsKind {
            Opt { args: Vec<Ty>, ok_ty: Ty },
            ErrUnion { ok_ty: Ty, err_ty: Ty },
        }
        let lt_data = self.types.data(lt).clone();
        let lhs_kind = if let TyData::Adt {
            adt: AdtRef(0),
            ref args,
            ..
        } = lt_data
            && args.len() == 1
        {
            let ok_ty = args[0];
            LhsKind::Opt {
                args: args.clone(),
                ok_ty,
            }
        } else if let TyData::ErrorUnion { ok, err } = lt_data {
            LhsKind::ErrUnion {
                ok_ty: ok,
                err_ty: err,
            }
        } else if matches!(lt_data, TyData::Error) {
            return self.err_expr(span);
        } else {
            self.error(
                diag::OPERATOR_TYPE,
                span,
                "coalesce `??` requires an optional `T?` or error union `T!E` left-hand operand",
            );
            return self.err_expr(span);
        };
        let ok_ty = match &lhs_kind {
            LhsKind::Opt { ok_ty, .. } | LhsKind::ErrUnion { ok_ty, .. } => *ok_ty,
        };
        let rhs = match expected {
            Some(exp) => self.infer_expected(rhs_ast, exp),
            None => self.infer(rhs_ast),
        };
        let rt = self.types.shallow(rhs.ty);
        let rd = self.types.data(rt).clone();
        self.scopes.push(Vec::new());
        let val_local = self.declare("__coalesce_val", ok_ty, false, lhs_ast.span);
        self.scopes.pop();
        let val_expr = Expr {
            kind: ExprKind::Local(val_local),
            ty: ok_ty,
            span: lhs_ast.span,
        };
        let (res_ty, ok_body, else_body) = if self.types.is_never(rt) || matches!(rd, TyData::Error)
        {
            (ok_ty, val_expr, rhs)
        } else if self.types.can_unify(rt, ok_ty) {
            let rhs = self.coerce_value_with(
                rhs,
                ok_ty,
                rhs_ast.span,
                ExpectedOrigin::FallbackValue {
                    lhs_span: Some(lhs_ast.span),
                },
            );
            (ok_ty, val_expr, rhs)
        } else if let TyData::Adt {
            adt: AdtRef(0),
            args: ref r_args,
            ..
        } = rd
            && r_args.len() == 1
            && self.types.can_unify(ok_ty, r_args[0])
        {
            let _ = self.types.unify(ok_ty, r_args[0]);
            let wrapped = Expr {
                kind: ExprKind::Adt {
                    adt: AdtRef(0),
                    variant: 1,
                    args: r_args.clone(),
                    fields: vec![val_expr],
                    eval_order: Vec::new(),
                },
                ty: rt,
                span: lhs_ast.span,
            };
            (rt, wrapped, rhs)
        } else if let TyData::ErrorUnion {
            ok: r_ok,
            err: _r_err,
        } = rd
        {
            let r_ok_s = self.types.shallow(r_ok);
            if let TyData::Adt {
                adt: AdtRef(0),
                args: r_opt_args,
                ..
            } = self.types.data(r_ok_s).clone()
                && r_opt_args.len() == 1
                && self.types.can_unify(ok_ty, r_opt_args[0])
            {
                let _ = self.types.unify(ok_ty, r_opt_args[0]);
                let some_v = Expr {
                    kind: ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: 1,
                        args: r_opt_args,
                        fields: vec![val_expr],
                        eval_order: Vec::new(),
                    },
                    ty: r_ok_s,
                    span: lhs_ast.span,
                };
                let wrapped = Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(some_v),
                    },
                    ty: rt,
                    span: lhs_ast.span,
                };
                (rt, wrapped, rhs)
            } else if self.types.can_unify(ok_ty, r_ok) {
                let _ = self.types.unify(ok_ty, r_ok);
                let wrapped = Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(val_expr),
                    },
                    ty: rt,
                    span: lhs_ast.span,
                };
                (rt, wrapped, rhs)
            } else {
                let rhs = self.coerce_value_with(
                    rhs,
                    ok_ty,
                    rhs_ast.span,
                    ExpectedOrigin::FallbackValue {
                        lhs_span: Some(lhs_ast.span),
                    },
                );
                (ok_ty, val_expr, rhs)
            }
        } else {
            let rhs = self.coerce_value_with(
                rhs,
                ok_ty,
                rhs_ast.span,
                ExpectedOrigin::FallbackValue {
                    lhs_span: Some(lhs_ast.span),
                },
            );
            (ok_ty, val_expr, rhs)
        };
        let (ok_pat, else_pat) = match lhs_kind {
            LhsKind::Opt { args, ok_ty } => (
                Pat {
                    kind: PatKind::Adt {
                        adt: AdtRef(0),
                        variant: 1,
                        args: args.clone(),
                        fields: vec![Pat {
                            kind: PatKind::Binding(val_local),
                            ty: ok_ty,
                            span: lhs_ast.span,
                        }],
                    },
                    ty: lt,
                    span: lhs_ast.span,
                },
                Pat {
                    kind: PatKind::Adt {
                        adt: AdtRef(0),
                        variant: 0,
                        args,
                        fields: Vec::new(),
                    },
                    ty: lt,
                    span,
                },
            ),
            LhsKind::ErrUnion { ok_ty, err_ty } => (
                Pat {
                    kind: PatKind::ErrorArm {
                        ok: true,
                        inner: Box::new(Pat {
                            kind: PatKind::Binding(val_local),
                            ty: ok_ty,
                            span: lhs_ast.span,
                        }),
                    },
                    ty: lt,
                    span: lhs_ast.span,
                },
                Pat {
                    kind: PatKind::ErrorArm {
                        ok: false,
                        inner: Box::new(self.wild(err_ty, span)),
                    },
                    ty: lt,
                    span,
                },
            ),
        };
        Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(lhs),
                arms: vec![
                    Arm {
                        pattern: ok_pat,
                        guard: None,
                        guard_refs: Vec::new(),
                        body: ok_body,
                        span: lhs_ast.span,
                    },
                    Arm {
                        pattern: else_pat,
                        guard: None,
                        guard_refs: Vec::new(),
                        body: else_body,
                        span: rhs_ast.span,
                    },
                ],
            },
            ty: res_ty,
            span,
        }
    }

    pub(super) fn build_chain_segment_ast(
        base_name: &str,
        seg: &[&ast::ChainStep],
        base_span: Span,
    ) -> ast::Expr {
        let mk = |kind, span| ast::Expr {
            kind,
            span,
            semantic: Default::default(),
        };
        let mut cur = mk(ast::ExprKind::Name(base_name.to_owned()), base_span);
        for step in seg {
            cur = match step {
                ast::ChainStep::Member { member, span, .. } => mk(
                    ast::ExprKind::Member {
                        object: Box::new(cur),
                        member: member.clone(),
                    },
                    *span,
                ),
                ast::ChainStep::Index { index, span, .. } => mk(
                    ast::ExprKind::Index {
                        object: Box::new(cur),
                        index: index.clone(),
                    },
                    *span,
                ),
                ast::ChainStep::Slice {
                    start,
                    end,
                    inclusive,
                    span,
                    ..
                } => mk(
                    ast::ExprKind::Slice {
                        object: Box::new(cur),
                        start: start.clone(),
                        end: end.clone(),
                        inclusive: *inclusive,
                    },
                    *span,
                ),
                ast::ChainStep::Call {
                    arguments, span, ..
                } => mk(
                    ast::ExprKind::Call {
                        callee: Box::new(cur),
                        arguments: arguments.clone(),
                    },
                    *span,
                ),
                ast::ChainStep::TypeApply { arguments, span } => mk(
                    ast::ExprKind::TypeApply {
                        callee: Box::new(cur),
                        arguments: arguments.clone(),
                    },
                    *span,
                ),
                ast::ChainStep::Propagate { span } => mk(
                    ast::ExprKind::Propagate {
                        expr: Box::new(cur),
                    },
                    *span,
                ),
                ast::ChainStep::NumericCast {
                    target,
                    target_span,
                    span,
                } => mk(
                    ast::ExprKind::NumericCast {
                        expr: Box::new(cur),
                        target: target.clone(),
                        target_span: *target_span,
                    },
                    *span,
                ),
                ast::ChainStep::Deref { span } => mk(
                    ast::ExprKind::Deref {
                        expr: Box::new(cur),
                    },
                    *span,
                ),
                ast::ChainStep::Borrow { unique, span } => mk(
                    ast::ExprKind::Borrow {
                        expr: Box::new(cur),
                        unique: *unique,
                    },
                    *span,
                ),
                ast::ChainStep::AddrOf { write, span } => mk(
                    ast::ExprKind::AddrOf {
                        expr: Box::new(cur),
                        write: *write,
                    },
                    *span,
                ),
                ast::ChainStep::Place { scope, span } => mk(
                    ast::ExprKind::Place {
                        expr: Box::new(cur),
                        scope: scope.clone(),
                    },
                    *span,
                ),
            };
        }
        cur
    }

    pub(super) fn split_chain_segments<'s>(
        postfix: &'s [ast::ChainStep],
    ) -> Vec<Vec<&'s ast::ChainStep>> {
        let mut segments: Vec<Vec<&'s ast::ChainStep>> = Vec::new();
        for step in postfix {
            let is_opt = matches!(
                step,
                ast::ChainStep::Member { optional: true, .. }
                    | ast::ChainStep::Index { optional: true, .. }
                    | ast::ChainStep::Slice { optional: true, .. }
                    | ast::ChainStep::Call { optional: true, .. }
            );
            if is_opt || segments.is_empty() {
                segments.push(vec![step]);
            } else if let Some(last) = segments.last_mut() {
                last.push(step);
            }
        }
        segments
    }

    pub(super) fn chain_wrap_err(
        &mut self,
        err_expr: Expr,
        src_err_ty: Ty,
        final_ty: Ty,
        final_err_ty: Ty,
        span: Span,
    ) -> Expr {
        let src_s = self.types.shallow(src_err_ty);
        let dst_s = self.types.shallow(final_err_ty);
        let injected = if src_s == dst_s {
            err_expr
        } else if let TyData::Union {
            members: dst_members,
            ..
        } = self.types.data(dst_s).clone()
        {
            if let TyData::Union {
                members: src_members,
                ..
            } = self.types.data(src_s).clone()
            {
                let mut arms = Vec::with_capacity(src_members.len());
                for &sm in &src_members {
                    self.scopes.push(Vec::new());
                    let m_local = self.declare("__chain_err_m", sm, false, span);
                    self.scopes.pop();
                    arms.push(Arm {
                        pattern: Pat {
                            kind: PatKind::UnionArm {
                                member_ty: sm,
                                inner: Box::new(Pat {
                                    kind: PatKind::Binding(m_local),
                                    ty: sm,
                                    span,
                                }),
                            },
                            ty: src_s,
                            span,
                        },
                        guard: None,
                        guard_refs: Vec::new(),
                        body: Expr {
                            kind: ExprKind::UnionInject {
                                value: Box::new(Expr {
                                    kind: ExprKind::Local(m_local),
                                    ty: sm,
                                    span,
                                }),
                            },
                            ty: dst_s,
                            span,
                        },
                        span,
                    });
                }
                let _ = dst_members;
                Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(err_expr),
                        arms,
                    },
                    ty: dst_s,
                    span,
                }
            } else {
                Expr {
                    kind: ExprKind::UnionInject {
                        value: Box::new(err_expr),
                    },
                    ty: dst_s,
                    span,
                }
            }
        } else {
            err_expr
        };
        Expr {
            kind: ExprKind::ErrorInject {
                ok: false,
                value: Box::new(injected),
            },
            ty: final_ty,
            span,
        }
    }

    pub(super) fn infer_optional_chain(
        &mut self,
        base_ast: &ast::Expr,
        postfix: &[ast::ChainStep],
        span: Span,
    ) -> Expr {
        let segments = Self::split_chain_segments(postfix);
        if segments.is_empty() {
            return self.infer(base_ast);
        }

        enum ChainFrame {
            Opt {
                scrut: Expr,
                scrut_ty: Ty,
                opt_args: Vec<Ty>,
                payload_ty: Ty,
                ref_mut: Option<bool>,
                local: LocalId,
                span: Span,
            },
            Err {
                scrut: Expr,
                scrut_ty: Ty,
                ok_ty: Ty,
                err_ty: Ty,
                ref_mut: Option<bool>,
                local: LocalId,
                span: Span,
            },
            ErrOpt {
                scrut: Expr,
                scrut_ty: Ty,
                ok_ty: Ty,
                err_ty: Ty,
                opt_args: Vec<Ty>,
                payload_ty: Ty,
                ref_mut: Option<bool>,
                local: LocalId,
                span: Span,
            },
        }

        let borrow_chain_mode: Option<bool> = match postfix.last() {
            Some(ast::ChainStep::Borrow { unique, .. }) => Some(*unique),
            Some(ast::ChainStep::AddrOf { write, .. }) => Some(*write),
            _ => None,
        };
        let mut frames: Vec<ChainFrame> = Vec::with_capacity(segments.len());
        let mut hidden_restores: Vec<(String, Option<LocalId>)> =
            Vec::with_capacity(segments.len());
        let mut saw_opt = false;
        let mut err_tys: Vec<Ty> = Vec::new();
        let mut cur_expr = self.infer(base_ast);

        let restore_hidden = |this: &mut Self, restores: Vec<(String, Option<LocalId>)>| {
            for (k, prev) in restores.into_iter().rev() {
                if let Some(old) = prev {
                    this.hidden_pipe_locals.insert(k, old);
                } else {
                    this.hidden_pipe_locals.remove(&k);
                }
            }
        };

        for seg in &segments {
            let step_span = cur_expr.span;
            let mut scrut = cur_expr;
            let mut ref_mut: Option<bool> = None;
            let mut local_mut = false;
            let mut scrut_ty = self.types.shallow(scrut.ty);
            if let TyData::Ref {
                mutable, pointee, ..
            } = self.types.data(scrut_ty).clone()
            {
                let pt_s = self.types.shallow(pointee);
                if matches!(
                    self.types.data(pt_s),
                    TyData::Adt { adt: AdtRef(0), .. } | TyData::ErrorUnion { .. }
                ) {
                    scrut = Expr {
                        kind: ExprKind::Deref(Box::new(scrut)),
                        ty: pt_s,
                        span: step_span,
                    };
                    scrut_ty = pt_s;
                    ref_mut = Some(mutable);
                }
            }
            // Extract inner unwrapped payload for borrow-chain & conditional-call mode checks.
            let inner_payload_ty: Option<Ty> = match self.types.data(scrut_ty).clone() {
                TyData::Adt {
                    adt: AdtRef(0),
                    args,
                    ..
                } if args.len() == 1 => Some(self.types.shallow(args[0])),
                TyData::ErrorUnion { ok, .. } => {
                    let ok_s = self.types.shallow(ok);
                    if let TyData::Adt {
                        adt: AdtRef(0),
                        args,
                        ..
                    } = self.types.data(ok_s).clone()
                        && args.len() == 1
                    {
                        Some(self.types.shallow(args[0]))
                    } else {
                        Some(ok_s)
                    }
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
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => None,
            };
            // When the chain projects a borrow/raw-addr (`a?.x^`, `a?.x~`), borrow real storage
            // from place scrutinees instead of moving into a temporary copy.
            // Also when a place holds an exclusive ref payload (`p: S~?`), reborrow through the
            // wrapper instead of moving the non-Copy `S~` out of `p`.
            if ref_mut.is_none()
                && is_place(&scrut.kind)
                && let Some(inner_pt) = inner_payload_ty
            {
                if let TyData::Ref {
                    mutable: inner_mut, ..
                } = *self.types.data(inner_pt)
                {
                    if inner_mut {
                        ref_mut = Some(borrow_chain_mode != Some(false));
                    }
                } else if let Some(want_mut) = borrow_chain_mode {
                    if want_mut {
                        self.check_mutable_place(&scrut, "borrowed exclusively");
                    }
                    ref_mut = Some(want_mut);
                }
            }
            // When a segment invokes a conditional callable `cb?(args)` on an `Fn~` or `Fn^`
            // payload, borrow place scrutinees in-place (enforcing `var` for `Fn~`) or allow
            // mutable temp locals for rvalue `Fn~` callables.
            if ref_mut.is_none()
                && matches!(seg.first(), Some(ast::ChainStep::Call { .. }))
                && let Some(inner_pt) = inner_payload_ty
                && let Some((kind, _, _, _)) = self.callable_view(inner_pt)
            {
                match kind {
                    ClosureKind::FnMut => {
                        if is_place(&scrut.kind) {
                            self.check_mutable_place(&scrut, "called as a mutable closure");
                            ref_mut = Some(true);
                        } else {
                            local_mut = true;
                        }
                    }
                    ClosureKind::Fn => {
                        if is_place(&scrut.kind) {
                            ref_mut = Some(false);
                        }
                    }
                    ClosureKind::FnOnce => {}
                }
            }
            let scrut_data = self.types.data(scrut_ty).clone();
            let (frame, bind_name) = if let TyData::Adt {
                adt: AdtRef(0),
                ref args,
                ..
            } = scrut_data
                && args.len() == 1
            {
                saw_opt = true;
                let payload_ty = args[0];
                let bty = match ref_mut {
                    Some(m) => self.types.intern(TyData::Ref {
                        region: None,
                        mutable: m,
                        pointee: payload_ty,
                    }),
                    None => payload_ty,
                };
                let local = self.declare_hidden("__chain_v", bty, local_mut, step_span);
                let bind_name = format!("\0chain_v_{}", local.0);
                let prev = self.hidden_pipe_locals.insert(bind_name.clone(), local);
                hidden_restores.push((bind_name.clone(), prev));
                (
                    ChainFrame::Opt {
                        scrut,
                        scrut_ty,
                        opt_args: args.clone(),
                        payload_ty,
                        ref_mut,
                        local,
                        span: step_span,
                    },
                    bind_name,
                )
            } else if let TyData::ErrorUnion { ok, err } = scrut_data {
                err_tys.push(err);
                let ok_s = self.types.shallow(ok);
                if let TyData::Adt {
                    adt: AdtRef(0),
                    args,
                    ..
                } = self.types.data(ok_s).clone()
                    && args.len() == 1
                {
                    saw_opt = true;
                    let payload_ty = args[0];
                    let bty = match ref_mut {
                        Some(m) => self.types.intern(TyData::Ref {
                            region: None,
                            mutable: m,
                            pointee: payload_ty,
                        }),
                        None => payload_ty,
                    };
                    let local = self.declare_hidden("__chain_v", bty, local_mut, step_span);
                    let bind_name = format!("\0chain_v_{}", local.0);
                    let prev = self.hidden_pipe_locals.insert(bind_name.clone(), local);
                    hidden_restores.push((bind_name.clone(), prev));
                    (
                        ChainFrame::ErrOpt {
                            scrut,
                            scrut_ty,
                            ok_ty: ok_s,
                            err_ty: err,
                            opt_args: args,
                            payload_ty,
                            ref_mut,
                            local,
                            span: step_span,
                        },
                        bind_name,
                    )
                } else {
                    let bty = match ref_mut {
                        Some(m) => self.types.intern(TyData::Ref {
                            region: None,
                            mutable: m,
                            pointee: ok_s,
                        }),
                        None => ok_s,
                    };
                    let local = self.declare_hidden("__chain_v", bty, local_mut, step_span);
                    let bind_name = format!("\0chain_v_{}", local.0);
                    let prev = self.hidden_pipe_locals.insert(bind_name.clone(), local);
                    hidden_restores.push((bind_name.clone(), prev));
                    (
                        ChainFrame::Err {
                            scrut,
                            scrut_ty,
                            ok_ty: ok_s,
                            err_ty: err,
                            ref_mut,
                            local,
                            span: step_span,
                        },
                        bind_name,
                    )
                }
            } else if matches!(scrut_data, TyData::Error) {
                restore_hidden(self, hidden_restores);
                return self.err_expr(span);
            } else {
                self.error(
                    diag::OPERATOR_TYPE,
                    step_span,
                    "optional chaining requires an optional `T?` or error union `T!E` operand",
                );
                restore_hidden(self, hidden_restores);
                return self.err_expr(span);
            };
            frames.push(frame);
            let seg_ast = Self::build_chain_segment_ast(&bind_name, seg, step_span);
            cur_expr = self.infer(&seg_ast);
        }

        // Remove all hidden chain bindings now that all segments have been inferred.
        restore_hidden(self, hidden_restores);

        // Statically flatten leaf Option / ErrorUnion layers ONLY (never peel TyData::Param).
        enum LeafKind {
            Plain,
            Opt {
                opt_args: Vec<Ty>,
                payload_ty: Ty,
            },
            Err {
                ok_ty: Ty,
                err_ty: Ty,
            },
            ErrOpt {
                ok_ty: Ty,
                err_ty: Ty,
                opt_args: Vec<Ty>,
                payload_ty: Ty,
            },
        }
        let leaf_ty = self.types.shallow(cur_expr.ty);
        let leaf_data = self.types.data(leaf_ty).clone();
        let (leaf_kind, final_payload) = if let TyData::Adt {
            adt: AdtRef(0),
            ref args,
            ..
        } = leaf_data
            && args.len() == 1
        {
            saw_opt = true;
            let p = args[0];
            (
                LeafKind::Opt {
                    opt_args: args.clone(),
                    payload_ty: p,
                },
                p,
            )
        } else if let TyData::ErrorUnion { ok, err } = leaf_data {
            err_tys.push(err);
            let ok_s = self.types.shallow(ok);
            if let TyData::Adt {
                adt: AdtRef(0),
                args,
                ..
            } = self.types.data(ok_s).clone()
                && args.len() == 1
            {
                saw_opt = true;
                let p = args[0];
                (
                    LeafKind::ErrOpt {
                        ok_ty: ok_s,
                        err_ty: err,
                        opt_args: args,
                        payload_ty: p,
                    },
                    p,
                )
            } else {
                (
                    LeafKind::Err {
                        ok_ty: ok_s,
                        err_ty: err,
                    },
                    ok_s,
                )
            }
        } else {
            (LeafKind::Plain, leaf_ty)
        };

        let final_err_ty = self.types.canonicalize_chain_errors(err_tys);

        let final_opt_ty = if saw_opt {
            Some(self.types.intern(TyData::Adt {
                adt: AdtRef(0),
                args: vec![final_payload],
                regions: Vec::new(),
                scope_addrs: Vec::new(),
            }))
        } else {
            None
        };
        let final_ty = match (final_opt_ty, final_err_ty) {
            (Some(opt_ty), None) => opt_ty,
            (None, Some(e_ty)) => self.types.intern(TyData::ErrorUnion {
                ok: final_payload,
                err: e_ty,
            }),
            (Some(opt_ty), Some(e_ty)) => self.types.intern(TyData::ErrorUnion {
                ok: opt_ty,
                err: e_ty,
            }),
            (None, None) => final_payload,
        };

        let make_some = |val: Expr, sp: Span| -> Expr {
            match (final_opt_ty, final_err_ty) {
                (Some(opt_ty), None) => Expr {
                    kind: ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: 1,
                        args: vec![final_payload],
                        fields: vec![val],
                        eval_order: Vec::new(),
                    },
                    ty: opt_ty,
                    span: sp,
                },
                (None, Some(_)) => Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(val),
                    },
                    ty: final_ty,
                    span: sp,
                },
                (Some(opt_ty), Some(_)) => {
                    let s = Expr {
                        kind: ExprKind::Adt {
                            adt: AdtRef(0),
                            variant: 1,
                            args: vec![final_payload],
                            fields: vec![val],
                            eval_order: Vec::new(),
                        },
                        ty: opt_ty,
                        span: sp,
                    };
                    Expr {
                        kind: ExprKind::ErrorInject {
                            ok: true,
                            value: Box::new(s),
                        },
                        ty: final_ty,
                        span: sp,
                    }
                }
                (None, None) => val,
            }
        };

        let make_none = |sp: Span| -> Expr {
            let opt_ty = final_opt_ty.expect("make_none requires saw_opt");
            let none_e = Expr {
                kind: ExprKind::Adt {
                    adt: AdtRef(0),
                    variant: 0,
                    args: vec![final_payload],
                    fields: Vec::new(),
                    eval_order: Vec::new(),
                },
                ty: opt_ty,
                span: sp,
            };
            if final_err_ty.is_some() {
                Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(none_e),
                    },
                    ty: final_ty,
                    span: sp,
                }
            } else {
                none_e
            }
        };

        let leaf_span = cur_expr.span;
        let mut body = match leaf_kind {
            LeafKind::Plain => make_some(cur_expr, leaf_span),
            LeafKind::Opt {
                opt_args,
                payload_ty,
            } => {
                if final_err_ty.is_none() {
                    cur_expr
                } else {
                    self.scopes.push(Vec::new());
                    let lv = self.declare("__chain_leaf", payload_ty, false, leaf_span);
                    self.scopes.pop();
                    Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(cur_expr),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::Binding(lv),
                                                ty: payload_ty,
                                                span: leaf_span,
                                            }],
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_some(
                                        Expr {
                                            kind: ExprKind::Local(lv),
                                            ty: payload_ty,
                                            span: leaf_span,
                                        },
                                        leaf_span,
                                    ),
                                    span: leaf_span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_none(leaf_span),
                                    span: leaf_span,
                                },
                            ],
                        },
                        ty: final_ty,
                        span: leaf_span,
                    }
                }
            }
            LeafKind::Err { ok_ty, err_ty } => {
                let fe = final_err_ty.expect("final_err_ty");
                if !saw_opt && self.types.shallow(err_ty) == self.types.shallow(fe) {
                    cur_expr
                } else {
                    self.scopes.push(Vec::new());
                    let lv = self.declare("__chain_leaf_ok", ok_ty, false, leaf_span);
                    let le = self.declare("__chain_leaf_err", err_ty, false, leaf_span);
                    self.scopes.pop();
                    let err_body = self.chain_wrap_err(
                        Expr {
                            kind: ExprKind::Local(le),
                            ty: err_ty,
                            span: leaf_span,
                        },
                        err_ty,
                        final_ty,
                        fe,
                        leaf_span,
                    );
                    Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(cur_expr),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(lv),
                                                ty: ok_ty,
                                                span: leaf_span,
                                            }),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_some(
                                        Expr {
                                            kind: ExprKind::Local(lv),
                                            ty: ok_ty,
                                            span: leaf_span,
                                        },
                                        leaf_span,
                                    ),
                                    span: leaf_span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(le),
                                                ty: err_ty,
                                                span: leaf_span,
                                            }),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: err_body,
                                    span: leaf_span,
                                },
                            ],
                        },
                        ty: final_ty,
                        span: leaf_span,
                    }
                }
            }
            LeafKind::ErrOpt {
                ok_ty,
                err_ty,
                opt_args,
                payload_ty,
            } => {
                let fe = final_err_ty.expect("final_err_ty");
                if self.types.shallow(err_ty) == self.types.shallow(fe) {
                    cur_expr
                } else {
                    self.scopes.push(Vec::new());
                    let lv = self.declare("__chain_leaf_ok", payload_ty, false, leaf_span);
                    let le = self.declare("__chain_leaf_err", err_ty, false, leaf_span);
                    self.scopes.pop();
                    let err_body = self.chain_wrap_err(
                        Expr {
                            kind: ExprKind::Local(le),
                            ty: err_ty,
                            span: leaf_span,
                        },
                        err_ty,
                        final_ty,
                        fe,
                        leaf_span,
                    );
                    Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(cur_expr),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 1,
                                                    args: opt_args.clone(),
                                                    fields: vec![Pat {
                                                        kind: PatKind::Binding(lv),
                                                        ty: payload_ty,
                                                        span: leaf_span,
                                                    }],
                                                },
                                                ty: ok_ty,
                                                span: leaf_span,
                                            }),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_some(
                                        Expr {
                                            kind: ExprKind::Local(lv),
                                            ty: payload_ty,
                                            span: leaf_span,
                                        },
                                        leaf_span,
                                    ),
                                    span: leaf_span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 0,
                                                    args: opt_args,
                                                    fields: Vec::new(),
                                                },
                                                ty: ok_ty,
                                                span: leaf_span,
                                            }),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_none(leaf_span),
                                    span: leaf_span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(le),
                                                ty: err_ty,
                                                span: leaf_span,
                                            }),
                                        },
                                        ty: leaf_ty,
                                        span: leaf_span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: err_body,
                                    span: leaf_span,
                                },
                            ],
                        },
                        ty: final_ty,
                        span: leaf_span,
                    }
                }
            }
        };

        let make_bind_pat = |local: LocalId, payload_ty: Ty, ref_mut: Option<bool>, sp: Span| {
            let kind = match ref_mut {
                Some(mutable) => PatKind::RefBinding { mutable, local },
                None => PatKind::Binding(local),
            };
            Pat {
                kind,
                ty: payload_ty,
                span: sp,
            }
        };

        for frame in frames.into_iter().rev() {
            body = match frame {
                ChainFrame::Opt {
                    scrut,
                    scrut_ty,
                    opt_args,
                    payload_ty,
                    ref_mut,
                    local,
                    span: fspan,
                } => Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrut),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 1,
                                        args: opt_args.clone(),
                                        fields: vec![make_bind_pat(
                                            local, payload_ty, ref_mut, fspan,
                                        )],
                                    },
                                    ty: scrut_ty,
                                    span: fspan,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body,
                                span: fspan,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 0,
                                        args: opt_args,
                                        fields: Vec::new(),
                                    },
                                    ty: scrut_ty,
                                    span: fspan,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: make_none(fspan),
                                span: fspan,
                            },
                        ],
                    },
                    ty: final_ty,
                    span: fspan,
                },
                ChainFrame::Err {
                    scrut,
                    scrut_ty,
                    ok_ty,
                    err_ty,
                    ref_mut,
                    local,
                    span: fspan,
                } => {
                    let fe = final_err_ty.expect("final_err_ty");
                    self.scopes.push(Vec::new());
                    let err_local = self.declare("__chain_err", err_ty, false, fspan);
                    self.scopes.pop();
                    let err_body = self.chain_wrap_err(
                        Expr {
                            kind: ExprKind::Local(err_local),
                            ty: err_ty,
                            span: fspan,
                        },
                        err_ty,
                        final_ty,
                        fe,
                        fspan,
                    );
                    Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(make_bind_pat(
                                                local, ok_ty, ref_mut, fspan,
                                            )),
                                        },
                                        ty: scrut_ty,
                                        span: fspan,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body,
                                    span: fspan,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span: fspan,
                                            }),
                                        },
                                        ty: scrut_ty,
                                        span: fspan,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: err_body,
                                    span: fspan,
                                },
                            ],
                        },
                        ty: final_ty,
                        span: fspan,
                    }
                }
                ChainFrame::ErrOpt {
                    scrut,
                    scrut_ty,
                    ok_ty,
                    err_ty,
                    opt_args,
                    payload_ty,
                    ref_mut,
                    local,
                    span: fspan,
                } => {
                    let fe = final_err_ty.expect("final_err_ty");
                    self.scopes.push(Vec::new());
                    let err_local = self.declare("__chain_err", err_ty, false, fspan);
                    self.scopes.pop();
                    let err_body = self.chain_wrap_err(
                        Expr {
                            kind: ExprKind::Local(err_local),
                            ty: err_ty,
                            span: fspan,
                        },
                        err_ty,
                        final_ty,
                        fe,
                        fspan,
                    );
                    Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 1,
                                                    args: opt_args.clone(),
                                                    fields: vec![make_bind_pat(
                                                        local, payload_ty, ref_mut, fspan,
                                                    )],
                                                },
                                                ty: ok_ty,
                                                span: fspan,
                                            }),
                                        },
                                        ty: scrut_ty,
                                        span: fspan,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body,
                                    span: fspan,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 0,
                                                    args: opt_args,
                                                    fields: Vec::new(),
                                                },
                                                ty: ok_ty,
                                                span: fspan,
                                            }),
                                        },
                                        ty: scrut_ty,
                                        span: fspan,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: make_none(fspan),
                                    span: fspan,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span: fspan,
                                            }),
                                        },
                                        ty: scrut_ty,
                                        span: fspan,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: err_body,
                                    span: fspan,
                                },
                            ],
                        },
                        ty: final_ty,
                        span: fspan,
                    }
                }
            };
        }
        body
    }

    pub(super) fn infer_optional_chain_assign(
        &mut self,
        base_ast: &ast::Expr,
        postfix: &[ast::ChainStep],
        bin: Option<BinOp>,
        value: &ast::Expr,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let segments = Self::split_chain_segments(postfix);
        if segments.is_empty() {
            return self.err_expr(span);
        }

        struct AssignFrame {
            scrut: Expr,
            scrut_ty: Ty,
            opt_args: Vec<Ty>,
            payload_ty: Ty,
            local: LocalId,
            span: Span,
        }

        let mut frames: Vec<AssignFrame> = Vec::with_capacity(segments.len());
        let mut hidden_restores: Vec<(String, Option<LocalId>)> =
            Vec::with_capacity(segments.len());
        let restore_hidden = |this: &mut Self, restores: Vec<(String, Option<LocalId>)>| {
            for (k, prev) in restores.into_iter().rev() {
                if let Some(old) = prev {
                    this.hidden_pipe_locals.insert(k, old);
                } else {
                    this.hidden_pipe_locals.remove(&k);
                }
            }
        };
        let mut cur_place = self.infer(base_ast);
        for seg in &segments {
            let fspan = cur_place.span;
            let cur_deref = self.auto_deref(cur_place);
            let scrut_ty = self.types.shallow(cur_deref.ty);
            let TyData::Adt {
                adt: AdtRef(0),
                args,
                ..
            } = self.types.data(scrut_ty).clone()
            else {
                if !matches!(self.types.data(scrut_ty), TyData::Error) {
                    self.error(
                        diag::OPERATOR_TYPE,
                        fspan,
                        "optional assignment target requires an optional `T?` intermediate value",
                    );
                }
                restore_hidden(self, hidden_restores);
                return self.err_expr(span);
            };
            if args.len() != 1 {
                restore_hidden(self, hidden_restores);
                return self.err_expr(span);
            }
            let payload_ty = args[0];
            // If payload itself is not a mutable ref, the Option container must be assignable.
            let payload_is_ref = matches!(
                self.types.data(self.types.shallow(payload_ty)),
                TyData::Ref { .. }
            );
            let (bind_ty, use_mut_ref_pat) = if payload_is_ref {
                (payload_ty, false)
            } else {
                self.check_assignable(&cur_deref);
                (
                    self.types.intern(TyData::Ref {
                        region: None,
                        mutable: true,
                        pointee: payload_ty,
                    }),
                    true,
                )
            };
            let local = self.declare_hidden("__chain_assign", bind_ty, false, fspan);
            let bind_name = format!("\0chain_assign_{}", local.0);
            let prev = self.hidden_pipe_locals.insert(bind_name.clone(), local);
            hidden_restores.push((bind_name.clone(), prev));
            let _ = use_mut_ref_pat;
            frames.push(AssignFrame {
                scrut: cur_deref,
                scrut_ty,
                opt_args: args,
                payload_ty,
                local,
                span: fspan,
            });
            let seg_ast = Self::build_chain_segment_ast(&bind_name, seg, fspan);
            cur_place = self.infer(&seg_ast);
        }

        // Leaf assignment (rhs evaluated ONLY when all optional guards succeed).
        let cur_place = if bin.is_some() {
            self.scalar_compound_target(cur_place)
        } else {
            cur_place
        };
        self.check_assignable(&cur_place);
        let rhs = if bin.is_none() {
            let v = self.infer_expected(value, cur_place.ty);
            self.coerce_value(v, cur_place.ty, value.span)
        } else {
            let v = self.infer_expected(value, cur_place.ty);
            let v = self.scalar_read(v);
            self.coerce(&v, cur_place.ty, value.span);
            v
        };
        restore_hidden(self, hidden_restores);
        let mut body = Expr {
            kind: ExprKind::Assign {
                place: Box::new(cur_place),
                op: bin,
                value: Box::new(rhs),
            },
            ty: unit,
            span,
        };
        for frame in frames.into_iter().rev() {
            let payload_is_ref = matches!(
                self.types.data(self.types.shallow(frame.payload_ty)),
                TyData::Ref { .. }
            );
            let bind_pat = if payload_is_ref {
                Pat {
                    kind: PatKind::Binding(frame.local),
                    ty: frame.payload_ty,
                    span: frame.span,
                }
            } else {
                Pat {
                    kind: PatKind::RefBinding {
                        mutable: true,
                        local: frame.local,
                    },
                    ty: frame.payload_ty,
                    span: frame.span,
                }
            };
            body = Expr {
                kind: ExprKind::Match {
                    scrutinee: Box::new(frame.scrut),
                    arms: vec![
                        Arm {
                            pattern: Pat {
                                kind: PatKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 1,
                                    args: frame.opt_args.clone(),
                                    fields: vec![bind_pat],
                                },
                                ty: frame.scrut_ty,
                                span: frame.span,
                            },
                            guard: None,
                            guard_refs: Vec::new(),
                            body,
                            span: frame.span,
                        },
                        Arm {
                            pattern: Pat {
                                kind: PatKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 0,
                                    args: frame.opt_args,
                                    fields: Vec::new(),
                                },
                                ty: frame.scrut_ty,
                                span: frame.span,
                            },
                            guard: None,
                            guard_refs: Vec::new(),
                            body: Expr {
                                kind: ExprKind::Block(Vec::new()),
                                ty: unit,
                                span: frame.span,
                            },
                            span: frame.span,
                        },
                    ],
                },
                ty: unit,
                span: frame.span,
            };
        }
        body
    }
}

pub(super) fn rewrite_loop_continues_with_reset(e: &mut Expr, arena: LocalId, unit_ty: Ty) {
    fn walk(e: &mut Expr, arena: LocalId, unit_ty: Ty, depth: usize) {
        let span = e.span;
        match &mut e.kind {
            ExprKind::Continue(up) if *up == depth => {
                let target_up = *up;
                e.kind = ExprKind::Block(vec![
                    Stmt::Expr(Expr {
                        kind: ExprKind::ScopeArenaReset {
                            target: ScopeTarget::LocalArena(arena),
                        },
                        ty: unit_ty,
                        span,
                    }),
                    Stmt::Expr(Expr {
                        kind: ExprKind::Continue(target_up),
                        ty: e.ty,
                        span,
                    }),
                ]);
            }
            ExprKind::Loop(body) | ExprKind::LabeledBlock(body) => {
                walk(body, arena, unit_ty, depth + 1)
            }
            ExprKind::While { cond, body } => {
                walk(cond, arena, unit_ty, depth);
                walk(body, arena, unit_ty, depth + 1);
            }
            ExprKind::ForClose { body, .. } => walk(body, arena, unit_ty, depth),
            ExprKind::Block(stmts) => {
                for s in stmts {
                    match s {
                        Stmt::Let { init, .. } => walk(init, arena, unit_ty, depth),
                        Stmt::Expr(inner) | Stmt::Defer(inner) => {
                            walk(inner, arena, unit_ty, depth)
                        }
                    }
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                walk(cond, arena, unit_ty, depth);
                walk(then, arena, unit_ty, depth);
                if let Some(o) = otherwise {
                    walk(o, arena, unit_ty, depth);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                walk(scrutinee, arena, unit_ty, depth);
                for a in arms {
                    if let Some(g) = &mut a.guard {
                        walk(g, arena, unit_ty, depth);
                    }
                    walk(&mut a.body, arena, unit_ty, depth);
                }
            }
            ExprKind::Select { arms } => {
                for a in arms {
                    for c in &mut a.captures {
                        walk(c, arena, unit_ty, depth);
                    }
                    walk(&mut a.handler, arena, unit_ty, depth);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::PoolNew
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
            ExprKind::Break(_, opt) => {
                if let Some(v) = opt {
                    walk(v, arena, unit_ty, depth);
                }
            }
            ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. }
            | ExprKind::Deref(inner)
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::PoolLen { pool: inner }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::Borrow { place: inner, .. }
            | ExprKind::AddrOf { place: inner, .. }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner)
            | ExprKind::Len(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::Try(inner)
            | ExprKind::CtEval(inner)
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner } => {
                walk(inner, arena, unit_ty, depth);
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                walk(place, arena, unit_ty, depth);
                if let Some(s) = start {
                    walk(s, arena, unit_ty, depth);
                }
                if let Some(en) = end {
                    walk(en, arena, unit_ty, depth);
                }
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::Assign {
                place: a, value: b, ..
            }
            | ExprKind::Swap { left: a, right: b }
            | ExprKind::Replace { place: a, value: b }
            | ExprKind::PoolPut { pool: a, value: b }
            | ExprKind::PoolGet {
                pool: a, key: b, ..
            }
            | ExprKind::PoolRemove { pool: a, key: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b } => {
                walk(a, arena, unit_ty, depth);
                walk(b, arena, unit_ty, depth);
            }
            ExprKind::Call { args: xs, .. }
            | ExprKind::ForeignCall { args: xs, .. }
            | ExprKind::Intrinsic { args: xs, .. }
            | ExprKind::TraitCall { args: xs, .. }
            | ExprKind::Closure { captures: xs, .. }
            | ExprKind::Go { captures: xs, .. }
            | ExprKind::Adt { fields: xs, .. }
            | ExprKind::Tuple(xs)
            | ExprKind::Array(xs) => {
                for x in xs {
                    walk(x, arena, unit_ty, depth);
                }
            }
            ExprKind::IndirectCall {
                callee: a,
                args: xs,
            }
            | ExprKind::ClosureCall {
                closure: a,
                args: xs,
                ..
            }
            | ExprKind::DynCall {
                object: a,
                args: xs,
                ..
            }
            | ExprKind::TaskReserveStart {
                reservation: a,
                captures: xs,
                ..
            } => {
                walk(a, arena, unit_ty, depth);
                for x in xs {
                    walk(x, arena, unit_ty, depth);
                }
            }
            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                if let Some(v) = opt {
                    walk(v, arena, unit_ty, depth);
                }
            }
        }
    }
    walk(e, arena, unit_ty, 0);
}

// ---- finalize -------------------------------------------------------------
