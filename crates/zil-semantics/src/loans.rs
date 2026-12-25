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
    /// Two-phase receiver/callee reservation (`Rvalue::Reserve`): keeps receiver
    /// identity pinned across argument evaluation without prematurely activating
    /// an exclusive borrow. Never dereferenced or escaped.
    Reserved,
}

impl LoanKind {
    /// Whether the holder may write the borrowed storage.
    pub fn writes(self) -> bool {
        match self {
            LoanKind::Shared | LoanKind::Reserved => false,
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
    /// True iff `kind == LoanKind::Reserved` and `place` holds a reference or scope
    /// handle (`Ref` / `ScopePtr`). Accesses strictly behind an extra deref only read
    /// this pointer slot and cannot overwrite/rebind it.
    pub is_ref_slot_reserve: bool,
    /// True iff this exclusive borrow temp is consumed solely as `args[0]` of a
    /// `PoolPut` / `PoolRemove` / `PoolGet` intrinsic (mutating internal pool slots
    /// without overwriting or replacing the `Pool` instance slot itself).
    pub is_pool_mut_intrinsic_arg0: bool,
}

#[derive(Clone, Debug)]
pub struct LoanTable {
    /// Index 0 is `EXTERNAL`; indices `1..=region_count` are `Region(0..region_count)`.
    region_count: u32,
    loans: Vec<Option<Loan>>,
    by_origin: std::collections::HashMap<OpLocation, usize>,
    // Trailing pseudo-loans mark task-returned keys without keeping the pool borrowed.
    task_keys: Vec<OpLocation>,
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

#[derive(Clone, Copy, Default)]
enum ReceiverUse {
    #[default]
    Other,
    Direct(FnId),
    Pool,
    Pin {
        keeps: usize,
        last: (usize, usize),
    },
}

/// Index the uses of automatic receiver temporaries once per body.
/// Counts include definitions, projected uses, indices and return-edge writes.
pub struct ReceiverUses(Vec<(usize, ReceiverUse)>);

impl ReceiverUses {
    pub fn new(body: &Body) -> Self {
        use zil_ir::body::IntrinsicOp;
        let mut slots = vec![(0, ReceiverUse::Other); body.locals.len()];
        let mut copies = Vec::new();
        let count = |slots: &mut [(usize, ReceiverUse)], p: &Place| {
            if let PlaceRoot::Local(l) = p.root
                && let Some((n, _)) = slots.get_mut(l.index())
            {
                *n += 1;
            }
        };
        for (bi, block) in body.blocks.iter().enumerate() {
            for (ii, inst) in block.instructions.iter().enumerate() {
                for access in inst.kind.accesses() {
                    count(&mut slots, &access.place);
                }
                let InstructionKind::Assign { dest, value } = &inst.kind else {
                    continue;
                };
                let Some(d) = dest
                    .as_local()
                    .filter(|l| l.index() >= body.param_count as usize && l.index() < slots.len())
                else {
                    continue;
                };
                if matches!(value, Rvalue::Reserve { .. }) {
                    slots[d.index()].1 = ReceiverUse::Pin {
                        keeps: 0,
                        last: (0, 0),
                    };
                } else if let Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) = value
                    && let Some(pin) = src.as_local()
                    && pin != d
                {
                    copies.push((pin, d, (bi, ii)));
                }
            }
            let term = &block.terminator;
            for access in term.accesses() {
                count(&mut slots, &access.place);
            }
            for (kind, _) in term.edges() {
                for access in term.edge_accesses(kind) {
                    count(&mut slots, &access.place);
                }
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = term
                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                && let Some(l) = p.as_local()
                && let Some((_, usage)) = slots.get_mut(l.index())
                && dest.root != p.root
                && !matches!(usage, ReceiverUse::Pin { .. })
            {
                *usage = match callee {
                    Callee::Direct(fid) => ReceiverUse::Direct(*fid),
                    Callee::Intrinsic(
                        IntrinsicOp::PoolPut
                        | IntrinsicOp::PoolRemove
                        | IntrinsicOp::PoolGet { .. },
                    ) => ReceiverUse::Pool,
                    Callee::Indirect(_)
                    | Callee::Closure { .. }
                    | Callee::DynSlot { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => ReceiverUse::Other,
                };
            }
        }
        // A keep only extends liveness if its destination is never read or reassigned.
        for (pin, dest, loc) in copies {
            if slots[dest.index()].0 == 1
                && let Some((_, ReceiverUse::Pin { keeps, last })) = slots.get_mut(pin.index())
            {
                *keeps += 1;
                *last = loc;
            }
        }
        Self(slots)
    }

    pub fn is_ghost(&self, pin: Local) -> bool {
        matches!(self.0.get(pin.index()), Some((n, ReceiverUse::Pin { keeps, .. })) if *n == keeps + 1)
    }

    fn unique_keep(&self, pin: Local) -> Option<(usize, usize)> {
        match self.0.get(pin.index()) {
            Some((2, ReceiverUse::Pin { keeps: 1, last })) => Some(*last),
            _ => None,
        }
    }

    fn call_arg0(&self, tmp: Local) -> Option<FnId> {
        match self.0.get(tmp.index()) {
            Some((2, ReceiverUse::Direct(fid))) => Some(*fid),
            _ => None,
        }
    }

    fn pool_arg0(&self, tmp: Local) -> bool {
        matches!(self.0.get(tmp.index()), Some((2, ReceiverUse::Pool)))
    }
}

// A captured reference can inherit a method footprint only if nothing else observes it.
pub(super) fn forwarded_receiver(body: &Body) -> Option<(u32, FnId)> {
    body.closure?;
    let uses = std::cell::LazyCell::new(|| ReceiverUses::new(body));
    let mut receiver = None;
    for block in &body.blocks {
        for inst in &block.instructions {
            if let InstructionKind::Assign {
                dest,
                value: Rvalue::Use(Operand::Move(src)),
            } = &inst.kind
                && src.projections.is_empty()
                && let PlaceRoot::Capture(ci) = src.root
                && let Some(fid) = dest.as_local().and_then(|temp| uses.call_arg0(temp))
            {
                if receiver.is_some() {
                    return None;
                }
                receiver = Some((ci, fid));
            }
        }
    }
    let (ci, fid) = receiver?;
    let mut count = 0;
    for block in &body.blocks {
        let term = &block.terminator;
        count += block
            .instructions
            .iter()
            .flat_map(|inst| inst.kind.accesses())
            .chain(term.accesses())
            .chain(
                term.edges()
                    .into_iter()
                    .flat_map(|(edge, _)| term.edge_accesses(edge)),
            )
            .filter(|a| a.place.root == PlaceRoot::Capture(ci))
            .count();
    }
    (count == 1).then_some((ci, fid))
}

fn task_receiver(
    block: &zil_ir::body::Block,
    sigs: &Sigs<'_>,
    uses: &ReceiverUses,
) -> Option<(Local, FnId)> {
    use zil_ir::body::{AggregateKind, IntrinsicOp};
    let Terminator::Call {
        callee: Callee::Intrinsic(IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart),
        args,
        ..
    } = &block.terminator
    else {
        return None;
    };
    let Operand::Move(task) = args.last()? else {
        return None;
    };
    let single_use = |p: &Place| {
        p.as_local()
            .filter(|l| matches!(uses.0.get(l.index()), Some((2, _))))
    };
    single_use(task)?;
    for inst in &block.instructions {
        if let InstructionKind::Assign {
            dest,
            value:
                Rvalue::Aggregate {
                    kind: AggregateKind::Closure { def, .. },
                    operands,
                },
        } = &inst.kind
            && dest == task
        {
            let (ci, fid) = sigs
                .return_summaries?
                .iter()
                .find(|s| s.closure == Some(*def))?
                .forwarded_receiver?;
            let Operand::Move(p) = operands.get(ci as usize)? else {
                return None;
            };
            return Some((single_use(p)?, fid));
        }
    }
    None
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
        let mut task_keys = Vec::new();
        let mut reservations = Vec::new();
        let mut activations = std::collections::HashMap::new();
        let cx = body.cx(tys);
        let uses = std::cell::LazyCell::new(|| ReceiverUses::new(body));
        for (b, block) in body.blocks.iter().enumerate() {
            if let Terminator::Call {
                callee: Callee::Intrinsic(zil_ir::body::IntrinsicOp::TaskWait),
                dest,
                ..
            } = &block.terminator
                && let Ok(t) = type_place(dest, &cx)
                && matches!(
                    tys.get(t.ty()),
                    Some(TyKind::Opaque(zil_ir::body::OpaqueTy::PoolKey { .. }))
                )
            {
                task_keys.push(OpLocation {
                    block: zil_ir::body::BlockId::from_index(b),
                    instruction: None,
                });
            }
            let forwarded = std::cell::LazyCell::new(|| task_receiver(block, sigs, &uses));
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
                    Rvalue::Reserve { place, .. } => {
                        let valid_ghost =
                            dest_place.as_local().is_some_and(|pin| uses.is_ghost(pin));
                        (
                            place,
                            if valid_ghost {
                                LoanKind::Reserved
                            } else {
                                LoanKind::Shared
                            },
                        )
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
                let is_ref_slot_reserve = kind == LoanKind::Reserved
                    && place_ty.is_some_and(|pt| {
                        matches!(
                            tys.get(pt),
                            Some(TyKind::Ref { .. } | TyKind::ScopePtr { .. })
                        )
                    });
                let is_pool_mut_intrinsic_arg0 =
                    matches!(
                        value,
                        Rvalue::Ref {
                            mutability: Mutability::Exclusive,
                            ..
                        }
                    ) && dest_place.as_local().is_some_and(|tmp| uses.pool_arg0(tmp));
                let via_task = if kind == LoanKind::Exclusive && matches!(value, Rvalue::Ref { .. })
                {
                    forwarded
                        .filter(|(tmp, _)| Some(*tmp) == dest_place.as_local())
                        .map(|(_, fid)| fid)
                } else {
                    None
                };
                let field_mask = if matches!(value, Rvalue::Ref { .. })
                    && let Some(tmp) = dest_place.as_local()
                    && let Some(fid) = via_task.or_else(|| uses.call_arg0(tmp))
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
                if kind == LoanKind::Reserved
                    && let Some(pin) = dest_place.as_local()
                    && let Some((block, keep)) = uses.unique_keep(pin)
                {
                    reservations.push((loans.len(), block, keep));
                }
                if kind == LoanKind::Exclusive
                    && let Some(fields) = field_mask.as_ref().filter(|fields| !fields.is_empty())
                    && (via_task.is_some()
                        || matches!(&block.terminator, Terminator::Call { callee: Callee::Direct(_), args, .. }
                        if matches!(args.first(), Some(Operand::Copy(p) | Operand::Move(p)) if p == dest_place)))
                {
                    let reserved: Vec<_> = fields
                        .iter()
                        .map(|&(f, _)| (f, LoanKind::Reserved))
                        .collect();
                    activations.insert(b, (i, loans.len(), reserved));
                }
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
                    // The task itself retains the entire borrow until completion.
                    field_mask: if via_task.is_some() { None } else { field_mask },
                    scope_slot,
                    is_ref_slot_reserve,
                    is_pool_mut_intrinsic_arg0,
                }));
            }
        }
        // Only inherit the footprint of a later activation on the identical receiver.
        for (pin, block, keep) in reservations {
            if let Some((activation, id, fields)) = activations.get(&block)
                && keep < *activation
                && let Some(active) = &loans[*id]
                && loans[pin].as_ref().is_some_and(|r| r.place == active.place)
                && let Some(reservation) = &mut loans[pin]
            {
                reservation.field_mask = Some(fields.clone());
            }
        }
        let first_key = loans.len();
        loans.resize(first_key + task_keys.len(), None);
        let loan_len = loans.len();
        let mut by_origin = std::collections::HashMap::with_capacity(
            loan_len.saturating_sub(1 + region_count as usize),
        );
        for (i, &origin) in task_keys.iter().enumerate() {
            by_origin.insert(origin, first_key + i);
        }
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
            task_keys,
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
    pub(crate) fn task_key_origin(&self, id: usize) -> Option<OpLocation> {
        let i = id.checked_sub(self.loans.len() - self.task_keys.len())?;
        self.task_keys.get(i).copied()
    }
    pub fn origin(&self, id: usize) -> LoanOrigin {
        if let Some(at) = self.task_key_origin(id) {
            return LoanOrigin::At(at);
        }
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
