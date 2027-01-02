use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn foreign_call(
        &mut self,
        f: ForeignRef,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        let decl: ForeignDeclInfo = self.items.foreign(f).clone();
        if (!decl.trusted || decl.requires_trust) && self.in_unsafe == 0 {
            let mut d = diag::error(
                diag::FFI_UNSAFE,
                span,
                "calling an `extern \"C\"` function requires a `trust { ... }` block",
            )
            .with_reason("ffi_requires_trust")
            .with_origin(zil_base::DiagnosticOrigin::RootCause)
            .with_note("manual review required: wrap extern FFI call in `trust { ... }` after verifying ABI and memory safety");
            d.relate(
                zil_base::DiagnosticRole::Contract,
                Some(decl.span),
                None,
                format!("extern function `{}` declared here", decl.name),
            );
            self.diags.push(d);
        }
        if matches!(
            decl.callback_role,
            Some(
                zil_ir::body::ForeignCallbackRole::ScopedRegister
                    | zil_ir::body::ForeignCallbackRole::ScopedClose
            )
        ) {
            self.error(
                diag::FFI_DECLARATION,
                span,
                format!(
                    "`{}` declares a scoped callback provider role and may only be passed to `c_with_callback`",
                    decl.name
                ),
            );
            return self.err_expr(span);
        }
        if arguments.len() != decl.params.len() {
            let mut d = diag::error(
                diag::CALL_ARITY,
                span,
                format!(
                    "`{}` expects {} argument(s), found {}",
                    decl.name,
                    decl.params.len(),
                    arguments.len()
                ),
            )
            .with_reason("call_arity")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(decl.span),
                None,
                format!(
                    "extern function `{}` declared with {} parameter(s) here",
                    decl.name,
                    decl.params.len()
                ),
            );
            self.diags.push(d);
            return self.err_expr(span);
        }
        let mut args = Vec::new();
        for (idx, (a, p)) in arguments.iter().zip(&decl.params).enumerate() {
            let v = self.infer(&a.value);
            args.push(self.coerce_value_with(
                v,
                *p,
                a.span,
                ExpectedOrigin::ForeignArg {
                    callee: f,
                    param_idx: idx as u32,
                },
            ));
        }
        Expr {
            kind: ExprKind::ForeignCall { callee: f, args },
            ty: decl.result,
            span,
        }
    }

    pub(super) fn default_value_expr(&mut self, ty: Ty, span: Span, depth: usize) -> Option<Expr> {
        if depth > 16 {
            return None;
        }
        let ty = self.types.shallow(ty);
        match self.types.data(ty).clone() {
            TyData::Unit => Some(Expr {
                kind: ExprKind::Lit(Lit::Unit),
                ty,
                span,
            }),
            TyData::Bool => Some(Expr {
                kind: ExprKind::Lit(Lit::Bool(false)),
                ty,
                span,
            }),
            TyData::Int(_) => Some(Expr {
                kind: ExprKind::Lit(Lit::Int(0)),
                ty,
                span,
            }),
            TyData::Float(_) => Some(Expr {
                kind: ExprKind::Lit(Lit::Float(crate::thir::FloatLit::ZERO)),
                ty,
                span,
            }),
            TyData::Tuple(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for elem in elems {
                    out.push(self.default_value_expr(elem, span, depth + 1)?);
                }
                Some(Expr {
                    kind: ExprKind::Tuple(out),
                    ty,
                    span,
                })
            }
            TyData::Array { element, length } => {
                let n = length as usize;
                if n > 256 {
                    return None;
                }
                let mut out = Vec::with_capacity(n);
                for _ in 0..n {
                    out.push(self.default_value_expr(element, span, depth + 1)?);
                }
                Some(Expr {
                    kind: ExprKind::Array(out),
                    ty,
                    span,
                })
            }
            TyData::Opaque(OpaqueKind::Pool(_)) => Some(Expr {
                kind: ExprKind::PoolNew,
                ty,
                span,
            }),
            TyData::Opaque(OpaqueKind::Vec(_)) => Some(Expr {
                kind: ExprKind::Intrinsic {
                    op: IntrinsicOp::VecNew,
                    args: Vec::new(),
                },
                ty,
                span,
            }),
            TyData::Adt { adt, args, .. } => {
                let decl = self.items.adt(adt);
                if decl.scope_addr.is_some() {
                    return None;
                }
                match decl.kind {
                    AdtKind::Enum => {
                        let is_option = decl.name == "Option" || decl.name.ends_with(".Option");
                        if !is_option {
                            return None;
                        }
                        let none_idx = decl.variants.iter().position(|v| {
                            v.name == "None" && matches!(v.shape, crate::items::VariantShape::Unit)
                        })?;
                        Some(Expr {
                            kind: ExprKind::Adt {
                                adt,
                                variant: none_idx as u32,
                                args,
                                fields: Vec::new(),
                                eval_order: Vec::new(),
                            },
                            ty,
                            span,
                        })
                    }
                    AdtKind::Record => {
                        let vfields: Vec<(Ty, Option<ast::Expr>)> = decl
                            .variants
                            .first()?
                            .fields
                            .iter()
                            .map(|f| (f.ty, f.default.clone()))
                            .collect();
                        let mut out = Vec::with_capacity(vfields.len());
                        for (field_idx, (fty_raw, fdef)) in vfields.into_iter().enumerate() {
                            let fty = self.types.subst(fty_raw, &args);
                            if let Some(ast_def) = fdef {
                                let inferred = self.infer_field_default(
                                    adt,
                                    0,
                                    field_idx as u32,
                                    &args,
                                    ty,
                                    &ast_def,
                                    fty,
                                    None,
                                    span,
                                );
                                out.push(self.coerce_value(inferred, fty, span));
                            } else {
                                out.push(self.default_value_expr(fty, span, depth + 1)?);
                            }
                        }
                        Some(Expr {
                            kind: ExprKind::Adt {
                                adt,
                                variant: 0,
                                args,
                                fields: out,
                                eval_order: Vec::new(),
                            },
                            ty,
                            span,
                        })
                    }
                }
            }
            TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Never
            | TyData::Slice(_)
            | TyData::Ref { .. }
            | TyData::RawPtr { .. }
            | TyData::ScopePtr { .. }
            | TyData::ErrorUnion { .. }
            | TyData::Union { .. }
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
            | TyData::Opaque(_)
            | TyData::Var(_)
            | TyData::Error => None,
        }
    }

    pub(super) fn builtin_call(
        &mut self,
        name: &str,
        explicit: Option<&[ast::GenericArg]>,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Option<Expr> {
        if name == "error_ok" || name == "error_err" {
            self.error(
                "E-LEGACY-SYNTAX",
                span,
                format!(
                    "`{name}` has been removed; use `.ok(v)` or `.err(e)` with an expected error union type"
                ),
            );
            return Some(self.err_expr(span));
        }
        if name == "swap" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`swap` takes no explicit type arguments",
                );
            }
            let [a_arg, b_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`swap` expects 2 arguments");
                return Some(self.err_expr(span));
            };
            let left = self.infer(&a_arg.value);
            let right = self.infer(&b_arg.value);
            if !crate::thir::is_place(&left.kind) {
                self.error(
                    diag::ASSIGN_TARGET,
                    a_arg.span,
                    "`swap` arguments must be mutable places (do not write `~`)",
                );
                return Some(self.err_expr(span));
            }
            if !crate::thir::is_place(&right.kind) {
                self.error(
                    diag::ASSIGN_TARGET,
                    b_arg.span,
                    "`swap` arguments must be mutable places (do not write `~`)",
                );
                return Some(self.err_expr(span));
            }
            self.check_mutable_place(&left, "swapped");
            self.check_mutable_place(&right, "swapped");
            self.unify(left.ty, right.ty, span);
            self.update_assign_place_scope(&left, &right);
            self.update_assign_place_scope(&right, &left);
            return Some(Expr {
                kind: ExprKind::Swap {
                    left: Box::new(left),
                    right: Box::new(right),
                },
                ty: self.types.unit(),
                span,
            });
        }
        if name == "replace" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`replace` takes no explicit type arguments",
                );
            }
            let [p_arg, v_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`replace` expects 2 arguments");
                return Some(self.err_expr(span));
            };
            let place = self.infer(&p_arg.value);
            if !crate::thir::is_place(&place.kind) {
                self.error(
                    diag::ASSIGN_TARGET,
                    p_arg.span,
                    "`replace` first argument must be a mutable place (do not write `~`)",
                );
                return Some(self.err_expr(span));
            }
            self.check_mutable_place(&place, "replaced");
            let val = self.infer_expected(&v_arg.value, place.ty);
            let val = self.coerce_value(val, place.ty, v_arg.span);
            self.update_assign_place_scope(&place, &val);
            let ty = self.types.shallow(place.ty);
            return Some(Expr {
                kind: ExprKind::Replace {
                    place: Box::new(place),
                    value: Box::new(val),
                },
                ty,
                span,
            });
        }
        if name == "take" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`take` takes no explicit type arguments",
                );
            }
            let [p_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`take` expects 1 argument");
                return Some(self.err_expr(span));
            };
            let place = self.infer(&p_arg.value);
            if !crate::thir::is_place(&place.kind) {
                self.error(
                    diag::ASSIGN_TARGET,
                    p_arg.span,
                    "`take` argument must be a mutable place (do not write `~`)",
                );
                return Some(self.err_expr(span));
            }
            self.check_mutable_place(&place, "taken");
            let ty = self.types.shallow(place.ty);
            let Some(default_val) = self.default_value_expr(ty, span, 0) else {
                self.error(
                    "E-NO-DEFAULT",
                    span,
                    "type has no default value for `take`; use `replace(place, value)` instead",
                );
                return Some(self.err_expr(span));
            };
            self.update_assign_place_scope(&place, &default_val);
            return Some(Expr {
                kind: ExprKind::Replace {
                    place: Box::new(place),
                    value: Box::new(default_val),
                },
                ty,
                span,
            });
        }
        if name == "try_place" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`try_place` takes no explicit type arguments",
                );
            }
            let [scope_arg, val_arg] = arguments else {
                self.error(
                    diag::CALL_ARITY,
                    span,
                    "`try_place` expects 2 arguments (`try_place(scope, value)`)",
                );
                return Some(self.err_expr(span));
            };
            let ast::ExprKind::Name(scope_name) = &scope_arg.value.kind else {
                self.error(
                    diag::NAME_UNRESOLVED,
                    scope_arg.span,
                    "`try_place` first argument must name a scope",
                );
                return Some(self.err_expr(span));
            };
            let Some(rs) = self.resolve_named_scope_target(scope_name, scope_arg.span) else {
                self.error(
                    diag::NAME_UNRESOLVED,
                    scope_arg.span,
                    format!("unknown scope target `{scope_name}`"),
                );
                return Some(self.err_expr(span));
            };
            let value = self.infer(&val_arg.value);
            self.bind_implicit_scope_addr(value.ty, rs.addr, span);
            let ptr_ty = self.types.intern(TyData::ScopePtr {
                scope: rs.region,
                addr: rs.addr,
                pointee: value.ty,
            });
            let err_ty = self
                .types
                .intern_adt(ALLOC_ERROR_ADT, vec![value.ty], Vec::new());
            let res_ty = self.types.intern(TyData::ErrorUnion {
                ok: ptr_ty,
                err: err_ty,
            });
            return Some(Expr {
                kind: ExprKind::ScopeTryPlace {
                    target: rs.target,
                    addr: rs.addr,
                    value: Box::new(value),
                },
                ty: res_ty,
                span,
            });
        }
        if name == "box_new" {
            let (t, ctx_ast) = match explicit {
                Some([ast::GenericArg::Type(t)]) => (t, None),
                Some([ast::GenericArg::Type(t), ast::GenericArg::Type(c)]) => (t, Some(c)),
                _ => {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        span,
                        "`box_new` requires one or two type arguments (`dyn Trait[, Context]`)",
                    );
                    return Some(self.err_expr(span));
                }
            };
            let target = self.resolve_written(t);
            let TyData::Dyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings,
            } = self.types.data(target).clone()
            else {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`box_new` first type argument must be `dyn Trait`",
                );
                return Some(self.err_expr(span));
            };
            if let Err(msg) =
                self.items
                    .check_dyn_object_safe(tr, &trait_args, &assoc_bindings, self.types)
            {
                self.error(diag::GENERIC_BOUND, span, msg);
                return Some(self.err_expr(span));
            }
            let context = ctx_ast.map(|c| self.resolve_written(c));
            let [arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`box_new` takes one argument");
                return Some(self.err_expr(span));
            };
            let val = self.infer(&arg.value);
            let val_ty = self.types.shallow(val.ty);
            if !self.types.is_error(val_ty) {
                let bound = crate::items::TraitBound {
                    trait_ref: tr,
                    trait_args: trait_args.clone(),
                    assoc_bindings: assoc_bindings.clone(),
                };
                if !self.items.satisfies_trait_bound(
                    val_ty,
                    &bound,
                    &self.decl.generics,
                    self.types,
                ) {
                    let trait_name = self.items.trait_decl(tr).name.clone();
                    self.error(
                        diag::GENERIC_BOUND,
                        arg.span,
                        format!(
                            "value does not satisfy trait `{trait_name}` required by `box_new`"
                        ),
                    );
                    return Some(self.err_expr(span));
                }
            }
            let ok = self.types.intern(TyData::BoxDyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings,
                context,
            });
            let err = self.types.intern(TyData::Adt {
                adt: AdtRef(1),
                args: Vec::new(),
                regions: Vec::new(),
                scope_addrs: Vec::new(),
            });
            let ret = self.types.intern(TyData::ErrorUnion { ok, err });
            return Some(Expr {
                kind: ExprKind::Intrinsic {
                    op: IntrinsicOp::BoxDynCreate,
                    args: vec![val],
                },
                ty: ret,
                span,
            });
        }
        if name == "task_await" {
            if self.defer_depth > 0 {
                self.error(
                    diag::LOOP_CONTROL,
                    span,
                    "`task_await` is not allowed inside `defer` cleanup",
                );
                return Some(self.err_expr(span));
            }
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`task_await` takes no explicit type arguments",
                );
            }
            let Some((callee_arg, rest_args)) = arguments.split_first() else {
                self.error(
                    diag::CALL_ARITY,
                    span,
                    "`task_await` requires a child function argument",
                );
                return Some(self.err_expr(span));
            };
            return Some(self.call(&callee_arg.value, rest_args, span));
        }
        if name == "atomic_scope" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`atomic_scope` takes no explicit type arguments",
                );
            }
            let [init_arg, body_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`atomic_scope` expects 2 arguments");
                return Some(self.err_expr(span));
            };
            let init_expr = self.infer(&init_arg.value);
            let body_expr = self.infer(&body_arg.value);
            let body_ty = self.types.shallow(body_expr.ty);
            let callable = self
                .callable_view(body_ty)
                .map(|(kind, params, result, src)| {
                    let mode = if src == CallableSource::FnPtr {
                        None
                    } else {
                        Some((
                            match kind {
                                ClosureKind::Fn => ClosureCallMode::Shared,
                                ClosureKind::FnMut => ClosureCallMode::Mut,
                                ClosureKind::FnOnce => ClosureCallMode::Once,
                            },
                            src,
                        ))
                    };
                    (mode, params, result)
                });
            let Some((call_mode, params, ret_ty)) = callable else {
                self.error(
                    diag::TYPE_MISMATCH,
                    body_arg.span,
                    "`atomic_scope` second argument must be a 1-argument callable",
                );
                return Some(self.err_expr(span));
            };
            if params.len() != 1 {
                self.error(
                    diag::CALL_ARITY,
                    body_arg.span,
                    "`atomic_scope` body must take 1 argument (`&Atomic*`)",
                );
                return Some(self.err_expr(span));
            }
            let param_ty = self.types.shallow(params[0]);
            let cell_kind = if let TyData::Ref {
                mutable: false,
                pointee,
                ..
            } = self.types.data(param_ty).clone()
                && let TyData::Opaque(OpaqueKind::SyncCell(k)) =
                    self.types.data(self.types.shallow(pointee))
            {
                Some(*k)
            } else if let TyData::Int(IntTy::I32) =
                self.types.data(self.types.shallow(init_expr.ty))
            {
                Some(zil_ir::body::SyncCellKind::I32)
            } else if let TyData::Int(IntTy::I64) =
                self.types.data(self.types.shallow(init_expr.ty))
            {
                Some(zil_ir::body::SyncCellKind::I64)
            } else if let TyData::Int(IntTy::Usize) =
                self.types.data(self.types.shallow(init_expr.ty))
            {
                Some(zil_ir::body::SyncCellKind::Usize)
            } else if let TyData::Var(_) = self.types.data(self.types.shallow(init_expr.ty)) {
                Some(zil_ir::body::SyncCellKind::I32)
            } else {
                None
            };
            let Some(cell_kind) = cell_kind else {
                self.error(
                    diag::TYPE_MISMATCH,
                    body_arg.span,
                    "`atomic_scope` requires an `&AtomicI32`, `&AtomicI64`, or `&AtomicUsize` body parameter",
                );
                return Some(self.err_expr(span));
            };
            let elem_int = match cell_kind {
                zil_ir::body::SyncCellKind::I32 => IntTy::I32,
                zil_ir::body::SyncCellKind::I64 => IntTy::I64,
                zil_ir::body::SyncCellKind::Usize => IntTy::Usize,
            };
            let elem_ty = self.types.intern(TyData::Int(elem_int));
            let cell_ty = self
                .types
                .intern(TyData::Opaque(OpaqueKind::SyncCell(cell_kind)));
            let cell_ref_ty = self.types.intern(TyData::Ref {
                region: None,
                mutable: false,
                pointee: cell_ty,
            });
            let bool_ty = self.types.intern(TyData::Bool);
            let init_expr = self.coerce_arg(init_expr, elem_ty, init_arg.span);
            self.unify(param_ty, cell_ref_ty, body_arg.span);

            self.scopes.push(Vec::new());
            let cell_local = self.declare("__atomic_cell", cell_ty, false, span);
            let res_local = self.declare("__atomic_res", ret_ty, false, span);
            let cell_ref_expr = Expr {
                kind: ExprKind::Borrow {
                    mutable: false,
                    place: Box::new(Expr {
                        kind: ExprKind::Local(cell_local),
                        ty: cell_ty,
                        span,
                    }),
                    two_phase: false,
                },
                ty: cell_ref_ty,
                span,
            };
            let call_expr = match call_mode {
                Some((mode, src)) => {
                    if mode == ClosureCallMode::Mut
                        && src == CallableSource::Direct
                        && is_place(&body_expr.kind)
                    {
                        self.check_mutable_place(&body_expr, "called as a mutable closure");
                    }
                    Expr {
                        kind: ExprKind::ClosureCall {
                            closure: Box::new(body_expr),
                            mode,
                            args: vec![cell_ref_expr],
                        },
                        ty: ret_ty,
                        span,
                    }
                }
                None => Expr {
                    kind: ExprKind::IndirectCall {
                        callee: Box::new(body_expr),
                        args: vec![cell_ref_expr],
                    },
                    ty: ret_ty,
                    span,
                },
            };
            let tuple_ty = self.types.intern(TyData::Tuple(vec![bool_ty, ret_ty]));
            let block = Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(cell_local),
                            ty: cell_ty,
                            span,
                        },
                        init: Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::SyncInit,
                                args: vec![init_expr],
                            },
                            ty: cell_ty,
                            span,
                        },
                    },
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(res_local),
                            ty: ret_ty,
                            span,
                        },
                        init: call_expr,
                    },
                    Stmt::Expr(Expr {
                        kind: ExprKind::Tuple(vec![
                            Expr {
                                kind: ExprKind::Lit(Lit::Bool(true)),
                                ty: bool_ty,
                                span,
                            },
                            Expr {
                                kind: ExprKind::Local(res_local),
                                ty: ret_ty,
                                span,
                            },
                        ]),
                        ty: tuple_ty,
                        span,
                    }),
                ]),
                ty: tuple_ty,
                span,
            };
            self.scopes.pop();
            return Some(block);
        }
        if name == "mutex_with" {
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    "`mutex_with` takes no explicit type arguments",
                );
            }
            let [cell_arg, body_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`mutex_with` expects 2 arguments");
                return Some(self.err_expr(span));
            };
            let cell_expr = self.infer(&cell_arg.value);
            let body_expr = self.infer(&body_arg.value);
            let elem = self.types.fresh(VarKind::General);
            let mutex_inner = self.types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)));
            let mutex_ref = self.types.intern(TyData::Ref {
                region: None,
                mutable: false,
                pointee: mutex_inner,
            });
            let cell_expr = self.coerce_value(cell_expr, mutex_ref, cell_arg.span);
            let guard_ty = self
                .types
                .intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)));
            let guard_mut_ref = self.types.intern(TyData::Ref {
                region: None,
                mutable: true,
                pointee: guard_ty,
            });
            let val_mut_ref = self.types.intern(TyData::Ref {
                region: None,
                mutable: true,
                pointee: elem,
            });
            let body_ty = self.types.shallow(body_expr.ty);
            let callable = self
                .callable_view(body_ty)
                .map(|(kind, params, result, src)| {
                    let mode = if src == CallableSource::FnPtr {
                        None
                    } else {
                        Some((
                            match kind {
                                ClosureKind::Fn => ClosureCallMode::Shared,
                                ClosureKind::FnMut => ClosureCallMode::Mut,
                                ClosureKind::FnOnce => ClosureCallMode::Once,
                            },
                            src,
                        ))
                    };
                    (mode, params, result)
                });
            let Some((call_mode, params, ret_ty)) = callable else {
                self.error(
                    diag::TYPE_MISMATCH,
                    body_arg.span,
                    "`mutex_with` second argument must be a 1-argument callable",
                );
                return Some(self.err_expr(span));
            };
            if params.len() != 1 {
                self.error(
                    diag::CALL_ARITY,
                    body_arg.span,
                    "`mutex_with` body must take 1 argument (`&mut T`)",
                );
                return Some(self.err_expr(span));
            }
            self.unify(params[0], val_mut_ref, body_arg.span);

            self.scopes.push(Vec::new());
            let guard_local = self.declare("__mutex_guard", guard_ty, true, span);
            let val_local = self.declare("__mutex_val", val_mut_ref, false, span);
            let res_local = self.declare("__mutex_res", ret_ty, false, span);
            let val_arg_expr = Expr {
                kind: ExprKind::Local(val_local),
                ty: val_mut_ref,
                span,
            };
            let call_expr = match call_mode {
                Some((mode, src)) => {
                    if mode == ClosureCallMode::Mut
                        && src == CallableSource::Direct
                        && is_place(&body_expr.kind)
                    {
                        self.check_mutable_place(&body_expr, "called as a mutable closure");
                    }
                    Expr {
                        kind: ExprKind::ClosureCall {
                            closure: Box::new(body_expr),
                            mode,
                            args: vec![val_arg_expr],
                        },
                        ty: ret_ty,
                        span,
                    }
                }
                None => Expr {
                    kind: ExprKind::IndirectCall {
                        callee: Box::new(body_expr),
                        args: vec![val_arg_expr],
                    },
                    ty: ret_ty,
                    span,
                },
            };
            let block = Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(guard_local),
                            ty: guard_ty,
                            span,
                        },
                        init: Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::MutexLock,
                                args: vec![cell_expr],
                            },
                            ty: guard_ty,
                            span,
                        },
                    },
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(val_local),
                            ty: val_mut_ref,
                            span,
                        },
                        init: Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::MutexValue,
                                args: vec![Expr {
                                    kind: ExprKind::Borrow {
                                        mutable: true,
                                        place: Box::new(Expr {
                                            kind: ExprKind::Local(guard_local),
                                            ty: guard_ty,
                                            span,
                                        }),
                                        two_phase: false,
                                    },
                                    ty: guard_mut_ref,
                                    span,
                                }],
                            },
                            ty: val_mut_ref,
                            span,
                        },
                    },
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(res_local),
                            ty: ret_ty,
                            span,
                        },
                        init: call_expr,
                    },
                    Stmt::Expr(Expr {
                        kind: ExprKind::Local(res_local),
                        ty: ret_ty,
                        span,
                    }),
                ]),
                ty: ret_ty,
                span,
            };
            self.scopes.pop();
            return Some(block);
        }
        let op = match name {
            "mutex_create" => IntrinsicOp::MutexCreate,
            "mutex_lock" => IntrinsicOp::MutexLock,
            "mutex_value" => IntrinsicOp::MutexValue,
            "mutex_unlock" => IntrinsicOp::MutexUnlock,
            "atomic_load" => IntrinsicOp::SyncLoad,
            "atomic_store" => IntrinsicOp::SyncStore,
            "atomic_fetch_add" => IntrinsicOp::SyncFetchAdd,
            "atomic_compare_exchange" => IntrinsicOp::SyncCompareExchange,
            "atomic_load_ordered" => {
                IntrinsicOp::SyncLoadOrdered(zil_ir::body::MemoryOrder::SeqCst)
            }
            "atomic_store_ordered" => {
                IntrinsicOp::SyncStoreOrdered(zil_ir::body::MemoryOrder::SeqCst)
            }
            "atomic_fetch_add_ordered" => {
                IntrinsicOp::SyncFetchAddOrdered(zil_ir::body::MemoryOrder::SeqCst)
            }
            "atomic_exchange_ordered" => {
                IntrinsicOp::SyncExchangeOrdered(zil_ir::body::MemoryOrder::SeqCst)
            }
            "atomic_compare_exchange_ordered" => IntrinsicOp::SyncCompareExchangeOrdered {
                success: zil_ir::body::MemoryOrder::SeqCst,
                failure: zil_ir::body::MemoryOrder::SeqCst,
            },
            "c_null" => IntrinsicOp::CNull,
            "c_callback" => IntrinsicOp::CCallback,
            "yield_now" => IntrinsicOp::YieldNow,
            "is_cancelled" => IntrinsicOp::AsyncIsCancelled,
            "blocking" => IntrinsicOp::AsyncBlocking,
            "async_sleep_until" => IntrinsicOp::AsyncSleepUntil,
            "async_wait_i32" => IntrinsicOp::AsyncWaitI32,
            "async_wake_i32" => IntrinsicOp::AsyncWakeI32,
            "async_wait_i64" => IntrinsicOp::AsyncWaitI64,
            "async_wake_i64" => IntrinsicOp::AsyncWakeI64,
            "task_scope_epoch" => IntrinsicOp::AsyncTaskScopeEpoch,
            "async_wait_task_scope" => IntrinsicOp::AsyncWaitTaskScope,
            "async_io_wait" => IntrinsicOp::AsyncIoWait,
            "async_io_close" => IntrinsicOp::AsyncIoClose,
            "async_try_join" => IntrinsicOp::TryJoin,
            "c_with_callback" => IntrinsicOp::ScopedCallback,
            _ => return None,
        };
        if matches!(op, IntrinsicOp::ScopedCallback) && self.in_unsafe == 0 {
            self.error(
                diag::FFI_UNSAFE,
                span,
                format!("calling `{name}` requires an `unsafe` block"),
            );
        }
        if explicit.is_some() {
            self.error(
                diag::TYPE_ARGUMENT,
                span,
                format!("`{name}` takes no explicit type arguments"),
            );
        }
        let i64_ty = self.types.int(IntTy::I64);
        let bool_ty = self.types.bool();
        let unit_ty = self.types.unit();

        let (param_tys, ret_ty): (Vec<Ty>, Ty) = match op {
            IntrinsicOp::MutexCreate => {
                let elem = self.types.fresh(VarKind::General);
                let ok = self.types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)));
                let err = self.types.intern(TyData::Adt {
                    adt: crate::items::MUTEX_CREATE_ERROR_ADT,
                    args: Vec::new(),
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                });
                (
                    vec![elem],
                    self.types.intern(TyData::ErrorUnion { ok, err }),
                )
            }
            IntrinsicOp::MutexLock => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)));
                let mutex_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: inner,
                });
                let guard = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)));
                (vec![mutex_ref], guard)
            }
            IntrinsicOp::MutexValue => {
                let elem = self.types.fresh(VarKind::General);
                let guard = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)));
                let guard_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: guard,
                });
                let val_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: elem,
                });
                (vec![guard_ref], val_ref)
            }
            IntrinsicOp::YieldNow => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `yield_now` inside a `defer` block",
                    );
                }
                (Vec::new(), unit_ty)
            }
            IntrinsicOp::AsyncSleepUntil => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `async_sleep_until` inside a `defer` block",
                    );
                }
                let u64_ty = self.types.int(IntTy::U64);
                (vec![u64_ty], unit_ty)
            }
            IntrinsicOp::AsyncIoWait => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `async_io_wait` inside a `defer` block",
                    );
                }
                let i32_ty = self.types.int(IntTy::I32);
                (vec![i64_ty, i32_ty], i32_ty)
            }
            IntrinsicOp::AsyncIoClose => (vec![i64_ty], unit_ty),
            IntrinsicOp::AsyncWaitI32 => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `async_wait_i32` inside a `defer` block",
                    );
                }
                let atom = self.types.intern(TyData::Opaque(OpaqueKind::SyncCell(
                    zil_ir::body::SyncCellKind::I32,
                )));
                let atom_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: atom,
                });
                let i32_ty = self.types.int(IntTy::I32);
                (vec![atom_ref, i32_ty], unit_ty)
            }
            IntrinsicOp::AsyncWakeI32 => {
                let atom = self.types.intern(TyData::Opaque(OpaqueKind::SyncCell(
                    zil_ir::body::SyncCellKind::I32,
                )));
                let atom_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: atom,
                });
                (vec![atom_ref, bool_ty], unit_ty)
            }
            IntrinsicOp::AsyncWaitI64 => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `async_wait_i64` inside a `defer` block",
                    );
                }
                let atom = self.types.intern(TyData::Opaque(OpaqueKind::SyncCell(
                    zil_ir::body::SyncCellKind::I64,
                )));
                let atom_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: atom,
                });
                (vec![atom_ref, i64_ty], unit_ty)
            }
            IntrinsicOp::AsyncWakeI64 => {
                let atom = self.types.intern(TyData::Opaque(OpaqueKind::SyncCell(
                    zil_ir::body::SyncCellKind::I64,
                )));
                let atom_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: atom,
                });
                (vec![atom_ref, bool_ty], unit_ty)
            }
            IntrinsicOp::AsyncTaskScopeEpoch => {
                let [t_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "`task_scope_epoch` expects 1 argument, found {}",
                            arguments.len()
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let t_expr = self.infer(&t_arg.value);
                let t_ty = self.types.shallow(t_expr.ty);
                let ok = matches!(
                    self.types.data(t_ty),
                    TyData::Ref { mutable: false, pointee, .. }
                        if matches!(
                            self.types.data(self.types.shallow(*pointee)),
                            TyData::Opaque(OpaqueKind::AsyncTask { .. })
                        )
                );
                if !ok {
                    self.error(
                        diag::TYPE_MISMATCH,
                        t_arg.span,
                        "`task_scope_epoch` expects `Task<@s, T>^`",
                    );
                    return Some(self.err_expr(span));
                }
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::AsyncTaskScopeEpoch,
                        args: vec![t_expr],
                    },
                    ty: self.types.int(IntTy::I32),
                    span,
                });
            }
            IntrinsicOp::AsyncWaitTaskScope => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `async_wait_task_scope` inside a `defer` block",
                    );
                }
                let [t_arg, ep_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "`async_wait_task_scope` expects 2 arguments, found {}",
                            arguments.len()
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let t_expr = self.infer(&t_arg.value);
                let t_ty = self.types.shallow(t_expr.ty);
                let ok = matches!(
                    self.types.data(t_ty),
                    TyData::Ref { mutable: false, pointee, .. }
                        if matches!(
                            self.types.data(self.types.shallow(*pointee)),
                            TyData::Opaque(OpaqueKind::AsyncTask { .. })
                        )
                );
                if !ok {
                    self.error(
                        diag::TYPE_MISMATCH,
                        t_arg.span,
                        "`async_wait_task_scope` arg 0 expects `Task<@s, T>^`",
                    );
                    return Some(self.err_expr(span));
                }
                let i32_ty = self.types.int(IntTy::I32);
                let ep_expr = self.infer_expected(&ep_arg.value, i32_ty);
                self.unify(ep_expr.ty, i32_ty, ep_arg.span);
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::AsyncWaitTaskScope,
                        args: vec![t_expr, ep_expr],
                    },
                    ty: unit_ty,
                    span,
                });
            }
            IntrinsicOp::AsyncIsCancelled => (Vec::new(), self.types.bool()),
            IntrinsicOp::AsyncBlocking => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `blocking` inside a `defer` block",
                    );
                }
                let [f_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("`blocking` expects 1 argument, found {}", arguments.len()),
                    );
                    return Some(self.err_expr(span));
                };
                let f_expr = self.infer(&f_arg.value);
                let f_ty = self.types.shallow(f_expr.ty);
                let ret_ty = match self.types.data(f_ty).clone() {
                    TyData::Closure { params, result, .. } if params.is_empty() => result,
                    TyData::FnPtr {
                        params,
                        result,
                        requires_trust: false,
                        ..
                    } if params.is_empty() => result,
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
                    | TyData::Error => {
                        self.error(
                            diag::TYPE_MISMATCH,
                            f_arg.span,
                            "`blocking` expects a zero-argument callable `Fn() -> T`",
                        );
                        return Some(self.err_expr(span));
                    }
                };
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::AsyncBlocking,
                        args: vec![f_expr],
                    },
                    ty: ret_ty,
                    span,
                });
            }
            IntrinsicOp::TryJoin => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `try_join` inside a `defer` block",
                    );
                }
                let [a_arg, b_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "`async_try_join` expects 2 arguments, found {}",
                            arguments.len()
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let a_expr = self.infer(&a_arg.value);
                let b_expr = self.infer(&b_arg.value);
                let a_cl_ty = self.types.shallow(a_expr.ty);
                let b_cl_ty = self.types.shallow(b_expr.ty);
                let extract_arm_ret = |this: &mut Self, cl_ty: Ty, arg_span: Span| -> Option<Ty> {
                    if let TyData::Closure { params, result, .. } = this.types.data(cl_ty).clone()
                        && params.is_empty()
                    {
                        Some(result)
                    } else if let TyData::Param(idx) = this.types.data(cl_ty).clone()
                        && let Some((_, params, result)) = this
                            .decl
                            .generics
                            .get(idx as usize)
                            .and_then(|g| g.callable.clone())
                        && params.is_empty()
                    {
                        Some(result)
                    } else {
                        this.error(
                            diag::OPERATOR_TYPE,
                            arg_span,
                            "`async_try_join` expects two zero-argument closures `() -> T!E`",
                        );
                        None
                    }
                };
                let (Some(a_ret), Some(b_ret)) = (
                    extract_arm_ret(self, a_cl_ty, a_arg.span),
                    extract_arm_ret(self, b_cl_ty, b_arg.span),
                ) else {
                    return Some(self.err_expr(span));
                };
                let ok_a = self.types.fresh(VarKind::General);
                let ok_b = self.types.fresh(VarKind::General);
                let err_ty = self.types.fresh(VarKind::General);
                let exp_a = self.types.intern(TyData::ErrorUnion {
                    ok: ok_a,
                    err: err_ty,
                });
                let exp_b = self.types.intern(TyData::ErrorUnion {
                    ok: ok_b,
                    err: err_ty,
                });
                self.unify(a_ret, exp_a, a_arg.span);
                self.unify(b_ret, exp_b, b_arg.span);
                let ok_a_res = self.types.shallow(ok_a);
                let ok_b_res = self.types.shallow(ok_b);
                let err_res = self.types.shallow(err_ty);
                let pair_ty = self.types.intern(TyData::Tuple(vec![ok_a_res, ok_b_res]));
                let ret_ty = self.types.intern(TyData::ErrorUnion {
                    ok: pair_ty,
                    err: err_res,
                });
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::TryJoin,
                        args: vec![a_expr, b_expr],
                    },
                    ty: ret_ty,
                    span,
                });
            }
            IntrinsicOp::MutexUnlock => {
                let elem = self.types.fresh(VarKind::General);
                let guard = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)));
                (vec![guard], unit_ty)
            }
            IntrinsicOp::ScopeArenaNew { .. }
            | IntrinsicOp::ScopeArenaReset
            | IntrinsicOp::ScopePlace { .. }
            | IntrinsicOp::ScopeTryPlace { .. }
            | IntrinsicOp::ScopeMergeBegin { .. }
            | IntrinsicOp::ScopeMergeCommit { .. }
            | IntrinsicOp::ScopeMergeRollback { .. }
            | IntrinsicOp::PoolNew
            | IntrinsicOp::PoolPut
            | IntrinsicOp::PoolGet { .. }
            | IntrinsicOp::PoolRemove
            | IntrinsicOp::PoolLen
            | IntrinsicOp::CellNew
            | IntrinsicOp::CellGet
            | IntrinsicOp::CellSet
            | IntrinsicOp::CellReplace
            | IntrinsicOp::VecNew
            | IntrinsicOp::VecLen
            | IntrinsicOp::VecCapacity
            | IntrinsicOp::VecReserve
            | IntrinsicOp::VecPush
            | IntrinsicOp::VecTryPush
            | IntrinsicOp::VecPop
            | IntrinsicOp::VecTruncate
            | IntrinsicOp::VecBorrow { .. }
            | IntrinsicOp::VecSlice { .. }
            | IntrinsicOp::VecIntoIter
            | IntrinsicOp::VecIntoIterNext
            | IntrinsicOp::VecIntoIterLen
            | IntrinsicOp::TaskScopeNew
            | IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::GoSpawn
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::SelectRace
            | IntrinsicOp::TaskIsReady
            | IntrinsicOp::TaskGroupNew
            | IntrinsicOp::TaskGroupCapacity
            | IntrinsicOp::TaskGroupAvailable
            | IntrinsicOp::TaskTryReserve
            | IntrinsicOp::TaskReserveStart
            | IntrinsicOp::SerialExecNew => return None,
            IntrinsicOp::SyncLoad
            | IntrinsicOp::SyncStore
            | IntrinsicOp::SyncFetchAdd
            | IntrinsicOp::SyncCompareExchange
            | IntrinsicOp::SyncLoadOrdered(_)
            | IntrinsicOp::SyncStoreOrdered(_)
            | IntrinsicOp::SyncFetchAddOrdered(_)
            | IntrinsicOp::SyncExchangeOrdered(_)
            | IntrinsicOp::SyncCompareExchangeOrdered { .. } => {
                let is_ordered = matches!(
                    op,
                    IntrinsicOp::SyncLoadOrdered(_)
                        | IntrinsicOp::SyncStoreOrdered(_)
                        | IntrinsicOp::SyncFetchAddOrdered(_)
                        | IntrinsicOp::SyncExchangeOrdered(_)
                        | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                );
                let is_cas = matches!(
                    op,
                    IntrinsicOp::SyncCompareExchange
                        | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                );
                let is_load = matches!(op, IntrinsicOp::SyncLoad | IntrinsicOp::SyncLoadOrdered(_));
                let is_store = matches!(
                    op,
                    IntrinsicOp::SyncStore | IntrinsicOp::SyncStoreOrdered(_)
                );
                let value_arg_count = if is_load {
                    1
                } else if is_cas {
                    3
                } else {
                    2
                };
                let order_arg_count = if !is_ordered {
                    0
                } else if is_cas {
                    2
                } else {
                    1
                };
                let expected_arity = value_arg_count + order_arg_count;
                if arguments.len() != expected_arity {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "`{name}` expects {expected_arity} argument(s), found {}",
                            arguments.len()
                        ),
                    );
                    return Some(self.err_expr(span));
                }
                let parse_order = |expr: &ast::Expr| -> Option<zil_ir::body::MemoryOrder> {
                    use zil_ir::body::MemoryOrder;
                    let ast::ExprKind::Member {
                        object,
                        member: ast::MemberName::Name(s),
                    } = &expr.kind
                    else {
                        return None;
                    };
                    if !matches!(&object.kind, ast::ExprKind::Name(n) if n == "MemoryOrder") {
                        return None;
                    }
                    match s.as_str() {
                        "Relaxed" => Some(MemoryOrder::Relaxed),
                        "Acquire" => Some(MemoryOrder::Acquire),
                        "Release" => Some(MemoryOrder::Release),
                        "AcqRel" => Some(MemoryOrder::AcqRel),
                        "SeqCst" => Some(MemoryOrder::SeqCst),
                        _ => None,
                    }
                };
                let final_op = if is_ordered {
                    let Some(ord1) = parse_order(&arguments[value_arg_count].value) else {
                        self.error(
                            diag::OPERATOR_TYPE,
                            arguments[value_arg_count].span,
                            format!(
                                "`{name}` requires a compile-time `MemoryOrder` variant (Relaxed, Acquire, Release, AcqRel, or SeqCst)"
                            ),
                        );
                        return Some(self.err_expr(span));
                    };
                    if matches!(op, IntrinsicOp::SyncLoadOrdered(_)) {
                        if !ord1.is_valid_load() {
                            self.error(
                                diag::OPERATOR_TYPE,
                                arguments[value_arg_count].span,
                                "`atomic_load_ordered` does not allow `Release` or `AcqRel`",
                            );
                            return Some(self.err_expr(span));
                        }
                        IntrinsicOp::SyncLoadOrdered(ord1)
                    } else if matches!(op, IntrinsicOp::SyncStoreOrdered(_)) {
                        if !ord1.is_valid_store() {
                            self.error(
                                diag::OPERATOR_TYPE,
                                arguments[value_arg_count].span,
                                "`atomic_store_ordered` does not allow `Acquire` or `AcqRel`",
                            );
                            return Some(self.err_expr(span));
                        }
                        IntrinsicOp::SyncStoreOrdered(ord1)
                    } else if matches!(op, IntrinsicOp::SyncFetchAddOrdered(_)) {
                        IntrinsicOp::SyncFetchAddOrdered(ord1)
                    } else if matches!(op, IntrinsicOp::SyncExchangeOrdered(_)) {
                        IntrinsicOp::SyncExchangeOrdered(ord1)
                    } else if matches!(op, IntrinsicOp::SyncCompareExchangeOrdered { .. }) {
                        let Some(ord2) = parse_order(&arguments[value_arg_count + 1].value) else {
                            self.error(
                                diag::OPERATOR_TYPE,
                                arguments[value_arg_count + 1].span,
                                "`atomic_compare_exchange_ordered` requires a compile-time failure `MemoryOrder` variant",
                            );
                            return Some(self.err_expr(span));
                        };
                        if !zil_ir::body::MemoryOrder::is_valid_cas(ord1, ord2) {
                            self.error(
                                diag::OPERATOR_TYPE,
                                arguments[value_arg_count + 1].span,
                                "`atomic_compare_exchange_ordered` failure ordering cannot be `Release`/`AcqRel` or stronger than success ordering",
                            );
                            return Some(self.err_expr(span));
                        }
                        IntrinsicOp::SyncCompareExchangeOrdered {
                            success: ord1,
                            failure: ord2,
                        }
                    } else {
                        op
                    }
                } else {
                    op
                };
                let cell_expr = self.infer(&arguments[0].value);
                let cell_ty = self.types.shallow(cell_expr.ty);
                let cell_kind = if let TyData::Ref {
                    mutable: false,
                    pointee,
                    ..
                } = self.types.data(cell_ty).clone()
                    && let TyData::Opaque(OpaqueKind::SyncCell(k)) =
                        self.types.data(self.types.shallow(pointee))
                {
                    Some(*k)
                } else {
                    None
                };
                let Some(cell_kind) = cell_kind else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        arguments[0].span,
                        format!(
                            "`{name}` first argument must be `&AtomicI32`, `&AtomicI64`, or `&AtomicUsize`"
                        ),
                    );
                    return Some(self.err_expr(span));
                };
                let elem_int = match cell_kind {
                    zil_ir::body::SyncCellKind::I32 => IntTy::I32,
                    zil_ir::body::SyncCellKind::I64 => IntTy::I64,
                    zil_ir::body::SyncCellKind::Usize => IntTy::Usize,
                };
                let elem_ty = self.types.intern(TyData::Int(elem_int));
                let mut args = vec![cell_expr];
                for a in &arguments[1..value_arg_count] {
                    let v = self.infer(&a.value);
                    args.push(self.coerce_arg(v, elem_ty, a.span));
                }
                let ret_ty = if is_store {
                    unit_ty
                } else if is_cas {
                    self.types.intern(TyData::Tuple(vec![elem_ty, bool_ty]))
                } else {
                    elem_ty
                };
                return Some(Expr {
                    kind: ExprKind::Intrinsic { op: final_op, args },
                    ty: ret_ty,
                    span,
                });
            }
            IntrinsicOp::CNull => {
                if !arguments.is_empty() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("`c_null` expects 0 arguments, found {}", arguments.len()),
                    );
                    return Some(self.err_expr(span));
                }
                let handle_ty = self.types.intern(TyData::Opaque(OpaqueKind::ForeignHandle));
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::CNull,
                        args: Vec::new(),
                    },
                    ty: handle_ty,
                    span,
                });
            }
            IntrinsicOp::CCallback => {
                let [fn_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("`c_callback` expects 1 argument, found {}", arguments.len()),
                    );
                    return Some(self.err_expr(span));
                };
                let fn_expr = self.infer(&fn_arg.value);
                let fn_ty = self.normalize(fn_expr.ty);
                let is_static_fn = matches!(fn_expr.kind, ExprKind::FnRef { .. });
                let TyData::FnPtr {
                    params,
                    result,
                    requires_trust,
                    ..
                } = self.types.data(fn_ty).clone()
                else {
                    self.error(
                        diag::FFI_DECLARATION,
                        fn_arg.span,
                        "`c_callback` requires a non-capturing function name, not a closure or value",
                    );
                    return Some(self.err_expr(span));
                };
                if !is_static_fn {
                    self.error(
                        diag::FFI_DECLARATION,
                        fn_arg.span,
                        "`c_callback` requires a non-capturing function name, not a closure or value",
                    );
                    return Some(self.err_expr(span));
                }
                if requires_trust {
                    self.error(
                        diag::FFI_DECLARATION,
                        fn_arg.span,
                        "`c_callback` cannot accept a `with trust` function; wrap it in a safe trampoline with an explicit `trust { ... }` block",
                    );
                    return Some(self.err_expr(span));
                }
                let is_c_scalar = |this: &mut Self, t: Ty| {
                    let nt = this.normalize(t);
                    matches!(
                        this.types.data(nt),
                        TyData::Int(_)
                            | TyData::Float(_)
                            | TyData::Bool
                            | TyData::Opaque(OpaqueKind::ForeignHandle)
                    )
                };
                let mut ok = true;
                for &p in &params {
                    if !is_c_scalar(self, p) {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let res_nt = self.normalize(result);
                    ok = is_c_scalar(self, result)
                        || matches!(self.types.data(res_nt), TyData::Unit);
                }
                if !ok {
                    self.error(
                        diag::FFI_DECLARATION,
                        fn_arg.span,
                        "`c_callback` target function must use C-ABI scalar parameters and scalar or unit return type",
                    );
                    return Some(self.err_expr(span));
                }
                let cb_ty = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                        params,
                        result,
                    }));
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::CCallback,
                        args: vec![fn_expr],
                    },
                    ty: cb_ty,
                    span,
                });
            }
            IntrinsicOp::ScopedCallback => {
                let [reg_arg, close_arg, f_arg, body_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "`c_with_callback` expects 4 arguments (register, close, &mut callback, body)",
                    );
                    return Some(self.err_expr(span));
                };
                let reg_expr = self.infer(&reg_arg.value);
                let close_expr = self.infer(&close_arg.value);
                let f_expr = self.infer(&f_arg.value);
                let body_expr = self.infer(&body_arg.value);

                let check_foreign = |this: &mut Self, e: &Expr, arg_span: Span, label: &str| {
                    if !matches!(e.kind, ExprKind::ForeignRef(_)) {
                        this.error(
                            diag::FFI_DECLARATION,
                            arg_span,
                            format!(
                                "`c_with_callback` {label} must be a direct `extern \"C\"` function"
                            ),
                        );
                    }
                };
                check_foreign(self, &reg_expr, reg_arg.span, "register");
                check_foreign(self, &close_expr, close_arg.span, "close");

                let i32_ty = self.types.intern(TyData::Int(IntTy::I32));
                let handle_ty = self.types.intern(TyData::Opaque(OpaqueKind::ForeignHandle));
                let cb_ty = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                        params: vec![handle_ty, i32_ty],
                        result: i64_ty,
                    }));
                let reg_expected = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                        params: vec![cb_ty, handle_ty],
                        result: handle_ty,
                    }));
                let close_expected =
                    self.types
                        .intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                            params: vec![handle_ty],
                            result: unit_ty,
                        }));
                let reg_expr = self.coerce_arg(reg_expr, reg_expected, reg_arg.span);
                let close_expr = self.coerce_arg(close_expr, close_expected, close_arg.span);

                let f_ref_ty = self.types.shallow(f_expr.ty);
                if let TyData::Ref {
                    mutable: true,
                    pointee,
                    ..
                } = self.types.data(f_ref_ty).clone()
                {
                    let f_ty = self.types.shallow(pointee);
                    let mut f_ok = false;
                    let mut f_is_once = false;
                    if let Some((kind, params, result, _)) = self.callable_view(f_ty) {
                        if kind == ClosureKind::FnOnce {
                            f_is_once = true;
                        } else if params.len() == 1 {
                            self.unify(params[0], i32_ty, f_arg.span);
                            self.unify(result, i32_ty, f_arg.span);
                            f_ok = true;
                        }
                    }
                    if f_is_once {
                        self.error(
                            diag::TYPE_MISMATCH,
                            f_arg.span,
                            "`c_with_callback` callback must be `Fn^` or `Fn~`, not consuming `Fn`",
                        );
                    } else if !f_ok {
                        self.error(
                            diag::TYPE_MISMATCH,
                            f_arg.span,
                            "`c_with_callback` callback must have signature `(i32) -> i32`",
                        );
                    }
                } else {
                    self.error(
                        diag::TYPE_MISMATCH,
                        f_arg.span,
                        "`c_with_callback` third argument must be `&mut F`",
                    );
                }

                let body_ty = self.types.shallow(body_expr.ty);
                let mut body_ok = false;
                if let Some((_, params, result, _)) = self.callable_view(body_ty)
                    && params.is_empty()
                {
                    self.unify(result, i32_ty, body_arg.span);
                    body_ok = true;
                }
                if !body_ok {
                    self.error(
                        diag::TYPE_MISMATCH,
                        body_arg.span,
                        "`c_with_callback` body must be a 0-argument callable returning `i32`",
                    );
                }

                let ret_ty = self.types.intern(TyData::Tuple(vec![bool_ty, i32_ty]));
                return Some(Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::ScopedCallback,
                        args: vec![reg_expr, close_expr, f_expr, body_expr],
                    },
                    ty: ret_ty,
                    span,
                });
            }
            IntrinsicOp::BoxDynCreate | IntrinsicOp::SyncInit => {
                return None;
            }
        };
        if arguments.len() != param_tys.len() {
            self.error(
                diag::CALL_ARITY,
                span,
                format!(
                    "`{name}` expects {} argument(s), found {}",
                    param_tys.len(),
                    arguments.len()
                ),
            );
            return Some(self.err_expr(span));
        }
        let mut args = Vec::new();
        for (a, p) in arguments.iter().zip(&param_tys) {
            let v = self.infer(&a.value);
            args.push(self.coerce_value(v, *p, a.span));
        }
        Some(Expr {
            kind: ExprKind::Intrinsic { op, args },
            ty: ret_ty,
            span,
        })
    }

    pub(super) fn resolve_explicit_type_args(
        &mut self,
        explicit: Option<&[ast::GenericArg]>,
        expected_n: usize,
        span: Span,
    ) -> Option<Vec<Ty>> {
        match explicit {
            None => Some(
                (0..expected_n)
                    .map(|_| self.types.fresh(VarKind::General))
                    .collect(),
            ),
            Some(given) => {
                let mut out = Vec::new();
                for g in given {
                    match g {
                        ast::GenericArg::Type(t) => out.push(self.resolve_written(t)),
                        ast::GenericArg::Scope(_) => {}
                        ast::GenericArg::Const(expr) => {
                            out.push(self.resolve_const_generic_arg(expr));
                        }
                        ast::GenericArg::AssociatedBinding(_) => {
                            self.unsupported("non-type generic arguments", span);
                            return None;
                        }
                    }
                }
                if out.is_empty() {
                    Some(
                        (0..expected_n)
                            .map(|_| self.types.fresh(VarKind::General))
                            .collect(),
                    )
                } else if out.len() != expected_n {
                    self.error(diag::TYPE_ARGUMENT, span, "wrong number of type arguments");
                    None
                } else {
                    Some(out)
                }
            }
        }
    }

    pub(super) fn param_scope_region(&self, ty: Ty) -> Option<u32> {
        let t = self.types.shallow(ty);
        if let TyData::ScopePtr { scope: Some(r), .. } = self.types.data(t) {
            return Some(*r);
        }
        if let TyData::Ref {
            region, pointee, ..
        } = self.types.data(t)
        {
            return region.or_else(|| self.param_scope_region(*pointee));
        }
        if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = self.types.data(t)
            && args.len() == 1
        {
            return self.param_scope_region(args[0]);
        }
        if let TyData::Adt { adt, regions, .. } = self.types.data(t)
            && *adt != AdtRef(0)
            && regions.len() == 1
            && let Some(r) = regions[0]
        {
            return Some(r);
        }
        None
    }

    pub(super) fn direct_call_with_args(
        &mut self,
        f: FnRef,
        type_args: Vec<Ty>,
        receiver: Option<Expr>,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        self.direct_call_with_scopes(f, type_args, &[], receiver, arguments, span)
    }

    pub(super) fn direct_call_with_scopes(
        &mut self,
        f: FnRef,
        type_args: Vec<Ty>,
        explicit_scopes: &[Option<ResolvedScope>],
        receiver: Option<Expr>,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        let decl = self.items.func(f);
        let decl_name = decl.name.clone();
        let decl_span = decl.ast.span;
        let decl_requires_trust = decl.requires_trust;
        let param_tys: Vec<Ty> = decl.params.iter().map(|p| p.ty).collect();
        let result = decl.result;
        let region_count = decl.region_params.len();
        let result_scope_param = decl.result_scope_param;
        let placing_scope_params = decl.placing_scope_params.clone();
        if decl_requires_trust && self.in_unsafe == 0 {
            let mut d = diag::error(
                diag::TRUST_REQUIRED,
                span,
                format!(
                    "calling `with trust` function `{decl_name}` requires a `trust {{ ... }}` block"
                ),
            )
            .with_note("manual review required: wrap call in `trust { ... }` only after verifying the callee's safety contract");
            d.relate(
                zil_base::DiagnosticRole::Contract,
                Some(decl_span),
                None,
                format!("`with trust` contract declared on `{decl_name}` here"),
            );
            self.diags.push(d);
        }
        let rec_n = usize::from(receiver.is_some());
        if param_tys.len() != arguments.len() + rec_n {
            let expected_n = param_tys.len().saturating_sub(rec_n);
            let mut d = diag::error(
                diag::CALL_ARITY,
                span,
                format!(
                    "`{}` takes {} arguments, {} given",
                    decl.name,
                    expected_n,
                    arguments.len()
                ),
            )
            .with_reason("call_arity")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
            d.relate(
                zil_base::DiagnosticRole::DefinedHere,
                Some(decl_span),
                None,
                format!("function `{decl_name}` declared with {expected_n} parameter(s) here"),
            );
            self.diags.push(d);
            return self.err_expr(span);
        }
        let scope_addrs: Vec<ScopeAddrSpec> = (0..region_count)
            .map(|_| self.types.fresh_scope_addr())
            .collect();
        let mut resolved_scopes: Vec<Option<ResolvedScope>> = vec![None; region_count];
        for (i, exp) in explicit_scopes.iter().enumerate().take(region_count) {
            if let Some(rs) = exp {
                let _ = self.types.unify_scope_addr(scope_addrs[i], rs.addr);
                resolved_scopes[i] = Some(*rs);
            }
        }
        let mut args = Vec::with_capacity(param_tys.len());
        let mut param_iter = param_tys.iter();
        if let Some(rec) = receiver {
            let p0 = *param_iter.next().expect("receiver param");
            let expected = self.types.subst(p0, &type_args);
            let expected = if scope_addrs.is_empty() {
                expected
            } else {
                self.types.subst_scope_addrs(expected, &scope_addrs)
            };
            let expected = self.types.erase_regions(expected);
            let rec_span = rec.span;
            let mut coerced_rec = self.coerce_arg_with(
                rec,
                expected,
                rec_span,
                ExpectedOrigin::CallArg {
                    callee: f,
                    param_idx: 0,
                    arg_pos: 0,
                    is_receiver: true,
                },
            );
            if let ExprKind::Borrow {
                mutable: true,
                two_phase,
                ..
            } = &mut coerced_rec.kind
            {
                *two_phase = true;
            }
            args.push(coerced_rec);
        }
        let generics = self.items.func(f).generics.clone();
        let build_region_map = |types: &mut Types,
                                param_tys: &[Ty],
                                inferred_args: &[Expr],
                                type_args: &[Ty],
                                scope_addrs: &[ScopeAddrSpec],
                                resolved_scopes: &[Option<ResolvedScope>],
                                region_count: usize|
         -> Vec<Option<u32>> {
            if region_count == 0 {
                return Vec::new();
            }
            let mut region_map: Vec<Option<u32>> = vec![None; region_count];
            for (i, opt_rs) in resolved_scopes.iter().enumerate() {
                if let Some(rs) = opt_rs
                    && rs.region.is_some()
                {
                    region_map[i] = rs.region;
                }
            }
            let mut bindings: Vec<Option<Option<u32>>> = vec![None; region_count];
            for (p, arg) in param_tys.iter().zip(inferred_args) {
                let p_sub = types.subst(*p, type_args);
                let p_sub = if scope_addrs.is_empty() {
                    p_sub
                } else {
                    types.subst_scope_addrs(p_sub, scope_addrs)
                };
                types.collect_region_bindings(p_sub, arg.ty, &mut bindings);
            }
            for (slot, bound) in region_map.iter_mut().zip(bindings) {
                if slot.is_none() {
                    *slot = bound.flatten();
                }
            }
            region_map
        };
        for (arg_idx, (p, a)) in param_iter.zip(arguments).enumerate() {
            let expected = self.types.subst(*p, &type_args);
            let expected = if scope_addrs.is_empty() {
                expected
            } else {
                self.types.subst_scope_addrs(expected, &scope_addrs)
            };
            let expected = self.types.erase_regions(expected);
            let hint_region_map = build_region_map(
                self.types,
                &param_tys,
                &args,
                &type_args,
                &scope_addrs,
                &resolved_scopes,
                region_count,
            );
            let saved_callable_hints = self.push_callable_var_hints_with_regions(
                &generics,
                &type_args,
                &scope_addrs,
                None,
                (!hint_region_map.is_empty()).then_some(CallableRegionContext {
                    region_map: hint_region_map.as_slice(),
                    resolved_scopes: resolved_scopes.as_slice(),
                }),
            );
            let value = self.infer_expected(&a.value, expected);
            self.callable_var_hints.truncate(saved_callable_hints);
            let value = self.coerce_arg_with(
                value,
                expected,
                a.span,
                ExpectedOrigin::CallArg {
                    callee: f,
                    param_idx: (arg_idx + rec_n) as u32,
                    arg_pos: arg_idx as u32,
                    is_receiver: false,
                },
            );
            args.push(value);
        }
        let bound_region_map = build_region_map(
            self.types,
            &param_tys,
            &args,
            &type_args,
            &scope_addrs,
            &resolved_scopes,
            region_count,
        );
        for (g, a) in generics.iter().zip(type_args.iter()) {
            if let Some((want_k, wp, wr)) = &g.callable {
                let resolved = self.normalize(*a);
                let resolved = self.types.shallow(resolved);
                if matches!(self.types.data(resolved), TyData::Error | TyData::Var(_)) {
                    continue;
                }
                if let Some((got_k, gp, gr, _)) = self.callable_view(resolved) {
                    let kind_ok = matches!(
                        (got_k, want_k),
                        (ClosureKind::Fn, _)
                            | (ClosureKind::FnMut, ClosureKind::FnMut | ClosureKind::FnOnce)
                            | (ClosureKind::FnOnce, ClosureKind::FnOnce)
                    );
                    if !kind_ok || gp.len() != wp.len() {
                        self.error(
                            diag::GENERIC_BOUND,
                            span,
                            format!(
                                "type argument for `{}` does not satisfy callable bound",
                                g.name
                            ),
                        );
                    } else {
                        for (gp_ty, wp_ty) in gp.iter().zip(wp.iter()) {
                            let wp_sub = self.types.subst(*wp_ty, &type_args);
                            let wp_sub = if scope_addrs.is_empty() {
                                wp_sub
                            } else {
                                self.types.subst_scope_addrs(wp_sub, &scope_addrs)
                            };
                            let wp_sub = if region_count == 0 {
                                self.types.erase_regions(wp_sub)
                            } else {
                                self.types.subst_regions(wp_sub, &bound_region_map)
                            };
                            let wp_sub = self.normalize(wp_sub);
                            self.unify(*gp_ty, wp_sub, span);
                        }
                        let wr_sub = self.types.subst(*wr, &type_args);
                        let wr_sub = if scope_addrs.is_empty() {
                            wr_sub
                        } else {
                            self.types.subst_scope_addrs(wr_sub, &scope_addrs)
                        };
                        let wr_sub = if region_count == 0 {
                            self.types.erase_regions(wr_sub)
                        } else {
                            self.types.subst_regions(wr_sub, &bound_region_map)
                        };
                        let wr_sub = self.normalize(wr_sub);
                        let gr_norm = self.normalize(gr);
                        let mut reported_nominal_err = false;
                        if let (
                            TyData::ErrorUnion {
                                ok: g_ok,
                                err: g_err,
                            },
                            TyData::ErrorUnion {
                                ok: w_ok,
                                err: w_err,
                            },
                        ) = (
                            self.types.data(gr_norm).clone(),
                            self.types.data(wr_sub).clone(),
                        ) {
                            let g_err = self.normalize(g_err);
                            let w_err = self.normalize(w_err);
                            if self.types.can_unify(g_ok, w_ok)
                                && !self.types.can_unify(g_err, w_err)
                                && let (
                                    TyData::Adt { adt: g_adt, .. },
                                    TyData::Adt { adt: w_adt, .. },
                                ) = (
                                    self.types.data(g_err).clone(),
                                    self.types.data(w_err).clone(),
                                )
                                && g_adt != w_adt
                            {
                                let _ = self.types.unify(g_ok, w_ok);
                                let w_decl = self.items.adt(w_adt);
                                let g_decl = self.items.adt(g_adt);
                                let w_sym = format!(
                                    "@module{}:$module{}_{}",
                                    w_decl.module.0, w_decl.module.0, w_decl.name
                                );
                                let g_sym = format!(
                                    "@module{}:$module{}_{}",
                                    g_decl.module.0, g_decl.module.0, g_decl.name
                                );
                                self.diags.push(
                                    diag::error(
                                        diag::TYPE_MISMATCH,
                                        span,
                                        "different concrete aggregate types",
                                    )
                                    .with_note(format!("first constrained declaration = {w_sym}"))
                                    .with_note(format!("second constrained declaration = {g_sym}"))
                                    .with_note(format!(
                                        "callable bound expected nominal error type `{}` but got `{}`",
                                        w_decl.name, g_decl.name
                                    )),
                                );
                                reported_nominal_err = true;
                            }
                        }
                        if !reported_nominal_err {
                            self.unify(gr, wr_sub, span);
                        }
                    }
                } else {
                    self.error(
                        diag::GENERIC_BOUND,
                        span,
                        format!(
                            "type argument for `{}` does not satisfy callable bound",
                            g.name
                        ),
                    );
                }
            }
        }
        if region_count > 0 {
            for (p, arg) in param_tys.iter().zip(&args) {
                if let Some(r_idx) = self.param_scope_region(*p)
                    && (r_idx as usize) < region_count
                    && resolved_scopes[r_idx as usize].is_none()
                    && let Some(rs) = self.infer_expr_scope(arg)
                {
                    let _ = self
                        .types
                        .unify_scope_addr(scope_addrs[r_idx as usize], rs.addr);
                    resolved_scopes[r_idx as usize] = Some(rs);
                }
            }
            for r_idx in 0..region_count {
                let ru = r_idx as u32;
                if resolved_scopes[r_idx].is_none()
                    && (result_scope_param == Some(ru) || placing_scope_params.contains(&ru))
                {
                    let rs = self.ensure_default_scope(span);
                    let _ = self.types.unify_scope_addr(scope_addrs[r_idx], rs.addr);
                    resolved_scopes[r_idx] = Some(rs);
                }
            }
        }
        let mut scope_args = Vec::new();
        for (i, opt_rs) in resolved_scopes.iter().enumerate() {
            if let Some(rs) = opt_rs {
                let ru = i as u32;
                let mutable = placing_scope_params.contains(&ru);
                scope_args.push((ru, rs.target, mutable));
            }
        }
        let ty = self.types.subst(result, &type_args);
        let ty = if scope_addrs.is_empty() {
            ty
        } else {
            self.types.subst_scope_addrs(ty, &scope_addrs)
        };
        let ty = if region_count == 0 {
            self.types.erase_regions(ty)
        } else {
            let mut bindings: Vec<Option<Option<u32>>> = vec![None; region_count];
            for (p, arg) in param_tys.iter().zip(&args) {
                let p_sub = self.types.subst(*p, &type_args);
                let p_sub = self.types.subst_scope_addrs(p_sub, &scope_addrs);
                self.types
                    .collect_region_bindings(p_sub, arg.ty, &mut bindings);
            }
            for (g, a) in generics.iter().zip(type_args.iter()) {
                if let Some((_, wp, wr)) = &g.callable {
                    let resolved = self.normalize(*a);
                    let resolved = self.types.shallow(resolved);
                    if let Some((_, gp, gr, _)) = self.callable_view(resolved) {
                        for (wp_ty, gp_ty) in wp.iter().zip(gp.iter()) {
                            let wp_sub = self.types.subst(*wp_ty, &type_args);
                            let wp_sub = self.types.subst_scope_addrs(wp_sub, &scope_addrs);
                            self.types
                                .collect_region_bindings(wp_sub, *gp_ty, &mut bindings);
                        }
                        let wr_sub = self.types.subst(*wr, &type_args);
                        let wr_sub = self.types.subst_scope_addrs(wr_sub, &scope_addrs);
                        self.types
                            .collect_region_bindings(wr_sub, gr, &mut bindings);
                    }
                }
            }
            let mut region_map: Vec<Option<u32>> = vec![None; region_count];
            for (i, opt_rs) in resolved_scopes.iter().enumerate() {
                if let Some(rs) = opt_rs
                    && rs.region.is_some()
                {
                    region_map[i] = rs.region;
                }
            }
            for (slot, bound) in region_map.iter_mut().zip(bindings) {
                if slot.is_none() {
                    *slot = bound.flatten();
                }
            }
            self.types.subst_regions(ty, &region_map)
        };
        let task_scope_params = self.items.func(f).task_scope_params.clone();
        let mut task_scope_args = Vec::new();
        for ru in task_scope_params {
            let target = self.ensure_default_task_scope(span);
            task_scope_args.push((ru, target));
        }
        let ty = self.normalize(ty);
        Expr {
            kind: ExprKind::Call {
                callee: f,
                type_args,
                scope_addrs,
                scope_args,
                scope_alias_unknown: Vec::new(),
                task_scope_args,
                args,
            },
            ty,
            span,
        }
    }

    pub(super) fn direct_call(
        &mut self,
        f: FnRef,
        explicit: Option<&[ast::GenericArg]>,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        let n = self.items.func(f).generics.len();
        let Some(type_args) = self.resolve_explicit_type_args(explicit, n, span) else {
            return self.err_expr(span);
        };
        let mut explicit_scopes = Vec::new();
        if let Some(given) = explicit {
            for g in given {
                if let ast::GenericArg::Scope(sr) = g {
                    explicit_scopes.push(self.resolve_scope_target(Some(sr), span));
                }
            }
        }
        self.direct_call_with_scopes(f, type_args, &explicit_scopes, None, arguments, span)
    }
}
