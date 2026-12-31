//! Unified CFG-based scope provenance analysis and reconciliation on finalized THIR.
//!
//! Replaces ad-hoc recursive AST traversal with a single lightweight control-flow
//! graph (`ProvCfg`) faithful to `build/expr.rs` and `build/builder.rs`:
//! 1. **Exact Control Flow**: `if`/`match`/short-circuit `&&`/`||`, `loop`/`while`,
//!    `break(up)`/`continue(up)` to real loop targets (leaving post-jump dead code
//!    unreachable), `return` and `try` (`!`) early exits, and `defer` executed strictly
//!    on actual scope-exit edges (LIFO, AFTER evaluating block tail / return values).
//! 2. **Uncapped Worklist Convergence**: Forward reaching-definitions worklist over
//!    the height-2 monotonic lattice (`Unassigned < Known(rs) < Unknown`) runs strictly
//!    to fixed point with NO iteration cap.
//! 3. **Clean Separation of Aliasing vs Use-Point Compact Addressing**:
//!    - Flow-sensitive reaching provenance at each `Call` / `ScopeDeref` site sets
//!      exact `Call.scope_args` / `ScopeDeref.arena` (joining across all reachable CFG
//!      instances of a site, including `defer` bodies lowered on multiple exit edges).
//!    - Reachable-CFG monotonic whole-function alias provenance sets
//!      `Call.scope_alias_unknown` so later mutable borrows or conflicting writes
//!      conservatively force `$seq_...` TBAA aliasing without stripping valid earlier
//!      compact arena bases.

use std::collections::{HashMap, VecDeque};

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
        if i < fixed.len() && fixed[i] {
            continue;
        }
        changed |= update_prov(&mut dst[i], src[i]);
    }
    changed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BbId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SlotId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SiteKey(usize);

impl SiteKey {
    fn of(e: &Expr) -> Self {
        Self(std::ptr::from_ref(e) as usize)
    }
}

enum CfgOp<'t> {
    /// Overwrite `dst` with constant `prov` (strong update in forward pass; join in alias pass).
    SetConst { dst: SlotId, prov: ScopeProv },
    /// Overwrite `dst` with `state[src]` (strong update in forward pass; join in alias pass).
    Copy { dst: SlotId, src: SlotId },
    /// Join `state[src]` into `dst`.
    Join { dst: SlotId, src: SlotId },
    /// Mark `lid` conservatively `Unknown` (mutable borrow, projected write, etc.).
    PoisonLocal { lid: LocalId },
    /// Exchange provenance of two direct locals (`swap(a, b)`).
    SwapLocals { a: LocalId, b: LocalId },
    /// Bind pattern `pat` from `src` slot.
    BindPat { pat: &'t Pat, src: SlotId },
    /// Promote `lane_local` provenance to `target` on `ScopeMerge` exit.
    ScopeMergePromote {
        dst: SlotId,
        src: SlotId,
        lane_local: LocalId,
        target: ScopeTarget,
        addr: ScopeAddrSpec,
    },
    /// Record a `Call` site and compute its result provenance into `dst`.
    CallSite {
        key: SiteKey,
        callee: FnRef,
        init_scope_args: &'t [(u32, ScopeTarget, bool)],
        scope_addrs: &'t [ScopeAddrSpec],
        arg_slots: Vec<SlotId>,
        dst: SlotId,
        result_may_carry_scope: bool,
    },
    /// Record a `ScopeDeref` site.
    ScopeDerefSite { key: SiteKey, ptr_slot: SlotId },
}

struct BasicBlock<'t> {
    ops: Vec<CfgOp<'t>>,
    succs: Vec<BbId>,
}

struct LoopFrame {
    break_to: BbId,
    continue_to: Option<BbId>,
    dest: Option<SlotId>,
    defer_depth: usize,
}

#[derive(Default)]
struct CallSiteResult {
    flow_regions: Vec<ScopeProv>,
    alias_regions: Vec<ScopeProv>,
}

pub(super) fn reconcile_thir_scope_provenance<'a>(
    items: &Items<'a>,
    types: &Types,
    thir: &mut ThirFn,
    explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
) {
    reconcile_body(
        items,
        types,
        &thir.locals,
        &thir.params,
        &[],
        explicit_scope_overrides,
        &mut thir.body,
    );

    let empty = HashMap::new();
    for cl in &mut thir.closures {
        reconcile_body(
            items,
            types,
            &cl.locals,
            &cl.params,
            &cl.capture_tys,
            &empty,
            &mut cl.body,
        );
    }
}

fn reconcile_body<'a>(
    items: &Items<'a>,
    types: &Types,
    locals: &[LocalInfo],
    params: &[LocalId],
    capture_tys: &[Ty],
    explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
    body: &mut Expr,
) {
    let (call_results, deref_results) = {
        let mut builder = CfgBuilder::new(
            items,
            types,
            locals,
            params,
            capture_tys,
            explicit_scope_overrides,
        );
        builder.lower_root(body);
        builder.solve()
    };

    writeback_expr(items, body, &call_results, &deref_results);
}

struct CfgBuilder<'c, 'a, 't> {
    items: &'c Items<'a>,
    types: &'c Types,
    locals: &'c [LocalInfo],
    capture_tys: &'c [Ty],
    initial_locals: Vec<ScopeProv>,
    fixed: Vec<bool>,
    blocks: Vec<BasicBlock<'t>>,
    cur: Option<BbId>,
    next_slot: usize,
    /// Lexical defer frames; each frame holds `Stmt::Defer(e)` bodies registered in that block.
    defer_frames: Vec<Vec<&'t Expr>>,
    /// Guard matching `build/builder.rs`: never recursively unwind defers from inside a defer body.
    in_defer_unwind: bool,
    loops: Vec<LoopFrame>,
}

impl<'c, 'a, 't> CfgBuilder<'c, 'a, 't> {
    fn new(
        items: &'c Items<'a>,
        types: &'c Types,
        locals: &'c [LocalInfo],
        params: &[LocalId],
        capture_tys: &'c [Ty],
        explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
    ) -> Self {
        let mut this = Self {
            items,
            types,
            locals,
            capture_tys,
            initial_locals: vec![ScopeProv::Unassigned; locals.len()],
            fixed: vec![false; locals.len()],
            blocks: Vec::new(),
            cur: None,
            next_slot: locals.len(),
            defer_frames: Vec::new(),
            in_defer_unwind: false,
            loops: Vec::new(),
        };
        this.init_locals(params, explicit_scope_overrides);
        let entry = this.new_block();
        this.cur = Some(entry);
        this
    }

    fn init_locals(
        &mut self,
        params: &[LocalId],
        explicit_scope_overrides: &HashMap<LocalId, ResolvedScope>,
    ) {
        for (idx, info) in self.locals.iter().enumerate() {
            let lid = LocalId(idx as u32);
            let ty = self.types.shallow(info.ty);
            if let Some(rs) = self.scope_struct_for_local(lid, ty) {
                self.initial_locals[idx] = ScopeProv::Known(rs);
                self.fixed[idx] = true;
                continue;
            }
            if let Some(rs) = self.scope_from_static_ty(ty) {
                self.initial_locals[idx] = ScopeProv::Known(rs);
                if matches!(rs.target, ScopeTarget::ParamArena(_)) {
                    self.fixed[idx] = true;
                }
                continue;
            }
            if params.contains(&lid) && self.ty_may_carry_scope(ty) {
                self.initial_locals[idx] = ScopeProv::Unknown;
                continue;
            }
            if let Some(&rs) = explicit_scope_overrides.get(&lid) {
                self.initial_locals[idx] = ScopeProv::Known(rs);
            }
        }
    }

    fn new_block(&mut self) -> BbId {
        let id = BbId(self.blocks.len());
        self.blocks.push(BasicBlock {
            ops: Vec::new(),
            succs: Vec::new(),
        });
        id
    }

    fn alloc_slot(&mut self) -> SlotId {
        let id = SlotId(self.next_slot);
        self.next_slot += 1;
        id
    }

    fn local_slot(lid: LocalId) -> SlotId {
        SlotId(lid.0 as usize)
    }

    fn emit(&mut self, op: CfgOp<'t>) {
        if let Some(bb) = self.cur {
            self.blocks[bb.0].ops.push(op);
        }
    }

    fn add_edge(&mut self, from: BbId, to: BbId) {
        let succs = &mut self.blocks[from.0].succs;
        if !succs.contains(&to) {
            succs.push(to);
        }
    }

    fn goto(&mut self, target: BbId) {
        if let Some(bb) = self.cur.take() {
            self.add_edge(bb, target);
        }
    }

    fn enter_defer_frame(&mut self) {
        self.defer_frames.push(Vec::new());
    }

    fn exit_defer_frame(&mut self) {
        let Some(defers) = self.defer_frames.pop() else {
            return;
        };
        if !defers.is_empty() && !self.in_defer_unwind && self.cur.is_some() {
            self.in_defer_unwind = true;
            for d in defers.into_iter().rev() {
                let _ = self.lower_expr(d);
            }
            self.in_defer_unwind = false;
        }
    }

    fn unwind_defers_to(&mut self, target_depth: usize) {
        if self.in_defer_unwind || self.cur.is_none() {
            return;
        }
        let mut pending: Vec<&'t Expr> = Vec::new();
        for frame in self.defer_frames[target_depth..].iter().rev() {
            for &d in frame.iter().rev() {
                pending.push(d);
            }
        }
        if pending.is_empty() {
            return;
        }
        self.in_defer_unwind = true;
        for d in pending {
            if self.cur.is_none() {
                break;
            }
            let _ = self.lower_expr(d);
        }
        self.in_defer_unwind = false;
    }

    fn lower_root(&mut self, body: &'t Expr) {
        self.enter_defer_frame();
        let _ = self.lower_expr(body);
        self.exit_defer_frame();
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
        if let TyData::Union { members, .. } = self.types.data(t).clone() {
            let mut found: Option<ResolvedScope> = None;
            for m in members {
                if let Some(rs) = self.scope_from_static_ty(m) {
                    match found {
                        None => found = Some(rs),
                        Some(prev) if prev == rs => {}
                        Some(_) => return None,
                    }
                }
            }
            return found;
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
        if let TyData::Union { members, .. } = self.types.data(t).clone() {
            let mut found: Option<u32> = None;
            for m in members {
                if let Some(r) = self.param_scope_region(m) {
                    match found {
                        None => found = Some(r),
                        Some(prev) if prev == r => {}
                        Some(_) => return None,
                    }
                }
            }
            return found;
        }
        None
    }

    fn ty_may_carry_scope(&self, ty: Ty) -> bool {
        fn walk(types: &Types, ty: Ty, seen: &mut Vec<Ty>) -> bool {
            let fty = types.shallow(ty);
            if seen.contains(&fty) {
                return false;
            }
            seen.push(fty);
            match types.data(fty) {
                TyData::ScopePtr { .. } => true,
                TyData::Ref { pointee, .. }
                | TyData::Slice(pointee)
                | TyData::Array {
                    element: pointee, ..
                }
                | TyData::Opaque(OpaqueKind::Vec(pointee) | OpaqueKind::VecIntoIter(pointee)) => {
                    walk(types, *pointee, seen)
                }
                TyData::Tuple(elems) | TyData::Union { members: elems, .. } => {
                    elems.iter().any(|&e| walk(types, e, seen))
                }
                TyData::Adt { regions, args, .. } => !(regions.is_empty() && args.is_empty()),
                TyData::ErrorUnion { ok, err } => walk(types, *ok, seen) || walk(types, *err, seen),
                TyData::Unit
                | TyData::Bool
                | TyData::Never
                | TyData::Int(_)
                | TyData::Float(_)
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
                | TyData::ArrayConst { .. }
                | TyData::ConstParam(_)
                | TyData::ConstU32(_)
                | TyData::Type
                | TyData::Var(_)
                | TyData::Error => false,
            }
        }
        walk(self.types, ty, &mut Vec::new())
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

    fn const_slot(&mut self, prov: ScopeProv) -> SlotId {
        let dst = self.alloc_slot();
        self.emit(CfgOp::SetConst { dst, prov });
        dst
    }

    fn default_slot_for_ty(&mut self, ty: Ty) -> SlotId {
        let prov = if self.ty_may_carry_scope(ty) {
            ScopeProv::Unknown
        } else {
            ScopeProv::Unassigned
        };
        self.const_slot(prov)
    }

    fn lower_stmt(&mut self, s: &'t Stmt) -> Option<SlotId> {
        match s {
            Stmt::Let { pattern, init } => {
                let init_slot = self.lower_expr(init);
                if Self::pat_has_mut_ref_binding(pattern)
                    && let Some(lid) = Self::root_direct_local(init)
                {
                    self.emit(CfgOp::PoisonLocal { lid });
                }
                self.emit(CfgOp::BindPat {
                    pat: pattern,
                    src: init_slot,
                });
                None
            }
            Stmt::Expr(e) => Some(self.lower_expr(e)),
            Stmt::Defer(e) => {
                if let Some(frame) = self.defer_frames.last_mut() {
                    frame.push(e);
                }
                None
            }
        }
    }

    fn lower_expr(&mut self, e: &'t Expr) -> SlotId {
        match &e.kind {
            ExprKind::Local(lid) => Self::local_slot(*lid),

            ExprKind::Capture(idx) => {
                let prov = if let Some(&cty) = self.capture_tys.get(*idx as usize)
                    && let Some(rs) = self.scope_from_static_ty(cty)
                {
                    ScopeProv::Known(rs)
                } else if self.ty_may_carry_scope(e.ty) {
                    ScopeProv::Unknown
                } else {
                    ScopeProv::Unassigned
                };
                self.const_slot(prov)
            }

            ExprKind::ScopePlace {
                target,
                addr,
                value,
            }
            | ExprKind::ScopeTryPlace {
                target,
                addr,
                value,
            } => {
                let _ = self.lower_expr(value);
                let region = match target {
                    ScopeTarget::ParamArena(r) => Some(*r),
                    ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
                };
                self.const_slot(ScopeProv::Known(ResolvedScope {
                    target: *target,
                    region,
                    addr: *addr,
                }))
            }

            ExprKind::Field { base, adt, .. } => {
                let base_slot = self.lower_expr(base);
                if let Some(addr) = self.items.adt(*adt).scope_addr {
                    if let ExprKind::Local(lid) = base.kind {
                        return self.const_slot(ScopeProv::Known(ResolvedScope {
                            target: ScopeTarget::StructLocal {
                                local: lid,
                                adt: *adt,
                                is_ref: false,
                            },
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        }));
                    }
                    if let ExprKind::Deref(inner) = &base.kind
                        && let ExprKind::Local(lid) = inner.kind
                    {
                        return self.const_slot(ScopeProv::Known(ResolvedScope {
                            target: ScopeTarget::StructLocal {
                                local: lid,
                                adt: *adt,
                                is_ref: true,
                            },
                            region: None,
                            addr: ScopeAddrSpec::Concrete(addr),
                        }));
                    }
                }
                base_slot
            }

            ExprKind::ScopeDeref { ptr, .. } => {
                let ptr_slot = self.lower_expr(ptr);
                self.emit(CfgOp::ScopeDerefSite {
                    key: SiteKey::of(e),
                    ptr_slot,
                });
                ptr_slot
            }

            ExprKind::Deref(inner) | ExprKind::UnsizeDyn { expr: inner, .. } => {
                self.lower_expr(inner)
            }

            ExprKind::UnsafeBlock(inner)
            | ExprKind::SyncBlock(inner)
            | ExprKind::SerialBlock { body: inner, .. }
            | ExprKind::ForClose { body: inner, .. } => {
                self.enter_defer_frame();
                let val = self.lower_expr(inner);
                let res = self.alloc_slot();
                self.emit(CfgOp::Copy { dst: res, src: val });
                self.exit_defer_frame();
                res
            }

            ExprKind::ScopeMerge {
                target,
                lane_local,
                addr,
                body,
            } => {
                self.enter_defer_frame();
                let inner_slot = self.lower_expr(body);
                let dst = self.alloc_slot();
                self.emit(CfgOp::ScopeMergePromote {
                    dst,
                    src: inner_slot,
                    lane_local: *lane_local,
                    target: *target,
                    addr: *addr,
                });
                self.exit_defer_frame();
                dst
            }

            ExprKind::Try(inner) => {
                let inner_slot = self.lower_expr(inner);
                if let Some(cur) = self.cur {
                    let ok_bb = self.new_block();
                    let err_bb = self.new_block();
                    self.add_edge(cur, ok_bb);
                    self.add_edge(cur, err_bb);
                    // Error arm: unwind all defers down to function exit and terminate.
                    self.cur = Some(err_bb);
                    self.unwind_defers_to(0);
                    self.cur = None;
                    // Success arm continues with the unwrapped provenance.
                    self.cur = Some(ok_bb);
                }
                inner_slot
            }

            ExprKind::Call {
                callee,
                scope_args,
                scope_addrs,
                args,
                ..
            } => {
                let mut arg_slots = Vec::with_capacity(args.len());
                for a in args {
                    arg_slots.push(self.lower_expr(a));
                }
                let dst = self.alloc_slot();
                self.emit(CfgOp::CallSite {
                    key: SiteKey::of(e),
                    callee: *callee,
                    init_scope_args: scope_args,
                    scope_addrs,
                    arg_slots,
                    dst,
                    result_may_carry_scope: self.ty_may_carry_scope(e.ty),
                });
                dst
            }

            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 0,
                ..
            } => self.const_slot(ScopeProv::Unassigned),

            ExprKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => {
                let mut out = None;
                for f in fields {
                    let s = self.lower_expr(f);
                    if out.is_none() {
                        out = Some(s);
                    }
                }
                out.unwrap_or_else(|| self.const_slot(ScopeProv::Unassigned))
            }

            ExprKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let dst = self.const_slot(ScopeProv::Unassigned);
                for f in fields {
                    let fs = self.lower_expr(f);
                    if self.ty_may_carry_scope(f.ty) {
                        self.emit(CfgOp::Join { dst, src: fs });
                    }
                }
                dst
            }

            ExprKind::Tuple(fields) => {
                let dst = self.const_slot(ScopeProv::Unassigned);
                let mut any_scope = false;
                for f in fields {
                    let fs = self.lower_expr(f);
                    if self.ty_may_carry_scope(f.ty) {
                        self.emit(CfgOp::Join { dst, src: fs });
                        any_scope = true;
                    }
                }
                if any_scope {
                    dst
                } else {
                    self.default_slot_for_ty(e.ty)
                }
            }

            ExprKind::Adt { fields, .. } | ExprKind::Array(fields) => {
                for f in fields {
                    let _ = self.lower_expr(f);
                }
                self.default_slot_for_ty(e.ty)
            }
            ExprKind::ArrayRepeat(item) => {
                let _ = self.lower_expr(item);
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::Block(stmts) => {
                self.enter_defer_frame();
                let mut last_slot = None;
                for s in stmts {
                    last_slot = self.lower_stmt(s);
                }
                // Capture tail expression value BEFORE executing block-exit `defer`s
                // (matches `build/expr.rs:1636-1658`).
                let res = self.alloc_slot();
                if let Some(src) = last_slot {
                    self.emit(CfgOp::Copy { dst: res, src });
                } else {
                    self.emit(CfgOp::SetConst {
                        dst: res,
                        prov: ScopeProv::Unassigned,
                    });
                }
                self.exit_defer_frame();
                res
            }

            ExprKind::If {
                cond,
                then,
                otherwise,
            } => {
                let _ = self.lower_expr(cond);
                let res = self.alloc_slot();
                if let Some(cond_bb) = self.cur {
                    let then_bb = self.new_block();
                    let else_bb = self.new_block();
                    let join_bb = self.new_block();
                    self.add_edge(cond_bb, then_bb);
                    self.add_edge(cond_bb, else_bb);

                    self.cur = Some(then_bb);
                    let tv = self.lower_expr(then);
                    if self.cur.is_some() && !self.types.is_never(then.ty) {
                        self.emit(CfgOp::Copy { dst: res, src: tv });
                        self.goto(join_bb);
                    } else {
                        self.cur = None;
                    }

                    self.cur = Some(else_bb);
                    if let Some(o) = otherwise {
                        let ev = self.lower_expr(o);
                        if self.cur.is_some() && !self.types.is_never(o.ty) {
                            self.emit(CfgOp::Copy { dst: res, src: ev });
                            self.goto(join_bb);
                        } else {
                            self.cur = None;
                        }
                    } else {
                        self.emit(CfgOp::SetConst {
                            dst: res,
                            prov: ScopeProv::Unassigned,
                        });
                        self.goto(join_bb);
                    }

                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&join_bb)) {
                        Some(join_bb)
                    } else {
                        None
                    };
                }
                res
            }

            ExprKind::Match { scrutinee, arms } => {
                let scrut_slot = self.lower_expr(scrutinee);
                let scrut_root = Self::root_direct_local(scrutinee);
                let res = self.alloc_slot();
                if let Some(dispatch_bb) = self.cur {
                    let join_bb = self.new_block();
                    let mut test_bb = dispatch_bb;
                    for (i, arm) in arms.iter().enumerate() {
                        let arm_bb = self.new_block();
                        self.add_edge(test_bb, arm_bb);
                        let next_test_bb = if i + 1 < arms.len() {
                            let nb = self.new_block();
                            self.add_edge(test_bb, nb);
                            Some(nb)
                        } else {
                            None
                        };

                        self.cur = Some(arm_bb);
                        self.enter_defer_frame();
                        self.emit(CfgOp::BindPat {
                            pat: &arm.pattern,
                            src: scrut_slot,
                        });
                        for &(pat_lid, guard_lid) in &arm.guard_refs {
                            self.emit(CfgOp::Copy {
                                dst: Self::local_slot(guard_lid),
                                src: Self::local_slot(pat_lid),
                            });
                        }
                        if let Some(g) = &arm.guard {
                            let _ = self.lower_expr(g);
                            if let Some(after_g) = self.cur {
                                if let Some(nb) = next_test_bb {
                                    self.add_edge(after_g, nb);
                                }
                                let body_bb = self.new_block();
                                self.add_edge(after_g, body_bb);
                                self.cur = Some(body_bb);
                            }
                        }
                        if Self::pat_has_mut_ref_binding(&arm.pattern)
                            && let Some(lid) = scrut_root
                        {
                            self.emit(CfgOp::PoisonLocal { lid });
                        }
                        let av = self.lower_expr(&arm.body);
                        if self.cur.is_some() && !self.types.is_never(arm.body.ty) {
                            self.emit(CfgOp::Copy { dst: res, src: av });
                            self.exit_defer_frame();
                            self.goto(join_bb);
                        } else {
                            self.defer_frames.pop();
                            self.cur = None;
                        }

                        if let Some(nb) = next_test_bb {
                            test_bb = nb;
                        }
                    }
                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&join_bb)) {
                        Some(join_bb)
                    } else {
                        None
                    };
                }
                res
            }

            ExprKind::Logical { lhs, rhs, .. } => {
                let _ = self.lower_expr(lhs);
                if let Some(lhs_bb) = self.cur {
                    let rhs_bb = self.new_block();
                    let join_bb = self.new_block();
                    self.add_edge(lhs_bb, rhs_bb);
                    self.add_edge(lhs_bb, join_bb);
                    self.cur = Some(rhs_bb);
                    let _ = self.lower_expr(rhs);
                    self.goto(join_bb);
                    self.cur = Some(join_bb);
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::LabeledBlock(body) => {
                let res = self.const_slot(ScopeProv::Unassigned);
                if self.cur.is_some() {
                    let exit = self.new_block();
                    self.loops.push(LoopFrame {
                        break_to: exit,
                        continue_to: None,
                        dest: Some(res),
                        defer_depth: self.defer_frames.len(),
                    });
                    let bv = self.lower_expr(body);
                    if self.cur.is_some() && !self.types.is_never(body.ty) {
                        self.emit(CfgOp::Copy { dst: res, src: bv });
                    }
                    self.loops.pop();
                    self.goto(exit);
                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&exit)) {
                        Some(exit)
                    } else {
                        None
                    };
                }
                res
            }

            ExprKind::Loop(body) => {
                let res = self.const_slot(ScopeProv::Unassigned);
                if self.cur.is_some() {
                    let head = self.new_block();
                    let exit = self.new_block();
                    self.goto(head);
                    self.cur = Some(head);
                    self.loops.push(LoopFrame {
                        break_to: exit,
                        continue_to: Some(head),
                        dest: Some(res),
                        defer_depth: self.defer_frames.len(),
                    });
                    self.enter_defer_frame();
                    let _ = self.lower_expr(body);
                    self.exit_defer_frame();
                    self.loops.pop();
                    self.goto(head);
                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&exit)) {
                        Some(exit)
                    } else {
                        None
                    };
                }
                res
            }

            ExprKind::While { cond, body } => {
                if self.cur.is_some() {
                    let head = self.new_block();
                    let body_bb = self.new_block();
                    let exit = self.new_block();
                    self.goto(head);
                    self.cur = Some(head);
                    let _ = self.lower_expr(cond);
                    if let Some(cond_end) = self.cur {
                        self.add_edge(cond_end, body_bb);
                        self.add_edge(cond_end, exit);
                    }
                    self.cur = Some(body_bb);
                    self.loops.push(LoopFrame {
                        break_to: exit,
                        continue_to: Some(head),
                        dest: None,
                        defer_depth: self.defer_frames.len(),
                    });
                    self.enter_defer_frame();
                    let _ = self.lower_expr(body);
                    self.exit_defer_frame();
                    self.loops.pop();
                    self.goto(head);
                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&exit)) {
                        Some(exit)
                    } else {
                        None
                    };
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Break(up, val_opt) => {
                if let Some(idx) = self.loops.len().checked_sub(1 + *up) {
                    let (depth, target, dest) = (
                        self.loops[idx].defer_depth,
                        self.loops[idx].break_to,
                        self.loops[idx].dest,
                    );
                    if let Some(v) = val_opt {
                        let vs = self.lower_expr(v);
                        if let Some(dst) = dest
                            && self.cur.is_some()
                        {
                            self.emit(CfgOp::Copy { dst, src: vs });
                        }
                    }
                    self.unwind_defers_to(depth);
                    self.goto(target);
                } else {
                    self.cur = None;
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Continue(up) => {
                if let Some(idx) = self.loops.len().checked_sub(1 + *up)
                    && let Some(target) = self.loops[idx].continue_to
                {
                    let depth = self.loops[idx].defer_depth;
                    self.unwind_defers_to(depth);
                    self.goto(target);
                } else {
                    self.cur = None;
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Return(opt) => {
                // Evaluate return expression BEFORE executing function-exit `defer`s
                // (matches `build/expr.rs:2180-2201`).
                if let Some(v) = opt {
                    let _ = self.lower_expr(v);
                }
                self.unwind_defers_to(0);
                self.cur = None;
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Trap => {
                self.cur = None;
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Assign { place, op, value } => {
                if let ExprKind::Local(lid) = &place.kind
                    && op.is_none()
                {
                    let val_slot = self.lower_expr(value);
                    self.emit(CfgOp::Copy {
                        dst: Self::local_slot(*lid),
                        src: val_slot,
                    });
                } else {
                    let _ = self.lower_expr(place);
                    let _ = self.lower_expr(value);
                    if let Some(lid) = Self::root_direct_local(place) {
                        self.emit(CfgOp::PoisonLocal { lid });
                    }
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Swap { left, right } => {
                if let (ExprKind::Local(a), ExprKind::Local(b)) = (&left.kind, &right.kind) {
                    self.emit(CfgOp::SwapLocals { a: *a, b: *b });
                } else {
                    let _ = self.lower_expr(left);
                    let _ = self.lower_expr(right);
                    if let Some(lid) = Self::root_direct_local(left) {
                        self.emit(CfgOp::PoisonLocal { lid });
                    }
                    if let Some(lid) = Self::root_direct_local(right) {
                        self.emit(CfgOp::PoisonLocal { lid });
                    }
                }
                self.const_slot(ScopeProv::Unassigned)
            }

            ExprKind::Replace { place, value } => {
                if let ExprKind::Local(lid) = &place.kind {
                    let old_slot = self.alloc_slot();
                    self.emit(CfgOp::Copy {
                        dst: old_slot,
                        src: Self::local_slot(*lid),
                    });
                    let val_slot = self.lower_expr(value);
                    self.emit(CfgOp::Copy {
                        dst: Self::local_slot(*lid),
                        src: val_slot,
                    });
                    old_slot
                } else {
                    let _ = self.lower_expr(place);
                    let _ = self.lower_expr(value);
                    if let Some(lid) = Self::root_direct_local(place) {
                        self.emit(CfgOp::PoisonLocal { lid });
                    }
                    self.default_slot_for_ty(e.ty)
                }
            }

            ExprKind::Borrow { mutable, place, .. } => {
                let slot = self.lower_expr(place);
                if *mutable {
                    if let Some(lid) = Self::root_direct_local(place) {
                        self.emit(CfgOp::PoisonLocal { lid });
                    }
                    self.default_slot_for_ty(e.ty)
                } else if self.ty_may_carry_scope(place.ty) {
                    slot
                } else {
                    self.default_slot_for_ty(e.ty)
                }
            }

            ExprKind::AddrOf { write, place } => {
                let _ = self.lower_expr(place);
                if *write && let Some(lid) = Self::root_direct_local(place) {
                    self.emit(CfgOp::PoisonLocal { lid });
                }
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::SliceBorrow {
                mutable,
                place,
                start,
                end,
                ..
            } => {
                let _ = self.lower_expr(place);
                if let Some(s) = start {
                    let _ = self.lower_expr(s);
                }
                if let Some(en) = end {
                    let _ = self.lower_expr(en);
                }
                if *mutable && let Some(lid) = Self::root_direct_local(place) {
                    self.emit(CfgOp::PoisonLocal { lid });
                }
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::Select { arms } => {
                for arm in arms {
                    for c in &arm.captures {
                        let _ = self.lower_expr(c);
                    }
                }
                let res = self.alloc_slot();
                if let Some(dispatch_bb) = self.cur {
                    let join_bb = self.new_block();
                    for arm in arms {
                        let arm_bb = self.new_block();
                        self.add_edge(dispatch_bb, arm_bb);
                        self.cur = Some(arm_bb);
                        self.enter_defer_frame();
                        let cand_slot = self.default_slot_for_ty(arm.cand_ty);
                        self.emit(CfgOp::BindPat {
                            pat: &arm.pat,
                            src: cand_slot,
                        });
                        let hv = self.lower_expr(&arm.handler);
                        if self.cur.is_some() && !self.types.is_never(arm.handler.ty) {
                            self.emit(CfgOp::Copy { dst: res, src: hv });
                            self.exit_defer_frame();
                            self.goto(join_bb);
                        } else {
                            self.defer_frames.pop();
                            self.cur = None;
                        }
                    }
                    self.cur = if self.blocks.iter().any(|b| b.succs.contains(&join_bb)) {
                        Some(join_bb)
                    } else {
                        None
                    };
                }
                res
            }

            ExprKind::Lit(_)
            | ExprKind::ConstGeneric(_)
            | ExprKind::StaticUtf(_)
            | ExprKind::ScopeArenaNew { .. }
            | ExprKind::ScopeArenaReset { .. }
            | ExprKind::PoolNew
            | ExprKind::TaskScopeNew
            | ExprKind::FnRef { .. }
            | ExprKind::ForeignRef(_)
            | ExprKind::ClosureFnRef(_) => self.default_slot_for_ty(e.ty),

            ExprKind::TupleField { base: x, .. } => {
                let slot = self.lower_expr(x);
                if self.ty_may_carry_scope(e.ty) {
                    slot
                } else {
                    self.default_slot_for_ty(e.ty)
                }
            }

            ExprKind::UnionInject { value: x } => {
                let slot = self.lower_expr(x);
                if self.ty_may_carry_scope(x.ty) {
                    slot
                } else {
                    self.const_slot(ScopeProv::Unassigned)
                }
            }

            ExprKind::PoolLen { pool: x }
            | ExprKind::CellNew { value: x }
            | ExprKind::CellGet { cell: x }
            | ExprKind::PtrCast { operand: x }
            | ExprKind::TaskWait(x)
            | ExprKind::TaskCancel(x)
            | ExprKind::Len(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Convert { operand: x }
            | ExprKind::ErrorInject { value: x, .. }
            | ExprKind::CtEval(x) => {
                let _ = self.lower_expr(x);
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::TaskTryReserve { group: opt, .. } => {
                if let Some(x) = opt {
                    let _ = self.lower_expr(x);
                }
                self.default_slot_for_ty(e.ty)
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
                let _ = self.lower_expr(a);
                let _ = self.lower_expr(b);
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::Intrinsic { op, args } => {
                use zil_ir::body::IntrinsicOp as I;
                match op {
                    I::VecNew => self.const_slot(ScopeProv::Unassigned),
                    I::VecPush | I::VecTryPush => {
                        let vec_target = match args.first() {
                            Some(Expr {
                                kind: ExprKind::Borrow { place, .. },
                                ..
                            }) => {
                                let _ = self.lower_expr(place);
                                Some(place.as_ref())
                            }
                            Some(other) => {
                                let _ = self.lower_expr(other);
                                None
                            }
                            None => None,
                        };
                        let val_slot = args.get(1).map(|a| self.lower_expr(a));
                        for extra in args.iter().skip(2) {
                            let _ = self.lower_expr(extra);
                        }
                        if let (Some(vp), Some(vs)) = (vec_target, val_slot) {
                            if let ExprKind::Local(lid) = &vp.kind {
                                self.emit(CfgOp::Join {
                                    dst: SlotId(lid.0 as usize),
                                    src: vs,
                                });
                            } else if let Some(lid) = Self::root_direct_local(vp) {
                                self.emit(CfgOp::PoisonLocal { lid });
                            }
                        }
                        self.default_slot_for_ty(e.ty)
                    }
                    I::VecReserve | I::VecTruncate | I::VecLen | I::VecCapacity => {
                        if let Some(a0) = args.first() {
                            if let ExprKind::Borrow { place, .. } = &a0.kind {
                                let _ = self.lower_expr(place);
                            } else {
                                let _ = self.lower_expr(a0);
                            }
                        }
                        for extra in args.iter().skip(1) {
                            let _ = self.lower_expr(extra);
                        }
                        self.default_slot_for_ty(e.ty)
                    }
                    I::VecBorrow { .. }
                    | I::VecPop
                    | I::VecSlice { .. }
                    | I::VecIntoIter
                    | I::VecIntoIterNext => {
                        let vec_slot = args.first().map(|a0| {
                            if let ExprKind::Borrow { place, .. } = &a0.kind {
                                self.lower_expr(place)
                            } else {
                                self.lower_expr(a0)
                            }
                        });
                        for extra in args.iter().skip(1) {
                            let _ = self.lower_expr(extra);
                        }
                        if let Some(vs) = vec_slot
                            && self.ty_may_carry_scope(e.ty)
                        {
                            vs
                        } else {
                            self.default_slot_for_ty(e.ty)
                        }
                    }
                    I::MutexCreate
                    | I::MutexLock
                    | I::MutexValue
                    | I::MutexUnlock
                    | I::SyncLoad
                    | I::SyncStore
                    | I::SyncFetchAdd
                    | I::SyncCompareExchange
                    | I::BoxDynCreate
                    | I::SyncInit
                    | I::ScopedCallback
                    | I::SyncLoadOrdered(_)
                    | I::SyncStoreOrdered(_)
                    | I::SyncFetchAddOrdered(_)
                    | I::SyncExchangeOrdered(_)
                    | I::SyncCompareExchangeOrdered { .. }
                    | I::CNull
                    | I::CCallback
                    | I::ScopeArenaNew { .. }
                    | I::ScopeArenaReset
                    | I::ScopePlace { .. }
                    | I::ScopeTryPlace { .. }
                    | I::PoolNew
                    | I::PoolPut
                    | I::PoolGet { .. }
                    | I::PoolRemove
                    | I::PoolLen
                    | I::ScopeMergeBegin { .. }
                    | I::ScopeMergeCommit { .. }
                    | I::ScopeMergeRollback { .. }
                    | I::CellNew
                    | I::CellGet
                    | I::CellSet
                    | I::CellReplace
                    | I::YieldNow
                    | I::VecIntoIterLen
                    | I::TaskScopeNew
                    | I::TaskScopeWait
                    | I::TaskScopeCancelWait
                    | I::GoSpawn
                    | I::TaskWait
                    | I::TaskCancel
                    | I::SelectRace
                    | I::AsyncIsCancelled
                    | I::TaskIsReady
                    | I::AsyncBlocking
                    | I::TaskGroupNew
                    | I::TaskGroupCapacity
                    | I::TaskGroupAvailable
                    | I::TaskTryReserve
                    | I::TaskReserveStart
                    | I::AsyncSleepUntil
                    | I::AsyncWaitI32
                    | I::AsyncWakeI32
                    | I::AsyncWaitI64
                    | I::AsyncWakeI64
                    | I::AsyncTaskScopeEpoch
                    | I::AsyncWaitTaskScope
                    | I::AsyncIoWait
                    | I::AsyncIoClose
                    | I::TryJoin
                    | I::SerialExecNew => {
                        for x in args {
                            let _ = self.lower_expr(x);
                        }
                        self.default_slot_for_ty(e.ty)
                    }
                }
            }

            ExprKind::Closure { captures, .. }
            | ExprKind::Go { captures, .. }
            | ExprKind::TraitCall { args: captures, .. }
            | ExprKind::ForeignCall { args: captures, .. } => {
                for x in captures {
                    let _ = self.lower_expr(x);
                }
                self.default_slot_for_ty(e.ty)
            }

            ExprKind::IndirectCall { callee: head, args }
            | ExprKind::ClosureCall {
                closure: head,
                args,
                ..
            }
            | ExprKind::DynCall {
                object: head, args, ..
            }
            | ExprKind::TaskReserveStart {
                reservation: head,
                captures: args,
                ..
            } => {
                let _ = self.lower_expr(head);
                for x in args {
                    let _ = self.lower_expr(x);
                }
                self.default_slot_for_ty(e.ty)
            }
        }
    }

    fn eval_call_region_in(
        &self,
        state: &[ScopeProv],
        callee: FnRef,
        init_scope_args: &[(u32, ScopeTarget, bool)],
        scope_addrs: &[ScopeAddrSpec],
        arg_slots: &[SlotId],
        r_idx: u32,
    ) -> (bool, ScopeProv) {
        let decl = self.items.func(callee);
        let mut saw_param = false;
        let mut joined = ScopeProv::Unassigned;
        for (p, &arg_slot) in decl.params.iter().zip(arg_slots.iter()) {
            if self.param_scope_region(p.ty) == Some(r_idx) {
                saw_param = true;
                joined = join_prov(joined, state[arg_slot.0]);
            }
        }
        if saw_param && joined != ScopeProv::Unassigned {
            return (true, joined);
        }
        if let Some(&(_, target, _)) = init_scope_args.iter().find(|(r, _, _)| *r == r_idx) {
            let addr = scope_addrs
                .get(r_idx as usize)
                .copied()
                .unwrap_or(ScopeAddrSpec::NATIVE);
            let region = match target {
                ScopeTarget::ParamArena(r) => Some(r),
                ScopeTarget::LocalArena(_) | ScopeTarget::StructLocal { .. } => None,
            };
            return (
                saw_param,
                ScopeProv::Known(ResolvedScope {
                    target,
                    region,
                    addr,
                }),
            );
        }
        (
            saw_param,
            if saw_param {
                ScopeProv::Unassigned
            } else {
                ScopeProv::Unknown
            },
        )
    }

    fn bind_pat_in(
        &self,
        state: &mut [ScopeProv],
        pat: &Pat,
        incoming: ScopeProv,
        strong_update: bool,
    ) -> bool {
        match &pat.kind {
            PatKind::Wild | PatKind::Lit(_) => false,
            PatKind::Binding(lid) | PatKind::RefBinding { local: lid, .. } => {
                let idx = lid.0 as usize;
                if idx >= state.len() || (idx < self.fixed.len() && self.fixed[idx]) {
                    return false;
                }
                if strong_update {
                    if incoming != ScopeProv::Unassigned && state[idx] != incoming {
                        state[idx] = incoming;
                        true
                    } else {
                        false
                    }
                } else {
                    update_prov(&mut state[idx], incoming)
                }
            }
            PatKind::Deref(inner) | PatKind::ErrorArm { ok: true, inner } => {
                self.bind_pat_in(state, inner, incoming, strong_update)
            }
            PatKind::UnionArm { member_ty, inner } => {
                let arm_incoming = if let Some(rs) = self.scope_from_static_ty(*member_ty) {
                    ScopeProv::Known(rs)
                } else {
                    incoming
                };
                self.bind_pat_in(state, inner, arm_incoming, strong_update)
            }
            PatKind::ErrorArm { ok: false, inner } => {
                self.bind_pat_in(state, inner, ScopeProv::Unknown, strong_update)
            }
            PatKind::Adt {
                adt: AdtRef(0),
                variant: 1,
                fields,
                ..
            } => fields
                .first()
                .is_some_and(|inner| self.bind_pat_in(state, inner, incoming, strong_update)),
            PatKind::Adt { adt, fields, .. }
                if *adt != AdtRef(0) && self.items.adt(*adt).region_params == 1 =>
            {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_in(state, f, incoming, strong_update);
                    }
                }
                changed
            }
            PatKind::Adt { fields, .. } | PatKind::Tuple(fields) => {
                let mut changed = false;
                for f in fields {
                    if self.ty_may_carry_scope(f.ty) {
                        changed |= self.bind_pat_in(state, f, ScopeProv::Unknown, strong_update);
                    }
                }
                changed
            }
        }
    }

    fn apply_op(&self, op: &CfgOp<'t>, state: &mut [ScopeProv], strong_update: bool) -> bool {
        match op {
            CfgOp::SetConst { dst, prov } => {
                let idx = dst.0;
                if idx < self.fixed.len() && self.fixed[idx] {
                    return false;
                }
                if strong_update {
                    if state[idx] != *prov {
                        state[idx] = *prov;
                        true
                    } else {
                        false
                    }
                } else {
                    update_prov(&mut state[idx], *prov)
                }
            }
            CfgOp::Copy { dst, src } => {
                let idx = dst.0;
                if idx < self.fixed.len() && self.fixed[idx] {
                    return false;
                }
                let val = state[src.0];
                if strong_update {
                    if state[idx] != val {
                        state[idx] = val;
                        true
                    } else {
                        false
                    }
                } else {
                    update_prov(&mut state[idx], val)
                }
            }
            CfgOp::Join { dst, src } => {
                let idx = dst.0;
                if idx < self.fixed.len() && self.fixed[idx] {
                    return false;
                }
                let val = state[src.0];
                update_prov(&mut state[idx], val)
            }
            CfgOp::PoisonLocal { lid } => {
                let idx = lid.0 as usize;
                if idx >= state.len() || (idx < self.fixed.len() && self.fixed[idx]) {
                    return false;
                }
                update_prov(&mut state[idx], ScopeProv::Unknown)
            }
            CfgOp::SwapLocals { a, b } => {
                let ai = a.0 as usize;
                let bi = b.0 as usize;
                if ai >= state.len() || bi >= state.len() {
                    return false;
                }
                let av = state[ai];
                let bv = state[bi];
                if strong_update {
                    let mut changed = false;
                    if !(ai < self.fixed.len() && self.fixed[ai]) && state[ai] != bv {
                        state[ai] = bv;
                        changed = true;
                    }
                    if !(bi < self.fixed.len() && self.fixed[bi]) && state[bi] != av {
                        state[bi] = av;
                        changed = true;
                    }
                    changed
                } else {
                    let mut changed = false;
                    if !(ai < self.fixed.len() && self.fixed[ai]) {
                        changed |= update_prov(&mut state[ai], bv);
                    }
                    if !(bi < self.fixed.len() && self.fixed[bi]) {
                        changed |= update_prov(&mut state[bi], av);
                    }
                    changed
                }
            }
            CfgOp::BindPat { pat, src } => {
                let val = state[src.0];
                self.bind_pat_in(state, pat, val, strong_update)
            }
            CfgOp::ScopeMergePromote {
                dst,
                src,
                lane_local,
                target,
                addr,
            } => {
                let inner = state[src.0];
                let promoted = if let ScopeProv::Known(rs) = inner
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
                };
                if strong_update {
                    if state[dst.0] != promoted {
                        state[dst.0] = promoted;
                        true
                    } else {
                        false
                    }
                } else {
                    update_prov(&mut state[dst.0], promoted)
                }
            }
            CfgOp::CallSite {
                callee,
                init_scope_args,
                scope_addrs,
                arg_slots,
                dst,
                result_may_carry_scope,
                ..
            } => {
                let res_prov = if let Some(r_idx) = self.items.func(*callee).result_scope_param {
                    self.eval_call_region_in(
                        state,
                        *callee,
                        init_scope_args,
                        scope_addrs,
                        arg_slots,
                        r_idx,
                    )
                    .1
                } else if *result_may_carry_scope {
                    ScopeProv::Unknown
                } else {
                    ScopeProv::Unassigned
                };
                if strong_update {
                    if state[dst.0] != res_prov {
                        state[dst.0] = res_prov;
                        true
                    } else {
                        false
                    }
                } else {
                    update_prov(&mut state[dst.0], res_prov)
                }
            }
            CfgOp::ScopeDerefSite { .. } => false,
        }
    }

    fn solve(
        self,
    ) -> (
        HashMap<SiteKey, CallSiteResult>,
        HashMap<SiteKey, ScopeProv>,
    ) {
        let num_bbs = self.blocks.len();
        let num_slots = self.next_slot;
        let mut init_state = vec![ScopeProv::Unassigned; num_slots];
        init_state[..self.initial_locals.len()].copy_from_slice(&self.initial_locals);

        // --------------------------------------------------------------------
        // Phase 1 (Forward CFG Worklist): Exact flow-sensitive reaching provenance.
        // Monotonic lattice has height 2 per slot (`Unassigned < Known < Unknown`),
        // so the FIFO worklist converges strictly without any iteration cap.
        // --------------------------------------------------------------------
        let mut reachable = vec![false; num_bbs];
        let mut in_state: Vec<Vec<ScopeProv>> =
            vec![vec![ScopeProv::Unassigned; num_slots]; num_bbs];
        let mut in_queue = vec![false; num_bbs];
        let mut worklist = VecDeque::new();

        reachable[0] = true;
        in_state[0].clone_from(&init_state);
        in_queue[0] = true;
        worklist.push_back(BbId(0));

        let mut scratch = vec![ScopeProv::Unassigned; num_slots];
        while let Some(bb) = worklist.pop_front() {
            in_queue[bb.0] = false;
            scratch.clone_from(&in_state[bb.0]);
            for op in &self.blocks[bb.0].ops {
                self.apply_op(op, &mut scratch, true);
            }
            for &succ in &self.blocks[bb.0].succs {
                let newly_reached = !reachable[succ.0];
                let changed = if newly_reached {
                    reachable[succ.0] = true;
                    in_state[succ.0].clone_from(&scratch);
                    true
                } else {
                    join_state_into(&mut in_state[succ.0], &scratch, &self.fixed)
                };
                if changed && !in_queue[succ.0] {
                    in_queue[succ.0] = true;
                    worklist.push_back(succ);
                }
            }
        }

        // --------------------------------------------------------------------
        // Phase 2 (Reachable-CFG Monotonic Alias Fixpoint):
        // Runs over the exact same CFG ops in reachable blocks (zero duplicate
        // AST walker!) in join-only mode to derive conservative whole-function
        // alias provenance (`Call.scope_alias_unknown`).
        // --------------------------------------------------------------------
        let mut alias_state = init_state;
        loop {
            let mut changed = false;
            for (bb_idx, block) in self.blocks.iter().enumerate() {
                if !reachable[bb_idx] {
                    continue;
                }
                for op in &block.ops {
                    changed |= self.apply_op(op, &mut alias_state, false);
                }
            }
            if !changed {
                break;
            }
        }

        // --------------------------------------------------------------------
        // Phase 3 (Site Collection):
        // Replay each reachable block ONCE from its converged `in_state[bb]` and
        // join across all reachable CFG occurrences of every `Call` / `ScopeDeref`
        // site (handling `defer` bodies lowered onto multiple exit edges soundly).
        // --------------------------------------------------------------------
        let mut call_results: HashMap<SiteKey, CallSiteResult> = HashMap::new();
        let mut deref_results: HashMap<SiteKey, ScopeProv> = HashMap::new();

        for (bb_idx, block) in self.blocks.iter().enumerate() {
            if !reachable[bb_idx] {
                continue;
            }
            scratch.clone_from(&in_state[bb_idx]);
            for op in &block.ops {
                match op {
                    CfgOp::CallSite {
                        key,
                        callee,
                        init_scope_args,
                        scope_addrs,
                        arg_slots,
                        ..
                    } => {
                        let region_count = self.items.func(*callee).region_params.len();
                        let entry = call_results.entry(*key).or_insert_with(|| CallSiteResult {
                            flow_regions: vec![ScopeProv::Unassigned; region_count],
                            alias_regions: vec![ScopeProv::Unassigned; region_count],
                        });
                        for r_idx in 0..(region_count as u32) {
                            let (saw_f, flow_p) = self.eval_call_region_in(
                                &scratch,
                                *callee,
                                init_scope_args,
                                scope_addrs,
                                arg_slots,
                                r_idx,
                            );
                            if saw_f {
                                update_prov(&mut entry.flow_regions[r_idx as usize], flow_p);
                            }
                            let (saw_a, alias_p) = self.eval_call_region_in(
                                &alias_state,
                                *callee,
                                init_scope_args,
                                scope_addrs,
                                arg_slots,
                                r_idx,
                            );
                            if saw_a {
                                update_prov(&mut entry.alias_regions[r_idx as usize], alias_p);
                            }
                        }
                    }
                    CfgOp::ScopeDerefSite { key, ptr_slot } => {
                        let slot_p = scratch[ptr_slot.0];
                        let entry = deref_results.entry(*key).or_insert(ScopeProv::Unassigned);
                        update_prov(entry, slot_p);
                    }
                    CfgOp::SetConst { .. }
                    | CfgOp::Copy { .. }
                    | CfgOp::Join { .. }
                    | CfgOp::PoisonLocal { .. }
                    | CfgOp::SwapLocals { .. }
                    | CfgOp::BindPat { .. }
                    | CfgOp::ScopeMergePromote { .. } => {}
                }
                self.apply_op(op, &mut scratch, true);
            }
        }

        (call_results, deref_results)
    }
}

fn writeback_stmt(
    items: &Items<'_>,
    s: &mut Stmt,
    calls: &HashMap<SiteKey, CallSiteResult>,
    derefs: &HashMap<SiteKey, ScopeProv>,
) {
    match s {
        Stmt::Let { init, .. } => writeback_expr(items, init, calls, derefs),
        Stmt::Expr(e) | Stmt::Defer(e) => writeback_expr(items, e, calls, derefs),
    }
}

fn writeback_expr(
    items: &Items<'_>,
    e: &mut Expr,
    calls: &HashMap<SiteKey, CallSiteResult>,
    derefs: &HashMap<SiteKey, ScopeProv>,
) {
    let key = SiteKey::of(e);
    match &mut e.kind {
        ExprKind::Call {
            callee,
            scope_args,
            scope_alias_unknown,
            args,
            ..
        } => {
            for a in args.iter_mut() {
                writeback_expr(items, a, calls, derefs);
            }
            if let Some(res) = calls.get(&key) {
                let decl = items.func(*callee);
                scope_alias_unknown.clear();
                for (i, (&flow_p, &alias_p)) in res
                    .flow_regions
                    .iter()
                    .zip(res.alias_regions.iter())
                    .enumerate()
                {
                    let r_idx = i as u32;
                    if alias_p == ScopeProv::Unknown {
                        scope_alias_unknown.push(r_idx);
                    }
                    match flow_p {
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
                            scope_args.retain(|(r, _, _)| *r != r_idx);
                        }
                        ScopeProv::Unassigned => {}
                    }
                }
            }
        }

        ExprKind::ScopeDeref { ptr, arena, .. } => {
            writeback_expr(items, ptr, calls, derefs);
            if let Some(&prov) = derefs.get(&key) {
                match prov {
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
        | ExprKind::ArrayRepeat(x)
        | ExprKind::Unary { operand: x, .. }
        | ExprKind::Convert { operand: x }
        | ExprKind::ErrorInject { value: x, .. }
        | ExprKind::UnionInject { value: x }
        | ExprKind::Try(x)
        | ExprKind::CtEval(x)
        | ExprKind::LabeledBlock(x)
        | ExprKind::Loop(x) => writeback_expr(items, x, calls, derefs),

        ExprKind::TaskTryReserve { group: opt, .. }
        | ExprKind::Return(opt)
        | ExprKind::Break(_, opt) => {
            if let Some(x) = opt {
                writeback_expr(items, x, calls, derefs);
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
            writeback_expr(items, a, calls, derefs);
            writeback_expr(items, b, calls, derefs);
        }

        ExprKind::SliceBorrow {
            place, start, end, ..
        } => {
            writeback_expr(items, place, calls, derefs);
            if let Some(s) = start {
                writeback_expr(items, s, calls, derefs);
            }
            if let Some(en) = end {
                writeback_expr(items, en, calls, derefs);
            }
        }

        ExprKind::Closure { captures, .. }
        | ExprKind::Go { captures, .. }
        | ExprKind::TraitCall { args: captures, .. }
        | ExprKind::ForeignCall { args: captures, .. }
        | ExprKind::Intrinsic { args: captures, .. }
        | ExprKind::Adt {
            fields: captures, ..
        }
        | ExprKind::Tuple(captures)
        | ExprKind::Array(captures) => {
            for x in captures {
                writeback_expr(items, x, calls, derefs);
            }
        }

        ExprKind::IndirectCall { callee: head, args }
        | ExprKind::ClosureCall {
            closure: head,
            args,
            ..
        }
        | ExprKind::DynCall {
            object: head, args, ..
        }
        | ExprKind::TaskReserveStart {
            reservation: head,
            captures: args,
            ..
        } => {
            writeback_expr(items, head, calls, derefs);
            for x in args {
                writeback_expr(items, x, calls, derefs);
            }
        }

        ExprKind::Select { arms } => {
            for arm in arms {
                for c in &mut arm.captures {
                    writeback_expr(items, c, calls, derefs);
                }
                writeback_expr(items, &mut arm.handler, calls, derefs);
            }
        }

        ExprKind::If {
            cond,
            then,
            otherwise,
        } => {
            writeback_expr(items, cond, calls, derefs);
            writeback_expr(items, then, calls, derefs);
            if let Some(o) = otherwise {
                writeback_expr(items, o, calls, derefs);
            }
        }

        ExprKind::Match { scrutinee, arms } => {
            writeback_expr(items, scrutinee, calls, derefs);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    writeback_expr(items, g, calls, derefs);
                }
                writeback_expr(items, &mut arm.body, calls, derefs);
            }
        }

        ExprKind::Block(stmts) => {
            for s in stmts {
                writeback_stmt(items, s, calls, derefs);
            }
        }
    }
}
