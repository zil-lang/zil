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
pub use fidelity::{
    EntryResolveError, FidelityError, VerifiedEntryCandidate, VerifiedEntryTable, VerifiedFidelity,
    VerifiedWasmEntry, check_fidelity, check_fidelity_with_imports, check_fidelity_with_modules,
    verify_entries_with_fidelity, verify_fidelity_and_entries, verify_fidelity_shared,
    verify_fidelity_shared_with_imports,
};
pub use scc::{CallScc, SccContractError, call_graph_sccs, validate_scc_contracts};
pub use zil_semantics::{
    ASYNC_GROUP_BYTES, ASYNC_IO_REACTOR_TABLES_BYTES, ASYNC_PARK_BUCKET_BYTES,
    ASYNC_PARK_BUCKETS_COUNT, ASYNC_RUNTIME_GLOBAL_TABLES_BYTES, ASYNC_RUNTIME_MISC_GLOBALS_BYTES,
    ASYNC_SCOPE_BYTES, ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES, ASYNC_TASK_HEADER_BOUNDED_BYTES,
    ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES, ASYNC_TASK_HEADER_NORMAL_BYTES,
    ASYNC_TIMER_SHARD_BYTES, ASYNC_TIMER_SHARDS_COUNT, ASYNC_WAIT_NODE_BYTES, ASYNC_WAKER_BYTES,
    ASYNC_WORKER_Q_BYTES, ASYNC_WORKER_QS_COUNT, AsyncDeploymentViolation,
    HOST_SCOPE_SLAB_HEADER_BYTES, HOST_SCOPE_SLAB_MAX_BYTES, HOST_SCOPE_SLAB_MIN_BYTES,
    NO_HEAP_TIMER_POOL_BYTES, TargetDeploymentViolation, Violation, ViolationKind,
    Wasm32DeploymentReport, host_heterogeneous_scope_slabs_upper_bound,
    host_multi_scope_slabs_upper_bound, host_single_scope_slabs_bytes,
    verify_async_deployment_for_entry, verify_wasm32_deployment,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use zil_base::{
    AsyncCapacityReport, AsyncDeploymentPolicy, CancellationToken, ResolvedTarget, WasmAbiKind,
    WasmLinkConfig,
};
use zil_ir::body::{
    Certificate, ConstValue, FnId, InstructionKind, Module, ModuleTargetHeader, Operand, Rvalue,
    Sigs, Terminator,
};

use crate::contracts::check_contracts;
use crate::structural::{check_drop_bindings, check_dyn_impls};

static NEXT_VERIFIED_MODULE_SEAL: AtomicU64 = AtomicU64::new(1);

/// Unforgeable, process-unique identity token binding one [`VerifiedModule`]
/// snapshot to its independently derived [`VerifiedEntryTable`],
/// [`VerifiedWasmEntry`], and [`VerifiedWasmDeployment`].
///
/// The inner counter is private to `zil-check` and strictly monotonic, so no
/// external crate can forge a seal or transplant verified entries/deployments
/// across distinct verified modules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VerifiedModuleSeal(u64);

impl VerifiedModuleSeal {
    fn next() -> Self {
        Self(NEXT_VERIFIED_MODULE_SEAL.fetch_add(1, Ordering::Relaxed))
    }
}

/// A module whose every function passed the checker. The only constructors
/// are [`check_module`], [`check_module_shared`], [`check_module_shared_with_cancel`],
/// and their `*_for_target` variants; the fields are private so no other crate can forge one.
#[derive(Debug)]
pub struct VerifiedModule {
    module: Arc<Module>,
    seal: VerifiedModuleSeal,
}

impl VerifiedModule {
    pub fn module(&self) -> &Module {
        &self.module
    }

    /// Returns a read-only shared handle to the verified Body IR module.
    pub fn shared_module(&self) -> Arc<Module> {
        Arc::clone(&self.module)
    }

    /// Returns the immutable snapshot seal uniquely identifying this verified module instance.
    pub fn seal(&self) -> VerifiedModuleSeal {
        self.seal
    }
}

/// Sealed, target-deployment-verified Wasm32 entry and link specification bound
/// to one exact [`VerifiedModule`] snapshot.
///
/// Only constructible via [`check_wasm32_deployment`], which validates that the
/// [`VerifiedWasmEntry`] belongs to the same [`VerifiedModule`] and passes
/// independent Wasm32 capability and subset verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedWasmDeployment {
    module_seal: VerifiedModuleSeal,
    entry: VerifiedWasmEntry,
    link_config: WasmLinkConfig,
    report: Wasm32DeploymentReport,
}

impl VerifiedWasmDeployment {
    pub fn module_seal(&self) -> VerifiedModuleSeal {
        self.module_seal
    }

    pub fn belongs_to(&self, verified: &VerifiedModule) -> bool {
        self.module_seal == verified.seal()
            && self.entry.belongs_to(verified)
            && self.entry.target() == verified.module().target.target
            && self.entry.fn_id().index() < verified.module().functions.len()
    }

    pub fn entry(&self) -> &VerifiedWasmEntry {
        &self.entry
    }

    pub fn fn_id(&self) -> FnId {
        self.entry.fn_id()
    }

    pub fn entry_name(&self) -> &str {
        self.entry.name()
    }

    pub fn abi(&self) -> WasmAbiKind {
        self.entry.abi()
    }

    pub fn link_config(&self) -> WasmLinkConfig {
        self.link_config
    }

    pub fn report(&self) -> &Wasm32DeploymentReport {
        &self.report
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

/// Entry-aware variant of [`check_async_deployment`] rooted at a resolved entry `FnId`.
pub fn check_async_deployment_for_entry(
    module: &Module,
    policy: &AsyncDeploymentPolicy,
    entry: Option<FnId>,
) -> Result<AsyncCapacityReport, AsyncDeploymentViolation> {
    zil_semantics::verify_async_deployment_for_entry(module, policy, entry)
}

/// Independently verifies `wasm32-unknown-unknown` capability and language subset
/// obligations for a source-verified [`VerifiedWasmEntry`] bound to `verified`,
/// returning a sealed [`VerifiedWasmDeployment`] locked to the same snapshot.
pub fn check_wasm32_deployment(
    verified: &VerifiedModule,
    entry: &VerifiedWasmEntry,
    policy: &AsyncDeploymentPolicy,
) -> Result<VerifiedWasmDeployment, TargetDeploymentViolation> {
    if !entry.belongs_to(verified) || entry.target() != verified.module().target.target {
        return Err(TargetDeploymentViolation {
            code: "E-ENTRY-MODULE-MISMATCH",
            message: "verified wasm32 entry does not belong to the supplied verified module"
                .to_owned(),
            capability: "module-binding",
            call_chain: vec![entry.name().to_owned()],
        });
    }
    let report = zil_semantics::verify_wasm32_deployment(
        verified.module(),
        entry.fn_id(),
        entry.abi(),
        policy,
    )?;
    Ok(VerifiedWasmDeployment {
        module_seal: verified.seal(),
        entry: entry.clone(),
        link_config: WasmLinkConfig::default(),
        report,
    })
}

fn check_operand_const_widths(
    op: &Operand,
    pointer_bits: u32,
    fn_id: FnId,
) -> Result<(), CheckError> {
    if let Operand::Const(ConstValue::Int { ty, bits }) = op {
        let mask = ty.spec(pointer_bits).mask();
        if *bits & !mask != 0 {
            return Err(CheckError {
                function: fn_id,
                kind: CheckErrorKind::CertificateShape(
                    "integer constant bits exceed target pointer/integer width",
                ),
            });
        }
    }
    Ok(())
}

fn verify_module_target_and_const_widths(
    module: &Module,
    expected_target: ResolvedTarget,
) -> Result<(), CheckError> {
    let expected_header = ModuleTargetHeader::for_target(expected_target);
    if module.target != expected_header {
        return Err(CheckError {
            function: FnId(0),
            kind: CheckErrorKind::CertificateShape(
                "module target header disagrees with expected compilation target",
            ),
        });
    }
    let pw = expected_target.pointer_width().bits();
    for (idx, func) in module.functions.iter().enumerate() {
        let fn_id = FnId::from_index(idx);
        for block in &func.body.blocks {
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::Assign { value, .. } => match value {
                        Rvalue::Use(op)
                        | Rvalue::Unary { operand: op, .. }
                        | Rvalue::Convert { operand: op, .. }
                        | Rvalue::PtrCast { operand: op, .. }
                        | Rvalue::UnsizeDyn { operand: op, .. }
                        | Rvalue::ErrorUnion { value: op, .. } => {
                            check_operand_const_widths(op, pw, fn_id)?;
                        }
                        Rvalue::Binary { lhs, rhs, .. } => {
                            check_operand_const_widths(lhs, pw, fn_id)?;
                            check_operand_const_widths(rhs, pw, fn_id)?;
                        }
                        Rvalue::PtrAdd { ptr, count } => {
                            check_operand_const_widths(ptr, pw, fn_id)?;
                            check_operand_const_widths(count, pw, fn_id)?;
                        }
                        Rvalue::SliceRef { start, end, .. } => {
                            if let Some(op) = start {
                                check_operand_const_widths(op, pw, fn_id)?;
                            }
                            if let Some(op) = end {
                                check_operand_const_widths(op, pw, fn_id)?;
                            }
                        }
                        Rvalue::Aggregate { operands, .. } => {
                            for op in operands {
                                check_operand_const_widths(op, pw, fn_id)?;
                            }
                        }
                        Rvalue::Ref { .. }
                        | Rvalue::Reserve { .. }
                        | Rvalue::AddrOf { .. }
                        | Rvalue::Discriminant(_)
                        | Rvalue::ErrorArm(_)
                        | Rvalue::Len(_)
                        | Rvalue::FnRef(_)
                        | Rvalue::ForeignFnRef(_)
                        | Rvalue::StaticUtf(_) => {}
                    },
                    InstructionKind::Replace { value, .. } => {
                        check_operand_const_widths(value, pw, fn_id)?;
                    }
                    InstructionKind::RegisterDefer { closure, .. } => {
                        check_operand_const_widths(closure, pw, fn_id)?;
                    }
                    InstructionKind::Drop { .. }
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialEnter { .. }
                    | InstructionKind::SerialExit { .. } => {}
                }
            }
            match &block.terminator {
                Terminator::Switch { discr, .. } => {
                    check_operand_const_widths(discr, pw, fn_id)?;
                }
                Terminator::Call { args, .. } => {
                    for arg in args {
                        check_operand_const_widths(arg, pw, fn_id)?;
                    }
                }
                Terminator::Assert { cond, .. } => {
                    check_operand_const_widths(cond, pw, fn_id)?;
                }
                Terminator::Return { value } => {
                    check_operand_const_widths(value, pw, fn_id)?;
                }
                Terminator::Goto { .. } | Terminator::Trap(_) | Terminator::Unreachable => {}
            }
        }
    }
    Ok(())
}

/// Checks `certificate` against `module` and grants admission.
pub fn check_module(
    module: Module,
    certificate: &Certificate,
    budget: CheckBudget,
) -> Result<VerifiedModule, CheckError> {
    check_module_shared(Arc::new(module), certificate, budget)
}

/// Checks `certificate` against `module` for an explicit `expected_target`.
pub fn check_module_for_target(
    module: Module,
    certificate: &Certificate,
    expected_target: ResolvedTarget,
    budget: CheckBudget,
) -> Result<VerifiedModule, CheckError> {
    check_module_shared_for_target_with_cancel(
        Arc::new(module),
        certificate,
        expected_target,
        budget,
        None,
    )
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
pub fn check_module_shared_with_cancel(
    module: Arc<Module>,
    certificate: &Certificate,
    budget: CheckBudget,
    cancel: Option<&CancellationToken>,
) -> Result<VerifiedModule, CheckError> {
    let expected = module.target.target;
    check_module_shared_for_target_with_cancel(module, certificate, expected, budget, cancel)
}

/// Target-bound, cancellation-aware variant of [`check_module_shared`].
///
/// Independently validates that `module.target` and every integer constant
/// bit-width match `expected_target` (self-reported wire width never grants
/// authorization).
pub fn check_module_shared_for_target_with_cancel(
    module: Arc<Module>,
    certificate: &Certificate,
    expected_target: ResolvedTarget,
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
    verify_module_target_and_const_widths(&module, expected_target)?;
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

    run_parallel_module_check(&ordered_ids, workers, budget, cancel, |id, b| {
        let function = &module.functions[id.index()];
        let cert = &certificate.functions[id.index()];
        check_function_with_cancel(&function.body, &module.tys, sigs, id, cert, b, cancel)
    })?;
    Ok(VerifiedModule {
        module,
        seal: VerifiedModuleSeal::next(),
    })
}

fn run_parallel_module_check<F>(
    ordered_ids: &[FnId],
    workers: usize,
    budget: CheckBudget,
    cancel: Option<&CancellationToken>,
    check_fn: F,
) -> Result<(), CheckError>
where
    F: Fn(FnId, &mut CheckBudget) -> Result<(), CheckError> + Sync,
{
    let is_cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
    let cancelled_err = || CheckError {
        function: FnId(0),
        kind: CheckErrorKind::Cancelled,
    };
    let mut remaining = budget;

    if workers <= 1 || ordered_ids.len() < 16 {
        for &id in ordered_ids {
            if is_cancelled() {
                return Err(CheckError {
                    function: id,
                    kind: CheckErrorKind::Cancelled,
                });
            }
            check_fn(id, &mut remaining)?;
        }
        if is_cancelled() {
            return Err(cancelled_err());
        }
        return Ok(());
    }

    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    #[repr(align(64))]
    struct CachePadded<T>(T);

    struct CheckErrSlot {
        pos: usize,
        err: CheckError,
        used: u64,
        budget_at_start: u64,
    }

    struct AbortOnUnwind<'a> {
        flag: &'a AtomicBool,
        armed: bool,
    }

    impl Drop for AbortOnUnwind<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.flag.store(true, Ordering::Relaxed);
            }
        }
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
        let mut guard = AbortOnUnwind {
            flag: &any_failed.0,
            armed: true,
        };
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
                let mut local_budget = CheckBudget { steps: avail };
                let result = check_fn(id, &mut local_budget);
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
        guard.armed = false;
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

    let mut worker_panic: Option<Box<dyn Any + Send>> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(scope.spawn(run_worker));
        }
        merge_worker(&mut ok_used, &mut first_err, run_worker());
        for handle in handles {
            match handle.join() {
                Ok(out) => merge_worker(&mut ok_used, &mut first_err, out),
                Err(payload) => {
                    any_failed.0.store(true, Ordering::Relaxed);
                    if worker_panic.is_none() {
                        worker_panic = Some(payload);
                    }
                }
            }
        }
    });
    if let Some(payload) = worker_panic {
        std::panic::resume_unwind(payload);
    }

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
        check_fn(id, &mut remaining)?;
    }
    if is_cancelled() {
        return Err(cancelled_err());
    }
    Ok(())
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

    #[test]
    fn parallel_module_check_worker_panic_mid_chunk_never_accepts_unverified_remainder() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        const N: usize = 68;
        let ordered_ids: Vec<FnId> = (0..N).map(FnId::from_index).collect();
        for workers in [2usize, 6usize] {
            for round in 0..4 {
                let main_tid = std::thread::current().id();
                let worker_panicked = AtomicBool::new(false);
                let panicked_chunk_start = AtomicUsize::new(usize::MAX);
                let bad_item_checked = AtomicBool::new(false);

                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_parallel_module_check(
                        &ordered_ids,
                        workers,
                        CheckBudget { steps: 10_000 },
                        None,
                        |id, budget| {
                            let idx = id.index();
                            let is_main = std::thread::current().id() == main_tid;
                            if is_main && idx == 0 {
                                let deadline = Instant::now() + Duration::from_secs(2);
                                while !worker_panicked.load(Ordering::Acquire)
                                    && Instant::now() < deadline
                                {
                                    std::thread::yield_now();
                                }
                            }
                            if !is_main
                                && idx % 16 == 0
                                && !worker_panicked.swap(true, Ordering::AcqRel)
                            {
                                panicked_chunk_start.store(idx, Ordering::Release);
                                panic!("injected check_module worker panic at idx {idx}");
                            }
                            let pstart = panicked_chunk_start.load(Ordering::Acquire);
                            if pstart != usize::MAX && idx == pstart + 5 {
                                bad_item_checked.store(true, Ordering::Release);
                                return Err(CheckError {
                                    function: id,
                                    kind: CheckErrorKind::CertificateShape(
                                        "invalid cert in panicking chunk remainder",
                                    ),
                                });
                            }
                            budget.steps = budget.steps.saturating_sub(1);
                            Ok(())
                        },
                    )
                }));

                assert!(
                    worker_panicked.load(Ordering::Acquire),
                    "workers={workers} round={round}: spawned worker must execute and inject panic"
                );
                assert!(
                    !bad_item_checked.load(Ordering::Acquire),
                    "workers={workers} round={round}: error item in panicking worker's chunk tail must remain unverified"
                );
                assert!(
                    outcome.is_err(),
                    "workers={workers} round={round}: worker panic leaving unverified functions must never return Ok(())"
                );
            }
        }
    }

    #[test]
    fn parallel_module_check_preserves_order_budget_and_cancellation() {
        const N: usize = 68;
        let ordered_ids: Vec<FnId> = (0..N).map(FnId::from_index).collect();

        for workers in [2usize, 6usize] {
            // Exact budget boundary: 68 functions costing 1 step each.
            let ok = run_parallel_module_check(
                &ordered_ids,
                workers,
                CheckBudget { steps: N as u64 },
                None,
                |id, budget| {
                    budget.steps = budget.steps.checked_sub(1).ok_or(CheckError {
                        function: id,
                        kind: CheckErrorKind::ResourceLimit,
                    })?;
                    Ok(())
                },
            );
            assert!(
                ok.is_ok(),
                "exact budget {N} must succeed for workers={workers}"
            );

            let limit_err = run_parallel_module_check(
                &ordered_ids,
                workers,
                CheckBudget {
                    steps: (N - 1) as u64,
                },
                None,
                |id, budget| {
                    budget.steps = budget.steps.checked_sub(1).ok_or(CheckError {
                        function: id,
                        kind: CheckErrorKind::ResourceLimit,
                    })?;
                    Ok(())
                },
            )
            .expect_err("budget N-1 must hit ResourceLimit on last SCC function");
            assert_eq!(limit_err.function, FnId::from_index(N - 1));
            assert_eq!(limit_err.kind, CheckErrorKind::ResourceLimit);

            // Deterministic first-index error selection when later index also fails.
            let first_err = run_parallel_module_check(
                &ordered_ids,
                workers,
                CheckBudget { steps: 10_000 },
                None,
                |id, budget| {
                    budget.steps = budget.steps.saturating_sub(1);
                    if id == FnId(19) {
                        return Err(CheckError {
                            function: id,
                            kind: CheckErrorKind::UnknownPlace,
                        });
                    }
                    if id == FnId(51) {
                        return Err(CheckError {
                            function: id,
                            kind: CheckErrorKind::UnknownLoan,
                        });
                    }
                    Ok(())
                },
            )
            .expect_err("multiple failing functions must return lowest SCC-order error");
            assert_eq!(first_err.function, FnId(19));
            assert_eq!(first_err.kind, CheckErrorKind::UnknownPlace);

            // Cancellation stops and reports Cancelled.
            let token = CancellationToken::new();
            let cancel_err = run_parallel_module_check(
                &ordered_ids,
                workers,
                CheckBudget { steps: 10_000 },
                Some(&token),
                |id, budget| {
                    if id == FnId(20) {
                        token.cancel();
                        return Err(CheckError {
                            function: id,
                            kind: CheckErrorKind::Cancelled,
                        });
                    }
                    budget.steps = budget.steps.saturating_sub(1);
                    Ok(())
                },
            )
            .expect_err("cancelled parallel check must return Cancelled");
            assert_eq!(cancel_err.kind, CheckErrorKind::Cancelled);
        }
    }
}
