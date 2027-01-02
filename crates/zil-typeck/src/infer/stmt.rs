use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn fn_block(
        &mut self,
        b: &ast::Block,
        ret_ty: Ty,
        forward_result_scope: bool,
    ) -> Expr {
        let unit = self.types.unit();
        let never = self.types.never();
        self.scopes.push(Vec::new());
        let mut stmts = Vec::new();
        let mut diverges = false;
        for s in &b.statements {
            let stmt = self.stmt(s);
            let ty = match &stmt {
                Some(Stmt::Expr(e)) => Some(e.ty),
                Some(Stmt::Let { init, .. }) => Some(init.ty),
                Some(Stmt::Defer(_)) | None => None,
            };
            if ty.is_some_and(|t| self.types.is_never(t)) {
                diverges = true;
            }
            if let Some(stmt) = stmt {
                stmts.push(stmt);
            }
        }
        if let Some(tail) = &b.tail {
            let saved_ov = self.override_target_scope;
            if forward_result_scope && let Some(r_idx) = self.decl.result_scope_param {
                self.override_target_scope = Some(ResolvedScope {
                    target: ScopeTarget::ParamArena(r_idx),
                    region: Some(r_idx),
                    addr: ScopeAddrSpec::Param(r_idx),
                });
            }
            let val = self.infer_expected(tail, ret_ty);
            self.override_target_scope = saved_ov;
            let norm_ret = self.normalize(ret_ty);
            let is_unit_fallthrough_cf = self.types.shallow(val.ty) == unit
                && matches!(
                    tail.kind,
                    ast::ExprKind::If {
                        else_body: None,
                        ..
                    } | ast::ExprKind::While { .. }
                        | ast::ExprKind::For { .. }
                );
            let ret_accepts_unit = norm_ret == unit
                || matches!(self.types.data(norm_ret), TyData::Var(_))
                || matches!(
                    *self.types.data(norm_ret),
                    TyData::ErrorUnion { ok, .. } if self.types.shallow(ok) == unit
                );
            if self.types.is_never(val.ty) {
                stmts.push(Stmt::Expr(val));
                diverges = true;
            } else if is_unit_fallthrough_cf && !ret_accepts_unit {
                stmts.push(Stmt::Expr(val));
            } else {
                let ret_span = self.decl.ast.return_type.as_ref().map(|r| r.span);
                let coerced = self.coerce_value_with(
                    val,
                    ret_ty,
                    tail.span,
                    ExpectedOrigin::FunctionReturn { ret_span },
                );
                stmts.push(Stmt::Expr(Expr {
                    kind: ExprKind::Return(Some(Box::new(coerced))),
                    ty: never,
                    span: tail.span,
                }));
                diverges = true;
            }
        } else if !diverges {
            let norm_ret = self.normalize(ret_ty);
            if let TyData::ErrorUnion { ok, .. } = *self.types.data(norm_ret)
                && self.types.shallow(ok) == unit
            {
                let ok_unit = Expr {
                    kind: ExprKind::ErrorInject {
                        ok: true,
                        value: Box::new(Expr {
                            kind: ExprKind::Lit(Lit::Unit),
                            ty: unit,
                            span: b.span,
                        }),
                    },
                    ty: ret_ty,
                    span: b.span,
                };
                stmts.push(Stmt::Expr(Expr {
                    kind: ExprKind::Return(Some(Box::new(ok_unit))),
                    ty: never,
                    span: b.span,
                }));
                diverges = true;
            }
        }
        self.scopes.pop();
        let ty = if diverges { never } else { unit };
        Expr {
            kind: ExprKind::Block(stmts),
            ty,
            span: b.span,
        }
    }

    pub(super) fn block(&mut self, b: &ast::Block) -> Expr {
        let unit = self.types.unit();
        let expr = self.block_value(b, None);
        if !self.types.is_never(expr.ty) && !self.types.is_error(expr.ty) {
            let span = b.tail.as_ref().map_or(b.span, |t| t.span);
            self.coerce_with(&expr, unit, span, ExpectedOrigin::UnitContext);
        }
        expr
    }

    pub(super) fn block_value(&mut self, b: &ast::Block, expected: Option<Ty>) -> Expr {
        self.scopes.push(Vec::new());
        let mut stmts = Vec::new();
        let mut diverges = false;
        for s in &b.statements {
            let stmt = self.stmt(s);
            let ty = match &stmt {
                Some(Stmt::Expr(e)) => Some(e.ty),
                Some(Stmt::Let { init, .. }) => Some(init.ty),
                Some(Stmt::Defer(_)) | None => None,
            };
            if ty.is_some_and(|t| self.types.is_never(t)) {
                diverges = true;
            }
            if let Some(stmt) = stmt {
                stmts.push(stmt);
            }
        }
        let tail_ty = if let Some(tail) = &b.tail {
            let expr = match expected {
                Some(exp) => self.infer_expected(tail, exp),
                None => self.infer(tail),
            };
            if self.types.is_never(expr.ty) {
                diverges = true;
            }
            let ty = expr.ty;
            stmts.push(Stmt::Expr(expr));
            Some(ty)
        } else {
            None
        };
        self.scopes.pop();
        let ty = if diverges {
            self.types.never()
        } else if let Some(t) = tail_ty {
            t
        } else {
            self.types.unit()
        };
        Expr {
            kind: ExprKind::Block(stmts),
            ty,
            span: b.span,
        }
    }

    pub(super) fn stmt(&mut self, s: &ast::Stmt) -> Option<Stmt> {
        let span = s.span;
        let unit = self.types.unit();
        let e = |kind, ty| Some(Stmt::Expr(Expr { kind, ty, span }));
        match &s.kind {
            ast::StmtKind::Empty => None,
            ast::StmtKind::Binding {
                mutable,
                pattern,
                ty,
                value,
            } => {
                let mut scope_override = None;
                let (init, declared) = match ty {
                    Some(t_ast) => {
                        let t = self.resolve_written(t_ast);
                        scope_override = self.extract_type_ref_scope_override(t_ast, span);
                        let saved_ov = self.override_target_scope;
                        if scope_override.is_some() {
                            self.override_target_scope = scope_override;
                        }
                        let mut init = self.infer_expected(value, t);
                        self.override_target_scope = saved_ov;
                        init = self.coerce_value_with(
                            init,
                            t,
                            value.span,
                            ExpectedOrigin::LocalAnnotation {
                                type_span: t_ast.span,
                            },
                        );
                        (init, t)
                    }
                    None => {
                        let init = self.infer(value);
                        let ty = init.ty;
                        (init, ty)
                    }
                };
                let inferred_scope = scope_override.or_else(|| self.infer_expr_scope(&init));
                let pattern = self.pattern(pattern, declared, *mutable);
                if let Some(ov) = scope_override {
                    self.record_pat_scope_override(&pattern, ov);
                }
                if let Some(rs) = inferred_scope {
                    self.record_pat_scope(&pattern, rs);
                } else if self.ty_may_carry_scope(declared) {
                    self.record_pat_scope_unknown(&pattern);
                }
                if !self.irrefutable(&pattern) {
                    self.error(
                        diag::PATTERN_REFUTABLE,
                        pattern.span,
                        "a binding pattern must match every value",
                    );
                }
                Some(Stmt::Let { pattern, init })
            }
            ast::StmtKind::Discard(value) => {
                let init = self.infer(value);
                let ty = init.ty;
                Some(Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Wild,
                        ty,
                        span,
                    },
                    init,
                })
            }
            ast::StmtKind::Assign { target, op, value } => {
                let bin = match op {
                    ast::AssignOp::Set => None,
                    ast::AssignOp::Add => Some(BinOp::Add),
                    ast::AssignOp::Subtract => Some(BinOp::Sub),
                    ast::AssignOp::Multiply => Some(BinOp::Mul),
                    ast::AssignOp::Divide => Some(BinOp::Div),
                    ast::AssignOp::Remainder => Some(BinOp::Rem),
                    ast::AssignOp::BitAnd => Some(BinOp::BitAnd),
                    ast::AssignOp::BitOr => Some(BinOp::BitOr),
                };
                if let ast::ExprKind::OptionalChain { expr, postfix } = &target.kind {
                    let assigned =
                        self.infer_optional_chain_assign(expr, postfix, bin, value, span);
                    return Some(Stmt::Expr(assigned));
                }
                let place = self.infer(target);
                let place = if bin.is_some() {
                    self.scalar_compound_target(place)
                } else {
                    place
                };
                self.check_assignable(&place);
                let place_ty_norm = self.normalize(place.ty);
                let target_is_borrow = matches!(self.types.data(place_ty_norm), TyData::Ref { .. });
                let assign_origin = ExpectedOrigin::AssignTarget {
                    target_span: target.span,
                    target_is_borrow,
                };
                let rhs = if bin.is_none() {
                    let v = self.infer_expected(value, place.ty);
                    self.coerce_value_with(v, place.ty, value.span, assign_origin)
                } else {
                    let v = self.infer_expected(value, place.ty);
                    let v = self.scalar_read(v);
                    self.coerce_with(&v, place.ty, value.span, assign_origin);
                    v
                };
                self.update_assign_place_scope(&place, &rhs);
                e(
                    ExprKind::Assign {
                        place: Box::new(place),
                        op: bin,
                        value: Box::new(rhs),
                    },
                    unit,
                )
            }
            ast::StmtKind::XorAssign { target, value } => {
                if let ast::ExprKind::OptionalChain { expr, postfix } = &target.kind {
                    let assigned = self.infer_optional_chain_assign(
                        expr,
                        postfix,
                        Some(BinOp::BitXor),
                        value,
                        span,
                    );
                    return Some(Stmt::Expr(assigned));
                }
                let place = self.infer(target);
                let place = self.scalar_compound_target(place);
                self.check_assignable(&place);
                let place_ty_norm = self.normalize(place.ty);
                let target_is_borrow = matches!(self.types.data(place_ty_norm), TyData::Ref { .. });
                let v = self.infer_expected(value, place.ty);
                let v = self.scalar_read(v);
                self.coerce_with(
                    &v,
                    place.ty,
                    value.span,
                    ExpectedOrigin::AssignTarget {
                        target_span: target.span,
                        target_is_borrow,
                    },
                );
                e(
                    ExprKind::Assign {
                        place: Box::new(place),
                        op: Some(BinOp::BitXor),
                        value: Box::new(v),
                    },
                    unit,
                )
            }
            ast::StmtKind::CoalesceAssign { target, value } => {
                let place = self.infer(target);
                self.check_assignable(&place);
                let pt = self.types.shallow(place.ty);
                let TyData::Adt {
                    adt: AdtRef(0),
                    args,
                    ..
                } = self.types.data(pt).clone()
                else {
                    if !matches!(self.types.data(pt), TyData::Error) {
                        self.error(
                            diag::OPERATOR_TYPE,
                            span,
                            "coalesce assignment `??=` requires an optional `T?` target",
                        );
                    }
                    return None;
                };
                if args.len() != 1 {
                    return None;
                }
                let inner_ty = args[0];
                let rhs = self.infer_expected(value, inner_ty);
                let rhs = self.coerce_value(rhs, inner_ty, value.span);
                let ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: pt,
                });
                self.scopes.push(Vec::new());
                let ref_local = self.declare("__coalesce_assign_ref", ref_ty, false, target.span);
                self.scopes.pop();
                let ref_expr = Expr {
                    kind: ExprKind::Local(ref_local),
                    ty: ref_ty,
                    span: target.span,
                };
                let deref_scrut = Expr {
                    kind: ExprKind::Deref(Box::new(ref_expr.clone())),
                    ty: pt,
                    span: target.span,
                };
                let deref_dst = Expr {
                    kind: ExprKind::Deref(Box::new(ref_expr)),
                    ty: pt,
                    span: target.span,
                };
                let some_rhs = Expr {
                    kind: ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: 1,
                        args: args.clone(),
                        fields: vec![rhs],
                        eval_order: Vec::new(),
                    },
                    ty: pt,
                    span: value.span,
                };
                let assign_expr = Expr {
                    kind: ExprKind::Assign {
                        place: Box::new(deref_dst),
                        op: None,
                        value: Box::new(some_rhs),
                    },
                    ty: unit,
                    span,
                };
                let match_expr = Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(deref_scrut),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 1,
                                        args: args.clone(),
                                        fields: vec![self.wild(inner_ty, span)],
                                    },
                                    ty: pt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::Block(Vec::new()),
                                    ty: unit,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 0,
                                        args,
                                        fields: Vec::new(),
                                    },
                                    ty: pt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: assign_expr,
                                span,
                            },
                        ],
                    },
                    ty: unit,
                    span,
                };
                let block_expr = Expr {
                    kind: ExprKind::Block(vec![
                        Stmt::Let {
                            pattern: Pat {
                                kind: PatKind::Binding(ref_local),
                                ty: ref_ty,
                                span: target.span,
                            },
                            init: Expr {
                                kind: ExprKind::Borrow {
                                    mutable: true,
                                    place: Box::new(place),
                                    two_phase: false,
                                },
                                ty: ref_ty,
                                span: target.span,
                            },
                        },
                        Stmt::Expr(match_expr),
                    ]),
                    ty: unit,
                    span,
                };
                Some(Stmt::Expr(block_expr))
            }
            ast::StmtKind::Expression { expr: x, has_semi } => {
                let expr = self.infer(x);
                if *has_semi {
                    let norm = self.normalize(expr.ty);
                    if matches!(self.types.data(norm), TyData::ErrorUnion { .. }) {
                        self.error(
                            diag::UNUSED_ERROR_UNION,
                            span,
                            "error union value must be used; handle with `!`, `match`, `??`, or explicitly discard with `_ = ...;`",
                        );
                    } else if !self.types.is_never(norm)
                        && !self.types.is_error(norm)
                        && norm != unit
                        && let Some((kind_label, reason)) = self.must_use_policy(&expr, norm)
                    {
                        let msg = match reason.filter(|r| !r.is_empty()) {
                            Some(r) => format!(
                                "unused {kind_label} marked `#[must_use]`: {r}; use the value or explicitly discard with `_ = ...;`"
                            ),
                            None => format!(
                                "unused {kind_label} marked `#[must_use]`; use the value or explicitly discard with `_ = ...;`"
                            ),
                        };
                        self.error(diag::MUST_USE, span, msg);
                    }
                } else if !self.types.is_never(expr.ty) && !self.types.is_error(expr.ty) {
                    self.coerce(&expr, unit, span);
                }
                Some(Stmt::Expr(expr))
            }
            ast::StmtKind::Defer(block) => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "nested `defer` inside a `defer` block is not allowed",
                    );
                    return None;
                }
                let saved_targets = std::mem::take(&mut self.break_targets);
                self.defer_depth += 1;
                let expr = if block.statements.len() == 1
                    && block.tail.is_none()
                    && let ast::StmtKind::Expression { expr: act, .. } = &block.statements[0].kind
                    && let ast::ExprKind::Closure { params, body, .. } = &act.kind
                    && params.is_empty()
                    && let ast::ExprKind::Block { block: inner, .. } = &body.kind
                {
                    self.block(inner)
                } else {
                    self.block(block)
                };
                self.defer_depth -= 1;
                self.break_targets = saved_targets;
                Some(Stmt::Defer(expr))
            }
            ast::StmtKind::Meta(_) => {
                self.unsupported("meta statements", span);
                None
            }
        }
    }

    fn must_use_policy(
        &mut self,
        expr: &Expr,
        norm_ty: Ty,
    ) -> Option<(&'static str, Option<String>)> {
        self.callee_must_use(expr)
            .or_else(|| self.type_must_use(norm_ty))
    }

    fn callee_must_use(&mut self, expr: &Expr) -> Option<(&'static str, Option<String>)> {
        match &expr.kind {
            ExprKind::Call { callee, .. } => self
                .items
                .func(*callee)
                .must_use
                .clone()
                .map(|r| ("return value of function", r)),
            ExprKind::ForeignCall { callee, .. } => self
                .items
                .foreign(*callee)
                .must_use
                .clone()
                .map(|r| ("return value of extern function", r)),
            ExprKind::TraitCall {
                trait_ref, method, ..
            } => self
                .items
                .trait_decl(*trait_ref)
                .methods
                .iter()
                .find(|m| m.name == *method)
                .and_then(|m| m.must_use.clone())
                .map(|r| ("return value of trait method", r)),
            ExprKind::DynCall { object, slot, .. } => {
                let mut obj_ty = self.normalize(object.ty);
                while let TyData::Ref { pointee, .. } | TyData::ScopePtr { pointee, .. } =
                    *self.types.data(obj_ty)
                {
                    obj_ty = self.normalize(pointee);
                }
                if let TyData::Dyn {
                    trait_ref,
                    trait_args,
                    assoc_bindings,
                    ..
                }
                | TyData::BoxDyn {
                    trait_ref,
                    trait_args,
                    assoc_bindings,
                    ..
                } = self.types.data(obj_ty).clone()
                {
                    let dispatchable = self.items.dyn_dispatchable_methods(
                        trait_ref,
                        &trait_args,
                        &assoc_bindings,
                        self.types,
                    );
                    if let Some(&raw_idx) = dispatchable.get(*slot as usize)
                        && let Some(m) = self.items.trait_decl(trait_ref).methods.get(raw_idx)
                        && let Some(reason) = &m.must_use
                    {
                        return Some(("return value of trait method", reason.clone()));
                    }
                }
                None
            }
            ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::SerialBlock { body: inner, .. } => self.callee_must_use(inner),
            ExprKind::LabeledBlock(inner) => self
                .callee_must_use(inner)
                .or_else(|| self.find_break_must_use(inner, 0)),
            ExprKind::Loop(body) => self.find_break_must_use(body, 0),
            ExprKind::If {
                then, otherwise, ..
            } => self
                .callee_must_use(then)
                .or_else(|| otherwise.as_deref().and_then(|o| self.callee_must_use(o))),
            ExprKind::Match { scrutinee, arms } => arms
                .iter()
                .find_map(|arm| self.callee_must_use(&arm.body))
                .or_else(|| {
                    let forwards = arms.iter().any(|arm| {
                        Self::pat_single_binding(&arm.pattern)
                            .is_some_and(|b| Self::expr_forwards_local(&arm.body, b))
                    });
                    if forwards {
                        self.callee_must_use(scrutinee)
                    } else {
                        None
                    }
                }),
            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } if fields.len() == 1 => self.callee_must_use(&fields[0]),
            ExprKind::ErrorInject { ok: true, value } => self.callee_must_use(value),
            ExprKind::Select { arms } => arms
                .iter()
                .find_map(|arm| self.callee_must_use(&arm.handler)),
            ExprKind::Block(stmts) => stmts.last().and_then(|s| match s {
                Stmt::Expr(tail) => self.callee_must_use(tail),
                Stmt::Let { .. } | Stmt::Defer(_) => None,
            }),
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
            | ExprKind::Borrow { .. }
            | ExprKind::AddrOf { .. }
            | ExprKind::PtrCast { .. }
            | ExprKind::PtrAdd { .. }
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
            | ExprKind::ArrayRepeat(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::IndirectCall { .. }
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::ClosureCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::Try(_)
            | ExprKind::CtEval(_)
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::While { .. }
            | ExprKind::Break(..)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => None,
        }
    }

    fn pat_single_binding(pat: &Pat) -> Option<LocalId> {
        match &pat.kind {
            PatKind::Binding(id) => Some(*id),
            PatKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } if fields.len() == 1 => Self::pat_single_binding(&fields[0]),
            PatKind::ErrorArm { ok: true, inner } => Self::pat_single_binding(inner),
            PatKind::Wild
            | PatKind::RefBinding { .. }
            | PatKind::Deref(_)
            | PatKind::Lit(_)
            | PatKind::Tuple(_)
            | PatKind::Adt { .. }
            | PatKind::UnionArm { .. }
            | PatKind::ErrorArm { ok: false, .. } => None,
        }
    }

    fn expr_forwards_local(expr: &Expr, target: LocalId) -> bool {
        if let ExprKind::Local(id) = &expr.kind {
            *id == target
        } else if let ExprKind::Adt {
            adt: AdtRef(0),
            variant: 1,
            fields,
            ..
        } = &expr.kind
            && fields.len() == 1
        {
            Self::expr_forwards_local(&fields[0], target)
        } else if let ExprKind::ErrorInject { ok: true, value } = &expr.kind {
            Self::expr_forwards_local(value, target)
        } else {
            false
        }
    }

    fn find_break_must_use(
        &mut self,
        expr: &Expr,
        target_depth: usize,
    ) -> Option<(&'static str, Option<String>)> {
        match &expr.kind {
            ExprKind::Break(up, val) => {
                let value = val.as_deref()?;
                if *up == target_depth
                    && let Some(obligation) = self.callee_must_use(value)
                {
                    return Some(obligation);
                }
                self.find_break_must_use(value, target_depth)
            }
            ExprKind::Loop(inner) | ExprKind::LabeledBlock(inner) => {
                self.find_break_must_use(inner, target_depth + 1)
            }
            ExprKind::While { cond, body } => self
                .find_break_must_use(cond, target_depth)
                .or_else(|| self.find_break_must_use(body, target_depth + 1)),
            ExprKind::Block(stmts) => stmts.iter().find_map(|s| match s {
                Stmt::Let { init, .. } => self.find_break_must_use(init, target_depth),
                Stmt::Expr(e) => self.find_break_must_use(e, target_depth),
                Stmt::Defer(_) => None,
            }),
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => self
                .find_break_must_use(cond, target_depth)
                .or_else(|| self.find_break_must_use(then, target_depth))
                .or_else(|| {
                    otherwise
                        .as_deref()
                        .and_then(|o| self.find_break_must_use(o, target_depth))
                }),
            ExprKind::Match { scrutinee, arms } => self
                .find_break_must_use(scrutinee, target_depth)
                .or_else(|| {
                    arms.iter().find_map(|arm| {
                        arm.guard
                            .as_ref()
                            .and_then(|g| self.find_break_must_use(g, target_depth))
                            .or_else(|| self.find_break_must_use(&arm.body, target_depth))
                    })
                }),
            ExprKind::Select { arms } => arms
                .iter()
                .find_map(|arm| self.find_break_must_use(&arm.handler, target_depth)),
            ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::Try(inner)
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner, .. }
            | ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. }
            | ExprKind::Deref(inner)
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::Borrow { place: inner, .. }
            | ExprKind::AddrOf { place: inner, .. }
            | ExprKind::PtrCast { operand: inner, .. }
            | ExprKind::Len(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner, .. }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::PoolLen { pool: inner }
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner)
            | ExprKind::CtEval(inner) => self.find_break_must_use(inner, target_depth),
            ExprKind::Return(opt) => opt
                .as_deref()
                .and_then(|v| self.find_break_must_use(v, target_depth)),
            ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::Index { base: a, index: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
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
            | ExprKind::CellReplace { cell: a, value: b } => self
                .find_break_must_use(a, target_depth)
                .or_else(|| self.find_break_must_use(b, target_depth)),
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => self
                .find_break_must_use(place, target_depth)
                .or_else(|| {
                    start
                        .as_deref()
                        .and_then(|s| self.find_break_must_use(s, target_depth))
                })
                .or_else(|| {
                    end.as_deref()
                        .and_then(|e| self.find_break_must_use(e, target_depth))
                }),
            ExprKind::Call { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args) => args
                .iter()
                .find_map(|a| self.find_break_must_use(a, target_depth)),
            ExprKind::IndirectCall { callee: base, args }
            | ExprKind::ClosureCall {
                closure: base,
                args,
                ..
            }
            | ExprKind::DynCall {
                object: base, args, ..
            } => self.find_break_must_use(base, target_depth).or_else(|| {
                args.iter()
                    .find_map(|a| self.find_break_must_use(a, target_depth))
            }),
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => None,
        }
    }

    fn type_must_use(&mut self, ty: Ty) -> Option<(&'static str, Option<String>)> {
        let norm = self.normalize(ty);
        match *self.types.data(norm) {
            TyData::Adt { adt, .. } => self
                .items
                .adt(adt)
                .must_use
                .clone()
                .map(|r| ("value of type", r)),
            TyData::ScopePtr { pointee, .. } => self.type_must_use(pointee),
            TyData::Unit
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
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
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => None,
        }
    }

    pub(super) fn infer_while_expr(
        &mut self,
        label: Option<&String>,
        condition: &ast::Condition,
        body: &ast::Block,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let never = self.types.never();
        self.break_targets
            .push(BreakTarget::while_or_for(label.cloned(), unit));
        let (loop_expr, arena_init) = match condition {
            ast::Condition::Expression(c) => {
                let cond = self.infer(c);
                let cond = self.scalar_read(cond);
                let b = self.types.bool();
                self.coerce_with(
                    &cond,
                    b,
                    c.span,
                    ExpectedOrigin::Condition { kind: "while" },
                );
                self.push_iter_scope();
                let body = self.block(body);
                let (body, arena_init) = self.finish_iter_body(body);
                let has_break = self.break_targets.last().is_some_and(|t| t.has_break);
                let (out, ty) = if matches!(cond.kind, ExprKind::Lit(Lit::Bool(true))) {
                    let ty = if has_break { unit } else { never };
                    (ExprKind::Loop(Box::new(body)), ty)
                } else {
                    (
                        ExprKind::While {
                            cond: Box::new(cond),
                            body: Box::new(body),
                        },
                        unit,
                    )
                };
                (
                    Expr {
                        kind: out,
                        ty,
                        span,
                    },
                    arena_init,
                )
            }
            ast::Condition::Let { pattern, value } => {
                // loop { match value { pattern => body, _ => break } }
                let scrutinee = self.infer(value);
                let scrut_scope = self.infer_expr_scope(&scrutinee);
                self.push_iter_scope();
                self.scopes.push(Vec::new());
                let pat = self.pattern(pattern, scrutinee.ty, false);
                if let Some(rs) = scrut_scope {
                    self.record_pat_scope(&pat, rs);
                }
                let body = self.block(body);
                self.scopes.pop();
                let (body, arena_init) = self.finish_iter_body(body);
                let wild = Pat {
                    kind: PatKind::Wild,
                    ty: scrutinee.ty,
                    span: pattern.span,
                };
                let brk = Expr {
                    kind: ExprKind::Break(0, None),
                    ty: never,
                    span,
                };
                let m = Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: pat,
                                guard: None,
                                guard_refs: Vec::new(),
                                body,
                                span,
                            },
                            Arm {
                                pattern: wild,
                                guard: None,
                                guard_refs: Vec::new(),
                                body: brk,
                                span,
                            },
                        ],
                    },
                    ty: unit,
                    span,
                };
                (
                    Expr {
                        kind: ExprKind::Loop(Box::new(m)),
                        ty: unit,
                        span,
                    },
                    arena_init,
                )
            }
        };
        self.break_targets.pop();
        if let Some((aid, addr)) = arena_init {
            self.wrap_with_arena_init(aid, addr, loop_expr)
        } else {
            loop_expr
        }
    }

    pub(super) fn infer_loop_expr(
        &mut self,
        label: Option<&String>,
        body: &ast::Block,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let never = self.types.never();
        self.break_targets
            .push(BreakTarget::loop_target(label.cloned(), expected));
        self.push_iter_scope();
        let body = self.block(body);
        let (body, arena_init) = self.finish_iter_body(body);
        let target = self.break_targets.pop().expect("balanced break_targets");
        let ty = if target.has_break {
            target.break_ty.unwrap_or(unit)
        } else {
            never
        };
        let loop_expr = Expr {
            kind: ExprKind::Loop(Box::new(body)),
            ty,
            span,
        };
        if let Some((aid, addr)) = arena_init {
            self.wrap_with_arena_init(aid, addr, loop_expr)
        } else {
            loop_expr
        }
    }

    pub(super) fn infer_for_expr(
        &mut self,
        label: Option<&String>,
        pattern: &ast::Pattern,
        iterable: &ast::Expr,
        body: &ast::Block,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let never = self.types.never();
        if let ast::ExprKind::Binary {
            op: op @ (ast::BinaryOp::Range | ast::BinaryOp::RangeInclusive),
            left,
            right,
        } = &iterable.kind
        {
            let inclusive = *op == ast::BinaryOp::RangeInclusive;
            let start_expr = self.infer(left);
            let end_expr = self.infer(right);
            let iter_ty = start_expr.ty;
            let end_expr = self.coerce_value(end_expr, iter_ty, right.span);

            self.scopes.push(Vec::new());
            let cur_local = self.declare("__for_cur", iter_ty, true, left.span);
            let end_local = self.declare("__for_end", iter_ty, false, right.span);
            let bool_ty = self.types.bool();
            let done_local = if inclusive {
                Some(self.declare("__for_done", bool_ty, true, iterable.span))
            } else {
                None
            };

            let cur_place = Expr {
                kind: ExprKind::Local(cur_local),
                ty: iter_ty,
                span: left.span,
            };
            let end_place = Expr {
                kind: ExprKind::Local(end_local),
                ty: iter_ty,
                span: right.span,
            };
            let cond = if let Some(dl) = done_local {
                Expr {
                    kind: ExprKind::Local(dl),
                    ty: bool_ty,
                    span: iterable.span,
                }
            } else {
                Expr {
                    kind: ExprKind::Binary {
                        op: BinOp::Ge,
                        lhs: Box::new(cur_place.clone()),
                        rhs: Box::new(end_place.clone()),
                    },
                    ty: bool_ty,
                    span: iterable.span,
                }
            };
            let break_stmt = Stmt::Expr(Expr {
                kind: ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(Expr {
                        kind: ExprKind::Block(vec![Stmt::Expr(Expr {
                            kind: ExprKind::Break(0, None),
                            ty: never,
                            span: iterable.span,
                        })]),
                        ty: unit,
                        span: iterable.span,
                    }),
                    otherwise: None,
                },
                ty: unit,
                span: iterable.span,
            });

            self.scopes.push(Vec::new());
            let pat = self.pattern(pattern, iter_ty, false);
            let bind_stmt = Stmt::Let {
                pattern: pat,
                init: cur_place.clone(),
            };
            let one_ty = self.types.fresh(VarKind::Int);
            let _ = self.types.unify(one_ty, iter_ty);
            let inc_only = Expr {
                kind: ExprKind::Assign {
                    place: Box::new(cur_place.clone()),
                    op: Some(BinOp::Add),
                    value: Box::new(Expr {
                        kind: ExprKind::Lit(Lit::Int(1)),
                        ty: iter_ty,
                        span: iterable.span,
                    }),
                },
                ty: unit,
                span: iterable.span,
            };
            let inc_stmt = if let Some(dl) = done_local {
                Stmt::Expr(Expr {
                    kind: ExprKind::If {
                        cond: Box::new(Expr {
                            kind: ExprKind::Binary {
                                op: BinOp::Eq,
                                lhs: Box::new(cur_place.clone()),
                                rhs: Box::new(end_place.clone()),
                            },
                            ty: bool_ty,
                            span: iterable.span,
                        }),
                        then: Box::new(Expr {
                            kind: ExprKind::Block(vec![Stmt::Expr(Expr {
                                kind: ExprKind::Assign {
                                    place: Box::new(Expr {
                                        kind: ExprKind::Local(dl),
                                        ty: bool_ty,
                                        span: iterable.span,
                                    }),
                                    op: None,
                                    value: Box::new(Expr {
                                        kind: ExprKind::Lit(Lit::Bool(true)),
                                        ty: bool_ty,
                                        span: iterable.span,
                                    }),
                                },
                                ty: unit,
                                span: iterable.span,
                            })]),
                            ty: unit,
                            span: iterable.span,
                        }),
                        otherwise: Some(Box::new(Expr {
                            kind: ExprKind::Block(vec![Stmt::Expr(inc_only)]),
                            ty: unit,
                            span: iterable.span,
                        })),
                    },
                    ty: unit,
                    span: iterable.span,
                })
            } else {
                Stmt::Expr(inc_only)
            };

            self.break_targets
                .push(BreakTarget::while_or_for(label.cloned(), unit));
            self.push_iter_scope();
            let body_expr = self.block(body);
            let (body_expr, arena_init) = self.finish_iter_body(body_expr);
            self.break_targets.pop();
            self.scopes.pop();

            let loop_expr = Expr {
                kind: ExprKind::Loop(Box::new(Expr {
                    kind: ExprKind::Block(vec![
                        break_stmt,
                        bind_stmt,
                        inc_stmt,
                        Stmt::Expr(body_expr),
                    ]),
                    ty: unit,
                    span: body.span,
                })),
                ty: unit,
                span,
            };
            let loop_expr = if let Some((aid, addr)) = arena_init {
                self.wrap_with_arena_init(aid, addr, loop_expr)
            } else {
                loop_expr
            };
            self.scopes.pop();

            let mut outer_stmts = vec![
                Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(cur_local),
                        ty: iter_ty,
                        span: left.span,
                    },
                    init: start_expr,
                },
                Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(end_local),
                        ty: iter_ty,
                        span: right.span,
                    },
                    init: end_expr,
                },
            ];
            if let Some(dl) = done_local {
                outer_stmts.push(Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(dl),
                        ty: bool_ty,
                        span: iterable.span,
                    },
                    init: Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::Gt,
                            lhs: Box::new(cur_place),
                            rhs: Box::new(end_place),
                        },
                        ty: bool_ty,
                        span: iterable.span,
                    },
                });
            }
            outer_stmts.push(Stmt::Expr(loop_expr));
            Expr {
                kind: ExprKind::Block(outer_stmts),
                ty: unit,
                span,
            }
        } else {
            self.infer_collection_for(label, pattern, iterable, body, span)
        }
    }

    pub(super) fn infer_if_expr(
        &mut self,
        condition: &ast::Condition,
        then_body: &ast::Block,
        else_body: Option<&ast::Expr>,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let (is_own_opaque, is_own_callable) = if let Some(exp) = expected {
            let et = self.normalize(exp);
            let data = self.types.data(et);
            if let TyData::OpaqueReturn { owner, .. } = data
                && *owner == self.fn_ref
            {
                (true, false)
            } else if let TyData::ImplCallable { owner, .. } = data
                && *owner == self.fn_ref
            {
                (true, true)
            } else {
                (false, false)
            }
        } else {
            (false, false)
        };
        let branch_expected = if is_own_opaque {
            if is_own_callable { expected } else { None }
        } else {
            expected
        };
        let coerce_branch = !is_own_opaque;
        match condition {
            ast::Condition::Expression(c) => {
                let cond = self.infer(c);
                let cond = self.scalar_read(cond);
                let b = self.types.bool();
                self.coerce_with(&cond, b, c.span, ExpectedOrigin::Condition { kind: "if" });
                match else_body {
                    Some(else_expr_ast) => {
                        let mut then = self.block_value(then_body, branch_expected);
                        if coerce_branch && let Some(exp) = expected {
                            then = self.coerce_value(then, exp, then_body.span);
                        }
                        let else_hint = branch_expected.or_else(|| {
                            (!self.types.is_never(then.ty) && !self.types.is_error(then.ty))
                                .then_some(then.ty)
                        });
                        let mut otherwise = match else_hint {
                            Some(hint) => self.infer_expected(else_expr_ast, hint),
                            None => self.infer(else_expr_ast),
                        };
                        let diags_before_else = self.diags.len();
                        let mut coerced_against_then = false;
                        if coerce_branch && let Some(exp) = expected {
                            otherwise = self.coerce_value(otherwise, exp, else_expr_ast.span);
                        } else if !self.types.is_never(then.ty)
                            && !self.types.is_never(otherwise.ty)
                            && !is_own_opaque
                        {
                            otherwise = self.coerce_value_with(
                                otherwise,
                                then.ty,
                                else_expr_ast.span,
                                ExpectedOrigin::IfElseBranch {
                                    then_span: then_body.span,
                                },
                            );
                            coerced_against_then = true;
                        }
                        let ty = if coerced_against_then && self.diags.len() > diags_before_else {
                            self.types.error()
                        } else {
                            self.join(then.ty, otherwise.ty, span)
                        };
                        Expr {
                            kind: ExprKind::If {
                                cond: Box::new(cond),
                                then: Box::new(then),
                                otherwise: Some(Box::new(otherwise)),
                            },
                            ty,
                            span,
                        }
                    }
                    None => {
                        let then = self.block(then_body);
                        Expr {
                            kind: ExprKind::If {
                                cond: Box::new(cond),
                                then: Box::new(then),
                                otherwise: None,
                            },
                            ty: unit,
                            span,
                        }
                    }
                }
            }
            ast::Condition::Let { pattern, value } => {
                let scrutinee = self.infer(value);
                let scrut_scope = self.infer_expr_scope(&scrutinee);
                self.scopes.push(Vec::new());
                let pat = self.pattern(pattern, scrutinee.ty, false);
                if let Some(rs) = scrut_scope {
                    self.record_pat_scope(&pat, rs);
                }
                let (then, else_expr, ty) = match else_body {
                    Some(else_expr_ast) => {
                        let mut then = self.block_value(then_body, branch_expected);
                        if coerce_branch && let Some(exp) = expected {
                            then = self.coerce_value(then, exp, then_body.span);
                        }
                        self.scopes.pop();
                        let else_hint = branch_expected.or_else(|| {
                            (!self.types.is_never(then.ty) && !self.types.is_error(then.ty))
                                .then_some(then.ty)
                        });
                        let mut otherwise = match else_hint {
                            Some(hint) => self.infer_expected(else_expr_ast, hint),
                            None => self.infer(else_expr_ast),
                        };
                        let diags_before_else = self.diags.len();
                        let mut coerced_against_then = false;
                        if coerce_branch && let Some(exp) = expected {
                            otherwise = self.coerce_value(otherwise, exp, else_expr_ast.span);
                        } else if !self.types.is_never(then.ty)
                            && !self.types.is_never(otherwise.ty)
                            && !is_own_opaque
                        {
                            otherwise = self.coerce_value_with(
                                otherwise,
                                then.ty,
                                else_expr_ast.span,
                                ExpectedOrigin::IfElseBranch {
                                    then_span: then_body.span,
                                },
                            );
                            coerced_against_then = true;
                        }
                        let ty = if coerced_against_then && self.diags.len() > diags_before_else {
                            self.types.error()
                        } else {
                            self.join(then.ty, otherwise.ty, span)
                        };
                        (then, otherwise, ty)
                    }
                    None => {
                        let then = self.block(then_body);
                        self.scopes.pop();
                        let otherwise = Expr {
                            kind: ExprKind::Block(Vec::new()),
                            ty: unit,
                            span,
                        };
                        (then, otherwise, unit)
                    }
                };
                let wild = Pat {
                    kind: PatKind::Wild,
                    ty: scrutinee.ty,
                    span: pattern.span,
                };
                Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: pat,
                                guard: None,
                                guard_refs: Vec::new(),
                                body: then,
                                span,
                            },
                            Arm {
                                pattern: wild,
                                guard: None,
                                guard_refs: Vec::new(),
                                body: else_expr,
                                span,
                            },
                        ],
                    },
                    ty,
                    span,
                }
            }
        }
    }

    pub(super) fn check_assignable(&mut self, place: &Expr) {
        self.check_mutable_place(place, "assigned");
    }

    /// A place written or borrowed exclusively must be reached through a
    /// `var` binding or through an exclusive address. Binding mutability is
    /// a name fact the IR does not carry, so typeck owns this rule; the
    /// address case repeats the type rule for a source-level diagnostic.
    pub(super) fn check_mutable_place(&mut self, place: &Expr, what: &str) {
        let mut cur = place;
        loop {
            match &cur.kind {
                ExprKind::Local(l) => {
                    if !self.locals[l.0 as usize].mutable {
                        let name = self.locals[l.0 as usize].name.clone();
                        let mut d = diag::error(
                            diag::ASSIGN_IMMUTABLE,
                            place.span,
                            format!("`{name}` is not declared with `var` and cannot be {what}"),
                        )
                        .with_reason("assign_immutable")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        let pty = self.normalize(place.ty);
                        if what == "assigned"
                            && matches!(self.types.data(pty), TyData::Ref { mutable: true, .. })
                        {
                            d = d.with_note(format!(
                                "to write through this borrow instead of rebinding `{name}`, use explicit `.*` (e.g. `{name}.* = value;`)"
                            ));
                        }
                        self.diags.push(d);
                    }
                    return;
                }
                ExprKind::Capture(idx) => {
                    if let Some(env) = self.capture_stack.last_mut()
                        && let Some(cap) = env.captures.get_mut(*idx as usize)
                    {
                        if !cap.mutable {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                place.span,
                                format!("captured variable cannot be {what}"),
                            );
                        } else {
                            cap.mutated = true;
                        }
                    }
                    return;
                }
                ExprKind::Field { base, .. }
                | ExprKind::TupleField { base, .. }
                | ExprKind::Index { base, .. } => cur = base,
                ExprKind::Deref(base) => {
                    let bt = self.types.shallow(base.ty);
                    if let TyData::Ref { mutable: false, .. } = self.types.data(bt) {
                        self.error(
                            diag::ASSIGN_IMMUTABLE,
                            place.span,
                            format!("a place behind a shared reference cannot be {what}"),
                        );
                    } else if let TyData::RawPtr { write: false, .. } = self.types.data(bt) {
                        self.error(
                            diag::ASSIGN_IMMUTABLE,
                            place.span,
                            format!(
                                "cannot write through a read-only raw pointer (place cannot be {what})"
                            ),
                        );
                    } else if let ExprKind::Capture(idx) = base.kind
                        && let Some(env) = self.capture_stack.last_mut()
                        && let Some(cap) = env.captures.get_mut(idx as usize)
                    {
                        cap.mutated = true;
                    }
                    return;
                }
                ExprKind::ScopeDeref { .. } => {
                    return;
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
                | ExprKind::SliceBorrow { .. }
                | ExprKind::Len(_)
                | ExprKind::ArrayRepeat(_)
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
                | ExprKind::LabeledBlock(_)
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
                | ExprKind::Trap
                | ExprKind::Return(_)
                | ExprKind::Assign { .. }
                | ExprKind::Swap { .. }
                | ExprKind::Replace { .. } => {
                    if self.types.is_error(cur.ty) {
                        self.report_assign_target_after_error(place.span, cur.span);
                    } else {
                        self.error(
                            diag::ASSIGN_TARGET,
                            place.span,
                            "only a place can be assigned",
                        );
                    }
                    return;
                }
            }
        }
    }

    // ---- patterns ----------------------------------------------------------

    pub(super) fn pattern(&mut self, p: &ast::Pattern, expected: Ty, mutable: bool) -> Pat {
        self.pattern_with_ref(p, expected, mutable, None)
    }

    pub(super) fn pattern_with_ref(
        &mut self,
        p: &ast::Pattern,
        expected: Ty,
        mutable: bool,
        ref_mode: Option<bool>,
    ) -> Pat {
        let span = p.span;
        let kind = match &p.kind {
            ast::PatternKind::Name(n) => {
                if n == "None" {
                    let args = self.fresh_args(AdtRef(0));
                    let t = self.adt_ty(AdtRef(0), &args);
                    self.unify(t, expected, span);
                    PatKind::Adt {
                        adt: AdtRef(0),
                        variant: 0,
                        args,
                        fields: Vec::new(),
                    }
                } else {
                    match ref_mode {
                        Some(is_mut) => {
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: is_mut,
                                pointee: expected,
                            });
                            PatKind::RefBinding {
                                local: self.declare(n, ref_ty, mutable, span),
                                mutable: is_mut,
                            }
                        }
                        None => PatKind::Binding(self.declare(n, expected, mutable, span)),
                    }
                }
            }
            ast::PatternKind::Wildcard => PatKind::Wild,
            ast::PatternKind::Literal(l) => match self.literal(l, span) {
                Some((lit, ty)) => {
                    self.unify(ty, expected, span);
                    PatKind::Lit(lit)
                }
                None => PatKind::Wild,
            },
            ast::PatternKind::Tuple(items) => {
                if items.is_empty() {
                    let unit = self.types.unit();
                    self.unify(unit, expected, span);
                    PatKind::Wild
                } else if items.len() == 1
                    && !matches!(
                        self.types.data(self.types.shallow(expected)),
                        TyData::Tuple(ts) if ts.len() == 1
                    )
                {
                    return self.pattern_with_ref(&items[0], expected, mutable, ref_mode);
                } else {
                    let tys: Vec<Ty> = items
                        .iter()
                        .map(|_| self.types.fresh(VarKind::General))
                        .collect();
                    let t = self.types.intern(TyData::Tuple(tys.clone()));
                    self.unify(t, expected, span);
                    PatKind::Tuple(
                        items
                            .iter()
                            .zip(tys)
                            .map(|(i, t)| self.pattern_with_ref(i, t, mutable, ref_mode))
                            .collect(),
                    )
                }
            }
            ast::PatternKind::Constructor {
                path,
                arguments,
                has_parens,
            } => {
                let et = self.types.shallow(expected);
                let et_norm = self.items.normalize_ty(et, self.types);
                if let TyData::Union { members, .. } = self.types.data(et_norm).clone() {
                    if arguments.len() != 1 {
                        self.error(
                            diag::MATCH_ARITY,
                            span,
                            "anonymous union member pattern requires exactly one payload pattern",
                        );
                        return self.wild(expected, span);
                    }
                    let matched = self.match_union_member_path(path, &members);
                    match matched.as_slice() {
                        [member_ty] => {
                            let inner =
                                self.pattern_with_ref(&arguments[0], *member_ty, mutable, ref_mode);
                            PatKind::UnionArm {
                                member_ty: *member_ty,
                                inner: Box::new(inner),
                            }
                        }
                        [] => {
                            self.error(
                                diag::TYPE_MISMATCH,
                                span,
                                format!(
                                    "`{}` is not a member of the anonymous union",
                                    path.join(".")
                                ),
                            );
                            return self.wild(expected, span);
                        }
                        _ => {
                            self.error(
                                diag::TYPE_MISMATCH,
                                span,
                                format!(
                                    "member pattern `{}` is ambiguous in anonymous union",
                                    path.join(".")
                                ),
                            );
                            return self.wild(expected, span);
                        }
                    }
                } else {
                    let Some((adt, variant)) = self.resolve_variant_path(path, span) else {
                        return self.wild(expected, span);
                    };
                    let decl = &self.items.adt(adt).variants[variant as usize];
                    let shape = decl.shape;
                    let n = decl.fields.len();
                    let missing_zero_tuple_parens =
                        shape == VariantShape::Tuple && n == 0 && !*has_parens;
                    if shape == VariantShape::Record
                        || n != arguments.len()
                        || missing_zero_tuple_parens
                    {
                        let msg = if missing_zero_tuple_parens {
                            "zero-field tuple variant pattern requires explicit `()`"
                        } else {
                            "the pattern does not match the variant's fields"
                        };
                        self.error(diag::MATCH_ARITY, span, msg);
                        return self.wild(expected, span);
                    }
                    let args = self.fresh_args(adt);
                    let t = self.adt_ty(adt, &args);
                    self.unify(t, expected, span);
                    let scope_addrs = if let TyData::Adt { scope_addrs, .. } =
                        self.types.data(self.types.shallow(t))
                    {
                        scope_addrs.clone()
                    } else {
                        Vec::new()
                    };
                    let fields = arguments
                        .iter()
                        .enumerate()
                        .map(|(i, a)| {
                            let ft =
                                self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                            self.pattern_with_ref(a, ft, mutable, ref_mode)
                        })
                        .collect();
                    PatKind::Adt {
                        adt,
                        variant,
                        args,
                        fields,
                    }
                }
            }
            ast::PatternKind::RecordConstructor { path, fields, rest } => {
                let Some((adt, variant)) = self.resolve_variant_path(path, span) else {
                    return self.wild(expected, span);
                };
                let args = self.fresh_args(adt);
                let t = self.adt_ty(adt, &args);
                self.unify(t, expected, span);
                let scope_addrs = if let TyData::Adt { scope_addrs, .. } =
                    self.types.data(self.types.shallow(t))
                {
                    scope_addrs.clone()
                } else {
                    Vec::new()
                };
                let decl = self.items.adt(adt);
                let is_cross_mod = decl.kind != AdtKind::Enum && decl.module != self.current_module;
                let adt_name = decl.name.clone();
                let user_field_count = decl.user_field_count(variant);
                let adt_span = decl.span;
                let decl_fields: Vec<(String, bool, Option<Span>)> = decl.variants
                    [variant as usize]
                    .fields
                    .iter()
                    .map(|f| (f.name.clone(), f.public, f.span))
                    .collect();
                let mut slots: Vec<Option<Pat>> = vec![None; decl_fields.len()];
                let mut first_seen: Vec<Option<Span>> = vec![None; decl_fields.len()];
                for f in fields {
                    let Some(i) = decl_fields[..user_field_count]
                        .iter()
                        .position(|(n, _, _)| *n == f.name)
                    else {
                        let mut d = diag::error(
                            diag::RECORD_UNKNOWN_FIELD,
                            f.span,
                            format!("no field `{}` on `{adt_name}`", f.name),
                        )
                        .with_reason("unknown_struct_field")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        if adt_span != Span::default() {
                            d.relate(
                                zil_base::DiagnosticRole::DefinedHere,
                                Some(adt_span),
                                None,
                                format!("struct `{adt_name}` declared here"),
                            );
                        }
                        if let Some(suggestion) = Self::best_did_you_mean(
                            &f.name,
                            decl_fields[..user_field_count]
                                .iter()
                                .map(|(n, _, _)| n.as_str()),
                        ) {
                            d = d.with_note(format!("did you mean field `{suggestion}`?"));
                        }
                        self.diags.push(d);
                        continue;
                    };
                    if is_cross_mod && !decl_fields[i].1 {
                        let mut d = diag::error(
                            "E-VISIBILITY",
                            f.span,
                            format!("field `{}` on `{adt_name}` is private", f.name),
                        )
                        .with_reason("private_member")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        if let Some(fspan) = decl_fields[i].2 {
                            d.relate(
                                zil_base::DiagnosticRole::DefinedHere,
                                Some(fspan),
                                None,
                                format!("private field `{}` declared here", f.name),
                            );
                        }
                        self.diags.push(d);
                        let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                        slots[i] = Some(self.wild(ft, f.span));
                        continue;
                    }
                    if slots[i].is_some() {
                        let mut d = diag::error(
                            diag::RECORD_DUPLICATE_FIELD,
                            f.span,
                            format!("field `{}` appears more than once", f.name),
                        )
                        .with_reason("duplicate_struct_field")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        if let Some(prev) = first_seen[i] {
                            d.relate(
                                zil_base::DiagnosticRole::DefinedHere,
                                Some(prev),
                                None,
                                format!("field `{}` first bound here", f.name),
                            );
                        }
                        self.diags.push(d);
                        continue;
                    }
                    first_seen[i] = Some(f.span);
                    let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                    slots[i] = Some(self.pattern_with_ref(&f.pattern, ft, mutable, ref_mode));
                }
                let mut out = Vec::new();
                let mut missing_fields: Vec<String> = Vec::new();
                for (i, s) in slots.into_iter().enumerate() {
                    match s {
                        Some(p) => out.push(p),
                        None => {
                            if i >= user_field_count {
                                let ft = self.field_ty_scoped(
                                    adt,
                                    variant,
                                    i as u32,
                                    &args,
                                    &scope_addrs,
                                );
                                out.push(self.wild(ft, span));
                                continue;
                            }
                            if !*rest {
                                if is_cross_mod && !decl_fields[i].1 {
                                    let mut d = diag::error(
                                        "E-VISIBILITY",
                                        span,
                                        format!(
                                            "field `{}` on `{adt_name}` is private",
                                            decl_fields[i].0
                                        ),
                                    )
                                    .with_reason("private_member")
                                    .with_origin(zil_base::DiagnosticOrigin::RootCause);
                                    if let Some(fspan) = decl_fields[i].2 {
                                        d.relate(
                                            zil_base::DiagnosticRole::DefinedHere,
                                            Some(fspan),
                                            None,
                                            format!(
                                                "private field `{}` declared here",
                                                decl_fields[i].0
                                            ),
                                        );
                                    }
                                    self.diags.push(d);
                                } else {
                                    missing_fields.push(decl_fields[i].0.clone());
                                }
                            }
                            let ft =
                                self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                            out.push(self.wild(ft, span));
                        }
                    }
                }
                if !missing_fields.is_empty() {
                    self.report_missing_record_fields(
                        &adt_name,
                        adt_span,
                        span,
                        missing_fields,
                        true,
                    );
                }
                PatKind::Adt {
                    adt,
                    variant,
                    args,
                    fields: out,
                }
            }
            ast::PatternKind::BindRef {
                unique: is_mut,
                pattern: inner,
            } => {
                let et = self.types.shallow(expected);
                if !matches!(
                    &inner.kind,
                    ast::PatternKind::Name(n) if n != "None" && n != "Some"
                ) && !matches!(inner.kind, ast::PatternKind::Wildcard)
                    && let TyData::Ref {
                        mutable: ty_mut,
                        pointee,
                        ..
                    } = self.types.data(et).clone()
                {
                    if *is_mut && !ty_mut {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "cannot match exclusive reference pattern against a shared reference",
                        );
                        PatKind::Wild
                    } else if !*is_mut && ty_mut {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "cannot match shared reference pattern against an exclusive reference",
                        );
                        PatKind::Wild
                    } else {
                        let inner_pat = self.pattern_with_ref(inner, pointee, mutable, ref_mode);
                        PatKind::Deref(Box::new(inner_pat))
                    }
                } else {
                    if ref_mode == Some(false) && *is_mut {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "cannot bind an exclusive reference pattern inside a shared reference pattern",
                        );
                    }
                    return self.pattern_with_ref(inner, expected, mutable, Some(*is_mut));
                }
            }
            ast::PatternKind::BindSome { pattern } => {
                let et = self.types.shallow(expected);
                if let TyData::Adt {
                    adt: AdtRef(0),
                    args,
                    ..
                } = self.types.data(et).clone()
                    && args.len() == 1
                {
                    let inner = self.pattern_with_ref(pattern, args[0], mutable, ref_mode);
                    PatKind::Adt {
                        adt: AdtRef(0),
                        variant: 1,
                        args,
                        fields: vec![inner],
                    }
                } else if matches!(self.types.data(et), TyData::Error) {
                    PatKind::Wild
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "non-null binding pattern requires an optional type",
                    );
                    PatKind::Wild
                }
            }
            ast::PatternKind::Deref {
                mutable: pat_mut,
                pattern: inner,
            } => {
                let et = self.types.shallow(expected);
                if let TyData::Ref {
                    mutable: ty_mut,
                    pointee,
                    ..
                } = self.types.data(et).clone()
                {
                    if *pat_mut && !ty_mut {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "cannot match exclusive reference pattern against a shared reference",
                        );
                        PatKind::Wild
                    } else if !*pat_mut && ty_mut {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "cannot match shared reference pattern against an exclusive reference",
                        );
                        PatKind::Wild
                    } else {
                        let inner_pat = self.pattern_with_ref(inner, pointee, mutable, ref_mode);
                        PatKind::Deref(Box::new(inner_pat))
                    }
                } else if matches!(self.types.data(et), TyData::Error) {
                    PatKind::Wild
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "reference dereference pattern requires a reference type",
                    );
                    PatKind::Wild
                }
            }
            ast::PatternKind::ErrorArm { is_error, pattern } => {
                let et = self.types.shallow(expected);
                if let TyData::ErrorUnion { ok, err } = self.types.data(et).clone() {
                    let arm_ty = if *is_error { err } else { ok };
                    let inner = self.pattern_with_ref(pattern, arm_ty, mutable, ref_mode);
                    PatKind::ErrorArm {
                        ok: !*is_error,
                        inner: Box::new(inner),
                    }
                } else if matches!(self.types.data(et), TyData::Error) {
                    PatKind::Wild
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "`.ok`/`.err` pattern requires an error union type",
                    );
                    PatKind::Wild
                }
            }
        };
        Pat {
            kind,
            ty: expected,
            span,
        }
    }

    fn union_member_matches_path(
        &self,
        ty: Ty,
        target_adt: Option<AdtRef>,
        single: Option<&str>,
    ) -> bool {
        let core = self.types.shallow(ty);
        match self.types.data(core) {
            TyData::Unit => false,
            TyData::Bool => single == Some("bool"),
            TyData::Int(i) => {
                let name = match i {
                    IntTy::I8 => "i8",
                    IntTy::I16 => "i16",
                    IntTy::I32 => "i32",
                    IntTy::I64 => "i64",
                    IntTy::Isize => "isize",
                    IntTy::U8 => "u8",
                    IntTy::U16 => "u16",
                    IntTy::U32 => "u32",
                    IntTy::U64 => "u64",
                    IntTy::Usize => "usize",
                };
                single == Some(name)
            }
            TyData::Float(f) => {
                let name = match f {
                    zil_ir::body::FloatTy::F32 => "f32",
                    zil_ir::body::FloatTy::F64 => "f64",
                };
                single == Some(name)
            }
            TyData::Opaque(o) => match o {
                OpaqueKind::Mutex(_) => single == Some("Mutex"),
                OpaqueKind::MutexGuard(_) => single == Some("MutexGuard"),
                OpaqueKind::AsyncTask { .. } => single == Some("Task"),
                OpaqueKind::AsyncTaskGroup => single == Some("TaskGroup"),
                OpaqueKind::ForeignHandle => single == Some("ForeignHandle"),
                OpaqueKind::Pool(_) => single == Some("Pool"),
                OpaqueKind::Vec(_) => single == Some("Vec"),
                OpaqueKind::VecIntoIter(_) => single == Some("VecIntoIter"),
                OpaqueKind::PoolKey(_) => single == Some("Key"),
                OpaqueKind::Cell(_) => single == Some("Cell"),
                OpaqueKind::ScopeArena(_)
                | OpaqueKind::AsyncTaskScope(_)
                | OpaqueKind::AsyncTaskReservation { .. }
                | OpaqueKind::CVoid
                | OpaqueKind::ForeignCallback { .. }
                | OpaqueKind::SyncCell(_) => false,
            },
            TyData::Adt { adt, .. } => target_adt == Some(*adt),
            TyData::Never
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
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
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_)
            | TyData::Error => false,
        }
    }

    pub(super) fn match_union_member_path(&self, path: &[String], members: &[Ty]) -> Vec<Ty> {
        let target_adt = match self.items.lookup_item(self.current_module, path) {
            Some(ItemRef::Adt(adt)) => Some(adt),
            _ => None,
        };
        let single = if path.len() == 1 {
            Some(path[0].as_str())
        } else {
            None
        };
        let mut matched = Vec::new();
        for &m in members {
            if self.union_member_matches_path(m, target_adt, single) {
                matched.push(m);
            }
        }
        if !matched.is_empty() {
            return matched;
        }
        for &m in members {
            let core = self.types.shallow(m);
            if let TyData::ScopePtr { pointee, .. } | TyData::Ref { pointee, .. } =
                self.types.data(core)
                && self.union_member_matches_path(*pointee, target_adt, single)
            {
                matched.push(m);
            }
        }
        matched
    }

    pub(super) fn wild(&mut self, ty: Ty, span: Span) -> Pat {
        Pat {
            kind: PatKind::Wild,
            ty,
            span,
        }
    }

    pub(super) fn irrefutable(&self, p: &Pat) -> bool {
        match &p.kind {
            PatKind::Wild | PatKind::Binding(_) | PatKind::RefBinding { .. } => true,
            PatKind::Deref(inner) => self.irrefutable(inner),
            PatKind::Lit(_) | PatKind::ErrorArm { .. } | PatKind::UnionArm { .. } => false,
            PatKind::Tuple(items) => items.iter().all(|i| self.irrefutable(i)),
            PatKind::Adt { adt, fields, .. } => {
                self.items.adt(*adt).variants.len() == 1
                    && fields.iter().all(|f| self.irrefutable(f))
            }
        }
    }

    // ---- expressions -------------------------------------------------------

    pub(super) fn literal(&mut self, l: &ast::Literal, span: Span) -> Option<(Lit, Ty)> {
        match l {
            ast::Literal::Integer(text) => {
                let Some((v, suffix)) = literal::parse_int(text) else {
                    self.error(diag::LITERAL_RANGE, span, "malformed integer literal");
                    return None;
                };
                let Ok(v) = i128::try_from(v) else {
                    self.error(diag::LITERAL_RANGE, span, "integer literal out of range");
                    return None;
                };
                let ty = match suffix {
                    Some(t) => self.types.int(t),
                    None => self.types.fresh(VarKind::Int),
                };
                Some((Lit::Int(v), ty))
            }
            ast::Literal::Float(text) => {
                let Some((v, suffix)) = literal::parse_float(text) else {
                    self.error(diag::FLOAT_LITERAL, span, "malformed float literal");
                    return None;
                };
                let ty = match suffix {
                    Some(t) => self.types.intern(TyData::Float(t)),
                    None => self.types.fresh(VarKind::Float),
                };
                Some((Lit::Float(v), ty))
            }
            ast::Literal::Bool(b) => {
                let ty = self.types.bool();
                Some((Lit::Bool(*b), ty))
            }
            ast::Literal::String(_) => {
                self.unsupported("string literals", span);
                None
            }
            ast::Literal::Char(raw) => {
                let Some(v) = literal::parse_char(raw) else {
                    self.error("E-CHAR-LITERAL", span, "malformed character literal");
                    return None;
                };
                let ty = self.types.int(IntTy::U32);
                Some((Lit::Int(v as i128), ty))
            }
            ast::Literal::ByteChar(raw) => {
                let Some(v) = literal::parse_byte_char(raw) else {
                    self.error("E-CHAR-LITERAL", span, "malformed byte character literal");
                    return None;
                };
                let ty = self.types.int(IntTy::U8);
                Some((Lit::Int(v as i128), ty))
            }
        }
    }

    pub(super) fn parse_string_bytes(raw: &str) -> Vec<u8> {
        let inner = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw);
        let mut out = Vec::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push(b'\n'),
                    Some('r') => out.push(b'\r'),
                    Some('t') => out.push(b'\t'),
                    Some('\\') => out.push(b'\\'),
                    Some('"') => out.push(b'"'),
                    Some('0') => out.push(0),
                    Some(other) => {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
                    }
                    None => out.push(b'\\'),
                }
            } else {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        out
    }
}
