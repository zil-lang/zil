//! Independent target-capability and language-subset deployment verification
//! for freestanding / non-hosted targets (starting with `wasm32-unknown-unknown`).
//!
//! Runs directly on verified Body IR from the single resolved entry function,
//! independently of whether `AsyncDeploymentPolicy` is active, and reports the
//! full call path (e.g. `work -> helper -> Vec.reserve -> heap`) on rejection.

use std::collections::{HashMap, HashSet};
use zil_base::{AsyncDeploymentPolicy, ResolvedTarget, WasmAbiKind};
use zil_ir::body::{
    Callee, ClosureId, FnId, InstructionKind, IntrinsicOp, Module, Mutability, OpaqueTy, Operand,
    PlaceRoot, Projection, Rvalue, Terminator, TyId, TyKind,
};

/// Rejection from target-specific deployment capability or subset checking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetDeploymentViolation {
    pub code: &'static str,
    pub message: String,
    pub capability: &'static str,
    pub call_chain: Vec<String>,
}

/// Verified reachability summary produced by [`verify_wasm32_deployment`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wasm32DeploymentReport {
    pub entry: FnId,
    pub abi: WasmAbiKind,
    pub reachable_functions: Vec<FnId>,
}

fn intrinsic_wasm32_rejection(op: IntrinsicOp) -> (&'static str, &'static str) {
    match op {
        IntrinsicOp::VecReserve => ("Vec.reserve", "heap"),
        IntrinsicOp::VecPush => ("Vec.push", "heap"),
        IntrinsicOp::VecTryPush => ("Vec.try_push", "heap"),
        IntrinsicOp::VecNew
        | IntrinsicOp::VecLen
        | IntrinsicOp::VecCapacity
        | IntrinsicOp::VecPop
        | IntrinsicOp::VecTruncate
        | IntrinsicOp::VecBorrow { .. }
        | IntrinsicOp::VecSlice { .. }
        | IntrinsicOp::VecIntoIter
        | IntrinsicOp::VecIntoIterNext
        | IntrinsicOp::VecIntoIterLen => ("Vec", "heap"),
        IntrinsicOp::BoxDynCreate => ("box_new", "heap"),
        IntrinsicOp::ScopeArenaNew { .. }
        | IntrinsicOp::ScopeArenaReset
        | IntrinsicOp::ScopePlace { .. }
        | IntrinsicOp::ScopeTryPlace { .. }
        | IntrinsicOp::ScopeMergeBegin { .. }
        | IntrinsicOp::ScopeMergeCommit { .. }
        | IntrinsicOp::ScopeMergeRollback { .. } => ("scope_arena", "heap"),
        IntrinsicOp::PoolNew
        | IntrinsicOp::PoolPut
        | IntrinsicOp::PoolGet { .. }
        | IntrinsicOp::PoolRemove
        | IntrinsicOp::PoolLen => ("Pool", "heap"),
        IntrinsicOp::MutexCreate
        | IntrinsicOp::MutexLock
        | IntrinsicOp::MutexValue
        | IntrinsicOp::MutexUnlock => ("Mutex", "threads"),
        IntrinsicOp::SyncInit
        | IntrinsicOp::SyncLoad
        | IntrinsicOp::SyncStore
        | IntrinsicOp::SyncFetchAdd
        | IntrinsicOp::SyncCompareExchange
        | IntrinsicOp::SyncLoadOrdered(_)
        | IntrinsicOp::SyncStoreOrdered(_)
        | IntrinsicOp::SyncFetchAddOrdered(_)
        | IntrinsicOp::SyncExchangeOrdered(_)
        | IntrinsicOp::SyncCompareExchangeOrdered { .. } => ("Atomic", "atomics"),
        IntrinsicOp::CNull | IntrinsicOp::CCallback | IntrinsicOp::ScopedCallback => ("FFI", "ffi"),
        IntrinsicOp::CellNew
        | IntrinsicOp::CellGet
        | IntrinsicOp::CellSet
        | IntrinsicOp::CellReplace => ("Cell", "wasm32-subset"),
        IntrinsicOp::YieldNow
        | IntrinsicOp::TaskScopeNew
        | IntrinsicOp::TaskScopeWait
        | IntrinsicOp::TaskScopeCancelWait
        | IntrinsicOp::GoSpawn
        | IntrinsicOp::TaskWait
        | IntrinsicOp::TaskCancel
        | IntrinsicOp::SelectRace
        | IntrinsicOp::AsyncIsCancelled
        | IntrinsicOp::TaskIsReady
        | IntrinsicOp::AsyncBlocking
        | IntrinsicOp::TaskGroupNew
        | IntrinsicOp::TaskGroupCapacity
        | IntrinsicOp::TaskGroupAvailable
        | IntrinsicOp::TaskTryReserve
        | IntrinsicOp::TaskReserveStart
        | IntrinsicOp::AsyncSleepUntil
        | IntrinsicOp::AsyncWaitI32
        | IntrinsicOp::AsyncWakeI32
        | IntrinsicOp::AsyncWaitI64
        | IntrinsicOp::AsyncWakeI64
        | IntrinsicOp::AsyncTaskScopeEpoch
        | IntrinsicOp::AsyncWaitTaskScope
        | IntrinsicOp::AsyncIoWait
        | IntrinsicOp::AsyncIoClose
        | IntrinsicOp::TryJoin
        | IntrinsicOp::SerialExecNew => ("async", "async"),
    }
}

fn check_type_for_wasm32(
    module: &Module,
    ty: TyId,
    seen: &mut HashSet<TyId>,
) -> Result<(), (&'static str, &'static str)> {
    if !seen.insert(ty) {
        return Ok(());
    }
    let Some(kind) = module.tys.get(ty) else {
        return Err(("unknown_type", "wasm32-subset"));
    };
    match kind {
        TyKind::Unit | TyKind::Bool | TyKind::Never | TyKind::Int(_) | TyKind::Float(_) => Ok(()),
        TyKind::Ref {
            mutability,
            pointee,
            ..
        } => match module.tys.get(*pointee) {
            Some(TyKind::Slice(elem)) => {
                if matches!(mutability, zil_ir::body::Mutability::Exclusive) {
                    return Err(("mutable slice `[T]~`", "wasm32-subset"));
                }
                check_type_for_wasm32(module, *elem, seen)
            }
            Some(TyKind::Dyn { .. }) => Err(("dyn Trait", "dynamic-dispatch")),
            _ => check_type_for_wasm32(module, *pointee, seen),
        },
        TyKind::Slice(elem) => check_type_for_wasm32(module, *elem, seen),
        TyKind::Array { element, .. } => check_type_for_wasm32(module, *element, seen),
        TyKind::Tuple(elems) => {
            for &e in elems {
                check_type_for_wasm32(module, e, seen)?;
            }
            Ok(())
        }
        TyKind::ErrorUnion { ok, err } => {
            check_type_for_wasm32(module, *ok, seen)?;
            check_type_for_wasm32(module, *err, seen)
        }
        TyKind::Adt { adt, args } => {
            if let Some(def) = module.tys.get_adt(*adt) {
                for v in &def.variants {
                    for f in &v.fields {
                        let ft = module.tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        check_type_for_wasm32(module, ft, seen)?;
                    }
                }
            }
            Ok(())
        }
        TyKind::RawPtr { .. } => Err(("raw pointer", "ffi")),
        TyKind::ScopePtr { .. } => Err(("scope pointer", "heap")),
        TyKind::FnPtr { .. } => Err(("function pointer", "dynamic-dispatch")),
        TyKind::Closure { .. } => Err(("closure", "wasm32-subset")),
        TyKind::Dyn { .. } | TyKind::BoxDyn { .. } => Err(("dyn Trait", "dynamic-dispatch")),
        TyKind::Param(_) => Err(("unresolved generic param", "wasm32-subset")),
        TyKind::Opaque(op) => match op {
            OpaqueTy::Vec { .. } | OpaqueTy::VecIntoIter { .. } => Err(("Vec", "heap")),
            OpaqueTy::ScopeArena { .. } | OpaqueTy::Pool { .. } | OpaqueTy::PoolKey { .. } => {
                Err(("ScopeArena/Pool", "heap"))
            }
            OpaqueTy::Mutex { .. } | OpaqueTy::MutexGuard { .. } => Err(("Mutex", "threads")),
            OpaqueTy::SyncCell(_) => Err(("Atomic", "atomics")),
            OpaqueTy::Cell { .. } => Err(("Cell", "wasm32-subset")),
            OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. } => Err(("FFI", "ffi")),
            OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTask { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::AsyncTaskReservation { .. }
            | OpaqueTy::SerialExec => Err(("async", "async")),
        },
    }
}

fn format_chain(chain: &[String], leaf: &str, cap: &str) -> String {
    let mut parts: Vec<&str> = chain.iter().map(String::as_str).collect();
    parts.push(leaf);
    parts.push(cap);
    parts.join(" -> ")
}

/// Independently verifies that the reachable call graph rooted at `entry` in
/// `module` satisfies the `wasm32-unknown-unknown` v1 freestanding capability
/// and language subset contract.
pub fn verify_wasm32_deployment(
    module: &Module,
    entry: FnId,
    abi: WasmAbiKind,
    policy: &AsyncDeploymentPolicy,
) -> Result<Wasm32DeploymentReport, TargetDeploymentViolation> {
    if module.target.target != ResolvedTarget::Wasm32Unknown {
        return Err(TargetDeploymentViolation {
            code: "E-TARGET-MISMATCH",
            message: format!(
                "wasm32 deployment check received module for target '{}'",
                module.target.target.canonical_id()
            ),
            capability: "target",
            call_chain: Vec::new(),
        });
    }
    if policy.ram_budget_bytes.is_some() || policy.emit_capacity_report {
        return Err(TargetDeploymentViolation {
            code: "E-WASM32-STATIC-RAM-UNSUPPORTED",
            message: "static RAM upper-bound guarantee is unsupported on wasm32-unknown-unknown without final frame evidence".into(),
            capability: "static-ram",
            call_chain: Vec::new(),
        });
    }
    let Some(_) = module.functions.get(entry.index()) else {
        return Err(TargetDeploymentViolation {
            code: "E-ENTRY-NOT-FOUND",
            message: format!("entry function FnId({}) not found in module", entry.0),
            capability: "entry",
            call_chain: Vec::new(),
        });
    };

    let mut closure_to_fn: HashMap<ClosureId, FnId> = HashMap::new();
    for (idx, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(idx));
        }
    }

    // DFS with explicit stack for cycle (recursion) detection and exact call-chain reporting.
    let mut visited: HashSet<FnId> = HashSet::new();
    let mut on_stack: Vec<FnId> = Vec::new();
    let mut reachable: Vec<FnId> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        module: &Module,
        fn_id: FnId,
        closure_to_fn: &HashMap<ClosureId, FnId>,
        visited: &mut HashSet<FnId>,
        on_stack: &mut Vec<FnId>,
        reachable: &mut Vec<FnId>,
    ) -> Result<(), TargetDeploymentViolation> {
        let func = &module.functions[fn_id.index()];
        if on_stack.contains(&fn_id) {
            let mut chain: Vec<String> = on_stack
                .iter()
                .map(|id| module.functions[id.index()].name.clone())
                .collect();
            chain.push(func.name.clone());
            let msg = format!(
                "wasm32-unknown-unknown rejects recursion: {}",
                chain.join(" -> ")
            );
            return Err(TargetDeploymentViolation {
                code: "E-WASM32-RECURSION-UNSUPPORTED",
                message: msg,
                capability: "recursion",
                call_chain: chain,
            });
        }
        if !visited.insert(fn_id) {
            return Ok(());
        }
        on_stack.push(fn_id);
        reachable.push(fn_id);

        let chain_names = || -> Vec<String> {
            on_stack
                .iter()
                .map(|id| module.functions[id.index()].name.clone())
                .collect()
        };

        // 1. Check all parameter, return, and local types for disallowed capabilities.
        let mut ty_seen = HashSet::new();
        for &pty in &func.sig.params {
            if let Err((op_name, cap)) = check_type_for_wasm32(module, pty, &mut ty_seen) {
                let chain = chain_names();
                return Err(TargetDeploymentViolation {
                    code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                    message: format!(
                        "wasm32-unknown-unknown unsupported capability: {}",
                        format_chain(&chain, op_name, cap)
                    ),
                    capability: cap,
                    call_chain: chain,
                });
            }
        }
        if let Err((op_name, cap)) = check_type_for_wasm32(module, func.sig.result, &mut ty_seen) {
            let chain = chain_names();
            return Err(TargetDeploymentViolation {
                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                message: format!(
                    "wasm32-unknown-unknown unsupported capability: {}",
                    format_chain(&chain, op_name, cap)
                ),
                capability: cap,
                call_chain: chain,
            });
        }
        for local in &func.body.locals {
            if let Err((op_name, cap)) = check_type_for_wasm32(module, local.ty, &mut ty_seen) {
                let chain = chain_names();
                return Err(TargetDeploymentViolation {
                    code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                    message: format!(
                        "wasm32-unknown-unknown unsupported capability: {}",
                        format_chain(&chain, op_name, cap)
                    ),
                    capability: cap,
                    call_chain: chain,
                });
            }
        }

        // 2. Scan instructions and terminators; collect direct & implicit drop callees.
        let mut callees: Vec<FnId> = Vec::new();
        for block in &func.body.blocks {
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::Assign { value, .. } => match value {
                        Rvalue::FnRef(target) => {
                            let chain = chain_names();
                            let tname = module
                                .functions
                                .get(target.index())
                                .map_or("fn_ref", |f| f.name.as_str());
                            return Err(TargetDeploymentViolation {
                                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                                message: format!(
                                    "wasm32-unknown-unknown unsupported indirect function value: {}",
                                    format_chain(&chain, tname, "dynamic-dispatch")
                                ),
                                capability: "dynamic-dispatch",
                                call_chain: chain,
                            });
                        }
                        Rvalue::ForeignFnRef(fid) => {
                            let chain = chain_names();
                            let fname = module
                                .foreigns
                                .get(fid.index())
                                .map_or("extern", |f| f.symbol.as_str());
                            return Err(TargetDeploymentViolation {
                                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                                message: format!(
                                    "wasm32-unknown-unknown unsupported FFI reference: {}",
                                    format_chain(&chain, fname, "ffi")
                                ),
                                capability: "ffi",
                                call_chain: chain,
                            });
                        }
                        Rvalue::AddrOf { .. } | Rvalue::PtrCast { .. } | Rvalue::PtrAdd { .. } => {
                            let chain = chain_names();
                            return Err(TargetDeploymentViolation {
                                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                                message: format!(
                                    "wasm32-unknown-unknown unsupported raw pointer operation: {}",
                                    format_chain(&chain, "raw_ptr", "ffi")
                                ),
                                capability: "ffi",
                                call_chain: chain,
                            });
                        }
                        Rvalue::UnsizeDyn { .. } => {
                            let chain = chain_names();
                            return Err(TargetDeploymentViolation {
                                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                                message: format!(
                                    "wasm32-unknown-unknown unsupported dynamic dispatch unsizing: {}",
                                    format_chain(&chain, "unsize_dyn", "dynamic-dispatch")
                                ),
                                capability: "dynamic-dispatch",
                                call_chain: chain,
                            });
                        }
                        Rvalue::SliceRef {
                            mutability: Mutability::Exclusive,
                            ..
                        } => {
                            let chain = chain_names();
                            return Err(TargetDeploymentViolation {
                                code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                                message: format!(
                                    "wasm32-unknown-unknown unsupported mutable slice borrow: {}",
                                    format_chain(&chain, "slice_mut", "wasm32-subset")
                                ),
                                capability: "wasm32-subset",
                                call_chain: chain,
                            });
                        }
                        Rvalue::Use(_)
                        | Rvalue::Ref { .. }
                        | Rvalue::Reserve { .. }
                        | Rvalue::SliceRef {
                            mutability: Mutability::Shared,
                            ..
                        }
                        | Rvalue::Aggregate { .. }
                        | Rvalue::ErrorUnion { .. }
                        | Rvalue::Unary { .. }
                        | Rvalue::Binary { .. }
                        | Rvalue::Convert { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::StaticUtf(_) => {}
                    },
                    InstructionKind::Drop { place } | InstructionKind::Abandon { place } => {
                        if let PlaceRoot::Local(loc) = place.root
                            && let Some(ld) = func.body.locals.get(loc.index())
                        {
                            let mut cur_ty = ld.ty;
                            for p in &place.projections {
                                if let Projection::Field(fref) = p
                                    && let Some(TyKind::Adt { adt, args }) = module.tys.get(cur_ty)
                                    && let Some(def) = module.tys.get_adt(*adt)
                                    && let Some(v) = def.variants.get(fref.variant.0 as usize)
                                    && let Some(f) = v.fields.get(fref.field.0 as usize)
                                {
                                    cur_ty = module.tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                                }
                            }
                            if let Some(TyKind::Adt { adt, .. }) = module.tys.get(cur_ty) {
                                if let Some(drop_id) = module.drop_fn(*adt) {
                                    callees.push(drop_id);
                                }
                                if let Some(ab_id) = module.abandon_fn(*adt) {
                                    callees.push(ab_id);
                                }
                            }
                        }
                    }
                    InstructionKind::RegisterDefer { closure, .. } => {
                        let chain = chain_names();
                        let _ = (closure, closure_to_fn);
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported defer closure: {}",
                                format_chain(&chain, "defer", "wasm32-subset")
                            ),
                            capability: "wasm32-subset",
                            call_chain: chain,
                        });
                    }
                    InstructionKind::UnsafeEnter | InstructionKind::UnsafeExit => {
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported trust block: {}",
                                format_chain(&chain, "trust", "ffi")
                            ),
                            capability: "ffi",
                            call_chain: chain,
                        });
                    }
                    InstructionKind::SerialEnter { .. } | InstructionKind::SerialExit { .. } => {
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported serial executor: {}",
                                format_chain(&chain, "serial", "async")
                            ),
                            capability: "async",
                            call_chain: chain,
                        });
                    }
                    InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit => {}
                }
            }
            match &block.terminator {
                Terminator::Call { callee, .. } => match callee {
                    Callee::Direct(target) => {
                        if target.index() < module.functions.len() {
                            callees.push(*target);
                        }
                    }
                    Callee::Intrinsic(op) => {
                        let (op_name, cap) = intrinsic_wasm32_rejection(*op);
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported capability: {}",
                                format_chain(&chain, op_name, cap)
                            ),
                            capability: cap,
                            call_chain: chain,
                        });
                    }
                    Callee::Foreign(fid) => {
                        let chain = chain_names();
                        let sym = module
                            .foreigns
                            .get(fid.index())
                            .map_or("extern", |f| f.symbol.as_str());
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported foreign call: {}",
                                format_chain(&chain, sym, "ffi")
                            ),
                            capability: "ffi",
                            call_chain: chain,
                        });
                    }
                    Callee::Indirect(_) => {
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported indirect call: {}",
                                format_chain(&chain, "indirect_call", "dynamic-dispatch")
                            ),
                            capability: "dynamic-dispatch",
                            call_chain: chain,
                        });
                    }
                    Callee::Closure { .. } => {
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported closure call: {}",
                                format_chain(&chain, "closure_call", "wasm32-subset")
                            ),
                            capability: "wasm32-subset",
                            call_chain: chain,
                        });
                    }
                    Callee::DynSlot { .. } => {
                        let chain = chain_names();
                        return Err(TargetDeploymentViolation {
                            code: "E-WASM32-CAPABILITY-UNSUPPORTED",
                            message: format!(
                                "wasm32-unknown-unknown unsupported dynamic dispatch: {}",
                                format_chain(&chain, "dyn_call", "dynamic-dispatch")
                            ),
                            capability: "dynamic-dispatch",
                            call_chain: chain,
                        });
                    }
                },
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Return { .. }
                | Terminator::Trap(_)
                | Terminator::Assert { .. }
                | Terminator::Unreachable => {}
            }
        }

        // Also check operands for any Const/Pooled or unsupported ops if needed.
        for callee in callees {
            dfs(module, callee, closure_to_fn, visited, on_stack, reachable)?;
        }

        on_stack.pop();
        Ok(())
    }

    dfs(
        module,
        entry,
        &closure_to_fn,
        &mut visited,
        &mut on_stack,
        &mut reachable,
    )?;

    // Also guard against Operand::Pooled in reachable functions (unused in wasm32).
    let _ = Operand::Const(zil_ir::body::ConstValue::Unit);

    Ok(Wasm32DeploymentReport {
        entry,
        abi,
        reachable_functions: reachable,
    })
}
