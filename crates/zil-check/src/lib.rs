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

    #[repr(align(64))]
    struct CachePadded<T>(T);

    struct CheckErrSlot {
        pos: usize,
        err: CheckError,
        used: u64,
        budget_at_start: u64,
    }

    const CHUNK: usize = 16;
    const UNCOMPUTED: u64 = u64::MAX;
    let n = ordered_ids.len();
    let shared_budget = CachePadded(AtomicU64::new(budget.steps));
    let any_failed = CachePadded(AtomicBool::new(false));
    let next_idx = CachePadded(AtomicUsize::new(0));
    let mut ok_used: Vec<u64> = vec![UNCOMPUTED; n];
    let mut first_err: Option<CheckErrSlot> = None;

    let run_worker = || -> (Vec<(usize, u64)>, Option<CheckErrSlot>) {
        let mut local_ok: Vec<(usize, u64)> = Vec::with_capacity((n / workers) + CHUNK);
        let mut local_err: Option<CheckErrSlot> = None;
        loop {
            if any_failed.0.load(Ordering::Relaxed) || is_cancelled() {
                break;
            }
            let start = next_idx.0.fetch_add(CHUNK, Ordering::Relaxed);
            if start >= n {
                break;
            }
            let end = (start + CHUNK).min(n);
            let mut avail = shared_budget.0.load(Ordering::Relaxed);
            if avail == 0 {
                break;
            }
            let mut chunk_used = 0u64;
            for (offset, &id) in ordered_ids[start..end].iter().enumerate() {
                if any_failed.0.load(Ordering::Relaxed) || is_cancelled() {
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
                let used = avail.saturating_sub(local_budget.steps);
                chunk_used = chunk_used.saturating_add(used);
                let budget_at_start = avail;
                avail = local_budget.steps;
                match result {
                    Ok(()) if used != UNCOMPUTED => {
                        local_ok.push((pos, used));
                    }
                    Ok(()) => {}
                    Err(err) => {
                        any_failed.0.store(true, Ordering::Relaxed);
                        if !matches!(err.kind, CheckErrorKind::Cancelled) {
                            local_err = Some(CheckErrSlot {
                                pos,
                                err,
                                used,
                                budget_at_start,
                            });
                        }
                        break;
                    }
                }
            }
            if chunk_used > 0 {
                let mut cur = shared_budget.0.load(Ordering::Relaxed);
                while let Err(next) = shared_budget.0.compare_exchange_weak(
                    cur,
                    cur.saturating_sub(chunk_used),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    cur = next;
                }
            }
        }
        (local_ok, local_err)
    };

    let merge_worker =
        |ok_used: &mut [u64],
         first_err: &mut Option<CheckErrSlot>,
         (local_ok, local_err): (Vec<(usize, u64)>, Option<CheckErrSlot>)| {
            for (pos, used) in local_ok {
                ok_used[pos] = used;
            }
            if let Some(cand) = local_err {
                let take = first_err.as_ref().is_none_or(|cur| cand.pos < cur.pos);
                if take {
                    *first_err = Some(cand);
                }
            }
        };

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker));
        }
        merge_worker(&mut ok_used, &mut first_err, run_worker());
        for handle in handles {
            if let Ok(out) = handle.join() {
                merge_worker(&mut ok_used, &mut first_err, out);
            }
        }
    });

    if is_cancelled() {
        return Err(cancelled_err());
    }

    // Deterministic replay in exact SCC order so the first failing function and
    // budget exhaustion match sequential execution bit-for-bit.
    for (pos, &id) in ordered_ids.iter().enumerate() {
        if is_cancelled() {
            return Err(cancelled_err());
        }
        let used = ok_used[pos];
        if used != UNCOMPUTED && used <= remaining.steps {
            remaining.steps -= used;
            continue;
        }
        if let Some(ref e) = first_err
            && e.pos == pos
        {
            if !matches!(e.err.kind, CheckErrorKind::ResourceLimit) && e.used <= remaining.steps {
                return Err(first_err.take().unwrap().err);
            }
            if matches!(e.err.kind, CheckErrorKind::ResourceLimit)
                && e.budget_at_start >= remaining.steps
            {
                return Err(first_err.take().unwrap().err);
            }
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
