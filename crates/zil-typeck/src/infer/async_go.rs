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
        match body {
            ast::GoBody::Block(b) => {
                let (closure_id, captures, res_ty) = self.infer_async_closure_block(b, span);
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
            ast::GoBody::Expr(expr) => match self.infer_go_expr(expr, span) {
                GoExprResult::Spawn {
                    closure: closure_id,
                    captures,
                    res_ty,
                } => {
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
                GoExprResult::Diverging {
                    captures,
                    div_idx,
                    res_ty,
                } => {
                    let task_ty = self.types.intern(TyData::Opaque(OpaqueKind::AsyncTask {
                        region,
                        result: res_ty,
                    }));
                    self.lower_diverging_task_launch(captures, div_idx, task_ty, span)
                }
            },
        }
    }
}

enum GoExprResult {
    Spawn {
        closure: ClosureRef,
        captures: Vec<Expr>,
        res_ty: Ty,
    },
    Diverging {
        captures: Vec<Expr>,
        div_idx: usize,
        res_ty: Ty,
    },
}

/// Saved parent-task inference context while evaluating the outer syntactic call of `go <call>`.
pub(super) struct GoParentSavedState {
    locals: Vec<LocalInfo>,
    scopes: Vec<Vec<(String, LocalId)>>,
    scope_frames: Vec<ScopeFrame>,
    named_block_scopes: Vec<ScopeFrame>,
    task_scope_frames: Vec<TaskScopeFrame>,
    local_ptr_scopes: HashMap<LocalId, LocalScopeProv>,
    explicit_scope_overrides: HashMap<LocalId, ResolvedScope>,
    override_target_scope: Option<ResolvedScope>,
    ret_ty: Ty,
    break_targets: Vec<BreakTarget>,
    defer_depth: u32,
    in_unsafe: u32,
    in_select_candidate: bool,
    in_isolated_expr_depth: u32,
    capture_stack: Vec<CaptureEnv>,
    hidden_pipe_locals: HashMap<String, LocalId>,
}

/// Active `go <call>` pre-desugar evaluation bridge (`spec/async.md §65`):
/// fixes the parent/child boundary at the syntactic call before any desugaring
/// (constructors, numeric casts, built-in methods like `Option.unwrap_or`/`map`/`.len()`,
/// traits, dyn, closures, fn pointers, and parenthesized calls).
pub(super) struct GoParentCallFrame {
    parent_exprs: HashSet<usize>,
    pub(super) parent_state: Option<GoParentSavedState>,
    captures: Vec<Expr>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GoCapUse {
    None,
    Borrow {
        mutable: bool,
        two_phase: bool,
        ref_ty: Ty,
        deref_count: usize,
    },
    ClosureCall {
        mutable: bool,
        deref_count: usize,
    },
    /// Read-only access behind `deref_count` derefs (e.g. `ExprKind::Len` for
    /// array/slice `.len()`, or tag-only `Match` for `.is_some()`/`.is_ok()`).
    SharedDeref {
        deref_count: usize,
    },
    ReborrowRef,
    Direct,
}

#[derive(Clone, Copy)]
enum HoistedGoCap {
    Borrow { ref_ty: Ty, deref_count: usize },
    ClosureCall { ref_ty: Ty, deref_count: usize },
    SharedDeref { ref_ty: Ty, deref_count: usize },
}

impl GoParentSavedState {
    pub(super) fn has_value_name(&self, name: &str) -> bool {
        self.hidden_pipe_locals.contains_key(name)
            || self
                .scopes
                .iter()
                .rev()
                .any(|s| s.iter().any(|(n, _)| n == name))
            || self
                .capture_stack
                .iter()
                .rev()
                .any(|env| env.outer.iter().any(|(n, ..)| n == name))
    }
}

impl<'c, 'a, 'e> FnCx<'c, 'a, 'e> {
    fn swap_go_task_state(&mut self, next: GoParentSavedState) -> GoParentSavedState {
        GoParentSavedState {
            locals: std::mem::replace(&mut self.locals, next.locals),
            scopes: std::mem::replace(&mut self.scopes, next.scopes),
            scope_frames: std::mem::replace(&mut self.scope_frames, next.scope_frames),
            named_block_scopes: std::mem::replace(
                &mut self.named_block_scopes,
                next.named_block_scopes,
            ),
            task_scope_frames: std::mem::replace(
                &mut self.task_scope_frames,
                next.task_scope_frames,
            ),
            local_ptr_scopes: std::mem::replace(&mut self.local_ptr_scopes, next.local_ptr_scopes),
            explicit_scope_overrides: std::mem::replace(
                &mut self.explicit_scope_overrides,
                next.explicit_scope_overrides,
            ),
            override_target_scope: std::mem::replace(
                &mut self.override_target_scope,
                next.override_target_scope,
            ),
            ret_ty: std::mem::replace(&mut self.ret_ty, next.ret_ty),
            break_targets: std::mem::replace(&mut self.break_targets, next.break_targets),
            defer_depth: std::mem::replace(&mut self.defer_depth, next.defer_depth),
            in_unsafe: std::mem::replace(&mut self.in_unsafe, next.in_unsafe),
            in_select_candidate: std::mem::replace(
                &mut self.in_select_candidate,
                next.in_select_candidate,
            ),
            in_isolated_expr_depth: std::mem::replace(
                &mut self.in_isolated_expr_depth,
                next.in_isolated_expr_depth,
            ),
            capture_stack: std::mem::replace(&mut self.capture_stack, next.capture_stack),
            hidden_pipe_locals: std::mem::replace(
                &mut self.hidden_pipe_locals,
                next.hidden_pipe_locals,
            ),
        }
    }

    /// If `e` is one of the pre-desugar parent-task expressions (receiver, value callee,
    /// or argument) of an enclosing `go <call>`, evaluates `e` inside the parent task
    /// context (preserving parent `ret_ty`, `in_unsafe`, `break_targets`, `?`/`!`, and
    /// borrows), appends it to the spawned closure's captures, and returns `Capture(idx)`.
    pub(super) fn maybe_eval_go_parent_expr(
        &mut self,
        e: &ast::Expr,
        expected: Option<Ty>,
    ) -> Option<Expr> {
        let key = e as *const ast::Expr as usize;
        let top = self.go_parent_frames.last_mut()?;
        if top.parent_state.is_none() || !top.parent_exprs.remove(&key) {
            return None;
        }
        let parent_state = top.parent_state.take()?;
        let child_state = self.swap_go_task_state(parent_state);
        let parent_val = match expected {
            Some(exp) => self.infer_expected(e, exp),
            None => self.infer(e),
        };
        let updated_parent_state = self.swap_go_task_state(child_state);
        let cap_ty = parent_val.ty;
        let top = self
            .go_parent_frames
            .last_mut()
            .expect("go_parent_frame balanced");
        top.parent_state = Some(updated_parent_state);
        let idx = top.captures.len() as u32;
        top.captures.push(parent_val);
        Some(Expr {
            kind: ExprKind::Capture(idx),
            ty: cap_ty,
            span: e.span,
        })
    }

    fn peel_ast_groups(mut e: &ast::Expr) -> &ast::Expr {
        while let ast::ExprKind::Group(inner) = &e.kind {
            e = inner.as_ref();
        }
        e
    }

    fn is_parent_value_name(&self, name: &str) -> bool {
        self.lookup_local(name).is_some()
            || self.hidden_pipe_locals.contains_key(name)
            || self
                .capture_stack
                .iter()
                .any(|env| env.outer.iter().any(|(n, _, _, _)| n == name))
    }

    fn is_parent_const_or_value_name(&self, name: &str) -> bool {
        if self.is_parent_value_name(name) || name == "None" {
            return true;
        }
        if self
            .decl
            .generics
            .iter()
            .any(|g| g.name == name && g.const_ty.is_some())
        {
            return true;
        }
        matches!(
            self.items
                .lookup_item(self.current_module, &[name.to_string()]),
            Some(ItemRef::Const(_))
        )
    }

    /// Returns `true` if `obj` is purely a static qualifier path (`Option`, `S`, `T`,
    /// `Vec.<u8>`, `std.io`, `task`, etc.) rather than a runtime value receiver.
    fn is_static_go_qualifier(&self, obj: &ast::Expr) -> bool {
        let mut cur = Self::peel_ast_groups(obj);
        if let ast::ExprKind::TypeApply { callee, .. } = &cur.kind {
            cur = Self::peel_ast_groups(callee);
        }
        let first = loop {
            match &cur.kind {
                ast::ExprKind::Name(n) => break n.as_str(),
                ast::ExprKind::Member {
                    object,
                    member: ast::MemberName::Name(_),
                } => {
                    cur = Self::peel_ast_groups(object);
                    if let ast::ExprKind::TypeApply { callee, .. } = &cur.kind {
                        cur = Self::peel_ast_groups(callee);
                    }
                }
                ast::ExprKind::Member { .. }
                | ast::ExprKind::Literal(_)
                | ast::ExprKind::ReceiverMember(_)
                | ast::ExprKind::Group(_)
                | ast::ExprKind::Ascribed { .. }
                | ast::ExprKind::Tuple(_)
                | ast::ExprKind::Array(_)
                | ast::ExprKind::ArrayRepeat { .. }
                | ast::ExprKind::Record { .. }
                | ast::ExprKind::Call { .. }
                | ast::ExprKind::TypeApply { .. }
                | ast::ExprKind::NumericCast { .. }
                | ast::ExprKind::Index { .. }
                | ast::ExprKind::Slice { .. }
                | ast::ExprKind::OptionalChain { .. }
                | ast::ExprKind::Borrow { .. }
                | ast::ExprKind::Deref { .. }
                | ast::ExprKind::Place { .. }
                | ast::ExprKind::AddrOf { .. }
                | ast::ExprKind::Propagate { .. }
                | ast::ExprKind::Coalesce { .. }
                | ast::ExprKind::Xor { .. }
                | ast::ExprKind::Not { .. }
                | ast::ExprKind::Neg { .. }
                | ast::ExprKind::Binary { .. }
                | ast::ExprKind::Pipeline { .. }
                | ast::ExprKind::Block { .. }
                | ast::ExprKind::Unsafe(_)
                | ast::ExprKind::SyncBlock { .. }
                | ast::ExprKind::SerialBlock { .. }
                | ast::ExprKind::Merge { .. }
                | ast::ExprKind::If { .. }
                | ast::ExprKind::Match { .. }
                | ast::ExprKind::Loop { .. }
                | ast::ExprKind::While { .. }
                | ast::ExprKind::For { .. }
                | ast::ExprKind::Return(_)
                | ast::ExprKind::Break { .. }
                | ast::ExprKind::Continue(_)
                | ast::ExprKind::Closure { .. }
                | ast::ExprKind::Go { .. }
                | ast::ExprKind::Select { .. }
                | ast::ExprKind::MetaEval(_)
                | ast::ExprKind::MetaSplice(_)
                | ast::ExprKind::MetaBlock { .. }
                | ast::ExprKind::Quote { .. }
                | ast::ExprKind::SyntaxExt { .. } => return false,
            }
        };
        !self.is_parent_const_or_value_name(first)
    }

    fn pat_has_mut_ref_binding(pat: &Pat) -> bool {
        match &pat.kind {
            PatKind::RefBinding { mutable: true, .. } => true,
            PatKind::Deref(inner)
            | PatKind::ErrorArm { inner, .. }
            | PatKind::UnionArm { inner, .. } => Self::pat_has_mut_ref_binding(inner),
            PatKind::Tuple(items) | PatKind::Adt { fields: items, .. } => {
                items.iter().any(Self::pat_has_mut_ref_binding)
            }
            PatKind::Wild
            | PatKind::Binding(_)
            | PatKind::RefBinding { mutable: false, .. }
            | PatKind::Lit(_) => false,
        }
    }

    fn collect_go_cap_uses_mut_place(mut e: &Expr, uses: &mut [GoCapUse]) {
        loop {
            if let ExprKind::Capture(idx) = e.kind {
                if let Some(slot) = uses.get_mut(idx as usize) {
                    *slot = GoCapUse::Direct;
                }
                return;
            }
            if let ExprKind::Deref(inner)
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. } = &e.kind
            {
                e = inner;
                continue;
            }
            if let ExprKind::Index { base, index } = &e.kind {
                Self::collect_go_cap_uses_expr(index, uses);
                e = base;
                continue;
            }
            Self::collect_go_cap_uses_expr(e, uses);
            return;
        }
    }

    fn collect_go_cap_uses_expr(e: &Expr, uses: &mut [GoCapUse]) {
        fn mark(slot: &mut GoCapUse, next: GoCapUse) {
            *slot = match (*slot, next) {
                (GoCapUse::None, n) => n,
                (a, b) if a == b => a,
                _ => GoCapUse::Direct,
            };
        }
        match &e.kind {
            ExprKind::Capture(idx) => {
                if let Some(slot) = uses.get_mut(*idx as usize) {
                    mark(slot, GoCapUse::Direct);
                }
            }
            ExprKind::Borrow {
                mutable,
                place,
                two_phase,
            } => {
                let mut cur = place.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(inner) = &cur.kind {
                    deref_count += 1;
                    cur = inner.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(
                        slot,
                        GoCapUse::Borrow {
                            mutable: *mutable,
                            two_phase: *two_phase,
                            ref_ty: e.ty,
                            deref_count,
                        },
                    );
                } else if *mutable {
                    Self::collect_go_cap_uses_mut_place(place, uses);
                } else {
                    Self::collect_go_cap_uses_expr(place, uses);
                }
            }
            ExprKind::ClosureCall {
                closure,
                mode,
                args,
            } => {
                let mut cur = closure.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(inner) = &cur.kind {
                    deref_count += 1;
                    cur = inner.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && matches!(
                        mode,
                        zil_ir::body::ClosureCallMode::Shared | zil_ir::body::ClosureCallMode::Mut
                    )
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(
                        slot,
                        GoCapUse::ClosureCall {
                            mutable: *mode == zil_ir::body::ClosureCallMode::Mut,
                            deref_count,
                        },
                    );
                } else if *mode == zil_ir::body::ClosureCallMode::Mut {
                    Self::collect_go_cap_uses_mut_place(closure, uses);
                } else {
                    Self::collect_go_cap_uses_expr(closure, uses);
                }
                for a in args {
                    Self::collect_go_cap_uses_expr(a, uses);
                }
            }
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    Self::collect_go_cap_uses_expr(a, uses);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                Self::collect_go_cap_uses_expr(reservation, uses);
                for a in captures {
                    Self::collect_go_cap_uses_expr(a, uses);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                Self::collect_go_cap_uses_expr(callee, uses);
                for a in args {
                    Self::collect_go_cap_uses_expr(a, uses);
                }
            }
            ExprKind::DynCall { object, args, .. } => {
                if let ExprKind::Capture(idx) = object.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::ReborrowRef);
                } else {
                    Self::collect_go_cap_uses_expr(object, uses);
                }
                for a in args {
                    Self::collect_go_cap_uses_expr(a, uses);
                }
            }
            ExprKind::PoolPut { pool, value } => {
                if let ExprKind::Capture(idx) = pool.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::ReborrowRef);
                } else {
                    Self::collect_go_cap_uses_expr(pool, uses);
                }
                Self::collect_go_cap_uses_expr(value, uses);
            }
            ExprKind::PoolGet { pool, key, mutable } => {
                if *mutable
                    && let ExprKind::Capture(idx) = pool.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::ReborrowRef);
                } else {
                    Self::collect_go_cap_uses_expr(pool, uses);
                }
                Self::collect_go_cap_uses_expr(key, uses);
            }
            ExprKind::PoolRemove { pool, key } => {
                if let ExprKind::Capture(idx) = pool.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::ReborrowRef);
                } else {
                    Self::collect_go_cap_uses_expr(pool, uses);
                }
                Self::collect_go_cap_uses_expr(key, uses);
            }
            ExprKind::Len(inner) => {
                let mut cur = inner.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(sub) = &cur.kind {
                    deref_count += 1;
                    cur = sub.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::SharedDeref { deref_count });
                } else {
                    Self::collect_go_cap_uses_expr(inner, uses);
                }
            }
            ExprKind::Deref(inner) => {
                let mut cur = inner.as_ref();
                let mut deref_count = 1usize;
                while let ExprKind::Deref(sub) = &cur.kind {
                    deref_count += 1;
                    cur = sub.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(slot) = uses.get_mut(idx as usize)
                {
                    mark(slot, GoCapUse::SharedDeref { deref_count });
                } else {
                    Self::collect_go_cap_uses_expr(inner, uses);
                }
            }
            ExprKind::AddrOf { place, write } => {
                if *write {
                    Self::collect_go_cap_uses_mut_place(place, uses);
                } else {
                    Self::collect_go_cap_uses_expr(place, uses);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    Self::collect_go_cap_uses_stmt(s, uses);
                }
            }
            ExprKind::LabeledBlock(inner)
            | ExprKind::Loop(inner)
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. }
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::PoolLen { pool: inner }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner }
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::Try(inner)
            | ExprKind::CtEval(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner) => {
                Self::collect_go_cap_uses_expr(inner, uses);
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                Self::collect_go_cap_uses_mut_place(place, uses);
                Self::collect_go_cap_uses_expr(value, uses);
            }
            ExprKind::Swap { left, right } => {
                Self::collect_go_cap_uses_mut_place(left, uses);
                Self::collect_go_cap_uses_mut_place(right, uses);
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::While { cond: a, body: b } => {
                Self::collect_go_cap_uses_expr(a, uses);
                Self::collect_go_cap_uses_expr(b, uses);
            }
            ExprKind::SliceBorrow {
                place,
                start,
                end,
                mutable,
                inclusive: _,
            } => {
                if *mutable {
                    Self::collect_go_cap_uses_mut_place(place, uses);
                } else {
                    Self::collect_go_cap_uses_expr(place, uses);
                }
                if let Some(s) = start {
                    Self::collect_go_cap_uses_expr(s, uses);
                }
                if let Some(en) = end {
                    Self::collect_go_cap_uses_expr(en, uses);
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                Self::collect_go_cap_uses_expr(cond, uses);
                Self::collect_go_cap_uses_expr(then, uses);
                if let Some(o) = otherwise {
                    Self::collect_go_cap_uses_expr(o, uses);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                if arms
                    .iter()
                    .any(|arm| Self::pat_has_mut_ref_binding(&arm.pattern))
                {
                    Self::collect_go_cap_uses_mut_place(scrutinee, uses);
                } else {
                    Self::collect_go_cap_uses_expr(scrutinee, uses);
                }
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        Self::collect_go_cap_uses_expr(g, uses);
                    }
                    Self::collect_go_cap_uses_expr(&arm.body, uses);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        Self::collect_go_cap_uses_expr(c, uses);
                    }
                    Self::collect_go_cap_uses_expr(&arm.handler, uses);
                }
            }
            ExprKind::Return(opt) | ExprKind::Break(_, opt) => {
                if let Some(v) = opt {
                    Self::collect_go_cap_uses_expr(v, uses);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }

    fn collect_go_cap_uses_stmt(s: &Stmt, uses: &mut [GoCapUse]) {
        match s {
            Stmt::Let { init, .. } | Stmt::Expr(init) => {
                Self::collect_go_cap_uses_expr(init, uses);
            }
            Stmt::Defer(body) => Self::collect_go_cap_uses_expr(body, uses),
        }
    }

    fn rewrite_hoisted_go_caps_expr(e: &mut Expr, hoisted: &[Option<HoistedGoCap>]) {
        match &mut e.kind {
            ExprKind::Borrow { place, .. } => {
                let mut cur = place.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(inner) = &cur.kind {
                    deref_count += 1;
                    cur = inner.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(Some(HoistedGoCap::Borrow {
                        ref_ty,
                        deref_count: expected,
                    })) = hoisted.get(idx as usize)
                    && deref_count == *expected
                {
                    e.kind = ExprKind::Capture(idx);
                    e.ty = *ref_ty;
                    return;
                }
                Self::rewrite_hoisted_go_caps_expr(place, hoisted);
            }
            ExprKind::ClosureCall { closure, args, .. } => {
                let mut cur = closure.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(inner) = &cur.kind {
                    deref_count += 1;
                    cur = inner.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(Some(HoistedGoCap::ClosureCall {
                        ref_ty,
                        deref_count: expected,
                    })) = hoisted.get(idx as usize)
                    && deref_count == *expected
                {
                    let cspan = closure.span;
                    **closure = Expr {
                        kind: ExprKind::Capture(idx),
                        ty: *ref_ty,
                        span: cspan,
                    };
                } else {
                    Self::rewrite_hoisted_go_caps_expr(closure, hoisted);
                }
                for a in args {
                    Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                }
            }
            ExprKind::Call { args, .. }
            | ExprKind::ForeignCall { args, .. }
            | ExprKind::Intrinsic { args, .. }
            | ExprKind::TraitCall { args, .. }
            | ExprKind::Adt { fields: args, .. }
            | ExprKind::Tuple(args)
            | ExprKind::Array(args)
            | ExprKind::Closure { captures: args, .. }
            | ExprKind::Go { captures: args, .. } => {
                for a in args {
                    Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                }
            }
            ExprKind::TaskReserveStart {
                reservation,
                captures,
                ..
            } => {
                Self::rewrite_hoisted_go_caps_expr(reservation, hoisted);
                for a in captures {
                    Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                }
            }
            ExprKind::IndirectCall { callee, args } => {
                Self::rewrite_hoisted_go_caps_expr(callee, hoisted);
                for a in args {
                    Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                }
            }
            ExprKind::DynCall { object, args, .. } => {
                Self::rewrite_hoisted_go_caps_expr(object, hoisted);
                for a in args {
                    Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    Self::rewrite_hoisted_go_caps_stmt(s, hoisted);
                }
            }
            ExprKind::Len(inner) => {
                let mut cur = inner.as_ref();
                let mut deref_count = 0usize;
                while let ExprKind::Deref(sub) = &cur.kind {
                    deref_count += 1;
                    cur = sub.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(Some(HoistedGoCap::SharedDeref {
                        ref_ty,
                        deref_count: expected,
                    })) = hoisted.get(idx as usize)
                    && deref_count == *expected
                {
                    let inner_ty = inner.ty;
                    let inner_span = inner.span;
                    **inner = Expr {
                        kind: ExprKind::Deref(Box::new(Expr {
                            kind: ExprKind::Capture(idx),
                            ty: *ref_ty,
                            span: inner_span,
                        })),
                        ty: inner_ty,
                        span: inner_span,
                    };
                    return;
                }
                Self::rewrite_hoisted_go_caps_expr(inner, hoisted);
            }
            ExprKind::Deref(inner) => {
                let mut cur = inner.as_ref();
                let mut deref_count = 1usize;
                while let ExprKind::Deref(sub) = &cur.kind {
                    deref_count += 1;
                    cur = sub.as_ref();
                }
                if let ExprKind::Capture(idx) = cur.kind
                    && let Some(Some(HoistedGoCap::SharedDeref {
                        ref_ty,
                        deref_count: expected,
                    })) = hoisted.get(idx as usize)
                    && deref_count == *expected
                {
                    let inner_span = inner.span;
                    **inner = Expr {
                        kind: ExprKind::Capture(idx),
                        ty: *ref_ty,
                        span: inner_span,
                    };
                    return;
                }
                Self::rewrite_hoisted_go_caps_expr(inner, hoisted);
            }
            ExprKind::LabeledBlock(inner)
            | ExprKind::Loop(inner)
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::ScopeMerge { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. }
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::Field { base: inner, .. }
            | ExprKind::TupleField { base: inner, .. }
            | ExprKind::ScopeDeref { ptr: inner, .. }
            | ExprKind::ScopePlace { value: inner, .. }
            | ExprKind::ScopeTryPlace { value: inner, .. }
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::PoolLen { pool: inner }
            | ExprKind::CellNew { value: inner }
            | ExprKind::CellGet { cell: inner }
            | ExprKind::AddrOf { place: inner, .. }
            | ExprKind::PtrCast { operand: inner }
            | ExprKind::Unary { operand: inner, .. }
            | ExprKind::Convert { operand: inner }
            | ExprKind::ErrorInject { value: inner, .. }
            | ExprKind::UnionInject { value: inner }
            | ExprKind::Try(inner)
            | ExprKind::CtEval(inner)
            | ExprKind::ArrayRepeat(inner)
            | ExprKind::TaskWait(inner)
            | ExprKind::TaskCancel(inner) => {
                Self::rewrite_hoisted_go_caps_expr(inner, hoisted);
            }
            ExprKind::Index { base: a, index: b }
            | ExprKind::PoolPut { pool: a, value: b }
            | ExprKind::PoolGet {
                pool: a, key: b, ..
            }
            | ExprKind::PoolRemove { pool: a, key: b }
            | ExprKind::CellSet { cell: a, value: b }
            | ExprKind::CellReplace { cell: a, value: b }
            | ExprKind::PtrAdd { ptr: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Logical { lhs: a, rhs: b, .. }
            | ExprKind::While { cond: a, body: b }
            | ExprKind::Assign {
                place: a, value: b, ..
            }
            | ExprKind::Swap { left: a, right: b }
            | ExprKind::Replace { place: a, value: b } => {
                Self::rewrite_hoisted_go_caps_expr(a, hoisted);
                Self::rewrite_hoisted_go_caps_expr(b, hoisted);
            }
            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                Self::rewrite_hoisted_go_caps_expr(place, hoisted);
                if let Some(s) = start {
                    Self::rewrite_hoisted_go_caps_expr(s, hoisted);
                }
                if let Some(en) = end {
                    Self::rewrite_hoisted_go_caps_expr(en, hoisted);
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                Self::rewrite_hoisted_go_caps_expr(cond, hoisted);
                Self::rewrite_hoisted_go_caps_expr(then, hoisted);
                if let Some(o) = otherwise {
                    Self::rewrite_hoisted_go_caps_expr(o, hoisted);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                Self::rewrite_hoisted_go_caps_expr(scrutinee, hoisted);
                for arm in arms {
                    if let Some(g) = &mut arm.guard {
                        Self::rewrite_hoisted_go_caps_expr(g, hoisted);
                    }
                    Self::rewrite_hoisted_go_caps_expr(&mut arm.body, hoisted);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &mut arm.captures {
                        Self::rewrite_hoisted_go_caps_expr(c, hoisted);
                    }
                    Self::rewrite_hoisted_go_caps_expr(&mut arm.handler, hoisted);
                }
            }
            ExprKind::Return(opt) | ExprKind::Break(_, opt) => {
                if let Some(v) = opt {
                    Self::rewrite_hoisted_go_caps_expr(v, hoisted);
                }
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}
        }
    }

    fn rewrite_hoisted_go_caps_stmt(s: &mut Stmt, hoisted: &[Option<HoistedGoCap>]) {
        match s {
            Stmt::Let { init, .. } | Stmt::Expr(init) => {
                Self::rewrite_hoisted_go_caps_expr(init, hoisted);
            }
            Stmt::Defer(body) => Self::rewrite_hoisted_go_caps_expr(body, hoisted),
        }
    }

    /// Lowers a `go <call>` or reserved task `.start(...)` whose parent-evaluated
    /// operand at `div_idx` diverges (`Never`), preserving earlier operand evaluation
    /// and LIFO cleanup without constructing a child task taking a `Never` capture.
    fn lower_diverging_task_launch(
        &mut self,
        captures: Vec<Expr>,
        div_idx: usize,
        task_ty: Ty,
        span: Span,
    ) -> Expr {
        let mut stmts = Vec::with_capacity(div_idx + 2);
        let mut iter = captures.into_iter();
        for idx in 0..div_idx {
            if let Some(cap) = iter.next() {
                let tmp_id = LocalId(self.locals.len() as u32);
                let cty = cap.ty;
                let cspan = cap.span;
                self.locals.push(LocalInfo {
                    name: format!("__go_div_cap_{idx}"),
                    ty: cty,
                    mutable: false,
                    span: cspan,
                });
                stmts.push(Stmt::Let {
                    pattern: Pat {
                        kind: PatKind::Binding(tmp_id),
                        ty: cty,
                        span: cspan,
                    },
                    init: cap,
                });
            }
        }
        if let Some(div_cap) = iter.next() {
            stmts.push(Stmt::Expr(div_cap));
        }
        stmts.push(Stmt::Expr(Expr {
            kind: ExprKind::Trap,
            ty: task_ty,
            span,
        }));
        Expr {
            kind: ExprKind::Block(stmts),
            ty: task_ty,
            span,
        }
    }

    /// Evaluates `go f(a, b)` callee/receiver and arguments in the parent task (`spec/async.md §65`)
    /// by fixing the parent/child boundary on the syntactic call BEFORE any desugaring
    /// (including parenthesized calls, constructors, numeric casts, and built-in methods).
    fn infer_go_expr(&mut self, expr: &ast::Expr, span: Span) -> GoExprResult {
        let unwrapped = Self::peel_ast_groups(expr);
        let ast::ExprKind::Call {
            callee, arguments, ..
        } = &unwrapped.kind
        else {
            let (closure, captures, res_ty) = self.infer_async_closure_expr(expr, span, false);
            return GoExprResult::Spawn {
                closure,
                captures,
                res_ty,
            };
        };

        // Handle implicit method receiver `.m(...)` inside `impl` by desugaring to `self.m(...)`
        // so `self` is captured cleanly from the parent task.
        let synthetic_call: Option<ast::Expr> = {
            let mut c = Self::peel_ast_groups(callee);
            let mut type_args: Option<Vec<ast::GenericArg>> = None;
            if let ast::ExprKind::TypeApply {
                callee: inner,
                arguments: targs,
            } = &c.kind
            {
                type_args = Some(targs.clone());
                c = Self::peel_ast_groups(inner);
            }
            if let ast::ExprKind::ReceiverMember(mname) = &c.kind
                && self.is_parent_value_name("self")
            {
                let self_expr = ast::Expr {
                    kind: ast::ExprKind::Name("self".to_string()),
                    span: c.span,
                    semantic: Default::default(),
                };
                let mem_expr = ast::Expr {
                    kind: ast::ExprKind::Member {
                        object: Box::new(self_expr),
                        member: ast::MemberName::Name(mname.clone()),
                    },
                    span: c.span,
                    semantic: Default::default(),
                };
                let new_callee = match type_args {
                    Some(targs) => ast::Expr {
                        kind: ast::ExprKind::TypeApply {
                            callee: Box::new(mem_expr),
                            arguments: targs,
                        },
                        span: callee.span,
                        semantic: Default::default(),
                    },
                    None => mem_expr,
                };
                Some(ast::Expr {
                    kind: ast::ExprKind::Call {
                        callee: Box::new(new_callee),
                        arguments: arguments.clone(),
                    },
                    span: unwrapped.span,
                    semantic: unwrapped.semantic,
                })
            } else {
                None
            }
        };
        let call_ast = synthetic_call.as_ref().unwrap_or(unwrapped);
        let ast::ExprKind::Call {
            callee, arguments, ..
        } = &call_ast.kind
        else {
            unreachable!();
        };

        let is_wait_call = matches!(
            &Self::peel_ast_groups(callee).kind,
            ast::ExprKind::Member {
                member: ast::MemberName::Name(m),
                ..
            } if m == "wait"
        );

        // Identify all syntactic parent-evaluated subexpressions BEFORE switching to child context.
        let mut parent_exprs = HashSet::new();
        for a in arguments {
            parent_exprs.insert(&a.value as *const ast::Expr as usize);
            parent_exprs.insert(Self::peel_ast_groups(&a.value) as *const ast::Expr as usize);
        }
        let callee_no_group = Self::peel_ast_groups(callee);
        let callee_head =
            if let ast::ExprKind::TypeApply { callee: inner, .. } = &callee_no_group.kind {
                Self::peel_ast_groups(inner)
            } else {
                callee_no_group
            };
        match &callee_head.kind {
            ast::ExprKind::Name(n) => {
                if self.is_parent_const_or_value_name(n) {
                    parent_exprs.insert(callee.as_ref() as *const ast::Expr as usize);
                    parent_exprs.insert(callee_no_group as *const ast::Expr as usize);
                    parent_exprs.insert(callee_head as *const ast::Expr as usize);
                }
            }
            ast::ExprKind::Member { object, .. } => {
                if !self.is_static_go_qualifier(object) {
                    if matches!(callee.kind, ast::ExprKind::Group(_)) {
                        parent_exprs.insert(callee.as_ref() as *const ast::Expr as usize);
                        parent_exprs.insert(callee_no_group as *const ast::Expr as usize);
                        parent_exprs.insert(callee_head as *const ast::Expr as usize);
                    } else {
                        parent_exprs.insert(object.as_ref() as *const ast::Expr as usize);
                        parent_exprs
                            .insert(Self::peel_ast_groups(object) as *const ast::Expr as usize);
                    }
                }
            }
            ast::ExprKind::Literal(_)
            | ast::ExprKind::ReceiverMember(_)
            | ast::ExprKind::Group(_)
            | ast::ExprKind::Ascribed { .. }
            | ast::ExprKind::Tuple(_)
            | ast::ExprKind::Array(_)
            | ast::ExprKind::ArrayRepeat { .. }
            | ast::ExprKind::Record { .. }
            | ast::ExprKind::Call { .. }
            | ast::ExprKind::TypeApply { .. }
            | ast::ExprKind::NumericCast { .. }
            | ast::ExprKind::Index { .. }
            | ast::ExprKind::Slice { .. }
            | ast::ExprKind::OptionalChain { .. }
            | ast::ExprKind::Borrow { .. }
            | ast::ExprKind::Deref { .. }
            | ast::ExprKind::Place { .. }
            | ast::ExprKind::AddrOf { .. }
            | ast::ExprKind::Propagate { .. }
            | ast::ExprKind::Coalesce { .. }
            | ast::ExprKind::Xor { .. }
            | ast::ExprKind::Not { .. }
            | ast::ExprKind::Neg { .. }
            | ast::ExprKind::Binary { .. }
            | ast::ExprKind::Pipeline { .. }
            | ast::ExprKind::Block { .. }
            | ast::ExprKind::Unsafe(_)
            | ast::ExprKind::SyncBlock { .. }
            | ast::ExprKind::SerialBlock { .. }
            | ast::ExprKind::Merge { .. }
            | ast::ExprKind::If { .. }
            | ast::ExprKind::Match { .. }
            | ast::ExprKind::Loop { .. }
            | ast::ExprKind::While { .. }
            | ast::ExprKind::For { .. }
            | ast::ExprKind::Return(_)
            | ast::ExprKind::Break { .. }
            | ast::ExprKind::Continue(_)
            | ast::ExprKind::Closure { .. }
            | ast::ExprKind::Go { .. }
            | ast::ExprKind::Select { .. }
            | ast::ExprKind::MetaEval(_)
            | ast::ExprKind::MetaSplice(_)
            | ast::ExprKind::MetaBlock { .. }
            | ast::ExprKind::Quote { .. }
            | ast::ExprKind::SyntaxExt { .. } => {
                parent_exprs.insert(callee.as_ref() as *const ast::Expr as usize);
                parent_exprs.insert(callee_no_group as *const ast::Expr as usize);
                parent_exprs.insert(callee_head as *const ast::Expr as usize);
            }
        }

        // Switch into an isolated child-task inference context (`in_unsafe = 0`, fresh scopes,
        // fresh locals, fresh `ret_ty`) so the spawned call itself never inherits parent `trust`,
        // `return`, `break`, or parent scope arenas, while parent_exprs bridge back to the parent.
        let child_ret_ty = self.types.fresh(VarKind::General);
        let child_init = GoParentSavedState {
            locals: Vec::new(),
            scopes: vec![Vec::new()],
            scope_frames: vec![ScopeFrame {
                label: None,
                target: None,
                lazy_arena_local: None,
                region: None,
                addr: ScopeAddrSpec::NATIVE,
                is_loop_iter: false,
                is_closure_scope: true,
            }],
            named_block_scopes: Vec::new(),
            task_scope_frames: vec![TaskScopeFrame {
                label: None,
                lazy_scope_local: None,
                is_boundary: true,
                is_default_target: true,
            }],
            local_ptr_scopes: HashMap::new(),
            explicit_scope_overrides: HashMap::new(),
            override_target_scope: None,
            ret_ty: child_ret_ty,
            break_targets: Vec::new(),
            defer_depth: 0,
            in_unsafe: 0,
            in_select_candidate: false,
            in_isolated_expr_depth: 0,
            capture_stack: Vec::new(),
            hidden_pipe_locals: HashMap::new(),
        };
        let parent_state = self.swap_go_task_state(child_init);
        self.go_parent_frames.push(GoParentCallFrame {
            parent_exprs,
            parent_state: Some(parent_state),
            captures: Vec::new(),
        });

        let diag_start = self.diags.len();
        let mut body_expr = self.infer(call_ast);
        if is_wait_call {
            for d in &mut self.diags[diag_start..] {
                if d.code == diag::UNKNOWN_FIELD || d.code == "E-UNSUPPORTED" {
                    d.notes.push(
                        "prefix `go` covers the entire following expression (`go (f().wait())`); write `(go f()).wait()` to spawn `f()` and wait on the task handle".to_string(),
                    );
                }
            }
        }

        let res_ty = body_expr.ty;
        body_expr = self.pop_and_wrap_task_scope(body_expr);
        if let Some(frame) = self.scope_frames.pop()
            && let Some(aid) = frame.lazy_arena_local
        {
            body_expr = self.wrap_with_arena_init(aid, frame.addr, body_expr);
        }

        let frame = self
            .go_parent_frames
            .pop()
            .expect("go_parent_frame balanced");
        let saved_parent = frame.parent_state.expect("go parent state restored");
        let child_state = self.swap_go_task_state(saved_parent);
        let child_locals = child_state.locals;
        let mut captures = frame.captures;

        // Hoist receiver/closure/argument borrows and reborrows (`s.run(...)`, `bump(p)`, `cb(...)`)
        // from `Capture(i)` out into the parent capture expression when `captures[i]` is a real place,
        // so `go s.run(x)` borrows `s` and `go bump(p)` reborrows `p.*~` instead of moving `p`.
        let mut uses = vec![GoCapUse::None; captures.len()];
        Self::collect_go_cap_uses_expr(&body_expr, &mut uses);
        let mut hoisted: Vec<Option<HoistedGoCap>> = vec![None; captures.len()];
        let mut any_hoisted = false;
        for (i, use_kind) in uses.iter().enumerate() {
            if !is_place(&captures[i].kind) {
                continue;
            }
            match *use_kind {
                GoCapUse::Borrow {
                    mutable,
                    two_phase,
                    ref_ty,
                    deref_count,
                } => {
                    let mut pointees = Vec::with_capacity(deref_count);
                    let mut cur_ty = captures[i].ty;
                    for _ in 0..deref_count {
                        let norm = self.normalize(cur_ty);
                        if let TyData::Ref { pointee, .. } = *self.types.data(norm) {
                            pointees.push(pointee);
                            cur_ty = pointee;
                        } else {
                            break;
                        }
                    }
                    if pointees.len() != deref_count {
                        continue;
                    }
                    let cspan = captures[i].span;
                    let old = std::mem::replace(
                        &mut captures[i],
                        Expr {
                            kind: ExprKind::Trap,
                            ty: ref_ty,
                            span: cspan,
                        },
                    );
                    let mut place = old;
                    for pt in pointees {
                        place = Expr {
                            kind: ExprKind::Deref(Box::new(place)),
                            ty: pt,
                            span: cspan,
                        };
                    }
                    if mutable {
                        self.check_mutable_place(&place, "mutated");
                    }
                    captures[i] = Expr {
                        kind: ExprKind::Borrow {
                            mutable,
                            place: Box::new(place),
                            two_phase,
                        },
                        ty: ref_ty,
                        span: cspan,
                    };
                    hoisted[i] = Some(HoistedGoCap::Borrow {
                        ref_ty,
                        deref_count,
                    });
                    any_hoisted = true;
                }
                GoCapUse::ClosureCall {
                    mutable,
                    deref_count,
                } => {
                    let mut pointees = Vec::new();
                    let mut cur_ty = captures[i].ty;
                    let mut all_mut = true;
                    loop {
                        let norm = self.normalize(cur_ty);
                        if let TyData::Ref {
                            mutable: r_mut,
                            pointee,
                            ..
                        } = *self.types.data(norm)
                        {
                            all_mut &= r_mut;
                            pointees.push(pointee);
                            cur_ty = pointee;
                        } else {
                            break;
                        }
                    }
                    if !pointees.is_empty() && !all_mut {
                        // Already a `Copy` shared reference (`c^`); no hoist needed.
                        continue;
                    }
                    let cspan = captures[i].span;
                    let ref_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable,
                        pointee: cur_ty,
                    });
                    let old = std::mem::replace(
                        &mut captures[i],
                        Expr {
                            kind: ExprKind::Trap,
                            ty: ref_ty,
                            span: cspan,
                        },
                    );
                    let mut place = old;
                    for pt in pointees {
                        place = Expr {
                            kind: ExprKind::Deref(Box::new(place)),
                            ty: pt,
                            span: cspan,
                        };
                    }
                    if mutable {
                        self.check_mutable_place(&place, "mutated");
                    }
                    captures[i] = Expr {
                        kind: ExprKind::Borrow {
                            mutable,
                            place: Box::new(place),
                            two_phase: mutable,
                        },
                        ty: ref_ty,
                        span: cspan,
                    };
                    hoisted[i] = Some(HoistedGoCap::ClosureCall {
                        ref_ty,
                        deref_count,
                    });
                    any_hoisted = true;
                }
                GoCapUse::SharedDeref { deref_count } => {
                    let mut pointees = Vec::with_capacity(deref_count);
                    let mut cur_ty = captures[i].ty;
                    let first_norm = self.normalize(cur_ty);
                    let first_is_mut = matches!(
                        *self.types.data(first_norm),
                        TyData::Ref { mutable: true, .. }
                    );
                    for _ in 0..deref_count {
                        let norm = self.normalize(cur_ty);
                        if let TyData::Ref { pointee, .. } = *self.types.data(norm) {
                            pointees.push(pointee);
                            cur_ty = pointee;
                        } else {
                            break;
                        }
                    }
                    if pointees.len() != deref_count {
                        continue;
                    }
                    if deref_count > 0 && !first_is_mut {
                        // Already a `Copy` shared reference (`p^`); no hoist needed.
                        continue;
                    }
                    if deref_count == 0
                        && (!is_place(&captures[i].kind)
                            || self
                                .items
                                .is_copy_in_env(cur_ty, &self.decl.generics, self.types))
                    {
                        continue;
                    }
                    let cspan = captures[i].span;
                    let ref_ty = self.types.intern(TyData::Ref {
                        region: None,
                        mutable: false,
                        pointee: cur_ty,
                    });
                    let old = std::mem::replace(
                        &mut captures[i],
                        Expr {
                            kind: ExprKind::Trap,
                            ty: ref_ty,
                            span: cspan,
                        },
                    );
                    let mut place = old;
                    for pt in pointees {
                        place = Expr {
                            kind: ExprKind::Deref(Box::new(place)),
                            ty: pt,
                            span: cspan,
                        };
                    }
                    captures[i] = Expr {
                        kind: ExprKind::Borrow {
                            mutable: false,
                            place: Box::new(place),
                            two_phase: false,
                        },
                        ty: ref_ty,
                        span: cspan,
                    };
                    hoisted[i] = Some(HoistedGoCap::SharedDeref {
                        ref_ty,
                        deref_count,
                    });
                    any_hoisted = true;
                }
                GoCapUse::ReborrowRef => {
                    let orig_ty = captures[i].ty;
                    let norm = self.normalize(orig_ty);
                    if let TyData::Ref {
                        mutable: true,
                        pointee,
                        ..
                    } = *self.types.data(norm)
                    {
                        let cspan = captures[i].span;
                        let old = std::mem::replace(
                            &mut captures[i],
                            Expr {
                                kind: ExprKind::Trap,
                                ty: orig_ty,
                                span: cspan,
                            },
                        );
                        let place = Expr {
                            kind: ExprKind::Deref(Box::new(old)),
                            ty: pointee,
                            span: cspan,
                        };
                        self.check_mutable_place(&place, "mutated");
                        captures[i] = Expr {
                            kind: ExprKind::Borrow {
                                mutable: true,
                                place: Box::new(place),
                                two_phase: true,
                            },
                            ty: orig_ty,
                            span: cspan,
                        };
                    }
                }
                GoCapUse::None | GoCapUse::Direct => {}
            }
        }
        if any_hoisted {
            Self::rewrite_hoisted_go_caps_expr(&mut body_expr, &hoisted);
        }

        if let Some(div_idx) = captures.iter().position(|c| self.types.is_never(c.ty)) {
            return GoExprResult::Diverging {
                captures,
                div_idx,
                res_ty,
            };
        }

        let capture_tys: Vec<Ty> = captures.iter().map(|c| c.ty).collect();
        let ret_never = self.types.never();
        let cid = ClosureRef(self.closures.len() as u32);
        self.closures.push(ThirClosure {
            kind: ClosureKind::FnOnce,
            capture_tys,
            locals: child_locals,
            params: Vec::new(),
            param_tys: Vec::new(),
            result: res_ty,
            body: Expr {
                kind: ExprKind::Return(Some(Box::new(body_expr))),
                ty: ret_never,
                span,
            },
        });
        GoExprResult::Spawn {
            closure: cid,
            captures,
            res_ty,
        }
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
        self.in_isolated_expr_depth = saved_isolated_depth;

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
        self.in_select_candidate = for_select_candidate;
        self.in_isolated_expr_depth = 0;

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
        self.in_isolated_expr_depth = saved_isolated_depth;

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
                                ty: cap.orig_ty,
                                span,
                            }
                        }
                        CaptureFieldProj::TupleField(index) => Expr {
                            kind: ExprKind::TupleField {
                                base: Box::new(base),
                                index,
                            },
                            ty: cap.orig_ty,
                            span,
                        },
                    }
                }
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
                            two_phase: false,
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
                        two_phase: false,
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
        let Some(ItemRef::Fn(fn_ref)) = self.items.lookup_item(self.current_module, &path) else {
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
        let captures = checked_args;
        if let Some(div_idx) = captures.iter().position(|c| self.types.is_never(c.ty)) {
            let task_ty = self
                .types
                .intern(TyData::Opaque(OpaqueKind::AsyncTask { region, result }));
            if is_place(&callee_expr.kind) {
                return self.lower_diverging_task_launch(captures, div_idx, task_ty, span);
            }
            let mut all = Vec::with_capacity(captures.len() + 1);
            all.push(callee_expr);
            all.extend(captures);
            return self.lower_diverging_task_launch(all, div_idx + 1, task_ty, span);
        }
        let capture_tys: Vec<Ty> = captures.iter().map(|c| c.ty).collect();
        let cap_args: Vec<Expr> = captures
            .iter()
            .enumerate()
            .map(|(i, c)| Expr {
                kind: ExprKind::Capture(i as u32),
                ty: c.ty,
                span: c.span,
            })
            .collect();
        let synth_call = Expr {
            kind: ExprKind::Call {
                callee: target_fn,
                type_args,
                scope_addrs: Vec::new(),
                scope_args: Vec::new(),
                scope_alias_unknown: Vec::new(),
                task_scope_args: Vec::new(),
                args: cap_args,
            },
            ty: result,
            span,
        };
        let ret_never = self.types.never();
        let closure_id = ClosureRef(self.closures.len() as u32);
        self.closures.push(ThirClosure {
            kind: ClosureKind::FnOnce,
            capture_tys,
            locals: Vec::new(),
            params: Vec::new(),
            param_tys: Vec::new(),
            result,
            body: Expr {
                kind: ExprKind::Return(Some(Box::new(synth_call))),
                ty: ret_never,
                span,
            },
        });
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
