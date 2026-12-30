//! Solver: iterates the semantic kernel to a fixpoint, produces the
//! certificate and complete diagnostics. Grants no authority: its output is
//! a candidate for `zil-check`.
#![forbid(unsafe_code)]
#![deny(clippy::wildcard_enum_match_arm)]

use zil_base::CancellationToken;
use zil_ir::body::{
    ArithGoal, BlockArithCert, BlockId, BlockInvariant, Body, Certificate, FlagClaim, FnId,
    FunctionCertificate, InitClaim, InstructionKind, LoanClaim, LoanIdxFreshClaim, LoanOrigin,
    Local, Module, NeqClaim, OpLocation, Place, PlaceInit, PtrScopeClaim, ScopeOwnerClaim, Sigs,
    TagClaim, VariantClaim,
};
use zil_semantics::{BitSet, Kernel, State, Violation};

/// Work budget: transfer applications across one request.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub steps: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SolveError {
    Violation {
        function: FnId,
        violation: Violation,
    },
    ResourceLimit {
        function: FnId,
    },
    Cancelled,
}

/// Opaque 32-byte key identifying a function's exact solver input closure.
pub type CertCacheKey = [u8; 32];

/// Untrusted candidate certificate cache consulted by [`solve_module_with_cache`].
/// Cached certificates grant ZERO safety authority and must always be verified
/// fresh by `zil-check`.
pub trait CertificateCache: Sync {
    fn get(&self, key: CertCacheKey) -> Option<FunctionCertificate>;
    fn put(&self, key: CertCacheKey, cert: &FunctionCertificate);
}

/// Seeds `cache` with candidate [`FunctionCertificate`] entries from an existing
/// verified `(module, cert)` snapshot.
pub fn seed_certificate_cache(module: &Module, cert: &Certificate, cache: &dyn CertificateCache) {
    let ty_fp = zil_ir::body::ty_table_fingerprint(&module.tys).0;
    let return_summaries = zil_semantics::compute_return_summaries(module);
    for (fi, fc) in cert.functions.iter().enumerate() {
        if fi < module.functions.len() {
            let key = zil_ir::body::function_solve_cache_key(module, fi, &ty_fp, &return_summaries);
            cache.put(key, fc);
        }
    }
}

/// Solves every function; the first failure of each function is reported.
pub fn solve_module(module: &Module, budget: Budget) -> Result<Certificate, Vec<SolveError>> {
    solve_module_with_cache(module, budget, None).map(|(cert, _)| cert)
}

/// Solves every function, optionally reusing candidate [`FunctionCertificate`]s
/// from `cache` for unchanged functions. Returns `(certificate, cache_hits)`.
pub fn solve_module_with_cache(
    module: &Module,
    budget: Budget,
    cache: Option<&dyn CertificateCache>,
) -> Result<(Certificate, usize), Vec<SolveError>> {
    solve_module_with_prebuilt_and_cache(module, budget, &[], cache)
}

/// Solves every function, optionally reusing pre-remapped candidate
/// [`FunctionCertificate`]s (`prebuilt[fn_idx]`) or `cache` entries for
/// unchanged functions. All candidate certificates remain untrusted and MUST
/// still be verified fresh by `zil-check`. Returns `(certificate, cache_hits)`.
pub fn solve_module_with_prebuilt_and_cache(
    module: &Module,
    budget: Budget,
    prebuilt: &[Option<FunctionCertificate>],
    cache: Option<&dyn CertificateCache>,
) -> Result<(Certificate, usize), Vec<SolveError>> {
    solve_module_with_prebuilt_cache_and_cancel(module, budget, prebuilt, cache, None)
}

/// Cancellation-aware variant of [`solve_module_with_prebuilt_and_cache`].
///
/// Checks `cancel` at stage boundaries, per function, and inside fixpoint loops.
/// Never commits partial certificates into `cache` when cancelled or failing.
pub fn solve_module_with_prebuilt_cache_and_cancel(
    module: &Module,
    budget: Budget,
    prebuilt: &[Option<FunctionCertificate>],
    cache: Option<&dyn CertificateCache>,
    cancel: Option<&CancellationToken>,
) -> Result<(Certificate, usize), Vec<SolveError>> {
    let is_cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }
    if let Err((function, reason)) = zil_semantics::check_dyn_impl_region_contract(module) {
        return Err(vec![SolveError::Violation {
            function,
            violation: Violation {
                at: OpLocation {
                    block: BlockId(0),
                    instruction: None,
                },
                kind: zil_semantics::ViolationKind::Constraint(
                    zil_ir::body::ConstraintError::Operator { reason },
                ),
            },
        }]);
    }
    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }
    let fn_sigs = module.fn_sigs();
    let return_summaries = zil_semantics::compute_return_summaries(module);
    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }
    if let Err((function, _field, _write)) =
        zil_semantics::verify_receiver_contracts(module, &return_summaries)
    {
        return Err(vec![SolveError::Violation {
            function,
            violation: Violation {
                at: OpLocation {
                    block: BlockId(0),
                    instruction: None,
                },
                kind: zil_semantics::ViolationKind::Constraint(
                    zil_ir::body::ConstraintError::Operator {
                        reason: "function body violates declared `with self{...}` field contract",
                    },
                ),
            },
        }]);
    }
    if let Err((function, _region, _write, _place, at)) =
        zil_semantics::verify_scope_access_contracts(module)
    {
        return Err(vec![SolveError::Violation {
            function,
            violation: Violation {
                at: at.unwrap_or(OpLocation {
                    block: BlockId(u32::MAX),
                    instruction: None,
                }),
                kind: zil_semantics::ViolationKind::Constraint(
                    zil_ir::body::ConstraintError::Operator {
                        reason: "function or Drop cleanup violates declared `with @...` scope contract",
                    },
                ),
            },
        }]);
    }
    if let Err((function, reason)) = zil_semantics::verify_stackless_async_contracts(module) {
        return Err(vec![SolveError::Violation {
            function,
            violation: Violation {
                at: OpLocation {
                    block: BlockId(0),
                    instruction: None,
                },
                kind: zil_semantics::ViolationKind::Constraint(
                    zil_ir::body::ConstraintError::Operator { reason },
                ),
            },
        }]);
    }
    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }
    let sigs = Sigs {
        functions: &fn_sigs,
        foreigns: &module.foreigns,
        static_count: module.statics.len(),
        return_summaries: Some(&return_summaries),
    };
    let ty_fp = cache.map(|_| zil_ir::body::ty_table_fingerprint(&module.tys).0);
    let n = module.functions.len();
    let workers = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(n.max(1));

    if workers <= 1 || n < 16 {
        let mut remaining = budget.steps;
        let mut certificate = Certificate::default();
        let mut errors = Vec::new();
        let mut cache_hits = 0usize;
        let mut pending_cache_puts: Vec<(CertCacheKey, usize)> = Vec::new();
        for (i, function) in module.functions.iter().enumerate() {
            if is_cancelled() {
                return Err(vec![SolveError::Cancelled]);
            }
            let id = FnId::from_index(i);
            if let Some(Some(pre)) = prebuilt.get(i) {
                let mut hit = pre.clone();
                hit.function = id;
                certificate.functions.push(hit);
                cache_hits += 1;
                continue;
            }
            let cache_key = cache.zip(ty_fp.as_ref()).map(|(_, fp)| {
                zil_ir::body::function_solve_cache_key(module, i, fp, &return_summaries)
            });
            if let (Some(c), Some(key)) = (cache, cache_key)
                && let Some(mut hit) = c.get(key)
            {
                hit.function = id;
                certificate.functions.push(hit);
                cache_hits += 1;
                continue;
            }
            let kernel =
                Kernel::new(&function.body, &module.tys, sigs).with_role(function.sig.role);
            match solve_function_with_cancel(&kernel, id, &mut remaining, cancel) {
                Ok(cert) => {
                    if let Some(key) = cache_key {
                        pending_cache_puts.push((key, certificate.functions.len()));
                    }
                    certificate.functions.push(cert);
                }
                Err(SolveError::Cancelled) => return Err(vec![SolveError::Cancelled]),
                Err(e) => {
                    let is_viol = matches!(e, SolveError::Violation { .. });
                    errors.push(e);
                    if is_viol && let Some(first) = errors.last().cloned() {
                        collect_additional_function_violations(
                            &kernel,
                            id,
                            &first,
                            &mut errors,
                            cancel,
                        );
                        if is_cancelled() {
                            return Err(vec![SolveError::Cancelled]);
                        }
                    }
                }
            }
        }
        if is_cancelled() {
            return Err(vec![SolveError::Cancelled]);
        }
        return if errors.is_empty() {
            if let Some(c) = cache {
                for (key, idx) in pending_cache_puts {
                    c.put(key, &certificate.functions[idx]);
                }
            }
            Ok((certificate, cache_hits))
        } else {
            Err(errors)
        };
    }

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    struct FnSlot {
        result: Result<FunctionCertificate, SolveError>,
        used: u64,
        budget_at_start: u64,
        from_cache: bool,
        cache_key: Option<CertCacheKey>,
    }

    let shared_budget = AtomicU64::new(budget.steps);
    let next_idx = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<FnSlot>>> = (0..n).map(|_| Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if is_cancelled() {
                        break;
                    }
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let id = FnId::from_index(i);
                    if let Some(Some(pre)) = prebuilt.get(i) {
                        let mut hit = pre.clone();
                        hit.function = id;
                        if let Ok(mut guard) = slots[i].lock() {
                            *guard = Some(FnSlot {
                                result: Ok(hit),
                                used: 0,
                                budget_at_start: budget.steps,
                                from_cache: true,
                                cache_key: None,
                            });
                        }
                        continue;
                    }
                    let cache_key = cache.zip(ty_fp.as_ref()).map(|(_, fp)| {
                        zil_ir::body::function_solve_cache_key(module, i, fp, &return_summaries)
                    });
                    if let (Some(c), Some(key)) = (cache, cache_key)
                        && let Some(mut hit) = c.get(key)
                    {
                        hit.function = id;
                        if let Ok(mut guard) = slots[i].lock() {
                            *guard = Some(FnSlot {
                                result: Ok(hit),
                                used: 0,
                                budget_at_start: budget.steps,
                                from_cache: true,
                                cache_key: None,
                            });
                        }
                        continue;
                    }
                    let avail = shared_budget.load(Ordering::Relaxed);
                    if avail == 0 {
                        break;
                    }
                    let kernel = Kernel::new(&module.functions[i].body, &module.tys, sigs)
                        .with_role(module.functions[i].sig.role);
                    let mut local_rem = avail;
                    let result = solve_function_with_cancel(&kernel, id, &mut local_rem, cancel);
                    if matches!(result, Err(SolveError::Cancelled)) {
                        break;
                    }
                    let used = avail.saturating_sub(local_rem);
                    let mut cur = shared_budget.load(Ordering::Relaxed);
                    while let Err(next) = shared_budget.compare_exchange_weak(
                        cur,
                        cur.saturating_sub(used),
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        cur = next;
                    }
                    if let Ok(mut guard) = slots[i].lock() {
                        *guard = Some(FnSlot {
                            result,
                            used,
                            budget_at_start: avail,
                            from_cache: false,
                            cache_key,
                        });
                    }
                }
            });
        }
    });

    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }

    // Deterministic replay in exact `FnId` order so certificates, diagnostics,
    // and budget exhaustion match sequential execution bit-for-bit.
    let mut remaining = budget.steps;
    let mut certificate = Certificate {
        functions: Vec::with_capacity(n),
    };
    let mut errors = Vec::new();
    let mut cache_hits = 0usize;
    let mut pending_cache_puts: Vec<(CertCacheKey, usize)> = Vec::new();
    for (i, slot_mutex) in slots.into_iter().enumerate() {
        if is_cancelled() {
            return Err(vec![SolveError::Cancelled]);
        }
        let id = FnId::from_index(i);
        let slot = slot_mutex.into_inner().ok().flatten();
        match slot {
            Some(FnSlot {
                result: Ok(cert),
                used,
                from_cache,
                cache_key,
                ..
            }) if used <= remaining => {
                remaining -= used;
                if from_cache {
                    cache_hits += 1;
                } else if let Some(key) = cache_key {
                    pending_cache_puts.push((key, certificate.functions.len()));
                }
                certificate.functions.push(cert);
            }
            Some(FnSlot {
                result: Err(SolveError::Cancelled),
                ..
            }) => {
                return Err(vec![SolveError::Cancelled]);
            }
            Some(FnSlot {
                result: Err(e @ SolveError::Violation { .. }),
                used,
                ..
            }) if used <= remaining => {
                remaining -= used;
                errors.push(e);
                if let Some(first) = errors.last().cloned() {
                    let kernel = Kernel::new(&module.functions[i].body, &module.tys, sigs)
                        .with_role(module.functions[i].sig.role);
                    collect_additional_function_violations(
                        &kernel,
                        id,
                        &first,
                        &mut errors,
                        cancel,
                    );
                    if is_cancelled() {
                        return Err(vec![SolveError::Cancelled]);
                    }
                }
            }
            Some(FnSlot {
                result: Err(SolveError::ResourceLimit { function }),
                budget_at_start,
                ..
            }) if budget_at_start >= remaining => {
                remaining = 0;
                errors.push(SolveError::ResourceLimit { function });
            }
            _ => {
                let kernel = Kernel::new(&module.functions[i].body, &module.tys, sigs)
                    .with_role(module.functions[i].sig.role);
                match solve_function_with_cancel(&kernel, id, &mut remaining, cancel) {
                    Ok(c) => {
                        if let Some(fp) = ty_fp.as_ref() {
                            let key = zil_ir::body::function_solve_cache_key(
                                module,
                                i,
                                fp,
                                &return_summaries,
                            );
                            pending_cache_puts.push((key, certificate.functions.len()));
                        }
                        certificate.functions.push(c);
                    }
                    Err(SolveError::Cancelled) => return Err(vec![SolveError::Cancelled]),
                    Err(e) => {
                        let is_viol = matches!(e, SolveError::Violation { .. });
                        errors.push(e);
                        if is_viol && let Some(first) = errors.last().cloned() {
                            collect_additional_function_violations(
                                &kernel,
                                id,
                                &first,
                                &mut errors,
                                cancel,
                            );
                            if is_cancelled() {
                                return Err(vec![SolveError::Cancelled]);
                            }
                        }
                    }
                }
            }
        }
    }
    if is_cancelled() {
        return Err(vec![SolveError::Cancelled]);
    }
    if errors.is_empty() {
        if let Some(c) = cache {
            for (key, idx) in pending_cache_puts {
                c.put(key, &certificate.functions[idx]);
            }
        }
        Ok((certificate, cache_hits))
    } else {
        Err(errors)
    }
}

fn violation_place(kind: &zil_semantics::ViolationKind) -> Option<Place> {
    use zil_semantics::ViolationKind;
    match kind {
        ViolationKind::Untracked { place }
        | ViolationKind::UseOfUninit { place }
        | ViolationKind::UseOfMaybeUninit { place }
        | ViolationKind::WriteIntoUninitParent { place }
        | ViolationKind::OverwriteLive { place }
        | ViolationKind::UnknownVariant { place, .. }
        | ViolationKind::LeakedObligation { place }
        | ViolationKind::LoanConflict { place, .. } => Some(place.clone()),
        ViolationKind::DropFlagDecl { flag, .. } => Some(Place::local(*flag)),
        ViolationKind::Constraint(_)
        | ViolationKind::ReachableUnreachable
        | ViolationKind::ReturnsLocalBorrow { .. }
        | ViolationKind::EscapingLocalBorrow { .. }
        | ViolationKind::RegionEscape { .. }
        | ViolationKind::Unspecified(_) => None,
    }
}

fn places_overlap(a: &Place, b: &Place) -> bool {
    a.root == b.root && !matches!(a.relation(b), zil_ir::body::PlaceRelation::Disjoint)
}

fn overlaps_any(place: &Place, reported: &[Place]) -> bool {
    reported.iter().any(|p| places_overlap(place, p))
}

fn push_unique_place(places: &mut Vec<Place>, place: Place) {
    if !places.contains(&place) {
        places.push(place);
    }
}

/// Cold diagnostic-only pass invoked ONLY after [`solve_function`] has already
/// rejected a function with [`SolveError::Violation`].
///
/// Discovers additional independent violations on disjoint places (including
/// disjoint fields of the same struct) within the same function without ever
/// altering the compiler's safety acceptance set.
#[cold]
#[inline(never)]
fn collect_additional_function_violations(
    kernel: &Kernel<'_>,
    id: FnId,
    first_err: &SolveError,
    errors: &mut Vec<SolveError>,
    cancel: Option<&CancellationToken>,
) {
    const MAX_EXTRA_PER_FN: usize = 7;
    const MAX_RECOVERY_STEPS: u64 = 4096;

    let is_cancelled = || cancel.is_some_and(CancellationToken::is_cancelled);
    if is_cancelled() {
        return;
    }

    let SolveError::Violation {
        violation: first, ..
    } = first_err
    else {
        return;
    };
    if kernel.check_structure().is_err() {
        return;
    }

    let mut reported_locs = std::collections::BTreeSet::new();
    let mut reported_places: Vec<Place> = Vec::new();
    reported_locs.insert(first.at);
    if let Some(place) = violation_place(&first.kind) {
        push_unique_place(&mut reported_places, place);
    }

    let body = kernel.body;
    // If a violation occurs while evaluating an instruction/terminator, suppress
    // cascading diagnostics on its destination place (`UseOfUninit`) and on any
    // operands it would have moved/dropped (`LeakedObligation`).
    let poison_failed_op_places = |loc: OpLocation, places: &mut Vec<Place>| {
        if let Some(blk) = body.blocks.get(loc.block.index()) {
            if let Some(idx) = loc.instruction {
                if let Some(inst) = blk.instructions.get(idx as usize) {
                    for acc in inst.kind.accesses() {
                        if matches!(
                            acc.access,
                            zil_ir::body::PlaceAccess::Init
                                | zil_ir::body::PlaceAccess::Move
                                | zil_ir::body::PlaceAccess::Drop
                                | zil_ir::body::PlaceAccess::CallClosure(
                                    zil_ir::body::ClosureCallMode::Once
                                )
                        ) {
                            push_unique_place(places, acc.place.as_ref().clone());
                        }
                    }
                }
            } else {
                for acc in blk.terminator.accesses() {
                    if matches!(
                        acc.access,
                        zil_ir::body::PlaceAccess::Init
                            | zil_ir::body::PlaceAccess::Move
                            | zil_ir::body::PlaceAccess::Drop
                            | zil_ir::body::PlaceAccess::CallClosure(
                                zil_ir::body::ClosureCallMode::Once
                            )
                    ) {
                        push_unique_place(places, acc.place.as_ref().clone());
                    }
                }
                if let zil_ir::body::Terminator::Call { dest, .. } = &blk.terminator {
                    push_unique_place(places, dest.clone());
                }
            }
        }
    };
    poison_failed_op_places(first.at, &mut reported_places);

    let loan_holder_already_reported = |kind: &zil_semantics::ViolationKind, places: &[Place]| {
        if let zil_semantics::ViolationKind::LoanConflict { loan, .. } = kind
            && let Some(blk) = body.blocks.get(loan.block.index())
            && let Some(idx) = loan.instruction
            && let Some(inst) = blk.instructions.get(idx as usize)
            && let InstructionKind::Assign { dest, .. } = &inst.kind
        {
            return overlaps_any(dest, places);
        }
        false
    };

    let (rpo_blocks, block_to_rpo) = compute_rpo(body);
    let mut entry: Vec<Option<State>> = vec![None; body.blocks.len()];
    if body.blocks.is_empty() {
        return;
    }
    entry[0] = Some(kernel.entry_state());
    let mut queued_rpo = BitSet::new(rpo_blocks.len());
    if !rpo_blocks.is_empty() {
        queued_rpo.insert(0);
    }

    let mut extra_found = 0usize;
    let mut steps = MAX_RECOVERY_STEPS;
    while let Some(rank) = queued_rpo.first_set() {
        if extra_found >= MAX_EXTRA_PER_FN || steps == 0 || is_cancelled() {
            break;
        }
        queued_rpo.remove(rank);
        let b = rpo_blocks[rank];
        let Some(mut state) = entry[b.index()].clone() else {
            continue;
        };
        let block = &body.blocks[b.index()];
        for (i, inst) in block.instructions.iter().enumerate() {
            if extra_found >= MAX_EXTRA_PER_FN || steps == 0 || is_cancelled() {
                break;
            }
            steps -= 1;
            let loc = OpLocation {
                block: b,
                instruction: Some(i as u32),
            };
            let pre = state.clone();
            if let Err(v) = kernel.instruction_with_lin_facts(&mut state, &inst.kind, loc, false) {
                // Restore pre-instruction state so independent places stay accurate,
                // and poison this instruction's destination/moved places against cascades.
                state = pre;
                let place = violation_place(&v.kind);
                let is_independent = !reported_locs.contains(&loc)
                    && place
                        .as_ref()
                        .is_none_or(|p| !overlaps_any(p, &reported_places))
                    && !loan_holder_already_reported(&v.kind, &reported_places);
                poison_failed_op_places(loc, &mut reported_places);
                if is_independent {
                    reported_locs.insert(loc);
                    if let Some(p) = place {
                        push_unique_place(&mut reported_places, p);
                    }
                    errors.push(SolveError::Violation {
                        function: id,
                        violation: v,
                    });
                    extra_found += 1;
                }
            }
        }
        if extra_found >= MAX_EXTRA_PER_FN || steps == 0 || is_cancelled() {
            break;
        }
        steps -= 1;
        let term_loc = OpLocation {
            block: b,
            instruction: None,
        };
        match kernel.terminator_with_lin_facts(state, &block.terminator, term_loc, false) {
            Ok(successors) => {
                for (_, target, s) in successors {
                    let Some(s) = s else { continue };
                    let slot = &mut entry[target.index()];
                    let changed = match slot {
                        None => {
                            *slot = Some(s);
                            true
                        }
                        Some(old) => old.join_with_changed(&s),
                    };
                    if changed {
                        let target_rank = block_to_rpo[target.index()];
                        if target_rank < rpo_blocks.len() {
                            queued_rpo.insert(target_rank);
                        }
                    }
                }
            }
            Err(v) => {
                let place = violation_place(&v.kind);
                let is_independent = !reported_locs.contains(&term_loc)
                    && place
                        .as_ref()
                        .is_none_or(|p| !overlaps_any(p, &reported_places))
                    && !loan_holder_already_reported(&v.kind, &reported_places);
                poison_failed_op_places(term_loc, &mut reported_places);
                if is_independent {
                    reported_locs.insert(term_loc);
                    if let Some(p) = place {
                        push_unique_place(&mut reported_places, p);
                    }
                    errors.push(SolveError::Violation {
                        function: id,
                        violation: v,
                    });
                    extra_found += 1;
                }
            }
        }
    }
}

/// Blocks whose entry state the certificate must state: join points and
/// any block (including the entry) reached by a back or side edge.
pub fn certified_blocks(body: &Body) -> Vec<bool> {
    let preds = body.predecessors();
    preds
        .iter()
        .enumerate()
        .map(|(i, p)| p.len() > 1 || (i == 0 && !p.is_empty()))
        .collect()
}

/// Reverse Post-Order numbering of blocks reachable from `BlockId(0)`.
/// Returns `(rpo_blocks, block_to_rpo)` where `rpo_blocks[rank]` is the block
/// at RPO rank `rank`.
fn compute_rpo(body: &Body) -> (Vec<BlockId>, Vec<usize>) {
    let n = body.blocks.len();
    let mut visited = vec![false; n];
    let mut postorder = Vec::with_capacity(n);
    if n > 0 {
        // Iterative DFS to avoid stack overflow on deep CFGs.
        let mut stack: Vec<(usize, usize, Vec<usize>)> = Vec::new();
        visited[0] = true;
        let succs0: Vec<usize> = body.blocks[0]
            .terminator
            .edges()
            .into_iter()
            .map(|(_, t)| t.index())
            .collect();
        stack.push((0, 0, succs0));
        while let Some((b, idx, succs)) = stack.last_mut() {
            if *idx < succs.len() {
                let next = succs[*idx];
                *idx += 1;
                if next < n && !visited[next] {
                    visited[next] = true;
                    let next_succs: Vec<usize> = body.blocks[next]
                        .terminator
                        .edges()
                        .into_iter()
                        .map(|(_, t)| t.index())
                        .collect();
                    stack.push((next, 0, next_succs));
                }
            } else {
                let finished = *b;
                stack.pop();
                postorder.push(BlockId::from_index(finished));
            }
        }
    }
    postorder.reverse();
    let mut block_to_rpo = vec![usize::MAX; n];
    for (rank, &blk) in postorder.iter().enumerate() {
        block_to_rpo[blk.index()] = rank;
    }
    (postorder, block_to_rpo)
}

pub fn solve_function(
    kernel: &Kernel<'_>,
    id: FnId,
    remaining: &mut u64,
) -> Result<FunctionCertificate, SolveError> {
    solve_function_with_cancel(kernel, id, remaining, None)
}

pub fn solve_function_with_cancel(
    kernel: &Kernel<'_>,
    id: FnId,
    remaining: &mut u64,
    cancel: Option<&CancellationToken>,
) -> Result<FunctionCertificate, SolveError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(SolveError::Cancelled);
    }
    let violation = |violation| SolveError::Violation {
        function: id,
        violation,
    };
    kernel.check_structure().map_err(violation)?;
    let body = kernel.body;
    let (rpo_blocks, block_to_rpo) = compute_rpo(body);

    // Pass 1 (fast path): ordinary solve with linear arithmetic tracking disabled.
    match solve_function_fast(kernel, id, &rpo_blocks, &block_to_rpo, remaining, cancel) {
        Ok(cert) => Ok(cert),
        Err(orig_err) => {
            let can_retry_arith = matches!(
                orig_err,
                SolveError::Violation {
                    violation: Violation {
                        kind: zil_semantics::ViolationKind::LoanConflict { .. },
                        ..
                    },
                    ..
                }
            ) && kernel.loans.has_index_separation_candidate();
            if !can_retry_arith {
                return Err(orig_err);
            }
            // Pass 2 (on-demand): clean re-solve from entry with checked linear facts
            // enabled, sharing the remaining budget. If Pass 2 still fails with a
            // violation, preserve the original Pass-1 diagnostic.
            match solve_function_with_lin_facts(
                kernel,
                id,
                &rpo_blocks,
                &block_to_rpo,
                remaining,
                cancel,
            ) {
                Ok(cert) => Ok(cert),
                Err(e @ (SolveError::ResourceLimit { .. } | SolveError::Cancelled)) => Err(e),
                Err(SolveError::Violation { .. }) => Err(orig_err),
            }
        }
    }
}

fn solve_function_fast(
    kernel: &Kernel<'_>,
    id: FnId,
    rpo_blocks: &[BlockId],
    block_to_rpo: &[usize],
    remaining: &mut u64,
    cancel: Option<&CancellationToken>,
) -> Result<FunctionCertificate, SolveError> {
    let violation = |violation| SolveError::Violation {
        function: id,
        violation,
    };
    let body = kernel.body;
    let mut entry: Vec<Option<State>> = vec![None; body.blocks.len()];
    entry[0] = Some(kernel.entry_state());
    let mut queued_rpo = BitSet::new(rpo_blocks.len());
    if !rpo_blocks.is_empty() {
        queued_rpo.insert(0);
    }
    let mut visits = 0u32;
    while let Some(rank) = queued_rpo.first_set() {
        visits = visits.wrapping_add(1);
        if (visits & 15) == 0 && cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(SolveError::Cancelled);
        }
        queued_rpo.remove(rank);
        let b = rpo_blocks[rank];
        let Some(mut state) = entry[b.index()].clone() else {
            continue;
        };
        let block = &body.blocks[b.index()];
        for (i, inst) in block.instructions.iter().enumerate() {
            *remaining = remaining
                .checked_sub(1)
                .ok_or(SolveError::ResourceLimit { function: id })?;
            kernel
                .instruction_with_lin_facts(
                    &mut state,
                    &inst.kind,
                    OpLocation {
                        block: b,
                        instruction: Some(i as u32),
                    },
                    false,
                )
                .map_err(violation)?;
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(SolveError::ResourceLimit { function: id })?;
        let successors = kernel
            .terminator_with_lin_facts(
                state,
                &block.terminator,
                OpLocation {
                    block: b,
                    instruction: None,
                },
                false,
            )
            .map_err(violation)?;
        for (_, target, s) in successors {
            let Some(s) = s else { continue };
            let slot = &mut entry[target.index()];
            let changed = match slot {
                None => {
                    *slot = Some(s);
                    true
                }
                Some(old) => old.join_with_changed(&s),
            };
            if changed {
                let target_rank = block_to_rpo[target.index()];
                if target_rank < rpo_blocks.len() {
                    queued_rpo.insert(target_rank);
                }
            }
        }
    }
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(SolveError::Cancelled);
    }
    let certified = certified_blocks(body);
    let invariants = entry
        .iter()
        .enumerate()
        .filter(|(i, s)| certified[*i] && s.is_some())
        .map(|(i, s)| {
            invariant(
                kernel,
                BlockId::from_index(i),
                s.as_ref().expect("filtered"),
            )
        })
        .collect();
    Ok(FunctionCertificate {
        function: id,
        invariants,
        arith_certs: Vec::new(),
    })
}

#[cold]
#[inline(never)]
fn solve_function_with_lin_facts(
    kernel: &Kernel<'_>,
    id: FnId,
    rpo_blocks: &[BlockId],
    block_to_rpo: &[usize],
    remaining: &mut u64,
    cancel: Option<&CancellationToken>,
) -> Result<FunctionCertificate, SolveError> {
    let violation = |violation| SolveError::Violation {
        function: id,
        violation,
    };
    let body = kernel.body;
    let mut entry: Vec<Option<State>> = vec![None; body.blocks.len()];
    entry[0] = Some(kernel.entry_state());
    let mut queued_rpo = BitSet::new(rpo_blocks.len());
    if !rpo_blocks.is_empty() {
        queued_rpo.insert(0);
    }
    let mut block_arith_certs: Vec<Vec<BlockArithCert>> = vec![Vec::new(); body.blocks.len()];
    let mut visits = 0u32;
    while let Some(rank) = queued_rpo.first_set() {
        visits = visits.wrapping_add(1);
        if (visits & 15) == 0 && cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(SolveError::Cancelled);
        }
        queued_rpo.remove(rank);
        let b = rpo_blocks[rank];
        let Some(mut state) = entry[b.index()].clone() else {
            continue;
        };
        // Replace any stale certificates from an earlier worklist visit of `b`.
        block_arith_certs[b.index()].clear();
        let block = &body.blocks[b.index()];
        for (i, inst) in block.instructions.iter().enumerate() {
            *remaining = remaining
                .checked_sub(1)
                .ok_or(SolveError::ResourceLimit { function: id })?;
            let loc = OpLocation {
                block: b,
                instruction: Some(i as u32),
            };
            let pre_state = state.has_lin_facts().then(|| state.clone());
            if let Err(v) = kernel.instruction_with_lin_facts(&mut state, &inst.kind, loc, true) {
                if let (
                    zil_semantics::ViolationKind::LoanConflict { place, loan },
                    Some(mut clean_state),
                ) = (&v.kind, pre_state)
                {
                    if try_synthesize_disjointness_certs(
                        kernel,
                        id,
                        &mut clean_state,
                        b,
                        i as u32,
                        place,
                        *loan,
                        Some(&inst.kind),
                        &mut block_arith_certs[b.index()],
                        remaining,
                    )? {
                        state = clean_state;
                        kernel
                            .instruction_with_lin_facts(&mut state, &inst.kind, loc, true)
                            .map_err(violation)?;
                    } else {
                        return Err(violation(v));
                    }
                } else {
                    return Err(violation(v));
                }
            }
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(SolveError::ResourceLimit { function: id })?;
        let term_loc = OpLocation {
            block: b,
            instruction: None,
        };
        let pre_term_state = state.has_lin_facts().then(|| state.clone());
        let successors =
            match kernel.terminator_with_lin_facts(state, &block.terminator, term_loc, true) {
                Ok(s) => s,
                Err(v) => {
                    if let (
                        zil_semantics::ViolationKind::LoanConflict { place, loan },
                        Some(mut clean_state),
                    ) = (&v.kind, pre_term_state)
                    {
                        if try_synthesize_disjointness_certs(
                            kernel,
                            id,
                            &mut clean_state,
                            b,
                            block.instructions.len() as u32,
                            place,
                            *loan,
                            None,
                            &mut block_arith_certs[b.index()],
                            remaining,
                        )? {
                            kernel
                                .terminator_with_lin_facts(
                                    clean_state,
                                    &block.terminator,
                                    term_loc,
                                    true,
                                )
                                .map_err(violation)?
                        } else {
                            return Err(violation(v));
                        }
                    } else {
                        return Err(violation(v));
                    }
                }
            };
        for (_, target, s) in successors {
            let Some(s) = s else { continue };
            let slot = &mut entry[target.index()];
            let changed = match slot {
                None => {
                    *slot = Some(s);
                    true
                }
                Some(old) => old.join_with_changed(&s),
            };
            if changed {
                let target_rank = block_to_rpo[target.index()];
                if target_rank < rpo_blocks.len() {
                    queued_rpo.insert(target_rank);
                }
            }
        }
    }
    let certified = certified_blocks(body);
    let invariants = entry
        .iter()
        .enumerate()
        .filter(|(i, s)| certified[*i] && s.is_some())
        .map(|(i, s)| {
            invariant(
                kernel,
                BlockId::from_index(i),
                s.as_ref().expect("filtered"),
            )
        })
        .collect();
    let mut arith_certs = Vec::new();
    for (bi, certs) in block_arith_certs.into_iter().enumerate() {
        if entry[bi].is_some() {
            arith_certs.extend(certs);
        }
    }
    Ok(FunctionCertificate {
        function: id,
        invariants,
        arith_certs,
    })
}

/// Lazily synthesizes `BlockArithCert` refutation witnesses for distinct integer
/// index pairs when a `LoanConflict` occurs in Pass 2 and checked linear facts
/// are in scope. Prioritizes the exact conflicting index locals first so emitted
/// certificates are minimal and never miss target pairs under the cap.
#[allow(clippy::too_many_arguments)]
fn try_synthesize_disjointness_certs(
    kernel: &Kernel<'_>,
    fn_id: FnId,
    state: &mut State,
    block: BlockId,
    instruction: u32,
    conflict_place: &Place,
    conflict_loan_loc: OpLocation,
    inst_kind: Option<&InstructionKind>,
    out_certs: &mut Vec<BlockArithCert>,
    remaining: &mut u64,
) -> Result<bool, SolveError> {
    let try_pair = |a: Local,
                    b: Local,
                    state: &mut State,
                    out_certs: &mut Vec<BlockArithCert>,
                    remaining: &mut u64|
     -> Result<bool, SolveError> {
        if a == b || out_certs.len() >= 32 {
            return Ok(false);
        }
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        if state.neq.get(&(lo, hi)).is_some() {
            return Ok(false);
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(SolveError::ResourceLimit { function: fn_id })?;
        let premises = state.sorted_lin_facts();
        let candidates = [
            ArithGoal::Lt {
                left: lo,
                right: hi,
            },
            ArithGoal::Lt {
                left: hi,
                right: lo,
            },
            ArithGoal::Neq {
                left: lo,
                right: hi,
            },
        ];
        for goal in candidates {
            if let Some(weights) = zil_semantics::synthesize_refutation(&premises, goal) {
                let cert = BlockArithCert {
                    block,
                    instruction,
                    goal,
                    weights,
                };
                if let Ok(steps) = kernel.apply_arith_cert(state, &cert) {
                    *remaining = remaining
                        .checked_sub(steps)
                        .ok_or(SolveError::ResourceLimit { function: fn_id })?;
                    out_certs.push(cert);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };

    // 1. Targeted priority pairs from the exact conflicting access & loan.
    let mut lhs_idxs: Vec<Local> = conflict_place.index_locals().collect();
    let created_loc = OpLocation {
        block,
        instruction: inst_kind.map(|_| instruction),
    };
    if let Some(idx) = kernel.loans.incoming_vec_elem_idx(created_loc) {
        lhs_idxs.push(idx);
    }
    let mut rhs_idxs: Vec<Local> = Vec::new();
    if let Some(lid) = kernel.loans.resolve(LoanOrigin::At(conflict_loan_loc))
        && let Some(loan) = kernel.loans.get(lid)
    {
        if let Some(idx) = loan.vec_elem_index {
            rhs_idxs.push(idx);
        }
        rhs_idxs.extend(loan.place.index_locals());
    }
    let mut priority_pairs: Vec<(Local, Local)> = Vec::new();
    for &a in &lhs_idxs {
        for &b in &rhs_idxs {
            if a != b {
                let pair = if a <= b { (a, b) } else { (b, a) };
                if !priority_pairs.contains(&pair) {
                    priority_pairs.push(pair);
                }
            }
        }
    }
    if let Some(InstructionKind::Swap { left, right }) = inst_kind {
        for a in left.index_locals() {
            for b in right.index_locals() {
                if a != b {
                    let pair = if a <= b { (a, b) } else { (b, a) };
                    if !priority_pairs.contains(&pair) {
                        priority_pairs.push(pair);
                    }
                }
            }
        }
    }

    let mut derived_any = false;
    for (a, b) in priority_pairs {
        if try_pair(a, b, state, out_certs, remaining)? {
            derived_any = true;
        }
    }
    if derived_any {
        return Ok(true);
    }

    // 2. Fallback: bounded scan over distinct integer locals appearing in `state.arith`.
    let mut locals: Vec<Local> = Vec::new();
    if let Some(aux) = state.arith.as_deref() {
        for (lf, _) in aux.lin_facts.iter() {
            for t in &lf.terms {
                if !locals.contains(&t.local) {
                    locals.push(t.local);
                }
            }
        }
    }
    locals.sort();
    let mut added_here = 0usize;
    for ai in 0..locals.len() {
        for bi in (ai + 1)..locals.len() {
            if added_here >= 8 || out_certs.len() >= 32 {
                return Ok(derived_any);
            }
            if try_pair(locals[ai], locals[bi], state, out_certs, remaining)? {
                derived_any = true;
                added_here += 1;
            }
        }
    }
    Ok(derived_any)
}

/// Renders a kernel state as claims over IR places. `Maybe` is the default
/// for unmentioned places and is omitted.
pub fn invariant(kernel: &Kernel<'_>, block: BlockId, state: &State) -> BlockInvariant {
    let mut init = Vec::new();
    for i in 0..kernel.paths.len() {
        let path = zil_semantics::PathId(i as u32);
        let claim = state.init.claim(path);
        match claim {
            InitClaim::Init | InitClaim::Uninit => init.push(PlaceInit {
                place: kernel.paths.place(path).clone(),
                state: claim,
            }),
            InitClaim::Maybe => {}
        }
    }
    let (lin_facts, loan_idx_fresh) = if state.arith.is_some() {
        (
            state
                .sorted_lin_facts()
                .into_iter()
                .map(|f| f.to_claim())
                .collect(),
            state
                .loan_idx_fresh_entries()
                .into_iter()
                .map(|(loan_id, idx)| LoanIdxFreshClaim {
                    loan: kernel.loans.origin(loan_id),
                    index: idx,
                })
                .collect(),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    BlockInvariant {
        block,
        init,
        variants: state
            .variants
            .iter()
            .map(|(p, v)| VariantClaim {
                place: p.clone(),
                variant: *v,
            })
            .collect(),
        tags: state
            .tags
            .iter()
            .map(|(l, p)| TagClaim {
                local: *l,
                place: p.clone(),
            })
            .collect(),
        flags: state
            .flags
            .iter()
            .map(|(l, p)| FlagClaim {
                flag: *l,
                place: p.clone(),
            })
            .collect(),
        loans: (0..state.carries.locals())
            .flat_map(|l| {
                let holder = Local::from_index(l);
                state.carries.of(holder).iter().map(move |id| LoanClaim {
                    holder,
                    origin: kernel.loans.origin(id),
                })
            })
            .collect(),
        neq: state
            .neq
            .iter()
            .map(|((left, right), _)| NeqClaim {
                left: *left,
                right: *right,
            })
            .collect(),
        lin_facts,
        loan_idx_fresh,
        scope_owners: state
            .scope_owners
            .iter()
            .map(|(p, id)| ScopeOwnerClaim {
                place: p.clone(),
                identity: *id,
            })
            .collect(),
        ptr_scopes: state
            .ptr_scopes
            .iter()
            .map(|(l, id)| PtrScopeClaim {
                holder: *l,
                identity: *id,
            })
            .collect(),
        field_ptr_scopes: state
            .field_ptr_scopes
            .iter()
            .map(|(p, id)| ScopeOwnerClaim {
                place: p.clone(),
                identity: *id,
            })
            .collect(),
        empty_containers: state.empty_containers.iter().map(|(l, _)| *l).collect(),
        live_scopes: state.live_scopes.iter().map(|(id, _)| *id).collect(),
        merge_parents: state
            .merge_parents
            .iter()
            .map(|(lane, parent)| zil_ir::body::MergeParentClaim {
                lane: *lane,
                parent: *parent,
            })
            .collect(),
    }
}
