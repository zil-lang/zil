use super::*;

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub fn infer(&mut self, e: &ast::Expr) -> Expr {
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
                        if n != "Type"
                            && let Some(scalar) = scalar_type(n)
                        {
                            let val_ty = self.types.intern(scalar);
                            let meta_ty = self.types.meta_type();
                            return mk(ExprKind::Lit(Lit::Int(val_ty.0 as i128)), meta_ty);
                        }
                        self.error(diag::NAME_UNRESOLVED, span, format!("unknown name `{n}`"));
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
                let items: Vec<Expr> = items
                    .iter()
                    .map(|i| {
                        let x = self.infer(i);
                        self.coerce(&x, element, i.span);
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
            ast::ExprKind::Not { expr } => self.infer_not(expr, span),
            ast::ExprKind::Neg { expr } => self.infer_neg(expr, span),
            ast::ExprKind::Borrow { expr, unique } => self.infer_borrow(expr, *unique, span),
            ast::ExprKind::Deref { expr } => self.infer_deref(expr, span),
            ast::ExprKind::Xor { left, right } => self.infer_xor(left, right, span),
            ast::ExprKind::Binary { op, left, right } => self.binary(*op, left, right, span),
            ast::ExprKind::Member { object, member } => self.member(e, object, member, span),
            ast::ExprKind::Call { callee, arguments } => self.call(callee, arguments, span),
            ast::ExprKind::Index { object, index } => {
                let base = self.infer(object);
                let base = self.auto_deref(base);
                let idx = self.infer(index);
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
                    | TyData::Union(_)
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
                then_value,
                else_value,
            } => {
                let cond = self.infer(condition);
                let b = self.types.bool();
                self.coerce(&cond, b, condition.span);
                let then = self.infer(then_value);
                let otherwise = self.infer(else_value);
                let ty = self.join(then.ty, otherwise.ty, span);
                mk(
                    ExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(then),
                        otherwise: Some(Box::new(otherwise)),
                    },
                    ty,
                )
            }
            ast::ExprKind::ReceiverMember(name) => {
                let Some(local) = self.lookup_local("self") else {
                    self.error(
                        diag::NAME_UNRESOLVED,
                        span,
                        format!("receiver member `.{name}` requires `self` in scope"),
                    );
                    return self.err_expr(span);
                };
                let self_expr = Expr {
                    kind: ExprKind::Local(local),
                    ty: self.locals[local.0 as usize].ty,
                    span,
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
                let input_expr = self.infer(input);
                let inferred_scope = self.infer_expr_scope(&input_expr);
                let pipe_local = self.declare_hidden("__pipe_in", input_expr.ty, false, input.span);
                let pattern = Pat {
                    kind: PatKind::Binding(pipe_local),
                    ty: input_expr.ty,
                    span: input.span,
                };
                if let Some(rs) = inferred_scope {
                    self.record_pat_scope(&pattern, rs);
                }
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
                let call_expr = self.call(target, &[synth_arg], span);
                if let Some(old) = prev_hidden {
                    self.hidden_pipe_locals.insert(synth_key, old);
                } else {
                    self.hidden_pipe_locals.remove(&synth_key);
                }
                for d in &mut self.diags[diag_start..] {
                    if d.code == diag::CALL_ARITY && d.span == Some(span) {
                        d.code = diag::PIPE_NOT_UNARY.to_string();
                    }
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
                    && let Some(ItemRef::Fn(f)) = self.items.lookup_item(self.decl.module, &path)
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
                    let params: Vec<Ty> = decl
                        .params
                        .iter()
                        .map(|p| self.types.subst(p.ty, &type_args))
                        .collect();
                    let result = self.types.subst(decl.result, &type_args);
                    let ty = self.types.intern(TyData::FnPtr { params, result });
                    return Expr {
                        kind: ExprKind::FnRef { func: f, type_args },
                        ty,
                        span,
                    };
                }
                self.unsupported("explicit type arguments outside a call", span);
                self.err_expr(span)
            }
            ast::ExprKind::Slice { object, start, end } => {
                self.infer_slice_borrow(object, start.as_deref(), end.as_deref(), false, span)
            }
            ast::ExprKind::Propagate { expr: inner } => {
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
                        } else if let TyData::Union(ret_members) =
                            self.types.data(ret_err_s).clone()
                        {
                            if let TyData::Union(src_members) = self.types.data(err_s).clone() {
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
                            self.error(
                                diag::TRY_ERROR_TYPE,
                                span,
                                "propagation error type does not match or belong to the enclosing function's error type",
                            );
                        }
                    } else if !matches!(self.types.data(ret_t), TyData::Error) {
                        self.error(
                            diag::TRY_RETURN_TYPE,
                            span,
                            "error propagation requires the enclosing function to return an error union",
                        );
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
                            self.error(
                                diag::TRY_RETURN_TYPE,
                                span,
                                "optional propagation requires an optional return type; convert to an error with `x.ok_or(e)!`",
                            );
                        }
                    } else {
                        self.error(
                            diag::TRY_RETURN_TYPE,
                            span,
                            "optional propagation requires the enclosing function to return an optional value",
                        );
                    }
                    mk(ExprKind::Try(Box::new(x)), ok_ty)
                } else if matches!(xt_data, TyData::Error) {
                    self.err_expr(span)
                } else {
                    self.error(
                        diag::TRY_NOT_ERROR,
                        span,
                        "propagation requires an error union or optional operand",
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
                if let Some(lbl) = label {
                    self.named_block_scopes.push(ScopeFrame {
                        label: Some(lbl.clone()),
                        target: None,
                        lazy_arena_local: None,
                        region: None,
                        addr: ScopeAddrSpec::NATIVE,
                        is_loop_iter: false,
                        is_closure_scope: false,
                    });
                    self.push_labeled_task_scope(lbl.clone());
                }
                let mut expr = self.block_value(block, None);
                if label.is_some() {
                    expr = self.pop_and_wrap_task_scope(expr);
                    if let Some(frame) = self.named_block_scopes.pop()
                        && let Some(aid) = frame.lazy_arena_local
                    {
                        expr = self.wrap_with_arena_init(aid, frame.addr, expr);
                    }
                }
                expr.span = span;
                expr
            }
            ast::ExprKind::Return(val_opt) => {
                if self.in_select_candidate {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        "cannot `return` out of a `select` candidate expression (`zil_async.md §7.2`)",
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
                        Some(Box::new(self.coerce_value(e, ret_ty, v.span)))
                    }
                    None => {
                        let unit = self.types.unit();
                        let u = Expr {
                            kind: ExprKind::Block(Vec::new()),
                            ty: unit,
                            span,
                        };
                        self.coerce(&u, ret_ty, span);
                        None
                    }
                };
                self.override_target_scope = saved_ov;
                mk(ExprKind::Return(value), self.types.never())
            }
            ast::ExprKind::Break(label) | ast::ExprKind::Continue(label) => {
                let is_break = matches!(e.kind, ast::ExprKind::Break(_));
                if self.defer_depth > 0 {
                    self.error(
                        diag::LOOP_CONTROL,
                        span,
                        if is_break {
                            "cannot `break` out of a `defer` block"
                        } else {
                            "cannot `continue` out of a `defer` block"
                        },
                    );
                    return self.err_expr(span);
                }
                let up = self.resolve_loop_target(label.as_deref(), is_break, span);
                mk(
                    if is_break {
                        ExprKind::Break(up)
                    } else {
                        ExprKind::Continue(up)
                    },
                    self.types.never(),
                )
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
            ast::ExprKind::MetaBlock(block) => self.infer_meta_block(block, span, None),
            ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {
                self.unsupported("compile-time evaluation", span);
                self.err_expr(span)
            }
        }
    }

    pub(super) fn infer_meta_block(
        &mut self,
        block: &ast::Block,
        span: Span,
        expected: Option<Ty>,
    ) -> Expr {
        // Compile-time blocks cannot observe enclosing runtime locals, loops, or defers.
        let saved_scopes = std::mem::take(&mut self.scopes);
        self.scopes.push(Vec::new());
        let saved_loop = std::mem::take(&mut self.loop_stack);
        let saved_defer = std::mem::replace(&mut self.defer_depth, 0);
        let seeded = expected.filter(|t| {
            !matches!(
                *self.types.data(self.types.shallow(*t)),
                TyData::Var(_) | TyData::Error
            )
        });
        self.meta_yield_stack.push(MetaYieldState {
            yield_ty: seeded,
            has_yield: false,
        });
        let body = self.block(block);
        let state = self
            .meta_yield_stack
            .pop()
            .expect("balanced meta yield stack");
        self.scopes = saved_scopes;
        self.loop_stack = saved_loop;
        self.defer_depth = saved_defer;

        let unit = self.types.unit();
        let result_ty = match state.yield_ty {
            Some(ty) => {
                if !state.has_yield && ty != unit && !self.types.is_error(ty) {
                    self.error(
                        diag::MISSING_RETURN,
                        span,
                        "compile-time block does not yield a value",
                    );
                } else if state.has_yield
                    && !self.types.is_never(body.ty)
                    && ty != unit
                    && !self.types.is_error(ty)
                {
                    self.error(
                        diag::MISSING_RETURN,
                        span,
                        "compile-time block can finish without yielding a value",
                    );
                }
                ty
            }
            None => unit,
        };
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
                        | TyData::Union(_)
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
                            | TyData::Union(_)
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
        let et = self.normalize(expected);
        let ed = self.types.data(et).clone();
        match &expr.kind {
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
                } = &ed
                    && ep.len() == params.len()
                {
                    Some((ep.clone(), *er))
                } else {
                    None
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
                then_value,
                else_value,
            } => {
                let cond = self.infer(condition);
                let b = self.types.bool();
                self.coerce(&cond, b, condition.span);
                let is_own_opaque = matches!(
                    &ed,
                    TyData::OpaqueReturn { owner, .. } | TyData::ImplCallable { owner, .. }
                        if *owner == self.fn_ref
                );
                let (then_v, else_v) = if is_own_opaque {
                    let is_callable = matches!(&ed, TyData::ImplCallable { .. });
                    let tv = if is_callable {
                        self.infer_expected(then_value, expected)
                    } else {
                        self.infer(then_value)
                    };
                    let ev = if is_callable {
                        self.infer_expected(else_value, expected)
                    } else {
                        self.infer(else_value)
                    };
                    (tv, ev)
                } else {
                    let tv = self.infer_expected(then_value, expected);
                    let tv = self.coerce_value(tv, expected, then_value.span);
                    let ev = self.infer_expected(else_value, expected);
                    let ev = self.coerce_value(ev, expected, else_value.span);
                    (tv, ev)
                };
                let ty = self.join(then_v.ty, else_v.ty, expr.span);
                Expr {
                    kind: ExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(then_v),
                        otherwise: Some(Box::new(else_v)),
                    },
                    ty,
                    span: expr.span,
                }
            }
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
                if let TyData::Array { element, .. } = ed
                    && !items.is_empty()
                {
                    let mut out = Vec::with_capacity(items.len());
                    for it in items {
                        let v = self.infer_expected(it, element);
                        let v = self.coerce_value(v, element, it.span);
                        out.push(v);
                    }
                    let ty = self.types.intern(TyData::Array {
                        element,
                        length: items.len() as u32,
                    });
                    return Expr {
                        kind: ExprKind::Array(out),
                        ty,
                        span: expr.span,
                    };
                }
                self.infer(expr)
            }
            ast::ExprKind::MetaBlock(block) => {
                self.infer_meta_block(block, expr.span, Some(expected))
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
            ast::ExprKind::Literal(_)
            | ast::ExprKind::Name(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Group(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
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
            | ast::ExprKind::Record { .. }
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
            ast::ExprKind::Block { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break(_)
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => self.infer(expr),
        }
    }

    pub(super) fn block_value(&mut self, b: &ast::Block, expected: Option<Ty>) -> Expr {
        self.scopes.push(Vec::new());
        let mut stmts = Vec::new();
        let mut diverges = false;
        let len = b.statements.len();
        let mut tail_ty: Option<Ty> = None;
        for (idx, s) in b.statements.iter().enumerate() {
            let is_last = idx + 1 == len;
            if is_last && let ast::StmtKind::Expression(x) = &s.kind {
                let expr = match expected {
                    Some(exp) => {
                        let e = self.infer_expected(x, exp);
                        self.coerce_value(e, exp, x.span)
                    }
                    None => self.infer(x),
                };
                if self.types.is_never(expr.ty) {
                    diverges = true;
                }
                tail_ty = Some(expr.ty);
                stmts.push(Stmt::Expr(expr));
                continue;
            }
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
        body: &ast::ArrowBody,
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
        let saved_loop = std::mem::take(&mut self.loop_stack);
        let saved_defer = self.defer_depth;
        let saved_unsafe = self.in_unsafe;
        let saved_select_cand = self.in_select_candidate;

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

        let mut body_expr = match body {
            ast::ArrowBody::Block(b) => self.block(b),
            ast::ArrowBody::ValueBlock { block, tail, span } => {
                let val = self.value_block(block, tail, Some(result_ty), *span);
                let val = self.coerce_value(val, result_ty, tail.span);
                let ty = self.types.never();
                Expr {
                    kind: ExprKind::Return(Some(Box::new(val))),
                    ty,
                    span: *span,
                }
            }
            ast::ArrowBody::Expression(e) => {
                let val = self.infer_expected(e, result_ty);
                let val = self.coerce_value(val, result_ty, e.span);
                let ty = self.types.never();
                Expr {
                    kind: ExprKind::Return(Some(Box::new(val))),
                    ty,
                    span: e.span,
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
        self.loop_stack = saved_loop;
        self.defer_depth = saved_defer;
        self.in_unsafe = saved_unsafe;
        self.in_select_candidate = saved_select_cand;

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
                Some((Lit::Float(v), ty)) => mk(ExprKind::Lit(Lit::Float(-v)), ty),
                Some((Lit::Unit | Lit::Bool(_), _)) | None => self.err_expr(span),
            };
        }
        let x = self.infer(operand);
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
            | TyData::Union(_)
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
                        "E-UNSAFE-REQUIRED",
                        span,
                        "dereferencing a raw pointer requires an `unsafe` block",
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
            TyData::Var(_) => {
                self.error(
                    diag::TYPE_INFERENCE,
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
            | TyData::Union(_)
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

    pub(super) fn value_block(
        &mut self,
        b: &ast::Block,
        tail: &ast::Expr,
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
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
        let tail_expr = if let Some(exp) = expected {
            let v = self.infer_expected(tail, exp);
            self.coerce_value(v, exp, tail.span)
        } else {
            self.infer(tail)
        };
        let block_ty = if diverges || self.types.is_never(tail_expr.ty) {
            self.types.never()
        } else {
            tail_expr.ty
        };
        stmts.push(Stmt::Expr(tail_expr));
        self.scopes.pop();
        Expr {
            kind: ExprKind::Block(stmts),
            ty: block_ty,
            span,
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
                    | TyData::Union(_)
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
                let ge = self.coerce_value(ge, bool_ty, g.span);
                self.scopes.pop();
                Box::new(ge)
            });
            let mut body = match &arm.body {
                ast::ArrowBody::Block(b) => self.block(b),
                ast::ArrowBody::ValueBlock {
                    block,
                    tail,
                    span: bspan,
                } => self.value_block(block, tail, result_ty, *bspan),
                ast::ArrowBody::Expression(x) => {
                    if let Some(exp) = result_ty {
                        let v = self.infer_expected(x, exp);
                        self.coerce_value(v, exp, x.span)
                    } else if is_own_impl_callable && let Some(hint) = expected {
                        // Provide callable parameter-type hint without forcing premature coercion
                        // into the opaque `ImplCallable` placeholder before arm unification.
                        self.infer_expected(x, hint)
                    } else {
                        self.infer(x)
                    }
                }
            };
            self.scopes.pop();
            if !self.types.is_never(body.ty) {
                all_never = false;
                if let Some(rt) = result_ty {
                    body = self.coerce_value(body, rt, arm.span);
                    self.unify(body.ty, rt, arm.span);
                } else {
                    result_ty = Some(body.ty);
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

    pub(super) fn infer_borrow(&mut self, operand: &ast::Expr, mutable: bool, span: Span) -> Expr {
        let mk = |kind, ty| Expr { kind, ty, span };
        if let ast::ExprKind::Slice { object, start, end } = &operand.kind {
            let base = self.infer(object);
            let base = self.auto_deref(base);
            if mutable && is_place(&base.kind) {
                self.check_mutable_place(&base, "borrowed exclusively");
            }
            let start = start.as_ref().map(|e| Box::new(self.infer(e)));
            let end = end.as_ref().map(|e| Box::new(self.infer(e)));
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
                },
                ty,
            );
        }
        let x = self.infer(operand);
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
            },
            ty,
        )
    }

    pub(super) fn infer_xor(&mut self, left: &ast::Expr, right: &ast::Expr, span: Span) -> Expr {
        let lhs = self.infer(left);
        let rhs = self.infer(right);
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
            }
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
                    },
                    ty,
                    span,
                };
            }
            return self.err_expr(span);
        }
        let base = self.infer(object);
        self.member_on_kind(base, member, span)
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
                        "fields of an enum are reached through a pattern",
                    );
                    return self.err_expr(span);
                }
                let user_field_count = decl.user_field_count(0);
                let Some(field) = decl.variants[0].fields[..user_field_count]
                    .iter()
                    .position(|f| f.name == *name)
                else {
                    self.error(diag::UNKNOWN_FIELD, span, format!("no field `{name}`"));
                    return self.err_expr(span);
                };
                if decl.module != self.decl.module && !decl.variants[0].fields[field].public {
                    let adt_name = decl.name.clone();
                    self.error(
                        "E-VISIBILITY",
                        span,
                        format!("field `{name}` on `{adt_name}` is private"),
                    );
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
            (_, TyData::Var(_)) => {
                self.error(
                    diag::TYPE_INFERENCE,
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

    pub(super) fn record(
        &mut self,
        adt: AdtRef,
        variant: u32,
        explicit: Option<&[ast::GenericArg]>,
        base: Option<&ast::Expr>,
        fields: &[ast::RecordField],
        span: Span,
    ) -> Expr {
        let decl = self.items.adt(adt);
        let is_cross_mod = decl.kind != AdtKind::Enum && decl.module != self.decl.module;
        let adt_kind = decl.kind;
        let user_drop = decl.user_drop;
        let scope_struct_addr = decl.scope_addr;
        let user_field_count = decl.user_field_count(variant);
        let adt_name = decl.name.clone();
        let decl_fields: Vec<(String, bool)> = decl.variants[variant as usize]
            .fields
            .iter()
            .map(|f| (f.name.clone(), f.public))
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
            && (adt_kind != AdtKind::Record || user_drop || scope_struct_addr.is_some())
        {
            self.error(
                "E-RECORD-UPDATE",
                b.span,
                format!(
                    "record update syntax is only supported on plain `struct` types without custom teardown or owning scope (`{adt_name}`)"
                ),
            );
            return self.err_expr(span);
        }
        let args = match explicit {
            None => self.fresh_args(adt),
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
                    self.fresh_args(adt)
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
                slots[i] = Some(self.err_expr(f.span));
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
            let value = match &f.value {
                Some(v) => self.infer_expected(v, ft),
                None => self.infer(&ast::Expr {
                    kind: ast::ExprKind::Name(f.name.clone()),
                    span: f.span,
                    semantic: ast::SemanticContextMarker::default(),
                }),
            };
            let value = self.coerce_value(value, ft, f.span);
            slots[i] = Some(value);
        }
        let mut out = Vec::new();
        for (i, s) in slots.into_iter().enumerate() {
            match s {
                Some(v) => out.push(v),
                None => {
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
                        self.error(
                            "E-VISIBILITY",
                            span,
                            format!("field `{}` on `{adt_name}` is private", decl_fields[i].0),
                        );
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
                            let v = self.infer(&def_expr);
                            let ft =
                                self.field_ty_scoped(adt, variant, i as u32, &args, &scope_addrs);
                            out.push(self.coerce_value(v, ft, span));
                        } else {
                            self.error(
                                diag::RECORD_MISSING_FIELD,
                                span,
                                format!("field `{}` is missing", decl_fields[i].0),
                            );
                            out.push(self.err_expr(span));
                        }
                    }
                }
            }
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
}
