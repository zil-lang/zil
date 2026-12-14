//! Stackless async suspension, `sync` block, `with sync` contract, and `SyncOnly`
//! cross-suspend verification (`zil_async.md §3.1, §3.2, §3.3`).
//!
//! Shared by `zil-solve` and `zil-check` so both solver and independent checker
//! derive the exact same suspension facts directly from Body IR without trusting
//! solver certificates.

use std::collections::HashMap;

use zil_ir::body::{
    Callee, ClosureId, EdgeKind, FnId, FnRole, InstructionKind, IntrinsicOp, Local, Module,
    OpaqueTy, Operand, Place, PlaceAccess, PlaceRoot, PlaceTypes, StateContractClause, Terminator,
    TyId, TyKind, TyTable, type_place,
};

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

fn resolve_closure_fn(
    module: &Module,
    body: &zil_ir::body::Body,
    place: &Place,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Option<FnId> {
    let cx = BodyPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut ty = type_place(place, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Closure { def, .. } => return closure_to_fn.get(def).copied(),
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
            | TyKind::Managed(_)
            | TyKind::Desc(_)
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::OwnedDyn { .. }
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return None,
        }
    }
    None
}

/// Computes the transitive fixed-point `stackless_suspends[fn_idx]` vector over
/// `IntrinsicOp::YieldNow` calls in `module`.
///
/// Direct calls and statically resolved closure calls propagate suspension.
pub fn compute_stackless_suspend_summary(module: &Module) -> Vec<bool> {
    let mut closure_to_fn: HashMap<ClosureId, FnId> = HashMap::new();
    for (i, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(i));
        }
    }
    compute_stackless_suspend_summary_inner(module, &closure_to_fn)
}

fn compute_stackless_suspend_summary_inner(
    module: &Module,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Vec<bool> {
    let n = module.functions.len();
    let mut suspends = vec![false; n];
    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if suspends[fi] {
                continue;
            }
            let mut found = false;
            for block in &func.body.blocks {
                if let Terminator::Call { callee, .. } = &block.terminator {
                    match callee {
                        Callee::Intrinsic(IntrinsicOp::YieldNow) => {
                            found = true;
                            break;
                        }
                        Callee::Direct(target) => {
                            if target.index() < n && suspends[target.index()] {
                                found = true;
                                break;
                            }
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn(module, &func.body, closure, closure_to_fn)
                                && suspends[cfn.index()]
                            {
                                found = true;
                                break;
                            }
                        }
                        Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
            }
            if found {
                suspends[fi] = true;
                changed = true;
            }
        }
    }
    suspends
}

/// Returns true if `ty` transitively contains a `SyncOnly` value (e.g. an OS
/// `MutexGuard`) that cannot be held live across a suspend point (`zil_async.md §3.3`).
pub fn ty_contains_sync_only(module: &Module, ty: TyId) -> bool {
    let mut seen = Vec::new();
    ty_contains_sync_only_inner(module, ty, &mut seen)
}

fn ty_contains_sync_only_inner(module: &Module, ty: TyId, seen: &mut Vec<TyId>) -> bool {
    if seen.contains(&ty) {
        return false;
    }
    seen.push(ty);
    let tys = &module.tys;
    let res = match tys.get(ty) {
        Some(TyKind::Opaque(OpaqueTy::MutexGuard { .. })) => true,
        Some(TyKind::Tuple(elems)) => elems
            .iter()
            .any(|&e| ty_contains_sync_only_inner(module, e, seen)),
        Some(
            TyKind::Array { element: inner, .. }
            | TyKind::Slice(inner)
            | TyKind::Managed(inner)
            | TyKind::Desc(inner)
            | TyKind::Ref { pointee: inner, .. }
            | TyKind::ScopePtr { pointee: inner, .. },
        ) => ty_contains_sync_only_inner(module, *inner, seen),
        Some(TyKind::ErrorUnion { ok, err }) => {
            ty_contains_sync_only_inner(module, *ok, seen)
                || ty_contains_sync_only_inner(module, *err, seen)
        }
        Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
            def.variants.iter().any(|v| {
                v.fields.iter().any(|f| {
                    let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                    ty_contains_sync_only_inner(module, fty, seen)
                })
            })
        }),
        Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
            cd.captures.iter().any(|&c| {
                let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                ty_contains_sync_only_inner(module, cty, seen)
            })
        }),
        Some(TyKind::Dyn { def, .. } | TyKind::OwnedDyn { def, .. }) => module
            .dyn_impls
            .iter()
            .filter(|di| di.dyn_id == *def)
            .any(|di| ty_contains_sync_only_inner(module, di.concrete_ty, seen)),
        Some(
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_),
        )
        | None => false,
    };
    seen.pop();
    res
}

fn callee_stackless_suspends(
    callee: &Callee,
    module: &Module,
    body: &zil_ir::body::Body,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> bool {
    match callee {
        Callee::Intrinsic(IntrinsicOp::YieldNow) => true,
        Callee::Direct(target) => stackless_suspends
            .get(target.index())
            .copied()
            .unwrap_or(false),
        Callee::Closure { closure, .. } => resolve_closure_fn(module, body, closure, closure_to_fn)
            .and_then(|cfn| stackless_suspends.get(cfn.index()).copied())
            .unwrap_or(false),
        Callee::Indirect(_)
        | Callee::DynSlot { .. }
        | Callee::Foreign(_)
        | Callee::Intrinsic(_) => false,
    }
}

/// Verifies all stackless async invariants across `module`:
/// 1. `with sync`, `Drop`, `Abandon`, `DynSlotImpl`, `ThreadScope`, and `RegisterDefer`
///    entries cannot transitively suspend (`zil_async.md §3.2`).
/// 2. `SyncEnter`/`SyncExit` nesting is balanced along every CFG path and no
///    suspend point occurs while `sync_depth > 0` (`zil_async.md §3.2`).
/// 3. No `SyncOnly` value (such as `MutexGuard`) is initialized/live across any
///    stackless suspend point (`zil_async.md §3.3`).
///
/// Returns the computed `stackless_suspends` vector on success.
pub fn verify_stackless_async_contracts(
    module: &Module,
) -> Result<Vec<bool>, (FnId, &'static str)> {
    let mut closure_to_fn: HashMap<ClosureId, FnId> = HashMap::new();
    for (i, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(i));
        }
    }

    let stackless_suspends = compute_stackless_suspend_summary_inner(module, &closure_to_fn);

    // Also compute legacy TaskYield summary solely to enforce `with sync` uniformly.
    let n = module.functions.len();
    let mut legacy_suspends = vec![false; n];
    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if legacy_suspends[fi] {
                continue;
            }
            for block in &func.body.blocks {
                if let Terminator::Call { callee, .. } = &block.terminator {
                    let hits = match callee {
                        Callee::Intrinsic(IntrinsicOp::TaskYield) => true,
                        Callee::Direct(target) => {
                            target.index() < n && legacy_suspends[target.index()]
                        }
                        Callee::Closure { closure, .. } => {
                            resolve_closure_fn(module, &func.body, closure, &closure_to_fn)
                                .is_some_and(|cfn| legacy_suspends[cfn.index()])
                        }
                        Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => false,
                    };
                    if hits {
                        legacy_suspends[fi] = true;
                        changed = true;
                        break;
                    }
                }
            }
        }
    }

    // 1. Check function-level synchronous contracts and forbidden roles.
    for (fi, func) in module.functions.iter().enumerate() {
        let fid = FnId::from_index(fi);
        let is_sync_contract = func
            .sig
            .state_contracts
            .contains(&StateContractClause::SyncOnly);
        if is_sync_contract && (stackless_suspends[fi] || legacy_suspends[fi]) {
            return Err((fid, "function declared `with sync` cannot suspend"));
        }
        if stackless_suspends[fi] {
            match func.sig.role {
                FnRole::Drop(_) => {
                    return Err((
                        fid,
                        "`Drop` implementation is `with sync` and cannot suspend",
                    ));
                }
                FnRole::Abandon(_) => {
                    return Err((fid, "linear `abandon` entry is terminal and cannot suspend"));
                }
                FnRole::DynSlotImpl { .. } => {
                    return Err((fid, "dynamic interface slot implementation cannot suspend"));
                }
                FnRole::Normal | FnRole::LinearMethod(_) => {
                    // `main` IS the root task (`zil_async.md §3.1`) and may suspend!
                }
            }
        }

        // Reject suspending closures passed to `RegisterDefer`, `ThreadScope`, or C registrations.
        for block in &func.body.blocks {
            for inst in &block.instructions {
                if let InstructionKind::RegisterDefer {
                    closure: Operand::Copy(p) | Operand::Move(p),
                    ..
                } = &inst.kind
                    && let Some(cfn) = resolve_closure_fn(module, &func.body, p, &closure_to_fn)
                    && stackless_suspends[cfn.index()]
                {
                    return Err((fid, "deferred cleanup closure cannot suspend"));
                }
            }
            if let Terminator::Call {
                callee: Callee::Intrinsic(op),
                args,
                ..
            } = &block.terminator
            {
                let cb_arg = if matches!(
                    op,
                    IntrinsicOp::ThreadScope | IntrinsicOp::RegistrationStart
                ) {
                    args.get(2)
                } else if *op == IntrinsicOp::AsyncRegistrationStart {
                    args.get(3)
                } else {
                    None
                };
                if let Some(Operand::Copy(p) | Operand::Move(p)) = cb_arg
                    && let Some(cfn) = resolve_closure_fn(module, &func.body, p, &closure_to_fn)
                    && stackless_suspends[cfn.index()]
                {
                    return Err((fid, "foreign or thread_scope callback cannot suspend"));
                }
            }
        }
    }

    // 2. Check balanced `SyncEnter`/`SyncExit` nesting and forbid suspension while `sync_depth > 0`.
    for (fi, func) in module.functions.iter().enumerate() {
        let fid = FnId::from_index(fi);
        let body = &func.body;
        if body.blocks.is_empty() {
            continue;
        }
        let mut entry_depth: Vec<Option<u32>> = vec![None; body.blocks.len()];
        entry_depth[0] = Some(0);
        let mut worklist = vec![0usize];
        while let Some(bi) = worklist.pop() {
            let mut depth = entry_depth[bi].unwrap_or(0);
            let block = &body.blocks[bi];
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::SyncEnter => {
                        depth = depth
                            .checked_add(1)
                            .ok_or((fid, "sync block nesting overflow"))?;
                    }
                    InstructionKind::SyncExit => {
                        depth = depth
                            .checked_sub(1)
                            .ok_or((fid, "unmatched SyncExit instruction"))?;
                    }
                    InstructionKind::Assign { .. }
                    | InstructionKind::Drop { .. }
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::RegisterDefer { .. } => {}
                }
            }
            match &block.terminator {
                Terminator::Return { .. } => {
                    if depth != 0 {
                        return Err((fid, "unclosed sync block at function return"));
                    }
                }
                Terminator::Call { callee, .. } => {
                    if depth > 0 {
                        let is_susp = callee_stackless_suspends(
                            callee,
                            module,
                            body,
                            &stackless_suspends,
                            &closure_to_fn,
                        ) || matches!(
                            callee,
                            Callee::Intrinsic(IntrinsicOp::TaskYield)
                        ) || matches!(
                            callee,
                            Callee::Direct(target)
                                if legacy_suspends.get(target.index()).copied().unwrap_or(false)
                        );
                        if is_susp {
                            return Err((fid, "cannot suspend inside a `sync` block"));
                        }
                    }
                }
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Assert { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_) => {}
            }
            for (_, target) in block.terminator.edges() {
                let ti = target.index();
                if ti >= body.blocks.len() {
                    continue;
                }
                match entry_depth[ti] {
                    None => {
                        entry_depth[ti] = Some(depth);
                        worklist.push(ti);
                    }
                    Some(prev) if prev != depth => {
                        return Err((
                            fid,
                            "inconsistent sync block nesting depth across control-flow join",
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    // 3. Check `SyncOnly` values cannot be held initialized across stackless suspend points (`§3.3`).
    for (fi, func) in module.functions.iter().enumerate() {
        if !stackless_suspends[fi] {
            continue;
        }
        let fid = FnId::from_index(fi);
        let body = &func.body;
        if body.blocks.is_empty() {
            continue;
        }
        let sync_only_locals: Vec<bool> = body
            .locals
            .iter()
            .map(|decl| ty_contains_sync_only(module, decl.ty))
            .collect();
        if !sync_only_locals.iter().any(|&b| b) {
            continue;
        }

        let num_locals = body.locals.len();
        let mut in_state: Vec<Option<Vec<bool>>> = vec![None; body.blocks.len()];
        let mut init0 = vec![false; num_locals];
        for l in 0..(body.param_count as usize).min(num_locals) {
            if sync_only_locals[l] {
                init0[l] = true;
            }
        }
        in_state[0] = Some(init0);
        let mut worklist = vec![0usize];

        while let Some(bi) = worklist.pop() {
            let mut may_init = in_state[bi]
                .clone()
                .unwrap_or_else(|| vec![false; num_locals]);
            let block = &body.blocks[bi];

            for inst in &block.instructions {
                // First process source moves/drops in evaluation order.
                for acc in inst.kind.accesses() {
                    if let PlaceRoot::Local(l) = acc.place.root
                        && acc.place.projections.is_empty()
                        && l.index() < num_locals
                        && sync_only_locals[l.index()]
                    {
                        match acc.access {
                            PlaceAccess::Move | PlaceAccess::Drop => {
                                may_init[l.index()] = false;
                            }
                            PlaceAccess::Init => {
                                may_init[l.index()] = true;
                            }
                            PlaceAccess::Copy
                            | PlaceAccess::Borrow(_)
                            | PlaceAccess::AddrOf { .. }
                            | PlaceAccess::Describe
                            | PlaceAccess::ReplaceInstance
                            | PlaceAccess::InspectTag
                            | PlaceAccess::InspectLen
                            | PlaceAccess::CallClosure(_) => {}
                        }
                    }
                }
                match &inst.kind {
                    InstructionKind::StorageDead(l) => {
                        if l.index() < num_locals {
                            may_init[l.index()] = false;
                        }
                    }
                    InstructionKind::Assign { dest, .. } => {
                        if let PlaceRoot::Local(l) = dest.root
                            && l.index() < num_locals
                            && sync_only_locals[l.index()]
                        {
                            may_init[l.index()] = true;
                        }
                    }
                    InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                        if let PlaceRoot::Local(l) = place.root
                            && place.projections.is_empty()
                            && l.index() < num_locals
                        {
                            may_init[l.index()] = false;
                        }
                    }
                    InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::RegisterDefer { .. } => {}
                }
            }

            // Process terminator argument accesses BEFORE checking suspension.
            for acc in block.terminator.accesses() {
                if let PlaceRoot::Local(l) = acc.place.root
                    && acc.place.projections.is_empty()
                    && l.index() < num_locals
                    && sync_only_locals[l.index()]
                    && matches!(acc.access, PlaceAccess::Move | PlaceAccess::Drop)
                {
                    may_init[l.index()] = false;
                }
            }

            if let Terminator::Call { callee, .. } = &block.terminator
                && callee_stackless_suspends(
                    callee,
                    module,
                    body,
                    &stackless_suspends,
                    &closure_to_fn,
                )
                && may_init.iter().any(|&live| live)
            {
                return Err((
                    fid,
                    "`SyncOnly` value (such as `MutexGuard`) cannot be held live across a suspend point",
                ));
            }

            for (edge_kind, target) in block.terminator.edges() {
                let ti = target.index();
                if ti >= body.blocks.len() {
                    continue;
                }
                let mut edge_state = may_init.clone();
                if edge_kind == EdgeKind::CallReturn
                    && let Terminator::Call { dest, .. } = &block.terminator
                    && let PlaceRoot::Local(l) = dest.root
                    && l.index() < num_locals
                    && sync_only_locals[l.index()]
                {
                    edge_state[l.index()] = true;
                }
                match &mut in_state[ti] {
                    None => {
                        in_state[ti] = Some(edge_state);
                        worklist.push(ti);
                    }
                    Some(existing) => {
                        let mut grew = false;
                        for (e, &n_val) in existing.iter_mut().zip(&edge_state) {
                            if n_val && !*e {
                                *e = true;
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
    }

    Ok(stackless_suspends)
}
