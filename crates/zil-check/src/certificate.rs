//! Certificate checking for one function.
//!
//! Obligations (`spec/semantic-kernel.md` §6) and where each is discharged:
//! 1. entry coverage — `entry_state ⊑ I(entry)` when the entry is certified;
//! 2. every transfer — kernel `instruction`/`terminator` from each start;
//! 3. every edge — `F_e(I_src) ⊑ I_dst` for certified targets; uncertified
//!    targets must have exactly one predecessor and inherit the state;
//! 4. exits — kernel exit obligations at every `Return`;
//! 5. unreachable — only infeasible edges (kernel semantics) skip a block;
//!    a reached `Unreachable` is a kernel violation;
//! 6. calls — callee signatures via OpSpec; summaries arrive with P4;
//! 7. regions — loan carriage is checked like every other fact (claims are
//!    resolved against the checker's own loan table); region contracts of
//!    calls arrive with P4.

use zil_base::CancellationToken;
use zil_ir::body::{
    BlockArithCert, BlockId, Body, FnId, FunctionCertificate, OpLocation, PlaceTypes, Sigs, TyKind,
    TyTable, type_place,
};
use zil_semantics::{Kernel, LinearIneq, MAX_LIN_FACTS, State, Violation};

const MAX_ARITH_CERTS_PER_FN: usize = 64;

#[derive(Clone, Copy, Debug)]
pub struct CheckBudget {
    pub steps: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckErrorKind {
    CertificateShape(&'static str),
    /// A claim names a place the body does not track.
    UnknownPlace,
    /// A loan claim names a location that creates no loan.
    UnknownLoan,
    DuplicateInvariant(BlockId),
    UnknownBlock(BlockId),
    /// A join point or re-entered block carries no invariant.
    MissingInvariant(BlockId),
    /// Initial state not covered by the entry invariant.
    EntryNotCovered,
    /// The state along an edge is not covered by the target invariant.
    EdgeNotCovered {
        from: BlockId,
        to: BlockId,
    },
    Violation(Violation),
    /// A malformed `impl Drop` binding.
    DropBinding(&'static str),
    /// An arithmetic refutation certificate failed independent TCB verification.
    InvalidArithCert(&'static str),
    ResourceLimit,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckError {
    pub function: FnId,
    pub kind: CheckErrorKind,
}

pub fn check_function(
    body: &Body,
    tys: &TyTable,
    sigs: Sigs<'_>,
    id: FnId,
    cert: &FunctionCertificate,
    budget: &mut CheckBudget,
) -> Result<(), CheckError> {
    check_function_with_cancel(body, tys, sigs, id, cert, budget, None)
}

pub fn check_function_with_cancel(
    body: &Body,
    tys: &TyTable,
    sigs: Sigs<'_>,
    id: FnId,
    cert: &FunctionCertificate,
    budget: &mut CheckBudget,
    cancel: Option<&CancellationToken>,
) -> Result<(), CheckError> {
    let err = |kind| CheckError { function: id, kind };
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(err(CheckErrorKind::Cancelled));
    }
    let role = sigs
        .functions
        .get(id.index())
        .map(|s| s.role)
        .unwrap_or(zil_ir::body::FnRole::Normal);
    let needs_lin =
        !cert.arith_certs.is_empty() || cert.invariants.iter().any(|inv| !inv.lin_facts.is_empty());
    let kernel = Kernel::new(body, tys, sigs)
        .with_role(role)
        .with_lin_facts(needs_lin);
    kernel
        .check_structure()
        .map_err(|v| err(CheckErrorKind::Violation(v)))?;
    let n = body.blocks.len();
    let mut charge = |units: u64| -> Result<(), CheckError> {
        budget.steps = budget
            .steps
            .checked_sub(units)
            .ok_or(err(CheckErrorKind::ResourceLimit))?;
        Ok(())
    };
    charge(cert.invariants.len() as u64)?;
    if cert.arith_certs.len() > MAX_ARITH_CERTS_PER_FN {
        return Err(err(CheckErrorKind::InvalidArithCert(
            "too many arithmetic certificates in function",
        )));
    }
    let arith_by_block: Vec<Vec<&BlockArithCert>> = if cert.arith_certs.is_empty() {
        Vec::new()
    } else {
        charge(cert.arith_certs.len() as u64)?;
        let mut grouped: Vec<Vec<&BlockArithCert>> = vec![Vec::new(); n];
        for ac in &cert.arith_certs {
            if ac.block.index() >= n {
                return Err(err(CheckErrorKind::UnknownBlock(ac.block)));
            }
            let max_inst = body.blocks[ac.block.index()].instructions.len() as u32;
            if ac.instruction > max_inst {
                return Err(err(CheckErrorKind::InvalidArithCert(
                    "arithmetic certificate instruction index out of bounds",
                )));
            }
            grouped[ac.block.index()].push(ac);
        }
        grouped
    };

    // Decode invariants into kernel states; unknown places are rejected.
    let mut invariant: Vec<Option<State>> = if cert.invariants.is_empty() {
        Vec::new()
    } else {
        vec![None; n]
    };
    for inv in &cert.invariants {
        if inv.block.index() >= n {
            return Err(err(CheckErrorKind::UnknownBlock(inv.block)));
        }
        if invariant[inv.block.index()].is_some() {
            return Err(err(CheckErrorKind::DuplicateInvariant(inv.block)));
        }
        charge(
            (inv.init.len()
                + inv.variants.len()
                + inv.tags.len()
                + inv.flags.len()
                + inv.loans.len()
                + inv.neq.len()
                + inv.lin_facts.len()
                + inv.loan_idx_fresh.len()
                + inv.scope_owners.len()
                + inv.ptr_scopes.len()
                + inv.field_ptr_scopes.len()
                + inv.empty_containers.len()
                + inv.live_scopes.len()
                + inv.merge_parents.len()) as u64,
        )?;
        let mut state = State::claims_base(&kernel.paths, body.locals.len(), kernel.loans.len());
        for claim in &inv.loans {
            if claim.holder.index() >= body.locals.len() {
                return Err(err(CheckErrorKind::UnknownPlace));
            }
            let id = kernel
                .loans
                .resolve(claim.origin)
                .ok_or(err(CheckErrorKind::UnknownLoan))?;
            if state.carries.of(claim.holder).contains(id) {
                return Err(err(CheckErrorKind::CertificateShape(
                    "duplicate loan claim",
                )));
            }
            state.carries.insert_loan(claim.holder, id);
        }
        for claim in &inv.init {
            let path = kernel
                .paths
                .lookup(&claim.place)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            state.init.set(path, claim.state);
        }
        let cx = body.cx(tys);
        for v in &inv.variants {
            type_place(&v.place, &cx).map_err(|_| err(CheckErrorKind::UnknownPlace))?;
            state.variants.insert(v.place.clone(), v.variant);
        }
        for t in &inv.tags {
            cx.local_ty(t.local)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            type_place(&t.place, &cx).map_err(|_| err(CheckErrorKind::UnknownPlace))?;
            state.tags.insert(t.local, t.place.clone());
        }
        for f in &inv.flags {
            // A flag claim must restate a declaration; the declaration is
            // validated by the structure check, the claim by the edges.
            if !body
                .drop_flags
                .iter()
                .any(|d| d.flag == f.flag && d.place == f.place)
            {
                return Err(err(CheckErrorKind::UnknownPlace));
            }
            state.flags.insert(f.flag, f.place.clone());
        }
        for n in &inv.neq {
            cx.local_ty(n.left)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            cx.local_ty(n.right)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            if n.left == n.right {
                return Err(err(CheckErrorKind::CertificateShape(
                    "reflexive inequality claim",
                )));
            }
            let pair = if n.left <= n.right {
                (n.left, n.right)
            } else {
                (n.right, n.left)
            };
            state.neq.insert(pair, ());
        }
        if inv.lin_facts.len() > MAX_LIN_FACTS {
            return Err(err(CheckErrorKind::InvalidArithCert(
                "invariant linear facts exceed limit",
            )));
        }
        let mut prev_lin: Option<LinearIneq> = None;
        for lf in &inv.lin_facts {
            let parsed = LinearIneq::from_claim(lf).ok_or(err(
                CheckErrorKind::InvalidArithCert("malformed linear inequality claim"),
            ))?;
            if let Some(prev) = &prev_lin
                && prev >= &parsed
            {
                return Err(err(CheckErrorKind::InvalidArithCert(
                    "invariant linear facts must be strictly sorted and unique",
                )));
            }
            for term in &parsed.terms {
                let ty = cx
                    .local_ty(term.local)
                    .ok_or(err(CheckErrorKind::UnknownPlace))?;
                if !matches!(tys.get(ty), Some(TyKind::Int(_))) {
                    return Err(err(CheckErrorKind::InvalidArithCert(
                        "linear inequality claim references non-integer local",
                    )));
                }
            }
            prev_lin = Some(parsed.clone());
            state.insert_lin_fact(parsed);
        }
        for claim in &inv.loan_idx_fresh {
            cx.local_ty(claim.index)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            let loan_id = kernel
                .loans
                .resolve(claim.loan)
                .ok_or(err(CheckErrorKind::UnknownLoan))?;
            let loan = kernel
                .loans
                .get(loan_id)
                .ok_or(err(CheckErrorKind::UnknownLoan))?;
            let matches_loan_idx = loan.vec_elem_index == Some(claim.index)
                || loan.place.index_locals().any(|l| l == claim.index);
            if !matches_loan_idx {
                return Err(err(CheckErrorKind::CertificateShape(
                    "loan index freshness claim does not match loan index",
                )));
            }
            if state.is_loan_idx_fresh(loan_id, claim.index) {
                return Err(err(CheckErrorKind::CertificateShape(
                    "duplicate loan index freshness claim",
                )));
            }
            state.insert_loan_idx_fresh(loan_id, claim.index);
        }
        for o in &inv.scope_owners {
            type_place(&o.place, &cx).map_err(|_| err(CheckErrorKind::UnknownPlace))?;
            state.scope_owners.insert(o.place.clone(), o.identity);
        }
        for p in &inv.ptr_scopes {
            cx.local_ty(p.holder)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            state.ptr_scopes.insert(p.holder, p.identity);
        }
        for fp in &inv.field_ptr_scopes {
            type_place(&fp.place, &cx).map_err(|_| err(CheckErrorKind::UnknownPlace))?;
            state.field_ptr_scopes.insert(fp.place.clone(), fp.identity);
        }
        for &local in &inv.empty_containers {
            cx.local_ty(local)
                .ok_or(err(CheckErrorKind::UnknownPlace))?;
            if state.ptr_scopes.get(&local).is_some() {
                return Err(err(CheckErrorKind::CertificateShape(
                    "local cannot be both empty_container and ptr_scope",
                )));
            }
            state.empty_containers.insert(local, ());
        }
        for &id in &inv.live_scopes {
            state.live_scopes.insert(id, ());
        }
        for m in &inv.merge_parents {
            state.merge_parents.insert(m.lane, m.parent);
        }
        invariant[inv.block.index()] = Some(state);
    }

    // Which blocks may inherit a state: exactly one predecessor, not the
    // entry re-entered by an edge.
    let mut pred_count = vec![0u8; n];
    for block in &body.blocks {
        for (_, target) in block.terminator.edges() {
            if let Some(slot) = pred_count.get_mut(target.index()) {
                *slot = slot.saturating_add(1);
            }
        }
    }
    let needs_invariant = |b: usize| pred_count[b] > 1 || (b == 0 && pred_count[0] > 0);
    let invariant_at = |b: usize| invariant.get(b).and_then(Option::as_ref);
    if n > 0 && needs_invariant(0) && invariant_at(0).is_none() {
        return Err(err(CheckErrorKind::MissingInvariant(BlockId(0))));
    }

    // Starts: the entry (from the initial state) and every certified block.
    let initial = kernel.entry_state();
    let mut work: Vec<(BlockId, State)> = Vec::with_capacity(1 + cert.invariants.len());
    match invariant_at(0) {
        Some(inv) => {
            if !initial.leq(inv) {
                return Err(err(CheckErrorKind::EntryNotCovered));
            }
        }
        None => work.push((BlockId(0), initial)),
    }
    for (b, inv) in invariant.iter().enumerate() {
        if let Some(s) = inv {
            work.push((BlockId::from_index(b), s.clone()));
        }
    }
    let mut visited = vec![false; n];
    let mut visits = 0u32;
    while let Some((b, mut state)) = work.pop() {
        visits = visits.wrapping_add(1);
        if (visits & 15) == 0 && cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(err(CheckErrorKind::Cancelled));
        }
        // Each uncertified block has one predecessor, so it is reached at
        // most once; a second visit means a malformed CFG reading.
        if visited[b.index()] {
            return Err(err(CheckErrorKind::CertificateShape("block reached twice")));
        }
        visited[b.index()] = true;
        let block = &body.blocks[b.index()];
        let block_certs: &[&BlockArithCert] = arith_by_block
            .get(b.index())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        charge(block.instructions.len() as u64 + 1)?;
        for (i, inst) in block.instructions.iter().enumerate() {
            if !block_certs.is_empty() {
                for ac in block_certs {
                    if ac.instruction == i as u32 {
                        let steps = kernel
                            .apply_arith_cert(&mut state, ac)
                            .map_err(|reason| err(CheckErrorKind::InvalidArithCert(reason)))?;
                        charge(steps)?;
                    }
                }
            }
            kernel
                .instruction(
                    &mut state,
                    &inst.kind,
                    OpLocation {
                        block: b,
                        instruction: Some(i as u32),
                    },
                )
                .map_err(|v| err(CheckErrorKind::Violation(v)))?;
        }
        if !block_certs.is_empty() {
            let term_idx = block.instructions.len() as u32;
            for ac in block_certs {
                if ac.instruction == term_idx {
                    let steps = kernel
                        .apply_arith_cert(&mut state, ac)
                        .map_err(|reason| err(CheckErrorKind::InvalidArithCert(reason)))?;
                    charge(steps)?;
                }
            }
        }
        let successors = kernel
            .terminator(
                state,
                &block.terminator,
                OpLocation {
                    block: b,
                    instruction: None,
                },
            )
            .map_err(|v| err(CheckErrorKind::Violation(v)))?;
        for (_, target, s) in successors {
            let Some(s) = s else { continue };
            match invariant_at(target.index()) {
                Some(inv) => {
                    charge(1)?;
                    if !s.leq(inv) {
                        return Err(err(CheckErrorKind::EdgeNotCovered {
                            from: b,
                            to: target,
                        }));
                    }
                }
                None => {
                    if needs_invariant(target.index()) {
                        return Err(err(CheckErrorKind::MissingInvariant(target)));
                    }
                    work.push((target, s));
                }
            }
        }
    }
    if !cert.arith_certs.is_empty() && cert.arith_certs.iter().any(|ac| !visited[ac.block.index()])
    {
        return Err(err(CheckErrorKind::InvalidArithCert(
            "arithmetic certificate targets unvisited block",
        )));
    }
    Ok(())
}
