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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SerialEntryCtx {
    fn_idx: usize,
    is_go_task: bool,
    active_on_entry: bool,
    domain_params: BTreeSet<usize>,
    domain_captures: BTreeSet<usize>,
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
                domain_params: BTreeSet::new(),
                domain_captures: BTreeSet::new(),
            };
            if visited.insert(ctx.clone()) {
                queue.push(ctx);
            }
        }
    }

    while let Some(ctx) = queue.pop() {
        verify_one_serial_context(
            module,
            &ctx,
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
    /// Alias/points-to target slots for ordinary references (`&T` / `&mut T` / slices / guards)
    /// so mutations through `&mut Vec` / `&Cell` / `&mut Pool` / `*r = v` propagate back into
    /// underlying container slots and reads through references observe subsequent mutations.
    ref_targets: Vec<BTreeSet<usize>>,
}

fn union_set_changed(dst: &mut BTreeSet<DomainOrigin>, src: &BTreeSet<DomainOrigin>) -> bool {
    let before = dst.len();
    for &item in src {
        dst.insert(item);
    }
    dst.len() != before
}

fn union_usize_set_changed(dst: &mut BTreeSet<usize>, src: &BTreeSet<usize>) -> bool {
    let before = dst.len();
    for &item in src {
        dst.insert(item);
    }
    dst.len() != before
}

fn place_has_deref(place: &Place) -> bool {
    place
        .projections
        .iter()
        .any(|p| matches!(p, Projection::Deref | Projection::CompactDeref(_)))
}

fn verify_one_serial_context(
    module: &Module,
    ctx: &SerialEntryCtx,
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

    let slot_is_scope_owner = |slot: usize| -> bool {
        if slot < num_locals {
            is_scope_owner_ty(&module.tys, body.locals[slot].ty)
        } else {
            body.captures
                .get(slot - num_locals)
                .is_some_and(|&t| is_scope_owner_ty(&module.tys, t))
        }
    };

    let transitive_ref_targets = |st: &FlowState, root: PlaceRoot| -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let Some(start) = slot_of_root(root) else {
            return out;
        };
        let mut stack: Vec<usize> = st.ref_targets[start].iter().copied().collect();
        while let Some(t) = stack.pop() {
            if t < num_slots && out.insert(t) {
                for &nxt in &st.ref_targets[t] {
                    if !out.contains(&nxt) {
                        stack.push(nxt);
                    }
                }
            }
        }
        out
    };

    let slot_and_ref_targets = |st: &FlowState, root: PlaceRoot| -> BTreeSet<usize> {
        let mut out = transitive_ref_targets(st, root);
        if let Some(s) = slot_of_root(root) {
            out.insert(s);
        }
        out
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
    let init_ref_targets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); num_slots];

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
            if ctx.domain_params.contains(&li) {
                init_ptr[li].insert(DomainOrigin::External);
            }
        }
    }
    for ci in 0..num_captures {
        if ctx.domain_captures.contains(&ci) {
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
        ref_targets: init_ref_targets,
    });
    let mut worklist = vec![0usize];

    while let Some(bi) = worklist.pop() {
        let mut st = in_states[bi].clone().unwrap();
        let block = &body.blocks[bi];

        let place_ptr_origins = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            let mut out = slot_of_root(p.root)
                .map(|s| st.ptr_origins[s].clone())
                .unwrap_or_default();
            if place_has_deref(p) {
                for t in transitive_ref_targets(st, p.root) {
                    out.extend(st.ptr_origins[t].iter().copied());
                }
            }
            out
        };
        let place_borrow_origins = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            let mut out = slot_of_root(p.root)
                .map(|s| st.borrow_origins[s].clone())
                .unwrap_or_default();
            if place_has_deref(p) {
                for t in transitive_ref_targets(st, p.root) {
                    out.extend(st.borrow_origins[t].iter().copied());
                }
            }
            out
        };
        let place_ref_targets = |st: &FlowState, p: &Place| -> BTreeSet<usize> {
            if place_has_deref(p) {
                let mut out = BTreeSet::new();
                for t in transitive_ref_targets(st, p.root) {
                    out.extend(st.ref_targets[t].iter().copied());
                }
                out
            } else {
                slot_of_root(p.root)
                    .map(|s| st.ref_targets[s].clone())
                    .unwrap_or_default()
            }
        };
        let place_container_ptrs = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            let mut out = BTreeSet::new();
            for t in slot_and_ref_targets(st, p.root) {
                out.extend(st.ptr_origins[t].iter().copied());
            }
            out
        };
        let place_container_borrows = |st: &FlowState, p: &Place| -> BTreeSet<DomainOrigin> {
            let mut out = BTreeSet::new();
            for t in slot_and_ref_targets(st, p.root) {
                out.extend(st.borrow_origins[t].iter().copied());
            }
            out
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
        let operand_ref_targets = |st: &FlowState, op: &Operand| -> BTreeSet<usize> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_ref_targets(st, p),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };
        let operand_target_slots = |st: &FlowState, op: &Operand| -> BTreeSet<usize> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => slot_and_ref_targets(st, p.root),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };
        let operand_container_ptrs = |st: &FlowState, op: &Operand| -> BTreeSet<DomainOrigin> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_container_ptrs(st, p),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };
        let operand_container_borrows = |st: &FlowState, op: &Operand| -> BTreeSet<DomainOrigin> {
            match op {
                Operand::Copy(p) | Operand::Move(p) => place_container_borrows(st, p),
                Operand::Const(_) | Operand::Pooled(_) => BTreeSet::new(),
            }
        };
        let operand_container_ref_targets = |st: &FlowState, op: &Operand| -> BTreeSet<usize> {
            let mut out = BTreeSet::new();
            for t in operand_target_slots(st, op) {
                out.extend(st.ref_targets[t].iter().copied());
            }
            out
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
                        st.ref_targets[l.index()].clear();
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
                    let mut new_refs = BTreeSet::new();
                    match value {
                        Rvalue::Ref { place, .. }
                        | Rvalue::Reserve { place, .. }
                        | Rvalue::SliceRef { place, .. } => {
                            let base_ptrs = place_ptr_origins(&st, place);
                            let base_borrows = place_borrow_origins(&st, place);
                            if place_has_deref(place) {
                                new_refs = transitive_ref_targets(&st, place.root);
                            } else if let Some(s) = slot_of_root(place.root) {
                                new_refs.insert(s);
                            }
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
                            new_refs = operand_ref_targets(&st, op);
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
                                    let ops = operand_container_ptrs(&st, op);
                                    entry[i].extend(ops);
                                }
                            }
                            let want_ptr =
                                dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                            let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
                            for op in operands {
                                if want_ptr {
                                    new_ptr.extend(operand_container_ptrs(&st, op));
                                }
                                if want_ref {
                                    new_borrow.extend(operand_borrow_origins(&st, op));
                                }
                                new_refs.extend(operand_ref_targets(&st, op));
                            }
                        }
                        Rvalue::ErrorUnion { value: op, .. }
                        | Rvalue::UnsizeDyn { operand: op, .. } => {
                            if dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t)) {
                                new_ptr = operand_container_ptrs(&st, op);
                            }
                            if dest_ty.is_some_and(|t| ty_may_carry_ref(module, t)) {
                                new_borrow = operand_borrow_origins(&st, op);
                            }
                            new_refs = operand_ref_targets(&st, op);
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
                    if place_has_deref(dest) {
                        for t in transitive_ref_targets(&st, dest.root) {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins[t].extend(new_ptr.iter().copied());
                            }
                            st.borrow_origins[t].extend(new_borrow.iter().copied());
                            st.ref_targets[t].extend(new_refs.iter().copied());
                        }
                    } else if let PlaceRoot::Local(dl) = dest.root
                        && dl.index() < num_locals
                    {
                        if dest.projections.is_empty() {
                            if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                                new_ptr.insert(DomainOrigin::ScopeLocal(dl));
                            }
                            st.ptr_origins[dl.index()] = new_ptr;
                            st.borrow_origins[dl.index()] = new_borrow;
                            st.ref_targets[dl.index()] = new_refs;
                        } else {
                            st.ptr_origins[dl.index()].extend(new_ptr);
                            st.borrow_origins[dl.index()].extend(new_borrow);
                            st.ref_targets[dl.index()].extend(new_refs);
                        }
                    }
                }
                InstructionKind::Replace { place, value, old } => {
                    let old_ptrs = place_ptr_origins(&st, place);
                    let old_borrows = place_borrow_origins(&st, place);
                    let old_refs = place_ref_targets(&st, place);
                    if old.index() < num_locals {
                        st.ptr_origins[old.index()] = old_ptrs;
                        st.borrow_origins[old.index()] = old_borrows;
                        st.ref_targets[old.index()] = old_refs;
                    }
                    let vp = operand_ptr_origins(&st, value);
                    let vb = operand_borrow_origins(&st, value);
                    let vr = operand_ref_targets(&st, value);
                    if place_has_deref(place) {
                        for t in transitive_ref_targets(&st, place.root) {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins[t].extend(vp.iter().copied());
                            }
                            st.borrow_origins[t].extend(vb.iter().copied());
                            st.ref_targets[t].extend(vr.iter().copied());
                        }
                    } else if let PlaceRoot::Local(dl) = place.root
                        && dl.index() < num_locals
                    {
                        if place.projections.is_empty() {
                            st.ptr_origins[dl.index()] = vp;
                            st.borrow_origins[dl.index()] = vb;
                            st.ref_targets[dl.index()] = vr;
                        } else {
                            st.ptr_origins[dl.index()].extend(vp);
                            st.borrow_origins[dl.index()].extend(vb);
                            st.ref_targets[dl.index()].extend(vr);
                        }
                    }
                }
                InstructionKind::Swap { left, right } => {
                    let lp = place_ptr_origins(&st, left);
                    let lb = place_borrow_origins(&st, left);
                    let lr = place_ref_targets(&st, left);
                    let rp = place_ptr_origins(&st, right);
                    let rb = place_borrow_origins(&st, right);
                    let rr = place_ref_targets(&st, right);
                    if place_has_deref(left) {
                        for t in transitive_ref_targets(&st, left.root) {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins[t].extend(rp.iter().copied());
                            }
                            st.borrow_origins[t].extend(rb.iter().copied());
                            st.ref_targets[t].extend(rr.iter().copied());
                        }
                    } else if let PlaceRoot::Local(l) = left.root
                        && l.index() < num_locals
                    {
                        st.ptr_origins[l.index()].extend(rp);
                        st.borrow_origins[l.index()].extend(rb);
                        st.ref_targets[l.index()].extend(rr);
                    }
                    if place_has_deref(right) {
                        for t in transitive_ref_targets(&st, right.root) {
                            if !slot_is_scope_owner(t) {
                                st.ptr_origins[t].extend(lp.iter().copied());
                            }
                            st.borrow_origins[t].extend(lb.iter().copied());
                            st.ref_targets[t].extend(lr.iter().copied());
                        }
                    } else if let PlaceRoot::Local(r) = right.root
                        && r.index() < num_locals
                    {
                        st.ptr_origins[r.index()].extend(lp);
                        st.borrow_origins[r.index()].extend(lb);
                        st.ref_targets[r.index()].extend(lr);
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
        let mut call_dest_refs = BTreeSet::new();
        let mut enqueue_ctx = |next: SerialEntryCtx| {
            if visited.insert(next.clone()) {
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
                            if operand_container_borrows(&st, arg).contains(&active) {
                                return Err((
                                    fid,
                                    "cannot pass borrow of serialized scope domain into a suspending call (`spec/async.md §13.3`)",
                                ));
                            }
                        }
                        match callee {
                            Callee::Closure { closure, .. } => {
                                if place_container_borrows(&st, closure).contains(&active) {
                                    return Err((
                                        fid,
                                        "cannot invoke suspending closure capturing borrow of serialized scope domain (`spec/async.md §13.3`)",
                                    ));
                                }
                            }
                            Callee::DynSlot { object, .. } => {
                                if operand_container_borrows(&st, object).contains(&active) {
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
                    let mut arg_domain_params = BTreeSet::new();
                    for (ai, arg) in args.iter().enumerate() {
                        if operand_container_ptrs(&st, arg).contains(&active) {
                            arg_domain_params.insert(ai);
                        }
                    }
                    let closure_domain_caps = |p: &Place| -> BTreeSet<usize> {
                        let mut caps = BTreeSet::new();
                        let Some(cdef) = resolve_closure_def(module, body, p) else {
                            return caps;
                        };
                        if let Some(cap_origins) = closure_cap_origins.get(&cdef) {
                            for (ci, origins) in cap_origins.iter().enumerate() {
                                if origins.contains(&active) {
                                    caps.insert(ci);
                                }
                            }
                        }
                        caps
                    };

                    match callee {
                        Callee::Direct(g) if g.index() < module.functions.len() => {
                            enqueue_ctx(SerialEntryCtx {
                                fn_idx: g.index(),
                                is_go_task: false,
                                active_on_entry: true,
                                domain_params: arg_domain_params,
                                domain_captures: BTreeSet::new(),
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
                                    domain_params: arg_domain_params,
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
                                if operand_container_borrows(&st, arg).contains(&active) {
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
                                        domain_params: BTreeSet::new(),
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
                                        domain_params: BTreeSet::new(),
                                        domain_captures: closure_domain_caps(p),
                                    });
                                }
                            }
                        }
                        Callee::DynSlot { object, slot } => {
                            if let Some(dyn_id) = resolve_dyn_id(module, body, object) {
                                let obj_is_domain =
                                    operand_container_ptrs(&st, object).contains(&active);
                                let mut dyn_param_set = BTreeSet::new();
                                if obj_is_domain {
                                    dyn_param_set.insert(0);
                                }
                                for (ai, arg) in args.iter().enumerate() {
                                    if operand_container_ptrs(&st, arg).contains(&active) {
                                        dyn_param_set.insert(ai + 1);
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
                                            domain_params: dyn_param_set.clone(),
                                            domain_captures: BTreeSet::new(),
                                        });
                                        if let Some(TyKind::Closure { def, .. }) =
                                            module.tys.get(concrete_ty)
                                            && let Some(&cfn) = closure_to_fn.get(def)
                                        {
                                            let mut cap_set = BTreeSet::new();
                                            if let Some(cap_origins) = closure_cap_origins.get(def)
                                            {
                                                for (ci, origins) in cap_origins.iter().enumerate()
                                                {
                                                    if origins.contains(&active) {
                                                        cap_set.insert(ci);
                                                    }
                                                }
                                            }
                                            if obj_is_domain
                                                && let Some(cdef) = module.tys.closure(*def)
                                            {
                                                for (ci, &cap_ty) in
                                                    cdef.captures.iter().enumerate()
                                                {
                                                    if ty_may_carry_scope_ptr(module, cap_ty) {
                                                        cap_set.insert(ci);
                                                    }
                                                }
                                            }
                                            enqueue_ctx(SerialEntryCtx {
                                                fn_idx: cfn.index(),
                                                is_go_task: false,
                                                active_on_entry: true,
                                                domain_params: arg_domain_params.clone(),
                                                domain_captures: cap_set,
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

                // 2. Propagate container mutations and compute `dest` origins for `CallReturn`.
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                let want_ptr = dest_ty.is_some_and(|t| ty_may_carry_scope_ptr(module, t));
                let want_ref = dest_ty.is_some_and(|t| ty_may_carry_ref(module, t));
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
                        IntrinsicOp::VecPush | IntrinsicOp::PoolPut | IntrinsicOp::CellSet,
                    ) => {
                        if let (Some(c_arg), Some(v_arg)) = (args.first(), args.get(1)) {
                            let vp = operand_container_ptrs(&st, v_arg);
                            let vb = operand_borrow_origins(&st, v_arg);
                            let vr = operand_ref_targets(&st, v_arg);
                            for t in operand_target_slots(&st, c_arg) {
                                if !slot_is_scope_owner(t) {
                                    st.ptr_origins[t].extend(vp.iter().copied());
                                }
                                st.borrow_origins[t].extend(vb.iter().copied());
                                st.ref_targets[t].extend(vr.iter().copied());
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::VecTryPush) => {
                        if let (Some(c_arg), Some(v_arg)) = (args.first(), args.get(1)) {
                            let vp = operand_container_ptrs(&st, v_arg);
                            let vb = operand_borrow_origins(&st, v_arg);
                            let vr = operand_ref_targets(&st, v_arg);
                            for t in operand_target_slots(&st, c_arg) {
                                if !slot_is_scope_owner(t) {
                                    st.ptr_origins[t].extend(vp.iter().copied());
                                }
                                st.borrow_origins[t].extend(vb.iter().copied());
                                st.ref_targets[t].extend(vr.iter().copied());
                            }
                            if want_ptr {
                                call_dest_ptrs = vp;
                            }
                            if want_ref {
                                call_dest_borrows = vb;
                            }
                            call_dest_refs = vr;
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::CellNew | IntrinsicOp::VecIntoIter | IntrinsicOp::MutexCreate,
                    ) => {
                        if let Some(a0) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, a0);
                            }
                            if want_ref {
                                call_dest_borrows = operand_borrow_origins(&st, a0);
                            }
                            call_dest_refs = operand_ref_targets(&st, a0);
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::CellReplace) => {
                        if let Some(c_arg) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, c_arg);
                            }
                            if want_ref {
                                call_dest_borrows = operand_container_borrows(&st, c_arg);
                            }
                            call_dest_refs = operand_container_ref_targets(&st, c_arg);
                            if let Some(v_arg) = args.get(1) {
                                let vp = operand_container_ptrs(&st, v_arg);
                                let vb = operand_borrow_origins(&st, v_arg);
                                let vr = operand_ref_targets(&st, v_arg);
                                for t in operand_target_slots(&st, c_arg) {
                                    if !slot_is_scope_owner(t) {
                                        st.ptr_origins[t].extend(vp.iter().copied());
                                    }
                                    st.borrow_origins[t].extend(vb.iter().copied());
                                    st.ref_targets[t].extend(vr.iter().copied());
                                }
                            }
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::CellGet
                        | IntrinsicOp::VecPop
                        | IntrinsicOp::PoolRemove
                        | IntrinsicOp::VecIntoIterNext,
                    ) => {
                        if let Some(c_arg) = args.first() {
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, c_arg);
                            }
                            if want_ref {
                                call_dest_borrows = operand_container_borrows(&st, c_arg);
                            }
                            call_dest_refs = operand_container_ref_targets(&st, c_arg);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::VecBorrow { .. }
                        | IntrinsicOp::VecSlice { .. }
                        | IntrinsicOp::PoolGet { .. }
                        | IntrinsicOp::MutexLock
                        | IntrinsicOp::MutexValue,
                    ) => {
                        if let Some(a0) = args.first() {
                            call_dest_borrows = operand_container_borrows(&st, a0);
                            if want_ptr {
                                call_dest_ptrs = operand_container_ptrs(&st, a0);
                            }
                            call_dest_refs = operand_target_slots(&st, a0);
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::SerialExecNew
                        | IntrinsicOp::TaskScopeNew
                        | IntrinsicOp::ScopeArenaNew { .. }
                        | IntrinsicOp::ScopeArenaReset
                        | IntrinsicOp::ScopeMergeCommit { .. }
                        | IntrinsicOp::ScopeMergeRollback { .. }
                        | IntrinsicOp::PoolNew
                        | IntrinsicOp::PoolLen
                        | IntrinsicOp::VecNew
                        | IntrinsicOp::VecLen
                        | IntrinsicOp::VecCapacity
                        | IntrinsicOp::VecReserve
                        | IntrinsicOp::VecTruncate
                        | IntrinsicOp::VecIntoIterLen
                        | IntrinsicOp::MutexUnlock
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
                        // Conservatively propagate container/reference mutations performed by
                        // helper functions (e.g. `push_handle(handles~, state)` or `set_cell(cell^, state)`).
                        let mut all_arg_ptrs = BTreeSet::new();
                        let mut all_arg_borrows = BTreeSet::new();
                        let mut all_arg_refs = BTreeSet::new();
                        for arg in args {
                            all_arg_ptrs.extend(operand_container_ptrs(&st, arg));
                            all_arg_borrows.extend(operand_container_borrows(&st, arg));
                            all_arg_refs.extend(operand_ref_targets(&st, arg));
                        }
                        if let Callee::Closure { closure, .. } = callee {
                            all_arg_ptrs.extend(place_container_ptrs(&st, closure));
                            all_arg_borrows.extend(place_container_borrows(&st, closure));
                            all_arg_refs.extend(place_ref_targets(&st, closure));
                        } else if let Callee::DynSlot { object, .. } = callee {
                            all_arg_ptrs.extend(operand_container_ptrs(&st, object));
                            all_arg_borrows.extend(operand_container_borrows(&st, object));
                            all_arg_refs.extend(operand_ref_targets(&st, object));
                        }
                        if !all_arg_ptrs.is_empty() || !all_arg_borrows.is_empty() {
                            for arg in args {
                                let arg_ty = match arg {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        type_place(p, &cx).ok().map(|t| t.ty())
                                    }
                                    Operand::Const(_) | Operand::Pooled(_) => None,
                                };
                                if let Some(ty) = arg_ty
                                    && let Some(TyKind::Ref {
                                        mutability,
                                        pointee,
                                        ..
                                    }) = module.tys.get(ty)
                                    && !is_arena_ref_ty(&module.tys, ty)
                                    && !is_scope_owner_ty(&module.tys, *pointee)
                                {
                                    let writable = *mutability
                                        == zil_ir::body::Mutability::Exclusive
                                        || matches!(
                                            module.tys.get(*pointee),
                                            Some(TyKind::Opaque(
                                                OpaqueTy::Cell { .. } | OpaqueTy::Mutex { .. }
                                            ))
                                        );
                                    if writable {
                                        let dst_ptr = ty_may_carry_scope_ptr(module, *pointee);
                                        let dst_ref = ty_may_carry_ref(module, *pointee);
                                        if dst_ptr || dst_ref {
                                            for t in operand_target_slots(&st, arg) {
                                                if dst_ptr && !slot_is_scope_owner(t) {
                                                    st.ptr_origins[t]
                                                        .extend(all_arg_ptrs.iter().copied());
                                                }
                                                if dst_ref {
                                                    st.borrow_origins[t]
                                                        .extend(all_arg_borrows.iter().copied());
                                                    st.ref_targets[t]
                                                        .extend(all_arg_refs.iter().copied());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if want_ptr {
                            call_dest_ptrs = all_arg_ptrs.clone();
                        }
                        if want_ref {
                            call_dest_borrows = all_arg_borrows;
                            call_dest_borrows.extend(all_arg_ptrs);
                        }
                        call_dest_refs = all_arg_refs;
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
            {
                if place_has_deref(dest) {
                    for t in transitive_ref_targets(&next, dest.root) {
                        if !slot_is_scope_owner(t) {
                            next.ptr_origins[t].extend(call_dest_ptrs.iter().copied());
                        }
                        next.borrow_origins[t].extend(call_dest_borrows.iter().copied());
                        next.ref_targets[t].extend(call_dest_refs.iter().copied());
                    }
                } else if let PlaceRoot::Local(dl) = dest.root
                    && dl.index() < num_locals
                {
                    if dest.projections.is_empty() {
                        if is_scope_owner_ty(&module.tys, body.locals[dl.index()].ty) {
                            call_dest_ptrs.insert(DomainOrigin::ScopeLocal(dl));
                        }
                        next.ptr_origins[dl.index()] = call_dest_ptrs.clone();
                        next.borrow_origins[dl.index()] = call_dest_borrows.clone();
                        next.ref_targets[dl.index()] = call_dest_refs.clone();
                    } else {
                        next.ptr_origins[dl.index()].extend(call_dest_ptrs.iter().copied());
                        next.borrow_origins[dl.index()].extend(call_dest_borrows.iter().copied());
                        next.ref_targets[dl.index()].extend(call_dest_refs.iter().copied());
                    }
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
                    for (e, n_set) in existing.ref_targets.iter_mut().zip(&next.ref_targets) {
                        if union_usize_set_changed(e, n_set) {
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
