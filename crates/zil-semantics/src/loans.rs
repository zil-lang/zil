//! Loan table and local liveness of one body.
//!
//! Both are pure functions of the IR, built deterministically, so a solver
//! and a checker obtain identical numbering without trusting each other.
//! Certificates name loans by [`LoanOrigin`] and the checker resolves them
//! here; the place and kind of a loan are never taken from a claim.
//!
//! Liveness is not a certificate claim: it is derived from the body alone by
//! a monotone backward fixpoint bounded by `blocks × (locals + 1)` rounds.

use crate::state::BitSet;
use zil_ir::body::{
    AdtKind, Body, Callee, FieldAccessSpec, FieldRef, FnId, InstructionKind, LoanOrigin, Local,
    Mutability, OpLocation, Operand, Place, PlaceAccess, PlaceRoot, Rvalue, Sigs,
    StateContractClause, Terminator, TyKind, TyTable, VariantIdx, type_place,
};

/// Loan id 0 is the pseudo-loan standing for storage outside the body.
pub const EXTERNAL: usize = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoanKind {
    Shared,
    Exclusive,
}

impl LoanKind {
    /// Whether the holder may write the borrowed storage.
    pub fn writes(self) -> bool {
        match self {
            LoanKind::Shared => false,
            LoanKind::Exclusive => true,
        }
    }
}

/// Metadata when a loan borrows through a `ScopePtr` (`zil_scope.md §4.2–§4.3, §7.1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeSlotLoan {
    /// Local holding the `ScopePtr` that was dereferenced (if directly local-rooted).
    pub ptr_local: Option<Local>,
    /// Root pointee type of the `ScopePtr` (whole-slot type for §11.1 separation).
    pub root_ty: zil_ir::body::TyId,
    /// Projection suffix AFTER the `ScopePtr` deref.
    pub suffix: Vec<zil_ir::body::Projection>,
    /// Whether `suffix` contains another `Deref`/`CompactDeref` (disables `a != b` proof).
    pub has_inner_deref: bool,
    /// Explicit `Region::Param(r)` of the `ScopePtr` type, if any.
    pub static_region: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loan {
    pub origin: OpLocation,
    pub place: Place,
    pub kind: LoanKind,
    /// The borrowed storage itself belongs to this body's frame (no `Deref`
    /// on the path): letting the loan outlive the body is always dangling.
    pub anchored: bool,
    /// The borrowed storage may itself hold addresses, so writes through the
    /// loan can store further loans into it.
    pub stores_addresses: bool,
    /// Whether this loan was created by `IntrinsicOp::StoreBorrow` (`store_at`
    /// / `store_at_mut`) or `IntrinsicOp::PoolGet` (`pool.get` / `pool.get_mut`).
    pub is_store_borrow: bool,
    /// Whether `place` is proven to denote a unique owning storage location in
    /// the current frame (not a `Desc` indirection and no `Deref` projection).
    /// Distinct-root `StoreBorrow` loans are proven apart only when both loans
    /// have `proven_unique_owner == true`.
    pub proven_unique_owner: bool,
    /// When `place` traverses one or more `Deref` projections, the explicit
    /// `Region::Param(r)` of the reference dereferenced by the last `Deref`,
    /// if any. `None` for anchored local loans or derefs through an unannotated
    /// (`Region::Static`) reference.
    pub deref_region: Option<u32>,
    /// When this loan is a single-use receiver borrow passed to a method with a
    /// bounded field-level contract (`with self{...}`) or intra-package SCC
    /// summary, lists the exact `(FieldRef, LoanKind)` footprint on `place`
    /// (`zil_scope.md §7.3–§7.4`). `None` covers the entire `place`.
    pub field_mask: Option<Vec<(FieldRef, LoanKind)>>,
    /// When this loan borrows through a `ScopePtr` (`h.f^`/`h.f~`/`h.*^`/`h.*~`),
    /// records the `(type, field_path, ptr_local)` metadata for `(scope, type, field)` conflict checks.
    pub scope_slot: Option<ScopeSlotLoan>,
    /// When this loan is a single-use receiver borrow passed directly to
    /// `IntrinsicOp::VecBorrow` (`v.at(i)` / `v.at_mut(i)`), records the
    /// element index local `i` so two `VecBorrow` loans on the same `Vec`
    /// with proven `i != j` (and unmodified indices) can coexist while still
    /// blocking structural mutations (`push`/`reserve`/`pop`/`truncate`/move).
    pub vec_elem_index: Option<Local>,
}

#[derive(Clone, Debug)]
pub struct LoanTable {
    /// Index 0 is `EXTERNAL`; indices `1..=region_count` are `Region(0..region_count)`.
    region_count: u32,
    loans: Vec<Option<Loan>>,
    by_origin: std::collections::HashMap<OpLocation, usize>,
    /// Per-local bitset of loan ids whose `place.root == PlaceRoot::Local(l)`.
    loans_by_local: Vec<BitSet>,
    /// Per-local bitset of anchored loan ids whose `place.root == PlaceRoot::Local(l)`.
    anchored_loans_by_local: Vec<BitSet>,
    /// Per-capture bitset of loan ids whose `place.root == PlaceRoot::Capture(c)`.
    loans_by_capture: Vec<BitSet>,
    /// Bitset of loan ids whose `scope_slot.is_some()`.
    scope_slot_loans: BitSet,
}

pub fn effective_receiver_fields(sigs: &Sigs<'_>, callee: FnId) -> Option<Vec<FieldAccessSpec>> {
    let sig = sigs.functions.get(callee.index())?;
    let bounded = sig
        .state_contracts
        .contains(&StateContractClause::ReceiverFieldsBounded);
    if bounded {
        let mut fields = Vec::new();
        for c in &sig.state_contracts {
            if let StateContractClause::ReceiverFieldAccess { field, write } = *c {
                fields.push(FieldAccessSpec { field, write });
            }
        }
        return Some(fields);
    }
    if sig
        .state_contracts
        .contains(&StateContractClause::ExportedReceiverWhole)
    {
        return None;
    }
    sigs.return_summaries
        .and_then(|s| s.get(callee.index()))
        .and_then(|s| s.receiver_fields.clone())
}

fn local_used_only_as_call_arg0(
    body: &Body,
    block_idx: usize,
    def_inst_idx: usize,
    tmp: Local,
) -> Option<FnId> {
    let mut target_fn: Option<FnId> = None;
    for (bi, b) in body.blocks.iter().enumerate() {
        for (ii, inst) in b.instructions.iter().enumerate() {
            if bi == block_idx && ii == def_inst_idx {
                continue;
            }
            if matches!(
                inst.kind,
                InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) if l == tmp
            ) {
                continue;
            }
            for acc in inst.kind.accesses() {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
        let mut matched_call = false;
        if let Terminator::Call {
            callee: Callee::Direct(fid),
            args,
            dest: call_dest,
            ..
        } = &b.terminator
            && matches!(
                args.first(),
                Some(Operand::Copy(p) | Operand::Move(p)) if p.as_local() == Some(tmp)
            )
        {
            if target_fn.is_some() || call_dest.root == PlaceRoot::Local(tmp) {
                return None;
            }
            for arg in args.iter().skip(1) {
                if let Operand::Copy(p) | Operand::Move(p) = arg
                    && p.root == PlaceRoot::Local(tmp)
                {
                    return None;
                }
            }
            target_fn = Some(*fid);
            matched_call = true;
        }
        if !matched_call {
            for acc in b.terminator.accesses() {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
        for (kind, _) in b.terminator.edges() {
            for acc in b.terminator.edge_accesses(kind) {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
    }
    target_fn
}

/// If `tmp` (created at `(block_idx, def_inst_idx)`) is used ONLY as `args[0]` of a
/// single `IntrinsicOp::VecBorrow` call in the same block, returns the index local `i`
/// (resolving a single unmodified same-block copy `tmp_i = Copy(i)` if present).
fn local_used_only_as_vec_borrow_arg0(
    body: &Body,
    block_idx: usize,
    def_inst_idx: usize,
    tmp: Local,
) -> Option<Local> {
    let mut target_idx: Option<Local> = None;
    for (bi, b) in body.blocks.iter().enumerate() {
        for (ii, inst) in b.instructions.iter().enumerate() {
            if bi == block_idx && ii == def_inst_idx {
                continue;
            }
            if matches!(
                inst.kind,
                InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) if l == tmp
            ) {
                continue;
            }
            for acc in inst.kind.accesses() {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
        let mut matched_call = false;
        if let Terminator::Call {
            callee: Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecBorrow { .. }),
            args,
            dest: call_dest,
            ..
        } = &b.terminator
            && bi == block_idx
            && args.len() == 2
            && matches!(
                args.first(),
                Some(Operand::Copy(p) | Operand::Move(p)) if p.as_local() == Some(tmp)
            )
        {
            if target_idx.is_some() || call_dest.root == PlaceRoot::Local(tmp) {
                return None;
            }
            let raw_idx = match &args[1] {
                Operand::Copy(p) | Operand::Move(p) => p.as_local()?,
                Operand::Const(_) | Operand::Pooled(_) => return None,
            };
            if raw_idx == tmp {
                return None;
            }
            // Check whether `raw_idx` was simply copied from an existing local `orig`
            // between `def_inst_idx + 1` and the block end (with no writes to `orig`).
            let mut resolved = raw_idx;
            let mut def_of_raw: Option<usize> = None;
            for (ii, inst) in b.instructions.iter().enumerate().skip(def_inst_idx + 1) {
                if let InstructionKind::Assign {
                    dest,
                    value: Rvalue::Use(Operand::Copy(src) | Operand::Move(src)),
                } = &inst.kind
                    && dest.as_local() == Some(raw_idx)
                    && let Some(orig) = src.as_local()
                {
                    if def_of_raw.is_some() {
                        return None;
                    }
                    resolved = orig;
                    def_of_raw = Some(ii);
                }
            }
            // Reject if `resolved` is written anywhere between the Ref and the VecBorrow call.
            for inst in b.instructions.iter().skip(def_inst_idx + 1) {
                for acc in inst.kind.accesses() {
                    if acc.place.root == PlaceRoot::Local(resolved)
                        && !matches!(
                            acc.access,
                            PlaceAccess::Copy
                                | PlaceAccess::InspectTag
                                | PlaceAccess::InspectLen
                                | PlaceAccess::Borrow(Mutability::Shared)
                                | PlaceAccess::AddrOf { .. }
                        )
                    {
                        return None;
                    }
                }
            }
            target_idx = Some(resolved);
            matched_call = true;
        }
        if !matched_call {
            for acc in b.terminator.accesses() {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
        for (kind, _) in b.terminator.edges() {
            for acc in b.terminator.edge_accesses(kind) {
                if acc.place.root == PlaceRoot::Local(tmp) {
                    return None;
                }
            }
        }
    }
    target_idx
}

/// Extracts `ScopeSlotLoan` metadata when `place` dereferences a `TyKind::ScopePtr`.
pub(crate) fn extract_scope_slot(
    place: &Place,
    cx: &dyn zil_ir::body::PlaceTypes,
    tys: &TyTable,
) -> Option<ScopeSlotLoan> {
    let mut current_ty = match place.root {
        PlaceRoot::Local(l) => cx.local_ty(l)?,
        PlaceRoot::Capture(i) => cx.capture_ty(i)?,
    };
    let mut found: Option<(usize, zil_ir::body::TyId, Option<u32>)> = None;
    for (idx, step) in place.projections.iter().enumerate() {
        if matches!(
            step,
            zil_ir::body::Projection::Deref | zil_ir::body::Projection::CompactDeref(_)
        ) && let Some(TyKind::ScopePtr {
            pointee, region, ..
        }) = tys.get(current_ty)
        {
            let static_region = match region {
                zil_ir::body::Region::Param(r) => Some(*r),
                zil_ir::body::Region::Static | zil_ir::body::Region::Var(_) => None,
            };
            found = Some((idx, *pointee, static_region));
        }
        let prefix = Place {
            root: place.root,
            projections: place.projections[..=idx].to_vec(),
        };
        current_ty = type_place(&prefix, cx).ok()?.ty();
    }
    let (deref_idx, root_ty, static_region) = found?;
    let ptr_local = if deref_idx == 0 {
        match place.root {
            PlaceRoot::Local(l) => Some(l),
            PlaceRoot::Capture(_) => None,
        }
    } else {
        None
    };
    let suffix = place.projections[deref_idx + 1..].to_vec();
    let has_inner_deref = suffix.iter().any(|p| {
        matches!(
            p,
            zil_ir::body::Projection::Deref | zil_ir::body::Projection::CompactDeref(_)
        )
    });
    Some(ScopeSlotLoan {
        ptr_local,
        root_ty,
        suffix,
        has_inner_deref,
        static_region,
    })
}

impl LoanTable {
    pub fn build(body: &Body, tys: &TyTable, sigs: &Sigs<'_>) -> Self {
        let mut region_count = 0u32;
        for p in body.params() {
            if let Some(d) = body.locals.get(p.index()) {
                for r in tys.regions_in(d.ty) {
                    region_count = region_count.max(r + 1);
                }
            }
        }
        for &cap_ty in &body.captures {
            for r in tys.regions_in(cap_ty) {
                region_count = region_count.max(r + 1);
            }
        }
        for r in tys.regions_in(body.result) {
            region_count = region_count.max(r + 1);
        }
        let mut loans = vec![None; 1 + region_count as usize];
        let cx = body.cx(tys);
        for (b, block) in body.blocks.iter().enumerate() {
            for (i, inst) in block.instructions.iter().enumerate() {
                let (dest_place, value) = match &inst.kind {
                    InstructionKind::Assign { dest, value } => (dest, value),
                    InstructionKind::Drop { .. }
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::Replace { .. }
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
                    | InstructionKind::SerialExit { .. }
                    | InstructionKind::RegisterDefer { .. } => continue,
                };
                let (place, kind) = match value {
                    Rvalue::Ref {
                        place, mutability, ..
                    }
                    | Rvalue::SliceRef {
                        place, mutability, ..
                    } => (
                        place,
                        match mutability {
                            Mutability::Shared => LoanKind::Shared,
                            Mutability::Exclusive => LoanKind::Exclusive,
                        },
                    ),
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
                    | Rvalue::StaticUtf(_) => continue,
                };
                let place_ty = type_place(place, &cx).ok().map(|t| t.ty());
                let stores_addresses = place_ty.map(|t| tys.holds_address(t)).unwrap_or(true);
                let closure_kind = body.closure.and_then(|c| tys.closure(c)).map(|c| c.kind);
                let anchored = place.first_deref().is_none()
                    || (matches!(place.root, PlaceRoot::Capture(_))
                        && matches!(
                            closure_kind,
                            Some(zil_ir::body::ClosureKind::Fn | zil_ir::body::ClosureKind::FnMut)
                        )
                        && kind == LoanKind::Exclusive);
                let proven_unique_owner =
                    place.first_deref().is_none() && matches!(place.root, PlaceRoot::Local(_));
                let deref_region = place
                    .projections
                    .iter()
                    .rposition(|p| {
                        matches!(
                            p,
                            zil_ir::body::Projection::Deref
                                | zil_ir::body::Projection::CompactDeref(_)
                        )
                    })
                    .and_then(|idx| {
                        let prefix = Place {
                            root: place.root,
                            projections: place.projections[..idx].to_vec(),
                        };
                        let t = type_place(&prefix, &cx).ok()?.ty();
                        match tys.get(t) {
                            Some(
                                zil_ir::body::TyKind::Ref {
                                    region: zil_ir::body::Region::Param(r),
                                    ..
                                }
                                | zil_ir::body::TyKind::ScopePtr {
                                    region: zil_ir::body::Region::Param(r),
                                    ..
                                },
                            ) => Some(*r),
                            _ => None,
                        }
                    });
                let scope_slot = extract_scope_slot(place, &cx, tys);
                let field_mask = if matches!(value, Rvalue::Ref { .. })
                    && let Some(tmp) = dest_place.as_local()
                    && let Some(fid) = local_used_only_as_call_arg0(body, b, i, tmp)
                    && let Some(pt) = place_ty
                    && let Some(&TyKind::Adt { adt, args }) = tys.get(pt)
                    && tys.adt(adt).kind == AdtKind::Record
                    && let Some(specs) = effective_receiver_fields(sigs, fid)
                {
                    let mask: Vec<(FieldRef, LoanKind)> = specs
                        .into_iter()
                        .map(|sp| {
                            let fk = if sp.write && kind == LoanKind::Exclusive {
                                LoanKind::Exclusive
                            } else {
                                LoanKind::Shared
                            };
                            (
                                FieldRef {
                                    adt,
                                    variant: VariantIdx(0),
                                    field: sp.field,
                                    args,
                                },
                                fk,
                            )
                        })
                        .collect();
                    Some(mask)
                } else {
                    None
                };
                let vec_elem_index = if matches!(value, Rvalue::Ref { .. })
                    && let Some(tmp) = dest_place.as_local()
                    && place_ty.is_some_and(|pt| {
                        matches!(
                            tys.get(pt),
                            Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                        )
                    }) {
                    local_used_only_as_vec_borrow_arg0(body, b, i, tmp)
                } else {
                    None
                };
                loans.push(Some(Loan {
                    origin: OpLocation {
                        block: zil_ir::body::BlockId::from_index(b),
                        instruction: Some(i as u32),
                    },
                    place: place.clone(),
                    kind,
                    anchored,
                    stores_addresses,
                    is_store_borrow: false,
                    proven_unique_owner,
                    deref_region,
                    field_mask,
                    scope_slot,
                    vec_elem_index,
                }));
            }
        }
        let loan_len = loans.len();
        let mut by_origin = std::collections::HashMap::with_capacity(
            loan_len.saturating_sub(1 + region_count as usize),
        );
        let mut loans_by_local = vec![BitSet::new(loan_len); body.locals.len()];
        let mut anchored_loans_by_local = vec![BitSet::new(loan_len); body.locals.len()];
        let mut scope_slot_loans = BitSet::new(loan_len);
        let capture_len = body
            .closure
            .and_then(|c| tys.closure(c))
            .map_or(0, |c| c.captures.len());
        let mut loans_by_capture = vec![BitSet::new(loan_len); capture_len];
        for (idx, loan) in loans.iter().enumerate() {
            if let Some(l) = loan {
                by_origin.entry(l.origin).or_insert(idx);
                if l.scope_slot.is_some() {
                    scope_slot_loans.insert(idx);
                }
                match l.place.root {
                    PlaceRoot::Local(loc) => {
                        let li = loc.index();
                        if li >= loans_by_local.len() {
                            loans_by_local.resize(li + 1, BitSet::new(loan_len));
                            anchored_loans_by_local.resize(li + 1, BitSet::new(loan_len));
                        }
                        loans_by_local[li].insert(idx);
                        if l.anchored {
                            anchored_loans_by_local[li].insert(idx);
                        }
                    }
                    PlaceRoot::Capture(cap) => {
                        let ci = cap as usize;
                        if ci >= loans_by_capture.len() {
                            loans_by_capture.resize(ci + 1, BitSet::new(loan_len));
                        }
                        loans_by_capture[ci].insert(idx);
                    }
                }
            }
        }
        LoanTable {
            region_count,
            loans,
            by_origin,
            loans_by_local,
            anchored_loans_by_local,
            loans_by_capture,
            scope_slot_loans,
        }
    }

    /// Number of loan ids including `EXTERNAL` and region parameter pseudo-loans.
    pub fn len(&self) -> usize {
        self.loans.len()
    }
    pub fn is_empty(&self) -> bool {
        self.loans.len() <= 1 + self.region_count as usize
    }
    pub fn region_loan(&self, region: u32) -> Option<usize> {
        (region < self.region_count).then_some(1 + region as usize)
    }
    pub fn loan_region(&self, id: usize) -> Option<u32> {
        if id >= 1 && id <= self.region_count as usize {
            Some((id - 1) as u32)
        } else {
            None
        }
    }
    pub fn get(&self, id: usize) -> Option<&Loan> {
        self.loans.get(id).and_then(Option::as_ref)
    }
    /// All loan ids rooted at `root`, if any exist in this table.
    #[inline]
    pub fn loans_for_root(&self, root: PlaceRoot) -> Option<&BitSet> {
        let mask = match root {
            PlaceRoot::Local(l) => self.loans_by_local.get(l.index())?,
            PlaceRoot::Capture(c) => self.loans_by_capture.get(c as usize)?,
        };
        (!mask.is_empty()).then_some(mask)
    }
    /// All anchored loan ids rooted at `local`, if any exist in this table.
    #[inline]
    pub fn anchored_loans_for_local(&self, local: Local) -> Option<&BitSet> {
        let mask = self.anchored_loans_by_local.get(local.index())?;
        (!mask.is_empty()).then_some(mask)
    }
    /// All loan ids that borrow through a `ScopePtr`.
    #[inline]
    pub fn scope_slot_loans(&self) -> Option<&BitSet> {
        (!self.scope_slot_loans.is_empty()).then_some(&self.scope_slot_loans)
    }
    pub fn resolve(&self, origin: LoanOrigin) -> Option<usize> {
        match origin {
            LoanOrigin::External => Some(EXTERNAL),
            LoanOrigin::Region(r) => self.region_loan(r),
            LoanOrigin::At(at) => self.by_origin.get(&at).copied(),
        }
    }
    pub fn origin(&self, id: usize) -> LoanOrigin {
        if let Some(r) = self.loan_region(id) {
            return LoanOrigin::Region(r);
        }
        match self.get(id) {
            Some(l) => LoanOrigin::At(l.origin),
            None => LoanOrigin::External,
        }
    }
    /// The loan created by the instruction at `at`, if any.
    pub fn created_at(&self, at: OpLocation) -> Option<usize> {
        self.resolve(LoanOrigin::At(at))
    }
}

/// Live locals before every instruction and before every terminator.
#[derive(Clone, Debug)]
pub struct Liveness {
    /// `before[b][i]` for `i < len`; `before[b][len]` precedes the terminator.
    before: Vec<Vec<BitSet>>,
}

fn root_local(place: &Place) -> Option<Local> {
    match place.root {
        PlaceRoot::Local(l) => Some(l),
        PlaceRoot::Capture(_) => None,
    }
}

/// Applies one access backwards: whole-local initialization kills, every
/// other access of a local-rooted place is a use.
fn step_back(live: &mut BitSet, place: &Place, access: PlaceAccess) {
    let Some(l) = root_local(place) else { return };
    match access {
        PlaceAccess::Init if place.projections.is_empty() => live.remove(l.index()),
        PlaceAccess::AddrOf { .. } if place.first_deref().is_none() => {}
        PlaceAccess::Init
        | PlaceAccess::Copy
        | PlaceAccess::Move
        | PlaceAccess::Borrow(_)
        | PlaceAccess::AddrOf { .. }
        | PlaceAccess::Drop
        | PlaceAccess::ReplaceInstance
        | PlaceAccess::InspectTag
        | PlaceAccess::InspectLen
        | PlaceAccess::CallClosure(_) => live.insert(l.index()),
    }
}

/// Summarizes one access backwards into `(uses, kill)` so `live_in = (live_out & !kill) | uses`.
fn step_back_gen_kill(uses: &mut BitSet, kill: &mut BitSet, place: &Place, access: PlaceAccess) {
    let Some(l) = root_local(place) else { return };
    let idx = l.index();
    match access {
        PlaceAccess::Init if place.projections.is_empty() => {
            uses.remove(idx);
            kill.insert(idx);
        }
        PlaceAccess::AddrOf { .. } if place.first_deref().is_none() => {}
        PlaceAccess::Init
        | PlaceAccess::Copy
        | PlaceAccess::Move
        | PlaceAccess::Borrow(_)
        | PlaceAccess::AddrOf { .. }
        | PlaceAccess::Drop
        | PlaceAccess::ReplaceInstance
        | PlaceAccess::InspectTag
        | PlaceAccess::InspectLen
        | PlaceAccess::CallClosure(_) => {
            uses.insert(idx);
            kill.remove(idx);
        }
    }
}

fn instruction_back(live: &mut BitSet, kind: &InstructionKind) {
    match kind {
        InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) => {
            live.remove(l.index());
            return;
        }
        InstructionKind::Assign { .. }
        | InstructionKind::Drop { .. }
        | InstructionKind::Abandon { .. }
        | InstructionKind::Replace { .. }
        | InstructionKind::Swap { .. }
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
    for a in kind.accesses().iter().rev() {
        step_back(live, &a.place, a.access);
    }
}

fn instruction_back_gen_kill(uses: &mut BitSet, kill: &mut BitSet, kind: &InstructionKind) {
    match kind {
        InstructionKind::StorageLive(l) | InstructionKind::StorageDead(l) => {
            let idx = l.index();
            uses.remove(idx);
            kill.insert(idx);
            return;
        }
        InstructionKind::Assign { .. }
        | InstructionKind::Drop { .. }
        | InstructionKind::Abandon { .. }
        | InstructionKind::Replace { .. }
        | InstructionKind::Swap { .. }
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
    for a in kind.accesses().iter().rev() {
        step_back_gen_kill(uses, kill, &a.place, a.access);
    }
}

fn terminator_back(live: &mut BitSet, term: &Terminator) {
    for a in term.accesses().iter().rev() {
        step_back(live, &a.place, a.access);
    }
}

fn terminator_back_gen_kill(uses: &mut BitSet, kill: &mut BitSet, term: &Terminator) {
    for a in term.accesses().iter().rev() {
        step_back_gen_kill(uses, kill, &a.place, a.access);
    }
}

impl Liveness {
    pub fn compute(body: &Body) -> Self {
        let n = body.blocks.len();
        let locals = body.locals.len();

        struct EdgeLiveness {
            target: usize,
            gen_kill: Option<(BitSet, BitSet)>,
        }

        // Precompute per-block (uses, kill) and per-edge (target, Option<(uses, kill)>) once.
        let mut block_gen: Vec<BitSet> = Vec::with_capacity(n);
        let mut block_kill: Vec<BitSet> = Vec::with_capacity(n);
        let mut block_edges: Vec<Vec<EdgeLiveness>> = Vec::with_capacity(n);

        for block in &body.blocks {
            let mut uses = BitSet::new(locals);
            let mut kill = BitSet::new(locals);
            terminator_back_gen_kill(&mut uses, &mut kill, &block.terminator);
            for inst in block.instructions.iter().rev() {
                instruction_back_gen_kill(&mut uses, &mut kill, &inst.kind);
            }
            block_gen.push(uses);
            block_kill.push(kill);

            let mut edges = Vec::new();
            for (kind, target) in block.terminator.edges() {
                let ea = block.terminator.edge_accesses(kind);
                let gen_kill = if ea.is_empty() {
                    None
                } else {
                    let mut egen = BitSet::new(locals);
                    let mut ekill = BitSet::new(locals);
                    for a in ea.iter().rev() {
                        step_back_gen_kill(&mut egen, &mut ekill, &a.place, a.access);
                    }
                    Some((egen, ekill))
                };
                edges.push(EdgeLiveness {
                    target: target.index(),
                    gen_kill,
                });
            }
            block_edges.push(edges);
        }

        let mut entry: Vec<BitSet> = vec![BitSet::new(locals); n];
        let mut live_out = BitSet::new(locals);
        let mut edge_tmp = BitSet::new(locals);
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                live_out.clear_all();
                for edge in &block_edges[b] {
                    match &edge.gen_kill {
                        None => live_out.union_with(&entry[edge.target]),
                        Some((egen, ekill)) => {
                            edge_tmp.clear_all();
                            edge_tmp.assign_gen_kill_changed(&entry[edge.target], ekill, egen);
                            live_out.union_with(&edge_tmp);
                        }
                    }
                }
                if entry[b].assign_gen_kill_changed(&live_out, &block_kill[b], &block_gen[b]) {
                    changed = true;
                }
            }
        }

        let mut before = Vec::with_capacity(n);
        for (b, block) in body.blocks.iter().enumerate() {
            let mut live = BitSet::new(locals);
            for edge in &block_edges[b] {
                match &edge.gen_kill {
                    None => live.union_with(&entry[edge.target]),
                    Some((egen, ekill)) => {
                        edge_tmp.clear_all();
                        edge_tmp.assign_gen_kill_changed(&entry[edge.target], ekill, egen);
                        live.union_with(&edge_tmp);
                    }
                }
            }
            terminator_back(&mut live, &block.terminator);
            let mut rows = vec![live.clone(); block.instructions.len() + 1];
            for (i, inst) in block.instructions.iter().enumerate().rev() {
                instruction_back(&mut live, &inst.kind);
                rows[i] = live.clone();
            }
            before.push(rows);
        }
        Liveness { before }
    }

    /// Locals live before the operation at `at` (`None` = terminator).
    pub fn before(&self, at: OpLocation) -> &BitSet {
        let rows = &self.before[at.block.index()];
        let i = at.instruction.map_or(rows.len() - 1, |i| i as usize);
        &rows[i]
    }

    /// Locals live after instruction `at` (before the next operation).
    pub fn after(&self, at: OpLocation) -> &BitSet {
        let rows = &self.before[at.block.index()];
        let i = at.instruction.map_or(rows.len() - 1, |i| i as usize + 1);
        &rows[i.min(rows.len() - 1)]
    }

    /// Locals live on entry to `block`.
    pub fn entry(&self, block: zil_ir::body::BlockId) -> &BitSet {
        &self.before[block.index()][0]
    }
}
