//! Protocol observers, cleanup/cancel/defer phase tracking, and return/inline obligations.

use super::*;

impl<'a> UnifiedExecutor<'a> {
    pub(super) fn phase_for_span(
        &self,
        bi: usize,
        span: Span,
        callee: Option<&Callee>,
    ) -> ExecutionPhase {
        if self.cancel_unwind_blocks.contains(&bi) {
            return ExecutionPhase::CancelCleanup;
        }
        if self.has_real_spans && span_nonempty(span) {
            if self
                .work
                .defer_info
                .defer_spans
                .iter()
                .any(|&ds| span_contains(ds, span))
            {
                return ExecutionPhase::NormalCleanup;
            }
            return ExecutionPhase::Body;
        }
        // Synthetic zero-span IR fallback: if a callee appears ONLY inside `defer` blocks in AST,
        // classify calls to it as `NormalCleanup`.
        if !self.has_real_spans
            && let Some(c) = callee
            && self
                .work
                .defer_info
                .defer_only_callees
                .iter()
                .any(|name| callee_matches_name(self.func, self.ir, c, name))
        {
            return ExecutionPhase::NormalCleanup;
        }
        ExecutionPhase::Body
    }

    pub(super) fn resolve_callee_name(&self, callee: &Callee, env: &SymEnv) -> Option<String> {
        match callee {
            Callee::Direct(fid) => self.ir.functions.get(fid.index()).map(|f| {
                f.name
                    .split(['.', ':'])
                    .next_back()
                    .unwrap_or(&f.name)
                    .to_owned()
            }),
            Callee::DynSlot { object, .. } | Callee::Indirect(object) => {
                if let Operand::Copy(p) | Operand::Move(p) = object
                    && let Some(loc) = p.as_local()
                {
                    let root = env.ref_alias.get(&loc).map(|(b, _)| *b).unwrap_or(loc);
                    return self.param_names.get(&root).cloned();
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn matching_after_handlers(
        &self,
        proto_idx: usize,
        callee: &Callee,
        env: &SymEnv,
        phase: ExecutionPhase,
    ) -> Vec<AfterClause> {
        let Some(cname) = self.resolve_callee_name(callee, env) else {
            return Vec::new();
        };
        let pb = &self.work.protocols[proto_idx];
        pb.machine
            .after_handlers
            .iter()
            .filter(|h| h.callee == cname && phase.matches_after(h.phase))
            .cloned()
            .collect()
    }

    pub(super) fn is_suspend_call(&self, callee: &Callee) -> bool {
        match callee {
            Callee::Intrinsic(
                IntrinsicOp::YieldNow
                | IntrinsicOp::TaskScopeWait
                | IntrinsicOp::TaskScopeCancelWait
                | IntrinsicOp::TaskWait
                | IntrinsicOp::TaskCancel
                | IntrinsicOp::SelectRace
                | IntrinsicOp::TryJoin
                | IntrinsicOp::AsyncBlocking
                | IntrinsicOp::AsyncSleepUntil
                | IntrinsicOp::AsyncWaitI32
                | IntrinsicOp::AsyncWaitI64
                | IntrinsicOp::AsyncWaitTaskScope
                | IntrinsicOp::AsyncIoWait,
            ) => true,
            Callee::Direct(fid) => self.may_suspend_fns.contains(&fid.index()),
            _ => false,
        }
    }

    /// Returns `true` when call operand `op` has an exclusive-reference (`&mut` / `T~`) or
    /// domain-pointer (`T@s`) type, checked on the operand's own local declaration (NOT on the
    /// resolved `ref_alias` root, which may be a by-value local struct or scalar).
    pub(super) fn operand_is_mutable_arg(&self, op: &Operand) -> bool {
        let (Operand::Copy(p) | Operand::Move(p)) = op else {
            return false;
        };
        let PlaceRoot::Local(base) = p.root else {
            return false;
        };
        let Some(ty_id) = self.func.body.locals.get(base.index()).map(|l| l.ty) else {
            return false;
        };
        matches!(
            self.ir.tys.get(ty_id),
            Some(
                TyKind::Ref {
                    mutability: zil_ir::body::Mutability::Exclusive,
                    ..
                } | TyKind::ScopePtr { .. }
                    | TyKind::RawPtr { .. }
            )
        ) || super::cfg_points::ty_contains_interior_ptr(&self.ir.tys, ty_id, 0)
    }

    pub(super) fn invalidate_slot_caches(st: &mut SymbolicState, slot: (Local, Option<FieldIdx>)) {
        st.len_of_slot.retain(|_, s| *s != slot);
        st.slice_vec_info.retain(|_, (s, _, _, _)| *s != slot);
        st.borrowed_elem.retain(|_, (s, _)| *s != slot);
    }

    /// Havocs every `&mut`, `ScopePtr`, `RawPtr`, and interior-pointer argument passed to a
    /// non-inlined call across field-ref aliases, struct locals, `ScopePtr` structs, non-ADT
    /// locals, and any same-region aliased `ScopePtr` locals.
    pub(super) fn havoc_mutable_call_args(
        &self,
        callee: &Callee,
        args: &[Operand],
        st: &mut SymbolicState,
    ) {
        let mut touched_regions: BTreeSet<zil_ir::body::Region> = BTreeSet::new();
        let mut has_raw_ptr = false;
        let mut havoced_any = false;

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
            if let Some(&(root, opt_fi)) = st.env.indexed_ref_alias.get(&arg_loc) {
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
                        st.env.havoc_field(root, fi);
                        Self::invalidate_slot_caches(st, (root, Some(fi)));
                    }
                    None => {
                        st.env.fresh_sym_for_local(root);
                        Self::invalidate_slot_caches(st, (root, None));
                    }
                }
                havoced_any = true;
                continue;
            }
            if let Some(&(root, Some(fi))) = st.env.ref_alias.get(&arg_loc) {
                if let Some(ty) = arg_ty {
                    super::cfg_points::collect_scope_ptr_regions(
                        &self.ir.tys,
                        ty,
                        0,
                        &mut touched_regions,
                        &mut has_raw_ptr,
                    );
                }
                st.env.havoc_field(root, fi);
                Self::invalidate_slot_caches(st, (root, Some(fi)));
                havoced_any = true;
                continue;
            }
            let root = st
                .env
                .ref_alias
                .get(&arg_loc)
                .map(|(r, _)| *r)
                .unwrap_or(arg_loc);
            if st.env.local_adt.contains_key(&root) {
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
                    let adt_id = st.env.local_adt[&root];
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
                        st.env.havoc_field(root, fi);
                        Self::invalidate_slot_caches(st, (root, Some(fi)));
                        havoced_any = true;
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
                    let keys: Vec<FieldIdx> = st
                        .env
                        .field_expr
                        .keys()
                        .filter_map(|(b, fi)| (*b == root).then_some(*fi))
                        .collect();
                    for fi in keys {
                        st.env.havoc_field(root, fi);
                        Self::invalidate_slot_caches(st, (root, Some(fi)));
                        havoced_any = true;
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
                st.env.fresh_sym_for_local(root);
                Self::invalidate_slot_caches(st, (root, None));
                if arg_loc != root && st.env.local_is_scope_ptr.contains(&arg_loc) {
                    st.env.fresh_sym_for_local(arg_loc);
                    Self::invalidate_slot_caches(st, (arg_loc, None));
                }
                havoced_any = true;
            }
        }

        // Any other `ScopePtr` local (even with a DIFFERENT scope region parameter `@a` vs `@b`,
        // since callers may instantiate both to the same scope/object!) may be aliased and mutated.
        if !touched_regions.is_empty() || has_raw_ptr {
            let scope_locals: Vec<Local> = st.env.local_is_scope_ptr.iter().copied().collect();
            for sl in scope_locals {
                if st.env.local_adt.contains_key(&sl) {
                    let keys: Vec<FieldIdx> = st
                        .env
                        .field_expr
                        .keys()
                        .filter_map(|(b, fi)| (*b == sl).then_some(*fi))
                        .collect();
                    for fi in keys {
                        st.env.havoc_field(sl, fi);
                        Self::invalidate_slot_caches(st, (sl, Some(fi)));
                        havoced_any = true;
                    }
                } else {
                    st.env.fresh_sym_for_local(sl);
                    Self::invalidate_slot_caches(st, (sl, None));
                    havoced_any = true;
                }
            }
        }
        // Havoc non-private `Cell`/`SyncCell` slots when any mutable/interior-ptr arg was passed.
        let any_cell_arg =
            args.iter().any(|a| {
                let (Operand::Copy(p) | Operand::Move(p)) = a else {
                    return false;
                };
                let PlaceRoot::Local(al) = p.root else {
                    return false;
                };
                self.func.body.locals.get(al.index()).is_some_and(|d| {
                    crate::verify::cell_inner_ty_info(&self.ir.tys, d.ty).is_some()
                }) || self.operand_is_mutable_arg(a)
            });
        if any_cell_arg {
            let slots: Vec<(Local, Option<FieldIdx>)> = st
                .env
                .cell_val
                .keys()
                .copied()
                .filter(|s| !(st.env.cell_is_private_fresh.contains(&s.0) && s.1.is_none()))
                .collect();
            for s in slots {
                st.env.havoc_cell_slot(s);
                havoced_any = true;
            }
        }
        if havoced_any {
            st.env.over_approximated = true;
        }
    }

    pub(super) fn havoc_call_dest(&self, dest: &zil_ir::body::Place, st: &mut SymbolicState) {
        if let Some(dl) = dest.as_local() {
            st.env.fresh_sym_for_local(dl);
            if st.env.local_adt.contains_key(&dl)
                && !st.env.local_is_ref.contains(&dl)
                && !st.env.local_is_scope_ptr.contains(&dl)
            {
                st.env.havoc_all_fields_of(dl);
            }
            Self::invalidate_slot_caches(st, (dl, None));
            let is_unit = self
                .func
                .body
                .locals
                .get(dl.index())
                .is_some_and(|ld| matches!(self.ir.tys.get(ld.ty), Some(TyKind::Unit)));
            if !is_unit {
                st.env.over_approximated = true;
            }
        } else if let PlaceRoot::Local(base) = dest.root {
            if crate::verify::place_has_index(dest) {
                if let Some((root, opt_fi)) = st.env.havoc_place_container(dest) {
                    Self::invalidate_slot_caches(st, (root, opt_fi));
                }
                st.env.over_approximated = true;
                return;
            }
            if let Some(fi) = first_field_proj(dest) {
                let root = st.env.ref_alias.get(&base).map(|(r, _)| *r).unwrap_or(base);
                st.env.havoc_field(root, fi);
                Self::invalidate_slot_caches(st, (root, Some(fi)));
                st.env.over_approximated = true;
            } else if dest
                .projections
                .iter()
                .any(|pr| matches!(pr, zil_ir::body::Projection::Deref))
            {
                let (root, opt_fi) = st
                    .env
                    .indexed_ref_alias
                    .get(&base)
                    .or_else(|| st.env.ref_alias.get(&base))
                    .copied()
                    .unwrap_or((base, None));
                match opt_fi {
                    Some(fi) => {
                        st.env.havoc_field(root, fi);
                        Self::invalidate_slot_caches(st, (root, Some(fi)));
                    }
                    None => {
                        st.env.fresh_sym_for_local(root);
                        if st.env.local_adt.contains_key(&root) {
                            st.env.havoc_all_fields_of(root);
                        }
                        Self::invalidate_slot_caches(st, (root, None));
                    }
                }
                st.env.over_approximated = true;
            }
        }
    }

    pub(super) fn apply_suspend_havoc(&self, st: &mut SymbolicState) {
        let empty = BTreeMap::new();
        let mut pre_evals: Vec<(&FormalExpr, String)> = Vec::new();
        for sexpr in &self.work.stable_exprs {
            if let FormalExpr::Field { base, name: fname } = sexpr
                && let FormalExpr::Ident(ty_name) = base.as_ref()
            {
                let is_real_adt = (0..self.ir.tys.adt_count()).any(|i| {
                    let adt = self.ir.tys.adt(zil_ir::body::AdtId(i as u32));
                    let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                    (adt.name == *ty_name || short == ty_name)
                        && adt
                            .variants
                            .iter()
                            .any(|v| v.fields.iter().any(|f| f.name == *fname))
                });
                if is_real_adt {
                    continue;
                }
            }
            let cur_snap = st.env.clone();
            let mut fctx = FormalEvalCtx {
                cur: &cur_snap,
                entry: &self.entry_env,
                func: Some(self.func),
                ir: Some(self.ir),
                extra: &empty,
                contrib_deltas: None,
                declared: &mut st.env.declared,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: false,
            };
            if let Ok(logic) = fctx.lower_to_logic_with_models_and_lets(
                sexpr,
                &self.spec.models,
                &self.work.spec_let_bindings,
            ) {
                pre_evals.push((sexpr, logic.emit_smt_for_width(self.opts.pointer_width)));
            }
        }

        let (havoced_fields, havoced_locals) =
            st.env
                .advance_heap_version_at_suspend(self.func, self.ir, &self.work.explicit_stables);
        for (base, fi) in havoced_fields {
            Self::invalidate_slot_caches(st, (base, Some(fi)));
        }
        for loc in havoced_locals {
            Self::invalidate_slot_caches(st, (loc, None));
        }

        for (sexpr, pre_smt) in pre_evals {
            let cur_snap = st.env.clone();
            let mut fctx = FormalEvalCtx {
                cur: &cur_snap,
                entry: &self.entry_env,
                func: Some(self.func),
                ir: Some(self.ir),
                extra: &empty,
                contrib_deltas: None,
                declared: &mut st.env.declared,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: false,
            };
            if let Ok(post_logic) = fctx.lower_to_logic_with_models_and_lets(
                sexpr,
                &self.spec.models,
                &self.work.spec_let_bindings,
            ) {
                let post_smt = post_logic.emit_smt_for_width(self.opts.pointer_width);
                if post_smt != pre_smt {
                    let model_dom_env = crate::domain::domain_env_for_models(
                        &self.spec.models,
                        self.opts.pointer_width,
                    );
                    let dom = crate::domain::domain_of_definition(&post_logic, &model_dom_env);
                    if !crate::domain::is_trivially_true(&dom) {
                        st.facts
                            .push(dom.emit_smt_for_width(self.opts.pointer_width));
                    }
                    st.facts.push(format!("(= {post_smt} {pre_smt})"));
                }
            }
        }
    }

    pub(super) fn is_guard_cb_call(&self, proto_idx: usize, callee: &Callee, env: &SymEnv) -> bool {
        if let Callee::DynSlot { object, .. } | Callee::Indirect(object) = callee
            && let Operand::Copy(p) | Operand::Move(p) = object
            && let Some(loc) = p.as_local()
        {
            let root = env.ref_alias.get(&loc).map(|(b, _)| *b).unwrap_or(loc);
            return self.work.protocols[proto_idx]
                .guard_cb_params
                .contains(&root);
        }
        false
    }

    pub(super) fn make_vc(
        &mut self,
        name: String,
        st: &SymbolicState,
        extra_hyps: &[String],
        concl: String,
        allow_vacuous: bool,
    ) -> SmtVc {
        self.vc_counter += 1;
        let mut hyps = st.env.type_domain_hyps();
        hyps.extend(st.facts.iter().cloned());
        hyps.extend(extra_hyps.iter().cloned());
        let needs_seq_len =
            concl.contains("(seq.len ") || hyps.iter().any(|h| h.contains("(seq.len "));
        if needs_seq_len {
            for (len_sym, seq_s) in &st.seq_len_eqs {
                hyps.push(format!("(= {len_sym} (seq.len {seq_s}))"));
            }
        }
        let mut decls = st.env.declarations();
        if (concl.contains("result") || hyps.iter().any(|h| h.contains("result")))
            && !st.env.declared.contains_key("result")
        {
            let ret_sort = crate::verify::smt_sort_for_ir_ty(&self.ir.tys, self.func.sig.result);
            decls.push(format!("(declare-const result {ret_sort})"));
        }
        let logic = crate::passive_ssa::select_smt_logic(&decls, &hyps, &concl);
        SmtVc {
            name: format!("{name}_{}", self.vc_counter),
            logic: logic.to_owned(),
            declarations: decls,
            hypotheses: hyps,
            conclusion: concl,
            allow_vacuous,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_vc(
        &mut self,
        ob_key: &str,
        phase: &'static str,
        vc_label: &str,
        st: &SymbolicState,
        extra_hyps: &[String],
        concl: String,
        allow_vacuous: bool,
    ) {
        self.push_vc_detailed(
            ob_key,
            ob_key,
            phase,
            vc_label,
            st,
            extra_hyps,
            concl,
            allow_vacuous,
            Vec::new(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_vc_detailed(
        &mut self,
        ob_key: &str,
        clause_id: &str,
        phase: &'static str,
        vc_label: &str,
        st: &SymbolicState,
        extra_hyps: &[String],
        concl: String,
        allow_vacuous: bool,
        sub_clauses: Vec<LocalizedSubClause>,
    ) {
        if let Some(reason) = &st.env.unsupported_rvalue_reason {
            self.unsupported_obs
                .entry(ob_key.to_owned())
                .or_insert_with(|| reason.clone());
            return;
        }
        let goal_key = ProofGoalKey {
            owner_def: self.func.name.clone(),
            program_point: vc_label.to_owned(),
            obligation_kind: clause_id.to_owned(),
            path_id: format!("vc_{}", self.vc_counter),
            exit_phase: st.phase.as_str().to_owned(),
        };
        let vc = self.make_vc(
            format!("{}::{vc_label}", self.func.name),
            st,
            extra_hyps,
            concl,
            allow_vacuous,
        );
        self.emitted_vcs.push(EmittedVc {
            obligation_key: ob_key.to_owned(),
            clause_id: clause_id.to_owned(),
            phase,
            vc,
            goal_key,
            sub_clauses,
            over_approximated: st.env.over_approximated,
        });
    }

    pub(super) fn record_expr_err(&mut self, ob: String, err: ExprError) {
        match err {
            ExprError::NameOrType(msg) => {
                self.failed_expr_obs.entry(ob).or_insert(msg);
            }
            ExprError::Unsupported(msg) => {
                self.unsupported_obs.entry(ob).or_insert(msg);
            }
        }
    }

    /// Evaluates a `FormalExpr` in the UNIFIED Typed Logic IR (`expr::FormalEvalCtx`)
    /// using the live `SymbolicState`, entry snapshot `entry_env`, and optional extra bindings.
    pub(super) fn eval_in_state(
        &self,
        expr: &FormalExpr,
        st: &mut SymbolicState,
        extra: &BTreeMap<String, String>,
        contrib_deltas: Option<&BTreeMap<(Local, FieldIdx), String>>,
    ) -> Result<String, ExprError> {
        // Resolve `#spec` `let` bindings bound to `#model fn` transforms into canonical total slice symbols.
        let mut full_extra = extra.clone();
        for mb in &self.work.model_bindings {
            let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
            st.env
                .declared
                .entry(total_sym.clone())
                .or_insert_with(|| "(Seq Int)".to_owned());
            full_extra.entry(mb.var_name.clone()).or_insert(total_sym);
        }
        // Snapshot cur & declared cleanly so `FormalEvalCtx` can mutate `declared`.
        let cur_snapshot = st.env.clone();
        let mut ctx = FormalEvalCtx {
            cur: &cur_snapshot,
            entry: &self.entry_env,
            func: Some(self.func),
            ir: Some(self.ir),
            extra: &full_extra,
            contrib_deltas,
            declared: &mut st.env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        ctx.lower_and_emit_with_models_and_lets(
            expr,
            &self.spec.models,
            &self.work.spec_let_bindings,
        )
    }

    /// Lowers `expr` to `LogicExpr`, computes its pre-simplification Domain of Definition `D(e)`
    /// (Appendix §3.3), and emits SMT for `e` conjoined with `D(e)` whenever `D(e)` is non-trivial.
    pub(super) fn eval_in_state_with_domain(
        &self,
        expr: &FormalExpr,
        st: &mut SymbolicState,
        extra: &BTreeMap<String, String>,
        contrib_deltas: Option<&BTreeMap<(Local, FieldIdx), String>>,
    ) -> Result<String, ExprError> {
        let mut full_extra = extra.clone();
        for mb in &self.work.model_bindings {
            let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
            st.env
                .declared
                .entry(total_sym.clone())
                .or_insert_with(|| "(Seq Int)".to_owned());
            full_extra.entry(mb.var_name.clone()).or_insert(total_sym);
        }
        let cur_snapshot = st.env.clone();
        let mut ctx = FormalEvalCtx {
            cur: &cur_snapshot,
            entry: &self.entry_env,
            func: Some(self.func),
            ir: Some(self.ir),
            extra: &full_extra,
            contrib_deltas,
            declared: &mut st.env.declared,
            bound_vars: BTreeMap::new(),
            qvar_counter: 0,
            allow_standalone_idents: false,
            allow_uninterpreted_calls: false,
        };
        let logic = ctx.lower_to_logic_with_models_and_lets(
            expr,
            &self.spec.models,
            &self.work.spec_let_bindings,
        )?;
        let model_dom_env =
            crate::domain::domain_env_for_models(&self.spec.models, self.opts.pointer_width);
        let dom = crate::domain::domain_of_definition(&logic, &model_dom_env);
        let val_smt = logic.emit_smt_for_width(self.opts.pointer_width);
        if crate::domain::is_trivially_true(&dom) {
            Ok(val_smt)
        } else {
            let dom_smt = dom.emit_smt_for_width(self.opts.pointer_width);
            Ok(format!("(and {dom_smt} {val_smt})"))
        }
    }

    /// Builds the unified `extra` map for protocol `proto_idx` at live state `st`!
    pub(super) fn build_proto_extra(
        &self,
        proto_idx: usize,
        st: &mut SymbolicState,
        ret_smt: Option<&str>,
    ) -> Result<BTreeMap<String, String>, ExprError> {
        let pb = &self.work.protocols[proto_idx];
        let mut base = BTreeMap::new();
        base.insert(
            "cancelled".to_owned(),
            st.proto_obs[proto_idx].cancelled.clone(),
        );
        base.insert(
            "inactive".to_owned(),
            st.proto_obs[proto_idx].inactive.clone(),
        );
        base.insert(
            "rejected".to_owned(),
            st.proto_obs[proto_idx].rejected.clone(),
        );
        if let Some(rv) = ret_smt {
            base.insert("result".to_owned(), rv.to_owned());
        }
        for (gn, gv) in &st.proto_ghosts[proto_idx] {
            base.insert(gn.clone(), gv.clone());
        }
        for (lname, lexpr) in &self.work.spec_let_exprs {
            if let Some(mb) = self
                .work
                .model_bindings
                .iter()
                .find(|m| m.var_name == *lname)
            {
                let total_sym = mb.transform.slice_sym(&mb.src_key, "0", "total");
                st.env
                    .declared
                    .entry(total_sym.clone())
                    .or_insert_with(|| "(Seq Int)".to_owned());
                base.insert(lname.clone(), total_sym);
            } else {
                let v = self.eval_in_state(lexpr, st, &base, None)?;
                base.insert(lname.clone(), v);
            }
        }
        let mut out = base.clone();
        for (pn, aexpr) in &pb.proto_arg_exprs {
            // Arguments referencing `result` (e.g. `success: result`, `replied: result`) are
            // postcondition-only bindings and are not yet in scope during mid-body `after` hooks!
            if ret_smt.is_none() && formal_expr_mentions_ident(aexpr, "result") {
                continue;
            }
            let val = self.eval_in_state(aexpr, st, &base, None)?;
            out.insert(pn.clone(), val);
        }
        Ok(out)
    }

    /// Checks all inline assertions anchored at `(bi, before_inst)` against live `st` (R1/R3)!
    pub(super) fn check_anchored_inline_stmts(
        &mut self,
        bi: usize,
        before_inst: usize,
        st: &mut SymbolicState,
    ) {
        let Some(checks) = self.point_checks.get(&(bi, before_inst)).cloned() else {
            return;
        };
        let empty = BTreeMap::new();
        for chk in checks {
            self.visited_inline_obs.insert(chk.obligation.clone());
            match self.eval_in_state_with_domain(&chk.expr, st, &empty, None) {
                Ok(concl) => {
                    self.push_vc(
                        &chk.obligation,
                        chk.phase_tag,
                        "inline_assert",
                        st,
                        &[],
                        concl,
                        true,
                    );
                }
                Err(err) => {
                    self.record_expr_err(chk.obligation, err);
                }
            }
        }
    }

    /// Checks a checked-arithmetic / checked-convert instruction at `(bi, ii)` against live `st`
    /// (for BOTH local AND non-local destinations!) when `no_trap` is active, and returns the
    /// normal-execution guard `G` so callers split `R ∧ G` on the normal edge EVEN without `no_trap`!
    pub(super) fn check_arith_no_trap_inst(
        &mut self,
        bi: usize,
        ii: usize,
        dest: &zil_ir::body::Place,
        rvalue: &Rvalue,
        st: &SymbolicState,
    ) -> Option<String> {
        let (tag, obligation_expr) = st
            .env
            .rvalue_normal_guard(dest, rvalue, self.func, self.ir)?;
        if !self.work.check_no_trap || self.failed_trap_sites.contains(&(bi, ii)) {
            return Some(obligation_expr);
        }
        let ob = format!("no_trap::{}::bb{bi}_i{ii}_{tag}", self.func.name);
        let vc = self.make_vc(ob.clone(), st, &[], obligation_expr.clone(), true);
        let (res, origin, goal_key) = self.check_vc_cached(
            &vc,
            format!("bb{bi}::i{ii}"),
            format!("no_trap::{tag}"),
            vc.name.clone(),
            st.phase,
        );
        if !res.is_proved(self.opts.strict) {
            self.failed_trap_sites.insert((bi, ii));
        }
        self.checked_trap_sites.insert((bi, ii));
        self.immediate_results.push(ImmediateVcResult {
            obligation_key: ob.clone(),
            clause_id: ob,
            phase: "no-trap-arith",
            vc,
            res,
            origin,
            goal_key,
            over_approximated: st.env.over_approximated,
        });
        Some(obligation_expr)
    }

    /// Verifies `R => (cond == expected)` at `Terminator::Assert` when `no_trap` is active.
    pub(super) fn check_assert_no_trap(
        &mut self,
        bi: usize,
        cond: &Operand,
        expected: bool,
        st: &SymbolicState,
    ) {
        let site_idx = self.func.body.blocks[bi].instructions.len();
        if !self.work.check_no_trap || self.failed_trap_sites.contains(&(bi, site_idx)) {
            return;
        }
        let c = st.env.operand_smt(cond);
        let guard = if expected { c } else { format!("(not {c})") };
        let ob = format!("no_trap::{}::bb{bi}_assert", self.func.name);
        let vc = self.make_vc(ob.clone(), st, &[], guard, true);
        let (res, origin, goal_key) = self.check_vc_cached(
            &vc,
            format!("bb{bi}::assert"),
            "no_trap::Assert",
            vc.name.clone(),
            st.phase,
        );
        if !res.is_proved(self.opts.strict) {
            self.failed_trap_sites.insert((bi, site_idx));
        }
        self.checked_trap_sites.insert((bi, site_idx));
        self.immediate_results.push(ImmediateVcResult {
            obligation_key: ob.clone(),
            clause_id: ob,
            phase: "no-trap-arith",
            vc,
            res,
            origin,
            goal_key,
            over_approximated: st.env.over_approximated,
        });
    }

    /// Verifies that an explicit `Terminator::Trap(_)` is unreachable (`R => false`) under `no_trap`.
    pub(super) fn check_trap_no_trap(&mut self, bi: usize, st: &SymbolicState) {
        let site_idx = self.func.body.blocks[bi].instructions.len();
        if !self.work.check_no_trap || self.failed_trap_sites.contains(&(bi, site_idx)) {
            return;
        }
        let ob = format!("no_trap::{}::bb{bi}_trap", self.func.name);
        let vc = self.make_vc(ob.clone(), st, &[], "false".to_owned(), true);
        let (res, origin, goal_key) = self.check_vc_cached(
            &vc,
            format!("bb{bi}::trap"),
            "no_trap::Trap",
            vc.name.clone(),
            st.phase,
        );
        if !res.is_proved(self.opts.strict) {
            self.failed_trap_sites.insert((bi, site_idx));
        }
        self.checked_trap_sites.insert((bi, site_idx));
        self.immediate_results.push(ImmediateVcResult {
            obligation_key: ob.clone(),
            clause_id: ob,
            phase: "no-trap-arith",
            vc,
            res,
            origin,
            goal_key,
            over_approximated: st.env.over_approximated,
        });
    }

    /// Checks a non-inlined call site under `no_trap`: a callee that may trap (and lacks a proved
    /// `no_trap` summary) MUST fail caller's `no_trap` whenever the call site is reachable!
    pub(super) fn check_call_no_trap(
        &mut self,
        bi: usize,
        callee: &Callee,
        spec: &SpecModule,
        st: &SymbolicState,
    ) {
        let site_idx = self.func.body.blocks[bi].instructions.len();
        if !self.work.check_no_trap || self.failed_trap_sites.contains(&(bi, site_idx)) {
            return;
        }
        let (may_trap, label) = match callee {
            Callee::Direct(fid) => {
                let safe = crate::passive_ssa::fn_is_transitively_trap_free(
                    self.ir,
                    fid.index(),
                    spec,
                    self.opts.pointer_width,
                    &mut BTreeSet::new(),
                );
                let cname = self
                    .ir
                    .functions
                    .get(fid.index())
                    .map(|f| f.name.as_str())
                    .unwrap_or("unknown");
                (!safe, format!("call_{cname}"))
            }
            Callee::Intrinsic(op) => (
                crate::passive_ssa::intrinsic_may_trap_under_no_trap(*op),
                format!("intrinsic_{op:?}"),
            ),
            Callee::Foreign(_)
            | Callee::Indirect(_)
            | Callee::DynSlot { .. }
            | Callee::Closure { .. } => (true, "indirect_call".to_owned()),
        };
        if !may_trap {
            return;
        }
        let ob = format!("no_trap::{}::bb{bi}_{label}", self.func.name);
        let vc = self.make_vc(ob.clone(), st, &[], "false".to_owned(), true);
        let (res, origin, goal_key) = self.check_vc_cached(
            &vc,
            format!("bb{bi}::{label}"),
            format!("no_trap::{label}"),
            vc.name.clone(),
            st.phase,
        );
        if !res.is_proved(self.opts.strict) {
            self.failed_trap_sites.insert((bi, site_idx));
        }
        self.checked_trap_sites.insert((bi, site_idx));
        self.immediate_results.push(ImmediateVcResult {
            obligation_key: ob.clone(),
            clause_id: ob,
            phase: "no-trap-arith",
            vc,
            res,
            origin,
            goal_key,
            over_approximated: st.env.over_approximated,
        });
    }

    /// Checks Step 1 (`Reach^-(s) => D(O, s)`) for every `stable O` expression at a reachable
    /// suspension point BEFORE applying suspend havoc!
    pub(super) fn check_stable_yield_pre(&mut self, point_label: &str, st: &mut SymbolicState) {
        if self.work.stable_exprs.is_empty() {
            return;
        }
        let empty = BTreeMap::new();
        for (sidx, sexpr) in self.work.stable_exprs.iter().enumerate() {
            if let FormalExpr::Field { base, name: fname } = sexpr
                && let FormalExpr::Ident(ty_name) = base.as_ref()
            {
                let is_real_adt = (0..self.ir.tys.adt_count()).any(|i| {
                    let adt = self.ir.tys.adt(zil_ir::body::AdtId(i as u32));
                    let short = adt.name.rsplit(['.', ':']).next().unwrap_or(&adt.name);
                    (adt.name == *ty_name || short == ty_name)
                        && adt
                            .variants
                            .iter()
                            .any(|v| v.fields.iter().any(|f| f.name == *fname))
                });
                if is_real_adt {
                    continue;
                }
            }
            let cur_snap = st.env.clone();
            let mut fctx = FormalEvalCtx {
                cur: &cur_snap,
                entry: &self.entry_env,
                func: Some(self.func),
                ir: Some(self.ir),
                extra: &empty,
                contrib_deltas: None,
                declared: &mut st.env.declared,
                bound_vars: BTreeMap::new(),
                qvar_counter: 0,
                allow_standalone_idents: false,
                allow_uninterpreted_calls: false,
            };
            let ob = format!(
                "stable_yield_pre::{}::s{sidx}_{point_label}",
                self.func.name
            );
            match fctx.lower_to_logic_with_models_and_lets(
                sexpr,
                &self.spec.models,
                &self.work.spec_let_bindings,
            ) {
                Ok(logic) => {
                    let model_dom_env = crate::domain::domain_env_for_models(
                        &self.spec.models,
                        self.opts.pointer_width,
                    );
                    let dom = crate::domain::domain_of_definition(&logic, &model_dom_env);
                    if !crate::domain::is_trivially_true(&dom) {
                        let dom_smt = dom.emit_smt_for_width(self.opts.pointer_width);
                        self.push_vc(
                            &ob,
                            "domain-stability",
                            &format!("yield_pre_{point_label}_s{sidx}"),
                            st,
                            &[],
                            dom_smt,
                            true,
                        );
                    }
                }
                Err(err) => {
                    self.record_expr_err(ob, err);
                }
            }
        }
    }

    /// Runs cleanup CFG paths on a cancel edge with `is_cancelled() == true`, updating live
    /// `SymbolicState` (fields, locals, `no_trap` checks, and cleanup-phase `after` handlers!).
    pub(super) fn run_cleanup_cfg_paths(
        &mut self,
        start_bb: usize,
        init_st: &SymbolicState,
    ) -> Vec<SymbolicState> {
        let mut exits = Vec::new();
        let mut stack: Vec<(usize, SymbolicState, BTreeSet<usize>)> =
            vec![(start_bb, init_st.clone(), BTreeSet::new())];
        let mut steps = 0usize;
        while let Some((bi, mut cst, mut visited)) = stack.pop() {
            steps += 1;
            if steps > 128 || !visited.insert(bi) {
                self.truncated = true;
                return exits;
            }
            cst.phase = ExecutionPhase::CancelCleanup;
            let Some(blk) = self.func.body.blocks.get(bi) else {
                exits.push(cst);
                continue;
            };
            for (ii, inst) in blk.instructions.iter().enumerate() {
                match &inst.kind {
                    InstructionKind::Assign { dest, value } => {
                        if let Some(guard) =
                            self.check_arith_no_trap_inst(bi, ii, dest, value, &cst)
                        {
                            cst.facts.push(guard);
                        }
                        cst.env.step_assign_with_ir(dest, value, Some(self.ir));
                        cst.facts.extend(std::mem::take(&mut cst.env.pending_facts));
                    }
                    InstructionKind::Replace { place, value, old } => {
                        cst.env.step_replace(place, value, *old);
                        cst.facts.extend(std::mem::take(&mut cst.env.pending_facts));
                    }
                    InstructionKind::Swap { left, right } => {
                        cst.env.step_swap(left, right);
                        cst.facts.extend(std::mem::take(&mut cst.env.pending_facts));
                    }
                    _ => {}
                }
            }
            match &blk.terminator {
                Terminator::Return { .. } | Terminator::Trap(zil_ir::body::TrapKind::Cancel) => {
                    exits.push(cst);
                }
                Terminator::Unreachable => {}
                Terminator::Trap(_) => {
                    self.check_trap_no_trap(bi, &cst);
                    // Non-cancel cleanup trap (panic/overflow/bounds) NEVER delivers as a normal or clean cancel exit!
                }
                Terminator::Goto { target } => {
                    stack.push((target.index(), cst, visited));
                }
                Terminator::Assert {
                    cond,
                    expected,
                    target,
                    ..
                } => {
                    self.check_assert_no_trap(bi, cond, *expected, &cst);
                    let c = cst.env.operand_smt(cond);
                    cst.facts
                        .push(if *expected { c } else { format!("(not {c})") });
                    stack.push((target.index(), cst, visited));
                }
                Terminator::Switch {
                    discr,
                    arms,
                    otherwise,
                } => {
                    let d_smt = cst.env.operand_smt(discr);
                    let is_bool = cst.env.is_bool_operand(discr);
                    if is_bool && (d_smt == "true" || d_smt == "false") {
                        let vt = d_smt == "true";
                        let chosen = arms
                            .iter()
                            .find(|(v, _)| (*v != 0) == vt)
                            .map(|(_, t)| t.index())
                            .unwrap_or_else(|| otherwise.index());
                        stack.push((chosen, cst, visited));
                        continue;
                    }
                    for (val, tgt) in arms {
                        let mut bst = cst.clone();
                        if is_bool {
                            bst.facts.push(if *val != 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            bst.facts.push(format!("(= {d_smt} {val})"));
                        }
                        stack.push((tgt.index(), bst, visited.clone()));
                    }
                    let mut est = cst;
                    for (val, _) in arms {
                        if is_bool {
                            est.facts.push(if *val == 0 {
                                d_smt.clone()
                            } else {
                                format!("(not {d_smt})")
                            });
                        } else {
                            est.facts.push(format!("(not (= {d_smt} {val}))"));
                        }
                    }
                    stack.push((otherwise.index(), est, visited));
                }
                Terminator::Call {
                    callee,
                    args,
                    dest,
                    target,
                    ..
                } => {
                    if matches!(callee, Callee::Intrinsic(IntrinsicOp::AsyncIsCancelled)) {
                        if let Some(dl) = dest.as_local() {
                            cst.env.local_expr.insert(dl, "true".to_owned());
                        }
                        stack.push((target.index(), cst, visited));
                        continue;
                    }
                    let arg_smts: Vec<String> =
                        args.iter().map(|a| cst.env.operand_smt(a)).collect();
                    let ret_sym = dest.as_local().map(|dl| cst.env.fresh_sym_for_local(dl));
                    for pi in 0..self.work.protocols.len() {
                        let matched = self.matching_after_handlers(
                            pi,
                            callee,
                            &cst.env,
                            ExecutionPhase::CancelCleanup,
                        );
                        if matched.is_empty() {
                            continue;
                        }
                        let mut pextra = match self.build_proto_extra(pi, &mut cst, None) {
                            Ok(p) => p,
                            Err(err) => {
                                self.record_expr_err(
                                    self.work.protocols[pi].sat_obligation.clone(),
                                    err,
                                );
                                return exits;
                            }
                        };
                        let cur_snap = cst.env.clone();
                        for h in &matched {
                            let tr = match compile_after_transition(
                                h,
                                &cur_snap,
                                &self.entry_env,
                                Some(self.func),
                                Some(self.ir),
                                &pextra,
                                &arg_smts,
                                ret_sym.as_deref(),
                                &mut cst.env.declared,
                            ) {
                                Ok(t) => t,
                                Err(err) => {
                                    self.record_expr_err(
                                        self.work.protocols[pi].sat_obligation.clone(),
                                        err,
                                    );
                                    return exits;
                                }
                            };
                            for (ai, (guard, assert_smt)) in tr.asserts.into_iter().enumerate() {
                                let concl = if guard == "true" {
                                    assert_smt
                                } else {
                                    format!("(=> {guard} {assert_smt})")
                                };
                                let ob = self.work.protocols[pi].sat_obligation.clone();
                                let clause_id = format!(
                                    "spec_clause::{}::protocol::{}::cleanup_after_{}::assert_{ai}",
                                    self.work.protocols[pi].spec_target,
                                    self.work.protocols[pi].machine.name,
                                    h.callee
                                );
                                self.push_vc_detailed(
                                    &ob,
                                    &clause_id,
                                    "async-protocol",
                                    &format!("cleanup_after_{}", h.callee),
                                    &cst,
                                    &[],
                                    concl,
                                    true,
                                    Vec::new(),
                                );
                            }
                            pextra = tr.next_state;
                        }
                        for (gn, _, _) in &self.work.protocols[pi].machine.ghost_vars {
                            if let Some(nv) = pextra.get(gn) {
                                cst.proto_ghosts[pi].insert(gn.clone(), nv.clone());
                            }
                        }
                    }
                    stack.push((target.index(), cst, visited));
                }
            }
        }
        exits
    }

    /// Checks ALL `proto.ensures_cancel` AND `spec.ensures_cancel` at a suspension/cancel edge,
    /// computing an INDEPENDENT arithmetic delta `(- post_val pre_val)` for EVERY distinct
    /// `contribution(obj.field)` target.
    pub(super) fn check_cancel_edge(&mut self, st: &SymbolicState, cancel_bb: Option<usize>) {
        let has_proto_cancel = self
            .work
            .protocols
            .iter()
            .any(|p| !p.machine.ensures_cancel.is_empty());
        if !has_proto_cancel && self.work.ensures_cancel.is_empty() {
            return;
        }
        let cleanup_entry = cancel_bb.or_else(|| {
            if self.cancel_unwind_blocks.is_empty() {
                return None;
            }
            let mut inner_targets = BTreeSet::new();
            for &bi in &self.cancel_unwind_blocks {
                if let Some(blk) = self.func.body.blocks.get(bi) {
                    for (_, tgt) in blk.terminator.edges() {
                        if self.cancel_unwind_blocks.contains(&tgt.index()) {
                            inner_targets.insert(tgt.index());
                        }
                    }
                }
            }
            self.cancel_unwind_blocks
                .iter()
                .copied()
                .find(|b| !inner_targets.contains(b))
                .or_else(|| self.cancel_unwind_blocks.iter().copied().next())
        });

        // Collect EVERY distinct `contribution(obj.field)` target across ALL `ensures_cancel` clauses!
        let mut all_targets: BTreeSet<(Local, FieldIdx)> = BTreeSet::new();
        for (_, ce) in &self.work.ensures_cancel {
            collect_all_contribution_targets(ce, self.func, self.ir, &mut all_targets);
        }
        let mut pre_vals: BTreeMap<(Local, FieldIdx), String> = BTreeMap::new();
        for &(cloc, cfi) in &all_targets {
            let pre_v = st
                .env
                .field_expr
                .get(&(cloc, cfi))
                .cloned()
                .or_else(|| self.entry_env.field_expr.get(&(cloc, cfi)).cloned())
                .unwrap_or_else(|| format!("__field_{}_{}", cloc.index(), cfi.0));
            pre_vals.insert((cloc, cfi), pre_v);
        }

        let exit_states = match cleanup_entry {
            Some(entry_bb) => self.run_cleanup_cfg_paths(entry_bb, st),
            None => vec![st.clone()],
        };

        for mut exit_st in exit_states {
            // Compute independent arithmetic delta `(- post_val pre_val)` per target place (R7)!
            let mut contrib_deltas: BTreeMap<(Local, FieldIdx), String> = BTreeMap::new();
            for (&(cloc, cfi), pre_v) in &pre_vals {
                let post_v = exit_st
                    .env
                    .field_expr
                    .get(&(cloc, cfi))
                    .cloned()
                    .unwrap_or_else(|| pre_v.clone());
                let delta = if post_v == *pre_v {
                    "0".to_owned()
                } else {
                    format!("(- {post_v} {pre_v})")
                };
                contrib_deltas.insert((cloc, cfi), delta);
            }

            // 1. Check EVERY protocol's `ensures_cancel`!
            for pi in 0..self.work.protocols.len() {
                if self.work.protocols[pi].machine.ensures_cancel.is_empty() {
                    continue;
                }
                let pextra = match self.build_proto_extra(pi, &mut exit_st, None) {
                    Ok(p) => p,
                    Err(err) => {
                        self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                        continue;
                    }
                };
                let mut parts = Vec::new();
                let mut err_opt = None;
                for ce in &self.work.protocols[pi].machine.ensures_cancel {
                    match self.eval_in_state(ce, &mut exit_st, &pextra, Some(&contrib_deltas)) {
                        Ok(s) => parts.push(s),
                        Err(err) => {
                            err_opt = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = err_opt {
                    self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                    continue;
                }
                let ob = self.work.protocols[pi].sat_obligation.clone();
                let spec_target = self.work.protocols[pi].spec_target.clone();
                let proto_name = self.work.protocols[pi].machine.name.clone();
                if parts.len() == 1 {
                    let clause_id = format!(
                        "spec_clause::{spec_target}::protocol::{proto_name}::ensures_cancel_0"
                    );
                    self.push_vc_detailed(
                        &ob,
                        &clause_id,
                        "async-protocol",
                        "cancel_edge_proto",
                        &exit_st,
                        &[],
                        parts[0].clone(),
                        true,
                        Vec::new(),
                    );
                } else {
                    let concl = format!("(and {})", parts.join(" "));
                    let sub_clauses: Vec<LocalizedSubClause> = parts
                        .into_iter()
                        .enumerate()
                        .map(|(ci, part)| LocalizedSubClause {
                            vc_label: format!("cancel_edge_proto_clause_{ci}"),
                            clause_id: format!(
                                "spec_clause::{spec_target}::protocol::{proto_name}::ensures_cancel_{ci}"
                            ),
                            concl_smt: part,
                        })
                        .collect();
                    let merged_clause = format!(
                        "spec_clause::{spec_target}::protocol::{proto_name}::ensures_cancel"
                    );
                    self.push_vc_detailed(
                        &ob,
                        &merged_clause,
                        "async-protocol",
                        "cancel_edge_proto",
                        &exit_st,
                        &[],
                        concl,
                        true,
                        sub_clauses,
                    );
                }
            }

            // 2. Check EVERY `#spec` `ensures_cancel` clause with independent per-target deltas!
            let base_extra = if !self.work.protocols.is_empty() {
                self.build_proto_extra(0, &mut exit_st, None)
                    .unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            for (ob, ce) in &self.work.ensures_cancel {
                let deltas_opt = expr_has_contribution(ce).then_some(&contrib_deltas);
                match self.eval_in_state_with_domain(ce, &mut exit_st, &base_extra, deltas_opt) {
                    Ok(concl) => {
                        self.push_vc(
                            ob,
                            "async-protocol",
                            "cancel_edge_spec",
                            &exit_st,
                            &[],
                            concl,
                            true,
                        );
                    }
                    Err(err) => {
                        self.record_expr_err(ob.clone(), err);
                    }
                }
            }
        }
    }

    /// Checks BOTH ordinary `#spec` `ensures` AND all `#protocol` `ensures` at a `Return` terminator!
    pub(super) fn check_return_obligations(&mut self, st: &mut SymbolicState, ret_smt: &str) {
        // 1. Ordinary `#spec` `ensures` (skipped only when function uses unsafe/FFI, handled by `unsafe_drop.rs`).
        if !self.work.uses_unsafe_or_ffi && !self.work.ensures.is_empty() {
            let mut extra = BTreeMap::new();
            extra.insert("result".to_owned(), ret_smt.to_owned());
            for (ob, ens) in &self.work.ensures {
                match self.eval_in_state_with_domain(ens, st, &extra, None) {
                    Ok(concl) => {
                        self.push_vc(
                            ob,
                            self.opts.level.as_str(),
                            "spec_ensures",
                            st,
                            &[format!("(= result {ret_smt})")],
                            concl,
                            true,
                        );
                    }
                    Err(err) => {
                        self.record_expr_err(ob.clone(), err);
                    }
                }
            }
        }

        // 2. Active `#protocol` `ensures` (sharing the EXACT SAME live `SymbolicState`!).
        for pi in 0..self.work.protocols.len() {
            let pextra = match self.build_proto_extra(pi, st, Some(ret_smt)) {
                Ok(p) => p,
                Err(err) => {
                    self.record_expr_err(self.work.protocols[pi].sat_obligation.clone(), err);
                    continue;
                }
            };
            let ob = self.work.protocols[pi].sat_obligation.clone();
            let spec_target = self.work.protocols[pi].spec_target.clone();
            let proto_name = self.work.protocols[pi].machine.name.clone();
            if self.work.protocols[pi].machine.ensures.is_empty() {
                let clause_id =
                    format!("spec_clause::{spec_target}::protocol::{proto_name}::ensures_empty");
                self.push_vc_detailed(
                    &ob,
                    &clause_id,
                    "async-protocol",
                    "return_ensures_empty",
                    st,
                    &[],
                    "true".to_owned(),
                    true,
                    Vec::new(),
                );
                continue;
            }
            let mut parts = Vec::new();
            let mut err_opt = None;
            for ens in &self.work.protocols[pi].machine.ensures {
                match self.eval_in_state(ens, st, &pextra, None) {
                    Ok(s) => parts.push(s),
                    Err(err) => {
                        err_opt = Some(err);
                        break;
                    }
                }
            }
            if let Some(err) = err_opt {
                self.record_expr_err(ob, err);
                continue;
            }
            if parts.len() == 1 {
                let clause_id =
                    format!("spec_clause::{spec_target}::protocol::{proto_name}::ensures_0");
                self.push_vc_detailed(
                    &ob,
                    &clause_id,
                    "async-protocol",
                    "return_ensures",
                    st,
                    &[],
                    parts[0].clone(),
                    true,
                    Vec::new(),
                );
            } else {
                let concl = format!("(and {})", parts.join(" "));
                let sub_clauses: Vec<LocalizedSubClause> = parts
                    .into_iter()
                    .enumerate()
                    .map(|(ci, part)| LocalizedSubClause {
                        vc_label: format!("return_ensures_clause_{ci}"),
                        clause_id: format!(
                            "spec_clause::{spec_target}::protocol::{proto_name}::ensures_{ci}"
                        ),
                        concl_smt: part,
                    })
                    .collect();
                let merged_clause =
                    format!("spec_clause::{spec_target}::protocol::{proto_name}::ensures");
                self.push_vc_detailed(
                    &ob,
                    &merged_clause,
                    "async-protocol",
                    "return_ensures",
                    st,
                    &[],
                    concl,
                    true,
                    sub_clauses,
                );
            }
        }
    }
}
