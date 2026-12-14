use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn foreign_call(
        &mut self,
        f: ForeignRef,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        if self.in_unsafe == 0 {
            self.error(
                diag::FFI_UNSAFE,
                span,
                "calling an `extern \"C\"` function requires an `unsafe` block",
            );
        }
        let decl: ForeignDeclInfo = self.items.foreign(f).clone();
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
            self.error(
                diag::CALL_ARITY,
                span,
                format!(
                    "`{}` expects {} argument(s), found {}",
                    decl.name,
                    decl.params.len(),
                    arguments.len()
                ),
            );
            return self.err_expr(span);
        }
        let mut args = Vec::new();
        for (a, p) in arguments.iter().zip(&decl.params) {
            let v = self.infer(&a.value);
            args.push(self.coerce_value(v, *p, a.span));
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
                kind: ExprKind::Lit(Lit::Float(0.0)),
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
            TyData::Opaque(OpaqueKind::ByteBuffer) => Some(Expr {
                kind: ExprKind::Intrinsic {
                    op: IntrinsicOp::ByteBufferNew,
                    args: Vec::new(),
                },
                ty,
                span,
            }),
            TyData::Opaque(OpaqueKind::OwnedStore(_)) => Some(Expr {
                kind: ExprKind::Intrinsic {
                    op: IntrinsicOp::StoreNew,
                    args: Vec::new(),
                },
                ty,
                span,
            }),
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
            TyData::Managed(inner) => {
                if let TyData::Opaque(op) = self.types.data(self.types.shallow(inner)).clone() {
                    match op {
                        OpaqueKind::ByteBuffer => Some(Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::ByteBufferNew,
                                args: Vec::new(),
                            },
                            ty,
                            span,
                        }),
                        OpaqueKind::OwnedStore(_) => Some(Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::StoreNew,
                                args: Vec::new(),
                            },
                            ty,
                            span,
                        }),
                        OpaqueKind::ScopeArena(_)
                        | OpaqueKind::Pool(_)
                        | OpaqueKind::Vec(_)
                        | OpaqueKind::PoolKey(_)
                        | OpaqueKind::Cell(_)
                        | OpaqueKind::CVoid
                        | OpaqueKind::ForeignHandle
                        | OpaqueKind::ForeignCallback { .. }
                        | OpaqueKind::Mutex(_)
                        | OpaqueKind::MutexGuard(_)
                        | OpaqueKind::Task { .. }
                        | OpaqueKind::AsyncTaskScope(_)
                        | OpaqueKind::AsyncTask { .. }
                        | OpaqueKind::Registration(_)
                        | OpaqueKind::AsyncRegistration(_)
                        | OpaqueKind::SyncCell(_) => None,
                    }
                } else {
                    None
                }
            }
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
                            },
                            ty,
                            span,
                        })
                    }
                    AdtKind::Record | AdtKind::Package => {
                        let vfields: Vec<(Ty, Option<ast::Expr>)> = decl
                            .variants
                            .first()?
                            .fields
                            .iter()
                            .map(|f| (f.ty, f.default.clone()))
                            .collect();
                        let mut out = Vec::with_capacity(vfields.len());
                        for (fty_raw, fdef) in vfields {
                            let fty = self.types.subst(fty_raw, &args);
                            if let Some(ast_def) = fdef {
                                let inferred = self.infer_expected(&ast_def, fty);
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
                            },
                            ty,
                            span,
                        })
                    }
                    AdtKind::Resource => None,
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
            | TyData::Desc(_)
            | TyData::ErrorUnion { .. }
            | TyData::Union(_)
            | TyData::FnPtr { .. }
            | TyData::Closure { .. }
            | TyData::ImplCallable { .. }
            | TyData::Dyn { .. }
            | TyData::OwnedDyn { .. }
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
        if name == "owned_dyn" || name == "box_new" {
            let (t, ctx_ast) = match explicit {
                Some([ast::GenericArg::Type(t)]) => (t, None),
                Some([ast::GenericArg::Type(t), ast::GenericArg::Type(c)]) => (t, Some(c)),
                _ => {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        span,
                        "`owned_dyn` requires one or two type arguments (`dyn Trait[, Context]`)",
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
                    "`owned_dyn` first type argument must be `dyn Trait`",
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
                self.error(diag::CALL_ARITY, span, "`owned_dyn` takes one argument");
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
                            "value does not satisfy trait `{trait_name}` required by `owned_dyn`"
                        ),
                    );
                    return Some(self.err_expr(span));
                }
            }
            let ok = self.types.intern(TyData::OwnedDyn {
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
                    op: IntrinsicOp::OwnedDynCreate,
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
            let callable = if let TyData::Closure {
                kind,
                params,
                result,
                ..
            }
            | TyData::ImplCallable {
                kind,
                params,
                result,
                ..
            } = self.types.data(body_ty).clone()
            {
                Some((
                    Some(match kind {
                        ClosureKind::Fn => ClosureCallMode::Shared,
                        ClosureKind::FnMut => ClosureCallMode::Mut,
                        ClosureKind::FnOnce => ClosureCallMode::Once,
                    }),
                    params,
                    result,
                ))
            } else if let TyData::Param(idx) = self.types.data(body_ty) {
                self.decl
                    .generics
                    .get(*idx as usize)
                    .and_then(|g| g.callable.clone())
                    .map(|(kind, params, result)| {
                        (
                            Some(match kind {
                                ClosureKind::Fn => ClosureCallMode::Shared,
                                ClosureKind::FnMut => ClosureCallMode::Mut,
                                ClosureKind::FnOnce => ClosureCallMode::Once,
                            }),
                            params,
                            result,
                        )
                    })
            } else if let TyData::FnPtr { params, result } = self.types.data(body_ty).clone() {
                Some((None, params, result))
            } else {
                None
            };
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
                },
                ty: cell_ref_ty,
                span,
            };
            let call_expr = match call_mode {
                Some(mode) => {
                    if mode == ClosureCallMode::Mut && is_place(&body_expr.kind) {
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
            let mutex_desc = self.types.intern(TyData::Desc(mutex_inner));
            let cell_expr = self.coerce_value(cell_expr, mutex_desc, cell_arg.span);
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
            let callable = if let TyData::Closure {
                kind,
                params,
                result,
                ..
            }
            | TyData::ImplCallable {
                kind,
                params,
                result,
                ..
            } = self.types.data(body_ty).clone()
            {
                Some((
                    Some(match kind {
                        ClosureKind::Fn => ClosureCallMode::Shared,
                        ClosureKind::FnMut => ClosureCallMode::Mut,
                        ClosureKind::FnOnce => ClosureCallMode::Once,
                    }),
                    params,
                    result,
                ))
            } else if let TyData::Param(idx) = self.types.data(body_ty) {
                self.decl
                    .generics
                    .get(*idx as usize)
                    .and_then(|g| g.callable.clone())
                    .map(|(kind, params, result)| {
                        (
                            Some(match kind {
                                ClosureKind::Fn => ClosureCallMode::Shared,
                                ClosureKind::FnMut => ClosureCallMode::Mut,
                                ClosureKind::FnOnce => ClosureCallMode::Once,
                            }),
                            params,
                            result,
                        )
                    })
            } else if let TyData::FnPtr { params, result } = self.types.data(body_ty).clone() {
                Some((None, params, result))
            } else {
                None
            };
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
                Some(mode) => {
                    if mode == ClosureCallMode::Mut && is_place(&body_expr.kind) {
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
            "bytes_new" => IntrinsicOp::ByteBufferNew,
            "bytes_reserve" => IntrinsicOp::ByteBufferReserve,
            "bytes_push" => IntrinsicOp::ByteBufferPush,
            "bytes_truncate" => IntrinsicOp::ByteBufferTruncate,
            "bytes_len" => IntrinsicOp::ByteBufferLen,
            "bytes_capacity" => IntrinsicOp::ByteBufferCapacity,
            "store_new" => IntrinsicOp::StoreNew,
            "store_reserve" => IntrinsicOp::StoreReserve,
            "store_push" => IntrinsicOp::StorePush,
            "store_pop" => IntrinsicOp::StorePop,
            "store_len" => IntrinsicOp::StoreLen,
            "store_capacity" => IntrinsicOp::StoreCapacity,
            "store_at" => IntrinsicOp::StoreBorrow {
                mutability: Mutability::Shared,
            },
            "store_at_mut" => IntrinsicOp::StoreBorrow {
                mutability: Mutability::Exclusive,
            },
            "store_view" => IntrinsicOp::StoreSliceBorrow {
                mutability: Mutability::Shared,
            },
            "store_view_mut" => IntrinsicOp::StoreSliceBorrow {
                mutability: Mutability::Exclusive,
            },
            "bytes_view" | "bytes_view_mut" => IntrinsicOp::ByteBufferBorrow,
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
            "thread_scope" => IntrinsicOp::ThreadScope,
            "task_create" | "task_create_owned" => IntrinsicOp::TaskCreate,
            "task_valid" => IntrinsicOp::TaskValid,
            "task_yield" => IntrinsicOp::TaskYield,
            "yield_now" => IntrinsicOp::YieldNow,
            "is_cancelled" => IntrinsicOp::AsyncIsCancelled,
            "task_poll" => IntrinsicOp::TaskPoll,
            "task_request_cancel" => IntrinsicOp::TaskRequestCancel,
            "task_poll_close" => IntrinsicOp::TaskPollClose,
            "task_finish_destroy" => IntrinsicOp::TaskFinishDestroy,
            "c_with_callback" => IntrinsicOp::ScopedCallback,
            "c_register" => IntrinsicOp::RegistrationStart,
            "registration_valid" => IntrinsicOp::RegistrationValid,
            "registration_close" => IntrinsicOp::RegistrationClose,
            "c_register_async" => IntrinsicOp::AsyncRegistrationStart,
            "async_registration_valid" => IntrinsicOp::AsyncRegistrationValid,
            "async_registration_request_close" => IntrinsicOp::AsyncRegistrationRequestClose,
            "async_registration_poll_close" => IntrinsicOp::AsyncRegistrationPollClose,
            "async_registration_finish_destroy" | "async_registration_finish_destroy_checked" => {
                IntrinsicOp::AsyncRegistrationFinishDestroy
            }
            _ => return None,
        };
        if matches!(
            op,
            IntrinsicOp::RegistrationStart
                | IntrinsicOp::AsyncRegistrationStart
                | IntrinsicOp::ScopedCallback
        ) && self.in_unsafe == 0
        {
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
        let u8_ty = self.types.int(IntTy::U8);
        let bool_ty = self.types.bool();
        let unit_ty = self.types.unit();
        let bytes_inner = self.types.intern(TyData::Opaque(OpaqueKind::ByteBuffer));
        let bytes_desc = self.types.intern(TyData::Desc(bytes_inner));
        let bytes_managed = self.types.intern(TyData::Managed(bytes_inner));

        if op == IntrinsicOp::TaskCreate {
            if arguments.is_empty() {
                self.error(
                    diag::CALL_ARITY,
                    span,
                    format!("`{name}` expects at least 1 argument"),
                );
                return Some(self.err_expr(span));
            }
            let res = self.types.fresh(VarKind::General);
            let param_tys: Vec<Ty> = (1..arguments.len())
                .map(|_| self.types.fresh(VarKind::General))
                .collect();
            let worker_expected = self.types.intern(TyData::FnPtr {
                params: param_tys.clone(),
                result: res,
            });
            let worker_raw = self.infer(&arguments[0].value);
            let worker = self.coerce_arg(worker_raw, worker_expected, arguments[0].span);
            let mut args = Vec::with_capacity(arguments.len());
            args.push(worker);
            for (a, pt) in arguments[1..].iter().zip(&param_tys) {
                let v = self.infer(&a.value);
                args.push(self.coerce_arg(v, *pt, a.span));
            }
            let full_context = match param_tys.as_slice() {
                [] => None,
                [single] => Some(*single),
                many => Some(self.types.intern(TyData::Tuple(many.to_vec()))),
            };
            let borrowed: Vec<Ty> = param_tys
                .iter()
                .copied()
                .filter(|t| self.ty_contains_ref(*t))
                .collect();
            let compact_context = match borrowed.as_slice() {
                [] => None,
                [single] => Some(*single),
                many => Some(self.types.intern(TyData::Tuple(many.to_vec()))),
            };
            let ret_shallow = self.types.shallow(self.ret_ty);
            let exp_task_ctx = if let TyData::ErrorUnion { ok, .. } =
                self.types.data(ret_shallow).clone()
                && let ok_s = self.types.shallow(ok)
                && let TyData::Managed(inner) = self.types.data(ok_s).clone()
                && let inner_s = self.types.shallow(inner)
                && let TyData::Opaque(OpaqueKind::Task { context, .. }) =
                    self.types.data(inner_s).clone()
            {
                context
            } else {
                None
            };
            let context = if let (Some(full), Some(exp)) = (full_context, exp_task_ctx)
                && self.types.can_unify(full, exp)
            {
                Some(full)
            } else {
                compact_context
            };
            let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                result: res,
                context,
            }));
            let ok = self.types.intern(TyData::Managed(inner));
            let err = if name == "task_create_owned" {
                let inputs_ty = self.types.intern(TyData::Tuple(param_tys));
                self.types.intern(TyData::Adt {
                    adt: AdtRef(6),
                    args: vec![inputs_ty],
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                })
            } else {
                self.types.intern(TyData::Adt {
                    adt: AdtRef(3),
                    args: Vec::new(),
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                })
            };
            let ret_ty = self.types.intern(TyData::ErrorUnion { ok, err });
            return Some(Expr {
                kind: ExprKind::Intrinsic { op, args },
                ty: ret_ty,
                span,
            });
        }

        if op == IntrinsicOp::ThreadScope {
            let [w_arg, c_arg, p_arg] = arguments else {
                self.error(diag::CALL_ARITY, span, "`thread_scope` expects 3 arguments");
                return Some(self.err_expr(span));
            };
            let w = self.infer(&w_arg.value);
            let c = self.infer(&c_arg.value);
            let p = self.infer(&p_arg.value);
            let cell_ty = self.types.fresh(VarKind::General);
            let r1 = self.types.fresh(VarKind::General);
            let w_expected = self.types.intern(TyData::FnPtr {
                params: vec![cell_ty],
                result: r1,
            });
            let w = self.coerce_arg(w, w_expected, w_arg.span);
            let c = self.coerce_arg(c, cell_ty, c_arg.span);
            let r2 = if let TyData::Closure { params, result, .. } =
                self.types.data(self.types.shallow(p.ty)).clone()
                && params.is_empty()
            {
                result
            } else {
                self.error(
                    diag::TYPE_MISMATCH,
                    p_arg.span,
                    "`thread_scope` third argument must be a 0-argument closure",
                );
                self.types.error()
            };
            let is_task_transfer =
                if let TyData::Managed(inner) = self.types.data(self.types.shallow(c.ty)) {
                    matches!(
                        self.types.data(self.types.shallow(*inner)),
                        TyData::Opaque(OpaqueKind::Task { .. })
                    )
                } else {
                    false
                };
            let ret_ty = if is_task_transfer {
                self.types.intern(TyData::Adt {
                    adt: AdtRef(7),
                    args: vec![cell_ty, r1, r2],
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                })
            } else {
                self.types.intern(TyData::Tuple(vec![bool_ty, r1, r2]))
            };
            return Some(Expr {
                kind: ExprKind::Intrinsic {
                    op,
                    args: vec![w, c, p],
                },
                ty: ret_ty,
                span,
            });
        }

        let (param_tys, ret_ty): (Vec<Ty>, Ty) = match op {
            IntrinsicOp::ByteBufferNew => (Vec::new(), bytes_managed),
            IntrinsicOp::ByteBufferReserve | IntrinsicOp::ByteBufferTruncate => {
                (vec![bytes_desc, i64_ty], bool_ty)
            }
            IntrinsicOp::ByteBufferPush => (vec![bytes_desc, u8_ty], bool_ty),
            IntrinsicOp::ByteBufferLen | IntrinsicOp::ByteBufferCapacity => {
                (vec![bytes_desc], i64_ty)
            }
            IntrinsicOp::StoreNew => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let managed = self.types.intern(TyData::Managed(inner));
                (Vec::new(), managed)
            }
            IntrinsicOp::StoreReserve => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                (vec![desc, i64_ty], bool_ty)
            }
            IntrinsicOp::StorePush => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                let res = self.types.intern(TyData::ErrorUnion {
                    ok: unit_ty,
                    err: elem,
                });
                (vec![desc, elem], res)
            }
            IntrinsicOp::StorePop => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                let res = self.types.intern(TyData::ErrorUnion {
                    ok: elem,
                    err: unit_ty,
                });
                (vec![desc], res)
            }
            IntrinsicOp::StoreLen | IntrinsicOp::StoreCapacity => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                (vec![desc], i64_ty)
            }
            IntrinsicOp::StoreBorrow { mutability } => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                let res = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: mutability == Mutability::Exclusive,
                    pointee: elem,
                });
                (vec![desc, i64_ty], res)
            }
            IntrinsicOp::StoreSliceBorrow { mutability } => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::OwnedStore(elem)));
                let desc = self.types.intern(TyData::Desc(inner));
                let slice_elem = self.types.intern(TyData::Slice(elem));
                let res = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: mutability == Mutability::Exclusive,
                    pointee: slice_elem,
                });
                (vec![desc], res)
            }
            IntrinsicOp::ByteBufferBorrow => {
                let slice_u8 = self.types.intern(TyData::Slice(u8_ty));
                let res = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: name == "bytes_view_mut",
                    pointee: slice_u8,
                });
                (vec![bytes_desc], res)
            }
            IntrinsicOp::MutexCreate => {
                let elem = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Mutex(elem)));
                let ok = self.types.intern(TyData::Managed(inner));
                let err = self.types.intern(TyData::Adt {
                    adt: AdtRef(5),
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
                let desc = self.types.intern(TyData::Desc(inner));
                let guard = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::MutexGuard(elem)));
                (vec![desc], guard)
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
            IntrinsicOp::TaskCreate => unreachable!("handled above"),
            IntrinsicOp::TaskValid => {
                let res = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                    result: res,
                    context: None,
                }));
                let desc = self.types.intern(TyData::Desc(inner));
                (vec![desc], bool_ty)
            }
            IntrinsicOp::TaskYield => {
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot suspend with `task_yield` inside a `defer` block",
                    );
                }
                (Vec::new(), unit_ty)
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
            IntrinsicOp::AsyncIsCancelled => (Vec::new(), self.types.bool()),
            IntrinsicOp::TaskPoll => {
                let res = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                    result: res,
                    context: None,
                }));
                let managed = self.types.intern(TyData::Managed(inner));
                let task_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: managed,
                });
                let ok = self.types.intern(TyData::Adt {
                    adt: AdtRef(2),
                    args: vec![res],
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                });
                let err = self.types.intern(TyData::Adt {
                    adt: AdtRef(4),
                    args: Vec::new(),
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                });
                (
                    vec![task_ref],
                    self.types.intern(TyData::ErrorUnion { ok, err }),
                )
            }
            IntrinsicOp::TaskRequestCancel => {
                let res = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                    result: res,
                    context: None,
                }));
                let managed = self.types.intern(TyData::Managed(inner));
                let task_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: managed,
                });
                (vec![task_ref], unit_ty)
            }
            IntrinsicOp::TaskPollClose => {
                let res = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                    result: res,
                    context: None,
                }));
                let managed = self.types.intern(TyData::Managed(inner));
                let task_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: managed,
                });
                let poll_unit = self.types.intern(TyData::Adt {
                    adt: AdtRef(2),
                    args: vec![unit_ty],
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                });
                (vec![task_ref], poll_unit)
            }
            IntrinsicOp::TaskFinishDestroy => {
                let res = self.types.fresh(VarKind::General);
                let inner = self.types.intern(TyData::Opaque(OpaqueKind::Task {
                    result: res,
                    context: None,
                }));
                let managed = self.types.intern(TyData::Managed(inner));
                (vec![managed], unit_ty)
            }
            IntrinsicOp::AsyncRegistrationStart => {
                let env = self.types.fresh(VarKind::General);
                let reg = self.types.fresh(VarKind::General);
                let req = self.types.fresh(VarKind::General);
                let drain = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncRegistration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                (vec![reg, req, drain, env], managed)
            }
            IntrinsicOp::AsyncRegistrationValid => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncRegistration(env)));
                let desc = self.types.intern(TyData::Desc(inner));
                (vec![desc], bool_ty)
            }
            IntrinsicOp::AsyncRegistrationRequestClose => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncRegistration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                let reg_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: managed,
                });
                (vec![reg_ref], unit_ty)
            }
            IntrinsicOp::AsyncRegistrationPollClose => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncRegistration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                let reg_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: true,
                    pointee: managed,
                });
                let poll_unit = self.types.intern(TyData::Adt {
                    adt: AdtRef(2),
                    args: vec![unit_ty],
                    regions: Vec::new(),
                    scope_addrs: Vec::new(),
                });
                (vec![reg_ref], poll_unit)
            }
            IntrinsicOp::AsyncRegistrationFinishDestroy => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncRegistration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                (vec![managed], unit_ty)
            }
            IntrinsicOp::RegistrationStart => {
                let env = self.types.fresh(VarKind::General);
                let reg = self.types.fresh(VarKind::General);
                let close = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::Registration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                (vec![reg, close, env], managed)
            }
            IntrinsicOp::RegistrationValid => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::Registration(env)));
                let desc = self.types.intern(TyData::Desc(inner));
                (vec![desc], bool_ty)
            }
            IntrinsicOp::RegistrationClose => {
                let env = self.types.fresh(VarKind::General);
                let inner = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::Registration(env)));
                let managed = self.types.intern(TyData::Managed(inner));
                (vec![managed], unit_ty)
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
            | IntrinsicOp::TaskScopeNew
            | IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::GoSpawn
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::SelectRace => return None,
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
                let TyData::FnPtr { params, result } = self.types.data(fn_ty).clone() else {
                    self.error(
                        diag::FFI_DECLARATION,
                        fn_arg.span,
                        "`c_callback` requires a non-capturing function name, not a closure or value",
                    );
                    return Some(self.err_expr(span));
                };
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

                let check_role = |this: &mut Self,
                                  e: &Expr,
                                  arg_span: Span,
                                  want: zil_ir::body::ForeignCallbackRole,
                                  label: &str| {
                    if let ExprKind::ForeignRef(fref) = e.kind {
                        if this.items.foreign(fref).callback_role != Some(want) {
                            this.error(
                                diag::FFI_DECLARATION,
                                arg_span,
                                format!(
                                    "`c_with_callback` {label} must declare `provides(scoped_callback_{label}())`"
                                ),
                            );
                        }
                    } else {
                        this.error(
                            diag::FFI_DECLARATION,
                            arg_span,
                            format!(
                                "`c_with_callback` {label} must be a direct `extern \"C\"` function with `scoped_callback_{label}()` role"
                            ),
                        );
                    }
                };
                check_role(
                    self,
                    &reg_expr,
                    reg_arg.span,
                    zil_ir::body::ForeignCallbackRole::ScopedRegister,
                    "register",
                );
                check_role(
                    self,
                    &close_expr,
                    close_arg.span,
                    zil_ir::body::ForeignCallbackRole::ScopedClose,
                    "close",
                );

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
                    if let TyData::Closure {
                        kind,
                        params,
                        result,
                        ..
                    } = self.types.data(f_ty).clone()
                    {
                        if kind == ClosureKind::FnOnce {
                            f_is_once = true;
                        } else if params.len() == 1 {
                            self.unify(params[0], i32_ty, f_arg.span);
                            self.unify(result, i32_ty, f_arg.span);
                            f_ok = true;
                        }
                    } else if let TyData::ImplCallable {
                        kind,
                        params,
                        result,
                        ..
                    } = self.types.data(f_ty).clone()
                    {
                        if kind == ClosureKind::FnOnce {
                            f_is_once = true;
                        } else if params.len() == 1 {
                            self.unify(params[0], i32_ty, f_arg.span);
                            self.unify(result, i32_ty, f_arg.span);
                            f_ok = true;
                        }
                    } else if let TyData::Param(idx) = self.types.data(f_ty) {
                        if let Some((kind, params, result)) = self
                            .decl
                            .generics
                            .get(*idx as usize)
                            .and_then(|g| g.callable.clone())
                        {
                            if kind == ClosureKind::FnOnce {
                                f_is_once = true;
                            } else if params.len() == 1 {
                                self.unify(params[0], i32_ty, f_arg.span);
                                self.unify(result, i32_ty, f_arg.span);
                                f_ok = true;
                            }
                        }
                    } else if let TyData::FnPtr { params, result } = self.types.data(f_ty).clone()
                        && params.len() == 1
                    {
                        self.unify(params[0], i32_ty, f_arg.span);
                        self.unify(result, i32_ty, f_arg.span);
                        f_ok = true;
                    }
                    if f_is_once {
                        self.error(
                            diag::TYPE_MISMATCH,
                            f_arg.span,
                            "`c_with_callback` callback must be `Fn` or `FnMut`, not `FnOnce`",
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
                if let TyData::Closure { params, result, .. }
                | TyData::ImplCallable { params, result, .. }
                | TyData::FnPtr { params, result } = self.types.data(body_ty).clone()
                {
                    if params.is_empty() {
                        self.unify(result, i32_ty, body_arg.span);
                        body_ok = true;
                    }
                } else if let TyData::Param(idx) = self.types.data(body_ty)
                    && let Some((_, params, result)) = self
                        .decl
                        .generics
                        .get(*idx as usize)
                        .and_then(|g| g.callable.clone())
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
            IntrinsicOp::TaskStart
            | IntrinsicOp::ManagedCreate
            | IntrinsicOp::OwnedDynCreate
            | IntrinsicOp::ThreadScope
            | IntrinsicOp::SyncInit => return None,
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
        if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = self.types.data(t)
            && args.len() == 1
        {
            return self.param_scope_region(args[0]);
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
        let param_tys: Vec<Ty> = decl.params.iter().map(|p| p.ty).collect();
        let result = decl.result;
        let region_count = decl.region_params.len();
        let result_scope_param = decl.result_scope_param;
        let placing_scope_params = decl.placing_scope_params.clone();
        let rec_n = usize::from(receiver.is_some());
        if param_tys.len() != arguments.len() + rec_n {
            self.error(
                diag::CALL_ARITY,
                span,
                format!(
                    "`{}` takes {} arguments, {} given",
                    decl.name,
                    param_tys.len().saturating_sub(rec_n),
                    arguments.len()
                ),
            );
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
            args.push(self.coerce_arg(rec, expected, rec_span));
        }
        for (p, a) in param_iter.zip(arguments) {
            let expected = self.types.subst(*p, &type_args);
            let expected = if scope_addrs.is_empty() {
                expected
            } else {
                self.types.subst_scope_addrs(expected, &scope_addrs)
            };
            let expected = self.types.erase_regions(expected);
            let value = self.infer_expected(&a.value, expected);
            let value = self.coerce_arg(value, expected, a.span);
            args.push(value);
        }
        let generics = self.items.func(f).generics.clone();
        for (g, a) in generics.iter().zip(type_args.iter()) {
            if let Some((want_k, wp, wr)) = &g.callable {
                let resolved = self.normalize(*a);
                let td = self.types.data(resolved).clone();
                if let TyData::Closure {
                    kind: got_k,
                    params: gp,
                    result: gr,
                    ..
                } = td
                {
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
                            let wp_sub = self.types.erase_regions(wp_sub);
                            let wp_sub = self.normalize(wp_sub);
                            self.unify(*gp_ty, wp_sub, span);
                        }
                        let wr_sub = self.types.subst(*wr, &type_args);
                        let wr_sub = self.types.erase_regions(wr_sub);
                        let wr_sub = self.normalize(wr_sub);
                        self.unify(gr, wr_sub, span);
                    }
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
            let mut region_map: Vec<Option<u32>> =
                bindings.into_iter().map(Option::flatten).collect();
            for (i, opt_rs) in resolved_scopes.iter().enumerate() {
                if region_map[i].is_none()
                    && let Some(rs) = opt_rs
                    && rs.region.is_some()
                {
                    region_map[i] = rs.region;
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
