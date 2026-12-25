//! Built-in combinators for `Option<T>` (`T?`) and `ErrorUnion` (`T!E`).
//!
//! Covers:
//! - `Option<T>`: `map`, `and_then`, `or_else`, `ok_or_else`, `as_ref`, `as_mut`,
//!   `filter`, `flatten`, `transpose` (alongside existing `is_some`, `is_none`,
//!   `unwrap`, `expect`, `unwrap_or`, `ok_or`).
//! - `T!E`: `map`, `and_then`, `map_err`, `or_else`, `as_ref`, `as_mut`,
//!   `ok`, `err`, `flatten`, `transpose` (alongside existing `is_ok`, `is_err`,
//!   `unwrap`, `expect`, `unwrap_or`).

use super::expr::PipeLocalUse;
use super::*;

struct CombinatorCb {
    stmt: Stmt,
    local: LocalId,
    ty: Ty,
    consumed: bool,
}

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn is_option_or_error_combinator(name: &str) -> bool {
        matches!(
            name,
            "map"
                | "and_then"
                | "map_err"
                | "or_else"
                | "ok_or_else"
                | "as_ref"
                | "as_mut"
                | "filter"
                | "ok"
                | "err"
                | "flatten"
                | "transpose"
        )
    }

    pub(super) fn try_option_or_error_combinator(
        &mut self,
        receiver: &Expr,
        mname: &str,
        arguments: &[ast::Argument],
        expected: Option<Ty>,
        span: Span,
    ) -> Option<Expr> {
        if !Self::is_option_or_error_combinator(mname) {
            return None;
        }
        // Inspect the peeled receiver type BEFORE deciding whether to auto-deref, so
        // `as_ref` / `as_mut` preserve real-storage provenance and reject `as_mut` on
        // shared references (`^`) or immutable bindings.
        let (peeled_base, peeled_ty, had_ref, all_mut) = self.peel_for_combinator(receiver.clone());
        let bt = self.types.shallow(peeled_ty);
        let bt_data = self.types.data(bt).clone();
        if let TyData::Adt {
            adt: AdtRef(0),
            ref args,
            ..
        } = bt_data
            && args.len() == 1
        {
            let ok_ty = args[0];
            return self.lower_option_combinator(
                peeled_base,
                bt,
                ok_ty,
                had_ref,
                all_mut,
                mname,
                arguments,
                expected,
                span,
            );
        }
        if let TyData::ErrorUnion {
            ok: ok_ty,
            err: err_ty,
        } = bt_data
        {
            return self.lower_error_union_combinator(
                peeled_base,
                bt,
                ok_ty,
                err_ty,
                had_ref,
                all_mut,
                mname,
                arguments,
                expected,
                span,
            );
        }
        None
    }

    fn peel_for_combinator(&mut self, mut cur: Expr) -> (Expr, Ty, bool, bool) {
        let mut had_ref = false;
        let mut all_mut = true;
        loop {
            let ty = self.types.shallow(cur.ty);
            match *self.types.data(ty) {
                TyData::Ref {
                    mutable, pointee, ..
                } => {
                    had_ref = true;
                    if !mutable {
                        all_mut = false;
                    }
                    let s = cur.span;
                    cur = Expr {
                        kind: ExprKind::Deref(Box::new(cur)),
                        ty: pointee,
                        span: s,
                    };
                }
                TyData::ScopePtr {
                    scope,
                    addr,
                    pointee,
                } => {
                    had_ref = true;
                    let arena = self.resolve_scope_deref_arena(&cur, scope, addr);
                    let s = cur.span;
                    cur = Expr {
                        kind: ExprKind::ScopeDeref {
                            ptr: Box::new(cur),
                            arena,
                            addr,
                        },
                        ty: pointee,
                        span: s,
                    };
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
                | TyData::RawPtr { .. }
                | TyData::Opaque(_)
                | TyData::ErrorUnion { .. }
                | TyData::FnPtr { .. }
                | TyData::Closure { .. }
                | TyData::ImplCallable { .. }
                | TyData::Dyn { .. }
                | TyData::DynCallable { .. }
                | TyData::BoxDyn { .. }
                | TyData::Param(_)
                | TyData::SelfParam
                | TyData::Assoc { .. }
                | TyData::OpaqueReturn { .. }
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => return (cur, ty, had_ref, all_mut),
            }
        }
    }

    fn make_option_ty(&mut self, elem: Ty) -> Ty {
        self.adt_ty(AdtRef(0), &[elem])
    }

    fn format_ty(&self, ty: Ty) -> String {
        crate::build::format_canonical_ty_label(self.types, self.items, ty)
    }

    fn make_some_expr(&mut self, inner: Expr, elem: Ty, span: Span) -> Expr {
        let opt_ty = self.make_option_ty(elem);
        Expr {
            kind: ExprKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                args: vec![elem],
                fields: vec![inner],
                eval_order: Vec::new(),
            },
            ty: opt_ty,
            span,
        }
    }

    fn make_none_expr(&mut self, elem: Ty, span: Span) -> Expr {
        let opt_ty = self.make_option_ty(elem);
        Expr {
            kind: ExprKind::Adt {
                adt: AdtRef(0),
                variant: 0,
                args: vec![elem],
                fields: Vec::new(),
                eval_order: Vec::new(),
            },
            ty: opt_ty,
            span,
        }
    }

    fn unwrap_paren_closure(expr: &ast::Expr) -> Option<&ast::Expr> {
        let mut cur = expr;
        loop {
            if let ast::ExprKind::Group(inner) = &cur.kind {
                cur = inner;
            } else if matches!(cur.kind, ast::ExprKind::Closure { .. }) {
                return Some(cur);
            } else {
                return None;
            }
        }
    }

    fn is_item_or_type_callable(&self, expr: &ast::Expr) -> bool {
        if let ast::ExprKind::Group(inner) = &expr.kind {
            self.is_item_or_type_callable(inner)
        } else if let ast::ExprKind::Name(n) = &expr.kind {
            self.lookup_local(n).is_none()
        } else if let ast::ExprKind::TypeApply { callee, .. } = &expr.kind {
            self.is_item_or_type_callable(callee)
        } else if let ast::ExprKind::Member { object, .. } = &expr.kind {
            self.is_item_or_type_callable(object)
        } else {
            false
        }
    }

    /// Lower a single-use combinator callback invocation.
    ///
    /// Returns `(pre_cb, call_expr)`:
    /// - `pre_cb` (when `Some`) binds the evaluated callback value before the `match`
    ///   so argument evaluation order and drop timing are deterministic even when the
    ///   matching arm is not taken; if `call_expr` consumes `cb_local` (`Fn` / `FnOnce`),
    ///   `wrap_combinator_block` moves and drops `cb_local` in untaken arms so both arms
    ///   leave `cb_local` definitely uninitialized at the match join.
    /// - `call_expr` executes lazily inside the matching arm and supports `Fn`, `Fn~`,
    ///   `Fn^`, function pointers, generic functions, and constructors (`Some`, `i64`, etc.).
    fn lower_combinator_call(
        &mut self,
        cb_arg: &ast::Expr,
        arg_locals: &[(LocalId, Ty, Span)],
        expected_ret: Option<Ty>,
        span: Span,
    ) -> (Option<CombinatorCb>, Expr) {
        let mut synth_keys: Vec<(String, Option<LocalId>)> = Vec::with_capacity(arg_locals.len());
        let mut synth_args: Vec<ast::Argument> = Vec::with_capacity(arg_locals.len());
        let mut arg_tys: Vec<Ty> = Vec::with_capacity(arg_locals.len());
        for &(local, ty, aspan) in arg_locals {
            let key = format!("\0comb_arg_{}", local.0);
            let prev = self.hidden_pipe_locals.insert(key.clone(), local);
            synth_keys.push((key.clone(), prev));
            arg_tys.push(ty);
            synth_args.push(ast::Argument {
                spread: false,
                ghost: false,
                value: ast::Expr {
                    kind: ast::ExprKind::Name(key),
                    span: aspan,
                    semantic: Default::default(),
                },
                span: aspan,
            });
        }

        let ret_hint = expected_ret.unwrap_or_else(|| self.types.fresh(VarKind::General));
        let fn_hint = self.types.intern(TyData::FnPtr {
            params: arg_tys,
            result: ret_hint,
            requires_trust: false,
            sync_only: false,
        });

        let (pre_stmt, call_expr) = if Self::unwrap_paren_closure(cb_arg).is_some() {
            let cb_expr = self.infer_expected(cb_arg, fn_hint);
            let cb_ty = cb_expr.ty;
            let cb_local = self.declare_hidden("__comb_cb", cb_ty, true, cb_arg.span);
            let cb_key = format!("\0comb_cb_{}", cb_local.0);
            let prev_cb = self.hidden_pipe_locals.insert(cb_key.clone(), cb_local);
            let synth_cb = ast::Expr {
                kind: ast::ExprKind::Name(cb_key.clone()),
                span: cb_arg.span,
                semantic: cb_arg.semantic,
            };
            let call = self.call_with_expected(&synth_cb, &synth_args, expected_ret, span);
            if let Some(old) = prev_cb {
                self.hidden_pipe_locals.insert(cb_key, old);
            } else {
                self.hidden_pipe_locals.remove(&cb_key);
            }
            let consumed = Self::is_fn_once_call_of(&call, cb_local);
            (
                Some(CombinatorCb {
                    stmt: Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(cb_local),
                            ty: cb_ty,
                            span: cb_arg.span,
                        },
                        init: cb_expr,
                    },
                    local: cb_local,
                    ty: cb_ty,
                    consumed,
                }),
                call,
            )
        } else if self.is_item_or_type_callable(cb_arg) {
            let call = self.call_with_expected(cb_arg, &synth_args, expected_ret, span);
            (None, call)
        } else if let ast::ExprKind::Name(n) = &cb_arg.kind
            && let Some(loc) = self.lookup_local(n)
        {
            let loc_ty = self.types.shallow(self.locals[loc.0 as usize].ty);
            let is_direct_fn_once = matches!(
                self.callable_view(loc_ty),
                Some((ClosureKind::FnOnce, _, _, _))
            ) && !matches!(
                self.types.data(loc_ty),
                TyData::Ref { .. } | TyData::ScopePtr { .. }
            );
            if is_direct_fn_once {
                let cb_expr = Expr {
                    kind: ExprKind::Local(loc),
                    ty: loc_ty,
                    span: cb_arg.span,
                };
                let cb_local = self.declare_hidden("__comb_cb", loc_ty, true, cb_arg.span);
                let cb_key = format!("\0comb_cb_{}", cb_local.0);
                let prev_cb = self.hidden_pipe_locals.insert(cb_key.clone(), cb_local);
                let synth_cb = ast::Expr {
                    kind: ast::ExprKind::Name(cb_key.clone()),
                    span: cb_arg.span,
                    semantic: cb_arg.semantic,
                };
                let call = self.call_with_expected(&synth_cb, &synth_args, expected_ret, span);
                if let Some(old) = prev_cb {
                    self.hidden_pipe_locals.insert(cb_key, old);
                } else {
                    self.hidden_pipe_locals.remove(&cb_key);
                }
                let consumed = Self::is_fn_once_call_of(&call, cb_local);
                (
                    Some(CombinatorCb {
                        stmt: Stmt::Let {
                            pattern: Pat {
                                kind: PatKind::Binding(cb_local),
                                ty: loc_ty,
                                span: cb_arg.span,
                            },
                            init: cb_expr,
                        },
                        local: cb_local,
                        ty: loc_ty,
                        consumed,
                    }),
                    call,
                )
            } else {
                let call = self.call_with_expected(cb_arg, &synth_args, expected_ret, span);
                (None, call)
            }
        } else {
            let cb_expr = self.infer_expected(cb_arg, fn_hint);
            let cb_ty = cb_expr.ty;
            let cb_local = self.declare_hidden("__comb_cb", cb_ty, true, cb_arg.span);
            let cb_key = format!("\0comb_cb_{}", cb_local.0);
            let prev_cb = self.hidden_pipe_locals.insert(cb_key.clone(), cb_local);
            let synth_cb = ast::Expr {
                kind: ast::ExprKind::Name(cb_key.clone()),
                span: cb_arg.span,
                semantic: cb_arg.semantic,
            };
            let call = self.call_with_expected(&synth_cb, &synth_args, expected_ret, span);
            if let Some(old) = prev_cb {
                self.hidden_pipe_locals.insert(cb_key, old);
            } else {
                self.hidden_pipe_locals.remove(&cb_key);
            }
            let consumed = Self::is_fn_once_call_of(&call, cb_local);
            (
                Some(CombinatorCb {
                    stmt: Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(cb_local),
                            ty: cb_ty,
                            span: cb_arg.span,
                        },
                        init: cb_expr,
                    },
                    local: cb_local,
                    ty: cb_ty,
                    consumed,
                }),
                call,
            )
        };

        for (key, prev) in synth_keys.into_iter().rev() {
            if let Some(old) = prev {
                self.hidden_pipe_locals.insert(key, old);
            } else {
                self.hidden_pipe_locals.remove(&key);
            }
        }

        (pre_stmt, call_expr)
    }

    fn is_fn_once_call_of(call: &Expr, cb_local: LocalId) -> bool {
        matches!(
            &call.kind,
            ExprKind::ClosureCall {
                closure,
                mode: ClosureCallMode::Once,
                ..
            } if matches!(closure.kind, ExprKind::Local(l) if l == cb_local)
        )
    }

    fn wrap_combinator_block(
        &mut self,
        scrutinee: Expr,
        bt: Ty,
        pre_cb: Option<CombinatorCb>,
        build_match: impl FnOnce(Expr) -> Expr,
        span: Span,
    ) -> Expr {
        let scrut_local = self.declare_hidden("__comb_scrut", bt, false, scrutinee.span);
        let scrut_ref = Expr {
            kind: ExprKind::Local(scrut_local),
            ty: bt,
            span: scrutinee.span,
        };
        let mut match_expr = build_match(scrut_ref);
        if let Some(cb) = &pre_cb
            && cb.consumed
            && let ExprKind::Match { arms, .. } = &mut match_expr.kind
        {
            let unit_ty = self.types.unit();
            for arm in arms {
                if Self::classify_pipe_local_use(&arm.body, cb.local) == PipeLocalUse::Unused {
                    let drop_local = self.declare_hidden("__comb_cb_drop", cb.ty, false, arm.span);
                    let drop_block = Expr {
                        kind: ExprKind::Block(vec![Stmt::Let {
                            pattern: Pat {
                                kind: PatKind::Binding(drop_local),
                                ty: cb.ty,
                                span: arm.span,
                            },
                            init: Expr {
                                kind: ExprKind::Local(cb.local),
                                ty: cb.ty,
                                span: arm.span,
                            },
                        }]),
                        ty: unit_ty,
                        span: arm.span,
                    };
                    let body_ty = arm.body.ty;
                    let orig = std::mem::replace(
                        &mut arm.body,
                        Expr {
                            kind: ExprKind::Lit(Lit::Unit),
                            ty: unit_ty,
                            span: arm.span,
                        },
                    );
                    arm.body = Expr {
                        kind: ExprKind::Block(vec![Stmt::Expr(drop_block), Stmt::Expr(orig)]),
                        ty: body_ty,
                        span: arm.span,
                    };
                }
            }
        }
        let ty = match_expr.ty;
        let mut stmts = vec![Stmt::Let {
            pattern: Pat {
                kind: PatKind::Binding(scrut_local),
                ty: bt,
                span: scrutinee.span,
            },
            init: scrutinee,
        }];
        if let Some(cb) = pre_cb {
            stmts.push(cb.stmt);
        }
        stmts.push(Stmt::Expr(match_expr));
        Expr {
            kind: ExprKind::Block(stmts),
            ty,
            span,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_option_combinator(
        &mut self,
        scrutinee: Expr,
        bt: Ty,
        ok_ty: Ty,
        had_ref: bool,
        all_mut: bool,
        mname: &str,
        arguments: &[ast::Argument],
        expected: Option<Ty>,
        span: Span,
    ) -> Option<Expr> {
        let opt_args = vec![ok_ty];
        match mname {
            "map" => {
                if arguments.len() != 1 {
                    self.error(diag::CALL_ARITY, span, "`Option.map` takes 1 argument");
                    return Some(self.err_expr(span));
                }
                let expected_u = expected.and_then(|e| {
                    let en = self.types.shallow(e);
                    if let TyData::Adt {
                        adt: AdtRef(0),
                        ref args,
                        ..
                    } = *self.types.data(en)
                        && args.len() == 1
                    {
                        Some(args[0])
                    } else {
                        None
                    }
                });
                let val_local = self.declare_hidden("__opt_val", ok_ty, false, span);
                let (pre_cb, mapped) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(val_local, ok_ty, span)],
                    expected_u,
                    span,
                );
                let u_ty = mapped.ty;
                let out_ty = self.make_option_ty(u_ty);
                let some_body = self.make_some_expr(mapped, u_ty, span);
                let none_body = self.make_none_expr(u_ty, span);
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }],
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: some_body,
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: none_body,
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "and_then" => {
                if arguments.len() != 1 {
                    self.error(diag::CALL_ARITY, span, "`Option.and_then` takes 1 argument");
                    return Some(self.err_expr(span));
                }
                let expected_opt = expected.filter(|&e| {
                    let en = self.types.shallow(e);
                    matches!(
                        self.types.data(en),
                        TyData::Adt {
                            adt: AdtRef(0),
                            args,
                            ..
                        } if args.len() == 1
                    )
                });
                let val_local = self.declare_hidden("__opt_val", ok_ty, false, span);
                let (pre_cb, called) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(val_local, ok_ty, span)],
                    expected_opt,
                    span,
                );
                let call_ty = self.types.shallow(called.ty);
                let u_ty = if let TyData::Adt {
                    adt: AdtRef(0),
                    ref args,
                    ..
                } = *self.types.data(call_ty)
                    && args.len() == 1
                {
                    args[0]
                } else if matches!(self.types.data(call_ty), TyData::Var(_)) {
                    let fresh_u = self.types.fresh(VarKind::General);
                    let want = self.make_option_ty(fresh_u);
                    self.unify(call_ty, want, span);
                    fresh_u
                } else if matches!(self.types.data(call_ty), TyData::Error) {
                    return Some(self.err_expr(span));
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        arguments[0].span,
                        format!(
                            "`Option.and_then` callback must return an optional type `U?`, found `{}`",
                            self.format_ty(call_ty)
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let out_ty = self.make_option_ty(u_ty);
                let none_body = self.make_none_expr(u_ty, span);
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }],
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: called,
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: none_body,
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "or_else" => {
                if arguments.len() != 1 {
                    self.error(diag::CALL_ARITY, span, "`Option.or_else` takes 1 argument");
                    return Some(self.err_expr(span));
                }
                let (pre_cb, fallback_raw) =
                    self.lower_combinator_call(&arguments[0].value, &[], Some(bt), span);
                let fallback = self.coerce_value(fallback_raw, bt, arguments[0].span);
                let val_local = self.declare_hidden("__opt_val", ok_ty, false, span);
                let some_body = self.make_some_expr(
                    Expr {
                        kind: ExprKind::Local(val_local),
                        ty: ok_ty,
                        span,
                    },
                    ok_ty,
                    span,
                );
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }],
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: some_body,
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: fallback,
                                    span,
                                },
                            ],
                        },
                        ty: bt,
                        span,
                    },
                    span,
                ))
            }
            "ok_or_else" => {
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "`Option.ok_or_else` takes 1 argument",
                    );
                    return Some(self.err_expr(span));
                }
                let expected_err = expected.and_then(|e| {
                    let en = self.types.shallow(e);
                    if let TyData::ErrorUnion { err, .. } = *self.types.data(en) {
                        Some(err)
                    } else {
                        None
                    }
                });
                let (pre_cb, err_expr) =
                    self.lower_combinator_call(&arguments[0].value, &[], expected_err, span);
                let err_ty = err_expr.ty;
                let res_ty = self.types.intern(TyData::ErrorUnion {
                    ok: ok_ty,
                    err: err_ty,
                });
                let val_local = self.declare_hidden("__opt_val", ok_ty, false, span);
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }],
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: true,
                                            value: Box::new(Expr {
                                                kind: ExprKind::Local(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: res_ty,
                                        span,
                                    },
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: false,
                                            value: Box::new(err_expr),
                                        },
                                        ty: res_ty,
                                        span: arguments[0].span,
                                    },
                                    span,
                                },
                            ],
                        },
                        ty: res_ty,
                        span,
                    },
                    span,
                ))
            }
            "as_ref" | "as_mut" => {
                let mutable = mname == "as_mut";
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("`Option.{mname}` takes 0 arguments"),
                    );
                    return Some(self.err_expr(span));
                }
                if mutable {
                    if had_ref {
                        if !all_mut {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                "cannot call `Option.as_mut` through a shared reference",
                            );
                            return Some(self.err_expr(span));
                        }
                    } else if is_place(&scrutinee.kind) {
                        self.check_mutable_place(&scrutinee, "mutably borrowed via `as_mut`");
                    }
                }
                let ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: ok_ty,
                });
                let out_ty = self.make_option_ty(ref_ty);
                let val_local = self.declare_hidden("__opt_ref", ref_ty, false, span);
                let some_body = self.make_some_expr(
                    Expr {
                        kind: ExprKind::Local(val_local),
                        ty: ref_ty,
                        span,
                    },
                    ref_ty,
                    span,
                );
                let none_body = self.make_none_expr(ref_ty, span);
                if is_place(&scrutinee.kind) {
                    Some(Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrutinee),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 1,
                                            args: opt_args.clone(),
                                            fields: vec![Pat {
                                                kind: PatKind::RefBinding {
                                                    local: val_local,
                                                    mutable,
                                                },
                                                ty: ok_ty,
                                                span,
                                            }],
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: some_body,
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::Adt {
                                            adt: AdtRef(0),
                                            variant: 0,
                                            args: opt_args,
                                            fields: Vec::new(),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: none_body,
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    })
                } else {
                    let tmp_local = self.declare_hidden("__opt_tmp", bt, mutable, scrutinee.span);
                    Some(Expr {
                        kind: ExprKind::Block(vec![
                            Stmt::Let {
                                pattern: Pat {
                                    kind: PatKind::Binding(tmp_local),
                                    ty: bt,
                                    span: scrutinee.span,
                                },
                                init: scrutinee,
                            },
                            Stmt::Expr(Expr {
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(Expr {
                                        kind: ExprKind::Local(tmp_local),
                                        ty: bt,
                                        span,
                                    }),
                                    arms: vec![
                                        Arm {
                                            pattern: Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 1,
                                                    args: opt_args.clone(),
                                                    fields: vec![Pat {
                                                        kind: PatKind::RefBinding {
                                                            local: val_local,
                                                            mutable,
                                                        },
                                                        ty: ok_ty,
                                                        span,
                                                    }],
                                                },
                                                ty: bt,
                                                span,
                                            },
                                            guard: None,
                                            guard_refs: Vec::new(),
                                            body: some_body,
                                            span,
                                        },
                                        Arm {
                                            pattern: Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 0,
                                                    args: opt_args,
                                                    fields: Vec::new(),
                                                },
                                                ty: bt,
                                                span,
                                            },
                                            guard: None,
                                            guard_refs: Vec::new(),
                                            body: none_body,
                                            span,
                                        },
                                    ],
                                },
                                ty: out_ty,
                                span,
                            }),
                        ]),
                        ty: out_ty,
                        span,
                    })
                }
            }
            "filter" => {
                if arguments.len() != 1 {
                    self.error(diag::CALL_ARITY, span, "`Option.filter` takes 1 argument");
                    return Some(self.err_expr(span));
                }
                let bool_ty = self.types.bool();
                let ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: ok_ty,
                });
                let val_local = self.declare_hidden("__opt_val", ok_ty, false, span);
                let ref_local = self.declare_hidden("__filt_ref", ref_ty, false, span);
                let ok_flag = self.declare_hidden("__filt_ok", bool_ty, false, span);
                let (pre_cb, pred_raw) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(ref_local, ref_ty, span)],
                    Some(bool_ty),
                    span,
                );
                let pred_call = self.coerce_value(pred_raw, bool_ty, arguments[0].span);
                let never_ty = self.types.never();
                let some_keep = Expr {
                    kind: ExprKind::Break(
                        0,
                        Some(Box::new(self.make_some_expr(
                            Expr {
                                kind: ExprKind::Local(val_local),
                                ty: ok_ty,
                                span,
                            },
                            ok_ty,
                            span,
                        ))),
                    ),
                    ty: never_ty,
                    span,
                };
                let none_drop = Expr {
                    kind: ExprKind::Break(0, Some(Box::new(self.make_none_expr(ok_ty, span)))),
                    ty: never_ty,
                    span,
                };
                let none_arm = Expr {
                    kind: ExprKind::Break(0, Some(Box::new(self.make_none_expr(ok_ty, span)))),
                    ty: never_ty,
                    span,
                };
                let some_body = Expr {
                    kind: ExprKind::Block(vec![
                        Stmt::Let {
                            pattern: Pat {
                                kind: PatKind::Binding(ok_flag),
                                ty: bool_ty,
                                span,
                            },
                            init: Expr {
                                kind: ExprKind::Block(vec![
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(ref_local),
                                            ty: ref_ty,
                                            span,
                                        },
                                        init: Expr {
                                            kind: ExprKind::Borrow {
                                                mutable: false,
                                                place: Box::new(Expr {
                                                    kind: ExprKind::Local(val_local),
                                                    ty: ok_ty,
                                                    span,
                                                }),
                                                two_phase: false,
                                            },
                                            ty: ref_ty,
                                            span,
                                        },
                                    },
                                    Stmt::Expr(pred_call),
                                ]),
                                ty: bool_ty,
                                span,
                            },
                        },
                        Stmt::Expr(Expr {
                            kind: ExprKind::If {
                                cond: Box::new(Expr {
                                    kind: ExprKind::Local(ok_flag),
                                    ty: bool_ty,
                                    span,
                                }),
                                then: Box::new(some_keep),
                                otherwise: Some(Box::new(none_drop)),
                            },
                            ty: never_ty,
                            span,
                        }),
                    ]),
                    ty: never_ty,
                    span,
                };
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::LabeledBlock(Box::new(Expr {
                            kind: ExprKind::Match {
                                scrutinee: Box::new(scrut_ref),
                                arms: vec![
                                    Arm {
                                        pattern: Pat {
                                            kind: PatKind::Adt {
                                                adt: AdtRef(0),
                                                variant: 1,
                                                args: opt_args.clone(),
                                                fields: vec![Pat {
                                                    kind: PatKind::Binding(val_local),
                                                    ty: ok_ty,
                                                    span,
                                                }],
                                            },
                                            ty: bt,
                                            span,
                                        },
                                        guard: None,
                                        guard_refs: Vec::new(),
                                        body: some_body,
                                        span,
                                    },
                                    Arm {
                                        pattern: Pat {
                                            kind: PatKind::Adt {
                                                adt: AdtRef(0),
                                                variant: 0,
                                                args: opt_args,
                                                fields: Vec::new(),
                                            },
                                            ty: bt,
                                            span,
                                        },
                                        guard: None,
                                        guard_refs: Vec::new(),
                                        body: none_arm,
                                        span,
                                    },
                                ],
                            },
                            ty: never_ty,
                            span,
                        })),
                        ty: bt,
                        span,
                    },
                    span,
                ))
            }
            "flatten" => {
                if !arguments.is_empty() {
                    self.error(diag::CALL_ARITY, span, "`Option.flatten` takes 0 arguments");
                    return Some(self.err_expr(span));
                }
                let inner_ty = self.types.shallow(ok_ty);
                let u_ty = if let TyData::Adt {
                    adt: AdtRef(0),
                    ref args,
                    ..
                } = *self.types.data(inner_ty)
                    && args.len() == 1
                {
                    args[0]
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        format!(
                            "`Option.flatten` requires nested optional `T??`, found `{}`",
                            self.format_ty(bt)
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let inner_local = self.declare_hidden("__opt_inner", inner_ty, false, span);
                let none_body = self.make_none_expr(u_ty, span);
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 1,
                                        args: opt_args.clone(),
                                        fields: vec![Pat {
                                            kind: PatKind::Binding(inner_local),
                                            ty: inner_ty,
                                            span,
                                        }],
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::Local(inner_local),
                                    ty: inner_ty,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 0,
                                        args: opt_args,
                                        fields: Vec::new(),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: none_body,
                                span,
                            },
                        ],
                    },
                    ty: inner_ty,
                    span,
                })
            }
            "transpose" => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "`Option.transpose` takes 0 arguments",
                    );
                    return Some(self.err_expr(span));
                }
                let inner_ty = self.types.shallow(ok_ty);
                let (u_ty, e_ty) =
                    if let TyData::ErrorUnion { ok, err } = *self.types.data(inner_ty) {
                        (ok, err)
                    } else {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            format!(
                                "`Option.transpose` requires `(T!E)?`, found `{}`",
                                self.format_ty(bt)
                            ),
                        );
                        return Some(self.err_expr(span));
                    };
                let opt_u_ty = self.make_option_ty(u_ty);
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: opt_u_ty,
                    err: e_ty,
                });
                let u_local = self.declare_hidden("__opt_u", u_ty, false, span);
                let e_local = self.declare_hidden("__opt_e", e_ty, false, span);
                let some_u = self.make_some_expr(
                    Expr {
                        kind: ExprKind::Local(u_local),
                        ty: u_ty,
                        span,
                    },
                    u_ty,
                    span,
                );
                let none_u = self.make_none_expr(u_ty, span);
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 1,
                                        args: opt_args.clone(),
                                        fields: vec![Pat {
                                            kind: PatKind::ErrorArm {
                                                ok: true,
                                                inner: Box::new(Pat {
                                                    kind: PatKind::Binding(u_local),
                                                    ty: u_ty,
                                                    span,
                                                }),
                                            },
                                            ty: inner_ty,
                                            span,
                                        }],
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: true,
                                        value: Box::new(some_u),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 1,
                                        args: opt_args.clone(),
                                        fields: vec![Pat {
                                            kind: PatKind::ErrorArm {
                                                ok: false,
                                                inner: Box::new(Pat {
                                                    kind: PatKind::Binding(e_local),
                                                    ty: e_ty,
                                                    span,
                                                }),
                                            },
                                            ty: inner_ty,
                                            span,
                                        }],
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: false,
                                        value: Box::new(Expr {
                                            kind: ExprKind::Local(e_local),
                                            ty: e_ty,
                                            span,
                                        }),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::Adt {
                                        adt: AdtRef(0),
                                        variant: 0,
                                        args: opt_args,
                                        fields: Vec::new(),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: true,
                                        value: Box::new(none_u),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                })
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_error_union_combinator(
        &mut self,
        scrutinee: Expr,
        bt: Ty,
        ok_ty: Ty,
        err_ty: Ty,
        had_ref: bool,
        all_mut: bool,
        mname: &str,
        arguments: &[ast::Argument],
        expected: Option<Ty>,
        span: Span,
    ) -> Option<Expr> {
        match mname {
            "map" => {
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.map` takes 1 argument",
                    );
                    return Some(self.err_expr(span));
                }
                let expected_u = expected.and_then(|e| {
                    let en = self.types.shallow(e);
                    if let TyData::ErrorUnion { ok, .. } = *self.types.data(en) {
                        Some(ok)
                    } else {
                        None
                    }
                });
                let val_local = self.declare_hidden("__ok_val", ok_ty, false, span);
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                let (pre_cb, mapped) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(val_local, ok_ty, span)],
                    expected_u,
                    span,
                );
                let u_ty = mapped.ty;
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: u_ty,
                    err: err_ty,
                });
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: true,
                                            value: Box::new(mapped),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: false,
                                            value: Box::new(Expr {
                                                kind: ExprKind::Local(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "and_then" => {
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.and_then` takes 1 argument",
                    );
                    return Some(self.err_expr(span));
                }
                let expected_u = expected
                    .and_then(|e| {
                        let en = self.types.shallow(e);
                        if let TyData::ErrorUnion { ok, .. } = *self.types.data(en) {
                            Some(ok)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| self.types.fresh(VarKind::General));
                let expected_cb_ret = self.types.intern(TyData::ErrorUnion {
                    ok: expected_u,
                    err: err_ty,
                });
                let val_local = self.declare_hidden("__ok_val", ok_ty, false, span);
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                let (pre_cb, called) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(val_local, ok_ty, span)],
                    Some(expected_cb_ret),
                    span,
                );
                let call_ty = self.types.shallow(called.ty);
                let (u_ty, cb_err_ty) = if let TyData::ErrorUnion { ok, err } =
                    *self.types.data(call_ty)
                {
                    (ok, err)
                } else if matches!(self.types.data(call_ty), TyData::Error) {
                    return Some(self.err_expr(span));
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        arguments[0].span,
                        format!(
                            "error union `.and_then` callback must return an error union `U!E`, found `{}`",
                            self.format_ty(call_ty)
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                self.unify(cb_err_ty, err_ty, arguments[0].span);
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: u_ty,
                    err: err_ty,
                });
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: called,
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: false,
                                            value: Box::new(Expr {
                                                kind: ExprKind::Local(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "map_err" => {
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.map_err` takes 1 argument",
                    );
                    return Some(self.err_expr(span));
                }
                let expected_f = expected.and_then(|e| {
                    let en = self.types.shallow(e);
                    if let TyData::ErrorUnion { err, .. } = *self.types.data(en) {
                        Some(err)
                    } else {
                        None
                    }
                });
                let val_local = self.declare_hidden("__ok_val", ok_ty, false, span);
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                let (pre_cb, mapped_err) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(err_local, err_ty, span)],
                    expected_f,
                    span,
                );
                let f_ty = mapped_err.ty;
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: ok_ty,
                    err: f_ty,
                });
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: true,
                                            value: Box::new(Expr {
                                                kind: ExprKind::Local(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: false,
                                            value: Box::new(mapped_err),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "or_else" => {
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.or_else` takes 1 argument",
                    );
                    return Some(self.err_expr(span));
                }
                let expected_f = expected
                    .and_then(|e| {
                        let en = self.types.shallow(e);
                        if let TyData::ErrorUnion { err, .. } = *self.types.data(en) {
                            Some(err)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| self.types.fresh(VarKind::General));
                let expected_cb_ret = self.types.intern(TyData::ErrorUnion {
                    ok: ok_ty,
                    err: expected_f,
                });
                let val_local = self.declare_hidden("__ok_val", ok_ty, false, span);
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                let (pre_cb, recovered) = self.lower_combinator_call(
                    &arguments[0].value,
                    &[(err_local, err_ty, span)],
                    Some(expected_cb_ret),
                    span,
                );
                let call_ty = self.types.shallow(recovered.ty);
                let (cb_ok_ty, f_ty) = if let TyData::ErrorUnion { ok, err } =
                    *self.types.data(call_ty)
                {
                    (ok, err)
                } else if matches!(self.types.data(call_ty), TyData::Error) {
                    return Some(self.err_expr(span));
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        arguments[0].span,
                        format!(
                            "error union `.or_else` callback must return an error union `T!F`, found `{}`",
                            self.format_ty(call_ty)
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                self.unify(cb_ok_ty, ok_ty, arguments[0].span);
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: ok_ty,
                    err: f_ty,
                });
                Some(self.wrap_combinator_block(
                    scrutinee,
                    bt,
                    pre_cb,
                    |scrut_ref| Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms: vec![
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: true,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: Expr {
                                        kind: ExprKind::ErrorInject {
                                            ok: true,
                                            value: Box::new(Expr {
                                                kind: ExprKind::Local(val_local),
                                                ty: ok_ty,
                                                span,
                                            }),
                                        },
                                        ty: out_ty,
                                        span,
                                    },
                                    span,
                                },
                                Arm {
                                    pattern: Pat {
                                        kind: PatKind::ErrorArm {
                                            ok: false,
                                            inner: Box::new(Pat {
                                                kind: PatKind::Binding(err_local),
                                                ty: err_ty,
                                                span,
                                            }),
                                        },
                                        ty: bt,
                                        span,
                                    },
                                    guard: None,
                                    guard_refs: Vec::new(),
                                    body: recovered,
                                    span,
                                },
                            ],
                        },
                        ty: out_ty,
                        span,
                    },
                    span,
                ))
            }
            "as_ref" | "as_mut" => {
                let mutable = mname == "as_mut";
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("error union `.{mname}` takes 0 arguments"),
                    );
                    return Some(self.err_expr(span));
                }
                if mutable {
                    if had_ref {
                        if !all_mut {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                "cannot call `.as_mut` on error union through a shared reference",
                            );
                            return Some(self.err_expr(span));
                        }
                    } else if is_place(&scrutinee.kind) {
                        self.check_mutable_place(&scrutinee, "mutably borrowed via `as_mut`");
                    }
                }
                let ok_ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: ok_ty,
                });
                let err_ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: err_ty,
                });
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: ok_ref_ty,
                    err: err_ref_ty,
                });
                let ok_local = self.declare_hidden("__ok_ref", ok_ref_ty, false, span);
                let err_local = self.declare_hidden("__err_ref", err_ref_ty, false, span);
                let build_match = |scrut: Expr| Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrut),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(Pat {
                                            kind: PatKind::RefBinding {
                                                local: ok_local,
                                                mutable,
                                            },
                                            ty: ok_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: true,
                                        value: Box::new(Expr {
                                            kind: ExprKind::Local(ok_local),
                                            ty: ok_ref_ty,
                                            span,
                                        }),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: false,
                                        inner: Box::new(Pat {
                                            kind: PatKind::RefBinding {
                                                local: err_local,
                                                mutable,
                                            },
                                            ty: err_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: false,
                                        value: Box::new(Expr {
                                            kind: ExprKind::Local(err_local),
                                            ty: err_ref_ty,
                                            span,
                                        }),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                };
                if is_place(&scrutinee.kind) {
                    Some(build_match(scrutinee))
                } else {
                    let tmp_local = self.declare_hidden("__err_tmp", bt, mutable, scrutinee.span);
                    Some(Expr {
                        kind: ExprKind::Block(vec![
                            Stmt::Let {
                                pattern: Pat {
                                    kind: PatKind::Binding(tmp_local),
                                    ty: bt,
                                    span: scrutinee.span,
                                },
                                init: scrutinee,
                            },
                            Stmt::Expr(build_match(Expr {
                                kind: ExprKind::Local(tmp_local),
                                ty: bt,
                                span,
                            })),
                        ]),
                        ty: out_ty,
                        span,
                    })
                }
            }
            "ok" => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.ok` takes 0 arguments",
                    );
                    return Some(self.err_expr(span));
                }
                let val_local = self.declare_hidden("__ok_val", ok_ty, false, span);
                let out_ty = self.make_option_ty(ok_ty);
                let some_body = self.make_some_expr(
                    Expr {
                        kind: ExprKind::Local(val_local),
                        ty: ok_ty,
                        span,
                    },
                    ok_ty,
                    span,
                );
                let none_body = self.make_none_expr(ok_ty, span);
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Binding(val_local),
                                            ty: ok_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: some_body,
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: false,
                                        inner: Box::new(self.wild(err_ty, span)),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: none_body,
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                })
            }
            "err" => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.err` takes 0 arguments",
                    );
                    return Some(self.err_expr(span));
                }
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                let out_ty = self.make_option_ty(err_ty);
                let none_body = self.make_none_expr(err_ty, span);
                let some_body = self.make_some_expr(
                    Expr {
                        kind: ExprKind::Local(err_local),
                        ty: err_ty,
                        span,
                    },
                    err_ty,
                    span,
                );
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(self.wild(ok_ty, span)),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: none_body,
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: false,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Binding(err_local),
                                            ty: err_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: some_body,
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                })
            }
            "flatten" => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.flatten` takes 0 arguments",
                    );
                    return Some(self.err_expr(span));
                }
                let inner_ty = self.types.shallow(ok_ty);
                let (u_ty, inner_err_ty) =
                    if let TyData::ErrorUnion { ok, err } = *self.types.data(inner_ty) {
                        (ok, err)
                    } else {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            format!(
                                "error union `.flatten` requires nested `(T!E)!E`, found `{}`",
                                self.format_ty(bt)
                            ),
                        );
                        return Some(self.err_expr(span));
                    };
                self.unify(inner_err_ty, err_ty, span);
                let out_ty = self.types.intern(TyData::ErrorUnion {
                    ok: u_ty,
                    err: err_ty,
                });
                let inner_local = self.declare_hidden("__ok_inner", inner_ty, false, span);
                let err_local = self.declare_hidden("__err_val", err_ty, false, span);
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Binding(inner_local),
                                            ty: inner_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::Local(inner_local),
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: false,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Binding(err_local),
                                            ty: err_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: Expr {
                                    kind: ExprKind::ErrorInject {
                                        ok: false,
                                        value: Box::new(Expr {
                                            kind: ExprKind::Local(err_local),
                                            ty: err_ty,
                                            span,
                                        }),
                                    },
                                    ty: out_ty,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                })
            }
            "transpose" => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "error union `.transpose` takes 0 arguments",
                    );
                    return Some(self.err_expr(span));
                }
                let inner_ty = self.types.shallow(ok_ty);
                let u_ty = if let TyData::Adt {
                    adt: AdtRef(0),
                    ref args,
                    ..
                } = *self.types.data(inner_ty)
                    && args.len() == 1
                {
                    args[0]
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        format!(
                            "error union `.transpose` requires `T?!E`, found `{}`",
                            self.format_ty(bt)
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let res_u_ty = self.types.intern(TyData::ErrorUnion {
                    ok: u_ty,
                    err: err_ty,
                });
                let out_ty = self.make_option_ty(res_u_ty);
                let u_local = self.declare_hidden("__ok_u", u_ty, false, span);
                let e_local = self.declare_hidden("__err_val", err_ty, false, span);
                let some_ok = self.make_some_expr(
                    Expr {
                        kind: ExprKind::ErrorInject {
                            ok: true,
                            value: Box::new(Expr {
                                kind: ExprKind::Local(u_local),
                                ty: u_ty,
                                span,
                            }),
                        },
                        ty: res_u_ty,
                        span,
                    },
                    res_u_ty,
                    span,
                );
                let none_res = self.make_none_expr(res_u_ty, span);
                let some_err = self.make_some_expr(
                    Expr {
                        kind: ExprKind::ErrorInject {
                            ok: false,
                            value: Box::new(Expr {
                                kind: ExprKind::Local(e_local),
                                ty: err_ty,
                                span,
                            }),
                        },
                        ty: res_u_ty,
                        span,
                    },
                    res_u_ty,
                    span,
                );
                Some(Expr {
                    kind: ExprKind::Match {
                        scrutinee: Box::new(scrutinee),
                        arms: vec![
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Adt {
                                                adt: AdtRef(0),
                                                variant: 1,
                                                args: vec![u_ty],
                                                fields: vec![Pat {
                                                    kind: PatKind::Binding(u_local),
                                                    ty: u_ty,
                                                    span,
                                                }],
                                            },
                                            ty: inner_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: some_ok,
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: true,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Adt {
                                                adt: AdtRef(0),
                                                variant: 0,
                                                args: vec![u_ty],
                                                fields: Vec::new(),
                                            },
                                            ty: inner_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: none_res,
                                span,
                            },
                            Arm {
                                pattern: Pat {
                                    kind: PatKind::ErrorArm {
                                        ok: false,
                                        inner: Box::new(Pat {
                                            kind: PatKind::Binding(e_local),
                                            ty: err_ty,
                                            span,
                                        }),
                                    },
                                    ty: bt,
                                    span,
                                },
                                guard: None,
                                guard_refs: Vec::new(),
                                body: some_err,
                                span,
                            },
                        ],
                    },
                    ty: out_ty,
                    span,
                })
            }
            _ => None,
        }
    }
}
