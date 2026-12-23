//! Whole-function monotonic scope-provenance reconciliation on finalized THIR.
//!
//! Computes a sound least-fixed-point scope provenance (`Unassigned < Known(rs) < Unknown`)
//! for every local variable across initialization, copies, wrapper construction, field
//! mutations, reassignments, `swap`/`replace`, mutable borrows (`~`, `~&`), `if`/`match`
//! branches, and loop back-edges, then reconciles `ExprKind::Call.scope_args` and
//! `ExprKind::ScopeDeref.arena` before MIR lowering.
//!
//! Soundness invariant:
//! - A local retains `Known((target, addr))` if and only if its initializer AND every
//!   possible write to the local (or its fields, for non-scope structs) agree on the
//!   exact same `(target, addr)` and the local is never mutably borrowed (`~`/`~&`).
//! - Any conflicting write, unknown source, or mutable borrow poisons the local to
//!   `Unknown`, and the fixpoint propagates `Unknown` to all immutable copies (`let q = mp`),
//!   wrappers (`Wrapper { node: mp }`), and loop-carried bindings (`while { let q = p; p = n2 }`).
//! - Removing `Unknown` entries from `Call.scope_args` guarantees MIR lowering treats
//!   those scope arguments as `CallScopeOrigin::Unknown` (Conservative-on-Unknown -> `$seq_...`)
//!   and never feeds stale provenance into hidden arena-base lookups.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeProv {
    Unassigned,
    Known(ResolvedScope),
    Unknown,
}

fn join_prov(a: ScopeProv, b: ScopeProv) -> ScopeProv {
    match (a, b) {
        (ScopeProv::Unassigned, x) | (x, ScopeProv::Unassigned) => x,
        (ScopeProv::Known(x), ScopeProv::Known(y)) if x.target == y.target && x.addr == y.addr => {
            ScopeProv::Known(x)
        }
        (ScopeProv::Known(_), ScopeProv::Known(_))
        | (ScopeProv::Unknown, _)
        | (_, ScopeProv::Unknown) => ScopeProv::Unknown,
    }
}

fn update_prov(slot: &mut ScopeProv, incoming: ScopeProv) -> bool {
    let next = join_prov(*slot, incoming);
    if next != *slot {
        *slot = next;
        true
    } else {
        false
    }
}

pub(super) fn reconcile_thir_scope_provenance<'a>(
    items: &Items<'a>,
    types: &Types,
    thir: &mut ThirFn,
    explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
) {
    let mut ctx = ScopeProvCx {
        items,
        types,
        locals: &thir.locals,
        capture_tys: &[],
        prov: Vec::new(),
        fixed: Vec::new(),
    };
    ctx.init_locals(&thir.params, explicit_scope_overrides);
    ctx.solve_and_rewrite(&mut thir.body);

    for cl in &mut thir.closures {
        let empty = HashMap::new();
        let mut cctx = ScopeProvCx {
            items,
            types,
            locals: &cl.locals,
            capture_tys: &cl.capture_tys,
            prov: Vec::new(),
            fixed: Vec::new(),
        };
        cctx.init_locals(&cl.params, &empty);
        cctx.solve_and_rewrite(&mut cl.body);
    }
}

struct ScopeProvCx<'c, 'a> {
    items: &'c Items<'a>,
    types: &'c Types,
    locals: &'c [LocalInfo],
    capture_tys: &'c [Ty],
    prov: Vec<ScopeProv>,
    fixed: Vec<bool>,
}

impl ScopeProvCx<'_, '_> {
    fn init_locals(
        &mut self,
        params: &[LocalId],
        explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
    ) {
        self.prov = vec![ScopeProv::Unassigned; self.locals.len()];
        self.fixed = vec![false; self.locals.len()];
        for (idx, info) in self.locals.iter().enumerate() {
            let lid = LocalId(idx as u32);
            let ty = self.types.shallow(info.ty);
            if let Some(rs) = self.scope_struct_for_local(lid, ty) {
                self.prov[idx] = ScopeProv::Known(rs);
                self.fixed[idx] = true;
                continue;
            }
            if let Some(rs) = self.scope_from_static_ty(ty) {
                self.prov[idx] = ScopeProv::Known(rs);
                // A parameter or local whose static type carries `Param(r)` is pinned
                // by the type system to caller scope parameter `r`.
                if matches!(rs.target, ScopeTarget::ParamArena(_)) {
                    self.fixed[idx] = true;
                }
                continue;
            }
            if params.contains(&lid) && self.ty_may_carry_scope(ty) {
                self.prov[idx] = ScopeProv::Unknown;
                continue;
            }
            if let Some(&rs) = explicit_scope_overrides.get(&lid) {
                self.prov[idx] = ScopeProv::Known(rs);
            }
        }
    }

    fn solve_and_rewrite(&mut self, body: &mut Expr) {
        // Monotonic lattice has height 2 per local (`Unassigned -> Known -> Unknown`),
        // so convergence is guaranteed in at most `2 * locals.len() + 1` iterations
        // (in practice 2-3 iterations).
        let max_iters = (self.locals.len() * 2 + 4).min(256);
        for _ in 0..max_iters {
            if !self.step_expr(body) {
                break;
            }
        }
        self.rewrite_expr(body);
    }

    fn scope_struct_for_local(&self, lid: LocalId, ty: Ty) -> Option<ResolvedScope> {
        let t = self.types.shallow(ty);
        if let TyData::Adt { adt, .. } = self.types.data(t)
            && let Some(addr) = self.items.adt(*adt).scope_addr
        {
            return Some(ResolvedScope {
                target: ScopeTarget::StructLocal {
                    local: lid,
                    adt: *adt,
                    is_ref: false,
                },
                region: None,
                addr: ScopeAddrSpec::Concrete(addr),
            });
        }
        if let TyData::Ref { pointee, .. } = self.types.data(t)
            && let TyData::Adt { adt, .. } = self.types.data(self.types.shallow(*pointee))
            && let Some(addr) = self.items.adt(*adt).scope_addr
        {
            return Some(ResolvedScope {
                target: ScopeTarget::StructLocal {
                    local: lid,
                    adt: *adt,
                    is_ref: true,
                },
                region: None,
                addr: ScopeAddrSpec::Concrete(addr),
            });
        }
        None
    }

    fn scope_from_static_ty(&self, ty: Ty) -> Option<ResolvedScope> {
        let t = self.types.shallow(ty);
        if let TyData::ScopePtr {
            scope: Some(r),
            addr,
            ..
        } = self.types.data(t)
        {
            return Some(ResolvedScope {
                target: ScopeTarget::ParamArena(*r),
                region: Some(*r),
                addr: *addr,
            });
        }
        if let TyData::Ref {
            region, pointee, ..
        } = self.types.data(t)
        {
            if let Some(r) = region {
                return Some(ResolvedScope {
                    target: ScopeTarget::ParamArena(*r),
                    region: Some(*r),
                    addr: ScopeAddrSpec::Param(*r),
                });
            }
            return self.scope_from_static_ty(*pointee);
        }
        if let TyData::Adt {
            adt: AdtRef(0),
            args,
            ..
        } = self.types.data(t)
            && args.len() == 1
        {
            return self.scope_from_static_ty(args[0]);
        }
        if let TyData::Adt {
            adt,
            regions,
            scope_addrs,
            ..
        } = self.types.data(t)
            && *adt != AdtRef(0)
            && regions.len() == 1
            && let Some(r) = regions[0]
        {
            let addr = scope_addrs
                .first()
                .copied()
                .unwrap_or(ScopeAddrSpec::Param(r));
            return Some(ResolvedScope {
                target: ScopeTarget::ParamArena(r),
                region: Some(r),
                addr,
            });
        }
        None
    }

    fn param_scope_region(&self, ty: Ty) -> Option<u32> {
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

    fn ty_may_carry_scope(&self, ty: Ty) -> bool {
        let fty = self.types.shallow(ty);
        matches!(
            self.types.data(fty),
            TyData::ScopePtr { .. } | TyData::Adt { .. } | TyData::Ref { .. } | TyData::Tuple(_)
        ) && !matches!(
            self.types.data(fty),
            TyData::Adt { regions, args, .. } if regions.is_empty() && args.is_empty()
        )
    }

    fn root_direct_local(e: &Expr) -> Option<LocalId> {
        if let ExprKind::Local(lid) = &e.kind {
            Some(*lid)
        } else if let ExprKind::Field { base, .. }
        | ExprKind::TupleField { base, .. }
        | ExprKind::Index { base, .. } = &e.kind
        {
            Self::root_direct_local(base)
        } else {
            None
        }
    }

    fn pat_has_mut_ref_binding(pat: &Pat) -> bool {
        match &pat.kind {
            PatKind::RefBinding { mutable: true, .. } => true,
            PatKind::Wild
            | PatKind::Binding(_)
            | PatKind::RefBinding { mutable: false, .. }
            | PatKind::Lit(_) => false,
            PatKind::Deref(inner)
            | PatKind::ErrorArm { inner, .. }
            | PatKind::UnionArm { inner, .. } => Self::pat_has_mut_ref_binding(inner),
            PatKind::Tuple(pats) | PatKind::Adt { fields: pats, .. } => {
                pats.iter().any(Self::pat_has_mut_ref_binding)
            }
        }
    }

    fn join_local(&mut self, lid: LocalId, incoming: ScopeProv) -> bool {
        let idx = lid.0 as usize;
        if idx >= self.prov.len() || self.fixed[idx] {
            return false;
        }
        update_prov(&mut self.prov[idx], incoming)
    }

    fn poison_place(&mut self, place: &Expr) -> bool {
        if let Some(lid) = Self::root_direct_local(place) {
            return self.join_local(lid, ScopeProv::Unknown);
        }
        false
    }

    fn bind_pat_prov(&mut self, pat: &Pat, incoming: ScopeProv) -> bool {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => false,
            PatKind::Binding(lid) | PatKind::RefBinding { local: lid, .. } => {
                self.join_local(*lid, incoming)
            }
            PatKind::Deref(inner)
            | PatKind::ErrorArm {
                ok: true, inner, ..
            }
            | PatKind::UnionArm { inner, .. } => self.bind_pat_prov(inner, incoming),
            PatKind::ErrorArm { ok: false, inner } => self.bind_pat_prov(inner, ScopeProv::Unknown),
            PatKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => fields
                .first()
                .is_some_and(|inner| self.bind_pat_prov(inner, incoming)),
            PatKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_prov(f, incoming);
                    }
                }
                changed
            }
            PatKind::Adt { fields, .. } | PatKind::Tuple(fields) => {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_prov(f, ScopeProv::Unknown);
                    }
                }
                changed
            }
        }
    }

    fn eval_call_region_prov(
        &self,
        callee: FnRef,
        scope_args: &[(u32, ScopeTarget, bool)],
        scope_addrs: &[ScopeAddrSpec],
        args: &[Expr],
        r_idx: u32,
    ) -> ScopeProv {
        let decl = self.items.func(callee);
        let mut saw_param = false;
        let mut joined = ScopeProv::Unassigned;
        for (p, arg) in decl.params.iter().zip(args.iter()) {
            if self.param_scope_region(p.ty) == Some(r_idx) {
                saw_param = true;
                joined = join_prov(joined, self.eval_expr_prov(arg));
            }
        }
        if saw_param && joined != ScopeProv::Unassigned {
            return joined;
        }
        if let Some(&(_, target, _)) = scope_args.iter().find(|(r, _, _)| *r == r_idx) {
            let addr = scope_addrs
                .get(r_idx as usize)
                .copied()
                .unwrap_or(ScopeAddrSpec::NATIVE);
            let region = match target {
                ScopeTarget::ParamArena(r) => Some(r),
                ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
            };
            return ScopeProv::Known(ResolvedScope {
                target,
                region,
                addr,
            });
        }
        if saw_param {
            ScopeProv::Unassigned
        } else {
            ScopeProv::Unknown
        }
    }

    fn eval_expr_prov(&self, e: &Expr) -> ScopeProv {
        match &e.kind {
            ExprKind::ScopePlace { target, addr, .. }
            | ExprKind::ScopeTryPlace { target, addr, .. } => {
                let region = match target {
                    ScopeTarget::ParamArena(r) => Some(*r),
                    ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
                };
                ScopeProv::Known(ResolvedScope {
                    target: *target,
                    region,
                    addr: *addr,
                })
            }
            ExprKind::Local(lid) => self
                .prov
                .get(lid.0 as usize)
                .copied()
                .unwrap_or(ScopeProv::Unknown),
            ExprKind::Capture(idx) => {
                if let Some(&cty) = self.capture_tys.get(*idx as usize)
                    && let Some(rs) = self.scope_from_static_ty(cty)
                {
                    ScopeProv::Known(rs)
                } else if self.ty_may_carry_scope(e.ty) {
                    ScopeProv::Unknown
                } else {
                    ScopeProv::Unassigned
                }
            }
            ExprKind::Field { base, adt, .. } => {
                if let Some(addr) = self.items.adt(*adt).scope_addr {
                    if let ExprKind::Local(lid) = base.kind {
                        return ScopeProv::Known(ResolvedScope {
                            target: ScopeTarget::StructLocal {
                                local: lid,
                                adt: *adt,
                                is_ref: false,
                            },
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        });
                    }
                    if let ExprKind::Deref(inner) = &base.kind
                        && let ExprKind::Local(lid) = inner.kind
                    {
                        return ScopeProv::Known(ResolvedScope {
                            target: ScopeTarget::StructLocal {
                                local: lid,
                                adt: *adt,
                                is_ref: true,
                            },
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        });
                    }
                }
                self.eval_expr_prov(base)
            }
            ExprKind::ScopeDeref { ptr, .. } => self.eval_expr_prov(ptr),
            ExprKind::Try(inner)
            | ExprKind::Deref(inner)
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. } => self.eval_expr_prov(inner),
            ExprKind::ScopeMerge {
                target,
                lane_local,
                addr,
                body,
            } => {
                let inner = self.eval_expr_prov(body);
                if let ScopeProv::Known(rs) = inner
                    && rs.target == ScopeTarget::LocalArena(*lane_local)
                {
                    let region = match target {
                        ScopeTarget::ParamArena(r) => Some(*r),
                        ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
                    };
                    ScopeProv::Known(ResolvedScope {
                        target: *target,
                        region,
                        addr: *addr,
                    })
                } else {
                    inner
                }
            }
            ExprKind::Call {
                callee,
                scope_args,
                scope_addrs,
                args,
                ..
            } => {
                if let Some(r_idx) = self.items.func(*callee).result_scope_param {
                    self.eval_call_region_prov(*callee, scope_args, scope_addrs, args, r_idx)
                } else if self.ty_may_carry_scope(e.ty) {
                    ScopeProv::Unknown
                } else {
                    ScopeProv::Unassigned
                }
            }
            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 0,
                ..
            } => ScopeProv::Unassigned,
            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => fields
                .first()
                .map_or(ScopeProv::Unassigned, |f| self.eval_expr_prov(f)),
            ExprKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let mut acc = ScopeProv::Unassigned;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        acc = join_prov(acc, self.eval_expr_prov(f));
                    }
                }
                acc
            }
            ExprKind::Block(stmts) => stmts.last().map_or(ScopeProv::Unassigned, |s| {
                if let Stmt::Expr(inner) = s {
                    self.eval_expr_prov(inner)
                } else {
                    ScopeProv::Unassigned
                }
            }),
            ExprKind::If {
                then, otherwise, ..
            } => {
                let mut acc = ScopeProv::Unassigned;
                if !self.types.is_never(then.ty) {
                    acc = join_prov(acc, self.eval_expr_prov(then));
                }
                if let Some(o) = otherwise
                    && !self.types.is_never(o.ty)
                {
                    acc = join_prov(acc, self.eval_expr_prov(o));
                }
                acc
            }
            ExprKind::Match { arms, .. } => {
                let mut acc = ScopeProv::Unassigned;
                for a in arms {
                    if !self.types.is_never(a.body.ty) {
                        acc = join_prov(acc, self.eval_expr_prov(&a.body));
                    }
                }
                acc
            }
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::TupleField { .. }
            | ExprKind::Index { .. }
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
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
            | ExprKind::TaskScopeNew
            | ExprKind::Go { .. }
            | ExprKind::TaskWait(_)
            | ExprKind::TaskCancel(_)
            | ExprKind::TaskTryReserve { .. }
            | ExprKind::TaskReserveStart { .. }
            | ExprKind::Select { .. }
            | ExprKind::SliceBorrow { .. }
            | ExprKind::Len(_)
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
            | ExprKind::TraitCall { .. }
            | ExprKind::DynCall { .. }
            | ExprKind::ForeignCall { .. }
            | ExprKind::Intrinsic { .. }
            | ExprKind::Adt { .. }
            | ExprKind::ErrorInject { .. }
            | ExprKind::UnionInject { .. }
            | ExprKind::CtEval(_)
            | ExprKind::Tuple(_)
            | ExprKind::Array(_)
            | ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Return(_)
            | ExprKind::Assign { .. }
            | ExprKind::Swap { .. }
            | ExprKind::Replace { .. }
            | ExprKind::Trap => {
                if self.ty_may_carry_scope(e.ty) {
                    ScopeProv::Unknown
                } else {
                    ScopeProv::Unassigned
                }
            }
        }
    }

    fn step_stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Let { pattern, init } => {
                let mut changed = self.step_expr(init);
                if Self::pat_has_mut_ref_binding(pattern) {
                    changed |= self.poison_place(init);
                }
                let p = self.eval_expr_prov(init);
                changed |= self.bind_pat_prov(pattern, p);
                changed
            }
            Stmt::Expr(e) | Stmt::Defer(e) => self.step_expr(e),
        }
    }

    fn step_expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::Local(_)
            | ExprKind::Capture(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => false,

            ExprKind::Field { base: x, .. }
            | ExprKind::TupleField { base: x, .. }
            | ExprKind::Deref(x)
            | ExprKind::ScopeDeref { ptr: x, .. }
            | ExprKind::ScopePlace { value: x, .. }
            | ExprKind::ScopeTryPlace { value: x, .. }
            | ExprKind::UnsizeDyn { expr: x, .. }
            | ExprKind::PoolLen { pool: x }
            | ExprKind::ScopeMerge { body: x, .. }
            | ExprKind::ForClose { body: x, .. }
            | ExprKind::CellNew { value: x }
            | ExprKind::CellGet { cell: x }
            | ExprKind::PtrCast { operand: x }
            | ExprKind::UnsafeBlock(x)
            | ExprKind::SyncBlock(x)
            | ExprKind::SerialBlock { body: x, .. }
            | ExprKind::TaskWait(x)
            | ExprKind::TaskCancel(x)
            | ExprKind::Len(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Convert { operand: x }
            | ExprKind::ErrorInject { value: x, .. }
            | ExprKind::UnionInject { value: x }
            | ExprKind::Try(x)
            | ExprKind::CtEval(x)
            | ExprKind::Loop(x) => self.step_expr(x),

            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                opt.as_deref().is_some_and(|x| self.step_expr(x))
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
            | ExprKind::While { cond: a, body: b } => self.step_expr(a) | self.step_expr(b),

            ExprKind::Borrow { mutable, place } => {
                let mut changed = self.step_expr(place);
                if *mutable {
                    changed |= self.poison_place(place);
                }
                changed
            }
            ExprKind::AddrOf { write, place } => {
                let mut changed = self.step_expr(place);
                if *write {
                    changed |= self.poison_place(place);
                }
                changed
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
            } => {
                let mut changed = self.step_expr(place);
                if let Some(s) = start {
                    changed |= self.step_expr(s);
                }
                if let Some(en) = end {
                    changed |= self.step_expr(en);
                }
                if *mutable {
                    changed |= self.poison_place(place);
                }
                changed
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                let mut changed = self.step_expr(place) | self.step_expr(value);
                if let Some(lid) = Self::root_direct_local(place) {
                    let vp = self.eval_expr_prov(value);
                    changed |= self.join_local(lid, vp);
                }
                changed
            }
            ExprKind::Swap { left, right } => {
                let mut changed = self.step_expr(left) | self.step_expr(right);
                let lp = self.eval_expr_prov(left);
                let rp = self.eval_expr_prov(right);
                if let Some(lid) = Self::root_direct_local(left) {
                    changed |= self.join_local(lid, rp);
                }
                if let Some(rid) = Self::root_direct_local(right) {
                    changed |= self.join_local(rid, lp);
                }
                changed
            }
            ExprKind::Go { captures, .. }
            | ExprKind::Closure { captures, .. }
            | ExprKind::Call { args: captures, .. }
            | ExprKind::TraitCall { args: captures, .. }
            | ExprKind::ForeignCall { args: captures, .. }
            | ExprKind::Intrinsic { args: captures, .. }
            | ExprKind::Adt {
                fields: captures, ..
            }
            | ExprKind::Tuple(captures)
            | ExprKind::Array(captures) => {
                let mut changed = false;
                for x in captures {
                    changed |= self.step_expr(x);
                }
                changed
            }
            ExprKind::TaskReserveStart {
                reservation: head,
                captures: list,
                ..
            }
            | ExprKind::IndirectCall {
                callee: head,
                args: list,
            }
            | ExprKind::ClosureCall {
                closure: head,
                args: list,
                ..
            }
            | ExprKind::DynCall {
                object: head,
                args: list,
                ..
            } => {
                let mut changed = self.step_expr(head);
                for x in list {
                    changed |= self.step_expr(x);
                }
                changed
            }
            ExprKind::Select { arms } => {
                let mut changed = false;
                for arm in arms {
                    for c in &arm.captures {
                        changed |= self.step_expr(c);
                    }
                    changed |= self.step_expr(&arm.handler);
                }
                changed
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let mut changed = self.step_expr(cond) | self.step_expr(then);
                if let Some(o) = otherwise {
                    changed |= self.step_expr(o);
                }
                changed
            }
            ExprKind::Match { scrutinee, arms } => {
                let mut changed = self.step_expr(scrutinee);
                let sp = self.eval_expr_prov(scrutinee);
                for arm in arms {
                    if Self::pat_has_mut_ref_binding(&arm.pattern) {
                        changed |= self.poison_place(scrutinee);
                    }
                    changed |= self.bind_pat_prov(&arm.pattern, sp);
                    for &(orig, gref) in &arm.guard_refs {
                        let op = self
                            .prov
                            .get(orig.0 as usize)
                            .copied()
                            .unwrap_or(ScopeProv::Unknown);
                        changed |= self.join_local(gref, op);
                    }
                    if let Some(g) = &arm.guard {
                        changed |= self.step_expr(g);
                    }
                    changed |= self.step_expr(&arm.body);
                }
                changed
            }
            ExprKind::Block(stmts) => {
                let mut changed = false;
                for s in stmts {
                    changed |= self.step_stmt(s);
                }
                changed
            }
        }
    }

    fn rewrite_stmt(&self, s: &mut Stmt) {
        match s {
            Stmt::Let { init, .. } => self.rewrite_expr(init),
            Stmt::Expr(e) | Stmt::Defer(e) => self.rewrite_expr(e),
        }
    }

    fn rewrite_expr(&self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Call {
                callee,
                scope_args,
                scope_addrs,
                args,
                ..
            } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a);
                }
                let decl = self.items.func(*callee);
                let region_count = decl.region_params.len() as u32;
                for r_idx in 0..region_count {
                    let mut saw_param = false;
                    let mut joined = ScopeProv::Unassigned;
                    for (p, arg) in decl.params.iter().zip(args.iter()) {
                        if self.param_scope_region(p.ty) == Some(r_idx) {
                            saw_param = true;
                            joined = join_prov(joined, self.eval_expr_prov(arg));
                        }
                    }
                    if !saw_param {
                        continue;
                    }
                    match joined {
                        ScopeProv::Known(rs) => {
                            if let Some(entry) = scope_args.iter_mut().find(|(r, _, _)| *r == r_idx)
                            {
                                entry.1 = rs.target;
                            } else {
                                let mutable = decl.placing_scope_params.contains(&r_idx);
                                scope_args.push((r_idx, rs.target, mutable));
                            }
                        }
                        ScopeProv::Unknown => {
                            // Never retain stale or unverified scope provenance on a call:
                            // removing it ensures conservative aliasing (`$seq_...`) and
                            // prevents stale compact arena-base lookups.
                            let _ = scope_addrs;
                            scope_args.retain(|(r, _, _)| *r != r_idx);
                        }
                        ScopeProv::Unassigned => {}
                    }
                }
            }
            ExprKind::ScopeDeref { ptr, arena, .. } => {
                self.rewrite_expr(ptr);
                match self.eval_expr_prov(ptr) {
                    ScopeProv::Known(rs) => {
                        *arena = Some(rs.target);
                    }
                    ScopeProv::Unknown => {
                        if matches!(
                            arena,
                            Some(ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. })
                        ) {
                            *arena = None;
                        }
                    }
                    ScopeProv::Unassigned => {}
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
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_)
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Trap => {}

            ExprKind::Field { base: x, .. }
            | ExprKind::TupleField { base: x, .. }
            | ExprKind::Deref(x)
            | ExprKind::ScopePlace { value: x, .. }
            | ExprKind::ScopeTryPlace { value: x, .. }
            | ExprKind::UnsizeDyn { expr: x, .. }
            | ExprKind::PoolLen { pool: x }
            | ExprKind::ScopeMerge { body: x, .. }
            | ExprKind::ForClose { body: x, .. }
            | ExprKind::CellNew { value: x }
            | ExprKind::CellGet { cell: x }
            | ExprKind::Borrow { place: x, .. }
            | ExprKind::AddrOf { place: x, .. }
            | ExprKind::PtrCast { operand: x }
            | ExprKind::UnsafeBlock(x)
            | ExprKind::SyncBlock(x)
            | ExprKind::SerialBlock { body: x, .. }
            | ExprKind::TaskWait(x)
            | ExprKind::TaskCancel(x)
            | ExprKind::Len(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Convert { operand: x }
            | ExprKind::ErrorInject { value: x, .. }
            | ExprKind::UnionInject { value: x }
            | ExprKind::Try(x)
            | ExprKind::CtEval(x)
            | ExprKind::Loop(x) => self.rewrite_expr(x),

            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.rewrite_expr(x);
                }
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
                self.rewrite_expr(a);
                self.rewrite_expr(b);
            }

            ExprKind::SliceBorrow {
                place, start, end, ..
            } => {
                self.rewrite_expr(place);
                if let Some(s) = start {
                    self.rewrite_expr(s);
                }
                if let Some(en) = end {
                    self.rewrite_expr(en);
                }
            }

            ExprKind::Go { captures, .. }
            | ExprKind::Closure { captures, .. }
            | ExprKind::TraitCall { args: captures, .. }
            | ExprKind::ForeignCall { args: captures, .. }
            | ExprKind::Intrinsic { args: captures, .. }
            | ExprKind::Adt {
                fields: captures, ..
            }
            | ExprKind::Tuple(captures)
            | ExprKind::Array(captures) => {
                for x in captures {
                    self.rewrite_expr(x);
                }
            }

            ExprKind::TaskReserveStart {
                reservation: head,
                captures: list,
                ..
            }
            | ExprKind::IndirectCall {
                callee: head,
                args: list,
            }
            | ExprKind::ClosureCall {
                closure: head,
                args: list,
                ..
            }
            | ExprKind::DynCall {
                object: head,
                args: list,
                ..
            } => {
                self.rewrite_expr(head);
                for x in list {
                    self.rewrite_expr(x);
                }
            }

            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &mut arm.captures {
                        self.rewrite_expr(c);
                    }
                    self.rewrite_expr(&mut arm.handler);
                }
            }

            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.rewrite_expr(cond);
                self.rewrite_expr(then);
                if let Some(o) = otherwise {
                    self.rewrite_expr(o);
                }
            }

            ExprKind::Match { scrutinee, arms } => {
                self.rewrite_expr(scrutinee);
                for arm in arms {
                    if let Some(g) = &mut arm.guard {
                        self.rewrite_expr(g);
                    }
                    self.rewrite_expr(&mut arm.body);
                }
            }

            ExprKind::Block(stmts) => {
                for s in stmts {
                    self.rewrite_stmt(s);
                }
            }
        }
    }
}
