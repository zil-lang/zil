//! Loan rules of the kernel: conflicts between accesses and live loans,
//! flow of loans into written storage, escapes, and liveness pruning.
//!
//! Model (`spec/semantic-kernel.md` §5): each local carries the set of loans
//! its value may keep alive; `EXTERNAL` stands for storage outside the frame.
//! A loan is live while a kept local carries it, where kept = live locals
//! closed under "borrowed by a kept local's loan" (reading through a live
//! address reaches the borrowed local's own loans). Cross-root aliasing is
//! never assumed: storage reached through an address is related to locals
//! only by the loans that address carries, and every loan creation is
//! checked against all live loans.

use crate::loans::{EXTERNAL, LoanKind};
use crate::state::{BitSet, State};
use crate::transfer::{Kernel, ViolationKind};
use zil_ir::body::{
    EdgeKind, InstructionKind, Local, Mutability, OpLocation, OperandRole, Place, PlaceAccess,
    PlaceRelation, PlaceRoot, Projection, Region, Rvalue, Terminator, TyId, TyKind, TyTable,
    type_place,
};

/// Effects of one instruction on carried loans, computed from the state
/// before the instruction consumes its operands.
pub(crate) enum Flow {
    Write {
        place: Place,
        loans: BitSet,
        field_loans: Option<Vec<BitSet>>,
    },
    /// A writing loan was created: facts about the place no longer hold.
    KillFacts(Place),
}

/// Loans carried by the operands of a terminator.
pub(crate) struct TermFlows {
    loans: BitSet,
    /// Loans carried strictly by non-closure operands (independent of any closure
    /// argument passed to the same call).
    non_closure_loans: BitSet,
    /// Loans that flow into the destination of a `Call` according to its region
    /// contract (equals `loans` when the callee has no region parameters).
    pub(crate) ret_loans: BitSet,
    /// Optional per-field loan breakdown for a closure returned by a `Call`.
    ret_field_loans: Option<Vec<BitSet>>,
    /// Some verified-storing (or opaque) operand grants a callee write access
    /// to external storage that can hold addresses.
    external_store: bool,
    /// Some operand grants signature-level write access to external storage
    /// (checked against `non_closure_loans` regardless of unrelated closures).
    external_store_uncond: bool,
}

fn deref_count(place: &Place) -> usize {
    place
        .projections
        .iter()
        .filter(|p| matches!(p, Projection::Deref | Projection::CompactDeref(_)))
        .count()
}

/// Whether `a` and `b` are proven disjoint in `state` when both places are
/// evaluated at the same program point (e.g., `Swap(a, b)`), combining structural
/// disjointness (`Place::relation`) with flow-sensitive guarded index
/// inequalities (`i != j`, `i < j`, etc., `zil_scope.md §12 L508–L509`).
/// Any `Projection::Deref` or `CompactDeref` after the differing `Index` prevents proving
/// disjointness because distinct element slots may hold aliasing references.
pub(crate) fn places_disjoint_in_state(state: &State, a: &Place, b: &Place) -> bool {
    places_disjoint_inner(state, a, None, b)
}

/// Whether incoming access place `access_place` and live loan place `loan_place`
/// (from loan `loan_id`) are proven disjoint in `state`.
///
/// Unlike same-point `places_disjoint_in_state`, proving disjointness through
/// `Projection::Index(ib)` of an existing loan additionally requires
/// `state.is_loan_idx_fresh(loan_id, ib)` so mutating `ib` after loan creation
/// can never falsely prove disjointness against a newly established `neq`.
pub(crate) fn places_disjoint_for_loan(
    state: &State,
    access_place: &Place,
    loan_id: usize,
    loan_place: &Place,
) -> bool {
    places_disjoint_inner(state, access_place, Some(loan_id), loan_place)
}

fn places_disjoint_inner(state: &State, a: &Place, loan_id: Option<usize>, b: &Place) -> bool {
    if a.relation(b) == PlaceRelation::Disjoint {
        return true;
    }
    if a.root != b.root || state.neq.is_empty() {
        return false;
    }
    for (idx, (pa, pb)) in a.projections.iter().zip(&b.projections).enumerate() {
        if pa == pb {
            continue;
        }
        if let (Projection::Index(ia), Projection::Index(ib)) = (pa, pb)
            && ia != ib
        {
            if let Some(lid) = loan_id
                && !state.is_loan_idx_fresh(lid, *ib)
            {
                return false;
            }
            let pair = if *ia <= *ib { (*ia, *ib) } else { (*ib, *ia) };
            if state.neq.get(&pair).is_some()
                && !a.projections[idx + 1..]
                    .iter()
                    .any(|p| matches!(p, Projection::Deref | Projection::CompactDeref(_)))
                && !b.projections[idx + 1..]
                    .iter()
                    .any(|p| matches!(p, Projection::Deref | Projection::CompactDeref(_)))
            {
                return true;
            }
        }
        return false;
    }
    false
}

/// Whether an access conflicts with a live loan of `kind` on overlapping
/// storage. Exhaustive in the access kind.
fn conflicts(access: PlaceAccess, kind: LoanKind, allow_reserved_pool_mut: bool) -> bool {
    match kind {
        LoanKind::Shared | LoanKind::Exclusive => match access {
            PlaceAccess::AddrOf { .. } => false,
            PlaceAccess::Copy
            | PlaceAccess::InspectLen
            | PlaceAccess::Borrow(Mutability::Shared)
            | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Shared) => {
                kind == LoanKind::Exclusive
            }
            // A tag read establishes facts; any writer could falsify them.
            PlaceAccess::InspectTag => kind.writes(),
            PlaceAccess::Move
            | PlaceAccess::Drop
            | PlaceAccess::Init
            | PlaceAccess::ReplaceInstance
            | PlaceAccess::Borrow(Mutability::Exclusive)
            | PlaceAccess::CallClosure(
                zil_ir::body::ClosureCallMode::Mut | zil_ir::body::ClosureCallMode::Once,
            ) => true,
        },
        LoanKind::Reserved => match access {
            // A ghost reservation protects receiver/callee storage identity across
            // argument evaluation without blocking reads, nested `Fn~` invocations,
            // or single-use `Pool` slot mutations. Overwrites, moves, drops, swaps,
            // consuming `Fn` calls, and general exclusive borrows are rejected.
            PlaceAccess::AddrOf { .. }
            | PlaceAccess::Copy
            | PlaceAccess::InspectLen
            | PlaceAccess::InspectTag
            | PlaceAccess::Borrow(Mutability::Shared)
            | PlaceAccess::CallClosure(
                zil_ir::body::ClosureCallMode::Shared | zil_ir::body::ClosureCallMode::Mut,
            ) => false,
            PlaceAccess::Borrow(Mutability::Exclusive) => !allow_reserved_pool_mut,
            PlaceAccess::Move
            | PlaceAccess::Drop
            | PlaceAccess::Init
            | PlaceAccess::ReplaceInstance
            | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Once) => true,
        },
    }
}

/// Operand reads whose value flows into the result.
fn flows_value(role: OperandRole, access: PlaceAccess) -> bool {
    let reads = match access {
        PlaceAccess::Copy | PlaceAccess::Move | PlaceAccess::CallClosure(_) => true,
        PlaceAccess::Init
        | PlaceAccess::Borrow(_)
        | PlaceAccess::AddrOf { .. }
        | PlaceAccess::Drop
        | PlaceAccess::ReplaceInstance
        | PlaceAccess::InspectTag
        | PlaceAccess::InspectLen => false,
    };
    let carries = match role {
        OperandRole::Index
        | OperandRole::Discriminant
        | OperandRole::Condition
        | OperandRole::Target
        | OperandRole::ReplacedOld => false,
        OperandRole::Value
        | OperandRole::Component(_)
        | OperandRole::Lhs
        | OperandRole::Rhs
        | OperandRole::Arg(_)
        | OperandRole::Callee
        | OperandRole::ReturnValue
        | OperandRole::DeferClosure => true,
    };
    reads && carries
}

impl Kernel<'_> {
    pub(crate) fn external(&self) -> BitSet {
        let mut b = BitSet::new(self.loans.len());
        b.insert(EXTERNAL);
        b
    }

    fn empty_loans(&self) -> BitSet {
        BitSet::new(self.loans.len())
    }

    pub(crate) fn local_holds_address(&self, local: Local) -> bool {
        self.body
            .locals
            .get(local.index())
            .is_none_or(|d| self.tys.holds_address(d.ty))
    }

    fn place_holds_address(&self, place: &Place) -> bool {
        type_place(place, &self.body.cx(self.tys)).map_or(true, |t| self.tys.holds_address(t.ty()))
    }

    fn place_may_store_address(&self, place: &Place) -> bool {
        type_place(place, &self.body.cx(self.tys))
            .map_or(true, |t| self.tys.may_store_address(t.ty()))
    }

    fn place_is_closure_arg(&self, place: &Place) -> bool {
        type_place(place, &self.body.cx(self.tys))
            .ok()
            .is_some_and(|t| {
                let mut inner = t.ty();
                while let Some(zil_ir::body::TyKind::Ref { pointee, .. }) = self.tys.get(inner) {
                    inner = *pointee;
                }
                matches!(
                    self.tys.get(inner),
                    Some(zil_ir::body::TyKind::Closure { .. })
                )
            })
    }

    /// Loans directly held by storage rooted at `root`.
    fn direct(&self, state: &State, root: PlaceRoot) -> BitSet {
        match root {
            PlaceRoot::Local(l) => state
                .carries
                .get(l)
                .cloned()
                .unwrap_or_else(|| self.external()),
            PlaceRoot::Capture(c) => {
                let Some(&cap_ty) = self.body.captures.get(c as usize) else {
                    return self.external();
                };
                if !self.tys.holds_address(cap_ty) {
                    return self.empty_loans();
                }
                let regions = self.tys.regions_in(cap_ty);
                if regions.is_empty() {
                    self.external()
                } else {
                    let outer_is_named_ref = matches!(
                        self.tys.get(cap_ty),
                        Some(zil_ir::body::TyKind::Ref {
                            region: zil_ir::body::Region::Param(_),
                            ..
                        })
                    );
                    let mut set = self.empty_loans();
                    if !outer_is_named_ref && self.tys.has_unannotated_ref(cap_ty) {
                        set.insert(EXTERNAL);
                    }
                    for r in regions {
                        if let Some(id) = self.loans.region_loan(r) {
                            set.insert(id);
                        }
                    }
                    set
                }
            }
        }
    }

    /// Every loan reachable from `set` by following borrowed storage.
    fn close(&self, state: &State, set: &BitSet) -> BitSet {
        let mut out = set.clone();
        let mut work: Vec<usize> = set.iter().collect();
        while let Some(id) = work.pop() {
            let Some(loan) = self.loans.get(id) else {
                continue;
            };
            for more in self.direct(state, loan.place.root).iter() {
                if let Some(dr) = loan.deref_region
                    && (more == EXTERNAL || self.loans.loan_region(more).is_some_and(|r| r != dr))
                {
                    continue;
                }
                if !out.contains(more) {
                    out.insert(more);
                    work.push(more);
                }
            }
        }
        out
    }

    pub(crate) fn reach(&self, state: &State, root: PlaceRoot) -> BitSet {
        self.close(state, &self.direct(state, root))
    }

    /// Loans reachable from `set` along mutation-capable edges only.
    ///
    /// A `LoanKind::Shared` loan stored inside a container (e.g. an external
    /// shared reference `i32^` pushed into `Vec<(Block@lane, i32^)>`) grants
    /// read-only access to its referent and cannot be structurally mutated via
    /// an exclusive borrow of the container itself. Excluding `Shared` loans
    /// prevents false conflicts when inserting multiple shared references to
    /// the same external source into one container, while keeping every
    /// exclusive container/reborrow target and every exclusive element borrow
    /// in the mutated set.
    fn close_mutated(&self, state: &State, set: &BitSet) -> BitSet {
        let mut out = self.empty_loans();
        let mut work: Vec<usize> = Vec::new();
        for id in set.iter() {
            if self
                .loans
                .get(id)
                .is_some_and(|l| l.kind == LoanKind::Shared)
            {
                continue;
            }
            out.insert(id);
            work.push(id);
        }
        while let Some(id) = work.pop() {
            let Some(loan) = self.loans.get(id) else {
                continue;
            };
            for more in self.direct(state, loan.place.root).iter() {
                if self
                    .loans
                    .get(more)
                    .is_some_and(|l| l.kind == LoanKind::Shared)
                {
                    continue;
                }
                if let Some(dr) = loan.deref_region
                    && (more == EXTERNAL || self.loans.loan_region(more).is_some_and(|r| r != dr))
                {
                    continue;
                }
                if !out.contains(more) {
                    out.insert(more);
                    work.push(more);
                }
            }
        }
        out
    }

    pub(crate) fn reach_mutated(&self, state: &State, root: PlaceRoot) -> BitSet {
        self.close_mutated(state, &self.direct(state, root))
    }

    /// Top-level field index for a projection on a single-variant aggregate
    /// (`Record`/`Package`/`Resource` or `Tuple`). Enums and other projections
    /// return `None` so callers fall back conservatively.
    fn tracked_field_index(&self, proj: &Projection) -> Option<usize> {
        match proj {
            Projection::Field(fr) => {
                let adt = self.tys.get_adt(fr.adt)?;
                match adt.kind {
                    zil_ir::body::AdtKind::Record => Some(fr.field.index()),
                    zil_ir::body::AdtKind::Enum => None,
                }
            }
            Projection::TupleField(idx) => Some(*idx as usize),
            Projection::ErrorArm(_)
            | Projection::Index(_)
            | Projection::ConstIndex(_)
            | Projection::Deref
            | Projection::CompactDeref(_) => None,
        }
    }

    /// Loans reachable from `place`, narrowing to a single field's carried set
    /// when per-field tracking is active on the root local.
    pub(crate) fn reach_place(&self, state: &State, place: &Place) -> BitSet {
        if let PlaceRoot::Local(l) = place.root
            && let Some(first) = place.projections.first()
            && let Some(idx) = self.tracked_field_index(first)
            && let Some(fields) = state.carries.fields_of(l)
            && let Some(field_loans) = fields.get(idx)
        {
            return self.close(state, field_loans);
        }
        self.reach(state, place.root)
    }

    /// A loan of this frame's own storage in `set`, if any.
    pub(crate) fn anchored(&self, set: &BitSet) -> Option<OpLocation> {
        set.iter()
            .filter_map(|id| self.loans.get(id))
            .find(|l| l.anchored)
            .map(|l| l.origin)
    }

    // ---- conflicts -----------------------------------------------------------

    /// Whether two compile-time scope identities are guaranteed distinct (`zil_scope.md §3.4`).
    /// Two `Param` identities are NEVER assumed distinct (`§12 L510`: distinct scope params
    /// `<@a, @b>` may bind to the same scope at the call site).
    pub(crate) fn scope_identities_apart(
        a: Option<zil_ir::body::ScopeIdentity>,
        b: Option<zil_ir::body::ScopeIdentity>,
    ) -> bool {
        use zil_ir::body::ScopeIdentity as S;
        match (a, b) {
            (Some(S::Param(_)), Some(S::Param(_))) => false,
            (Some(x), Some(y)) => x != y,
            (None, _) | (_, None) => false,
        }
    }

    pub(crate) fn loan_conflict(
        &self,
        state: &State,
        place: &Place,
        access: PlaceAccess,
        allow_reserved_pool_mut: bool,
    ) -> Result<(), ViolationKind> {
        self.loan_conflict_with_vec_idx(state, place, access, allow_reserved_pool_mut, None)
    }

    pub(crate) fn loan_conflict_with_vec_idx(
        &self,
        state: &State,
        place: &Place,
        access: PlaceAccess,
        allow_reserved_pool_mut: bool,
        incoming_vec_elem_idx: Option<Local>,
    ) -> Result<(), ViolationKind> {
        if state.carries.is_empty() {
            return Ok(());
        }
        // `(scope, type, field)` conflict check for accesses through `ScopePtr` (`zil_scope.md §4.2–§4.3, §7.1`).
        let cx = self.body.cx(self.tys);
        if let Some(acc_slot) = crate::loans::extract_scope_slot(place, &cx, self.tys)
            && let Some(slot_mask) = self.loans.scope_slot_loans()
        {
            let acc_scope = acc_slot
                .ptr_local
                .and_then(|l| state.ptr_scopes.get(&l).copied())
                .or_else(|| {
                    acc_slot
                        .static_region
                        .map(zil_ir::body::ScopeIdentity::Param)
                });
            let acc_suffix_place = Place {
                root: PlaceRoot::Local(Local(0)),
                projections: acc_slot.suffix.clone(),
            };
            for id in state.carries.all_intersecting(slot_mask).iter() {
                let Some(loan) = self.loans.get(id) else {
                    continue;
                };
                let Some(loan_slot) = &loan.scope_slot else {
                    continue;
                };
                if !conflicts(access, loan.kind, allow_reserved_pool_mut) {
                    continue;
                }
                let loan_scope = loan_slot
                    .ptr_local
                    .and_then(|l| state.ptr_scopes.get(&l).copied())
                    .or_else(|| {
                        loan_slot
                            .static_region
                            .map(zil_ir::body::ScopeIdentity::Param)
                    });
                if Self::scope_identities_apart(acc_scope, loan_scope) {
                    continue;
                }
                let either_dyn = matches!(
                    self.tys.get(acc_slot.root_ty),
                    Some(zil_ir::body::TyKind::Dyn { .. })
                ) || matches!(
                    self.tys.get(loan_slot.root_ty),
                    Some(zil_ir::body::TyKind::Dyn { .. })
                );
                if !either_dyn
                    && !self
                        .tys
                        .same_erased_region(acc_slot.root_ty, loan_slot.root_ty)
                {
                    continue;
                }
                let loan_suffix_place = Place {
                    root: PlaceRoot::Local(Local(0)),
                    projections: loan_slot.suffix.clone(),
                };
                if !either_dyn
                    && places_disjoint_for_loan(state, &acc_suffix_place, id, &loan_suffix_place)
                {
                    continue;
                }
                if !either_dyn
                    && let Some(fields) = &loan.field_mask
                    && fields.iter().all(|(field, kind)| {
                        !conflicts(access, *kind, allow_reserved_pool_mut)
                            || places_disjoint_for_loan(
                                state,
                                &acc_suffix_place,
                                id,
                                &loan_suffix_place.clone().field(*field),
                            )
                    })
                {
                    continue;
                }
                // Built-in `a != b` disjointness on same-scope `T@p` (`zil_scope.md §4.3`),
                // valid only when neither path traverses another deref after `a` / `b` and
                // neither side is type-erased `dyn Trait@p` (whose erased methods may access
                // inner scope pointers).
                if !either_dyn
                    && !acc_slot.has_inner_deref
                    && !loan_slot.has_inner_deref
                    && let (Some(la), Some(lb)) = (acc_slot.ptr_local, loan_slot.ptr_local)
                    && la != lb
                {
                    let pair = if la <= lb { (la, lb) } else { (lb, la) };
                    if state.neq.get(&pair).is_some() {
                        continue;
                    }
                }
                return Err(ViolationKind::LoanConflict {
                    place: place.clone(),
                    loan: loan.origin,
                });
            }
        }
        let Some(root_mask) = self.loans.loans_for_root(place.root) else {
            return Ok(());
        };
        let acc_derefs = deref_count(place);
        for id in state.carries.all_intersecting(root_mask).iter() {
            let Some(loan) = self.loans.get(id) else {
                continue;
            };
            // Scope-pointer slot loans were already checked precisely by `(scope, type, field)` above;
            // they do NOT block unrelated accesses to the `ScopePtr` local variable itself.
            if loan.scope_slot.is_some() && place.first_deref().is_none() {
                continue;
            }
            // A ghost reservation on a pointer/handle slot (`Ref` / `ScopePtr`) pins the slot
            // against rebinds (`p = d~`) without blocking accesses strictly behind a deref
            // through that slot (`(*p).n = 2`), which only read the pointer slot itself.
            // Target storage behind the deref is protected by its own reservation loan.
            if loan.is_ref_slot_reserve && acc_derefs > deref_count(&loan.place) {
                continue;
            }
            // Disjoint `VecBorrow` element borrows (`v.at_mut(i)` + `v.at_mut(j)` or `v.at(j)`):
            // valid ONLY when BOTH loans are activated `VecBorrow`s on the exact same `Vec` place
            // (never an unactivated `LoanKind::Reserved`), the earlier loan's index local has NOT
            // been modified since loan creation (`state.is_loan_idx_fresh(id, idx_old)`), and
            // `state.neq` proves `idx_old != idx_new` (via direct branch guard or verified
            // Layer-1 `ArithCert`). Structural mutations (`push`/`reserve`/`pop`/`truncate`/move/slice)
            // have `incoming_vec_elem_idx == None` and remain strictly blocked.
            if let (Some(idx_new), Some(idx_old)) = (incoming_vec_elem_idx, loan.vec_elem_index)
                && loan.kind != LoanKind::Reserved
                && matches!(access, PlaceAccess::Borrow(_))
                && loan.place == *place
                && idx_new != idx_old
                && state.is_loan_idx_fresh(id, idx_old)
            {
                let pair = if idx_new <= idx_old {
                    (idx_new, idx_old)
                } else {
                    (idx_old, idx_new)
                };
                if state.neq.get(&pair).is_some() {
                    continue;
                }
            }
            if let Some(fields) = &loan.field_mask {
                for (fref, fkind) in fields {
                    let fp = loan.place.clone().field(*fref);
                    if places_disjoint_for_loan(state, place, id, &fp) {
                        continue;
                    }
                    if conflicts(access, *fkind, allow_reserved_pool_mut) {
                        return Err(ViolationKind::LoanConflict {
                            place: place.clone(),
                            loan: loan.origin,
                        });
                    }
                }
                continue;
            }
            if places_disjoint_for_loan(state, place, id, &loan.place) {
                continue;
            }
            if conflicts(access, loan.kind, allow_reserved_pool_mut) {
                return Err(ViolationKind::LoanConflict {
                    place: place.clone(),
                    loan: loan.origin,
                });
            }
        }
        Ok(())
    }

    /// Storage of `local` begins or ends: no loan anchored to `local`'s own
    /// frame storage may be live. Loans behind a `Deref` of a reference local
    /// are carried by the reborrow itself and do not borrow the pointer slot.
    pub(crate) fn storage_conflict(
        &self,
        state: &State,
        local: Local,
    ) -> Result<(), ViolationKind> {
        if state.carries.is_empty() {
            return Ok(());
        }
        let Some(root_mask) = self.loans.anchored_loans_for_local(local) else {
            return Ok(());
        };
        let place = Place::local(local);
        for id in state.carries.all_intersecting(root_mask).iter() {
            let Some(loan) = self.loans.get(id) else {
                continue;
            };
            if place.relation(&loan.place) == PlaceRelation::Disjoint {
                continue;
            }
            return Err(ViolationKind::LoanConflict {
                place,
                loan: loan.origin,
            });
        }
        Ok(())
    }

    // ---- flows ---------------------------------------------------------------

    fn operand_loans<'p>(
        &self,
        state: &State,
        accesses: impl Iterator<Item = (OperandRole, PlaceAccess, &'p Place)>,
    ) -> BitSet {
        let mut loans = self.empty_loans();
        let cx = self.body.cx(self.tys);
        for (role, access, place) in accesses {
            if flows_value(role, access) {
                if !place.projections.is_empty()
                    && let Ok(typing) = type_place(place, &cx)
                    && crate::ty_is_pure_scope_handle_or_scalar(self.tys, typing.ty())
                {
                    continue;
                }
                let mut r = self.reach_place(state, place);
                if !place.projections.is_empty()
                    && let Ok(typing) = type_place(place, &cx)
                {
                    let allowed = self.tys.regions_in(typing.ty());
                    let no_unannotated = !self.tys.has_unannotated_ref(typing.ty());
                    if !allowed.is_empty() {
                        for id in r.clone().iter() {
                            if (no_unannotated && id == EXTERNAL)
                                || self
                                    .loans
                                    .loan_region(id)
                                    .is_some_and(|reg| !allowed.contains(&reg))
                            {
                                r.remove(id);
                            }
                        }
                    }
                }
                loans.union_with(&r);
            }
        }
        loans
    }

    pub(crate) fn instruction_flows(
        &self,
        state: &State,
        kind: &InstructionKind,
        at: OpLocation,
    ) -> Vec<Flow> {
        let accesses = kind.accesses();
        let mut flows = Vec::new();
        match kind {
            InstructionKind::Assign { dest, value } => {
                let loans = match value {
                    Rvalue::Ref { place, .. }
                    | Rvalue::Reserve { place, .. }
                    | Rvalue::SliceRef { place, .. } => {
                        let mut b = self.empty_loans();
                        if let Some(id) = self.loans.created_at(at) {
                            b.insert(id);
                            if self.loans.get(id).is_some_and(|l| l.kind.writes()) {
                                flows.push(Flow::KillFacts(place.clone()));
                            }
                        }
                        b
                    }
                    Rvalue::Use(_)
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
                    | Rvalue::StaticUtf(_) => self.operand_loans(
                        state,
                        accesses
                            .iter()
                            .map(|a| (a.role, a.access, a.place.as_ref())),
                    ),
                };
                let loans = if self.place_holds_address(dest) {
                    loans
                } else {
                    self.empty_loans()
                };
                let field_loans = if dest.projections.is_empty() && self.place_holds_address(dest) {
                    match value {
                        Rvalue::Aggregate { kind, operands } => {
                            let track = match kind {
                                zil_ir::body::AggregateKind::Closure { .. }
                                | zil_ir::body::AggregateKind::Tuple => true,
                                zil_ir::body::AggregateKind::Adt { adt, .. } => {
                                    self.tys.get_adt(*adt).is_some_and(|def| match def.kind {
                                        zil_ir::body::AdtKind::Record => true,
                                        zil_ir::body::AdtKind::Enum => false,
                                    })
                                }
                                zil_ir::body::AggregateKind::Array { .. } => false,
                            };
                            if track {
                                Some(
                                    operands
                                        .iter()
                                        .map(|op| match op {
                                            zil_ir::body::Operand::Copy(p)
                                            | zil_ir::body::Operand::Move(p) => {
                                                if self.place_holds_address(p) {
                                                    self.reach_place(state, p)
                                                } else {
                                                    self.empty_loans()
                                                }
                                            }
                                            zil_ir::body::Operand::Const(_)
                                            | zil_ir::body::Operand::Pooled(_) => {
                                                self.empty_loans()
                                            }
                                        })
                                        .collect(),
                                )
                            } else {
                                None
                            }
                        }
                        Rvalue::Use(
                            zil_ir::body::Operand::Copy(p) | zil_ir::body::Operand::Move(p),
                        ) if p.projections.is_empty() => match p.root {
                            PlaceRoot::Local(src) => {
                                state.carries.fields_of(src).map(|s| s.to_vec())
                            }
                            PlaceRoot::Capture(_) => None,
                        },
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
                        | Rvalue::StaticUtf(_) => None,
                    }
                } else {
                    None
                };
                flows.push(Flow::Write {
                    place: dest.clone(),
                    loans,
                    field_loans,
                });
            }
            InstructionKind::Replace { place, old, .. } => {
                let incoming = self.operand_loans(
                    state,
                    accesses
                        .iter()
                        .filter(|a| a.role == OperandRole::Value)
                        .map(|a| (a.role, a.access, a.place.as_ref())),
                );
                let outgoing = if self.local_holds_address(*old) {
                    self.reach_place(state, place)
                } else {
                    self.empty_loans()
                };
                flows.push(Flow::Write {
                    place: place.clone(),
                    loans: incoming,
                    field_loans: None,
                });
                flows.push(Flow::Write {
                    place: Place::local(*old),
                    loans: outgoing,
                    field_loans: None,
                });
            }
            InstructionKind::Swap { left, right } => {
                let left_loans = if self.place_holds_address(left) {
                    self.reach_place(state, left)
                } else {
                    self.empty_loans()
                };
                let right_loans = if self.place_holds_address(right) {
                    self.reach_place(state, right)
                } else {
                    self.empty_loans()
                };
                let left_fields = left
                    .as_local()
                    .and_then(|l| state.carries.fields_of(l).map(|s| s.to_vec()));
                let right_fields = right
                    .as_local()
                    .and_then(|r| state.carries.fields_of(r).map(|s| s.to_vec()));
                flows.push(Flow::Write {
                    place: left.clone(),
                    loans: right_loans,
                    field_loans: right_fields,
                });
                flows.push(Flow::Write {
                    place: right.clone(),
                    loans: left_loans,
                    field_loans: left_fields,
                });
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
        flows
    }

    pub(crate) fn apply_flows(
        &self,
        state: &mut State,
        flows: Vec<Flow>,
    ) -> Result<(), ViolationKind> {
        for flow in flows {
            match flow {
                Flow::Write {
                    place,
                    loans,
                    field_loans,
                } => {
                    self.write(state, &place, &loans)?;
                    if let Some(fl) = field_loans
                        && place.projections.is_empty()
                        && let PlaceRoot::Local(d) = place.root
                    {
                        state.carries.set_fields(d, fl);
                    }
                }
                Flow::KillFacts(place) => self.invalidate_for_ref_borrow(state, &place),
            }
        }
        Ok(())
    }

    /// Records that the value written at `place` carries `loans`.
    fn write(&self, state: &mut State, place: &Place, loans: &BitSet) -> Result<(), ViolationKind> {
        let derefs = deref_count(place);
        if derefs == 0 {
            match place.root {
                PlaceRoot::Local(d) => {
                    if place.projections.is_empty() {
                        state.carries.set(d, loans.clone());
                    } else if let Some(first) = place.projections.first()
                        && let Some(idx) = self.tracked_field_index(first)
                    {
                        if place.projections.len() == 1 {
                            if !state.carries.set_field(d, idx, loans.clone()) {
                                state.carries.add(d, loans);
                            }
                        } else if !state.carries.add_field(d, idx, loans) {
                            state.carries.add(d, loans);
                        }
                    } else {
                        state.carries.add(d, loans);
                    }
                }
                // The environment outlives this call.
                PlaceRoot::Capture(_) => self.no_escape(state, loans)?,
            }
            return Ok(());
        }
        if loans.is_empty() {
            return Ok(());
        }
        let (targets, external) = self.storage_targets(state, place.root, derefs == 1);
        for y in targets {
            state.carries.add(y, loans);
        }
        if external {
            self.no_escape(state, loans)?;
        }
        Ok(())
    }

    fn no_escape(&self, state: &State, loans: &BitSet) -> Result<(), ViolationKind> {
        match self.anchored(&self.close(state, loans)) {
            Some(loan) => Err(ViolationKind::EscapingLocalBorrow { loan }),
            None => Ok(()),
        }
    }

    /// Locals whose storage a write through an address rooted at `root` may
    /// reach, and whether external storage may be reached. With a single
    /// `Deref` only the root's direct loans (and the pointees of reborrows
    /// among them) are targets; deeper paths use the full closure.
    pub(crate) fn storage_targets(
        &self,
        state: &State,
        root: PlaceRoot,
        single: bool,
    ) -> (Vec<Local>, bool) {
        let mut targets = Vec::new();
        let mut external = false;
        let mut seen = self.empty_loans();
        let start = if single {
            self.direct(state, root)
        } else {
            self.reach(state, root)
        };
        let mut work: Vec<usize> = start.iter().collect();
        while let Some(id) = work.pop() {
            if seen.contains(id) {
                continue;
            }
            seen.insert(id);
            let Some(loan) = self.loans.get(id) else {
                external = true;
                continue;
            };
            if !loan.kind.writes() {
                continue;
            }
            if loan.anchored {
                match loan.place.root {
                    PlaceRoot::Local(y) => targets.push(y),
                    PlaceRoot::Capture(_) => external = true,
                }
            } else if single && deref_count(&loan.place) == 1 {
                // A reborrow through `z`: its pointee is what `z` points to.
                work.extend(self.direct(state, loan.place.root).iter());
            } else {
                work.extend(self.reach(state, loan.place.root).iter());
            }
        }
        (targets, external)
    }

    pub(crate) fn terminator_flows(
        &self,
        state: &State,
        term: &Terminator,
        _at: OpLocation,
    ) -> TermFlows {
        let accesses = term.accesses();
        let loans = self.operand_loans(
            state,
            accesses
                .iter()
                .map(|a| (a.role, a.access, a.place.as_ref())),
        );
        let (ret_loans, ret_field_loans) = match term {
            Terminator::Call {
                callee: zil_ir::body::Callee::Direct(f),
                args,
                ..
            } => {
                let is_pure_pool_key_ret = self.sigs.functions.get(f.index()).is_some_and(|sig| {
                    crate::ty_has_pool_key(self.tys, sig.result)
                        && crate::ty_only_pool_key_addrs(self.tys, sig.result)
                });
                let summary = self.sigs.return_summaries.and_then(|ms| ms.get(f.index()));
                let rf = if is_pure_pool_key_ret {
                    None
                } else {
                    summary.and_then(|s| {
                        if s.ret_field_param_masks.is_empty() {
                            return None;
                        }
                        let mut out = Vec::with_capacity(s.ret_field_param_masks.len());
                        for &fmask in &s.ret_field_param_masks {
                            let mut fl = self.empty_loans();
                            for (ai, arg) in args.iter().enumerate() {
                                if ai >= 64 || (fmask & (1u64 << ai)) != 0 {
                                    match arg {
                                        zil_ir::body::Operand::Copy(p)
                                        | zil_ir::body::Operand::Move(p) => {
                                            fl.union_with(&self.reach(state, p.root));
                                        }
                                        zil_ir::body::Operand::Const(_)
                                        | zil_ir::body::Operand::Pooled(_) => {}
                                    }
                                }
                            }
                            out.push(fl);
                        }
                        Some(out)
                    })
                };
                let rl = if is_pure_pool_key_ret {
                    // Pure `PoolKey` / composite-of-`PoolKey` return values carry generational
                    // handles whose pool identity and lifetime are enforced by `scope_owners`
                    // + `ptr_scopes` + `field_ptr_scopes`, not by keeping `&mut Pool` borrowed.
                    self.empty_loans()
                } else if let Some(sig) = self.sigs.functions.get(f.index())
                    && sig.region_params > 0
                {
                    let ret_regions = self.tys.regions_in(sig.result);
                    if ret_regions.is_empty() {
                        if self.tys.has_unannotated_ref(sig.result) {
                            // Purely unannotated/elided return reference on a function with
                            // lifetime parameters (e.g. `impl<life a> Trait for View<'a> {
                            // fn view(&self) -> &[u8] }`): propagate loans from arguments
                            // flowing into the return value (`param_mask`).
                            let param_mask = summary.map_or(u64::MAX, |s| s.param_mask);
                            let mut out = self.empty_loans();
                            for a in &accesses {
                                let OperandRole::Arg(idx) = a.role else {
                                    continue;
                                };
                                if idx >= 64 || (param_mask & (1u64 << idx)) != 0 {
                                    out.union_with(&self.operand_loans(
                                        state,
                                        std::iter::once((a.role, a.access, a.place.as_ref())),
                                    ));
                                }
                            }
                            out
                        } else {
                            self.empty_loans()
                        }
                    } else {
                        let param_mask = summary.map_or(u64::MAX, |s| s.param_mask);
                        let mut out = self.empty_loans();
                        for a in &accesses {
                            let OperandRole::Arg(idx) = a.role else {
                                continue;
                            };
                            let bit_ok = idx >= 64 || (param_mask & (1u64 << idx)) != 0;
                            let Some(pt) = sig.params.get(idx as usize) else {
                                continue;
                            };
                            // Hidden `&ScopeArena` / `&mut ScopeArena` parameters carry scope
                            // placement/base authority (tracked by `ptr_scopes`), never a borrow
                            // loan carried by the returned `ScopePtr`.
                            if matches!(
                                self.tys.get(*pt),
                                Some(zil_ir::body::TyKind::Ref { pointee, .. })
                                    if matches!(
                                        self.tys.get(*pointee),
                                        Some(zil_ir::body::TyKind::Opaque(
                                            zil_ir::body::OpaqueTy::ScopeArena { .. }
                                                | zil_ir::body::OpaqueTy::AsyncTaskScope { .. }
                                        ))
                                    )
                            ) {
                                continue;
                            }
                            if !bit_ok
                                || !self
                                    .tys
                                    .regions_in(*pt)
                                    .iter()
                                    .any(|r| ret_regions.contains(r))
                            {
                                continue;
                            }
                            let outer_ref_unwrapped = matches!(
                                self.tys.get(*pt),
                                Some(zil_ir::body::TyKind::Ref { region, .. })
                                    if !matches!(region, zil_ir::body::Region::Param(r) if ret_regions.contains(r))
                            );
                            if outer_ref_unwrapped {
                                let cx = self.body.cx(self.tys);
                                let pointee_named_only = type_place(&a.place, &cx)
                                    .ok()
                                    .and_then(|t| match self.tys.get(t.ty()) {
                                        Some(zil_ir::body::TyKind::Ref { pointee, .. }) => {
                                            Some(*pointee)
                                        }
                                        _ => None,
                                    })
                                    .is_some_and(|p| {
                                        !self.tys.regions_in(p).is_empty()
                                            && !self.tys.has_unannotated_ref(p)
                                    });
                                if let PlaceRoot::Local(rl) = a.place.root {
                                    for id in state.carries.of(rl).iter() {
                                        if let Some(loan) = self.loans.get(id) {
                                            if let PlaceRoot::Local(target) = loan.place.root {
                                                out.union_with(state.carries.of(target));
                                            } else {
                                                out.insert(EXTERNAL);
                                            }
                                        } else if id == EXTERNAL && pointee_named_only {
                                            // Outer `&` invocation borrow does not flow into
                                            // a named-region return.
                                        } else {
                                            out.insert(id);
                                        }
                                    }
                                } else {
                                    out.insert(EXTERNAL);
                                }
                            } else {
                                out.union_with(&self.operand_loans(
                                    state,
                                    std::iter::once((a.role, a.access, a.place.as_ref())),
                                ));
                            }
                        }
                        out
                    }
                } else {
                    loans.clone()
                };
                (rl, rf)
            }
            Terminator::Call {
                callee: zil_ir::body::Callee::Closure { closure, .. },
                ..
            } => {
                let cx = self.body.cx(self.tys);
                let closure_def = type_place(closure, &cx).ok().and_then(|t| {
                    let ty = t.ty();
                    if let zil_ir::body::TyKind::Closure { def, .. } = self.tys.kind(ty) {
                        Some(*def)
                    } else if let zil_ir::body::TyKind::Ref { pointee: inner, .. } =
                        self.tys.kind(ty)
                    {
                        if let zil_ir::body::TyKind::Closure { def, .. } = self.tys.kind(*inner) {
                            Some(*def)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                });
                let summary = closure_def.and_then(|def| {
                    self.sigs
                        .return_summaries
                        .and_then(|ms| ms.iter().find(|s| s.closure == Some(def)))
                });
                if let Some(csum) = summary
                    && csum.capture_mask == 0
                {
                    let matching_args = accesses.iter().filter(|a| {
                        let OperandRole::Arg(idx) = a.role else {
                            return false;
                        };
                        idx >= 64 || (csum.param_mask & (1u64 << idx)) != 0
                    });
                    let out = self.operand_loans(
                        state,
                        matching_args.map(|a| (a.role, a.access, a.place.as_ref())),
                    );
                    (out, None)
                } else if let Some(csum) = summary
                    && closure.projections.is_empty()
                    && let PlaceRoot::Local(rl_local) = closure.root
                    && let Some(rfields) = state.carries.fields_of(rl_local)
                {
                    let max_bit = if rfields.len() >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << rfields.len()) - 1
                    };
                    if (csum.capture_mask & !max_bit) == 0 {
                        let mut out = self.empty_loans();
                        for (ci, fl) in rfields.iter().enumerate() {
                            if (csum.capture_mask & (1u64 << ci)) != 0 {
                                out.union_with(fl);
                            }
                        }
                        let matching_args = accesses.iter().filter(|a| {
                            let OperandRole::Arg(idx) = a.role else {
                                return false;
                            };
                            idx >= 64 || (csum.param_mask & (1u64 << idx)) != 0
                        });
                        out.union_with(&self.operand_loans(
                            state,
                            matching_args.map(|a| (a.role, a.access, a.place.as_ref())),
                        ));
                        (out, None)
                    } else {
                        (loans.clone(), None)
                    }
                } else {
                    (loans.clone(), None)
                }
            }
            Terminator::Call {
                callee: zil_ir::body::Callee::DynSlot { slot, .. },
                dest,
                ..
            } => {
                let cx = self.body.cx(self.tys);
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                if dest_ty.is_some_and(|t| !self.tys.holds_address(t)) {
                    (self.empty_loans(), None)
                } else if let Some(recv_access) =
                    accesses.iter().find(|a| a.role == OperandRole::Callee)
                    && let Ok(recv_t) = type_place(&recv_access.place, &cx)
                    && let Some(zil_ir::body::TyKind::Ref { pointee, .. }) =
                        self.tys.get(recv_t.ty())
                    && let Some((dyn_id, pointee_named_only)) = match self.tys.get(*pointee) {
                        Some(zil_ir::body::TyKind::BoxDyn {
                            def,
                            regions,
                            context,
                        }) => {
                            let named_only = match context {
                                Some(ctx) => {
                                    !self.tys.regions_in(*ctx).is_empty()
                                        && !self.tys.has_unannotated_ref(*ctx)
                                        && !regions
                                            .iter()
                                            .any(|r| matches!(r, zil_ir::body::Region::Static))
                                }
                                None => !regions
                                    .iter()
                                    .any(|r| matches!(r, zil_ir::body::Region::Static)),
                            };
                            Some((*def, named_only))
                        }
                        Some(zil_ir::body::TyKind::Dyn { def, regions }) => {
                            let named_only = !regions.is_empty()
                                && !regions
                                    .iter()
                                    .any(|r| matches!(r, zil_ir::body::Region::Static));
                            Some((*def, named_only))
                        }
                        _ => None,
                    }
                    && let Some(def) = self.tys.get_dyn(dyn_id)
                    && let Some(sig) = def.slots.get(*slot as usize)
                    && self.tys.dyn_slot_has_fixed_regions(sig.result)
                {
                    let mut out = self.empty_loans();
                    // The slot returns borrows tied strictly to trait lifetime
                    // parameters (independently verified against every DynImpl),
                    // never to `&self`. Unwrap the direct receiver borrow so the
                    // `Box<dyn>` / `dyn^` handle's own local borrow is released
                    // while all external/context loans remain tracked.
                    if let PlaceRoot::Local(rl) = recv_access.place.root {
                        for id in state.carries.of(rl).iter() {
                            if let Some(loan) = self.loans.get(id) {
                                if let PlaceRoot::Local(owner) = loan.place.root {
                                    out.union_with(state.carries.of(owner));
                                } else {
                                    out.insert(EXTERNAL);
                                }
                            } else if id == EXTERNAL && pointee_named_only {
                                // Outer `^` invocation borrow on a parameter
                                // `Box<dyn ..., Context<@a>>^` / `dyn Trait<@a>^`
                                // does not flow into a Fixed trait-lifetime return.
                            } else {
                                out.insert(id);
                            }
                        }
                    } else {
                        out.insert(EXTERNAL);
                    }
                    let non_recv = accesses.iter().filter(|a| a.role != OperandRole::Callee);
                    out.union_with(&self.operand_loans(
                        state,
                        non_recv.map(|a| (a.role, a.access, a.place.as_ref())),
                    ));
                    (out, None)
                } else {
                    (loans.clone(), None)
                }
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopePlace { .. }
                        | zil_ir::body::IntrinsicOp::ScopeTryPlace { .. }
                        | zil_ir::body::IntrinsicOp::GoSpawn
                        | zil_ir::body::IntrinsicOp::TaskTryReserve,
                    ),
                ..
            } => {
                // Placement/GoSpawn/TaskTryReserve returns a handle tracked by `ptr_scopes`, never
                // a borrow loan of `&mut ScopeArena`/`&mut AsyncTaskScope` (`arg 0`). Only propagate
                // loans carried inside `arg 1` (placed value, spawned closure, or optional `&AsyncTaskGroup`).
                let val_accesses = accesses.iter().filter(|a| a.role == OperandRole::Arg(1));
                let out = self.operand_loans(
                    state,
                    val_accesses.map(|a| (a.role, a.access, a.place.as_ref())),
                );
                (out, None)
            }
            Terminator::Call {
                callee: zil_ir::body::Callee::Intrinsic(zil_ir::body::IntrinsicOp::TaskReserveStart),
                ..
            } => {
                // `TaskReserveStart(&mut scope, reservation, closure) -> Task<@s, T>`:
                // propagate loans from `reservation` (`arg 1`, optional `&AsyncTaskGroup`)
                // and `closure` (`arg 2`, captured borrows), never `&mut scope` (`arg 0`).
                let val_accesses = accesses
                    .iter()
                    .filter(|a| matches!(a.role, OperandRole::Arg(1) | OperandRole::Arg(2)));
                let out = self.operand_loans(
                    state,
                    val_accesses.map(|a| (a.role, a.access, a.place.as_ref())),
                );
                (out, None)
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::TaskWait | zil_ir::body::IntrinsicOp::TaskCancel,
                    ),
                dest,
                ..
            } => {
                // Only propagate carried borrows to `dest` if the result type actually holds
                // references/addresses (`zil_async.md §4.3, §7.4, §12`). Otherwise waiting/cancelling
                // releases the task's borrowed inputs immediately (`§13.5`).
                let cx = self.body.cx(self.tys);
                let keeps = type_place(dest, &cx)
                    .ok()
                    .is_some_and(|pt| self.tys.holds_address(pt.ty()));
                if keeps {
                    (loans.clone(), None)
                } else {
                    (self.empty_loans(), None)
                }
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::SelectRace | zil_ir::body::IntrinsicOp::TryJoin,
                    ),
                args,
                dest,
                ..
            } => {
                let cx = self.body.cx(self.tys);
                let keeps = type_place(dest, &cx)
                    .ok()
                    .is_some_and(|pt| self.tys.holds_address(pt.ty()));
                if !keeps {
                    (self.empty_loans(), None)
                } else {
                    let mut out = self.empty_loans();
                    for arg in args {
                        let (zil_ir::body::Operand::Copy(p) | zil_ir::body::Operand::Move(p)) = arg
                        else {
                            continue;
                        };
                        let Some((cdef_id, cargs)) = self.closure_def_of_place(p) else {
                            out.union_with(&self.reach_place(state, p));
                            continue;
                        };
                        let summary = self
                            .sigs
                            .return_summaries
                            .and_then(|ms| ms.iter().find(|s| s.closure == Some(cdef_id)));
                        let Some(csum) = summary else {
                            out.union_with(&self.reach_place(state, p));
                            continue;
                        };
                        if csum.capture_mask == 0 {
                            continue;
                        }
                        if p.projections.is_empty()
                            && let PlaceRoot::Local(rl) = p.root
                            && let Some(rfields) = state.carries.fields_of(rl)
                        {
                            let max_bit = if rfields.len() >= 64 {
                                u64::MAX
                            } else {
                                (1u64 << rfields.len()) - 1
                            };
                            if (csum.capture_mask & !max_bit) == 0 {
                                for (ci, fl) in rfields.iter().enumerate() {
                                    if (csum.capture_mask & (1u64 << ci)) != 0 {
                                        out.union_with(fl);
                                    }
                                }
                                continue;
                            }
                        }
                        let reached = self.reach_place(state, p);
                        if let Some(cdef) = self.tys.closure(cdef_id)
                            && cdef.captures.len() <= 64
                        {
                            let mut allow_external = false;
                            let mut allowed_regions = Vec::new();
                            for (ci, cap) in cdef.captures.iter().enumerate() {
                                if (csum.capture_mask & (1u64 << ci)) == 0 {
                                    continue;
                                }
                                let Some(cap_ty) = self.tys.subst_lookup(*cap, cargs) else {
                                    allow_external = true;
                                    continue;
                                };
                                for r in self.tys.regions_in(cap_ty) {
                                    if !allowed_regions.contains(&r) {
                                        allowed_regions.push(r);
                                    }
                                }
                                // A by-ref capture `&T` of a strictly named-region value (e.g.
                                // `&(AtomicI32^a)`) dereferences to `T` inside the closure; the
                                // outer capture borrow itself is not propagated into a named return.
                                let outer_unwrapped = matches!(
                                    self.tys.get(cap_ty),
                                    Some(zil_ir::body::TyKind::Ref {
                                        region: zil_ir::body::Region::Static,
                                        pointee,
                                        ..
                                    }) if !self.tys.regions_in(*pointee).is_empty()
                                        && !self.tys.has_unannotated_ref(*pointee)
                                );
                                if !outer_unwrapped && self.tys.has_unannotated_ref(cap_ty) {
                                    allow_external = true;
                                }
                            }
                            for id in reached.iter() {
                                if self.loans.get(id).is_some() {
                                    out.insert(id);
                                } else if id == EXTERNAL {
                                    if allow_external {
                                        out.insert(id);
                                    }
                                } else if let Some(r) = self.loans.loan_region(id) {
                                    if allowed_regions.contains(&r) {
                                        out.insert(id);
                                    }
                                } else {
                                    out.insert(id);
                                }
                            }
                        } else {
                            out.union_with(&reached);
                        }
                    }
                    (out, None)
                }
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(zil_ir::body::IntrinsicOp::ScopeMergeCommit {
                        ..
                    }),
                ..
            } => {
                // `ScopeMergeCommit(&mut parent, lane, result) -> result`:
                // propagate ONLY `result` (`arg 2`)'s borrow loans (not `&mut parent` or `lane`).
                let val_accesses = accesses.iter().filter(|a| a.role == OperandRole::Arg(2));
                let out = self.operand_loans(
                    state,
                    val_accesses.map(|a| (a.role, a.access, a.place.as_ref())),
                );
                (out, None)
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeArenaNew { .. }
                        | zil_ir::body::IntrinsicOp::ScopeArenaReset
                        | zil_ir::body::IntrinsicOp::ScopeMergeBegin { .. }
                        | zil_ir::body::IntrinsicOp::ScopeMergeRollback { .. }
                        | zil_ir::body::IntrinsicOp::PoolNew
                        | zil_ir::body::IntrinsicOp::PoolPut
                        | zil_ir::body::IntrinsicOp::PoolLen
                        | zil_ir::body::IntrinsicOp::CellSet
                        | zil_ir::body::IntrinsicOp::VecNew
                        | zil_ir::body::IntrinsicOp::VecLen
                        | zil_ir::body::IntrinsicOp::VecCapacity
                        | zil_ir::body::IntrinsicOp::VecReserve
                        | zil_ir::body::IntrinsicOp::VecPush
                        | zil_ir::body::IntrinsicOp::VecTruncate
                        | zil_ir::body::IntrinsicOp::VecIntoIterLen
                        | zil_ir::body::IntrinsicOp::TaskScopeNew
                        | zil_ir::body::IntrinsicOp::TaskScopeWait
                        | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
                        | zil_ir::body::IntrinsicOp::AsyncIsCancelled
                        | zil_ir::body::IntrinsicOp::TaskIsReady
                        | zil_ir::body::IntrinsicOp::TaskGroupNew
                        | zil_ir::body::IntrinsicOp::TaskGroupCapacity
                        | zil_ir::body::IntrinsicOp::TaskGroupAvailable
                        | zil_ir::body::IntrinsicOp::SerialExecNew,
                    ),
                ..
            } => (self.empty_loans(), None),
            Terminator::Call {
                callee: zil_ir::body::Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecTryPush),
                ..
            } => {
                // `vec.try_push(&mut v, val) -> ()!T` returns `val` on failure, never a borrow of `v`.
                let val_accesses = accesses.iter().filter(|a| a.role == OperandRole::Arg(1));
                let out = self.operand_loans(
                    state,
                    val_accesses.map(|a| (a.role, a.access, a.place.as_ref())),
                );
                (out, None)
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::CellNew | zil_ir::body::IntrinsicOp::VecIntoIter,
                    ),
                ..
            } => {
                let val_accesses = accesses.iter().filter(|a| a.role == OperandRole::Arg(0));
                let out = self.operand_loans(
                    state,
                    val_accesses.map(|a| (a.role, a.access, a.place.as_ref())),
                );
                (out, None)
            }
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::PoolRemove
                        | zil_ir::body::IntrinsicOp::VecPop
                        | zil_ir::body::IntrinsicOp::VecIntoIterNext
                        | zil_ir::body::IntrinsicOp::CellGet
                        | zil_ir::body::IntrinsicOp::CellReplace,
                    ),
                dest,
                ..
            } => {
                let cx = self.body.cx(self.tys);
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                if dest_ty.is_some_and(|t| !self.tys.holds_address(t)) {
                    (self.empty_loans(), None)
                } else {
                    let mut out = self.empty_loans();
                    if let Some(store_access) =
                        accesses.iter().find(|a| a.role == OperandRole::Arg(0))
                        && let PlaceRoot::Local(dl) = store_access.place.root
                    {
                        for id in state.carries.of(dl).iter() {
                            if let Some(loan) = self.loans.get(id) {
                                if let PlaceRoot::Local(store_local) = loan.place.root {
                                    out.union_with(state.carries.of(store_local));
                                } else {
                                    out.insert(EXTERNAL);
                                }
                            } else {
                                out.insert(id);
                            }
                        }
                    } else {
                        out.insert(EXTERNAL);
                    }
                    (out, None)
                }
            }
            Terminator::Call { .. }
            | Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => (loans.clone(), None),
        };
        let non_closure_loans = self.operand_loans(
            state,
            accesses
                .iter()
                .filter(|a| !self.place_is_closure_arg(&a.place))
                .map(|a| (a.role, a.access, a.place.as_ref())),
        );
        let (external_store, external_store_uncond) = match term {
            Terminator::Call {
                callee:
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeArenaNew { .. }
                        | zil_ir::body::IntrinsicOp::ScopeArenaReset
                        | zil_ir::body::IntrinsicOp::ScopePlace { .. }
                        | zil_ir::body::IntrinsicOp::ScopeTryPlace { .. }
                        | zil_ir::body::IntrinsicOp::ScopeMergeBegin { .. }
                        | zil_ir::body::IntrinsicOp::ScopeMergeCommit { .. }
                        | zil_ir::body::IntrinsicOp::ScopeMergeRollback { .. }
                        | zil_ir::body::IntrinsicOp::PoolNew
                        | zil_ir::body::IntrinsicOp::PoolPut
                        | zil_ir::body::IntrinsicOp::PoolGet { .. }
                        | zil_ir::body::IntrinsicOp::PoolRemove
                        | zil_ir::body::IntrinsicOp::PoolLen
                        | zil_ir::body::IntrinsicOp::CellNew
                        | zil_ir::body::IntrinsicOp::CellGet
                        | zil_ir::body::IntrinsicOp::CellSet
                        | zil_ir::body::IntrinsicOp::CellReplace
                        | zil_ir::body::IntrinsicOp::VecNew
                        | zil_ir::body::IntrinsicOp::VecLen
                        | zil_ir::body::IntrinsicOp::VecCapacity
                        | zil_ir::body::IntrinsicOp::VecReserve
                        | zil_ir::body::IntrinsicOp::VecPush
                        | zil_ir::body::IntrinsicOp::VecTryPush
                        | zil_ir::body::IntrinsicOp::VecPop
                        | zil_ir::body::IntrinsicOp::VecTruncate
                        | zil_ir::body::IntrinsicOp::VecBorrow { .. }
                        | zil_ir::body::IntrinsicOp::VecSlice { .. }
                        | zil_ir::body::IntrinsicOp::VecIntoIter
                        | zil_ir::body::IntrinsicOp::VecIntoIterNext
                        | zil_ir::body::IntrinsicOp::VecIntoIterLen
                        | zil_ir::body::IntrinsicOp::TaskScopeNew
                        | zil_ir::body::IntrinsicOp::TaskScopeWait
                        | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
                        | zil_ir::body::IntrinsicOp::GoSpawn
                        | zil_ir::body::IntrinsicOp::TaskWait
                        | zil_ir::body::IntrinsicOp::TaskCancel
                        | zil_ir::body::IntrinsicOp::SelectRace
                        | zil_ir::body::IntrinsicOp::TryJoin
                        | zil_ir::body::IntrinsicOp::AsyncIsCancelled
                        | zil_ir::body::IntrinsicOp::TaskIsReady
                        | zil_ir::body::IntrinsicOp::AsyncBlocking
                        | zil_ir::body::IntrinsicOp::TaskGroupNew
                        | zil_ir::body::IntrinsicOp::TaskGroupCapacity
                        | zil_ir::body::IntrinsicOp::TaskGroupAvailable
                        | zil_ir::body::IntrinsicOp::TaskTryReserve
                        | zil_ir::body::IntrinsicOp::TaskReserveStart
                        | zil_ir::body::IntrinsicOp::SerialExecNew,
                    ),
                ..
            } => (false, false),
            Terminator::Call {
                callee: zil_ir::body::Callee::DynSlot { .. },
                ..
            } if !accesses.iter().any(|a| {
                a.role != OperandRole::Callee
                    && flows_value(a.role, a.access)
                    && self.place_holds_address(&a.place)
            }) =>
            {
                (false, false)
            }
            Terminator::Call { callee, .. } => {
                let cx = self.body.cx(self.tys);
                let direct_addr_store_mask = match callee {
                    zil_ir::body::Callee::Direct(f) => self
                        .sigs
                        .return_summaries
                        .and_then(|ms| ms.get(f.index()))
                        .map(|s| s.addr_store_params),
                    zil_ir::body::Callee::Indirect(_)
                    | zil_ir::body::Callee::Closure { .. }
                    | zil_ir::body::Callee::DynSlot { .. }
                    | zil_ir::body::Callee::Foreign(_)
                    | zil_ir::body::Callee::Intrinsic(_) => None,
                };
                // Decouple non-closure signature-level external-store checking from
                // closure arguments:
                // - `any_uncond`: any writable external-reaching argument (checked
                //   against `non_closure_loans`, completely unaffected by unrelated
                //   closures).
                // - `any_verified`: any argument that may actually store an address
                //   per `addr_store_params` (or opaque callee), checked against all
                //   loans including closure captures.
                let mut any_verified = false;
                let mut any_uncond = false;
                for a in &accesses {
                    if !flows_value(a.role, a.access) || !self.place_may_store_address(&a.place) {
                        continue;
                    }
                    let reaches_external = self.storage_targets(state, a.place.root, true).1 || {
                        let nested_stores = type_place(&a.place, &cx).map_or(true, |t| {
                            let ty = t.ty();
                            match self.tys.get(ty) {
                                Some(zil_ir::body::TyKind::Ref {
                                    mutability: zil_ir::body::Mutability::Exclusive,
                                    pointee,
                                    ..
                                }) => self.tys.may_store_address(*pointee),
                                _ => self.tys.may_store_address(ty),
                            }
                        });
                        nested_stores
                            && self
                                .reach(state, a.place.root)
                                .iter()
                                .any(|id| id == EXTERNAL || self.loans.loan_region(id).is_some())
                    };
                    if !reaches_external {
                        continue;
                    }
                    any_uncond = true;
                    let verified_stores = match (direct_addr_store_mask, a.role) {
                        (Some(mask), OperandRole::Arg(idx)) if idx < 64 => {
                            (mask & (1u64 << idx)) != 0
                        }
                        _ => true,
                    };
                    if verified_stores {
                        any_verified = true;
                    }
                }
                (any_verified, any_uncond)
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => (false, false),
        };
        TermFlows {
            loans,
            non_closure_loans,
            ret_loans,
            ret_field_loans,
            external_store,
            external_store_uncond,
        }
    }

    pub(crate) fn apply_terminator_flows(
        &self,
        state: &mut State,
        term: &Terminator,
        flows: &TermFlows,
    ) -> Result<(), ViolationKind> {
        match term {
            Terminator::Return { .. } => {
                if let Some(loan) = self.anchored(&flows.loans) {
                    return Err(ViolationKind::ReturnsLocalBorrow { loan });
                }
                let mut allowed = self.tys.regions_in(self.body.result);
                let has_unannotated = self.tys.has_unannotated_ref(self.body.result);
                let unannotated_only = allowed.is_empty() && has_unannotated;
                let require_named =
                    self.body.closure.is_none() && !allowed.is_empty() && !has_unannotated;
                if !allowed.is_empty() {
                    let mut implied_edges: Vec<(u32, u32)> = Vec::new();
                    for param_local in self.body.params() {
                        if let Some(decl) = self.body.locals.get(param_local.index()) {
                            collect_param_implied_outlives(
                                self.tys,
                                decl.ty,
                                &mut implied_edges,
                                &mut Vec::new(),
                            );
                        }
                    }
                    if !implied_edges.is_empty() {
                        let mut covariant = Vec::new();
                        let mut invariant = Vec::new();
                        collect_result_region_variance(
                            self.tys,
                            self.body.result,
                            false,
                            &mut covariant,
                            &mut invariant,
                            &mut Vec::new(),
                        );
                        let mut expandable: Vec<u32> = covariant
                            .into_iter()
                            .filter(|r| !invariant.contains(r))
                            .collect();
                        loop {
                            let mut changed = false;
                            for &(longer, shorter) in &implied_edges {
                                if expandable.contains(&shorter) && !allowed.contains(&longer) {
                                    allowed.push(longer);
                                    if !expandable.contains(&longer) {
                                        expandable.push(longer);
                                    }
                                    changed = true;
                                }
                            }
                            if !changed {
                                break;
                            }
                        }
                    }
                }
                for id in self.close(state, &flows.loans).iter() {
                    if !unannotated_only
                        && let Some(region) = self.loans.loan_region(id)
                        && !allowed.contains(&region)
                    {
                        return Err(ViolationKind::RegionEscape { region });
                    }
                    if id == EXTERNAL && require_named {
                        return Err(ViolationKind::RegionEscape { region: u32::MAX });
                    }
                }
                Ok(())
            }
            Terminator::Call { callee, .. } => {
                // Region-contract invariance check: if a direct callee binds
                // multiple invariant parameters to the same region parameter `r`,
                // their carried local loan sets cannot be disjoint.
                if let zil_ir::body::Callee::Direct(f) = callee
                    && let Some(sig) = self.sigs.functions.get(f.index())
                    && sig.region_params > 0
                {
                    let accesses = term.accesses();
                    for r in 0..sig.region_params {
                        let has_invariant = sig.params.iter().any(|pt| {
                            if !self.tys.regions_in(*pt).contains(&r) {
                                return false;
                            }
                            let inner = match self.tys.get(*pt) {
                                Some(zil_ir::body::TyKind::Ref { pointee: t, .. }) => *t,
                                _ => *pt,
                            };
                            matches!(
                                self.tys.get(inner),
                                Some(
                                    zil_ir::body::TyKind::BoxDyn {
                                        context: Some(_),
                                        ..
                                    } | zil_ir::body::TyKind::Closure { .. }
                                )
                            )
                        });
                        if !has_invariant {
                            continue;
                        }
                        let mut prev_local_loans: Option<Vec<_>> = None;
                        for (idx, pt) in sig.params.iter().enumerate() {
                            if !self.tys.regions_in(*pt).contains(&r) {
                                continue;
                            }
                            let arg_loans = self.operand_loans(
                                state,
                                accesses
                                    .iter()
                                    .filter(|a| a.role == OperandRole::Arg(idx as u32))
                                    .map(|a| (a.role, a.access, a.place.as_ref())),
                            );
                            let closed = self.close(state, &arg_loans);
                            let local_only: Vec<_> = closed
                                .iter()
                                .filter(|id| {
                                    self.loans.get(*id).is_some()
                                        || self.loans.loan_region(*id).is_some()
                                })
                                .collect();
                            if local_only.is_empty() {
                                continue;
                            }
                            if let Some(prev) = &prev_local_loans {
                                let overlaps = prev.iter().any(|p_id| {
                                    let pr = self.loans.loan_region(*p_id);
                                    local_only.iter().any(|c_id| {
                                        p_id == c_id
                                            || (pr.is_some() && pr == self.loans.loan_region(*c_id))
                                    })
                                });
                                if !overlaps {
                                    return Err(ViolationKind::RegionEscape { region: r });
                                }
                            } else {
                                prev_local_loans = Some(local_only);
                            }
                        }
                    }
                }
                let is_protocol_intrinsic = matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::GoSpawn
                            | zil_ir::body::IntrinsicOp::TaskScopeWait
                            | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
                            | zil_ir::body::IntrinsicOp::TaskWait
                            | zil_ir::body::IntrinsicOp::TaskCancel
                            | zil_ir::body::IntrinsicOp::TaskIsReady
                            | zil_ir::body::IntrinsicOp::SelectRace
                            | zil_ir::body::IntrinsicOp::TryJoin
                            | zil_ir::body::IntrinsicOp::TaskTryReserve
                            | zil_ir::body::IntrinsicOp::TaskReserveStart,
                    )
                );
                if !is_protocol_intrinsic {
                    // The callee may store any argument loan into any writable,
                    // address-holding storage it receives. For a Closure whose
                    // captures cannot store addresses (`!may_store_address`), a
                    // direct callee can only introduce a loan into it if the
                    // callee actually writes an address-holding value through
                    // that parameter (`addr_store_params`).
                    let direct_writable_loans = match callee {
                        zil_ir::body::Callee::Direct(f) => self
                            .sigs
                            .return_summaries
                            .and_then(|ms| ms.get(f.index()))
                            .map(|summary| {
                                let accesses = term.accesses();
                                let matching = accesses.iter().filter(|a| {
                                    let OperandRole::Arg(idx) = a.role else {
                                        return false;
                                    };
                                    idx >= 64 || (summary.addr_store_params & (1u64 << idx)) != 0
                                });
                                self.operand_loans(
                                    state,
                                    matching.map(|a| (a.role, a.access, a.place.as_ref())),
                                )
                            }),
                        zil_ir::body::Callee::Indirect(_)
                        | zil_ir::body::Callee::Closure { .. }
                        | zil_ir::body::Callee::DynSlot { .. }
                        | zil_ir::body::Callee::Foreign(_)
                        | zil_ir::body::Callee::Intrinsic(_) => None,
                    };
                    let cx = self.body.cx(self.tys);
                    let mut writable_all = Vec::new();
                    let mut writable_non_closure = Vec::new();
                    for id in flows.loans.iter() {
                        let Some(loan) = self.loans.get(id) else {
                            continue;
                        };
                        let loan_can_store_addr = (loan.kind.writes() && loan.stores_addresses)
                            || type_place(&loan.place, &cx)
                                .map_or(true, |t| self.tys.may_store_address(t.ty()));
                        if loan_can_store_addr && loan.anchored {
                            let is_verified_target = direct_writable_loans
                                .as_ref()
                                .is_none_or(|dw| dw.contains(id));
                            let is_non_storing_closure =
                                type_place(&loan.place, &cx).ok().is_some_and(|t| {
                                    matches!(
                                        self.tys.get(t.ty()),
                                        Some(zil_ir::body::TyKind::Closure { .. })
                                    ) && !self.tys.may_store_address(t.ty())
                                });
                            if !is_verified_target && is_non_storing_closure {
                                continue;
                            }
                            let source_loans = if is_verified_target {
                                &flows.loans
                            } else {
                                &flows.non_closure_loans
                            };
                            match loan.place.root {
                                PlaceRoot::Local(y) => {
                                    if is_verified_target {
                                        writable_all.push(y);
                                    } else {
                                        writable_non_closure.push(y);
                                    }
                                }
                                PlaceRoot::Capture(c) => {
                                    let mut filtered = self.empty_loans();
                                    for fid in source_loans.iter() {
                                        if self
                                            .loans
                                            .get(fid)
                                            .is_some_and(|l| l.place.root == PlaceRoot::Capture(c))
                                        {
                                            continue;
                                        }
                                        filtered.insert(fid);
                                    }
                                    self.no_escape(state, &filtered)?;
                                }
                            }
                        }
                    }
                    for (y, source_loans) in
                        writable_all.into_iter().map(|y| (y, &flows.loans)).chain(
                            writable_non_closure
                                .into_iter()
                                .map(|y| (y, &flows.non_closure_loans)),
                        )
                    {
                        let mut filtered = self.empty_loans();
                        for id in source_loans.iter() {
                            if self.loans.get(id).is_some_and(|l| {
                                l.place.root == PlaceRoot::Local(y)
                                    || (matches!(
                                        l.place.projections.first(),
                                        Some(Projection::Deref)
                                    ) && self.reach(state, l.place.root).iter().any(|rid| {
                                        self.loans
                                            .get(rid)
                                            .is_some_and(|rl| rl.place.root == PlaceRoot::Local(y))
                                    }))
                            }) {
                                continue;
                            }
                            filtered.insert(id);
                        }
                        state.carries.add(y, &filtered);
                    }
                }
                if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::VecPush
                            | zil_ir::body::IntrinsicOp::VecTryPush
                            | zil_ir::body::IntrinsicOp::CellSet
                            | zil_ir::body::IntrinsicOp::CellReplace,
                    )
                ) {
                    let accesses = term.accesses();
                    let dst_external = accesses.iter().any(|a| {
                        a.role == OperandRole::Arg(0)
                            && self.storage_targets(state, a.place.root, true).1
                    });
                    if dst_external {
                        let val_loans = self.operand_loans(
                            state,
                            accesses
                                .iter()
                                .filter(|a| a.role == OperandRole::Arg(1))
                                .map(|a| (a.role, a.access, a.place.as_ref())),
                        );
                        self.no_escape(state, &val_loans)?;
                    }
                }
                if flows.external_store {
                    self.no_escape(state, &flows.loans)?;
                } else if flows.external_store_uncond {
                    self.no_escape(state, &flows.non_closure_loans)?;
                }
                Ok(())
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => Ok(()),
        }
    }

    pub(crate) fn apply_edge_flows(
        &self,
        state: &mut State,
        term: &Terminator,
        kind: EdgeKind,
        flows: &TermFlows,
    ) -> Result<(), ViolationKind> {
        match (term, kind) {
            (Terminator::Call { dest, .. }, EdgeKind::CallReturn) => {
                let holds = self.place_holds_address(dest);
                let loans = if holds {
                    flows.ret_loans.clone()
                } else {
                    self.empty_loans()
                };
                self.write(state, dest, &loans)?;
                if holds
                    && let Some(fl) = &flows.ret_field_loans
                    && dest.projections.is_empty()
                    && let PlaceRoot::Local(d) = dest.root
                {
                    state.carries.set_fields(d, fl.clone());
                }
                Ok(())
            }
            (
                Terminator::Goto { .. }
                | Terminator::Switch { .. }
                | Terminator::Return { .. }
                | Terminator::Call { .. }
                | Terminator::Assert { .. }
                | Terminator::Unreachable
                | Terminator::Trap(_),
                _,
            ) => Ok(()),
        }
    }

    // ---- pruning -------------------------------------------------------------

    /// Returns true if `l` is an `&mut` (`Exclusive` `Ref`) parameter of this body,
    /// whose pointee fields remain observable to the caller on `Return`.
    fn is_mut_ref_param(&self, l: Local) -> bool {
        self.body.params().any(|p| p == l)
            && self.body.locals.get(l.index()).is_some_and(|d| {
                matches!(
                    self.tys.get(d.ty),
                    Some(TyKind::Ref {
                        mutability: Mutability::Exclusive,
                        ..
                    })
                )
            })
    }

    /// Drops carried loans of locals that are neither live nor borrowed by a
    /// kept local's loan.
    pub(crate) fn prune(&self, state: &mut State, live: &BitSet) {
        let prune_scope_facts = |state: &mut State, keep: &BitSet| {
            if !state.scope_owners.is_empty() {
                let mut orphaned: Vec<(zil_ir::body::ScopeIdentity, zil_ir::body::ScopeIdentity)> =
                    Vec::new();
                state.scope_owners.retain(|p, child_id| {
                    let PlaceRoot::Local(l) = p.root else {
                        return true;
                    };
                    if keep.contains(l.index()) || self.is_mut_ref_param(l) {
                        return true;
                    }
                    let Some(decl) = self.body.locals.get(l.index()) else {
                        return true;
                    };
                    match self.tys.get(decl.ty) {
                        Some(zil_ir::body::TyKind::Ref { .. }) if p.projections.is_empty() => {
                            if let Some(enclosing) = state.ptr_scopes.get(&l).copied()
                                && *child_id != enclosing
                                && !orphaned.iter().any(|(c, _)| *c == *child_id)
                            {
                                orphaned.push((*child_id, enclosing));
                            }
                            false
                        }
                        Some(zil_ir::body::TyKind::ScopePtr { .. })
                            if p.first_deref().is_some() =>
                        {
                            if let Some(enclosing) = state.ptr_scopes.get(&l).copied()
                                && *child_id != enclosing
                                && !orphaned.iter().any(|(c, _)| *c == *child_id)
                            {
                                orphaned.push((*child_id, enclosing));
                            }
                            false
                        }
                        _ => true,
                    }
                });
                for (child_id, enclosing) in orphaned {
                    if state.scope_owners.iter().any(|(_, id)| *id == child_id) {
                        continue;
                    }
                    let locals: Vec<Local> = state
                        .ptr_scopes
                        .iter()
                        .filter(|(_, id)| **id == child_id)
                        .map(|(&l, _)| l)
                        .collect();
                    for l in locals {
                        state.ptr_scopes.insert(l, enclosing);
                    }
                    let fields: Vec<Place> = state
                        .field_ptr_scopes
                        .iter()
                        .filter(|(_, id)| **id == child_id)
                        .map(|(p, _)| p.clone())
                        .collect();
                    for p in fields {
                        state.field_ptr_scopes.insert(p, enclosing);
                    }
                    state.live_scopes.remove(&child_id);
                }
            }
            state.ptr_scopes.retain(|l, _| keep.contains(l.index()));
            state
                .empty_containers
                .retain(|l, _| keep.contains(l.index()));
            state.field_ptr_scopes.retain(|p, _| match p.root {
                PlaceRoot::Local(l) => keep.contains(l.index()) || self.is_mut_ref_param(l),
                PlaceRoot::Capture(_) => true,
            });
            Self::prune_dead_loan_idx_fresh(state);
        };
        if !state.carries.has_fields() && state.carries.all_non_empty_in(live) {
            prune_scope_facts(state, live);
            return;
        }
        let n = state.carries.locals();
        let mut keep = BitSet::new(n);
        let mut work = Vec::new();
        for l in live.iter() {
            if l >= n {
                break;
            }
            keep.insert(l);
            if !state.carries.of(Local::from_index(l)).is_empty() {
                work.push(l);
            }
        }
        while let Some(l) = work.pop() {
            for id in state.carries.of(Local::from_index(l)).iter() {
                if let Some(loan) = self.loans.get(id)
                    && let PlaceRoot::Local(y) = loan.place.root
                    && y.index() < n
                    && !keep.contains(y.index())
                {
                    keep.insert(y.index());
                    if !state.carries.of(y).is_empty() {
                        work.push(y.index());
                    }
                }
            }
        }
        let mut to_clear: Vec<usize> = state
            .carries
            .non_empty_locals()
            .filter(|&l| !keep.contains(l))
            .collect();
        if state.carries.has_fields() {
            for l in state.carries.field_locals() {
                if !keep.contains(l) {
                    to_clear.push(l);
                }
            }
        }
        for l in to_clear {
            state.carries.clear(Local::from_index(l));
        }
        prune_scope_facts(state, &keep);
    }

    #[inline]
    fn prune_dead_loan_idx_fresh(state: &mut State) {
        if state.arith.is_some() {
            Self::prune_dead_loan_idx_fresh_cold(state);
        }
    }

    #[cold]
    fn prune_dead_loan_idx_fresh_cold(state: &mut State) {
        let Some(aux) = &mut state.arith else {
            return;
        };
        if aux.loan_idx_fresh.is_empty() {
            return;
        }
        aux.loan_idx_fresh.retain(|(loan_id, _), _| {
            state
                .carries
                .non_empty_locals()
                .any(|l| state.carries.of(Local::from_index(l)).contains(*loan_id))
        });
        if aux.is_empty() {
            state.arith = None;
        }
    }

    fn loans_overlap(&self, a: &BitSet, b: &BitSet) -> Option<OpLocation> {
        for id_a in a.iter() {
            let Some(la) = self.loans.get(id_a) else {
                continue;
            };
            if la.kind == LoanKind::Reserved {
                continue;
            }
            for id_b in b.iter() {
                if id_a == id_b {
                    return Some(la.origin);
                } else if let Some(lb) = self.loans.get(id_b)
                    && lb.kind != LoanKind::Reserved
                    && la.place.root == lb.place.root
                    && la.place.relation(&lb.place) != PlaceRelation::Disjoint
                {
                    return Some(la.origin);
                }
            }
        }
        None
    }

    fn closure_def_of_place(
        &self,
        place: &Place,
    ) -> Option<(zil_ir::body::ClosureId, zil_ir::body::ArgsId)> {
        let cx = self.body.cx(self.tys);
        type_place(place, &cx).ok().and_then(|t| {
            let mut ty = t.ty();
            while let zil_ir::body::TyKind::Ref { pointee: inner, .. } = self.tys.kind(ty) {
                ty = *inner;
            }
            if let zil_ir::body::TyKind::Closure { def, args } = self.tys.kind(ty) {
                Some((*def, *args))
            } else {
                None
            }
        })
    }

    fn add_closure_mutated_loans(
        &self,
        state: &State,
        closure: &Place,
        mutated: &mut BitSet,
    ) -> u64 {
        let csum = self.closure_def_of_place(closure).and_then(|(def, _)| {
            self.sigs
                .return_summaries
                .and_then(|ms| ms.iter().find(|s| s.closure == Some(def)))
        });
        let cmut = csum.map_or(u64::MAX, |s| s.mutating_captures);
        if cmut != 0 {
            let mut used_fields = false;
            if closure.projections.is_empty()
                && let PlaceRoot::Local(rl) = closure.root
                && let Some(rfields) = state.carries.fields_of(rl)
            {
                let max_bit = if rfields.len() >= 64 {
                    u64::MAX
                } else {
                    (1u64 << rfields.len()) - 1
                };
                if (cmut & !max_bit) == 0 {
                    used_fields = true;
                    for (ci, fl) in rfields.iter().enumerate() {
                        if (cmut & (1u64 << ci)) != 0 {
                            mutated.union_with(fl);
                        }
                    }
                }
            }
            if !used_fields {
                mutated.union_with(&self.reach(state, closure.root));
            }
        }
        csum.map_or(u64::MAX, |s| s.mutating_params)
    }

    fn check_place_ref_conflict(
        &self,
        state: &State,
        place: &Place,
        mutated: &BitSet,
        skip_caps: u64,
    ) -> Result<(), ViolationKind> {
        let cx = self.body.cx(self.tys);
        let Ok(typing) = type_place(place, &cx) else {
            return Ok(());
        };
        let ty = typing.ty();
        if !crate::ty_holds_reference(self.tys, ty) {
            return Ok(());
        }
        if place
            .projections
            .iter()
            .all(|p| matches!(p, Projection::Deref))
            && let Some((def, subst)) = self.closure_def_of_place(place)
            && let Some(cdef) = self.tys.closure(def)
        {
            let has_unskipped_ref_cap = cdef.captures.iter().enumerate().any(|(ci, cap_ty)| {
                let skipped = ci < 64 && (skip_caps & (1u64 << ci)) != 0;
                if skipped {
                    return false;
                }
                let concrete = self.tys.subst_lookup(*cap_ty, subst).unwrap_or(*cap_ty);
                crate::ty_holds_reference(self.tys, concrete)
            });
            if !has_unskipped_ref_cap {
                return Ok(());
            }
            if place.projections.is_empty()
                && let PlaceRoot::Local(l) = place.root
                && let Some(rfields) = state.carries.fields_of(l)
                && cdef.captures.len() == rfields.len()
            {
                for (ci, (cap_ty, fl)) in cdef.captures.iter().zip(rfields.iter()).enumerate() {
                    if ci < 64 && (skip_caps & (1u64 << ci)) != 0 {
                        continue;
                    }
                    let concrete = self.tys.subst_lookup(*cap_ty, subst).unwrap_or(*cap_ty);
                    if crate::ty_holds_reference(self.tys, concrete)
                        && let Some(loan) = self.loans_overlap(fl, mutated)
                    {
                        return Err(ViolationKind::LoanConflict {
                            place: place.clone(),
                            loan,
                        });
                    }
                }
                return Ok(());
            }
        }
        let loans = self.reach_place(state, place);
        if let Some(loan) = self.loans_overlap(&loans, mutated) {
            return Err(ViolationKind::LoanConflict {
                place: place.clone(),
                loan,
            });
        }
        Ok(())
    }

    fn add_closure_mutated_sources(
        &self,
        state: &State,
        closure: &Place,
        base_mutated: &mut BitSet,
        source_mutated: &mut Vec<(usize, BitSet)>,
        exclusive_ancestors: &mut Vec<(Local, usize)>,
        next_source_id: &mut usize,
    ) -> u64 {
        let csum = self.closure_def_of_place(closure).and_then(|(def, _)| {
            self.sigs
                .return_summaries
                .and_then(|ms| ms.iter().find(|s| s.closure == Some(def)))
        });
        let cmut = csum.map_or(u64::MAX, |s| s.mutating_captures);
        if cmut != 0 {
            let mut used_fields = false;
            if closure.projections.is_empty()
                && let PlaceRoot::Local(rl) = closure.root
                && let Some(rfields) = state.carries.fields_of(rl)
            {
                let max_bit = if rfields.len() >= 64 {
                    u64::MAX
                } else {
                    (1u64 << rfields.len()) - 1
                };
                if (cmut & !max_bit) == 0 {
                    used_fields = true;
                    for (ci, fl) in rfields.iter().enumerate() {
                        if (cmut & (1u64 << ci)) != 0 && !fl.is_empty() {
                            let src_id = *next_source_id;
                            *next_source_id += 1;
                            source_mutated.push((src_id, fl.clone()));
                            for lid in fl.iter() {
                                if let Some(loan) = self.loans.get(lid)
                                    && loan.kind == LoanKind::Exclusive
                                    && loan
                                        .place
                                        .projections
                                        .iter()
                                        .all(|pr| matches!(pr, Projection::Deref))
                                    && let PlaceRoot::Local(parent) = loan.place.root
                                    && !exclusive_ancestors.contains(&(parent, src_id))
                                {
                                    exclusive_ancestors.push((parent, src_id));
                                }
                            }
                        }
                    }
                }
            }
            if !used_fields {
                base_mutated.union_with(&self.reach(state, closure.root));
            }
        }
        csum.map_or(u64::MAX, |s| s.mutating_params)
    }

    /// Rejects any call that may structurally mutate a `Vec`, `Pool`, or `ScopeArena`
    /// while a reference borrowing from overlapping storage is live or passed
    /// concurrently into the same call.
    pub(crate) fn check_store_mutation_conflict(
        &self,
        state: &State,
        term: &Terminator,
        at: OpLocation,
    ) -> Result<(), ViolationKind> {
        use zil_ir::body::{Callee, IntrinsicOp, Operand};
        let Terminator::Call {
            callee, args, dest, ..
        } = term
        else {
            return Ok(());
        };
        let mut base_mutated = self.empty_loans();
        let mut arg_mutated: Vec<(usize, BitSet)> = Vec::new();
        let mut exclusive_borrow_ancestors: Vec<(Local, usize)> = Vec::new();
        let mut next_source_id = args.len();
        let mut thread_parent_mut_caps = 0u64;
        let mut closure_mut_caps = 0u64;
        let mut mutated_arg_mask = 0u64;
        match callee {
            Callee::Intrinsic(op) if crate::is_structural_mutation(*op) => {
                mutated_arg_mask = 1u64;
                if let Some(Operand::Copy(p) | Operand::Move(p)) = args.first() {
                    let loans = self.reach_mutated(state, p.root);
                    if !loans.is_empty() {
                        arg_mutated.push((0, loans));
                    }
                }
            }
            Callee::Intrinsic(op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart)) => {
                let cidx = if *op == IntrinsicOp::TaskReserveStart {
                    2
                } else {
                    1
                };
                if let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(cidx) {
                    thread_parent_mut_caps = self
                        .closure_def_of_place(p)
                        .and_then(|(def, _)| {
                            self.sigs
                                .return_summaries
                                .and_then(|ms| ms.iter().find(|s| s.closure == Some(def)))
                        })
                        .map_or(0, |s| s.mutating_captures);
                    let _ = self.add_closure_mutated_sources(
                        state,
                        p,
                        &mut base_mutated,
                        &mut arg_mutated,
                        &mut exclusive_borrow_ancestors,
                        &mut next_source_id,
                    );
                }
            }
            Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                for arg in args {
                    if let Operand::Copy(p) | Operand::Move(p) = arg {
                        let _ = self.add_closure_mutated_loans(state, p, &mut base_mutated);
                    }
                }
            }
            Callee::Direct(g) => {
                let gmut = self
                    .sigs
                    .return_summaries
                    .and_then(|ms| ms.get(g.index()))
                    .map_or(0, |s| s.mutating_params);
                mutated_arg_mask = gmut;
                for (ai, arg) in args.iter().enumerate() {
                    if (ai >= 64 || (gmut & (1u64 << ai)) != 0)
                        && let Operand::Copy(p) | Operand::Move(p) = arg
                    {
                        let loans = self.reach_mutated(state, p.root);
                        if !loans.is_empty() {
                            arg_mutated.push((ai, loans));
                        }
                    }
                }
            }
            Callee::Closure { closure, .. } => {
                closure_mut_caps = self
                    .closure_def_of_place(closure)
                    .and_then(|(def, _)| {
                        self.sigs
                            .return_summaries
                            .and_then(|ms| ms.iter().find(|s| s.closure == Some(def)))
                    })
                    .map_or(0, |s| s.mutating_captures);
                let pmut = self.add_closure_mutated_sources(
                    state,
                    closure,
                    &mut base_mutated,
                    &mut arg_mutated,
                    &mut exclusive_borrow_ancestors,
                    &mut next_source_id,
                );
                mutated_arg_mask = pmut;
                for (ai, arg) in args.iter().enumerate() {
                    if (ai >= 64 || (pmut & (1u64 << ai)) != 0)
                        && let Operand::Copy(p) | Operand::Move(p) = arg
                    {
                        let loans = self.reach_mutated(state, p.root);
                        if !loans.is_empty() {
                            arg_mutated.push((ai, loans));
                        }
                    }
                }
            }
            Callee::Indirect(_) | Callee::DynSlot { .. } | Callee::Foreign(_) => {
                let cx = self.body.cx(self.tys);
                for (ai, arg) in args.iter().enumerate() {
                    if let Operand::Copy(p) | Operand::Move(p) = arg
                        && type_place(p, &cx).map_or(true, |t| {
                            crate::ty_holds_mut_container_ref(self.tys, t.ty())
                        })
                    {
                        if ai < 64 {
                            mutated_arg_mask |= 1u64 << ai;
                        }
                        let loans = self.reach_mutated(state, p.root);
                        if !loans.is_empty() {
                            arg_mutated.push((ai, loans));
                        }
                    }
                }
            }
            Callee::Intrinsic(_) => {}
        }

        let mut mutated = base_mutated.clone();
        for (_, am) in &arg_mutated {
            mutated.union_with(am);
        }
        if mutated.is_empty() {
            return Ok(());
        }

        // 1. Live references surviving past this call cannot alias the mutated store.
        let live_after = self.live.after(at);
        let overwritten_local = if dest.projections.is_empty() {
            dest.as_local()
        } else {
            None
        };
        let self_closure_skip = match callee {
            Callee::Intrinsic(op @ (IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart)) => {
                let cidx = if *op == IntrinsicOp::TaskReserveStart {
                    2
                } else {
                    1
                };
                match args.get(cidx) {
                    Some(Operand::Copy(p) | Operand::Move(p)) if p.projections.is_empty() => {
                        p.as_local().map(|l| (l, thread_parent_mut_caps))
                    }
                    _ => None,
                }
            }
            Callee::Closure { closure, .. }
                if closure
                    .projections
                    .iter()
                    .all(|p| matches!(p, Projection::Deref)) =>
            {
                match closure.root {
                    PlaceRoot::Local(l) => Some((l, closure_mut_caps)),
                    _ => None,
                }
            }
            Callee::Direct(_)
            | Callee::Indirect(_)
            | Callee::Closure { .. }
            | Callee::DynSlot { .. }
            | Callee::Foreign(_)
            | Callee::Intrinsic(_) => None,
        };
        let mut mutated_arg_locals: Vec<Local> = Vec::new();
        // Locals uniquely borrowed exclusively by mutated argument `ai` (for example,
        // `mut_cb` when passing `mut_cb~` into a borrow-forwarded `#Fn~` parameter, or
        // `p: Pool~` when spawning `go p.put(42)` via exclusive reborrow `p.*~`).
        // They are exempt from conflicting with that source's own mutation (their active
        // exclusive reborrow already blocks concurrent access until completion), while
        // remaining checked against `base_mutated` and every other mutated source `aj != ai`.
        for (ai, arg) in args.iter().enumerate() {
            if (ai >= 64 || (mutated_arg_mask & (1u64 << ai)) != 0)
                && let Operand::Copy(p) | Operand::Move(p) = arg
                && p.projections.is_empty()
                && let Some(l) = p.as_local()
            {
                mutated_arg_locals.push(l);
                let mut cur = l;
                let mut seen: Vec<Local> = vec![l];
                loop {
                    let carried = state.carries.of(cur);
                    if carried.is_empty() {
                        break;
                    }
                    let mut single_parent: Option<Local> = None;
                    let mut ok = true;
                    for lid in carried.iter() {
                        let Some(loan) = self.loans.get(lid) else {
                            ok = false;
                            break;
                        };
                        if loan.kind != LoanKind::Exclusive
                            || !loan
                                .place
                                .projections
                                .iter()
                                .all(|pr| matches!(pr, Projection::Deref))
                        {
                            ok = false;
                            break;
                        }
                        let PlaceRoot::Local(parent) = loan.place.root else {
                            ok = false;
                            break;
                        };
                        match single_parent {
                            None => single_parent = Some(parent),
                            Some(prev) if prev == parent => {}
                            Some(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    let Some(parent) = single_parent.filter(|_| ok) else {
                        break;
                    };
                    if seen.contains(&parent) {
                        break;
                    }
                    seen.push(parent);
                    exclusive_borrow_ancestors.push((parent, ai));
                    cur = parent;
                }
            }
        }
        for l_idx in live_after.iter() {
            let l = Local::from_index(l_idx);
            if Some(l) == overwritten_local || mutated_arg_locals.contains(&l) {
                continue;
            }
            let skip = match self_closure_skip {
                Some((cl, mask)) if cl == l => mask,
                _ => 0,
            };
            if let Some(&(_, owner_ai)) = exclusive_borrow_ancestors
                .iter()
                .find(|&&(anc, _)| anc == l)
            {
                let mut other_mutated = base_mutated.clone();
                for (aj, am) in &arg_mutated {
                    if *aj != owner_ai {
                        other_mutated.union_with(am);
                    }
                }
                if !other_mutated.is_empty() {
                    self.check_place_ref_conflict(state, &Place::local(l), &other_mutated, skip)?;
                }
                continue;
            }
            self.check_place_ref_conflict(state, &Place::local(l), &mutated, skip)?;
        }

        // 2. Reference arguments passed into this call cannot alias the mutated store.
        for (ai, arg) in args.iter().enumerate() {
            if ai < 64 && (mutated_arg_mask & (1u64 << ai)) != 0 {
                continue;
            }
            if let Operand::Copy(p) | Operand::Move(p) = arg {
                let skip = if (matches!(callee, Callee::Intrinsic(IntrinsicOp::GoSpawn)) && ai == 1)
                    || (matches!(callee, Callee::Intrinsic(IntrinsicOp::TaskReserveStart))
                        && ai == 2)
                {
                    thread_parent_mut_caps
                } else {
                    0
                };
                self.check_place_ref_conflict(state, p, &mutated, skip)?;
            }
        }

        // 3. Reference captures of the invoked closure (e.g., `outer()` capturing
        //    both `p` and `s`) cannot alias the mutated store.
        if let Callee::Closure { closure, .. } = callee {
            self.check_place_ref_conflict(state, closure, &mutated, closure_mut_caps)?;
        }

        Ok(())
    }
}

/// Extracts well-formedness implied outlives edges `(longer, shorter)` from a
/// parameter type: any reference `Ref { region: Param(outer), pointee }` (or
/// `ScopePtr`) implies every region `inner` referenced inside `pointee` lives
/// at least as long as `outer` (`inner >= outer`).
fn collect_param_implied_outlives(
    tys: &TyTable,
    ty: TyId,
    edges: &mut Vec<(u32, u32)>,
    visiting: &mut Vec<TyId>,
) {
    if visiting.contains(&ty) {
        return;
    }
    let Some(kind) = tys.get(ty) else {
        return;
    };
    visiting.push(ty);
    match kind {
        TyKind::Ref {
            region: Region::Param(outer),
            pointee,
            ..
        }
        | TyKind::ScopePtr {
            region: Region::Param(outer),
            pointee,
            ..
        } => {
            for inner in tys.regions_in(*pointee) {
                if inner != *outer && !edges.contains(&(inner, *outer)) {
                    edges.push((inner, *outer));
                }
            }
            collect_param_implied_outlives(tys, *pointee, edges, visiting);
        }
        TyKind::Ref { pointee, .. }
        | TyKind::ScopePtr { pointee, .. }
        | TyKind::RawPtr { pointee, .. }
        | TyKind::Array {
            element: pointee, ..
        }
        | TyKind::Slice(pointee) => collect_param_implied_outlives(tys, *pointee, edges, visiting),
        TyKind::Tuple(items) => {
            for &t in items {
                collect_param_implied_outlives(tys, t, edges, visiting);
            }
        }
        TyKind::ErrorUnion { ok, err } => {
            collect_param_implied_outlives(tys, *ok, edges, visiting);
            collect_param_implied_outlives(tys, *err, edges, visiting);
        }
        TyKind::Adt { args, .. } => {
            if let Some(a) = tys.get_args(*args) {
                for &t in &a.tys {
                    collect_param_implied_outlives(tys, t, edges, visiting);
                }
            }
        }
        TyKind::Unit
        | TyKind::Bool
        | TyKind::Never
        | TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Param(_)
        | TyKind::Opaque(_) => {}
    }
    visiting.pop();
}

/// Classifies `Region::Param` occurrences in a function's return type into
/// `covariant` vs `invariant` positions. Only regions occurring strictly in
/// covariant positions (never behind `&mut` pointees, `BoxDyn`, `FnPtr`, etc.)
/// may accept longer implied-outlives regions on return.
fn collect_result_region_variance(
    tys: &TyTable,
    ty: TyId,
    in_invariant: bool,
    covariant: &mut Vec<u32>,
    invariant: &mut Vec<u32>,
    visiting: &mut Vec<TyId>,
) {
    if visiting.contains(&ty) {
        return;
    }
    let Some(kind) = tys.get(ty) else {
        return;
    };
    let push_reg = |r: u32, is_inv: bool, cov: &mut Vec<u32>, inv: &mut Vec<u32>| {
        if is_inv {
            if !inv.contains(&r) {
                inv.push(r);
            }
        } else if !cov.contains(&r) {
            cov.push(r);
        }
    };
    visiting.push(ty);
    match kind {
        TyKind::Ref {
            mutability,
            region,
            pointee,
        } => {
            if let Region::Param(r) = region {
                push_reg(*r, in_invariant, covariant, invariant);
            }
            collect_result_region_variance(
                tys,
                *pointee,
                in_invariant || matches!(mutability, Mutability::Exclusive),
                covariant,
                invariant,
                visiting,
            );
        }
        TyKind::ScopePtr {
            region, pointee, ..
        } => {
            if let Region::Param(r) = region {
                // Scope identity `@p` in `T@p` is strictly invariant (`spec/scope.md §3`);
                // it can never shorten covariantly via borrow outlives.
                push_reg(*r, true, covariant, invariant);
            }
            collect_result_region_variance(tys, *pointee, true, covariant, invariant, visiting);
        }
        TyKind::Array {
            element: pointee, ..
        }
        | TyKind::Slice(pointee) => {
            collect_result_region_variance(
                tys,
                *pointee,
                in_invariant,
                covariant,
                invariant,
                visiting,
            );
        }
        TyKind::Tuple(items) => {
            for &t in items {
                collect_result_region_variance(
                    tys,
                    t,
                    in_invariant,
                    covariant,
                    invariant,
                    visiting,
                );
            }
        }
        TyKind::ErrorUnion { ok, err } => {
            collect_result_region_variance(tys, *ok, in_invariant, covariant, invariant, visiting);
            collect_result_region_variance(tys, *err, in_invariant, covariant, invariant, visiting);
        }
        TyKind::Adt { args, .. } => {
            if let Some(a) = tys.get_args(*args) {
                for r in &a.regions {
                    if let Region::Param(idx) = r {
                        // Treat ADT region parameters conservatively as invariant unless proven covariant.
                        push_reg(*idx, true, covariant, invariant);
                    }
                }
                for &t in &a.tys {
                    collect_result_region_variance(
                        tys,
                        t,
                        in_invariant,
                        covariant,
                        invariant,
                        visiting,
                    );
                }
            }
        }
        TyKind::Unit
        | TyKind::Bool
        | TyKind::Never
        | TyKind::Int(_)
        | TyKind::Float(_)
        | TyKind::RawPtr { .. }
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Param(_)
        | TyKind::Opaque(_) => {
            for r in tys.regions_in(ty) {
                push_reg(r, true, covariant, invariant);
            }
        }
    }
    visiting.pop();
}
