//! Independent semantic verification of `serial @w { ... }` lexical serial
//! scope executors (`spec/async.md §13.3–§13.4`, `spec/semantic-kernel.md §10.6`).
//!
//! Runs inside `verify_stackless_async_contracts` (shared by `zil-solve` and
//! `zil-check`) directly over Body IR without trusting solver certificates:
//! 1. Interprocedural nested-`serial` rejection (`serial @a { foo() }` or
//!    `serial @a { go { serial @b { ... } } }`).
//! 2. Whole-domain borrow barrier across every suspension point, suspending
//!    call argument, `go` capture, and serial `go` return value:
//!    `∀ b ∈ LiveLoans(p), Dependencies(b) ∩ ReleasedDomains(p) = ∅`.

#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

use std::collections::{BTreeSet, HashMap, HashSet};

use zil_ir::body::{
    AggregateKind, BlockId, Callee, ClosureId, EdgeKind, FnId, FnRole, InstructionKind,
    IntrinsicOp, Local, Module, OpLocation, OpaqueTy, Operand, Place, PlaceRoot, PlaceTypes,
    Projection, Region, Rvalue, Terminator, TyId, TyKind, TyTable, type_place,
};

use crate::async_verify::{callee_stackless_suspends, resolve_closure_fn, resolve_dyn_id};
use crate::loans::Liveness;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DomainOrigin {
    /// Scope-owning local (or `ScopeArena` / `struct @S` / `&mut ScopeArena`) in this body.
    ScopeLocal(Local),
    /// Active serialized domain inherited from an enclosing `serial @w` call/spawn edge.
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SerialEntryCtx {
    fn_idx: usize,
    is_go_task: bool,
    active_on_entry: bool,
    domain_params: u64,
    domain_captures: u64,
}

struct BodyPlaceCx<'a> {
    body: &'a zil_ir::body::Body,
    tys: &'a TyTable,
}

impl PlaceTypes for BodyPlaceCx<'_> {
    fn local_ty(&self, local: Local) -> Option<TyId> {
        self.body.locals.get(local.index()).map(|d| d.ty)
    }

    fn capture_ty(&self, index: u32) -> Option<TyId> {
        let cid = self.body.closure?;
        self.tys.closure(cid)?.captures.get(index as usize).copied()
    }

    fn tys(&self) -> &TyTable {
        self.tys
    }
}

/// True if a value of `ty` can carry an ordinary borrow (`T^` / `T~` / slice / wrapper).
/// `ScopePtr` (`T@w`, `dyn Trait@w`, `(dyn Fn^)@w`) is NOT an ordinary borrow and returns `false`.
fn ty_may_carry_ref(module: &Module, ty: TyId) -> bool {
    let mut seen = Vec::new();
    ty_may_carry_ref_in(module, ty, &mut seen)
}

fn ty_may_carry_ref_in(module: &Module, ty: TyId, seen: &mut Vec<TyId>) -> bool {
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let tys = &module.tys;
    let res = match tys.get(ty) {
        Some(TyKind::Ref { .. }) => true,
        Some(
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::ScopePtr { .. },
        ) => false,
        Some(TyKind::Param(_)) => true,
        Some(TyKind::Tuple(elems)) => elems.iter().any(|&e| ty_may_carry_ref_in(module, e, seen)),
        Some(TyKind::Array { element, .. } | TyKind::Slice(element)) => {
            ty_may_carry_ref_in(module, *element, seen)
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            ty_may_carry_ref_in(module, *ok, seen) || ty_may_carry_ref_in(module, *err, seen)
        }
        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
            def.variants.iter().any(|v| {
                v.fields.iter().any(|f| {
                    let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                    ty_may_carry_ref_in(module, fty, seen)
                })
            })
        }),
        Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
            cd.captures.iter().any(|&c| {
                let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                ty_may_carry_ref_in(module, cty, seen)
            })
        }),
        Some(TyKind::Dyn { def, .. } | TyKind::BoxDyn { def, .. }) => module
            .dyn_impls
            .iter()
            .filter(|di| di.dyn_id == *def)
            .any(|di| ty_may_carry_ref_in(module, di.concrete_ty, seen)),
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::Vec { element: inner }
            | OpaqueTy::VecIntoIter { element: inner }
            | OpaqueTy::Pool { element: inner }
            | OpaqueTy::Cell { inner }
            | OpaqueTy::Mutex { payload: inner }
            | OpaqueTy::MutexGuard { payload: inner, .. }
            | OpaqueTy::AsyncTask { result: inner, .. }
            | OpaqueTy::AsyncTaskReservation { result: inner, .. } => {
                ty_may_carry_ref_in(module, *inner, seen)
            }
            OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::SyncCell(_)
            | OpaqueTy::ScopeArena { .. }
            | OpaqueTy::PoolKey { .. }
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::SerialExec => false,
        },
        None => false,
    };
    seen.pop();
    res
}

/// True if a value of `ty` can carry a `ScopePtr` or scope owner/arena reference.
fn ty_may_carry_scope_ptr(module: &Module, ty: TyId) -> bool {
    let mut seen = Vec::new();
    ty_may_carry_scope_ptr_in(module, ty, &mut seen)
}

fn ty_may_carry_scope_ptr_in(module: &Module, ty: TyId, seen: &mut Vec<TyId>) -> bool {
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let tys = &module.tys;
    let res = match tys.get(ty) {
        Some(TyKind::ScopePtr { .. }) => true,
        Some(TyKind::Ref { pointee, .. }) => ty_may_carry_scope_ptr_in(module, *pointee, seen),
        Some(TyKind::Opaque(op)) => match op {
            OpaqueTy::ScopeArena { .. } | OpaqueTy::PoolKey { .. } => true,
            OpaqueTy::Vec { element: inner }
            | OpaqueTy::VecIntoIter { element: inner }
            | OpaqueTy::Pool { element: inner }
            | OpaqueTy::Cell { inner }
            | OpaqueTy::Mutex { payload: inner }
            | OpaqueTy::MutexGuard { payload: inner, .. }
            | OpaqueTy::AsyncTask { result: inner, .. }
            | OpaqueTy::AsyncTaskReservation { result: inner, .. } => {
                ty_may_carry_scope_ptr_in(module, *inner, seen)
            }
            OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::SyncCell(_)
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::SerialExec => false,
        },
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .any(|&e| ty_may_carry_scope_ptr_in(module, e, seen)),
        Some(TyKind::Array { element, .. } | TyKind::Slice(element)) => {
            ty_may_carry_scope_ptr_in(module, *element, seen)
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            ty_may_carry_scope_ptr_in(module, *ok, seen)
                || ty_may_carry_scope_ptr_in(module, *err, seen)
        }
        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
            def.scope_addr.is_some()
                || def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        ty_may_carry_scope_ptr_in(module, fty, seen)
                    })
                })
        }),
        Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
            cd.captures.iter().any(|&c| {
                let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                ty_may_carry_scope_ptr_in(module, cty, seen)
            })
        }),
        Some(TyKind::Dyn { .. } | TyKind::BoxDyn { .. } | TyKind::Param(_)) => true,
        Some(
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. },
        )
        | None => false,
    };
    seen.pop();
    res
}

fn is_scope_owner_ty(tys: &TyTable, ty: TyId) -> bool {
    match tys.get(ty) {
        Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => true,
        Some(TyKind::Adt { adt, .. }) => tys.get_adt(*adt).is_some_and(|d| d.scope_addr.is_some()),
        Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
            Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => true,
            Some(TyKind::Adt { adt, .. }) => {
                tys.get_adt(*adt).is_some_and(|d| d.scope_addr.is_some())
            }
            _ => false,
        },
        _ => false,
    }
}

fn is_arena_ref_ty(tys: &TyTable, ty: TyId) -> bool {
    matches!(
        tys.get(ty),
        Some(TyKind::Ref { pointee, .. })
            if matches!(tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })))
    )
}

fn place_derefs_scope_ptr(place: &Place, cx: &BodyPlaceCx<'_>) -> bool {
    let mut cur_ty = match place.root {
        PlaceRoot::Local(l) => cx.local_ty(l),
        PlaceRoot::Capture(i) => cx.capture_ty(i),
    };
    for (idx, step) in place.projections.iter().enumerate() {
        let Some(ct) = cur_ty else { break };
        if matches!(step, Projection::Deref | Projection::CompactDeref(_))
            && matches!(cx.tys.get(ct), Some(TyKind::ScopePtr { .. }))
        {
            return true;
        }
        cur_ty = type_place(&place.prefix(idx + 1), cx).ok().map(|t| t.ty());
    }
    false
}

fn compute_fn_enters_serial(
    module: &Module,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Vec<bool> {
    let n = module.functions.len();
    let mut enters = vec![false; n];
    for (fi, func) in module.functions.iter().enumerate() {
        if func.body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|i| matches!(i.kind, InstructionKind::SerialEnter { .. }))
        }) {
            enters[fi] = true;
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if enters[fi] {
                continue;
            }
            let mut found = false;
            for block in &func.body.blocks {
                if let Terminator::Call { callee, args, .. } = &block.terminator {
                    match callee {
                        Callee::Direct(g) if g.index() < n && enters[g.index()] => {
                            found = true;
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn(module, &func.body, closure, closure_to_fn)
                                && enters[cfn.index()]
                            {
                                found = true;
                            }
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn
                            | IntrinsicOp::TaskReserveStart
                            | IntrinsicOp::SelectRace
                            | IntrinsicOp::TryJoin),
                        ) => {
                            let check_arg = |arg: &Operand| -> bool {
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, &func.body, p, closure_to_fn)
                                {
                                    enters[cfn.index()]
                                } else {
                                    false
                                }
                            };
                            if *op == IntrinsicOp::GoSpawn {
                                if args.get(1).is_some_and(check_arg) {
                                    found = true;
                                }
                            } else if *op == IntrinsicOp::TaskReserveStart {
                                if args.get(2).is_some_and(check_arg) {
                                    found = true;
                                }
                            } else if args.iter().any(check_arg) {
                                found = true;
                            }
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
                if found {
                    break;
                }
            }
            if found {
                enters[fi] = true;
                changed = true;
            }
        }
    }
    enters
}

fn resolve_closure_def(
    module: &Module,
    body: &zil_ir::body::Body,
    place: &Place,
) -> Option<ClosureId> {
    let cx = BodyPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut ty = type_place(place, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Closure { def, .. } => return Some(*def),
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Never
            | TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Adt { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return None,
        }
    }
    None
}

pub(crate) fn verify_serial_scope_executors(
    module: &Module,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Result<(), (FnId, &'static str)> {
    let fn_enters_serial = compute_fn_enters_serial(module, closure_to_fn);
    let any_serial = fn_enters_serial.iter().any(|&b| b);
    if !any_serial {
        return Ok(());
    }

    let mut visited: HashSet<SerialEntryCtx> = HashSet::new();
    let mut queue: Vec<SerialEntryCtx> = Vec::new();
    for (fi, func) in module.functions.iter().enumerate() {
        let has_local_serial = func.body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|i| matches!(i.kind, InstructionKind::SerialEnter { .. }))
        });
        if has_local_serial {
            let ctx = SerialEntryCtx {
                fn_idx: fi,
                is_go_task: false,
                active_on_entry: false,
                domain_params: 0,
                domain_captures: 0,
            };
            if visited.insert(ctx) {
                queue.push(ctx);
            }
        }
    }

    while let Some(ctx) = queue.pop() {
        verify_one_serial_context(
            module,
            ctx,
            stackless_suspends,
            closure_to_fn,
            &fn_enters_serial,
            &mut visited,
            &mut queue,
        )?;
    }

    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct FlowState {
    active_serial: Option<DomainOrigin>,
    ptr_origins: Vec<BTreeSet<DomainOrigin>>,
    borrow_origins: Vec<BTreeSet<DomainOrigin>>,
}

fn union_set_changed(dst: &mut BTreeSet<DomainOrigin>, src: &BTreeSet<DomainOrigin>) -> bool {
    let before = dst.len();
    for &item in src {
        dst.insert(item);
    }
    dst.len() != before
}

fn verify_one_serial_context(
    module: &Module,
    ctx: SerialEntryCtx,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
    fn_enters_serial: &[bool],
    visited: &mut HashSet<SerialEntryCtx>,
    queue: &mut Vec<SerialEntryCtx>,
) -> Result<(), (FnId, &'static str)> {
    let fid = FnId::from_index(ctx.fn_idx);
    let func = &module.functions[ctx.fn_idx];
    let body = &func.body;
    if body.blocks.is_empty() {
        return Ok(());
    }

    let cx = BodyPlaceCx {
        body,
        tys: &module.tys,
    };
    let live = Liveness::compute(body);
    let num_locals = body.locals.len();
    let num_captures = body.captures.len();
    let num_slots = num_locals + num_captures;

    let slot_of_root = |root: PlaceRoot| -> Option<usize> {
        match root {
            PlaceRoot::Local(l) if l.index() < num_locals => Some(l.index()),
            PlaceRoot::Capture(c) if (c as usize) < num_captures => Some(num_locals + c as usize),
            PlaceRoot::Local(_) | PlaceRoot::Capture(_) => None,
        }
    };

    // Map region parameter `r` to scope-owning parameter local(s) whose type carries `Region::Param(r)`.
    let mut region_param_scopes: HashMap<u32, Vec<Local>> = HashMap::new();
    for p in body.params() {
        if let Some(decl) = body.locals.get(p.index())
            && is_scope_owner_ty(&module.tys, decl.ty)
            && let Some(TyKind::Ref {
                region: Region::Param(r),
                ..
            }) = module.tys.get(decl.ty)
        {
            region_param_scopes.entry(*r).or_default().push(p);
        }
    }

    // Build initial entry state.
    let mut init_ptr: Vec<BTreeSet<DomainOrigin>> = vec![BTreeSet::new(); num_slots];
    let init_borrow: Vec<BTreeSet<DomainOrigin>> = vec![BTreeSet::new(); num_slots];

    for (li, decl) in body.locals.iter().enumerate() {
        let l = Local::from_index(li);
        if is_scope_owner_ty(&module.tys, decl.ty) {
            init_ptr[li].insert(DomainOrigin::ScopeLocal(l));
        }
        if li < body.param_count as usize {
            for r in module.tys.regions_in(decl.ty) {
                if let Some(scope_locals) = region_param_scopes.get(&r) {
                    for &sl in scope_locals {
                        init_ptr[li].insert(DomainOrigin::ScopeLocal(sl));
                    }
                }
            }
            if li < 64 && (ctx.domain_params & (1u64 << li)) != 0 {
                init_ptr[li].insert(DomainOrigin::External);
            }
        }
    }
    for ci in 0..num_captures {
        if ci < 64 && (ctx.domain_captures & (1u64 << ci)) != 0 {
            init_ptr[num_locals + ci].insert(DomainOrigin::External);
        }
    }

    let mut closure_cap_origins: HashMap<ClosureId, Vec<BTreeSet<DomainOrigin>>> = HashMap::new();

    let mut in_states: Vec<Option<FlowState>> = vec![None; body.blocks.len()];
    in_states[0] = Some(FlowState {
        active_serial: if ctx.active_on_entry {
            Some(DomainOrigin::External)
        } else {
            None
        },
        ptr_origins: init_ptr,
        borrow_origins: init_borrow,
    });
    let mut worklist = vec![0usize];

    while let Some(bi) = worklist.pop() {
        let mut st = in_states[bi].clone().unwrap();
        let block = &body.blocks[bi];

        let place_ptr_origins = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            slot_of_root(p.root)
                .map(|s| st.ptr_origins[s].clone())
                .unwrap_or_default()
        };
        let place_borrow_origins = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            slot_of_root(p.root)
                .map(|s| st.borrow_origins[s].clone())
                .unwrap_or_default()
        };
        let operand_ptr_origins = |st: &FlowState, op: &Operand| -> BTreeSet<DomainOrigin> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_ptr_origins(st, p),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };
        let operand_borrow_origins = |st: &FlowState, op: &Operand| -> BTreeSet<DomainOrigin> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_borrow_origins(st, p),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };

        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::SerialEnter { scope, .. } => {
                    if st.active_serial.is_some() {
                        return Err((
                            fid,
                            "nested `serial` blocks are not allowed (`spec/async.md §13.4`)",
                        ));
                    }
                    st.active_serial = Some(DomainOrigin::ScopeLocal(*scope));
                }
                InstructionKind::SerialExit { .. } => {
                    st.active_serial = None;
                }
                InstructionKind::StorageDead(l) => {
                    if l.index() < num_locals {
                        st.borrow_origins[l.index()].clear();
                        if !is_scope_owner_ty(&module.tys, body.locals[l.index()].ty) {
                            st.ptr_origins[l.index()].clear();
                        }
                    }
                }
                InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                    if place.projections.is_empty()
                        && let PlaceRoot::Local(l) = place.root
                        && l.index() < num_locals
                    {
                        st.borrow_origins[l.index()].clear();
                    }
                }
                InstructionKind::Assign { dest, value } => {
                    let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                    let mut new_ptr = BTreeSet::new();
                    let mut new_borrow = BTreeSet::new();
                    match value {
                        Rvalue::Ref { place, .. } | Rvalue::SliceRef { place, .. } => {
                            let base_ptrs = place_ptr_origins(&st, place);
                            let base_borrows = place_borrow_origins(&st, place);
                            let is_shared_dyn_fn = dest_ty.is_some_and(|t| {
                                matches!(
                                    module.tys.get(t),
                                    Some(TyKind::Ref {
                                        mutability: zil_ir::body::Mutability::Shared,
                                        pointee,
                                        ..
                                    }) if matches!(
                                        module.tys.get(*pointee),
                                        Some(TyKind::Dyn { def, .. })
                                            if module
                                                .tys
                                                .get_dyn(*def)
                                                .is_some_and(|d| d.name == "Fn^")
                                    )
                                )
                            });
                            if dest_ty.is_some_and(|t| is_arena_ref_ty(&module.tys, t)) {
                                new_ptr = base_ptrs;
                            } else {
                                let root_is_owner = match place.root {
                                    PlaceRoot::Local(l) => body
                                        .locals
                                        .get(l.index())
                                        .is_some_and(|d| is_scope_owner_ty(&module.tys, d.ty)),
                                    PlaceRoot::Capture(c) => body
                                        .captures
                                        .get(c as usize)
                                        .is_some_and(|&t| is_scope_owner_ty(&module.tys, t)),
                                };
                                if !is_shared_dyn_fn
                                    && !base_ptrs.is_empty()
                                    && (place_derefs_scope_ptr(place, &cx) || root_is_owner)
                                {
                                    new_borrow.extend(base_ptrs.iter().copied());
                                }
                                new_borrow.extend(base_borrows.iter().copied());
                                if is_shared_dyn_fn
                                    || dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t))
                                {
                                    new_ptr = base_ptrs;
                                }
                            }
                        }
                        Rvalue::Use(op) => {
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                new_ptr = operand_ptr_origins(&st, op);
                            }
                            if dest_ty.is_some_and(|t| ty_may_carry_ref(module, t)) {
                                new_borrow = operand_borrow_origins(&st, op);
                            }
                        }
                        Rvalue::Aggregate { kind, operands } => {
                            if let AggregateKind::Closure { def, .. } = kind {
                                let entry = closure_cap_origins
                                    .entry(*def)
                                    .or_insert_with(|| vec![BTreeSet::new(); operands.len()]);
                                if entry.len() < operands.len() {
                                    entry.resize_with(operands.len(), BTreeSet::new);
                                }
                                for (i, op) in operands.iter().enumerate() {
                                    let ops = operand_ptr_origins(&st, op);
                                    entry[i].extend(ops);
                                }
                            }
                            let want_ptr =
                                dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                            let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
                            for op in operands {
                                if want_ptr {
                                    new_ptr.extend(operand_ptr_origins(&st, op));
                                }
                                if want_ref {
                                    new_borrow.extend(operand_borrow_origins(&st, op));
                                }
                            }
                        }
                        Rvalue::ErrorUnion { value: op, .. }
                        | Rvalue::UnsizeDyn { operand: op, .. } => {
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                new_ptr = operand_ptr_origins(&st, op);
                            }
                            if dest_ty.is_some_and(|t| ty_may_carry_ref(module, t)) {
                                new_borrow = operand_borrow_origins(&st, op);
                            }
                        }
                        Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::Unary { .. }
                        | Rvalue::Binary { .. }
                        | Rvalue::Convert { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::FnRef(_)
                        | Rvalue::ForeignFnRef(_)
                        | Rvalue::StaticUtf(_) => {}
                    }
                    if let PlaceRoot::Local(dl) = dest.root
                        && dl.index() < num_locals
                    {
                        if dest.projections.is_empty() {
                            if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                                new_ptr.insert(DomainOrigin::ScopeLocal(dl));
                            }
                            st.ptr_origins[dl.index()] = new_ptr;
                            st.borrow_origins[dl.index()] = new_borrow;
                        } else {
                            st.ptr_origins[dl.index()].extend(new_ptr);
                            st.borrow_origins[dl.index()].extend(new_borrow);
                        }
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    let old_ptrs = place_ptr_origins(&st, place);
                    let old_borrows = place_borrow_origins(&st, place);
                    if old.index() < num_locals {
                        st.ptr_origins[old.index()] = old_ptrs;
                        st.borrow_origins[old.index()] = old_borrows;
                    }
                    if let PlaceRoot::Local(dl) = place.root
                        && dl.index() < num_locals
                    {
                        let vp = operand_ptr_origins(&st, value);
                        let vb = operand_borrow_origins(&st, value);
                        if place.projections.is_empty() {
                            st.ptr_origins[dl.index()] = vp;
                            st.borrow_origins[dl.index()] = vb;
                        } else {
                            st.ptr_origins[dl.index()].extend(vp);
                            st.borrow_origins[dl.index()].extend(vb);
                        }
                    }
                }
                InstructionKind::Swap { left, right } => {
                    let lp = place_ptr_origins(&st, left);
                    let lb = place_borrow_origins(&st, left);
                    let rp = place_ptr_origins(&st, right);
                    let rb = place_borrow_origins(&st, right);
                    if let PlaceRoot::Local(l) = left.root
                        && l.index() < num_locals
                    {
                        st.ptr_origins[l.index()].extend(rp);
                        st.borrow_origins[l.index()].extend(rb);
                    }
                    if let PlaceRoot::Local(r) = right.root
                        && r.index() < num_locals
                    {
                        st.ptr_origins[r.index()].extend(lp);
                        st.borrow_origins[r.index()].extend(lb);
                    }
                }
                InstructionKind::StorageLive(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }

        let mut call_dest_ptrs = BTreeSet::new();
        let mut call_dest_borrows = BTreeSet::new();
        let mut enqueue_ctx = |next: SerialEntryCtx| {
            if visited.insert(next) {
                queue.push(next);
            }
        };

        match &block.terminator {
            Terminator::Return { value } => {
                if ctx.is_go_task
                    && let Some(active) = st.active_serial
                    && operand_borrow_origins(&st, value).contains(&active)
                {
                    return Err((
                        fid,
                        "serial task cannot return an ordinary borrow depending on the serialized scope domain (`spec/async.md §13.4`)",
                    ));
                }
            }
            Terminator::Call {
                callee, args, dest, ..
            } => {
                // 1. Interprocedural checks and propagation when a serial domain is active.
                if let Some(active) = st.active_serial {
                    // Reject calling any function/closure/task that enters another `serial` block.
                    let callee_enters_serial = match callee {
                        Callee::Direct(g) => {
                            fn_enters_serial.get(g.index()).copied().unwrap_or(false)
                        }
                        Callee::Closure { closure, .. } => {
                            resolve_closure_fn(module, body, closure, closure_to_fn)
                                .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                .unwrap_or(false)
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
                        ) => {
                            let cidx = if *op == IntrinsicOp::TaskReserveStart {
                                2
                            } else {
                                1
                            };
                            args.get(cidx)
                                .and_then(|a| match a {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                    }
                                    Operand::Const(_) | Operand::Pooled(_) => None,
                                })
                                .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                .unwrap_or(false)
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            args.iter().any(|a| {
                                matches!(a, Operand::Copy(p) | Operand::Move(p)
                                    if resolve_closure_fn(module, body, p, closure_to_fn)
                                        .and_then(|cfn| fn_enters_serial.get(cfn.index()).copied())
                                        .unwrap_or(false))
                            })
                        }
                        Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => false,
                    };
                    if callee_enters_serial {
                        return Err((
                            fid,
                            "nested `serial` blocks are not allowed (`spec/async.md §13.4`)",
                        ));
                    }

                    // Whole-domain borrow barrier at every suspending call (`spec/async.md §13.3`).
                    let is_susp = callee_stackless_suspends(
                        callee,
                        module,
                        body,
                        stackless_suspends,
                        closure_to_fn,
                    );
                    if is_susp {
                        let at = OpLocation {
                            block: BlockId::from_index(bi),
                            instruction: None,
                        };
                        let live_after = live.after(at);
                        let overwritten = if dest.projections.is_empty() {
                            dest.as_local()
                        } else {
                            None
                        };
                        for l_idx in live_after.iter() {
                            if l_idx < num_locals
                                && Some(Local::from_index(l_idx)) != overwritten
                                && st.borrow_origins[l_idx].contains(&active)
                            {
                                return Err((
                                    fid,
                                    "cannot hold borrow of serialized scope domain across a suspension point (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        for ci in 0..num_captures {
                            if st.borrow_origins[num_locals + ci].contains(&active) {
                                return Err((
                                    fid,
                                    "cannot hold captured borrow of serialized scope domain across a suspension point (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        for arg in args {
                            if operand_borrow_origins(&st, arg).contains(&active) {
                                return Err((
                                    fid,
                                    "cannot pass borrow of serialized scope domain into a suspending call (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        match callee {
                            Callee::Closure { closure, .. } => {
                                if place_borrow_origins(&st, closure).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot invoke suspending closure capturing borrow of serialized scope domain (`spec/async.md §13.3`)",
                                    ));
                                }
                            }
                            Callee::DynSlot { object, .. } => {
                                if operand_borrow_origins(&st, object).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot invoke suspending dynamic method on borrow of serialized scope domain (`spec/async.md §13.3`)",
                                    ));
                                }
                            }
                            Callee::Direct(_)
                            | Callee::Indirect(_)
                            | Callee::Foreign(_)
                            | Callee::Intrinsic(_) => {}
                        }
                    }

                    // Propagate serialized domain provenance across calls, `go` spawns, and `dyn` dispatch.
                    let mut arg_domain_mask = 0u64;
                    for (ai, arg) in args.iter().enumerate() {
                        if ai < 64 && operand_ptr_origins(&st, arg).contains(&active) {
                            arg_domain_mask |= 1u64 << ai;
                        }
                    }
                    let closure_domain_caps = |p: &Place| -> u64 {
                        let Some(cdef) = resolve_closure_def(module, body, p) else {
                            return 0;
                        };
                        let mut mask = 0u64;
                        if let Some(cap_origins) = closure_cap_origins.get(&cdef) {
                            for (ci, origins) in cap_origins.iter().enumerate() {
                                if ci < 64 && origins.contains(&active) {
                                    mask |= 1u64 << ci;
                                }
                            }
                        }
                        mask
                    };

                    match callee {
                        Callee::Direct(g) if g.index() < module.functions.len() => {
                            enqueue_ctx(SerialEntryCtx {
                                fn_idx: g.index(),
                                is_go_task: false,
                                active_on_entry: true,
                                domain_params: arg_domain_mask,
                                domain_captures: 0,
                            });
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn(module, body, closure, closure_to_fn)
                            {
                                enqueue_ctx(SerialEntryCtx {
                                    fn_idx: cfn.index(),
                                    is_go_task: false,
                                    active_on_entry: true,
                                    domain_params: arg_domain_mask,
                                    domain_captures: closure_domain_caps(closure),
                                });
                            }
                        }
                        Callee::Intrinsic(
                            op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
                        ) => {
                            let cidx = if *op == IntrinsicOp::TaskReserveStart {
                                2
                            } else {
                                1
                            };
                            if let Some(arg) = args.get(cidx) {
                                if operand_borrow_origins(&st, arg).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot capture borrow of serialized scope domain into a spawned `go` task (`spec/async.md §13.3`)",
                                    ));
                                }
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                {
                                    enqueue_ctx(SerialEntryCtx {
                                        fn_idx: cfn.index(),
                                        is_go_task: true,
                                        active_on_entry: true,
                                        domain_params: 0,
                                        domain_captures: closure_domain_caps(p),
                                    });
                                }
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            for arg in args {
                                if let Operand::Copy(p) | Operand::Move(p) = arg
                                    && let Some(cfn) =
                                        resolve_closure_fn(module, body, p, closure_to_fn)
                                {
                                    enqueue_ctx(SerialEntryCtx {
                                        fn_idx: cfn.index(),
                                        is_go_task: false,
                                        active_on_entry: true,
                                        domain_params: 0,
                                        domain_captures: closure_domain_caps(p),
                                    });
                                }
                            }
                        }
                        Callee::DynSlot { object, slot } => {
                            if let Some(dyn_id) = resolve_dyn_id(module, body, object) {
                                let obj_is_domain =
                                    operand_ptr_origins(&st, object).contains(&active);
                                let mut dyn_param_mask = if obj_is_domain { 1u64 } else { 0u64 };
                                for (ai, arg) in args.iter().enumerate() {
                                    if ai + 1 < 64
                                        && operand_ptr_origins(&st, arg).contains(&active)
                                    {
                                        dyn_param_mask |= 1u64 << (ai + 1);
                                    }
                                }
                                for (di_fn_idx, f) in module.functions.iter().enumerate() {
                                    if let FnRole::DynSlotImpl {
                                        dyn_id: d,
                                        concrete_ty,
                                        slot: s,
                                    } = f.sig.role
                                        && d == dyn_id
                                        && s == *slot
                                    {
                                        enqueue_ctx(SerialEntryCtx {
                                            fn_idx: di_fn_idx,
                                            is_go_task: false,
                                            active_on_entry: true,
                                            domain_params: dyn_param_mask,
                                            domain_captures: 0,
                                        });
                                        if let Some(TyKind::Closure { def, .. }) =
                                            module.tys.get(concrete_ty)
                                            && let Some(&cfn) = closure_to_fn.get(def)
                                        {
                                            let mut cmask = 0u64;
                                            if let Some(cap_origins) = closure_cap_origins.get(def)
                                            {
                                                for (ci, origins) in cap_origins.iter().enumerate()
                                                {
                                                    if ci < 64 && origins.contains(&active) {
                                                        cmask |= 1u64 << ci;
                                                    }
                                                }
                                            }
                                            if obj_is_domain
                                                && let Some(cdef) = module.tys.closure(*def)
                                            {
                                                for (ci, &cap_ty) in
                                                    cdef.captures.iter().enumerate()
                                                {
                                                    if ci < 64
                                                        && ty_may_carry_scope_ptr(module, cap_ty)
                                                    {
                                                        cmask |= 1u64 << ci;
                                                    }
                                                }
                                            }
                                            enqueue_ctx(SerialEntryCtx {
                                                fn_idx: cfn.index(),
                                                is_go_task: false,
                                                active_on_entry: true,
                                                domain_params: arg_domain_mask,
                                                domain_captures: cmask,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }

                // 2. Compute `dest` ptr/borrow origins for the `CallReturn` edge.
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                match callee {
                    Callee::Intrinsic(
                        IntrinsicOp::ScopePlace { .. }
                        | IntrinsicOp::ScopeTryPlace { .. }
                        | IntrinsicOp::ScopeMergeBegin { .. },
                    ) => {
                        if let Some(a0) = args.first() {
                            call_dest_ptrs = operand_ptr_origins(&st, a0);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::VecBorrow { .. }
                        | IntrinsicOp::VecSlice { .. }
                        | IntrinsicOp::PoolGet { .. },
                    ) => {
                        if let Some(a0) = args.first() {
                            call_dest_borrows = operand_borrow_origins(&st, a0);
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                call_dest_ptrs = operand_ptr_origins(&st, a0);
                            }
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::SerialExecNew
                        | IntrinsicOp::TaskScopeNew
                        | IntrinsicOp::ScopeArenaNew { .. }
                        | IntrinsicOp::GoSpawn
                        | IntrinsicOp::TaskReserveStart
                        | IntrinsicOp::TaskTryReserve
                        | IntrinsicOp::TaskGroupNew
                        | IntrinsicOp::TaskGroupCapacity
                        | IntrinsicOp::TaskGroupAvailable
                        | IntrinsicOp::YieldNow
                        | IntrinsicOp::AsyncSleepUntil
                        | IntrinsicOp::AsyncWaitI32
                        | IntrinsicOp::AsyncWakeI32
                        | IntrinsicOp::AsyncWaitI64
                        | IntrinsicOp::AsyncWakeI64
                        | IntrinsicOp::AsyncIsCancelled
                        | IntrinsicOp::TaskIsReady
                        | IntrinsicOp::TaskScopeWait
                        | IntrinsicOp::TaskScopeCancelWait
                        | IntrinsicOp::AsyncTaskScopeEpoch
                        | IntrinsicOp::AsyncWaitTaskScope
                        | IntrinsicOp::AsyncIoWait
                        | IntrinsicOp::AsyncIoClose,
                    ) => {}
                    Callee::Direct(_)
                    | Callee::Indirect(_)
                    | Callee::Closure { .. }
                    | Callee::DynSlot { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {
                        let want_ptr = dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                        let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
                        for arg in args {
                            if want_ptr {
                                call_dest_ptrs.extend(operand_ptr_origins(&st, arg));
                            }
                            if want_ref {
                                call_dest_borrows.extend(operand_borrow_origins(&st, arg));
                                call_dest_borrows.extend(operand_ptr_origins(&st, arg));
                            }
                        }
                    }
                }
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => {}
        }

        for (edge_kind, target) in block.terminator.edges() {
            let ti = target.index();
            if ti >= body.blocks.len() {
                continue;
            }
            let mut next = st.clone();
            if edge_kind == EdgeKind::CallReturn
                && let Terminator::Call { dest, .. } = &block.terminator
                && let PlaceRoot::Local(dl) = dest.root
                && dl.index() < num_locals
            {
                if dest.projections.is_empty() {
                    if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                        call_dest_ptrs.insert(DomainOrigin::ScopeLocal(dl));
                    }
                    next.ptr_origins[dl.index()] = call_dest_ptrs.clone();
                    next.borrow_origins[dl.index()] = call_dest_borrows.clone();
                } else {
                    next.ptr_origins[dl.index()].extend(call_dest_ptrs.iter().copied());
                    next.borrow_origins[dl.index()].extend(call_dest_borrows.iter().copied());
                }
            }

            match &mut in_states[ti] {
                None => {
                    in_states[ti] = Some(next);
                    worklist.push(ti);
                }
                Some(existing) => {
                    let mut grew = false;
                    for (e, n_set) in existing.ptr_origins.iter_mut().zip(&next.ptr_origins) {
                        if union_set_changed(e, n_set) {
                            grew = true;
                        }
                    }
                    for (e, n_set) in existing.borrow_origins.iter_mut().zip(&next.borrow_origins) {
                        if union_set_changed(e, n_set) {
                            grew = true;
                        }
                    }
                    if grew {
                        worklist.push(ti);
                    }
                }
            }
        }
    }

    Ok(())
}
