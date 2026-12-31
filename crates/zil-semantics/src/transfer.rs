//! The single transfer rules of the place/initialization/variant family.
//!
//! Solver and checker call exactly these functions. The solver iterates them
//! to a fixpoint; the checker applies them once per instruction and edge
//! starting from certified invariants. Neither re-implements a rule.

use crate::loans::{Liveness, LoanTable};
use crate::paths::{MovePaths, PathId, tracked_len};
use crate::state::{Carries, InitState, MustFacts, State};
use zil_ir::body::{
    Access, AdtKind, AggregateKind, BlockId, Body, ClosureKind, ConstraintCx, ConstraintError,
    EdgeKind, FieldIdx, FieldRef, InitClaim, InstructionKind, Local, OpLocation, Operand, Place,
    PlaceAccess, PlaceRelation, PlaceRoot, PlaceTypes, Projection, Rvalue, Sigs, Terminator,
    TyKind, TyTable, check_instruction, check_terminator, type_place,
};
use zil_ir::body::{Callee, IntrinsicOp, Mutability, OpaqueTy, ScopeIdentity, TyId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViolationKind {
    Constraint(ConstraintError),
    /// A place the move-path table does not track (malformed candidate).
    Untracked {
        place: Place,
    },
    UseOfUninit {
        place: Place,
    },
    UseOfMaybeUninit {
        place: Place,
    },
    /// Writing a field of an aggregate that is not itself initialized.
    WriteIntoUninitParent {
        place: Place,
    },
    /// Initializing storage that still holds a cleanup obligation.
    OverwriteLive {
        place: Place,
    },
    /// Projecting into a variant or arm that is not known to be active.
    UnknownVariant {
        place: Place,
        expected: u32,
    },
    /// A cleanup obligation reaches a function exit or storage end.
    LeakedObligation {
        place: Place,
    },
    /// `Unreachable` is reachable under the semantics.
    ReachableUnreachable,
    /// The access conflicts with a live loan created at `loan`.
    LoanConflict {
        place: Place,
        loan: OpLocation,
    },
    /// The returned value may keep a loan of this frame's storage alive.
    ReturnsLocalBorrow {
        loan: OpLocation,
    },
    /// A loan of this frame's storage may be stored where it outlives the frame.
    EscapingLocalBorrow {
        loan: OpLocation,
    },
    /// A borrow from region parameter `region` flows into a return type that
    /// does not permit it.
    RegionEscape {
        region: u32,
    },
    /// The operation has no transition rule yet; rejected explicitly.
    Unspecified(&'static str),
    /// A malformed drop-flag declaration.
    DropFlagDecl {
        flag: Local,
        reason: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub at: OpLocation,
    pub kind: ViolationKind,
}

/// One successor of a block: `None` state means the edge is infeasible.
pub type Successor = (EdgeKind, BlockId, Option<State>);

struct PropagatedLin {
    facts: Vec<crate::arith_cert::LinearIneq>,
    cond: Option<(Local, crate::state::LinCondPair)>,
}

pub struct Kernel<'a> {
    pub body: &'a Body,
    pub tys: &'a TyTable,
    pub sigs: Sigs<'a>,
    pub role: zil_ir::body::FnRole,
    pub paths: MovePaths,
    pub loans: LoanTable,
    pub live: Liveness,
    /// Enables checked integer linear arithmetic tracking (`State::lin`).
    /// Disabled by default (`false`) for zero overhead on ordinary functions.
    pub track_lin_facts: bool,
}

impl<'a> Kernel<'a> {
    pub fn new(body: &'a Body, tys: &'a TyTable, sigs: Sigs<'a>) -> Self {
        Kernel {
            body,
            tys,
            sigs,
            role: zil_ir::body::FnRole::Normal,
            paths: MovePaths::build(body),
            loans: LoanTable::build(body, tys, &sigs),
            live: Liveness::compute(body),
            track_lin_facts: false,
        }
    }

    pub fn with_role(mut self, role: zil_ir::body::FnRole) -> Self {
        self.role = role;
        self
    }

    pub fn with_lin_facts(mut self, enabled: bool) -> Self {
        self.track_lin_facts = enabled;
        self
    }

    fn cx(&self) -> ConstraintCx<'a> {
        ConstraintCx {
            body: self.body.cx(self.tys),
            sigs: self.sigs,
        }
    }

    /// Number of tags a tagged place can hold: the variants of an Enum, or
    /// the two arms of an error union. `None` for any other place.
    fn tag_count(&self, place: &Place) -> Option<u32> {
        let ty = type_place(place, &self.body.cx(self.tys)).ok()?.ty();
        match self.tys.get(ty)? {
            TyKind::Adt { adt, .. } if self.tys.adt(*adt).kind == AdtKind::Enum => {
                u32::try_from(self.tys.adt(*adt).variants.len()).ok()
            }
            TyKind::ErrorUnion { .. } => Some(2),
            TyKind::Adt { .. }
            | TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Closure { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => None,
        }
    }

    /// OpSpec constraints of every operation. Part of every verdict.
    pub fn check_structure(&self) -> Result<(), Violation> {
        if self.body.blocks.is_empty() {
            return Err(Violation {
                at: OpLocation {
                    block: BlockId(0),
                    instruction: None,
                },
                kind: ViolationKind::Constraint(ConstraintError::UnknownBlock(BlockId(0))),
            });
        }
        let cx = self.cx();
        for (b, block) in self.body.blocks.iter().enumerate() {
            let block_id = BlockId::from_index(b);
            for (i, inst) in block.instructions.iter().enumerate() {
                check_instruction(&inst.kind, &cx).map_err(|e| Violation {
                    at: OpLocation {
                        block: block_id,
                        instruction: Some(i as u32),
                    },
                    kind: ViolationKind::Constraint(e),
                })?;
            }
            check_terminator(&block.terminator, &cx).map_err(|e| Violation {
                at: OpLocation {
                    block: block_id,
                    instruction: None,
                },
                kind: ViolationKind::Constraint(e),
            })?;
        }
        self.check_drop_flags().map_err(|kind| Violation {
            at: OpLocation {
                block: BlockId(0),
                instruction: None,
            },
            kind,
        })
    }

    fn check_drop_flags(&self) -> Result<(), ViolationKind> {
        let cx = self.body.cx(self.tys);
        for (i, decl) in self.body.drop_flags.iter().enumerate() {
            let bad = |reason| ViolationKind::DropFlagDecl {
                flag: decl.flag,
                reason,
            };
            let ty = cx.local_ty(decl.flag).ok_or(bad("unknown flag local"))?;
            if !matches!(self.tys.get(ty), Some(TyKind::Bool)) {
                return Err(bad("flag is not Bool"));
            }
            if self.body.is_param(decl.flag) {
                return Err(bad("flag is a parameter"));
            }
            if self.body.drop_flags[..i]
                .iter()
                .any(|d| d.flag == decl.flag)
            {
                return Err(bad("flag declared twice"));
            }
            if let PlaceRoot::Local(root) = decl.place.root
                && root == decl.flag
            {
                return Err(bad("flag guards itself"));
            }
            if tracked_len(&decl.place) != decl.place.projections.len() {
                return Err(bad("flagged place is not inline"));
            }
            type_place(&decl.place, &cx).map_err(|_| bad("flagged place is ill-typed"))?;
        }
        Ok(())
    }

    /// The flag declared for `flag`, if any.
    fn declared_flag(&self, flag: Local) -> Option<&Place> {
        self.body
            .drop_flags
            .iter()
            .find(|d| d.flag == flag)
            .map(|d| &d.place)
    }

    /// State on function entry: parameters and captures initialized.
    pub fn entry_state(&self) -> State {
        let mut init = InitState::all_uninit(&self.paths);
        for p in self.body.params() {
            if let Some(path) = self.paths.root(PlaceRoot::Local(p)) {
                init.set_subtree(&self.paths, path, InitClaim::Init);
            }
        }
        for c in 0..self.body.captures.len() {
            if let Some(path) = self.paths.root(PlaceRoot::Capture(c as u32)) {
                init.set_subtree(&self.paths, path, InitClaim::Init);
            }
        }
        let mut carries = Carries::empty(self.body.locals.len(), self.loans.len());
        for p in self.body.params() {
            if self.local_holds_address(p) {
                let ty = self.body.locals.get(p.index()).map(|d| d.ty);
                let regions = ty.map(|t| self.tys.regions_in(t)).unwrap_or_default();
                let outer_is_named_ref = ty.is_some_and(|t| {
                    matches!(
                        self.tys.get(t),
                        Some(zil_ir::body::TyKind::Ref {
                            region: zil_ir::body::Region::Param(_),
                            ..
                        })
                    )
                });
                let has_unannotated =
                    !outer_is_named_ref && ty.is_none_or(|t| self.tys.has_unannotated_ref(t));
                if regions.is_empty() {
                    carries.set(p, self.external());
                } else {
                    let mut set = crate::state::BitSet::new(self.loans.len());
                    if has_unannotated {
                        set.insert(crate::loans::EXTERNAL);
                    }
                    for r in regions {
                        if let Some(id) = self.loans.region_loan(r) {
                            set.insert(id);
                        }
                    }
                    carries.set(p, set);
                }
            }
        }
        let mut scope_owners = MustFacts::default();
        let mut ptr_scopes = MustFacts::default();
        let mut field_ptr_scopes = MustFacts::default();
        let mut live_scopes = MustFacts::default();
        let mut next_param_scope_leaf_id: u32 = 60_000;
        for p in self.body.params() {
            if let Some(decl) = self.body.locals.get(p.index()) {
                let ty = decl.ty;
                for r in self.tys.regions_in(ty) {
                    live_scopes.insert(zil_ir::body::ScopeIdentity::Param(r), ());
                }
                match self.tys.get(ty) {
                    Some(TyKind::ScopePtr {
                        region: zil_ir::body::Region::Param(r),
                        ..
                    })
                    | Some(TyKind::Opaque(zil_ir::body::OpaqueTy::PoolKey {
                        region: zil_ir::body::Region::Param(r),
                    })) => {
                        ptr_scopes.insert(p, zil_ir::body::ScopeIdentity::Param(*r));
                    }
                    _ if crate::ty_is_non_param_scope_ptr_or_ref(self.tys, ty) => {
                        let id = zil_ir::body::ScopeIdentity::Param(30_000 + p.0);
                        live_scopes.insert(id, ());
                        ptr_scopes.insert(p, id);
                    }
                    Some(TyKind::Ref {
                        region, pointee, ..
                    }) if self.ty_owns_scope(*pointee) => {
                        let id = match region {
                            zil_ir::body::Region::Param(r) => {
                                zil_ir::body::ScopeIdentity::Param(*r)
                            }
                            zil_ir::body::Region::Static | zil_ir::body::Region::Var(_) => {
                                zil_ir::body::ScopeIdentity::Param(10_000 + p.0)
                            }
                        };
                        live_scopes.insert(id, ());
                        scope_owners.insert(Place::local(p), id);
                    }
                    _ if self.ty_owns_scope(ty) => {
                        let id = zil_ir::body::ScopeIdentity::Param(10_000 + p.0);
                        live_scopes.insert(id, ());
                        scope_owners.insert(Place::local(p), id);
                    }
                    _ => {}
                }
                if !crate::ty_is_non_param_scope_ptr_or_ref(self.tys, ty) {
                    let (leaf_base, leaf_root_ty) = match self.tys.get(ty) {
                        Some(TyKind::Ref { pointee, .. }) if !self.ty_owns_scope(*pointee) => {
                            (Place::local(p).project(Projection::Deref), *pointee)
                        }
                        _ => (Place::local(p), ty),
                    };
                    for (steps, _) in
                        crate::collect_non_param_scope_ptr_leaves(self.tys, leaf_root_ty)
                    {
                        if (!steps.is_empty() || !leaf_base.projections.is_empty())
                            && let Some(lp) = crate::place_with_leaf_steps(
                                self.tys,
                                &leaf_base,
                                leaf_root_ty,
                                &steps,
                            )
                        {
                            let id = zil_ir::body::ScopeIdentity::Param(next_param_scope_leaf_id);
                            next_param_scope_leaf_id = next_param_scope_leaf_id.saturating_add(1);
                            live_scopes.insert(id, ());
                            field_ptr_scopes.insert(lp, id);
                        }
                    }
                }
                for (steps, leaf_ty) in crate::collect_pool_key_leaves(self.tys, ty) {
                    if !steps.is_empty()
                        && let Some(TyKind::Opaque(zil_ir::body::OpaqueTy::PoolKey {
                            region: zil_ir::body::Region::Param(r),
                        })) = self.tys.get(leaf_ty)
                        && let Some(lp) =
                            crate::place_with_leaf_steps(self.tys, &Place::local(p), ty, &steps)
                    {
                        field_ptr_scopes.insert(lp, zil_ir::body::ScopeIdentity::Param(*r));
                    }
                }
                let (base_place, struct_ty) =
                    if let Some(TyKind::Ref { pointee, .. } | TyKind::ScopePtr { pointee, .. }) =
                        self.tys.get(ty)
                    {
                        (Place::local(p).project(Projection::Deref), *pointee)
                    } else {
                        (Place::local(p), ty)
                    };
                let mut pool_places = Vec::new();
                let mut self_pool_bindings = Vec::new();
                self.collect_struct_pool_fields(
                    &base_place,
                    struct_ty,
                    0,
                    &mut pool_places,
                    &mut self_pool_bindings,
                );
                for (pi, pool_place) in pool_places.into_iter().enumerate() {
                    let pool_id = zil_ir::body::ScopeIdentity::Param(
                        40_000 + p.0.saturating_mul(64) + pi as u32,
                    );
                    live_scopes.insert(pool_id, ());
                    scope_owners.insert(pool_place, pool_id);
                }
                for (key_place, pool_place, fty) in self_pool_bindings {
                    if let Some(&pool_id) = scope_owners.get(&pool_place) {
                        self.bind_self_pool_field_scopes(
                            &mut field_ptr_scopes,
                            &key_place,
                            fty,
                            pool_id,
                        );
                    }
                }
            }
        }
        for (ci, &cap_ty) in self.body.captures.iter().enumerate() {
            for r in self.tys.regions_in(cap_ty) {
                live_scopes.insert(zil_ir::body::ScopeIdentity::Param(r), ());
            }
            if let Some(TyKind::Ref {
                region, pointee, ..
            }) = self.tys.get(cap_ty)
                && self.ty_owns_scope(*pointee)
            {
                let id = match region {
                    zil_ir::body::Region::Param(r) => zil_ir::body::ScopeIdentity::Param(*r),
                    zil_ir::body::Region::Static | zil_ir::body::Region::Var(_) => {
                        zil_ir::body::ScopeIdentity::Param(20_000 + ci as u32)
                    }
                };
                live_scopes.insert(id, ());
                scope_owners.insert(Place::capture(ci as u32), id);
            }
            if self.ty_carries_scope_ptr_deep(cap_ty, true) {
                live_scopes.insert(zil_ir::body::ScopeIdentity::Param(20_000 + ci as u32), ());
            }
            let (cap_base, cap_struct_ty) =
                if let Some(TyKind::Ref { pointee, .. } | TyKind::ScopePtr { pointee, .. }) =
                    self.tys.get(cap_ty)
                {
                    (
                        Place::capture(ci as u32).project(Projection::Deref),
                        *pointee,
                    )
                } else {
                    (Place::capture(ci as u32), cap_ty)
                };
            let mut cap_pools = Vec::new();
            let mut cap_bindings = Vec::new();
            self.collect_struct_pool_fields(
                &cap_base,
                cap_struct_ty,
                0,
                &mut cap_pools,
                &mut cap_bindings,
            );
            for (pi, pool_place) in cap_pools.into_iter().enumerate() {
                let pool_id = zil_ir::body::ScopeIdentity::Param(
                    50_000 + (ci as u32).saturating_mul(64) + pi as u32,
                );
                live_scopes.insert(pool_id, ());
                scope_owners.insert(pool_place, pool_id);
            }
            for (key_place, pool_place, fty) in cap_bindings {
                if let Some(&pool_id) = scope_owners.get(&pool_place) {
                    self.bind_self_pool_field_scopes(
                        &mut field_ptr_scopes,
                        &key_place,
                        fty,
                        pool_id,
                    );
                }
            }
        }
        let mut state = State {
            init,
            variants: MustFacts::default(),
            tags: MustFacts::default(),
            flags: MustFacts::default(),
            neq: MustFacts::default(),
            neq_conds: MustFacts::default(),
            arith: None,
            scope_owners,
            ptr_scopes,
            field_ptr_scopes,
            empty_containers: MustFacts::default(),
            live_scopes,
            merge_parents: MustFacts::default(),
            carries,
        };
        self.prune(&mut state, self.live.entry(BlockId(0)));
        state
    }

    #[inline]
    pub fn instruction(
        &self,
        state: &mut State,
        kind: &InstructionKind,
        at: OpLocation,
    ) -> Result<(), Violation> {
        self.instruction_with_lin_facts(state, kind, at, self.track_lin_facts)
    }

    pub fn instruction_with_lin_facts(
        &self,
        state: &mut State,
        kind: &InstructionKind,
        at: OpLocation,
        track_lin_facts: bool,
    ) -> Result<(), Violation> {
        let fail = |kind| Violation { at, kind };
        match kind {
            InstructionKind::StorageLive(l) => {
                let path = self.root_path(*l).map_err(fail)?;
                self.storage_conflict(state, *l).map_err(fail)?;
                self.obligation(state, path).map_err(fail)?;
                state.init.set_subtree(&self.paths, path, InitClaim::Uninit);
                self.invalidate_root(state, PlaceRoot::Local(*l));
                state.carries.clear(*l);
                self.prune(state, self.live.after(at));
                return Ok(());
            }
            InstructionKind::StorageDead(l) => {
                let path = self.root_path(*l).map_err(fail)?;
                self.storage_conflict(state, *l).map_err(fail)?;
                self.obligation(state, path).map_err(fail)?;
                state.init.set_subtree(&self.paths, path, InitClaim::Uninit);
                self.invalidate_root(state, PlaceRoot::Local(*l));
                state.carries.clear(*l);
                self.prune(state, self.live.after(at));
                return Ok(());
            }
            InstructionKind::ScopeEnter(scope_id) => {
                state
                    .live_scopes
                    .insert(zil_ir::body::ScopeIdentity::Lexical(*scope_id), ());
                self.prune(state, self.live.after(at));
                return Ok(());
            }
            InstructionKind::ScopeExit { scope, .. } => {
                let id = zil_ir::body::ScopeIdentity::Lexical(*scope);
                let live_after = self.live.after(at);
                let mut closing = vec![id];
                self.expand_closing_child_scopes(state, &mut closing);
                for &cid in &closing {
                    self.check_scope_close(state, cid, live_after, None)
                        .map_err(fail)?;
                    state.live_scopes.remove(&cid);
                }
                if closing.len() > 1 {
                    state.scope_owners.retain(|_, oid| !closing.contains(oid));
                }
                self.prune(state, live_after);
                return Ok(());
            }
            InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit
            | InstructionKind::SerialEnter { .. }
            | InstructionKind::SerialExit { .. } => {
                self.prune(state, self.live.after(at));
                return Ok(());
            }
            InstructionKind::RegisterDefer { .. } => {
                return Err(fail(ViolationKind::Unspecified(
                    "deferred cleanup registration",
                )));
            }
            InstructionKind::Swap { left, right } => {
                // `zil_scope.md §2.3`: `swap(a, b)` requires `a` and `b` to be
                // disjoint or identical on every execution; strict ancestor/descendant
                // overlap (`swap(s, s.f)`) or ambiguous cross-deref overlap is rejected.
                let rel = left.relation(right);
                match rel {
                    PlaceRelation::Contains | PlaceRelation::ContainedBy => {
                        return Err(fail(ViolationKind::LoanConflict {
                            place: left.clone(),
                            loan: at,
                        }));
                    }
                    PlaceRelation::MayOverlap => {
                        let same_depth_index_only = left.root == right.root
                            && left.projections.len() == right.projections.len()
                            && left
                                .projections
                                .iter()
                                .zip(&right.projections)
                                .enumerate()
                                .all(|(idx, (pa, pb))| {
                                    pa == pb
                                        || (matches!(
                                            (pa, pb),
                                            (Projection::Index(_), Projection::Index(_))
                                        ) && !left.projections[idx + 1..].iter().any(|p| {
                                            matches!(
                                                p,
                                                Projection::Deref | Projection::CompactDeref(_)
                                            )
                                        }))
                                });
                        if !same_depth_index_only
                            && !crate::borrow::places_disjoint_in_state(state, left, right)
                        {
                            return Err(fail(ViolationKind::LoanConflict {
                                place: left.clone(),
                                loan: at,
                            }));
                        }
                    }
                    PlaceRelation::Disjoint | PlaceRelation::Equal => {}
                }
            }
            InstructionKind::Drop { place } => {
                // `zil_scope.md §5.1`: linear values may never be dropped on normal paths;
                // they must be consumed or explicitly abandoned via `InstructionKind::Abandon`
                // on a verified failure exit.
                let cx = self.body.cx(self.tys);
                if let Ok(pt) = type_place(place, &cx)
                    && self.tys.is_linear(pt.ty())
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: "linear value cannot be dropped on normal path; must be consumed or abandoned on failure",
                    })));
                }
            }
            InstructionKind::Assign { .. }
            | InstructionKind::Abandon { .. }
            | InstructionKind::Replace { .. } => {}
        }
        // Loans flowing into written places are read from the state before
        // the operation consumes its operands.
        let flows = self.instruction_flows(state, kind, at);
        let created_loan_id = self.loans.created_at(at);
        let created_loan = created_loan_id.and_then(|id| self.loans.get(id));
        let borrow_field_mask = created_loan.and_then(|l| l.field_mask.as_deref());
        let allow_reserved_pool_mut = created_loan.is_some_and(|l| l.is_pool_mut_intrinsic_arg0);
        let borrow_vec_elem_idx = if self.loans.has_index_separation_candidate() {
            self.loans.incoming_vec_elem_idx(at)
        } else {
            None
        };
        // Capture source inequality facts before `dest` overwrite kills `dest`!
        let int_injective = |from: zil_ir::body::IntTy, to: zil_ir::body::IntTy| -> bool {
            use zil_ir::body::IntTy as I;
            let bounds = |it: I| -> (u8, u8) {
                match it {
                    I::I8 | I::U8 => (8, 8),
                    I::I16 | I::U16 => (16, 16),
                    I::I32 | I::U32 => (32, 32),
                    I::I64 | I::U64 => (64, 64),
                    I::Isize | I::Usize => (32, 64),
                }
            };
            let same_ptr_size = matches!((from, to), (I::Isize | I::Usize, I::Isize | I::Usize));
            same_ptr_size || bounds(from).1 <= bounds(to).0
        };
        let copy_convert_src = if let InstructionKind::Assign { dest, value } = kind {
            match value {
                Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                    dest.as_local().zip(p.as_local())
                }
                Rvalue::Convert {
                    operand: Operand::Copy(p) | Operand::Move(p),
                    to,
                } => {
                    let src_int = p
                        .as_local()
                        .and_then(|sl| self.body.locals.get(sl.index()))
                        .and_then(|d| match self.tys.get(d.ty) {
                            Some(TyKind::Int(it)) => Some(*it),
                            _ => None,
                        });
                    let dst_int = match self.tys.get(*to) {
                        Some(TyKind::Int(it)) => Some(*it),
                        _ => None,
                    };
                    if let (Some(si), Some(di)) = (src_int, dst_int)
                        && int_injective(si, di)
                    {
                        dest.as_local().zip(p.as_local())
                    } else {
                        None
                    }
                }
                Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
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
                | Rvalue::StaticUtf(_) => None,
            }
        } else {
            None
        };
        let propagated_neq: Vec<(Local, Local)> = copy_convert_src
            .filter(|(d, s)| d != s)
            .map(|(d, s)| {
                state
                    .neq
                    .iter()
                    .filter_map(|((a, b), _)| {
                        // Exclude any old `neq` pair mentioning `d_old` (would alias `d != d`!).
                        if *a == d || *b == d {
                            return None;
                        }
                        if *a == s {
                            Some(if d <= *b { (d, *b) } else { (*b, d) })
                        } else if *b == s {
                            Some(if d <= *a { (d, *a) } else { (*a, d) })
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let propagated_cond = copy_convert_src
            .filter(|(d, s)| d != s)
            .and_then(|(d, s)| {
                state
                    .neq_conds
                    .get(&s)
                    .copied()
                    .filter(|(lo, hi, _)| *lo != d && *hi != d)
                    .map(|v| (d, v))
            })
            .or_else(|| {
                if let InstructionKind::Assign {
                    dest,
                    value:
                        Rvalue::Unary {
                            op: zil_ir::body::UnOp::Not,
                            operand: Operand::Copy(p) | Operand::Move(p),
                        },
                } = kind
                    && let (Some(d), Some(s)) = (dest.as_local(), p.as_local())
                    && let Some((lo, hi, on_true)) = state.neq_conds.get(&s).copied()
                    && lo != d
                    && hi != d
                {
                    Some((d, (lo, hi, !on_true)))
                } else {
                    None
                }
            });
        let propagated_lin = if track_lin_facts {
            self.collect_propagated_lin_cold(state, kind)
        } else {
            None
        };
        let (pool_result, pool_closure_leaf_scopes): (
            Option<zil_ir::body::ScopeIdentity>,
            Vec<(Vec<zil_ir::body::PoolLeafStep>, zil_ir::body::ScopeIdentity)>,
        ) = if let InstructionKind::Assign {
            value:
                Rvalue::Aggregate {
                    kind: AggregateKind::Closure { def, .. },
                    operands,
                },
            ..
        } = kind
            && let Some(env) = self.tys.closure(*def)
            && (crate::ty_has_pool_key(self.tys, env.result)
                || env.captures.iter().any(|&ty| {
                    let inner = match self.tys.get(ty) {
                        Some(TyKind::Ref { pointee, .. }) => *pointee,
                        _ => ty,
                    };
                    crate::ty_has_pool_key(self.tys, inner)
                }))
            && let Some(summary) = self.closure_summary(*def)
        {
            let source = |ci: u32| {
                let (Operand::Copy(place) | Operand::Move(place)) = operands.get(ci as usize)?
                else {
                    return None;
                };
                let ty = type_place(place, &self.body.cx(self.tys)).ok()?.ty();
                if self.is_pool_key(ty) {
                    self.resolve_ptr_scope(state, place)
                } else if self.is_pool_ref(ty) {
                    self.resolve_scope_owner(state, place)
                } else {
                    self.resolve_scope_owner(state, place)
                        .or_else(|| self.resolve_ptr_scope(state, place))
                }
            };
            for &(pool, key) in &summary.pool_capture_pairs {
                if source(pool).is_none_or(|id| Some(id) != source(key)) {
                    return Err(fail(Self::pool_mismatch()));
                }
            }
            let mut leaf_scopes = Vec::new();
            let mut bare_scope = None;
            for (steps, cap_idx) in &summary.pool_ret_origins {
                if let Some(id) = source(*cap_idx) {
                    if steps.is_empty() {
                        bare_scope = Some(id);
                    } else {
                        leaf_scopes.push((steps.clone(), id));
                    }
                }
            }
            if bare_scope.is_none() && self.is_pool_key(env.result) {
                bare_scope = self
                    .pool_result_capture(summary, &env.captures)
                    .and_then(source);
            }
            (bare_scope, leaf_scopes)
        } else {
            (None, Vec::new())
        };
        // Capture scope identity facts before accesses/invalidation run.
        let pre_scope_action =
            if let InstructionKind::Drop { place } | InstructionKind::Abandon { place } = kind {
                let mut ids: Vec<zil_ir::body::ScopeIdentity> = state
                    .scope_owners
                    .iter()
                    .filter(|(p, _)| {
                        place.is_prefix_of(p)
                            && !p.as_local().is_some_and(|l| self.is_async_task_local(l))
                    })
                    .map(|(_, &id)| id)
                    .collect();
                self.expand_closing_child_scopes(state, &mut ids);
                Some((ids, place.clone()))
            } else {
                None
            };
        // Check owner-in-own-scope and merge-lane escape on `Replace` and `Swap` (`§5, §8.2.2, §12 L513, L537`).
        if let InstructionKind::Replace { place, value, .. } = kind {
            let cx = self.body.cx(self.tys);
            if let Operand::Move(vp) | Operand::Copy(vp) = value {
                self.check_no_merge_lane_escape(state, place, vp)
                    .map_err(fail)?;
                if let Some(slot) = crate::loans::extract_scope_slot(place, &cx, self.tys)
                    && let Some(target_id) = slot
                        .ptr_local
                        .and_then(|l| state.ptr_scopes.get(&l).copied())
                        .or_else(|| slot.static_region.map(zil_ir::body::ScopeIdentity::Param))
                {
                    self.check_owner_not_in_own_scope(state, target_id, vp)
                        .map_err(fail)?;
                }
            }
        } else if let InstructionKind::Swap { left, right } = kind {
            let cx = self.body.cx(self.tys);
            self.check_no_merge_lane_escape(state, left, right)
                .map_err(fail)?;
            self.check_no_merge_lane_escape(state, right, left)
                .map_err(fail)?;
            if let Some(slot) = crate::loans::extract_scope_slot(left, &cx, self.tys)
                && let Some(target_id) = slot
                    .ptr_local
                    .and_then(|l| state.ptr_scopes.get(&l).copied())
                    .or_else(|| slot.static_region.map(zil_ir::body::ScopeIdentity::Param))
            {
                self.check_owner_not_in_own_scope(state, target_id, right)
                    .map_err(fail)?;
            }
            if let Some(slot) = crate::loans::extract_scope_slot(right, &cx, self.tys)
                && let Some(target_id) = slot
                    .ptr_local
                    .and_then(|l| state.ptr_scopes.get(&l).copied())
                    .or_else(|| slot.static_region.map(zil_ir::body::ScopeIdentity::Param))
            {
                self.check_owner_not_in_own_scope(state, target_id, left)
                    .map_err(fail)?;
            }
        }
        let pre_assign_scope_ptr: Option<zil_ir::body::ScopeIdentity> =
            if let InstructionKind::Assign { dest, value } = kind {
                // Check owner-in-own-scope and merge-lane escape on `Assign` (`§5, §8.2.2, §12 L513, L537`).
                let cx = self.body.cx(self.tys);
                let target_slot_id = crate::loans::extract_scope_slot(dest, &cx, self.tys)
                    .and_then(|slot| {
                        slot.ptr_local
                            .and_then(|l| state.ptr_scopes.get(&l).copied())
                            .or_else(|| slot.static_region.map(zil_ir::body::ScopeIdentity::Param))
                    });
                match value {
                    Rvalue::Use(Operand::Move(vp) | Operand::Copy(vp))
                    | Rvalue::UnsizeDyn {
                        operand: Operand::Move(vp) | Operand::Copy(vp),
                        ..
                    }
                    | Rvalue::ErrorUnion {
                        value: Operand::Move(vp) | Operand::Copy(vp),
                        ..
                    } => {
                        self.check_no_merge_lane_escape(state, dest, vp)
                            .map_err(fail)?;
                        if let Some(target_id) = target_slot_id {
                            self.check_owner_not_in_own_scope(state, target_id, vp)
                                .map_err(fail)?;
                        }
                    }
                    Rvalue::Aggregate { operands, .. } => {
                        for op in operands {
                            if let Operand::Move(vp) | Operand::Copy(vp) = op {
                                self.check_no_merge_lane_escape(state, dest, vp)
                                    .map_err(fail)?;
                                if let Some(target_id) = target_slot_id {
                                    self.check_owner_not_in_own_scope(state, target_id, vp)
                                        .map_err(fail)?;
                                }
                            }
                        }
                    }
                    Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                    | Rvalue::UnsizeDyn {
                        operand: Operand::Const(_) | Operand::Pooled(_),
                        ..
                    }
                    | Rvalue::ErrorUnion {
                        value: Operand::Const(_) | Operand::Pooled(_),
                        ..
                    }
                    | Rvalue::Ref { .. }
                    | Rvalue::Reserve { .. }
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
                match value {
                    Rvalue::Use(Operand::Copy(src) | Operand::Move(src))
                    | Rvalue::UnsizeDyn {
                        operand: Operand::Copy(src) | Operand::Move(src),
                        ..
                    } => self.resolve_ptr_scope(state, src),
                    Rvalue::Ref { place, .. }
                    | Rvalue::Reserve { place, .. }
                    | Rvalue::SliceRef { place, .. } => {
                        if let Some(id) = self.resolve_self_pool_field_ref_scope(state, place) {
                            Some(id)
                        } else if let Some(id) = self.resolve_enclosing_scope_slot_id(state, place)
                        {
                            Some(id)
                        } else if let Some(id) = self.resolve_ptr_scope(state, place) {
                            Some(id)
                        } else if let PlaceRoot::Local(rl) = place.root {
                            state.ptr_scopes.get(&rl).copied()
                        } else {
                            None
                        }
                    }
                    Rvalue::Aggregate {
                        kind: AggregateKind::Closure { def, .. },
                        ..
                    } if self
                        .tys
                        .closure(*def)
                        .is_some_and(|env| self.is_pool_key(env.result)) =>
                    {
                        pool_result
                    }
                    Rvalue::Aggregate { operands, .. } => {
                        let mut agreed: Option<zil_ir::body::ScopeIdentity> = None;
                        let mut conflict = false;
                        for op in operands {
                            if let Operand::Copy(p) | Operand::Move(p) = op
                                && let Some(id) = self.resolve_ptr_scope(state, p)
                            {
                                match agreed {
                                    None => agreed = Some(id),
                                    Some(prev) if prev == id => {}
                                    Some(_) => conflict = true,
                                }
                            }
                        }
                        if conflict { None } else { agreed }
                    }
                    Rvalue::ErrorUnion {
                        value: Operand::Copy(p) | Operand::Move(p),
                        ..
                    } => self.resolve_ptr_scope(state, p),
                    Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                    | Rvalue::UnsizeDyn {
                        operand: Operand::Const(_) | Operand::Pooled(_),
                        ..
                    }
                    | Rvalue::ErrorUnion {
                        value: Operand::Const(_) | Operand::Pooled(_),
                        ..
                    }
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
                    | Rvalue::StaticUtf(_) => None,
                }
            } else {
                None
            };
        let mut pre_assign_field_ptr_scopes: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
        let mut pre_assign_variants: Vec<(Place, u32)> = Vec::new();
        let copy_sub_variants = |src: &Place, dst_prefix: &Place, out: &mut Vec<(Place, u32)>| {
            for (k, &v) in state.variants.iter() {
                if src.is_prefix_of(k) {
                    let mut np = dst_prefix.clone();
                    np.projections
                        .extend_from_slice(&k.projections[src.projections.len()..]);
                    out.push((np, v));
                }
            }
        };
        if let InstructionKind::Assign { dest, value } = kind {
            let copy_sub_scopes =
                |src: &Place,
                 dst_prefix: &Place,
                 out: &mut Vec<(Place, zil_ir::body::ScopeIdentity)>| {
                    for (k, &id) in state.field_ptr_scopes.iter() {
                        if src.is_prefix_of(k) && k.projections.len() > src.projections.len() {
                            let mut np = dst_prefix.clone();
                            np.projections
                                .extend_from_slice(&k.projections[src.projections.len()..]);
                            out.push((np, id));
                        }
                    }
                };
            match value {
                Rvalue::Use(Operand::Copy(src) | Operand::Move(src)) => {
                    copy_sub_scopes(src, dest, &mut pre_assign_field_ptr_scopes);
                    copy_sub_variants(src, dest, &mut pre_assign_variants);
                }
                Rvalue::Aggregate {
                    kind: AggregateKind::Closure { def, .. },
                    ..
                } if !pool_closure_leaf_scopes.is_empty() => {
                    if let Some(env) = self.tys.closure(*def) {
                        for (steps, id) in &pool_closure_leaf_scopes {
                            if let Some(child) =
                                crate::place_with_leaf_steps(self.tys, dest, env.result, steps)
                            {
                                pre_assign_field_ptr_scopes.push((child, *id));
                            }
                        }
                    }
                }
                Rvalue::Aggregate {
                    kind: AggregateKind::Adt { adt, variant, args },
                    operands,
                } => {
                    let cx = self.body.cx(self.tys);
                    let field_args = type_place(dest, &cx)
                        .ok()
                        .and_then(|pt| match self.tys.get(pt.ty()) {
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
                            child
                                .projections
                                .push(Projection::Field(zil_ir::body::FieldRef {
                                    adt: *adt,
                                    variant: *variant,
                                    field: zil_ir::body::FieldIdx(i as u32),
                                    args: field_args,
                                }));
                            let before = pre_assign_field_ptr_scopes.len();
                            copy_sub_scopes(src, &child, &mut pre_assign_field_ptr_scopes);
                            if (pre_assign_field_ptr_scopes.len() == before
                                || !self.place_is_tagged(src))
                                && let Some(id) = self.resolve_ptr_scope(state, src)
                            {
                                pre_assign_field_ptr_scopes.push((child.clone(), id));
                            }
                            copy_sub_variants(src, &child, &mut pre_assign_variants);
                        }
                    }
                }
                Rvalue::Aggregate {
                    kind: AggregateKind::Tuple,
                    operands,
                } => {
                    for (i, op) in operands.iter().enumerate() {
                        if let Operand::Copy(src) | Operand::Move(src) = op {
                            let mut child = dest.clone();
                            child.projections.push(Projection::TupleField(i as u32));
                            let before = pre_assign_field_ptr_scopes.len();
                            copy_sub_scopes(src, &child, &mut pre_assign_field_ptr_scopes);
                            if (pre_assign_field_ptr_scopes.len() == before
                                || !self.place_is_tagged(src))
                                && let Some(id) = self.resolve_ptr_scope(state, src)
                            {
                                pre_assign_field_ptr_scopes.push((child.clone(), id));
                            }
                            copy_sub_variants(src, &child, &mut pre_assign_variants);
                        }
                    }
                }
                Rvalue::ErrorUnion {
                    ok,
                    value: Operand::Copy(src) | Operand::Move(src),
                    ..
                } => {
                    let mut child = dest.clone();
                    child.projections.push(Projection::ErrorArm(*ok));
                    let before = pre_assign_field_ptr_scopes.len();
                    copy_sub_scopes(src, &child, &mut pre_assign_field_ptr_scopes);
                    if (pre_assign_field_ptr_scopes.len() == before || !self.place_is_tagged(src))
                        && let Some(id) = self.resolve_ptr_scope(state, src)
                    {
                        pre_assign_field_ptr_scopes.push((child.clone(), id));
                    }
                    copy_sub_variants(src, &child, &mut pre_assign_variants);
                }
                Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                | Rvalue::ErrorUnion {
                    value: Operand::Const(_) | Operand::Pooled(_),
                    ..
                }
                | Rvalue::Aggregate {
                    kind: AggregateKind::Array { .. } | AggregateKind::Closure { .. },
                    ..
                }
                | Rvalue::UnsizeDyn { .. }
                | Rvalue::Ref { .. }
                | Rvalue::Reserve { .. }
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
        let pre_replace_deref_targets: Vec<Place> =
            if let InstructionKind::Replace { place, .. } = kind
                && place.first_deref().is_some()
            {
                self.deref_loan_target_places(state, place)
            } else {
                Vec::new()
            };
        let (
            pre_replace_old_scope,
            pre_replace_old_field_scopes,
            pre_replace_old_variants,
            pre_replace_new_scope,
            pre_replace_new_field_scopes,
            pre_replace_new_variants,
            pre_replace_new_empty,
        ) = if let InstructionKind::Replace { place, value, old } = kind {
            let old_scope = self.resolve_ptr_scope(state, place);
            let old_place = Place::local(*old);
            let mut old_fields: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
            for (k, &id) in state.field_ptr_scopes.iter() {
                if place.is_prefix_of(k) && k.projections.len() > place.projections.len() {
                    let mut np = old_place.clone();
                    np.projections
                        .extend_from_slice(&k.projections[place.projections.len()..]);
                    old_fields.push((np, id));
                }
            }
            let mut old_variants: Vec<(Place, u32)> = Vec::new();
            copy_sub_variants(place, &old_place, &mut old_variants);
            let new_scope = match value {
                Operand::Move(vp) | Operand::Copy(vp) => self.resolve_ptr_scope(state, vp),
                Operand::Const(_) | Operand::Pooled(_) => None,
            };
            let mut new_fields: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
            let mut new_variants: Vec<(Place, u32)> = Vec::new();
            if let Operand::Move(vp) | Operand::Copy(vp) = value {
                for (k, &id) in state.field_ptr_scopes.iter() {
                    if vp.is_prefix_of(k) && k.projections.len() > vp.projections.len() {
                        let mut np = place.clone();
                        np.projections
                            .extend_from_slice(&k.projections[vp.projections.len()..]);
                        new_fields.push((np, id));
                    }
                }
                copy_sub_variants(vp, place, &mut new_variants);
            }
            let new_empty = matches!(
                value,
                Operand::Move(vp) | Operand::Copy(vp)
                    if vp
                        .as_local()
                        .is_some_and(|l| state.empty_containers.get(&l).is_some())
            );
            (
                old_scope,
                old_fields,
                old_variants,
                new_scope,
                new_fields,
                new_variants,
                new_empty,
            )
        } else {
            (
                None,
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                false,
            )
        };
        let pre_assign_empty_container = matches!(
            kind,
            InstructionKind::Assign {
                value: Rvalue::Use(Operand::Move(src)),
                ..
            } if src
                .as_local()
                .is_some_and(|sl| state.empty_containers.get(&sl).is_some())
        );
        let pre_swap_deref_targets: Vec<Place> = if let InstructionKind::Swap { left, right } = kind
        {
            let mut targets = Vec::new();
            if left.first_deref().is_some() {
                targets.extend(self.deref_loan_target_places(state, left));
            }
            if right.first_deref().is_some() {
                targets.extend(self.deref_loan_target_places(state, right));
            }
            targets
        } else {
            Vec::new()
        };
        let pre_assign_ref_owner: Option<zil_ir::body::ScopeIdentity> =
            if let InstructionKind::Assign {
                value:
                    Rvalue::Ref { place, .. }
                    | Rvalue::Reserve { place, .. }
                    | Rvalue::Use(Operand::Copy(place)),
                ..
            } = kind
            {
                self.resolve_scope_owner(state, place)
            } else {
                None
            };
        let pre_agg_scope_owner: Option<zil_ir::body::ScopeIdentity> =
            if let InstructionKind::Assign {
                value:
                    Rvalue::Aggregate {
                        kind: AggregateKind::Adt { adt, .. },
                        operands,
                    },
                ..
            } = kind
                && self
                    .tys
                    .get_adt(*adt)
                    .is_some_and(|d| d.scope_addr.is_some())
            {
                operands.iter().find_map(|op| match op {
                    Operand::Move(p) | Operand::Copy(p) => self.resolve_scope_owner(state, p),
                    Operand::Const(_) | Operand::Pooled(_) => None,
                })
            } else {
                None
            };
        // Reject storing a ScopePtr from one scope instance into a field bound to a different
        // scope instance (`zil_scope.md §3.3, §5, §12 L540`).
        if let InstructionKind::Assign { dest, value } = kind {
            let cx = self.body.cx(self.tys);
            if !dest.projections.is_empty()
                && let Ok(pt) = type_place(dest, &cx)
                && let Some(addr) = self.ty_elided_scope_ptr_addr(pt.ty())
                && let Some(val_scope) = pre_assign_scope_ptr
            {
                if let Some(dest_owner) = self.resolve_scope_owner(state, dest)
                    && dest_owner != val_scope
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: "cannot store scope pointer into a different scope instance",
                    })));
                }
                if let Some(target_id) = self.resolve_enclosing_scope_slot_id(state, dest)
                    && target_id != val_scope
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: if addr != zil_ir::body::ScopeAddr::Native {
                            "cannot store compact scope pointer into a different scope instance"
                        } else {
                            "cannot store scope pointer into a different scope instance"
                        },
                    })));
                }
            }
            if let Some(owner_id) = pre_agg_scope_owner
                && let Rvalue::Aggregate {
                    kind: AggregateKind::Adt { adt, variant, args },
                    operands,
                } = value
                && let Some(def) = self.tys.get_adt(*adt)
                && let Some(vdef) = def.variants.get(variant.0 as usize)
            {
                for (fdef, op) in vdef.fields.iter().zip(operands.iter()) {
                    let fty = self.tys.subst_lookup(fdef.ty, *args).unwrap_or(fdef.ty);
                    if self.ty_elided_scope_ptr_addr(fty).is_some()
                        && let Operand::Move(vp) | Operand::Copy(vp) = op
                        && let Some(val_scope) = self.resolve_ptr_scope(state, vp)
                        && val_scope != owner_id
                    {
                        return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                            reason: "cannot initialize scope struct field with pointer from a different scope",
                        })));
                    }
                }
            }
            if let Rvalue::Aggregate {
                kind: AggregateKind::Adt { adt, variant, args },
                operands,
            } = value
                && let Some(def) = self.tys.get_adt(*adt)
                && let Some(vdef) = def.variants.get(variant.0 as usize)
            {
                for (fdef, op) in vdef.fields.iter().zip(operands.iter()) {
                    let Some(pool_fi) = fdef.self_pool_field else {
                        continue;
                    };
                    let fty = self.tys.subst_lookup(fdef.ty, *args).unwrap_or(fdef.ty);
                    let pool_id = operands.get(pool_fi.index()).and_then(|pop| match pop {
                        Operand::Move(pp) | Operand::Copy(pp) => {
                            self.resolve_scope_owner(state, pp)
                        }
                        Operand::Const(_) | Operand::Pooled(_) => None,
                    });
                    if let Operand::Move(vp) | Operand::Copy(vp) = op {
                        self.check_self_pool_value_matches_pool(state, vp, fty, pool_id, false)
                            .map_err(fail)?;
                    }
                }
            }
            if let Some((pool_place, field_ty)) = self.resolve_field_self_pool_target(dest) {
                let pool_id = self.resolve_scope_owner(state, &pool_place);
                match value {
                    Rvalue::Use(Operand::Move(vp) | Operand::Copy(vp)) => {
                        self.check_self_pool_value_matches_pool(
                            state, vp, field_ty, pool_id, false,
                        )
                        .map_err(fail)?;
                    }
                    Rvalue::Aggregate {
                        kind: AggregateKind::Adt { adt, variant, args },
                        operands,
                    } => {
                        if let Some(def) = self.tys.get_adt(*adt)
                            && let Some(vdef) = def.variants.get(variant.0 as usize)
                        {
                            for (fdef, op) in vdef.fields.iter().zip(operands.iter()) {
                                let fty = self.tys.subst_lookup(fdef.ty, *args).unwrap_or(fdef.ty);
                                if (crate::ty_has_pool_key(self.tys, fty)
                                    || matches!(
                                        self.tys.get(fty),
                                        Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                                    ))
                                    && let Operand::Move(vp) | Operand::Copy(vp) = op
                                {
                                    self.check_self_pool_value_matches_pool(
                                        state, vp, fty, pool_id, false,
                                    )
                                    .map_err(fail)?;
                                }
                            }
                        }
                    }
                    Rvalue::Aggregate {
                        kind: AggregateKind::Tuple,
                        operands,
                    } => {
                        if let Some(TyKind::Tuple(elems)) = self.tys.get(field_ty) {
                            for (&ety, op) in elems.iter().zip(operands.iter()) {
                                if (crate::ty_has_pool_key(self.tys, ety)
                                    || matches!(
                                        self.tys.get(ety),
                                        Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                                    ))
                                    && let Operand::Move(vp) | Operand::Copy(vp) = op
                                {
                                    self.check_self_pool_value_matches_pool(
                                        state, vp, ety, pool_id, false,
                                    )
                                    .map_err(fail)?;
                                }
                            }
                        }
                    }
                    Rvalue::ErrorUnion {
                        ok,
                        value: Operand::Move(vp) | Operand::Copy(vp),
                        ty,
                    } => {
                        if let Some(TyKind::ErrorUnion { ok: ok_ty, err }) = self.tys.get(*ty) {
                            let arm_ty = if *ok { *ok_ty } else { *err };
                            if crate::ty_has_pool_key(self.tys, arm_ty)
                                || matches!(
                                    self.tys.get(arm_ty),
                                    Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                                )
                            {
                                self.check_self_pool_value_matches_pool(
                                    state, vp, arm_ty, pool_id, false,
                                )
                                .map_err(fail)?;
                            }
                        }
                    }
                    Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
                    | Rvalue::ErrorUnion {
                        value: Operand::Const(_) | Operand::Pooled(_),
                        ..
                    }
                    | Rvalue::Aggregate {
                        kind: AggregateKind::Array { .. } | AggregateKind::Closure { .. },
                        ..
                    }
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
                    | Rvalue::StaticUtf(_) => {}
                }
            }
        }
        let mut pre_exclusive_ref_self_pool_bindings: Vec<(
            Place,
            zil_ir::body::ScopeIdentity,
            zil_ir::body::TyId,
        )> = Vec::new();
        if let InstructionKind::Assign {
            value:
                Rvalue::Ref {
                    mutability: Mutability::Exclusive,
                    place,
                    ..
                }
                | Rvalue::Reserve { place, .. },
            ..
        } = kind
            && let Ok(pt) = type_place(place, &self.body.cx(self.tys))
            && matches!(self.tys.get(pt.ty()), Some(TyKind::Adt { .. }))
        {
            self.check_struct_self_pool_invariant(state, place, pt.ty())
                .map_err(fail)?;
            let mut pools = Vec::new();
            let mut bindings = Vec::new();
            self.collect_struct_pool_fields(place, pt.ty(), 0, &mut pools, &mut bindings);
            for (kp, pp, fty) in bindings {
                if let Some(pid) = self.resolve_scope_owner(state, &pp) {
                    pre_exclusive_ref_self_pool_bindings.push((kp, pid, fty));
                }
            }
        }
        if let InstructionKind::Replace {
            place,
            value: Operand::Move(vp) | Operand::Copy(vp),
            ..
        } = kind
        {
            if !place.projections.is_empty()
                && let Ok(pt) = type_place(place, &self.body.cx(self.tys))
                && let Some(addr) = self.ty_elided_scope_ptr_addr(pt.ty())
                && let Some(val_scope) = pre_replace_new_scope
            {
                if let Some(dest_owner) = self.resolve_scope_owner(state, place)
                    && dest_owner != val_scope
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: "cannot store scope pointer into a different scope instance",
                    })));
                }
                if let Some(target_id) = self.resolve_enclosing_scope_slot_id(state, place)
                    && target_id != val_scope
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: if addr != zil_ir::body::ScopeAddr::Native {
                            "cannot store compact scope pointer into a different scope instance"
                        } else {
                            "cannot store scope pointer into a different scope instance"
                        },
                    })));
                }
            }
            if let Some((pool_place, field_ty)) = self.resolve_field_self_pool_target(place) {
                let pool_id = self.resolve_scope_owner(state, &pool_place);
                self.check_self_pool_value_matches_pool(state, vp, field_ty, pool_id, false)
                    .map_err(fail)?;
            }
        }
        // Before `Drop` or `Aggregate` consumes a `Task<@s, T>` handle without waiting on it,
        // transfer its carried loans to its owning `AsyncTaskScope` so borrowed buffers stay
        // locked until `TaskScopeWait` / `TaskScopeCancelWait` (`zil_async.md §4.3, §12`).
        let mut abandoned_task_transfers: Vec<(Local, crate::state::BitSet)> = Vec::new();
        if let InstructionKind::Drop { place } = kind {
            if let Some(tl) = place.as_local()
                && self.is_async_task_local(tl)
                && let Some(ts_l) = self.task_owner_scope_local(state, tl)
            {
                let loans = state.carries.of(tl).clone();
                if !loans.is_empty() {
                    abandoned_task_transfers.push((ts_l, loans));
                }
            }
        } else if let InstructionKind::Assign {
            value: Rvalue::Aggregate { operands, .. },
            ..
        } = kind
        {
            for op in operands {
                if let Operand::Move(p) = op
                    && let Some(tl) = p.as_local()
                    && self.is_async_task_local(tl)
                    && let Some(ts_l) = self.task_owner_scope_local(state, tl)
                {
                    let loans = state.carries.of(tl).clone();
                    if !loans.is_empty() {
                        abandoned_task_transfers.push((ts_l, loans));
                    }
                }
            }
        }
        let pre_deref_scope_targets: Option<(Vec<Local>, bool)> =
            if let InstructionKind::Assign { dest, .. } = kind
                && pre_assign_scope_ptr.is_some()
                && dest.projections.as_slice() == [Projection::Deref]
            {
                Some(self.storage_targets(state, dest.root, true))
            } else {
                None
            };
        for access in kind.accesses() {
            let is_borrow = matches!(access.access, PlaceAccess::Borrow(_));
            let mask = if is_borrow { borrow_field_mask } else { None };
            if let Some(vec_idx) = borrow_vec_elem_idx
                && is_borrow
            {
                self.access_with_mask_and_vec_idx(
                    state,
                    &access,
                    mask,
                    allow_reserved_pool_mut,
                    Some(vec_idx),
                )
                .map_err(fail)?;
            } else {
                self.access_with_mask(state, &access, mask, is_borrow && allow_reserved_pool_mut)
                    .map_err(fail)?;
            }
        }
        let loan_already_live_elsewhere = if self.loans.has_index_separation_candidate()
            && let Some(loan_id) = created_loan_id
        {
            self.check_indexed_loan_already_live_cold(state, kind, loan_id, created_loan)
        } else {
            false
        };
        self.apply_flows(state, flows).map_err(fail)?;
        if self.loans.has_index_separation_candidate()
            && let Some(loan_id) = created_loan_id
            && !loan_already_live_elsewhere
        {
            self.record_loan_idx_fresh_cold(state, loan_id, created_loan);
        }
        for (ts_l, loans) in abandoned_task_transfers {
            state.carries.add(ts_l, &loans);
        }
        // Facts established by the completed operation.
        for pair in propagated_neq {
            state.neq.insert(pair, ());
        }
        if let Some((d, cond)) = propagated_cond {
            state.neq_conds.insert(d, cond);
        }
        if let Some(plin) = propagated_lin {
            Self::apply_propagated_lin_cold(state, *plin);
        }
        // Apply flow-sensitive scope ownership and pointer provenance updates.
        if let Some((dropped_ids, drop_place)) = pre_scope_action {
            let live_after = self.live.after(at);
            for &id in &dropped_ids {
                self.check_scope_close(state, id, live_after, drop_place.as_local())
                    .map_err(fail)?;
                state.live_scopes.remove(&id);
            }
            state
                .scope_owners
                .retain(|p, id| !drop_place.is_prefix_of(p) && !dropped_ids.contains(id));
        }
        if let InstructionKind::Replace { place, value, old } = kind {
            let old_place = Place::local(*old);
            self.transfer_scope_owners(state, place, &old_place);
            if let Operand::Move(vp) = value {
                self.transfer_scope_owners(state, vp, place);
            }
            if let Some(id) = pre_replace_old_scope {
                state.empty_containers.remove(old);
                state.ptr_scopes.insert(*old, id);
            }
            for (fp, id) in pre_replace_old_field_scopes {
                state.field_ptr_scopes.insert(fp, id);
            }
            for (vp, tag) in pre_replace_old_variants {
                state.variants.insert(vp, tag);
            }
            let replace_has_leaf_scopes = pre_replace_new_field_scopes.iter().any(|(fp, _)| {
                place.is_prefix_of(fp) && fp.projections.len() > place.projections.len()
            });
            if let Some(id) = pre_replace_new_scope {
                if let Some(pl) = place.as_local() {
                    state.empty_containers.remove(&pl);
                    state.ptr_scopes.insert(pl, id);
                } else if !replace_has_leaf_scopes || !self.place_is_tagged(place) {
                    state.field_ptr_scopes.insert(place.clone(), id);
                }
            } else if pre_replace_new_empty {
                if let Some(pl) = place.as_local() {
                    state.ptr_scopes.remove(&pl);
                    state.empty_containers.insert(pl, ());
                } else {
                    state.field_ptr_scopes.remove(place);
                }
            }
            for (fp, id) in pre_replace_new_field_scopes {
                state.field_ptr_scopes.insert(fp, id);
            }
            for (vp, tag) in pre_replace_new_variants {
                state.variants.insert(vp, tag);
            }
            if !pre_replace_deref_targets.is_empty() {
                let live_after = self.live.after(at);
                let fresh_id = zil_ir::body::ScopeIdentity::Instance(at);
                let mut refreshed = false;
                for tp in &pre_replace_deref_targets {
                    if let Some(old_id) = state.scope_owners.get(tp).copied() {
                        self.check_scope_close(state, old_id, live_after, None)
                            .map_err(fail)?;
                        state.live_scopes.remove(&old_id);
                        state.scope_owners.insert(tp.clone(), fresh_id);
                        refreshed = true;
                    }
                }
                if refreshed {
                    state.live_scopes.insert(fresh_id, ());
                }
            }
        }
        if let InstructionKind::Swap { left, right } = kind {
            self.swap_scope_owners(state, left, right);
            if !pre_swap_deref_targets.is_empty() {
                let live_after = self.live.after(at);
                let fresh_id = zil_ir::body::ScopeIdentity::Instance(at);
                let mut refreshed = false;
                for tp in &pre_swap_deref_targets {
                    if let Some(old_id) = state.scope_owners.get(tp).copied() {
                        self.check_scope_close(state, old_id, live_after, None)
                            .map_err(fail)?;
                        state.live_scopes.remove(&old_id);
                        state.scope_owners.insert(tp.clone(), fresh_id);
                        refreshed = true;
                    }
                }
                if refreshed {
                    state.live_scopes.insert(fresh_id, ());
                }
            }
        }
        if let InstructionKind::Assign { dest, value } = kind {
            if let Rvalue::Use(Operand::Move(src)) = value {
                self.transfer_scope_owners(state, src, dest);
            } else if let Rvalue::Use(Operand::Copy(src)) = value {
                let copied_owners: Vec<(Place, zil_ir::body::ScopeIdentity)> = state
                    .scope_owners
                    .iter()
                    .filter(|(p, _)| src.is_prefix_of(p))
                    .map(|(p, &id)| {
                        let mut new_projs = dest.projections.clone();
                        new_projs.extend_from_slice(&p.projections[src.projections.len()..]);
                        (
                            Place {
                                root: dest.root,
                                projections: new_projs,
                            },
                            id,
                        )
                    })
                    .collect();
                let copied_fields: Vec<(Place, zil_ir::body::ScopeIdentity)> = state
                    .field_ptr_scopes
                    .iter()
                    .filter(|(p, _)| {
                        src.is_prefix_of(p) && p.projections.len() > src.projections.len()
                    })
                    .map(|(p, &id)| {
                        let mut new_projs = dest.projections.clone();
                        new_projs.extend_from_slice(&p.projections[src.projections.len()..]);
                        (
                            Place {
                                root: dest.root,
                                projections: new_projs,
                            },
                            id,
                        )
                    })
                    .collect();
                if copied_owners.is_empty() {
                    if let Some(id) = pre_assign_ref_owner {
                        state.scope_owners.insert(dest.clone(), id);
                    }
                } else {
                    for (p, id) in copied_owners {
                        state.scope_owners.insert(p, id);
                    }
                }
                for (p, id) in copied_fields {
                    state.field_ptr_scopes.insert(p, id);
                }
            } else if let Some(id) = pre_agg_scope_owner {
                // Constructing `struct @S { ..., __scope_arena }`: transfer arena ownership to `dest`.
                if let Rvalue::Aggregate { operands, .. } = value {
                    for op in operands {
                        if let Operand::Move(p) = op {
                            state.scope_owners.retain(|k, _| !p.is_prefix_of(k));
                        }
                    }
                }
                state.scope_owners.insert(dest.clone(), id);
            } else if let Rvalue::Aggregate {
                kind: AggregateKind::Adt { adt, variant, args },
                operands,
            } = value
                && self.tys.adt(*adt).kind != AdtKind::Enum
            {
                // Constructing a struct: transfer each moved field's owned scope/Pool
                // onto its exact `dest.<field>` projection so multi-pool structs keep
                // distinct identities per Pool field.
                for (fi, op) in operands.iter().enumerate() {
                    if let Operand::Move(p) = op {
                        let dest_field = dest.clone().project(Projection::Field(FieldRef {
                            adt: *adt,
                            variant: *variant,
                            field: FieldIdx(fi as u32),
                            args: *args,
                        }));
                        self.transfer_scope_owners(state, p, &dest_field);
                    }
                }
            } else if let Rvalue::Aggregate { operands, .. } = value {
                // Moving a scope owner into a wrapper/enum/tuple (e.g. `Option.Some(g)`)
                // transfers ownership of its scope identity into `dest` (`§5, §12 L537`).
                let mut moved_ids: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
                for op in operands {
                    if let Operand::Move(p) = op {
                        for (k, &id) in state.scope_owners.iter() {
                            if p.is_prefix_of(k) {
                                moved_ids.push((p.clone(), id));
                            }
                        }
                    }
                }
                for (p, id) in moved_ids {
                    state.scope_owners.retain(|k, _| !p.is_prefix_of(k));
                    state.scope_owners.insert(dest.clone(), id);
                }
            } else if let Rvalue::ErrorUnion {
                value: Operand::Move(src),
                ..
            } = value
            {
                self.transfer_scope_owners(state, src, dest);
            } else if let Some(id) = pre_assign_ref_owner {
                state.scope_owners.insert(dest.clone(), id);
            }
            let assign_has_leaf_scopes = pre_assign_field_ptr_scopes.iter().any(|(fp, _)| {
                dest.is_prefix_of(fp) && fp.projections.len() > dest.projections.len()
            });
            if let Some(id) = pre_assign_scope_ptr {
                if let Some(dl) = dest.as_local() {
                    state.empty_containers.remove(&dl);
                    state.ptr_scopes.insert(dl, id);
                } else if let Some((targets, external)) = &pre_deref_scope_targets {
                    if !external && targets.len() == 1 {
                        state.empty_containers.remove(&targets[0]);
                        state.ptr_scopes.insert(targets[0], id);
                    }
                } else if dest.first_deref().is_none() {
                    if !assign_has_leaf_scopes || !self.place_is_tagged(dest) {
                        state.field_ptr_scopes.insert(dest.clone(), id);
                    }
                    if let PlaceRoot::Local(dl) = dest.root
                        && state.merge_parents.get(&id).is_some()
                    {
                        state.empty_containers.remove(&dl);
                        state.ptr_scopes.insert(dl, id);
                    }
                }
            } else if pre_assign_empty_container {
                if let Some(dl) = dest.as_local() {
                    state.ptr_scopes.remove(&dl);
                    state.empty_containers.insert(dl, ());
                } else {
                    state.field_ptr_scopes.remove(dest);
                }
            }
            for (fp, id) in pre_assign_field_ptr_scopes {
                state.field_ptr_scopes.insert(fp, id);
            }
            for (vp, tag) in pre_assign_variants {
                state.variants.insert(vp, tag);
            }
            for (kp, pid, fty) in pre_exclusive_ref_self_pool_bindings {
                self.bind_self_pool_field_scopes(&mut state.field_ptr_scopes, &kp, fty, pid);
            }
            match value {
                Rvalue::Aggregate {
                    kind: AggregateKind::Adt { adt, variant, .. },
                    ..
                } if self.tys.adt(*adt).kind == AdtKind::Enum => {
                    state.variants.insert(dest.clone(), variant.0);
                }
                Rvalue::ErrorUnion { ok, .. } => {
                    state.variants.insert(dest.clone(), u32::from(*ok))
                }
                Rvalue::Discriminant(q) | Rvalue::ErrorArm(q) => {
                    if let Some(d) = dest.as_local() {
                        state.tags.insert(d, q.clone());
                    }
                }
                Rvalue::Use(Operand::Const(zil_ir::body::ConstValue::Bool(set))) => {
                    self.establish_flag(state, dest, *set);
                }
                Rvalue::Binary {
                    op:
                        op @ (zil_ir::body::BinOp::Ne
                        | zil_ir::body::BinOp::Eq
                        | zil_ir::body::BinOp::Lt
                        | zil_ir::body::BinOp::Gt),
                    lhs: Operand::Copy(lp) | Operand::Move(lp),
                    rhs: Operand::Copy(rp) | Operand::Move(rp),
                } => {
                    if let (Some(d), Some(a), Some(b)) =
                        (dest.as_local(), lp.as_local(), rp.as_local())
                        && a != b
                    {
                        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                        state
                            .neq_conds
                            .insert(d, (lo, hi, *op != zil_ir::body::BinOp::Eq));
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
                | Rvalue::Unary { .. }
                | Rvalue::Binary { .. }
                | Rvalue::Convert { .. }
                | Rvalue::Len(_)
                | Rvalue::FnRef(_)
                | Rvalue::ForeignFnRef(_)
                | Rvalue::StaticUtf(_) => {}
            }
            if track_lin_facts {
                self.record_assign_lin_facts_cold(state, dest, value);
            }
        }
        self.prune(state, self.live.after(at));
        Ok(())
    }

    /// Applies the terminator and returns every successor with its state.
    #[inline]
    pub fn terminator(
        &self,
        state: State,
        term: &Terminator,
        at: OpLocation,
    ) -> Result<Vec<Successor>, Violation> {
        self.terminator_with_lin_facts(state, term, at, self.track_lin_facts)
    }

    pub fn terminator_with_lin_facts(
        &self,
        mut state: State,
        term: &Terminator,
        at: OpLocation,
        track_lin_facts: bool,
    ) -> Result<Vec<Successor>, Violation> {
        let fail = |kind| Violation { at, kind };
        // Facts read by edge conditions are taken before operands are used.
        let discr_tag = match term {
            Terminator::Switch {
                discr: Operand::Copy(p) | Operand::Move(p),
                ..
            } => p.as_local().and_then(|d| state.tags.get(&d).cloned()),
            Terminator::Switch { .. }
            | Terminator::Goto { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => None,
        };
        let discr_flag = match term {
            Terminator::Switch {
                discr: Operand::Copy(p) | Operand::Move(p),
                ..
            } => p.as_local().and_then(|d| state.flags.get(&d).cloned()),
            Terminator::Switch { .. }
            | Terminator::Goto { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => None,
        };
        let discr_neq = match term {
            Terminator::Switch {
                discr: Operand::Copy(p) | Operand::Move(p),
                ..
            }
            | Terminator::Assert {
                cond: Operand::Copy(p) | Operand::Move(p),
                ..
            } => p.as_local().and_then(|d| state.neq_conds.get(&d).copied()),
            Terminator::Switch { .. }
            | Terminator::Goto { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => None,
        };
        let discr_lin = if track_lin_facts {
            Self::extract_discr_lin_cold(&state, term)
        } else {
            None
        };
        // Pre-capture scope identities for call arguments before moves consume them.
        let call_arg0_scope: Option<zil_ir::body::ScopeIdentity> =
            if let Terminator::Call { args, .. } = term {
                args.first().and_then(|a| match a {
                    Operand::Copy(p) | Operand::Move(p) => self
                        .resolve_scope_owner(&state, p)
                        .or_else(|| self.resolve_ptr_scope(&state, p)),
                    Operand::Const(_) | Operand::Pooled(_) => None,
                })
            } else {
                None
            };
        let call_arg1_scope: Option<zil_ir::body::ScopeIdentity> =
            if let Terminator::Call { args, .. } = term {
                args.get(1).and_then(|a| match a {
                    Operand::Copy(p) | Operand::Move(p) => self
                        .resolve_ptr_scope(&state, p)
                        .or_else(|| self.resolve_scope_owner(&state, p)),
                    Operand::Const(_) | Operand::Pooled(_) => None,
                })
            } else {
                None
            };
        let call_arg1_local: Option<Local> = if let Terminator::Call { args, .. } = term {
            args.get(1).and_then(|a| match a {
                Operand::Copy(p) | Operand::Move(p) => p.as_local(),
                Operand::Const(_) | Operand::Pooled(_) => None,
            })
        } else {
            None
        };
        let call_arg2_scope: Option<zil_ir::body::ScopeIdentity> =
            if let Terminator::Call { args, .. } = term {
                args.get(2).and_then(|a| match a {
                    Operand::Copy(p) | Operand::Move(p) => self
                        .resolve_ptr_scope(&state, p)
                        .or_else(|| self.resolve_scope_owner(&state, p)),
                    Operand::Const(_) | Operand::Pooled(_) => None,
                })
            } else {
                None
            };
        let call_abandoned_tasks: Vec<(Local, crate::state::BitSet)> =
            if let Terminator::Call { callee, args, .. } = term
                && !matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::TaskWait | zil_ir::body::IntrinsicOp::TaskCancel
                    )
                )
            {
                let mut out = Vec::new();
                for a in args {
                    if let Operand::Move(p) = a
                        && let Some(tl) = p.as_local()
                        && self.is_async_task_local(tl)
                        && let Some(ts_l) = self.task_owner_scope_local(&state, tl)
                    {
                        let loans = state.carries.of(tl).clone();
                        if !loans.is_empty() {
                            out.push((ts_l, loans));
                        }
                    }
                }
                out
            } else {
                Vec::new()
            };
        let mut place_final_lexical_owner: Option<(Local, crate::state::BitSet)> = None;
        let mut call_mut_container_scopes: Vec<(Local, zil_ir::body::ScopeIdentity)> = Vec::new();
        let mut call_mut_container_clears_empty: Vec<Local> = Vec::new();
        let mut call_direct_field_scopes: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
        if let Terminator::Call { callee, args, .. } = term {
            let cx = self.body.cx(self.tys);
            let preserves_empty = matches!(
                callee,
                zil_ir::body::Callee::Intrinsic(
                    zil_ir::body::IntrinsicOp::VecLen
                        | zil_ir::body::IntrinsicOp::VecCapacity
                        | zil_ir::body::IntrinsicOp::VecReserve
                        | zil_ir::body::IntrinsicOp::VecTruncate
                        | zil_ir::body::IntrinsicOp::VecPop
                        | zil_ir::body::IntrinsicOp::VecBorrow { .. }
                        | zil_ir::body::IntrinsicOp::VecSlice { .. }
                )
            );
            for (j, arg_j) in args.iter().enumerate() {
                let (Operand::Copy(pj) | Operand::Move(pj)) = arg_j else {
                    continue;
                };
                let is_mut_scope_container = type_place(pj, &cx).ok().is_some_and(|pt| {
                    matches!(
                        self.tys.get(pt.ty()),
                        Some(TyKind::Ref {
                            mutability: zil_ir::body::Mutability::Exclusive,
                            pointee,
                            ..
                        }) if self.ty_carries_scope_ptr_deep(*pointee, false)
                    )
                });
                if !is_mut_scope_container {
                    continue;
                }
                let mut elem_scopes: Vec<zil_ir::body::ScopeIdentity> = Vec::new();
                match callee {
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::VecPush | zil_ir::body::IntrinsicOp::VecTryPush,
                    ) if j == 0 => {
                        if let Some(Operand::Copy(p1) | Operand::Move(p1)) = args.get(1) {
                            if let Some(sid) = self.resolve_ptr_scope(&state, p1) {
                                elem_scopes.push(sid);
                            }
                            for (k, &sid) in state.field_ptr_scopes.iter() {
                                if p1.is_prefix_of(k) && !elem_scopes.contains(&sid) {
                                    elem_scopes.push(sid);
                                }
                            }
                        }
                    }
                    zil_ir::body::Callee::Direct(fn_id) => {
                        if let Some(sig) = self.sigs.functions.get(fn_id.index())
                            && let Some(&pj_ty) = sig.params.get(j)
                        {
                            let pj_regions = self.tys.regions_in(pj_ty);
                            if !pj_regions.is_empty() {
                                for (i, arg_i) in args.iter().enumerate() {
                                    if i == j {
                                        continue;
                                    }
                                    let Some(&pi_ty) = sig.params.get(i) else {
                                        continue;
                                    };
                                    let pi_regions = self.tys.regions_in(pi_ty);
                                    if pi_regions.iter().any(|r| pj_regions.contains(r))
                                        && let Operand::Copy(pi) | Operand::Move(pi) = arg_i
                                        && let Some(sid) = self.resolve_ptr_scope(&state, pi)
                                    {
                                        elem_scopes.push(sid);
                                    }
                                }
                            }
                        }
                    }
                    zil_ir::body::Callee::Intrinsic(_)
                    | zil_ir::body::Callee::DynSlot { .. }
                    | zil_ir::body::Callee::Closure { .. }
                    | zil_ir::body::Callee::Indirect(_)
                    | zil_ir::body::Callee::Foreign(_) => {}
                }
                if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::VecPush | zil_ir::body::IntrinsicOp::VecTryPush
                    )
                ) && j == 0
                {
                    let mut matched_self_pool_field = false;
                    for tp in self.loan_target_places(&state, pj) {
                        if let Some((pool_place, _)) = self.resolve_field_self_pool_target(&tp) {
                            matched_self_pool_field = true;
                            let pool_id = self.resolve_scope_owner(&state, &pool_place);
                            if elem_scopes.is_empty()
                                || elem_scopes.iter().any(|&sid| Some(sid) != pool_id)
                            {
                                return Err(fail(Self::pool_mismatch()));
                            }
                            if let Some(pid) = pool_id {
                                call_direct_field_scopes.push((tp, pid));
                            }
                        }
                    }
                    if matched_self_pool_field {
                        continue;
                    }
                }
                let arg_j_scope = self
                    .resolve_ptr_scope(&state, pj)
                    .or_else(|| self.resolve_scope_owner(&state, pj));
                let (targets, _ext) = self.storage_targets(&state, pj.root, true);
                for tl in targets {
                    if !preserves_empty {
                        call_mut_container_clears_empty.push(tl);
                    }
                    let mut cur = state.ptr_scopes.get(&tl).copied().or(arg_j_scope);
                    for &new_id in &elem_scopes {
                        if let Some(prev_id) = cur
                            && prev_id != new_id
                        {
                            return Err(fail(ViolationKind::Constraint(
                                ConstraintError::Operator {
                                    reason: "cannot mix scope pointers from different scopes in the same container",
                                },
                            )));
                        }
                        cur = Some(new_id);
                    }
                    if let Some(final_id) = cur {
                        call_mut_container_scopes.push((tl, final_id));
                    }
                }
            }
        }
        let mut call_replace_pool_targets: Vec<Place> = Vec::new();
        let call_direct_ret_scope: Option<zil_ir::body::ScopeIdentity> = if let Terminator::Call {
            callee: zil_ir::body::Callee::Direct(fn_id),
            args,
            dest,
            ..
        } = term
        {
            let dest_ty = type_place(dest, &self.body.cx(self.tys))
                .ok()
                .map(|t| t.ty());
            let summary = self
                .sigs
                .return_summaries
                .and_then(|rs| rs.get(fn_id.index()));
            if let Some(sum) = summary {
                if sum.pool_replace_params != 0 {
                    for (ai, arg) in args.iter().enumerate() {
                        if ai < 64
                            && (sum.pool_replace_params & (1u64 << ai)) != 0
                            && let Operand::Copy(p) | Operand::Move(p) = arg
                        {
                            if state.scope_owners.get(p).is_some() {
                                call_replace_pool_targets.push(p.clone());
                            }
                            call_replace_pool_targets.extend(self.loan_target_places(&state, p));
                        }
                    }
                }
                if !sum.pool_ret_origins.is_empty()
                    && let Some(dt) = dest_ty
                {
                    let mut bare_id = None;
                    for (steps, param_idx) in &sum.pool_ret_origins {
                        if let Some(Operand::Copy(p) | Operand::Move(p)) =
                            args.get(*param_idx as usize)
                            && let Some(id) = self
                                .resolve_scope_owner(&state, p)
                                .or_else(|| self.resolve_ptr_scope(&state, p))
                        {
                            if steps.is_empty() {
                                bare_id = Some(id);
                            } else if let Some(child) =
                                crate::place_with_leaf_steps(self.tys, dest, dt, steps)
                            {
                                call_direct_field_scopes.push((child, id));
                            }
                        }
                    }
                    if bare_id.is_some() {
                        bare_id
                    } else if dest_ty.is_some_and(|dt| crate::ty_has_pool_key(self.tys, dt)) {
                        None
                    } else {
                        call_arg0_scope
                    }
                } else if dest_ty.is_some_and(|dt| crate::ty_has_pool_key(self.tys, dt)) {
                    // Fail closed when a direct call returns PoolKey(s) without unique summary origin.
                    self.sigs.functions.get(fn_id.index()).and_then(|sig| {
                        let ret_regions = self.tys.regions_in(sig.result);
                        let ret_r = ret_regions.first().copied()?;
                        for (idx, &pty) in sig.params.iter().enumerate() {
                            if self.tys.regions_in(pty).contains(&ret_r)
                                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(idx)
                                && let Some(id) = self
                                    .resolve_scope_owner(&state, p)
                                    .or_else(|| self.resolve_ptr_scope(&state, p))
                            {
                                return Some(id);
                            }
                        }
                        None
                    })
                } else {
                    self.sigs.functions.get(fn_id.index()).and_then(|sig| {
                        let ret_regions = self.tys.regions_in(sig.result);
                        let ret_r = ret_regions.first().copied();
                        if let Some(r) = ret_r {
                            for (idx, &pty) in sig.params.iter().enumerate() {
                                if self.tys.regions_in(pty).contains(&r)
                                    && let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(idx)
                                    && let Some(id) = self
                                        .resolve_scope_owner(&state, p)
                                        .or_else(|| self.resolve_ptr_scope(&state, p))
                                {
                                    return Some(id);
                                }
                            }
                        }
                        call_arg0_scope
                    })
                }
            } else {
                self.sigs.functions.get(fn_id.index()).and_then(|sig| {
                    let ret_regions = self.tys.regions_in(sig.result);
                    let ret_r = ret_regions.first().copied();
                    if let Some(r) = ret_r {
                        for (idx, &pty) in sig.params.iter().enumerate() {
                            if self.tys.regions_in(pty).contains(&r)
                                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.get(idx)
                                && let Some(id) = self
                                    .resolve_scope_owner(&state, p)
                                    .or_else(|| self.resolve_ptr_scope(&state, p))
                            {
                                return Some(id);
                            }
                        }
                    }
                    if dest_ty.is_some_and(|dt| crate::ty_has_pool_key(self.tys, dt)) {
                        None
                    } else {
                        call_arg0_scope
                    }
                })
            }
        } else {
            call_arg0_scope
        };
        let mut place_val_variants: Vec<(Vec<Projection>, u32)> = Vec::new();
        match term {
            Terminator::Unreachable => return Err(fail(ViolationKind::ReachableUnreachable)),
            Terminator::Trap(_) => return Ok(Vec::new()),
            Terminator::Call {
                callee: zil_ir::body::Callee::Intrinsic(op),
                args,
                ..
            } => {
                intrinsic_rule(*op).map_err(|what| fail(ViolationKind::Unspecified(what)))?;
                use zil_ir::body::IntrinsicOp as I;
                if matches!(op, I::ScopePlace { .. } | I::ScopeTryPlace { .. }) {
                    if let Some(target_id) = call_arg0_scope {
                        let final_id = self.root_merge_target(&state, target_id);
                        if state.live_scopes.get(&target_id).is_none()
                            || state.live_scopes.get(&final_id).is_none()
                        {
                            return Err(fail(ViolationKind::EscapingLocalBorrow { loan: at }));
                        }
                        if let Some(Operand::Move(vp) | Operand::Copy(vp)) = args.get(1) {
                            self.check_owner_not_in_own_scope(&state, target_id, vp)
                                .map_err(fail)?;
                            if final_id != target_id {
                                self.check_owner_not_in_own_scope(&state, final_id, vp)
                                    .map_err(fail)?;
                            }
                            let cx = self.body.cx(self.tys);
                            let val_ty = type_place(vp, &cx).ok().map(|t| t.ty());
                            if let Some(vt) = val_ty {
                                self.check_struct_self_pool_invariant(&state, vp, vt)
                                    .map_err(fail)?;
                            }
                            for (k, &v) in state.variants.iter() {
                                if vp.is_prefix_of(k) {
                                    place_val_variants
                                        .push((k.projections[vp.projections.len()..].to_vec(), v));
                                }
                            }
                            let (owner_adt_ty, lexical_owner_local) =
                                self.scope_owner_info(&state, final_id);
                            // Check `Send` / `Share` against final target `struct @S` (`§5, §12 L532`).
                            if let (Some(adt_ty), Some(vt)) = (owner_adt_ty, val_ty) {
                                if self.tys.is_send(adt_ty) && !self.tys.is_send(vt) {
                                    return Err(fail(ViolationKind::Constraint(
                                        ConstraintError::Operator {
                                            reason: "cannot place non-Send value into Send scope struct",
                                        },
                                    )));
                                }
                                if self.tys.is_share(adt_ty) && !self.tys.is_share(vt) {
                                    return Err(fail(ViolationKind::Constraint(
                                        ConstraintError::Operator {
                                            reason: "cannot place non-Share value into Share scope struct",
                                        },
                                    )));
                                }
                            }
                            let carried = self.reach_place(&state, vp);
                            if !carried.is_empty() {
                                // Movable `struct @S` or `Param` scope cannot accept undeclared local borrows (`§5, §12 L511`).
                                if owner_adt_ty.is_some()
                                    || matches!(final_id, zil_ir::body::ScopeIdentity::Param(_))
                                {
                                    for lid in carried.iter() {
                                        if let Some(loan) = self.loans.get(lid)
                                            && loan.anchored
                                        {
                                            return Err(fail(ViolationKind::EscapingLocalBorrow {
                                                loan: loan.origin,
                                            }));
                                        }
                                        if owner_adt_ty.is_some()
                                            && lid == crate::loans::EXTERNAL
                                            && val_ty
                                                .is_some_and(|vt| self.tys.has_unannotated_ref(vt))
                                        {
                                            return Err(fail(ViolationKind::EscapingLocalBorrow {
                                                loan: at,
                                            }));
                                        }
                                    }
                                } else if let Some(owner_l) = lexical_owner_local {
                                    // Lexical scope (or merge block targeting a lexical scope):
                                    // tie placed borrows to the final lexical arena's lifetime (`§8.2.2, §12 L535–L536`).
                                    place_final_lexical_owner = Some((owner_l, carried));
                                }
                            }
                        }
                    }
                } else if matches!(op, I::ScopeMergeBegin { .. }) {
                    if let Some(parent_id) = call_arg0_scope
                        && state.live_scopes.get(&parent_id).is_none()
                    {
                        return Err(fail(ViolationKind::EscapingLocalBorrow { loan: at }));
                    }
                } else if matches!(
                    op,
                    I::ScopeMergeCommit { .. } | I::ScopeMergeRollback { .. }
                ) {
                    let (Some(parent_id), Some(lane_id)) = (call_arg0_scope, call_arg1_scope)
                    else {
                        return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                            reason: "merge commit/rollback requires known parent and lane scope identities",
                        })));
                    };
                    if state.merge_parents.get(&lane_id).copied() != Some(parent_id) {
                        return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                            reason: "merge lane does not belong to target parent scope",
                        })));
                    }
                } else if matches!(op, I::PoolGet { .. } | I::PoolRemove)
                    && !match (call_arg0_scope, call_arg1_scope) {
                        (Some(pid), Some(kid)) => {
                            pid == kid || self.checked_pool_captures(pid, kid)
                        }
                        _ => false,
                    }
                {
                    let _ = call_arg1_local;
                    return Err(fail(Self::pool_mismatch()));
                } else if matches!(op, I::TaskReserveStart)
                    && let (Some(sid), Some(rid)) = (call_arg0_scope, call_arg1_scope)
                    && sid != rid
                {
                    return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                        reason: "task reservation does not belong to target AsyncTaskScope (`zil_async.md §4.5`)",
                    })));
                }
            }
            Terminator::Call {
                callee: zil_ir::body::Callee::Direct(fn_id),
                args,
                ..
            } => {
                if let Some(sig) = self.sigs.functions.get(fn_id.index())
                    && sig.region_params > 0
                {
                    let cx = self.body.cx(self.tys);
                    for r in 0..sig.region_params {
                        let has_key_param = sig.params.iter().any(|&pty| {
                            crate::collect_pool_key_leaves(self.tys, pty)
                                .into_iter()
                                .any(|(_, leaf_ty)| {
                                    matches!(
                                        self.tys.get(leaf_ty),
                                        Some(TyKind::Opaque(OpaqueTy::PoolKey {
                                            region: zil_ir::body::Region::Param(kr),
                                        })) if *kr == r
                                    )
                                })
                        });
                        if !has_key_param {
                            continue;
                        }
                        let mut bound_pool: Option<zil_ir::body::ScopeIdentity> = None;
                        let mut check_scope = |sid: Option<zil_ir::body::ScopeIdentity>| -> Result<(), ViolationKind> {
                            let Some(id) = sid else {
                                return Err(Self::pool_mismatch());
                            };
                            if let Some(prev) = bound_pool {
                                if prev != id
                                    && !self.checked_pool_captures(prev, id)
                                    && !self.checked_pool_captures(id, prev)
                                {
                                    return Err(Self::pool_mismatch());
                                }
                            } else {
                                bound_pool = Some(id);
                            }
                            Ok(())
                        };
                        for (idx, &param_ty) in sig.params.iter().enumerate() {
                            let Some(Operand::Copy(arg_p) | Operand::Move(arg_p)) = args.get(idx)
                            else {
                                continue;
                            };
                            if let Some(TyKind::Ref {
                                region: zil_ir::body::Region::Param(pr),
                                pointee,
                                ..
                            }) = self.tys.get(param_ty)
                                && *pr == r
                                && matches!(
                                    self.tys.get(*pointee),
                                    Some(TyKind::Opaque(OpaqueTy::Pool { .. }))
                                )
                            {
                                let pool_id = self.resolve_scope_owner(&state, arg_p);
                                check_scope(pool_id).map_err(fail)?;
                            }
                            let leaves = crate::collect_pool_key_leaves(self.tys, param_ty);
                            if leaves.is_empty() {
                                continue;
                            }
                            let Ok(arg_pt) = type_place(arg_p, &cx) else {
                                continue;
                            };
                            let arg_ty = arg_pt.ty();
                            for (steps, leaf_ty) in leaves {
                                if !matches!(
                                    self.tys.get(leaf_ty),
                                    Some(TyKind::Opaque(OpaqueTy::PoolKey {
                                        region: zil_ir::body::Region::Param(kr),
                                    })) if *kr == r
                                ) {
                                    continue;
                                }
                                let Some(leaf_place) =
                                    crate::place_with_leaf_steps(self.tys, arg_p, arg_ty, &steps)
                                else {
                                    return Err(fail(Self::pool_mismatch()));
                                };
                                if State::place_variant_inactive(&state.variants, &leaf_place) {
                                    continue;
                                }
                                let key_id = self.resolve_ptr_scope(&state, &leaf_place);
                                check_scope(key_id).map_err(fail)?;
                            }
                        }
                    }
                }
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Assert { .. } => {}
        }
        let mut flows = self.terminator_flows(&state, term, at);
        let mut key_result = None;
        let mut task_pool = None;
        let mut task_field_scopes: Vec<(Place, zil_ir::body::ScopeIdentity)> = Vec::new();
        if let Terminator::Call {
            callee: Callee::Intrinsic(op),
            args,
            dest,
            ..
        } = term
            && matches!(
                op,
                IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart | IntrinsicOp::TaskWait
            )
        {
            let dest_ty = type_place(dest, &self.body.cx(self.tys))
                .ok()
                .map(|t| t.ty());
            if matches!(op, IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart)
                && let Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) =
                    dest_ty.and_then(|t| self.tys.get(t))
                && crate::ty_has_pool_key(self.tys, *result)
                && let Some(Operand::Move(closure) | Operand::Copy(closure)) = args.last()
            {
                if let Some(local) = closure.as_local() {
                    task_pool = state.ptr_scopes.get(&local).copied();
                }
                for (k, &id) in state.field_ptr_scopes.iter() {
                    if closure.is_prefix_of(k) && k.projections.len() > closure.projections.len() {
                        let mut np = dest.clone();
                        np.projections
                            .extend_from_slice(&k.projections[closure.projections.len()..]);
                        task_field_scopes.push((np, id));
                    }
                }
            }
            if matches!(op, IntrinsicOp::TaskWait)
                && dest_ty.is_some_and(|t| {
                    crate::ty_has_pool_key(self.tys, t)
                        && crate::ty_only_pool_key_addrs(self.tys, t)
                })
                && let Some(Operand::Move(task) | Operand::Copy(task)) = args.first()
            {
                key_result = state.scope_owners.get(task).copied();
                for (k, &id) in state.field_ptr_scopes.iter() {
                    if task.is_prefix_of(k) && k.projections.len() > task.projections.len() {
                        let mut np = dest.clone();
                        np.projections
                            .extend_from_slice(&k.projections[task.projections.len()..]);
                        task_field_scopes.push((np, id));
                    }
                }
                // A join may erase the pool identity, but it must retain the key's origin.
                let id = self
                    .loans
                    .created_at(at)
                    .ok_or_else(|| fail(Self::pool_mismatch()))?;
                flows.ret_loans = crate::state::BitSet::new(self.loans.len());
                flows.ret_loans.insert(id);
            }
        }
        // Collect `&mut S` arguments with `@self.<pool>` fields and enforce the struct
        // self-pool invariant before any call crosses a function boundary.
        let mut call_mut_self_pool_targets: Vec<(Place, zil_ir::body::TyId)> = Vec::new();
        if let Terminator::Call { callee, args, .. } = term
            && !matches!(callee, zil_ir::body::Callee::Intrinsic(_))
        {
            let cx = self.body.cx(self.tys);
            for arg in args {
                let (Operand::Copy(p) | Operand::Move(p)) = arg else {
                    continue;
                };
                let Ok(pt) = type_place(p, &cx) else {
                    continue;
                };
                if let Some(TyKind::Ref {
                    mutability,
                    pointee,
                    ..
                }) = self.tys.get(pt.ty())
                {
                    let targets = self.loan_target_places(&state, p);
                    if targets.is_empty() {
                        let deref_p = p.clone().project(Projection::Deref);
                        self.check_struct_self_pool_invariant(&state, &deref_p, *pointee)
                            .map_err(fail)?;
                        if *mutability == Mutability::Exclusive {
                            call_mut_self_pool_targets.push((deref_p, *pointee));
                        }
                    } else {
                        for target in targets {
                            self.check_struct_self_pool_invariant(&state, &target, *pointee)
                                .map_err(fail)?;
                            if *mutability == Mutability::Exclusive {
                                call_mut_self_pool_targets.push((target, *pointee));
                            }
                        }
                    }
                } else if matches!(self.tys.get(pt.ty()), Some(TyKind::Adt { .. })) {
                    self.check_struct_self_pool_invariant(&state, p, pt.ty())
                        .map_err(fail)?;
                }
            }
        }
        let pre_ret_state = matches!(
            term,
            Terminator::Return {
                value: Operand::Move(_)
            }
        )
        .then(|| state.clone());
        self.check_store_mutation_conflict(&state, term, at)
            .map_err(fail)?;
        for access in term.accesses() {
            self.access_with_mask(&mut state, &access, None, false)
                .map_err(fail)?;
        }
        self.apply_terminator_flows(&mut state, term, &flows)
            .map_err(fail)?;
        if let Some((owner_l, ref carried)) = place_final_lexical_owner {
            state.carries.add(owner_l, carried);
        }
        if let Terminator::Call { callee, .. } = term
            && !matches!(
                callee,
                zil_ir::body::Callee::Intrinsic(
                    zil_ir::body::IntrinsicOp::PoolNew
                        | zil_ir::body::IntrinsicOp::VecNew
                        | zil_ir::body::IntrinsicOp::CellNew
                        | zil_ir::body::IntrinsicOp::ScopeArenaNew { .. }
                        | zil_ir::body::IntrinsicOp::MutexCreate
                        | zil_ir::body::IntrinsicOp::SyncInit
                        | zil_ir::body::IntrinsicOp::TaskScopeNew
                        | zil_ir::body::IntrinsicOp::TaskGroupNew
                        | zil_ir::body::IntrinsicOp::SerialExecNew
                        | zil_ir::body::IntrinsicOp::PoolLen
                        | zil_ir::body::IntrinsicOp::VecLen
                        | zil_ir::body::IntrinsicOp::VecCapacity
                        | zil_ir::body::IntrinsicOp::PoolGet {
                            mutability: Mutability::Shared
                        }
                        | zil_ir::body::IntrinsicOp::VecBorrow {
                            mutability: Mutability::Shared
                        }
                )
            )
        {
            // A callee may write through any address or descriptor it can
            // reach; facts about storage behind an indirection end here.
            state.variants.retain(|p, _| p.first_deref().is_none());
            state.tags.retain(|_, p| p.first_deref().is_none());
        }
        if let Terminator::Return { value } = term {
            let ret_state = pre_ret_state.as_ref().unwrap_or(&state);
            // Every `&mut S` parameter with `@self.<pool>` fields must satisfy its
            // struct self-pool invariant on return (prevents replacing `.pool` inside a
            // method while leaving stale keys in sibling fields).
            for p in self.body.params() {
                if let Some(decl) = self.body.locals.get(p.index())
                    && let Some(TyKind::Ref {
                        mutability: Mutability::Exclusive,
                        pointee,
                        ..
                    }) = self.tys.get(decl.ty)
                {
                    let deref_p = Place::local(p).project(Projection::Deref);
                    self.check_struct_self_pool_invariant(ret_state, &deref_p, *pointee)
                        .map_err(fail)?;
                }
            }
            if let Operand::Copy(ret) | Operand::Move(ret) = value {
                self.check_struct_self_pool_invariant(ret_state, ret, self.body.result)
                    .map_err(fail)?;
            }
            let ret_leaves = crate::collect_pool_key_leaves(self.tys, self.body.result);
            if !ret_leaves.is_empty()
                && let Operand::Copy(ret) | Operand::Move(ret) = value
            {
                let closure_summary = self.body.closure.and_then(|def| self.closure_summary(def));
                for (steps, leaf_ty) in &ret_leaves {
                    let Some(leaf_place) =
                        crate::place_with_leaf_steps(self.tys, ret, self.body.result, steps)
                    else {
                        return Err(fail(Self::pool_mismatch()));
                    };
                    if State::place_variant_inactive(&ret_state.variants, &leaf_place) {
                        continue;
                    }
                    let actual = self.resolve_ptr_scope(ret_state, &leaf_place);
                    let Some(actual_id) = actual else {
                        return Err(fail(Self::pool_mismatch()));
                    };
                    if let Some(TyKind::Opaque(OpaqueTy::PoolKey {
                        region: zil_ir::body::Region::Param(r),
                    })) = self.tys.get(*leaf_ty)
                        && actual_id != zil_ir::body::ScopeIdentity::Param(*r)
                    {
                        return Err(fail(Self::pool_mismatch()));
                    }
                    if let Some(summary) = closure_summary {
                        let expected_cap = summary
                            .pool_ret_origins
                            .iter()
                            .find(|(s, _)| s == steps)
                            .map(|(_, ci)| *ci)
                            .or_else(|| {
                                if steps.is_empty() {
                                    self.pool_result_capture(summary, &self.body.captures)
                                } else {
                                    None
                                }
                            });
                        let Some(src) = expected_cap else {
                            return Err(fail(Self::pool_mismatch()));
                        };
                        let expected = Place::capture(src);
                        let sid = self
                            .resolve_scope_owner(ret_state, &expected)
                            .or_else(|| self.resolve_ptr_scope(ret_state, &expected));
                        if sid != Some(actual_id) {
                            return Err(fail(Self::pool_mismatch()));
                        }
                    }
                }
            }
            self.exit_obligations(&state).map_err(fail)?;
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for (kind, target) in term.edges() {
            let mut s = state.clone();
            for access in term.edge_accesses(kind) {
                self.access_with_mask(&mut s, &access, None, false)
                    .map_err(fail)?;
            }
            self.apply_edge_flows(&mut s, term, kind, &flows)
                .map_err(fail)?;
            if kind == EdgeKind::CallReturn
                && let Terminator::Call { callee, dest, .. } = term
            {
                let cx = self.body.cx(self.tys);
                let dest_ty = type_place(dest, &cx).ok().map(|t| t.ty());
                if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeArenaNew { .. }
                            | zil_ir::body::IntrinsicOp::PoolNew
                    )
                ) {
                    let id = zil_ir::body::ScopeIdentity::Instance(at);
                    s.live_scopes.insert(id, ());
                    s.scope_owners.insert(dest.clone(), id);
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeMergeBegin { .. }
                    )
                ) {
                    let lane_id = zil_ir::body::ScopeIdentity::Instance(at);
                    s.live_scopes.insert(lane_id, ());
                    s.scope_owners.insert(dest.clone(), lane_id);
                    if let Some(parent_id) = call_arg0_scope {
                        s.merge_parents.insert(lane_id, parent_id);
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeMergeCommit { .. }
                    )
                ) {
                    if let (Some(parent_id), Some(lane_id)) = (call_arg0_scope, call_arg1_scope) {
                        self.check_scope_close(
                            &s,
                            lane_id,
                            self.live.entry(target),
                            call_arg1_local,
                        )
                        .map_err(fail)?;
                        s.live_scopes.remove(&lane_id);
                        s.merge_parents.remove(&lane_id);
                        s.scope_owners.retain(|_, id| *id != lane_id);
                        if let Some(dl) = dest.as_local() {
                            if call_arg2_scope == Some(lane_id) {
                                s.ptr_scopes.insert(dl, parent_id);
                            } else if let Some(other_id) = call_arg2_scope {
                                s.ptr_scopes.insert(dl, other_id);
                            }
                        }
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopeMergeRollback { .. }
                    )
                ) {
                    if let Some(lane_id) = call_arg1_scope {
                        let mut closing = vec![lane_id];
                        self.expand_closing_child_scopes(&s, &mut closing);
                        for &cid in &closing {
                            self.check_scope_close(
                                &s,
                                cid,
                                self.live.entry(target),
                                if cid == lane_id {
                                    call_arg1_local
                                } else {
                                    None
                                },
                            )
                            .map_err(fail)?;
                            s.live_scopes.remove(&cid);
                            s.merge_parents.remove(&cid);
                        }
                        s.scope_owners.retain(|_, id| !closing.contains(id));
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(zil_ir::body::IntrinsicOp::ScopeArenaReset)
                ) {
                    if let Some(id) = call_arg0_scope {
                        let mut closing = vec![id];
                        self.expand_closing_child_scopes(&s, &mut closing);
                        for &cid in &closing {
                            self.check_scope_close(&s, cid, self.live.entry(target), None)
                                .map_err(fail)?;
                            if cid != id {
                                s.live_scopes.remove(&cid);
                            }
                        }
                        if closing.len() > 1 {
                            s.scope_owners
                                .retain(|_, oid| *oid == id || !closing.contains(oid));
                        }
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::TaskScopeWait
                            | zil_ir::body::IntrinsicOp::TaskScopeCancelWait
                    )
                ) {
                    if let Some(id) = call_arg0_scope
                        && let Some(ts_l) = self.scope_owner_local(&s, id)
                    {
                        s.carries.clear(ts_l);
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(
                        zil_ir::body::IntrinsicOp::ScopePlace { .. }
                            | zil_ir::body::IntrinsicOp::ScopeTryPlace { .. }
                            | zil_ir::body::IntrinsicOp::PoolPut
                            | zil_ir::body::IntrinsicOp::PoolGet { .. }
                            | zil_ir::body::IntrinsicOp::GoSpawn
                            | zil_ir::body::IntrinsicOp::TaskTryReserve
                            | zil_ir::body::IntrinsicOp::TaskReserveStart
                            | zil_ir::body::IntrinsicOp::VecBorrow { .. }
                            | zil_ir::body::IntrinsicOp::VecPop
                            | zil_ir::body::IntrinsicOp::VecSlice { .. }
                            | zil_ir::body::IntrinsicOp::VecIntoIter
                            | zil_ir::body::IntrinsicOp::VecIntoIterNext
                    )
                ) {
                    if matches!(
                        callee,
                        zil_ir::body::Callee::Intrinsic(
                            zil_ir::body::IntrinsicOp::GoSpawn
                                | zil_ir::body::IntrinsicOp::TaskReserveStart
                        )
                    ) && matches!(call_arg0_scope, Some(zil_ir::body::ScopeIdentity::Param(_)))
                        && let Some(loan) = self.anchored(&flows.ret_loans)
                    {
                        return Err(fail(ViolationKind::ReturnsLocalBorrow { loan }));
                    }
                    if let (Some(dl), Some(id)) = (dest.as_local(), call_arg0_scope) {
                        s.empty_containers.remove(&dl);
                        s.ptr_scopes.insert(dl, id);
                    }
                    if matches!(
                        callee,
                        zil_ir::body::Callee::Intrinsic(
                            zil_ir::body::IntrinsicOp::ScopePlace { .. }
                                | zil_ir::body::IntrinsicOp::ScopeTryPlace { .. }
                        )
                    ) && let Some(dt) = dest_ty
                        && let Some(TyKind::ScopePtr { pointee, .. }) = self.tys.get(dt)
                    {
                        let deref_dest = dest.clone().project(Projection::Deref);
                        let mut dest_pools = Vec::new();
                        let mut dest_bindings = Vec::new();
                        self.collect_struct_pool_fields(
                            &deref_dest,
                            *pointee,
                            0,
                            &mut dest_pools,
                            &mut dest_bindings,
                        );
                        if !dest_pools.is_empty()
                            && let Terminator::Call { args, .. } = term
                            && let Some(Operand::Move(vp)) = args.get(1)
                        {
                            self.transfer_scope_owners(&mut s, vp, &deref_dest);
                        }
                        for (pi, pp) in dest_pools.into_iter().enumerate() {
                            if s.scope_owners.get(&pp).is_none() {
                                let loc = if pi == 0 {
                                    at
                                } else {
                                    OpLocation {
                                        block: at.block,
                                        instruction: Some(0x8000_0000u32.saturating_add(pi as u32)),
                                    }
                                };
                                let id = zil_ir::body::ScopeIdentity::Instance(loc);
                                s.live_scopes.insert(id, ());
                                s.scope_owners.insert(pp, id);
                            }
                        }
                        for (suffix, tag) in &place_val_variants {
                            let mut np = deref_dest.clone();
                            np.projections.extend_from_slice(suffix);
                            s.variants.insert(np, *tag);
                        }
                        for (kp, pp, fty) in dest_bindings {
                            if let Some(&pid) = s.scope_owners.get(&pp) {
                                self.bind_self_pool_field_scopes(
                                    &mut s.field_ptr_scopes,
                                    &kp,
                                    fty,
                                    pid,
                                );
                            }
                        }
                    }
                } else if matches!(
                    callee,
                    zil_ir::body::Callee::Intrinsic(zil_ir::body::IntrinsicOp::VecNew)
                ) {
                    if let (Some(dl), Some(dt)) = (dest.as_local(), dest_ty)
                        && self.ty_carries_scope_ptr_deep(dt, false)
                    {
                        s.ptr_scopes.remove(&dl);
                        s.empty_containers.insert(dl, ());
                    }
                } else if let Some(dt) = dest_ty {
                    if self.ty_owns_scope(dt) {
                        let id = zil_ir::body::ScopeIdentity::Instance(at);
                        s.live_scopes.insert(id, ());
                        s.scope_owners.insert(dest.clone(), id);
                    } else if (self.ty_carries_scope_ptr(dt)
                        || self.ty_carries_scope_ptr_deep(dt, false))
                        && let (Some(dl), Some(id)) = (dest.as_local(), call_direct_ret_scope)
                    {
                        s.empty_containers.remove(&dl);
                        s.ptr_scopes.insert(dl, id);
                    }
                    let mut dest_pools = Vec::new();
                    let mut dest_bindings = Vec::new();
                    self.collect_struct_pool_fields(
                        dest,
                        dt,
                        0,
                        &mut dest_pools,
                        &mut dest_bindings,
                    );
                    if !dest_pools.is_empty() {
                        for (pi, pp) in dest_pools.into_iter().enumerate() {
                            if s.scope_owners.get(&pp).is_none() {
                                let loc = if pi == 0 {
                                    at
                                } else {
                                    OpLocation {
                                        block: at.block,
                                        instruction: Some(0x8000_0000u32.saturating_add(pi as u32)),
                                    }
                                };
                                let id = zil_ir::body::ScopeIdentity::Instance(loc);
                                s.live_scopes.insert(id, ());
                                s.scope_owners.insert(pp, id);
                            }
                        }
                        for (kp, pp, fty) in dest_bindings {
                            if let Some(&pid) = s.scope_owners.get(&pp) {
                                self.bind_self_pool_field_scopes(
                                    &mut s.field_ptr_scopes,
                                    &kp,
                                    fty,
                                    pid,
                                );
                            }
                        }
                    }
                }
                // A task's own scope stays in ptr_scopes; its key result retains only the pool identity.
                if let Some(id) = task_pool {
                    s.scope_owners.insert(dest.clone(), id);
                }
                if let (Some(dl), Some(id)) = (dest.as_local(), key_result) {
                    s.empty_containers.remove(&dl);
                    s.ptr_scopes.insert(dl, id);
                }
                for (fp, id) in &call_direct_field_scopes {
                    s.field_ptr_scopes.insert(fp.clone(), *id);
                }
                for (fp, id) in &task_field_scopes {
                    s.field_ptr_scopes.insert(fp.clone(), *id);
                }
                if !call_replace_pool_targets.is_empty() {
                    let live_target = self.live.entry(target);
                    let mut next_pool_idx = 0u32;
                    // For a `&mut Struct` callee that replaced an owned Pool field, the callee's
                    // own Return check already proved its internal `@self.<pool>` sibling fields
                    // were cleared/rebound; clear those sibling entries before checking external
                    // caller keys against `check_scope_close`.
                    for (tplace, pty) in &call_mut_self_pool_targets {
                        if call_replace_pool_targets.iter().any(|tp| tp == tplace) {
                            let mut pools = Vec::new();
                            let mut bindings = Vec::new();
                            self.collect_struct_pool_fields(
                                tplace,
                                *pty,
                                0,
                                &mut pools,
                                &mut bindings,
                            );
                            for (kp, _, _) in bindings {
                                s.field_ptr_scopes.retain(|p, _| !kp.is_prefix_of(p));
                            }
                        }
                    }
                    for tp in &call_replace_pool_targets {
                        let owned: Vec<(Place, zil_ir::body::ScopeIdentity)> = s
                            .scope_owners
                            .iter()
                            .filter(|(p, _)| tp.is_prefix_of(p))
                            .map(|(p, &id)| (p.clone(), id))
                            .collect();
                        for (owner_place, old_id) in owned {
                            self.check_scope_close(&s, old_id, live_target, None)
                                .map_err(fail)?;
                            s.live_scopes.remove(&old_id);
                            let loc = if next_pool_idx == 0 {
                                at
                            } else {
                                OpLocation {
                                    block: at.block,
                                    instruction: Some(0x8000_0000u32.saturating_add(next_pool_idx)),
                                }
                            };
                            next_pool_idx = next_pool_idx.saturating_add(1);
                            let fresh_id = zil_ir::body::ScopeIdentity::Instance(loc);
                            s.live_scopes.insert(fresh_id, ());
                            s.scope_owners.insert(owner_place, fresh_id);
                        }
                    }
                }
                for (tplace, pty) in &call_mut_self_pool_targets {
                    let mut pools = Vec::new();
                    let mut bindings = Vec::new();
                    self.collect_struct_pool_fields(tplace, *pty, 0, &mut pools, &mut bindings);
                    for (kp, pp, fty) in bindings {
                        if let Some(pid) = self.resolve_scope_owner(&s, &pp) {
                            self.bind_self_pool_field_scopes(
                                &mut s.field_ptr_scopes,
                                &kp,
                                fty,
                                pid,
                            );
                        }
                    }
                }
                for &tl in &call_mut_container_clears_empty {
                    s.empty_containers.remove(&tl);
                }
                for &(tl, id) in &call_mut_container_scopes {
                    s.empty_containers.remove(&tl);
                    s.ptr_scopes.insert(tl, id);
                }
                for (ts_l, loans) in &call_abandoned_tasks {
                    s.carries.add(*ts_l, loans);
                }
            }
            self.prune(&mut s, &self.live.entry(target).clone());
            if let (Some(q), Terminator::Switch { arms, .. }) = (&discr_flag, term) {
                self.refine_by_flag(&mut s, q, arms, kind);
            }
            if let Some((lo, hi, on_true)) = discr_neq {
                match term {
                    Terminator::Switch { arms, .. } => {
                        let edge_val = match kind {
                            EdgeKind::SwitchArm(v) => Some(v),
                            EdgeKind::SwitchOtherwise => {
                                let covered = |v: u128| arms.iter().any(|(a, _)| *a == v);
                                match (covered(0), covered(1)) {
                                    (true, false) => Some(1),
                                    (false, true) => Some(0),
                                    (true, true) | (false, false) => None,
                                }
                            }
                            EdgeKind::Goto
                            | EdgeKind::CallReturn
                            | EdgeKind::CallCancel
                            | EdgeKind::AssertOk => None,
                        };
                        if edge_val == Some(u128::from(on_true)) {
                            s.neq.insert((lo, hi), ());
                        }
                    }
                    Terminator::Assert { expected, .. } => {
                        if *expected == on_true {
                            s.neq.insert((lo, hi), ());
                        }
                    }
                    Terminator::Goto { .. }
                    | Terminator::Return { .. }
                    | Terminator::Call { .. }
                    | Terminator::Unreachable
                    | Terminator::Trap(_) => {}
                }
            }
            if let Some(boxed) = &discr_lin {
                Self::apply_discr_lin_cold(&mut s, term, kind, boxed);
            }
            let feasible = match (&discr_tag, kind) {
                (Some(q), EdgeKind::SwitchArm(v)) => {
                    let v = u32::try_from(v).ok();
                    match (s.variants.get(q).copied(), v) {
                        (Some(known), Some(v)) if known != v => false,
                        (_, None) => false,
                        (_, Some(v)) => {
                            s.variants.insert(q.clone(), v);
                            if let Some(ql) = q.as_local()
                                && let Some(decl) = self.body.locals.get(ql.index())
                                && let Some(TyKind::ErrorUnion { ok, err }) = self.tys.get(decl.ty)
                            {
                                let arm_ty = if v == 1 { *ok } else { *err };
                                if !self.tys.holds_address(arm_ty) {
                                    s.carries.clear(ql);
                                }
                            }
                            true
                        }
                    }
                }
                (Some(q), EdgeKind::SwitchOtherwise) => {
                    let Terminator::Switch { arms, .. } = term else {
                        return Err(fail(ViolationKind::Constraint(ConstraintError::Operator {
                            reason: "otherwise edge outside a switch",
                        })));
                    };
                    let covered = |v: u32| arms.iter().any(|(a, _)| *a == u128::from(v));
                    match (s.variants.get(q).copied(), self.tag_count(q)) {
                        (Some(known), _) => !covered(known),
                        (None, Some(count)) => {
                            let mut remaining = (0..count).filter(|v| !covered(*v));
                            match (remaining.next(), remaining.next()) {
                                (None, _) => false,
                                (Some(only), None) => {
                                    s.variants.insert(q.clone(), only);
                                    if let Some(ql) = q.as_local()
                                        && let Some(decl) = self.body.locals.get(ql.index())
                                        && let Some(TyKind::ErrorUnion { ok, err }) =
                                            self.tys.get(decl.ty)
                                    {
                                        let arm_ty = if only == 1 { *ok } else { *err };
                                        if !self.tys.holds_address(arm_ty) {
                                            s.carries.clear(ql);
                                        }
                                    }
                                    true
                                }
                                (Some(_), Some(_)) => true,
                            }
                        }
                        (None, None) => true,
                    }
                }
                (
                    _,
                    EdgeKind::Goto
                    | EdgeKind::SwitchArm(_)
                    | EdgeKind::SwitchOtherwise
                    | EdgeKind::CallReturn
                    | EdgeKind::CallCancel
                    | EdgeKind::AssertOk,
                ) => true,
            };
            out.push((kind, target, feasible.then_some(s)));
        }
        Ok(out)
    }

    // ---- checked integer linear facts (cold on-demand helpers) --------------

    #[cold]
    #[inline(never)]
    fn collect_propagated_lin_cold(
        &self,
        state: &State,
        kind: &InstructionKind,
    ) -> Option<Box<PropagatedLin>> {
        let int_value_preserving = |from: zil_ir::body::IntTy, to: zil_ir::body::IntTy| -> bool {
            use zil_ir::body::IntTy as I;
            if from == to {
                return true;
            }
            matches!(
                (from, to),
                (I::I8, I::I16 | I::I32 | I::I64 | I::Isize)
                    | (I::I16, I::I32 | I::I64 | I::Isize)
                    | (I::I32, I::I64 | I::Isize)
                    | (
                        I::U8,
                        I::U16 | I::U32 | I::U64 | I::Usize | I::I16 | I::I32 | I::I64 | I::Isize
                    )
                    | (
                        I::U16,
                        I::U32 | I::U64 | I::Usize | I::I32 | I::I64 | I::Isize
                    )
                    | (I::U32, I::U64 | I::Usize | I::I64)
            )
        };
        let copy_lin_src = if let InstructionKind::Assign { dest, value } = kind {
            match value {
                Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => {
                    dest.as_local().zip(p.as_local())
                }
                Rvalue::Convert {
                    operand: Operand::Copy(p) | Operand::Move(p),
                    to,
                } => {
                    let src_int = p
                        .as_local()
                        .and_then(|sl| self.body.locals.get(sl.index()))
                        .and_then(|d| match self.tys.get(d.ty) {
                            Some(TyKind::Int(it)) => Some(*it),
                            _ => None,
                        });
                    let dst_int = match self.tys.get(*to) {
                        Some(TyKind::Int(it)) => Some(*it),
                        _ => None,
                    };
                    if let (Some(si), Some(di)) = (src_int, dst_int)
                        && int_value_preserving(si, di)
                    {
                        dest.as_local().zip(p.as_local())
                    } else {
                        None
                    }
                }
                Rvalue::Use(Operand::Const(_) | Operand::Pooled(_))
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
                | Rvalue::StaticUtf(_) => None,
            }
        } else {
            None
        };
        let facts: Vec<crate::arith_cert::LinearIneq> = copy_lin_src
            .filter(|(d, s)| d != s)
            .map(|(d, s)| {
                let mut out = Vec::new();
                if let Some(aux) = state.arith.as_deref() {
                    for (f, _) in aux.lin_facts.iter() {
                        // NEVER substitute `s -> d` into a pre-assignment fact mentioning `d_old`!
                        if !f.mentions(d)
                            && let Some(rewritten) = f.substitute(s, d)
                        {
                            out.push(rewritten);
                        }
                    }
                }
                let s_is_int = self
                    .body
                    .locals
                    .get(s.index())
                    .is_some_and(|decl| matches!(self.tys.get(decl.ty), Some(TyKind::Int(_))));
                if s_is_int {
                    if let Some(f1) = crate::arith_cert::LinearIneq::diff(d, s, 0) {
                        out.push(f1);
                    }
                    if let Some(f2) = crate::arith_cert::LinearIneq::diff(s, d, 0) {
                        out.push(f2);
                    }
                }
                out
            })
            .unwrap_or_default();
        let filter_branch = |arr: [Option<crate::arith_cert::LinearIneq>; 2], d: Local| {
            [
                arr[0].clone().filter(|lf| !lf.mentions(d)),
                arr[1].clone().filter(|lf| !lf.mentions(d)),
            ]
        };
        let cond = copy_lin_src
            .filter(|(d, s)| d != s)
            .and_then(|(d, s)| {
                state.arith.as_deref()?.lin_conds.get(&s).map(|(t, f)| {
                    (
                        d,
                        (filter_branch(t.clone(), d), filter_branch(f.clone(), d)),
                    )
                })
            })
            .or_else(|| {
                if let InstructionKind::Assign {
                    dest,
                    value:
                        Rvalue::Unary {
                            op: zil_ir::body::UnOp::Not,
                            operand: Operand::Copy(p) | Operand::Move(p),
                        },
                } = kind
                    && let (Some(d), Some(s)) = (dest.as_local(), p.as_local())
                    && let Some((on_t, on_f)) =
                        state.arith.as_deref().and_then(|a| a.lin_conds.get(&s))
                {
                    Some((
                        d,
                        (
                            filter_branch(on_f.clone(), d),
                            filter_branch(on_t.clone(), d),
                        ),
                    ))
                } else {
                    None
                }
            });
        if facts.is_empty() && cond.is_none() {
            None
        } else {
            Some(Box::new(PropagatedLin { facts, cond }))
        }
    }

    #[cold]
    #[inline(never)]
    fn apply_propagated_lin_cold(state: &mut State, plin: PropagatedLin) {
        for lf in plin.facts {
            state.insert_lin_fact(lf);
        }
        if let Some((d, lcond)) = plin.cond {
            state.insert_lin_cond(d, lcond);
        }
    }

    #[cold]
    #[inline(never)]
    fn check_indexed_loan_already_live_cold(
        &self,
        state: &State,
        kind: &InstructionKind,
        loan_id: usize,
        created_loan: Option<&crate::loans::Loan>,
    ) -> bool {
        let Some(loan) = created_loan else {
            return false;
        };
        if loan.vec_elem_index.is_none() && loan.place.index_locals().next().is_none() {
            return false;
        }
        let overwrite_dest = if let InstructionKind::Assign { dest, .. } = kind
            && dest.projections.is_empty()
        {
            dest.as_local()
                .filter(|d| loan.place.root != PlaceRoot::Local(*d))
        } else {
            None
        };
        state.carries.carries_loan_except(loan_id, overwrite_dest)
    }

    #[cold]
    #[inline(never)]
    fn record_loan_idx_fresh_cold(
        &self,
        state: &mut State,
        loan_id: usize,
        created_loan: Option<&crate::loans::Loan>,
    ) {
        let Some(loan) = created_loan else {
            return;
        };
        if let Some(idx_local) = loan.vec_elem_index {
            state.insert_loan_idx_fresh(loan_id, idx_local);
        }
        for idx_local in loan.place.index_locals() {
            state.insert_loan_idx_fresh(loan_id, idx_local);
        }
    }

    #[cold]
    #[inline(never)]
    fn record_assign_lin_facts_cold(&self, state: &mut State, dest: &Place, value: &Rvalue) {
        match value {
            Rvalue::Use(Operand::Const(c @ zil_ir::body::ConstValue::Int { .. })) => {
                if let (Some(d), Some(val)) = (dest.as_local(), Self::const_int_i64(c)) {
                    state.insert_lin_fact(crate::arith_cert::LinearIneq::upper(d, val));
                    if let Some(lo) = crate::arith_cert::LinearIneq::lower(d, val) {
                        state.insert_lin_fact(lo);
                    }
                }
            }
            Rvalue::Binary { op, lhs, rhs } => {
                if let Some(d) = dest.as_local() {
                    self.record_checked_linear_binary(state, d, *op, lhs, rhs);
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
            | Rvalue::Convert { .. }
            | Rvalue::Discriminant(_)
            | Rvalue::ErrorArm(_)
            | Rvalue::Len(_)
            | Rvalue::FnRef(_)
            | Rvalue::ForeignFnRef(_)
            | Rvalue::StaticUtf(_) => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn extract_discr_lin_cold(
        state: &State,
        term: &Terminator,
    ) -> Option<Box<crate::state::LinCondPair>> {
        match term {
            Terminator::Switch {
                discr: Operand::Copy(p) | Operand::Move(p),
                ..
            }
            | Terminator::Assert {
                cond: Operand::Copy(p) | Operand::Move(p),
                ..
            } => p
                .as_local()
                .and_then(|d| state.arith.as_deref()?.lin_conds.get(&d).cloned())
                .map(Box::new),
            Terminator::Switch { .. }
            | Terminator::Goto { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn apply_discr_lin_cold(
        s: &mut State,
        term: &Terminator,
        kind: EdgeKind,
        boxed: &crate::state::LinCondPair,
    ) {
        let (on_true_ineqs, on_false_ineqs) = boxed;
        let edge_bool = match term {
            Terminator::Switch { arms, .. } => match kind {
                EdgeKind::SwitchArm(0) => Some(false),
                EdgeKind::SwitchArm(1) => Some(true),
                EdgeKind::SwitchOtherwise => {
                    let covered = |v: u128| arms.iter().any(|(a, _)| *a == v);
                    match (covered(0), covered(1)) {
                        (true, false) => Some(true),
                        (false, true) => Some(false),
                        (true, true) | (false, false) => None,
                    }
                }
                EdgeKind::SwitchArm(_)
                | EdgeKind::Goto
                | EdgeKind::CallReturn
                | EdgeKind::CallCancel
                | EdgeKind::AssertOk => None,
            },
            Terminator::Assert { expected, .. } => Some(*expected),
            Terminator::Goto { .. }
            | Terminator::Return { .. }
            | Terminator::Call { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => None,
        };
        if let Some(is_true) = edge_bool {
            let chosen = if is_true {
                on_true_ineqs
            } else {
                on_false_ineqs
            };
            for ineq in chosen.iter().flatten() {
                s.insert_lin_fact(ineq.clone());
            }
        }
    }

    fn const_int_i64(c: &zil_ir::body::ConstValue) -> Option<i64> {
        use zil_ir::body::{ConstValue, IntTy as I};
        let ConstValue::Int { ty, bits } = *c else {
            return None;
        };
        match ty {
            I::I8 => Some(i64::from(bits as i8)),
            I::I16 => Some(i64::from(bits as i16)),
            I::I32 => Some(i64::from(bits as i32)),
            I::I64 | I::Isize => Some(bits as i64),
            I::U8 => Some(i64::from(bits as u8)),
            I::U16 => Some(i64::from(bits as u16)),
            I::U32 => Some(i64::from(bits as u32)),
            I::U64 | I::Usize => i64::try_from(bits as u64).ok(),
        }
    }

    fn operand_int_local(&self, op: &Operand) -> Option<Local> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => {
                let l = p.as_local()?;
                let decl = self.body.locals.get(l.index())?;
                matches!(self.tys.get(decl.ty), Some(TyKind::Int(_))).then_some(l)
            }
            Operand::Const(_) | Operand::Pooled(_) => None,
        }
    }

    fn operand_int_const(op: &Operand) -> Option<i64> {
        match op {
            Operand::Const(c) => Self::const_int_i64(c),
            Operand::Copy(_) | Operand::Move(_) | Operand::Pooled(_) => None,
        }
    }

    fn operand_int_ty(&self, op: &Operand) -> Option<zil_ir::body::IntTy> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => {
                let l = p.as_local()?;
                let decl = self.body.locals.get(l.index())?;
                match self.tys.get(decl.ty) {
                    Some(TyKind::Int(it)) => Some(*it),
                    _ => None,
                }
            }
            Operand::Const(zil_ir::body::ConstValue::Int { ty, .. }) => Some(*ty),
            Operand::Const(_) | Operand::Pooled(_) => None,
        }
    }

    /// Records exact mathematical-integer (`Z`) linear inequalities from integer
    /// comparisons (`<`, `<=`, `>`, `>=`, `==`).
    ///
    /// Arithmetic ops (`Add`, `Sub`, `Mul`, `WrappingAdd`, `WrappingSub`, `WrappingMul`,
    /// `Div`, `Rem`), bitwise ops, shifts, and floats NEVER produce `Z` linear facts:
    /// `zil-backend-llvm` currently lowers `Add`/`Sub`/`Mul` as plain wrapping LLVM
    /// `add`/`sub`/`mul` without overflow traps, so assuming non-wrapping `Z` equalities
    /// would be unsound under native execution.
    fn record_checked_linear_binary(
        &self,
        state: &mut State,
        dest: Local,
        op: zil_ir::body::BinOp,
        lhs: &Operand,
        rhs: &Operand,
    ) {
        use crate::arith_cert::LinearIneq;
        use zil_ir::body::BinOp as B;

        match op {
            B::Lt | B::Le | B::Gt | B::Ge | B::Eq => {
                let Some(l_ty) = self.operand_int_ty(lhs) else {
                    return;
                };
                let Some(r_ty) = self.operand_int_ty(rhs) else {
                    return;
                };
                if l_ty != r_ty {
                    return;
                }
                let (l_loc, l_const) = (self.operand_int_local(lhs), Self::operand_int_const(lhs));
                let (r_loc, r_const) = (self.operand_int_local(rhs), Self::operand_int_const(rhs));
                let pair: crate::state::LinCondPair = match (l_loc, l_const, r_loc, r_const) {
                    (Some(a), _, Some(b), _) if a != b => match op {
                        B::Lt => (
                            [LinearIneq::diff(a, b, -1), None],
                            [LinearIneq::diff(b, a, 0), None],
                        ),
                        B::Le => (
                            [LinearIneq::diff(a, b, 0), None],
                            [LinearIneq::diff(b, a, -1), None],
                        ),
                        B::Gt => (
                            [LinearIneq::diff(b, a, -1), None],
                            [LinearIneq::diff(a, b, 0), None],
                        ),
                        B::Ge => (
                            [LinearIneq::diff(b, a, 0), None],
                            [LinearIneq::diff(a, b, -1), None],
                        ),
                        B::Eq => (
                            [LinearIneq::diff(a, b, 0), LinearIneq::diff(b, a, 0)],
                            [None, None],
                        ),
                        B::Add
                        | B::Sub
                        | B::Mul
                        | B::Div
                        | B::Rem
                        | B::WrappingAdd
                        | B::WrappingSub
                        | B::WrappingMul
                        | B::BitAnd
                        | B::BitOr
                        | B::BitXor
                        | B::Shl
                        | B::Shr
                        | B::Ne => ([None, None], [None, None]),
                    },
                    (Some(a), _, None, Some(c)) => match op {
                        B::Lt => (
                            [c.checked_sub(1).map(|v| LinearIneq::upper(a, v)), None],
                            [LinearIneq::lower(a, c), None],
                        ),
                        B::Le => (
                            [Some(LinearIneq::upper(a, c)), None],
                            [c.checked_add(1).and_then(|v| LinearIneq::lower(a, v)), None],
                        ),
                        B::Gt => (
                            [c.checked_add(1).and_then(|v| LinearIneq::lower(a, v)), None],
                            [Some(LinearIneq::upper(a, c)), None],
                        ),
                        B::Ge => (
                            [LinearIneq::lower(a, c), None],
                            [c.checked_sub(1).map(|v| LinearIneq::upper(a, v)), None],
                        ),
                        B::Eq => (
                            [Some(LinearIneq::upper(a, c)), LinearIneq::lower(a, c)],
                            [None, None],
                        ),
                        B::Add
                        | B::Sub
                        | B::Mul
                        | B::Div
                        | B::Rem
                        | B::WrappingAdd
                        | B::WrappingSub
                        | B::WrappingMul
                        | B::BitAnd
                        | B::BitOr
                        | B::BitXor
                        | B::Shl
                        | B::Shr
                        | B::Ne => ([None, None], [None, None]),
                    },
                    (None, Some(c), Some(b), _) => match op {
                        B::Lt => (
                            [c.checked_add(1).and_then(|v| LinearIneq::lower(b, v)), None],
                            [Some(LinearIneq::upper(b, c)), None],
                        ),
                        B::Le => (
                            [LinearIneq::lower(b, c), None],
                            [c.checked_sub(1).map(|v| LinearIneq::upper(b, v)), None],
                        ),
                        B::Gt => (
                            [c.checked_sub(1).map(|v| LinearIneq::upper(b, v)), None],
                            [LinearIneq::lower(b, c), None],
                        ),
                        B::Ge => (
                            [Some(LinearIneq::upper(b, c)), None],
                            [c.checked_add(1).and_then(|v| LinearIneq::lower(b, v)), None],
                        ),
                        B::Eq => (
                            [Some(LinearIneq::upper(b, c)), LinearIneq::lower(b, c)],
                            [None, None],
                        ),
                        B::Add
                        | B::Sub
                        | B::Mul
                        | B::Div
                        | B::Rem
                        | B::WrappingAdd
                        | B::WrappingSub
                        | B::WrappingMul
                        | B::BitAnd
                        | B::BitOr
                        | B::BitXor
                        | B::Shl
                        | B::Shr
                        | B::Ne => ([None, None], [None, None]),
                    },
                    _ => ([None, None], [None, None]),
                };
                if pair.0.iter().any(Option::is_some) || pair.1.iter().any(Option::is_some) {
                    state.insert_lin_cond(dest, pair);
                }
            }
            B::Add
            | B::Sub
            | B::Mul
            | B::WrappingAdd
            | B::WrappingSub
            | B::WrappingMul
            | B::Div
            | B::Rem
            | B::BitAnd
            | B::BitOr
            | B::BitXor
            | B::Shl
            | B::Shr
            | B::Ne => {}
        }
    }

    // ---- access rule ---------------------------------------------------------

    fn access_with_mask(
        &self,
        state: &mut State,
        access: &Access<'_>,
        field_mask: Option<&[(FieldRef, crate::loans::LoanKind)]>,
        allow_reserved_pool_mut: bool,
    ) -> Result<(), ViolationKind> {
        self.access_with_mask_and_vec_idx(state, access, field_mask, allow_reserved_pool_mut, None)
    }

    fn access_with_mask_and_vec_idx(
        &self,
        state: &mut State,
        access: &Access<'_>,
        field_mask: Option<&[(FieldRef, crate::loans::LoanKind)]>,
        allow_reserved_pool_mut: bool,
        incoming_vec_elem_idx: Option<Local>,
    ) -> Result<(), ViolationKind> {
        let place: &Place = &access.place;
        if let Some(fields) = field_mask {
            for (fref, fk) in fields {
                let fp = place.clone().field(*fref);
                let fa = PlaceAccess::Borrow(match fk {
                    crate::loans::LoanKind::Shared | crate::loans::LoanKind::Reserved => {
                        zil_ir::body::Mutability::Shared
                    }
                    crate::loans::LoanKind::Exclusive => zil_ir::body::Mutability::Exclusive,
                });
                self.loan_conflict(state, &fp, fa, allow_reserved_pool_mut)?;
            }
        } else {
            self.loan_conflict_with_vec_idx(
                state,
                place,
                access.access,
                allow_reserved_pool_mut,
                incoming_vec_elem_idx,
            )?;
        }
        self.check_scope_ptr_derefs(state, place)?;
        self.check_variant_steps(state, place)?;
        let path = self
            .paths
            .tracked(place)
            .ok_or_else(|| ViolationKind::Untracked {
                place: place.clone(),
            })?;
        let through = tracked_len(place) < place.projections.len();
        match access.access {
            PlaceAccess::AddrOf { .. } => {
                if through {
                    self.require_full(state, path)
                } else {
                    Ok(())
                }
            }
            PlaceAccess::Copy
            | PlaceAccess::Borrow(_)
            | PlaceAccess::CallClosure(
                zil_ir::body::ClosureCallMode::Shared | zil_ir::body::ClosureCallMode::Mut,
            ) => self.require_full(state, path),
            PlaceAccess::InspectTag | PlaceAccess::InspectLen => {
                if through {
                    self.require_full(state, path)
                } else {
                    self.require_own(state, path)
                }
            }
            PlaceAccess::Move
            | PlaceAccess::CallClosure(zil_ir::body::ClosureCallMode::Once)
            | PlaceAccess::Drop => {
                // OpSpec has excluded indirect and borrowed storage.
                self.require_full(state, path)?;
                state.init.set_subtree(&self.paths, path, InitClaim::Uninit);
                self.invalidate(state, place);
                Ok(())
            }
            PlaceAccess::ReplaceInstance => {
                self.require_full(state, path)?;
                self.invalidate(state, place);
                Ok(())
            }
            PlaceAccess::Init => {
                if through {
                    // Writing behind an indirection: the base must be usable;
                    // OpSpec guarantees the old value carries no obligation.
                    self.require_full(state, path)?;
                } else {
                    for ancestor in self.paths.ancestors(path) {
                        if !state.init.is_definitely_init(ancestor) {
                            return Err(ViolationKind::WriteIntoUninitParent {
                                place: place.clone(),
                            });
                        }
                    }
                    self.obligation(state, path).map_err(|e| {
                        if let ViolationKind::LeakedObligation { place } = e {
                            ViolationKind::OverwriteLive { place }
                        } else {
                            e
                        }
                    })?;
                    state.init.set_subtree(&self.paths, path, InitClaim::Init);
                }
                self.invalidate(state, place);
                if let PlaceRoot::Local(d) = place.root {
                    state.tags.retain(|l, _| *l != d);
                }
                Ok(())
            }
        }
    }

    fn require_own(&self, state: &State, path: PathId) -> Result<(), ViolationKind> {
        match state.init.claim(path) {
            InitClaim::Init => Ok(()),
            InitClaim::Uninit => Err(ViolationKind::UseOfUninit {
                place: self.paths.place(path).clone(),
            }),
            InitClaim::Maybe => Err(ViolationKind::UseOfMaybeUninit {
                place: self.paths.place(path).clone(),
            }),
        }
    }

    fn require_full(&self, state: &State, path: PathId) -> Result<(), ViolationKind> {
        for p in self.paths.subtree(path) {
            self.require_own(state, p)?;
        }
        Ok(())
    }

    fn check_variant_steps(&self, state: &State, place: &Place) -> Result<(), ViolationKind> {
        for (i, step) in place.projections.iter().enumerate() {
            let expected = match step {
                Projection::Field(FieldRef { adt, variant, .. })
                    if self
                        .tys
                        .get_adt(*adt)
                        .is_some_and(|d| d.kind == AdtKind::Enum) =>
                {
                    variant.0
                }
                Projection::ErrorArm(ok) => u32::from(*ok),
                Projection::Field(_)
                | Projection::TupleField(_)
                | Projection::Index(_)
                | Projection::ConstIndex(_)
                | Projection::Deref
                | Projection::CompactDeref(_) => continue,
            };
            let base = place.prefix(i);
            if state.variants.get(&base) != Some(&expected) {
                return Err(ViolationKind::UnknownVariant {
                    place: base,
                    expected,
                });
            }
        }
        Ok(())
    }

    /// Removes facts a write/move of `written` (or a writing loan of it) may
    /// falsify. Facts about a strict sub-place's container survive: writing
    /// a payload field does not change its container's tag. Facts keyed by a
    /// local (tags, flags) die with any write into that local.
    pub(crate) fn invalidate(&self, state: &mut State, written: &Place) {
        self.invalidate_inner(state, written, false);
    }

    pub(crate) fn invalidate_for_ref_borrow(&self, state: &mut State, written: &Place) {
        self.invalidate_inner(state, written, true);
    }

    fn invalidate_inner(&self, state: &mut State, written: &Place, preserve_vec_scopes: bool) {
        let deref_write = written.first_deref().is_some();
        let deref_targets: Vec<Place> = if deref_write {
            self.reach(state, written.root)
                .iter()
                .filter_map(|id| self.loans.get(id))
                .filter(|loan| loan.kind.writes() && loan.anchored)
                .map(|loan| loan.place.clone())
                .collect()
        } else {
            Vec::new()
        };
        let inline_subplace = |sub: &Place, container: &Place| -> bool {
            sub.relation(container) == PlaceRelation::ContainedBy
                && !sub.projections[container.projections.len()..]
                    .iter()
                    .any(|pr| matches!(pr, Projection::Deref))
        };
        let stale = |p: &Place| {
            if inline_subplace(written, p) {
                false
            } else if deref_write {
                p.first_deref().is_some()
                    || deref_targets.iter().any(|t| {
                        !matches!(
                            t.relation(p),
                            PlaceRelation::Disjoint | PlaceRelation::ContainedBy
                        )
                    })
            } else if p.first_deref().is_some() && written.root != p.root {
                self.reach(state, p.root).iter().any(|id| {
                    self.loans.get(id).is_some_and(|loan| {
                        loan.anchored && loan.place.relation(written) != PlaceRelation::Disjoint
                    })
                })
            } else {
                !matches!(
                    written.relation(p),
                    PlaceRelation::Disjoint | PlaceRelation::ContainedBy
                )
            }
        };
        let key_written = |l: &Local| {
            if deref_write {
                let lp = Place::local(*l);
                deref_targets
                    .iter()
                    .any(|t| t.relation(&lp) != PlaceRelation::Disjoint)
            } else {
                written.root == PlaceRoot::Local(*l)
            }
        };
        let drop_variants: Vec<Place> = state
            .variants
            .iter()
            .filter(|(p, _)| {
                if deref_write
                    && written.root == p.root
                    && written.relation(p) == PlaceRelation::Disjoint
                    && let Some(d_idx) = written.first_deref()
                    && p.first_deref() == Some(d_idx)
                    && p.projections[d_idx + 1..]
                        .iter()
                        .all(|pr| !matches!(pr, Projection::Deref | Projection::CompactDeref(_)))
                {
                    return false;
                }
                stale(p)
            })
            .map(|(p, _)| p.clone())
            .collect();
        let drop_tags: Vec<Local> = state
            .tags
            .iter()
            .filter(|(l, p)| stale(p) || key_written(l))
            .map(|(l, _)| *l)
            .collect();
        let cx = self.body.cx(self.tys);
        let drop_field_scopes: Vec<Place> = state
            .field_ptr_scopes
            .iter()
            .filter(|(p, _)| {
                if deref_write
                    && written.root == p.root
                    && written.relation(p) == PlaceRelation::Disjoint
                {
                    return false;
                }
                if preserve_vec_scopes
                    && type_place(p, &cx).ok().is_some_and(|pt| {
                        matches!(
                            self.tys.get(pt.ty()),
                            Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                        )
                    })
                {
                    return false;
                }
                stale(p)
            })
            .map(|(p, _)| p.clone())
            .collect();
        state.variants.retain(|p, _| !drop_variants.contains(p));
        state.tags.retain(|l, _| !drop_tags.contains(l));
        // Any change inside a flagged place changes its initialization,
        // whereas a write behind a Deref cannot initialize or deinitialize
        // an inline flagged place (OpSpec forbids moves/drops behind Deref),
        // and moving/writing an active enum variant's field or ErrorUnion arm
        // cannot affect the initialization tracking of an inactive sibling.
        state.flags.retain(|l, p| {
            !key_written(l)
                && (deref_write
                    || written.relation(p) == PlaceRelation::Disjoint
                    || same_enum_sibling_variant(written, p))
        });
        state
            .neq
            .retain(|(a, b), _| !key_written(a) && !key_written(b));
        state
            .neq_conds
            .retain(|k, (a, b, _)| !key_written(k) && !key_written(a) && !key_written(b));
        if state.arith.is_some() {
            Self::invalidate_arith_inner_cold(state, &key_written);
        }
        state.ptr_scopes.retain(|l, _| {
            if !key_written(l) {
                return true;
            }
            preserve_vec_scopes
                && self.body.locals.get(l.index()).is_some_and(|d| {
                    matches!(
                        self.tys.get(d.ty),
                        Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                    )
                })
        });
        state.empty_containers.retain(|l, _| {
            if !key_written(l) {
                return true;
            }
            preserve_vec_scopes
                && self.body.locals.get(l.index()).is_some_and(|d| {
                    matches!(
                        self.tys.get(d.ty),
                        Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
                    )
                })
        });
        state
            .field_ptr_scopes
            .retain(|p, _| !drop_field_scopes.contains(p));
    }

    #[cold]
    fn invalidate_arith_inner_cold(state: &mut State, key_written: &impl Fn(&Local) -> bool) {
        let Some(aux) = &mut state.arith else {
            return;
        };
        aux.lin_facts
            .retain(|lf, _| !lf.terms.iter().any(|t| key_written(&t.local)));
        aux.lin_conds.retain(|k, (on_t, on_f)| {
            !key_written(k)
                && on_t
                    .iter()
                    .flatten()
                    .all(|lf| !lf.terms.iter().any(|t| key_written(&t.local)))
                && on_f
                    .iter()
                    .flatten()
                    .all(|lf| !lf.terms.iter().any(|t| key_written(&t.local)))
        });
        aux.loan_idx_fresh.retain(|(_, idx), _| !key_written(idx));
        if aux.is_empty() {
            state.arith = None;
        }
    }

    #[cold]
    fn invalidate_arith_root_cold(state: &mut State, rl: Local) {
        let Some(aux) = &mut state.arith else {
            return;
        };
        aux.lin_facts.retain(|lf, _| !lf.mentions(rl));
        aux.lin_conds.retain(|k, (on_t, on_f)| {
            *k != rl
                && on_t.iter().flatten().all(|lf| !lf.mentions(rl))
                && on_f.iter().flatten().all(|lf| !lf.mentions(rl))
        });
        aux.loan_idx_fresh.retain(|(_, idx), _| *idx != rl);
        if aux.is_empty() {
            state.arith = None;
        }
    }

    fn invalidate_root(&self, state: &mut State, root: PlaceRoot) {
        let mut orphaned_deref_scopes: Vec<(
            zil_ir::body::ScopeIdentity,
            zil_ir::body::ScopeIdentity,
        )> = Vec::new();
        if let PlaceRoot::Local(rl) = root
            && !state.scope_owners.is_empty()
            && let Some(enclosing_scope) = state.ptr_scopes.get(&rl).copied()
        {
            for (p, &child_id) in state.scope_owners.iter() {
                if p.root == root
                    && p.first_deref().is_some()
                    && child_id != enclosing_scope
                    && !orphaned_deref_scopes.iter().any(|(c, _)| *c == child_id)
                {
                    orphaned_deref_scopes.push((child_id, enclosing_scope));
                }
            }
        }
        state.variants.retain(|p, _| p.root != root);
        state
            .tags
            .retain(|l, p| p.root != root && PlaceRoot::Local(*l) != root);
        state
            .flags
            .retain(|l, p| p.root != root && PlaceRoot::Local(*l) != root);
        state.scope_owners.retain(|p, _| p.root != root);
        if let PlaceRoot::Local(rl) = root {
            state.neq.retain(|(a, b), _| *a != rl && *b != rl);
            state
                .neq_conds
                .retain(|k, (a, b, _)| *k != rl && *a != rl && *b != rl);
            if state.arith.is_some() {
                Self::invalidate_arith_root_cold(state, rl);
            }
            state.ptr_scopes.remove(&rl);
        }
        for (child_id, enclosing_scope) in orphaned_deref_scopes {
            if state.scope_owners.iter().any(|(_, &id)| id == child_id) {
                continue;
            }
            let rebound_locals: Vec<Local> = state
                .ptr_scopes
                .iter()
                .filter(|(_, id)| **id == child_id)
                .map(|(&l, _)| l)
                .collect();
            for l in rebound_locals {
                state.ptr_scopes.insert(l, enclosing_scope);
            }
            let rebound_fields: Vec<Place> = state
                .field_ptr_scopes
                .iter()
                .filter(|(_, id)| **id == child_id)
                .map(|(p, _)| p.clone())
                .collect();
            for p in rebound_fields {
                state.field_ptr_scopes.insert(p, enclosing_scope);
            }
            state.live_scopes.remove(&child_id);
        }
    }

    /// Independently verifies and applies a Layer-1 `BlockArithCert` against
    /// `state.lin` premises ONLY (never trusting certificate-supplied premises).
    /// Returns the number of budget steps consumed.
    pub fn apply_arith_cert(
        &self,
        state: &mut State,
        cert: &zil_ir::body::BlockArithCert,
    ) -> Result<u64, &'static str> {
        use zil_ir::body::ArithGoal;
        let check_int_local = |l: Local| -> Result<(), &'static str> {
            let decl = self
                .body
                .locals
                .get(l.index())
                .ok_or("arithmetic certificate references unknown local")?;
            if !matches!(self.tys.get(decl.ty), Some(TyKind::Int(_))) {
                return Err("arithmetic certificate goal must reference integer local");
            }
            Ok(())
        };
        match cert.goal {
            ArithGoal::Lt { left, right } | ArithGoal::Neq { left, right } => {
                check_int_local(left)?;
                check_int_local(right)?;
                if left == right {
                    return Err("reflexive strict arithmetic certificate goal");
                }
            }
            ArithGoal::Le { left, right } => {
                check_int_local(left)?;
                check_int_local(right)?;
            }
            ArithGoal::NonNeg { value } => check_int_local(value)?,
            ArithGoal::Unreachable => {}
        }
        let premises = state.sorted_lin_facts();
        let steps = crate::arith_cert::verify_refutation(&premises, cert.goal, &cert.weights)?;
        match cert.goal {
            ArithGoal::Lt { left, right } => {
                let pair = if left <= right {
                    (left, right)
                } else {
                    (right, left)
                };
                state.neq.insert(pair, ());
                if let Some(ineq) = crate::arith_cert::LinearIneq::diff(left, right, -1) {
                    state.insert_lin_fact(ineq);
                }
            }
            ArithGoal::Neq { left, right } => {
                let pair = if left <= right {
                    (left, right)
                } else {
                    (right, left)
                };
                state.neq.insert(pair, ());
            }
            ArithGoal::Le { left, right } => {
                if let Some(ineq) = crate::arith_cert::LinearIneq::diff(left, right, 0) {
                    state.insert_lin_fact(ineq);
                }
            }
            ArithGoal::NonNeg { value } => {
                if let Some(ineq) = crate::arith_cert::LinearIneq::lower(value, 0) {
                    state.insert_lin_fact(ineq);
                }
            }
            ArithGoal::Unreachable => {}
        }
        Ok(steps)
    }

    /// Walks `state.merge_parents` to find the outermost target scope of a merge lane (`zil_scope.md §8.2.2`).
    fn root_merge_target(
        &self,
        state: &State,
        mut id: zil_ir::body::ScopeIdentity,
    ) -> zil_ir::body::ScopeIdentity {
        for _ in 0..64 {
            if let Some(&parent) = state.merge_parents.get(&id) {
                id = parent;
            } else {
                break;
            }
        }
        id
    }

    /// Returns `(owning_struct_adt_ty, lexical_arena_local)` for scope identity `id`.
    /// If `id` belongs to a `struct @S` (owned or `&mut S`), returns `(Some(adt_ty), None)`.
    /// If `id` belongs to a lexical `ScopeArena` local, returns `(None, Some(local))`.
    fn scope_owner_info(
        &self,
        state: &State,
        id: zil_ir::body::ScopeIdentity,
    ) -> (Option<zil_ir::body::TyId>, Option<Local>) {
        let cx = self.body.cx(self.tys);
        let mut lexical_local = None;
        for (place, &owner_id) in state.scope_owners.iter() {
            if owner_id != id {
                continue;
            }
            if let Ok(pt) = type_place(place, &cx) {
                let inner_ty = match self.tys.get(pt.ty()) {
                    Some(TyKind::Ref { pointee, .. }) => *pointee,
                    _ => pt.ty(),
                };
                match self.tys.get(inner_ty) {
                    Some(TyKind::Adt { adt, .. })
                        if self
                            .tys
                            .get_adt(*adt)
                            .is_some_and(|d| d.scope_addr.is_some()) =>
                    {
                        return (Some(inner_ty), None);
                    }
                    Some(TyKind::Opaque(zil_ir::body::OpaqueTy::ScopeArena { .. })) => {
                        if let Some(l) = place.as_local()
                            && lexical_local.is_none()
                        {
                            lexical_local = Some(l);
                        }
                    }
                    _ => {}
                }
            }
        }
        (None, lexical_local)
    }

    fn is_pool_key(&self, ty: TyId) -> bool {
        matches!(
            self.tys.get(ty),
            Some(TyKind::Opaque(OpaqueTy::PoolKey { .. }))
        )
    }

    fn is_pool_ref(&self, ty: TyId) -> bool {
        matches!(
            self.tys.get(ty),
            Some(TyKind::Ref { pointee, .. })
                if matches!(self.tys.get(*pointee), Some(TyKind::Opaque(OpaqueTy::Pool { .. })))
        )
    }

    fn closure_summary(
        &self,
        def: zil_ir::body::ClosureId,
    ) -> Option<&zil_ir::body::ReturnSummary> {
        self.sigs
            .return_summaries?
            .iter()
            .find(|s| s.closure == Some(def))
    }

    fn pool_result_capture(
        &self,
        summary: &zil_ir::body::ReturnSummary,
        captures: &[TyId],
    ) -> Option<u32> {
        if captures.len() > 64 || summary.capture_mask == u64::MAX {
            return None;
        }
        let mut sources = captures.iter().enumerate().filter(|&(ci, &ty)| {
            summary.capture_mask & (1 << ci) != 0 && (self.is_pool_ref(ty) || self.is_pool_key(ty))
        });
        let first = sources.next()?.0;
        sources.next().is_none().then_some(first as u32)
    }

    fn pool_mismatch() -> ViolationKind {
        ViolationKind::Constraint(ConstraintError::Operator {
            reason: "Pool key does not belong to this Pool instance",
        })
    }

    fn checked_pool_captures(&self, pid: ScopeIdentity, kid: ScopeIdentity) -> bool {
        self.body
            .closure
            .and_then(|def| self.closure_summary(def))
            .is_some_and(|s| {
                s.pool_capture_pairs.iter().any(|&(p, k)| {
                    pid == ScopeIdentity::Param(20_000 + p)
                        && kid == ScopeIdentity::Param(20_000 + k)
                })
            })
    }

    fn is_async_task_local(&self, local: Local) -> bool {
        self.body.locals.get(local.index()).is_some_and(|d| {
            matches!(
                self.tys.get(d.ty),
                Some(TyKind::Opaque(zil_ir::body::OpaqueTy::AsyncTask { .. }))
            )
        })
    }

    fn scope_owner_local(&self, state: &State, id: zil_ir::body::ScopeIdentity) -> Option<Local> {
        state
            .scope_owners
            .iter()
            .find(|(_, v)| **v == id)
            .and_then(|(p, _)| p.as_local())
    }

    fn task_owner_scope_local(&self, state: &State, task_local: Local) -> Option<Local> {
        let id = state.ptr_scopes.get(&task_local).copied()?;
        self.scope_owner_local(state, id)
    }

    /// True if values of `ty` own a scope arena (`ScopeArena`, `struct @S`, `Pool<T>`, or `AsyncTaskScope`).
    fn ty_owns_scope(&self, ty: zil_ir::body::TyId) -> bool {
        match self.tys.get(ty) {
            Some(TyKind::Opaque(
                zil_ir::body::OpaqueTy::ScopeArena { .. }
                | zil_ir::body::OpaqueTy::Pool { .. }
                | zil_ir::body::OpaqueTy::AsyncTaskScope { .. },
            )) => true,
            Some(TyKind::Adt { adt, .. }) => self
                .tys
                .get_adt(*adt)
                .is_some_and(|d| d.scope_addr.is_some()),
            _ => false,
        }
    }

    /// Recursively collects owned `Pool` field places and declared `@self.<pool>` sibling
    /// field bindings `(key_place, pool_place, field_ty)` inside single-variant structs.
    fn collect_struct_pool_fields(
        &self,
        base_place: &Place,
        ty: zil_ir::body::TyId,
        depth: usize,
        out_pools: &mut Vec<Place>,
        out_bindings: &mut Vec<(Place, Place, zil_ir::body::TyId)>,
    ) {
        if depth > 4 {
            return;
        }
        let Some(TyKind::Adt { adt, args }) = self.tys.get(ty) else {
            return;
        };
        let Some(def) = self.tys.get_adt(*adt) else {
            return;
        };
        if def.variants.len() != 1 {
            return;
        }
        let variant = &def.variants[0];
        for (fi, f) in variant.fields.iter().enumerate() {
            let fty = self.tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
            let field_place =
                base_place
                    .clone()
                    .project(Projection::Field(zil_ir::body::FieldRef {
                        adt: *adt,
                        variant: zil_ir::body::VariantIdx(0),
                        field: zil_ir::body::FieldIdx(fi as u32),
                        args: *args,
                    }));
            if matches!(
                self.tys.get(fty),
                Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Pool { .. }))
            ) {
                out_pools.push(field_place);
            } else if let Some(pool_fi) = f.self_pool_field {
                let pool_place =
                    base_place
                        .clone()
                        .project(Projection::Field(zil_ir::body::FieldRef {
                            adt: *adt,
                            variant: zil_ir::body::VariantIdx(0),
                            field: pool_fi,
                            args: *args,
                        }));
                out_bindings.push((field_place, pool_place, fty));
            } else if matches!(self.tys.get(fty), Some(TyKind::Adt { .. })) {
                self.collect_struct_pool_fields(
                    &field_place,
                    fty,
                    depth + 1,
                    out_pools,
                    out_bindings,
                );
            }
        }
    }

    /// Whether `place` has a tagged enum or error-union type whose variants can be
    /// refined independently via `state.variants`.
    fn place_is_tagged(&self, place: &Place) -> bool {
        let cx = self.body.cx(self.tys);
        let Ok(pt) = type_place(place, &cx) else {
            return false;
        };
        match self.tys.get(pt.ty()) {
            Some(TyKind::Adt { adt, .. }) => self.tys.adt(*adt).kind == AdtKind::Enum,
            Some(TyKind::ErrorUnion { .. }) => true,
            _ => false,
        }
    }

    /// Binds every `PoolKey` leaf of a `@self.<pool>` sibling field `key_place: field_ty`
    /// to `pool_id` in `field_ptr_scopes` (or `key_place` itself for opaque containers
    /// such as `Vec<Key<@self.<pool>>>`).
    fn bind_self_pool_field_scopes(
        &self,
        field_ptr_scopes: &mut MustFacts<Place, zil_ir::body::ScopeIdentity>,
        key_place: &Place,
        field_ty: zil_ir::body::TyId,
        pool_id: zil_ir::body::ScopeIdentity,
    ) {
        let leaves = crate::collect_pool_key_leaves(self.tys, field_ty);
        if !leaves.is_empty() {
            for (steps, _) in &leaves {
                if let Some(lp) = crate::place_with_leaf_steps(self.tys, key_place, field_ty, steps)
                {
                    field_ptr_scopes.insert(lp, pool_id);
                }
            }
        } else {
            field_ptr_scopes.insert(key_place.clone(), pool_id);
        }
    }

    /// Validates that `val_place: val_ty` only carries `@self.<pool>` keys belonging to `pool_id`.
    /// - Empty `Vec` containers carry no keys and are accepted (`allow_unscoped_container` also
    ///   permits an already-constructed struct's unscoped empty `Vec` field).
    /// - Composite/enum values (such as `Option<Key<@self.<pool>>>`) are checked per `PoolKey`
    ///   leaf: inactive variant/error arms (`State::place_variant_inactive`) carry no key and are
    ///   skipped, while every active leaf must match `Some(pool_id)`.
    fn check_self_pool_value_matches_pool(
        &self,
        state: &State,
        val_place: &Place,
        val_ty: zil_ir::body::TyId,
        pool_id: Option<zil_ir::body::ScopeIdentity>,
        allow_unscoped_container: bool,
    ) -> Result<(), ViolationKind> {
        if matches!(
            self.tys.get(val_ty),
            Some(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec { .. }))
        ) {
            if !allow_unscoped_container
                && val_place
                    .as_local()
                    .is_some_and(|l| state.empty_containers.get(&l).is_some())
            {
                return Ok(());
            }
            let val_scope = self.resolve_ptr_scope(state, val_place);
            if allow_unscoped_container && val_scope.is_none() {
                return Ok(());
            }
            if val_scope.is_none() || val_scope != pool_id {
                return Err(Self::pool_mismatch());
            }
            return Ok(());
        }
        let leaves = crate::collect_pool_key_leaves(self.tys, val_ty);
        if !leaves.is_empty() {
            for (steps, _) in &leaves {
                let Some(leaf_place) =
                    crate::place_with_leaf_steps(self.tys, val_place, val_ty, steps)
                else {
                    return Err(Self::pool_mismatch());
                };
                if State::place_variant_inactive(&state.variants, &leaf_place) {
                    continue;
                }
                let leaf_scope = self
                    .resolve_ptr_scope(state, &leaf_place)
                    .or_else(|| self.resolve_ptr_scope(state, val_place));
                if leaf_scope.is_none() || leaf_scope != pool_id {
                    return Err(Self::pool_mismatch());
                }
            }
            return Ok(());
        }
        let val_scope = self.resolve_ptr_scope(state, val_place);
        if val_scope.is_none() || val_scope != pool_id {
            return Err(Self::pool_mismatch());
        }
        Ok(())
    }

    /// Checks that every `@self.<pool>` sibling field inside `base_place: ty` either
    /// matches its owning `Pool` field's current `ScopeIdentity`, is an empty container,
    /// or has all its `PoolKey` leaves in inactive variants (e.g. `Option.None()`).
    fn check_struct_self_pool_invariant(
        &self,
        state: &State,
        base_place: &Place,
        ty: zil_ir::body::TyId,
    ) -> Result<(), ViolationKind> {
        let mut pools = Vec::new();
        let mut bindings = Vec::new();
        self.collect_struct_pool_fields(base_place, ty, 0, &mut pools, &mut bindings);
        for (key_place, pool_place, field_ty) in bindings {
            let pool_id = self.resolve_scope_owner(state, &pool_place);
            self.check_self_pool_value_matches_pool(state, &key_place, field_ty, pool_id, true)?;
        }
        Ok(())
    }

    /// If `place` ends in a struct field annotated with `@self.<pool>`, returns
    /// `(sibling_pool_place, field_ty)`.
    fn resolve_field_self_pool_target(&self, place: &Place) -> Option<(Place, zil_ir::body::TyId)> {
        let Some(Projection::Field(fr)) = place.projections.last() else {
            return None;
        };
        let fdef = self.tys.get_adt(fr.adt)?.field(fr.variant, fr.field)?;
        let pool_fi = fdef.self_pool_field?;
        let fty = self.tys.subst_lookup(fdef.ty, fr.args).unwrap_or(fdef.ty);
        let mut pool_place = place.clone();
        if let Some(last) = pool_place.projections.last_mut() {
            *last = Projection::Field(zil_ir::body::FieldRef {
                adt: fr.adt,
                variant: fr.variant,
                field: pool_fi,
                args: fr.args,
            });
        }
        Some((pool_place, fty))
    }

    /// Resolves the scope identity owned by `place` (or its enclosing owner prefix).
    fn resolve_scope_owner(
        &self,
        state: &State,
        place: &Place,
    ) -> Option<zil_ir::body::ScopeIdentity> {
        if let Some(id) = state.scope_owners.get(place).copied() {
            return Some(id);
        }
        if !place.projections.is_empty() && !state.scope_owners.is_empty() {
            for (k, &id) in state.scope_owners.iter() {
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
                    return Some(id);
                }
            }
        }
        for len in (0..place.projections.len()).rev() {
            let prefix = place.prefix(len);
            if let Some(id) = state.scope_owners.get(&prefix).copied() {
                return Some(id);
            }
        }
        None
    }

    /// Resolves the scope identity of the innermost `ScopePtr` dereference in `place`
    /// (works whether the `ScopePtr` is a local, a capture, or a composite field).
    fn resolve_enclosing_scope_slot_id(
        &self,
        state: &State,
        place: &Place,
    ) -> Option<zil_ir::body::ScopeIdentity> {
        place.first_deref()?;
        let cx = self.body.cx(self.tys);
        let mut cur_ty = match place.root {
            PlaceRoot::Local(l) => cx.local_ty(l),
            PlaceRoot::Capture(i) => cx.capture_ty(i),
        };
        let mut found: Option<(usize, zil_ir::body::Region)> = None;
        for (idx, step) in place.projections.iter().enumerate() {
            let Some(ct) = cur_ty else { break };
            if matches!(step, Projection::Deref | Projection::CompactDeref(_))
                && let Some(TyKind::ScopePtr { region, .. }) = self.tys.get(ct)
            {
                found = Some((idx, *region));
            }
            let next_prefix = place.prefix(idx + 1);
            cur_ty = type_place(&next_prefix, &cx).ok().map(|t| t.ty());
        }
        let (deref_idx, region) = found?;
        let base = place.prefix(deref_idx);
        self.resolve_ptr_scope(state, &base).or(match region {
            zil_ir::body::Region::Param(r) => Some(zil_ir::body::ScopeIdentity::Param(r)),
            zil_ir::body::Region::Static | zil_ir::body::Region::Var(_) => None,
        })
    }

    /// Rejects storing an uncommitted merge-lane scope pointer into any outer scope slot,
    /// parent scope owner field, or dereferenced reference before commit (`zil_scope.md §8.2.2, §12 L513`).
    fn check_no_merge_lane_escape(
        &self,
        state: &State,
        dest: &Place,
        val_place: &Place,
    ) -> Result<(), ViolationKind> {
        let Some(val_scope) = self.resolve_ptr_scope(state, val_place) else {
            return Ok(());
        };
        if state.merge_parents.get(&val_scope).is_none() {
            return Ok(());
        }
        let cx = self.body.cx(self.tys);
        if crate::loans::extract_scope_slot(dest, &cx, self.tys).is_some() {
            let target_id = self.resolve_enclosing_scope_slot_id(state, dest);
            if target_id != Some(val_scope) {
                return Err(ViolationKind::Constraint(ConstraintError::Operator {
                    reason: "cannot store merge-lane scope pointer into outer scope slot before commit",
                }));
            }
            return Ok(());
        }
        if dest.first_deref().is_some() {
            return Err(ViolationKind::Constraint(ConstraintError::Operator {
                reason: "cannot store merge-lane scope pointer through outer reference before commit",
            }));
        }
        if let Some(owner_id) = self.resolve_scope_owner(state, dest)
            && owner_id != val_scope
        {
            return Err(ViolationKind::Constraint(ConstraintError::Operator {
                reason: "cannot store merge-lane scope pointer into outer scope owner before commit",
            }));
        }
        Ok(())
    }

    /// Expands `closing` with any scope/pool identities owned behind a `ScopePtr`
    /// whose enclosing scope is already in `closing` (transitively).
    fn expand_closing_child_scopes(
        &self,
        state: &State,
        closing: &mut Vec<zil_ir::body::ScopeIdentity>,
    ) {
        if closing.is_empty() || state.scope_owners.is_empty() {
            return;
        }
        let cx = self.body.cx(self.tys);
        loop {
            let before = closing.len();
            for (owner_place, &child_id) in state.scope_owners.iter() {
                if closing.contains(&child_id) {
                    continue;
                }
                if let Some(slot) = crate::loans::extract_scope_slot(owner_place, &cx, self.tys)
                    && let Some(parent_id) = slot
                        .ptr_local
                        .and_then(|l| state.ptr_scopes.get(&l).copied())
                        .or_else(|| slot.static_region.map(zil_ir::body::ScopeIdentity::Param))
                    && closing.contains(&parent_id)
                {
                    closing.push(child_id);
                }
            }
            if closing.len() == before {
                break;
            }
        }
    }

    /// Looks up an exact (or field-path equivalent) `field_ptr_scopes` entry for `place`.
    fn resolve_exact_field_ptr_scope(
        &self,
        state: &State,
        place: &Place,
    ) -> Option<zil_ir::body::ScopeIdentity> {
        if let Some(id) = state.field_ptr_scopes.get(place).copied() {
            return Some(id);
        }
        if !place.projections.is_empty() && !state.field_ptr_scopes.is_empty() {
            for (k, &id) in state.field_ptr_scopes.iter() {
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
                    return Some(id);
                }
            }
        }
        None
    }

    /// For a borrow of a `@self.<pool>` sibling field (or a sub-place inside it),
    /// returns the sibling pool's `ScopeIdentity` iff the field's tracked provenance
    /// still matches its sibling pool owner. This preserves pool identity behind a
    /// `ScopePtr` deref (`(*h).keys`) without weakening escape checks when the pool
    /// has been swapped/replaced.
    fn resolve_self_pool_field_ref_scope(
        &self,
        state: &State,
        place: &Place,
    ) -> Option<zil_ir::body::ScopeIdentity> {
        for len in (1..=place.projections.len()).rev() {
            let prefix = place.prefix(len);
            if let Some((pool_place, _)) = self.resolve_field_self_pool_target(&prefix) {
                let field_id = self
                    .resolve_exact_field_ptr_scope(state, place)
                    .or_else(|| self.resolve_exact_field_ptr_scope(state, &prefix))?;
                let pool_id = self.resolve_scope_owner(state, &pool_place)?;
                if field_id == pool_id {
                    return Some(field_id);
                }
                return None;
            }
        }
        None
    }

    /// Resolves the scope identity carried by `place`.
    fn resolve_ptr_scope(
        &self,
        state: &State,
        place: &Place,
    ) -> Option<zil_ir::body::ScopeIdentity> {
        if let Some(id) = self.resolve_exact_field_ptr_scope(state, place) {
            return Some(id);
        }
        if let Some(l) = place.as_local()
            && let Some(id) = state.ptr_scopes.get(&l).copied()
        {
            return Some(id);
        }
        let cx = self.body.cx(self.tys);
        let place_ty = type_place(place, &cx).ok().map(|pt| pt.ty());
        if place.projections.len() >= 2
            && matches!(place.projections.last(), Some(Projection::Deref))
            && !state.field_ptr_scopes.is_empty()
            && place_ty.is_some_and(|ty| self.ty_carries_scope_ptr_deep(ty, true))
        {
            let mut cur_len = place.projections.len();
            while cur_len > 1 && matches!(place.projections[cur_len - 1], Projection::Deref) {
                cur_len -= 1;
                let prefix = place.prefix(cur_len);
                let Ok(pt) = type_place(&prefix, &cx) else {
                    break;
                };
                if !matches!(self.tys.get(pt.ty()), Some(TyKind::Ref { .. })) {
                    break;
                }
                if let Some(id) = self.resolve_exact_field_ptr_scope(state, &prefix) {
                    return Some(id);
                }
            }
        }
        if let Some(owner_id) = self.resolve_scope_owner(state, place)
            && let Some(ty) = place_ty
            && self.ty_carries_scope_ptr(ty)
        {
            return Some(owner_id);
        }
        if let PlaceRoot::Local(root_l) = place.root
            && let Some(id) = state.ptr_scopes.get(&root_l).copied()
            && self.resolve_field_self_pool_target(place).is_none()
        {
            let has_field_entries = !place.projections.is_empty()
                && state
                    .field_ptr_scopes
                    .iter()
                    .any(|(k, _)| k.root == PlaceRoot::Local(root_l));
            if !has_field_entries {
                let inherits = match place_ty {
                    Some(ty) if place.first_deref().is_some() => {
                        self.ty_carries_scope_ptr_deep(ty, false)
                    }
                    Some(ty) => self.ty_carries_scope_ptr_deep(ty, true),
                    None => false,
                };
                if inherits {
                    return Some(id);
                }
            }
        }
        if let PlaceRoot::Capture(ci) = place.root
            && let Some(ty) = place_ty
            && self.ty_carries_scope_ptr_deep(ty, place.first_deref().is_none())
        {
            if let Some(TyKind::ScopePtr {
                region: zil_ir::body::Region::Param(r),
                ..
            }) = self.tys.get(ty)
            {
                return Some(zil_ir::body::ScopeIdentity::Param(*r));
            }
            return Some(zil_ir::body::ScopeIdentity::Param(20_000 + ci));
        }
        if let Some(ty) = place_ty {
            match self.tys.get(ty) {
                Some(TyKind::ScopePtr {
                    region: zil_ir::body::Region::Param(r),
                    ..
                })
                | Some(TyKind::Opaque(zil_ir::body::OpaqueTy::PoolKey {
                    region: zil_ir::body::Region::Param(r),
                }))
                | Some(TyKind::Opaque(zil_ir::body::OpaqueTy::AsyncTask {
                    region: zil_ir::body::Region::Param(r),
                    ..
                }))
                | Some(TyKind::Opaque(zil_ir::body::OpaqueTy::AsyncTaskReservation {
                    region: zil_ir::body::Region::Param(r),
                    ..
                })) => return Some(zil_ir::body::ScopeIdentity::Param(*r)),
                _ => {}
            }
        }
        None
    }

    fn ty_carries_scope_ptr_deep(&self, ty: zil_ir::body::TyId, include_refs: bool) -> bool {
        fn go(
            tys: &zil_ir::body::TyTable,
            ty: zil_ir::body::TyId,
            include_refs: bool,
            seen: &mut Vec<zil_ir::body::TyId>,
        ) -> bool {
            if seen.contains(&ty) {
                return false;
            }
            seen.push(ty);
            match tys.get(ty) {
                Some(TyKind::ScopePtr { .. })
                | Some(TyKind::Opaque(
                    zil_ir::body::OpaqueTy::PoolKey { .. }
                    | zil_ir::body::OpaqueTy::AsyncTask { .. }
                    | zil_ir::body::OpaqueTy::AsyncTaskReservation { .. },
                )) => true,
                Some(TyKind::Opaque(
                    zil_ir::body::OpaqueTy::Vec { element }
                    | zil_ir::body::OpaqueTy::VecIntoIter { element },
                )) => go(tys, *element, include_refs, seen),
                Some(TyKind::Ref { .. }) => include_refs,
                Some(TyKind::Tuple(elems)) => elems.iter().any(|&e| go(tys, e, include_refs, seen)),
                Some(TyKind::Array { element: elem, .. }) | Some(TyKind::Slice(elem)) => {
                    go(tys, *elem, include_refs, seen)
                }
                Some(TyKind::ErrorUnion { ok, err }) => {
                    go(tys, *ok, include_refs, seen) || go(tys, *err, include_refs, seen)
                }
                Some(TyKind::Adt { adt, args }) => {
                    if let Some(ga) = tys.get_args(*args)
                        && ga.tys.iter().any(|&t| go(tys, t, include_refs, seen))
                    {
                        return true;
                    }
                    let Some(def) = tys.get_adt(*adt) else {
                        return false;
                    };
                    for v in &def.variants {
                        for f in &v.fields {
                            let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            if go(tys, fty, include_refs, seen) {
                                return true;
                            }
                        }
                    }
                    false
                }
                _ => false,
            }
        }
        go(self.tys, ty, include_refs, &mut Vec::new())
    }

    fn ty_carries_scope_ptr(&self, ty: zil_ir::body::TyId) -> bool {
        match self.tys.get(ty) {
            Some(TyKind::ScopePtr { .. })
            | Some(TyKind::Opaque(
                zil_ir::body::OpaqueTy::PoolKey { .. }
                | zil_ir::body::OpaqueTy::AsyncTask { .. }
                | zil_ir::body::OpaqueTy::AsyncTaskReservation { .. },
            )) => true,
            Some(TyKind::Ref { pointee, .. }) => self.ty_carries_scope_ptr(*pointee),
            Some(TyKind::Adt { adt, args }) if self.tys.is_option_adt(*adt) => self
                .tys
                .get_args(*args)
                .and_then(|ga| ga.tys.first().copied())
                .is_some_and(|inner| self.ty_carries_scope_ptr(inner)),
            _ => false,
        }
    }

    /// Returns `Some(addr)` if `ty` (or `Option<ty>`) is a `ScopePtr` with an elided
    /// (non-`Param`) scope region bound to its enclosing scope owner (`zil_scope.md §3.3, §6.2`).
    fn ty_elided_scope_ptr_addr(&self, ty: zil_ir::body::TyId) -> Option<zil_ir::body::ScopeAddr> {
        match self.tys.get(ty) {
            Some(TyKind::ScopePtr { region, addr, .. })
                if !matches!(region, zil_ir::body::Region::Param(_)) =>
            {
                Some(*addr)
            }
            Some(TyKind::Adt { adt, args }) if self.tys.is_option_adt(*adt) => self
                .tys
                .get_args(*args)
                .and_then(|ga| ga.tys.first().copied())
                .and_then(|inner| self.ty_elided_scope_ptr_addr(inner)),
            _ => None,
        }
    }

    /// Verifies that closing scope identity `id` leaves no live `ScopePtr`, `Key<@p>`,
    /// or derived borrow referencing `id` (`zil_scope.md §3.4, §4.2, §9`).
    fn check_scope_close(
        &self,
        state: &State,
        id: zil_ir::body::ScopeIdentity,
        live_after: &crate::state::BitSet,
        closing_local: Option<Local>,
    ) -> Result<(), ViolationKind> {
        for (l, &scope_id) in state.ptr_scopes.iter() {
            if scope_id == id && Some(*l) != closing_local && live_after.contains(l.index()) {
                return Err(ViolationKind::EscapingLocalBorrow {
                    loan: OpLocation {
                        block: BlockId(0),
                        instruction: None,
                    },
                });
            }
        }
        for (place, &scope_id) in state.field_ptr_scopes.iter() {
            if scope_id == id
                && let PlaceRoot::Local(l) = place.root
                && Some(l) != closing_local
                && live_after.contains(l.index())
                && !State::place_variant_inactive(&state.variants, place)
            {
                return Err(ViolationKind::EscapingLocalBorrow {
                    loan: OpLocation {
                        block: BlockId(0),
                        instruction: None,
                    },
                });
            }
        }
        Ok(())
    }

    fn loan_target_places(&self, state: &State, ref_place: &Place) -> Vec<Place> {
        let mut out = Vec::new();
        let carried = self.reach_place(state, ref_place);
        for lid in carried.iter() {
            if let Some(loan) = self.loans.get(lid)
                && !out.contains(&loan.place)
            {
                out.push(loan.place.clone());
            }
        }
        out
    }

    fn deref_loan_target_places(&self, state: &State, place: &Place) -> Vec<Place> {
        let Some(deref_idx) = place.first_deref() else {
            return Vec::new();
        };
        let base_ref = Place {
            root: place.root,
            projections: place.projections[..deref_idx].to_vec(),
        };
        self.loan_target_places(state, &base_ref)
    }

    fn swap_scope_owners(&self, state: &mut State, left: &Place, right: &Place) {
        let left_entries: Vec<(Vec<Projection>, zil_ir::body::ScopeIdentity)> = state
            .scope_owners
            .iter()
            .filter(|(k, _)| left.is_prefix_of(k))
            .map(|(k, &id)| (k.projections[left.projections.len()..].to_vec(), id))
            .collect();
        let right_entries: Vec<(Vec<Projection>, zil_ir::body::ScopeIdentity)> = state
            .scope_owners
            .iter()
            .filter(|(k, _)| right.is_prefix_of(k))
            .map(|(k, &id)| (k.projections[right.projections.len()..].to_vec(), id))
            .collect();
        if left_entries.is_empty() && right_entries.is_empty() {
            return;
        }
        state
            .scope_owners
            .retain(|k, _| !left.is_prefix_of(k) && !right.is_prefix_of(k));
        for (suffix, id) in left_entries {
            let mut np = right.clone();
            np.projections.extend(suffix);
            state.scope_owners.insert(np, id);
        }
        for (suffix, id) in right_entries {
            let mut np = left.clone();
            np.projections.extend(suffix);
            state.scope_owners.insert(np, id);
        }
    }

    /// Checks all `ScopePtr` dereferences inside `place`:
    /// 1. Scope identity must be known and alive in `state.live_scopes`.
    /// 2. Any `CompactDeref(arena_local)` must supply an arena matching that scope identity.
    fn check_scope_ptr_derefs(&self, state: &State, place: &Place) -> Result<(), ViolationKind> {
        if place.first_deref().is_none() {
            return Ok(());
        }
        let cx = self.body.cx(self.tys);
        let mut cur_ty = match place.root {
            PlaceRoot::Local(l) => cx.local_ty(l),
            PlaceRoot::Capture(i) => cx.capture_ty(i),
        };
        for (idx, step) in place.projections.iter().enumerate() {
            let Some(ct) = cur_ty else { break };
            if matches!(step, Projection::Deref | Projection::CompactDeref(_))
                && let Some(TyKind::ScopePtr { region, .. }) = self.tys.get(ct)
            {
                let prefix = place.prefix(idx);
                let fallback_id = match region {
                    zil_ir::body::Region::Param(r) => Some(zil_ir::body::ScopeIdentity::Param(*r)),
                    zil_ir::body::Region::Static | zil_ir::body::Region::Var(_) => None,
                };
                let ptr_id = self.resolve_ptr_scope(state, &prefix).or(fallback_id);
                let Some(id) = ptr_id else {
                    return Err(ViolationKind::EscapingLocalBorrow {
                        loan: OpLocation {
                            block: BlockId(0),
                            instruction: None,
                        },
                    });
                };
                if state.live_scopes.get(&id).is_none() {
                    return Err(ViolationKind::EscapingLocalBorrow {
                        loan: OpLocation {
                            block: BlockId(0),
                            instruction: None,
                        },
                    });
                }
                if let Projection::CompactDeref(arena_local) = step {
                    let arena_id = self.resolve_scope_owner(state, &Place::local(*arena_local));
                    if arena_id != Some(id) {
                        return Err(ViolationKind::Constraint(ConstraintError::Operator {
                            reason: "compact scope dereference base does not match pointer scope identity",
                        }));
                    }
                }
            }
            let next_prefix = place.prefix(idx + 1);
            cur_ty = type_place(&next_prefix, &cx).ok().map(|t| t.ty());
        }
        Ok(())
    }

    /// Rejects storing a scope's owner directly or indirectly into its own scope (`zil_scope.md §5, §12 L537`).
    fn check_owner_not_in_own_scope(
        &self,
        state: &State,
        target_scope: zil_ir::body::ScopeIdentity,
        val_place: &Place,
    ) -> Result<(), ViolationKind> {
        for (owner_place, &owner_id) in state.scope_owners.iter() {
            if owner_id == target_scope
                && (val_place.is_prefix_of(owner_place) || owner_place.is_prefix_of(val_place))
            {
                return Err(ViolationKind::Constraint(ConstraintError::Operator {
                    reason: "scope owner cannot be placed or stored into its own scope",
                }));
            }
        }
        Ok(())
    }

    /// Transfers all `scope_owners` entries under `src` prefix to `dst` prefix (`zil_scope.md §3.4, §12 L501`).
    fn transfer_scope_owners(&self, state: &mut State, src: &Place, dst: &Place) {
        let moved: Vec<(Place, zil_ir::body::ScopeIdentity)> = state
            .scope_owners
            .iter()
            .filter(|(p, _)| src.is_prefix_of(p))
            .map(|(p, &id)| {
                let mut new_projs = dst.projections.clone();
                new_projs.extend_from_slice(&p.projections[src.projections.len()..]);
                (
                    Place {
                        root: dst.root,
                        projections: new_projs,
                    },
                    id,
                )
            })
            .collect();
        state.scope_owners.retain(|p, _| !src.is_prefix_of(p));
        state.scope_owners.retain(|p, _| !dst.is_prefix_of(p));
        for (p, id) in moved {
            state.scope_owners.insert(p, id);
        }
    }

    /// After `flag = set`: if `flag` is declared for a place whose whole
    /// subtree is definitely in the state `set` names, the two are equal.
    fn establish_flag(&self, state: &mut State, dest: &Place, set: bool) {
        let Some(flag) = dest.as_local() else { return };
        let Some(place) = self.declared_flag(flag) else {
            return;
        };
        let Some(path) = self.paths.lookup(place) else {
            return;
        };
        let holds = if set {
            state.init.subtree_definitely_init(&self.paths, path)
        } else {
            state.init.subtree_definitely_uninit(&self.paths, path)
        };
        if holds {
            state.flags.insert(flag, place.clone());
        }
    }

    /// On a switch over a flag known to equal "`place` is initialized", each
    /// edge whose flag value is fixed fixes the initialization of `place`.
    fn refine_by_flag(
        &self,
        state: &mut State,
        place: &Place,
        arms: &[(u128, BlockId)],
        kind: EdgeKind,
    ) {
        let value = match kind {
            EdgeKind::SwitchArm(v) => Some(v),
            EdgeKind::SwitchOtherwise => {
                let covered = |v: u128| arms.iter().any(|(a, _)| *a == v);
                match (covered(0), covered(1)) {
                    (true, false) => Some(1),
                    (false, true) => Some(0),
                    (true, true) | (false, false) => None,
                }
            }
            EdgeKind::Goto | EdgeKind::CallReturn | EdgeKind::CallCancel | EdgeKind::AssertOk => {
                None
            }
        };
        let Some(path) = self.paths.lookup(place) else {
            return;
        };
        match value {
            Some(0) => state.init.set_subtree(&self.paths, path, InitClaim::Uninit),
            Some(1) => state.init.set_subtree(&self.paths, path, InitClaim::Init),
            Some(_) | None => {}
        }
    }

    fn root_path(&self, local: Local) -> Result<PathId, ViolationKind> {
        self.paths
            .root(PlaceRoot::Local(local))
            .ok_or_else(|| ViolationKind::Untracked {
                place: Place::local(local),
            })
    }

    // ---- obligations ---------------------------------------------------------

    /// Fails if the value at `path` may still carry a cleanup obligation.
    pub fn obligation(&self, state: &State, path: PathId) -> Result<(), ViolationKind> {
        let place = self.paths.place(path).clone();
        let leak = || ViolationKind::LeakedObligation {
            place: place.clone(),
        };
        let env = &self.body.param_env;
        let ty = type_place(&place, &self.body.cx(self.tys))
            .map_err(|e| ViolationKind::Constraint(ConstraintError::Place(e)))?
            .ty();
        if state.init.claim(path) == InitClaim::Uninit {
            // Descendants of an uninitialized path must be uninitialized too;
            // a forged state that says otherwise is checked, not trusted.
            return match self
                .paths
                .subtree(path)
                .skip(1)
                .find(|c| state.init.claim(*c) != InitClaim::Uninit)
            {
                Some(c) => self.obligation(state, c),
                None => Ok(()),
            };
        }
        if !self.tys.needs_cleanup(ty, env) {
            return Ok(());
        }
        let is_linear_self_discharge = place.as_local() == Some(Local(0))
            && matches!(
                (self.role, self.tys.kind(ty)),
                (
                    zil_ir::body::FnRole::Abandon(adt) | zil_ir::body::FnRole::LinearMethod(adt),
                    TyKind::Adt { adt: p_adt, .. }
                ) if adt == *p_adt
            );
        if !is_linear_self_discharge && self.paths.children(path).next().is_none() {
            return Err(leak());
        }
        // Partially moved (or consuming `self` of a linear ADT in its own method/abandon):
        // the obligation is that of each remaining part.
        let components: Vec<(Place, zil_ir::body::TyId)> = match self.tys.kind(ty) {
            TyKind::Adt { adt, args } => {
                let def = self.tys.adt(*adt);
                if def.user_drop
                    || def.scope_addr.is_some()
                    || (def.is_linear && !is_linear_self_discharge)
                {
                    return Err(leak());
                }
                let variant = match def.kind {
                    AdtKind::Enum => match state.variants.get(&place) {
                        Some(v) => zil_ir::body::VariantIdx(*v),
                        None => return Err(leak()),
                    },
                    AdtKind::Record => zil_ir::body::VariantIdx(0),
                };
                let fields = def.variant(variant).map(|v| v.fields.len()).unwrap_or(0);
                let mut out = Vec::with_capacity(fields);
                for f in 0..fields {
                    let field = FieldRef {
                        adt: *adt,
                        variant,
                        field: FieldIdx::from_index(f),
                        args: *args,
                    };
                    let fty = self
                        .tys
                        .field_ty(*adt, variant, field.field, *args)
                        .ok_or_else(leak)?;
                    out.push((place.clone().field(field), fty));
                }
                out
            }
            TyKind::Tuple(items) => items
                .iter()
                .enumerate()
                .map(|(i, t)| (place.clone().project(Projection::TupleField(i as u32)), *t))
                .collect(),
            TyKind::ErrorUnion { ok, err } => match state.variants.get(&place) {
                Some(1) => vec![(place.clone().project(Projection::ErrorArm(true)), *ok)],
                Some(0) => vec![(place.clone().project(Projection::ErrorArm(false)), *err)],
                _ => return Err(leak()),
            },
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Closure { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => return Err(leak()),
        };
        for (component, cty) in components {
            match self.paths.lookup(&component) {
                Some(child) => self.obligation(state, child)?,
                // Never moved separately: it shares the parent's state, which
                // is live or maybe-live here.
                None if self.tys.needs_cleanup(cty, env) => {
                    return Err(ViolationKind::LeakedObligation { place: component });
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Every owned root must be settled when the function returns.
    pub fn exit_obligations(&self, state: &State) -> Result<(), ViolationKind> {
        for i in 0..self.body.locals.len() {
            self.obligation(state, self.root_path(Local::from_index(i))?)?;
        }
        let closure_kind = self
            .body
            .closure
            .and_then(|c| self.tys.closure(c))
            .map(|c| c.kind);
        if closure_kind == Some(ClosureKind::FnOnce) {
            for c in 0..self.body.captures.len() {
                if let Some(path) = self.paths.root(PlaceRoot::Capture(c as u32)) {
                    self.obligation(state, path)?;
                }
            }
        } else if closure_kind == Some(ClosureKind::FnMut) {
            for c in 0..self.body.captures.len() {
                if let Some(path) = self.paths.root(PlaceRoot::Capture(c as u32)) {
                    self.require_full(state, path)?;
                }
            }
        }
        Ok(())
    }
}

/// Intrinsics whose effects are exactly the ordinary call effects: operands
/// are read or moved, the destination is initialized on return, and loans
/// flow as for any call. None of these returns an untracked address.
/// Every other intrinsic has a protocol that is not specified yet.
fn intrinsic_rule(op: zil_ir::body::IntrinsicOp) -> Result<(), &'static str> {
    use zil_ir::body::IntrinsicOp as I;
    match op {
        I::BoxDynCreate
        | I::MutexCreate
        | I::MutexLock
        | I::MutexValue
        | I::MutexUnlock
        | I::SyncInit
        | I::SyncLoad
        | I::SyncStore
        | I::SyncFetchAdd
        | I::SyncCompareExchange
        | I::SyncLoadOrdered(_)
        | I::SyncStoreOrdered(_)
        | I::SyncFetchAddOrdered(_)
        | I::SyncExchangeOrdered(_)
        | I::SyncCompareExchangeOrdered { .. }
        | I::CNull
        | I::CCallback
        | I::ScopeArenaNew { .. }
        | I::ScopeArenaReset
        | I::ScopePlace { .. }
        | I::ScopeTryPlace { .. }
        | I::ScopeMergeBegin { .. }
        | I::ScopeMergeCommit { .. }
        | I::ScopeMergeRollback { .. }
        | I::PoolNew
        | I::PoolPut
        | I::PoolGet { .. }
        | I::PoolRemove
        | I::PoolLen
        | I::CellNew
        | I::CellGet
        | I::CellSet
        | I::CellReplace
        | I::VecNew
        | I::VecLen
        | I::VecCapacity
        | I::VecReserve
        | I::VecPush
        | I::VecTryPush
        | I::VecPop
        | I::VecTruncate
        | I::VecBorrow { .. }
        | I::VecSlice { .. }
        | I::VecIntoIter
        | I::VecIntoIterNext
        | I::VecIntoIterLen
        | I::ScopedCallback
        | I::YieldNow
        | I::TaskScopeNew
        | I::TaskScopeWait
        | I::TaskScopeCancelWait
        | I::GoSpawn
        | I::TaskWait
        | I::TaskCancel
        | I::SelectRace
        | I::TryJoin
        | I::SerialExecNew
        | I::AsyncIsCancelled
        | I::TaskIsReady
        | I::AsyncBlocking
        | I::TaskGroupNew
        | I::TaskGroupCapacity
        | I::TaskGroupAvailable
        | I::TaskTryReserve
        | I::TaskReserveStart
        | I::AsyncSleepUntil
        | I::AsyncWaitI32
        | I::AsyncWakeI32
        | I::AsyncWaitI64
        | I::AsyncWakeI64
        | I::AsyncTaskScopeEpoch
        | I::AsyncWaitTaskScope
        | I::AsyncIoWait
        | I::AsyncIoClose => Ok(()),
    }
}

fn same_enum_sibling_variant(a: &Place, b: &Place) -> bool {
    if a.root != b.root || a.first_deref().is_some() || b.first_deref().is_some() {
        return false;
    }
    for (pa, pb) in a.projections.iter().zip(&b.projections) {
        if pa == pb {
            continue;
        }
        return match (pa, pb) {
            (Projection::Field(x), Projection::Field(y)) => {
                x.adt == y.adt && x.args == y.args && x.variant != y.variant
            }
            (Projection::ErrorArm(x), Projection::ErrorArm(y)) => x != y,
            _ => false,
        };
    }
    false
}
