use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn call(
        &mut self,
        callee: &ast::Expr,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        self.call_with_expected(callee, arguments, None, span)
    }

    fn restore_hidden_locals(&mut self, saved_hidden: Vec<(String, Option<LocalId>)>) {
        for (key, prev) in saved_hidden.into_iter().rev() {
            if let Some(old) = prev {
                self.hidden_pipe_locals.insert(key, old);
            } else {
                self.hidden_pipe_locals.remove(&key);
            }
        }
    }

    fn is_static_callee_target(&self, expr: &ast::Expr) -> bool {
        if let ast::ExprKind::Group(inner) = &expr.kind {
            return self.is_static_callee_target(inner);
        }
        if let Some(path) = Self::expr_path(expr)
            && !self.path_is_value(&path)
        {
            return true;
        }
        if let ast::ExprKind::TypeApply { callee, .. } = &expr.kind {
            return self.is_static_callee_target(callee);
        }
        false
    }

    fn hoist_spread_value(
        &mut self,
        expr: &ast::Expr,
        prefix: &str,
        mutable: bool,
        stmts: &mut Vec<Stmt>,
        saved_hidden: &mut Vec<(String, Option<LocalId>)>,
    ) -> ast::Expr {
        let inferred = self.infer(expr);
        let ty = inferred.ty;
        let local = self.declare_hidden(prefix, ty, mutable, expr.span);
        stmts.push(Stmt::Let {
            pattern: Pat {
                kind: PatKind::Binding(local),
                ty,
                span: expr.span,
            },
            init: inferred,
        });
        let synth_key = format!("\0{prefix}_{}", local.0);
        let prev = self.hidden_pipe_locals.insert(synth_key.clone(), local);
        saved_hidden.push((synth_key.clone(), prev));
        ast::Expr {
            kind: ast::ExprKind::Name(synth_key),
            span: expr.span,
            semantic: expr.semantic,
        }
    }

    fn hoist_spread_place(
        &mut self,
        expr: &ast::Expr,
        stmts: &mut Vec<Stmt>,
        saved_hidden: &mut Vec<(String, Option<LocalId>)>,
    ) -> ast::Expr {
        if let ast::ExprKind::Group(inner) = &expr.kind {
            return self.hoist_spread_place(inner, stmts, saved_hidden);
        }
        if matches!(
            &expr.kind,
            ast::ExprKind::Name(_) | ast::ExprKind::ReceiverMember(_)
        ) {
            return expr.clone();
        }
        if let ast::ExprKind::Member { object, member } = &expr.kind {
            let hoisted_obj = self.hoist_spread_place(object, stmts, saved_hidden);
            return ast::Expr {
                kind: ast::ExprKind::Member {
                    object: Box::new(hoisted_obj),
                    member: member.clone(),
                },
                span: expr.span,
                semantic: expr.semantic,
            };
        }
        if let ast::ExprKind::Index { object, index } = &expr.kind {
            let hoisted_obj = self.hoist_spread_place(object, stmts, saved_hidden);
            let hoisted_idx =
                self.hoist_spread_value(index, "__spread_idx", false, stmts, saved_hidden);
            return ast::Expr {
                kind: ast::ExprKind::Index {
                    object: Box::new(hoisted_obj),
                    index: Box::new(hoisted_idx),
                },
                span: expr.span,
                semantic: expr.semantic,
            };
        }
        if let ast::ExprKind::Deref { expr: inner } = &expr.kind {
            let hoisted_inner = self.hoist_spread_place(inner, stmts, saved_hidden);
            return ast::Expr {
                kind: ast::ExprKind::Deref {
                    expr: Box::new(hoisted_inner),
                },
                span: expr.span,
                semantic: expr.semantic,
            };
        }
        self.hoist_spread_value(expr, "__spread_recv", true, stmts, saved_hidden)
    }

    fn hoist_spread_callee(
        &mut self,
        callee: &ast::Expr,
        stmts: &mut Vec<Stmt>,
        saved_hidden: &mut Vec<(String, Option<LocalId>)>,
    ) -> ast::Expr {
        if let ast::ExprKind::Group(inner) = &callee.kind {
            return self.hoist_spread_callee(inner, stmts, saved_hidden);
        }
        if let ast::ExprKind::TypeApply {
            callee: inner,
            arguments: type_args,
        } = &callee.kind
        {
            let hoisted = self.hoist_spread_callee(inner, stmts, saved_hidden);
            return ast::Expr {
                kind: ast::ExprKind::TypeApply {
                    callee: Box::new(hoisted),
                    arguments: type_args.clone(),
                },
                span: callee.span,
                semantic: callee.semantic,
            };
        }
        if self.is_static_callee_target(callee) {
            return callee.clone();
        }
        if let ast::ExprKind::Member { object, member } = &callee.kind {
            if self.is_static_callee_target(object) {
                return callee.clone();
            }
            let hoisted_obj = self.hoist_spread_place(object, stmts, saved_hidden);
            return ast::Expr {
                kind: ast::ExprKind::Member {
                    object: Box::new(hoisted_obj),
                    member: member.clone(),
                },
                span: callee.span,
                semantic: callee.semantic,
            };
        }
        self.hoist_spread_place(callee, stmts, saved_hidden)
    }

    fn call_with_spread_arguments(
        &mut self,
        callee: &ast::Expr,
        arguments: &[ast::Argument],
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let mut stmts: Vec<Stmt> = Vec::new();
        let mut saved_hidden: Vec<(String, Option<LocalId>)> = Vec::new();
        let mut expanded: Vec<ast::Argument> = Vec::new();

        // Preserve left-to-right receiver/callee-before-arguments evaluation order.
        let hoisted_callee = self.hoist_spread_callee(callee, &mut stmts, &mut saved_hidden);

        for arg in arguments {
            let val_expr = self.infer(&arg.value);
            if arg.spread {
                let vt = self.normalize(val_expr.ty);
                let elem_tys = if let TyData::Tuple(elems) = self.types.data(vt).clone() {
                    elems
                } else if matches!(self.types.data(vt), TyData::Error) {
                    self.restore_hidden_locals(saved_hidden);
                    return self.err_expr(span);
                } else {
                    self.error(
                        diag::SPREAD_NOT_TUPLE,
                        arg.span,
                        "spread argument `...expr` requires a tuple expression",
                    );
                    self.restore_hidden_locals(saved_hidden);
                    return self.err_expr(span);
                };
                let spread_local = self.declare_hidden("__spread", vt, false, arg.span);
                stmts.push(Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(spread_local),
                        ty: vt,
                        span: arg.span,
                    },
                    init: val_expr,
                });
                let synth_key = format!("\0spread_{}", spread_local.0);
                let prev = self
                    .hidden_pipe_locals
                    .insert(synth_key.clone(), spread_local);
                saved_hidden.push((synth_key.clone(), prev));
                for idx in 0..elem_tys.len() {
                    expanded.push(ast::Argument {
                        spread: false,
                        ghost: arg.ghost,
                        value: ast::Expr {
                            kind: ast::ExprKind::Member {
                                object: Box::new(ast::Expr {
                                    kind: ast::ExprKind::Name(synth_key.clone()),
                                    span: arg.span,
                                    semantic: arg.value.semantic,
                                }),
                                member: ast::MemberName::TupleIndex(idx as u32),
                            },
                            span: arg.span,
                            semantic: arg.value.semantic,
                        },
                        span: arg.span,
                    });
                }
            } else {
                let arg_ty = val_expr.ty;
                let arg_local = self.declare_hidden("__spread_arg", arg_ty, false, arg.span);
                stmts.push(Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(arg_local),
                        ty: arg_ty,
                        span: arg.span,
                    },
                    init: val_expr,
                });
                let synth_key = format!("\0spread_arg_{}", arg_local.0);
                let prev = self.hidden_pipe_locals.insert(synth_key.clone(), arg_local);
                saved_hidden.push((synth_key.clone(), prev));
                expanded.push(ast::Argument {
                    spread: false,
                    ghost: arg.ghost,
                    value: ast::Expr {
                        kind: ast::ExprKind::Name(synth_key),
                        span: arg.span,
                        semantic: arg.value.semantic,
                    },
                    span: arg.span,
                });
            }
        }

        let call_expr = self.call_with_expected(&hoisted_callee, &expanded, expected, span);
        self.restore_hidden_locals(saved_hidden);
        let ty = call_expr.ty;
        stmts.push(Stmt::Expr(call_expr));
        Expr {
            kind: ExprKind::Block(stmts),
            ty,
            span,
        }
    }

    pub(super) fn call_with_expected(
        &mut self,
        callee: &ast::Expr,
        arguments: &[ast::Argument],
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        if arguments.iter().any(|a| a.spread) {
            return self.call_with_spread_arguments(callee, arguments, expected, span);
        }
        let (callee, explicit) =
            if let ast::ExprKind::TypeApply { callee, arguments } = &callee.kind {
                (callee.as_ref(), Some(arguments))
            } else {
                (callee, None)
            };
        // `Pool.new()` / `Pool::<T>.new()`
        if explicit.is_none()
            && let ast::ExprKind::Member {
                object,
                member: ast::MemberName::Name(mname),
            } = &callee.kind
            && mname == "new"
        {
            let pool_elem = if matches!(&object.kind, ast::ExprKind::Name(n) if n == "Pool")
                && self.lookup_local("Pool").is_none()
            {
                Some(self.types.fresh(VarKind::General))
            } else if let ast::ExprKind::TypeApply {
                callee: host_callee,
                arguments: host_type_args,
            } = &object.kind
                && matches!(&host_callee.kind, ast::ExprKind::Name(n) if n == "Pool")
                && self.lookup_local("Pool").is_none()
            {
                if let [ast::GenericArg::Type(t)] = host_type_args.as_slice() {
                    Some(self.resolve_written(t))
                } else {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        object.span,
                        "`Pool.<T>.new()` requires 1 type argument",
                    );
                    return self.err_expr(span);
                }
            } else {
                None
            };
            if let Some(elem_ty) = pool_elem {
                if !arguments.is_empty() {
                    self.error(diag::CALL_ARITY, span, "`Pool.new()` takes 0 arguments");
                    return self.err_expr(span);
                }
                let ty = self.types.intern(TyData::Opaque(OpaqueKind::Pool(elem_ty)));
                return Expr {
                    kind: ExprKind::PoolNew,
                    ty,
                    span,
                };
            }
            let vec_elem = if matches!(&object.kind, ast::ExprKind::Name(n) if n == "Vec")
                && self.lookup_local("Vec").is_none()
            {
                Some(self.types.fresh(VarKind::General))
            } else if let ast::ExprKind::TypeApply {
                callee: host_callee,
                arguments: host_type_args,
            } = &object.kind
                && matches!(&host_callee.kind, ast::ExprKind::Name(n) if n == "Vec")
                && self.lookup_local("Vec").is_none()
            {
                if let [ast::GenericArg::Type(t)] = host_type_args.as_slice() {
                    Some(self.resolve_written(t))
                } else {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        object.span,
                        "`Vec.<T>.new()` requires 1 type argument",
                    );
                    return self.err_expr(span);
                }
            } else {
                None
            };
            if let Some(elem_ty) = vec_elem {
                if !arguments.is_empty() {
                    self.error(diag::CALL_ARITY, span, "`Vec.new()` takes 0 arguments");
                    return self.err_expr(span);
                }
                let ty = self.types.intern(TyData::Opaque(OpaqueKind::Vec(elem_ty)));
                return Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::VecNew,
                        args: Vec::new(),
                    },
                    ty,
                    span,
                };
            }
            let cell_elem = if matches!(&object.kind, ast::ExprKind::Name(n) if n == "Cell")
                && self.lookup_local("Cell").is_none()
            {
                Some(self.types.fresh(VarKind::General))
            } else if let ast::ExprKind::TypeApply {
                callee: host_callee,
                arguments: host_type_args,
            } = &object.kind
                && matches!(&host_callee.kind, ast::ExprKind::Name(n) if n == "Cell")
                && self.lookup_local("Cell").is_none()
            {
                if let [ast::GenericArg::Type(t)] = host_type_args.as_slice() {
                    Some(self.resolve_written(t))
                } else {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        object.span,
                        "`Cell.<T>.new(v)` requires 1 type argument",
                    );
                    return self.err_expr(span);
                }
            } else {
                None
            };
            if let Some(elem_ty) = cell_elem {
                let [v_arg] = arguments else {
                    self.error(diag::CALL_ARITY, span, "`Cell.new(v)` expects 1 argument");
                    return self.err_expr(span);
                };
                let val = self.infer_expected(&v_arg.value, elem_ty);
                let val = self.coerce_value(val, elem_ty, v_arg.span);
                let ty = self.types.intern(TyData::Opaque(OpaqueKind::Cell(elem_ty)));
                return Expr {
                    kind: ExprKind::CellNew {
                        value: Box::new(val),
                    },
                    ty,
                    span,
                };
            }
            let atomic_kind = if let ast::ExprKind::Name(n) = &object.kind
                && self.lookup_local(n).is_none()
            {
                match n.as_str() {
                    "AtomicI32" => Some((zil_ir::body::SyncCellKind::I32, IntTy::I32)),
                    "AtomicI64" => Some((zil_ir::body::SyncCellKind::I64, IntTy::I64)),
                    "AtomicUsize" => Some((zil_ir::body::SyncCellKind::Usize, IntTy::Usize)),
                    _ => None,
                }
            } else {
                None
            };
            if let Some((cell_kind, int_ty)) = atomic_kind {
                let [v_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "`Atomic*.new(v)` expects 1 argument",
                    );
                    return self.err_expr(span);
                };
                let elem_ty = self.types.intern(TyData::Int(int_ty));
                let val = self.infer_expected(&v_arg.value, elem_ty);
                let val = self.coerce_arg(val, elem_ty, v_arg.span);
                let ty = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::SyncCell(cell_kind)));
                return Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::SyncInit,
                        args: vec![val],
                    },
                    ty,
                    span,
                };
            }
            let is_task_group = (matches!(&object.kind, ast::ExprKind::Name(n) if n == "TaskGroup")
                && self.lookup_local("TaskGroup").is_none())
                || Self::expr_path(object).is_some_and(|p| {
                    (p == ["task", "Group"] || p == ["std", "task", "Group"])
                        && !self.path_is_value(&p)
                });
            if is_task_group {
                let [cap_arg] = arguments else {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        "`TaskGroup.new(capacity)` expects 1 argument",
                    );
                    return self.err_expr(span);
                };
                let i64_ty = self.types.intern(TyData::Int(IntTy::I64));
                let cap = self.infer_expected(&cap_arg.value, i64_ty);
                let cap = self.coerce_arg(cap, i64_ty, cap_arg.span);
                let ty = self
                    .types
                    .intern(TyData::Opaque(OpaqueKind::AsyncTaskGroup));
                return Expr {
                    kind: ExprKind::Intrinsic {
                        op: IntrinsicOp::TaskGroupNew,
                        args: vec![cap],
                    },
                    ty,
                    span,
                };
            }
        }
        // `task.try_reserve(f)` / `std.task.try_reserve(f)` / `task_try_reserve(f)` (`spec/async.md §4.5`)
        if explicit.is_none()
            && Self::expr_path(callee).is_some_and(|p| {
                (p == ["task", "try_reserve"]
                    || p == ["std", "task", "try_reserve"]
                    || p == ["task_try_reserve"])
                    && !self.path_is_value(&p)
            })
        {
            return self.infer_try_reserve(None, arguments, span);
        }
        // Explicit generic enum variant call: `Option::<u8>.None()`, `Option::<u8>.Some(x)`.
        if explicit.is_none()
            && let ast::ExprKind::Member {
                object,
                member: ast::MemberName::Name(variant),
            } = &callee.kind
            && let ast::ExprKind::TypeApply {
                callee: enum_callee,
                arguments: enum_type_args,
            } = &object.kind
            && let Some(enum_path) = Self::expr_path(enum_callee).filter(|p| !self.path_is_value(p))
            && let Some(adt) =
                self.items
                    .resolve_adt_of(self.current_module, &enum_path, self.types)
            && self.items.adt(adt).kind == AdtKind::Enum
            && let Some(v_idx) = self.items.adt(adt).variant_named(variant)
        {
            let v = &self.items.adt(adt).variants[v_idx as usize];
            let shape_ok = v.shape == VariantShape::Tuple
                || (v.shape == VariantShape::Unit && arguments.is_empty());
            if !shape_ok || v.fields.len() != arguments.len() {
                self.error(
                    diag::ENUM_ARITY,
                    span,
                    "the arguments do not match the variant's fields",
                );
                return self.err_expr(span);
            }
            let expected_n = self.items.adt(adt).generics.len();
            let mut explicit_tys = Vec::new();
            for g in enum_type_args {
                match g {
                    ast::GenericArg::Type(t) => explicit_tys.push(self.resolve_written(t)),
                    ast::GenericArg::Scope(_) => {}
                    ast::GenericArg::Const(expr) => {
                        explicit_tys.push(self.resolve_const_generic_arg(expr));
                    }
                    ast::GenericArg::AssociatedBinding(_) => {
                        self.unsupported("non-type generic arguments", span);
                        explicit_tys.push(self.types.error());
                    }
                }
            }
            let args = if explicit_tys.is_empty() {
                self.fresh_args(adt)
            } else if explicit_tys.len() != expected_n {
                self.error(diag::TYPE_ARGUMENT, span, "wrong number of type arguments");
                self.fresh_args(adt)
            } else {
                explicit_tys
            };
            let mut fields = Vec::new();
            for (i, a) in arguments.iter().enumerate() {
                let value = self.infer(&a.value);
                let ft = self.field_ty(adt, v_idx, i as u32, &args);
                let value = self.coerce_value_with(
                    value,
                    ft,
                    a.span,
                    ExpectedOrigin::VariantArg {
                        adt,
                        variant: v_idx,
                        field_idx: i as u32,
                    },
                );
                fields.push(value);
            }
            let ty = self.adt_ty(adt, &args);
            return Expr {
                kind: ExprKind::Adt {
                    adt,
                    variant: v_idx,
                    args,
                    fields,
                    eval_order: Vec::new(),
                },
                ty,
                span,
            };
        }
        // Static method call with explicit host generics: `Host::<T>.method::<U>(args...)`.
        if let ast::ExprKind::Member {
            object,
            member: ast::MemberName::Name(mname),
        } = &callee.kind
            && let ast::ExprKind::TypeApply {
                callee: host_callee,
                arguments: host_type_args,
            } = &object.kind
            && let Some(host_path) = Self::expr_path(host_callee).filter(|p| !self.path_is_value(p))
            && let Some(adt) =
                self.items
                    .resolve_adt_of(self.current_module, &host_path, self.types)
        {
            if let Some(method) = self.items.adt(adt).method_named(mname).cloned() {
                if !method.public && self.current_module != self.items.adt(adt).module {
                    let mut d = diag::error(
                        "E-VISIBILITY",
                        span,
                        format!(
                            "method `{mname}` on `{}` is private",
                            self.items.adt(adt).name
                        ),
                    )
                    .with_reason("private_member")
                    .with_origin(zil_base::DiagnosticOrigin::RootCause);
                    d.relate(
                        zil_base::DiagnosticRole::DefinedHere,
                        Some(self.items.func(method.fn_ref).ast.span),
                        None,
                        format!("private method `{mname}` declared here"),
                    );
                    self.diags.push(d);
                    return self.err_expr(span);
                }
                let Some(mut full_args) = self.resolve_explicit_type_args(
                    Some(host_type_args.as_slice()),
                    method.host_generic_count,
                    object.span,
                ) else {
                    return self.err_expr(span);
                };
                let method_n = self
                    .items
                    .func(method.fn_ref)
                    .generics
                    .len()
                    .saturating_sub(method.host_generic_count);
                let Some(method_args) =
                    self.resolve_explicit_type_args(explicit.map(Vec::as_slice), method_n, span)
                else {
                    return self.err_expr(span);
                };
                full_args.extend(method_args);
                return self.direct_call_with_args(method.fn_ref, full_args, None, arguments, span);
            }
            let expected_host_n = self.items.adt(adt).generics.len();
            if let Some(host_args) = self.resolve_explicit_type_args(
                Some(host_type_args.as_slice()),
                expected_host_n,
                object.span,
            ) {
                let host_adt_ty = self.adt_ty(adt, &host_args);
                let host_ty = host_adt_ty;
                if let Some((method, impl_args)) =
                    self.items.inherent_impls.iter().find_map(|imp| {
                        let impl_args = self.items.match_inherent_impl(imp, host_ty, self.types)?;
                        imp.methods
                            .iter()
                            .find(|m| m.name == *mname)
                            .cloned()
                            .map(|m| (m, impl_args))
                    })
                {
                    if !method.public && self.current_module != method.module {
                        let mut d = diag::error(
                            "E-VISIBILITY",
                            span,
                            format!(
                                "method `{mname}` on `{}` is private",
                                self.items.adt(adt).name
                            ),
                        )
                        .with_reason("private_member")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        d.relate(
                            zil_base::DiagnosticRole::DefinedHere,
                            Some(self.items.func(method.fn_ref).ast.span),
                            None,
                            format!("private method `{mname}` declared here"),
                        );
                        self.diags.push(d);
                        return self.err_expr(span);
                    }
                    let method_n = self
                        .items
                        .func(method.fn_ref)
                        .generics
                        .len()
                        .saturating_sub(method.impl_generic_count);
                    let Some(method_args) = self.resolve_explicit_type_args(
                        explicit.map(Vec::as_slice),
                        method_n,
                        span,
                    ) else {
                        return self.err_expr(span);
                    };
                    let mut full_args = impl_args;
                    full_args.extend(method_args);
                    return self.direct_call_with_args(
                        method.fn_ref,
                        full_args,
                        None,
                        arguments,
                        span,
                    );
                }
                if explicit.is_none()
                    && let Some((tr_ref, method_idx, tr_args, m_params, m_result, m_requires_trust)) =
                        self.items.trait_impls.iter().find_map(|imp| {
                            let impl_args = self.items.match_impl(imp, host_ty, self.types)?;
                            let tr = self.items.trait_decl(imp.trait_ref);
                            tr.methods
                                .iter()
                                .enumerate()
                                .find(|(_, m)| m.name == *mname)
                                .map(|(mi, m)| {
                                    let resolved_targs: Vec<Ty> = imp
                                        .trait_args
                                        .iter()
                                        .map(|t| self.types.subst(*t, &impl_args))
                                        .collect();
                                    (
                                        imp.trait_ref,
                                        mi as u32,
                                        resolved_targs,
                                        m.params.clone(),
                                        m.result,
                                        m.requires_trust,
                                    )
                                })
                        })
                {
                    if m_requires_trust && self.in_unsafe == 0 {
                        self.error(
                            diag::TRUST_REQUIRED,
                            span,
                            format!(
                                "calling `with trust` trait method `{mname}` requires a `trust {{ ... }}` block"
                            ),
                        );
                    }
                    if arguments.len() != m_params.len() {
                        self.error(
                            diag::CALL_ARITY,
                            span,
                            format!(
                                "`{}.{mname}` expects {} argument(s), found {}",
                                host_path.join("."),
                                m_params.len(),
                                arguments.len()
                            ),
                        );
                        return self.err_expr(span);
                    }
                    let mut args = Vec::with_capacity(arguments.len());
                    for (idx, (a, pt)) in arguments.iter().zip(&m_params).enumerate() {
                        let expected = self.types.subst_with_self(*pt, &tr_args, host_ty);
                        let expected = self.items.normalize_ty(expected, self.types);
                        let v = self.infer(&a.value);
                        args.push(self.coerce_arg_with(
                            v,
                            expected,
                            a.span,
                            ExpectedOrigin::TraitMethodArg {
                                trait_ref: tr_ref,
                                method_idx,
                                param_idx: idx as u32,
                            },
                        ));
                    }
                    let ret = self.types.subst_with_self(m_result, &tr_args, host_ty);
                    let ret = self.items.normalize_ty(ret, self.types);
                    return Expr {
                        kind: ExprKind::TraitCall {
                            trait_ref: tr_ref,
                            trait_args: tr_args,
                            method_args: Vec::new(),
                            self_ty: host_ty,
                            method: mname.clone(),
                            args,
                        },
                        ty: ret,
                        span,
                    };
                }
            }
        }
        if let Some(path) = Self::expr_path(callee).filter(|p| !self.path_is_value(p)) {
            if let [name] = path.as_slice()
                && scalar_type(name).is_some()
                && explicit.is_none()
            {
                let target = self
                    .types
                    .intern(scalar_type(name).unwrap_or(TyData::Error));
                let [arg] = arguments else {
                    self.error(diag::CALL_ARITY, span, "a conversion takes one argument");
                    return self.err_expr(span);
                };
                let operand = self.infer(&arg.value);
                let operand = self.scalar_read(operand);
                return Expr {
                    kind: ExprKind::Convert {
                        operand: Box::new(operand),
                    },
                    ty: target,
                    span,
                };
            }
            if let Some(item) = self.items.lookup_item(self.current_module, &path) {
                match item {
                    ItemRef::Fn(f) => {
                        return self.direct_call(f, explicit.map(Vec::as_slice), arguments, span);
                    }
                    ItemRef::Foreign(f) => {
                        if explicit.is_some() {
                            self.error(
                                diag::TYPE_ARGUMENT,
                                span,
                                "extern \"C\" functions take no type arguments",
                            );
                        }
                        return self.foreign_call(f, arguments, span);
                    }
                    ItemRef::Const(_) => {
                        self.error(
                            diag::ENUM_VARIANT,
                            span,
                            "a constant cannot be called directly",
                        );
                        return self.err_expr(span);
                    }
                    ItemRef::Adt(_) | ItemRef::Trait(_) | ItemRef::TypeAlias(_, _) => {
                        self.error(diag::ENUM_VARIANT, span, "a type cannot be called directly");
                        return self.err_expr(span);
                    }
                }
            }
            // Pre-imported `Some(v)` / `Some.<T>(v)` / `None()` Option constructors.
            if path.len() == 1 && (path[0] == "Some" || path[0] == "None") {
                let v_idx = if path[0] == "Some" { 1u32 } else { 0u32 };
                let expected_arity = if v_idx == 1 { 1usize } else { 0usize };
                if arguments.len() != expected_arity {
                    self.error(
                        diag::ENUM_ARITY,
                        span,
                        "the arguments do not match the variant's fields",
                    );
                    return self.err_expr(span);
                }
                let mut args = if let Some(exp_g) = explicit {
                    if exp_g.len() != 1 {
                        self.error(
                            diag::TYPE_ARGUMENT,
                            span,
                            "`Option` constructor expects 1 type argument",
                        );
                        self.fresh_args(AdtRef(0))
                    } else {
                        match &exp_g[0] {
                            ast::GenericArg::Type(t) => vec![self.resolve_written(t)],
                            ast::GenericArg::Scope(_)
                            | ast::GenericArg::Const(_)
                            | ast::GenericArg::AssociatedBinding(_) => {
                                self.unsupported("non-type generic arguments", span);
                                vec![self.types.error()]
                            }
                        }
                    }
                } else {
                    self.fresh_args(AdtRef(0))
                };
                if explicit.is_none()
                    && let Some(exp) = expected
                    && let Some(exp_args) = self.expected_adt_args_for(AdtRef(0), exp)
                {
                    args = exp_args;
                }
                let mut fields = Vec::with_capacity(arguments.len());
                for (i, a) in arguments.iter().enumerate() {
                    let ft = self.field_ty(AdtRef(0), v_idx, i as u32, &args);
                    let value = self.infer_expected(&a.value, ft);
                    let value = self.coerce_value(value, ft, a.span);
                    fields.push(value);
                }
                let ty = self.adt_ty(AdtRef(0), &args);
                return Expr {
                    kind: ExprKind::Adt {
                        adt: AdtRef(0),
                        variant: v_idx,
                        args,
                        fields,
                        eval_order: Vec::new(),
                    },
                    ty,
                    span,
                };
            }
            if path.len() >= 2 && explicit.is_none() {
                let (enum_path, variant) = (&path[..path.len() - 1], &path[path.len() - 1]);
                let resolved_enum = if enum_path == ["Self"]
                    && let Some(self_ty) = self.current_self_ty
                    && let TyData::Adt { adt, .. } = *self.types.data(self.types.shallow(self_ty))
                    && self.items.adt(adt).kind == AdtKind::Enum
                {
                    Some(adt)
                } else {
                    self.items
                        .resolve_adt_of(self.current_module, enum_path, self.types)
                        .filter(|&adt| self.items.adt(adt).kind == AdtKind::Enum)
                };
                if let Some(adt) = resolved_enum
                    && let Some(v_idx) = self.items.adt(adt).variant_named(variant)
                {
                    let v = &self.items.adt(adt).variants[v_idx as usize];
                    let shape_ok = v.shape == VariantShape::Tuple
                        || (v.shape == VariantShape::Unit && arguments.is_empty());
                    if !shape_ok || v.fields.len() != arguments.len() {
                        self.error(
                            diag::ENUM_ARITY,
                            span,
                            "the arguments do not match the variant's fields",
                        );
                        return self.err_expr(span);
                    }
                    let args = expected
                        .and_then(|exp| self.expected_adt_args_for(adt, exp))
                        .unwrap_or_else(|| self.fresh_args(adt));
                    let adt_generic_bounds = self.items.adt(adt).generic_bounds.clone();
                    let saved_callable_hints =
                        self.push_callable_var_hints(&adt_generic_bounds, &args, &[]);
                    let mut fields = Vec::new();
                    for (i, a) in arguments.iter().enumerate() {
                        let ft = self.field_ty(adt, v_idx, i as u32, &args);
                        let value = self.infer_expected(&a.value, ft);
                        let value = self.coerce_value(value, ft, a.span);
                        fields.push(value);
                    }
                    self.callable_var_hints.truncate(saved_callable_hints);
                    let ty = self.adt_ty(adt, &args);
                    return Expr {
                        kind: ExprKind::Adt {
                            adt,
                            variant: v_idx,
                            args,
                            fields,
                            eval_order: Vec::new(),
                        },
                        ty,
                        span,
                    };
                }
            }
            if path.len() >= 2 {
                let (host_path, mname) = (&path[..path.len() - 1], &path[path.len() - 1]);
                let resolved_host = if host_path == ["Self"]
                    && let Some(self_ty) = self.current_self_ty
                    && let TyData::Adt { adt, args, .. } =
                        self.types.data(self.types.shallow(self_ty)).clone()
                {
                    Some((adt, Some(args)))
                } else {
                    self.items
                        .resolve_adt_of(self.current_module, host_path, self.types)
                        .map(|adt| (adt, None))
                };
                if let Some((adt, self_args)) = resolved_host
                    && let Some(method) = self.items.adt(adt).method_named(mname).cloned()
                {
                    if !method.public && self.current_module != self.items.adt(adt).module {
                        self.error(
                            "E-VISIBILITY",
                            span,
                            format!(
                                "method `{mname}` on `{}` is private",
                                self.items.adt(adt).name
                            ),
                        );
                        return self.err_expr(span);
                    }
                    let mut full_args = match self_args {
                        Some(args) => args,
                        None => (0..method.host_generic_count)
                            .map(|_| self.types.fresh(VarKind::General))
                            .collect(),
                    };
                    let method_n = self
                        .items
                        .func(method.fn_ref)
                        .generics
                        .len()
                        .saturating_sub(method.host_generic_count);
                    let Some(method_args) = self.resolve_explicit_type_args(
                        explicit.map(Vec::as_slice),
                        method_n,
                        span,
                    ) else {
                        return self.err_expr(span);
                    };
                    full_args.extend(method_args);
                    return self.direct_call_with_args(
                        method.fn_ref,
                        full_args,
                        None,
                        arguments,
                        span,
                    );
                }
                // Static inherent impl method call: `Type.fn(...)`, `Self.fn(...)`, `i64.fn(...)`.
                let exact_host_ty: Option<Ty> = if host_path == ["Self"] {
                    self.current_self_ty.map(|t| self.types.shallow(t))
                } else if let [scalar_name] = host_path
                    && let Some(scalar) = scalar_type(scalar_name)
                {
                    Some(self.types.intern(scalar))
                } else if let Some(ItemRef::TypeAlias(ta_mod, ta_idx)) =
                    self.items.lookup_item(self.current_module, host_path)
                {
                    Some(self.items.modules[ta_mod.0 as usize].type_aliases[ta_idx as usize].1)
                } else {
                    None
                };
                let bare_host_adt = if exact_host_ty.is_none() {
                    self.items
                        .resolve_adt_of(self.current_module, host_path, self.types)
                } else {
                    None
                };
                let found_inherent = if let Some(host_ty) = exact_host_ty {
                    self.items.inherent_impls.iter().find_map(|imp| {
                        let impl_args = self.items.match_inherent_impl(imp, host_ty, self.types)?;
                        imp.methods
                            .iter()
                            .find(|m| m.name == *mname)
                            .cloned()
                            .map(|m| (m, impl_args))
                    })
                } else if let Some(adt) = bare_host_adt {
                    self.items.inherent_impls.iter().find_map(|imp| {
                        let target_matches = match *self.types.data(imp.target) {
                            TyData::Adt { adt: imp_adt, .. } => imp_adt == adt,
                            TyData::Unit
                            | TyData::Type
                            | TyData::ConstParam(_)
                            | TyData::ConstU32(_)
                            | TyData::Bool
                            | TyData::Never
                            | TyData::Int(_)
                            | TyData::Float(_)
                            | TyData::Tuple(_)
                            | TyData::Array { .. }
                            | TyData::ArrayConst { .. }
                            | TyData::Slice(_)
                            | TyData::Ref { .. }
                            | TyData::RawPtr { .. }
                            | TyData::ScopePtr { .. }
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
                            | TyData::Var(_)
                            | TyData::Union { .. }
                            | TyData::Error => false,
                        };
                        if !target_matches {
                            return None;
                        }
                        let m = imp.methods.iter().find(|m| m.name == *mname)?.clone();
                        let impl_args = (0..imp.generics.len())
                            .map(|_| self.types.fresh(VarKind::General))
                            .collect();
                        Some((m, impl_args))
                    })
                } else {
                    None
                };
                if let Some((method, impl_args)) = found_inherent {
                    if !method.public && self.current_module != method.module {
                        self.error(
                            "E-VISIBILITY",
                            span,
                            format!("method `{mname}` on `{}` is private", host_path.join(".")),
                        );
                        return self.err_expr(span);
                    }
                    let method_n = self
                        .items
                        .func(method.fn_ref)
                        .generics
                        .len()
                        .saturating_sub(method.impl_generic_count);
                    let Some(method_args) = self.resolve_explicit_type_args(
                        explicit.map(Vec::as_slice),
                        method_n,
                        span,
                    ) else {
                        return self.err_expr(span);
                    };
                    let mut full_args = impl_args;
                    full_args.extend(method_args);
                    return self.direct_call_with_args(
                        method.fn_ref,
                        full_args,
                        None,
                        arguments,
                        span,
                    );
                }
                // Static trait impl method call on concrete types, Self, primitives, or bare ADTs.
                if explicit.is_none() {
                    let found_static_trait = if let Some(host_ty) = exact_host_ty {
                        self.items.trait_impls.iter().find_map(|imp| {
                            let impl_args = self.items.match_impl(imp, host_ty, self.types)?;
                            let tr = self.items.trait_decl(imp.trait_ref);
                            tr.methods.iter().find(|m| m.name == *mname).map(|m| {
                                let resolved_targs: Vec<Ty> = imp
                                    .trait_args
                                    .iter()
                                    .map(|t| self.types.subst(*t, &impl_args))
                                    .collect();
                                (
                                    imp.trait_ref,
                                    resolved_targs,
                                    host_ty,
                                    m.params.clone(),
                                    m.result,
                                    m.requires_trust,
                                )
                            })
                        })
                    } else if let Some(adt) = bare_host_adt {
                        self.items.trait_impls.iter().find_map(|imp| {
                            let target_matches = match *self.types.data(imp.target) {
                                TyData::Adt { adt: imp_adt, .. } => imp_adt == adt,
                                TyData::Unit
                                | TyData::Type
                                | TyData::ConstParam(_)
                                | TyData::ConstU32(_)
                                | TyData::Bool
                                | TyData::Never
                                | TyData::Int(_)
                                | TyData::Float(_)
                                | TyData::Tuple(_)
                                | TyData::Array { .. }
                                | TyData::ArrayConst { .. }
                                | TyData::Slice(_)
                                | TyData::Ref { .. }
                                | TyData::RawPtr { .. }
                                | TyData::ScopePtr { .. }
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
                                | TyData::Var(_)
                                | TyData::Union { .. }
                                | TyData::Error => false,
                            };
                            if !target_matches {
                                return None;
                            }
                            let tr = self.items.trait_decl(imp.trait_ref);
                            tr.methods.iter().find(|m| m.name == *mname).map(|m| {
                                let impl_args: Vec<Ty> = (0..imp.generics.len())
                                    .map(|_| self.types.fresh(VarKind::General))
                                    .collect();
                                let self_ty = self.types.subst(imp.target, &impl_args);
                                let resolved_targs: Vec<Ty> = imp
                                    .trait_args
                                    .iter()
                                    .map(|t| self.types.subst(*t, &impl_args))
                                    .collect();
                                (
                                    imp.trait_ref,
                                    resolved_targs,
                                    self_ty,
                                    m.params.clone(),
                                    m.result,
                                    m.requires_trust,
                                )
                            })
                        })
                    } else {
                        None
                    };
                    if let Some((tr_ref, tr_args, self_ty, m_params, m_result, m_requires_trust)) =
                        found_static_trait
                    {
                        if m_requires_trust && self.in_unsafe == 0 {
                            self.error(
                                diag::TRUST_REQUIRED,
                                span,
                                format!(
                                    "`{}.{mname}` requires `with trust` and must be called inside a `trust {{ ... }}` block",
                                    host_path.join(".")
                                ),
                            );
                        }
                        if arguments.len() != m_params.len() {
                            self.error(
                                diag::CALL_ARITY,
                                span,
                                format!(
                                    "`{}.{mname}` expects {} argument(s), found {}",
                                    host_path.join("."),
                                    m_params.len(),
                                    arguments.len()
                                ),
                            );
                            return self.err_expr(span);
                        }
                        let mut args = Vec::with_capacity(arguments.len());
                        for (a, pt) in arguments.iter().zip(&m_params) {
                            let expected = self.types.subst_with_self(*pt, &tr_args, self_ty);
                            let expected = self.items.normalize_ty(expected, self.types);
                            let v = self.infer(&a.value);
                            args.push(self.coerce_arg(v, expected, a.span));
                        }
                        let ret = self.types.subst_with_self(m_result, &tr_args, self_ty);
                        let ret = self.items.normalize_ty(ret, self.types);
                        return Expr {
                            kind: ExprKind::TraitCall {
                                trait_ref: tr_ref,
                                trait_args: tr_args,
                                method_args: Vec::new(),
                                self_ty,
                                method: mname.clone(),
                                args,
                            },
                            ty: ret,
                            span,
                        };
                    }
                }
            }
            if self.isolated_type_params.is_none()
                && let [param_name, method_name] = path.as_slice()
                && let Some(param_idx) = self.generic_names.iter().rposition(|g| g == param_name)
            {
                let bounds = self.decl.generics[param_idx].traits.clone();
                let self_ty = self.types.intern(TyData::Param(param_idx as u32));
                for bound in &bounds {
                    let closure = self
                        .items
                        .supertrait_closure(bound, Some(self_ty), self.types);
                    for entailed in closure {
                        let tr = self.items.trait_decl(entailed.trait_ref);
                        if let Some(m) = tr.methods.iter().find(|m| m.name == *method_name) {
                            if m.requires_trust && self.in_unsafe == 0 {
                                self.error(
                                    diag::TRUST_REQUIRED,
                                    span,
                                    format!(
                                        "`{param_name}.{method_name}` requires `with trust` and must be called inside a `trust {{ ... }}` block"
                                    ),
                                );
                            }
                            if arguments.len() != m.params.len() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!(
                                        "`{param_name}.{method_name}` expects {} argument(s), found {}",
                                        m.params.len(),
                                        arguments.len()
                                    ),
                                );
                                return self.err_expr(span);
                            }
                            let m_generics_len = m.generics.len();
                            let m_params = m.params.clone();
                            let m_result = m.result;
                            let Some(method_args) = self.resolve_explicit_type_args(
                                explicit.map(Vec::as_slice),
                                m_generics_len,
                                span,
                            ) else {
                                return self.err_expr(span);
                            };
                            let mut full_subst = entailed.trait_args.clone();
                            full_subst.extend(method_args.iter().copied());
                            let mut args = Vec::with_capacity(arguments.len());
                            for (a, pt) in arguments.iter().zip(&m_params) {
                                let expected =
                                    self.types.subst_with_self(*pt, &full_subst, self_ty);
                                let expected = self.normalize(expected);
                                let v = self.infer(&a.value);
                                args.push(self.coerce_arg(v, expected, a.span));
                            }
                            let ret = self.types.subst_with_self(m_result, &full_subst, self_ty);
                            let ret = self.normalize(ret);
                            return Expr {
                                kind: ExprKind::TraitCall {
                                    trait_ref: entailed.trait_ref,
                                    trait_args: entailed.trait_args,
                                    method_args,
                                    self_ty,
                                    method: method_name.clone(),
                                    args,
                                },
                                ty: ret,
                                span,
                            };
                        }
                    }
                }
            }
            if let [name] = path.as_slice()
                && let Some(expr) =
                    self.builtin_call(name, explicit.map(Vec::as_slice), arguments, span)
            {
                return expr;
            }
            if let Some(private_item) = self.items.lookup_private_item(self.current_module, &path) {
                self.report_private_item_error(&path, private_item, span);
                return self.err_expr(span);
            }
            let joined = path.join(".");
            let mut d = diag::error(
                diag::NAME_UNRESOLVED,
                span,
                format!("unknown function `{joined}`"),
            )
            .with_reason("unknown_function")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
            if let [name] = path.as_slice() {
                let candidates: Vec<&str> = self.items.modules[self.current_module.0 as usize]
                    .names
                    .iter()
                    .filter_map(|(k, v)| {
                        matches!(v, ItemRef::Fn(_) | ItemRef::Foreign(_)).then_some(k.as_str())
                    })
                    .collect();
                if let Some(suggestion) = Self::best_did_you_mean(name, candidates) {
                    d = d.with_note(format!("did you mean function `{suggestion}`?"));
                }
            }
            self.diags.push(d);
            return self.err_expr(span);
        }

        // Built-in `.len()`, inherent inline methods, and trait/dyn calls (`receiver.method(args...)`).
        let mut fallback_callee: Option<Expr> = None;
        if let ast::ExprKind::Member {
            object,
            member: ast::MemberName::Name(mname),
        } = &callee.kind
        {
            let receiver = self.infer(object);
            if let Some(map) = self.tolerant_member_receivers.as_mut() {
                map.insert(object.span, receiver.ty);
            }
            let rec_ty = self.types.shallow(receiver.ty);
            if matches!(
                mname.as_str(),
                "addr" | "add" | "cast" | "cast_mut" | "cast_const"
            ) {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::RawPtr { write, pointee } = self.types.data(bt).clone() {
                    match mname.as_str() {
                        "addr" => {
                            if explicit.is_some() || !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "raw pointer `.addr()` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let usize_ty = self.types.int(IntTy::Usize);
                            return Expr {
                                kind: ExprKind::PtrCast {
                                    operand: Box::new(derefed),
                                },
                                ty: usize_ty,
                                span,
                            };
                        }
                        "add" => {
                            if explicit.is_some() || arguments.len() != 1 {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "raw pointer `.add(n)` takes 1 argument",
                                );
                                return self.err_expr(span);
                            }
                            if self.in_unsafe == 0 {
                                self.diags.push(
                                    diag::error(
                                        diag::TRUST_REQUIRED,
                                        span,
                                        "raw pointer arithmetic `.add()` requires a `trust { ... }` block",
                                    )
                                    .with_reason("trust_required")
                                    .with_origin(zil_base::DiagnosticOrigin::RootCause)
                                    .with_note("manual review required: verify pointer bounds before wrapping in `trust { ... }`"),
                                );
                            }
                            if matches!(
                                self.types.data(self.types.shallow(pointee)),
                                TyData::Opaque(OpaqueKind::CVoid)
                            ) {
                                self.error(
                                    diag::OPERATOR_TYPE,
                                    span,
                                    "cannot perform pointer arithmetic on a `c_void` raw pointer",
                                );
                                return self.err_expr(span);
                            }
                            let usize_ty = self.types.int(IntTy::Usize);
                            let count = self.infer_expected(&arguments[0].value, usize_ty);
                            let count = self.coerce_value(count, usize_ty, arguments[0].span);
                            return Expr {
                                kind: ExprKind::PtrAdd {
                                    ptr: Box::new(derefed),
                                    count: Box::new(count),
                                },
                                ty: bt,
                                span,
                            };
                        }
                        "cast_const" => {
                            if explicit.is_some() || !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "raw pointer `.cast_const()` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let dst = self.types.intern(TyData::RawPtr {
                                write: false,
                                pointee,
                            });
                            return Expr {
                                kind: ExprKind::PtrCast {
                                    operand: Box::new(derefed),
                                },
                                ty: dst,
                                span,
                            };
                        }
                        "cast_mut" => {
                            if explicit.is_some() || !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "raw pointer `.cast_mut()` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            if !write && self.in_unsafe == 0 {
                                self.diags.push(
                                    diag::error(
                                        diag::TRUST_REQUIRED,
                                        span,
                                        "casting a read-only raw pointer to writable requires a `trust { ... }` block",
                                    )
                                    .with_reason("trust_required")
                                    .with_origin(zil_base::DiagnosticOrigin::RootCause)
                                    .with_note("manual review required: verify exclusive write provenance before wrapping in `trust { ... }`"),
                                );
                            }
                            let dst = self.types.intern(TyData::RawPtr {
                                write: true,
                                pointee,
                            });
                            return Expr {
                                kind: ExprKind::PtrCast {
                                    operand: Box::new(derefed),
                                },
                                ty: dst,
                                span,
                            };
                        }
                        "cast" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "raw pointer `.cast.<U>()` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let Some([ast::GenericArg::Type(t)]) = explicit.map(Vec::as_slice)
                            else {
                                self.error(
                                    diag::TYPE_ARGUMENT,
                                    span,
                                    "raw pointer `.cast.<U>()` requires 1 type argument",
                                );
                                return self.err_expr(span);
                            };
                            let target_pt = if let ast::TypeKind::Named { path, args } = &t.kind
                                && path.as_slice() == ["c_void"]
                                && args.is_empty()
                            {
                                self.types.intern(TyData::Opaque(OpaqueKind::CVoid))
                            } else {
                                self.resolve_written(t)
                            };
                            let target_void = matches!(
                                self.types.data(self.types.shallow(target_pt)),
                                TyData::Opaque(OpaqueKind::CVoid)
                            );
                            let same_pt =
                                self.types.shallow(target_pt) == self.types.shallow(pointee);
                            if !target_void && !same_pt && self.in_unsafe == 0 {
                                self.diags.push(
                                    diag::error(
                                        diag::TRUST_REQUIRED,
                                        span,
                                        "raw pointer `.cast.<U>()` requires a `trust { ... }` block",
                                    )
                                    .with_reason("trust_required")
                                    .with_origin(zil_base::DiagnosticOrigin::RootCause)
                                    .with_note("manual review required: verify layout & alignment compatibility before wrapping in `trust { ... }`"),
                                );
                            }
                            let dst = self.types.intern(TyData::RawPtr {
                                write,
                                pointee: target_pt,
                            });
                            return Expr {
                                kind: ExprKind::PtrCast {
                                    operand: Box::new(derefed),
                                },
                                ty: dst,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            // `Pool<T>` methods: `put`, `get`, `get_mut`, `remove`, `len`.
            if explicit.is_none()
                && matches!(mname.as_str(), "put" | "get" | "get_mut" | "remove" | "len")
            {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Opaque(OpaqueKind::Pool(elem_ty)) = *self.types.data(bt) {
                    let needs_mut = matches!(mname.as_str(), "put" | "get_mut" | "remove");
                    let pool_ref = if let TyData::Ref {
                        mutable: rec_mut, ..
                    } = *self.types.data(rec_ty)
                    {
                        if needs_mut && !rec_mut {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                format!("`Pool.{mname}` requires an exclusive reference `~`"),
                            );
                        }
                        if !needs_mut && rec_mut {
                            let sh_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: false,
                                pointee: bt,
                            });
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable: false,
                                    place: Box::new(derefed),
                                    two_phase: false,
                                },
                                ty: sh_ty,
                                span: object.span,
                            }
                        } else {
                            receiver.clone()
                        }
                    } else {
                        if needs_mut {
                            self.check_mutable_place(&receiver, "mutated");
                        }
                        let ref_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: needs_mut,
                            pointee: bt,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable: needs_mut,
                                place: Box::new(receiver.clone()),
                                two_phase: needs_mut,
                            },
                            ty: ref_ty,
                            span: object.span,
                        }
                    };
                    let pool_region = if let TyData::Ref { region, .. } =
                        *self.types.data(self.types.shallow(pool_ref.ty))
                    {
                        region
                    } else {
                        None
                    };
                    let key_ty = self
                        .types
                        .intern(TyData::Opaque(OpaqueKind::PoolKey(pool_region)));
                    match mname.as_str() {
                        "put" => {
                            let [v_arg] = arguments else {
                                self.error(diag::CALL_ARITY, span, "`Pool.put` expects 1 argument");
                                return self.err_expr(span);
                            };
                            let val = self.infer_expected(&v_arg.value, elem_ty);
                            let val = self.coerce_value(val, elem_ty, v_arg.span);
                            return Expr {
                                kind: ExprKind::PoolPut {
                                    pool: Box::new(pool_ref),
                                    value: Box::new(val),
                                },
                                ty: key_ty,
                                span,
                            };
                        }
                        "get" | "get_mut" => {
                            let [k_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Pool.{mname}` expects 1 argument"),
                                );
                                return self.err_expr(span);
                            };
                            let key = self.infer_expected(&k_arg.value, key_ty);
                            let key = self.coerce_value(key, key_ty, k_arg.span);
                            let is_mut = mname == "get_mut";
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: pool_region,
                                mutable: is_mut,
                                pointee: elem_ty,
                            });
                            let opt_ty = self.adt_ty(AdtRef(0), &[ref_ty]);
                            return Expr {
                                kind: ExprKind::PoolGet {
                                    pool: Box::new(pool_ref),
                                    key: Box::new(key),
                                    mutable: is_mut,
                                },
                                ty: opt_ty,
                                span,
                            };
                        }
                        "remove" => {
                            let [k_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Pool.remove` expects 1 argument",
                                );
                                return self.err_expr(span);
                            };
                            let key = self.infer_expected(&k_arg.value, key_ty);
                            let key = self.coerce_value(key, key_ty, k_arg.span);
                            let opt_ty = self.adt_ty(AdtRef(0), &[elem_ty]);
                            return Expr {
                                kind: ExprKind::PoolRemove {
                                    pool: Box::new(pool_ref),
                                    key: Box::new(key),
                                },
                                ty: opt_ty,
                                span,
                            };
                        }
                        "len" => {
                            if !arguments.is_empty() {
                                self.error(diag::CALL_ARITY, span, "`Pool.len` takes 0 arguments");
                                return self.err_expr(span);
                            }
                            let usize_ty = self.types.int(IntTy::Usize);
                            return Expr {
                                kind: ExprKind::PoolLen {
                                    pool: Box::new(pool_ref),
                                },
                                ty: usize_ty,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            // `Vec<T>` methods: `len`, `capacity`, `is_empty`, `reserve`, `push`,
            // `try_push`, `pop`, `truncate`, `clear`, `at`, `at_mut`, `as_slice`, `as_mut_slice`.
            if explicit.is_none()
                && matches!(
                    mname.as_str(),
                    "len"
                        | "capacity"
                        | "is_empty"
                        | "reserve"
                        | "push"
                        | "try_push"
                        | "pop"
                        | "truncate"
                        | "clear"
                        | "at"
                        | "at_mut"
                        | "get"
                        | "get_mut"
                        | "as_slice"
                        | "as_mut_slice"
                )
            {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Opaque(OpaqueKind::Vec(elem_ty)) = *self.types.data(bt) {
                    let needs_mut = matches!(
                        mname.as_str(),
                        "reserve"
                            | "push"
                            | "try_push"
                            | "pop"
                            | "truncate"
                            | "clear"
                            | "at_mut"
                            | "get_mut"
                            | "as_mut_slice"
                    );
                    let vec_ref = if let TyData::Ref {
                        mutable: rec_mut, ..
                    } = *self.types.data(rec_ty)
                    {
                        if needs_mut && !rec_mut {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                format!("`Vec.{mname}` requires an exclusive reference `~`"),
                            );
                        }
                        if rec_mut {
                            // Reborrow `~` (either as `~` or downgraded to `^`) so repeated calls
                            // on a `v: Vec<T>~` parameter do not move `v`.
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: needs_mut,
                                pointee: bt,
                            });
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable: needs_mut,
                                    place: Box::new(derefed),
                                    two_phase: needs_mut,
                                },
                                ty: ref_ty,
                                span: object.span,
                            }
                        } else {
                            receiver.clone()
                        }
                    } else {
                        if needs_mut {
                            self.check_mutable_place(&receiver, "mutated");
                        }
                        let ref_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: needs_mut,
                            pointee: bt,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable: needs_mut,
                                place: Box::new(receiver.clone()),
                                two_phase: needs_mut,
                            },
                            ty: ref_ty,
                            span: object.span,
                        }
                    };
                    let i64_ty = self.types.int(IntTy::I64);
                    let bool_ty = self.types.bool();
                    let unit_ty = self.types.unit();
                    match mname.as_str() {
                        "len" | "capacity" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Vec.{mname}` takes 0 arguments"),
                                );
                                return self.err_expr(span);
                            }
                            let op = if mname == "len" {
                                IntrinsicOp::VecLen
                            } else {
                                IntrinsicOp::VecCapacity
                            };
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op,
                                    args: vec![vec_ref],
                                },
                                ty: i64_ty,
                                span,
                            };
                        }
                        "is_empty" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Vec.is_empty` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let len_expr = Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecLen,
                                    args: vec![vec_ref],
                                },
                                ty: i64_ty,
                                span,
                            };
                            let zero = Expr {
                                kind: ExprKind::Lit(Lit::Int(0)),
                                ty: i64_ty,
                                span,
                            };
                            return Expr {
                                kind: ExprKind::Binary {
                                    op: BinOp::Eq,
                                    lhs: Box::new(len_expr),
                                    rhs: Box::new(zero),
                                },
                                ty: bool_ty,
                                span,
                            };
                        }
                        "reserve" | "truncate" => {
                            let [n_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Vec.{mname}` expects 1 argument"),
                                );
                                return self.err_expr(span);
                            };
                            let n = self.infer_expected(&n_arg.value, i64_ty);
                            let n = self.coerce_value(n, i64_ty, n_arg.span);
                            let op = if mname == "reserve" {
                                IntrinsicOp::VecReserve
                            } else {
                                IntrinsicOp::VecTruncate
                            };
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op,
                                    args: vec![vec_ref, n],
                                },
                                ty: bool_ty,
                                span,
                            };
                        }
                        "clear" => {
                            if !arguments.is_empty() {
                                self.error(diag::CALL_ARITY, span, "`Vec.clear` takes 0 arguments");
                                return self.err_expr(span);
                            }
                            let zero = Expr {
                                kind: ExprKind::Lit(Lit::Int(0)),
                                ty: i64_ty,
                                span,
                            };
                            let trunc = Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecTruncate,
                                    args: vec![vec_ref, zero],
                                },
                                ty: bool_ty,
                                span,
                            };
                            return Expr {
                                kind: ExprKind::Block(vec![Stmt::Expr(trunc)]),
                                ty: unit_ty,
                                span,
                            };
                        }
                        "push" => {
                            let [v_arg] = arguments else {
                                self.error(diag::CALL_ARITY, span, "`Vec.push` expects 1 argument");
                                return self.err_expr(span);
                            };
                            let val = self.infer_expected(&v_arg.value, elem_ty);
                            let val = self.coerce_value(val, elem_ty, v_arg.span);
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecPush,
                                    args: vec![vec_ref, val],
                                },
                                ty: unit_ty,
                                span,
                            };
                        }
                        "try_push" => {
                            let [v_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Vec.try_push` expects 1 argument",
                                );
                                return self.err_expr(span);
                            };
                            let val = self.infer_expected(&v_arg.value, elem_ty);
                            let val = self.coerce_value(val, elem_ty, v_arg.span);
                            let res_ty = self.types.intern(TyData::ErrorUnion {
                                ok: unit_ty,
                                err: elem_ty,
                            });
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecTryPush,
                                    args: vec![vec_ref, val],
                                },
                                ty: res_ty,
                                span,
                            };
                        }
                        "pop" => {
                            if !arguments.is_empty() {
                                self.error(diag::CALL_ARITY, span, "`Vec.pop` takes 0 arguments");
                                return self.err_expr(span);
                            }
                            let opt_ty = self.adt_ty(AdtRef(0), &[elem_ty]);
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecPop,
                                    args: vec![vec_ref],
                                },
                                ty: opt_ty,
                                span,
                            };
                        }
                        "at" | "at_mut" => {
                            let [i_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Vec.{mname}` expects 1 argument"),
                                );
                                return self.err_expr(span);
                            };
                            let idx = self.infer_expected(&i_arg.value, i64_ty);
                            let idx = self.coerce_value(idx, i64_ty, i_arg.span);
                            let is_mut = mname == "at_mut";
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: is_mut,
                                pointee: elem_ty,
                            });
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecBorrow {
                                        mutability: if is_mut {
                                            Mutability::Exclusive
                                        } else {
                                            Mutability::Shared
                                        },
                                    },
                                    args: vec![vec_ref, idx],
                                },
                                ty: ref_ty,
                                span,
                            };
                        }
                        "get" | "get_mut" => {
                            let [i_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Vec.{mname}` expects 1 argument"),
                                );
                                return self.err_expr(span);
                            };
                            let idx = self.infer_expected(&i_arg.value, i64_ty);
                            let idx = self.scalar_read(idx);
                            let idx = self.coerce_value(idx, i64_ty, i_arg.span);
                            let is_mut = mname == "get_mut";
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: is_mut,
                                pointee: elem_ty,
                            });
                            let opt_ty = self.adt_ty(AdtRef(0), &[ref_ty]);
                            let bool_ty = self.types.bool();
                            let v_ty = vec_ref.ty;
                            let v_local = self.declare_hidden("__vec_get_v", v_ty, false, span);
                            let i_local = self.declare_hidden("__vec_get_i", i64_ty, false, span);
                            let v_for_len = if is_mut {
                                let shared_v_ty = self.types.intern(TyData::Ref {
                                    region: None,
                                    mutable: false,
                                    pointee: bt,
                                });
                                Expr {
                                    kind: ExprKind::Borrow {
                                        mutable: false,
                                        place: Box::new(Expr {
                                            kind: ExprKind::Deref(Box::new(Expr {
                                                kind: ExprKind::Local(v_local),
                                                ty: v_ty,
                                                span,
                                            })),
                                            ty: bt,
                                            span,
                                        }),
                                        two_phase: false,
                                    },
                                    ty: shared_v_ty,
                                    span,
                                }
                            } else {
                                Expr {
                                    kind: ExprKind::Local(v_local),
                                    ty: v_ty,
                                    span,
                                }
                            };
                            let len_expr = Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecLen,
                                    args: vec![v_for_len],
                                },
                                ty: i64_ty,
                                span,
                            };
                            let ge_zero = Expr {
                                kind: ExprKind::Binary {
                                    op: BinOp::Ge,
                                    lhs: Box::new(Expr {
                                        kind: ExprKind::Local(i_local),
                                        ty: i64_ty,
                                        span,
                                    }),
                                    rhs: Box::new(Expr {
                                        kind: ExprKind::Lit(Lit::Int(0)),
                                        ty: i64_ty,
                                        span,
                                    }),
                                },
                                ty: bool_ty,
                                span,
                            };
                            let lt_len = Expr {
                                kind: ExprKind::Binary {
                                    op: BinOp::Lt,
                                    lhs: Box::new(Expr {
                                        kind: ExprKind::Local(i_local),
                                        ty: i64_ty,
                                        span,
                                    }),
                                    rhs: Box::new(len_expr),
                                },
                                ty: bool_ty,
                                span,
                            };
                            let cond = Expr {
                                kind: ExprKind::Logical {
                                    and: true,
                                    lhs: Box::new(ge_zero),
                                    rhs: Box::new(lt_len),
                                },
                                ty: bool_ty,
                                span,
                            };
                            let elem_ref = Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecBorrow {
                                        mutability: if is_mut {
                                            Mutability::Exclusive
                                        } else {
                                            Mutability::Shared
                                        },
                                    },
                                    args: vec![
                                        Expr {
                                            kind: ExprKind::Local(v_local),
                                            ty: v_ty,
                                            span,
                                        },
                                        Expr {
                                            kind: ExprKind::Local(i_local),
                                            ty: i64_ty,
                                            span,
                                        },
                                    ],
                                },
                                ty: ref_ty,
                                span,
                            };
                            let some_e = Expr {
                                kind: ExprKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 1,
                                    args: vec![ref_ty],
                                    fields: vec![elem_ref],
                                    eval_order: Vec::new(),
                                },
                                ty: opt_ty,
                                span,
                            };
                            let none_e = Expr {
                                kind: ExprKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 0,
                                    args: vec![ref_ty],
                                    fields: Vec::new(),
                                    eval_order: Vec::new(),
                                },
                                ty: opt_ty,
                                span,
                            };
                            return Expr {
                                kind: ExprKind::Block(vec![
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(v_local),
                                            ty: v_ty,
                                            span,
                                        },
                                        init: vec_ref,
                                    },
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(i_local),
                                            ty: i64_ty,
                                            span,
                                        },
                                        init: idx,
                                    },
                                    Stmt::Expr(Expr {
                                        kind: ExprKind::If {
                                            cond: Box::new(cond),
                                            then: Box::new(some_e),
                                            otherwise: Some(Box::new(none_e)),
                                        },
                                        ty: opt_ty,
                                        span,
                                    }),
                                ]),
                                ty: opt_ty,
                                span,
                            };
                        }
                        "as_slice" | "as_mut_slice" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Vec.{mname}` takes 0 arguments"),
                                );
                                return self.err_expr(span);
                            }
                            let is_mut = mname == "as_mut_slice";
                            let slice_ty = self.types.intern(TyData::Slice(elem_ty));
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: is_mut,
                                pointee: slice_ty,
                            });
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecSlice {
                                        mutability: if is_mut {
                                            Mutability::Exclusive
                                        } else {
                                            Mutability::Shared
                                        },
                                    },
                                    args: vec![vec_ref],
                                },
                                ty: ref_ty,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            if explicit.is_none() && mname == "into_iter" {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Opaque(OpaqueKind::Vec(elem_ty)) = *self.types.data(bt) {
                    if !arguments.is_empty() {
                        self.error(diag::CALL_ARITY, span, "`Vec.into_iter` takes 0 arguments");
                        return self.err_expr(span);
                    }
                    if matches!(self.types.data(rec_ty), TyData::Ref { .. }) {
                        self.error(
                            diag::TYPE_MISMATCH,
                            span,
                            "`Vec.into_iter` consumes `Vec<T>` by value and cannot be called on a reference",
                        );
                        return self.err_expr(span);
                    }
                    let iter_ty = self
                        .types
                        .intern(TyData::Opaque(OpaqueKind::VecIntoIter(elem_ty)));
                    return Expr {
                        kind: ExprKind::Intrinsic {
                            op: IntrinsicOp::VecIntoIter,
                            args: vec![receiver],
                        },
                        ty: iter_ty,
                        span,
                    };
                }
            }
            if explicit.is_none() && matches!(mname.as_str(), "next" | "len" | "is_empty") {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Opaque(OpaqueKind::VecIntoIter(elem_ty)) = *self.types.data(bt) {
                    let needs_mut = mname == "next";
                    let iter_ref = if let TyData::Ref {
                        mutable: rec_mut, ..
                    } = *self.types.data(rec_ty)
                    {
                        if needs_mut && !rec_mut {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                format!(
                                    "`VecIntoIter.{mname}` requires an exclusive reference `~`"
                                ),
                            );
                        }
                        if rec_mut {
                            let ref_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable: needs_mut,
                                pointee: bt,
                            });
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable: needs_mut,
                                    place: Box::new(derefed),
                                    two_phase: needs_mut,
                                },
                                ty: ref_ty,
                                span: object.span,
                            }
                        } else {
                            receiver.clone()
                        }
                    } else {
                        if needs_mut {
                            self.check_mutable_place(&receiver, "mutated");
                        }
                        let ref_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: needs_mut,
                            pointee: bt,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable: needs_mut,
                                place: Box::new(receiver.clone()),
                                two_phase: needs_mut,
                            },
                            ty: ref_ty,
                            span: object.span,
                        }
                    };
                    let i64_ty = self.types.int(IntTy::I64);
                    match mname.as_str() {
                        "next" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`VecIntoIter.next` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let opt_ty = self.adt_ty(AdtRef(0), &[elem_ty]);
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecIntoIterNext,
                                    args: vec![iter_ref],
                                },
                                ty: opt_ty,
                                span,
                            };
                        }
                        "len" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`VecIntoIter.len` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecIntoIterLen,
                                    args: vec![iter_ref],
                                },
                                ty: i64_ty,
                                span,
                            };
                        }
                        "is_empty" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`VecIntoIter.is_empty` takes 0 arguments",
                                );
                                return self.err_expr(span);
                            }
                            let len_expr = Expr {
                                kind: ExprKind::Intrinsic {
                                    op: IntrinsicOp::VecIntoIterLen,
                                    args: vec![iter_ref],
                                },
                                ty: i64_ty,
                                span,
                            };
                            let zero = Expr {
                                kind: ExprKind::Lit(Lit::Int(0)),
                                ty: i64_ty,
                                span,
                            };
                            return Expr {
                                kind: ExprKind::Binary {
                                    op: BinOp::Eq,
                                    lhs: Box::new(len_expr),
                                    rhs: Box::new(zero),
                                },
                                ty: self.types.bool(),
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            if explicit.is_none() && matches!(mname.as_str(), "wait" | "cancel" | "is_ready") {
                if mname == "is_ready" {
                    let derefed = self.auto_deref(receiver.clone());
                    let bt = self.types.shallow(derefed.ty);
                    if let TyData::Opaque(OpaqueKind::AsyncTask { .. }) = *self.types.data(bt) {
                        if !arguments.is_empty() {
                            self.error(diag::CALL_ARITY, span, "`Task.is_ready` takes 0 arguments");
                            return self.err_expr(span);
                        }
                        let sh_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: false,
                            pointee: bt,
                        });
                        let task_ref =
                            if let TyData::Ref { mutable: false, .. } = *self.types.data(rec_ty) {
                                receiver.clone()
                            } else {
                                Expr {
                                    kind: ExprKind::Borrow {
                                        mutable: false,
                                        place: Box::new(derefed),
                                        two_phase: false,
                                    },
                                    ty: sh_ty,
                                    span: object.span,
                                }
                            };
                        return Expr {
                            kind: ExprKind::Intrinsic {
                                op: IntrinsicOp::TaskIsReady,
                                args: vec![task_ref],
                            },
                            ty: self.types.bool(),
                            span,
                        };
                    }
                }
                let bt = self.types.shallow(rec_ty);
                if let TyData::Opaque(OpaqueKind::AsyncTask { result, .. }) = *self.types.data(bt) {
                    if !arguments.is_empty() {
                        self.error(
                            diag::CALL_ARITY,
                            span,
                            format!("`Task.{mname}` takes 0 arguments"),
                        );
                        return self.err_expr(span);
                    }
                    return match mname.as_str() {
                        "wait" => Expr {
                            kind: ExprKind::TaskWait(Box::new(receiver)),
                            ty: result,
                            span,
                        },
                        "cancel" => {
                            let opt_ty = self.types.intern(TyData::Adt {
                                adt: AdtRef(0),
                                args: vec![result],
                                regions: Vec::new(),
                                scope_addrs: Vec::new(),
                            });
                            Expr {
                                kind: ExprKind::TaskCancel(Box::new(receiver)),
                                ty: opt_ty,
                                span,
                            }
                        }
                        _ => unreachable!(),
                    };
                }
            }
            if explicit.is_none()
                && matches!(mname.as_str(), "capacity" | "available" | "try_reserve")
            {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if matches!(
                    self.types.data(bt),
                    TyData::Opaque(OpaqueKind::AsyncTaskGroup)
                ) {
                    let sh_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: false,
                        pointee: bt,
                    });
                    let grp_ref =
                        if let TyData::Ref { mutable: false, .. } = *self.types.data(rec_ty) {
                            receiver.clone()
                        } else {
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable: false,
                                    place: Box::new(derefed),
                                    two_phase: false,
                                },
                                ty: sh_ty,
                                span: object.span,
                            }
                        };
                    match mname.as_str() {
                        "capacity" | "available" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`TaskGroup.{mname}` takes 0 arguments"),
                                );
                                return self.err_expr(span);
                            }
                            let op = if mname == "capacity" {
                                IntrinsicOp::TaskGroupCapacity
                            } else {
                                IntrinsicOp::TaskGroupAvailable
                            };
                            return Expr {
                                kind: ExprKind::Intrinsic {
                                    op,
                                    args: vec![grp_ref],
                                },
                                ty: self.types.intern(TyData::Int(IntTy::I64)),
                                span,
                            };
                        }
                        "try_reserve" => {
                            return self.infer_try_reserve(Some(grp_ref), arguments, span);
                        }
                        _ => unreachable!(),
                    }
                }
            }
            if explicit.is_none() && matches!(mname.as_str(), "get" | "set" | "replace") {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Opaque(OpaqueKind::Cell(elem_ty)) = *self.types.data(bt) {
                    let sh_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: false,
                        pointee: bt,
                    });
                    let cell_ref =
                        if let TyData::Ref { mutable: false, .. } = *self.types.data(rec_ty) {
                            receiver.clone()
                        } else {
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable: false,
                                    place: Box::new(derefed),
                                    two_phase: false,
                                },
                                ty: sh_ty,
                                span: object.span,
                            }
                        };
                    match mname.as_str() {
                        "get" => {
                            if !arguments.is_empty() {
                                self.error(diag::CALL_ARITY, span, "`Cell.get` takes 0 arguments");
                                return self.err_expr(span);
                            }
                            return Expr {
                                kind: ExprKind::CellGet {
                                    cell: Box::new(cell_ref),
                                },
                                ty: elem_ty,
                                span,
                            };
                        }
                        "set" => {
                            let [v_arg] = arguments else {
                                self.error(diag::CALL_ARITY, span, "`Cell.set` expects 1 argument");
                                return self.err_expr(span);
                            };
                            let val = self.infer_expected(&v_arg.value, elem_ty);
                            let val = self.coerce_value(val, elem_ty, v_arg.span);
                            return Expr {
                                kind: ExprKind::CellSet {
                                    cell: Box::new(cell_ref),
                                    value: Box::new(val),
                                },
                                ty: self.types.unit(),
                                span,
                            };
                        }
                        "replace" => {
                            let [v_arg] = arguments else {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Cell.replace` expects 1 argument",
                                );
                                return self.err_expr(span);
                            };
                            let val = self.infer_expected(&v_arg.value, elem_ty);
                            let val = self.coerce_value(val, elem_ty, v_arg.span);
                            return Expr {
                                kind: ExprKind::CellReplace {
                                    cell: Box::new(cell_ref),
                                    value: Box::new(val),
                                },
                                ty: elem_ty,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            // `AllocError<T>.into_inner() -> T`
            if explicit.is_none() && mname == "into_inner" && arguments.is_empty() {
                let bt = self.types.shallow(receiver.ty);
                if let TyData::Adt {
                    adt: ALLOC_ERROR_ADT,
                    args,
                    ..
                } = self.types.data(bt).clone()
                    && args.len() == 1
                {
                    return Expr {
                        kind: ExprKind::Field {
                            base: Box::new(receiver),
                            adt: ALLOC_ERROR_ADT,
                            variant: 0,
                            field: 0,
                            args: args.clone(),
                        },
                        ty: args[0],
                        span,
                    };
                }
            }
            if explicit.is_none() && mname == "len" && arguments.is_empty() {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if matches!(
                    self.types.data(bt),
                    TyData::Array { .. } | TyData::ArrayConst { .. } | TyData::Slice(_)
                ) {
                    let i64_ty = self.types.int(IntTy::I64);
                    return Expr {
                        kind: ExprKind::Len(Box::new(derefed)),
                        ty: i64_ty,
                        span,
                    };
                }
            }
            if explicit.is_none() && matches!(mname.as_str(), "get" | "get_mut") {
                let is_mut = mname == "get_mut";
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                if let TyData::Array {
                    element: elem_ty, ..
                }
                | TyData::ArrayConst {
                    element: elem_ty, ..
                }
                | TyData::Slice(elem_ty) = *self.types.data(bt)
                {
                    let [i_arg] = arguments else {
                        self.error(
                            diag::CALL_ARITY,
                            span,
                            format!("`{mname}` expects 1 index argument"),
                        );
                        return self.err_expr(span);
                    };
                    if is_mut {
                        if let TyData::Ref { mutable: false, .. } = *self.types.data(rec_ty) {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                "`get_mut` requires an exclusive reference `~`",
                            );
                        } else if is_place(&derefed.kind) {
                            self.check_mutable_place(&derefed, "borrowed exclusively");
                        }
                    }
                    let usize_ty = self.types.int(IntTy::Usize);
                    let idx_raw = self.infer_expected(&i_arg.value, usize_ty);
                    let idx_raw = self.scalar_read(idx_raw);
                    let idx = if matches!(
                        self.types.data(self.types.shallow(idx_raw.ty)),
                        TyData::Var(_)
                    ) {
                        self.unify(idx_raw.ty, usize_ty, i_arg.span);
                        idx_raw
                    } else {
                        self.coerce_value(idx_raw, usize_ty, i_arg.span)
                    };
                    let seq_ref_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: is_mut,
                        pointee: bt,
                    });
                    let seq_ref = Expr {
                        kind: ExprKind::Borrow {
                            mutable: is_mut,
                            place: Box::new(derefed),
                            two_phase: false,
                        },
                        ty: seq_ref_ty,
                        span,
                    };
                    let seq_local = self.declare_hidden("__seq_get_base", seq_ref_ty, false, span);
                    let idx_local = self.declare_hidden("__seq_get_idx", usize_ty, false, span);
                    let i64_ty = self.types.int(IntTy::I64);
                    let bool_ty = self.types.bool();
                    let len_i64 = Expr {
                        kind: ExprKind::Len(Box::new(Expr {
                            kind: ExprKind::Deref(Box::new(Expr {
                                kind: ExprKind::Local(seq_local),
                                ty: seq_ref_ty,
                                span,
                            })),
                            ty: bt,
                            span,
                        })),
                        ty: i64_ty,
                        span,
                    };
                    let len_usize = Expr {
                        kind: ExprKind::Convert {
                            operand: Box::new(len_i64),
                        },
                        ty: usize_ty,
                        span,
                    };
                    let in_bounds = Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::Lt,
                            lhs: Box::new(Expr {
                                kind: ExprKind::Local(idx_local),
                                ty: usize_ty,
                                span,
                            }),
                            rhs: Box::new(len_usize),
                        },
                        ty: bool_ty,
                        span,
                    };
                    let elem_ref_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: is_mut,
                        pointee: elem_ty,
                    });
                    let opt_ty = self.adt_ty(AdtRef(0), &[elem_ref_ty]);
                    let elem_place = Expr {
                        kind: ExprKind::Index {
                            base: Box::new(Expr {
                                kind: ExprKind::Deref(Box::new(Expr {
                                    kind: ExprKind::Local(seq_local),
                                    ty: seq_ref_ty,
                                    span,
                                })),
                                ty: bt,
                                span,
                            }),
                            index: Box::new(Expr {
                                kind: ExprKind::Local(idx_local),
                                ty: usize_ty,
                                span,
                            }),
                        },
                        ty: elem_ty,
                        span,
                    };
                    let elem_ref = Expr {
                        kind: ExprKind::Borrow {
                            mutable: is_mut,
                            place: Box::new(elem_place),
                            two_phase: false,
                        },
                        ty: elem_ref_ty,
                        span,
                    };
                    let some_e = Expr {
                        kind: ExprKind::Adt {
                            adt: AdtRef(0),
                            variant: 1,
                            args: vec![elem_ref_ty],
                            fields: vec![elem_ref],
                            eval_order: Vec::new(),
                        },
                        ty: opt_ty,
                        span,
                    };
                    let none_e = Expr {
                        kind: ExprKind::Adt {
                            adt: AdtRef(0),
                            variant: 0,
                            args: vec![elem_ref_ty],
                            fields: Vec::new(),
                            eval_order: Vec::new(),
                        },
                        ty: opt_ty,
                        span,
                    };
                    return Expr {
                        kind: ExprKind::Block(vec![
                            Stmt::Let {
                                pattern: Pat {
                                    kind: PatKind::Binding(seq_local),
                                    ty: seq_ref_ty,
                                    span,
                                },
                                init: seq_ref,
                            },
                            Stmt::Let {
                                pattern: Pat {
                                    kind: PatKind::Binding(idx_local),
                                    ty: usize_ty,
                                    span,
                                },
                                init: idx,
                            },
                            Stmt::Expr(Expr {
                                kind: ExprKind::If {
                                    cond: Box::new(in_bounds),
                                    then: Box::new(some_e),
                                    otherwise: Some(Box::new(none_e)),
                                },
                                ty: opt_ty,
                                span,
                            }),
                        ]),
                        ty: opt_ty,
                        span,
                    };
                }
            }
            if explicit.is_none()
                && let Some(comb_expr) = self.try_option_or_error_combinator(
                    &receiver,
                    mname.as_str(),
                    arguments,
                    expected,
                    span,
                )
            {
                return comb_expr;
            }
            if explicit.is_none()
                && matches!(
                    mname.as_str(),
                    "is_some"
                        | "is_none"
                        | "is_ok"
                        | "is_err"
                        | "unwrap"
                        | "expect"
                        | "unwrap_or"
                        | "ok_or"
                )
            {
                let derefed = self.auto_deref(receiver.clone());
                let bt = self.types.shallow(derefed.ty);
                let bt_data = self.types.data(bt).clone();
                if let TyData::Adt {
                    adt: AdtRef(0),
                    ref args,
                    ..
                } = bt_data
                    && args.len() == 1
                    && matches!(
                        mname.as_str(),
                        "is_some" | "is_none" | "unwrap" | "expect" | "unwrap_or" | "ok_or"
                    )
                {
                    let args = args.clone();
                    let ok_ty = args[0];
                    let bool_ty = self.types.bool();
                    let never_ty = self.types.never();
                    match mname.as_str() {
                        "is_some" | "is_none" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Option.{mname}` takes 0 arguments"),
                                );
                                return self.err_expr(span);
                            }
                            let is_some = mname == "is_some";
                            return Expr {
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(derefed),
                                    arms: vec![
                                        Arm {
                                            pattern: Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 1,
                                                    args: args.clone(),
                                                    fields: vec![self.wild(ok_ty, span)],
                                                },
                                                ty: bt,
                                                span,
                                            },
                                            guard: None,
                                            guard_refs: Vec::new(),
                                            body: Expr {
                                                kind: ExprKind::Lit(Lit::Bool(is_some)),
                                                ty: bool_ty,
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
                                                ty: bt,
                                                span,
                                            },
                                            guard: None,
                                            guard_refs: Vec::new(),
                                            body: Expr {
                                                kind: ExprKind::Lit(Lit::Bool(!is_some)),
                                                ty: bool_ty,
                                                span,
                                            },
                                            span,
                                        },
                                    ],
                                },
                                ty: bool_ty,
                                span,
                            };
                        }
                        "unwrap" | "expect" => {
                            let want_args = usize::from(mname == "expect");
                            if arguments.len() != want_args {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("`Option.{mname}` takes {want_args} argument(s)"),
                                );
                                return self.err_expr(span);
                            }
                            if let Some(msg_arg) = arguments.first() {
                                let _ = self.infer(&msg_arg.value);
                            }
                            self.scopes.push(Vec::new());
                            let val_local = self.declare("__opt_val", ok_ty, false, span);
                            self.scopes.pop();
                            return Expr {
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(derefed),
                                    arms: vec![
                                        Arm {
                                            pattern: Pat {
                                                kind: PatKind::Adt {
                                                    adt: AdtRef(0),
                                                    variant: 1,
                                                    args: args.clone(),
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
                                                kind: ExprKind::Local(val_local),
                                                ty: ok_ty,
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
                                                ty: bt,
                                                span,
                                            },
                                            guard: None,
                                            guard_refs: Vec::new(),
                                            body: Expr {
                                                kind: ExprKind::Trap,
                                                ty: never_ty,
                                                span,
                                            },
                                            span,
                                        },
                                    ],
                                },
                                ty: ok_ty,
                                span,
                            };
                        }
                        "ok_or" => {
                            if arguments.len() != 1 {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Option.ok_or` takes 1 argument",
                                );
                                return self.err_expr(span);
                            }
                            let err_arg = &arguments[0].value;
                            let err_expr = self.infer(err_arg);
                            let err_ty = err_expr.ty;
                            let res_ty = self.types.intern(TyData::ErrorUnion {
                                ok: ok_ty,
                                err: err_ty,
                            });
                            self.scopes.push(Vec::new());
                            let scrut_local = self.declare("__opt_scrut", bt, false, span);
                            let err_local = self.declare("__opt_err", err_ty, false, err_arg.span);
                            let val_local = self.declare("__opt_val", ok_ty, false, span);
                            self.scopes.pop();
                            return Expr {
                                kind: ExprKind::Block(vec![
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(scrut_local),
                                            ty: bt,
                                            span,
                                        },
                                        init: derefed,
                                    },
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(err_local),
                                            ty: err_ty,
                                            span: err_arg.span,
                                        },
                                        init: err_expr,
                                    },
                                    Stmt::Expr(Expr {
                                        kind: ExprKind::Match {
                                            scrutinee: Box::new(Expr {
                                                kind: ExprKind::Local(scrut_local),
                                                ty: bt,
                                                span,
                                            }),
                                            arms: vec![
                                                Arm {
                                                    pattern: Pat {
                                                        kind: PatKind::Adt {
                                                            adt: AdtRef(0),
                                                            variant: 1,
                                                            args: args.clone(),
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
                                                            args,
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
                                                            value: Box::new(Expr {
                                                                kind: ExprKind::Local(err_local),
                                                                ty: err_ty,
                                                                span: err_arg.span,
                                                            }),
                                                        },
                                                        ty: res_ty,
                                                        span: err_arg.span,
                                                    },
                                                    span,
                                                },
                                            ],
                                        },
                                        ty: res_ty,
                                        span,
                                    }),
                                ]),
                                ty: res_ty,
                                span,
                            };
                        }
                        "unwrap_or" => {
                            if arguments.len() != 1 {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "`Option.unwrap_or` takes 1 argument",
                                );
                                return self.err_expr(span);
                            }
                            let def_arg = &arguments[0].value;
                            let def_expr = self.infer_expected(def_arg, ok_ty);
                            let def_expr = self.coerce_value(def_expr, ok_ty, def_arg.span);
                            self.scopes.push(Vec::new());
                            let scrut_local = self.declare("__opt_scrut", bt, false, span);
                            let def_local =
                                self.declare("__opt_default", ok_ty, false, def_arg.span);
                            let val_local = self.declare("__opt_val", ok_ty, false, span);
                            self.scopes.pop();
                            return Expr {
                                kind: ExprKind::Block(vec![
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(scrut_local),
                                            ty: bt,
                                            span,
                                        },
                                        init: derefed,
                                    },
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(def_local),
                                            ty: ok_ty,
                                            span: def_arg.span,
                                        },
                                        init: def_expr,
                                    },
                                    Stmt::Expr(Expr {
                                        kind: ExprKind::Match {
                                            scrutinee: Box::new(Expr {
                                                kind: ExprKind::Local(scrut_local),
                                                ty: bt,
                                                span,
                                            }),
                                            arms: vec![
                                                Arm {
                                                    pattern: Pat {
                                                        kind: PatKind::Adt {
                                                            adt: AdtRef(0),
                                                            variant: 1,
                                                            args: args.clone(),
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
                                                        kind: ExprKind::Local(val_local),
                                                        ty: ok_ty,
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
                                                        ty: bt,
                                                        span,
                                                    },
                                                    guard: None,
                                                    guard_refs: Vec::new(),
                                                    body: Expr {
                                                        kind: ExprKind::Local(def_local),
                                                        ty: ok_ty,
                                                        span: def_arg.span,
                                                    },
                                                    span,
                                                },
                                            ],
                                        },
                                        ty: ok_ty,
                                        span,
                                    }),
                                ]),
                                ty: ok_ty,
                                span,
                            };
                        }
                        _ => {}
                    }
                } else if let TyData::ErrorUnion {
                    ok: ok_ty,
                    err: err_ty,
                } = bt_data
                    && matches!(
                        mname.as_str(),
                        "is_ok" | "is_err" | "unwrap" | "expect" | "unwrap_or"
                    )
                {
                    let bool_ty = self.types.bool();
                    let never_ty = self.types.never();
                    match mname.as_str() {
                        "is_ok" | "is_err" => {
                            if !arguments.is_empty() {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("error union `.{mname}` takes 0 arguments"),
                                );
                                return self.err_expr(span);
                            }
                            let is_ok = mname == "is_ok";
                            return Expr {
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(derefed),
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
                                            body: Expr {
                                                kind: ExprKind::Lit(Lit::Bool(is_ok)),
                                                ty: bool_ty,
                                                span,
                                            },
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
                                            body: Expr {
                                                kind: ExprKind::Lit(Lit::Bool(!is_ok)),
                                                ty: bool_ty,
                                                span,
                                            },
                                            span,
                                        },
                                    ],
                                },
                                ty: bool_ty,
                                span,
                            };
                        }
                        "unwrap" | "expect" => {
                            let want_args = usize::from(mname == "expect");
                            if arguments.len() != want_args {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    format!("error union `.{mname}` takes {want_args} argument(s)"),
                                );
                                return self.err_expr(span);
                            }
                            if let Some(msg_arg) = arguments.first() {
                                let _ = self.infer(&msg_arg.value);
                            }
                            self.scopes.push(Vec::new());
                            let val_local = self.declare("__ok_val", ok_ty, false, span);
                            self.scopes.pop();
                            return Expr {
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(derefed),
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
                                                kind: ExprKind::Local(val_local),
                                                ty: ok_ty,
                                                span,
                                            },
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
                                            body: Expr {
                                                kind: ExprKind::Trap,
                                                ty: never_ty,
                                                span,
                                            },
                                            span,
                                        },
                                    ],
                                },
                                ty: ok_ty,
                                span,
                            };
                        }
                        "unwrap_or" => {
                            if arguments.len() != 1 {
                                self.error(
                                    diag::CALL_ARITY,
                                    span,
                                    "error union `.unwrap_or` takes 1 argument",
                                );
                                return self.err_expr(span);
                            }
                            let def_arg = &arguments[0].value;
                            let def_expr = self.infer_expected(def_arg, ok_ty);
                            let def_expr = self.coerce_value(def_expr, ok_ty, def_arg.span);
                            self.scopes.push(Vec::new());
                            let scrut_local = self.declare("__err_scrut", bt, false, span);
                            let def_local =
                                self.declare("__err_default", ok_ty, false, def_arg.span);
                            let val_local = self.declare("__ok_val", ok_ty, false, span);
                            self.scopes.pop();
                            return Expr {
                                kind: ExprKind::Block(vec![
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(scrut_local),
                                            ty: bt,
                                            span,
                                        },
                                        init: derefed,
                                    },
                                    Stmt::Let {
                                        pattern: Pat {
                                            kind: PatKind::Binding(def_local),
                                            ty: ok_ty,
                                            span: def_arg.span,
                                        },
                                        init: def_expr,
                                    },
                                    Stmt::Expr(Expr {
                                        kind: ExprKind::Match {
                                            scrutinee: Box::new(Expr {
                                                kind: ExprKind::Local(scrut_local),
                                                ty: bt,
                                                span,
                                            }),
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
                                                        kind: ExprKind::Local(val_local),
                                                        ty: ok_ty,
                                                        span,
                                                    },
                                                    span,
                                                },
                                                Arm {
                                                    pattern: Pat {
                                                        kind: PatKind::ErrorArm {
                                                            ok: false,
                                                            inner: Box::new(
                                                                self.wild(err_ty, span),
                                                            ),
                                                        },
                                                        ty: bt,
                                                        span,
                                                    },
                                                    guard: None,
                                                    guard_refs: Vec::new(),
                                                    body: Expr {
                                                        kind: ExprKind::Local(def_local),
                                                        ty: ok_ty,
                                                        span: def_arg.span,
                                                    },
                                                    span,
                                                },
                                            ],
                                        },
                                        ty: ok_ty,
                                        span,
                                    }),
                                ]),
                                ty: ok_ty,
                                span,
                            };
                        }
                        _ => {}
                    }
                }
            }
            let self_ty = if let TyData::Ref { pointee, .. } = *self.types.data(rec_ty) {
                self.types.shallow(pointee)
            } else if let TyData::ScopePtr { pointee, .. } = *self.types.data(rec_ty) {
                self.types.shallow(pointee)
            } else {
                rec_ty
            };
            let inherent_adt =
                if let TyData::Adt { adt, args, .. } = self.types.data(self_ty).clone() {
                    Some((adt, args))
                } else {
                    None
                };
            if let Some((adt, adt_args)) = inherent_adt
                && let Some(method) = self.items.adt(adt).method_named(mname).cloned()
            {
                if self.items.adt(adt).kind == AdtKind::Enum
                    && self.items.adt(adt).variant_named(mname).is_some()
                {
                    let adt_name = self.items.adt(adt).name.clone();
                    self.error(
                        diag::UNKNOWN_FIELD,
                        span,
                        format!(
                            "ambiguous member `.{mname}` on enum `{adt_name}`: both a variant and a method share this name"
                        ),
                    );
                    return self.err_expr(span);
                }
                if !method.public && self.current_module != self.items.adt(adt).module {
                    self.error(
                        "E-VISIBILITY",
                        span,
                        format!(
                            "method `{mname}` on `{}` is private",
                            self.items.adt(adt).name
                        ),
                    );
                    return self.err_expr(span);
                }
                if !method.has_self {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("associated function `{mname}` takes no `self` receiver"),
                    );
                    return self.err_expr(span);
                }
                let method_n = self
                    .items
                    .func(method.fn_ref)
                    .generics
                    .len()
                    .saturating_sub(method.host_generic_count);
                let Some(method_args) =
                    self.resolve_explicit_type_args(explicit.map(Vec::as_slice), method_n, span)
                else {
                    return self.err_expr(span);
                };
                let mut full_args = adt_args;
                full_args.extend(method_args);
                let expected_self = self
                    .types
                    .subst(self.items.func(method.fn_ref).params[0].ty, &full_args);
                let expected_self = self.types.shallow(expected_self);
                let rec_expr = if let TyData::Ref { mutable, .. } = *self.types.data(expected_self)
                {
                    if matches!(self.types.data(rec_ty), TyData::Ref { .. }) {
                        receiver
                    } else if let TyData::ScopePtr {
                        scope,
                        addr,
                        pointee,
                    } = *self.types.data(rec_ty)
                    {
                        let arena = self.resolve_scope_deref_arena(&receiver, scope, addr);
                        let deref_expr = Expr {
                            kind: ExprKind::ScopeDeref {
                                ptr: Box::new(receiver),
                                arena,
                                addr,
                            },
                            ty: pointee,
                            span: object.span,
                        };
                        let borrow_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable,
                            pointee,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable,
                                place: Box::new(deref_expr),
                                two_phase: mutable,
                            },
                            ty: borrow_ty,
                            span: object.span,
                        }
                    } else {
                        if mutable {
                            self.check_mutable_place(&receiver, "borrowed mutably");
                        }
                        let borrow_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable,
                            pointee: rec_ty,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable,
                                place: Box::new(receiver),
                                two_phase: mutable,
                            },
                            ty: borrow_ty,
                            span: object.span,
                        }
                    }
                } else {
                    receiver
                };
                return self.direct_call_with_args(
                    method.fn_ref,
                    full_args,
                    Some(rec_expr),
                    arguments,
                    span,
                );
            }
            let found_inherent_method = self.items.inherent_impls.iter().find_map(|imp| {
                let impl_args = self.items.match_inherent_impl(imp, self_ty, self.types)?;
                imp.methods
                    .iter()
                    .find(|m| m.name == *mname)
                    .cloned()
                    .map(|m| (m, impl_args, false))
            });
            if let Some((method, impl_args, _is_managed)) = found_inherent_method {
                if let TyData::Adt { adt, .. } = *self.types.data(self_ty)
                    && self.items.adt(adt).kind == AdtKind::Enum
                    && self.items.adt(adt).variant_named(mname).is_some()
                {
                    let adt_name = self.items.adt(adt).name.clone();
                    self.error(
                        diag::UNKNOWN_FIELD,
                        span,
                        format!(
                            "ambiguous member `.{mname}` on enum `{adt_name}`: both a variant and a method share this name"
                        ),
                    );
                    return self.err_expr(span);
                }
                if !method.public && self.current_module != method.module {
                    self.error("E-VISIBILITY", span, format!("method `{mname}` is private"));
                    return self.err_expr(span);
                }
                if !method.has_self {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!("associated function `{mname}` takes no `self` receiver"),
                    );
                    return self.err_expr(span);
                }
                let method_n = self
                    .items
                    .func(method.fn_ref)
                    .generics
                    .len()
                    .saturating_sub(method.impl_generic_count);
                let Some(method_args) =
                    self.resolve_explicit_type_args(explicit.map(Vec::as_slice), method_n, span)
                else {
                    return self.err_expr(span);
                };
                let mut full_args = impl_args;
                full_args.extend(method_args);
                let expected_self = self
                    .types
                    .subst(self.items.func(method.fn_ref).params[0].ty, &full_args);
                let expected_self = self.types.shallow(expected_self);
                let rec_expr = if let TyData::Ref { mutable, .. } = *self.types.data(expected_self)
                {
                    if matches!(self.types.data(rec_ty), TyData::Ref { .. }) {
                        receiver
                    } else if let TyData::ScopePtr {
                        scope,
                        addr,
                        pointee,
                    } = *self.types.data(rec_ty)
                    {
                        let arena = self.resolve_scope_deref_arena(&receiver, scope, addr);
                        let deref_expr = Expr {
                            kind: ExprKind::ScopeDeref {
                                ptr: Box::new(receiver),
                                arena,
                                addr,
                            },
                            ty: pointee,
                            span: object.span,
                        };
                        let borrow_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable,
                            pointee,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable,
                                place: Box::new(deref_expr),
                                two_phase: mutable,
                            },
                            ty: borrow_ty,
                            span: object.span,
                        }
                    } else {
                        if mutable {
                            self.check_mutable_place(&receiver, "borrowed mutably");
                        }
                        let borrow_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable,
                            pointee: rec_ty,
                        });
                        Expr {
                            kind: ExprKind::Borrow {
                                mutable,
                                place: Box::new(receiver),
                                two_phase: mutable,
                            },
                            ty: borrow_ty,
                            span: object.span,
                        }
                    }
                } else {
                    receiver
                };
                return self.direct_call_with_args(
                    method.fn_ref,
                    full_args,
                    Some(rec_expr),
                    arguments,
                    span,
                );
            }
            if let TyData::Dyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings,
            }
            | TyData::BoxDyn {
                trait_ref: tr,
                trait_args,
                trait_regions,
                assoc_bindings,
                ..
            } = self.types.data(self_ty).clone()
            {
                if explicit.is_some() {
                    self.error(
                        diag::TYPE_ARGUMENT,
                        span,
                        format!("dyn method `{mname}` does not accept explicit type arguments"),
                    );
                    return self.err_expr(span);
                }
                let tr_decl = self.items.trait_decl(tr);
                let tr_region_count = tr_decl.region_params.len();
                if let Some((raw_idx, m)) = tr_decl
                    .methods
                    .iter()
                    .enumerate()
                    .find(|(_, m)| m.name == *mname)
                {
                    if let Err(msg) = self.items.check_dyn_method_dispatchable(
                        tr,
                        m,
                        &trait_args,
                        &assoc_bindings,
                        self.types,
                    ) {
                        self.error(diag::GENERIC_BOUND, span, msg);
                        return self.err_expr(span);
                    }
                    let dispatchable = self.items.dyn_dispatchable_methods(
                        tr,
                        &trait_args,
                        &assoc_bindings,
                        self.types,
                    );
                    let Some(slot) = dispatchable.iter().position(|&idx| idx == raw_idx) else {
                        self.error(
                            diag::GENERIC_BOUND,
                            span,
                            format!("method `{mname}` is not dyn-dispatchable"),
                        );
                        return self.err_expr(span);
                    };
                    let m_params = m.params.clone();
                    let m_result = m.result;
                    let m_requires_trust = m.requires_trust;
                    if m_requires_trust && self.in_unsafe == 0 {
                        self.error(
                            diag::TRUST_REQUIRED,
                            span,
                            format!(
                                "calling `with trust` dyn trait method `{mname}` requires a `trust {{ ... }}` block"
                            ),
                        );
                    }
                    if arguments.len() + 1 != m_params.len() {
                        self.error(
                            diag::CALL_ARITY,
                            span,
                            format!(
                                "method `{mname}` expects {} argument(s), found {}",
                                m_params.len().saturating_sub(1),
                                arguments.len()
                            ),
                        );
                        return self.err_expr(span);
                    }
                    let recv_region = if let TyData::Ref { region, .. } =
                        *self.types.data(self.types.shallow(m_params[0]))
                    {
                        region
                    } else {
                        None
                    };
                    let mut method_region_map: Vec<Option<u32>> = (0..tr_region_count)
                        .map(|i| {
                            if recv_region == Some(i as u32) {
                                None
                            } else {
                                trait_regions.get(i).copied().flatten()
                            }
                        })
                        .collect();
                    // If the receiver had no explicit trait lifetime args in source
                    // (e.g. elided or erased), keep length == tr_region_count so
                    // method-local lifetimes (`>= tr_region_count`) still erase to `None`.
                    method_region_map.resize(tr_region_count, None);
                    let method_addr_map: Vec<ScopeAddrSpec> = (0..tr_region_count)
                        .map(|i| match trait_regions.get(i).copied().flatten() {
                            Some(r) if (r as usize) < self.decl.region_params.len() => {
                                ScopeAddrSpec::Param(r)
                            }
                            _ => ScopeAddrSpec::NATIVE,
                        })
                        .collect();
                    let rec_expr = if let TyData::Ref { mutable, .. } =
                        *self.types.data(self.types.shallow(m_params[0]))
                    {
                        if let TyData::Ref {
                            mutable: rec_mut, ..
                        } = *self.types.data(rec_ty)
                        {
                            if mutable && !rec_mut {
                                self.error(
                                    diag::TYPE_MISMATCH,
                                    object.span,
                                    format!(
                                        "cannot call `self~` method `{mname}` through shared `dyn` reference"
                                    ),
                                );
                                return self.err_expr(span);
                            }
                            let want_ref = self.types.intern(TyData::Ref {
                                region: None,
                                mutable,
                                pointee: self_ty,
                            });
                            let mut coerced = self.coerce_arg(receiver, want_ref, object.span);
                            if let ExprKind::Borrow {
                                mutable: true,
                                two_phase,
                                ..
                            } = &mut coerced.kind
                            {
                                *two_phase = true;
                            }
                            coerced
                        } else if let TyData::ScopePtr { scope, addr, .. } =
                            *self.types.data(rec_ty)
                        {
                            let arena = self.resolve_scope_deref_arena(&receiver, scope, addr);
                            let deref_expr = Expr {
                                kind: ExprKind::ScopeDeref {
                                    ptr: Box::new(receiver),
                                    arena,
                                    addr,
                                },
                                ty: self_ty,
                                span: object.span,
                            };
                            let borrow_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable,
                                pointee: self_ty,
                            });
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable,
                                    place: Box::new(deref_expr),
                                    two_phase: mutable,
                                },
                                ty: borrow_ty,
                                span: object.span,
                            }
                        } else {
                            if mutable {
                                self.check_mutable_place(&receiver, "exclusively borrowed");
                            }
                            let borrow_ty = self.types.intern(TyData::Ref {
                                region: None,
                                mutable,
                                pointee: rec_ty,
                            });
                            Expr {
                                kind: ExprKind::Borrow {
                                    mutable,
                                    place: Box::new(receiver),
                                    two_phase: mutable,
                                },
                                ty: borrow_ty,
                                span: object.span,
                            }
                        }
                    } else {
                        if matches!(self.types.data(rec_ty), TyData::ScopePtr { .. }) {
                            self.error(
                                diag::TYPE_MISMATCH,
                                span,
                                format!(
                                    "cannot call consuming `self` method `{mname}` on copyable `dyn Trait@p` scope pointer"
                                ),
                            );
                            return self.err_expr(span);
                        }
                        if matches!(self.types.data(rec_ty), TyData::Ref { .. }) {
                            self.error(
                                diag::TYPE_MISMATCH,
                                span,
                                format!(
                                    "cannot call consuming `self` method `{mname}` through borrowed `dyn` reference"
                                ),
                            );
                            return self.err_expr(span);
                        }
                        receiver
                    };
                    let mut args = Vec::with_capacity(arguments.len());
                    for (a, pt) in arguments.iter().zip(&m_params[1..]) {
                        let expected = self.types.subst_with_self(*pt, &trait_args, self_ty);
                        let expected =
                            self.types
                                .subst_self_assoc(expected, self_ty, tr, &assoc_bindings);
                        let expected = self.types.subst_regions(expected, &method_region_map);
                        let expected = self.types.subst_scope_addrs(expected, &method_addr_map);
                        let expected = self.normalize(expected);
                        let v = self.infer_expected(&a.value, expected);
                        args.push(self.coerce_arg(v, expected, a.span));
                    }
                    let ret = self.types.subst_with_self(m_result, &trait_args, self_ty);
                    let ret = self
                        .types
                        .subst_self_assoc(ret, self_ty, tr, &assoc_bindings);
                    let ret = self.types.subst_regions(ret, &method_region_map);
                    let ret = self.types.subst_scope_addrs(ret, &method_addr_map);
                    let ret = self.normalize(ret);
                    return Expr {
                        kind: ExprKind::DynCall {
                            object: Box::new(rec_expr),
                            slot: slot as u32,
                            args,
                        },
                        ty: ret,
                        span,
                    };
                }
            }
            let resolved_self_ty = self_ty;
            let bounded_traits = match self.types.data(self_ty).clone() {
                TyData::Param(param_idx) => Some(
                    self.decl
                        .generics
                        .get(param_idx as usize)
                        .map(|g| g.traits.clone())
                        .unwrap_or_default(),
                ),
                TyData::OpaqueReturn { owner, owner_args } => Some(
                    self.items
                        .opaque_return_bounds(owner, &owner_args, self.types)
                        .map(|g| g.traits)
                        .unwrap_or_default(),
                ),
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
                | TyData::Dyn { .. }
                | TyData::DynCallable { .. }
                | TyData::BoxDyn { .. }
                | TyData::SelfParam
                | TyData::Assoc { .. }
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => None,
            };
            let found_trait = if let Some(bounds) = bounded_traits {
                let mut found = None;
                'search_bounds: for bound in &bounds {
                    let closure = self
                        .items
                        .supertrait_closure(bound, Some(self_ty), self.types);
                    for entailed in closure {
                        let tr = self.items.trait_decl(entailed.trait_ref);
                        if let Some(m) = tr
                            .methods
                            .iter()
                            .find(|m| m.name == *mname && !m.params.is_empty())
                        {
                            found = Some((
                                entailed.trait_ref,
                                entailed.trait_args,
                                m.generics.clone(),
                                m.params.clone(),
                                m.result,
                                m.requires_trust,
                            ));
                            break 'search_bounds;
                        }
                    }
                }
                if found.is_none() {
                    // Also allow blanket impls whose bounds are satisfied by `Param` or `OpaqueReturn`.
                    let env_generics = &self.decl.generics;
                    found = self.items.trait_impls.iter().find_map(|imp| {
                        let impl_args =
                            self.items
                                .match_impl_in_env(imp, self_ty, env_generics, self.types)?;
                        let tr = self.items.trait_decl(imp.trait_ref);
                        tr.methods
                            .iter()
                            .find(|m| m.name == *mname && !m.params.is_empty())
                            .map(|m| {
                                let resolved_targs: Vec<Ty> = imp
                                    .trait_args
                                    .iter()
                                    .map(|t| self.types.subst(*t, &impl_args))
                                    .collect();
                                (
                                    imp.trait_ref,
                                    resolved_targs,
                                    m.generics.clone(),
                                    m.params.clone(),
                                    m.result,
                                    m.requires_trust,
                                )
                            })
                    });
                }
                found
            } else {
                let env_generics = &self.decl.generics;
                let try_lookup = |target_ty: Ty, types: &mut Types| {
                    self.items.trait_impls.iter().find_map(|imp| {
                        let impl_args =
                            self.items
                                .match_impl_in_env(imp, target_ty, env_generics, types)?;
                        let tr = self.items.trait_decl(imp.trait_ref);
                        tr.methods
                            .iter()
                            .find(|m| m.name == *mname && !m.params.is_empty())
                            .map(|m| {
                                let resolved_targs: Vec<Ty> = imp
                                    .trait_args
                                    .iter()
                                    .map(|t| types.subst(*t, &impl_args))
                                    .collect();
                                (
                                    imp.trait_ref,
                                    resolved_targs,
                                    m.generics.clone(),
                                    m.params.clone(),
                                    m.result,
                                    m.requires_trust,
                                )
                            })
                    })
                };
                try_lookup(self_ty, self.types)
            };
            let self_ty = resolved_self_ty;
            if let Some((tr_ref, tr_args, m_generics, m_params, m_result, m_requires_trust)) =
                found_trait
            {
                if m_requires_trust && self.in_unsafe == 0 {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        format!(
                            "calling `with trust` trait method `{mname}` requires a `trust {{ ... }}` block"
                        ),
                    );
                }
                if arguments.len() + 1 != m_params.len() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "method `{mname}` expects {} argument(s), found {}",
                            m_params.len().saturating_sub(1),
                            arguments.len()
                        ),
                    );
                    return self.err_expr(span);
                }
                let Some(method_args) = self.resolve_explicit_type_args(
                    explicit.map(Vec::as_slice),
                    m_generics.len(),
                    span,
                ) else {
                    return self.err_expr(span);
                };
                let mut full_subst = tr_args.clone();
                full_subst.extend(method_args.iter().copied());
                let expected_self = self
                    .types
                    .subst_with_self(m_params[0], &full_subst, self_ty);
                let expected_self = self.normalize(expected_self);
                let expected_self_shallow = self.types.shallow(expected_self);
                let rec_expr = if let TyData::Ref { mutable, .. } =
                    *self.types.data(expected_self_shallow)
                    && !matches!(self.types.data(rec_ty), TyData::Ref { .. })
                {
                    let borrow_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable,
                        pointee: rec_ty,
                    });
                    Expr {
                        kind: ExprKind::Borrow {
                            mutable,
                            place: Box::new(receiver),
                            two_phase: mutable,
                        },
                        ty: borrow_ty,
                        span: object.span,
                    }
                } else {
                    receiver
                };
                let mut args = Vec::with_capacity(m_params.len());
                let mut coerced_rec = self.coerce_arg(rec_expr, expected_self, object.span);
                if let ExprKind::Borrow {
                    mutable: true,
                    two_phase,
                    ..
                } = &mut coerced_rec.kind
                {
                    *two_phase = true;
                }
                args.push(coerced_rec);
                let mut full_generics = self.items.trait_decl(tr_ref).generics.clone();
                full_generics.extend(m_generics);
                let saved_callable_hints = self.push_callable_var_hints_with_self(
                    &full_generics,
                    &full_subst,
                    &[],
                    Some(self_ty),
                );
                for (a, pt) in arguments.iter().zip(&m_params[1..]) {
                    let expected = self.types.subst_with_self(*pt, &full_subst, self_ty);
                    let expected = self.normalize(expected);
                    let v = self.infer_expected(&a.value, expected);
                    args.push(self.coerce_arg(v, expected, a.span));
                }
                self.callable_var_hints.truncate(saved_callable_hints);
                let ret = self.types.subst_with_self(m_result, &full_subst, self_ty);
                let ret = self.normalize(ret);
                return Expr {
                    kind: ExprKind::TraitCall {
                        trait_ref: tr_ref,
                        trait_args: tr_args,
                        method_args,
                        self_ty,
                        method: mname.clone(),
                        args,
                    },
                    ty: ret,
                    span,
                };
            }
            if explicit.is_some() {
                self.error(
                    diag::TYPE_ARGUMENT,
                    span,
                    format!("method `{mname}` does not accept explicit type arguments here"),
                );
                return self.err_expr(span);
            }
            fallback_callee = Some(self.member_on_kind(
                receiver,
                &ast::MemberName::Name(mname.clone()),
                callee.span,
            ));
        }

        // Value call: function pointer, closure, `impl` callable or generic `F: Fn*`.
        if explicit.is_some() {
            self.error(
                diag::TYPE_ARGUMENT,
                span,
                "indirect calls take no explicit type arguments",
            );
        }
        let callee_expr = fallback_callee.unwrap_or_else(|| self.infer(callee));
        let raw_ct = self.normalize(callee_expr.ty);
        if let TyData::ScopePtr {
            scope,
            addr,
            pointee,
        } = *self.types.data(raw_ct)
        {
            let pt_norm = self.normalize(pointee);
            if let TyData::DynCallable {
                kind,
                params,
                result,
            } = self.types.data(pt_norm).clone()
            {
                if kind == ClosureKind::FnOnce {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot invoke consuming `dyn Fn(...)@p` through copyable scope pointer; use `dyn Fn^(...)@p` or `dyn Fn~(...)@p`",
                    );
                    return self.err_expr(span);
                }
                if arguments.len() != params.len() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "dynamic callable expects {} argument(s), found {}",
                            params.len(),
                            arguments.len()
                        ),
                    );
                    return self.err_expr(span);
                }
                let mutable = kind == ClosureKind::FnMut;
                let arena = self.resolve_scope_deref_arena(&callee_expr, scope, addr);
                let cspan = callee_expr.span;
                let deref_expr = Expr {
                    kind: ExprKind::ScopeDeref {
                        ptr: Box::new(callee_expr),
                        arena,
                        addr,
                    },
                    ty: pt_norm,
                    span: cspan,
                };
                let borrow_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: pt_norm,
                });
                let obj_expr = Expr {
                    kind: ExprKind::Borrow {
                        mutable,
                        place: Box::new(deref_expr),
                        two_phase: mutable,
                    },
                    ty: borrow_ty,
                    span: cspan,
                };
                let mut args = Vec::with_capacity(arguments.len());
                for (a, p) in arguments.iter().zip(&params) {
                    let v = self.infer_expected(&a.value, *p);
                    args.push(self.coerce_arg(v, *p, a.span));
                }
                return Expr {
                    kind: ExprKind::DynCall {
                        object: Box::new(obj_expr),
                        slot: 0,
                        args,
                    },
                    ty: result,
                    span,
                };
            }
        }
        if let TyData::Ref {
            mutable: rec_mut,
            pointee,
            ..
        } = *self.types.data(raw_ct)
        {
            let pt_norm = self.normalize(pointee);
            if let TyData::DynCallable {
                kind,
                params,
                result,
            } = self.types.data(pt_norm).clone()
            {
                if kind == ClosureKind::FnOnce {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot invoke consuming `dyn Fn(...)` through borrowed reference",
                    );
                    return self.err_expr(span);
                }
                if kind == ClosureKind::FnMut && !rec_mut {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot invoke `dyn Fn~(...)` through shared reference",
                    );
                    return self.err_expr(span);
                }
                if arguments.len() != params.len() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "dynamic callable expects {} argument(s), found {}",
                            params.len(),
                            arguments.len()
                        ),
                    );
                    return self.err_expr(span);
                }
                let want_ref = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: kind == ClosureKind::FnMut,
                    pointee: pt_norm,
                });
                let cspan = callee_expr.span;
                let obj_expr = self.coerce_arg(callee_expr, want_ref, cspan);
                let mut args = Vec::with_capacity(arguments.len());
                for (a, p) in arguments.iter().zip(&params) {
                    let v = self.infer_expected(&a.value, *p);
                    args.push(self.coerce_arg(v, *p, a.span));
                }
                return Expr {
                    kind: ExprKind::DynCall {
                        object: Box::new(obj_expr),
                        slot: 0,
                        args,
                    },
                    ty: result,
                    span,
                };
            }
        }
        let callee_expr = self.auto_deref(callee_expr);
        let ct = self.types.shallow(callee_expr.ty);
        if let TyData::FnPtr {
            params,
            result,
            requires_trust,
            ..
        } = self.types.data(ct).clone()
        {
            if requires_trust && self.in_unsafe == 0 {
                self.error(
                    diag::TRUST_REQUIRED,
                    span,
                    "calling a `with trust` function pointer requires a `trust { ... }` block",
                );
            }
            if arguments.len() != params.len() {
                self.error(
                    diag::CALL_ARITY,
                    span,
                    format!(
                        "function expects {} argument(s), found {}",
                        params.len(),
                        arguments.len()
                    ),
                );
                return self.err_expr(span);
            }
            let mut args = Vec::new();
            for (idx, (a, p)) in arguments.iter().zip(&params).enumerate() {
                let v = self.infer_expected(&a.value, *p);
                args.push(self.coerce_arg_with(
                    v,
                    *p,
                    a.span,
                    ExpectedOrigin::IndirectCallArg {
                        param_idx: idx as u32,
                    },
                ));
            }
            Expr {
                kind: ExprKind::IndirectCall {
                    callee: Box::new(callee_expr),
                    args,
                },
                ty: result,
                span,
            }
        } else if let TyData::Opaque(OpaqueKind::ForeignCallback { params, result }) =
            self.types.data(ct).clone()
        {
            if self.in_unsafe == 0 {
                self.error(
                    diag::TRUST_REQUIRED,
                    span,
                    "calling an `extern \"C\"` function pointer requires a `trust { ... }` block",
                );
            }
            for &p in &params {
                let np = self.types.shallow(p);
                if !crate::items::decls::is_c_abi_param(np, self.types) {
                    self.error(
                        diag::FFI_DECLARATION,
                        span,
                        "extern \"C\" function pointer parameter type is outside the C value ABI",
                    );
                }
            }
            let nr = self.types.shallow(result);
            if !matches!(self.types.data(nr), TyData::Unit)
                && !crate::items::decls::is_c_abi_param(nr, self.types)
            {
                self.error(
                    diag::FFI_DECLARATION,
                    span,
                    "extern \"C\" function pointer return type is outside the C value ABI",
                );
            }
            if arguments.len() != params.len() {
                self.error(
                    diag::CALL_ARITY,
                    span,
                    format!(
                        "function expects {} argument(s), found {}",
                        params.len(),
                        arguments.len()
                    ),
                );
                return self.err_expr(span);
            }
            let mut args = Vec::new();
            for (idx, (a, p)) in arguments.iter().zip(&params).enumerate() {
                let v = self.infer_expected(&a.value, *p);
                args.push(self.coerce_arg_with(
                    v,
                    *p,
                    a.span,
                    ExpectedOrigin::IndirectCallArg {
                        param_idx: idx as u32,
                    },
                ));
            }
            Expr {
                kind: ExprKind::IndirectCall {
                    callee: Box::new(callee_expr),
                    args,
                },
                ty: result,
                span,
            }
        } else if matches!(self.types.data(ct), TyData::Var(_)) {
            let mut args = Vec::with_capacity(arguments.len());
            let mut param_tys = Vec::with_capacity(arguments.len());
            for a in arguments {
                let v = self.infer(&a.value);
                param_tys.push(v.ty);
                args.push(v);
            }
            let result = self.types.fresh(VarKind::General);
            let fn_ptr = self.types.intern(TyData::FnPtr {
                params: param_tys,
                result,
                requires_trust: false,
                sync_only: false,
            });
            self.unify(ct, fn_ptr, span);
            Expr {
                kind: ExprKind::IndirectCall {
                    callee: Box::new(callee_expr),
                    args,
                },
                ty: result,
                span,
            }
        } else if let TyData::Opaque(OpaqueKind::AsyncTaskReservation {
            region,
            target_fn,
            type_args,
            params,
            result,
        }) = self.types.data(ct).clone()
        {
            self.infer_reservation_start(
                callee_expr,
                region,
                target_fn,
                type_args,
                params,
                result,
                arguments,
                span,
            )
        } else {
            if let Some((kind, params, result, src)) = self.callable_view(ct) {
                let mode = match kind {
                    ClosureKind::Fn => ClosureCallMode::Shared,
                    ClosureKind::FnMut => ClosureCallMode::Mut,
                    ClosureKind::FnOnce => ClosureCallMode::Once,
                };
                if mode == ClosureCallMode::Mut
                    && src == CallableSource::Direct
                    && is_place(&callee_expr.kind)
                {
                    self.check_mutable_place(&callee_expr, "called as a mutable closure");
                }
                if mode == ClosureCallMode::Once {
                    let mut cur = &callee_expr;
                    while let ExprKind::Field { base, .. }
                    | ExprKind::TupleField { base, .. }
                    | ExprKind::Index { base, .. } = &cur.kind
                    {
                        cur = base;
                    }
                    if let ExprKind::Deref(base) = &cur.kind {
                        let bt = self.types.shallow(base.ty);
                        if matches!(self.types.data(bt), TyData::Ref { .. }) {
                            self.error(
                                diag::ASSIGN_IMMUTABLE,
                                span,
                                "cannot call a consuming `Fn` closure behind a borrowed reference",
                            );
                        }
                    } else if matches!(cur.kind, ExprKind::ScopeDeref { .. }) {
                        self.error(
                            diag::ASSIGN_IMMUTABLE,
                            span,
                            "cannot call a consuming `Fn` closure behind a scope pointer",
                        );
                    }
                }
                if arguments.len() != params.len() {
                    self.error(
                        diag::CALL_ARITY,
                        span,
                        format!(
                            "closure expects {} argument(s), found {}",
                            params.len(),
                            arguments.len()
                        ),
                    );
                    return self.err_expr(span);
                }
                let mut args = Vec::new();
                for (a, p) in arguments.iter().zip(&params) {
                    let v = self.infer_expected(&a.value, *p);
                    args.push(self.coerce_arg(v, *p, a.span));
                }
                Expr {
                    kind: ExprKind::ClosureCall {
                        closure: Box::new(callee_expr),
                        mode,
                        args,
                    },
                    ty: result,
                    span,
                }
            } else if matches!(self.types.data(ct), TyData::Error) {
                self.err_expr(span)
            } else {
                self.unsupported("calls of values and methods", span);
                self.err_expr(span)
            }
        }
    }
}
