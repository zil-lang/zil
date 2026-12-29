//! Unified Hoare loop induction, header step evaluation, and verified loop summaries.

use super::*;

pub(super) struct ActiveLoopFrame {
    pub(super) hdr: usize,
    pub(super) body_start: usize,
    pub(super) header_blocks: Vec<usize>,
    pub(super) cursor_loc: Option<Local>,
    pub(super) cursor_lb: Option<String>,
    pub(super) bound_loc: Option<Local>,
    pub(super) bound_mutated: bool,
    pub(super) bound_smt_at_head: Option<String>,
    pub(super) header_is_positive_lt: bool,
    pub(super) user_invariants: Vec<LoopInvariantCheck>,
    pub(super) local_framed: Vec<(Local, String)>,
    pub(super) idempotent_fields: Vec<(Local, FieldIdx, String, String)>,
    pub(super) proto_int_lbs: Vec<(usize, String, String)>,
    pub(super) proto_bool_framed: Vec<(usize, String, String)>,
    pub(super) proto_seq_targets: Vec<(usize, String, VecSlot, ModelTransform)>,
}

#[derive(Default)]
pub(super) struct LoopRunCollector {
    pub(super) any_user_inv_pres_failed: bool,
    pub(super) cursor_lb_failed: bool,
    pub(super) failed_local_framed: BTreeSet<Local>,
    pub(super) failed_idempotent_fields: BTreeSet<(Local, FieldIdx)>,
    pub(super) failed_proto_int_lbs: BTreeSet<(usize, String)>,
    pub(super) failed_proto_bool_framed: BTreeSet<(usize, String)>,
    pub(super) proved_auto_checks: Vec<ImmediateVcResult>,
    pub(super) exit_states: Vec<SymbolicState>,
}

impl LoopRunCollector {
    pub(super) fn any_auto_failed(&self) -> bool {
        self.cursor_lb_failed
            || !self.failed_local_framed.is_empty()
            || !self.failed_idempotent_fields.is_empty()
            || !self.failed_proto_int_lbs.is_empty()
            || !self.failed_proto_bool_framed.is_empty()
    }
}

pub(super) struct InnerSliceLoopSummary {
    pub(super) exit_bb: usize,
    pub(super) dst_vec_local: Local,
    pub(super) src_slot: VecSlot,
    pub(super) lo_smt: String,
    pub(super) hi_smt: String,
    pub(super) verified_transform: Option<ModelTransform>,
    pub(super) modified_locals: BTreeSet<Local>,
    pub(super) equiv_proofs: Vec<(SmtVc, VcResult, ProofOrigin, ProofGoalKey)>,
}

pub(super) struct VecCopySummary {
    pub(super) exit_bb: usize,
    pub(super) dst_slot: VecSlot,
    pub(super) src_slot: VecSlot,
    pub(super) const_fields_on_nonempty: Vec<(Local, FieldIdx, String)>,
    pub(super) havoc_fields: Vec<(Local, FieldIdx)>,
    pub(super) modified_locals: BTreeSet<Local>,
    pub(super) summary_vc: (SmtVc, VcResult, ProofOrigin, ProofGoalKey),
}

impl<'a> UnifiedExecutor<'a> {
    // ---- Unified Natural Loop Header & Write-Set Analysis -------------------

    /// Traces the straight-line header block chain starting at `hdr` up to the loop exit `Switch`,
    /// returning `(header_blocks, body_start, exit_bb, optional_cursor_loc, optional_bound_loc)`.
    #[allow(clippy::type_complexity)]
    pub(super) fn inspect_loop_header(
        &self,
        hdr: usize,
        loop_blocks: &BTreeSet<usize>,
    ) -> Option<(Vec<usize>, usize, usize, Option<Local>, Option<Local>)> {
        let mut header_blocks = Vec::new();
        let mut cur = hdr;
        let mut cursor_loc: Option<Local> = None;
        let mut bound_loc: Option<Local> = None;
        let mut copy_of: BTreeMap<Local, Local> = BTreeMap::new();

        for _ in 0..6 {
            let blk = self.func.body.blocks.get(cur)?;
            header_blocks.push(cur);
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    if let Some(dl) = dest.as_local()
                        && let Rvalue::Use(Operand::Copy(sp) | Operand::Move(sp)) = value
                        && let Some(sl) = sp.as_local()
                    {
                        let root = copy_of.get(&sl).copied().unwrap_or(sl);
                        copy_of.insert(dl, root);
                    }
                    if let Rvalue::Binary {
                        op: BinOp::Lt,
                        lhs: Operand::Copy(lp) | Operand::Move(lp),
                        rhs: Operand::Copy(rp) | Operand::Move(rp),
                    } = value
                        && let (Some(ll), Some(rl)) = (lp.as_local(), rp.as_local())
                    {
                        cursor_loc = Some(copy_of.get(&ll).copied().unwrap_or(ll));
                        bound_loc = Some(copy_of.get(&rl).copied().unwrap_or(rl));
                    }
                }
            }
            match &blk.terminator {
                Terminator::Goto { target }
                | Terminator::Assert { target, .. }
                | Terminator::Call { target, .. }
                    if loop_blocks.contains(&target.index()) && target.index() != hdr =>
                {
                    cur = target.index();
                }
                Terminator::Switch {
                    arms, otherwise, ..
                } => {
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    if loop_blocks.contains(&t_bb) && !loop_blocks.contains(&f_bb) {
                        return Some((header_blocks, t_bb, f_bb, cursor_loc, bound_loc));
                    }
                    if loop_blocks.contains(&f_bb) && !loop_blocks.contains(&t_bb) {
                        return Some((header_blocks, f_bb, t_bb, cursor_loc, bound_loc));
                    }
                    return None;
                }
                _ => return None,
            }
        }
        None
    }

    /// Evaluates the loop header block chain `header_blocks` on a given `SymbolicState`,
    /// returning the SMT Bool expression `B` for entering the loop body!
    /// When `check_effects` is true, also checks arithmetic `no_trap` obligations and
    /// `ensures_cancel` edges on instructions/calls executed inside the header.
    pub(super) fn eval_header_cond(
        &mut self,
        header_blocks: &[usize],
        body_start: usize,
        st: &mut SymbolicState,
        check_effects: bool,
    ) -> Option<String> {
        for &bi in header_blocks {
            let blk = self.func.body.blocks.get(bi)?;
            for (ii, inst) in blk.instructions.iter().enumerate() {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
                        if check_effects {
                            if let Some(guard) =
                                self.check_arith_no_trap_inst(bi, ii, dest, value, st)
                            {
                                st.facts.push(guard);
                            }
                        } else if let Some((_, guard)) =
                            st.env.rvalue_normal_guard(dest, value, self.func, self.ir)
                        {
                            st.facts.push(guard);
                        }
                        st.env.step_assign_with_ir(dest, value, Some(self.ir));
                        st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                        if matches!(value, Rvalue::Len(_))
                            && let Some(l) = dest.as_local()
                            && let Some(sym) = st.env.local_expr.get(&l)
                        {
                            st.facts.push(format!("(>= {sym} 0)"));
                        }
                    }
                    InstructionKind::Replace { place, value, old } => {
                        st.env.step_replace(place, value, *old);
                        st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                    }
                    InstructionKind::Swap { left, right } => {
                        st.env.step_swap(left, right);
                        st.facts.extend(std::mem::take(&mut st.env.pending_facts));
                    }
                    _ => {}
                }
                if inst.kind.effects().contains(Effect::Suspend) {
                    if check_effects {
                        self.check_stable_yield_pre(&format!("hdr_bb{bi}_i{ii}"), st);
                        self.check_cancel_edge(st, None);
                    }
                    self.apply_suspend_havoc(st);
                }
            }
            match &blk.terminator {
                Terminator::Call {
                    callee: Callee::Intrinsic(op),
                    args,
                    dest,
                    ..
                } if st.env.step_cell_intrinsic(*op, args, dest) => {}
                Terminator::Call {
                    callee: Callee::Intrinsic(IntrinsicOp::VecLen),
                    args,
                    dest,
                    ..
                } => {
                    if let Some(dl) = dest.as_local() {
                        let sym = st.env.fresh_sym_for_local(dl);
                        st.facts.push(format!("(>= {sym} 0)"));
                        if let Some(a0) = args.first()
                            && let Some(ss) = st.env.resolve_vec_slot(a0)
                        {
                            st.len_of_slot.insert(dl, ss);
                            if let Some(seq_s) = st.env.read_vec_slot(ss) {
                                st.seq_len_eqs.push((sym, seq_s));
                            }
                        }
                    } else {
                        self.havoc_call_dest(dest, st);
                    }
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    cancel,
                    ..
                } => {
                    let is_susp = blk.terminator.effects().contains(Effect::Suspend)
                        || self.is_suspend_call(callee);
                    if check_effects {
                        if is_susp {
                            self.check_stable_yield_pre(&format!("hdr_bb{bi}_call"), st);
                        }
                        if is_susp || cancel.is_some() {
                            self.check_cancel_edge(st, cancel.map(|c| c.index()));
                        }
                        self.check_call_no_trap(bi, callee, self.spec, st);
                    }
                    self.havoc_mutable_call_args(callee, args, st);
                    self.havoc_call_dest(dest, st);
                    if matches!(callee, Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled))
                        && let Some(dl) = dest.as_local()
                    {
                        st.cancel_check_locals.insert(dl);
                    }
                    if is_susp {
                        self.apply_suspend_havoc(st);
                    }
                }
                Terminator::Assert { cond, expected, .. } => {
                    if check_effects {
                        self.check_assert_no_trap(bi, cond, *expected, st);
                    }
                    let c = st.env.operand_smt(cond);
                    st.facts
                        .push(if *expected { c } else { format!("(not {c})") });
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_smt = st.env.operand_smt(discr);
                    let is_bool = st.env.is_bool_operand(discr);
                    let (t_bb, _) = switch_true_false_targets(arms, otherwise.index());
                    if is_bool {
                        return Some(if body_start == t_bb {
                            d_smt
                        } else {
                            format!("(not {d_smt})")
                        });
                    }
                    let entering_arm = arms.iter().find(|(_, b)| b.index() == body_start);
                    if let Some((v, _)) = entering_arm {
                        return Some(format!("(= {d_smt} {v})"));
                    }
                    return Some(d_smt);
                }
                Terminator::Goto { .. } => {}
                Terminator::Trap(kind) => {
                    if check_effects && *kind != zil_ir::body::TrapKind::Cancel {
                        self.check_trap_no_trap(bi, st);
                    }
                    return None;
                }
                Terminator::Return { .. } | Terminator::Unreachable => {
                    return None;
                }
            }
        }
        None
    }

    pub(super) fn compute_can_reach_hdr(
        &self,
        hdr: usize,
        loop_blocks: &BTreeSet<usize>,
    ) -> BTreeSet<usize> {
        let mut loop_preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut back_srcs: Vec<usize> = Vec::new();
        for &bi in loop_blocks {
            for (ek, tgt) in self.func.body.blocks[bi].terminator.edges() {
                if ek == EdgeKind::CallCancel {
                    continue;
                }
                let t = tgt.index();
                if t == hdr {
                    back_srcs.push(bi);
                } else if loop_blocks.contains(&t) {
                    loop_preds.entry(t).or_default().push(bi);
                }
            }
        }
        let mut can_reach: BTreeSet<usize> = BTreeSet::new();
        let mut rq = VecDeque::new();
        for src in back_srcs {
            if can_reach.insert(src) {
                rq.push_back(src);
            }
        }
        while let Some(b) = rq.pop_front() {
            if b == hdr {
                continue;
            }
            if let Some(ps) = loop_preds.get(&b) {
                for &p in ps {
                    if can_reach.insert(p) {
                        rq.push_back(p);
                    }
                }
            }
        }
        can_reach
    }

    /// Computes COMPLETE write-set `(written_locals, written_fields)` over `blocks`, resolving
    /// `ref_alias` so writes through `&mut` / `ScopePtr` / derefs / `VecPush` are NEVER missed!
    pub(super) fn compute_write_set(
        &self,
        blocks: &BTreeSet<usize>,
        base_env: &SymEnv,
    ) -> (BTreeSet<Local>, BTreeSet<(Local, FieldIdx)>) {
        let mut alias_env = base_env.clone();
        let max_alias_iters = self.func.body.locals.len().saturating_add(1);
        for _ in 0..max_alias_iters {
            let prev = alias_env.ref_alias.len() + alias_env.indexed_ref_alias.len();
            for &bi in blocks {
                for inst in &self.func.body.blocks[bi].instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && matches!(
                            value,
                            Rvalue::Ref { .. }
                                | Rvalue::SliceRef { .. }
                                | Rvalue::Use(Operand::Copy(_) | Operand::Move(_))
                        )
                    {
                        alias_env.step_assign(dest, value);
                    }
                }
            }
            if alias_env.ref_alias.len() + alias_env.indexed_ref_alias.len() == prev {
                break;
            }
        }
        let mut w_locals = BTreeSet::new();
        let mut w_fields = BTreeSet::new();
        let mut touched_regions: BTreeSet<zil_ir::body::Region> = BTreeSet::new();
        let mut has_raw_ptr = false;
        let mut has_suspend = false;
        let record_place =
            |place: &zil_ir::body::Place,
             w_locals: &mut BTreeSet<Local>,
             w_fields: &mut BTreeSet<(Local, FieldIdx)>,
             touched_regions: &mut BTreeSet<zil_ir::body::Region>| {
                if let Some(dl) = place.as_local() {
                    w_locals.insert(dl);
                    if alias_env.local_adt.contains_key(&dl)
                        && !alias_env.local_is_ref.contains(&dl)
                        && !alias_env.local_is_scope_ptr.contains(&dl)
                    {
                        for &(b, fi) in alias_env.field_expr.keys() {
                            if b == dl {
                                w_fields.insert((dl, fi));
                            }
                        }
                    }
                } else if let PlaceRoot::Local(base) = place.root {
                    if crate::verify::place_has_index(place) {
                        if let Some(fi) = crate::verify::first_field_proj_before_index(place) {
                            let root = alias_env
                                .indexed_ref_alias
                                .get(&base)
                                .or_else(|| alias_env.ref_alias.get(&base))
                                .map(|(b, _)| *b)
                                .unwrap_or(base);
                            w_fields.insert((root, fi));
                            if let Some(&reg) = alias_env.local_scope_region.get(&root) {
                                touched_regions.insert(reg);
                            }
                        } else {
                            let (root, opt_fi) = alias_env
                                .indexed_ref_alias
                                .get(&base)
                                .or_else(|| alias_env.ref_alias.get(&base))
                                .copied()
                                .unwrap_or((base, None));
                            match opt_fi {
                                Some(fi) => {
                                    w_fields.insert((root, fi));
                                }
                                None => {
                                    w_locals.insert(root);
                                }
                            }
                            if let Some(&reg) = alias_env.local_scope_region.get(&root) {
                                touched_regions.insert(reg);
                            }
                        }
                    } else if let Some(fi) = crate::verify::first_field_proj_before_index(place) {
                        let root = alias_env
                            .ref_alias
                            .get(&base)
                            .map(|(b, _)| *b)
                            .unwrap_or(base);
                        w_fields.insert((root, fi));
                        if let Some(&reg) = alias_env.local_scope_region.get(&root) {
                            touched_regions.insert(reg);
                        }
                    } else if place
                        .projections
                        .iter()
                        .any(|pr| matches!(pr, zil_ir::body::Projection::Deref))
                    {
                        let (root, opt_fi) = alias_env
                            .indexed_ref_alias
                            .get(&base)
                            .or_else(|| alias_env.ref_alias.get(&base))
                            .copied()
                            .unwrap_or((base, None));
                        match opt_fi {
                            Some(fi) => {
                                w_fields.insert((root, fi));
                            }
                            None => {
                                w_locals.insert(root);
                                if alias_env.local_adt.contains_key(&root) {
                                    for &(b, fi) in alias_env.field_expr.keys() {
                                        if b == root {
                                            w_fields.insert((root, fi));
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(&reg) = alias_env.local_scope_region.get(&root) {
                            touched_regions.insert(reg);
                        }
                    }
                }
            };

        for &bi in blocks {
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if inst.kind.effects().contains(Effect::Suspend) {
                    has_suspend = true;
                }
                match &inst.kind {
                    InstructionKind::Assign { dest, .. } => {
                        record_place(dest, &mut w_locals, &mut w_fields, &mut touched_regions);
                    }
                    InstructionKind::Replace { place, old, .. } => {
                        w_locals.insert(*old);
                        record_place(place, &mut w_locals, &mut w_fields, &mut touched_regions);
                    }
                    InstructionKind::Swap { left, right } => {
                        record_place(left, &mut w_locals, &mut w_fields, &mut touched_regions);
                        record_place(right, &mut w_locals, &mut w_fields, &mut touched_regions);
                    }
                    _ => {}
                }
            }
            if blk.terminator.effects().contains(Effect::Suspend) {
                has_suspend = true;
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = &blk.terminator
            {
                if self.is_suspend_call(callee) {
                    has_suspend = true;
                }
                record_place(dest, &mut w_locals, &mut w_fields, &mut touched_regions);
                if matches!(
                    callee,
                    Callee::Intrinsic(
                        IntrinsicOp::VecPush
                            | IntrinsicOp::VecTryPush
                            | IntrinsicOp::VecPop
                            | IntrinsicOp::VecTruncate
                    )
                ) && let Some(a0) = args.first()
                    && let Some(slot) = alias_env.resolve_vec_slot(a0)
                {
                    match slot {
                        (r, Some(fi)) => {
                            w_fields.insert((r, fi));
                        }
                        (r, None) => {
                            w_locals.insert(r);
                        }
                    }
                    continue;
                }
                if matches!(
                    callee,
                    Callee::Intrinsic(
                        IntrinsicOp::VecLen
                            | IntrinsicOp::VecBorrow {
                                mutability: zil_ir::body::Mutability::Shared
                            }
                            | IntrinsicOp::AsyncIsCancelled
                    )
                ) {
                    continue;
                }
                for (ai, a) in args.iter().enumerate() {
                    if !self.operand_is_mutable_arg(a) {
                        continue;
                    }
                    let (Operand::Copy(p) | Operand::Move(p)) = a else {
                        continue;
                    };
                    let PlaceRoot::Local(arg_loc) = p.root else {
                        continue;
                    };
                    let arg_ty = self.func.body.locals.get(arg_loc.index()).map(|l| l.ty);
                    if let Some(&(root, opt_fi)) = alias_env.indexed_ref_alias.get(&arg_loc) {
                        if let Some(ty) = arg_ty {
                            super::cfg_points::collect_scope_ptr_regions(
                                &self.ir.tys,
                                ty,
                                0,
                                &mut touched_regions,
                                &mut has_raw_ptr,
                            );
                        }
                        match opt_fi {
                            Some(fi) => {
                                w_fields.insert((root, fi));
                            }
                            None => {
                                w_locals.insert(root);
                            }
                        }
                        continue;
                    }
                    if let Some(&(root, Some(fi))) = alias_env.ref_alias.get(&arg_loc) {
                        if let Some(ty) = arg_ty {
                            super::cfg_points::collect_scope_ptr_regions(
                                &self.ir.tys,
                                ty,
                                0,
                                &mut touched_regions,
                                &mut has_raw_ptr,
                            );
                        }
                        w_fields.insert((root, fi));
                        continue;
                    }
                    let root = alias_env
                        .ref_alias
                        .get(&arg_loc)
                        .map(|(r, _)| *r)
                        .unwrap_or(arg_loc);
                    if alias_env.local_adt.contains_key(&root) {
                        if let Callee::Direct(fid) = callee
                            && let Some(written) = callee_param_written_fields(self.ir, *fid, ai, 0)
                        {
                            if !written.is_empty()
                                && let Some(ty) = arg_ty
                            {
                                super::cfg_points::collect_scope_ptr_regions(
                                    &self.ir.tys,
                                    ty,
                                    0,
                                    &mut touched_regions,
                                    &mut has_raw_ptr,
                                );
                            }
                            let adt_id = alias_env.local_adt[&root];
                            let fields = self
                                .ir
                                .tys
                                .adt(adt_id)
                                .variants
                                .first()
                                .map(|v| v.fields.as_slice())
                                .unwrap_or(&[]);
                            for fi in written {
                                if let Some(fdef) = fields.get(fi.0 as usize) {
                                    super::cfg_points::collect_scope_ptr_regions(
                                        &self.ir.tys,
                                        fdef.ty,
                                        0,
                                        &mut touched_regions,
                                        &mut has_raw_ptr,
                                    );
                                }
                                w_fields.insert((root, fi));
                            }
                        } else {
                            if let Some(ty) = arg_ty {
                                super::cfg_points::collect_scope_ptr_regions(
                                    &self.ir.tys,
                                    ty,
                                    0,
                                    &mut touched_regions,
                                    &mut has_raw_ptr,
                                );
                            }
                            for &(b, fi) in alias_env.field_expr.keys() {
                                if b == root {
                                    w_fields.insert((root, fi));
                                }
                            }
                        }
                    } else {
                        if let Some(ty) = arg_ty {
                            super::cfg_points::collect_scope_ptr_regions(
                                &self.ir.tys,
                                ty,
                                0,
                                &mut touched_regions,
                                &mut has_raw_ptr,
                            );
                        }
                        w_locals.insert(root);
                        if arg_loc != root && alias_env.local_is_scope_ptr.contains(&arg_loc) {
                            w_locals.insert(arg_loc);
                        }
                    }
                }
            }
        }
        if !touched_regions.is_empty() || has_raw_ptr {
            for &sl in &alias_env.local_is_scope_ptr {
                if alias_env.local_adt.contains_key(&sl) {
                    for &(b, fi) in alias_env.field_expr.keys() {
                        if b == sl {
                            w_fields.insert((sl, fi));
                        }
                    }
                } else {
                    w_locals.insert(sl);
                }
            }
        }
        if has_suspend {
            for pair in
                base_env.non_stable_domain_fields(self.func, self.ir, &self.work.explicit_stables)
            {
                w_fields.insert(pair);
            }
            for loc in
                base_env.non_stable_domain_locals(self.func, self.ir, &self.work.explicit_stables)
            {
                w_locals.insert(loc);
            }
        }
        (w_locals, w_fields)
    }

    pub(super) fn blocks_have_unmodeled_mutable_call(&self, blocks: &BTreeSet<usize>) -> bool {
        for &bi in blocks {
            if let Terminator::Call { callee, args, .. } = &self.func.body.blocks[bi].terminator {
                if matches!(
                    callee,
                    Callee::Intrinsic(
                        IntrinsicOp::VecPush
                            | IntrinsicOp::VecTryPush
                            | IntrinsicOp::VecPop
                            | IntrinsicOp::VecTruncate
                            | IntrinsicOp::VecLen
                            | IntrinsicOp::VecBorrow {
                                mutability: zil_ir::body::Mutability::Shared
                            }
                            | IntrinsicOp::AsyncIsCancelled
                    )
                ) {
                    continue;
                }
                if args.iter().any(|a| self.operand_is_mutable_arg(a)) {
                    return true;
                }
            }
        }
        false
    }

    fn block_is_pure_trap_sink(&self, mut bb: usize) -> bool {
        for _ in 0..4 {
            let Some(blk) = self.func.body.blocks.get(bb) else {
                return false;
            };
            match &blk.terminator {
                Terminator::Trap(_) | Terminator::Unreachable => return true,
                Terminator::Goto { target } => bb = target.index(),
                _ => return false,
            }
        }
        false
    }

    /// Soundly summarizes a pure Vec-copy loop (`while i < src.len() { dst.push(src[i]); i += 1 }`)
    /// by executing 1 iteration from a FULLY HAVOCED inductive head (so delayed/non-idempotent field
    /// mutations like `roll` or `flag = !flag` can NEVER sneak through!) and discharging Hoare
    /// preservation via an explicit strict Hoare step VC!
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_verify_vec_copy_loop(
        &mut self,
        hdr: usize,
        header_blocks: &[usize],
        body_start: usize,
        exit_bb: usize,
        c_loc: Local,
        bound_loc: Option<Local>,
        loop_blocks: &BTreeSet<usize>,
        body_blocks: &BTreeSet<usize>,
        st: &SymbolicState,
    ) -> Option<VecCopySummary> {
        // Must have entry `c_loc == 0`, NO nested loops, NO user `#invariant`, NO protocol `after` calls!
        if st.env.local_expr.get(&c_loc).map(String::as_str) != Some("0") {
            return None;
        }
        // Reject loops whose header suspends (would mutate unrelated ScopePtrs or trigger cancel).
        for &hbi in header_blocks {
            let hblk = self.func.body.blocks.get(hbi)?;
            if hblk
                .instructions
                .iter()
                .any(|i| i.kind.effects().contains(Effect::Suspend))
                || hblk.terminator.effects().contains(Effect::Suspend)
                || matches!(
                    &hblk.terminator,
                    Terminator::Call { callee, cancel, .. }
                        if cancel.is_some() || self.is_suspend_call(callee)
                )
            {
                return None;
            }
        }
        let (w_locals, w_fields) = self.compute_write_set(body_blocks, &st.env);
        if w_locals.is_empty() && w_fields.is_empty() {
            return None;
        }

        // Check header bound is `(seq.len <src_slot>)` via the EXACT `bound_loc` (never `.next()`!).
        let mut hdr_probe = st.clone();
        let mut b_cond = self.eval_header_cond(header_blocks, body_start, &mut hdr_probe, false)?;
        for (len_sym, seq_s) in &hdr_probe.seq_len_eqs {
            b_cond = replace_smt_token(&b_cond, len_sym, &format!("(seq.len {seq_s})"));
        }
        let src_slot = bound_loc
            .and_then(|bl| hdr_probe.len_of_slot.get(&bl).copied())
            .or_else(|| {
                (hdr_probe.len_of_slot.len() == 1)
                    .then(|| hdr_probe.len_of_slot.values().next().copied())
                    .flatten()
            })?;
        let src_seq_smt = st.env.read_vec_slot(src_slot)?;
        if b_cond != format!("(< 0 (seq.len {src_seq_smt}))") {
            return None;
        }

        // Build FULLY HAVOCED inductive head state `inv_st` over `W_body`!
        let mut inv_st = st.clone();
        let iter_k = inv_st.env.fresh_int_sym(format!("k_h{hdr}"));
        let mut havoced_syms: BTreeSet<String> = BTreeSet::new();
        havoced_syms.insert(iter_k.clone());
        for &ml in &w_locals {
            if ml == c_loc {
                inv_st.env.local_expr.insert(c_loc, iter_k.clone());
            } else {
                let s = inv_st.env.fresh_sym_for_local(ml);
                havoced_syms.insert(s);
                inv_st.len_of_slot.remove(&ml);
            }
        }
        for &(r, fi) in &w_fields {
            let s = inv_st.env.havoc_field(r, fi);
            havoced_syms.insert(s);
        }

        // Re-evaluate header condition ON THE HAVOCED `inv_st` (H0 -> H1)!
        // Rejects any loop that mutates the cached bound `n` (`let n = batch.len(); n -= 1`)
        // OR mutates `src_slot`!
        if inv_st.env.read_vec_slot(src_slot).as_deref() != Some(src_seq_smt.as_str()) {
            return None;
        }
        let mut inv_hdr_probe = inv_st.clone();
        let mut inv_b_cond =
            self.eval_header_cond(header_blocks, body_start, &mut inv_hdr_probe, false)?;
        for (len_sym, seq_s) in &inv_hdr_probe.seq_len_eqs {
            inv_b_cond = replace_smt_token(&inv_b_cond, len_sym, &format!("(seq.len {seq_s})"));
        }
        if inv_b_cond != format!("(< {iter_k} (seq.len {src_seq_smt}))") {
            return None;
        }

        // Symbolically walk ONE iteration from `body_start` (H1 = `inv_hdr_probe.env`) back to `hdr`,
        // preserving header-evaluated borrows/aliases/loads across all copy-borrow IR shapes!
        type PushLog = Vec<(VecSlot, String)>;
        let mut step_paths: Vec<(SymEnv, PushLog, String)> = Vec::new();
        let mut stack: Vec<(usize, SymEnv, PushLog, BTreeSet<usize>)> = vec![(
            body_start,
            inv_hdr_probe.env.clone(),
            Vec::new(),
            BTreeSet::new(),
        )];
        let mut steps = 0usize;
        while let Some((bi, mut env, mut pushes, mut visited)) = stack.pop() {
            steps += 1;
            if steps > 64 {
                return None;
            }
            if bi == hdr {
                let next_k = env
                    .local_expr
                    .get(&c_loc)
                    .cloned()
                    .unwrap_or_else(|| iter_k.clone());
                step_paths.push((env, pushes, next_k));
                continue;
            }
            if self.block_is_pure_trap_sink(bi) {
                continue;
            }
            if !loop_blocks.contains(&bi) || !visited.insert(bi) {
                return None;
            }
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    env.step_assign(dest, value);
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                    stack.push((target.index(), env, pushes, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_smt = env.operand_smt(discr);
                    let is_bool = env.is_bool_operand(discr);
                    if is_bool && (d_smt == "true" || d_smt == "false") {
                        let vt = d_smt == "true";
                        let chosen = arms
                            .iter()
                            .find(|(v, _)| (*v != 0) == vt)
                            .map(|(_, t)| t.index())
                            .unwrap_or_else(|| otherwise.index());
                        if !self.block_is_pure_trap_sink(chosen) {
                            stack.push((chosen, env, pushes, visited));
                        }
                    } else if is_bool {
                        let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                        if self.block_is_pure_trap_sink(f_bb) && loop_blocks.contains(&t_bb) {
                            stack.push((t_bb, env, pushes, visited));
                        } else if self.block_is_pure_trap_sink(t_bb) && loop_blocks.contains(&f_bb)
                        {
                            stack.push((f_bb, env, pushes, visited));
                        } else if loop_blocks.contains(&t_bb) && loop_blocks.contains(&f_bb) {
                            // Short-circuit bounds check (e.g. `i >= 0 && i < src.len()`):
                            // explore both in-loop arms; any false-const path terminates in trap.
                            stack.push((t_bb, env.clone(), pushes.clone(), visited.clone()));
                            stack.push((f_bb, env, pushes, visited));
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    match callee {
                        Callee::Intrinsic(IntrinsicOp::VecLen) => {
                            if let Some(dl) = dest.as_local() {
                                if let Some(a0) = args.first()
                                    && let Some(ss) = env.resolve_vec_slot(a0)
                                    && let Some(seq_s) = env.read_vec_slot(ss)
                                {
                                    env.local_expr.insert(dl, format!("(seq.len {seq_s})"));
                                } else {
                                    env.fresh_sym_for_local(dl);
                                }
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecBorrow { .. }) => {
                            if let (Some(a0), Some(a1), Some(dl)) =
                                (args.first(), args.get(1), dest.as_local())
                                && let Some(ss) = env.resolve_vec_slot(a0)
                                && let Some(seq_s) = env.read_vec_slot(ss)
                            {
                                let idx_s = env.operand_smt(a1);
                                env.local_expr
                                    .insert(dl, format!("(seq.nth {seq_s} {idx_s})"));
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                                && let Some(dst_slot) = env.resolve_vec_slot(a0)
                            {
                                let val_s = env.operand_smt(a1);
                                pushes.push((dst_slot, val_s));
                            }
                        }
                        _ => return None,
                    }
                    stack.push((target.index(), env, pushes, visited));
                }
                _ => return None,
            }
        }

        if step_paths.len() != 1 {
            return None;
        }
        let (post_env, pushes, next_k) = &step_paths[0];
        if next_k != &format!("(+ {iter_k} 1)") && next_k != &format!("(+ 1 {iter_k})") {
            return None;
        }
        if pushes.len() != 1 {
            return None;
        }
        let (dst_slot, pushed_val) = &pushes[0];
        if *dst_slot == src_slot {
            return None;
        }
        if *pushed_val != format!("(seq.nth {src_seq_smt} {iter_k})") {
            return None;
        }

        // Classify any OTHER written fields in `w_fields` (excluding `dst_slot`):
        // ONLY preserve `post_val` if 100% disjoint from `havoced_syms` (provably constant-disjoint);
        // otherwise HAVOC!
        let mut const_fields_on_nonempty = Vec::new();
        let mut havoc_fields = Vec::new();
        for &(r, fi) in &w_fields {
            if *dst_slot == (r, Some(fi)) {
                continue;
            }
            if let Some(pv) = post_env.field_expr.get(&(r, fi))
                && !havoced_syms.iter().any(|hs| smt_mentions_token(pv, hs))
            {
                const_fields_on_nonempty.push((r, fi, pv.clone()));
            } else {
                havoc_fields.push((r, fi));
            }
        }

        // Explicitly discharge the Hoare inductive step VC under `self.opts.strict` so
        // `VecCopySummary` is never an unverified or unlogged shortcut.
        let mut step_st = inv_st.clone();
        step_st
            .env
            .declared
            .entry(src_seq_smt.clone())
            .or_insert_with(|| "(Seq Int)".to_owned());
        let vc_src_len = step_st.env.fresh_int_sym("vc_src_len");
        let vc_pre_dst = step_st.env.fresh_seq_sym("vc_pre_dst");
        let vc_pref_k = step_st.env.fresh_seq_sym("vc_pref_k");
        let vc_dst_k = step_st.env.fresh_seq_sym("vc_dst_k");
        step_st.facts.push(format!("(<= 0 {iter_k})"));
        step_st.facts.push(format!("(< {iter_k} {vc_src_len})"));
        step_st
            .facts
            .push(format!("(= {vc_dst_k} (seq.++ {vc_pre_dst} {vc_pref_k}))"));
        let step_concl = format!(
            "(and (= {next_k} (+ {iter_k} 1)) (<= 0 {next_k}) (<= {next_k} {vc_src_len}) (= (seq.++ {vc_dst_k} (seq.unit {pushed_val})) (seq.++ {vc_pre_dst} (seq.++ {vc_pref_k} (seq.unit (seq.nth {src_seq_smt} {iter_k}))))))"
        );
        let summary_vc = self.make_vc(
            format!("vec_copy_summary::{}::hdr_{hdr}", self.func.name),
            &step_st,
            &[],
            step_concl,
            false,
        );
        let (summary_res, summary_origin, summary_goal_key) = self.check_vc_cached(
            &summary_vc,
            format!("hdr_{hdr}::vec_copy_summary"),
            "vec_copy_summary",
            summary_vc.name.clone(),
            inv_st.phase,
        );
        if !summary_res.is_proved(self.opts.strict) {
            return None;
        }

        Some(VecCopySummary {
            exit_bb,
            dst_slot: *dst_slot,
            src_slot,
            const_fields_on_nonempty,
            havoc_fields,
            modified_locals: w_locals,
            summary_vc: (summary_vc, summary_res, summary_origin, summary_goal_key),
        })
    }

    /// Soundly summarizes an inner data-building loop `while j < limit` (containing NO protocol
    /// `after` calls, NO nested loops, NO user `#invariant`) using REAL semantic predicate extraction
    /// (inlining pure predicate functions like `pick_row(rec, 1)` -> `(= __elem_seq_no 1)`!).
    pub(super) fn try_summarize_inner_slice_loop(
        &mut self,
        hdr: usize,
        st: &SymbolicState,
    ) -> Option<InnerSliceLoopSummary> {
        let loop_blocks = self.natural_loops.get(&hdr)?.clone();
        for &bi in &loop_blocks {
            if bi != hdr && self.natural_loops.contains_key(&bi) {
                return None;
            }
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if inst.kind.effects().contains(Effect::Suspend)
                    || matches!(
                        inst.kind,
                        InstructionKind::Replace { .. } | InstructionKind::Swap { .. }
                    )
                {
                    return None;
                }
            }
            if blk.terminator.effects().contains(Effect::Suspend) {
                return None;
            }
            if let Terminator::Call { callee, cancel, .. } = &blk.terminator {
                if cancel.is_some() || self.is_suspend_call(callee) {
                    return None;
                }
                for pi in 0..self.work.protocols.len() {
                    if !self
                        .matching_after_handlers(pi, callee, &st.env, ExecutionPhase::Body)
                        .is_empty()
                    {
                        return None;
                    }
                }
            }
        }
        let (header_blocks, body_start, exit_bb, idx_local_opt, _) =
            self.inspect_loop_header(hdr, &loop_blocks)?;
        let idx_loc = idx_local_opt?;

        let mut hdr_probe = st.clone();
        let cond_smt = self.eval_header_cond(&header_blocks, body_start, &mut hdr_probe, false)?;
        // Parse `(< idx_val hi_smt)` from `cond_smt`.
        let lo_smt = st.env.local_expr.get(&idx_loc)?.clone();
        let prefix = format!("(< {lo_smt} ");
        let hi_smt = cond_smt
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(')'))?
            .to_owned();

        let header_set: BTreeSet<usize> = header_blocks.iter().copied().collect();
        let body_blocks: BTreeSet<usize> = loop_blocks.difference(&header_set).copied().collect();
        let (mut modified_locals, w_body_fields) = self.compute_write_set(&body_blocks, &st.env);
        let (w_hdr_locals, w_hdr_fields) = self.compute_write_set(&header_set, &st.env);
        if !w_body_fields.is_empty() || !w_hdr_fields.is_empty() {
            return None;
        }
        modified_locals.extend(w_hdr_locals);

        let mut init_ist = st.clone();
        let iter_k_sym = init_ist.env.alloc_sym("Int", format!("inner_k_{hdr}"));
        init_ist.env.local_expr.insert(idx_loc, iter_k_sym.clone());

        #[derive(Clone)]
        struct PushObs {
            dst_local: Local,
            field_proj: Option<(VecSlot, String, Option<String>)>,
            guard_pred: Option<(String, BTreeMap<String, String>)>,
        }
        struct IterPath {
            pushes: Vec<PushObs>,
            counter_step: String,
        }

        // Track boolean locals holding element predicate expressions `(pred_smt, pred_decls)`.
        let mut iter_results: Vec<IterPath> = Vec::new();
        type StackItem = (
            usize,
            SymbolicState,
            BTreeMap<Local, (String, BTreeMap<String, String>)>,
            Vec<PushObs>,
            Option<(String, BTreeMap<String, String>)>,
            BTreeSet<usize>,
        );
        let mut stack: Vec<StackItem> = vec![(
            body_start,
            init_ist,
            BTreeMap::new(),
            Vec::new(),
            None,
            BTreeSet::new(),
        )];
        let mut steps = 0usize;

        while let Some((bi, mut ist, mut pred_locals, mut pushes, cur_guard, mut visited)) =
            stack.pop()
        {
            steps += 1;
            if steps > 64 {
                return None;
            }
            if bi == hdr {
                let cstep = ist
                    .env
                    .local_expr
                    .get(&idx_loc)
                    .cloned()
                    .unwrap_or_default();
                iter_results.push(IterPath {
                    pushes,
                    counter_step: cstep,
                });
                continue;
            }
            if !loop_blocks.contains(&bi) || !visited.insert(bi) {
                return None;
            }
            let blk = &self.func.body.blocks[bi];
            for inst in &blk.instructions {
                if let InstructionKind::Assign { dest, value } = &inst.kind {
                    if let Some(dl) = dest.as_local() {
                        if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                            && let Some(sl) = p.as_local()
                        {
                            if let Some(be) = ist.borrowed_elem.get(&sl).cloned() {
                                ist.borrowed_elem.insert(dl, be);
                            }
                            if let Some(fp) = pred_locals.get(&sl).cloned() {
                                pred_locals.insert(dl, fp);
                            }
                        }
                        if let Rvalue::Ref { place, .. } = value
                            && let PlaceRoot::Local(sl) = place.root
                            && let Some(be) = ist.borrowed_elem.get(&sl).cloned()
                        {
                            ist.borrowed_elem.insert(dl, be);
                        }
                        // Track inline comparisons over borrowed element fields (e.g. `rec.seq_no == 1`!).
                        if let Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) = value
                            && let PlaceRoot::Local(bl) = p.root
                            && let Some(fi) = first_field_proj(p)
                            && let Some(&(ss, _)) = ist.borrowed_elem.get(&bl)
                            && let Some(ety) = slot_elem_ty(self.func, self.ir, ss)
                            && let Some(fname) = field_name_for_adt_idx(self.ir, ety, fi)
                        {
                            let sym = format!("__elem_{}", sanitize_smt_ident(&fname));
                            ist.env
                                .declared
                                .entry(sym.clone())
                                .or_insert_with(|| "Int".to_owned());
                            ist.env.local_expr.insert(dl, sym);
                            continue;
                        }
                    }
                    ist.env.step_assign(dest, value);
                    // If `dest` is a Bool expression referencing `__elem_`, record it as an inline element predicate!
                    if let Some(dl) = dest.as_local()
                        && ist.env.local_is_bool.contains(&dl)
                        && let Some(expr_s) = ist.env.local_expr.get(&dl)
                        && expr_s.contains("__elem_")
                    {
                        let mut pdecls = BTreeMap::new();
                        for (k, v) in &ist.env.declared {
                            if k.starts_with("__elem_") && expr_s.contains(k.as_str()) {
                                pdecls.insert(k.clone(), v.clone());
                            }
                        }
                        pred_locals.insert(dl, (expr_s.clone(), pdecls));
                    }
                }
            }
            match &blk.terminator {
                Terminator::Goto { target } | Terminator::Assert { target, .. } => {
                    stack.push((target.index(), ist, pred_locals, pushes, cur_guard, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let guard_opt = match discr {
                        Operand::Copy(p) | Operand::Move(p) => {
                            p.as_local().and_then(|l| pred_locals.get(&l).cloned())
                        }
                        _ => None,
                    };
                    let (t_bb, f_bb) = switch_true_false_targets(arms, otherwise.index());
                    stack.push((
                        t_bb,
                        ist.clone(),
                        pred_locals.clone(),
                        pushes.clone(),
                        guard_opt.or_else(|| cur_guard.clone()),
                        visited.clone(),
                    ));
                    stack.push((f_bb, ist, pred_locals, pushes, cur_guard, visited));
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    match callee {
                        Callee::Intrinsic(IntrinsicOp::VecBorrow {
                            mutability: zil_ir::body::Mutability::Shared,
                        }) => {
                            if let (Some(a0), Some(a1), Some(dl)) =
                                (args.first(), args.get(1), dest.as_local())
                                && let Some(ss) = ist.env.resolve_vec_slot(a0)
                            {
                                let idx_smt = ist.env.operand_smt(a1);
                                ist.borrowed_elem.insert(dl, (ss, idx_smt));
                                if let Some(ety) = slot_elem_ty(self.func, self.ir, ss)
                                    && let Some(adt_id) = peel_adt_id(&self.ir.tys, ety)
                                    && let Some(v) = self.ir.tys.adt(adt_id).variants.first()
                                {
                                    for (fi, f) in v.fields.iter().enumerate() {
                                        let sym = format!("__elem_{}", sanitize_smt_ident(&f.name));
                                        let sort = if matches!(
                                            self.ir.tys.get(f.ty),
                                            Some(TyKind::Bool)
                                        ) {
                                            "Bool"
                                        } else {
                                            "Int"
                                        };
                                        ist.env
                                            .declared
                                            .entry(sym.clone())
                                            .or_insert_with(|| sort.to_owned());
                                        ist.env.field_expr.insert((dl, FieldIdx(fi as u32)), sym);
                                    }
                                }
                            } else {
                                return None;
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::VecPush) => {
                            if let (Some(a0), Some(a1)) = (args.first(), args.get(1))
                                && let Some((dst_loc, None)) = ist.env.resolve_vec_slot(a0)
                            {
                                let field_proj = match a1 {
                                    Operand::Copy(p) | Operand::Move(p) => {
                                        if let PlaceRoot::Local(bl) = p.root {
                                            if let Some((ss, ismt)) =
                                                ist.borrowed_elem.get(&bl).cloned()
                                            {
                                                let fname = first_field_proj(p).and_then(|fi| {
                                                    slot_elem_ty(self.func, self.ir, ss).and_then(
                                                        |ety| {
                                                            field_name_for_adt_idx(self.ir, ety, fi)
                                                        },
                                                    )
                                                });
                                                Some((ss, ismt, fname))
                                            } else if let Some(expr_s) = ist.env.local_expr.get(&bl)
                                                && let Some(fname) = expr_s.strip_prefix("__elem_")
                                            {
                                                ist.borrowed_elem.values().next().cloned().map(
                                                    |(ss, ismt)| (ss, ismt, Some(fname.to_owned())),
                                                )
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                    _ => None,
                                };
                                pushes.push(PushObs {
                                    dst_local: dst_loc,
                                    field_proj,
                                    guard_pred: cur_guard.clone(),
                                });
                            } else {
                                return None;
                            }
                        }
                        Callee::Direct(fid) => {
                            if args.iter().any(|a| self.operand_is_mutable_arg(a)) {
                                return None;
                            }
                            if let Some(cf) = self.ir.functions.get(fid.index())
                                && matches!(self.ir.tys.get(cf.sig.result), Some(TyKind::Bool))
                                && let Some(dl) = dest.as_local()
                                && let Some(Operand::Copy(p) | Operand::Move(p)) = args.first()
                                && let Some(al) = p.as_local()
                                && let Some((_ss, ismt)) = ist.borrowed_elem.get(&al).cloned()
                                && ismt == iter_k_sym
                            {
                                let extra_args: Vec<String> = args
                                    .iter()
                                    .skip(1)
                                    .map(|a| ist.env.operand_smt(a))
                                    .collect();
                                let mut pdecls = BTreeMap::new();
                                // Try pure Body-IR inlining first (`pick_row(rec, 1)` -> `(= __elem_seq_no 1)`)!
                                let pred_smt = inline_pure_fn_with_args_for_width(
                                    self.ir,
                                    cf,
                                    &extra_args,
                                    Some("__elem"),
                                    ist.pointer_width,
                                    &mut pdecls,
                                )
                                .unwrap_or_else(|| {
                                    let pred_short =
                                        cf.name.split(['.', ':']).next_back().unwrap_or(&cf.name);
                                    let mut parts = vec![
                                        format!("pred_{}", sanitize_smt_ident(pred_short)),
                                        "__elem".to_owned(),
                                    ];
                                    parts.extend(extra_args);
                                    format!("({})", parts.join(" "))
                                });
                                pred_locals.insert(dl, (pred_smt, pdecls));
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                    stack.push((target.index(), ist, pred_locals, pushes, cur_guard, visited));
                }
                _ => return None,
            }
        }

        if iter_results.is_empty() {
            return None;
        }
        let dst_vec_local = iter_results
            .iter()
            .flat_map(|r| r.pushes.iter())
            .map(|p| p.dst_local)
            .next()?;
        let step_ok = iter_results.iter().all(|r| {
            r.counter_step == format!("(+ {iter_k_sym} 1)")
                || r.counter_step == format!("(+ 1 {iter_k_sym})")
        });

        let mut verified = None;
        let mut src_slot_found = None;

        if iter_results.len() == 1 {
            let r = &iter_results[0];
            src_slot_found = r
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.work.model_bindings.first().map(|m| m.src_slot));
            if step_ok
                && r.pushes.len() == 1
                && let Some((_, ismt, fname)) = &r.pushes[0].field_proj
                && *ismt == iter_k_sym
            {
                let pred_smt = "true".to_owned();
                let op_tag = canonical_transform_tag(&pred_smt, fname.as_deref());
                verified = Some(ModelTransform {
                    pred_smt,
                    pred_decls: BTreeMap::new(),
                    map_field: fname.clone(),
                    op_tag,
                });
            }
        } else if iter_results.len() == 2 {
            let push_path = iter_results.iter().find(|r| !r.pushes.is_empty())?;
            let skip_path = iter_results.iter().find(|r| r.pushes.is_empty());
            src_slot_found = push_path
                .pushes
                .first()
                .and_then(|p| p.field_proj.as_ref().map(|(ss, _, _)| *ss))
                .or_else(|| self.work.model_bindings.first().map(|m| m.src_slot));
            if step_ok
                && skip_path.is_some()
                && push_path.pushes.len() == 1
                && let Some((_, ismt, fname)) = &push_path.pushes[0].field_proj
                && *ismt == iter_k_sym
                && let Some((pred_smt, pred_decls)) = &push_path.pushes[0].guard_pred
            {
                let op_tag = canonical_transform_tag(pred_smt, fname.as_deref());
                verified = Some(ModelTransform {
                    pred_smt: pred_smt.clone(),
                    pred_decls: pred_decls.clone(),
                    map_field: fname.clone(),
                    op_tag,
                });
            }
        }

        // Unify `verified`'s `op_tag` with any semantically SMT-equivalent `#spec` model binding
        // under `self.opts.strict` AND log every relied-upon SMT equivalence proof in `TrustLedger`!
        let mut equiv_proofs = Vec::new();
        if let Some(ref mut tr) = verified {
            for mb in &self.work.model_bindings {
                match transforms_semantically_equivalent(
                    &self.func.name,
                    tr,
                    &mb.transform,
                    self.owner_slice.dependency_slice_fp,
                    self.opts.pointer_width,
                    self.opts.solver,
                    self.opts.strict,
                    self.cache,
                    self.reuse_stats,
                ) {
                    ModelEquivOutcome::NotEquivalent => {}
                    ModelEquivOutcome::SyntacticEqual => {
                        tr.op_tag = mb.transform.op_tag.clone();
                        break;
                    }
                    ModelEquivOutcome::SmtChecked(quad) => {
                        equiv_proofs.push(*quad);
                        tr.op_tag = mb.transform.op_tag.clone();
                        break;
                    }
                }
            }
        }

        Some(InnerSliceLoopSummary {
            exit_bb,
            dst_vec_local,
            src_slot: src_slot_found?,
            lo_smt,
            hi_smt,
            verified_transform: verified,
            modified_locals,
            equiv_proofs,
        })
    }

    // ---- THE ONE Unified 4-Step Hoare Loop Inductor (R2/R4/R5) --------------

    pub(super) fn execute_unified_loop(
        &mut self,
        hdr: usize,
        st: Box<SymbolicState>,
        depth: usize,
        outer_loop: Option<&ActiveLoopFrame>,
        mut outer_collector: Option<&mut LoopRunCollector>,
    ) {
        let Some(loop_blocks) = self.natural_loops.get(&hdr).cloned() else {
            return;
        };
        let Some((header_blocks, body_start, exit_bb, cursor_loc, bound_loc)) =
            self.inspect_loop_header(hdr, &loop_blocks)
        else {
            self.truncated = true;
            return;
        };
        let user_invs = self.loop_invariants.get(&hdr).cloned().unwrap_or_default();
        let has_nested_loop = loop_blocks
            .iter()
            .any(|&bi| bi != hdr && self.natural_loops.contains_key(&bi));
        let has_inline_in_loop = loop_blocks
            .iter()
            .any(|&bi| self.point_checks.keys().any(|&(b, _)| b == bi));
        let has_after_in_loop = loop_blocks.iter().any(|&bi| {
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                (0..self.work.protocols.len()).any(|pi| {
                    !self
                        .matching_after_handlers(pi, callee, &st.env, ExecutionPhase::Body)
                        .is_empty()
                })
            } else {
                false
            }
        });
        let has_early_return_in_loop = loop_blocks.iter().any(|&bi| {
            matches!(
                self.func.body.blocks[bi].terminator,
                Terminator::Return { .. }
            )
        });

        let header_set: BTreeSet<usize> = header_blocks.iter().copied().collect();
        let can_reach_hdr = self.compute_can_reach_hdr(hdr, &loop_blocks);
        let cycle_body_blocks: BTreeSet<usize> =
            can_reach_hdr.difference(&header_set).copied().collect();
        let all_body_blocks: BTreeSet<usize> =
            loop_blocks.difference(&header_set).copied().collect();

        // Fast verified sub-case A: Pure inner slice-building loop inside an outer loop (no protocols/invariants/no_trap).
        if outer_loop.is_some()
            && !self.work.check_no_trap
            && !has_nested_loop
            && !has_after_in_loop
            && user_invs.is_empty()
            && !has_inline_in_loop
            && let Some(summary) = self.try_summarize_inner_slice_loop(hdr, &st)
        {
            for (vc, res, origin, goal_key) in summary.equiv_proofs {
                self.immediate_results.push(ImmediateVcResult {
                    obligation_key: vc.name.clone(),
                    clause_id: vc.name.clone(),
                    phase: "model-equiv",
                    vc,
                    res,
                    origin,
                    goal_key,
                    over_approximated: st.env.over_approximated,
                });
            }
            let mut next_st = st;
            for &ml in &summary.modified_locals {
                next_st.env.fresh_sym_for_local(ml);
            }
            if let Some(tr) = summary.verified_transform {
                let sk = slot_key_name(self.func, self.ir, summary.src_slot);
                let lo_k = sanitize_smt_ident(&summary.lo_smt);
                let hi_k = sanitize_smt_ident(&summary.hi_smt);
                let batch_sym = tr.slice_sym(&sk, &lo_k, &hi_k);
                next_st
                    .env
                    .declared
                    .entry(batch_sym.clone())
                    .or_insert_with(|| "(Seq Int)".to_owned());
                next_st
                    .env
                    .local_expr
                    .insert(summary.dst_vec_local, batch_sym);
                next_st.slice_vec_info.insert(
                    summary.dst_vec_local,
                    (summary.src_slot, summary.lo_smt, summary.hi_smt, tr),
                );
            } else {
                let fresh = next_st.env.fresh_seq_sym("mut_batch");
                next_st.env.local_expr.insert(summary.dst_vec_local, fresh);
                next_st.slice_vec_info.remove(&summary.dst_vec_local);
            }
            self.walk_cfg(
                summary.exit_bb,
                next_st,
                depth + 1,
                outer_loop,
                outer_collector,
            );
            return;
        }

        // Fast verified sub-case B: Pure Vec-copy loop (`while i < src.len() { dst.push(src.at(i)); i += 1 }`)
        // with NO protocols, NO user `#invariant`, NO nested loops, NO early returns, NO inline asserts,
        // and NO `no_trap` obligation (which requires per-instruction overflow/div-by-zero checks).
        if !self.work.check_no_trap
            && !has_nested_loop
            && !has_after_in_loop
            && !has_early_return_in_loop
            && user_invs.is_empty()
            && !has_inline_in_loop
            && let Some(c_loc) = cursor_loc
            && let Some(vcsum) = self.try_verify_vec_copy_loop(
                hdr,
                &header_blocks,
                body_start,
                exit_bb,
                c_loc,
                bound_loc,
                &loop_blocks,
                &cycle_body_blocks,
                &st,
            )
        {
            let (sum_vc, sum_res, sum_origin, sum_goal_key) = vcsum.summary_vc;
            self.immediate_results.push(ImmediateVcResult {
                obligation_key: sum_vc.name.clone(),
                clause_id: sum_vc.name.clone(),
                phase: "loop-auto-inv",
                vc: sum_vc,
                res: sum_res,
                origin: sum_origin,
                goal_key: sum_goal_key,
                over_approximated: st.env.over_approximated,
            });

            let pre_dst = st
                .env
                .read_vec_slot(vcsum.dst_slot)
                .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());
            let src_seq = st
                .env
                .read_vec_slot(vcsum.src_slot)
                .unwrap_or_else(|| "(as seq.empty (Seq Int))".to_owned());

            // Branch 0: empty source (`src.len() == 0`).
            {
                let mut st0 = st.clone();
                st0.facts.push(format!("(= (seq.len {src_seq}) 0)"));
                st0.facts
                    .push(format!("(= {src_seq} (as seq.empty (Seq Int)))"));
                self.walk_cfg(
                    vcsum.exit_bb,
                    st0,
                    depth + 1,
                    outer_loop,
                    outer_collector.as_deref_mut(),
                );
            }
            // Branch 1: non-empty source (`src.len() > 0`): `dst = pre_dst ++ src`, untouched framed!
            {
                let mut st1 = st;
                st1.facts.push(format!("(> (seq.len {src_seq}) 0)"));
                for &ml in &vcsum.modified_locals {
                    st1.env.fresh_sym_for_local(ml);
                }
                st1.env
                    .write_vec_slot(vcsum.dst_slot, format!("(seq.++ {pre_dst} {src_seq})"));
                for (r, fi, pv) in vcsum.const_fields_on_nonempty {
                    st1.env.field_expr.insert((r, fi), pv);
                }
                for (r, fi) in vcsum.havoc_fields {
                    st1.env.havoc_field(r, fi);
                }
                self.walk_cfg(vcsum.exit_bb, st1, depth + 1, outer_loop, outer_collector);
            }
            return;
        }

        // ====================================================================
        // General Unified 4-Step Hoare Loop Inductor
        // ZERO unverified auto-derived loop invariants: EVERY candidate auto-invariant
        // (`cursor_lb`, `local_framed`, `idempotent_fields`, `proto_int_lbs`,
        // `proto_bool_framed`, `proto_seq_targets`) is verified under `self.opts.strict`
        // on EVERY back-edge; any failing candidate is rolled back, retracted, and re-run!
        // ====================================================================

        // Step 1: Verify Init (`P => I`) for EVERY user `#invariant` at loop entry `st`!
        let mut user_invs_init_ok = Vec::with_capacity(user_invs.len());
        let mut init_check_st = st.clone();
        let empty_extra = BTreeMap::new();
        for inv in &user_invs {
            self.visited_inline_obs.insert(inv.obligation.clone());
            match self.eval_in_state(&inv.expr, &mut init_check_st, &empty_extra, None) {
                Ok(concl) => {
                    let vc = self.make_vc(
                        format!("{}::inv_init", inv.obligation),
                        &init_check_st,
                        &[],
                        concl,
                        false,
                    );
                    let (res, origin, goal_key) = self.check_vc_cached(
                        &vc,
                        format!("hdr_{hdr}::entry"),
                        "loop_inv_init",
                        vc.name.clone(),
                        init_check_st.phase,
                    );
                    let ok = res.is_proved(self.opts.strict);
                    user_invs_init_ok.push(ok);
                    self.immediate_results.push(ImmediateVcResult {
                        obligation_key: inv.obligation.clone(),
                        clause_id: inv.obligation.clone(),
                        phase: "loop-invariant",
                        vc,
                        res,
                        origin,
                        goal_key,
                        over_approximated: init_check_st.env.over_approximated,
                    });
                }
                Err(err) => {
                    user_invs_init_ok.push(false);
                    self.record_expr_err(inv.obligation.clone(), err);
                }
            }
        }

        // Evaluate entry header condition `B(st)` (checking header traps and cancel edges)!
        let mut entry_hdr_st = st.clone();
        let Some(entry_cond_smt) =
            self.eval_header_cond(&header_blocks, body_start, &mut entry_hdr_st, true)
        else {
            self.truncated = true;
            return;
        };

        // Step 2: Zero-iteration exit branch (`P ∧ ¬B(st) => exit_bb`).
        {
            let mut skip_st = entry_hdr_st.clone();
            skip_st.facts.push(format!("(not {entry_cond_smt})"));
            if let (Some(c_loc), Some(b_loc)) = (cursor_loc, bound_loc)
                && st.env.local_expr.get(&c_loc).map(String::as_str) == Some("0")
                && let Some(&src_slot) = skip_st.len_of_slot.get(&b_loc)
            {
                let sk = slot_key_name(self.func, self.ir, src_slot);
                for mb in &self.work.model_bindings {
                    if mb.src_slot == src_slot {
                        let total_sym = mb.transform.slice_sym(&sk, "0", "total");
                        skip_st
                            .env
                            .declared
                            .entry(total_sym.clone())
                            .or_insert_with(|| "(Seq Int)".to_owned());
                        skip_st
                            .facts
                            .push(format!("(= {total_sym} (as seq.empty (Seq Int)))"));
                    }
                }
            }
            self.walk_cfg(
                exit_bb,
                skip_st,
                depth + 1,
                outer_loop,
                outer_collector.as_deref_mut(),
            );
        }

        // Step 3: Compute COMPLETE loop write-sets (`W_cycle` for inductive head, `W_all` for fallback exit)
        // across ordinary locals, struct fields, header side-effects/suspends, AND protocol ghost variables!
        let (mut w_cycle_locals, mut w_cycle_fields) =
            self.compute_write_set(&cycle_body_blocks, &st.env);
        let (mut w_all_locals, mut w_all_fields) =
            self.compute_write_set(&all_body_blocks, &st.env);
        let (w_hdr_locals, w_hdr_fields) = self.compute_write_set(&header_set, &st.env);
        w_cycle_fields.extend(w_hdr_fields.iter().copied());
        w_all_fields.extend(w_hdr_fields.iter().copied());
        for loc in w_hdr_locals {
            if Some(loc) == bound_loc && entry_hdr_st.len_of_slot.contains_key(&loc) {
                continue;
            }
            w_cycle_locals.insert(loc);
            w_all_locals.insert(loc);
        }
        let hdr_has_unmodeled_mut_call = self.blocks_have_unmodeled_mutable_call(&header_set);
        let cycle_has_unmodeled_mut_call = hdr_has_unmodeled_mut_call
            || self.blocks_have_unmodeled_mutable_call(&cycle_body_blocks);
        let all_has_unmodeled_mut_call = cycle_has_unmodeled_mut_call
            || self.blocks_have_unmodeled_mutable_call(&all_body_blocks);

        let mut loop_alias_env = st.env.clone();
        for _ in 0..3 {
            for &bi in &loop_blocks {
                for inst in &self.func.body.blocks[bi].instructions {
                    if let InstructionKind::Assign { dest, value } = &inst.kind
                        && matches!(
                            value,
                            Rvalue::Ref { .. } | Rvalue::Use(Operand::Copy(_) | Operand::Move(_))
                        )
                    {
                        loop_alias_env.step_assign(dest, value);
                    }
                }
            }
        }
        let mut proto_ghost_written: Vec<BTreeSet<String>> =
            vec![BTreeSet::new(); self.work.protocols.len()];
        for &bi in &loop_blocks {
            if let Terminator::Call { callee, .. } = &self.func.body.blocks[bi].terminator {
                for (pi, gw) in proto_ghost_written.iter_mut().enumerate() {
                    for h in self.matching_after_handlers(
                        pi,
                        callee,
                        &loop_alias_env,
                        ExecutionPhase::Body,
                    ) {
                        collect_written_ghost_vars(&h.stmts, gw);
                    }
                }
            }
        }

        // Probe whether `loop_blocks` contains an inner slice-building loop for sequence protocols!
        type InnerSliceProbe = (
            VecSlot,
            ModelTransform,
            Vec<(SmtVc, VcResult, ProofOrigin, ProofGoalKey)>,
        );
        let inner_slice_probe: Option<InnerSliceProbe> = if let Some(c_loc) = cursor_loc {
            let sub_hdrs: Vec<usize> = loop_blocks
                .iter()
                .copied()
                .filter(|&bi| bi != hdr && self.natural_loops.contains_key(&bi))
                .collect();
            let mut found = None;
            for sub_hdr in sub_hdrs {
                let Some(inner_blocks) = self.natural_loops.get(&sub_hdr).cloned() else {
                    continue;
                };
                let mut probe_st = st.clone();
                probe_st.env.local_expr.insert(c_loc, "pos_inv".to_owned());
                let mut q = VecDeque::new();
                let mut seen = BTreeSet::new();
                q.push_back(body_start);
                seen.insert(body_start);
                while let Some(bi) = q.pop_front() {
                    if inner_blocks.contains(&bi) || !loop_blocks.contains(&bi) {
                        continue;
                    }
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind {
                            probe_st.env.step_assign(dest, value);
                        }
                    }
                    for (ek, tgt) in blk.terminator.edges() {
                        if ek != EdgeKind::CallCancel && seen.insert(tgt.index()) {
                            q.push_back(tgt.index());
                        }
                    }
                }
                if let Some(s) = self.try_summarize_inner_slice_loop(sub_hdr, &probe_st)
                    && let Some(tr) = s.verified_transform
                {
                    found = Some((s.src_slot, tr, s.equiv_proofs));
                    break;
                }
            }
            found
        } else {
            None
        };
        let inner_slice_info = inner_slice_probe
            .as_ref()
            .map(|(ss, tr, _)| (*ss, tr.clone()));
        let inner_slice_equiv_proofs = inner_slice_probe
            .map(|(_, _, proofs)| proofs)
            .unwrap_or_default();

        // Pre-compute candidate auto-invariants (ALL will be checked on EVERY back-edge and
        // retracted with full rollback if preservation fails!).
        let bound_mutated = bound_loc.is_some_and(|bl| {
            w_cycle_locals.contains(&bl)
                || entry_hdr_st
                    .len_of_slot
                    .get(&bl)
                    .is_some_and(|slot| match slot {
                        (r, Some(fi)) => w_cycle_fields.contains(&(*r, *fi)),
                        (r, None) => w_cycle_locals.contains(r),
                    })
        });
        let mut use_cursor_lb = cursor_loc.is_some();

        let mut cand_local_framed: BTreeMap<Local, String> = BTreeMap::new();
        for &ml in &w_cycle_locals {
            if Some(ml) == cursor_loc {
                continue;
            }
            if !(st.env.local_is_int.contains(&ml) || st.env.local_is_bool.contains(&ml)) {
                continue;
            }
            if let Some(ev) = st.env.local_expr.get(&ml).cloned() {
                let is_named_source_local = self
                    .func
                    .body
                    .locals
                    .get(ml.index())
                    .and_then(|d| d.name.as_ref())
                    .is_some();
                let mut all_match = true;
                for &bi in &cycle_body_blocks {
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind
                            && dest.as_local() == Some(ml)
                        {
                            let matches_ev = match value {
                                Rvalue::Use(op @ Operand::Const(_)) => st.env.operand_smt(op) == ev,
                                Rvalue::Use(op @ (Operand::Copy(p) | Operand::Move(p))) => {
                                    p.as_local().is_some_and(|sl| {
                                        Some(sl) != cursor_loc
                                            && !w_cycle_locals.contains(&sl)
                                            && st.env.operand_smt(op) == ev
                                    })
                                }
                                _ => false,
                            };
                            if !matches_ev {
                                all_match = false;
                                break;
                            }
                        }
                    }
                    if let Terminator::Call { dest, .. } = &blk.terminator
                        && dest.as_local() == Some(ml)
                    {
                        all_match = false;
                    }
                    if !all_match {
                        break;
                    }
                }
                if all_match || is_named_source_local {
                    cand_local_framed.insert(ml, ev);
                }
            }
        }

        let mut cand_idempotent_fields: BTreeMap<(Local, FieldIdx), (String, String)> =
            BTreeMap::new();
        if let Some(c_loc) = cursor_loc {
            let c_entry = st
                .env
                .local_expr
                .get(&c_loc)
                .cloned()
                .unwrap_or_else(|| "0".to_owned());
            for &(root, fi) in &w_cycle_fields {
                let mut const_val: Option<String> = None;
                let mut all_same_const = true;
                for &bi in &cycle_body_blocks {
                    let blk = &self.func.body.blocks[bi];
                    for inst in &blk.instructions {
                        if let InstructionKind::Assign { dest, value } = &inst.kind
                            && let PlaceRoot::Local(b) = dest.root
                            && first_field_proj(dest) == Some(fi)
                        {
                            let r = loop_alias_env
                                .ref_alias
                                .get(&b)
                                .map(|(orig, _)| *orig)
                                .unwrap_or(b);
                            if r == root {
                                let rhs_val = match value {
                                    Rvalue::Use(op @ Operand::Const(_)) => {
                                        Some(st.env.operand_smt(op))
                                    }
                                    Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => p
                                        .as_local()
                                        .filter(|&sl| Some(sl) != cursor_loc)
                                        .and_then(|sl| st.env.local_expr.get(&sl).cloned()),
                                    _ => None,
                                };
                                if let Some(v) = rhs_val {
                                    match &const_val {
                                        None => const_val = Some(v),
                                        Some(prev) if prev == &v => {}
                                        Some(_) => all_same_const = false,
                                    }
                                } else {
                                    all_same_const = false;
                                }
                            }
                        }
                    }
                }
                if all_same_const && let Some(cv) = const_val {
                    cand_idempotent_fields.insert((root, fi), (cv, c_entry.clone()));
                }
            }
        }

        let mut cand_proto_int_lbs: BTreeSet<(usize, String)> = BTreeSet::new();
        let mut cand_proto_bool_framed: BTreeSet<(usize, String)> = BTreeSet::new();
        for pi in 0..self.work.protocols.len() {
            let gw = &proto_ghost_written[pi];
            let pb = &self.work.protocols[pi];
            for (gn, gs, _) in &pb.machine.ghost_vars {
                if !gw.contains(gn) {
                    continue;
                }
                match gs.as_str() {
                    "Int" => {
                        cand_proto_int_lbs.insert((pi, gn.clone()));
                    }
                    "Bool" => {
                        cand_proto_bool_framed.insert((pi, gn.clone()));
                    }
                    _ => {}
                }
            }
        }

        // Step 4: Verified auto-invariant refinement loop with clean rollback on ANY candidate failure!
        let mut final_collector: Option<LoopRunCollector> = None;
        let mut used_proto_seq_targets = false;

        for _attempt in 0..16 {
            let snap_emitted_len = self.emitted_vcs.len();
            let snap_immediate_len = self.immediate_results.len();
            let snap_visited_inline = self.visited_inline_obs.clone();
            let snap_checked_traps = self.checked_trap_sites.clone();
            let snap_failed_traps = self.failed_trap_sites.clone();
            let snap_unsupported = self.unsupported_obs.clone();
            let snap_failed_expr = self.failed_expr_obs.clone();
            let snap_truncated = self.truncated;

            // Construct inductive loop-head state `inv_st` with ONLY currently-active candidates!
            let mut inv_st = st.clone();
            for (k, v) in &entry_hdr_st.env.declared {
                inv_st
                    .env
                    .declared
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
            for pair in &entry_hdr_st.seq_len_eqs {
                if !inv_st.seq_len_eqs.contains(pair) {
                    inv_st.seq_len_eqs.push(pair.clone());
                }
            }
            for f in entry_hdr_st.facts.iter().skip(st.facts.len()) {
                inv_st.facts.push(f.clone());
            }
            inv_st.facts.push(entry_cond_smt.clone());

            let mut pos_sym_opt = None;
            let mut cursor_lb_opt = None;
            if let Some(c_loc) = cursor_loc {
                let c_entry = st
                    .env
                    .local_expr
                    .get(&c_loc)
                    .cloned()
                    .unwrap_or_else(|| "0".to_owned());
                let pos_sym = inv_st.env.fresh_int_sym(format!("pos_hdr{hdr}"));
                inv_st.env.local_expr.insert(c_loc, pos_sym.clone());
                if use_cursor_lb {
                    inv_st.facts.push(format!("(<= {c_entry} {pos_sym})"));
                    cursor_lb_opt = Some(c_entry);
                }
                pos_sym_opt = Some(pos_sym);
            }

            let mut havoced_cycle_state = false;
            let mut inv_local_framed: Vec<(Local, String)> = Vec::new();
            for &ml in &w_cycle_locals {
                if Some(ml) == cursor_loc {
                    continue;
                }
                if let Some(ev) = cand_local_framed.get(&ml).cloned() {
                    inv_st.env.local_expr.insert(ml, ev.clone());
                    inv_local_framed.push((ml, ev));
                } else {
                    inv_st.env.fresh_sym_for_local(ml);
                    havoced_cycle_state = true;
                    inv_st.len_of_slot.remove(&ml);
                    inv_st.borrowed_elem.remove(&ml);
                    inv_st.cancel_check_locals.remove(&ml);
                    inv_st.guard_check_locals.remove(&ml);
                    inv_st.neg_of_local.remove(&ml);
                    inv_st.cb_result_locals.remove(&ml);
                    inv_st.slice_vec_info.remove(&ml);
                }
            }

            let mut idempotent_fields: Vec<(Local, FieldIdx, String, String)> = Vec::new();
            for &(root, fi) in &w_cycle_fields {
                let fsym = inv_st.env.havoc_field(root, fi);
                havoced_cycle_state = true;
                if use_cursor_lb
                    && let Some(pos_s) = &pos_sym_opt
                    && let Some((cv, c_entry)) = cand_idempotent_fields.get(&(root, fi)).cloned()
                {
                    inv_st
                        .facts
                        .push(format!("(=> (> {pos_s} {c_entry}) (= {fsym} {cv}))"));
                    idempotent_fields.push((root, fi, cv, c_entry));
                }
            }
            if cycle_has_unmodeled_mut_call && havoced_cycle_state {
                inv_st.env.over_approximated = true;
            }

            // Evaluate the header condition ON THE HAVOCED `inv_st`!
            let Some(head_cond_smt) =
                self.eval_header_cond(&header_blocks, body_start, &mut inv_st, false)
            else {
                self.truncated = true;
                return;
            };
            let header_is_positive_lt = head_cond_smt.starts_with("(< ");
            inv_st.facts.push(head_cond_smt);
            let bound_smt_at_head =
                bound_loc.and_then(|bl| inv_st.env.local_expr.get(&bl).cloned());

            let mut proto_int_lbs = Vec::new();
            let mut proto_bool_framed = Vec::new();
            let mut proto_seq_targets = Vec::new();
            for pi in 0..self.work.protocols.len() {
                let gw = &proto_ghost_written[pi];
                let pb = &self.work.protocols[pi];
                for (gn, gs, _) in &pb.machine.ghost_vars {
                    if !gw.contains(gn) {
                        continue;
                    }
                    let entry_val = st.proto_ghosts[pi]
                        .get(gn)
                        .cloned()
                        .unwrap_or_else(|| gn.clone());
                    match gs.as_str() {
                        "Int" => {
                            let g_inv = inv_st
                                .env
                                .alloc_sym("Int", format!("inv_p{pi}_{gn}_hdr{hdr}"));
                            inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv.clone());
                            if cand_proto_int_lbs.contains(&(pi, gn.clone())) {
                                inv_st.facts.push(format!("(>= {g_inv} {entry_val})"));
                                proto_int_lbs.push((pi, gn.clone(), entry_val));
                            }
                        }
                        "Bool" => {
                            if cand_proto_bool_framed.contains(&(pi, gn.clone())) {
                                inv_st.proto_ghosts[pi].insert(gn.clone(), entry_val.clone());
                                proto_bool_framed.push((pi, gn.clone(), entry_val));
                            } else {
                                let g_inv = inv_st
                                    .env
                                    .alloc_sym("Bool", format!("inv_p{pi}_{gn}_hdr{hdr}"));
                                inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv);
                            }
                        }
                        "(Seq Int)" => {
                            if use_cursor_lb
                                && let (Some((src_slot, tr)), Some(c_loc), Some(pos_sym)) =
                                    (&inner_slice_info, cursor_loc, &pos_sym_opt)
                                && st.env.local_expr.get(&c_loc).map(String::as_str) == Some("0")
                                && entry_val == "(as seq.empty (Seq Int))"
                            {
                                let sk = slot_key_name(self.func, self.ir, *src_slot);
                                let pos_k = sanitize_smt_ident(pos_sym);
                                let prefix_sym = tr.slice_sym(&sk, "0", &pos_k);
                                let tail_sym = tr.slice_sym(&sk, &pos_k, "total");
                                let total_sym = tr.slice_sym(&sk, "0", "total");
                                for s in [&prefix_sym, &tail_sym, &total_sym] {
                                    inv_st
                                        .env
                                        .declared
                                        .entry(s.clone())
                                        .or_insert_with(|| "(Seq Int)".to_owned());
                                }
                                inv_st.facts.push(format!(
                                    "(= {total_sym} (seq.++ {prefix_sym} {tail_sym}))"
                                ));
                                inv_st.proto_ghosts[pi].insert(gn.clone(), prefix_sym);
                                proto_seq_targets.push((pi, gn.clone(), *src_slot, tr.clone()));
                            } else {
                                let g_inv = inv_st
                                    .env
                                    .alloc_sym("(Seq Int)", format!("inv_p{pi}_{gn}_hdr{hdr}"));
                                inv_st.proto_ghosts[pi].insert(gn.clone(), g_inv);
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Assume ONLY user `#invariant`s whose Init actually PASSED!
            for (inv, &init_ok) in user_invs.iter().zip(user_invs_init_ok.iter()) {
                if init_ok
                    && let Ok(inv_smt) =
                        self.eval_in_state(&inv.expr, &mut inv_st, &empty_extra, None)
                {
                    inv_st.facts.push(inv_smt);
                }
            }

            let loop_frame = ActiveLoopFrame {
                hdr,
                body_start,
                header_blocks: header_blocks.clone(),
                cursor_loc,
                cursor_lb: cursor_lb_opt,
                bound_loc,
                bound_mutated,
                bound_smt_at_head,
                header_is_positive_lt,
                user_invariants: user_invs.clone(),
                local_framed: inv_local_framed,
                idempotent_fields,
                proto_int_lbs,
                proto_bool_framed,
                proto_seq_targets,
            };
            let mut collector = LoopRunCollector::default();

            self.walk_cfg(
                body_start,
                inv_st,
                depth + 1,
                Some(&loop_frame),
                Some(&mut collector),
            );

            if collector.any_auto_failed() {
                // ROLLBACK all VCs & executor state emitted under unverified candidate assumptions!
                self.emitted_vcs.truncate(snap_emitted_len);
                self.immediate_results.truncate(snap_immediate_len);
                self.visited_inline_obs = snap_visited_inline;
                self.checked_trap_sites = snap_checked_traps;
                self.failed_trap_sites = snap_failed_traps;
                self.unsupported_obs = snap_unsupported;
                self.failed_expr_obs = snap_failed_expr;
                self.truncated = snap_truncated;

                if collector.cursor_lb_failed {
                    use_cursor_lb = false;
                }
                for ml in collector.failed_local_framed {
                    cand_local_framed.remove(&ml);
                }
                for rf in collector.failed_idempotent_fields {
                    cand_idempotent_fields.remove(&rf);
                }
                for pg in collector.failed_proto_int_lbs {
                    cand_proto_int_lbs.remove(&pg);
                }
                for pg in collector.failed_proto_bool_framed {
                    cand_proto_bool_framed.remove(&pg);
                }
                continue;
            }

            used_proto_seq_targets = !loop_frame.proto_seq_targets.is_empty();
            final_collector = Some(collector);
            break;
        }

        let Some(mut collector) = final_collector else {
            self.truncated = true;
            return;
        };

        // Commit EVERY verified auto-invariant preservation VC & inner-slice model-equiv VC
        // to `immediate_results` -> `TrustLedger`!
        self.immediate_results
            .append(&mut collector.proved_auto_checks);
        if used_proto_seq_targets {
            for (vc, res, origin, goal_key) in inner_slice_equiv_proofs {
                self.immediate_results.push(ImmediateVcResult {
                    obligation_key: vc.name.clone(),
                    clause_id: vc.name.clone(),
                    phase: "model-equiv",
                    vc,
                    res,
                    origin,
                    goal_key,
                    over_approximated: st.env.over_approximated,
                });
            }
        }

        // Step 5: Soundly flow to `exit_bb`!
        // CRITICAL SOUNDNESS (R5): if ANY user `#invariant` failed Init or Preservation,
        // NEVER assume it at `exit_bb` — flow a cleanly HAVOCED state over `W_all` instead!
        let all_user_invs_valid =
            user_invs_init_ok.iter().all(|&ok| ok) && !collector.any_user_inv_pres_failed;

        if all_user_invs_valid && !collector.exit_states.is_empty() {
            for exit_st in collector.exit_states {
                self.walk_cfg(
                    exit_bb,
                    Box::new(exit_st),
                    depth + 1,
                    outer_loop,
                    outer_collector.as_deref_mut(),
                );
            }
        } else if !all_user_invs_valid {
            let mut havoc_exit = st;
            for &ml in &w_all_locals {
                havoc_exit.env.fresh_sym_for_local(ml);
            }
            for &(r, fi) in &w_all_fields {
                havoc_exit.env.havoc_field(r, fi);
            }
            if all_has_unmodeled_mut_call && (!w_all_locals.is_empty() || !w_all_fields.is_empty())
            {
                havoc_exit.env.over_approximated = true;
            }
            if let Some(exit_cond) =
                self.eval_header_cond(&header_blocks, body_start, &mut havoc_exit, false)
            {
                havoc_exit.facts.push(format!("(not {exit_cond})"));
            }
            self.walk_cfg(exit_bb, havoc_exit, depth + 1, outer_loop, outer_collector);
        }
    }
}
