//! Stackless LLVM IR lowering for same-task `IntrinsicOp::TryJoin` (`spec/async.md §5.2, §9, §10.1`).
//!
//! Runs two fallible zero-argument closures `fa: () -> A!E` and `fb: () -> B!E`
//! concurrently inside the current task with zero `go` spawns and inline arm frames
//! (when acyclic within the CGU). Preserves an earlier `.ok` result while the sibling
//! completes, cancels and drains the sibling to quiescence on the first observed `.err(e)`
//! or parent cancellation, and drops unstarted closures / undelivered results exactly once.

use super::stackless::build_select_state_layout;
use super::{
    BackendPlaceCx, BodyEmitError, FnEmitter, error_union_arm_llvm_slot,
    error_union_arm_llvm_slot_from_ty, heap_default_align, llvm_storage_ty, llvm_ty,
    tuple_field_llvm_idx,
};
use std::fmt::Write as _;
use zil_ir::body::{BlockId, FnId, Operand, ParamEnv, Place, TyId, TyKind, type_place};

impl<'a> FnEmitter<'a> {
    pub(super) fn emit_stackless_try_join(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 2 {
            return Err(BodyEmitError::new("TryJoin requires exactly 2 arms"));
        }
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type TryJoin dest"))?
            .ty();
        let dest_stor = llvm_storage_ty(self.module, dest_ty)?;
        let Some(TyKind::ErrorUnion {
            ok: pair_ty,
            err: err_ty,
        }) = self.tys().get(dest_ty).cloned()
        else {
            return Err(BodyEmitError::new("TryJoin dest must be (A, B)!E"));
        };
        let Some(TyKind::Tuple(elems)) = self.tys().get(pair_ty).cloned() else {
            return Err(BodyEmitError::new("TryJoin dest ok must be a 2-tuple"));
        };
        if elems.len() != 2 {
            return Err(BodyEmitError::new(
                "TryJoin dest ok tuple must have 2 elements",
            ));
        }
        let err_stor = llvm_storage_ty(self.module, err_ty)?;

        let inline_tj = self.inline_frames.layout(self.fn_id).and_then(|l| {
            let (sel_field, st_lay) = l.select_state_field.get(&self.cur_block_idx)?;
            if st_lay.arms.len() != 2 {
                return None;
            }
            Some((l.frame_ty.clone(), *sel_field, st_lay.clone()))
        });

        struct ArmInfo {
            cl_ty: TyId,
            cl_lt: String,
            res_ty: TyId,
            res_lt: String,
            res_stor: String,
            ok_stor: String,
            csym: String,
            is_susp: bool,
            is_inline: bool,
            uses_wait_node: bool,
            cl_needs_drop: bool,
            res_needs_drop: bool,
        }

        let mut arms_info = Vec::with_capacity(2);
        let mut evaluated_ops = Vec::with_capacity(2);
        let mut fallback_specs = Vec::with_capacity(2);
        for (i, arg) in args.iter().enumerate() {
            let (cl_v, cl_lt, cl_ty_opt) = self.emit_operand(arg)?;
            let cl_ty =
                cl_ty_opt.ok_or_else(|| BodyEmitError::new("TryJoin arm closure missing type"))?;
            let Some(TyKind::Closure { def, args: cargs }) = self.tys().get(cl_ty).cloned() else {
                return Err(BodyEmitError::new("TryJoin arm is not a closure"));
            };
            let c_fn_id = self
                .closure_to_fn
                .get(&def)
                .copied()
                .map(FnId::from_index)
                .ok_or_else(|| BodyEmitError::new("TryJoin arm closure body missing"))?;
            let csym = self.use_fn(c_fn_id).to_owned();
            let is_susp = self
                .stackless_suspends
                .get(c_fn_id.index())
                .copied()
                .unwrap_or(false);
            let is_inline = is_susp
                && inline_tj
                    .as_ref()
                    .and_then(|(_, _, lay)| lay.arms.get(i).and_then(|a| a.frame_idx))
                    .is_some();
            let uses_wait_node = self
                .inline_frames
                .layout(c_fn_id)
                .is_some_and(|l| l.needs_deinit());
            let cdef = self
                .tys()
                .closure(def)
                .ok_or_else(|| BodyEmitError::new("TryJoin arm closure def missing"))?;
            let res_ty = self
                .tys()
                .subst_lookup(cdef.result, cargs)
                .unwrap_or(cdef.result);
            let res_lt = llvm_ty(self.module, res_ty)?;
            let res_stor = llvm_storage_ty(self.module, res_ty)?;
            let ok_stor = llvm_storage_ty(self.module, elems[i])?;
            fallback_specs.push((cl_ty, res_ty, None));
            evaluated_ops.push(cl_v);
            arms_info.push(ArmInfo {
                cl_ty,
                cl_lt,
                res_ty,
                res_lt,
                res_stor,
                ok_stor,
                csym,
                is_susp,
                is_inline,
                uses_wait_node,
                cl_needs_drop: self.tys().needs_cleanup(cl_ty, &ParamEnv::default()),
                res_needs_drop: self.tys().needs_cleanup(res_ty, &ParamEnv::default()),
            });
        }
        let st_lay = if let Some((_, _, ref planned_lay)) = inline_tj {
            planned_lay.clone()
        } else {
            build_select_state_layout(self.module, &fallback_specs)?
        };
        let st_ty = st_lay.st_ty.as_str();
        let over_aligned_st =
            !self.no_heap && st_lay.align > heap_default_align(self.module.target.target.layout());

        // Initialize TryJoin state struct (inline inside `%__frame` or heap fallback).
        if let Some((ref parent_frame_ty, sel_field, _)) = inline_tj {
            let st_p = self.fresh();
            let ph_init = self.fresh();
            let err_init = self.fresh();
            let _ = writeln!(
                self.out,
                "  {st_p} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {sel_field}"
            );
            let _ = writeln!(
                self.out,
                "  {ph_init} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 0"
            );
            let _ = writeln!(self.out, "  store i32 0, ptr {ph_init}");
            let _ = writeln!(
                self.out,
                "  {err_init} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 1"
            );
            let _ = writeln!(self.out, "  store i32 -1, ptr {err_init}");
            for (i, (arm, cl_v)) in arms_info.iter().zip(&evaluated_ops).enumerate() {
                let arm_lay = &st_lay.arms[i];
                let fld = arm_lay.arm_slot;
                let cl_idx = arm_lay.cl_idx;
                let st0_p = self.fresh();
                let cf0_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {st0_p} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 0"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {st0_p}");
                let _ = writeln!(
                    self.out,
                    "  {cf0_p} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 1"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {cf0_p}");
                if arm.is_susp && !arm.is_inline {
                    let fr0_p = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {fr0_p} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 2"
                    );
                    let _ = writeln!(self.out, "  store ptr null, ptr {fr0_p}");
                }
                if arm.cl_lt != "void" {
                    let ep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {ep} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 {cl_idx}"
                    );
                    let _ = writeln!(self.out, "  store {} {cl_v}, ptr {ep}", arm.cl_lt);
                }
            }
            let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
            let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
        } else {
            let sz_p = self.fresh();
            let sz = self.fresh();
            let st_p = self.fresh();
            let oom = self.fresh();
            let _ = writeln!(
                self.out,
                "  {sz_p} = getelementptr {st_ty}, ptr null, i32 1"
            );
            let _ = writeln!(self.out, "  {sz} = ptrtoint ptr {sz_p} to i64");
            if over_aligned_st {
                let _ = writeln!(
                    self.out,
                    "  {st_p} = call ptr @__zil_aligned_alloc(i64 {sz}, i64 {})",
                    st_lay.align
                );
            } else {
                let _ = writeln!(self.out, "  {st_p} = call ptr @calloc(i64 1, i64 {sz})");
            }
            let _ = writeln!(self.out, "  {oom} = icmp eq ptr {st_p}, null");
            let _ = writeln!(
                self.out,
                "  br i1 {oom}, label %__zil_tj_oom_{state_id}, label %__zil_tj_init_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_tj_oom_{state_id}:");
            self.out.push_str("  call void @abort()\n  unreachable\n");
            let _ = writeln!(self.out, "__zil_tj_init_{state_id}:");
            let err_init = self.fresh();
            let _ = writeln!(
                self.out,
                "  {err_init} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 1"
            );
            let _ = writeln!(self.out, "  store i32 -1, ptr {err_init}");
            for (i, (arm, cl_v)) in arms_info.iter().zip(&evaluated_ops).enumerate() {
                if arm.cl_lt != "void" {
                    let ep = self.fresh();
                    let arm_lay = &st_lay.arms[i];
                    let fld = arm_lay.arm_slot;
                    let cl_idx = arm_lay.cl_idx;
                    let _ = writeln!(
                        self.out,
                        "  {ep} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 {cl_idx}"
                    );
                    let _ = writeln!(self.out, "  store {} {cl_v}, ptr {ep}", arm.cl_lt);
                }
            }
            let _ = writeln!(self.out, "  store ptr {st_p}, ptr %__ch_ptr");
            let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
            let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
        }

        // --- Resume entry point ---
        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let r_st = self.fresh();
        let phase_p = self.fresh();
        let err_p = self.fresh();
        if let Some((ref parent_frame_ty, sel_field, _)) = inline_tj {
            let _ = writeln!(
                self.out,
                "  {r_st} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {sel_field}"
            );
        } else {
            let _ = writeln!(self.out, "  {r_st} = load ptr, ptr %__ch_ptr");
        }
        let _ = writeln!(
            self.out,
            "  {phase_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 0"
        );
        let _ = writeln!(
            self.out,
            "  {err_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 1"
        );

        // Check parent cancellation when joining (phase == 0) or draining after first error (phase == 1).
        if cancel.is_some() {
            let ph0 = self.fresh();
            let is_join = self.fresh();
            let c = self.fresh();
            let is_c = self.fresh();
            let do_pc = self.fresh();
            let _ = writeln!(self.out, "  {ph0} = load i32, ptr {phase_p}");
            let _ = writeln!(self.out, "  {is_join} = icmp ult i32 {ph0}, 2");
            let _ = writeln!(
                self.out,
                "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c} = icmp ne i32 {c}, 0");
            let _ = writeln!(self.out, "  {do_pc} = and i1 {is_join}, {is_c}");
            let _ = writeln!(
                self.out,
                "  br i1 {do_pc}, label %__zil_tj_pc_{state_id}, label %__zil_tj_disp_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_tj_pc_{state_id}:");
            let _ = writeln!(self.out, "  store i32 2, ptr {phase_p}");
            for arm_lay in st_lay.arms.iter().take(2) {
                let fld = arm_lay.arm_slot;
                let cf_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cf_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 1"
                );
                let _ = writeln!(
                    self.out,
                    "  store atomic i32 1, ptr {cf_p} release, align 4"
                );
            }
            let _ = writeln!(self.out, "  br label %__zil_tj_disp_{state_id}");
            let _ = writeln!(self.out, "__zil_tj_disp_{state_id}:");
        }

        let ph_disp = self.fresh();
        let still_joining = self.fresh();
        let _ = writeln!(self.out, "  {ph_disp} = load i32, ptr {phase_p}");
        let _ = writeln!(self.out, "  {still_joining} = icmp eq i32 {ph_disp}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {still_joining}, label %__zil_tj_join_{state_id}_0, label %__zil_tj_drain_{state_id}_0"
        );

        // --- Phase 0: Advance both arms in source order ---
        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let res_idx = arm_lay.res_idx;
            let cl_idx = arm_lay.cl_idx;
            let sib_fld = st_lay.arms[1 - i].arm_slot;
            let next_join_lbl = if i == 0 {
                format!("__zil_tj_join_{state_id}_1")
            } else {
                format!("__zil_tj_join_end_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_tj_join_{state_id}_{i}:");
            let ast_p = self.fresh();
            let acf_p = self.fresh();
            let afr_p = self.fresh();
            let ars_p = self.fresh();
            let aen_p = self.fresh();
            let ast = self.fresh();
            let _ = writeln!(
                self.out,
                "  {ast_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 0"
            );
            let _ = writeln!(
                self.out,
                "  {acf_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 1"
            );
            if !arm.is_inline {
                let _ = writeln!(
                    self.out,
                    "  {afr_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 2"
                );
            }
            let _ = writeln!(
                self.out,
                "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {res_idx}"
            );
            let _ = writeln!(
                self.out,
                "  {aen_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {cl_idx}"
            );
            let _ = writeln!(self.out, "  {ast} = load i32, ptr {ast_p}");

            if arm.is_susp {
                let _ = writeln!(
                    self.out,
                    "  switch i32 {ast}, label %{next_join_lbl} [ i32 0, label %__zil_tj_jstart_{state_id}_{i} i32 1, label %__zil_tj_jpoll_{state_id}_{i} ]"
                );
                let _ = writeln!(self.out, "__zil_tj_jstart_{state_id}_{i}:");
                if arm.is_inline {
                    let frame_idx = arm_lay.frame_idx.ok_or_else(|| {
                        BodyEmitError::new("TryJoin inline arm missing frame_idx")
                    })?;
                    let nf = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {nf} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {frame_idx}"
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_init_{}(ptr {nf}, ptr {aen_p})",
                        arm.csym
                    );
                } else {
                    let nf = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {nf} = call ptr @__zil_frame_new_{}(ptr {aen_p})",
                        arm.csym
                    );
                    let _ = writeln!(self.out, "  store ptr {nf}, ptr {afr_p}");
                }
                let _ = writeln!(self.out, "  store i32 1, ptr {ast_p}");
                let _ = writeln!(self.out, "  br label %__zil_tj_jpoll_{state_id}_{i}");

                let _ = writeln!(self.out, "__zil_tj_jpoll_{state_id}_{i}:");
                let f = self.fresh();
                let pst = self.fresh();
                if arm.is_inline {
                    let frame_idx = arm_lay.frame_idx.ok_or_else(|| {
                        BodyEmitError::new("TryJoin inline arm missing frame_idx")
                    })?;
                    let _ = writeln!(
                        self.out,
                        "  {f} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {frame_idx}"
                    );
                } else {
                    let _ = writeln!(self.out, "  {f} = load ptr, ptr {afr_p}");
                }
                let _ = writeln!(
                    self.out,
                    "  {pst} = call i32 @__zil_frame_poll_{}(ptr {f}, ptr {ars_p}, ptr {acf_p})",
                    arm.csym
                );
                let _ = writeln!(
                    self.out,
                    "  switch i32 {pst}, label %__zil_tj_jcanc_{state_id}_{i} [ i32 0, label %__zil_tj_jrdy_{state_id}_{i} i32 1, label %{next_join_lbl} ]"
                );

                let _ = writeln!(self.out, "__zil_tj_jcanc_{state_id}_{i}:");
                if arm.is_inline {
                    if arm.uses_wait_node {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_frame_deinit_{}(ptr {f})",
                            arm.csym
                        );
                    }
                } else {
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_drop_{}(ptr {f})",
                        arm.csym
                    );
                    let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
                }
                let _ = writeln!(self.out, "  store i32 4, ptr {ast_p}");
                let _ = writeln!(self.out, "  store i32 2, ptr {phase_p}");
                let scf = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {scf} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {sib_fld}, i32 1"
                );
                let _ = writeln!(self.out, "  store atomic i32 1, ptr {scf} release, align 4");
                let _ = writeln!(self.out, "  br label %__zil_tj_drain_{state_id}_0");

                let _ = writeln!(self.out, "__zil_tj_jrdy_{state_id}_{i}:");
                if arm.is_inline {
                    if arm.uses_wait_node {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_frame_deinit_{}(ptr {f})",
                            arm.csym
                        );
                    }
                } else {
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_drop_{}(ptr {f})",
                        arm.csym
                    );
                    let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
                }
            } else {
                // Direct (non-suspending) arm: completes immediately on first start!
                let is_unstarted = self.fresh();
                let _ = writeln!(self.out, "  {is_unstarted} = icmp eq i32 {ast}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_unstarted}, label %__zil_tj_drun_{state_id}_{i}, label %{next_join_lbl}"
                );
                let _ = writeln!(self.out, "__zil_tj_drun_{state_id}_{i}:");
                let rv = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {rv} = call {} @{}(ptr {aen_p})",
                    arm.res_lt, arm.csym
                );
                let _ = writeln!(self.out, "  store {} {rv}, ptr {ars_p}", arm.res_lt);
            }

            // Inspect `ErrorUnion` tag (`i1`: 1 = ok, 0 = err) on `ars_p`.
            let tag_p = self.fresh();
            let is_ok = self.fresh();
            let _ = writeln!(
                self.out,
                "  {tag_p} = getelementptr inbounds {}, ptr {ars_p}, i32 0, i32 0",
                arm.res_stor
            );
            let _ = writeln!(self.out, "  {is_ok} = load i1, ptr {tag_p}");
            let _ = writeln!(
                self.out,
                "  br i1 {is_ok}, label %__zil_tj_jok_{state_id}_{i}, label %__zil_tj_jerr_{state_id}_{i}"
            );

            let _ = writeln!(self.out, "__zil_tj_jok_{state_id}_{i}:");
            let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_join_lbl}");

            let _ = writeln!(self.out, "__zil_tj_jerr_{state_id}_{i}:");
            let _ = writeln!(self.out, "  store i32 3, ptr {ast_p}");
            let _ = writeln!(self.out, "  store i32 {i}, ptr {err_p}");
            let _ = writeln!(self.out, "  store i32 1, ptr {phase_p}");
            let scf = self.fresh();
            let _ = writeln!(
                self.out,
                "  {scf} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {sib_fld}, i32 1"
            );
            let _ = writeln!(self.out, "  store atomic i32 1, ptr {scf} release, align 4");
            let _ = writeln!(self.out, "  br label %__zil_tj_drain_{state_id}_0");
        }

        // End of Phase 0 pass: check whether BOTH arms completed `.ok` (`status == 2`).
        let _ = writeln!(self.out, "__zil_tj_join_end_{state_id}:");
        let s0_p = self.fresh();
        let s1_p = self.fresh();
        let s0 = self.fresh();
        let s1 = self.fresh();
        let ok0 = self.fresh();
        let ok1 = self.fresh();
        let both_ok = self.fresh();
        let arm0_slot = st_lay.arms[0].arm_slot;
        let arm1_slot = st_lay.arms[1].arm_slot;
        let arm0_res_idx = st_lay.arms[0].res_idx;
        let arm1_res_idx = st_lay.arms[1].res_idx;
        let _ = writeln!(
            self.out,
            "  {s0_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm0_slot}, i32 0"
        );
        let _ = writeln!(
            self.out,
            "  {s1_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm1_slot}, i32 0"
        );
        let _ = writeln!(self.out, "  {s0} = load i32, ptr {s0_p}");
        let _ = writeln!(self.out, "  {s1} = load i32, ptr {s1_p}");
        let _ = writeln!(self.out, "  {ok0} = icmp eq i32 {s0}, 2");
        let _ = writeln!(self.out, "  {ok1} = icmp eq i32 {s1}, 2");
        let _ = writeln!(self.out, "  {both_ok} = and i1 {ok0}, {ok1}");
        let _ = writeln!(
            self.out,
            "  br i1 {both_ok}, label %__zil_tj_both_ok_{state_id}, label %__zil_tj_pend_{state_id}"
        );
        let _ = writeln!(self.out, "__zil_tj_both_ok_{state_id}:");
        let _ = writeln!(self.out, "  store i32 3, ptr {phase_p}");
        let _ = writeln!(self.out, "  br label %__zil_tj_finish_{state_id}");
        let _ = writeln!(self.out, "__zil_tj_pend_{state_id}:");
        self.emit_stackless_ret_pending();

        // --- Phase 1 / Phase 2: Drain all running arms to quiescence ---
        let any_slot = self.alloc_entry("i1");
        let _ = writeln!(self.out, "__zil_tj_drain_{state_id}_0:");
        let _ = writeln!(self.out, "  store i1 false, ptr {any_slot}");
        let _ = writeln!(self.out, "  br label %__zil_tj_darm_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let res_idx = arm_lay.res_idx;
            let next_drain = if i == 0 {
                format!("__zil_tj_darm_{state_id}_1")
            } else {
                format!("__zil_tj_drain_chk_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_tj_darm_{state_id}_{i}:");
            if !arm.is_susp {
                let _ = writeln!(self.out, "  br label %{next_drain}");
                continue;
            }
            let ast_p = self.fresh();
            let acf_p = self.fresh();
            let afr_p = self.fresh();
            let ars_p = self.fresh();
            let ast = self.fresh();
            let is_run = self.fresh();
            let _ = writeln!(
                self.out,
                "  {ast_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 0"
            );
            let _ = writeln!(
                self.out,
                "  {acf_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 1"
            );
            if !arm.is_inline {
                let _ = writeln!(
                    self.out,
                    "  {afr_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 2"
                );
            }
            let _ = writeln!(
                self.out,
                "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {res_idx}"
            );
            let _ = writeln!(self.out, "  {ast} = load i32, ptr {ast_p}");
            let _ = writeln!(self.out, "  {is_run} = icmp eq i32 {ast}, 1");
            let _ = writeln!(
                self.out,
                "  br i1 {is_run}, label %__zil_tj_dpoll_{state_id}_{i}, label %{next_drain}"
            );

            let _ = writeln!(self.out, "__zil_tj_dpoll_{state_id}_{i}:");
            let _ = writeln!(
                self.out,
                "  store atomic i32 1, ptr {acf_p} release, align 4"
            );
            let f = self.fresh();
            let pst = self.fresh();
            if arm.is_inline {
                let frame_idx = arm_lay
                    .frame_idx
                    .ok_or_else(|| BodyEmitError::new("TryJoin inline arm missing frame_idx"))?;
                let _ = writeln!(
                    self.out,
                    "  {f} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {frame_idx}"
                );
            } else {
                let _ = writeln!(self.out, "  {f} = load ptr, ptr {afr_p}");
            }
            let _ = writeln!(
                self.out,
                "  {pst} = call i32 @__zil_frame_poll_{}(ptr {f}, ptr {ars_p}, ptr {acf_p})",
                arm.csym
            );
            let _ = writeln!(
                self.out,
                "  switch i32 {pst}, label %__zil_tj_dcanc_{state_id}_{i} [ i32 0, label %__zil_tj_drdy_{state_id}_{i} i32 1, label %__zil_tj_dpend_{state_id}_{i} ]"
            );

            let _ = writeln!(self.out, "__zil_tj_dpend_{state_id}_{i}:");
            let _ = writeln!(self.out, "  store i1 true, ptr {any_slot}");
            let _ = writeln!(self.out, "  br label %{next_drain}");

            let _ = writeln!(self.out, "__zil_tj_drdy_{state_id}_{i}:");
            if arm.is_inline {
                if arm.uses_wait_node {
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_deinit_{}(ptr {f})",
                        arm.csym
                    );
                }
            } else {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_drop_{}(ptr {f})",
                    arm.csym
                );
                let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
            }
            // Raced to completion while draining -> status = 2 (cleanup pass will drop `ars_p`).
            let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_drain}");

            let _ = writeln!(self.out, "__zil_tj_dcanc_{state_id}_{i}:");
            if arm.is_inline {
                if arm.uses_wait_node {
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_deinit_{}(ptr {f})",
                        arm.csym
                    );
                }
            } else {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_drop_{}(ptr {f})",
                    arm.csym
                );
                let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
            }
            let _ = writeln!(self.out, "  store i32 4, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_drain}");
        }

        let _ = writeln!(self.out, "__zil_tj_drain_chk_{state_id}:");
        let any_still = self.fresh();
        let _ = writeln!(self.out, "  {any_still} = load i1, ptr {any_slot}");
        let _ = writeln!(
            self.out,
            "  br i1 {any_still}, label %__zil_tj_drain_pd_{state_id}, label %__zil_tj_clean_{state_id}_0"
        );
        let _ = writeln!(self.out, "__zil_tj_drain_pd_{state_id}:");
        self.emit_stackless_ret_pending();

        // --- Quiescent cleanup (phase == 1 err or phase == 2 parent cancel) ---
        let ph_clean = self.fresh();
        let _ = writeln!(self.out, "__zil_tj_clean_{state_id}_0:");
        let _ = writeln!(self.out, "  {ph_clean} = load i32, ptr {phase_p}");
        let _ = writeln!(self.out, "  br label %__zil_tj_cl_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let cl_idx = arm_lay.cl_idx;
            let res_idx = arm_lay.res_idx;
            let next_cl = if i == 0 {
                format!("__zil_tj_cl_{state_id}_1")
            } else {
                format!("__zil_tj_finish_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_tj_cl_{state_id}_{i}:");
            if !arm.cl_needs_drop && !arm.res_needs_drop {
                let _ = writeln!(self.out, "  br label %{next_cl}");
                continue;
            }
            let ast_p = self.fresh();
            let ast = self.fresh();
            let _ = writeln!(
                self.out,
                "  {ast_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 0"
            );
            let _ = writeln!(self.out, "  {ast} = load i32, ptr {ast_p}");

            if arm.cl_needs_drop {
                let is_unstarted = self.fresh();
                let after_cl_drop = if arm.res_needs_drop {
                    format!("__zil_tj_cl_reschk_{state_id}_{i}")
                } else {
                    next_cl.clone()
                };
                let _ = writeln!(self.out, "  {is_unstarted} = icmp eq i32 {ast}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_unstarted}, label %__zil_tj_cl_env_{state_id}_{i}, label %{after_cl_drop}"
                );
                let _ = writeln!(self.out, "__zil_tj_cl_env_{state_id}_{i}:");
                let aen_p = self.fresh();
                let cl_dtor = self.use_slot_dtor(arm.cl_ty);
                let _ = writeln!(
                    self.out,
                    "  {aen_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {cl_idx}"
                );
                let _ = writeln!(self.out, "  call void @{cl_dtor}(ptr {aen_p})");
                let _ = writeln!(self.out, "  br label %{next_cl}");
                if arm.res_needs_drop {
                    let _ = writeln!(self.out, "{after_cl_drop}:");
                }
            }
            if arm.res_needs_drop {
                // Drop `ars_p` if `ast == 2` (earlier `.ok` or raced-during-drain) OR
                // `(ph_clean == 2 && ast == 3)` (parent cancelled after error).
                let is_s2 = self.fresh();
                let is_s3 = self.fresh();
                let is_pc = self.fresh();
                let drop_s3 = self.fresh();
                let drop_cond = self.fresh();
                let _ = writeln!(self.out, "  {is_s2} = icmp eq i32 {ast}, 2");
                let _ = writeln!(self.out, "  {is_s3} = icmp eq i32 {ast}, 3");
                let _ = writeln!(self.out, "  {is_pc} = icmp eq i32 {ph_clean}, 2");
                let _ = writeln!(self.out, "  {drop_s3} = and i1 {is_pc}, {is_s3}");
                let _ = writeln!(self.out, "  {drop_cond} = or i1 {is_s2}, {drop_s3}");
                let _ = writeln!(
                    self.out,
                    "  br i1 {drop_cond}, label %__zil_tj_cl_res_{state_id}_{i}, label %{next_cl}"
                );
                let _ = writeln!(self.out, "__zil_tj_cl_res_{state_id}_{i}:");
                let ars_p = self.fresh();
                let res_dtor = self.use_slot_dtor(arm.res_ty);
                let _ = writeln!(
                    self.out,
                    "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {res_idx}"
                );
                let _ = writeln!(self.out, "  call void @{res_dtor}(ptr {ars_p})");
                let _ = writeln!(self.out, "  br label %{next_cl}");
            }
        }

        // --- Finish: phase 2 (parent cancel), phase 3 (both ok), or phase 1 (first err) ---
        let _ = writeln!(self.out, "__zil_tj_finish_{state_id}:");
        let ph_fin = self.fresh();
        let _ = writeln!(self.out, "  {ph_fin} = load i32, ptr {phase_p}");
        let _ = writeln!(
            self.out,
            "  switch i32 {ph_fin}, label %__zil_tj_ferr_{state_id} [ i32 2, label %__zil_tj_fpc_{state_id} i32 3, label %__zil_tj_fok_{state_id} ]"
        );

        let free_fn = if over_aligned_st {
            "@__zil_aligned_free"
        } else {
            "@free"
        };

        // Parent-cancelled exit.
        let _ = writeln!(self.out, "__zil_tj_fpc_{state_id}:");
        if inline_tj.is_none() {
            let _ = writeln!(self.out, "  call void {free_fn}(ptr {r_st})");
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        self.emit_stackless_cancel_jump(cancel);

        // Both-ok exit: dest = { i1 1, ..., { arm0.res.ok, arm1.res.ok }, ... }.
        let dest_ok_slot = error_union_arm_llvm_slot(self.module, pair_ty, err_ty, true)?;
        let dest_err_slot = error_union_arm_llvm_slot(self.module, pair_ty, err_ty, false)?;
        let arm0_ok_slot =
            error_union_arm_llvm_slot_from_ty(self.module, arms_info[0].res_ty, true)?;
        let arm1_ok_slot =
            error_union_arm_llvm_slot_from_ty(self.module, arms_info[1].res_ty, true)?;
        let arm0_err_slot =
            error_union_arm_llvm_slot_from_ty(self.module, arms_info[0].res_ty, false)?;
        let arm1_err_slot =
            error_union_arm_llvm_slot_from_ty(self.module, arms_info[1].res_ty, false)?;
        let tup_idx0 = tuple_field_llvm_idx(self.module, &elems, 0)?;
        let tup_idx1 = tuple_field_llvm_idx(self.module, &elems, 1)?;
        let _ = writeln!(self.out, "__zil_tj_fok_{state_id}:");
        let (d_ptr_ok, _) = self.emit_place_ptr(dest)?;
        let tag_ok_p = self.fresh();
        let a_src_p = self.fresh();
        let b_src_p = self.fresh();
        let a_val = self.fresh();
        let b_val = self.fresh();
        let a_dst_p = self.fresh();
        let b_dst_p = self.fresh();
        let _ = writeln!(
            self.out,
            "  {tag_ok_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr_ok}, i32 0, i32 0"
        );
        let _ = writeln!(self.out, "  store i1 1, ptr {tag_ok_p}");
        let _ = writeln!(
            self.out,
            "  {a_src_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm0_slot}, i32 {arm0_res_idx}, i32 {arm0_ok_slot}"
        );
        let _ = writeln!(
            self.out,
            "  {b_src_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm1_slot}, i32 {arm1_res_idx}, i32 {arm1_ok_slot}"
        );
        let _ = writeln!(
            self.out,
            "  {a_val} = load {}, ptr {a_src_p}",
            arms_info[0].ok_stor
        );
        let _ = writeln!(
            self.out,
            "  {b_val} = load {}, ptr {b_src_p}",
            arms_info[1].ok_stor
        );
        let _ = writeln!(
            self.out,
            "  {a_dst_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr_ok}, i32 0, i32 {dest_ok_slot}, i32 {tup_idx0}"
        );
        let _ = writeln!(
            self.out,
            "  {b_dst_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr_ok}, i32 0, i32 {dest_ok_slot}, i32 {tup_idx1}"
        );
        let _ = writeln!(
            self.out,
            "  store {} {a_val}, ptr {a_dst_p}",
            arms_info[0].ok_stor
        );
        let _ = writeln!(
            self.out,
            "  store {} {b_val}, ptr {b_dst_p}",
            arms_info[1].ok_stor
        );
        if inline_tj.is_none() {
            let _ = writeln!(self.out, "  call void {free_fn}(ptr {r_st})");
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        let _ = writeln!(self.out, "  br label %bb{}", target.0);

        // First-error exit: dest = { i1 0, ..., arm[err_arm].res.err }.
        let _ = writeln!(self.out, "__zil_tj_ferr_{state_id}:");
        let (d_ptr_err, _) = self.emit_place_ptr(dest)?;
        let tag_err_p = self.fresh();
        let err_arm_v = self.fresh();
        let is_e0 = self.fresh();
        let e0_p = self.fresh();
        let e1_p = self.fresh();
        let e_src_p = self.fresh();
        let e_val = self.fresh();
        let e_dst_p = self.fresh();
        let _ = writeln!(
            self.out,
            "  {tag_err_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr_err}, i32 0, i32 0"
        );
        let _ = writeln!(self.out, "  store i1 0, ptr {tag_err_p}");
        let _ = writeln!(self.out, "  {err_arm_v} = load i32, ptr {err_p}");
        let _ = writeln!(self.out, "  {is_e0} = icmp eq i32 {err_arm_v}, 0");
        let _ = writeln!(
            self.out,
            "  {e0_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm0_slot}, i32 {arm0_res_idx}, i32 {arm0_err_slot}"
        );
        let _ = writeln!(
            self.out,
            "  {e1_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {arm1_slot}, i32 {arm1_res_idx}, i32 {arm1_err_slot}"
        );
        let _ = writeln!(
            self.out,
            "  {e_src_p} = select i1 {is_e0}, ptr {e0_p}, ptr {e1_p}"
        );
        let _ = writeln!(self.out, "  {e_val} = load {err_stor}, ptr {e_src_p}");
        let _ = writeln!(
            self.out,
            "  {e_dst_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr_err}, i32 0, i32 {dest_err_slot}"
        );
        let _ = writeln!(self.out, "  store {err_stor} {e_val}, ptr {e_dst_p}");
        if inline_tj.is_none() {
            let _ = writeln!(self.out, "  call void {free_fn}(ptr {r_st})");
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        let _ = writeln!(self.out, "  br label %bb{}", target.0);

        Ok(())
    }
}
