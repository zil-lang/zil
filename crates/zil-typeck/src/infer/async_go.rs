//! Structured concurrency inference: `go`, `go@s`, `select`, and task scopes
//! (`zil_async.md §4, §5, §7`).

use super::*;

/// Active lexical task-scope frame (`zil_async.md §4.1`).
#[derive(Clone, Debug)]
pub(super) struct TaskScopeFrame {
    pub(super) label: Option<String>,
    /// Lazily allocated `OpaqueKind::AsyncTaskScope` local (only allocated if a `go` targets this frame).
    pub(super) lazy_scope_local: Option<LocalId>,
    /// Hard boundary (`fn`, `closure`, `go`, `merge`, `select` arm) that `go@lbl` cannot cross.
    pub(super) is_boundary: bool,
    /// Whether bare `go` (without `@s`) targets this frame by default.
    pub(super) is_default_target: bool,
}

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    pub(super) fn push_default_task_scope(&mut self, label: Option<String>) {
        self.task_scope_frames.push(TaskScopeFrame {
            label,
            lazy_scope_local: None,
            is_boundary: true,
            is_default_target: true,
        });
    }

    pub(super) fn push_labeled_task_scope(&mut self, label: String) {
        self.task_scope_frames.push(TaskScopeFrame {
            label: Some(label),
            lazy_scope_local: None,
            is_boundary: false,
            is_default_target: false,
        });
    }

    pub(super) fn pop_and_wrap_task_scope(&mut self, body: Expr) -> Expr {
        if let Some(frame) = self.task_scope_frames.pop()
            && let Some(sid) = frame.lazy_scope_local
        {
            return self.wrap_with_task_scope_init(sid, body);
        }
        body
    }

    pub(super) fn wrap_with_task_scope_init(&mut self, sid: LocalId, inner: Expr) -> Expr {
        let span = inner.span;
        let ty = inner.ty;
        let scope_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::AsyncTaskScope(None)));
        let init_stmt = Stmt::Let {
            pattern: Pat {
                kind: PatKind::Binding(sid),
                ty: scope_ty,
                span,
            },
            init: Expr {
                kind: ExprKind::TaskScopeNew,
                ty: scope_ty,
                span,
            },
        };
        let stmts = if let ExprKind::Block(mut existing) = inner.kind {
            existing.insert(0, init_stmt);
            existing
        } else {
            vec![init_stmt, Stmt::Expr(inner)]
        };
        Expr {
            kind: ExprKind::Block(stmts),
            ty,
            span,
        }
    }

    pub(super) fn ensure_default_task_scope(&mut self, span: Span) -> TaskScopeTarget {
        let scope_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::AsyncTaskScope(None)));
        for idx in (0..self.task_scope_frames.len()).rev() {
            if self.task_scope_frames[idx].is_default_target {
                if let Some(lid) = self.task_scope_frames[idx].lazy_scope_local {
                    return TaskScopeTarget::Local(lid);
                }
                let lid = LocalId(self.locals.len() as u32);
                self.locals.push(LocalInfo {
                    name: format!("__task_scope_{}", lid.0),
                    ty: scope_ty,
                    mutable: true,
                    span,
                });
                self.task_scope_frames[idx].lazy_scope_local = Some(lid);
                return TaskScopeTarget::Local(lid);
            }
        }
        // Fallback: allocate a fresh local in the current frame.
        let lid = LocalId(self.locals.len() as u32);
        self.locals.push(LocalInfo {
            name: format!("__task_scope_{}", lid.0),
            ty: scope_ty,
            mutable: true,
            span,
        });
        TaskScopeTarget::Local(lid)
    }

    fn resolve_go_task_scope(
        &mut self,
        scope: Option<&ast::ScopeRef>,
        span: Span,
    ) -> Option<(TaskScopeTarget, Option<u32>)> {
        let Some(sr) = scope else {
            return Some((self.ensure_default_task_scope(span), None));
        };
        let Some(name) = sr.as_single_name() else {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                "`go@scope` requires a single task-scope label or scope parameter name (`zil_async.md §4.1`)",
            );
            return None;
        };
        if name == "self" {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                "`go@self` is not allowed: struct instances cannot host tasks (`zil_async.md §4.1`)",
            );
            return None;
        }
        // 1. Search enclosing lexical frames up to the nearest hard boundary.
        let scope_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::AsyncTaskScope(None)));
        for idx in (0..self.task_scope_frames.len()).rev() {
            if self.task_scope_frames[idx].label.as_deref() == Some(name) {
                let lid = if let Some(existing) = self.task_scope_frames[idx].lazy_scope_local {
                    existing
                } else {
                    let lid = LocalId(self.locals.len() as u32);
                    self.locals.push(LocalInfo {
                        name: format!("__task_scope_{name}_{}", lid.0),
                        ty: scope_ty,
                        mutable: true,
                        span,
                    });
                    self.task_scope_frames[idx].lazy_scope_local = Some(lid);
                    lid
                };
                return Some((TaskScopeTarget::Local(lid), None));
            }
            if self.task_scope_frames[idx].is_boundary {
                break;
            }
        }
        // 2. Check if the label belongs to an outer frame across a boundary (explicit diagnostic).
        if self
            .task_scope_frames
            .iter()
            .any(|f| f.label.as_deref() == Some(name))
        {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                format!(
                    "`go@{name}` cannot target a task scope across a task, closure, merge, or select boundary (`zil_async.md §4.1`)"
                ),
            );
            return None;
        }
        // 3. Cross-function task scope parameter `<@s>` (`zil_async.md §4.2`).
        if let Some(r_idx) = self.decl.region_params.iter().rposition(|r| r == name) {
            if !self.capture_stack.is_empty() {
                self.error(
                    diag::TYPE_MISMATCH,
                    span,
                    format!(
                        "`go@{name}` cannot register tasks on an outer scope parameter from inside a nested task, closure, or select arm (`zil_async.md §4.1`)"
                    ),
                );
                return None;
            }
            let r_u32 = r_idx as u32;
            let returns_this_task = matches!(
                self.types.data(self.types.shallow(self.ret_ty)),
                TyData::Opaque(OpaqueKind::AsyncTask {
                    region: Some(ret_r),
                    ..
                }) if *ret_r == r_u32
            );
            if !returns_this_task {
                self.error(
                    diag::TYPE_MISMATCH,
                    span,
                    format!(
                        "`go@{name}` on external scope parameter `@{name}` requires the function to return `Task<@{name}, T>` directly (`zil_async.md §4.2`)"
                    ),
                );
                return None;
            }
            return Some((TaskScopeTarget::Param(r_u32), Some(r_u32)));
        }
        // 4. Reject struct instances, variables, or unknown scopes.
        self.error(
            diag::TYPE_MISMATCH,
            span,
            format!(
                "`go@{name}` cannot target `{name}`: only an enclosing labeled block or task-scope parameter can host tasks (`zil_async.md §4.1`)"
            ),
        );
        None
    }

    pub(super) fn infer_go(
        &mut self,
        scope: Option<&ast::ScopeRef>,
        body: &ast::GoBody,
        span: Span,
    ) -> Expr {
        let Some((target, region)) = self.resolve_go_task_scope(scope, span) else {
            return self.err_expr(span);
        };
        let (closure_id, captures, res_ty) = match body {
            ast::GoBody::Block(b) => self.infer_async_closure_block(b, span),
            ast::GoBody::Expr(expr) => self.infer_go_expr(expr, span),
        };
        let task_ty = self.types.intern(TyData::Opaque(OpaqueKind::AsyncTask {
            region,
            result: res_ty,
        }));
        Expr {
            kind: ExprKind::Go {
                scope: target,
                closure: closure_id,
                captures,
            },
            ty: task_ty,
            span,
        }
    }

    /// Evaluates `go f(a, b)` callee and arguments in the parent task (`zil_async.md §4.1`),
    /// lifting them into the spawned closure's captures so `f`, `a`, `b` execute in the parent
    /// before the task is created.
    fn infer_go_expr(&mut self, expr: &ast::Expr, span: Span) -> (ClosureRef, Vec<Expr>, Ty) {
        if matches!(expr.kind, ast::ExprKind::Call { .. }) {
            let is_wait_call = matches!(
                &expr.kind,
                ast::ExprKind::Call { callee, .. }
                    if matches!(
                        &callee.kind,
                        ast::ExprKind::Member {
                            member: ast::MemberName::Name(m),
                            ..
                        } if m == "wait"
                    )
            );
            let diag_start = self.diags.len();
            // Per `spec/async.md §65`, `go f(a, b)` evaluates the callee and arguments
            // in the parent task, so they inherit the parent's `trust { ... }` scope.
            // Crossing into the spawned task cuts `trust` authorization: `lift_call_to_go_closure`
            // enforces that the spawned call target itself does not require `trust`.
            let inferred = self.infer(expr);
            if is_wait_call {
                for d in &mut self.diags[diag_start..] {
                    if d.code == diag::UNKNOWN_FIELD || d.code == "E-UNSUPPORTED" {
                        d.notes.push(
                            "prefix `go` covers the entire following expression (`go (f().wait())`); write `(go f()).wait()` to spawn `f()` and wait on the task handle".to_string(),
                        );
                    }
                }
            }
            let res_ty = inferred.ty;
            if let Some((closure_id, captures)) = self.lift_call_to_go_closure(inferred, span) {
                return (closure_id, captures, res_ty);
            }
            // Fallback for compound / desugared call expressions: compile as a zero-arg closure
            // under `in_unsafe = 0` so nothing in the spawned body inherits parent trust.
        }
        self.infer_async_closure_expr(expr, span, false)
    }

    /// Returns `true` if `slot` on dyn object `obj_ty` targets a `with trust` trait method.
    fn dyn_call_requires_trust(&mut self, obj_ty: Ty, slot: u32) -> bool {
        let mut cur = self.types.shallow(obj_ty);
        loop {
            match self.types.data(cur).clone() {
                TyData::Ref { pointee, .. } | TyData::ScopePtr { pointee, .. } => {
                    cur = self.types.shallow(pointee);
                }
                TyData::Dyn {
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
                } => {
                    let dispatchable = self.items.dyn_dispatchable_methods(
                        trait_ref,
                        &trait_args,
                        &assoc_bindings,
                        self.types,
                    );
                    return dispatchable
                        .get(slot as usize)
                        .and_then(|&raw_idx| self.items.trait_decl(trait_ref).methods.get(raw_idx))
                        .is_some_and(|m| m.requires_trust);
                }
                TyData::Unit
                | TyData::Type
                | TyData::Bool
                | TyData::Never
                | TyData::Int(_)
                | TyData::Float(_)
                | TyData::Adt { .. }
                | TyData::Tuple(_)
                | TyData::Union { .. }
                | TyData::Array { .. }
                | TyData::ArrayConst { .. }
                | TyData::Slice(_)
                | TyData::RawPtr { .. }
                | TyData::Opaque(_)
                | TyData::ErrorUnion { .. }
                | TyData::FnPtr { .. }
                | TyData::Closure { .. }
                | TyData::ImplCallable { .. }
                | TyData::OpaqueReturn { .. }
                | TyData::DynCallable { .. }
                | TyData::Param(_)
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::SelfParam
                | TyData::Assoc { .. }
                | TyData::Var(_)
                | TyData::Error => return false,
            }
        }
    }

    /// Lifts a parent-evaluated call THIR expression into a zero-argument `FnOnce` closure
    /// whose captures are the evaluated callee/receiver/arguments.
    fn lift_call_to_go_closure(
        &mut self,
        inferred: Expr,
        span: Span,
    ) -> Option<(ClosureRef, Vec<Expr>)> {
        let res_ty = inferred.ty;
        let ret_never = self.types.never();
        match inferred.kind {
            ExprKind::Call {
                callee,
                type_args,
                scope_addrs,
                scope_args,
                scope_alias_unknown: _,
                task_scope_args,
                args,
            } => {
                if self.in_unsafe > 0 && self.items.func(callee).requires_trust {
                    let fname = self.items.func(callee).name.clone();
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        format!(
                            "calling `with trust` function `{fname}` inside a spawned task requires an explicit `trust {{ ... }}` block inside `go {{ ... }}`"
                        ),
                    );
                }
                if !scope_args.is_empty() || !task_scope_args.is_empty() {
                    self.error(
                        diag::TYPE_MISMATCH,
                        span,
                        "cannot pass implicit parent scope arguments directly to `go f(...)`; use `go { @scope { ... } }` (`zil_async.md §2, §5.2`)",
                    );
                    return None;
                }
                let capture_tys: Vec<Ty> = args.iter().map(|a| a.ty).collect();
                let body_args: Vec<Expr> = capture_tys
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture(i as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::Call {
                        callee,
                        type_args,
                        scope_addrs,
                        scope_args: Vec::new(),
                        scope_alias_unknown: Vec::new(),
                        task_scope_args: Vec::new(),
                        args: body_args,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, args))
            }
            ExprKind::TraitCall {
                trait_ref,
                trait_args,
                method_args,
                self_ty,
                method,
                args,
            } => {
                if self.in_unsafe > 0
                    && self
                        .items
                        .trait_decl(trait_ref)
                        .methods
                        .iter()
                        .find(|m| m.name == method)
                        .is_some_and(|m| m.requires_trust)
                {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        format!(
                            "calling `with trust` trait method `{method}` inside a spawned task requires an explicit `trust {{ ... }}` block inside `go {{ ... }}`"
                        ),
                    );
                }
                let capture_tys: Vec<Ty> = args.iter().map(|a| a.ty).collect();
                let body_args: Vec<Expr> = capture_tys
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture(i as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::TraitCall {
                        trait_ref,
                        trait_args,
                        method_args,
                        self_ty,
                        method,
                        args: body_args,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, args))
            }
            ExprKind::IndirectCall { callee, args } => {
                let ct = self.types.shallow(callee.ty);
                if self.in_unsafe > 0
                    && matches!(
                        self.types.data(ct),
                        TyData::FnPtr {
                            requires_trust: true,
                            ..
                        }
                    )
                {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        "calling a `with trust` function pointer inside a spawned task requires an explicit `trust { ... }` block inside `go { ... }`",
                    );
                }
                let mut captures = Vec::with_capacity(args.len() + 1);
                captures.push(*callee);
                captures.extend(args);
                let capture_tys: Vec<Ty> = captures.iter().map(|c| c.ty).collect();
                let callee_cap = Expr {
                    kind: ExprKind::Capture(0),
                    ty: capture_tys[0],
                    span,
                };
                let arg_caps: Vec<Expr> = capture_tys[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture((i + 1) as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::IndirectCall {
                        callee: Box::new(callee_cap),
                        args: arg_caps,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, captures))
            }
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                let ct = self.types.shallow(closure.ty);
                if self.in_unsafe > 0
                    && matches!(
                        self.types.data(ct),
                        TyData::FnPtr {
                            requires_trust: true,
                            ..
                        }
                    )
                {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        "calling a `with trust` function pointer inside a spawned task requires an explicit `trust { ... }` block inside `go { ... }`",
                    );
                }
                let mut captures = Vec::with_capacity(args.len() + 1);
                captures.push(*closure);
                captures.extend(args);
                let capture_tys: Vec<Ty> = captures.iter().map(|c| c.ty).collect();
                let callee_cap = Expr {
                    kind: ExprKind::Capture(0),
                    ty: capture_tys[0],
                    span,
                };
                let arg_caps: Vec<Expr> = capture_tys[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture((i + 1) as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::ClosureCall {
                        closure: Box::new(callee_cap),
                        mode,
                        args: arg_caps,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, captures))
            }
            ExprKind::DynCall { object, slot, args } => {
                if self.in_unsafe > 0 && self.dyn_call_requires_trust(object.ty, slot) {
                    self.error(
                        diag::TRUST_REQUIRED,
                        span,
                        "calling a `with trust` dyn trait method inside a spawned task requires an explicit `trust { ... }` block inside `go { ... }`",
                    );
                }
                let mut captures = Vec::with_capacity(args.len() + 1);
                captures.push(*object);
                captures.extend(args);
                let capture_tys: Vec<Ty> = captures.iter().map(|c| c.ty).collect();
                let recv_cap = Expr {
                    kind: ExprKind::Capture(0),
                    ty: capture_tys[0],
                    span,
                };
                let arg_caps: Vec<Expr> = capture_tys[1..]
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture((i + 1) as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::DynCall {
                        object: Box::new(recv_cap),
                        slot,
                        args: arg_caps,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, captures))
            }
            ExprKind::ForeignCall { callee, args } => {
                let fdecl = self.items.foreign(callee);
                if self.in_unsafe > 0 && (!fdecl.trusted || fdecl.requires_trust) {
                    let fname = fdecl.name.clone();
                    self.error(
                        diag::FFI_UNSAFE,
                        span,
                        format!(
                            "calling foreign function `{fname}` inside a spawned task requires an explicit `trust {{ ... }}` block inside `go {{ ... }}`"
                        ),
                    );
                }
                let capture_tys: Vec<Ty> = args.iter().map(|a| a.ty).collect();
                let arg_caps: Vec<Expr> = capture_tys
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture(i as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::ForeignCall {
                        callee,
                        args: arg_caps,
                    },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, args))
            }
            ExprKind::Intrinsic { op, args } => {
                if self.in_unsafe > 0 && matches!(op, IntrinsicOp::ScopedCallback) {
                    self.error(
                        diag::FFI_UNSAFE,
                        span,
                        "calling `c_with_callback` inside a spawned task requires an explicit `trust { ... }` block inside `go { ... }`",
                    );
                }
                let capture_tys: Vec<Ty> = args.iter().map(|a| a.ty).collect();
                let arg_caps: Vec<Expr> = capture_tys
                    .iter()
                    .enumerate()
                    .map(|(i, &ty)| Expr {
                        kind: ExprKind::Capture(i as u32),
                        ty,
                        span,
                    })
                    .collect();
                let call_expr = Expr {
                    kind: ExprKind::Intrinsic { op, args: arg_caps },
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    capture_tys,
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, args))
            }
            ExprKind::TaskWait(inner) => {
                let cap_ty = inner.ty;
                let call_expr = Expr {
                    kind: ExprKind::TaskWait(Box::new(Expr {
                        kind: ExprKind::Capture(0),
                        ty: cap_ty,
                        span,
                    })),
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    vec![cap_ty],
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, vec![*inner]))
            }
            ExprKind::TaskCancel(inner) => {
                let cap_ty = inner.ty;
                let call_expr = Expr {
                    kind: ExprKind::TaskCancel(Box::new(Expr {
                        kind: ExprKind::Capture(0),
                        ty: cap_ty,
                        span,
                    })),
                    ty: res_ty,
                    span,
                };
                let cid = self.push_synthetic_async_closure(
                    vec![cap_ty],
                    res_ty,
                    Expr {
                        kind: ExprKind::Return(Some(Box::new(call_expr))),
                        ty: ret_never,
                        span,
                    },
                );
                Some((cid, vec![*inner]))
            }
            ExprKind::Lit(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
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
            | ExprKind::Select { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Logical { .. }
            | ExprKind::Convert { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::Closure { .. }
            | ExprKind::ClosureFnRef(_)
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
            | ExprKind::Break(_, _)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => None,
        }
    }

    fn push_synthetic_async_closure(
        &mut self,
        capture_tys: Vec<Ty>,
        result: Ty,
        body: Expr,
    ) -> ClosureRef {
        let id = ClosureRef(self.closures.len() as u32);
        self.closures.push(ThirClosure {
            kind: ClosureKind::FnOnce,
            capture_tys,
            locals: Vec::new(),
            params: Vec::new(),
            param_tys: Vec::new(),
            result,
            body,
        });
        id
    }

    /// Infers a `go { ... }` block as a zero-argument `FnOnce` closure that accepts
    /// both explicit `return` statements and a trailing block value expression.
    fn infer_async_closure_block(
        &mut self,
        block: &ast::Block,
        span: Span,
    ) -> (ClosureRef, Vec<Expr>, Ty) {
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

        let block_expr_ast = ast::Expr {
            kind: ast::ExprKind::Block {
                label: None,
                block: block.clone(),
            },
            span: block.span,
            semantic: Default::default(),
        };
        let usage = scan_closure_usage(&[], &block_expr_ast);
        self.capture_stack.push(CaptureEnv {
            outer,
            move_capture: false,
            usage,
            captures: Vec::new(),
        });

        let result_ty = self.types.fresh(VarKind::General);
        self.ret_ty = result_ty;

        let mut body_expr = self.fn_block(block, result_ty, false);
        if !self.types.is_never(body_expr.ty)
            || matches!(
                self.types.data(self.types.shallow(result_ty)),
                TyData::Var(_)
            )
        {
            let unit = self.types.unit();
            let _ = self.types.unify(result_ty, unit);
        }
        body_expr = self.pop_and_wrap_task_scope(body_expr);
        if let Some(frame) = self.scope_frames.pop()
            && let Some(aid) = frame.lazy_arena_local
        {
            body_expr = self.wrap_with_arena_init(aid, frame.addr, body_expr);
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

        let (cid, captures) =
            self.finalize_async_closure(closure_locals, result_ty, body_expr, span);
        (cid, captures, result_ty)
    }

    /// Infers a `select` candidate expression (or general `go` expression) as a
    /// zero-argument `FnOnce` closure with its own lexical scope and task scope.
    fn infer_async_closure_expr(
        &mut self,
        expr: &ast::Expr,
        span: Span,
        for_select_candidate: bool,
    ) -> (ClosureRef, Vec<Expr>, Ty) {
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
        self.in_select_candidate = for_select_candidate;

        let usage = scan_closure_usage(&[], expr);
        self.capture_stack.push(CaptureEnv {
            outer,
            move_capture: false,
            usage,
            captures: Vec::new(),
        });

        let result_ty = self.types.fresh(VarKind::General);
        self.ret_ty = result_ty;

        let val = self.infer_expected(expr, result_ty);
        let mut body_expr = if self.types.is_never(val.ty) {
            val
        } else {
            let val = self.coerce_value(val, result_ty, expr.span);
            let never = self.types.never();
            Expr {
                kind: ExprKind::Return(Some(Box::new(val))),
                ty: never,
                span: expr.span,
            }
        };
        body_expr = self.pop_and_wrap_task_scope(body_expr);
        if let Some(frame) = self.scope_frames.pop()
            && let Some(aid) = frame.lazy_arena_local
        {
            body_expr = self.wrap_with_arena_init(aid, frame.addr, body_expr);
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

        let (cid, captures) =
            self.finalize_async_closure(closure_locals, result_ty, body_expr, span);
        (cid, captures, result_ty)
    }

    fn finalize_async_closure(
        &mut self,
        closure_locals: Vec<LocalInfo>,
        result_ty: Ty,
        body_expr: Expr,
        span: Span,
    ) -> (ClosureRef, Vec<Expr>) {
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
        for (idx, _) in still_uninit {
            if let Some(cap) = env.captures.get_mut(idx as usize)
                && cap.by_value
                && ty_is_non_copy(self.items, self.types, cap.orig_ty)
            {
                cap.consumed = true;
            }
        }

        let mut capture_tys = Vec::with_capacity(env.captures.len());
        let mut capture_exprs = Vec::with_capacity(env.captures.len());
        for cap in &env.captures {
            capture_tys.push(cap.field_ty);
            let place = match cap.source {
                CaptureSource::Local(l) => Expr {
                    kind: ExprKind::Local(l),
                    ty: cap.orig_ty,
                    span,
                },
                CaptureSource::OuterCapture(ci) => {
                    let is_non_copy = ty_is_non_copy(self.items, self.types, cap.orig_ty);
                    let outer_env = self
                        .capture_stack
                        .last_mut()
                        .expect("OuterCapture requires enclosing closure");
                    let outer_cap = &mut outer_env.captures[ci as usize];
                    if cap.consumed || (cap.by_value && is_non_copy) {
                        outer_cap.consumed = true;
                    }
                    if cap.mutated || (!cap.by_value && cap.mutable) {
                        outer_cap.mutated = true;
                    }
                    let cap_expr = Expr {
                        kind: ExprKind::Capture(ci),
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
            let expr = if cap.by_value {
                if cap.reborrow_mut {
                    let inner = if let TyData::Ref { pointee, .. } =
                        self.types.data(self.types.shallow(cap.orig_ty))
                    {
                        *pointee
                    } else {
                        cap.orig_ty
                    };
                    Expr {
                        kind: ExprKind::Borrow {
                            mutable: true,
                            place: Box::new(Expr {
                                kind: ExprKind::Deref(Box::new(place)),
                                ty: inner,
                                span,
                            }),
                        },
                        ty: cap.field_ty,
                        span,
                    }
                } else {
                    place
                }
            } else {
                Expr {
                    kind: ExprKind::Borrow {
                        mutable: cap.mutable,
                        place: Box::new(place),
                    },
                    ty: cap.field_ty,
                    span,
                }
            };
            capture_exprs.push(expr);
        }

        let cid = ClosureRef(self.closures.len() as u32);
        self.closures.push(ThirClosure {
            kind: ClosureKind::FnOnce,
            capture_tys,
            locals: closure_locals,
            params: Vec::new(),
            param_tys: Vec::new(),
            result: result_ty,
            body: body_expr,
        });
        (cid, capture_exprs)
    }

    pub(super) fn infer_select(
        &mut self,
        arms: &[ast::SelectArm],
        expected: Option<Ty>,
        span: Span,
    ) -> Expr {
        if arms.is_empty() {
            self.error(
                diag::TYPE_MISMATCH,
                span,
                "`select` requires at least one arm (`zil_async.md §7`)",
            );
            return self.err_expr(span);
        }
        let out_ty = expected.unwrap_or_else(|| self.types.fresh(VarKind::General));
        let mut thir_arms = Vec::with_capacity(arms.len());
        let mut all_diverge = true;

        for arm in arms {
            let (closure, captures, cand_ty) =
                self.infer_async_closure_expr(&arm.candidate, arm.candidate.span, true);
            self.scopes.push(Vec::new());
            let pat = self.pattern(&arm.pattern, cand_ty, false);
            if !self.irrefutable(&pat) {
                self.error(
                    diag::PATTERN_REFUTABLE,
                    pat.span,
                    "`select` arm pattern must be irrefutable (`zil_async.md §7`)",
                );
            }
            let h = self.infer_expected(&arm.handler, out_ty);
            let handler = self.coerce_value(h, out_ty, arm.handler.span);
            self.scopes.pop();
            if !self.types.is_never(handler.ty) {
                all_diverge = false;
            }
            thir_arms.push(ThirSelectArm {
                closure,
                captures,
                cand_ty,
                pat,
                handler,
                span: arm.span,
            });
        }

        let ty = if all_diverge {
            self.types.never()
        } else {
            out_ty
        };
        Expr {
            kind: ExprKind::Select { arms: thir_arms },
            ty,
            span,
        }
    }

    /// Infers `task.try_reserve(f)`, `task_try_reserve(f)`, and `grp.try_reserve(f)`
    /// (`spec/async.md §4.5`).
    pub(super) fn infer_try_reserve(
        &mut self,
        group: Option<Expr>,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        let [fn_arg] = arguments else {
            self.error(
                diag::CALL_ARITY,
                span,
                "`try_reserve(f)` expects 1 argument (a function item)",
            );
            return self.err_expr(span);
        };
        let (fn_expr, explicit_type_args) =
            if let ast::ExprKind::TypeApply { callee, arguments } = &fn_arg.value.kind {
                (callee.as_ref(), Some(arguments.as_slice()))
            } else {
                (&fn_arg.value, None)
            };
        let Some(path) = Self::expr_path(fn_expr).filter(|p| !self.path_is_value(p)) else {
            self.error(
                diag::TYPE_MISMATCH,
                fn_arg.span,
                "`try_reserve(f)` requires a concrete function item (`spec/async.md §4.5`)",
            );
            return self.err_expr(span);
        };
        let Some(ItemRef::Fn(fn_ref)) = self.items.lookup_item(self.decl.module, &path) else {
            self.error(
                diag::NAME_UNRESOLVED,
                fn_arg.span,
                format!(
                    "`try_reserve` requires a concrete function item, could not resolve `{}`",
                    path.join(".")
                ),
            );
            return self.err_expr(span);
        };
        let f_decl = self.items.func(fn_ref);
        if f_decl.requires_trust {
            let fname = f_decl.name.clone();
            self.error(
                diag::TRUST_REQUIRED,
                fn_arg.span,
                format!(
                    "`task.try_reserve` cannot reserve `with trust` function `{fname}`; wrap it in a safe function containing an explicit `trust {{ ... }}` block"
                ),
            );
            return self.err_expr(span);
        }
        let generic_count = f_decl.generics.len();
        let mut type_args = Vec::with_capacity(generic_count);
        if let Some(explicit) = explicit_type_args {
            for g in explicit {
                match g {
                    ast::GenericArg::Type(t) => type_args.push(self.resolve_written(t)),
                    ast::GenericArg::Const(e) => type_args.push(self.resolve_const_generic_arg(e)),
                    ast::GenericArg::Scope(_) => {}
                    ast::GenericArg::AssociatedBinding(_) => {
                        self.unsupported("non-type generic arguments", fn_arg.span);
                        type_args.push(self.types.error());
                    }
                }
            }
            if type_args.len() != generic_count {
                self.error(
                    diag::TYPE_ARGUMENT,
                    fn_arg.span,
                    format!(
                        "function expects {} type argument(s), found {}",
                        generic_count,
                        type_args.len()
                    ),
                );
                return self.err_expr(span);
            }
        } else {
            for _ in 0..generic_count {
                type_args.push(self.types.fresh(VarKind::General));
            }
        }
        let raw_params: Vec<Ty> = f_decl.params.iter().map(|p| p.ty).collect();
        let raw_result = f_decl.result;
        let params: Vec<Ty> = raw_params
            .into_iter()
            .map(|p| self.types.subst(p, &type_args))
            .collect();
        let result = self.types.subst(raw_result, &type_args);
        if self
            .items
            .is_linear(result, &self.decl.generics, self.types)
        {
            self.error(
                diag::TYPE_ARGUMENT,
                span,
                "`Task<@s, T>` cannot carry a `Linear` result type (`spec/async.md §4.3`)",
            );
            return self.err_expr(span);
        }
        let scope_target = self.ensure_default_task_scope(span);
        let res_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::AsyncTaskReservation {
                region: None,
                target_fn: fn_ref,
                type_args,
                params,
                result,
            }));
        let opt_ty = self.types.intern(TyData::Adt {
            adt: AdtRef(0),
            args: vec![res_ty],
            regions: Vec::new(),
            scope_addrs: Vec::new(),
        });
        Expr {
            kind: ExprKind::TaskTryReserve {
                scope: scope_target,
                group: group.map(Box::new),
            },
            ty: opt_ty,
            span,
        }
    }

    /// Infers `start(args...)` consuming a one-shot `AsyncTaskReservation`
    /// (`spec/async.md §4.5.1, §4.5.4`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn infer_reservation_start(
        &mut self,
        callee_expr: Expr,
        region: Option<u32>,
        target_fn: FnRef,
        type_args: Vec<Ty>,
        params: Vec<Ty>,
        result: Ty,
        arguments: &[ast::Argument],
        span: Span,
    ) -> Expr {
        if self.items.func(target_fn).requires_trust {
            let fname = self.items.func(target_fn).name.clone();
            self.error(
                diag::TRUST_REQUIRED,
                span,
                format!(
                    "cannot start reserved task targeting `with trust` function `{fname}`; wrap it in a safe function containing an explicit `trust {{ ... }}` block"
                ),
            );
            return self.err_expr(span);
        }
        if arguments.len() != params.len() {
            self.error(
                diag::CALL_ARITY,
                span,
                format!(
                    "reserved task starter expects {} argument(s), found {}",
                    params.len(),
                    arguments.len()
                ),
            );
            return self.err_expr(span);
        }
        let mut checked_args = Vec::with_capacity(arguments.len());
        for (a, p) in arguments.iter().zip(&params) {
            let v = self.infer_expected(&a.value, *p);
            checked_args.push(self.coerce_arg(v, *p, a.span));
        }
        let synth_call = Expr {
            kind: ExprKind::Call {
                callee: target_fn,
                type_args,
                scope_addrs: Vec::new(),
                scope_args: Vec::new(),
                scope_alias_unknown: Vec::new(),
                task_scope_args: Vec::new(),
                args: checked_args,
            },
            ty: result,
            span,
        };
        let Some((closure_id, captures)) = self.lift_call_to_go_closure(synth_call, span) else {
            return self.err_expr(span);
        };
        let scope_target = self.ensure_default_task_scope(span);
        let task_ty = self
            .types
            .intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }));
        Expr {
            kind: ExprKind::TaskReserveStart {
                scope: scope_target,
                reservation: Box::new(callee_expr),
                closure: closure_id,
                captures,
            },
            ty: task_ty,
            span,
        }
    }
}
