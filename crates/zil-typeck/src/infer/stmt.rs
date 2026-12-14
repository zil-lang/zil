use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn block(&mut self, b: &ast::Block) -> Expr {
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
        self.scopes.pop();
        let ty = if diverges {
            self.types.never()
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
        let never = self.types.never();
        let unit = self.types.unit();
        let e = |kind, ty| Some(Stmt::Expr(Expr { kind, ty, span }));
        match &s.kind {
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
                        let tt = self.types.shallow(t);
                        let it = self.types.shallow(init.ty);
                        if let (TyData::Desc(want), TyData::Managed(got)) =
                            (self.types.data(tt).clone(), self.types.data(it).clone())
                        {
                            self.unify(got, want, value.span);
                            if is_place(&init.kind) {
                                let vspan = init.span;
                                init = Expr {
                                    kind: ExprKind::Describe(Box::new(init)),
                                    ty: t,
                                    span: vspan,
                                };
                                (init, t)
                            } else {
                                let ty = init.ty;
                                (init, ty)
                            }
                        } else {
                            init = self.coerce_value(init, t, value.span);
                            (init, t)
                        }
                    }
                    None => {
                        let mut init = self.infer(value);
                        let it = self.types.shallow(init.ty);
                        if is_place(&init.kind)
                            && let TyData::Managed(inner) = self.types.data(it).clone()
                        {
                            let desc_ty = self.types.intern(TyData::Desc(inner));
                            let vspan = init.span;
                            init = Expr {
                                kind: ExprKind::Describe(Box::new(init)),
                                ty: desc_ty,
                                span: vspan,
                            };
                            (init, desc_ty)
                        } else {
                            let ty = init.ty;
                            (init, ty)
                        }
                    }
                };
                let inferred_scope = scope_override.or_else(|| self.infer_expr_scope(&init));
                let pattern = self.pattern(pattern, declared, *mutable);
                if let Some(rs) = inferred_scope {
                    self.record_pat_scope(&pattern, rs);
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
            ast::StmtKind::Return(value) => {
                if self.in_select_candidate {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a `select` candidate expression (`zil_async.md §7.2`)",
                    );
                    return None;
                }
                if !self.meta_yield_stack.is_empty() {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` inside a `#{ ... }` compile-time block; use `yield` instead",
                    );
                    return None;
                }
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a `defer` block",
                    );
                    return None;
                }
                let result = self.ret_ty;
                let saved_ov = self.override_target_scope;
                if let Some(r_idx) = self.decl.result_scope_param {
                    self.override_target_scope = Some(ResolvedScope {
                        target: ScopeTarget::ParamArena(r_idx),
                        region: Some(r_idx),
                        addr: ScopeAddrSpec::Param(r_idx),
                    });
                }
                let value = match value {
                    Some(v) => {
                        let inferred = self.infer_expected(v, result);
                        let v = self.coerce_value(inferred, result, span);
                        Some(Box::new(v))
                    }
                    None => {
                        if self.types.unify(result, unit).is_err() {
                            self.error(diag::TYPE_MISMATCH, span, "a value must be returned");
                        }
                        None
                    }
                };
                self.override_target_scope = saved_ov;
                e(ExprKind::Return(value), never)
            }
            ast::StmtKind::Break | ast::StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "`break`/`continue` outside a loop",
                    );
                }
                let kind = if matches!(s.kind, ast::StmtKind::Break) {
                    ExprKind::Break
                } else {
                    ExprKind::Continue
                };
                e(kind, never)
            }
            ast::StmtKind::If {
                condition,
                then_body,
                else_body,
            } => Some(Stmt::Expr(self.if_stmt(
                condition,
                then_body,
                else_body.as_ref(),
                span,
            ))),
            ast::StmtKind::While {
                label,
                condition,
                body,
            } => {
                if label.is_some() {
                    self.unsupported("labeled while loops", span);
                }
                self.loop_depth += 1;
                let (loop_expr, arena_init) = match condition {
                    ast::Condition::Expression(c) => {
                        let cond = self.infer(c);
                        let b = self.types.bool();
                        self.coerce(&cond, b, c.span);
                        self.push_iter_scope();
                        let body = self.block(body);
                        let (body, arena_init) = self.finish_iter_body(body);
                        let (out, ty) = if matches!(cond.kind, ExprKind::Lit(Lit::Bool(true))) {
                            let ty = if contains_break(&body) { unit } else { never };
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
                            kind: ExprKind::Break,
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
                self.loop_depth -= 1;
                let final_expr = if let Some((aid, addr)) = arena_init {
                    self.wrap_with_arena_init(aid, addr, loop_expr)
                } else {
                    loop_expr
                };
                Some(Stmt::Expr(final_expr))
            }
            ast::StmtKind::Loop { label, body } => {
                if label.is_some() {
                    self.unsupported("labeled loops", span);
                }
                self.loop_depth += 1;
                self.push_iter_scope();
                let body = self.block(body);
                let (body, arena_init) = self.finish_iter_body(body);
                self.loop_depth -= 1;
                // A loop without `break` never finishes.
                let ty = if contains_break(&body) { unit } else { never };
                let loop_expr = Expr {
                    kind: ExprKind::Loop(Box::new(body)),
                    ty,
                    span,
                };
                let final_expr = if let Some((aid, addr)) = arena_init {
                    self.wrap_with_arena_init(aid, addr, loop_expr)
                } else {
                    loop_expr
                };
                Some(Stmt::Expr(final_expr))
            }
            ast::StmtKind::Match { value, arms } => {
                let scrutinee = self.infer(value);
                let scrut_scope = self.infer_expr_scope(&scrutinee);
                let mut out = Vec::new();
                let mut all_never = !arms.is_empty();
                for arm in arms {
                    self.scopes.push(Vec::new());
                    let pattern = self.pattern(&arm.pattern, scrutinee.ty, false);
                    if let Some(rs) = scrut_scope {
                        self.record_pat_scope(&pattern, rs);
                    }
                    let mut guard_refs = Vec::new();
                    let guard = arm.guard.as_ref().map(|g| {
                        let mut ref_mut_locals = std::collections::HashSet::new();
                        collect_ref_mut_bindings(&pattern, &mut ref_mut_locals);
                        let arm_entries = self.scopes.last().cloned().unwrap_or_default();
                        self.scopes.push(Vec::new());
                        for (name, arm_local) in arm_entries {
                            let info = self.locals[arm_local.0 as usize].clone();
                            let ty = self.types.shallow(info.ty);
                            if ref_mut_locals.contains(&arm_local) {
                                if let TyData::Ref { pointee, .. } = *self.types.data(ty) {
                                    let guard_ref_ty = self.types.intern(TyData::Ref {
                                        region: None,
                                        mutable: false,
                                        pointee,
                                    });
                                    let guard_local =
                                        self.declare(&name, guard_ref_ty, false, info.span);
                                    guard_refs.push((arm_local, guard_local));
                                }
                            } else if !self.items.is_copy_in_env(
                                ty,
                                &self.decl.generics,
                                self.types,
                            ) {
                                let guard_ref_ty = self.types.intern(TyData::Ref {
                                    region: None,
                                    mutable: false,
                                    pointee: ty,
                                });
                                let guard_local =
                                    self.declare(&name, guard_ref_ty, false, info.span);
                                guard_refs.push((arm_local, guard_local));
                            }
                        }
                        let bool_ty = self.types.bool();
                        let ge = self.infer_expected(g, bool_ty);
                        let ge = self.coerce_value(ge, bool_ty, g.span);
                        self.scopes.pop();
                        Box::new(ge)
                    });
                    let body = match &arm.body {
                        ast::ArrowBody::Block(b) => self.block(b),
                        ast::ArrowBody::Expression(x) => self.infer(x),
                    };
                    self.scopes.pop();
                    all_never &= self.types.is_never(body.ty);
                    out.push(Arm {
                        pattern,
                        guard,
                        guard_refs,
                        body,
                        span: arm.span,
                    });
                }
                let ty = if all_never { never } else { unit };
                e(
                    ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: out,
                    },
                    ty,
                )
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
                self.check_assignable(&place);
                let rhs = if bin.is_none() {
                    let v = self.infer_expected(value, place.ty);
                    self.coerce_value(v, place.ty, value.span)
                } else {
                    let v = self.infer(value);
                    self.coerce(&v, place.ty, value.span);
                    v
                };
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
                let place = self.infer(target);
                self.check_assignable(&place);
                let v = self.infer(value);
                self.coerce(&v, place.ty, value.span);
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
            ast::StmtKind::Expression(x) => Some(Stmt::Expr(self.infer(x))),
            ast::StmtKind::Yield(val_expr) => {
                if self.meta_yield_stack.is_empty() {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "`yield` is only allowed inside a `#{ ... }` compile-time block",
                    );
                    return None;
                }
                let expected = self.meta_yield_stack.last().and_then(|s| s.yield_ty);
                let val = if let Some(exp) = expected {
                    let inferred = self.infer_expected(val_expr, exp);
                    self.coerce_value(inferred, exp, val_expr.span)
                } else {
                    self.infer(val_expr)
                };
                if let Some(state) = self.meta_yield_stack.last_mut() {
                    if state.yield_ty.is_none() {
                        state.yield_ty = Some(val.ty);
                    }
                    state.has_yield = true;
                }
                e(ExprKind::Return(Some(Box::new(val))), never)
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
                let saved_loop = self.loop_depth;
                self.loop_depth = 0;
                self.defer_depth += 1;
                let expr = if block.statements.len() == 1
                    && let ast::StmtKind::Expression(act) = &block.statements[0].kind
                    && let ast::ExprKind::Closure {
                        params,
                        body: ast::ArrowBody::Block(inner),
                        ..
                    } = &act.kind
                    && params.is_empty()
                {
                    self.block(inner)
                } else {
                    self.block(block)
                };
                self.defer_depth -= 1;
                self.loop_depth = saved_loop;
                Some(Stmt::Defer(expr))
            }
            ast::StmtKind::For {
                label,
                pattern,
                iterable,
                body,
            } => {
                if label.is_some() {
                    self.unsupported("labeled for loops", span);
                }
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
                                    kind: ExprKind::Break,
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

                    self.loop_depth += 1;
                    self.push_iter_scope();
                    let body_expr = self.block(body);
                    let (body_expr, arena_init) = self.finish_iter_body(body_expr);
                    self.loop_depth -= 1;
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
                    let outer_block = Expr {
                        kind: ExprKind::Block(outer_stmts),
                        ty: unit,
                        span,
                    };
                    Some(Stmt::Expr(outer_block))
                } else {
                    self.infer_collection_for(pattern, iterable, body, span)
                }
            }
            ast::StmtKind::Unsafe(b) => {
                self.in_unsafe += 1;
                let expr = self.block(b);
                self.in_unsafe -= 1;
                let ty = expr.ty;
                Some(Stmt::Expr(Expr {
                    kind: ExprKind::UnsafeBlock(Box::new(expr)),
                    ty,
                    span,
                }))
            }
            ast::StmtKind::Meta(_) => {
                self.unsupported("meta statements", span);
                None
            }
        }
    }

    pub(super) fn if_stmt(
        &mut self,
        condition: &ast::Condition,
        then_body: &ast::Block,
        else_body: Option<&ast::ElseBranch>,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        let otherwise = else_body.map(|b| match b {
            ast::ElseBranch::Block(b) => self.block(b),
            ast::ElseBranch::If(s) => match self.stmt(s) {
                Some(Stmt::Expr(e)) => e,
                Some(Stmt::Let { .. } | Stmt::Defer(_)) | None => self.err_expr(s.span),
            },
        });
        match condition {
            ast::Condition::Expression(c) => {
                let cond = self.infer(c);
                let b = self.types.bool();
                self.coerce(&cond, b, c.span);
                let then = self.block(then_body);
                let ty = match &otherwise {
                    Some(o) if self.types.is_never(then.ty) && self.types.is_never(o.ty) => {
                        self.types.never()
                    }
                    Some(_) | None => unit,
                };
                Expr {
                    kind: ExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(then),
                        otherwise: otherwise.map(Box::new),
                    },
                    ty,
                    span,
                }
            }
            ast::Condition::Let { pattern, value } => {
                let scrutinee = self.infer(value);
                self.scopes.push(Vec::new());
                let pat = self.pattern(pattern, scrutinee.ty, false);
                let then = self.block(then_body);
                self.scopes.pop();
                let else_expr = match otherwise {
                    Some(o) => o,
                    None => Expr {
                        kind: ExprKind::Block(Vec::new()),
                        ty: unit,
                        span,
                    },
                };
                let ty = if self.types.is_never(then.ty) && self.types.is_never(else_expr.ty) {
                    self.types.never()
                } else {
                    unit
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
                        self.error(
                            diag::ASSIGN_IMMUTABLE,
                            place.span,
                            format!("`{name}` is not declared with `var` and cannot be {what}"),
                        );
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
                | ExprKind::SliceBorrow { .. }
                | ExprKind::Len(_)
                | ExprKind::Give(_)
                | ExprKind::Describe(_)
                | ExprKind::ManagedCreate { .. }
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
                | ExprKind::TaskScopeNew
                | ExprKind::Go { .. }
                | ExprKind::TaskWait(_)
                | ExprKind::TaskCancel(_)
                | ExprKind::Select { .. }
                | ExprKind::Loop(_)
                | ExprKind::While { .. }
                | ExprKind::Break
                | ExprKind::Continue
                | ExprKind::Trap
                | ExprKind::Return(_)
                | ExprKind::Assign { .. }
                | ExprKind::Swap { .. }
                | ExprKind::Replace { .. } => {
                    self.error(
                        diag::ASSIGN_TARGET,
                        place.span,
                        "only a place can be assigned",
                    );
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
            ast::PatternKind::Name(n) => match ref_mode {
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
            },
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
            ast::PatternKind::Constructor { path, arguments } => {
                let et = self.types.shallow(expected);
                let et_norm = self.items.normalize_ty(et, self.types);
                if let TyData::Union(members) = self.types.data(et_norm).clone() {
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
                    if shape == VariantShape::Record || n != arguments.len() {
                        self.error(
                            diag::MATCH_ARITY,
                            span,
                            "the pattern does not match the variant's fields",
                        );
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
                let is_cross_mod = decl.kind != AdtKind::Enum && decl.module != self.decl.module;
                let adt_name = decl.name.clone();
                let user_field_count = decl.user_field_count(variant);
                let decl_fields: Vec<(String, bool)> = decl.variants[variant as usize]
                    .fields
                    .iter()
                    .map(|f| (f.name.clone(), f.public))
                    .collect();
                let mut slots: Vec<Option<Pat>> = vec![None; decl_fields.len()];
                for f in fields {
                    let Some(i) = decl_fields[..user_field_count]
                        .iter()
                        .position(|(n, _)| *n == f.name)
                    else {
                        self.error(
                            diag::RECORD_UNKNOWN_FIELD,
                            f.span,
                            format!("no field `{}`", f.name),
                        );
                        continue;
                    };
                    if is_cross_mod && !decl_fields[i].1 {
                        self.error(
                            "E-VISIBILITY",
                            f.span,
                            format!("field `{}` on `{adt_name}` is private", f.name),
                        );
                        let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                        slots[i] = Some(self.wild(ft, f.span));
                        continue;
                    }
                    if slots[i].is_some() {
                        self.error(
                            diag::RECORD_DUPLICATE_FIELD,
                            f.span,
                            format!("field `{}` appears more than once", f.name),
                        );
                        continue;
                    }
                    let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                    slots[i] = Some(self.pattern_with_ref(&f.pattern, ft, mutable, ref_mode));
                }
                let mut out = Vec::new();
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
                                    self.error(
                                        "E-VISIBILITY",
                                        span,
                                        format!(
                                            "field `{}` on `{adt_name}` is private",
                                            decl_fields[i].0
                                        ),
                                    );
                                } else {
                                    self.error(
                                        diag::RECORD_MISSING_FIELD,
                                        span,
                                        format!(
                                            "field `{}` is missing from the pattern",
                                            decl_fields[i].0
                                        ),
                                    );
                                }
                            }
                            let ft =
                                self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                            out.push(self.wild(ft, span));
                        }
                    }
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
                    inner.kind,
                    ast::PatternKind::Name(_) | ast::PatternKind::Wildcard
                ) && let TyData::Ref {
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
            let m_shallow = self.types.shallow(m);
            let core =
                if let TyData::Managed(inner) | TyData::Desc(inner) = self.types.data(m_shallow) {
                    self.types.shallow(*inner)
                } else {
                    m_shallow
                };
            let is_match = match self.types.data(core) {
                TyData::Unit => single == Some("void"),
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
                    OpaqueKind::ByteBuffer => single == Some("ByteBuffer"),
                    OpaqueKind::OwnedStore(_) => matches!(single, Some("Store" | "Vec")),
                    OpaqueKind::Mutex(_) => single == Some("Mutex"),
                    OpaqueKind::MutexGuard(_) => single == Some("MutexGuard"),
                    OpaqueKind::Task { .. } | OpaqueKind::AsyncTask { .. } => {
                        single == Some("Task")
                    }
                    OpaqueKind::Registration(_) => single == Some("Registration"),
                    OpaqueKind::AsyncRegistration(_) => single == Some("AsyncRegistration"),
                    OpaqueKind::ForeignHandle => single == Some("ForeignHandle"),
                    OpaqueKind::Pool(_) => single == Some("Pool"),
                    OpaqueKind::Vec(_) => single == Some("Vec"),
                    OpaqueKind::PoolKey(_) => single == Some("Key"),
                    OpaqueKind::Cell(_) => single == Some("Cell"),
                    OpaqueKind::ScopeArena(_)
                    | OpaqueKind::AsyncTaskScope(_)
                    | OpaqueKind::CVoid
                    | OpaqueKind::ForeignCallback { .. }
                    | OpaqueKind::SyncCell(_) => false,
                },
                TyData::Adt { adt, .. } => target_adt == Some(*adt),
                TyData::Never
                | TyData::Tuple(_)
                | TyData::Union(_)
                | TyData::Array { .. }
                | TyData::Slice(_)
                | TyData::Ref { .. }
                | TyData::RawPtr { .. }
                | TyData::ScopePtr { .. }
                | TyData::Managed(_)
                | TyData::Desc(_)
                | TyData::ErrorUnion { .. }
                | TyData::FnPtr { .. }
                | TyData::Closure { .. }
                | TyData::ImplCallable { .. }
                | TyData::Dyn { .. }
                | TyData::OwnedDyn { .. }
                | TyData::Param(_)
                | TyData::SelfParam
                | TyData::Assoc { .. }
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => false,
            };
            if is_match {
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
