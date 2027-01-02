use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    fn is_builtin_scalar(&self, ty: Ty) -> bool {
        match self.types.data(self.types.shallow(ty)) {
            TyData::Int(_) | TyData::Float(_) | TyData::Bool => true,
            TyData::Var(v) => matches!(self.types.var_kind(*v), VarKind::Int | VarKind::Float),
            TyData::Unit
            | TyData::Never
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
            | TyData::Error => false,
        }
    }

    /// Reads one layer through a safe scalar borrow (`T^` or `T~` where `T` is
    /// an integer, float, or `bool`, including inferred numeric literals) for
    /// built-in scalar operations. Never recurses and never dereferences raw
    /// pointers, scope pointers, optionals, error unions, or unproved generic
    /// parameters.
    pub(super) fn scalar_read(&mut self, expr: Expr) -> Expr {
        let et = self.normalize(expr.ty);
        if let TyData::Ref { pointee, .. } = self.types.data(et).clone() {
            let pt = self.normalize(pointee);
            if self.is_builtin_scalar(pt) {
                let span = expr.span;
                return Expr {
                    kind: ExprKind::Deref(Box::new(expr)),
                    ty: pt,
                    span,
                };
            }
        }
        expr
    }

    /// Selects one layer through a safe scalar borrow (`T~` or `T^`) for
    /// in-place compound assignment (`+=`, `-=`, etc.). Wrapping `T^` into
    /// `Deref` ensures `check_assignable` emits the exact shared-reference
    /// mutation error rather than silently treating the binding as a slot.
    pub(super) fn scalar_compound_target(&mut self, place: Expr) -> Expr {
        let pt = self.normalize(place.ty);
        if let TyData::Ref { pointee, .. } = self.types.data(pt).clone() {
            let inner = self.normalize(pointee);
            if self.is_builtin_scalar(inner) {
                let span = place.span;
                return Expr {
                    kind: ExprKind::Deref(Box::new(place)),
                    ty: inner,
                    span,
                };
            }
        }
        place
    }

    pub fn infer(&mut self, e: &ast::Expr) -> Expr {
        if let Some(cap) = self.maybe_eval_go_parent_expr(e, None) {
            return cap;
        }
        let span = e.span;
        let mk = |kind, ty| Expr { kind, ty, span };
        match &e.kind {
            ast::ExprKind::Literal(ast::Literal::String(raw)) => {
                let bytes = Self::parse_string_bytes(raw);
                let u8_ty = self.types.intern(TyData::Int(IntTy::U8));
                let slice_ty = self.types.intern(TyData::Slice(u8_ty));
                let ref_ty = self.types.intern(TyData::Ref {
                    region: None,
                    mutable: false,
                    pointee: slice_ty,
                });
                mk(ExprKind::StaticUtf(bytes), ref_ty)
            }
            ast::ExprKind::Literal(l) => match self.literal(l, span) {
                Some((lit, ty)) => mk(ExprKind::Lit(lit), ty),
                None => self.err_expr(span),
            },
            ast::ExprKind::Name(n) => {
                if let Some(&l) = self.hidden_pipe_locals.get(n.as_str()) {
                    let ty = self.locals[l.0 as usize].ty;
                    return mk(ExprKind::Local(l), ty);
                }
                if let Some(l) = self.lookup_local(n) {
                    let ty = self.locals[l.0 as usize].ty;
                    return mk(ExprKind::Local(l), ty);
                }
                if let Some(captured) = self.capture_outer(n, span) {
                    return captured;
                }
                if let Some((idx, g)) = self
                    .decl
                    .generics
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, g)| g.name == *n && g.const_ty.is_some())
                {
                    let ty = g.const_ty.unwrap();
                    return mk(ExprKind::ConstGeneric(idx as u32), ty);
                }
                match self
                    .items
                    .lookup_item(self.current_module, std::slice::from_ref(n))
                {
                    Some(ItemRef::Fn(f)) => self.fn_value(f, span),
                    Some(ItemRef::Const(c)) => self.infer_const_ref(c, span),
                    Some(ItemRef::Foreign(f)) => {
                        let decl = self.items.foreign(f);
                        let ty = self
                            .types
                            .intern(TyData::Opaque(OpaqueKind::ForeignCallback {
                                params: decl.params.clone(),
                                result: decl.result,
                            }));
                        mk(ExprKind::ForeignRef(f), ty)
                    }
                    Some(ItemRef::Adt(adt))
                        if matches!(self.types.data(self.ret_ty), TyData::Type)
                            && self.items.adt(adt).generics.is_empty()
                            && self.items.adt(adt).region_params == 0 =>
                    {
                        let val_ty = self.adt_ty(adt, &[]);
                        let meta_ty = self.types.meta_type();
                        mk(ExprKind::Lit(Lit::Int(val_ty.0 as i128)), meta_ty)
                    }
                    Some(ItemRef::Adt(_) | ItemRef::Trait(_) | ItemRef::TypeAlias(_, _)) => {
                        self.error(diag::NAME_UNRESOLVED, span, format!("`{n}` is a type"));
                        self.err_expr(span)
                    }
                    None => {
                        if n == "None" {
                            let args = self.fresh_args(AdtRef(0));
                            let ty = self.adt_ty(AdtRef(0), &args);
                            return Expr {
                                kind: ExprKind::Adt {
                                    adt: AdtRef(0),
                                    variant: 0,
                                    args,
                                    fields: Vec::new(),
                                    eval_order: Vec::new(),
                                },
                                ty,
                                span,
                            };
                        }
                        if n == "Some" {
                            self.error(
                                diag::ENUM_ARITY,
                                span,
                                "`Some` is a pre-imported `Option` constructor and requires an argument: `Some(value)`",
                            );
                            return self.err_expr(span);
                        }
                        if n != "Type"
                            && let Some(scalar) = scalar_type(n)
                        {
                            let val_ty = self.types.intern(scalar);
                            let meta_ty = self.types.meta_type();
                            return mk(ExprKind::Lit(Lit::Int(val_ty.0 as i128)), meta_ty);
                        }
                        self.report_unknown_name(n, span);
                        self.err_expr(span)
                    }
                }
            }
            ast::ExprKind::Group(inner) => self.infer(inner),
            ast::ExprKind::Tuple(items) => {
                if items.is_empty() {
                    let ty = self.types.unit();
                    return mk(ExprKind::Lit(Lit::Unit), ty);
                }
                let items: Vec<Expr> = items.iter().map(|i| self.infer(i)).collect();
                let ty = self
                    .types
                    .intern(TyData::Tuple(items.iter().map(|i| i.ty).collect()));
                mk(ExprKind::Tuple(items), ty)
            }
            ast::ExprKind::Array(items) => {
                let element = self.types.fresh(VarKind::General);
                let first_span = items.first().map(|i| i.span);
                let items: Vec<Expr> = items
                    .iter()
                    .enumerate()
                    .map(|(idx, i)| {
                        let x = self.infer(i);
                        self.coerce_with(
                            &x,
                            element,
                            i.span,
                            ExpectedOrigin::ArrayElement {
                                first_span: (idx > 0).then_some(first_span).flatten(),
                            },
                        );
                        x
                    })
                    .collect();
                let Ok(length) = u32::try_from(items.len()) else {
                    self.diags.push(diag::limit("array literal too long", span));
                    return self.err_expr(span);
                };
                let ty = self.types.intern(TyData::Array { element, length });
                mk(ExprKind::Array(items), ty)
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                self.infer_array_repeat(value, length, None, span)
            }
            ast::ExprKind::Not { expr } => self.infer_not(expr, span),
            ast::ExprKind::Neg { expr } => self.infer_neg(expr, span),
            ast::ExprKind::Borrow { expr, unique } => self.infer_borrow(expr, *unique, None, span),
            ast::ExprKind::Deref { expr } => self.infer_deref(expr, span),
            ast::ExprKind::NumericCast { expr, target, .. } => {
                let target_ty =
                    if let Some(td @ (TyData::Int(_) | TyData::Float(_))) = scalar_type(target) {
                        self.types.intern(td)
                    } else {
                        self.error(
                            diag::NUMERIC_CONVERSION,
                            span,
                            "checked numeric cast `:>` requires a built-in numeric target type",
                        );
                        return self.err_expr(span);
                    };
                let operand = self.infer(expr);
                let operand = self.scalar_read(operand);
                Expr {
                    kind: ExprKind::Convert {
                        operand: Box::new(operand),
                    },
                    ty: target_ty,
                    span,
                }
            }
            ast::ExprKind::Xor { left, right } => self.infer_xor(left, right, span),
            ast::ExprKind::Binary { op, left, right } => self.binary(*op, left, right, span),
            ast::ExprKind::Member { object, member } => self.member(e, object, member, span),
            ast::ExprKind::Call { callee, arguments } => self.call(callee, arguments, span),
            ast::ExprKind::Index { object, index } => {
                let base = self.infer(object);
                let base = self.auto_deref(base);
                let idx = self.infer(index);
                let idx = self.scalar_read(idx);
                // An unconstrained literal index is a usize.
                if let TyData::Var(_) = self.types.data(self.types.shallow(idx.ty)) {
                    let usize_ty = self.types.int(IntTy::Usize);
                    let _ = self.types.unify(idx.ty, usize_ty);
                }
                let bt = self.types.shallow(base.ty);
                let element = match self.types.data(bt) {
                    TyData::Array { element, .. }
                    | TyData::ArrayConst { element, .. }
                    | TyData::Slice(element)
                    | TyData::Opaque(OpaqueKind::Vec(element)) => *element,
                    TyData::Error => self.types.error(),
                    TyData::Unit
                    | TyData::Type
                    | TyData::ConstParam(_)
                    | TyData::ConstU32(_)
                    | TyData::Bool
                    | TyData::Never
                    | TyData::Int(_)
                    | TyData::Float(_)
                    | TyData::Adt { .. }
                    | TyData::Tuple(_)
                    | TyData::Ref { .. }
                    | TyData::RawPtr { .. }
                    | TyData::ScopePtr { .. }
                    | TyData::Opaque(_)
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
                    | TyData::Var(_) => {
                        self.error(diag::OPERATOR_TYPE, span, "only arrays can be indexed");
                        self.types.error()
                    }
                };
                mk(
                    ExprKind::Index {
                        base: Box::new(base),
                        index: Box::new(idx),
                    },
                    element,
                )
            }
            ast::ExprKind::Record { ty, base, fields } => {
                let Some(ty) = ty else {
                    self.error(
                        "E-RECORD-NO-CONTEXT",
                        span,
                        "a record literal needs its type name",
                    );
                    return self.err_expr(span);
                };
                let (ty_base, explicit_args) =
                    if let ast::ExprKind::TypeApply { callee, arguments } = &ty.kind {
                        (callee.as_ref(), Some(arguments.as_slice()))
                    } else {
                        (ty.as_ref(), None)
                    };
                let Some(path) = Self::expr_path(ty_base) else {
                    self.unsupported("computed record types", span);
                    return self.err_expr(span);
                };
                let Some((adt, variant)) = self.resolve_variant_path(&path, span) else {
                    return self.err_expr(span);
                };
                self.record(adt, variant, explicit_args, base.as_deref(), fields, span)
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => self.infer_if_expr(condition, then_body, else_body.as_deref(), None, span),
            ast::ExprKind::While {
                label,
                condition,
                body,
            } => self.infer_while_expr(label.as_ref(), condition, body, span),
            ast::ExprKind::For {
                label,
                pattern,
                iterable,
                body,
            } => self.infer_for_expr(label.as_ref(), pattern, iterable, body, span),
            ast::ExprKind::Loop { label, body } => {
                self.infer_loop_expr(label.as_ref(), body, None, span)
            }
            ast::ExprKind::Unsafe(block) => {
                self.in_unsafe += 1;
                let inner = self.block_value(block, None);
                self.in_unsafe -= 1;
                let ty = inner.ty;
                mk(ExprKind::UnsafeBlock(Box::new(inner)), ty)
            }
            ast::ExprKind::ReceiverMember(name) => {
                let self_expr = if let Some(local) = self.lookup_local("self") {
                    Expr {
                        kind: ExprKind::Local(local),
                        ty: self.locals[local.0 as usize].ty,
                        span,
                    }
                } else if let Some(cap) = self.capture_outer("self", span) {
                    cap
                } else {
                    self.error(
                        diag::NAME_UNRESOLVED,
                        span,
                        format!("receiver member `.{name}` requires `self` in scope"),
                    );
                    return self.err_expr(span);
                };
                self.member_on(self_expr, name, span)
            }
            ast::ExprKind::Ascribed { .. } => {
                self.unsupported("generated type ascriptions", span);
                self.err_expr(span)
            }
            ast::ExprKind::Pipeline { input, target } => {
                // `spec/_zil_design.md §5.4` & `conformance/pipe.json` (`PP02`/`PP03`/`PP04`):
                // Evaluate `input` strictly once BEFORE evaluating `target` (regardless of
                // whether `target` lowers to a direct call, indirect `FnPtr` call, or closure),
                // and never auto-insert `input` into a RHS call's argument list.
                // Use `declare_hidden` + `hidden_pipe_locals` (keyed by an unparseable NUL-prefixed
                // token) so the temporary NEVER enters `self.scopes` and cannot shadow user locals.
                let raw_input = self.infer(input);
                let inferred_scope = self.infer_expr_scope(&raw_input);
                let raw_mut_ref_place = if is_place(&raw_input.kind)
                    && let TyData::Ref {
                        region,
                        mutable: true,
                        pointee,
                    } = *self.types.data(self.types.shallow(raw_input.ty))
                {
                    Some((region, pointee))
                } else {
                    None
                };
                let pipe_local = self.declare_hidden("__pipe_in", raw_input.ty, false, input.span);
                let synth_key = format!("\0pipe_in_{}", pipe_local.0);
                let prev_hidden = self
                    .hidden_pipe_locals
                    .insert(synth_key.clone(), pipe_local);
                let synth_arg = ast::Argument {
                    spread: false,
                    ghost: false,
                    value: ast::Expr {
                        kind: ast::ExprKind::Name(synth_key.clone()),
                        span: input.span,
                        semantic: input.semantic,
                    },
                    span: input.span,
                };
                let diag_start = self.diags.len();
                let mut call_expr = self.call(target, &[synth_arg], span);
                if let Some(old) = prev_hidden {
                    self.hidden_pipe_locals.insert(synth_key, old);
                } else {
                    self.hidden_pipe_locals.remove(&synth_key);
                }
                let target_is_propagate = matches!(target.kind, ast::ExprKind::Propagate { .. });
                for d in &mut self.diags[diag_start..] {
                    if d.code == diag::CALL_ARITY && d.span == Some(span) {
                        d.code = diag::PIPE_NOT_UNARY.to_string();
                    }
                    if target_is_propagate && d.code == diag::TRY_NOT_ERROR {
                        d.notes.push(
                            "postfix `!` binds tighter than `|>`; to propagate the pipeline result, parenthesize it as `(expr |> target)!`".to_string(),
                        );
                    }
                }
                // For a `T~` place input (`p |> f`), match the exact ownership/borrow mode
                // demanded by `target`:
                // - `p |> read` (`T^`) / `p |> i64` (scalar read): shared reborrow `p.*^` so
                //   existing shared borrows of `*p` do not conflict and `p` remains usable.
                // - `p |> mutate` (`T~`): exclusive reborrow `p.*~` so `p` remains usable while
                //   preserving loan exclusivity.
                // - `p |> consume<T>` (by-value move of `T~`): move `p` directly without reborrowing.
                let (input_expr, local_ty) = if let Some((region, pointee)) = raw_mut_ref_place {
                    match Self::classify_pipe_local_use(&call_expr, pipe_local) {
                        PipeLocalUse::SharedOnly => {
                            let shared_ty = self.types.intern(TyData::Ref {
                                region,
                                mutable: false,
                                pointee,
                            });
                            self.locals[pipe_local.0 as usize].ty = shared_ty;
                            Self::retype_pipe_local(&mut call_expr, pipe_local, shared_ty);
                            let init = Expr {
                                kind: ExprKind::Borrow {
                                    mutable: false,
                                    place: Box::new(Expr {
                                        kind: ExprKind::Deref(Box::new(raw_input)),
                                        ty: pointee,
                                        span: input.span,
                                    }),
                                    two_phase: false,
                                },
                                ty: shared_ty,
                                span: input.span,
                            };
                            (init, shared_ty)
                        }
                        PipeLocalUse::ExclusiveReborrow => {
                            let reborrow_ty = self.types.intern(TyData::Ref {
                                region,
                                mutable: true,
                                pointee,
                            });
                            let init = Expr {
                                kind: ExprKind::Borrow {
                                    mutable: true,
                                    place: Box::new(Expr {
                                        kind: ExprKind::Deref(Box::new(raw_input)),
                                        ty: pointee,
                                        span: input.span,
                                    }),
                                    two_phase: false,
                                },
                                ty: reborrow_ty,
                                span: input.span,
                            };
                            (init, reborrow_ty)
                        }
                        PipeLocalUse::Move | PipeLocalUse::Unused => {
                            let ty = raw_input.ty;
                            (raw_input, ty)
                        }
                    }
                } else {
                    let ty = raw_input.ty;
                    (raw_input, ty)
                };
                let pattern = Pat {
                    kind: PatKind::Binding(pipe_local),
                    ty: local_ty,
                    span: input.span,
                };
                if let Some(rs) = inferred_scope {
                    self.record_pat_scope(&pattern, rs);
                }
                let ty = call_expr.ty;
                Expr {
                    kind: ExprKind::Block(vec![
                        Stmt::Let {
                            pattern,
                            init: input_expr,
                        },
                        Stmt::Expr(call_expr),
                    ]),
                    ty,
                    span,
                }
            }
            ast::ExprKind::Match { value, arms } => self.infer_match(value, arms, None, span),
            ast::ExprKind::TypeApply { callee, arguments } => {
                if let Some(path) = Self::expr_path(callee).filter(|p| !self.path_is_value(p))
                    && let Some(ItemRef::Fn(f)) = self.items.lookup_item(self.current_module, &path)
                {
                    let decl = self.items.func(f);
                    let n = decl.generics.len();
                    let explicit_n = decl.explicit_generic_count;
                    let mut explicit_tys = Vec::new();
                    for g in arguments {
                        match g {
                            ast::GenericArg::Type(t) => explicit_tys.push(self.resolve_written(t)),
                            ast::GenericArg::Scope(_) => {}
                            ast::GenericArg::Const(expr) => {
                                explicit_tys.push(self.resolve_const_generic_arg(expr));
                            }
                            ast::GenericArg::AssociatedBinding(_) => {
                                self.unsupported("non-type generic arguments", span);
                                return self.err_expr(span);
                            }
                        }
                    }
                    let type_args = if explicit_tys.is_empty() {
                        (0..n).map(|_| self.types.fresh(VarKind::General)).collect()
                    } else if explicit_tys.len() == n {
                        explicit_tys
                    } else if explicit_tys.len() == explicit_n {
                        let mut full = explicit_tys;
                        for _ in explicit_n..n {
                            full.push(self.types.fresh(VarKind::General));
                        }
                        full
                    } else {
                        self.error(diag::TYPE_ARGUMENT, span, "wrong number of type arguments");
                        return self.err_expr(span);
                    };
                    let decl = self.items.func(f);
                    let requires_trust = decl.requires_trust;
                    let sync_only = decl.sync_only;
                    let params: Vec<Ty> = decl
                        .params
                        .iter()
                        .map(|p| self.types.subst(p.ty, &type_args))
                        .collect();
                    let result = self.types.subst(decl.result, &type_args);
                    let ty = self.types.intern(TyData::FnPtr {
                        params,
                        result,
                        requires_trust,
                        sync_only,
                    });
                    return Expr {
                        kind: ExprKind::FnRef { func: f, type_args },
                        ty,
                        span,
                    };
                }
                self.unsupported("explicit type arguments outside a call", span);
                self.err_expr(span)
            }
            ast::ExprKind::Slice {
                object,
                start,
                end,
                inclusive,
            } => self.infer_slice_borrow(
                object,
                start.as_deref(),
                end.as_deref(),
                *inclusive,
                false,
                span,
            ),
            ast::ExprKind::Propagate { expr: inner } => {
                if self.in_isolated_expr_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot propagate (`!`) out of a field default or constant expression",
                    );
                    return self.err_expr(span);
                }
                if self.in_select_candidate {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot propagate (`!`) out of a `select` candidate expression (`zil_async.md §7.2`)",
                    );
                    return self.err_expr(span);
                }
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot propagate errors out of a `defer` block",
                    );
                    return self.err_expr(span);
                }
                let x = self.infer(inner);
                let xt = self.types.shallow(x.ty);
                let xt_data = self.types.data(xt).clone();
                if let TyData::ErrorUnion {
                    ok: ok_ty,
                    err: err_ty,
                } = xt_data
                {
                    let ret_t = self.types.shallow(self.ret_ty);
                    if let TyData::ErrorUnion { err: ret_err, .. } = self.types.data(ret_t).clone()
                    {
                        let ret_err_s = self.types.shallow(ret_err);
                        let err_s = self.types.shallow(err_ty);
                        let matched = if self.types.can_unify(err_s, ret_err_s) {
                            let _ = self.types.unify(err_s, ret_err_s);
                            true
                        } else if let TyData::Union {
                            members: ret_members,
                            ..
                        } = self.types.data(ret_err_s).clone()
                        {
                            if let TyData::Union {
                                members: src_members,
                                ..
                            } = self.types.data(err_s).clone()
                            {
                                src_members.iter().all(|&sm| {
                                    ret_members.iter().any(|&rm| self.types.can_unify(sm, rm))
                                })
                            } else if let Some(&rm) = ret_members
                                .iter()
                                .find(|&&rm| self.types.can_unify(err_s, rm))
                            {
                                let _ = self.types.unify(err_s, rm);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if !matched {
                            let mut d = diag::error(
                                diag::TRY_ERROR_TYPE,
                                span,
                                "propagation error type does not match or belong to the enclosing function's error type",
                            )
                            .with_reason("try_error_type_mismatch")
                            .with_origin(zil_base::DiagnosticOrigin::RootCause);
                            if let Some(ret_ast) = &self.decl.ast.return_type {
                                d.relate(
                                    zil_base::DiagnosticRole::Expected,
                                    Some(ret_ast.span),
                                    None,
                                    "enclosing function error union declared here",
                                );
                            }
                            self.diags.push(d);
                        }
                    } else if !matches!(self.types.data(ret_t), TyData::Error) {
                        let mut d = diag::error(
                            diag::TRY_RETURN_TYPE,
                            span,
                            "error propagation requires the enclosing function to return an error union",
                        )
                        .with_reason("try_requires_error_union")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause)
                        .with_note("handle `.ok(v)` and `.err(e)` with `match` or change the return type to `T ! E`");
                        if let Some(ret_ast) = &self.decl.ast.return_type {
                            d.relate(
                                zil_base::DiagnosticRole::Expected,
                                Some(ret_ast.span),
                                None,
                                "enclosing function return type declared here",
                            );
                        }
                        self.diags.push(d);
                    }
                    mk(ExprKind::Try(Box::new(x)), ok_ty)
                } else if let TyData::Adt {
                    adt: AdtRef(0),
                    ref args,
                    ..
                } = xt_data
                    && args.len() == 1
                {
                    let ok_ty = args[0];
                    let ret_t = self.types.shallow(self.ret_ty);
                    let ret_data = self.types.data(ret_t).clone();
                    if matches!(ret_data, TyData::Adt { adt: AdtRef(0), .. } | TyData::Error) {
                    } else if let TyData::ErrorUnion { ok: ret_ok, .. } = ret_data {
                        let ret_ok_s = self.types.shallow(ret_ok);
                        if !matches!(
                            self.types.data(ret_ok_s),
                            TyData::Adt { adt: AdtRef(0), .. } | TyData::Error
                        ) {
                            let mut d = diag::error(
                                diag::TRY_RETURN_TYPE,
                                span,
                                "optional propagation requires an optional return type; convert to an error with `x.ok_or(e)!`",
                            )
                            .with_reason("try_requires_option")
                            .with_origin(zil_base::DiagnosticOrigin::RootCause);
                            if let Some(ret_ast) = &self.decl.ast.return_type {
                                d.relate(
                                    zil_base::DiagnosticRole::Expected,
                                    Some(ret_ast.span),
                                    None,
                                    "enclosing function return type declared here",
                                );
                            }
                            self.diags.push(d);
                        }
                    } else {
                        let mut d = diag::error(
                            diag::TRY_RETURN_TYPE,
                            span,
                            "optional propagation requires the enclosing function to return an optional value",
                        )
                        .with_reason("try_requires_option")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause)
                        .with_note("provide a fallback with `?? <default>` or handle `Some(v)` and `None` with `match`");
                        if let Some(ret_ast) = &self.decl.ast.return_type {
                            d.relate(
                                zil_base::DiagnosticRole::Expected,
                                Some(ret_ast.span),
                                None,
                                "enclosing function return type declared here",
                            );
                        }
                        self.diags.push(d);
                    }
                    mk(ExprKind::Try(Box::new(x)), ok_ty)
                } else if matches!(xt_data, TyData::Error) {
                    self.err_expr(span)
                } else {
                    self.diags.push(
                        diag::error(
                            diag::TRY_NOT_ERROR,
                            span,
                            "propagation requires an error union or optional operand",
                        )
                        .with_reason("try_operand_not_fallible")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause),
                    );
                    self.err_expr(span)
                }
            }
            ast::ExprKind::Place { expr: inner, scope } => {
                self.infer_place(inner, scope.as_ref(), None, span)
            }
            ast::ExprKind::AddrOf { expr: inner, write } => {
                let place = self.infer(inner);
                if !is_place(&place.kind) {
                    if !matches!(self.types.data(self.types.shallow(place.ty)), TyData::Error) {
                        self.error(
                            diag::ASSIGN_TARGET,
                            span,
                            "raw address-of requires a place expression",
                        );
                    }
                    return self.err_expr(span);
                }
                if *write {
                    self.check_mutable_place(&place, "taken as a writable raw pointer");
                    self.poison_place_scope(&place);
                }
                let ty = self.types.intern(TyData::RawPtr {
                    write: *write,
                    pointee: place.ty,
                });
                mk(
                    ExprKind::AddrOf {
                        write: *write,
                        place: Box::new(place),
                    },
                    ty,
                )
            }
            ast::ExprKind::OptionalChain { expr, postfix } => {
                self.infer_optional_chain(expr, postfix, span)
            }
            ast::ExprKind::Coalesce { expr, else_expr } => {
                self.infer_coalesce(expr, else_expr, None, span)
            }
            ast::ExprKind::Merge { label, scope, body } => {
                self.infer_merge(label.as_deref(), scope, body, None, span)
            }
            ast::ExprKind::Go { scope, body } => self.infer_go(scope.as_ref(), body, span),
            ast::ExprKind::Select { arms } => self.infer_select(arms, None, span),
            ast::ExprKind::SyncBlock { block } => {
                self.in_sync_depth += 1;
                let inner = self.block_value(block, None);
                self.in_sync_depth -= 1;
                let ty = inner.ty;
                mk(ExprKind::SyncBlock(Box::new(inner)), ty)
            }
            ast::ExprKind::SerialBlock { scope, body } => {
                self.infer_serial_block(scope, body, None, span)
            }
            ast::ExprKind::Block { label, block } => {
                self.infer_block_expr(label.as_deref(), block, None, span)
            }
            ast::ExprKind::Return(val_opt) => {
                if self.in_isolated_expr_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a field default or constant expression",
                    );
                    return self.err_expr(span);
                }
                if self.in_select_candidate {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a `select` candidate expression (`zil_async.md §7.2`)",
                    );
                    return self.err_expr(span);
                }
                if self.in_meta_block_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` inside a `#{ ... }` compile-time block; use a tail expression or `break :label value;`",
                    );
                    return self.err_expr(span);
                }
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a `defer` block",
                    );
                    return self.err_expr(span);
                }
                let ret_ty = self.ret_ty;
                let ret_origin = if self.capture_stack.is_empty() {
                    ExpectedOrigin::FunctionReturn {
                        ret_span: self.decl.ast.return_type.as_ref().map(|r| r.span),
                    }
                } else {
                    ExpectedOrigin::ClosureReturn { ret_span: None }
                };
                let saved_ov = self.override_target_scope;
                if let Some(r_idx) = self.decl.result_scope_param {
                    self.override_target_scope = Some(ResolvedScope {
                        target: ScopeTarget::ParamArena(r_idx),
                        region: Some(r_idx),
                        addr: ScopeAddrSpec::Param(r_idx),
                    });
                }
                let value = match val_opt {
                    Some(v) => {
                        let e = self.infer_expected(v, ret_ty);
                        Some(Box::new(
                            self.coerce_value_with(e, ret_ty, v.span, ret_origin),
                        ))
                    }
                    None => {
                        let unit = self.types.unit();
                        let u = Expr {
                            kind: ExprKind::Lit(Lit::Unit),
                            ty: unit,
                            span,
                        };
                        let coerced = self.coerce_value_with(u, ret_ty, span, ret_origin);
                        if matches!(coerced.kind, ExprKind::Lit(Lit::Unit)) {
                            None
                        } else {
                            Some(Box::new(coerced))
                        }
                    }
                };
                self.override_target_scope = saved_ov;
                mk(ExprKind::Return(value), self.types.never())
            }
            ast::ExprKind::Break { label, value } => {
                self.infer_break(label.as_deref(), value.as_deref(), span)
            }
            ast::ExprKind::Continue(label) => {
                let up = self.resolve_continue_target(label.as_deref(), span);
                mk(ExprKind::Continue(up), self.types.never())
            }
            ast::ExprKind::Closure {
                move_capture,
                params,
                return_type,
                body,
                ..
            } => self.infer_closure(
                *move_capture,
                params,
                return_type.as_ref(),
                body,
                span,
                None,
            ),
            ast::ExprKind::MetaEval(inner) => {
                // Compile-time expressions cannot observe enclosing runtime locals.
                let saved_scopes = std::mem::take(&mut self.scopes);
                self.scopes.push(Vec::new());
                let expr = self.infer(inner);
                self.scopes = saved_scopes;
                let ty = expr.ty;
                mk(ExprKind::CtEval(Box::new(expr)), ty)
            }
            ast::ExprKind::MetaBlock { label, block } => {
                self.infer_meta_block(label.as_deref(), block, span, None)
            }
            ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {
                self.unsupported("compile-time evaluation", span);
                self.err_expr(span)
            }
        }
    }

    pub(super) fn infer_block_expr(
        &mut self,
        label: Option<&str>,
        block: &ast::Block,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let unit = self.types.unit();
        if let Some(lbl) = label {
            self.named_block_scopes.push(ScopeFrame {
                label: Some(lbl.to_owned()),
                target: None,
                lazy_arena_local: None,
                region: None,
                addr: ScopeAddrSpec::NATIVE,
                is_loop_iter: false,
                is_closure_scope: false,
            });
            self.push_labeled_task_scope(lbl.to_owned());
            self.break_targets
                .push(BreakTarget::labeled_block(lbl.to_owned(), expected, false));
            let mut inner = self.block_value(block, expected);
            let target = self.break_targets.pop().expect("balanced break_targets");
            let final_ty = if target.has_break {
                if !self.types.is_never(inner.ty) {
                    if let Some(bt) = target.break_ty {
                        inner = self.coerce_value(inner, bt, block.span);
                        self.unify(inner.ty, bt, block.span);
                    }
                    inner.ty
                } else {
                    target.break_ty.unwrap_or(unit)
                }
            } else {
                inner.ty
            };
            inner = self.pop_and_wrap_task_scope(inner);
            if let Some(frame) = self.named_block_scopes.pop()
                && let Some(aid) = frame.lazy_arena_local
            {
                inner = self.wrap_with_arena_init(aid, frame.addr, inner);
            }
            Expr {
                kind: ExprKind::LabeledBlock(Box::new(inner)),
                ty: final_ty,
                span,
            }
        } else {
            let mut expr = self.block_value(block, expected);
            expr.span = span;
            expr
        }
    }

    pub(super) fn infer_meta_block(
        &mut self,
        label: Option<&str>,
        block: &ast::Block,
        span: Span,
        expected: Option<Ty>,
    ) -> Expr {
        // Compile-time blocks cannot observe enclosing runtime locals, loops, or defers.
        let saved_scopes = std::mem::take(&mut self.scopes);
        self.scopes.push(Vec::new());
        let saved_targets = std::mem::take(&mut self.break_targets);
        let saved_defer = std::mem::replace(&mut self.defer_depth, 0);
        self.in_meta_block_depth += 1;
        let seeded = expected.filter(|t| {
            !matches!(
                *self.types.data(self.types.shallow(*t)),
                TyData::Var(_) | TyData::Error
            )
        });
        let (body, result_ty) = if let Some(lbl) = label {
            self.break_targets
                .push(BreakTarget::labeled_block(lbl.to_owned(), seeded, true));
            let mut inner = self.block_value(block, seeded);
            let target = self.break_targets.pop().expect("balanced break_targets");
            let unit = self.types.unit();
            let final_ty = if target.has_break {
                if !self.types.is_never(inner.ty) {
                    if let Some(bt) = target.break_ty {
                        inner = self.coerce_value(inner, bt, block.span);
                        self.unify(inner.ty, bt, block.span);
                    }
                    inner.ty
                } else {
                    target.break_ty.unwrap_or(unit)
                }
            } else {
                inner.ty
            };
            (
                Expr {
                    kind: ExprKind::LabeledBlock(Box::new(inner)),
                    ty: final_ty,
                    span,
                },
                final_ty,
            )
        } else {
            let inner = self.block_value(block, seeded);
            let ty = inner.ty;
            (inner, ty)
        };
        self.in_meta_block_depth -= 1;
        self.scopes = saved_scopes;
        self.break_targets = saved_targets;
        self.defer_depth = saved_defer;

        Expr {
            kind: ExprKind::CtEval(Box::new(body)),
            ty: result_ty,
            span,
        }
    }

    pub(super) fn resolve_capture_at(
        &mut self,
        depth: usize,
        name: &str,
    ) -> Option<(u32, Ty, Ty, bool, bool)> {
        let found = self.capture_stack[depth]
            .outer
            .iter()
            .rev()
            .find(|(n, ..)| n == name)
            .map(|(_, l, ty, mutable)| (CaptureSource::Local(*l), *ty, *mutable));
        let (source, orig_ty, outer_mut) = if let Some(entry) = found {
            entry
        } else if depth > 0 {
            let (outer_idx, _, orig_ty, _, outer_mut) = self.resolve_capture_at(depth - 1, name)?;
            (CaptureSource::OuterCapture(outer_idx), orig_ty, outer_mut)
        } else {
            return None;
        };

        let existing = self.capture_stack[depth]
            .captures
            .iter()
            .position(|c| c.source == source);
        let idx = if let Some(pos) = existing {
            pos
        } else {
            let move_capture = self.capture_stack[depth].move_capture;
            let moved_direct = self.capture_stack[depth].usage.moved.contains(name);
            let given_direct = self.capture_stack[depth].usage.given.contains(name);
            let mutated_direct = self.capture_stack[depth].usage.mutated.contains(name);
            let called_direct = self.capture_stack[depth].usage.called.contains(name);
            let direct_methods: Vec<String> = self.capture_stack[depth]
                .usage
                .direct_methods
                .iter()
                .filter(|(v, _)| v == name)
                .map(|(_, m)| m.clone())
                .collect();

            let orig_shallow = self.types.shallow(orig_ty);
            let orig_data = self.types.data(orig_shallow).clone();
            let reborrow_mut =
                !move_capture && matches!(orig_data, TyData::Ref { mutable: true, .. });

            let mut method_mutates = false;
            let mut method_moves = false;
            if !move_capture && !reborrow_mut {
                for mname in &direct_methods {
                    match &orig_data {
                        TyData::Adt { adt, .. } => {
                            if let Some(method) = self.items.adt(*adt).method_named(mname)
                                && method.has_self
                            {
                                let self_ty =
                                    self.items.func(method.fn_ref).params.first().map(|p| p.ty);
                                match self_ty.map(|t| self.types.data(self.types.shallow(t))) {
                                    Some(TyData::Ref { mutable: false, .. }) => {}
                                    Some(TyData::Ref { mutable: true, .. }) => {
                                        method_mutates = true;
                                    }
                                    Some(_) => {
                                        method_moves = true;
                                    }
                                    None => {
                                        method_mutates = true;
                                    }
                                }
                            } else {
                                method_mutates = true;
                            }
                        }
                        TyData::Opaque(OpaqueKind::Vec(_)) => match mname.as_str() {
                            "len" | "is_empty" | "capacity" | "get" | "as_slice" | "at" => {}
                            "into_iter" => method_moves = true,
                            _ => method_mutates = true,
                        },
                        TyData::Opaque(OpaqueKind::VecIntoIter(_)) => match mname.as_str() {
                            "len" | "is_empty" => {}
                            _ => method_mutates = true,
                        },
                        TyData::Opaque(OpaqueKind::AsyncTask { .. })
                            if matches!(mname.as_str(), "wait" | "cancel") =>
                        {
                            method_moves = true;
                        }
                        TyData::Opaque(OpaqueKind::AsyncTask { .. }) if mname == "is_ready" => {}
                        TyData::Opaque(OpaqueKind::AsyncTaskGroup)
                            if matches!(
                                mname.as_str(),
                                "capacity" | "available" | "try_reserve"
                            ) => {}
                        TyData::Unit
                        | TyData::Bool
                        | TyData::Never
                        | TyData::Int(_)
                        | TyData::Float(_)
                        | TyData::Ref { .. }
                        | TyData::RawPtr { .. }
                        | TyData::ScopePtr { .. }
                        | TyData::Tuple(_)
                        | TyData::Array { .. }
                        | TyData::Slice(_)
                        | TyData::ErrorUnion { .. }
                        | TyData::Union { .. }
                        | TyData::FnPtr { .. }
                        | TyData::Closure { .. }
                        | TyData::ImplCallable { .. }
                        | TyData::OpaqueReturn { .. }
                        | TyData::Dyn { .. }
                        | TyData::DynCallable { .. }
                        | TyData::BoxDyn { .. }
                        | TyData::Opaque(_)
                        | TyData::Param(_)
                        | TyData::SelfParam
                        | TyData::Assoc { .. }
                        | TyData::ArrayConst { .. }
                        | TyData::ConstParam(_)
                        | TyData::ConstU32(_)
                        | TyData::Type
                        | TyData::Var(_)
                        | TyData::Error => {
                            method_mutates = true;
                        }
                    }
                }
            }

            let value_field_paths: Vec<Vec<String>> = self.capture_stack[depth]
                .usage
                .value_field_paths
                .iter()
                .filter(|(v, _)| v == name)
                .map(|(_, segs)| segs.clone())
                .collect();
            let mut field_moves = false;
            if !move_capture && !reborrow_mut {
                for segs in &value_field_paths {
                    let mut cur_ty = orig_ty;
                    let mut resolved = true;
                    for seg in segs {
                        let s = self.types.shallow(cur_ty);
                        match self.types.data(s).clone() {
                            TyData::Adt { adt, args, .. } => {
                                let decl = self.items.adt(adt);
                                if decl.kind == AdtKind::Record
                                    && let Some(v) = decl.variants.first()
                                    && let Some(f) = v.fields.iter().find(|f| f.name == *seg)
                                {
                                    cur_ty = self.types.subst(f.ty, &args);
                                } else {
                                    resolved = false;
                                    break;
                                }
                            }
                            TyData::Tuple(xs) => {
                                if let Ok(i) = seg.parse::<usize>()
                                    && let Some(&elem) = xs.get(i)
                                {
                                    cur_ty = elem;
                                } else {
                                    resolved = false;
                                    break;
                                }
                            }
                            TyData::Unit
                            | TyData::Bool
                            | TyData::Never
                            | TyData::Int(_)
                            | TyData::Float(_)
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
                                resolved = false;
                                break;
                            }
                        }
                    }
                    if resolved && ty_is_non_copy(self.items, self.types, cur_ty) {
                        field_moves = true;
                        break;
                    }
                }
            }

            let is_non_copy = ty_is_non_copy(self.items, self.types, orig_ty);
            let param_callable_kind = if let TyData::Param(idx) = orig_data {
                self.decl
                    .generics
                    .get(idx as usize)
                    .and_then(|g| g.callable.as_ref())
                    .map(|(k, _, _)| *k)
            } else {
                None
            };
            let is_fn_once = matches!(
                orig_data,
                TyData::Closure {
                    kind: ClosureKind::FnOnce,
                    ..
                } | TyData::ImplCallable {
                    kind: ClosureKind::FnOnce,
                    ..
                }
            ) || param_callable_kind == Some(ClosureKind::FnOnce);
            let is_fn_mut = matches!(
                orig_data,
                TyData::Closure {
                    kind: ClosureKind::FnMut,
                    ..
                } | TyData::ImplCallable {
                    kind: ClosureKind::FnMut,
                    ..
                }
            ) || param_callable_kind == Some(ClosureKind::FnMut);
            let consumed_by_value =
                is_non_copy && (moved_direct || given_direct || method_moves || field_moves);
            let move_by_value = !move_capture
                && !reborrow_mut
                && (consumed_by_value || (is_fn_once && called_direct));
            let copy_scope_ptr = !outer_mut && matches!(orig_data, TyData::ScopePtr { .. });
            let by_value = move_capture || reborrow_mut || move_by_value || copy_scope_ptr;
            let mutable = if by_value {
                outer_mut
            } else {
                outer_mut && (mutated_direct || method_mutates || (is_fn_mut && called_direct))
            };
            let field_ty = if by_value {
                orig_ty
            } else {
                self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: orig_ty,
                })
            };
            let env = &mut self.capture_stack[depth];
            env.captures.push(CaptureEntry {
                source,
                orig_ty,
                by_value,
                reborrow_mut,
                mutable,
                mutated: false,
                consumed: false,
                field_ty,
            });
            env.captures.len() - 1
        };
        let cap = &self.capture_stack[depth].captures[idx];
        Some((
            idx as u32,
            cap.field_ty,
            cap.orig_ty,
            cap.by_value,
            cap.mutable,
        ))
    }

    pub(super) fn capture_outer(&mut self, name: &str, span: Span) -> Option<Expr> {
        let depth = self.capture_stack.len().checked_sub(1)?;
        let (idx, field_ty, orig_ty, by_value, _) = self.resolve_capture_at(depth, name)?;
        if by_value {
            let ot = self.types.shallow(orig_ty);
            if matches!(self.types.data(ot), TyData::Param(_))
                && let Some(cap) = self.capture_stack[depth].captures.get_mut(idx as usize)
            {
                cap.consumed = true;
            }
        }
        let cap_expr = Expr {
            kind: ExprKind::Capture(idx),
            ty: field_ty,
            span,
        };
        if by_value {
            Some(cap_expr)
        } else {
            Some(Expr {
                kind: ExprKind::Deref(Box::new(cap_expr)),
                ty: orig_ty,
                span,
            })
        }
    }

    pub(super) fn infer_expected(&mut self, expr: &ast::Expr, expected: Ty) -> Expr {
        if let Some(cap) = self.maybe_eval_go_parent_expr(expr, Some(expected)) {
            return cap;
        }
        let et = self.normalize(expected);
        let ed = self.types.data(et).clone();
        match &expr.kind {
            ast::ExprKind::Group(inner) => self.infer_expected(inner, expected),
            ast::ExprKind::Closure {
                move_capture,
                params,
                return_type,
                body,
                ..
            } => {
                let exp = if let TyData::ImplCallable {
                    params: ep,
                    result: er,
                    ..
                }
                | TyData::DynCallable {
                    params: ep,
                    result: er,
                    ..
                }
                | TyData::FnPtr {
                    params: ep,
                    result: er,
                    ..
                } = &ed
                    && ep.len() == params.len()
                {
                    Some((ep.clone(), *er))
                } else {
                    self.lookup_callable_var_hint(et, params.len())
                };
                self.infer_closure(
                    *move_capture,
                    params,
                    return_type.as_ref(),
                    body,
                    expr.span,
                    exp.as_ref().map(|(p, r)| (p.as_slice(), *r)),
                )
            }
            ast::ExprKind::Match { value, arms } => {
                self.infer_match(value, arms, Some(expected), expr.span)
            }
            ast::ExprKind::If {
                condition,
                then_body,
                else_body,
            } => self.infer_if_expr(
                condition,
                then_body,
                else_body.as_deref(),
                Some(expected),
                expr.span,
            ),
            ast::ExprKind::Tuple(items) => {
                if let TyData::Tuple(elem_tys) = &ed
                    && elem_tys.len() == items.len()
                {
                    let mut out = Vec::with_capacity(items.len());
                    let mut tys = Vec::with_capacity(items.len());
                    for (it, &ety) in items.iter().zip(elem_tys) {
                        let v = self.infer_expected(it, ety);
                        let v = self.coerce_value(v, ety, it.span);
                        tys.push(v.ty);
                        out.push(v);
                    }
                    let ty = self.types.intern(TyData::Tuple(tys));
                    return Expr {
                        kind: ExprKind::Tuple(out),
                        ty,
                        span: expr.span,
                    };
                }
                self.infer(expr)
            }
            ast::ExprKind::Array(items) => {
                let array_elem = if let TyData::Array { element, .. }
                | TyData::ArrayConst { element, .. } = ed
                {
                    Some(element)
                } else if let TyData::ErrorUnion { ok, .. } = ed {
                    let ok_norm = self.normalize(ok);
                    if let TyData::Array { element, .. } | TyData::ArrayConst { element, .. } =
                        *self.types.data(ok_norm)
                    {
                        Some(element)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(element) = array_elem
                    && !items.is_empty()
                {
                    let Ok(length) = u32::try_from(items.len()) else {
                        self.diags
                            .push(diag::limit("array literal too long", expr.span));
                        return self.err_expr(expr.span);
                    };
                    let elem_was_var =
                        matches!(self.types.data(self.types.shallow(element)), TyData::Var(_));
                    let first_span = items.first().map(|i| i.span);
                    let mut out = Vec::with_capacity(items.len());
                    for (idx, it) in items.iter().enumerate() {
                        let v = self.infer_expected(it, element);
                        let origin = if elem_was_var && idx > 0 {
                            ExpectedOrigin::ArrayElement { first_span }
                        } else {
                            ExpectedOrigin::Unknown
                        };
                        let v = self.coerce_value_with(v, element, it.span, origin);
                        out.push(v);
                    }
                    let ty = self.types.intern(TyData::Array { element, length });
                    return Expr {
                        kind: ExprKind::Array(out),
                        ty,
                        span: expr.span,
                    };
                }
                self.infer(expr)
            }
            ast::ExprKind::ArrayRepeat { value, length } => {
                let elem_exp = match ed {
                    TyData::Array { element, .. } | TyData::ArrayConst { element, .. } => {
                        Some(element)
                    }
                    TyData::Unit
                    | TyData::Bool
                    | TyData::Never
                    | TyData::Int(_)
                    | TyData::Float(_)
                    | TyData::Adt { .. }
                    | TyData::Tuple(_)
                    | TyData::Union { .. }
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
                    | TyData::ConstParam(_)
                    | TyData::ConstU32(_)
                    | TyData::ErrorUnion { .. }
                    | TyData::Type
                    | TyData::Var(_)
                    | TyData::Error => None,
                };
                self.infer_array_repeat(value, length, elem_exp, expr.span)
            }
            ast::ExprKind::Record { ty, base, fields } => match ty {
                None => {
                    let target_ty = if let TyData::Adt { adt, .. } = ed {
                        Some((adt, et))
                    } else if let TyData::ErrorUnion { ok, .. } = ed {
                        let ok_s = self.normalize(ok);
                        if let TyData::Adt { adt, .. } = *self.types.data(ok_s) {
                            Some((adt, ok_s))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((adt, target_adt_ty)) = target_ty
                        && self.items.adt(adt).kind != AdtKind::Enum
                    {
                        let rec = self.record_with_expected(
                            adt,
                            0,
                            None,
                            Some(target_adt_ty),
                            base.as_deref(),
                            fields,
                            expr.span,
                        );
                        self.unify(rec.ty, target_adt_ty, expr.span);
                        return rec;
                    }
                    self.infer(expr)
                }
                Some(ty_expr) => {
                    let (ty_base, explicit_args) =
                        if let ast::ExprKind::TypeApply { callee, arguments } = &ty_expr.kind {
                            (callee.as_ref(), Some(arguments.as_slice()))
                        } else {
                            (ty_expr.as_ref(), None)
                        };
                    let Some(path) = Self::expr_path(ty_base) else {
                        self.unsupported("computed record types", expr.span);
                        return self.err_expr(expr.span);
                    };
                    let Some((adt, variant)) = self.resolve_variant_path(&path, expr.span) else {
                        return self.err_expr(expr.span);
                    };
                    self.record_with_expected(
                        adt,
                        variant,
                        explicit_args,
                        Some(et),
                        base.as_deref(),
                        fields,
                        expr.span,
                    )
                }
            },
            ast::ExprKind::MetaBlock { label, block } => {
                self.infer_meta_block(label.as_deref(), block, expr.span, Some(expected))
            }
            ast::ExprKind::Coalesce {
                expr: lhs,
                else_expr,
            } => {
                let coal_expected = if matches!(
                    &ed,
                    TyData::OpaqueReturn { owner, .. } | TyData::ImplCallable { owner, .. }
                        if *owner == self.fn_ref
                ) {
                    None
                } else {
                    Some(expected)
                };
                self.infer_coalesce(lhs, else_expr, coal_expected, expr.span)
            }
            ast::ExprKind::Call { callee, arguments }
                if matches!(ed, TyData::ErrorUnion { .. })
                    && matches!(
                        &callee.kind,
                        ast::ExprKind::ReceiverMember(name) if name == "ok" || name == "err"
                    ) =>
            {
                let TyData::ErrorUnion { ok, err } = ed else {
                    unreachable!()
                };
                let ast::ExprKind::ReceiverMember(name) = &callee.kind else {
                    unreachable!()
                };
                if arguments.len() != 1 {
                    self.error(
                        diag::CALL_ARITY,
                        expr.span,
                        format!("`.{name}` takes 1 argument"),
                    );
                    return self.err_expr(expr.span);
                }
                let is_ok = name == "ok";
                let target_ty = if is_ok { ok } else { err };
                let v = self.infer_expected(&arguments[0].value, target_ty);
                let v = self.coerce_value(v, target_ty, arguments[0].span);
                Expr {
                    kind: ExprKind::ErrorInject {
                        ok: is_ok,
                        value: Box::new(v),
                    },
                    ty: expected,
                    span: expr.span,
                }
            }
            ast::ExprKind::Call { callee, arguments } => {
                self.call_with_expected(callee, arguments, Some(expected), expr.span)
            }
            ast::ExprKind::Place { expr: inner, scope } => {
                let et = self.types.shallow(expected);
                let exp_pointee = if let TyData::ScopePtr { pointee, .. } = *self.types.data(et) {
                    Some(pointee)
                } else {
                    None
                };
                self.infer_place(inner, scope.as_ref(), exp_pointee, expr.span)
            }
            ast::ExprKind::Merge { label, scope, body } => {
                self.infer_merge(label.as_deref(), scope, body, Some(expected), expr.span)
            }
            ast::ExprKind::Block { label, block } => {
                self.infer_block_expr(label.as_deref(), block, Some(expected), expr.span)
            }
            ast::ExprKind::Loop { label, body } => {
                self.infer_loop_expr(label.as_ref(), body, Some(expected), expr.span)
            }
            ast::ExprKind::Unsafe(block) => {
                self.in_unsafe += 1;
                let inner = self.block_value(block, Some(expected));
                self.in_unsafe -= 1;
                let ty = inner.ty;
                Expr {
                    kind: ExprKind::UnsafeBlock(Box::new(inner)),
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::Borrow {
                expr: operand,
                unique,
            } => {
                let exp_pointee = if let TyData::Ref { pointee, .. } = ed {
                    Some(pointee)
                } else {
                    None
                };
                self.infer_borrow(operand, *unique, exp_pointee, expr.span)
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Member { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::Go { .. } => self.infer(expr),
            ast::ExprKind::Select { arms } => self.infer_select(arms, Some(expected), expr.span),
            ast::ExprKind::SyncBlock { block } => {
                self.in_sync_depth += 1;
                let inner = self.block_value(block, Some(expected));
                self.in_sync_depth -= 1;
                let ty = inner.ty;
                Expr {
                    kind: ExprKind::SyncBlock(Box::new(inner)),
                    ty,
                    span: expr.span,
                }
            }
            ast::ExprKind::SerialBlock { scope, body } => {
                self.infer_serial_block(scope, body, Some(expected), expr.span)
            }
            ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => self.infer(expr),
        }
    }

    pub(super) fn infer_serial_block(
        &mut self,
        scope: &ast::ScopeRef,
        body: &ast::Block,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        if self.in_sync_depth > 0 {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                "`serial @w` block cannot appear inside `sync { ... }` (`spec/async.md §13`)",
            );
        }
        if self.in_serial_depth > 0 {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                "nested `serial` blocks are not allowed (`spec/async.md §13.4`)",
            );
        }
        let Some(rs) = self.resolve_scope_target(Some(scope), span) else {
            return self.err_expr(span);
        };
        self.in_serial_depth += 1;
        self.push_default_task_scope(None);
        let body_expr = self.block_value(body, expected);
        let body_expr = self.pop_and_wrap_task_scope(body_expr);
        self.in_serial_depth -= 1;
        let ty = body_expr.ty;
        Expr {
            kind: ExprKind::SerialBlock {
                target: rs.target,
                body: Box::new(body_expr),
            },
            ty,
            span,
        }
    }

    pub(super) fn infer_merge(
        &mut self,
        label: Option<&str>,
        scope: &ast::ScopeRef,
        body: &ast::Block,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let Some(rs) = self.resolve_scope_target(Some(scope), span) else {
            return self.err_expr(span);
        };
        let arena_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::ScopeArena(rs.addr)));
        let lane_local = self.declare("__merge_lane", arena_ty, true, span);
        let saved_ov = self.override_target_scope.take();
        self.scope_frames.push(ScopeFrame {
            label: label.map(str::to_string),
            target: Some(ScopeTarget::LocalArena(lane_local)),
            lazy_arena_local: None,
            region: rs.region,
            addr: rs.addr,
            is_loop_iter: false,
            is_closure_scope: false,
        });
        self.push_default_task_scope(label.map(str::to_string));
        let body_expr = self.block_value(body, expected);
        let body_expr = self.pop_and_wrap_task_scope(body_expr);
        let _ = self.scope_frames.pop();
        self.override_target_scope = saved_ov;
        let ty = body_expr.ty;
        Expr {
            kind: ExprKind::ScopeMerge {
                target: rs.target,
                lane_local,
                addr: rs.addr,
                body: Box::new(body_expr),
            },
            ty,
            span,
        }
    }

    pub(super) fn infer_place(
        &mut self,
        inner: &ast::Expr,
        scope: Option<&ast::ScopeRef>,
        expected_pointee: Option<Ty>,
        span: Span,
    ) -> Expr {
        let Some(rs) = self.resolve_scope_target(scope, span) else {
            return self.err_expr(span);
        };
        let value = match expected_pointee {
            Some(exp) => {
                let exp_norm = self.normalize(exp);
                if matches!(self.types.data(exp_norm), TyData::Dyn { .. }) {
                    self.infer(inner)
                } else if matches!(self.types.data(exp_norm), TyData::DynCallable { .. }) {
                    if matches!(inner.kind, ast::ExprKind::Closure { .. }) {
                        self.infer_expected(inner, exp_norm)
                    } else {
                        self.infer(inner)
                    }
                } else {
                    let v = self.infer_expected(inner, exp);
                    self.coerce_value(v, exp, inner.span)
                }
            }
            None => self.infer(inner),
        };
        self.bind_implicit_scope_addr(value.ty, rs.addr, span);
        let ptr_ty = self.types.intern(TyData::ScopePtr {
            scope: rs.region,
            addr: rs.addr,
            pointee: value.ty,
        });
        Expr {
            kind: ExprKind::ScopePlace {
                target: rs.target,
                addr: rs.addr,
                value: Box::new(value),
            },
            ty: ptr_ty,
            span,
        }
    }

    pub(super) fn infer_closure(
        &mut self,
        move_capture: bool,
        params: &[ast::ClosureParam],
        return_type: Option<&ast::TypeRef>,
        body: &ast::Expr,
        span: Span,
        expected: Option<(&[Ty], Ty)>,
    ) -> Expr {
        // Snapshot currently visible locals of the immediately enclosing function or closure.
        let mut outer = Vec::new();
        for scope in &self.scopes {
            for (name, l) in scope {
                let info = &self.locals[l.0 as usize];
                outer.push((name.clone(), *l, info.ty, info.mutable));
            }
        }
        let saved_locals = std::mem::take(&mut self.locals);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_hidden_pipe = std::mem::take(&mut self.hidden_pipe_locals);
        let saved_scope_frames = std::mem::take(&mut self.scope_frames);
        let saved_named_blocks = std::mem::take(&mut self.named_block_scopes);
        let saved_ptr_scopes = std::mem::take(&mut self.local_ptr_scopes);
        let saved_override = self.override_target_scope.take();
        let saved_ret = self.ret_ty;
        let saved_targets = std::mem::take(&mut self.break_targets);
        let saved_defer = self.defer_depth;
        let saved_unsafe = self.in_unsafe;
        let saved_select_cand = self.in_select_candidate;
        let saved_isolated_depth = self.in_isolated_expr_depth;

        self.scopes.push(Vec::new());
        self.scope_frames.push(ScopeFrame {
            label: None,
            target: None,
            lazy_arena_local: None,
            region: None,
            addr: ScopeAddrSpec::NATIVE,
            is_loop_iter: false,
            is_closure_scope: true,
        });
        self.push_default_task_scope(None);
        self.defer_depth = 0;
        self.in_unsafe = 0;
        self.in_select_candidate = false;
        self.in_isolated_expr_depth = 0;
        let usage = if move_capture {
            ClosureUsage::default()
        } else {
            scan_closure_usage(params, body)
        };
        self.capture_stack.push(CaptureEnv {
            outer,
            move_capture,
            usage,
            captures: Vec::new(),
        });

        let mut param_ids = Vec::with_capacity(params.len());
        let mut param_tys = Vec::with_capacity(params.len());
        for (idx, p) in params.iter().enumerate() {
            let ty = match &p.ty {
                Some(t) => self.resolve_written(t),
                None => expected
                    .and_then(|(ep, _)| ep.get(idx).copied())
                    .unwrap_or_else(|| self.types.fresh(VarKind::General)),
            };
            param_tys.push(ty);
            param_ids.push(self.declare(&p.name, ty, false, p.span));
        }
        let result_ty = match return_type {
            Some(t) => self.resolve_written(t),
            None => expected
                .map(|(_, er)| er)
                .unwrap_or_else(|| self.types.fresh(VarKind::General)),
        };
        self.ret_ty = result_ty;

        let mut body_expr = if let ast::ExprKind::Block {
            label: None,
            block: b,
        } = &body.kind
        {
            self.fn_block(b, result_ty, false)
        } else {
            let val = self.infer_expected(body, result_ty);
            if self.types.is_never(val.ty) {
                val
            } else {
                let val = self.coerce_value_with(
                    val,
                    result_ty,
                    body.span,
                    ExpectedOrigin::ClosureReturn {
                        ret_span: return_type.as_ref().map(|r| r.span),
                    },
                );
                let ty = self.types.never();
                Expr {
                    kind: ExprKind::Return(Some(Box::new(val))),
                    ty,
                    span: body.span,
                }
            }
        };
        body_expr = self.pop_and_wrap_task_scope(body_expr);
        if let Some(frame) = self.scope_frames.pop()
            && let Some(aid) = frame.lazy_arena_local
        {
            body_expr = self.wrap_with_arena_init(aid, frame.addr, body_expr);
        }
        let unit = self.types.unit();
        if !self.types.is_never(body_expr.ty) {
            // A block closure that can fall through without returning defaults to Unit.
            let rt = self.types.shallow(result_ty);
            if matches!(self.types.data(rt), TyData::Var(_)) {
                let _ = self.types.unify(result_ty, unit);
            }
        }
        let resolved_ret = self.types.shallow(result_ty);
        if !self.types.is_never(body_expr.ty) && resolved_ret != unit {
            self.error(
                diag::MISSING_RETURN,
                span,
                "closure can finish without returning a value",
            );
        }

        let closure_locals = std::mem::replace(&mut self.locals, saved_locals);
        self.scopes = saved_scopes;
        self.hidden_pipe_locals = saved_hidden_pipe;
        self.scope_frames = saved_scope_frames;
        self.named_block_scopes = saved_named_blocks;
        self.local_ptr_scopes = saved_ptr_scopes;
        self.override_target_scope = saved_override;
        self.ret_ty = saved_ret;
        self.break_targets = saved_targets;
        self.defer_depth = saved_defer;
        self.in_unsafe = saved_unsafe;
        self.in_select_candidate = saved_select_cand;
        self.in_isolated_expr_depth = saved_isolated_depth;

        let mut env = self
            .capture_stack
            .pop()
            .expect("capture_stack pushed above");
        let (end_state, move_res) = analyze_capture_moves(self.items, self.types, &body_expr);
        let still_uninit: BTreeSet<(u32, Option<u32>)> = end_state
            .uninit
            .into_iter()
            .chain(move_res.escaped_uninit)
            .collect();
        for idx in move_res.whole_moved {
            if let Some(cap) = env.captures.get_mut(idx as usize)
                && cap.by_value
                && ty_is_non_copy(self.items, self.types, cap.orig_ty)
            {
                cap.consumed = true;
            }
        }
        for (idx, opt_field) in move_res.ever_given {
            if let Some(cap) = env.captures.get_mut(idx as usize)
                && cap.by_value
                && ty_is_non_copy(self.items, self.types, cap.orig_ty)
            {
                let unrefilled =
                    still_uninit.contains(&(idx, opt_field)) || still_uninit.contains(&(idx, None));
                if !unrefilled && cap.mutable {
                    cap.mutated = true;
                } else {
                    cap.consumed = true;
                }
            }
        }
        // `zil_scope.md §5.1`: any closure capturing a linear value is at most `FnOnce`.
        for cap in &mut env.captures {
            if cap.by_value
                && self
                    .items
                    .is_linear(cap.orig_ty, &self.decl.generics, self.types)
            {
                cap.consumed = true;
            }
        }

        let kind = if env.captures.iter().any(|c| c.consumed) {
            ClosureKind::FnOnce
        } else if env.captures.iter().any(|c| c.mutated) {
            ClosureKind::FnMut
        } else {
            ClosureKind::Fn
        };
        let id = ClosureRef(self.closures.len() as u32);
        let capture_tys: Vec<Ty> = env.captures.iter().map(|c| c.field_ty).collect();
        let mut capture_exprs = Vec::with_capacity(env.captures.len());
        for c in &env.captures {
            let place = match c.source {
                CaptureSource::Local(l) => Expr {
                    kind: ExprKind::Local(l),
                    ty: c.orig_ty,
                    span,
                },
                CaptureSource::LocalField(l, proj) => {
                    let base_ty = self.locals[l.0 as usize].ty;
                    let base = Expr {
                        kind: ExprKind::Local(l),
                        ty: base_ty,
                        span,
                    };
                    match proj {
                        CaptureFieldProj::RecordField(adt, field) => {
                            let args = if let TyData::Adt { args, .. } =
                                self.types.data(self.types.shallow(base_ty))
                            {
                                args.clone()
                            } else {
                                Vec::new()
                            };
                            Expr {
                                kind: ExprKind::Field {
                                    base: Box::new(base),
                                    adt,
                                    args,
                                    variant: 0,
                                    field,
                                },
                                ty: c.orig_ty,
                                span,
                            }
                        }
                        CaptureFieldProj::TupleField(index) => Expr {
                            kind: ExprKind::TupleField {
                                base: Box::new(base),
                                index,
                            },
                            ty: c.orig_ty,
                            span,
                        },
                    }
                }
                CaptureSource::OuterCapture(outer_idx) => {
                    let is_non_copy = ty_is_non_copy(self.items, self.types, c.orig_ty);
                    let outer_env = self
                        .capture_stack
                        .last_mut()
                        .expect("OuterCapture requires enclosing closure");
                    let outer_cap = &mut outer_env.captures[outer_idx as usize];
                    if c.consumed || (c.by_value && is_non_copy) {
                        outer_cap.consumed = true;
                    }
                    if c.mutated || (!c.by_value && c.mutable) {
                        outer_cap.mutated = true;
                    }
                    let cap_expr = Expr {
                        kind: ExprKind::Capture(outer_idx),
                        ty: outer_cap.field_ty,
                        span,
                    };
                    if outer_cap.by_value {
                        cap_expr
                    } else {
                        Expr {
                            kind: ExprKind::Deref(Box::new(cap_expr)),
                            ty: outer_cap.orig_ty,
                            span,
                        }
                    }
                }
            };
            capture_exprs.push(if c.reborrow_mut {
                let pointee = if let TyData::Ref { pointee, .. } =
                    *self.types.data(self.types.shallow(c.orig_ty))
                {
                    pointee
                } else {
                    self.types.error()
                };
                Expr {
                    kind: ExprKind::Borrow {
                        mutable: true,
                        place: Box::new(Expr {
                            kind: ExprKind::Deref(Box::new(place)),
                            ty: pointee,
                            span,
                        }),
                        two_phase: false,
                    },
                    ty: c.field_ty,
                    span,
                }
            } else if c.by_value {
                place
            } else {
                Expr {
                    kind: ExprKind::Borrow {
                        mutable: c.mutable,
                        place: Box::new(place),
                        two_phase: false,
                    },
                    ty: c.field_ty,
                    span,
                }
            });
        }
        self.closures.push(ThirClosure {
            kind,
            capture_tys,
            locals: closure_locals,
            params: param_ids,
            param_tys: param_tys.clone(),
            result: result_ty,
            body: body_expr,
        });
        let owner_args = (0..self.generic_names.len() as u32)
            .map(|i| self.types.intern(TyData::Param(i)))
            .collect();
        let ty = self.types.intern(TyData::Closure {
            owner: self.fn_ref,
            id,
            owner_args,
            owner_scope_addrs: Vec::new(),
            owner_scope_eq: Vec::new(),
            kind,
            params: param_tys,
            result: result_ty,
        });
        Expr {
            kind: ExprKind::Closure {
                id,
                captures: capture_exprs,
            },
            ty,
            span,
        }
    }

    pub(super) fn infer_neg(&mut self, operand: &ast::Expr, span: Span) -> Expr {
        let mk = |kind, ty| Expr { kind, ty, span };
        // A negated numeric literal is one literal, so that the
        // minimum of a signed type is writable.
        if let ast::ExprKind::Literal(l @ (ast::Literal::Integer(_) | ast::Literal::Float(_))) =
            &operand.kind
        {
            return match self.literal(l, span) {
                Some((Lit::Int(v), ty)) => mk(ExprKind::Lit(Lit::Int(-v)), ty),
                Some((Lit::Float(v), ty)) => mk(ExprKind::Lit(Lit::Float(v.negate())), ty),
                Some((Lit::Unit | Lit::Bool(_), _)) | None => self.err_expr(span),
            };
        }
        let x = self.infer(operand);
        let x = self.scalar_read(x);
        let ty = x.ty;
        mk(
            ExprKind::Unary {
                op: UnOp::Neg,
                operand: Box::new(x),
            },
            ty,
        )
    }

    pub(super) fn infer_not(&mut self, operand: &ast::Expr, span: Span) -> Expr {
        let mk = |kind, ty| Expr { kind, ty, span };
        let x = self.infer(operand);
        let x = self.scalar_read(x);
        let xt = self.types.shallow(x.ty);
        let ty = match self.types.data(xt) {
            TyData::Bool => self.types.bool(),
            TyData::Int(_) => x.ty,
            TyData::Var(v) if self.types.var_kind(*v) == VarKind::Int => x.ty,
            TyData::Error => self.types.error(),
            TyData::Unit
            | TyData::Never
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Union { .. }
            | TyData::Array { .. }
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
            | TyData::ArrayConst { .. }
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Type
            | TyData::Var(_) => {
                let b = self.types.bool();
                self.coerce(&x, b, operand.span);
                b
            }
        };
        mk(
            ExprKind::Unary {
                op: UnOp::Not,
                operand: Box::new(x),
            },
            ty,
        )
    }

    pub(super) fn infer_deref(&mut self, operand: &ast::Expr, span: Span) -> Expr {
        let mk = |kind, ty| Expr { kind, ty, span };
        let x = self.infer(operand);
        let xt = self.types.shallow(x.ty);
        match self.types.data(xt).clone() {
            TyData::Ref { pointee, .. } => mk(ExprKind::Deref(Box::new(x)), pointee),
            TyData::ScopePtr {
                scope,
                addr,
                pointee,
            } => {
                let arena = self.resolve_scope_deref_arena(&x, scope, addr);
                mk(
                    ExprKind::ScopeDeref {
                        ptr: Box::new(x),
                        arena,
                        addr,
                    },
                    pointee,
                )
            }
            TyData::RawPtr { pointee, .. } => {
                if self.in_unsafe == 0 {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        "dereferencing a raw pointer requires a `trust { ... }` block",
                    );
                }
                if matches!(
                    self.types.data(self.types.shallow(pointee)),
                    TyData::Opaque(OpaqueKind::CVoid)
                ) {
                    self.error(
                        diag::OPERATOR_TYPE,
                        span,
                        "cannot dereference a `c_void` raw pointer",
                    );
                    return self.err_expr(span);
                }
                mk(ExprKind::Deref(Box::new(x)), pointee)
            }
            TyData::Error => self.err_expr(span),
            TyData::Var(v) => {
                self.report_type_inference_error(
                    v,
                    span,
                    "the type must be known before dereferencing",
                );
                self.err_expr(span)
            }
            TyData::Unit
            | TyData::Type
            | TyData::ConstParam(_)
            | TyData::ConstU32(_)
            | TyData::Bool
            | TyData::Never
            | TyData::Int(_)
            | TyData::Float(_)
            | TyData::Adt { .. }
            | TyData::Tuple(_)
            | TyData::Array { .. }
            | TyData::ArrayConst { .. }
            | TyData::Slice(_)
            | TyData::Opaque(_)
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
            | TyData::Assoc { .. } => {
                self.error(
                    diag::OPERATOR_TYPE,
                    span,
                    "only an address can be dereferenced",
                );
                self.err_expr(span)
            }
        }
    }

    pub(super) fn infer_match(
        &mut self,
        value: &ast::Expr,
        arms: &[ast::MatchArm],
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        let never = self.types.never();
        let unit = self.types.unit();
        let scrutinee = self.infer(value);
        let scrut_scope = self.infer_expr_scope(&scrutinee);
        let mut out = Vec::new();
        let mut all_never = !arms.is_empty();
        let (is_own_opaque, is_own_impl_callable) = match expected {
            Some(exp) => {
                let et = self.normalize(exp);
                match self.types.data(et) {
                    TyData::OpaqueReturn { owner, .. } if *owner == self.fn_ref => (true, false),
                    TyData::ImplCallable { owner, .. } if *owner == self.fn_ref => (true, true),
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
                    | TyData::Error => (false, false),
                }
            }
            None => (false, false),
        };
        let mut result_ty: Option<Ty> = if is_own_opaque { None } else { expected };
        let mut first_arm_span: Option<Span> = None;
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
                            let guard_local = self.declare(&name, guard_ref_ty, false, info.span);
                            guard_refs.push((arm_local, guard_local));
                        }
                    } else if !self
                        .items
                        .is_copy_in_env(ty, &self.decl.generics, self.types)
                    {
                        let guard_ref_ty = self.types.intern(TyData::Ref {
                            region: None,
                            mutable: false,
                            pointee: ty,
                        });
                        let guard_local = self.declare(&name, guard_ref_ty, false, info.span);
                        guard_refs.push((arm_local, guard_local));
                    }
                }
                let bool_ty = self.types.bool();
                let ge = self.infer_expected(g, bool_ty);
                let ge = self.scalar_read(ge);
                let ge = self.coerce_value_with(
                    ge,
                    bool_ty,
                    g.span,
                    ExpectedOrigin::Condition {
                        kind: "match guard",
                    },
                );
                self.scopes.pop();
                Box::new(ge)
            });
            let arm_origin = match first_arm_span {
                Some(fs) => ExpectedOrigin::MatchArm { first_arm_span: fs },
                None => ExpectedOrigin::Unknown,
            };
            let body = if let Some(exp) = result_ty {
                let v = self.infer_expected(&arm.body, exp);
                self.coerce_value_with(v, exp, arm.body.span, arm_origin)
            } else if is_own_impl_callable && let Some(hint) = expected {
                self.infer_expected(&arm.body, hint)
            } else {
                self.infer(&arm.body)
            };
            self.scopes.pop();
            if !self.types.is_never(body.ty) {
                all_never = false;
                if result_ty.is_none() {
                    result_ty = Some(body.ty);
                    first_arm_span = Some(arm.body.span);
                } else if first_arm_span.is_none() {
                    first_arm_span = Some(arm.body.span);
                }
            }
            out.push(Arm {
                pattern,
                guard,
                guard_refs,
                body,
                span: arm.span,
            });
        }
        let ty = if all_never {
            never
        } else {
            result_ty.unwrap_or(unit)
        };
        Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms: out,
            },
            ty,
            span,
        }
    }

    pub(super) fn infer_borrow(
        &mut self,
        operand: &ast::Expr,
        mutable: bool,
        expected_pointee: Option<Ty>,
        span: Span,
    ) -> Expr {
        let mk = |kind, ty| Expr { kind, ty, span };
        if let ast::ExprKind::Slice {
            object,
            start,
            end,
            inclusive,
        } = &operand.kind
        {
            let base = self.infer(object);
            let base = self.auto_deref(base);
            if mutable && is_place(&base.kind) {
                self.check_mutable_place(&base, "borrowed exclusively");
            }
            let usize_ty = self.types.int(IntTy::Usize);
            let start = start.as_ref().map(|e| {
                let v = self.infer(e);
                let v = self.scalar_read(v);
                if let TyData::Var(_) = self.types.data(self.types.shallow(v.ty)) {
                    let _ = self.types.unify(v.ty, usize_ty);
                }
                Box::new(v)
            });
            let end = end.as_ref().map(|e| {
                let v = self.infer(e);
                let v = self.scalar_read(v);
                if let TyData::Var(_) = self.types.data(self.types.shallow(v.ty)) {
                    let _ = self.types.unify(v.ty, usize_ty);
                }
                Box::new(v)
            });
            let bt = self.types.shallow(base.ty);
            let elem = if let TyData::Array { element, .. }
            | TyData::ArrayConst { element, .. }
            | TyData::Slice(element) = *self.types.data(bt)
            {
                element
            } else if matches!(self.types.data(bt), TyData::Error) {
                self.types.error()
            } else {
                self.error(
                    diag::OPERATOR_TYPE,
                    span,
                    "only arrays and slices can be sliced",
                );
                self.types.error()
            };
            let slice_ty = self.types.intern(TyData::Slice(elem));
            let ty = self.types.intern(TyData::Ref {
                region: None,
                mutable,
                pointee: slice_ty,
            });
            if mutable {
                self.poison_place_scope(&base);
            }
            return mk(
                ExprKind::SliceBorrow {
                    mutable,
                    place: Box::new(base),
                    start,
                    end,
                    inclusive: *inclusive,
                },
                ty,
            );
        }
        let x = match expected_pointee {
            Some(exp) => {
                let exp_norm = self.normalize(exp);
                if matches!(
                    self.types.data(exp_norm),
                    TyData::Dyn { .. } | TyData::Slice(_)
                ) {
                    self.infer(operand)
                } else if matches!(self.types.data(exp_norm), TyData::DynCallable { .. }) {
                    if matches!(operand.kind, ast::ExprKind::Closure { .. }) {
                        self.infer_expected(operand, exp_norm)
                    } else {
                        self.infer(operand)
                    }
                } else {
                    self.infer_expected(operand, exp_norm)
                }
            }
            None => self.infer(operand),
        };
        if mutable && is_place(&x.kind) {
            self.check_mutable_place(&x, "borrowed exclusively");
            self.poison_place_scope(&x);
        }
        let ty = self.types.intern(TyData::Ref {
            region: None,
            mutable,
            pointee: x.ty,
        });
        mk(
            ExprKind::Borrow {
                mutable,
                place: Box::new(x),
                two_phase: false,
            },
            ty,
        )
    }

    fn expr_references_local_or_generic(&self, expr: &ast::Expr) -> bool {
        if let ast::ExprKind::Name(name) = &expr.kind {
            if self.lookup_local(name).is_some() {
                return true;
            }
            if let Some(iso) = &self.isolated_type_params {
                iso.iter().any(|(g, _)| g == name)
            } else {
                self.decl.generics.iter().any(|g| g.name == *name)
            }
        } else if let ast::ExprKind::Group(inner) = &expr.kind {
            self.expr_references_local_or_generic(inner)
        } else if let ast::ExprKind::Binary { left, right, .. } = &expr.kind {
            self.expr_references_local_or_generic(left)
                || self.expr_references_local_or_generic(right)
        } else if let ast::ExprKind::Member { object, .. } = &expr.kind {
            let mut cur = object.as_ref();
            while let ast::ExprKind::Member { object: o, .. } = &cur.kind {
                cur = o;
            }
            if let ast::ExprKind::Name(root) = &cur.kind {
                self.lookup_local(root).is_some()
            } else {
                false
            }
        } else {
            false
        }
    }

    pub(super) fn infer_array_repeat(
        &mut self,
        value: &ast::Expr,
        length: &ast::Expr,
        expected_elem: Option<Ty>,
        span: Span,
    ) -> Expr {
        const MAX_REPEAT_LEN: u32 = 65_536;
        let mut unwrapped_len = length;
        while let ast::ExprKind::Group(inner) = &unwrapped_len.kind {
            unwrapped_len = inner;
        }
        // Check const generic parameter first unless shadowed by a local variable/parameter.
        let const_param_idx = if let ast::ExprKind::Name(cname) = &unwrapped_len.kind
            && self.lookup_local(cname).is_none()
            && let Some(idx) = self
                .decl
                .generics
                .iter()
                .rposition(|g| g.name == *cname && g.const_ty.is_some())
        {
            Some(idx as u32)
        } else {
            None
        };
        let concrete_len =
            if const_param_idx.is_some() || self.expr_references_local_or_generic(length) {
                None
            } else {
                self.items.eval_const_u32(length, self.current_module)
            };
        if const_param_idx.is_none() && concrete_len.is_none() {
            self.error(
                diag::ARRAY_LENGTH,
                length.span,
                "array repeat length `[v; N]` must be a non-negative compile-time integer or const generic parameter",
            );
            let _ = self.infer(value);
            return self.err_expr(span);
        }
        if let Some(len) = concrete_len
            && len > MAX_REPEAT_LEN
        {
            self.error(
                diag::ARRAY_LENGTH,
                length.span,
                format!("array repeat length {len} exceeds maximum capacity {MAX_REPEAT_LEN}"),
            );
            let _ = self.infer(value);
            return self.err_expr(span);
        }
        let val = match expected_elem {
            Some(el) => {
                let v = self.infer_expected(value, el);
                self.coerce_value(v, el, value.span)
            }
            None => self.infer(value),
        };
        let elem_ty = val.ty;
        self.array_repeat_copy_checks.push((elem_ty, value.span));
        // Bind `v` strictly once even when `len == 0` so side effects execute exactly once.
        let tmp = self.declare_hidden("__arr_rep", elem_ty, false, value.span);
        let (arr_ty, arr_expr) = if let Some(idx) = const_param_idx {
            let len_ty = self.types.intern(TyData::ConstParam(idx));
            let arr_ty = self.types.intern(TyData::ArrayConst {
                element: elem_ty,
                length: len_ty,
            });
            let arr_expr = Expr {
                kind: ExprKind::ArrayRepeat(Box::new(Expr {
                    kind: ExprKind::Local(tmp),
                    ty: elem_ty,
                    span: value.span,
                })),
                ty: arr_ty,
                span,
            };
            (arr_ty, arr_expr)
        } else {
            let len = concrete_len.unwrap_or(0);
            let arr_ty = self.types.intern(TyData::Array {
                element: elem_ty,
                length: len,
            });
            let items = (0..len)
                .map(|_| Expr {
                    kind: ExprKind::Local(tmp),
                    ty: elem_ty,
                    span: value.span,
                })
                .collect();
            let arr_expr = Expr {
                kind: ExprKind::Array(items),
                ty: arr_ty,
                span,
            };
            (arr_ty, arr_expr)
        };
        Expr {
            kind: ExprKind::Block(vec![
                Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(tmp),
                        ty: elem_ty,
                        span: value.span,
                    },
                    init: val,
                },
                Stmt::Expr(arr_expr),
            ]),
            ty: arr_ty,
            span,
        }
    }

    pub(super) fn infer_xor(&mut self, left: &ast::Expr, right: &ast::Expr, span: Span) -> Expr {
        let lhs = self.infer(left);
        let rhs = self.infer(right);
        let lhs = self.scalar_read(lhs);
        let rhs = self.scalar_read(rhs);
        self.unify(lhs.ty, rhs.ty, span);
        let ty = lhs.ty;
        Expr {
            kind: ExprKind::Binary {
                op: BinOp::BitXor,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            ty,
            span,
        }
    }

    pub(super) fn binary(
        &mut self,
        op: ast::BinaryOp,
        left: &ast::Expr,
        right: &ast::Expr,
        span: Span,
    ) -> Expr {
        let lhs = self.infer(left);
        let rhs = self.infer(right);
        let lhs = self.scalar_read(lhs);
        let rhs = self.scalar_read(rhs);
        let bin = match op {
            ast::BinaryOp::And | ast::BinaryOp::Or => {
                let b = self.types.bool();
                self.coerce(&lhs, b, left.span);
                self.coerce(&rhs, b, right.span);
                return Expr {
                    kind: ExprKind::Logical {
                        and: op == ast::BinaryOp::And,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty: b,
                    span,
                };
            }
            ast::BinaryOp::Range | ast::BinaryOp::RangeInclusive => {
                self.unsupported("ranges", span);
                return self.err_expr(span);
            }
            ast::BinaryOp::Multiply => BinOp::Mul,
            ast::BinaryOp::Divide => BinOp::Div,
            ast::BinaryOp::Remainder => BinOp::Rem,
            ast::BinaryOp::MultiplyWrapping => BinOp::WrappingMul,
            ast::BinaryOp::Add => BinOp::Add,
            ast::BinaryOp::Subtract => BinOp::Sub,
            ast::BinaryOp::AddWrapping => BinOp::WrappingAdd,
            ast::BinaryOp::SubtractWrapping => BinOp::WrappingSub,
            ast::BinaryOp::ShiftLeft => BinOp::Shl,
            ast::BinaryOp::ShiftRight => BinOp::Shr,
            ast::BinaryOp::BitAnd => BinOp::BitAnd,
            ast::BinaryOp::BitOr => BinOp::BitOr,
            ast::BinaryOp::Equal => BinOp::Eq,
            ast::BinaryOp::NotEqual => BinOp::Ne,
            ast::BinaryOp::Less => BinOp::Lt,
            ast::BinaryOp::LessEqual => BinOp::Le,
            ast::BinaryOp::Greater => BinOp::Gt,
            ast::BinaryOp::GreaterEqual => BinOp::Ge,
        };
        self.unify(lhs.ty, rhs.ty, span);
        let ty = if bin.is_comparison() {
            self.types.bool()
        } else {
            lhs.ty
        };
        Expr {
            kind: ExprKind::Binary {
                op: bin,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            ty,
            span,
        }
    }

    pub(super) fn member(
        &mut self,
        whole: &ast::Expr,
        object: &ast::Expr,
        member: &ast::MemberName,
        span: Span,
    ) -> Expr {
        // Module-qualified function value (`transform.double`) or unit variant
        // (`Enum.Variant` / `model.Enum.Variant`).
        if let Some(path) = Self::expr_path(whole)
            && !self.path_is_value(&path)
            && path.len() >= 2
        {
            if let Some(item) = self.items.lookup_item(self.current_module, &path) {
                match item {
                    ItemRef::Fn(f) => return self.fn_value(f, span),
                    ItemRef::Const(c) => return self.infer_const_ref(c, span),
                    ItemRef::Adt(_)
                    | ItemRef::Foreign(_)
                    | ItemRef::Trait(_)
                    | ItemRef::TypeAlias(_, _) => {}
                }
            } else if let Some(private_item) =
                self.items.lookup_private_item(self.current_module, &path)
            {
                self.report_private_item_error(&path, private_item, span);
                return self.err_expr(span);
            }
            let prefix = &path[..path.len() - 1];
            let prefix_is_enum = (prefix == ["Self"]
                && self.current_self_ty.is_some_and(|st| {
                    matches!(
                        self.types.data(self.types.shallow(st)),
                        TyData::Adt { adt, .. } if self.items.adt(*adt).kind == AdtKind::Enum
                    )
                }))
                || self
                    .items
                    .resolve_adt_of(self.current_module, prefix, self.types)
                    .is_some_and(|adt| self.items.adt(adt).kind == AdtKind::Enum);
            if prefix_is_enum {
                if let Some((adt, variant)) = self.resolve_variant_path(&path, span) {
                    if self.items.adt(adt).variants[variant as usize].shape != VariantShape::Unit {
                        self.error(
                            diag::ENUM_ARITY,
                            span,
                            "this variant has fields and must be constructed with them",
                        );
                        return self.err_expr(span);
                    }
                    let args = self.fresh_args(adt);
                    let ty = self.adt_ty(adt, &args);
                    return Expr {
                        kind: ExprKind::Adt {
                            adt,
                            variant,
                            args,
                            fields: Vec::new(),
                            eval_order: Vec::new(),
                        },
                        ty,
                        span,
                    };
                }
                return self.err_expr(span);
            }
            let target_adt = if prefix == ["Self"] {
                self.current_self_ty.and_then(|st| {
                    if let TyData::Adt { adt, .. } = *self.types.data(self.types.shallow(st)) {
                        Some(adt)
                    } else {
                        None
                    }
                })
            } else {
                self.items
                    .resolve_adt_of(self.current_module, prefix, self.types)
            };
            if let Some(adt) = target_adt
                && let Some(mname) = path.last()
            {
                let found_method = self.items.inherent_impls.iter().find_map(|imp| {
                    let imp_adt = if let TyData::Adt { adt: a, .. } =
                        *self.types.data(self.types.shallow(imp.target))
                    {
                        Some(a)
                    } else {
                        None
                    };
                    if imp_adt == Some(adt) {
                        imp.methods
                            .iter()
                            .find(|m| m.name == *mname)
                            .map(|m| m.fn_ref)
                    } else {
                        None
                    }
                });
                if let Some(f) = found_method {
                    return self.fn_value(f, span);
                }
            }
        }
        if !self.capture_stack.is_empty()
            && let ast::ExprKind::Name(var_name) = &object.kind
            && !self.hidden_pipe_locals.contains_key(var_name)
            && self.lookup_local(var_name).is_none()
            && let Some(cap_expr) = self.try_capture_outer_field(var_name, member, span)
        {
            return cap_expr;
        }
        let base = self.infer(object);
        if let Some(map) = self.tolerant_member_receivers.as_mut() {
            map.insert(object.span, base.ty);
        }
        self.member_on_kind(base, member, span)
    }

    fn try_capture_outer_field(
        &mut self,
        var_name: &str,
        member: &ast::MemberName,
        span: Span,
    ) -> Option<Expr> {
        let depth = self.capture_stack.len().checked_sub(1)?;
        let env = &self.capture_stack[depth];
        if env.move_capture
            || env.usage.whole_used.contains(var_name)
            || env.usage.moved.contains(var_name)
            || env.usage.given.contains(var_name)
            || env.usage.called.contains(var_name)
            || env.usage.direct_methods.iter().any(|(v, _)| v == var_name)
        {
            return None;
        }
        let (local_id, orig_ty, outer_mut) = env
            .outer
            .iter()
            .rev()
            .find(|(n, _, _, _)| n == var_name)
            .map(|(_, l, ty, m)| (*l, *ty, *m))?;
        let ot = self.types.shallow(orig_ty);
        let (proj, field_ty, field_key) = match (member, self.types.data(ot).clone()) {
            (ast::MemberName::Name(fname), TyData::Adt { adt, args, .. }) => {
                let decl = self.items.adt(adt);
                if decl.kind != AdtKind::Record || decl.user_drop || decl.scope_addr.is_some() {
                    return None;
                }
                let variant = decl.variants.first()?;
                let (idx, f) = variant
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name == *fname)?;
                if !f.public && decl.module != self.current_module {
                    return None;
                }
                let fty = self.types.subst(f.ty, &args);
                (
                    CaptureFieldProj::RecordField(adt, idx as u32),
                    fty,
                    fname.clone(),
                )
            }
            (ast::MemberName::TupleIndex(ti), TyData::Tuple(items)) => {
                let fty = *items.get(*ti as usize)?;
                (CaptureFieldProj::TupleField(*ti), fty, ti.to_string())
            }
            _ => return None,
        };
        let ft_shallow = self.types.shallow(field_ty);
        if matches!(
            self.types.data(ft_shallow),
            TyData::Ref { .. } | TyData::ScopePtr { .. }
        ) {
            return None;
        }
        let source = CaptureSource::LocalField(local_id, proj);
        let idx = if let Some(pos) = self.capture_stack[depth]
            .captures
            .iter()
            .position(|c| c.source == source)
        {
            pos
        } else {
            let field_mutated = self.capture_stack[depth]
                .usage
                .mutated_fields
                .contains(&(var_name.to_string(), field_key.clone()));
            let field_in_value_pos = self.capture_stack[depth]
                .usage
                .value_field_paths
                .iter()
                .any(|(v, segs)| v == var_name && segs.first().is_some_and(|s| s == &field_key));
            let is_non_copy = ty_is_non_copy(self.items, self.types, field_ty);
            let by_value = is_non_copy && field_in_value_pos;
            let mutable = if by_value {
                outer_mut
            } else {
                outer_mut && field_mutated
            };
            let cap_field_ty = if by_value {
                field_ty
            } else {
                self.types.intern(TyData::Ref {
                    region: None,
                    mutable,
                    pointee: field_ty,
                })
            };
            let env = &mut self.capture_stack[depth];
            env.captures.push(CaptureEntry {
                source,
                orig_ty: field_ty,
                by_value,
                reborrow_mut: false,
                mutable,
                mutated: false,
                consumed: false,
                field_ty: cap_field_ty,
            });
            env.captures.len() - 1
        };
        let cap = &self.capture_stack[depth].captures[idx];
        let cap_expr = Expr {
            kind: ExprKind::Capture(idx as u32),
            ty: cap.field_ty,
            span,
        };
        if cap.by_value {
            Some(cap_expr)
        } else {
            Some(Expr {
                kind: ExprKind::Deref(Box::new(cap_expr)),
                ty: cap.orig_ty,
                span,
            })
        }
    }

    pub(super) fn member_on(&mut self, base: Expr, name: &str, span: Span) -> Expr {
        self.member_on_kind(base, &ast::MemberName::Name(name.to_string()), span)
    }

    pub(super) fn member_on_kind(
        &mut self,
        base: Expr,
        member: &ast::MemberName,
        span: Span,
    ) -> Expr {
        // Postfix variant projection (`command.Open`, `command^.Open`, `command~.Open`, Section 5.6):
        // intercept enum value or `&Enum` / `&mut Enum` before `auto_deref` strips borrow mode.
        if let ast::MemberName::Name(name) = member {
            let raw_bt = self.types.shallow(base.ty);
            let enum_proj = if let TyData::Adt {
                adt,
                args,
                regions,
                scope_addrs,
            } = self.types.data(raw_bt).clone()
                && self.items.adt(adt).kind == AdtKind::Enum
            {
                Some((adt, args, regions, scope_addrs, None, raw_bt))
            } else if let TyData::Ref {
                mutable, pointee, ..
            } = self.types.data(raw_bt).clone()
            {
                let pt = self.types.shallow(pointee);
                if let TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                } = self.types.data(pt).clone()
                    && self.items.adt(adt).kind == AdtKind::Enum
                {
                    Some((adt, args, regions, scope_addrs, Some(mutable), pt))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((adt, args, regions, scope_addrs, ref_mode, enum_ty)) = enum_proj {
                return self.infer_variant_projection(
                    base,
                    adt,
                    args,
                    regions,
                    scope_addrs,
                    ref_mode,
                    enum_ty,
                    name,
                    span,
                );
            }
        }
        let base = self.auto_deref(base);
        let bt = self.types.shallow(base.ty);
        match (member, self.types.data(bt).clone()) {
            (ast::MemberName::TupleIndex(i), TyData::Tuple(items)) => {
                let Some(ty) = items.get(*i as usize).copied() else {
                    self.error(diag::UNKNOWN_FIELD, span, format!("no tuple slot {i}"));
                    return self.err_expr(span);
                };
                Expr {
                    kind: ExprKind::TupleField {
                        base: Box::new(base),
                        index: *i,
                    },
                    ty,
                    span,
                }
            }
            (
                ast::MemberName::Name(name),
                TyData::Adt {
                    adt,
                    args,
                    regions,
                    scope_addrs,
                },
            ) => {
                let decl = self.items.adt(adt);
                if decl.variants.len() != 1 || decl.kind == AdtKind::Enum {
                    self.error(
                        diag::UNKNOWN_FIELD,
                        span,
                        "fields of an enum are reached through a pattern or variant projection",
                    );
                    return self.err_expr(span);
                }
                let user_field_count = decl.user_field_count(0);
                let adt_name = decl.name.clone();
                let adt_span = decl.span;
                let Some(field) = decl.variants[0].fields[..user_field_count]
                    .iter()
                    .position(|f| f.name == *name)
                else {
                    let candidates: Vec<&str> = decl.variants[0].fields[..user_field_count]
                        .iter()
                        .map(|f| f.name.as_str())
                        .collect();
                    let suggestion = Self::best_did_you_mean(name, candidates);
                    let mut d = diag::error(
                        diag::UNKNOWN_FIELD,
                        span,
                        format!("no field `{name}` on `{adt_name}`"),
                    )
                    .with_reason("unknown_field")
                    .with_origin(zil_base::DiagnosticOrigin::RootCause);
                    if adt_span != Span::default() {
                        d.relate(
                            zil_base::DiagnosticRole::DefinedHere,
                            Some(adt_span),
                            None,
                            format!("struct `{adt_name}` declared here"),
                        );
                    }
                    if let Some(s) = suggestion {
                        d = d.with_note(format!("did you mean field `{s}`?"));
                    }
                    self.diags.push(d);
                    return self.err_expr(span);
                };
                if decl.module != self.current_module && !decl.variants[0].fields[field].public {
                    let fspan = decl.variants[0].fields[field].span;
                    let mut d = diag::error(
                        "E-VISIBILITY",
                        span,
                        format!("field `{name}` on `{adt_name}` is private"),
                    )
                    .with_reason("private_member")
                    .with_origin(zil_base::DiagnosticOrigin::RootCause);
                    if let Some(sp) = fspan {
                        d.relate(
                            zil_base::DiagnosticRole::DefinedHere,
                            Some(sp),
                            None,
                            format!("private field `{name}` declared here"),
                        );
                    }
                    self.diags.push(d);
                    return self.err_expr(span);
                }
                let ty = self.field_ty_full(adt, 0, field as u32, &args, &regions, &scope_addrs);
                Expr {
                    kind: ExprKind::Field {
                        base: Box::new(base),
                        adt,
                        variant: 0,
                        field: field as u32,
                        args,
                    },
                    ty,
                    span,
                }
            }
            (_, TyData::Error) => self.err_expr(span),
            (_, TyData::Var(v)) => {
                self.report_type_inference_error(
                    v,
                    span,
                    "the type must be known before selecting a member",
                );
                self.err_expr(span)
            }
            (ast::MemberName::Constrained { .. }, _) => {
                self.unsupported("reflected members", span);
                self.err_expr(span)
            }
            (ast::MemberName::Name(_) | ast::MemberName::TupleIndex(_), _) => {
                self.error(diag::UNKNOWN_FIELD, span, "this type has no such member");
                self.err_expr(span)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_variant_projection(
        &mut self,
        base: Expr,
        adt: AdtRef,
        args: Vec<Ty>,
        regions: Vec<Option<u32>>,
        scope_addrs: Vec<ScopeAddrSpec>,
        ref_mode: Option<bool>,
        enum_ty: Ty,
        name: &str,
        span: Span,
    ) -> Expr {
        let decl = self.items.adt(adt);
        let adt_name = decl.name.clone();
        let adt_span = decl.span;
        let variant_count = decl.variants.len();
        let has_inline_method = decl.method_named(name).is_some();
        let Some(v_idx) = decl.variant_named(name) else {
            let suggestion =
                Self::best_did_you_mean(name, decl.variants.iter().map(|v| v.name.as_str()));
            let mut d = diag::error(
                diag::UNKNOWN_FIELD,
                span,
                format!("enum `{adt_name}` has no variant `{name}`"),
            )
            .with_reason("unknown_variant")
            .with_origin(zil_base::DiagnosticOrigin::RootCause);
            if adt_span != Span::default() {
                d.relate(
                    zil_base::DiagnosticRole::DefinedHere,
                    Some(adt_span),
                    None,
                    format!("enum `{adt_name}` declared here"),
                );
            }
            if let Some(s) = suggestion {
                d = d.with_note(format!("did you mean variant `{s}`?"));
            }
            self.diags.push(d);
            return self.err_expr(span);
        };
        let has_impl_method = self.items.inherent_impls.iter().any(|imp| {
            self.items
                .match_inherent_impl(imp, enum_ty, self.types)
                .is_some()
                && imp.methods.iter().any(|m| m.name == name)
        });
        if has_inline_method || has_impl_method {
            self.error(
                diag::UNKNOWN_FIELD,
                span,
                format!(
                    "ambiguous projection `.{name}` on enum `{adt_name}`: both a variant and a member share this name; use `match`"
                ),
            );
            return self.err_expr(span);
        }
        let v_decl = &decl.variants[v_idx as usize];
        if v_decl.shape == VariantShape::Record {
            self.error(
                diag::UNKNOWN_FIELD,
                span,
                format!(
                    "record variant `{adt_name}.{name}` cannot use postfix variant projection; use `match` to destructure its named fields"
                ),
            );
            return self.err_expr(span);
        }
        let field_count = v_decl.fields.len();
        let mut field_pats = Vec::with_capacity(field_count);
        let mut bind_exprs = Vec::with_capacity(field_count);
        let mut bind_tys = Vec::with_capacity(field_count);
        for i in 0..field_count {
            let ft = self.field_ty_full(adt, v_idx, i as u32, &args, &regions, &scope_addrs);
            let (bind_ty, pat_kind) = match ref_mode {
                Some(is_mut) => {
                    let rt = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: is_mut,
                        pointee: ft,
                    });
                    let lid = self.declare_hidden("__vproj", rt, false, span);
                    (
                        rt,
                        PatKind::RefBinding {
                            local: lid,
                            mutable: is_mut,
                        },
                    )
                }
                None => {
                    let lid = self.declare_hidden("__vproj", ft, false, span);
                    (ft, PatKind::Binding(lid))
                }
            };
            let lid = match pat_kind {
                PatKind::Binding(l) | PatKind::RefBinding { local: l, .. } => l,
                PatKind::Wild
                | PatKind::Lit(_)
                | PatKind::Tuple(_)
                | PatKind::Adt { .. }
                | PatKind::Deref(_)
                | PatKind::ErrorArm { .. }
                | PatKind::UnionArm { .. } => unreachable!(),
            };
            field_pats.push(Pat {
                kind: pat_kind,
                ty: ft,
                span,
            });
            bind_tys.push(bind_ty);
            bind_exprs.push(Expr {
                kind: ExprKind::Local(lid),
                ty: bind_ty,
                span,
            });
        }
        let (payload_ty, payload_expr) = match bind_tys.len() {
            0 => {
                let unit = self.types.unit();
                (
                    unit,
                    Expr {
                        kind: ExprKind::Lit(Lit::Unit),
                        ty: unit,
                        span,
                    },
                )
            }
            1 => (bind_tys[0], bind_exprs.into_iter().next().expect("1 field")),
            _ => {
                let tup_ty = self.types.intern(TyData::Tuple(bind_tys));
                (
                    tup_ty,
                    Expr {
                        kind: ExprKind::Tuple(bind_exprs),
                        ty: tup_ty,
                        span,
                    },
                )
            }
        };
        let opt_ty = self.adt_ty(AdtRef(0), &[payload_ty]);
        let hit_body = Expr {
            kind: ExprKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                args: vec![payload_ty],
                fields: vec![payload_expr],
                eval_order: Vec::new(),
            },
            ty: opt_ty,
            span,
        };
        let miss_body = Expr {
            kind: ExprKind::Adt {
                adt: AdtRef(0),
                variant: 0,
                args: vec![payload_ty],
                fields: Vec::new(),
                eval_order: Vec::new(),
            },
            ty: opt_ty,
            span,
        };
        if ref_mode.is_some() {
            let scrutinee = Expr {
                kind: ExprKind::Deref(Box::new(base)),
                ty: enum_ty,
                span,
            };
            let mut arms = vec![Arm {
                pattern: Pat {
                    kind: PatKind::Adt {
                        adt,
                        variant: v_idx,
                        args,
                        fields: field_pats,
                    },
                    ty: enum_ty,
                    span,
                },
                guard: None,
                guard_refs: Vec::new(),
                body: hit_body,
                span,
            }];
            if variant_count > 1 {
                arms.push(Arm {
                    pattern: self.wild(enum_ty, span),
                    guard: None,
                    guard_refs: Vec::new(),
                    body: miss_body,
                    span,
                });
            }
            Expr {
                kind: ExprKind::Match {
                    scrutinee: Box::new(scrutinee),
                    arms,
                },
                ty: opt_ty,
                span,
            }
        } else {
            // By-value variant projection consumes `base` once unconditionally and drops any
            // non-matching variant immediately inside the miss arm (enforcing Move/Drop/Linear).
            let scrut_local = self.declare_hidden("__vproj_scrut", enum_ty, false, span);
            let scrut_ref = Expr {
                kind: ExprKind::Local(scrut_local),
                ty: enum_ty,
                span,
            };
            let mut arms = vec![Arm {
                pattern: Pat {
                    kind: PatKind::Adt {
                        adt,
                        variant: v_idx,
                        args,
                        fields: field_pats,
                    },
                    ty: enum_ty,
                    span,
                },
                guard: None,
                guard_refs: Vec::new(),
                body: hit_body,
                span,
            }];
            if variant_count > 1 {
                arms.push(Arm {
                    pattern: self.wild(enum_ty, span),
                    guard: None,
                    guard_refs: Vec::new(),
                    body: miss_body,
                    span,
                });
            }
            Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(scrut_local),
                            ty: enum_ty,
                            span,
                        },
                        init: base,
                    },
                    Stmt::Expr(Expr {
                        kind: ExprKind::Match {
                            scrutinee: Box::new(scrut_ref),
                            arms,
                        },
                        ty: opt_ty,
                        span,
                    }),
                ]),
                ty: opt_ty,
                span,
            }
        }
    }

    pub(super) fn record(
        &mut self,
        adt: AdtRef,
        variant: u32,
        explicit: Option<&[ast::GenericArg]>,
        base: Option<&ast::Expr>,
        fields: &[ast::RecordField],
        span: Span,
    ) -> Expr {
        self.record_with_expected(adt, variant, explicit, None, base, fields, span)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_with_expected(
        &mut self,
        adt: AdtRef,
        variant: u32,
        explicit: Option<&[ast::GenericArg]>,
        expected_ty: Option<Ty>,
        base: Option<&ast::Expr>,
        fields: &[ast::RecordField],
        span: Span,
    ) -> Expr {
        let decl = self.items.adt(adt);
        let is_cross_mod = decl.kind != AdtKind::Enum && decl.module != self.current_module;
        let adt_kind = decl.kind;
        let user_drop = decl.user_drop;
        let is_linear = decl.is_linear;
        let scope_struct_addr = decl.scope_addr;
        let user_field_count = decl.user_field_count(variant);
        let adt_name = decl.name.clone();
        let adt_span = decl.span;
        let decl_fields: Vec<(String, bool, Option<Span>)> = decl.variants[variant as usize]
            .fields
            .iter()
            .map(|f| (f.name.clone(), f.public, f.span))
            .collect();
        if decl.variants[variant as usize].shape != VariantShape::Record {
            self.error(
                diag::ENUM_ARITY,
                span,
                "this variant is not a record variant",
            );
            return self.err_expr(span);
        }
        if let Some(b) = base
            && (adt_kind != AdtKind::Record
                || user_drop
                || is_linear
                || scope_struct_addr.is_some())
        {
            self.error(
                "E-RECORD-SPREAD-CARRIER",
                b.span,
                format!(
                    "record update syntax is only supported on plain `struct` types without custom teardown (`Drop`/`Linear`) or owning scope (`{adt_name}`)"
                ),
            );
            return self.err_expr(span);
        }
        let args = match explicit {
            None => expected_ty
                .and_then(|e| self.expected_adt_args_for(adt, e))
                .unwrap_or_else(|| self.fresh_args(adt)),
            Some(given) => {
                let expected_n = self.items.adt(adt).generics.len();
                let mut explicit_tys = Vec::new();
                for g in given {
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
                if explicit_tys.is_empty() {
                    expected_ty
                        .and_then(|e| self.expected_adt_args_for(adt, e))
                        .unwrap_or_else(|| self.fresh_args(adt))
                } else if explicit_tys.len() != expected_n {
                    self.error(diag::TYPE_ARGUMENT, span, "wrong number of type arguments");
                    self.fresh_args(adt)
                } else {
                    explicit_tys
                }
            }
        };
        let adt_ty = self.adt_ty(adt, &args);
        let scope_addrs =
            if let TyData::Adt { scope_addrs, .. } = self.types.data(self.types.shallow(adt_ty)) {
                scope_addrs.clone()
            } else {
                Vec::new()
            };
        let adt_generic_bounds = self.items.adt(adt).generic_bounds.clone();
        let saved_callable_hints =
            self.push_callable_var_hints(&adt_generic_bounds, &args, &scope_addrs);
        let struct_arena = scope_struct_addr.map(|s_addr| {
            let addr_spec = ScopeAddrSpec::Concrete(s_addr);
            let arena_ty = self
                .types
                .intern(TyData::Opaque(OpaqueKind::ScopeArena(addr_spec)));
            let arena_local = self.declare_hidden("__struct_scope_arena", arena_ty, true, span);
            self.scope_frames.push(ScopeFrame {
                label: None,
                target: Some(ScopeTarget::LocalArena(arena_local)),
                lazy_arena_local: None,
                region: None,
                addr: addr_spec,
                is_loop_iter: false,
                is_closure_scope: false,
            });
            (arena_local, arena_ty, addr_spec)
        });
        let base_binding = base.map(|b| {
            let base_expr = self.infer_expected(b, adt_ty);
            let base_expr = self.coerce_value(base_expr, adt_ty, b.span);
            let base_local = LocalId(self.locals.len() as u32);
            self.locals.push(LocalInfo {
                name: String::new(),
                ty: adt_ty,
                mutable: false,
                span: b.span,
            });
            (base_local, base_expr, b.span)
        });
        let mut slots: Vec<Option<Expr>> = vec![None; decl_fields.len()];
        let mut first_seen: Vec<Option<Span>> = vec![None; decl_fields.len()];
        let mut eval_order: Vec<u32> = Vec::with_capacity(decl_fields.len());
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
                if slots[i].is_none() {
                    slots[i] = Some(self.err_expr(f.span));
                    eval_order.push(i as u32);
                }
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
                        format!("field `{}` first provided here", f.name),
                    );
                }
                self.diags.push(d);
                continue;
            }
            first_seen[i] = Some(f.span);
            let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
            let value = match &f.value {
                Some(v) => self.infer_expected(v, ft),
                None => self.infer(&ast::Expr {
                    kind: ast::ExprKind::Name(f.name.clone()),
                    span: f.span,
                    semantic: ast::SemanticContextMarker::default(),
                }),
            };
            let val_span = f.value.as_ref().map_or(f.span, |v| v.span);
            let value = self.coerce_value_with(
                value,
                ft,
                val_span,
                ExpectedOrigin::StructField {
                    adt,
                    variant,
                    field_idx: i as u32,
                },
            );
            slots[i] = Some(value);
            eval_order.push(i as u32);
        }
        let mut out = Vec::new();
        let mut missing_fields: Vec<String> = Vec::new();
        for (i, s) in slots.into_iter().enumerate() {
            match s {
                Some(v) => out.push(v),
                None => {
                    eval_order.push(i as u32);
                    if i >= user_field_count
                        && let Some((arena_local, arena_ty, _)) = struct_arena
                    {
                        out.push(Expr {
                            kind: ExprKind::Local(arena_local),
                            ty: arena_ty,
                            span,
                        });
                        continue;
                    }
                    if is_cross_mod && !decl_fields[i].1 {
                        let mut d = diag::error(
                            "E-VISIBILITY",
                            span,
                            format!("field `{}` on `{adt_name}` is private", decl_fields[i].0),
                        )
                        .with_reason("private_member")
                        .with_origin(zil_base::DiagnosticOrigin::RootCause);
                        if let Some(fspan) = decl_fields[i].2 {
                            d.relate(
                                zil_base::DiagnosticRole::DefinedHere,
                                Some(fspan),
                                None,
                                format!("private field `{}` declared here", decl_fields[i].0),
                            );
                        }
                        self.diags.push(d);
                        out.push(self.err_expr(span));
                        continue;
                    }
                    if let Some((base_local, _, b_span)) = &base_binding {
                        let ft = self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                        out.push(Expr {
                            kind: ExprKind::Field {
                                base: Box::new(Expr {
                                    kind: ExprKind::Local(*base_local),
                                    ty: adt_ty,
                                    span: *b_span,
                                }),
                                adt,
                                variant,
                                args: args.clone(),
                                field: i as u32,
                            },
                            ty: ft,
                            span: *b_span,
                        });
                    } else {
                        let default_expr = self.items.adt(adt).variants[variant as usize].fields[i]
                            .default
                            .clone();
                        if let Some(def_expr) = default_expr {
                            let ft =
                                self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                            let extra_scope_frame =
                                struct_arena.map(|(arena_local, _, addr_spec)| ScopeFrame {
                                    label: None,
                                    target: Some(ScopeTarget::LocalArena(arena_local)),
                                    lazy_arena_local: None,
                                    region: None,
                                    addr: addr_spec,
                                    is_loop_iter: false,
                                    is_closure_scope: false,
                                });
                            let v = self.infer_field_default(
                                adt,
                                variant,
                                i as u32,
                                &args,
                                adt_ty,
                                &def_expr,
                                ft,
                                extra_scope_frame,
                                span,
                            );
                            out.push(self.coerce_value_with(
                                v,
                                ft,
                                span,
                                ExpectedOrigin::StructField {
                                    adt,
                                    variant,
                                    field_idx: i as u32,
                                },
                            ));
                        } else {
                            missing_fields.push(decl_fields[i].0.clone());
                            out.push(self.err_expr(span));
                        }
                    }
                }
            }
        }
        self.callable_var_hints.truncate(saved_callable_hints);
        if !missing_fields.is_empty() {
            self.report_missing_record_fields(&adt_name, adt_span, span, missing_fields, false);
        }
        if eval_order
            .iter()
            .enumerate()
            .all(|(pos, &idx)| pos == idx as usize)
        {
            eval_order.clear();
        }
        if struct_arena.is_some() {
            self.scope_frames.pop();
        }
        let result = {
            Expr {
                kind: ExprKind::Adt {
                    adt,
                    variant,
                    args,
                    fields: out,
                    eval_order,
                },
                ty: adt_ty,
                span,
            }
        };
        if let Some((arena_local, _, addr_spec)) = struct_arena {
            self.wrap_with_arena_init(arena_local, addr_spec, result)
        } else if let Some((base_local, base_expr, b_span)) = base_binding {
            Expr {
                kind: ExprKind::Block(vec![
                    Stmt::Let {
                        pattern: Pat {
                            kind: PatKind::Binding(base_local),
                            ty: adt_ty,
                            span: b_span,
                        },
                        init: base_expr,
                    },
                    Stmt::Expr(result),
                ]),
                ty: adt_ty,
                span,
            }
        } else {
            result
        }
    }

    pub(super) fn classify_pipe_local_use(expr: &Expr, target: LocalId) -> PipeLocalUse {
        fn combine(a: PipeLocalUse, b: PipeLocalUse) -> PipeLocalUse {
            match (a, b) {
                (PipeLocalUse::Move, _) | (_, PipeLocalUse::Move) => PipeLocalUse::Move,
                (PipeLocalUse::ExclusiveReborrow, _) | (_, PipeLocalUse::ExclusiveReborrow) => {
                    PipeLocalUse::ExclusiveReborrow
                }
                (PipeLocalUse::SharedOnly, _) | (_, PipeLocalUse::SharedOnly) => {
                    PipeLocalUse::SharedOnly
                }
                (PipeLocalUse::Unused, PipeLocalUse::Unused) => PipeLocalUse::Unused,
            }
        }
        fn walk_stmt(stmt: &Stmt, target: LocalId) -> PipeLocalUse {
            match stmt {
                Stmt::Let { init, .. } => FnCx::classify_pipe_local_use(init, target),
                Stmt::Expr(e) | Stmt::Defer(e) => FnCx::classify_pipe_local_use(e, target),
            }
        }
        match &expr.kind {
            ExprKind::Borrow { mutable, place, .. } => {
                if let ExprKind::Deref(inner) = &place.kind
                    && let ExprKind::Local(l) = inner.kind
                    && l == target
                {
                    return if *mutable {
                        PipeLocalUse::ExclusiveReborrow
                    } else {
                        PipeLocalUse::SharedOnly
                    };
                }
                Self::classify_pipe_local_use(place, target)
            }
            ExprKind::Deref(inner) => {
                if let ExprKind::Local(l) = inner.kind
                    && l == target
                {
                    return PipeLocalUse::SharedOnly;
                }
                Self::classify_pipe_local_use(inner, target)
            }
            ExprKind::Local(l) => {
                if *l == target {
                    PipeLocalUse::Move
                } else {
                    PipeLocalUse::Unused
                }
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::ScopeDeref { ptr: base, .. }
            | ExprKind::ScopePlace { value: base, .. }
            | ExprKind::ScopeTryPlace { value: base, .. }
            | ExprKind::UnsizeDyn { expr: base, .. }
            | ExprKind::PoolLen { pool: base }
            | ExprKind::CellNew { value: base }
            | ExprKind::CellGet { cell: base }
            | ExprKind::AddrOf { place: base, .. }
            | ExprKind::PtrCast { operand: base }
            | ExprKind::TaskWait(base)
            | ExprKind::TaskCancel(base)
            | ExprKind::Len(base)
            | ExprKind::ArrayRepeat(base)
            | ExprKind::Unary { operand: base, .. }
            | ExprKind::Convert { operand: base }
            | ExprKind::ErrorInject { value: base, .. }
            | ExprKind::UnionInject { value: base }
            | ExprKind::Try(base)
            | ExprKind::CtEval(base)
            | ExprKind::LabeledBlock(base)
            | ExprKind::UnsafeBlock(base)
            | ExprKind::SyncBlock(base)
            | ExprKind::ScopeMerge { body: base, .. }
            | ExprKind::SerialBlock { body: base, .. }
            | ExprKind::ForClose { body: base, .. }
            | ExprKind::Loop(base) => Self::classify_pipe_local_use(base, target),
            ExprKind::Index { base, index }
            | ExprKind::PoolPut {
                pool: base,
                value: index,
            }
            | ExprKind::PoolGet {
                pool: base,
                key: index,
                ..
            }
            | ExprKind::PoolRemove {
                pool: base,
                key: index,
            }
            | ExprKind::CellSet {
                cell: base,
                value: index,
            }
            | ExprKind::CellReplace {
                cell: base,
                value: index,
            }
            | ExprKind::PtrAdd {
                ptr: base,
                count: index,
            }
            | ExprKind::Binary {
                lhs: base,
                rhs: index,
                ..
            }
            | ExprKind::Logical {
                lhs: base,
                rhs: index,
                ..
            }
            | ExprKind::While {
                cond: base,
                body: index,
            }
            | ExprKind::Swap {
                left: base,
                right: index,
            }
            | ExprKind::Replace {
                place: base,
                value: index,
            } => combine(
                Self::classify_pipe_local_use(base, target),
                Self::classify_pipe_local_use(index, target),
            ),
            ExprKind::Assign { place, value, .. } => {
                let mut u = Self::classify_pipe_local_use(place, target);
                if u == PipeLocalUse::SharedOnly {
                    u = PipeLocalUse::ExclusiveReborrow;
                }
                combine(u, Self::classify_pipe_local_use(value, target))
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                let mut u = Self::classify_pipe_local_use(place, target);
                if let Some(s) = start {
                    u = combine(u, Self::classify_pipe_local_use(s, target));
                }
                if let Some(en) = end {
                    u = combine(u, Self::classify_pipe_local_use(en, target));
                }
                u
            }
            ExprKind::TaskTryReserve { group, .. } => {
                group.as_deref().map_or(PipeLocalUse::Unused, |g| {
                    Self::classify_pipe_local_use(g, target)
                })
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => captures.iter().fold(
                Self::classify_pipe_local_use(reservation, target),
                |acc, c| combine(acc, Self::classify_pipe_local_use(c, target)),
            ),
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                args.iter().fold(PipeLocalUse::Unused, |acc, a| {
                    combine(acc, Self::classify_pipe_local_use(a, target))
                })
            }
            ExprKind::IndirectCall { callee, args }
            | ExprKind::ClosureCall {
                closure: callee,
                args,
                ..
            }
            | ExprKind::DynCall {
                object: callee,
                args,
                ..
            } => args
                .iter()
                .fold(Self::classify_pipe_local_use(callee, target), |acc, a| {
                    combine(acc, Self::classify_pipe_local_use(a, target))
                }),
            ExprKind::Block(stmts) => stmts.iter().fold(PipeLocalUse::Unused, |acc, s| {
                combine(acc, walk_stmt(s, target))
            }),
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let mut u = combine(
                    Self::classify_pipe_local_use(cond, target),
                    Self::classify_pipe_local_use(then, target),
                );
                if let Some(o) = otherwise {
                    u = combine(u, Self::classify_pipe_local_use(o, target));
                }
                u
            }
            ExprKind::Match { scrutinee, arms } => {
                let mut u = Self::classify_pipe_local_use(scrutinee, target);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        u = combine(u, Self::classify_pipe_local_use(g, target));
                    }
                    u = combine(u, Self::classify_pipe_local_use(&arm.body, target));
                }
                u
            }
            ExprKind::Select { arms } => {
                let mut u = PipeLocalUse::Unused;
                for arm in arms {
                    for c in &arm.captures {
                        u = combine(u, Self::classify_pipe_local_use(c, target));
                    }
                    u = combine(u, Self::classify_pipe_local_use(&arm.handler, target));
                }
                u
            }
            ExprKind::Break(_, val) | ExprKind::Return(val) => {
                val.as_deref().map_or(PipeLocalUse::Unused, |v| {
                    Self::classify_pipe_local_use(v, target)
                })
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Capture(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => PipeLocalUse::Unused,
        }
    }

    fn retype_pipe_local(expr: &mut Expr, target: LocalId, new_ty: Ty) {
        fn walk_stmt(stmt: &mut Stmt, target: LocalId, new_ty: Ty) {
            match stmt {
                Stmt::Let { init, .. } => FnCx::retype_pipe_local(init, target, new_ty),
                Stmt::Expr(e) | Stmt::Defer(e) => FnCx::retype_pipe_local(e, target, new_ty),
            }
        }
        match &mut expr.kind {
            ExprKind::Local(l) => {
                if *l == target {
                    expr.ty = new_ty;
                }
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleField { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::ScopeDeref { ptr: base, .. }
            | ExprKind::ScopePlace { value: base, .. }
            | ExprKind::ScopeTryPlace { value: base, .. }
            | ExprKind::UnsizeDyn { expr: base, .. }
            | ExprKind::PoolLen { pool: base }
            | ExprKind::CellNew { value: base }
            | ExprKind::CellGet { cell: base }
            | ExprKind::Borrow { place: base, .. }
            | ExprKind::AddrOf { place: base, .. }
            | ExprKind::PtrCast { operand: base }
            | ExprKind::TaskWait(base)
            | ExprKind::TaskCancel(base)
            | ExprKind::Len(base)
            | ExprKind::ArrayRepeat(base)
            | ExprKind::Unary { operand: base, .. }
            | ExprKind::Convert { operand: base }
            | ExprKind::ErrorInject { value: base, .. }
            | ExprKind::UnionInject { value: base }
            | ExprKind::Try(base)
            | ExprKind::CtEval(base)
            | ExprKind::LabeledBlock(base)
            | ExprKind::UnsafeBlock(base)
            | ExprKind::SyncBlock(base)
            | ExprKind::ScopeMerge { body: base, .. }
            | ExprKind::SerialBlock { body: base, .. }
            | ExprKind::ForClose { body: base, .. }
            | ExprKind::Loop(base) => Self::retype_pipe_local(base, target, new_ty),
            ExprKind::Index { base, index }
            | ExprKind::PoolPut {
                pool: base,
                value: index,
            }
            | ExprKind::PoolGet {
                pool: base,
                key: index,
                ..
            }
            | ExprKind::PoolRemove {
                pool: base,
                key: index,
            }
            | ExprKind::CellSet {
                cell: base,
                value: index,
            }
            | ExprKind::CellReplace {
                cell: base,
                value: index,
            }
            | ExprKind::PtrAdd {
                ptr: base,
                count: index,
            }
            | ExprKind::Binary {
                lhs: base,
                rhs: index,
                ..
            }
            | ExprKind::Logical {
                lhs: base,
                rhs: index,
                ..
            }
            | ExprKind::While {
                cond: base,
                body: index,
            }
            | ExprKind::Assign {
                place: base,
                value: index,
                ..
            }
            | ExprKind::Swap {
                left: base,
                right: index,
            }
            | ExprKind::Replace {
                place: base,
                value: index,
            } => {
                Self::retype_pipe_local(base, target, new_ty);
                Self::retype_pipe_local(index, target, new_ty);
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                Self::retype_pipe_local(place, target, new_ty);
                if let Some(s) = start {
                    Self::retype_pipe_local(s, target, new_ty);
                }
                if let Some(en) = end {
                    Self::retype_pipe_local(en, target, new_ty);
                }
            }
            ExprKind::TaskTryReserve { group, .. } => {
                if let Some(g) = group {
                    Self::retype_pipe_local(g, target, new_ty);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                Self::retype_pipe_local(reservation, target, new_ty);
                for c in captures {
                    Self::retype_pipe_local(c, target, new_ty);
                }
            }
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    Self::retype_pipe_local(a, target, new_ty);
                }
            }
            ExprKind::IndirectCall { callee, args }
            | ExprKind::ClosureCall {
                closure: callee,
                args,
                ..
            }
            | ExprKind::DynCall {
                object: callee,
                args,
                ..
            } => {
                Self::retype_pipe_local(callee, target, new_ty);
                for a in args {
                    Self::retype_pipe_local(a, target, new_ty);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    walk_stmt(s, target, new_ty);
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                Self::retype_pipe_local(cond, target, new_ty);
                Self::retype_pipe_local(then, target, new_ty);
                if let Some(o) = otherwise {
                    Self::retype_pipe_local(o, target, new_ty);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                Self::retype_pipe_local(scrutinee, target, new_ty);
                for arm in arms {
                    if let Some(g) = &mut arm.guard {
                        Self::retype_pipe_local(g, target, new_ty);
                    }
                    Self::retype_pipe_local(&mut arm.body, target, new_ty);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &mut arm.captures {
                        Self::retype_pipe_local(c, target, new_ty);
                    }
                    Self::retype_pipe_local(&mut arm.handler, target, new_ty);
                }
            }
            ExprKind::Break(_, val) | ExprKind::Return(val) => {
                if let Some(v) = val {
                    Self::retype_pipe_local(v, target, new_ty);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Capture(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PipeLocalUse {
    Unused,
    SharedOnly,
    ExclusiveReborrow,
    Move,
}
