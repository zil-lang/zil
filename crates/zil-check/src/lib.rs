//! Checker: the only authority. It never trusts a candidate conclusion; it
//! applies the semantic kernel once per operation and edge to the untrusted
//! certificate and discharges every obligation of
//! `spec/semantic-kernel.md` §6 that the implemented families cover.
#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

mod certificate;
mod contracts;
pub mod ct_original;
pub mod fidelity;
mod provenance;
pub mod scc;
mod structural;

pub use certificate::{
    CheckBudget, CheckError, CheckErrorKind, check_function, check_function_with_cancel,
};
pub use fidelity::{FidelityError, check_fidelity, check_fidelity_with_modules};
pub use scc::{CallScc, SccContractError, call_graph_sccs, validate_scc_contracts};
pub use zil_semantics::{
    ASYNC_GROUP_BYTES, ASYNC_IO_REACTOR_TABLES_BYTES, ASYNC_PARK_BUCKET_BYTES,
    ASYNC_PARK_BUCKETS_COUNT, ASYNC_RUNTIME_GLOBAL_TABLES_BYTES, ASYNC_RUNTIME_MISC_GLOBALS_BYTES,
    ASYNC_SCOPE_BYTES, ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES, ASYNC_TASK_HEADER_BOUNDED_BYTES,
    ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES, ASYNC_TASK_HEADER_NORMAL_BYTES,
    ASYNC_TIMER_SHARD_BYTES, ASYNC_TIMER_SHARDS_COUNT, ASYNC_WAIT_NODE_BYTES, ASYNC_WAKER_BYTES,
    ASYNC_WORKER_Q_BYTES, ASYNC_WORKER_QS_COUNT, AsyncDeploymentViolation,
    HOST_SCOPE_SLAB_HEADER_BYTES, HOST_SCOPE_SLAB_MAX_BYTES, HOST_SCOPE_SLAB_MIN_BYTES,
    NO_HEAP_TIMER_POOL_BYTES, Violation, ViolationKind, host_heterogeneous_scope_slabs_upper_bound,
    host_multi_scope_slabs_upper_bound, host_single_scope_slabs_bytes,
};

use std::sync::Arc;

use zil_base::{AsyncCapacityReport, AsyncDeploymentPolicy, CancellationToken};
use zil_ir::body::{Certificate, FnId, Module, Sigs};

use crate::contracts::check_contracts;
use crate::structural::{check_drop_bindings, check_dyn_impls};

/// A module whose every function passed the checker. The only constructors
/// are [`check_module`], [`check_module_shared`], and [`check_module_shared_with_cancel`];
/// the fields are private so no other crate can forge one.
#[derive(Debug)]
pub struct VerifiedModule {
    module: Arc<Module>,
}

impl VerifiedModule {
    pub fn module(&self) -> &Module {
        &self.module
    }

    /// Returns a read-only shared handle to the verified Body IR module.
    pub fn shared_module(&self) -> Arc<Module> {
        Arc::clone(&self.module)
    }
}

/// Independently verifies `module` against an active `AsyncDeploymentPolicy`
/// (`spec/async.md §10.3–§10.4`) directly from Body IR without trusting any
/// solver or frontend certificate.
pub fn check_async_deployment(
    module: &Module,
    policy: &AsyncDeploymentPolicy,
) -> Result<AsyncCapacityReport, AsyncDeploymentViolation> {
    zil_semantics::verify_async_deployment(module, policy)
}

/// Checks `certificate` against `module` and grants admission.
pub fn check_module(
    module: Module,
    certificate: &Certificate,
    budget: CheckBudget,
) -> Result<VerifiedModule, CheckError> {
    check_module_shared(Arc::new(module), certificate, budget)
}

/// Checks `certificate` against a shared read-only `Arc<Module>` and grants
/// admission without deep-cloning the module.
pub fn check_module_shared(
    module: Arc<Module>,
    certificate: &Certificate,
    budget: CheckBudget,
) -> Result<VerifiedModule, CheckError> {
    check_module_shared_with_cancel(module, certificate, budget, None)
}

/// Cancellation-aware variant of [`check_module_shared`].
///
/// Checks `cancel` at structural/contract boundaries, per function, and inside
/// block verification loops. Never returns [`VerifiedModule`] if cancelled.
pub fn check_module_shared_with_cancel(
    module: Arc<Module>,
    certificate: &Certificate,
    budget: CheckBudget,
    cancel: Option<&CancellationToken>,
) -> Result<VerifiedModule, CheckError> {
    let is_cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
    let cancelled_err = || CheckError {
        function: FnId(0),
        kind: CheckErrorKind::Cancelled,
    };
    if is_cancelled() {
        return Err(cancelled_err());
    }
    check_drop_bindings(&module)?;
    structural::check_abandon_bindings(&module)?;
    structural::check_linear_abandon_paths(&module)?;
    check_dyn_impls(&module)?;
    structural::check_unsafe_raw_pointer_ops(&module)?;
    structural::check_ghost_reserve_anchors(&module)?;
    if is_cancelled() {
        return Err(cancelled_err());
    }
    let sccs = validate_scc_contracts(&module).map_err(|e| CheckError {
        function: e.function,
        kind: CheckErrorKind::CertificateShape(e.reason),
    })?;
    let can_suspend = zil_semantics::verify_stackless_async_contracts(&module).map_err(
        |(function, reason)| CheckError {
            function,
            kind: CheckErrorKind::CertificateShape(reason),
        },
    )?;
    if is_cancelled() {
        return Err(cancelled_err());
    }
    check_contracts(&module, &can_suspend, budget)?;
    if is_cancelled() {
        return Err(cancelled_err());
    }
    let fn_sigs = module.fn_sigs();
    let return_summaries = zil_semantics::compute_return_summaries(&module);
    if is_cancelled() {
        return Err(cancelled_err());
    }
    if let Err((function, _field, _write)) =
        zil_semantics::verify_receiver_contracts(&module, &return_summaries)
    {
        return Err(CheckError {
            function,
            kind: CheckErrorKind::CertificateShape(
                "function body violates declared receiver field contract",
            ),
        });
    }
    if let Err((function, _region, _write, _place, _at)) =
        zil_semantics::verify_scope_access_contracts(&module)
    {
        return Err(CheckError {
            function,
            kind: CheckErrorKind::CertificateShape(
                "function or Drop cleanup violates declared scope access contract",
            ),
        });
    }
    if is_cancelled() {
        return Err(cancelled_err());
    }
    let sigs = Sigs {
        functions: &fn_sigs,
        foreigns: &module.foreigns,
        static_count: module.statics.len(),
        return_summaries: Some(&return_summaries),
    };
    let mut remaining = budget;
    if certificate.functions.len() != module.functions.len() {
        return Err(CheckError {
            function: FnId(0),
            kind: CheckErrorKind::CertificateShape("one function certificate per function"),
        });
    }
    for (i, cert) in certificate.functions.iter().enumerate() {
        let id = FnId::from_index(i);
        if cert.function != id {
            return Err(CheckError {
                function: id,
                kind: CheckErrorKind::CertificateShape("function certificates out of order"),
            });
        }
    }
    // Verify in reverse-topological SCC order (callees before callers, and
    // mutually recursive SCC members inductively against their declared contracts).
    let ordered_ids: Vec<FnId> = sccs
        .iter()
        .flat_map(|scc| scc.members.iter().copied())
        .collect();
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(ordered_ids.len().max(1));

    if workers <= 1 || ordered_ids.len() < 16 {
        for id in ordered_ids {
            if is_cancelled() {
                return Err(CheckError {
                    function: id,
                    kind: CheckErrorKind::Cancelled,
                });
            }
            let function = &module.functions[id.index()];
            let cert = &certificate.functions[id.index()];
            check_function_with_cancel(
                &function.body,
                &module.tys,
                sigs,
                id,
                cert,
                &mut remaining,
                cancel,
            )?;
        }
        if is_cancelled() {
            return Err(cancelled_err());
        }
        return Ok(VerifiedModule { module });
    }

    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    struct CheckSlot {
        result: Result<(), CheckError>,
        used: u64,
        budget_at_start: u64,
    }

    const CHUNK: usize = 16;
    let n = ordered_ids.len();
    let shared_budget = AtomicU64::new(budget.steps);
    let any_failed = AtomicBool::new(false);
    let next_idx = AtomicUsize::new(0);
    let mut slots: Vec<Option<CheckSlot>> = (0..n).map(|_| None).collect();

    let run_worker = || -> Vec<(usize, CheckSlot)> {
        let mut local_out: Vec<(usize, CheckSlot)> = Vec::with_capacity((n / workers) + CHUNK);
        loop {
            if any_failed.load(Ordering::Relaxed) || is_cancelled() {
                break;
            }
            let start = next_idx.fetch_add(CHUNK, Ordering::Relaxed);
            if start >= n {
                break;
            }
            let end = (start + CHUNK).min(n);
            let mut avail = shared_budget.load(Ordering::Relaxed);
            if avail == 0 {
                break;
            }
            let mut chunk_used = 0u64;
            for (offset, &id) in ordered_ids[start..end].iter().enumerate() {
                if any_failed.load(Ordering::Relaxed) || is_cancelled() {
                    break;
                }
                if avail == 0 {
                    break;
                }
                let pos = start + offset;
                let function = &module.functions[id.index()];
                let cert = &certificate.functions[id.index()];
                let mut local_budget = CheckBudget { steps: avail };
                let result = check_function_with_cancel(
                    &function.body,
                    &module.tys,
                    sigs,
                    id,
                    cert,
                    &mut local_budget,
                    cancel,
                );
                if matches!(
                    result,
                    Err(CheckError {
                        kind: CheckErrorKind::Cancelled,
                        ..
                    })
                ) {
                    any_failed.store(true, Ordering::Relaxed);
                    break;
                }
                let used = avail.saturating_sub(local_budget.steps);
                chunk_used = chunk_used.saturating_add(used);
                let budget_at_start = avail;
                avail = local_budget.steps;
                let failed = result.is_err();
                local_out.push((
                    pos,
                    CheckSlot {
                        result,
                        used,
                        budget_at_start,
                    },
                ));
                if failed {
                    any_failed.store(true, Ordering::Relaxed);
                    break;
                }
            }
            if chunk_used > 0 {
                let mut cur = shared_budget.load(Ordering::Relaxed);
                while let Err(next) = shared_budget.compare_exchange_weak(
                    cur,
                    cur.saturating_sub(chunk_used),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    cur = next;
                }
            }
        }
        local_out
    };

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker));
        }
        for (pos, slot) in run_worker() {
            slots[pos] = Some(slot);
        }
        for handle in handles {
            if let Ok(local_out) = handle.join() {
                for (pos, slot) in local_out {
                    slots[pos] = Some(slot);
                }
            }
        }
    });

    if is_cancelled() {
        return Err(cancelled_err());
    }

    // Deterministic replay in exact SCC order so the first failing function and
    // budget exhaustion match sequential execution bit-for-bit.
    for (pos, slot) in slots.into_iter().enumerate() {
        if is_cancelled() {
            return Err(cancelled_err());
        }
        let id = ordered_ids[pos];
        match slot {
            Some(CheckSlot {
                result: Ok(()),
                used,
                ..
            }) if used <= remaining.steps => {
                remaining.steps -= used;
            }
            Some(CheckSlot {
                result:
                    Err(
                        e @ CheckError {
                            kind: CheckErrorKind::Cancelled,
                            ..
                        },
                    ),
                ..
            }) => {
                return Err(e);
            }
            Some(CheckSlot {
                result: Err(e),
                used,
                ..
            }) if !matches!(e.kind, CheckErrorKind::ResourceLimit) && used <= remaining.steps => {
                return Err(e);
            }
            Some(CheckSlot {
                result: Err(e),
                budget_at_start,
                ..
            }) if matches!(e.kind, CheckErrorKind::ResourceLimit)
                && budget_at_start >= remaining.steps =>
            {
                return Err(e);
            }
            _ => {
                let function = &module.functions[id.index()];
                let cert = &certificate.functions[id.index()];
                check_function_with_cancel(
                    &function.body,
                    &module.tys,
                    sigs,
                    id,
                    cert,
                    &mut remaining,
                    cancel,
                )?;
            }
        }
    }
    if is_cancelled() {
        return Err(cancelled_err());
    }
    Ok(VerifiedModule { module })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_module_shared_preserves_arc_identity_and_immutability() {
        let mut shared = Arc::new(Module::default());
        let cert = Certificate {
            functions: Vec::new(),
        };
        let verified = check_module_shared(Arc::clone(&shared), &cert, CheckBudget { steps: 1000 })
            .expect("empty module verifies");
        assert!(
            Arc::ptr_eq(&shared, &verified.shared_module()),
            "VerifiedModule must share the exact verified Arc<Module> without cloning"
        );
        assert!(
            Arc::get_mut(&mut shared).is_none(),
            "caller must not obtain mutable access while VerifiedModule holds a strong Arc"
        );
    }
}
