//! Whole-function conservative alias provenance + flow-sensitive use-point addressing
//! reconciliation on finalized THIR.
//!
//! Enforces three explicit soundness invariants:
//! 1. **Full Convergence**: The height-2 monotonic lattice (`Unassigned < Known(rs) < Unknown`)
//!    runs to complete fixed-point convergence with NO artificial iteration cap (guaranteed
//!    to terminate in `<= 2 * locals.len() + 1` iterations).
//! 2. **Conservative Aliasing (`Call.scope_alias_unknown`)**: Whole-function alias provenance
//!    marks any scope parameter uncertain whenever conflicting writes, field mutations, mutable
//!    borrows (`~`/`~&`), or loop-carried reassignments could affect the argument — forcing
//!    conservative `$seq_...` aliasing without stripping valid earlier addressing bases.
//! 3. **Exact Use-Point Compact Addressing Base (`Call.scope_args`, `ScopeDeref.arena`)**:
//!    A forward flow-sensitive reaching-definitions pass (with uncapped loop-header fixpoint)
//!    sets the exact addressing base valid at each use point: a LATER mutable borrow or write
//!    never retroactively strips an EARLIER read's compact arena base, while genuinely
//!    invalidated/conflicting use-point bases (e.g., cross-arena `if`/`match`/loop joins or
//!    reads after a mutable borrow) are cleared and never restored to a stale base.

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

fn join_state_into(dst: &mut [ScopeProv], src: &[ScopeProv], fixed: &[bool]) -> bool {
    let mut changed = false;
    for i in 0..dst.len().min(src.len()) {
        if !fixed[i] {
            changed |= update_prov(&mut dst[i], src[i]);
        }
    }
    changed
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
        initial_prov: Vec::new(),
        alias_prov: Vec::new(),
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
            initial_prov: Vec::new(),
            alias_prov: Vec::new(),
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
    initial_prov: Vec<ScopeProv>,
    alias_prov: Vec<ScopeProv>,
    fixed: Vec<bool>,
}

impl ScopeProvCx<'_, '_> {
    fn init_locals(
        &mut self,
        params: &[LocalId],
        explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
    ) {
        self.initial_prov = vec![ScopeProv::Unassigned; self.locals.len()];
        self.fixed = vec![false; self.locals.len()];
        for (idx, info) in self.locals.iter().enumerate() {
            let lid = LocalId(idx as u32);
            let ty = self.types.shallow(info.ty);
            if let Some(rs) = self.scope_struct_for_local(lid, ty) {
                self.initial_prov[idx] = ScopeProv::Known(rs);
                self.fixed[idx] = true;
                continue;
            }
            if let Some(rs) = self.scope_from_static_ty(ty) {
                self.initial_prov[idx] = ScopeProv::Known(rs);
                // A parameter or local whose static type carries `Param(r)` is pinned
                // by the type system to caller scope parameter `r`.
                if matches!(rs.target, ScopeTarget::ParamArena(_)) {
                    self.fixed[idx] = true;
                }
                continue;
            }
            if params.contains(&lid) && self.ty_may_carry_scope(ty) {
                self.initial_prov[idx] = ScopeProv::Unknown;
                continue;
            }
            if let Some(&rs) = explicit_scope_overrides.get(&lid) {
                self.initial_prov[idx] = ScopeProv::Known(rs);
            }
        }
        self.alias_prov = self.initial_prov.clone();
    }

    fn solve_and_rewrite(&mut self, body: &mut Expr) {
        // Phase 1: Whole-function conservative alias fixpoint.
        // Monotonic lattice has height 2 per local (`Unassigned -> Known -> Unknown`),
        // so iterating strictly until convergence is guaranteed to terminate in
        // `<= 2 * locals.len() + 1` steps with zero truncation risk.
        loop {
            if !self.step_alias_expr(body) {
                break;
            }
        }

        // Phase 2: Forward flow-sensitive use-point addressing pass.
        // Populates exact reaching `Call.scope_args` / `ScopeDeref.arena` at each use
        // point AND attaches conservative `Call.scope_alias_unknown` from Phase 1.
        let mut flow_state = self.initial_prov.clone();
        self.flow_rewrite_expr(body, &mut flow_state);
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

    fn join_local_in(
        state: &mut [ScopeProv],
        fixed: &[bool],
        lid: LocalId,
        incoming: ScopeProv,
    ) -> bool {
        let idx = lid.0 as usize;
        if idx >= state.len() || fixed[idx] {
            return false;
        }
        update_prov(&mut state[idx], incoming)
    }

    fn set_local_in(state: &mut [ScopeProv], fixed: &[bool], lid: LocalId, incoming: ScopeProv) {
        let idx = lid.0 as usize;
        if idx >= state.len() || fixed[idx] {
            return;
        }
        if incoming != ScopeProv::Unassigned {
            state[idx] = incoming;
        }
    }

    fn poison_place_in(state: &mut [ScopeProv], fixed: &[bool], place: &Expr) -> bool {
        if let Some(lid) = Self::root_direct_local(place) {
            return Self::join_local_in(state, fixed, lid, ScopeProv::Unknown);
        }
        false
    }

    fn bind_pat_prov_in(
        &self,
        state: &mut [ScopeProv],
        pat: &Pat,
        incoming: ScopeProv,
        strong_set: bool,
    ) -> bool {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => false,
            PatKind::Binding(lid) | PatKind::RefBinding { local: lid, .. } => {
                if strong_set {
                    Self::set_local_in(state, &self.fixed, *lid, incoming);
                    false
                } else {
                    Self::join_local_in(state, &self.fixed, *lid, incoming)
                }
            }
            PatKind::Deref(inner)
            | PatKind::ErrorArm { ok: true, inner }
            | PatKind::UnionArm { inner, .. } => {
                self.bind_pat_prov_in(state, inner, incoming, strong_set)
            }
            PatKind::ErrorArm { ok: false, inner } => {
                self.bind_pat_prov_in(state, inner, ScopeProv::Unknown, strong_set)
            }
            PatKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => fields
                .first()
                .is_some_and(|inner| self.bind_pat_prov_in(state, inner, incoming, strong_set)),
            PatKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_prov_in(state, f, incoming, strong_set);
                    }
                }
                changed
            }
            PatKind::Adt { fields, .. } | PatKind::Tuple(fields) => {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_prov_in(state, f, ScopeProv::Unknown, strong_set);
                    }
                }
                changed
            }
        }
    }

    fn eval_call_region_prov(
        &self,
        state: &[ScopeProv],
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
                joined = join_prov(joined, self.eval_expr_prov(state, arg));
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

    fn eval_expr_prov(&self, state: &[ScopeProv], e: &Expr) -> ScopeProv {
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
            ExprKind::Local(lid) => state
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
                self.eval_expr_prov(state, base)
            }
            ExprKind::ScopeDeref { ptr, .. } => self.eval_expr_prov(state, ptr),
            ExprKind::Try(inner)
            | ExprKind::Deref(inner)
            | ExprKind::UnsizeDyn { expr: inner, .. }
            | ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. } => self.eval_expr_prov(state, inner),
            ExprKind::ScopeMerge {
                target,
                lane_local,
                addr,
                body,
            } => {
                let inner = self.eval_expr_prov(state, body);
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
                    self.eval_call_region_prov(state, *callee, scope_args, scope_addrs, args, r_idx)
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
                .map_or(ScopeProv::Unassigned, |f| self.eval_expr_prov(state, f)),
            ExprKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let mut acc = ScopeProv::Unassigned;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        acc = join_prov(acc, self.eval_expr_prov(state, f));
                    }
                }
                acc
            }
            ExprKind::Block(stmts) => stmts.last().map_or(ScopeProv::Unassigned, |s| {
                if let Stmt::Expr(inner) = s {
                    self.eval_expr_prov(state, inner)
                } else {
                    ScopeProv::Unassigned
                }
            }),
            ExprKind::If {
                then, otherwise, ..
            } => {
                let mut acc = ScopeProv::Unassigned;
                if !self.types.is_never(then.ty) {
                    acc = join_prov(acc, self.eval_expr_prov(state, then));
                }
                if let Some(o) = otherwise
                    && !self.types.is_never(o.ty)
                {
                    acc = join_prov(acc, self.eval_expr_prov(state, o));
                }
                acc
            }
            ExprKind::Match { arms, .. } => {
                let mut acc = ScopeProv::Unassigned;
                for a in arms {
                    if !self.types.is_never(a.body.ty) {
                        acc = join_prov(acc, self.eval_expr_prov(state, &a.body));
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

    // ------------------------------------------------------------------------
    // Phase 1: Whole-function monotonic conservative alias fixpoint
    // ------------------------------------------------------------------------

    fn step_alias_stmt(&mut self, s: &Stmt) -> bool {
        match s {
            Stmt::Let { pattern, init } => {
                let mut changed = self.step_alias_expr(init);
                if Self::pat_has_mut_ref_binding(pattern) {
                    changed |= Self::poison_place_in(&mut self.alias_prov, &self.fixed, init);
                }
                let p = self.eval_expr_prov(&self.alias_prov, init);
                let mut state = std::mem::take(&mut self.alias_prov);
                changed |= self.bind_pat_prov_in(&mut state, pattern, p, false);
                self.alias_prov = state;
                changed
            }
            Stmt::Expr(e) | Stmt::Defer(e) => self.step_alias_expr(e),
        }
    }

    fn step_alias_expr(&mut self, e: &Expr) -> bool {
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
            | ExprKind::Loop(x) => self.step_alias_expr(x),

            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                opt.as_deref().is_some_and(|x| self.step_alias_expr(x))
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
            | ExprKind::While { cond: a, body: b } => {
                self.step_alias_expr(a) | self.step_alias_expr(b)
            }

            ExprKind::Borrow { mutable, place } => {
                let mut changed = self.step_alias_expr(place);
                if *mutable {
                    changed |= Self::poison_place_in(&mut self.alias_prov, &self.fixed, place);
                }
                changed
            }
            ExprKind::AddrOf { write, place } => {
                let mut changed = self.step_alias_expr(place);
                if *write {
                    changed |= Self::poison_place_in(&mut self.alias_prov, &self.fixed, place);
                }
                changed
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
            } => {
                let mut changed = self.step_alias_expr(place);
                if let Some(s) = start {
                    changed |= self.step_alias_expr(s);
                }
                if let Some(en) = end {
                    changed |= self.step_alias_expr(en);
                }
                if *mutable {
                    changed |= Self::poison_place_in(&mut self.alias_prov, &self.fixed, place);
                }
                changed
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                let mut changed = self.step_alias_expr(place) | self.step_alias_expr(value);
                if let Some(lid) = Self::root_direct_local(place) {
                    let vp = self.eval_expr_prov(&self.alias_prov, value);
                    changed |= Self::join_local_in(&mut self.alias_prov, &self.fixed, lid, vp);
                }
                changed
            }
            ExprKind::Swap { left, right } => {
                let mut changed = self.step_alias_expr(left) | self.step_alias_expr(right);
                let lp = self.eval_expr_prov(&self.alias_prov, left);
                let rp = self.eval_expr_prov(&self.alias_prov, right);
                if let Some(lid) = Self::root_direct_local(left) {
                    changed |= Self::join_local_in(&mut self.alias_prov, &self.fixed, lid, rp);
                }
                if let Some(rid) = Self::root_direct_local(right) {
                    changed |= Self::join_local_in(&mut self.alias_prov, &self.fixed, rid, lp);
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
                    changed |= self.step_alias_expr(x);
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
                let mut changed = self.step_alias_expr(head);
                for x in list {
                    changed |= self.step_alias_expr(x);
                }
                changed
            }
            ExprKind::Select { arms } => {
                let mut changed = false;
                for arm in arms {
                    for c in &arm.captures {
                        changed |= self.step_alias_expr(c);
                    }
                    changed |= self.step_alias_expr(&arm.handler);
                }
                changed
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let mut changed = self.step_alias_expr(cond) | self.step_alias_expr(then);
                if let Some(o) = otherwise {
                    changed |= self.step_alias_expr(o);
                }
                changed
            }
            ExprKind::Match { scrutinee, arms } => {
                let mut changed = self.step_alias_expr(scrutinee);
                let sp = self.eval_expr_prov(&self.alias_prov, scrutinee);
                for arm in arms {
                    if Self::pat_has_mut_ref_binding(&arm.pattern) {
                        changed |=
                            Self::poison_place_in(&mut self.alias_prov, &self.fixed, scrutinee);
                    }
                    let mut state = std::mem::take(&mut self.alias_prov);
                    changed |= self.bind_pat_prov_in(&mut state, &arm.pattern, sp, false);
                    for &(orig, gref) in &arm.guard_refs {
                        let op = state
                            .get(orig.0 as usize)
                            .copied()
                            .unwrap_or(ScopeProv::Unknown);
                        changed |= Self::join_local_in(&mut state, &self.fixed, gref, op);
                    }
                    self.alias_prov = state;
                    if let Some(g) = &arm.guard {
                        changed |= self.step_alias_expr(g);
                    }
                    changed |= self.step_alias_expr(&arm.body);
                }
                changed
            }
            ExprKind::Block(stmts) => {
                let mut changed = false;
                for s in stmts {
                    changed |= self.step_alias_stmt(s);
                }
                changed
            }
        }
    }

    // ------------------------------------------------------------------------
    // Phase 2: Forward flow-sensitive use-point addressing pass
    // ------------------------------------------------------------------------

    fn flow_assign_update(&self, state: &mut [ScopeProv], place: &Expr, vp: ScopeProv) {
        let Some(lid) = Self::root_direct_local(place) else {
            return;
        };
        if matches!(place.kind, ExprKind::Local(_)) {
            // Direct local assignment replaces the previous reaching definition
            // (preserving `state[lid]` if assigning `Option.None` = `Unassigned`).
            Self::set_local_in(state, &self.fixed, lid, vp);
        } else {
            // Field/element mutation weakly joins into the enclosing aggregate local.
            Self::join_local_in(state, &self.fixed, lid, vp);
        }
    }

    fn flow_simulate_stmt(&self, s: &Stmt, state: &mut Vec<ScopeProv>) {
        match s {
            Stmt::Let { pattern, init } => {
                self.flow_simulate_expr(init, state);
                if Self::pat_has_mut_ref_binding(pattern) {
                    Self::poison_place_in(state, &self.fixed, init);
                }
                let p = self.eval_expr_prov(state, init);
                self.bind_pat_prov_in(state, pattern, p, true);
            }
            Stmt::Expr(e) | Stmt::Defer(e) => self.flow_simulate_expr(e, state),
        }
    }

    fn flow_simulate_expr(&self, e: &Expr, state: &mut Vec<ScopeProv>) {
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
            | ExprKind::Trap => {}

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
            | ExprKind::CtEval(x) => self.flow_simulate_expr(x, state),

            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.flow_simulate_expr(x, state);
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
            | ExprKind::Binary { lhs: a, rhs: b, .. } => {
                self.flow_simulate_expr(a, state);
                self.flow_simulate_expr(b, state);
            }
            ExprKind::Logical { lhs, rhs, .. } => {
                self.flow_simulate_expr(lhs, state);
                let mut rhs_state = state.clone();
                self.flow_simulate_expr(rhs, &mut rhs_state);
                join_state_into(state, &rhs_state, &self.fixed);
            }
            ExprKind::Borrow { mutable, place } => {
                self.flow_simulate_expr(place, state);
                if *mutable {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::AddrOf { write, place } => {
                self.flow_simulate_expr(place, state);
                if *write {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
            } => {
                self.flow_simulate_expr(place, state);
                if let Some(s) = start {
                    self.flow_simulate_expr(s, state);
                }
                if let Some(en) = end {
                    self.flow_simulate_expr(en, state);
                }
                if *mutable {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                self.flow_simulate_expr(place, state);
                self.flow_simulate_expr(value, state);
                let vp = self.eval_expr_prov(state, value);
                self.flow_assign_update(state, place, vp);
            }
            ExprKind::Swap { left, right } => {
                self.flow_simulate_expr(left, state);
                self.flow_simulate_expr(right, state);
                let lp = self.eval_expr_prov(state, left);
                let rp = self.eval_expr_prov(state, right);
                self.flow_assign_update(state, left, rp);
                self.flow_assign_update(state, right, lp);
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
                for x in captures {
                    self.flow_simulate_expr(x, state);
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
                self.flow_simulate_expr(head, state);
                for x in list {
                    self.flow_simulate_expr(x, state);
                }
            }
            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        self.flow_simulate_expr(c, state);
                    }
                }
                let mut merged: Option<Vec<ScopeProv>> = None;
                for arm in arms {
                    let mut arm_state = state.clone();
                    self.flow_simulate_expr(&arm.handler, &mut arm_state);
                    match &mut merged {
                        None => merged = Some(arm_state),
                        Some(m) => {
                            join_state_into(m, &arm_state, &self.fixed);
                        }
                    }
                }
                if let Some(m) = merged {
                    *state = m;
                }
            }
            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.flow_simulate_expr(cond, state);
                let mut then_state = state.clone();
                let mut else_state = state.clone();
                self.flow_simulate_expr(then, &mut then_state);
                if let Some(o) = otherwise {
                    self.flow_simulate_expr(o, &mut else_state);
                }
                join_state_into(&mut then_state, &else_state, &self.fixed);
                *state = then_state;
            }
            ExprKind::Match { scrutinee, arms } => {
                self.flow_simulate_expr(scrutinee, state);
                let sp = self.eval_expr_prov(state, scrutinee);
                let mut merged: Option<Vec<ScopeProv>> = None;
                for arm in arms {
                    let mut arm_state = state.clone();
                    if Self::pat_has_mut_ref_binding(&arm.pattern) {
                        Self::poison_place_in(&mut arm_state, &self.fixed, scrutinee);
                    }
                    self.bind_pat_prov_in(&mut arm_state, &arm.pattern, sp, true);
                    for &(orig, gref) in &arm.guard_refs {
                        let op = arm_state
                            .get(orig.0 as usize)
                            .copied()
                            .unwrap_or(ScopeProv::Unknown);
                        Self::set_local_in(&mut arm_state, &self.fixed, gref, op);
                    }
                    if let Some(g) = &arm.guard {
                        self.flow_simulate_expr(g, &mut arm_state);
                    }
                    self.flow_simulate_expr(&arm.body, &mut arm_state);
                    match &mut merged {
                        None => merged = Some(arm_state),
                        Some(m) => {
                            join_state_into(m, &arm_state, &self.fixed);
                        }
                    }
                }
                if let Some(m) = merged {
                    *state = m;
                }
            }
            ExprKind::While { cond, body } => {
                let mut header = state.clone();
                loop {
                    let mut iter_state = header.clone();
                    self.flow_simulate_expr(cond, &mut iter_state);
                    self.flow_simulate_expr(body, &mut iter_state);
                    if !join_state_into(&mut header, &iter_state, &self.fixed) {
                        break;
                    }
                }
                self.flow_simulate_expr(cond, &mut header);
                *state = header;
            }
            ExprKind::Loop(body) => {
                let mut header = state.clone();
                loop {
                    let mut iter_state = header.clone();
                    self.flow_simulate_expr(body, &mut iter_state);
                    if !join_state_into(&mut header, &iter_state, &self.fixed) {
                        break;
                    }
                }
                *state = header;
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    self.flow_simulate_stmt(s, state);
                }
            }
        }
    }

    fn flow_rewrite_stmt(&self, s: &mut Stmt, state: &mut Vec<ScopeProv>) {
        match s {
            Stmt::Let { pattern, init } => {
                self.flow_rewrite_expr(init, state);
                if Self::pat_has_mut_ref_binding(pattern) {
                    Self::poison_place_in(state, &self.fixed, init);
                }
                let p = self.eval_expr_prov(state, init);
                self.bind_pat_prov_in(state, pattern, p, true);
            }
            Stmt::Expr(e) | Stmt::Defer(e) => self.flow_rewrite_expr(e, state),
        }
    }

    fn flow_rewrite_expr(&self, e: &mut Expr, state: &mut Vec<ScopeProv>) {
        match &mut e.kind {
            ExprKind::Call {
                callee,
                scope_args,
                scope_alias_unknown,
                scope_addrs,
                args,
                ..
            } => {
                let mut arg_flow_provs = Vec::with_capacity(args.len());
                for a in args.iter_mut() {
                    self.flow_rewrite_expr(a, state);
                    arg_flow_provs.push(self.eval_expr_prov(state, a));
                }
                let decl = self.items.func(*callee);
                let region_count = decl.region_params.len() as u32;
                scope_alias_unknown.clear();
                for r_idx in 0..region_count {
                    let mut saw_param = false;
                    let mut flow_joined = ScopeProv::Unassigned;
                    let mut alias_joined = ScopeProv::Unassigned;
                    for ((p, arg), &arg_flow) in decl
                        .params
                        .iter()
                        .zip(args.iter())
                        .zip(arg_flow_provs.iter())
                    {
                        if self.param_scope_region(p.ty) == Some(r_idx) {
                            saw_param = true;
                            flow_joined = join_prov(flow_joined, arg_flow);
                            alias_joined =
                                join_prov(alias_joined, self.eval_expr_prov(&self.alias_prov, arg));
                        }
                    }
                    if !saw_param {
                        continue;
                    }
                    // Invariant 2: whole-function conservative alias provenance.
                    if alias_joined == ScopeProv::Unknown {
                        scope_alias_unknown.push(r_idx);
                    }
                    // Invariant 3: flow-sensitive use-point addressing base.
                    match flow_joined {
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
                            // Never retain a stale use-point addressing base.
                            let _ = scope_addrs;
                            scope_args.retain(|(r, _, _)| *r != r_idx);
                        }
                        ScopeProv::Unassigned => {}
                    }
                }
            }
            ExprKind::ScopeDeref { ptr, arena, .. } => {
                self.flow_rewrite_expr(ptr, state);
                match self.eval_expr_prov(state, ptr) {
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
            | ExprKind::CtEval(x) => self.flow_rewrite_expr(x, state),

            ExprKind::TaskTryReserve { group: opt, .. } | ExprKind::Return(opt) => {
                if let Some(x) = opt {
                    self.flow_rewrite_expr(x, state);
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
            | ExprKind::Binary { lhs: a, rhs: b, .. } => {
                self.flow_rewrite_expr(a, state);
                self.flow_rewrite_expr(b, state);
            }
            ExprKind::Logical { lhs, rhs, .. } => {
                self.flow_rewrite_expr(lhs, state);
                let mut rhs_state = state.clone();
                self.flow_rewrite_expr(rhs, &mut rhs_state);
                join_state_into(state, &rhs_state, &self.fixed);
            }
            ExprKind::Borrow { mutable, place } => {
                self.flow_rewrite_expr(place, state);
                if *mutable {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::AddrOf { write, place } => {
                self.flow_rewrite_expr(place, state);
                if *write {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
            } => {
                self.flow_rewrite_expr(place, state);
                if let Some(s) = start {
                    self.flow_rewrite_expr(s, state);
                }
                if let Some(en) = end {
                    self.flow_rewrite_expr(en, state);
                }
                if *mutable {
                    Self::poison_place_in(state, &self.fixed, place);
                }
            }
            ExprKind::Assign { place, value, .. } | ExprKind::Replace { place, value } => {
                self.flow_rewrite_expr(place, state);
                self.flow_rewrite_expr(value, state);
                let vp = self.eval_expr_prov(state, value);
                self.flow_assign_update(state, place, vp);
            }
            ExprKind::Swap { left, right } => {
                self.flow_rewrite_expr(left, state);
                self.flow_rewrite_expr(right, state);
                let lp = self.eval_expr_prov(state, left);
                let rp = self.eval_expr_prov(state, right);
                self.flow_assign_update(state, left, rp);
                self.flow_assign_update(state, right, lp);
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
                    self.flow_rewrite_expr(x, state);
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
                self.flow_rewrite_expr(head, state);
                for x in list {
                    self.flow_rewrite_expr(x, state);
                }
            }

            ExprKind::Select { arms } => {
                for arm in arms.iter_mut() {
                    for c in &mut arm.captures {
                        self.flow_rewrite_expr(c, state);
                    }
                }
                let mut merged: Option<Vec<ScopeProv>> = None;
                for arm in arms.iter_mut() {
                    let mut arm_state = state.clone();
                    self.flow_rewrite_expr(&mut arm.handler, &mut arm_state);
                    match &mut merged {
                        None => merged = Some(arm_state),
                        Some(m) => {
                            join_state_into(m, &arm_state, &self.fixed);
                        }
                    }
                }
                if let Some(m) = merged {
                    *state = m;
                }
            }

            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                self.flow_rewrite_expr(cond, state);
                let mut then_state = state.clone();
                let mut else_state = state.clone();
                self.flow_rewrite_expr(then, &mut then_state);
                if let Some(o) = otherwise {
                    self.flow_rewrite_expr(o, &mut else_state);
                }
                join_state_into(&mut then_state, &else_state, &self.fixed);
                *state = then_state;
            }

            ExprKind::Match { scrutinee, arms } => {
                self.flow_rewrite_expr(scrutinee, state);
                let sp = self.eval_expr_prov(state, scrutinee);
                let mut merged: Option<Vec<ScopeProv>> = None;
                for arm in arms.iter_mut() {
                    let mut arm_state = state.clone();
                    if Self::pat_has_mut_ref_binding(&arm.pattern) {
                        Self::poison_place_in(&mut arm_state, &self.fixed, scrutinee);
                    }
                    self.bind_pat_prov_in(&mut arm_state, &arm.pattern, sp, true);
                    for &(orig, gref) in &arm.guard_refs {
                        let op = arm_state
                            .get(orig.0 as usize)
                            .copied()
                            .unwrap_or(ScopeProv::Unknown);
                        Self::set_local_in(&mut arm_state, &self.fixed, gref, op);
                    }
                    if let Some(g) = &mut arm.guard {
                        self.flow_rewrite_expr(g, &mut arm_state);
                    }
                    self.flow_rewrite_expr(&mut arm.body, &mut arm_state);
                    match &mut merged {
                        None => merged = Some(arm_state),
                        Some(m) => {
                            join_state_into(m, &arm_state, &self.fixed);
                        }
                    }
                }
                if let Some(m) = merged {
                    *state = m;
                }
            }

            ExprKind::While { cond, body } => {
                // Uncapped monotonic loop-header fixpoint so loop-carried writes
                // (even across 257+ variable chains!) converge completely before
                // rewriting uses inside the loop.
                let mut header = state.clone();
                loop {
                    let mut iter_state = header.clone();
                    self.flow_simulate_expr(cond, &mut iter_state);
                    self.flow_simulate_expr(body, &mut iter_state);
                    if !join_state_into(&mut header, &iter_state, &self.fixed) {
                        break;
                    }
                }
                let mut cond_state = header.clone();
                self.flow_rewrite_expr(cond, &mut cond_state);
                let mut body_state = cond_state.clone();
                self.flow_rewrite_expr(body, &mut body_state);
                *state = cond_state;
            }

            ExprKind::Loop(body) => {
                let mut header = state.clone();
                loop {
                    let mut iter_state = header.clone();
                    self.flow_simulate_expr(body, &mut iter_state);
                    if !join_state_into(&mut header, &iter_state, &self.fixed) {
                        break;
                    }
                }
                let mut body_state = header.clone();
                self.flow_rewrite_expr(body, &mut body_state);
                *state = header;
            }

            ExprKind::Block(stmts) => {
                for s in stmts {
                    self.flow_rewrite_stmt(s, state);
                }
            }
        }
    }
}
