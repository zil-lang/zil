//! The single semantic rule kernel (`spec/semantic-kernel.md` §5).
//!
//! Holds the state domain, its order and join, the transfer of every
//! operation and edge, and exit obligations. It contains no fixpoint
//! scheduling, no diagnostic policy and cannot construct a verified module:
//! `zil-solve` iterates these rules, `zil-check` applies them once per
//! operation and edge to an untrusted certificate.
#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

pub mod arith_cert;
mod async_deployment;
mod async_verify;
mod borrow;
mod loans;
mod paths;
pub mod protocol;
mod serial_verify;
mod state;
mod target_deployment;
mod transfer;

pub use arith_cert::{
    LinearIneq, MAX_CERT_ROWS, MAX_CERT_VARS, MAX_CERT_WEIGHT, MAX_LIN_FACTS, MAX_TERMS_PER_ROW,
    goal_negation_rows, synthesize_refutation, verify_refutation,
};
pub use async_deployment::{
    ASYNC_GROUP_BYTES, ASYNC_IO_REACTOR_TABLES_BYTES, ASYNC_PARK_BUCKET_BYTES,
    ASYNC_PARK_BUCKETS_COUNT, ASYNC_RUNTIME_GLOBAL_TABLES_BYTES, ASYNC_RUNTIME_MISC_GLOBALS_BYTES,
    ASYNC_SCOPE_BYTES, ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES, ASYNC_TASK_HEADER_BOUNDED_BYTES,
    ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES, ASYNC_TASK_HEADER_NORMAL_BYTES,
    ASYNC_TIMER_SHARD_BYTES, ASYNC_TIMER_SHARDS_COUNT, ASYNC_WAIT_NODE_BYTES, ASYNC_WAKER_BYTES,
    ASYNC_WORKER_Q_BYTES, ASYNC_WORKER_QS_COUNT, AsyncDeploymentViolation,
    HOST_SCOPE_SLAB_HEADER_BYTES, HOST_SCOPE_SLAB_MAX_BYTES, HOST_SCOPE_SLAB_MIN_BYTES,
    NO_HEAP_TIMER_POOL_BYTES, host_heterogeneous_scope_slabs_upper_bound,
    host_multi_scope_slabs_upper_bound, host_single_scope_slabs_bytes, verify_async_deployment,
    verify_async_deployment_for_entry,
};
pub use async_verify::{
    compute_stackless_suspend_summary, dyn_slot_suspends, is_stackless_suspend_intrinsic,
    resolve_dyn_id, ty_contains_sync_only, verify_stackless_async_contracts,
};
pub use loans::{
    EXTERNAL, Liveness, Loan, LoanKind, LoanTable, ReceiverUses, effective_receiver_fields,
};
pub use paths::{MovePaths, PathId, tracked_len};
pub use protocol::{
    HandleProtocolSlot, ProtoHandleInfo, VecProtocolSummary, proto_handle_info,
    vec_element_proto_info,
};
pub use state::{BitSet, Carries, InitState, MustFacts, State};
pub use target_deployment::{
    TargetDeploymentViolation, Wasm32DeploymentReport, verify_wasm32_deployment,
};
pub use transfer::{Kernel, Successor, Violation, ViolationKind};

/// Reference to the base crate keeps spans available to violation
/// rendering without a second schema.
pub use zil_base::Span;

/// Computes a sound, deterministic per-function return flow summary:
/// which parameter indices (`0..64`), closure capture indices (`0..64`),
/// and (when returning a closure) per-field parameter origins may flow into
/// each function's return value.
///
/// Both `zil-solve` and `zil-check` derive this independently from the IR
/// module (never from untrusted certificate claims), so a forged certificate
/// cannot weaken caller borrow checking.
pub(crate) fn is_structural_mutation(op: zil_ir::body::IntrinsicOp) -> bool {
    use zil_ir::body::IntrinsicOp as I;
    matches!(
        op,
        I::VecReserve
            | I::VecPush
            | I::VecTryPush
            | I::VecPop
            | I::VecTruncate
            | I::VecIntoIterNext
            | I::PoolPut
            | I::PoolRemove
            | I::ScopeArenaReset
    )
}

pub(crate) fn ty_holds_reference(tys: &zil_ir::body::TyTable, ty: zil_ir::body::TyId) -> bool {
    fn walk(
        tys: &zil_ir::body::TyTable,
        ty: zil_ir::body::TyId,
        seen: &mut Vec<zil_ir::body::TyId>,
    ) -> bool {
        use zil_ir::body::{OpaqueTy, TyKind};
        if seen.contains(&ty) {
            return false;
        }
        seen.push(ty);
        let Some(kind) = tys.get(ty) else {
            return false;
        };
        match kind {
            TyKind::Ref { .. } => true,
            TyKind::Unit
            | TyKind::Never
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Param(_)
            | TyKind::FnPtr { .. } => false,
            TyKind::Opaque(op) => match op {
                OpaqueTy::Cell { inner } => walk(tys, *inner, seen),
                OpaqueTy::Vec { element }
                | OpaqueTy::VecIntoIter { element }
                | OpaqueTy::Pool { element } => walk(tys, *element, seen),
                OpaqueTy::Mutex { payload } | OpaqueTy::MutexGuard { payload, .. } => {
                    walk(tys, *payload, seen)
                }
                OpaqueTy::AsyncTask { result, .. }
                | OpaqueTy::AsyncTaskReservation { result, .. } => walk(tys, *result, seen),
                OpaqueTy::SyncCell(_)
                | OpaqueTy::PoolKey { .. }
                | OpaqueTy::ForeignHandle
                | OpaqueTy::CWideString
                | OpaqueTy::CVoid
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::AsyncTaskGroup
                | OpaqueTy::SerialExec => false,
            },
            TyKind::Slice(inner) | TyKind::Array { element: inner, .. } => walk(tys, *inner, seen),
            TyKind::Tuple(elems) => elems.iter().any(|e| walk(tys, *e, seen)),
            TyKind::ErrorUnion { ok, err } => walk(tys, *ok, seen) || walk(tys, *err, seen),
            TyKind::Closure { def, args } => tys.closure(*def).is_some_and(|c| {
                c.captures.iter().any(|cap| {
                    tys.subst_lookup(*cap, *args)
                        .is_some_and(|t| walk(tys, t, seen))
                })
            }),
            TyKind::Adt { adt, args } => tys.get_adt(*adt).is_some_and(|def| {
                def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        tys.subst_lookup(f.ty, *args)
                            .is_some_and(|t| walk(tys, t, seen))
                    })
                })
            }),
            TyKind::Dyn { .. } => false,
            TyKind::BoxDyn { context, .. } => context.is_some_and(|c| walk(tys, c, seen)),
        }
    }
    walk(tys, ty, &mut Vec::new())
}

/// Strictly conservative predicate: returns `true` only when a value of `ty`
/// consists purely of scalars and/or non-parameterized `ScopePtr`/`PoolKey`
/// handles (with zero host `Ref`, `Closure`, `Dyn`, `BoxDyn`, `Param`, or
/// `Region::Param`). Copying such a value out of a dereferenced container
/// cannot retain a host borrow of that container; its region/pool lifetime is
/// tracked separately by `ptr_scopes` / `live_scopes`.
pub(crate) fn ty_is_pure_scope_handle_or_scalar(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
) -> bool {
    fn walk(
        tys: &zil_ir::body::TyTable,
        ty: zil_ir::body::TyId,
        seen: &mut Vec<zil_ir::body::TyId>,
    ) -> bool {
        use zil_ir::body::{OpaqueTy, Region, TyKind};
        if seen.contains(&ty) {
            return true;
        }
        seen.push(ty);
        let Some(kind) = tys.get(ty) else {
            return false;
        };
        match kind {
            TyKind::Unit
            | TyKind::Never
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. } => true,
            TyKind::ScopePtr { region, .. } => !matches!(region, Region::Param(_)),
            TyKind::Opaque(OpaqueTy::PoolKey { region }) => !matches!(region, Region::Param(_)),
            TyKind::Tuple(elems) => elems.iter().all(|e| walk(tys, *e, seen)),
            TyKind::Array { element, .. } => walk(tys, *element, seen),
            TyKind::ErrorUnion { ok, err } => walk(tys, *ok, seen) && walk(tys, *err, seen),
            TyKind::Adt { adt, args } => tys.get_adt(*adt).is_some_and(|def| {
                def.variants.iter().all(|v| {
                    v.fields.iter().all(|f| {
                        tys.subst_lookup(f.ty, *args)
                            .is_some_and(|t| walk(tys, t, seen))
                    })
                })
            }),
            TyKind::Ref { .. }
            | TyKind::Slice(_)
            | TyKind::Closure { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => false,
        }
    }
    walk(tys, ty, &mut Vec::new())
}

pub(crate) fn ty_holds_mut_container_ref(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
) -> bool {
    fn walk(
        tys: &zil_ir::body::TyTable,
        ty: zil_ir::body::TyId,
        seen: &mut Vec<zil_ir::body::TyId>,
    ) -> bool {
        use zil_ir::body::{Mutability, OpaqueTy, TyKind};
        if seen.contains(&ty) {
            return false;
        }
        seen.push(ty);
        let Some(kind) = tys.get(ty) else {
            return false;
        };
        match kind {
            TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee,
                ..
            } => {
                matches!(
                    tys.get(*pointee),
                    Some(TyKind::Opaque(
                        OpaqueTy::Vec { .. }
                            | OpaqueTy::VecIntoIter { .. }
                            | OpaqueTy::Pool { .. }
                            | OpaqueTy::ScopeArena { .. }
                    ))
                ) || walk(tys, *pointee, seen)
            }
            TyKind::Unit
            | TyKind::Never
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Param(_)
            | TyKind::FnPtr { .. }
            | TyKind::Opaque(_)
            | TyKind::Dyn { .. } => false,
            TyKind::BoxDyn { context, .. } => context.is_some_and(|c| walk(tys, c, seen)),
            TyKind::Ref { pointee: inner, .. }
            | TyKind::Slice(inner)
            | TyKind::Array { element: inner, .. } => walk(tys, *inner, seen),
            TyKind::Tuple(elems) => elems.iter().any(|e| walk(tys, *e, seen)),
            TyKind::ErrorUnion { ok, err } => walk(tys, *ok, seen) || walk(tys, *err, seen),
            TyKind::Closure { def, args } => tys.closure(*def).is_some_and(|c| {
                c.captures.iter().any(|cap| {
                    tys.subst_lookup(*cap, *args)
                        .is_some_and(|t| walk(tys, t, seen))
                })
            }),
            TyKind::Adt { adt, args } => tys.get_adt(*adt).is_some_and(|def| {
                def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        tys.subst_lookup(f.ty, *args)
                            .is_some_and(|t| walk(tys, t, seen))
                    })
                })
            }),
        }
    }
    walk(tys, ty, &mut Vec::new())
}

pub fn compute_return_summaries(module: &zil_ir::body::Module) -> Vec<zil_ir::body::ReturnSummary> {
    use zil_ir::body::{
        AggregateKind, Callee, InstructionKind, IntrinsicOp, Operand, OperandRole, PlaceAccess,
        PlaceRoot, Projection, ReturnSummary, Rvalue, Terminator,
    };

    #[derive(Clone, PartialEq, Eq)]
    enum FieldFlow {
        Unset,
        Known(Vec<u64>),
        Top,
    }

    impl FieldFlow {
        fn join_with(&mut self, other: &FieldFlow) -> bool {
            match (&mut *self, other) {
                (FieldFlow::Top, _) | (_, FieldFlow::Unset) => false,
                (FieldFlow::Unset, FieldFlow::Known(v)) => {
                    *self = FieldFlow::Known(v.clone());
                    true
                }
                (FieldFlow::Unset, FieldFlow::Top) => {
                    *self = FieldFlow::Top;
                    true
                }
                (FieldFlow::Known(a), FieldFlow::Known(b)) if a.len() == b.len() => {
                    let mut ch = false;
                    for (x, y) in a.iter_mut().zip(b) {
                        let next = *x | *y;
                        if next != *x {
                            *x = next;
                            ch = true;
                        }
                    }
                    ch
                }
                (FieldFlow::Known(_), FieldFlow::Known(_) | FieldFlow::Top) => {
                    *self = FieldFlow::Top;
                    true
                }
            }
        }
    }

    let op_place_deps = |op: &Operand, deps: &[u64]| -> u64 {
        match op {
            Operand::Copy(p) | Operand::Move(p) => match p.root {
                PlaceRoot::Local(l) => deps.get(l.index()).copied().unwrap_or(0),
                PlaceRoot::Capture(_) => 0,
            },
            Operand::Const(_) | Operand::Pooled(_) => 0,
        }
    };

    let op_place_cap_deps = |op: &Operand, cap_deps: &[u64]| -> u64 {
        match op {
            Operand::Copy(p) | Operand::Move(p) => match p.root {
                PlaceRoot::Local(l) => cap_deps.get(l.index()).copied().unwrap_or(0),
                PlaceRoot::Capture(ci) => {
                    if ci < 64 {
                        1u64 << ci
                    } else {
                        u64::MAX
                    }
                }
            },
            Operand::Const(_) | Operand::Pooled(_) => 0,
        }
    };

    let n = module.functions.len();
    let mut summaries: Vec<ReturnSummary> = module
        .functions
        .iter()
        .map(|f| ReturnSummary {
            closure: f.body.closure,
            forwarded_receiver: loans::forwarded_receiver(&f.body),
            ..ReturnSummary::default()
        })
        .collect();
    let mut field_flows = vec![FieldFlow::Unset; n];

    let mut closure_to_fn: std::collections::HashMap<zil_ir::body::ClosureId, usize> =
        std::collections::HashMap::new();
    for (fi, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_to_fn.insert(cid, fi);
        }
    }
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut closure_callers: Vec<usize> = Vec::new();
    for (fi, func) in module.functions.iter().enumerate() {
        let mut has_closure_consumer = false;
        for block in &func.body.blocks {
            for inst in &block.instructions {
                if let InstructionKind::Assign { value, .. } = &inst.kind {
                    match value {
                        Rvalue::FnRef(cid) if cid.index() < n => {
                            dependents[cid.index()].push(fi);
                        }
                        Rvalue::Aggregate {
                            kind: AggregateKind::Closure { def, .. },
                            ..
                        } => {
                            if let Some(&cfn) = closure_to_fn.get(def) {
                                dependents[cfn].push(fi);
                            }
                        }
                        Rvalue::Use(_)
                        | Rvalue::Ref { .. }
                        | Rvalue::Reserve { .. }
                        | Rvalue::SliceRef { .. }
                        | Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::UnsizeDyn { .. }
                        | Rvalue::Aggregate { .. }
                        | Rvalue::ErrorUnion { .. }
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
                }
            }
            if let Terminator::Call { callee, .. } = &block.terminator {
                match callee {
                    Callee::Direct(cid) if cid.index() < n => {
                        dependents[cid.index()].push(fi);
                    }
                    Callee::Closure { .. }
                    | Callee::Intrinsic(
                        IntrinsicOp::ScopedCallback
                        | IntrinsicOp::GoSpawn
                        | IntrinsicOp::TaskReserveStart
                        | IntrinsicOp::SelectRace
                        | IntrinsicOp::TryJoin
                        | IntrinsicOp::SerialExecNew
                        | IntrinsicOp::AsyncBlocking,
                    ) => has_closure_consumer = true,
                    Callee::Direct(_)
                    | Callee::Indirect(_)
                    | Callee::DynSlot { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {}
                }
            }
        }
        if has_closure_consumer {
            closure_callers.push(fi);
        }
    }
    for deps in &mut dependents {
        deps.sort_unstable();
        deps.dedup();
    }
    let mut dirty = vec![true; n];
    let mut next_dirty = vec![false; n];
    let mut changed = true;
    let max_rounds = n.saturating_mul(64).max(1) + 1;
    for _ in 0..max_rounds {
        if !changed {
            break;
        }
        changed = false;
        next_dirty.fill(false);
        for (fi, func) in module.functions.iter().enumerate() {
            if !dirty[fi] {
                continue;
            }
            let body = &func.body;
            let param_count = body.params().count();
            if param_count >= 64 {
                if summaries[fi].param_mask != u64::MAX
                    || summaries[fi].capture_mask != u64::MAX
                    || summaries[fi].mutating_params != u64::MAX
                    || summaries[fi].mutating_captures != u64::MAX
                    || summaries[fi].addr_store_params != u64::MAX
                    || summaries[fi].addr_store_captures != u64::MAX
                    || field_flows[fi] != FieldFlow::Top
                {
                    summaries[fi].param_mask = u64::MAX;
                    summaries[fi].capture_mask = u64::MAX;
                    summaries[fi].mutating_params = u64::MAX;
                    summaries[fi].mutating_captures = u64::MAX;
                    summaries[fi].addr_store_params = u64::MAX;
                    summaries[fi].addr_store_captures = u64::MAX;
                    summaries[fi].ret_field_param_masks.clear();
                    field_flows[fi] = FieldFlow::Top;
                    changed = true;
                    for &dep in &dependents[fi] {
                        next_dirty[dep] = true;
                    }
                    if func.body.closure.is_some() {
                        for &cc in &closure_callers {
                            next_dirty[cc] = true;
                        }
                    }
                }
                continue;
            }
            let all_params_mask = if param_count == 0 {
                0u64
            } else {
                (1u64 << param_count) - 1
            };
            let mut deps = vec![0u64; body.locals.len()];
            let mut cap_deps = vec![0u64; body.locals.len()];
            let mut local_fields = vec![FieldFlow::Unset; body.locals.len()];
            let mut local_cap_fields = vec![FieldFlow::Unset; body.locals.len()];
            for (pi, p) in body.params().enumerate() {
                if p.index() < deps.len() {
                    deps[p.index()] = 1u64 << pi;
                    local_fields[p.index()] = FieldFlow::Top;
                    local_cap_fields[p.index()] = FieldFlow::Top;
                }
            }

            let mut local_changed = true;
            let mut ret_param = summaries[fi].param_mask;
            let mut ret_cap = summaries[fi].capture_mask;
            let mut mut_param = summaries[fi].mutating_params;
            let mut mut_cap = summaries[fi].mutating_captures;
            let mut addr_store_param = summaries[fi].addr_store_params;
            let mut addr_store_cap = summaries[fi].addr_store_captures;
            let mut ret_fields = field_flows[fi].clone();

            let cx = body.cx(&module.tys);
            let local_holds_addr: Vec<bool> = body
                .locals
                .iter()
                .map(|d| module.tys.holds_address(d.ty))
                .collect();
            let place_holds_addr = |p: &zil_ir::body::Place| -> bool {
                if p.projections.is_empty()
                    && let PlaceRoot::Local(l) = p.root
                    && let Some(&holds) = local_holds_addr.get(l.index())
                {
                    return holds;
                }
                zil_ir::body::type_place(p, &cx).map_or(true, |t| module.tys.holds_address(t.ty()))
            };

            while local_changed {
                local_changed = false;
                for block in &body.blocks {
                    for inst in &block.instructions {
                        if !matches!(
                            &inst.kind,
                            InstructionKind::Assign { .. }
                                | InstructionKind::Replace { .. }
                                | InstructionKind::Swap { .. }
                        ) {
                            continue;
                        }
                        let accesses = inst.kind.accesses();
                        match &inst.kind {
                            InstructionKind::Assign { dest, value } => {
                                let dest_holds = place_holds_addr(dest);
                                let mut rhs_p = 0u64;
                                let mut rhs_c = 0u64;
                                if dest_holds {
                                    for a in &accesses {
                                        let carries_addr =
                                            matches!(a.access, PlaceAccess::Borrow(_))
                                                || place_holds_addr(a.place.as_ref());
                                        if a.access != PlaceAccess::Init && carries_addr {
                                            match a.place.root {
                                                PlaceRoot::Local(l) => {
                                                    if l.index() < deps.len() {
                                                        rhs_p |= deps[l.index()];
                                                        rhs_c |= cap_deps[l.index()];
                                                    }
                                                }
                                                PlaceRoot::Capture(ci) => {
                                                    if ci < 64 {
                                                        rhs_c |= 1u64 << ci;
                                                    } else {
                                                        rhs_c = u64::MAX;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if dest_holds
                                    && (dest.first_deref().is_some()
                                        || matches!(dest.root, PlaceRoot::Capture(_)))
                                {
                                    match dest.root {
                                        PlaceRoot::Local(l) if l.index() < deps.len() => {
                                            addr_store_param |= deps[l.index()];
                                            addr_store_cap |= cap_deps[l.index()];
                                        }
                                        PlaceRoot::Capture(ci) => {
                                            addr_store_cap |=
                                                if ci < 64 { 1u64 << ci } else { u64::MAX };
                                        }
                                        PlaceRoot::Local(_) => {}
                                    }
                                }
                                if dest
                                    .projections
                                    .iter()
                                    .any(|p| matches!(p, Projection::Deref))
                                {
                                    if rhs_p != 0 || rhs_c != 0 {
                                        for (d, c) in deps.iter_mut().zip(&mut cap_deps) {
                                            let np = *d | rhs_p;
                                            let nc = *c | rhs_c;
                                            if np != *d || nc != *c {
                                                *d = np;
                                                *c = nc;
                                                local_changed = true;
                                            }
                                        }
                                        for lf in &mut local_fields {
                                            if *lf != FieldFlow::Top {
                                                *lf = FieldFlow::Top;
                                                local_changed = true;
                                            }
                                        }
                                        for lcf in &mut local_cap_fields {
                                            if *lcf != FieldFlow::Top {
                                                *lcf = FieldFlow::Top;
                                                local_changed = true;
                                            }
                                        }
                                    }
                                } else if let PlaceRoot::Local(l) = dest.root
                                    && l.index() < deps.len()
                                {
                                    let np = deps[l.index()] | rhs_p;
                                    let nc = cap_deps[l.index()] | rhs_c;
                                    if np != deps[l.index()] || nc != cap_deps[l.index()] {
                                        deps[l.index()] = np;
                                        cap_deps[l.index()] = nc;
                                        local_changed = true;
                                    }
                                    let (rhs_flow, rhs_cap_flow) = if !dest.projections.is_empty() {
                                        (FieldFlow::Top, FieldFlow::Top)
                                    } else {
                                        match value {
                                            Rvalue::Aggregate { kind, operands } => {
                                                let track = match kind {
                                                    AggregateKind::Closure { .. }
                                                    | AggregateKind::Tuple => true,
                                                    AggregateKind::Adt { adt, .. } => module
                                                        .tys
                                                        .get_adt(*adt)
                                                        .is_some_and(|def| match def.kind {
                                                            zil_ir::body::AdtKind::Record => true,
                                                            zil_ir::body::AdtKind::Enum => false,
                                                        }),
                                                    AggregateKind::Array { .. } => false,
                                                };
                                                if track {
                                                    (
                                                        FieldFlow::Known(
                                                            operands
                                                                .iter()
                                                                .map(|f| op_place_deps(f, &deps))
                                                                .collect(),
                                                        ),
                                                        FieldFlow::Known(
                                                            operands
                                                                .iter()
                                                                .map(|f| {
                                                                    op_place_cap_deps(f, &cap_deps)
                                                                })
                                                                .collect(),
                                                        ),
                                                    )
                                                } else {
                                                    (FieldFlow::Top, FieldFlow::Top)
                                                }
                                            }
                                            Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                                                if p.projections.is_empty() =>
                                            {
                                                match p.root {
                                                    PlaceRoot::Local(src)
                                                        if src.index() < local_fields.len() =>
                                                    {
                                                        (
                                                            local_fields[src.index()].clone(),
                                                            local_cap_fields[src.index()].clone(),
                                                        )
                                                    }
                                                    PlaceRoot::Local(_) | PlaceRoot::Capture(_) => {
                                                        (FieldFlow::Top, FieldFlow::Top)
                                                    }
                                                }
                                            }
                                            Rvalue::Use(_)
                                            | Rvalue::ErrorUnion { .. }
                                            | Rvalue::Ref { .. }
                                            | Rvalue::Reserve { .. }
                                            | Rvalue::SliceRef { .. }
                                            | Rvalue::AddrOf { .. }
                                            | Rvalue::PtrCast { .. }
                                            | Rvalue::PtrAdd { .. }
                                            | Rvalue::UnsizeDyn { .. }
                                            | Rvalue::Unary { .. }
                                            | Rvalue::Binary { .. }
                                            | Rvalue::Convert { .. }
                                            | Rvalue::Discriminant(_)
                                            | Rvalue::ErrorArm(_)
                                            | Rvalue::Len(_)
                                            | Rvalue::FnRef(_)
                                            | Rvalue::ForeignFnRef(_)
                                            | Rvalue::StaticUtf(_) => {
                                                (FieldFlow::Top, FieldFlow::Top)
                                            }
                                        }
                                    };
                                    if local_fields[l.index()].join_with(&rhs_flow) {
                                        local_changed = true;
                                    }
                                    if local_cap_fields[l.index()].join_with(&rhs_cap_flow) {
                                        local_changed = true;
                                    }
                                }
                            }
                            InstructionKind::Replace { place, old, .. } => {
                                if place_holds_addr(place)
                                    && (place.first_deref().is_some()
                                        || matches!(place.root, PlaceRoot::Capture(_)))
                                {
                                    match place.root {
                                        PlaceRoot::Local(l) if l.index() < deps.len() => {
                                            addr_store_param |= deps[l.index()];
                                            addr_store_cap |= cap_deps[l.index()];
                                        }
                                        PlaceRoot::Capture(ci) => {
                                            addr_store_cap |=
                                                if ci < 64 { 1u64 << ci } else { u64::MAX };
                                        }
                                        PlaceRoot::Local(_) => {}
                                    }
                                }
                                let mut val_p = 0u64;
                                let mut val_c = 0u64;
                                let mut old_p = 0u64;
                                let mut old_c = 0u64;
                                for a in &accesses {
                                    let (p_bits, c_bits) = match a.place.root {
                                        PlaceRoot::Local(l) if l.index() < deps.len() => {
                                            (deps[l.index()], cap_deps[l.index()])
                                        }
                                        PlaceRoot::Capture(ci) => {
                                            (0u64, if ci < 64 { 1u64 << ci } else { u64::MAX })
                                        }
                                        PlaceRoot::Local(_) => (0u64, 0u64),
                                    };
                                    match a.role {
                                        zil_ir::body::OperandRole::Value => {
                                            val_p |= p_bits;
                                            val_c |= c_bits;
                                        }
                                        zil_ir::body::OperandRole::Target => {
                                            old_p |= p_bits;
                                            old_c |= c_bits;
                                        }
                                        zil_ir::body::OperandRole::ReplacedOld
                                        | zil_ir::body::OperandRole::Index
                                        | zil_ir::body::OperandRole::Component(_)
                                        | zil_ir::body::OperandRole::Lhs
                                        | zil_ir::body::OperandRole::Rhs
                                        | zil_ir::body::OperandRole::Arg(_)
                                        | zil_ir::body::OperandRole::Callee
                                        | zil_ir::body::OperandRole::Discriminant
                                        | zil_ir::body::OperandRole::Condition
                                        | zil_ir::body::OperandRole::ReturnValue
                                        | zil_ir::body::OperandRole::DeferClosure => {}
                                    }
                                }
                                if let PlaceRoot::Local(l) = place.root
                                    && l.index() < deps.len()
                                {
                                    let np = deps[l.index()] | val_p;
                                    let nc = cap_deps[l.index()] | val_c;
                                    if np != deps[l.index()] || nc != cap_deps[l.index()] {
                                        deps[l.index()] = np;
                                        cap_deps[l.index()] = nc;
                                        local_changed = true;
                                    }
                                    if local_fields[l.index()].join_with(&FieldFlow::Top) {
                                        local_changed = true;
                                    }
                                }
                                if old.index() < deps.len() {
                                    let np = deps[old.index()] | old_p;
                                    let nc = cap_deps[old.index()] | old_c;
                                    if np != deps[old.index()] || nc != cap_deps[old.index()] {
                                        deps[old.index()] = np;
                                        cap_deps[old.index()] = nc;
                                        local_changed = true;
                                    }
                                    if local_fields[old.index()].join_with(&FieldFlow::Top) {
                                        local_changed = true;
                                    }
                                }
                            }
                            InstructionKind::Swap { left, right } => {
                                let mark_store =
                                    |p: &zil_ir::body::Place, sp: &mut u64, sc: &mut u64| {
                                        if place_holds_addr(p)
                                            && (p.first_deref().is_some()
                                                || matches!(p.root, PlaceRoot::Capture(_)))
                                        {
                                            match p.root {
                                                PlaceRoot::Local(l) if l.index() < deps.len() => {
                                                    *sp |= deps[l.index()];
                                                    *sc |= cap_deps[l.index()];
                                                }
                                                PlaceRoot::Capture(ci) => {
                                                    *sc |=
                                                        if ci < 64 { 1u64 << ci } else { u64::MAX };
                                                }
                                                PlaceRoot::Local(_) => {}
                                            }
                                        }
                                    };
                                mark_store(left, &mut addr_store_param, &mut addr_store_cap);
                                mark_store(right, &mut addr_store_param, &mut addr_store_cap);
                                let root_bits = |root: PlaceRoot| -> (u64, u64) {
                                    match root {
                                        PlaceRoot::Local(l) if l.index() < deps.len() => {
                                            (deps[l.index()], cap_deps[l.index()])
                                        }
                                        PlaceRoot::Capture(ci) => {
                                            (0u64, if ci < 64 { 1u64 << ci } else { u64::MAX })
                                        }
                                        PlaceRoot::Local(_) => (0u64, 0u64),
                                    }
                                };
                                let (lp, lc) = root_bits(left.root);
                                let (rp, rc) = root_bits(right.root);
                                if let PlaceRoot::Local(l) = left.root
                                    && l.index() < deps.len()
                                {
                                    let np = deps[l.index()] | rp;
                                    let nc = cap_deps[l.index()] | rc;
                                    if np != deps[l.index()] || nc != cap_deps[l.index()] {
                                        deps[l.index()] = np;
                                        cap_deps[l.index()] = nc;
                                        local_changed = true;
                                    }
                                    if local_fields[l.index()].join_with(&FieldFlow::Top) {
                                        local_changed = true;
                                    }
                                }
                                if let PlaceRoot::Local(r) = right.root
                                    && r.index() < deps.len()
                                {
                                    let np = deps[r.index()] | lp;
                                    let nc = cap_deps[r.index()] | lc;
                                    if np != deps[r.index()] || nc != cap_deps[r.index()] {
                                        deps[r.index()] = np;
                                        cap_deps[r.index()] = nc;
                                        local_changed = true;
                                    }
                                    if local_fields[r.index()].join_with(&FieldFlow::Top) {
                                        local_changed = true;
                                    }
                                }
                            }
                            InstructionKind::Drop { .. }
                            | InstructionKind::Abandon { .. }
                            | InstructionKind::StorageLive(_)
                            | InstructionKind::StorageDead(_)
                            | InstructionKind::ScopeEnter(_)
                            | InstructionKind::ScopeExit { .. }
                            | InstructionKind::UnsafeEnter
                            | InstructionKind::UnsafeExit
                            | InstructionKind::SyncEnter
                            | InstructionKind::SyncExit
                            | InstructionKind::SerialEnter { .. }
                            | InstructionKind::SerialExit { .. }
                            | InstructionKind::RegisterDefer { .. } => {}
                        }
                    }

                    let accesses = block.terminator.accesses();
                    match &block.terminator {
                        Terminator::Return { value } => {
                            for a in &accesses {
                                match a.place.root {
                                    PlaceRoot::Local(l) if l.index() < deps.len() => {
                                        ret_param |= deps[l.index()];
                                        ret_cap |= cap_deps[l.index()];
                                    }
                                    PlaceRoot::Capture(ci) => {
                                        ret_cap |= if ci < 64 { 1u64 << ci } else { u64::MAX };
                                    }
                                    PlaceRoot::Local(_) => {}
                                }
                            }
                            let ret_f = match value {
                                Operand::Copy(p) | Operand::Move(p) if p.projections.is_empty() => {
                                    match p.root {
                                        PlaceRoot::Local(l) if l.index() < local_fields.len() => {
                                            local_fields[l.index()].clone()
                                        }
                                        PlaceRoot::Local(_) | PlaceRoot::Capture(_) => {
                                            FieldFlow::Top
                                        }
                                    }
                                }
                                Operand::Copy(_)
                                | Operand::Move(_)
                                | Operand::Const(_)
                                | Operand::Pooled(_) => FieldFlow::Top,
                            };
                            ret_fields.join_with(&ret_f);
                        }
                        Terminator::Call {
                            callee, args, dest, ..
                        } => {
                            let mut call_p = 0u64;
                            let mut call_c = 0u64;
                            let mut call_fields = FieldFlow::Top;
                            match callee {
                                Callee::Direct(g) => {
                                    let gsum = summaries.get(g.index());
                                    let gmask = gsum.map_or(u64::MAX, |s| s.param_mask);
                                    for a in &accesses {
                                        if let OperandRole::Arg(idx) = a.role
                                            && (idx >= 64 || (gmask & (1u64 << idx)) != 0)
                                        {
                                            match a.place.root {
                                                PlaceRoot::Local(l) if l.index() < deps.len() => {
                                                    call_p |= deps[l.index()];
                                                    call_c |= cap_deps[l.index()];
                                                }
                                                PlaceRoot::Capture(ci) => {
                                                    call_c |=
                                                        if ci < 64 { 1u64 << ci } else { u64::MAX };
                                                }
                                                PlaceRoot::Local(_) => {}
                                            }
                                        }
                                    }
                                    if let Some(gs) = gsum
                                        && !gs.ret_field_param_masks.is_empty()
                                    {
                                        let mut out_fields =
                                            Vec::with_capacity(gs.ret_field_param_masks.len());
                                        for &fmask in &gs.ret_field_param_masks {
                                            let mut fm = 0u64;
                                            for (ai, arg) in args.iter().enumerate() {
                                                if ai >= 64 || (fmask & (1u64 << ai)) != 0 {
                                                    fm |= op_place_deps(arg, &deps);
                                                }
                                            }
                                            out_fields.push(fm);
                                        }
                                        call_fields = FieldFlow::Known(out_fields);
                                    }
                                }
                                Callee::Closure { closure, .. } => {
                                    let cx = body.cx(&module.tys);
                                    let closure_def =
                                        zil_ir::body::type_place(closure, &cx).ok().and_then(|t| {
                                            let ty = t.ty();
                                            if let zil_ir::body::TyKind::Closure { def, .. } =
                                                module.tys.kind(ty)
                                            {
                                                Some(*def)
                                            } else if let zil_ir::body::TyKind::Ref {
                                                pointee: inner,
                                                ..
                                            } = module.tys.kind(ty)
                                            {
                                                if let zil_ir::body::TyKind::Closure {
                                                    def, ..
                                                } = module.tys.kind(*inner)
                                                {
                                                    Some(*def)
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        });
                                    let csum = closure_def.and_then(|def| {
                                        module
                                            .functions
                                            .iter()
                                            .position(|f| f.body.closure == Some(def))
                                            .and_then(|idx| summaries.get(idx))
                                    });
                                    let pmask = csum.map_or(u64::MAX, |s| s.param_mask);
                                    let cmask = csum.map_or(u64::MAX, |s| s.capture_mask);
                                    // Receiver captures
                                    let mut used_fields = false;
                                    if closure.projections.is_empty()
                                        && let PlaceRoot::Local(rl) = closure.root
                                        && let Some(FieldFlow::Known(rf)) =
                                            local_fields.get(rl.index())
                                        && rf.len() <= 64
                                    {
                                        let max_bit = if rf.len() == 64 {
                                            u64::MAX
                                        } else {
                                            (1u64 << rf.len()) - 1
                                        };
                                        if (cmask & !max_bit) == 0 {
                                            used_fields = true;
                                            for (ci, &fm) in rf.iter().enumerate() {
                                                if (cmask & (1u64 << ci)) != 0 {
                                                    call_p |= fm;
                                                }
                                            }
                                        }
                                    }
                                    if !used_fields && cmask != 0 {
                                        match closure.root {
                                            PlaceRoot::Local(rl) if rl.index() < deps.len() => {
                                                call_p |= deps[rl.index()];
                                                call_c |= cap_deps[rl.index()];
                                            }
                                            PlaceRoot::Capture(ci) => {
                                                call_c |=
                                                    if ci < 64 { 1u64 << ci } else { u64::MAX };
                                            }
                                            PlaceRoot::Local(_) => {}
                                        }
                                    }
                                    for a in &accesses {
                                        if let OperandRole::Arg(idx) = a.role
                                            && (idx >= 64 || (pmask & (1u64 << idx)) != 0)
                                        {
                                            match a.place.root {
                                                PlaceRoot::Local(l) if l.index() < deps.len() => {
                                                    call_p |= deps[l.index()];
                                                    call_c |= cap_deps[l.index()];
                                                }
                                                PlaceRoot::Capture(ci) => {
                                                    call_c |=
                                                        if ci < 64 { 1u64 << ci } else { u64::MAX };
                                                }
                                                PlaceRoot::Local(_) => {}
                                            }
                                        }
                                    }
                                }
                                Callee::Foreign(_)
                                | Callee::Indirect(_)
                                | Callee::DynSlot { .. }
                                | Callee::Intrinsic(_) => {
                                    for a in &accesses {
                                        if a.access != PlaceAccess::Init {
                                            match a.place.root {
                                                PlaceRoot::Local(l) if l.index() < deps.len() => {
                                                    call_p |= deps[l.index()];
                                                    call_c |= cap_deps[l.index()];
                                                }
                                                PlaceRoot::Capture(ci) => {
                                                    call_c |=
                                                        if ci < 64 { 1u64 << ci } else { u64::MAX };
                                                }
                                                PlaceRoot::Local(_) => {}
                                            }
                                        }
                                    }
                                }
                            }
                            // Propagate transitive Vec/Pool/ScopeArena structural mutations.
                            let mark_op = |op: &Operand, mp: &mut u64, mc: &mut u64| {
                                *mp |= op_place_deps(op, &deps);
                                *mc |= op_place_cap_deps(op, &cap_deps);
                            };
                            let mark_closure_caps =
                                |closure: &zil_ir::body::Place, mp: &mut u64, mc: &mut u64| {
                                    let cx = body.cx(&module.tys);
                                    let closure_def =
                                        zil_ir::body::type_place(closure, &cx).ok().and_then(|t| {
                                            let ty = t.ty();
                                            if let zil_ir::body::TyKind::Closure { def, .. } =
                                                module.tys.kind(ty)
                                            {
                                                Some(*def)
                                            } else if let zil_ir::body::TyKind::Ref {
                                                pointee: inner,
                                                ..
                                            } = module.tys.kind(ty)
                                            {
                                                if let zil_ir::body::TyKind::Closure {
                                                    def, ..
                                                } = module.tys.kind(*inner)
                                                {
                                                    Some(*def)
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        });
                                    let csum = closure_def.and_then(|def| {
                                        module
                                            .functions
                                            .iter()
                                            .position(|f| f.body.closure == Some(def))
                                            .and_then(|idx| summaries.get(idx))
                                    });
                                    let cmut = csum.map_or(u64::MAX, |s| s.mutating_captures);
                                    if cmut == 0 {
                                        return csum.map_or(u64::MAX, |s| s.mutating_params);
                                    }
                                    let mut used = false;
                                    if closure.projections.is_empty()
                                        && let PlaceRoot::Local(rl) = closure.root
                                        && let (
                                            Some(FieldFlow::Known(rfp)),
                                            Some(FieldFlow::Known(rfc)),
                                        ) = (
                                            local_fields.get(rl.index()),
                                            local_cap_fields.get(rl.index()),
                                        )
                                        && rfp.len() == rfc.len()
                                        && rfp.len() <= 64
                                    {
                                        let max_bit = if rfp.len() == 64 {
                                            u64::MAX
                                        } else {
                                            (1u64 << rfp.len()) - 1
                                        };
                                        if (cmut & !max_bit) == 0 {
                                            used = true;
                                            for (ci, (&fp, &fc)) in
                                                rfp.iter().zip(rfc.iter()).enumerate()
                                            {
                                                if (cmut & (1u64 << ci)) != 0 {
                                                    *mp |= fp;
                                                    *mc |= fc;
                                                }
                                            }
                                        }
                                    }
                                    if !used {
                                        match closure.root {
                                            PlaceRoot::Local(rl) if rl.index() < deps.len() => {
                                                *mp |= deps[rl.index()];
                                                *mc |= cap_deps[rl.index()];
                                            }
                                            PlaceRoot::Capture(ci) => {
                                                *mc |= if ci < 64 { 1u64 << ci } else { u64::MAX };
                                            }
                                            PlaceRoot::Local(_) => {}
                                        }
                                    }
                                    csum.map_or(u64::MAX, |s| s.mutating_params)
                                };
                            match callee {
                                Callee::Intrinsic(op) if is_structural_mutation(*op) => {
                                    if let Some(a0) = args.first() {
                                        mark_op(a0, &mut mut_param, &mut mut_cap);
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::GoSpawn) => {
                                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(1) {
                                        let _ = mark_closure_caps(p, &mut mut_param, &mut mut_cap);
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::TaskReserveStart) => {
                                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(2) {
                                        let _ = mark_closure_caps(p, &mut mut_param, &mut mut_cap);
                                    }
                                }
                                Callee::Intrinsic(
                                    IntrinsicOp::SelectRace | IntrinsicOp::TryJoin,
                                ) => {
                                    for a in args {
                                        if let Operand::Copy(p) | Operand::Move(p) = a {
                                            let _ =
                                                mark_closure_caps(p, &mut mut_param, &mut mut_cap);
                                        }
                                    }
                                }
                                Callee::Direct(g) => {
                                    let gmut = summaries
                                        .get(g.index())
                                        .map_or(u64::MAX, |s| s.mutating_params);
                                    for (ai, arg) in args.iter().enumerate() {
                                        if ai >= 64 || (gmut & (1u64 << ai)) != 0 {
                                            mark_op(arg, &mut mut_param, &mut mut_cap);
                                        }
                                    }
                                }
                                Callee::Closure { closure, .. } => {
                                    let pmut =
                                        mark_closure_caps(closure, &mut mut_param, &mut mut_cap);
                                    for (ai, arg) in args.iter().enumerate() {
                                        if ai >= 64 || (pmut & (1u64 << ai)) != 0 {
                                            mark_op(arg, &mut mut_param, &mut mut_cap);
                                        }
                                    }
                                }
                                Callee::Indirect(_)
                                | Callee::DynSlot { .. }
                                | Callee::Foreign(_) => {
                                    let cx = body.cx(&module.tys);
                                    for arg in args {
                                        if let Operand::Copy(p) | Operand::Move(p) = arg
                                            && zil_ir::body::type_place(p, &cx).map_or(true, |t| {
                                                ty_holds_mut_container_ref(&module.tys, t.ty())
                                            })
                                        {
                                            mark_op(arg, &mut mut_param, &mut mut_cap);
                                        }
                                    }
                                }
                                Callee::Intrinsic(_) => {}
                            }
                            // Propagate transitive address stores through writable parameters/captures.
                            if place_holds_addr(dest)
                                && (dest.first_deref().is_some()
                                    || matches!(dest.root, PlaceRoot::Capture(_)))
                            {
                                match dest.root {
                                    PlaceRoot::Local(l) if l.index() < deps.len() => {
                                        addr_store_param |= deps[l.index()];
                                        addr_store_cap |= cap_deps[l.index()];
                                    }
                                    PlaceRoot::Capture(ci) => {
                                        addr_store_cap |=
                                            if ci < 64 { 1u64 << ci } else { u64::MAX };
                                    }
                                    PlaceRoot::Local(_) => {}
                                }
                            }
                            let mark_closure_addr_store = |closure: &zil_ir::body::Place,
                                                           addr_store_param: &mut u64,
                                                           addr_store_cap: &mut u64|
                             -> u64 {
                                let cx = body.cx(&module.tys);
                                let closure_def =
                                    zil_ir::body::type_place(closure, &cx).ok().and_then(|t| {
                                        let ty = t.ty();
                                        if let zil_ir::body::TyKind::Closure { def, .. } =
                                            module.tys.kind(ty)
                                        {
                                            Some(*def)
                                        } else if let zil_ir::body::TyKind::Ref {
                                            pointee: inner,
                                            ..
                                        } = module.tys.kind(ty)
                                        {
                                            if let zil_ir::body::TyKind::Closure { def, .. } =
                                                module.tys.kind(*inner)
                                            {
                                                Some(*def)
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    });
                                let csum = closure_def.and_then(|def| {
                                    module
                                        .functions
                                        .iter()
                                        .position(|f| f.body.closure == Some(def))
                                        .and_then(|idx| summaries.get(idx))
                                });
                                let cas = csum.map_or(u64::MAX, |s| s.addr_store_captures);
                                if cas != 0 {
                                    match closure.root {
                                        PlaceRoot::Local(rl) if rl.index() < deps.len() => {
                                            *addr_store_param |= deps[rl.index()];
                                            *addr_store_cap |= cap_deps[rl.index()];
                                        }
                                        PlaceRoot::Capture(ci) => {
                                            *addr_store_cap |=
                                                if ci < 64 { 1u64 << ci } else { u64::MAX };
                                        }
                                        PlaceRoot::Local(_) => {}
                                    }
                                }
                                csum.map_or(u64::MAX, |s| s.addr_store_params)
                            };
                            match callee {
                                Callee::Direct(g) => {
                                    let gas = summaries
                                        .get(g.index())
                                        .map_or(u64::MAX, |s| s.addr_store_params);
                                    for (ai, arg) in args.iter().enumerate() {
                                        if ai >= 64 || (gas & (1u64 << ai)) != 0 {
                                            mark_op(
                                                arg,
                                                &mut addr_store_param,
                                                &mut addr_store_cap,
                                            );
                                        }
                                    }
                                }
                                Callee::Closure { closure, .. } => {
                                    let pas = mark_closure_addr_store(
                                        closure,
                                        &mut addr_store_param,
                                        &mut addr_store_cap,
                                    );
                                    for (ai, arg) in args.iter().enumerate() {
                                        if ai >= 64 || (pas & (1u64 << ai)) != 0 {
                                            mark_op(
                                                arg,
                                                &mut addr_store_param,
                                                &mut addr_store_cap,
                                            );
                                        }
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::GoSpawn) => {
                                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(1) {
                                        let _ = mark_closure_addr_store(
                                            p,
                                            &mut addr_store_param,
                                            &mut addr_store_cap,
                                        );
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::TaskReserveStart) => {
                                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(2) {
                                        let _ = mark_closure_addr_store(
                                            p,
                                            &mut addr_store_param,
                                            &mut addr_store_cap,
                                        );
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::AsyncBlocking) => {
                                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                                    {
                                        let _ = mark_closure_addr_store(
                                            p,
                                            &mut addr_store_param,
                                            &mut addr_store_cap,
                                        );
                                    }
                                }
                                Callee::Intrinsic(
                                    IntrinsicOp::SelectRace | IntrinsicOp::TryJoin,
                                ) => {
                                    for a in args {
                                        if let Operand::Copy(p) | Operand::Move(p) = a {
                                            let _ = mark_closure_addr_store(
                                                p,
                                                &mut addr_store_param,
                                                &mut addr_store_cap,
                                            );
                                        }
                                    }
                                }
                                Callee::Intrinsic(
                                    IntrinsicOp::VecPush
                                    | IntrinsicOp::VecTryPush
                                    | IntrinsicOp::PoolPut
                                    | IntrinsicOp::CellSet
                                    | IntrinsicOp::CellReplace
                                    | IntrinsicOp::ScopePlace { .. }
                                    | IntrinsicOp::ScopeTryPlace { .. },
                                ) => {
                                    let elem_holds_addr = match args.get(1) {
                                        Some(Operand::Copy(p) | Operand::Move(p)) => {
                                            place_holds_addr(p)
                                        }
                                        Some(Operand::Const(_) | Operand::Pooled(_)) | None => {
                                            false
                                        }
                                    };
                                    if elem_holds_addr && let Some(a0) = args.first() {
                                        mark_op(a0, &mut addr_store_param, &mut addr_store_cap);
                                    }
                                }
                                Callee::Intrinsic(IntrinsicOp::ScopedCallback)
                                | Callee::Indirect(_)
                                | Callee::DynSlot { .. }
                                | Callee::Foreign(_) => {
                                    for arg in args {
                                        mark_op(arg, &mut addr_store_param, &mut addr_store_cap);
                                    }
                                }
                                Callee::Intrinsic(_) => {}
                            }
                            if dest
                                .projections
                                .iter()
                                .any(|p| matches!(p, Projection::Deref))
                                && (call_p != 0 || call_c != 0)
                            {
                                ret_param |= all_params_mask;
                                ret_cap = u64::MAX;
                                ret_fields = FieldFlow::Top;
                            } else if let PlaceRoot::Local(l) = dest.root
                                && l.index() < deps.len()
                            {
                                let np = deps[l.index()] | call_p;
                                let nc = cap_deps[l.index()] | call_c;
                                if np != deps[l.index()] || nc != cap_deps[l.index()] {
                                    deps[l.index()] = np;
                                    cap_deps[l.index()] = nc;
                                    local_changed = true;
                                }
                                let dest_flow = if dest.projections.is_empty() {
                                    call_fields
                                } else {
                                    FieldFlow::Top
                                };
                                if local_fields[l.index()].join_with(&dest_flow) {
                                    local_changed = true;
                                }
                                if local_cap_fields[l.index()].join_with(&FieldFlow::Top) {
                                    local_changed = true;
                                }
                            }
                        }
                        Terminator::Goto { .. }
                        | Terminator::Switch { .. }
                        | Terminator::Assert { .. }
                        | Terminator::Unreachable
                        | Terminator::Trap(_) => {}
                    }
                }
            }
            if body.closure.is_some() && body.captures.len() <= 64 {
                use zil_ir::body::{OpaqueTy, TyKind};
                let key_mask = body
                    .captures
                    .iter()
                    .enumerate()
                    .fold(0u64, |mask, (i, &ty)| {
                        let inner = match module.tys.get(ty) {
                            Some(TyKind::Ref { pointee, .. }) => *pointee,
                            _ => ty,
                        };
                        if ty_has_pool_key(&module.tys, inner) {
                            mask | (1 << i)
                        } else {
                            mask
                        }
                    });
                if key_mask != 0 {
                    let pairs = &mut summaries[fi].pool_capture_pairs;
                    pairs.clear();
                    for b in &body.blocks {
                        match &b.terminator {
                            Terminator::Call {
                                callee:
                                    Callee::Intrinsic(
                                        IntrinsicOp::PoolGet { .. } | IntrinsicOp::PoolRemove,
                                    ),
                                args,
                                ..
                            } => {
                                if let [pool, key] = args.as_slice() {
                                    let p = op_place_cap_deps(pool, &cap_deps);
                                    let k = op_place_cap_deps(key, &cap_deps);
                                    if p.is_power_of_two()
                                        && k.is_power_of_two()
                                        && p != k
                                        && k & key_mask != 0
                                    {
                                        pairs.push((p.trailing_zeros(), k.trailing_zeros()));
                                    }
                                }
                            }
                            Terminator::Call {
                                callee: Callee::Direct(callee_id),
                                args,
                                ..
                            } => {
                                if let Some(callee_fn) = module.functions.get(callee_id.index())
                                    && callee_fn.sig.region_params > 0
                                {
                                    for r in 0..callee_fn.sig.region_params {
                                        let mut pool_caps = Vec::new();
                                        let mut key_caps = Vec::new();
                                        for (idx, &pty) in callee_fn.sig.params.iter().enumerate() {
                                            let Some(arg) = args.get(idx) else {
                                                continue;
                                            };
                                            if let Some(TyKind::Ref {
                                                region: zil_ir::body::Region::Param(pr),
                                                pointee,
                                                ..
                                            }) = module.tys.get(pty)
                                                && *pr == r
                                                && matches!(
                                                    module.tys.get(*pointee),
                                                    Some(TyKind::Opaque(OpaqueTy::Pool { .. }))
                                                )
                                            {
                                                let p = op_place_cap_deps(arg, &cap_deps);
                                                if p.is_power_of_two() {
                                                    pool_caps.push(p);
                                                }
                                            }
                                            if collect_pool_key_leaves(&module.tys, pty)
                                                .into_iter()
                                                .any(|(_, leaf_ty)| {
                                                    matches!(
                                                        module.tys.get(leaf_ty),
                                                        Some(TyKind::Opaque(OpaqueTy::PoolKey {
                                                            region: zil_ir::body::Region::Param(kr),
                                                        })) if *kr == r
                                                    )
                                                })
                                            {
                                                let k = op_place_cap_deps(arg, &cap_deps);
                                                if k.is_power_of_two() && k & key_mask != 0 {
                                                    key_caps.push(k);
                                                }
                                            }
                                        }
                                        for &p in &pool_caps {
                                            for &k in &key_caps {
                                                if p != k {
                                                    pairs.push((
                                                        p.trailing_zeros(),
                                                        k.trailing_zeros(),
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Terminator::Call { .. }
                            | Terminator::Goto { .. }
                            | Terminator::Switch { .. }
                            | Terminator::Return { .. }
                            | Terminator::Assert { .. }
                            | Terminator::Unreachable
                            | Terminator::Trap(_) => {}
                        }
                    }
                    pairs.sort_unstable();
                    pairs.dedup();
                }
            }
            let next_pool_replace_params =
                compute_pool_replace_params(module, body, &deps, &summaries);
            let next_pool_ret_origins = if ty_has_pool_key(&module.tys, body.result) {
                compute_pool_ret_origins(module, body, &summaries)
            } else {
                Vec::new()
            };
            let next_field_masks = match &ret_fields {
                FieldFlow::Known(v) => v.clone(),
                FieldFlow::Unset | FieldFlow::Top => Vec::new(),
            };
            if ret_param != summaries[fi].param_mask
                || ret_cap != summaries[fi].capture_mask
                || mut_param != summaries[fi].mutating_params
                || mut_cap != summaries[fi].mutating_captures
                || addr_store_param != summaries[fi].addr_store_params
                || addr_store_cap != summaries[fi].addr_store_captures
                || next_field_masks != summaries[fi].ret_field_param_masks
                || next_pool_replace_params != summaries[fi].pool_replace_params
                || next_pool_ret_origins != summaries[fi].pool_ret_origins
                || ret_fields != field_flows[fi]
            {
                summaries[fi].param_mask = ret_param;
                summaries[fi].capture_mask = ret_cap;
                summaries[fi].mutating_params = mut_param;
                summaries[fi].mutating_captures = mut_cap;
                summaries[fi].addr_store_params = addr_store_param;
                summaries[fi].addr_store_captures = addr_store_cap;
                summaries[fi].ret_field_param_masks = next_field_masks;
                summaries[fi].pool_replace_params = next_pool_replace_params;
                summaries[fi].pool_ret_origins = next_pool_ret_origins;
                field_flows[fi] = ret_fields;
                changed = true;
                for &dep in &dependents[fi] {
                    next_dirty[dep] = true;
                }
                if func.body.closure.is_some() {
                    for &cc in &closure_callers {
                        next_dirty[cc] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut dirty, &mut next_dirty);
    }
    compute_receiver_field_summaries(module, &dependents, &mut summaries);
    summaries
}

pub(crate) fn collect_pool_key_leaves(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
) -> Vec<(Vec<zil_ir::body::PoolLeafStep>, zil_ir::body::TyId)> {
    use zil_ir::body::{OpaqueTy, PoolLeafStep, TyId, TyKind};
    fn walk(
        tys: &zil_ir::body::TyTable,
        ty: TyId,
        prefix: &mut Vec<PoolLeafStep>,
        seen: &mut Vec<TyId>,
        out: &mut Vec<(Vec<PoolLeafStep>, TyId)>,
    ) {
        if prefix.len() >= 8 || seen.contains(&ty) {
            return;
        }
        match tys.get(ty) {
            Some(TyKind::Opaque(OpaqueTy::PoolKey { .. })) => {
                out.push((prefix.clone(), ty));
            }
            Some(TyKind::Tuple(elems)) => {
                seen.push(ty);
                for (i, &elem) in elems.iter().enumerate() {
                    prefix.push(PoolLeafStep::TupleField(i as u32));
                    walk(tys, elem, prefix, seen, out);
                    prefix.pop();
                }
                seen.pop();
            }
            Some(TyKind::ErrorUnion { ok, err }) => {
                seen.push(ty);
                prefix.push(PoolLeafStep::ErrorArm(true));
                walk(tys, *ok, prefix, seen, out);
                prefix.pop();
                prefix.push(PoolLeafStep::ErrorArm(false));
                walk(tys, *err, prefix, seen, out);
                prefix.pop();
                seen.pop();
            }
            Some(TyKind::Adt { adt, args }) => {
                let Some(def) = tys.get_adt(*adt) else {
                    return;
                };
                seen.push(ty);
                for (vi, v) in def.variants.iter().enumerate() {
                    for (fi, f) in v.fields.iter().enumerate() {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        prefix.push(PoolLeafStep::AdtField(vi as u32, fi as u32));
                        walk(tys, fty, prefix, seen, out);
                        prefix.pop();
                    }
                }
                seen.pop();
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(tys, ty, &mut Vec::new(), &mut Vec::new(), &mut out);
    out
}

/// Returns `true` iff `ty` is a non-parameterized (`Static` or `Var`) `ScopePtr`,
/// or a chain of `Ref`s pointing to one.
pub(crate) fn ty_is_non_param_scope_ptr_or_ref(
    tys: &zil_ir::body::TyTable,
    mut ty: zil_ir::body::TyId,
) -> bool {
    use zil_ir::body::{Region, TyKind};
    for _ in 0..8 {
        match tys.get(ty) {
            Some(TyKind::ScopePtr {
                region: Region::Static | Region::Var(_),
                ..
            }) => return true,
            Some(TyKind::Ref { pointee, .. }) => ty = *pointee,
            _ => return false,
        }
    }
    false
}

/// Collects every non-parameterized (`Static` or `Var`) `ScopePtr` (or `Ref` to one)
/// nested inside structs, enums, tuples, or error unions (excluding scope-owning
/// `struct @S` ADTs whose internal `@` fields belong to their owning struct scope).
pub(crate) fn collect_non_param_scope_ptr_leaves(
    tys: &zil_ir::body::TyTable,
    ty: zil_ir::body::TyId,
) -> Vec<(Vec<zil_ir::body::PoolLeafStep>, zil_ir::body::TyId)> {
    use zil_ir::body::{PoolLeafStep, TyId, TyKind};
    fn walk(
        tys: &zil_ir::body::TyTable,
        ty: TyId,
        prefix: &mut Vec<PoolLeafStep>,
        seen: &mut Vec<TyId>,
        out: &mut Vec<(Vec<PoolLeafStep>, TyId)>,
    ) {
        if prefix.len() >= 8 || seen.contains(&ty) {
            return;
        }
        if ty_is_non_param_scope_ptr_or_ref(tys, ty) {
            out.push((prefix.clone(), ty));
            return;
        }
        match tys.get(ty) {
            Some(TyKind::Tuple(elems)) => {
                seen.push(ty);
                for (i, &elem) in elems.iter().enumerate() {
                    prefix.push(PoolLeafStep::TupleField(i as u32));
                    walk(tys, elem, prefix, seen, out);
                    prefix.pop();
                }
                seen.pop();
            }
            Some(TyKind::ErrorUnion { ok, err }) => {
                seen.push(ty);
                prefix.push(PoolLeafStep::ErrorArm(true));
                walk(tys, *ok, prefix, seen, out);
                prefix.pop();
                prefix.push(PoolLeafStep::ErrorArm(false));
                walk(tys, *err, prefix, seen, out);
                prefix.pop();
                seen.pop();
            }
            Some(TyKind::Adt { adt, args }) => {
                let Some(def) = tys.get_adt(*adt) else {
                    return;
                };
                if def.scope_addr.is_some() {
                    return;
                }
                seen.push(ty);
                for (vi, v) in def.variants.iter().enumerate() {
                    for (fi, f) in v.fields.iter().enumerate() {
                        if f.self_pool_field.is_some() {
                            continue;
                        }
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        prefix.push(PoolLeafStep::AdtField(vi as u32, fi as u32));
                        walk(tys, fty, prefix, seen, out);
                        prefix.pop();
                    }
                }
                seen.pop();
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(tys, ty, &mut Vec::new(), &mut Vec::new(), &mut out);
    out
}

pub(crate) fn ty_has_pool_key(tys: &zil_ir::body::TyTable, ty: zil_ir::body::TyId) -> bool {
    !collect_pool_key_leaves(tys, ty).is_empty()
}

pub(crate) fn ty_only_pool_key_addrs(tys: &zil_ir::body::TyTable, ty: zil_ir::body::TyId) -> bool {
    use zil_ir::body::{OpaqueTy, TyId, TyKind};
    fn walk(tys: &zil_ir::body::TyTable, ty: TyId, seen: &mut Vec<TyId>) -> bool {
        if !tys.holds_address(ty) {
            return true;
        }
        if seen.contains(&ty) {
            return false;
        }
        match tys.get(ty) {
            Some(TyKind::Opaque(OpaqueTy::PoolKey { .. })) => true,
            Some(TyKind::Tuple(elems)) => {
                seen.push(ty);
                let ok = elems.iter().all(|&e| walk(tys, e, seen));
                seen.pop();
                ok
            }
            Some(TyKind::ErrorUnion { ok, err }) => {
                seen.push(ty);
                let res = walk(tys, *ok, seen) && walk(tys, *err, seen);
                seen.pop();
                res
            }
            Some(TyKind::Adt { adt, args }) => {
                let Some(def) = tys.get_adt(*adt) else {
                    return false;
                };
                seen.push(ty);
                let mut ok = true;
                for v in &def.variants {
                    for f in &v.fields {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        if !walk(tys, fty, seen) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                seen.pop();
                ok
            }
            _ => false,
        }
    }
    walk(tys, ty, &mut Vec::new())
}

pub(crate) fn place_with_leaf_steps(
    tys: &zil_ir::body::TyTable,
    base: &zil_ir::body::Place,
    base_ty: zil_ir::body::TyId,
    steps: &[zil_ir::body::PoolLeafStep],
) -> Option<zil_ir::body::Place> {
    use zil_ir::body::{FieldIdx, FieldRef, PoolLeafStep, Projection, TyKind, VariantIdx};
    let mut place = base.clone();
    let mut cur_ty = base_ty;
    for &step in steps {
        match (step, tys.get(cur_ty)) {
            (PoolLeafStep::AdtField(vi, fi), Some(TyKind::Adt { adt, args })) => {
                let def = tys.get_adt(*adt)?;
                let v = def.variants.get(vi as usize)?;
                let f = v.fields.get(fi as usize)?;
                let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                place.projections.push(Projection::Field(FieldRef {
                    adt: *adt,
                    variant: VariantIdx(vi),
                    field: FieldIdx(fi),
                    args: *args,
                }));
                cur_ty = fty;
            }
            (PoolLeafStep::TupleField(ti), Some(TyKind::Tuple(elems))) => {
                let &fty = elems.get(ti as usize)?;
                place.projections.push(Projection::TupleField(ti));
                cur_ty = fty;
            }
            (PoolLeafStep::ErrorArm(ok), Some(TyKind::ErrorUnion { ok: ok_ty, err })) => {
                place.projections.push(Projection::ErrorArm(ok));
                cur_ty = if ok { *ok_ty } else { *err };
            }
            _ => return None,
        }
    }
    Some(place)
}

fn ty_contains_pool(tys: &zil_ir::body::TyTable, ty: zil_ir::body::TyId) -> bool {
    fn go(
        tys: &zil_ir::body::TyTable,
        ty: zil_ir::body::TyId,
        seen: &mut Vec<zil_ir::body::TyId>,
    ) -> bool {
        if seen.contains(&ty) {
            return false;
        }
        seen.push(ty);
        let res = if let Some(kind) = tys.get(ty) {
            if matches!(
                kind,
                zil_ir::body::TyKind::Opaque(zil_ir::body::OpaqueTy::Pool { .. })
            ) {
                true
            } else if let zil_ir::body::TyKind::Tuple(elems) = kind {
                elems.iter().any(|&e| go(tys, e, seen))
            } else if let zil_ir::body::TyKind::Array { element, .. } = kind {
                go(tys, *element, seen)
            } else if let zil_ir::body::TyKind::ErrorUnion { ok, err } = kind {
                go(tys, *ok, seen) || go(tys, *err, seen)
            } else if let zil_ir::body::TyKind::Adt { adt, args } = kind {
                tys.get_adt(*adt).is_some_and(|def| {
                    def.variants.iter().any(|v| {
                        v.fields.iter().any(|f| {
                            let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            go(tys, fty, seen)
                        })
                    })
                })
            } else {
                false
            }
        } else {
            false
        };
        seen.pop();
        res
    }
    go(tys, ty, &mut Vec::new())
}

fn compute_pool_replace_params(
    module: &zil_ir::body::Module,
    body: &zil_ir::body::Body,
    deps: &[u64],
    summaries: &[zil_ir::body::ReturnSummary],
) -> u64 {
    use zil_ir::body::{
        Callee, InstructionKind, Mutability, Operand, PlaceRoot, Projection, Terminator, TyKind,
    };
    let mut mut_pool_param_mask = 0u64;
    for p in body.params() {
        if p.index() < 64
            && let Some(decl) = body.locals.get(p.index())
            && let Some(TyKind::Ref {
                mutability: Mutability::Exclusive,
                pointee,
                ..
            }) = module.tys.get(decl.ty)
            && ty_contains_pool(&module.tys, *pointee)
        {
            mut_pool_param_mask |= 1u64 << p.index();
        }
    }
    if mut_pool_param_mask == 0 {
        return 0;
    }
    let cx = body.cx(&module.tys);
    let place_replaces_pool = |place: &zil_ir::body::Place| -> bool {
        place.projections.contains(&Projection::Deref)
            && zil_ir::body::type_place(place, &cx)
                .ok()
                .is_some_and(|pt| ty_contains_pool(&module.tys, pt.ty()))
    };
    let place_root_deps = |place: &zil_ir::body::Place| -> u64 {
        match place.root {
            PlaceRoot::Local(l) if l.index() < deps.len() => deps[l.index()] & mut_pool_param_mask,
            PlaceRoot::Local(_) | PlaceRoot::Capture(_) => 0,
        }
    };
    let mut replaced = 0u64;
    for block in &body.blocks {
        for inst in &block.instructions {
            if let InstructionKind::Replace { place, .. } = &inst.kind {
                if place_replaces_pool(place) {
                    replaced |= place_root_deps(place);
                }
            } else if let InstructionKind::Swap { left, right } = &inst.kind {
                if place_replaces_pool(left) {
                    replaced |= place_root_deps(left);
                }
                if place_replaces_pool(right) {
                    replaced |= place_root_deps(right);
                }
            }
        }
        if let Terminator::Call {
            callee: Callee::Direct(g),
            args,
            ..
        } = &block.terminator
            && let Some(gs) = summaries.get(g.index())
            && gs.pool_replace_params != 0
        {
            for (ai, arg) in args.iter().enumerate() {
                if ai < 64
                    && (gs.pool_replace_params & (1u64 << ai)) != 0
                    && let Operand::Copy(p) | Operand::Move(p) = arg
                {
                    replaced |= place_root_deps(p);
                }
            }
        }
    }
    replaced & mut_pool_param_mask
}

fn compute_pool_ret_origins(
    module: &zil_ir::body::Module,
    body: &zil_ir::body::Body,
    summaries: &[zil_ir::body::ReturnSummary],
) -> Vec<(Vec<zil_ir::body::PoolLeafStep>, u32)> {
    use std::collections::BTreeMap;
    use zil_ir::body::{
        AggregateKind, Callee, FieldIdx, FieldRef, InstructionKind, IntrinsicOp, OpaqueTy, Operand,
        Place, PoolLeafStep, Projection, Rvalue, Terminator, TyKind, type_place,
    };
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Origin {
        Single(u32),
        Conflict,
    }
    impl Origin {
        fn join(self, other: Self) -> Self {
            if self == other {
                self
            } else {
                Origin::Conflict
            }
        }
    }

    let is_closure = body.closure.is_some();
    let cx = body.cx(&module.tys);
    let mut facts: BTreeMap<Place, Origin> = BTreeMap::new();
    let record = |map: &mut BTreeMap<Place, Origin>, place: Place, orig: Origin| -> bool {
        match map.get(&place).copied() {
            None => {
                map.insert(place, orig);
                true
            }
            Some(prev) => {
                let next = prev.join(orig);
                if next != prev {
                    map.insert(place, next);
                    true
                } else {
                    false
                }
            }
        }
    };

    if is_closure {
        for (ci, &cap_ty) in body.captures.iter().enumerate() {
            let is_pool_or_key = matches!(
                module.tys.get(cap_ty),
                Some(TyKind::Opaque(
                    OpaqueTy::Pool { .. } | OpaqueTy::PoolKey { .. }
                ))
            ) || matches!(
                module.tys.get(cap_ty),
                Some(TyKind::Ref { pointee, .. })
                    if matches!(module.tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Pool { .. })))
            );
            if is_pool_or_key {
                facts.insert(Place::capture(ci as u32), Origin::Single(ci as u32));
            }
        }
    } else {
        for p in body.params() {
            if let Some(decl) = body.locals.get(p.index()) {
                let ty = decl.ty;
                let is_pool_or_key = matches!(
                    module.tys.get(ty),
                    Some(TyKind::Opaque(
                        OpaqueTy::Pool { .. } | OpaqueTy::PoolKey { .. }
                    ))
                ) || matches!(
                    module.tys.get(ty),
                    Some(TyKind::Ref { pointee, .. })
                        if matches!(module.tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Pool { .. })))
                );
                if is_pool_or_key {
                    facts.insert(Place::local(p), Origin::Single(p.0));
                }
            }
        }
    }

    let copy_subtree = |facts: &mut BTreeMap<Place, Origin>, src: &Place, dst: &Place| -> bool {
        let mut updates: Vec<(Place, Origin)> = Vec::new();
        for (k, &v) in facts.iter() {
            if src.is_prefix_of(k) {
                let mut np = dst.clone();
                np.projections
                    .extend_from_slice(&k.projections[src.projections.len()..]);
                updates.push((np, v));
            }
        }
        let mut ch = false;
        for (p, o) in updates {
            ch |= record(facts, p, o);
        }
        ch
    };

    let lookup_origin = |facts: &BTreeMap<Place, Origin>, place: &Place| -> Option<Origin> {
        if let Some(&o) = facts.get(place) {
            return Some(o);
        }
        if matches!(place.projections.as_slice(), [Projection::Deref])
            && let Some(&o) = facts.get(&Place {
                root: place.root,
                projections: Vec::new(),
            })
        {
            return Some(o);
        }
        if !place.projections.is_empty() {
            for (k, &o) in facts.iter() {
                if k.root == place.root
                    && k.projections.len() == place.projections.len()
                    && k.projections
                        .iter()
                        .zip(place.projections.iter())
                        .all(|(a, b)| match (a, b) {
                            (Projection::Field(fa), Projection::Field(fb)) => {
                                fa.adt == fb.adt && fa.variant == fb.variant && fa.field == fb.field
                            }
                            _ => a == b,
                        })
                {
                    return Some(o);
                }
            }
        }
        None
    };

    for _ in 0..16 {
        let mut changed = false;
        for block in &body.blocks {
            for inst in &block.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    match value {
                        Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) => {
                            if !copy_subtree(&mut facts, src, dest)
                                && let Some(o) = lookup_origin(&facts, src)
                            {
                                changed |= record(&mut facts, dest.clone(), o);
                            }
                        }
                        Rvalue::Ref { place, .. } | Rvalue::Reserve { place, .. } => {
                            if let Some(o) = lookup_origin(&facts, place) {
                                changed |= record(&mut facts, dest.clone(), o);
                            }
                        }
                        Rvalue::Aggregate { kind, operands } => match kind {
                            AggregateKind::Adt { adt, variant, args } => {
                                let field_args = type_place(dest, &cx)
                                    .ok()
                                    .and_then(|pt| match module.tys.get(pt.ty()) {
                                        Some(TyKind::Adt {
                                            adt: da,
                                            args: dargs,
                                        }) if da == adt => Some(*dargs),
                                        _ => None,
                                    })
                                    .unwrap_or(*args);
                                for (i, op) in operands.iter().enumerate() {
                                    if let Operand::Copy(src) | Operand::Move(src) = op {
                                        let mut child = dest.clone();
                                        child.projections.push(Projection::Field(FieldRef {
                                            adt: *adt,
                                            variant: *variant,
                                            field: FieldIdx(i as u32),
                                            args: field_args,
                                        }));
                                        changed |= copy_subtree(&mut facts, src, &child);
                                    }
                                }
                            }
                            AggregateKind::Tuple => {
                                for (i, op) in operands.iter().enumerate() {
                                    if let Operand::Copy(src) | Operand::Move(src) = op {
                                        let mut child = dest.clone();
                                        child.projections.push(Projection::TupleField(i as u32));
                                        changed |= copy_subtree(&mut facts, src, &child);
                                    }
                                }
                            }
                            AggregateKind::Closure { def, .. } => {
                                if let Some(csum) =
                                    summaries.iter().find(|s| s.closure == Some(*def))
                                    && let Some(env) = module.tys.closure(*def)
                                {
                                    for (leaf_steps, cap_idx) in &csum.pool_ret_origins {
                                        if let Some(Operand::Copy(src) | Operand::Move(src)) =
                                            operands.get(*cap_idx as usize)
                                            && let Some(o) = lookup_origin(&facts, src)
                                            && let Some(child) = place_with_leaf_steps(
                                                &module.tys,
                                                dest,
                                                env.result,
                                                leaf_steps,
                                            )
                                        {
                                            changed |= record(&mut facts, child, o);
                                        }
                                    }
                                }
                            }
                            AggregateKind::Array { .. } => {}
                        },
                        Rvalue::ErrorUnion {
                            ok,
                            value: Operand::Copy(src) | Operand::Move(src),
                            ..
                        } => {
                            let mut child = dest.clone();
                            child.projections.push(Projection::ErrorArm(*ok));
                            changed |= copy_subtree(&mut facts, src, &child);
                        }
                        Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                        | Rvalue::ErrorUnion {
                            value: Operand::Const(_) | Operand::Pooled(_),
                            ..
                        }
                        | Rvalue::UnsizeDyn { .. }
                        | Rvalue::SliceRef { .. }
                        | Rvalue::AddrOf { .. }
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
                }
            }
            match &block.terminator {
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::PoolPut),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first() {
                        let o = lookup_origin(&facts, p).unwrap_or(Origin::Conflict);
                        changed |= record(&mut facts, dest.clone(), o);
                    }
                }
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(Operand::Copy(cl) | Operand::Move(cl)) = args.last() {
                        changed |= copy_subtree(&mut facts, cl, dest);
                    }
                }
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::TaskWait),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(Operand::Copy(task) | Operand::Move(task)) = args.first() {
                        changed |= copy_subtree(&mut facts, task, dest);
                    }
                }
                Terminator::Call {
                    callee: Callee::Direct(g),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(gs) = summaries.get(g.index())
                        && !gs.pool_ret_origins.is_empty()
                        && let Ok(dt) = type_place(dest, &cx)
                    {
                        for (leaf_steps, param_idx) in &gs.pool_ret_origins {
                            if let Some(Operand::Copy(src) | Operand::Move(src)) =
                                args.get(*param_idx as usize)
                                && let Some(o) = lookup_origin(&facts, src)
                                && let Some(child) =
                                    place_with_leaf_steps(&module.tys, dest, dt.ty(), leaf_steps)
                            {
                                changed |= record(&mut facts, child, o);
                            }
                        }
                    }
                }
                Terminator::Call { .. }
                | Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Return { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_)
                | Terminator::Assert { .. } => {}
            }
        }
        if !changed {
            break;
        }
    }

    let leaves = collect_pool_key_leaves(&module.tys, body.result);
    let mut ret_origins: BTreeMap<Vec<PoolLeafStep>, Origin> = BTreeMap::new();
    for block in &body.blocks {
        if let Terminator::Return {
            value: Operand::Copy(ret) | Operand::Move(ret),
        } = &block.terminator
        {
            let ret_ty = type_place(ret, &cx)
                .ok()
                .map(|t| t.ty())
                .unwrap_or(body.result);
            for (leaf_steps, _) in &leaves {
                if let Some(lp) = place_with_leaf_steps(&module.tys, ret, ret_ty, leaf_steps)
                    && let Some(o) = lookup_origin(&facts, &lp)
                {
                    ret_origins
                        .entry(leaf_steps.clone())
                        .and_modify(|prev| *prev = prev.join(o))
                        .or_insert(o);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (steps, orig) in ret_origins {
        if let Origin::Single(src_idx) = orig {
            out.push((steps, src_idx));
        }
    }
    out
}

fn compute_receiver_field_summaries(
    module: &zil_ir::body::Module,
    dependents: &[Vec<usize>],
    summaries: &mut [zil_ir::body::ReturnSummary],
) {
    use std::collections::{BTreeMap, HashSet};
    use zil_ir::body::{
        AdtId, AdtKind, Callee, FieldAccessSpec, FieldIdx, InstructionKind, Local, Mutability,
        Operand, OperandRole, PlaceAccess, PlaceRoot, Projection, Rvalue, Terminator, TyKind,
    };

    #[derive(Clone, PartialEq, Eq)]
    enum RecvSummary {
        Bounded(BTreeMap<u32, bool>),
        Whole,
    }

    impl RecvSummary {
        fn record(&mut self, field: FieldIdx, write: bool) {
            if let RecvSummary::Bounded(map) = self {
                let entry = map.entry(field.0).or_insert(false);
                if write {
                    *entry = true;
                }
            }
        }

        fn union_with(&mut self, other: &RecvSummary) -> bool {
            match (&mut *self, other) {
                (RecvSummary::Whole, _) => false,
                (_, RecvSummary::Whole) => {
                    *self = RecvSummary::Whole;
                    true
                }
                (RecvSummary::Bounded(dst), RecvSummary::Bounded(src)) => {
                    let mut changed = false;
                    for (&k, &w) in src {
                        let entry = dst.entry(k).or_insert_with(|| {
                            changed = true;
                            false
                        });
                        if w && !*entry {
                            *entry = true;
                            changed = true;
                        }
                    }
                    changed
                }
            }
        }
    }

    let access_writes = |acc: PlaceAccess| -> bool {
        match acc {
            PlaceAccess::Copy
            | PlaceAccess::InspectLen
            | PlaceAccess::InspectTag
            | PlaceAccess::Borrow(Mutability::Shared)
            | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Shared) => false,
            PlaceAccess::AddrOf { write } => write,
            PlaceAccess::Move
            | PlaceAccess::Drop
            | PlaceAccess::Init
            | PlaceAccess::ReplaceInstance
            | PlaceAccess::Borrow(Mutability::Exclusive)
            | PlaceAccess::CallClosure(
                zil_ir::body::ClosureCallMode::Mut | zil_ir::body::ClosureCallMode::Once,
            ) => true,
        }
    };

    let n = module.functions.len();
    let recv_adts: Vec<Option<AdtId>> = module
        .functions
        .iter()
        .map(|f| {
            let p0 = f.body.params().next()?;
            let decl = f.body.locals.get(p0.index())?;
            let TyKind::Ref { pointee, .. } = module.tys.get(decl.ty)? else {
                return None;
            };
            let TyKind::Adt { adt, .. } = module.tys.get(*pointee)? else {
                return None;
            };
            match module.tys.get_adt(*adt)?.kind {
                AdtKind::Record => Some(*adt),
                AdtKind::Enum => None,
            }
        })
        .collect();

    // Per-function single-def aliases of param 0 (e.g., temporary reborrows
    // `t = &mut *self` and copies `t = self` used for helper method dispatch).
    let mut aliases: Vec<HashSet<Local>> = vec![HashSet::new(); n];
    let mut alias_defs: Vec<HashSet<(usize, usize)>> = vec![HashSet::new(); n];
    for (fi, func) in module.functions.iter().enumerate() {
        let Some(_) = recv_adts[fi] else {
            continue;
        };
        let Some(p0) = func.body.params().next() else {
            continue;
        };
        let mut def_counts = vec![0u32; func.body.locals.len()];
        for block in &func.body.blocks {
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::Assign { dest, .. } => {
                        if let PlaceRoot::Local(l) = dest.root
                            && l.index() < def_counts.len()
                        {
                            def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                        }
                    }
                    InstructionKind::Replace { place, old, .. } => {
                        if let PlaceRoot::Local(l) = place.root
                            && l.index() < def_counts.len()
                        {
                            def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                        }
                        if old.index() < def_counts.len() {
                            def_counts[old.index()] = def_counts[old.index()].saturating_add(1);
                        }
                    }
                    InstructionKind::Swap { left, right } => {
                        for p in [left, right] {
                            if let PlaceRoot::Local(l) = p.root
                                && l.index() < def_counts.len()
                            {
                                def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
                            }
                        }
                    }
                    InstructionKind::Drop { .. }
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialEnter { .. }
                    | InstructionKind::SerialExit { .. }
                    | InstructionKind::RegisterDefer { .. } => {}
                }
            }
            if let Terminator::Call { dest, .. } = &block.terminator
                && let PlaceRoot::Local(l) = dest.root
                && l.index() < def_counts.len()
            {
                def_counts[l.index()] = def_counts[l.index()].saturating_add(1);
            }
        }
        aliases[fi].insert(p0);
        let mut grew = true;
        while grew {
            grew = false;
            for (bi, block) in func.body.blocks.iter().enumerate() {
                for (ii, inst) in block.instructions.iter().enumerate() {
                    let InstructionKind::Assign { dest, value } = &inst.kind else {
                        continue;
                    };
                    let Some(d) = dest.as_local() else {
                        continue;
                    };
                    if d.index() >= def_counts.len()
                        || def_counts[d.index()] != 1
                        || aliases[fi].contains(&d)
                    {
                        continue;
                    }
                    let is_alias = match value {
                        Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                            p.as_local().is_some_and(|src| aliases[fi].contains(&src))
                        }
                        Rvalue::Ref { place, .. } | Rvalue::Reserve { place, .. } => {
                            place.projections.len() == 1
                                && matches!(place.projections[0], Projection::Deref)
                                && matches!(place.root, PlaceRoot::Local(src) if aliases[fi].contains(&src))
                        }
                        Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                        | Rvalue::SliceRef { .. }
                        | Rvalue::AddrOf { .. }
                        | Rvalue::PtrCast { .. }
                        | Rvalue::PtrAdd { .. }
                        | Rvalue::UnsizeDyn { .. }
                        | Rvalue::Aggregate { .. }
                        | Rvalue::ErrorUnion { .. }
                        | Rvalue::Unary { .. }
                        | Rvalue::Binary { .. }
                        | Rvalue::Convert { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::FnRef(_)
                        | Rvalue::ForeignFnRef(_)
                        | Rvalue::StaticUtf(_) => false,
                    };
                    if is_alias {
                        aliases[fi].insert(d);
                        alias_defs[fi].insert((bi, ii));
                        grew = true;
                    }
                }
            }
        }
    }

    let mut states: Vec<RecvSummary> = recv_adts
        .iter()
        .map(|a| {
            if a.is_some() {
                RecvSummary::Bounded(BTreeMap::new())
            } else {
                RecvSummary::Whole
            }
        })
        .collect();
    let mut dirty = vec![true; n];
    let mut next_dirty = vec![false; n];
    let mut changed = true;
    let max_rounds = n.saturating_mul(64).max(1) + 1;
    for _ in 0..max_rounds {
        if !changed {
            break;
        }
        changed = false;
        next_dirty.fill(false);
        for (fi, func) in module.functions.iter().enumerate() {
            if !dirty[fi] {
                continue;
            }
            let Some(adt) = recv_adts[fi] else {
                continue;
            };
            let mut cur = RecvSummary::Bounded(BTreeMap::new());
            'scan: for (bi, block) in func.body.blocks.iter().enumerate() {
                for (ii, inst) in block.instructions.iter().enumerate() {
                    if alias_defs[fi].contains(&(bi, ii)) {
                        continue;
                    }
                    for acc in inst.kind.accesses() {
                        let PlaceRoot::Local(r) = acc.place.root else {
                            continue;
                        };
                        if !aliases[fi].contains(&r) {
                            continue;
                        }
                        if acc.place.projections.len() >= 2
                            && matches!(acc.place.projections[0], Projection::Deref)
                            && let Projection::Field(fref) = acc.place.projections[1]
                            && fref.adt == adt
                        {
                            cur.record(fref.field, access_writes(acc.access));
                        } else {
                            cur = RecvSummary::Whole;
                            break 'scan;
                        }
                    }
                }
                for acc in block.terminator.accesses() {
                    let PlaceRoot::Local(r) = acc.place.root else {
                        continue;
                    };
                    if !aliases[fi].contains(&r) {
                        continue;
                    }
                    if acc.place.projections.len() >= 2
                        && matches!(acc.place.projections[0], Projection::Deref)
                        && let Projection::Field(fref) = acc.place.projections[1]
                        && fref.adt == adt
                    {
                        cur.record(fref.field, access_writes(acc.access));
                    } else if acc.place.projections.is_empty()
                        && acc.role == OperandRole::Arg(0)
                        && let Terminator::Call {
                            callee: Callee::Direct(g),
                            ..
                        } = &block.terminator
                        && recv_adts.get(g.index()).copied().flatten() == Some(adt)
                    {
                        cur.union_with(&states[g.index()]);
                        if cur == RecvSummary::Whole {
                            break 'scan;
                        }
                    } else {
                        cur = RecvSummary::Whole;
                        break 'scan;
                    }
                }
                for (kind, _) in block.terminator.edges() {
                    for acc in block.terminator.edge_accesses(kind) {
                        let PlaceRoot::Local(r) = acc.place.root else {
                            continue;
                        };
                        if !aliases[fi].contains(&r) {
                            continue;
                        }
                        if acc.place.projections.len() >= 2
                            && matches!(acc.place.projections[0], Projection::Deref)
                            && let Projection::Field(fref) = acc.place.projections[1]
                            && fref.adt == adt
                        {
                            cur.record(fref.field, access_writes(acc.access));
                        } else {
                            cur = RecvSummary::Whole;
                            break 'scan;
                        }
                    }
                }
            }
            if states[fi].union_with(&cur) {
                changed = true;
                for &dep in &dependents[fi] {
                    next_dirty[dep] = true;
                }
            }
        }
        std::mem::swap(&mut dirty, &mut next_dirty);
    }
    for (fi, st) in states.into_iter().enumerate() {
        summaries[fi].receiver_fields = match st {
            RecvSummary::Bounded(map) => Some(
                map.into_iter()
                    .map(|(f, write)| FieldAccessSpec {
                        field: FieldIdx(f),
                        write,
                    })
                    .collect(),
            ),
            RecvSummary::Whole => None,
        };
    }
}

/// Independently verifies that every function declaring an explicit bounded
/// `with self{...}` receiver field contract (`ReceiverFieldsBounded`) accesses
/// only fields within its declared contract and never writes a field declared
/// read-only (`zil-check.md` M1–M3 `bad_summary`, `zil_scope.md §7.3–§7.4`).
///
/// Called by both `zil-solve` and `zil-check` using independently derived
/// `summaries`, so forged contracts in raw/wire IR are rejected fail-closed.
pub fn verify_receiver_contracts(
    module: &zil_ir::body::Module,
    summaries: &[zil_ir::body::ReturnSummary],
) -> Result<(), (zil_ir::body::FnId, Option<zil_ir::body::FieldIdx>, bool)> {
    use std::collections::HashMap;
    use zil_ir::body::{FnId, Mutability, StateContractClause, TyKind};

    for (fi, func) in module.functions.iter().enumerate() {
        if !func
            .sig
            .state_contracts
            .contains(&StateContractClause::ReceiverFieldsBounded)
        {
            continue;
        }
        let fid = FnId(fi as u32);
        let mut declared: HashMap<u32, bool> = HashMap::new();
        for clause in &func.sig.state_contracts {
            if let StateContractClause::ReceiverFieldAccess { field, write } = *clause {
                let entry = declared.entry(field.0).or_insert(false);
                if write {
                    *entry = true;
                }
            }
        }
        // Reject mutable field claims on a shared `&self` receiver.
        if let Some(&recv_ty) = func.sig.params.first()
            && matches!(
                module.tys.get(recv_ty),
                Some(TyKind::Ref {
                    mutability: Mutability::Shared,
                    ..
                })
            )
            && let Some((&bad_field, _)) = declared.iter().find(|(_, w)| **w)
        {
            return Err((fid, Some(zil_ir::body::FieldIdx(bad_field)), true));
        }
        let Some(actual) = summaries.get(fi).and_then(|s| s.receiver_fields.as_deref()) else {
            return Err((fid, None, true));
        };
        for spec in actual {
            match declared.get(&spec.field.0) {
                None => return Err((fid, Some(spec.field), spec.write)),
                Some(&decl_write) if spec.write && !decl_write => {
                    return Err((fid, Some(spec.field), true));
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// Independently verifies that every function (and every `Drop` implementation,
/// covering full transitive cleanup of its fields) declaring `with @p^` / `with @p{...}`
/// (`StateContractClause::ScopeAccess`) does not write or place into scope region `p`
/// beyond its declared contract (`zil_scope.md §7.3, §12 L530`).
pub fn verify_scope_access_contracts(
    module: &zil_ir::body::Module,
) -> Result<
    (),
    (
        zil_ir::body::FnId,
        u32,
        bool,
        bool,
        Option<zil_ir::body::OpLocation>,
    ),
> {
    use zil_ir::body::StateContractClause;

    let has_any_scope_contract = module.functions.iter().any(|f| {
        f.sig
            .state_contracts
            .iter()
            .any(|c| matches!(c, StateContractClause::ScopeAccess(_)))
    }) || module.tys.raw_parts().dyns.iter().any(|d| {
        !matches!(d.name.as_str(), "Fn^" | "Fn~" | "Fn")
            && d.slots.iter().any(|s| {
                !s.scope_contracts.is_empty()
                    || s.params
                        .iter()
                        .any(|&p| !module.tys.regions_in(p).is_empty())
                    || !module.tys.regions_in(s.result).is_empty()
            })
    });
    if !has_any_scope_contract {
        return Ok(());
    }
    verify_scope_access_contracts_impl(module)
}

#[inline(never)]
fn verify_scope_access_contracts_impl(
    module: &zil_ir::body::Module,
) -> Result<
    (),
    (
        zil_ir::body::FnId,
        u32,
        bool,
        bool,
        Option<zil_ir::body::OpLocation>,
    ),
> {
    use std::collections::{BTreeMap, BTreeSet};
    use zil_ir::body::{
        BlockId, Callee, FnId, FnRole, InstructionKind, IntrinsicOp, Mutability, OpLocation,
        Operand, PlaceAccess, PlaceRoot, PlaceTypes, Projection, Region, StateContractClause,
        Terminator, TyId, TyKind, TyTable,
    };

    let access_writes = |acc: PlaceAccess| -> bool {
        match acc {
            PlaceAccess::Copy
            | PlaceAccess::InspectLen
            | PlaceAccess::InspectTag
            | PlaceAccess::Borrow(Mutability::Shared)
            | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Shared) => false,
            PlaceAccess::AddrOf { write } => write,
            PlaceAccess::Move
            | PlaceAccess::Drop
            | PlaceAccess::Init
            | PlaceAccess::ReplaceInstance
            | PlaceAccess::Borrow(Mutability::Exclusive)
            | PlaceAccess::CallClosure(
                zil_ir::body::ClosureCallMode::Mut | zil_ir::body::ClosureCallMode::Once,
            ) => true,
        }
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum ScopeEffectKey {
        Param(u32),
        ErasedCapture,
        ErasedParam(u32),
    }

    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum ScopeAccessTarget {
        Whole,
        Field {
            adt_name: String,
            fields: Vec<String>,
        },
    }

    fn op_loc_sort_key(loc: Option<OpLocation>) -> (u8, u32, u32) {
        match loc {
            Some(l) => (0, l.block.0, l.instruction.unwrap_or(u32::MAX)),
            None => (1, u32::MAX, u32::MAX),
        }
    }

    fn merge_op_loc(slot: &mut Option<OpLocation>, candidate: Option<OpLocation>) -> bool {
        match (*slot, candidate) {
            (None, Some(c)) => {
                *slot = Some(c);
                true
            }
            (Some(cur), Some(c)) if op_loc_sort_key(Some(c)) < op_loc_sort_key(Some(cur)) => {
                *slot = Some(c);
                true
            }
            _ => false,
        }
    }

    fn access_target_allowed(target: &ScopeAccessTarget, allowed_fields: &[Vec<String>]) -> bool {
        let ScopeAccessTarget::Field { adt_name, fields } = target else {
            return false;
        };
        if fields.is_empty() || allowed_fields.is_empty() {
            return false;
        }
        // Strip monomorphization / address-mode suffixes from the canonical IR ADT name
        // (e.g. `mod_a.Node<i32>`, `mod_a.Node$1`, `mod_a.Node@u32` -> `mod_a.Node`).
        let adt_base = adt_name
            .split(['<', '$', '@'])
            .next()
            .unwrap_or(adt_name.as_str());
        for allowed in allowed_fields {
            if allowed.len() == 1 {
                if fields[0] == allowed[0] {
                    return true;
                }
            } else if allowed.len() >= 2 {
                // Canonicalized path from `lower_scope_access_contract`:
                // `allowed[0]` is the exact module-qualified ADT name (e.g. `"mod_a.Node"`).
                if allowed[0] == adt_base
                    && fields.len() >= allowed.len() - 1
                    && fields[..allowed.len() - 1]
                        .iter()
                        .zip(allowed[1..].iter())
                        .all(|(a, b)| a == b)
                {
                    return true;
                }
                // Multi-segment uncanonicalized path only matches when its full type prefix
                // equals `adt_base` (never a suffix that drops the module qualifier).
                for k in 2..allowed.len() {
                    if allowed[..k].join(".") == adt_base
                        && fields.len() >= allowed.len() - k
                        && fields[..allowed.len() - k]
                            .iter()
                            .zip(allowed[k..].iter())
                            .all(|(a, b)| a == b)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn ty_contains_erased_scope_ptr(tys: &TyTable, ty: TyId, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        match tys.get(ty) {
            Some(TyKind::ScopePtr {
                region: Region::Static | Region::Var(_),
                ..
            }) => true,
            Some(
                TyKind::ScopePtr { pointee, .. }
                | TyKind::Ref { pointee, .. }
                | TyKind::Slice(pointee)
                | TyKind::Array {
                    element: pointee, ..
                },
            ) => ty_contains_erased_scope_ptr(tys, *pointee, depth + 1),
            Some(TyKind::Tuple(elems)) => elems
                .iter()
                .any(|&e| ty_contains_erased_scope_ptr(tys, e, depth + 1)),
            Some(TyKind::ErrorUnion { ok, err }) => {
                ty_contains_erased_scope_ptr(tys, *ok, depth + 1)
                    || ty_contains_erased_scope_ptr(tys, *err, depth + 1)
            }
            Some(TyKind::Adt { adt, args }) => {
                if let Some(ga) = tys.get_args(*args)
                    && ga
                        .tys
                        .iter()
                        .any(|&t| ty_contains_erased_scope_ptr(tys, t, depth + 1))
                {
                    return true;
                }
                if let Some(def) = tys.get_adt(*adt) {
                    for v in &def.variants {
                        for f in &v.fields {
                            let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            if ty_contains_erased_scope_ptr(tys, fty, depth + 1) {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            Some(TyKind::Closure { def, args }) => {
                if let Some(cdef) = tys.closure(*def) {
                    cdef.captures.iter().any(|&c| {
                        let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                        ty_contains_erased_scope_ptr(tys, cty, depth + 1)
                    })
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn collect_region_map(
        tys: &TyTable,
        callee_ty: TyId,
        caller_ty: TyId,
        out: &mut BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>>,
        caller_erased_keys: &[ScopeEffectKey],
        depth: usize,
    ) {
        if depth > 16 {
            return;
        }
        match (tys.get(callee_ty), tys.get(caller_ty)) {
            (
                Some(TyKind::ScopePtr {
                    region: Region::Param(cr),
                    pointee: cp,
                    ..
                }),
                Some(TyKind::ScopePtr {
                    region: ar,
                    pointee: ap,
                    ..
                }),
            ) => {
                match *ar {
                    Region::Param(ai) => {
                        out.entry(ScopeEffectKey::Param(*cr))
                            .or_default()
                            .insert(ScopeEffectKey::Param(ai));
                    }
                    Region::Static | Region::Var(_) => {
                        for &ek in caller_erased_keys {
                            out.entry(ScopeEffectKey::Param(*cr))
                                .or_default()
                                .insert(ek);
                        }
                    }
                }
                collect_region_map(tys, *cp, *ap, out, caller_erased_keys, depth + 1);
            }
            (
                Some(TyKind::Ref {
                    region: cr,
                    pointee: cp,
                    ..
                }),
                Some(TyKind::Ref {
                    region: ar,
                    pointee: ap,
                    ..
                }),
            ) => {
                if let (Region::Param(ci), Region::Param(ai)) = (*cr, *ar) {
                    out.entry(ScopeEffectKey::Param(ci))
                        .or_default()
                        .insert(ScopeEffectKey::Param(ai));
                }
                collect_region_map(tys, *cp, *ap, out, caller_erased_keys, depth + 1);
            }
            (
                Some(TyKind::Adt {
                    adt: ca,
                    args: cargs,
                }),
                Some(TyKind::Adt {
                    adt: aa,
                    args: aargs,
                }),
            ) if ca == aa => {
                if let (Some(cg), Some(ag)) = (tys.get_args(*cargs), tys.get_args(*aargs)) {
                    for (cr, ar) in cg.regions.iter().zip(ag.regions.iter()) {
                        match (*cr, *ar) {
                            (Region::Param(ci), Region::Param(ai)) => {
                                out.entry(ScopeEffectKey::Param(ci))
                                    .or_default()
                                    .insert(ScopeEffectKey::Param(ai));
                            }
                            (Region::Param(ci), Region::Static | Region::Var(_)) => {
                                for &ek in caller_erased_keys {
                                    out.entry(ScopeEffectKey::Param(ci)).or_default().insert(ek);
                                }
                            }
                            _ => {}
                        }
                    }
                    for (&ct, &at) in cg.tys.iter().zip(ag.tys.iter()) {
                        collect_region_map(tys, ct, at, out, caller_erased_keys, depth + 1);
                    }
                }
            }
            (
                Some(TyKind::Dyn {
                    def: cd,
                    regions: crs,
                }),
                Some(TyKind::Dyn {
                    def: ad,
                    regions: ars,
                }),
            ) if cd == ad => {
                for (cr, ar) in crs.iter().zip(ars.iter()) {
                    if let (Region::Param(ci), Region::Param(ai)) = (*cr, *ar) {
                        out.entry(ScopeEffectKey::Param(ci))
                            .or_default()
                            .insert(ScopeEffectKey::Param(ai));
                    }
                }
            }
            (
                Some(TyKind::BoxDyn {
                    def: cd,
                    regions: crs,
                    ..
                }),
                Some(TyKind::BoxDyn {
                    def: ad,
                    regions: ars,
                    ..
                }),
            ) if cd == ad => {
                for (cr, ar) in crs.iter().zip(ars.iter()) {
                    if let (Region::Param(ci), Region::Param(ai)) = (*cr, *ar) {
                        out.entry(ScopeEffectKey::Param(ci))
                            .or_default()
                            .insert(ScopeEffectKey::Param(ai));
                    }
                }
            }
            (Some(TyKind::Tuple(cs)), Some(TyKind::Tuple(as_))) => {
                for (&ct, &at) in cs.iter().zip(as_.iter()) {
                    collect_region_map(tys, ct, at, out, caller_erased_keys, depth + 1);
                }
            }
            (
                Some(TyKind::ErrorUnion { ok: co, err: ce }),
                Some(TyKind::ErrorUnion { ok: ao, err: ae }),
            ) => {
                collect_region_map(tys, *co, *ao, out, caller_erased_keys, depth + 1);
                collect_region_map(tys, *ce, *ae, out, caller_erased_keys, depth + 1);
            }
            _ => {}
        }
    }

    type ScopeCallEdge = (
        usize,
        BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>>,
        Option<OpLocation>,
    );

    fn collect_drop_edges_for_ty(
        module: &zil_ir::body::Module,
        ty: TyId,
        edge_loc: Option<OpLocation>,
        edges: &mut Vec<ScopeCallEdge>,
        seen: &mut Vec<TyId>,
    ) {
        if seen.contains(&ty) {
            return;
        }
        seen.push(ty);
        match module.tys.get(ty) {
            Some(TyKind::Adt { adt, args }) => {
                let mut rmap: BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>> = BTreeMap::new();
                if let Some(ga) = module.tys.get_args(*args) {
                    for (k, r) in ga.regions.iter().enumerate() {
                        if let Region::Param(outer_r) = *r {
                            rmap.entry(ScopeEffectKey::Param(k as u32))
                                .or_default()
                                .insert(ScopeEffectKey::Param(outer_r));
                        }
                    }
                }
                if let Some(df) = module.drop_fn(*adt) {
                    edges.push((df.index(), rmap.clone(), edge_loc));
                }
                if let Some(def) = module.tys.get_adt(*adt) {
                    for v in &def.variants {
                        for f in &v.fields {
                            let fty = module.tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            collect_drop_edges_for_ty(module, fty, edge_loc, edges, seen);
                        }
                    }
                }
            }
            Some(TyKind::Tuple(elems)) => {
                for &e in elems {
                    collect_drop_edges_for_ty(module, e, edge_loc, edges, seen);
                }
            }
            Some(TyKind::Array { element, .. }) => {
                collect_drop_edges_for_ty(module, *element, edge_loc, edges, seen);
            }
            Some(TyKind::ErrorUnion { ok, err }) => {
                collect_drop_edges_for_ty(module, *ok, edge_loc, edges, seen);
                collect_drop_edges_for_ty(module, *err, edge_loc, edges, seen);
            }
            _ => {}
        }
    }

    let n = module.functions.len();
    let mut closure_fn_by_def: BTreeMap<zil_ir::body::ClosureId, usize> = BTreeMap::new();
    for (fi, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_fn_by_def.insert(cid, fi);
        }
    }
    type TargetLocMap = BTreeMap<ScopeAccessTarget, Option<OpLocation>>;
    let mut read_targets: Vec<BTreeMap<ScopeEffectKey, TargetLocMap>> = vec![BTreeMap::new(); n];
    let mut write_targets: Vec<BTreeMap<ScopeEffectKey, TargetLocMap>> = vec![BTreeMap::new(); n];
    let mut places: Vec<BTreeMap<ScopeEffectKey, Option<OpLocation>>> = vec![BTreeMap::new(); n];
    let mut call_edges: Vec<Vec<ScopeCallEdge>> = vec![Vec::new(); n];

    for (fi, func) in module.functions.iter().enumerate() {
        let cx = func.body.cx(&module.tys);
        // Track scope region params borrowed into local `dyn Trait^`/`~` refs
        // so `Callee::DynSlot` calls propagate concrete `DynImpl` accesses/places
        // back to the caller's scope region.
        let mut local_scope_regions: Vec<BTreeSet<u32>> =
            vec![BTreeSet::new(); func.body.locals.len()];
        for (li, decl) in func.body.locals.iter().enumerate() {
            if let Some(TyKind::ScopePtr {
                region: Region::Param(r),
                ..
            }) = module.tys.get(decl.ty)
            {
                local_scope_regions[li].insert(*r);
            }
        }
        // Track captured AND explicit-parameter erased-scope pointers
        // (`Region::Static | Region::Var(_)`) in closures/thunks so reads/writes
        // through them propagate across `Callee::Closure` / `$dyn_callable_thunk` /
        // `Callee::DynSlot` without flagging fresh local temporary scopes.
        let capture_is_erased_scope: Vec<bool> = func
            .body
            .captures
            .iter()
            .map(|&cty| ty_contains_erased_scope_ptr(&module.tys, cty, 0))
            .collect();
        let mut local_from_capture_erased: Vec<bool> = vec![false; func.body.locals.len()];
        let mut local_from_param_erased: Vec<BTreeSet<u32>> =
            vec![BTreeSet::new(); func.body.locals.len()];
        for pi in 0..(func.body.param_count as usize).min(func.body.locals.len()) {
            if ty_contains_erased_scope_ptr(&module.tys, func.body.locals[pi].ty, 0) {
                local_from_param_erased[pi].insert(pi as u32);
            }
        }

        let place_erased_keys = |p: &zil_ir::body::Place,
                                 cap_flags: &[bool],
                                 param_sets: &[BTreeSet<u32>]|
         -> Vec<ScopeEffectKey> {
            let mut keys = Vec::new();
            match p.root {
                PlaceRoot::Capture(ci) => {
                    if capture_is_erased_scope
                        .get(ci as usize)
                        .copied()
                        .unwrap_or(false)
                    {
                        keys.push(ScopeEffectKey::ErasedCapture);
                    }
                }
                PlaceRoot::Local(rl) => {
                    if cap_flags.get(rl.index()).copied().unwrap_or(false) {
                        keys.push(ScopeEffectKey::ErasedCapture);
                    }
                    if let Some(ps) = param_sets.get(rl.index()) {
                        for &pi in ps {
                            keys.push(ScopeEffectKey::ErasedParam(pi));
                        }
                    }
                }
            }
            keys
        };

        let mut lsr_changed = true;
        while lsr_changed {
            lsr_changed = false;
            for block in &func.body.blocks {
                for inst in &block.instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && let Some(dl) = dest.as_local()
                    {
                        let mut add = Vec::new();
                        let mut add_cap_erased = false;
                        let mut add_param_erased = Vec::new();
                        let mut record_src_erased = |p: &zil_ir::body::Place| {
                            for ek in place_erased_keys(
                                p,
                                &local_from_capture_erased,
                                &local_from_param_erased,
                            ) {
                                match ek {
                                    ScopeEffectKey::ErasedCapture => add_cap_erased = true,
                                    ScopeEffectKey::ErasedParam(pi) => add_param_erased.push(pi),
                                    ScopeEffectKey::Param(_) => {}
                                }
                            }
                        };
                        match value {
                            zil_ir::body::Rvalue::Ref { place, .. } => {
                                record_src_erased(place);
                                if let Some(slot) =
                                    crate::loans::extract_scope_slot(place, &cx, &module.tys)
                                {
                                    if let Some(r) = slot.static_region {
                                        add.push(r);
                                    }
                                    if let Some(pl) = slot.ptr_local {
                                        add.extend(local_scope_regions[pl.index()].iter().copied());
                                    }
                                } else if let PlaceRoot::Local(rl) = place.root {
                                    add.extend(local_scope_regions[rl.index()].iter().copied());
                                }
                            }
                            zil_ir::body::Rvalue::Use(Operand::Copy(p) | Operand::Move(p))
                            | zil_ir::body::Rvalue::UnsizeDyn {
                                operand: Operand::Copy(p) | Operand::Move(p),
                                ..
                            } => {
                                record_src_erased(p);
                                if let PlaceRoot::Local(rl) = p.root {
                                    add.extend(local_scope_regions[rl.index()].iter().copied());
                                }
                            }
                            zil_ir::body::Rvalue::Aggregate { operands, .. } => {
                                for op in operands {
                                    if let Operand::Copy(p) | Operand::Move(p) = op {
                                        record_src_erased(p);
                                    }
                                }
                            }
                            zil_ir::body::Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                            | zil_ir::body::Rvalue::UnsizeDyn {
                                operand: Operand::Const(_) | Operand::Pooled(_),
                                ..
                            }
                            | zil_ir::body::Rvalue::Reserve { .. }
                            | zil_ir::body::Rvalue::SliceRef { .. }
                            | zil_ir::body::Rvalue::AddrOf { .. }
                            | zil_ir::body::Rvalue::PtrCast { .. }
                            | zil_ir::body::Rvalue::PtrAdd { .. }
                            | zil_ir::body::Rvalue::ErrorUnion { .. }
                            | zil_ir::body::Rvalue::Unary { .. }
                            | zil_ir::body::Rvalue::Binary { .. }
                            | zil_ir::body::Rvalue::Convert { .. }
                            | zil_ir::body::Rvalue::Discriminant(_)
                            | zil_ir::body::Rvalue::ErrorArm(_)
                            | zil_ir::body::Rvalue::Len(_)
                            | zil_ir::body::Rvalue::FnRef(_)
                            | zil_ir::body::Rvalue::ForeignFnRef(_)
                            | zil_ir::body::Rvalue::StaticUtf(_) => {}
                        }
                        for r in add {
                            if local_scope_regions[dl.index()].insert(r) {
                                lsr_changed = true;
                            }
                        }
                        if add_cap_erased && !local_from_capture_erased[dl.index()] {
                            local_from_capture_erased[dl.index()] = true;
                            lsr_changed = true;
                        }
                        for pi in add_param_erased {
                            if local_from_param_erased[dl.index()].insert(pi) {
                                lsr_changed = true;
                            }
                        }
                    }
                }
            }
        }
        // For `Drop(adt)`, full cleanup includes dropping every field of `adt` (`§7.3, §12 L530`).
        // Implicit field drops have no direct body op (`edge_loc = None`).
        if let FnRole::Drop(adt) = func.sig.role
            && let Some(def) = module.tys.get_adt(adt)
        {
            for v in &def.variants {
                for f in &v.fields {
                    collect_drop_edges_for_ty(
                        module,
                        f.ty,
                        None,
                        &mut call_edges[fi],
                        &mut Vec::new(),
                    );
                }
            }
        }
        let record_access = |reads_map: &mut BTreeMap<ScopeEffectKey, TargetLocMap>,
                             writes_map: &mut BTreeMap<ScopeEffectKey, TargetLocMap>,
                             place: &zil_ir::body::Place,
                             acc: PlaceAccess,
                             loc: OpLocation| {
            if place.first_deref().is_none() {
                return;
            }
            let is_write = access_writes(acc);
            let erased_keys =
                place_erased_keys(place, &local_from_capture_erased, &local_from_param_erased);
            let mut cur_ty = match place.root {
                PlaceRoot::Local(l) => cx.local_ty(l),
                PlaceRoot::Capture(i) => cx.capture_ty(i),
            };
            for (idx, step) in place.projections.iter().enumerate() {
                let Some(ct) = cur_ty else { break };
                if matches!(step, Projection::Deref | Projection::CompactDeref(_))
                    && let Some(TyKind::ScopePtr { region, .. }) = module.tys.get(ct)
                {
                    let keys: Vec<ScopeEffectKey> = match *region {
                        Region::Param(r) => vec![ScopeEffectKey::Param(r)],
                        Region::Static | Region::Var(_) => erased_keys.clone(),
                    };
                    if !keys.is_empty() {
                        let target = if let Some(Projection::Field(first_f)) =
                            place.projections.get(idx + 1)
                            && let Some(adt_def) = module.tys.get_adt(first_f.adt)
                            && let Some(var_def) = adt_def.variants.get(first_f.variant.index())
                            && let Some(field_def) = var_def.fields.get(first_f.field.index())
                        {
                            let mut fields = vec![field_def.name.clone()];
                            for next_step in &place.projections[idx + 2..] {
                                if let Projection::Field(nf) = next_step
                                    && let Some(nd) = module.tys.get_adt(nf.adt)
                                    && let Some(nv) = nd.variants.get(nf.variant.index())
                                    && let Some(nf_def) = nv.fields.get(nf.field.index())
                                {
                                    fields.push(nf_def.name.clone());
                                } else {
                                    break;
                                }
                            }
                            ScopeAccessTarget::Field {
                                adt_name: adt_def.name.clone(),
                                fields,
                            }
                        } else {
                            ScopeAccessTarget::Whole
                        };
                        let map = if is_write {
                            &mut *writes_map
                        } else {
                            &mut *reads_map
                        };
                        for key in keys {
                            let slot = map
                                .entry(key)
                                .or_default()
                                .entry(target.clone())
                                .or_insert(None);
                            let _ = merge_op_loc(slot, Some(loc));
                        }
                    }
                }
                cur_ty = zil_ir::body::type_place(&place.prefix(idx + 1), &cx)
                    .ok()
                    .map(|p| p.ty());
            }
        };

        let map_arg_to_callee_param =
            |rmap: &mut BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>>,
             callee_param_idx: u32,
             callee_pty: TyId,
             arg: &Operand| {
                if let Operand::Copy(p) | Operand::Move(p) = arg
                    && let Ok(at) = zil_ir::body::type_place(p, &cx)
                {
                    let arg_erased =
                        place_erased_keys(p, &local_from_capture_erased, &local_from_param_erased);
                    collect_region_map(&module.tys, callee_pty, at.ty(), rmap, &arg_erased, 0);
                    if ty_contains_erased_scope_ptr(&module.tys, callee_pty, 0) {
                        let entry = rmap
                            .entry(ScopeEffectKey::ErasedParam(callee_param_idx))
                            .or_default();
                        for r in module.tys.regions_in(at.ty()) {
                            entry.insert(ScopeEffectKey::Param(r));
                        }
                        if let PlaceRoot::Local(al) = p.root {
                            for &r in &local_scope_regions[al.index()] {
                                entry.insert(ScopeEffectKey::Param(r));
                            }
                        }
                        for &ek in &arg_erased {
                            entry.insert(ek);
                        }
                    }
                }
            };

        let mut receiver_uses = None;
        for (bi, block) in func.body.blocks.iter().enumerate() {
            for (ii, inst) in block.instructions.iter().enumerate() {
                if let InstructionKind::Assign {
                    dest,
                    value: zil_ir::body::Rvalue::Reserve { .. },
                } = &inst.kind
                    && dest.as_local().is_some_and(|pin| {
                        receiver_uses
                            .get_or_insert_with(|| ReceiverUses::new(&func.body))
                            .is_ghost(pin)
                    })
                {
                    continue;
                }
                let inst_loc = OpLocation {
                    block: BlockId(bi as u32),
                    instruction: Some(ii as u32),
                };
                for acc in inst.kind.accesses() {
                    record_access(
                        &mut read_targets[fi],
                        &mut write_targets[fi],
                        acc.place.as_ref(),
                        acc.access,
                        inst_loc,
                    );
                }
                if let InstructionKind::Drop { place } | InstructionKind::Abandon { place } =
                    &inst.kind
                    && let Ok(pt) = zil_ir::body::type_place(place, &cx)
                {
                    collect_drop_edges_for_ty(
                        module,
                        pt.ty(),
                        Some(inst_loc),
                        &mut call_edges[fi],
                        &mut Vec::new(),
                    );
                }
            }
            let term_loc = OpLocation {
                block: BlockId(bi as u32),
                instruction: None,
            };
            for acc in block.terminator.accesses() {
                record_access(
                    &mut read_targets[fi],
                    &mut write_targets[fi],
                    acc.place.as_ref(),
                    acc.access,
                    term_loc,
                );
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = &block.terminator
            {
                match callee {
                    Callee::Intrinsic(
                        IntrinsicOp::ScopePlace { .. } | IntrinsicOp::ScopeTryPlace { .. },
                    ) => {
                        if let Ok(dt) = zil_ir::body::type_place(dest, &cx) {
                            let scope_r = match module.tys.get(dt.ty()) {
                                Some(TyKind::ScopePtr {
                                    region: Region::Param(r),
                                    ..
                                }) => Some(*r),
                                Some(TyKind::ErrorUnion { ok, .. }) => match module.tys.get(*ok) {
                                    Some(TyKind::ScopePtr {
                                        region: Region::Param(r),
                                        ..
                                    }) => Some(*r),
                                    _ => None,
                                },
                                _ => None,
                            };
                            if let Some(r) = scope_r {
                                let slot =
                                    places[fi].entry(ScopeEffectKey::Param(r)).or_insert(None);
                                let _ = merge_op_loc(slot, Some(term_loc));
                            }
                        }
                    }
                    Callee::Direct(callee_fid) => {
                        if let Some(callee_fn) = module.functions.get(callee_fid.index()) {
                            let mut rmap = BTreeMap::new();
                            for (pi, (arg, &pty)) in
                                args.iter().zip(callee_fn.sig.params.iter()).enumerate()
                            {
                                map_arg_to_callee_param(&mut rmap, pi as u32, pty, arg);
                            }
                            if let Ok(dt) = zil_ir::body::type_place(dest, &cx) {
                                collect_region_map(
                                    &module.tys,
                                    callee_fn.sig.result,
                                    dt.ty(),
                                    &mut rmap,
                                    &[],
                                    0,
                                );
                            }
                            call_edges[fi].push((callee_fid.index(), rmap, Some(term_loc)));
                        }
                    }
                    Callee::Closure { closure, .. } => {
                        if let Ok(ct) = zil_ir::body::type_place(closure, &cx) {
                            let mut cur = ct.ty();
                            while let Some(
                                TyKind::Ref { pointee, .. } | TyKind::ScopePtr { pointee, .. },
                            ) = module.tys.get(cur)
                            {
                                cur = *pointee;
                            }
                            if let Some(TyKind::Closure { def, args: cl_args }) =
                                module.tys.get(cur)
                                && let Some(&callee_idx) = closure_fn_by_def.get(def)
                                && let Some(callee_fn) = module.functions.get(callee_idx)
                            {
                                let mut rmap: BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>> =
                                    BTreeMap::new();
                                let closure_erased = place_erased_keys(
                                    closure,
                                    &local_from_capture_erased,
                                    &local_from_param_erased,
                                );
                                rmap.entry(ScopeEffectKey::ErasedCapture)
                                    .or_default()
                                    .insert(ScopeEffectKey::ErasedCapture);
                                for &ek in &closure_erased {
                                    rmap.entry(ScopeEffectKey::ErasedCapture)
                                        .or_default()
                                        .insert(ek);
                                }
                                let cap_fallback = [ScopeEffectKey::ErasedCapture];
                                for &cap_ty in &callee_fn.body.captures {
                                    let caller_cap_ty =
                                        module.tys.subst_lookup(cap_ty, *cl_args).unwrap_or(cap_ty);
                                    collect_region_map(
                                        &module.tys,
                                        cap_ty,
                                        caller_cap_ty,
                                        &mut rmap,
                                        &cap_fallback,
                                        0,
                                    );
                                    for r in module.tys.regions_in(cap_ty) {
                                        rmap.entry(ScopeEffectKey::Param(r))
                                            .or_default()
                                            .insert(ScopeEffectKey::Param(r));
                                    }
                                }
                                for (pi, (arg, &pty)) in
                                    args.iter().zip(callee_fn.sig.params.iter()).enumerate()
                                {
                                    map_arg_to_callee_param(&mut rmap, pi as u32, pty, arg);
                                }
                                if let Ok(dt) = zil_ir::body::type_place(dest, &cx) {
                                    collect_region_map(
                                        &module.tys,
                                        callee_fn.sig.result,
                                        dt.ty(),
                                        &mut rmap,
                                        &[],
                                        0,
                                    );
                                }
                                call_edges[fi].push((callee_idx, rmap, Some(term_loc)));
                            }
                        }
                    }
                    Callee::DynSlot { object, slot } => {
                        if let Operand::Copy(obj_p) | Operand::Move(obj_p) = object
                            && let Ok(ot) = zil_ir::body::type_place(obj_p, &cx)
                        {
                            let mut caller_scope_rs = BTreeSet::new();
                            if let PlaceRoot::Local(ol) = obj_p.root {
                                caller_scope_rs
                                    .extend(local_scope_regions[ol.index()].iter().copied());
                            }
                            let obj_erased = place_erased_keys(
                                obj_p,
                                &local_from_capture_erased,
                                &local_from_param_erased,
                            );
                            let dyn_info = match module.tys.get(ot.ty()) {
                                Some(
                                    TyKind::Ref { pointee, .. } | TyKind::ScopePtr { pointee, .. },
                                ) => {
                                    if let Some(TyKind::ScopePtr {
                                        region: Region::Param(r),
                                        ..
                                    }) = module.tys.get(ot.ty())
                                    {
                                        caller_scope_rs.insert(*r);
                                    }
                                    match module.tys.get(*pointee) {
                                        Some(
                                            TyKind::Dyn { def, regions }
                                            | TyKind::BoxDyn { def, regions, .. },
                                        ) => Some((*def, regions.clone())),
                                        _ => None,
                                    }
                                }
                                Some(TyKind::BoxDyn { def, regions, .. }) => {
                                    Some((*def, regions.clone()))
                                }
                                _ => None,
                            };
                            if let Some((dyn_id, dyn_regions)) = dyn_info {
                                for r in &dyn_regions {
                                    if let Region::Param(cr) = *r {
                                        caller_scope_rs.insert(cr);
                                    }
                                }
                                for dimpl in &module.dyn_impls {
                                    if dimpl.dyn_id != dyn_id {
                                        continue;
                                    }
                                    let Some(&impl_fid) = dimpl.methods.get(*slot as usize) else {
                                        continue;
                                    };
                                    let Some(impl_fn) = module.functions.get(impl_fid.index())
                                    else {
                                        continue;
                                    };
                                    let mut rmap: BTreeMap<
                                        ScopeEffectKey,
                                        BTreeSet<ScopeEffectKey>,
                                    > = BTreeMap::new();
                                    // Map region params embedded in concrete_ty / receiver self AND
                                    // erased captured scope pointers to the caller's scope regions.
                                    let mut impl_recv_regions =
                                        module.tys.regions_in(dimpl.concrete_ty);
                                    if let Some(&self_ty) = impl_fn.sig.params.first() {
                                        let self_inner = match module.tys.get(self_ty) {
                                            Some(
                                                TyKind::Ref { pointee, .. }
                                                | TyKind::ScopePtr { pointee, .. },
                                            ) => *pointee,
                                            _ => self_ty,
                                        };
                                        impl_recv_regions.extend(module.tys.regions_in(self_inner));
                                    }
                                    for ir_idx in impl_recv_regions {
                                        for &cr in &caller_scope_rs {
                                            rmap.entry(ScopeEffectKey::Param(ir_idx))
                                                .or_default()
                                                .insert(ScopeEffectKey::Param(cr));
                                        }
                                        for &ek in &obj_erased {
                                            rmap.entry(ScopeEffectKey::Param(ir_idx))
                                                .or_default()
                                                .insert(ek);
                                        }
                                    }
                                    for &cr in &caller_scope_rs {
                                        rmap.entry(ScopeEffectKey::ErasedCapture)
                                            .or_default()
                                            .insert(ScopeEffectKey::Param(cr));
                                    }
                                    for &ek in &obj_erased {
                                        rmap.entry(ScopeEffectKey::ErasedCapture)
                                            .or_default()
                                            .insert(ek);
                                    }
                                    for (idx, r) in dyn_regions.iter().enumerate() {
                                        if let Region::Param(cr) = *r {
                                            rmap.entry(ScopeEffectKey::Param(idx as u32))
                                                .or_default()
                                                .insert(ScopeEffectKey::Param(cr));
                                        }
                                    }
                                    for (ai, (arg, &pty)) in args
                                        .iter()
                                        .zip(impl_fn.sig.params.iter().skip(1))
                                        .enumerate()
                                    {
                                        map_arg_to_callee_param(
                                            &mut rmap,
                                            (ai + 1) as u32,
                                            pty,
                                            arg,
                                        );
                                    }
                                    if let Ok(dt) = zil_ir::body::type_place(dest, &cx) {
                                        collect_region_map(
                                            &module.tys,
                                            impl_fn.sig.result,
                                            dt.ty(),
                                            &mut rmap,
                                            &[],
                                            0,
                                        );
                                    }
                                    call_edges[fi].push((impl_fid.index(), rmap, Some(term_loc)));
                                }
                            }
                        }
                    }
                    Callee::Intrinsic(_) | Callee::Indirect(_) | Callee::Foreign(_) => {}
                }
            }
        }
    }

    // Fixed-point propagation across Direct, Closure, DynSlot & Drop edges.
    let mut changed = true;
    while changed {
        changed = false;
        for fi in 0..n {
            let mut add_rt: Vec<(ScopeEffectKey, ScopeAccessTarget, Option<OpLocation>)> =
                Vec::new();
            let mut add_wt: Vec<(ScopeEffectKey, ScopeAccessTarget, Option<OpLocation>)> =
                Vec::new();
            let mut add_p: Vec<(ScopeEffectKey, Option<OpLocation>)> = Vec::new();
            for (callee_idx, rmap, edge_loc) in &call_edges[fi] {
                for (ck, ctargets) in &read_targets[*callee_idx] {
                    if let Some(mapped_keys) = rmap.get(ck) {
                        for &tk in mapped_keys {
                            for tgt in ctargets.keys() {
                                let needs_update =
                                    match read_targets[fi].get(&tk).and_then(|m| m.get(tgt)) {
                                        None => true,
                                        Some(cur) => {
                                            edge_loc.is_some()
                                                && op_loc_sort_key(*edge_loc)
                                                    < op_loc_sort_key(*cur)
                                        }
                                    };
                                if needs_update {
                                    add_rt.push((tk, tgt.clone(), *edge_loc));
                                }
                            }
                        }
                    }
                }
                for (ck, ctargets) in &write_targets[*callee_idx] {
                    if let Some(mapped_keys) = rmap.get(ck) {
                        for &tk in mapped_keys {
                            for tgt in ctargets.keys() {
                                let needs_update =
                                    match write_targets[fi].get(&tk).and_then(|m| m.get(tgt)) {
                                        None => true,
                                        Some(cur) => {
                                            edge_loc.is_some()
                                                && op_loc_sort_key(*edge_loc)
                                                    < op_loc_sort_key(*cur)
                                        }
                                    };
                                if needs_update {
                                    add_wt.push((tk, tgt.clone(), *edge_loc));
                                }
                            }
                        }
                    }
                }
                for &ck in places[*callee_idx].keys() {
                    if let Some(mapped_keys) = rmap.get(&ck) {
                        for &tk in mapped_keys {
                            let needs_update = match places[fi].get(&tk) {
                                None => true,
                                Some(cur) => {
                                    edge_loc.is_some()
                                        && op_loc_sort_key(*edge_loc) < op_loc_sort_key(*cur)
                                }
                            };
                            if needs_update {
                                add_p.push((tk, *edge_loc));
                            }
                        }
                    }
                }
            }
            for (tk, tgt, loc) in add_rt {
                match read_targets[fi].entry(tk).or_default().entry(tgt) {
                    std::collections::btree_map::Entry::Vacant(v) => {
                        v.insert(loc);
                        changed = true;
                    }
                    std::collections::btree_map::Entry::Occupied(mut o) => {
                        if merge_op_loc(o.get_mut(), loc) {
                            changed = true;
                        }
                    }
                }
            }
            for (tk, tgt, loc) in add_wt {
                match write_targets[fi].entry(tk).or_default().entry(tgt) {
                    std::collections::btree_map::Entry::Vacant(v) => {
                        v.insert(loc);
                        changed = true;
                    }
                    std::collections::btree_map::Entry::Occupied(mut o) => {
                        if merge_op_loc(o.get_mut(), loc) {
                            changed = true;
                        }
                    }
                }
            }
            for (tk, loc) in add_p {
                match places[fi].entry(tk) {
                    std::collections::btree_map::Entry::Vacant(v) => {
                        v.insert(loc);
                        changed = true;
                    }
                    std::collections::btree_map::Entry::Occupied(mut o) => {
                        if merge_op_loc(o.get_mut(), loc) {
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    // Unified contract checker shared by ordinary functions, trait methods,
    // `Drop` impls, and `DynSlotSig` vtable slots (`spec/scope.md §7.3`).
    let check_scope_contract = |fn_id: FnId,
                                fi: usize,
                                region_idx: u32,
                                sc: &zil_ir::body::ScopeAccessContract|
     -> Result<(), (FnId, u32, bool, bool, Option<OpLocation>)> {
        let key = ScopeEffectKey::Param(region_idx);
        let place_loc = places[fi].get(&key).copied();
        let did_place = place_loc.is_some();
        let unauthorized_write_loc = if sc.write_all {
            None
        } else {
            write_targets[fi].get(&key).and_then(|targets| {
                targets
                    .iter()
                    .filter(|(t, _)| !access_target_allowed(t, &sc.write_fields))
                    .map(|(_, loc)| *loc)
                    .min_by_key(|loc| op_loc_sort_key(*loc))
            })
        };
        let unauthorized_read_loc = if sc.read_all {
            None
        } else {
            read_targets[fi].get(&key).and_then(|targets| {
                targets
                    .iter()
                    .filter(|(t, _)| {
                        !access_target_allowed(t, &sc.read_fields)
                            && !access_target_allowed(t, &sc.write_fields)
                    })
                    .map(|(_, loc)| *loc)
                    .min_by_key(|loc| op_loc_sort_key(*loc))
            })
        };
        let unauthorized_place_loc = if did_place && !sc.place {
            place_loc
        } else {
            None
        };
        let did_unauthorized_write = unauthorized_write_loc.is_some();
        let did_unauthorized_read = unauthorized_read_loc.is_some();
        if did_unauthorized_write || did_unauthorized_read || unauthorized_place_loc.is_some() {
            let offending_loc = [
                unauthorized_write_loc,
                unauthorized_read_loc,
                unauthorized_place_loc,
            ]
            .into_iter()
            .flatten()
            .min_by_key(|loc| op_loc_sort_key(*loc))
            .flatten();
            return Err((
                fn_id,
                region_idx,
                did_unauthorized_write || did_unauthorized_read,
                did_place,
                offending_loc,
            ));
        }
        Ok(())
    };

    // Check every declared `StateContractClause::ScopeAccess` on ordinary/Drop functions.
    for (fi, func) in module.functions.iter().enumerate() {
        for clause in &func.sig.state_contracts {
            if let StateContractClause::ScopeAccess(sc) = clause {
                check_scope_contract(FnId(fi as u32), fi, sc.scope_region, sc)?;
            }
        }
    }
    // Check every `DynSlotSig.scope_contracts` against every bound `DynImpl` method.
    // Defense-in-depth (`spec/scope.md §7.3 L366`): on non-builtin interfaces, any scope
    // region parameter referenced in a slot signature without an explicit contract defaults
    // to zero permission (`ScopeAccessContract::none`), even if forged IR strips `scope_contracts`.
    for dimpl in &module.dyn_impls {
        let Some(def) = module.tys.get_dyn(dimpl.dyn_id) else {
            continue;
        };
        let is_builtin_callable = matches!(def.name.as_str(), "Fn^" | "Fn~" | "Fn");
        for (slot_sig, &fn_id) in def.slots.iter().zip(&dimpl.methods) {
            let fi = fn_id.index();
            if fi >= n {
                continue;
            }
            let mut effective_contracts = slot_sig.scope_contracts.clone();
            if !is_builtin_callable {
                let mut slot_regions = BTreeSet::new();
                for &pty in &slot_sig.params {
                    for r in module.tys.regions_in(pty) {
                        slot_regions.insert(r);
                    }
                }
                for r in module.tys.regions_in(slot_sig.result) {
                    slot_regions.insert(r);
                }
                for r in slot_regions {
                    if !effective_contracts.iter().any(|sc| sc.scope_region == r) {
                        effective_contracts.push(zil_ir::body::ScopeAccessContract::none(r));
                    }
                }
            }
            if effective_contracts.is_empty() {
                continue;
            }
            let impl_fn = &module.functions[fi];
            let mut slot_to_impl_regions: BTreeMap<ScopeEffectKey, BTreeSet<ScopeEffectKey>> =
                BTreeMap::new();
            for (&slot_pty, &impl_pty) in slot_sig
                .params
                .iter()
                .zip(impl_fn.sig.params.iter().skip(1))
            {
                collect_region_map(
                    &module.tys,
                    slot_pty,
                    impl_pty,
                    &mut slot_to_impl_regions,
                    &[],
                    0,
                );
            }
            collect_region_map(
                &module.tys,
                slot_sig.result,
                impl_fn.sig.result,
                &mut slot_to_impl_regions,
                &[],
                0,
            );
            for sc in &effective_contracts {
                if let Some(mapped) =
                    slot_to_impl_regions.get(&ScopeEffectKey::Param(sc.scope_region))
                {
                    for &impl_key in mapped {
                        if let ScopeEffectKey::Param(impl_r) = impl_key {
                            check_scope_contract(fn_id, fi, impl_r, sc)?;
                        }
                    }
                } else {
                    check_scope_contract(fn_id, fi, sc.scope_region, sc)?;
                }
            }
        }
    }
    Ok(())
}

/// Verifies that every `DynImpl` method implementing a `DynSlotSig` whose
/// result borrows strictly from trait lifetime parameters (`Region::Param`,
/// no unannotated `Region::Static` references) preserves that fixed-region
/// contract in its own signature and does not bind its receiver `&self` to
/// a returned region parameter.
///
/// Called independently by both `zil-solve` and `zil-check` so forged Raw/Wire
/// modules cannot pair a `&self`-borrowing implementation with a trait-lifetime
/// slot or forge `self: &'a Self` to smuggle `&self.local` past `BoxDyn` drop.
pub fn check_dyn_impl_region_contract(
    module: &zil_ir::body::Module,
) -> Result<(), (zil_ir::body::FnId, &'static str)> {
    use zil_ir::body::{FnId, Region, TyKind};
    let tys = &module.tys;
    for dimpl in &module.dyn_impls {
        let Some(def) = tys.get_dyn(dimpl.dyn_id) else {
            return Err((FnId(0), "dyn impl references unknown DynId"));
        };
        for (slot, &fn_id) in def.slots.iter().zip(&dimpl.methods) {
            if !tys.dyn_slot_has_fixed_regions(slot.result) {
                continue;
            }
            let Some(func) = module.functions.get(fn_id.index()) else {
                return Err((fn_id, "dyn impl method FnId out of bounds"));
            };
            if func.body.closure.is_some() || !func.body.captures.is_empty() {
                return Err((
                    fn_id,
                    "dyn impl method cannot be a closure or carry captures",
                ));
            }
            if !tys.dyn_slot_has_fixed_regions(func.sig.result) {
                return Err((
                    fn_id,
                    "dyn impl method erases fixed trait-lifetime return contract",
                ));
            }
            if slot.receiver.is_some() {
                let res_regions = tys.regions_in(func.sig.result);
                let Some(&recv_ty) = func.sig.params.first() else {
                    return Err((fn_id, "dyn impl method missing receiver parameter"));
                };
                match tys.get(recv_ty) {
                    Some(TyKind::Ref {
                        region: Region::Param(r),
                        ..
                    }) if res_regions.contains(r) => {
                        return Err((
                            fn_id,
                            "dyn impl method receiver region cannot alias fixed trait-lifetime return",
                        ));
                    }
                    Some(TyKind::Ref { .. }) => {}
                    _ => {
                        return Err((fn_id, "dyn impl method receiver type mismatch"));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_ir::body::{
        Block, Body, FnRole, FnSig, Function, Instruction, InstructionKind, IntTy, Local,
        LocalDecl, Module, Mutability, Operand, ParamEnv, Place, PlaceRoot, Projection, Region,
        ResumeMode, Terminator, TyKind, TyTable,
    };

    #[test]
    fn compute_return_summaries_separates_replace_old_and_incoming_provenance() {
        let mut tys = TyTable::new();
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let ref_i32 = tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Shared,
            pointee: i32_ty,
        });
        let mut_slot = tys.intern(TyKind::Ref {
            region: Region::Static,
            mutability: Mutability::Exclusive,
            pointee: ref_i32,
        });
        // Closure capturing `slot: &mut &i32` (Capture(0)), taking `incoming: &i32` (Local(0)):
        //   Replace { place: *Capture(0), value: Move(Local(0)), old: Local(1) }
        //   Return Move(Local(1))
        let func = Function {
            name: "swap_capture_return_old".into(),
            sig: FnSig {
                params: vec![ref_i32],
                result: ref_i32,
                type_params: 0,
                region_params: 0,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: vec![],
            },
            body: Body {
                param_count: 1,
                locals: vec![
                    LocalDecl {
                        ty: ref_i32,
                        name: Some("incoming".into()),
                    },
                    LocalDecl {
                        ty: ref_i32,
                        name: Some("old".into()),
                    },
                ],
                captures: vec![mut_slot],
                closure: None,
                result: ref_i32,
                param_env: ParamEnv::default(),
                drop_flags: vec![],
                blocks: vec![Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::Replace {
                            place: Place {
                                root: PlaceRoot::Capture(0),
                                projections: vec![Projection::Deref],
                            },
                            value: Operand::Move(Place::local(Local(0))),
                            old: Local(1),
                        },
                        span: Span::default(),
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Move(Place::local(Local(1))),
                    },
                    terminator_span: Span::default(),
                }],
            },
        };
        let module = Module {
            target: Default::default(),
            tys,
            functions: vec![func],
            foreigns: vec![],
            statics: vec![],
            dyn_impls: vec![],
        };
        let summaries = compute_return_summaries(&module);
        assert_eq!(
            summaries[0].capture_mask, 0b1,
            "old returned from Replace must carry Capture(0) provenance"
        );
        assert_eq!(
            summaries[0].param_mask, 0,
            "old returned from Replace must not inherit OperandRole::Value (param 0) provenance"
        );
    }
}
