use super::*;

impl<'a> FnEmitter<'a> {
    pub(super) fn emit_async_and_reg_intrinsic(
        &mut self,
        op: IntrinsicOp,
        args: &[Operand],
        d_ptr: &str,
        d_ty: TyId,
    ) -> Result<(), BodyEmitError> {
        match op {
            IntrinsicOp::TaskYield => {
                let tid = self.tmp;
                self.tmp += 1;
                let f = self.fresh();
                let f_null = self.fresh();
                let st = self.fresh();
                let cur_st = self.fresh();
                let is_cl = self.fresh();
                let next_st = self.fresh();
                let cctx = self.fresh();
                let l_have = format!("ty_have_{tid}");
                let l_ok = format!("ty_ok_{tid}");
                let l_ab = format!("ty_ab_{tid}");
                let _ = writeln!(self.out, "  {f} = load ptr, ptr @__zil_current_task");
                let _ = writeln!(self.out, "  {f_null} = icmp eq ptr {f}, null");
                let _ = writeln!(self.out, "  br i1 {f_null}, label %{l_ab}, label %{l_have}");
                let _ = writeln!(self.out, "{l_have}:");
                let _ = writeln!(
                    self.out,
                    "  {st} = getelementptr inbounds %__zil_task_hdr, ptr {f}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {cur_st} = load i32, ptr {st}");
                let _ = writeln!(self.out, "  {is_cl} = icmp eq i32 {cur_st}, 4");
                let _ = writeln!(self.out, "  {next_st} = select i1 {is_cl}, i32 4, i32 1");
                let _ = writeln!(self.out, "  store i32 {next_st}, ptr {st}");
                let _ = writeln!(
                    self.out,
                    "  {cctx} = getelementptr inbounds %__zil_task_hdr, ptr {f}, i32 0, i32 2"
                );
                if self.is_windows {
                    let cfib = self.fresh();
                    let _ = writeln!(self.out, "  {cfib} = load ptr, ptr {cctx}");
                    let _ = writeln!(self.out, "  call void @SwitchToFiber(ptr {cfib})");
                    let _ = writeln!(self.out, "  br label %{l_ok}");
                } else {
                    let wctx = self.fresh();
                    let sc_rc = self.fresh();
                    let sc_ok = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {wctx} = getelementptr inbounds %__zil_task_hdr, ptr {f}, i32 0, i32 3"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {sc_rc} = call i32 @swapcontext(ptr {wctx}, ptr {cctx})"
                    );
                    let _ = writeln!(self.out, "  {sc_ok} = icmp eq i32 {sc_rc}, 0");
                    let _ = writeln!(self.out, "  br i1 {sc_ok}, label %{l_ok}, label %{l_ab}");
                }
                let _ = writeln!(self.out, "{l_ab}:");
                let _ = writeln!(self.out, "  call void @abort()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{l_ok}:");
                Ok(())
            }
            IntrinsicOp::TaskCreate | IntrinsicOp::TaskStart => {
                if args.is_empty() {
                    return Err(BodyEmitError::new(
                        "TaskCreate/TaskStart missing worker argument",
                    ));
                }
                let (wfn_v, _, _) = self.emit_operand(&args[0])?;
                let mut arg_vals: Vec<(String, String, String, Option<TyId>)> =
                    Vec::with_capacity(args.len() - 1);
                for a in &args[1..] {
                    let (v, lt, aty) = self.emit_operand(a)?;
                    let st = if let Some(tid) = aty {
                        llvm_storage_ty(self.tys(), tid)?
                    } else if lt == "void" {
                        "i8".to_string()
                    } else {
                        lt.clone()
                    };
                    arg_vals.push((v, lt, st, aty));
                }
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                let (task_res_ty, task_err_ty) = if matches!(op, IntrinsicOp::TaskStart) {
                    match self.tys().get(d_ty) {
                        Some(TyKind::Managed(inner)) => match self.tys().get(*inner) {
                            Some(TyKind::Opaque(OpaqueTy::Task { result, .. })) => (*result, None),
                            _ => {
                                return Err(BodyEmitError::new("TaskStart inner is not Task"));
                            }
                        },
                        _ => return Err(BodyEmitError::new("TaskStart dest is not Managed")),
                    }
                } else {
                    match self.tys().get(d_ty) {
                        Some(TyKind::ErrorUnion { ok, err }) => match self.tys().get(*ok) {
                            Some(TyKind::Managed(inner)) => match self.tys().get(*inner) {
                                Some(TyKind::Opaque(OpaqueTy::Task { result, .. })) => {
                                    (*result, Some(*err))
                                }
                                _ => {
                                    return Err(BodyEmitError::new(
                                        "TaskCreate ok inner is not Task",
                                    ));
                                }
                            },
                            _ => return Err(BodyEmitError::new("TaskCreate ok is not Managed")),
                        },
                        _ => return Err(BodyEmitError::new("TaskCreate dest is not ErrorUnion")),
                    }
                };
                let res_llvm = llvm_ty(self.tys(), task_res_ty)?;
                let res_stor = llvm_storage_ty(self.tys(), task_res_ty)?;

                let mut frame_fields = vec![
                    "%__zil_task_hdr".to_string(),
                    res_stor.clone(),
                    "ptr".to_string(),
                ];
                for (_, _, st, _) in &arg_vals {
                    frame_fields.push(st.clone());
                }
                let frame_ty = format!("{{ {} }}", frame_fields.join(", "));
                let tid = self.tmp;
                self.tmp += 1;
                let tramp_sym = format!("__zil_task_entry_f{}_{tid}", self.fn_id.0);

                // Emit worker trampoline into extra_defs.
                if self.is_windows {
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{tramp_sym}(ptr %frame) {{"
                    );
                    self.extra_defs.push_str("entry:\n");
                } else {
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{tramp_sym}(i32 %lo, i32 %hi) {{"
                    );
                    self.extra_defs.push_str("entry:\n");
                    self.extra_defs.push_str("  %lo64 = zext i32 %lo to i64\n");
                    self.extra_defs.push_str("  %hi64 = zext i32 %hi to i64\n");
                    self.extra_defs.push_str("  %hi_sh = shl i64 %hi64, 32\n");
                    self.extra_defs.push_str("  %addr = or i64 %hi_sh, %lo64\n");
                    self.extra_defs
                        .push_str("  %frame = inttoptr i64 %addr to ptr\n");
                }
                let _ = writeln!(
                    self.extra_defs,
                    "  %fn_slot = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 2"
                );
                self.extra_defs
                    .push_str("  %wfn = load ptr, ptr %fn_slot\n");
                let mut call_args = Vec::new();
                for (i, (_, lt, _, _)) in arg_vals.iter().enumerate() {
                    if lt != "void" {
                        let slot_idx = 3 + i;
                        let _ = writeln!(
                            self.extra_defs,
                            "  %ap{i} = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 {slot_idx}"
                        );
                        let _ = writeln!(self.extra_defs, "  %av{i} = load {lt}, ptr %ap{i}");
                        call_args.push(format!("{lt} %av{i}"));
                    }
                }
                self.extra_defs
                    .push_str("  store i1 false, ptr @__zil_task_cancel_trap\n");
                if res_llvm == "void" {
                    let _ = writeln!(
                        self.extra_defs,
                        "  call void %wfn({})",
                        call_args.join(", ")
                    );
                } else {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rv = call {res_llvm} %wfn({})",
                        call_args.join(", ")
                    );
                }
                self.extra_defs.push_str(
                    "  %st_slot = getelementptr inbounds %__zil_task_hdr, ptr %frame, i32 0, i32 0\n",
                );
                self.extra_defs
                    .push_str("  %end_st = load i32, ptr %st_slot\n");
                self.extra_defs
                    .push_str("  %was_canc = icmp eq i32 %end_st, 4\n");
                self.extra_defs
                    .push_str("  br i1 %was_canc, label %done_canc, label %done_ok\n");
                self.extra_defs.push_str("done_ok:\n");
                if res_llvm != "void" {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rslot = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 1"
                    );
                    let _ = writeln!(self.extra_defs, "  store {res_llvm} %rv, ptr %rslot");
                }
                self.extra_defs.push_str("  store i32 2, ptr %st_slot\n");
                self.extra_defs.push_str("  br label %swap_back\n");
                self.extra_defs.push_str("done_canc:\n");
                if res_llvm != "void" {
                    let saved_len = self.out.len();
                    let res = self.emit_drop_ptr("%canc_rslot", task_res_ty);
                    let drop_res_ir = self.out.split_off(saved_len);
                    res?;
                    if !drop_res_ir.is_empty() {
                        self.extra_defs
                            .push_str("  %canc_trapped = load i1, ptr @__zil_task_cancel_trap\n");
                        self.extra_defs
                            .push_str("  store i1 false, ptr @__zil_task_cancel_trap\n");
                        self.extra_defs.push_str(
                            "  br i1 %canc_trapped, label %done_canc_finish, label %done_canc_drop\n",
                        );
                        self.extra_defs.push_str("done_canc_drop:\n");
                        let _ = writeln!(
                            self.extra_defs,
                            "  %canc_rslot = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 1"
                        );
                        let _ =
                            writeln!(self.extra_defs, "  store {res_llvm} %rv, ptr %canc_rslot");
                        self.extra_defs.push_str(&drop_res_ir);
                        self.extra_defs.push_str("  br label %done_canc_finish\n");
                        self.extra_defs.push_str("done_canc_finish:\n");
                    }
                }
                self.extra_defs.push_str("  store i32 5, ptr %st_slot\n");
                self.extra_defs.push_str("  br label %swap_back\n");
                self.extra_defs.push_str("swap_back:\n");
                self.extra_defs.push_str(
                    "  %cctx = getelementptr inbounds %__zil_task_hdr, ptr %frame, i32 0, i32 2\n",
                );
                if self.is_windows {
                    self.extra_defs.push_str("  %cfib = load ptr, ptr %cctx\n");
                    self.extra_defs
                        .push_str("  call void @SwitchToFiber(ptr %cfib)\n");
                    self.extra_defs.push_str("  call void @abort()\n");
                    self.extra_defs.push_str("  unreachable\n}\n");
                } else {
                    self.extra_defs.push_str(
                        "  %wctx = getelementptr inbounds %__zil_task_hdr, ptr %frame, i32 0, i32 3\n",
                    );
                    self.extra_defs
                        .push_str("  %sc_rc = call i32 @swapcontext(ptr %wctx, ptr %cctx)\n");
                    self.extra_defs
                        .push_str("  %sc_ok = icmp eq i32 %sc_rc, 0\n");
                    self.extra_defs
                        .push_str("  br i1 %sc_ok, label %swap_ok, label %swap_ab\n");
                    self.extra_defs.push_str("swap_ab:\n");
                    self.extra_defs.push_str("  call void @abort()\n");
                    self.extra_defs.push_str("  unreachable\n");
                    self.extra_defs.push_str("swap_ok:\n");
                    self.extra_defs.push_str("  ret void\n}\n");
                }

                // Optionally emit drop_args helper for tasks cancelled before start.
                let mut drop_args_body = String::new();
                for (i, (_, lt, _, aty)) in arg_vals.iter().enumerate().rev() {
                    if lt != "void"
                        && let Some(arg_ty) = *aty
                    {
                        let slot_idx = 3 + i;
                        let ap = format!("%da_p{i}");
                        let saved_len = self.out.len();
                        let res = self.emit_drop_ptr(&ap, arg_ty);
                        let one_drop = self.out.split_off(saved_len);
                        res?;
                        if !one_drop.is_empty() {
                            let _ = writeln!(
                                drop_args_body,
                                "  {ap} = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 {slot_idx}"
                            );
                            drop_args_body.push_str(&one_drop);
                        }
                    }
                }
                let drop_args_sym = if !drop_args_body.is_empty() {
                    let sym = format!("__zil_task_drop_args_f{}_{tid}", self.fn_id.0);
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{sym}(ptr %frame) {{"
                    );
                    self.extra_defs.push_str("entry:\n");
                    self.extra_defs.push_str(&drop_args_body);
                    self.extra_defs.push_str("  ret void\n}\n");
                    Some(sym)
                } else {
                    None
                };

                // Allocate single frame via calloc(1, sizeof(frame_ty)).
                let sz_ptr = self.fresh();
                let sz_i64 = self.fresh();
                let frame = self.fresh();
                let is_null = self.fresh();
                let fail_lbl = format!("tc_fail_{tid}");
                let ok_lbl = format!("tc_ok_{tid}");
                let done_lbl = format!("tc_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {frame_ty}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz_i64} = ptrtoint ptr {sz_ptr} to i64");
                let _ = writeln!(
                    self.out,
                    "  {frame} = call ptr @calloc(i64 1, i64 {sz_i64})"
                );
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {frame}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{fail_lbl}, label %{ok_lbl}"
                );

                let _ = writeln!(self.out, "{fail_lbl}:");
                if let Some(task_err_ty) = task_err_ty {
                    let e_tag = self.fresh();
                    let e_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {e_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i1 0, ptr {e_tag}");
                    let _ = writeln!(
                        self.out,
                        "  {e_slot} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                    );
                    let owned_failure_inputs = match self.tys().get(task_err_ty) {
                        Some(TyKind::Adt { adt, args: eargs })
                            if self
                                .tys()
                                .get_adt(*adt)
                                .is_some_and(|def| def.name == "TaskCreateOwnedFailure") =>
                        {
                            self.tys().field_ty(
                                *adt,
                                zil_ir::body::VariantIdx(0),
                                zil_ir::body::FieldIdx(1),
                                *eargs,
                            )
                        }
                        _ => None,
                    };
                    if let Some(inputs_ty) = owned_failure_inputs {
                        let err_llvm = llvm_storage_ty(self.tys(), task_err_ty)?;
                        let reason_p = self.fresh();
                        let inputs_p = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {reason_p} = getelementptr inbounds {err_llvm}, ptr {e_slot}, i32 0, i32 0"
                        );
                        let _ = writeln!(self.out, "  store i32 0, ptr {reason_p}");
                        let _ = writeln!(
                            self.out,
                            "  {inputs_p} = getelementptr inbounds {err_llvm}, ptr {e_slot}, i32 0, i32 1"
                        );
                        if arg_vals.is_empty() {
                            let _ = writeln!(self.out, "  store i8 0, ptr {inputs_p}");
                        } else {
                            let inputs_llvm = llvm_storage_ty(self.tys(), inputs_ty)?;
                            for (i, (v, lt, _, _)) in arg_vals.iter().enumerate() {
                                let fp = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {fp} = getelementptr inbounds {inputs_llvm}, ptr {inputs_p}, i32 0, i32 {i}"
                                );
                                if lt == "void" {
                                    let _ = writeln!(self.out, "  store i8 0, ptr {fp}");
                                } else {
                                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {fp}");
                                }
                            }
                        }
                    } else {
                        let _ = writeln!(self.out, "  store i32 0, ptr {e_slot}");
                        for (v, lt, _, aty) in arg_vals.iter().rev() {
                            if lt != "void"
                                && let Some(arg_ty) = *aty
                            {
                                let ap = self.fresh();
                                let saved_len = self.out.len();
                                let res = self.emit_drop_ptr(&ap, arg_ty);
                                let one_drop = self.out.split_off(saved_len);
                                res?;
                                if !one_drop.is_empty() {
                                    let _ = writeln!(self.out, "  {ap} = alloca {lt}");
                                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {ap}");
                                    self.out.push_str(&one_drop);
                                }
                            }
                        }
                    }
                } else {
                    let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                    for (v, lt, _, aty) in arg_vals.iter().rev() {
                        if lt != "void"
                            && let Some(arg_ty) = *aty
                        {
                            let ap = self.fresh();
                            let saved_len = self.out.len();
                            let res = self.emit_drop_ptr(&ap, arg_ty);
                            let one_drop = self.out.split_off(saved_len);
                            res?;
                            if !one_drop.is_empty() {
                                let _ = writeln!(self.out, "  {ap} = alloca {lt}");
                                let _ = writeln!(self.out, "  store {lt} {v}, ptr {ap}");
                                self.out.push_str(&one_drop);
                            }
                        }
                    }
                }
                let _ = writeln!(self.out, "  br label %{done_lbl}");

                let _ = writeln!(self.out, "{ok_lbl}:");
                let st_p = self.fresh();
                let tr_p = self.fresh();
                let da_p = self.fresh();
                let fn_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {st_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {st_p}");
                let _ = writeln!(
                    self.out,
                    "  {tr_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store ptr @{tramp_sym}, ptr {tr_p}");
                let _ = writeln!(
                    self.out,
                    "  {da_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 6"
                );
                if let Some(sym) = &drop_args_sym {
                    let _ = writeln!(self.out, "  store ptr @{sym}, ptr {da_p}");
                } else {
                    let _ = writeln!(self.out, "  store ptr null, ptr {da_p}");
                }
                let _ = writeln!(
                    self.out,
                    "  {fn_p} = getelementptr inbounds {frame_ty}, ptr {frame}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store ptr {wfn_v}, ptr {fn_p}");
                for (i, (v, lt, _, _)) in arg_vals.iter().enumerate() {
                    if lt != "void" {
                        let slot_idx = 3 + i;
                        let ap = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {ap} = getelementptr inbounds {frame_ty}, ptr {frame}, i32 0, i32 {slot_idx}"
                        );
                        let _ = writeln!(self.out, "  store {lt} {v}, ptr {ap}");
                    }
                }
                if task_err_ty.is_some() {
                    let ok_tag = self.fresh();
                    let ok_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {ok_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i1 1, ptr {ok_tag}");
                    let _ = writeln!(
                        self.out,
                        "  {ok_slot} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr {ok_slot}");
                } else {
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr {d_ptr}");
                }
                let _ = writeln!(self.out, "  br label %{done_lbl}");

                let _ = writeln!(self.out, "{done_lbl}:");
                Ok(())
            }
            IntrinsicOp::TaskValid => {
                let (arg_v, _, arg_ty) = self.emit_operand(&args[0])?;
                let is_ref = arg_ty
                    .and_then(|t| self.tys().get(t))
                    .is_some_and(|k| matches!(k, TyKind::Ref { .. }));
                let frame = if is_ref {
                    let loaded = self.fresh();
                    let _ = writeln!(self.out, "  {loaded} = load ptr, ptr {arg_v}");
                    loaded
                } else {
                    arg_v
                };
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = icmp ne ptr {frame}, null");
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskPoll => {
                let (ref_v, _, _) = self.emit_operand(&args[0])?;
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                let (poll_ty, poll_res_ty) = match self.tys().get(d_ty) {
                    Some(TyKind::ErrorUnion { ok, .. }) => match self.tys().get(*ok) {
                        Some(TyKind::Adt { adt, args: pargs }) => {
                            let rty = self
                                .tys()
                                .field_ty(
                                    *adt,
                                    zil_ir::body::VariantIdx(1),
                                    zil_ir::body::FieldIdx(0),
                                    *pargs,
                                )
                                .ok_or_else(|| BodyEmitError::new("Poll.Ready field missing"))?;
                            (*ok, rty)
                        }
                        _ => return Err(BodyEmitError::new("TaskPoll ok is not Poll")),
                    },
                    _ => return Err(BodyEmitError::new("TaskPoll dest is not ErrorUnion")),
                };
                let poll_llvm = llvm_storage_ty(self.tys(), poll_ty)?;
                let res_llvm = llvm_ty(self.tys(), poll_res_ty)?;
                let res_stor = llvm_storage_ty(self.tys(), poll_res_ty)?;
                let res_frame_ty = format!("{{ %__zil_task_hdr, {res_stor} }}");

                let tid = self.tmp;
                self.tmp += 1;
                let frame = self.fresh();
                let st_p = self.fresh();
                let st = self.fresh();
                let _ = writeln!(self.out, "  {frame} = load ptr, ptr {ref_v}");
                let _ = writeln!(
                    self.out,
                    "  {st_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {st} = load i32, ptr {st_p}");
                let l_start = format!("tp_start_{tid}");
                let l_resume = format!("tp_resume_{tid}");
                let l_comp = format!("tp_comp_{tid}");
                let l_canc = format!("tp_canc_{tid}");
                let l_inv = format!("tp_inv_{tid}");
                let l_pend = format!("tp_pend_{tid}");
                let l_ready = format!("tp_ready_{tid}");
                let l_done = format!("tp_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  switch i32 {st}, label %{l_inv} [ i32 0, label %{l_start} i32 1, label %{l_resume} i32 2, label %{l_comp} i32 3, label %{l_canc} i32 4, label %{l_canc} ]"
                );

                // Cancelled -> err(0)
                let _ = writeln!(self.out, "{l_canc}:");
                let c_tag = self.fresh();
                let c_err = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {c_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {c_tag}");
                let _ = writeln!(
                    self.out,
                    "  {c_err} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {c_err}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Complete -> err(1)
                let _ = writeln!(self.out, "{l_comp}:");
                let k_tag = self.fresh();
                let k_err = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {k_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {k_tag}");
                let _ = writeln!(
                    self.out,
                    "  {k_err} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store i32 1, ptr {k_err}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Invalid -> err(2)
                let _ = writeln!(self.out, "{l_inv}:");
                let i_tag = self.fresh();
                let i_err = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {i_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {i_tag}");
                let _ = writeln!(
                    self.out,
                    "  {i_err} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store i32 2, ptr {i_err}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Start: allocate/initialize worker stack/fiber.
                let _ = writeln!(self.out, "{l_start}:");
                if self.is_windows {
                    let tr_slot = self.fresh();
                    let tr_fn = self.fresh();
                    let wfib0 = self.fresh();
                    let wf_ok = self.fresh();
                    let wctx0 = self.fresh();
                    let l_wf_ok = format!("tp_wfok_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {tr_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  {tr_fn} = load ptr, ptr {tr_slot}");
                    let _ = writeln!(
                        self.out,
                        "  {wfib0} = call ptr @CreateFiberEx(i64 16384, i64 131072, i32 1, ptr {tr_fn}, ptr {frame})"
                    );
                    let _ = writeln!(self.out, "  {wf_ok} = icmp ne ptr {wfib0}, null");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {wf_ok}, label %{l_wf_ok}, label %{l_inv}"
                    );
                    let _ = writeln!(self.out, "{l_wf_ok}:");
                    let _ = writeln!(
                        self.out,
                        "  {wctx0} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let _ = writeln!(self.out, "  store ptr {wfib0}, ptr {wctx0}");
                    let _ = writeln!(self.out, "  br label %{l_resume}");
                } else {
                    let wctx0 = self.fresh();
                    let link_p = self.fresh();
                    let sp_p = self.fresh();
                    let flg_p = self.fresh();
                    let sz_p = self.fresh();
                    let stk_raw = self.fresh();
                    let stk_int = self.fresh();
                    let stk_add = self.fresh();
                    let guard_int = self.fresh();
                    let guard_ptr = self.fresh();
                    let gp_slot = self.fresh();
                    let usable_stk = self.fresh();
                    let tr_slot = self.fresh();
                    let tr_fn = self.fresh();
                    let addr = self.fresh();
                    let lo = self.fresh();
                    let hi64 = self.fresh();
                    let hi = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {wctx0} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let gc_rc = self.fresh();
                    let gc_ok = self.fresh();
                    let l_gc_ok = format!("tp_gcok_{tid}");
                    let _ = writeln!(self.out, "  {gc_rc} = call i32 @getcontext(ptr {wctx0})");
                    let _ = writeln!(self.out, "  {gc_ok} = icmp eq i32 {gc_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {gc_ok}, label %{l_gc_ok}, label %{l_inv}"
                    );
                    let _ = writeln!(self.out, "{l_gc_ok}:");
                    let _ = writeln!(
                        self.out,
                        "  {link_p} = getelementptr inbounds i8, ptr {wctx0}, i64 8"
                    );
                    let _ = writeln!(self.out, "  store ptr null, ptr {link_p}");
                    let _ = writeln!(
                        self.out,
                        "  {stk_raw} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 4"
                    );
                    let _ = writeln!(self.out, "  {stk_int} = ptrtoint ptr {stk_raw} to i64");
                    let _ = writeln!(self.out, "  {stk_add} = add i64 {stk_int}, 4095");
                    let _ = writeln!(self.out, "  {guard_int} = and i64 {stk_add}, -4096");
                    let _ = writeln!(self.out, "  {guard_ptr} = inttoptr i64 {guard_int} to ptr");
                    let mp_rc = self.fresh();
                    let mp_ok = self.fresh();
                    let l_mp_ok = format!("tp_mpok_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {mp_rc} = call i32 @mprotect(ptr {guard_ptr}, i64 4096, i32 0)"
                    );
                    let _ = writeln!(self.out, "  {mp_ok} = icmp eq i32 {mp_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {mp_ok}, label %{l_mp_ok}, label %{l_inv}"
                    );
                    let _ = writeln!(self.out, "{l_mp_ok}:");
                    let _ = writeln!(
                        self.out,
                        "  {gp_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 5"
                    );
                    let _ = writeln!(self.out, "  store ptr {guard_ptr}, ptr {gp_slot}");
                    let _ = writeln!(
                        self.out,
                        "  {usable_stk} = getelementptr inbounds i8, ptr {guard_ptr}, i64 4096"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {sp_p} = getelementptr inbounds i8, ptr {wctx0}, i64 16"
                    );
                    let _ = writeln!(self.out, "  store ptr {usable_stk}, ptr {sp_p}");
                    let _ = writeln!(
                        self.out,
                        "  {flg_p} = getelementptr inbounds i8, ptr {wctx0}, i64 24"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {flg_p}");
                    let _ = writeln!(
                        self.out,
                        "  {sz_p} = getelementptr inbounds i8, ptr {wctx0}, i64 32"
                    );
                    let _ = writeln!(self.out, "  store i64 65536, ptr {sz_p}");
                    let _ = writeln!(
                        self.out,
                        "  {tr_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  {tr_fn} = load ptr, ptr {tr_slot}");
                    let _ = writeln!(self.out, "  {addr} = ptrtoint ptr {frame} to i64");
                    let _ = writeln!(self.out, "  {lo} = trunc i64 {addr} to i32");
                    let _ = writeln!(self.out, "  {hi64} = lshr i64 {addr}, 32");
                    let _ = writeln!(self.out, "  {hi} = trunc i64 {hi64} to i32");
                    let _ = writeln!(
                        self.out,
                        "  call void (ptr, ptr, i32, ...) @makecontext(ptr {wctx0}, ptr {tr_fn}, i32 2, i32 {lo}, i32 {hi})"
                    );
                    let _ = writeln!(self.out, "  br label %{l_resume}");
                }

                // Resume: switch into worker, then check state.
                let _ = writeln!(self.out, "{l_resume}:");
                let prev = self.fresh();
                let cctx = self.fresh();
                let wctx = self.fresh();
                let st2 = self.fresh();
                let is_ready = self.fresh();
                let _ = writeln!(self.out, "  {prev} = load ptr, ptr @__zil_current_task");
                if self.is_windows {
                    let cfib = self.fresh();
                    let wfib = self.fresh();
                    let _ = writeln!(self.out, "  {cfib} = call ptr @__zil_ensure_fiber()");
                    let _ = writeln!(
                        self.out,
                        "  {cctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 2"
                    );
                    let _ = writeln!(self.out, "  store ptr {cfib}, ptr {cctx}");
                    let _ = writeln!(
                        self.out,
                        "  {wctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let _ = writeln!(self.out, "  {wfib} = load ptr, ptr {wctx}");
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr @__zil_current_task");
                    let _ = writeln!(self.out, "  store ptr {wfib}, ptr @__zil_current_fiber");
                    let _ = writeln!(self.out, "  call void @SwitchToFiber(ptr {wfib})");
                    let _ = writeln!(self.out, "  store ptr {cfib}, ptr @__zil_current_fiber");
                    let _ = writeln!(self.out, "  store ptr {prev}, ptr @__zil_current_task");
                } else {
                    let sc_rc = self.fresh();
                    let sc_ok = self.fresh();
                    let l_sc_ok = format!("tp_scok_{tid}");
                    let l_sc_ab = format!("tp_scab_{tid}");
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr @__zil_current_task");
                    let _ = writeln!(
                        self.out,
                        "  {cctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 2"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {wctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {sc_rc} = call i32 @swapcontext(ptr {cctx}, ptr {wctx})"
                    );
                    let _ = writeln!(self.out, "  {sc_ok} = icmp eq i32 {sc_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {sc_ok}, label %{l_sc_ok}, label %{l_sc_ab}"
                    );
                    let _ = writeln!(self.out, "{l_sc_ab}:");
                    let _ = writeln!(self.out, "  call void @abort()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_sc_ok}:");
                    let _ = writeln!(self.out, "  store ptr {prev}, ptr @__zil_current_task");
                }
                let _ = writeln!(self.out, "  {st2} = load i32, ptr {st_p}");
                let _ = writeln!(self.out, "  {is_ready} = icmp eq i32 {st2}, 2");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ready}, label %{l_ready}, label %{l_pend}"
                );

                // Pending -> ok(Poll.Pending)
                let _ = writeln!(self.out, "{l_pend}:");
                let p_tag = self.fresh();
                let p_ok = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {p_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 1, ptr {p_tag}");
                let _ = writeln!(
                    self.out,
                    "  {p_ok} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {p_ok}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Ready -> ok(Poll.Ready(result))
                let _ = writeln!(self.out, "{l_ready}:");
                let r_tag = self.fresh();
                let r_ok = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {r_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 1, ptr {r_tag}");
                let _ = writeln!(
                    self.out,
                    "  {r_ok} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i32 1, ptr {r_ok}");
                if res_llvm != "void" {
                    let rsrc = self.fresh();
                    let rval = self.fresh();
                    let rdst = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {rsrc} = getelementptr inbounds {res_frame_ty}, ptr {frame}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  {rval} = load {res_llvm}, ptr {rsrc}");
                    let _ = writeln!(
                        self.out,
                        "  {rdst} = getelementptr inbounds {poll_llvm}, ptr {r_ok}, i32 0, i32 2, i32 0"
                    );
                    let _ = writeln!(self.out, "  store {res_llvm} {rval}, ptr {rdst}");
                }
                let _ = writeln!(self.out, "  br label %{l_done}");

                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::TaskRequestCancel => {
                let (ref_v, _, _) = self.emit_operand(&args[0])?;
                let tid = self.tmp;
                self.tmp += 1;
                let frame = self.fresh();
                let st_p = self.fresh();
                let st = self.fresh();
                let l_c0 = format!("trc_c0_{tid}");
                let l_c1 = format!("trc_c1_{tid}");
                let l_done = format!("trc_done_{tid}");
                let _ = writeln!(self.out, "  {frame} = load ptr, ptr {ref_v}");
                let _ = writeln!(
                    self.out,
                    "  {st_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {st} = load i32, ptr {st_p}");
                let _ = writeln!(
                    self.out,
                    "  switch i32 {st}, label %{l_done} [ i32 0, label %{l_c0} i32 1, label %{l_c1} ]"
                );
                let _ = writeln!(self.out, "{l_c0}:");
                let _ = writeln!(self.out, "  store i32 3, ptr {st_p}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_c1}:");
                let _ = writeln!(self.out, "  store i32 4, ptr {st_p}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::TaskPollClose => {
                let (ref_v, _, _) = self.emit_operand(&args[0])?;
                let tid = self.tmp;
                self.tmp += 1;
                let frame = self.fresh();
                let st_p = self.fresh();
                let st = self.fresh();
                let l_unstarted = format!("tpc_un_{tid}");
                let l_call_da = format!("tpc_da_{tid}");
                let l_mark_closed = format!("tpc_mc_{tid}");
                let l_mark_close = format!("tpc_cl_{tid}");
                let l_drive = format!("tpc_drv_{tid}");
                let l_pend = format!("tpc_pnd_{tid}");
                let l_ready = format!("tpc_rdy_{tid}");
                let l_done = format!("tpc_done_{tid}");
                let _ = writeln!(self.out, "  {frame} = load ptr, ptr {ref_v}");
                let _ = writeln!(
                    self.out,
                    "  {st_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {st} = load i32, ptr {st_p}");
                let _ = writeln!(
                    self.out,
                    "  switch i32 {st}, label %{l_ready} [ i32 0, label %{l_unstarted} i32 3, label %{l_unstarted} i32 2, label %{l_mark_closed} i32 1, label %{l_mark_close} i32 4, label %{l_drive} ]"
                );

                // Unstarted (0 or 3): drop owned args once, then mark Closed (5).
                let _ = writeln!(self.out, "{l_unstarted}:");
                let da_slot = self.fresh();
                let da_fn = self.fresh();
                let has_da = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {da_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 6"
                );
                let _ = writeln!(self.out, "  {da_fn} = load ptr, ptr {da_slot}");
                let _ = writeln!(self.out, "  {has_da} = icmp ne ptr {da_fn}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {has_da}, label %{l_call_da}, label %{l_mark_closed}"
                );
                let _ = writeln!(self.out, "{l_call_da}:");
                let _ = writeln!(self.out, "  store ptr null, ptr {da_slot}");
                let _ = writeln!(self.out, "  call void {da_fn}(ptr {frame})");
                let _ = writeln!(self.out, "  br label %{l_mark_closed}");

                let _ = writeln!(self.out, "{l_mark_closed}:");
                let _ = writeln!(self.out, "  store i32 5, ptr {st_p}");
                let _ = writeln!(self.out, "  br label %{l_ready}");

                // Suspended (1): transition to Closing (4) and drive worker unwind.
                let _ = writeln!(self.out, "{l_mark_close}:");
                let _ = writeln!(self.out, "  store i32 4, ptr {st_p}");
                let _ = writeln!(self.out, "  br label %{l_drive}");

                // Closing (4): resume worker on cancel path; return Ready iff Closed (5).
                let _ = writeln!(self.out, "{l_drive}:");
                let prev = self.fresh();
                let cctx = self.fresh();
                let wctx = self.fresh();
                let st2 = self.fresh();
                let is_closed = self.fresh();
                let _ = writeln!(self.out, "  {prev} = load ptr, ptr @__zil_current_task");
                if self.is_windows {
                    let cfib = self.fresh();
                    let wfib = self.fresh();
                    let _ = writeln!(self.out, "  {cfib} = call ptr @__zil_ensure_fiber()");
                    let _ = writeln!(
                        self.out,
                        "  {cctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 2"
                    );
                    let _ = writeln!(self.out, "  store ptr {cfib}, ptr {cctx}");
                    let _ = writeln!(
                        self.out,
                        "  {wctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let _ = writeln!(self.out, "  {wfib} = load ptr, ptr {wctx}");
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr @__zil_current_task");
                    let _ = writeln!(self.out, "  store ptr {wfib}, ptr @__zil_current_fiber");
                    let _ = writeln!(self.out, "  call void @SwitchToFiber(ptr {wfib})");
                    let _ = writeln!(self.out, "  store ptr {cfib}, ptr @__zil_current_fiber");
                    let _ = writeln!(self.out, "  store ptr {prev}, ptr @__zil_current_task");
                } else {
                    let _ = writeln!(self.out, "  store ptr {frame}, ptr @__zil_current_task");
                    let _ = writeln!(
                        self.out,
                        "  {cctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 2"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {wctx} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let sc_rc = self.fresh();
                    let sc_ok = self.fresh();
                    let l_sc_ok = format!("tpc_scok_{tid}");
                    let l_sc_ab = format!("tpc_scab_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {sc_rc} = call i32 @swapcontext(ptr {cctx}, ptr {wctx})"
                    );
                    let _ = writeln!(self.out, "  {sc_ok} = icmp eq i32 {sc_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {sc_ok}, label %{l_sc_ok}, label %{l_sc_ab}"
                    );
                    let _ = writeln!(self.out, "{l_sc_ab}:");
                    let _ = writeln!(self.out, "  call void @abort()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_sc_ok}:");
                    let _ = writeln!(self.out, "  store ptr {prev}, ptr @__zil_current_task");
                }
                let _ = writeln!(self.out, "  {st2} = load i32, ptr {st_p}");
                let _ = writeln!(self.out, "  {is_closed} = icmp eq i32 {st2}, 5");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_closed}, label %{l_ready}, label %{l_pend}"
                );

                // Poll.Pending -> enum tag 0
                let _ = writeln!(self.out, "{l_pend}:");
                let _ = writeln!(self.out, "  store i32 0, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Poll.Ready(()) -> enum tag 1
                let _ = writeln!(self.out, "{l_ready}:");
                let _ = writeln!(self.out, "  store i32 1, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::TaskFinishDestroy => {
                let (frame, _, _) = self.emit_operand(&args[0])?;
                let tid = self.tmp;
                self.tmp += 1;
                let st_p = self.fresh();
                let st = self.fresh();
                let is_closed = self.fresh();
                let l_abort = format!("tfd_ab_{tid}");
                let l_ok = format!("tfd_ok_{tid}");
                let l_unprot = format!("tfd_up_{tid}");
                let l_free = format!("tfd_fr_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {st_p} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {st} = load i32, ptr {st_p}");
                let _ = writeln!(self.out, "  {is_closed} = icmp eq i32 {st}, 5");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_closed}, label %{l_ok}, label %{l_abort}"
                );
                let _ = writeln!(self.out, "{l_abort}:");
                let _ = writeln!(self.out, "  call void @abort()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{l_ok}:");
                let _ = writeln!(self.out, "  store i32 6, ptr {st_p}");
                if self.is_windows {
                    let wf_slot = self.fresh();
                    let wf = self.fresh();
                    let has_wf = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {wf_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 3"
                    );
                    let _ = writeln!(self.out, "  {wf} = load ptr, ptr {wf_slot}");
                    let _ = writeln!(self.out, "  {has_wf} = icmp ne ptr {wf}, null");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {has_wf}, label %{l_unprot}, label %{l_free}"
                    );
                    let _ = writeln!(self.out, "{l_unprot}:");
                    let _ = writeln!(self.out, "  store ptr null, ptr {wf_slot}");
                    let _ = writeln!(self.out, "  call void @DeleteFiber(ptr {wf})");
                    let _ = writeln!(self.out, "  br label %{l_free}");
                } else {
                    let gp_slot = self.fresh();
                    let gp = self.fresh();
                    let has_gp = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gp_slot} = getelementptr inbounds %__zil_task_hdr, ptr {frame}, i32 0, i32 5"
                    );
                    let _ = writeln!(self.out, "  {gp} = load ptr, ptr {gp_slot}");
                    let _ = writeln!(self.out, "  {has_gp} = icmp ne ptr {gp}, null");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {has_gp}, label %{l_unprot}, label %{l_free}"
                    );
                    let _ = writeln!(self.out, "{l_unprot}:");
                    let up_rc = self.fresh();
                    let up_ok = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {up_rc} = call i32 @mprotect(ptr {gp}, i64 4096, i32 3)"
                    );
                    let _ = writeln!(self.out, "  {up_ok} = icmp eq i32 {up_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {up_ok}, label %{l_free}, label %{l_abort}"
                    );
                }
                let _ = writeln!(self.out, "{l_free}:");
                let _ = writeln!(self.out, "  call void @free(ptr {frame})");
                Ok(())
            }
            IntrinsicOp::OwnedDynCreate => {
                let arg0 = args
                    .first()
                    .ok_or_else(|| BodyEmitError::new("OwnedDynCreate missing value operand"))?;
                let (v0, lt0, concrete_ty_opt) = self.emit_operand(arg0)?;
                let concrete_ty = concrete_ty_opt
                    .ok_or_else(|| BodyEmitError::new("OwnedDynCreate missing concrete type"))?;
                let dyn_id = if let Some(TyKind::ErrorUnion { ok, .. }) = self.tys().get(d_ty) {
                    if let Some(TyKind::OwnedDyn { def: id, .. }) = self.tys().get(*ok) {
                        *id
                    } else if let Some(TyKind::Managed(inner)) = self.tys().get(*ok)
                        && let Some(TyKind::OwnedDyn { def: id, .. }) = self.tys().get(*inner)
                    {
                        *id
                    } else {
                        return Err(BodyEmitError::new("OwnedDynCreate ok arm is not OwnedDyn"));
                    }
                } else {
                    return Err(BodyEmitError::new(
                        "OwnedDynCreate destination is not ErrorUnion",
                    ));
                };
                let vt_idx = self
                    .module
                    .dyn_impls
                    .iter()
                    .position(|d| d.dyn_id == dyn_id && d.concrete_ty == concrete_ty)
                    .ok_or_else(|| {
                        BodyEmitError::new(format!(
                            "OwnedDynCreate missing DynImpl for ({dyn_id:?}, {concrete_ty:?})"
                        ))
                    })?;
                let d_llvm = llvm_ty(self.tys(), d_ty)?;
                let c_stor = llvm_storage_ty(self.tys(), concrete_ty)?;
                let tmp_slot = self.alloc_entry(&c_stor);
                if lt0 != "void" {
                    let _ = writeln!(self.out, "  store {lt0} {v0}, ptr {tmp_slot}");
                }
                let sz = if lt0 == "void" {
                    "1".to_string()
                } else {
                    let gep = self.fresh();
                    let sz_raw = self.fresh();
                    let is_zero = self.fresh();
                    let sz_nz = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr {c_stor}, ptr null, i32 1"
                    );
                    let _ = writeln!(self.out, "  {sz_raw} = ptrtoint ptr {gep} to i64");
                    let _ = writeln!(self.out, "  {is_zero} = icmp eq i64 {sz_raw}, 0");
                    let _ = writeln!(
                        self.out,
                        "  {sz_nz} = select i1 {is_zero}, i64 1, i64 {sz_raw}"
                    );
                    sz_nz
                };
                let mem = self.fresh();
                let is_null = self.fresh();
                let l_fail = format!("od_fail_{}", self.tmp);
                let l_ok = format!("od_ok_{}", self.tmp);
                let l_done = format!("od_done_{}", self.tmp);
                self.tmp += 1;
                let _ = writeln!(self.out, "  {mem} = call ptr @calloc(i64 1, i64 {sz})");
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {mem}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{l_fail}, label %{l_ok}"
                );
                let _ = writeln!(self.out, "{l_fail}:");
                // Drop the concrete value on allocation failure so resources never leak.
                self.emit_drop_ptr(&tmp_slot, concrete_ty)?;
                let err_val = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {err_val} = insertvalue {d_llvm} zeroinitializer, i1 false, 0"
                );
                let _ = writeln!(self.out, "  store {d_llvm} {err_val}, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_ok}:");
                if lt0 != "void" {
                    let _ = writeln!(self.out, "  store {lt0} {v0}, ptr {mem}");
                }
                let fat1 = self.fresh();
                let fat2 = self.fresh();
                let ok1 = self.fresh();
                let ok2 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {fat1} = insertvalue {{ ptr, ptr }} undef, ptr {mem}, 0"
                );
                let vt_idx = self.use_vtable(vt_idx);
                let _ = writeln!(
                    self.out,
                    "  {fat2} = insertvalue {{ ptr, ptr }} {fat1}, ptr @__zil_vtable_{vt_idx}, 1"
                );
                let _ = writeln!(
                    self.out,
                    "  {ok1} = insertvalue {d_llvm} zeroinitializer, i1 true, 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {ok2} = insertvalue {d_llvm} {ok1}, {{ ptr, ptr }} {fat2}, 1"
                );
                let _ = writeln!(self.out, "  store {d_llvm} {ok2}, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::RegistrationStart => {
                if args.len() != 3 {
                    return Err(BodyEmitError::new(
                        "RegistrationStart expects 3 arguments (reg, close, env)",
                    ));
                }
                let (reg_fn, _, _) = self.emit_operand(&args[0])?;
                let (close_fn, _, _) = self.emit_operand(&args[1])?;
                let (env_val, env_lt, env_ty_opt) = self.emit_operand(&args[2])?;
                let env_ty = env_ty_opt.ok_or_else(|| {
                    BodyEmitError::new("RegistrationStart missing environment type")
                })?;
                let env_st = if env_lt == "void" {
                    "i8".to_string()
                } else {
                    llvm_storage_ty(self.tys(), env_ty)?
                };
                let tid = self.tmp;
                self.tmp += 1;
                let frame_ty = format!("{{ %__zil_reg_hdr, {env_st} }}");

                // Resolve callable entry (closure body or fn ptr).
                let tramp_sym = format!("__zil_reg_tramp_f{}_{tid}", self.fn_id.0);
                let closure_sym = match self.tys().get(env_ty) {
                    Some(TyKind::Closure { def, .. }) => {
                        let c_fn_id = self
                            .module
                            .functions
                            .iter()
                            .position(|f| f.body.closure == Some(*def))
                            .map(FnId::from_index)
                            .ok_or_else(|| {
                                BodyEmitError::new("RegistrationStart closure body missing")
                            })?;
                        Some(self.use_fn(c_fn_id).to_owned())
                    }
                    Some(TyKind::FnPtr { .. }) => None,
                    _ => {
                        return Err(BodyEmitError::new(
                            "RegistrationStart environment must be a closure or fn ptr",
                        ));
                    }
                };
                let _ = writeln!(
                    self.extra_defs,
                    "\ndefine internal i64 @{tramp_sym}(ptr %ctx, i32 %arg) {{"
                );
                self.extra_defs.push_str(
                    "entry:\n\
  %is_null = icmp eq ptr %ctx, null\n\
  br i1 %is_null, label %reject, label %check\n\
check:\n\
  %gate_p = getelementptr inbounds %__zil_reg_hdr, ptr %ctx, i32 0, i32 0\n\
  %g = load i32, ptr %gate_p\n\
  %is_open = icmp eq i32 %g, 0\n\
  br i1 %is_open, label %run, label %reject\n\
run:\n\
  store i32 1, ptr %gate_p\n",
                );
                let _ = writeln!(
                    self.extra_defs,
                    "  %env_p = getelementptr inbounds {frame_ty}, ptr %ctx, i32 0, i32 1"
                );
                if let Some(csym) = closure_sym {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rv = call i32 @{csym}(ptr %env_p, i32 %arg)"
                    );
                } else {
                    self.extra_defs
                        .push_str("  %f_val = load ptr, ptr %env_p\n");
                    self.extra_defs
                        .push_str("  %rv = call i32 %f_val(i32 %arg)\n");
                }
                self.extra_defs.push_str(
                    "  %g_after = load i32, ptr %gate_p\n\
  %still_busy = icmp eq i32 %g_after, 1\n\
  br i1 %still_busy, label %restore, label %ret_ok\n\
restore:\n\
  store i32 0, ptr %gate_p\n\
  br label %ret_ok\n\
ret_ok:\n\
  %rv64 = zext i32 %rv to i64\n\
  ret i64 %rv64\n\
reject:\n\
  ret i64 4294967296\n\
}\n",
                );

                // Emit env drop helper if environment owns resources.
                let saved_len = self.out.len();
                let res = self.emit_drop_ptr("%env_p", env_ty);
                let env_drop_body = self.out.split_off(saved_len);
                res?;
                let drop_sym = if !env_drop_body.is_empty() {
                    let sym = format!("__zil_reg_drop_env_f{}_{tid}", self.fn_id.0);
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{sym}(ptr %frame) {{"
                    );
                    self.extra_defs.push_str("entry:\n");
                    let _ = writeln!(
                        self.extra_defs,
                        "  %env_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 1"
                    );
                    self.extra_defs.push_str(&env_drop_body);
                    self.extra_defs.push_str("  ret void\n}\n");
                    Some(sym)
                } else {
                    None
                };

                // Allocate frame via calloc(1, sizeof(frame_ty)).
                let sz_ptr = self.fresh();
                let sz_i64 = self.fresh();
                let raw = self.fresh();
                let is_oom = self.fresh();
                let l_oom = format!("reg_oom_{tid}");
                let l_init = format!("reg_init_{tid}");
                let l_fail = format!("reg_fail_{tid}");
                let l_ok = format!("reg_ok_{tid}");
                let l_done = format!("reg_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {frame_ty}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz_i64} = ptrtoint ptr {sz_ptr} to i64");
                let _ = writeln!(self.out, "  {raw} = call ptr @calloc(i64 1, i64 {sz_i64})");
                let _ = writeln!(self.out, "  {is_oom} = icmp eq ptr {raw}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_oom}, label %{l_oom}, label %{l_init}"
                );

                // OOM: drop untransferred env in place, store null handle.
                let _ = writeln!(self.out, "{l_oom}:");
                if env_lt != "void" && drop_sym.is_some() {
                    let tmp_env = self.fresh();
                    let _ = writeln!(self.out, "  {tmp_env} = alloca {env_st}");
                    let _ = writeln!(self.out, "  store {env_lt} {env_val}, ptr {tmp_env}");
                    self.emit_drop_ptr(&tmp_env, env_ty)?;
                }
                let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Initialize frame header + env, then call C register_fn(trampoline, frame).
                let _ = writeln!(self.out, "{l_init}:");
                let gate_p = self.fresh();
                let cfn_p = self.fresh();
                let dfn_p = self.fresh();
                let env_p = self.fresh();
                let tok = self.fresh();
                let tok_null = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {gate_p} = getelementptr inbounds %__zil_reg_hdr, ptr {raw}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {gate_p}");
                let _ = writeln!(
                    self.out,
                    "  {cfn_p} = getelementptr inbounds %__zil_reg_hdr, ptr {raw}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store ptr {close_fn}, ptr {cfn_p}");
                let _ = writeln!(
                    self.out,
                    "  {dfn_p} = getelementptr inbounds %__zil_reg_hdr, ptr {raw}, i32 0, i32 3"
                );
                if let Some(dsym) = &drop_sym {
                    let _ = writeln!(self.out, "  store ptr @{dsym}, ptr {dfn_p}");
                } else {
                    let _ = writeln!(self.out, "  store ptr null, ptr {dfn_p}");
                }
                if env_lt != "void" {
                    let _ = writeln!(
                        self.out,
                        "  {env_p} = getelementptr inbounds {frame_ty}, ptr {raw}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  store {env_lt} {env_val}, ptr {env_p}");
                }
                let _ = writeln!(
                    self.out,
                    "  {tok} = call ptr {reg_fn}(ptr @{tramp_sym}, ptr {raw})"
                );
                let _ = writeln!(self.out, "  {tok_null} = icmp eq ptr {tok}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {tok_null}, label %{l_fail}, label %{l_ok}"
                );

                // Install failure: close gate, drop env once, free frame, store null handle.
                let _ = writeln!(self.out, "{l_fail}:");
                let _ = writeln!(self.out, "  store i32 2, ptr {gate_p}");
                if let Some(dsym) = &drop_sym {
                    let _ = writeln!(self.out, "  store ptr null, ptr {dfn_p}");
                    let _ = writeln!(self.out, "  call void @{dsym}(ptr {raw})");
                }
                let _ = writeln!(self.out, "  call void @free(ptr {raw})");
                let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Success: store token and return frame handle.
                let _ = writeln!(self.out, "{l_ok}:");
                let tok_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tok_p} = getelementptr inbounds %__zil_reg_hdr, ptr {raw}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store ptr {tok}, ptr {tok_p}");
                let _ = writeln!(self.out, "  store ptr {raw}, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::RegistrationValid => {
                let (frame, _, _) = self.emit_operand(&args[0])?;
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = icmp ne ptr {frame}, null");
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::RegistrationClose => {
                let (frame, _, _) = self.emit_operand(&args[0])?;
                let _ = writeln!(self.out, "  call void @__zil_reg_drop_frame(ptr {frame})");
                Ok(())
            }
            IntrinsicOp::AsyncRegistrationStart => {
                if args.len() != 4 {
                    return Err(BodyEmitError::new(
                        "AsyncRegistrationStart expects 4 arguments (reg, req, drain, env)",
                    ));
                }
                let (reg_fn, _, _) = self.emit_operand(&args[0])?;
                let (req_fn, _, _) = self.emit_operand(&args[1])?;
                let (drain_fn, _, _) = self.emit_operand(&args[2])?;
                let (env_val, env_lt, env_ty_opt) = self.emit_operand(&args[3])?;
                let env_ty = env_ty_opt.ok_or_else(|| {
                    BodyEmitError::new("AsyncRegistrationStart missing environment type")
                })?;
                let env_st = if env_lt == "void" {
                    "i8".to_string()
                } else {
                    llvm_storage_ty(self.tys(), env_ty)?
                };
                let tid = self.tmp;
                self.tmp += 1;
                let frame_ty = format!("{{ %__zil_areg_hdr, {env_st} }}");

                let tramp_sym = format!("__zil_areg_tramp_f{}_{tid}", self.fn_id.0);
                let closure_sym = match self.tys().get(env_ty) {
                    Some(TyKind::Closure { def, .. }) => {
                        let c_fn_id = self
                            .module
                            .functions
                            .iter()
                            .position(|f| f.body.closure == Some(*def))
                            .map(FnId::from_index)
                            .ok_or_else(|| {
                                BodyEmitError::new("AsyncRegistrationStart closure body missing")
                            })?;
                        Some(self.use_fn(c_fn_id).to_owned())
                    }
                    Some(TyKind::FnPtr { .. }) => None,
                    _ => {
                        return Err(BodyEmitError::new(
                            "AsyncRegistrationStart environment must be a closure or fn ptr",
                        ));
                    }
                };

                // Atomic cross-thread trampoline: single acq_rel CAS OpenIdle(0)->OpenBusy(1),
                // and atomicrmw and -2 release (OpenBusy(1)->OpenIdle(0), ClosingBusy(3)->ClosingIdle(2)).
                let _ = writeln!(
                    self.extra_defs,
                    "\ndefine internal i64 @{tramp_sym}(ptr %ctx, i32 %arg) {{"
                );
                self.extra_defs.push_str(
                    "entry:\n\
  %is_null = icmp eq ptr %ctx, null\n\
  br i1 %is_null, label %reject, label %admit\n\
admit:\n\
  %gate_p = getelementptr inbounds %__zil_areg_hdr, ptr %ctx, i32 0, i32 0\n\
  %cas = cmpxchg ptr %gate_p, i32 0, i32 1 acq_rel acquire\n\
  %ok = extractvalue { i32, i1 } %cas, 1\n\
  br i1 %ok, label %run, label %reject\n\
run:\n",
                );
                let _ = writeln!(
                    self.extra_defs,
                    "  %env_p = getelementptr inbounds {frame_ty}, ptr %ctx, i32 0, i32 1"
                );
                if let Some(csym) = closure_sym {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rv = call i32 @{csym}(ptr %env_p, i32 %arg)"
                    );
                } else {
                    self.extra_defs
                        .push_str("  %f_val = load ptr, ptr %env_p\n");
                    self.extra_defs
                        .push_str("  %rv = call i32 %f_val(i32 %arg)\n");
                }
                self.extra_defs.push_str(
                    "  %prev_g = atomicrmw and ptr %gate_p, i32 -2 acq_rel, align 4\n\
  %rv64 = zext i32 %rv to i64\n\
  ret i64 %rv64\n\
reject:\n\
  ret i64 4294967296\n\
}\n",
                );

                // Emit env drop helper if environment owns resources.
                let saved_len = self.out.len();
                let res = self.emit_drop_ptr("%env_p", env_ty);
                let env_drop_body = self.out.split_off(saved_len);
                res?;
                let drop_sym = if !env_drop_body.is_empty() {
                    let sym = format!("__zil_areg_drop_env_f{}_{tid}", self.fn_id.0);
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{sym}(ptr %frame) {{"
                    );
                    self.extra_defs.push_str("entry:\n");
                    let _ = writeln!(
                        self.extra_defs,
                        "  %env_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 1"
                    );
                    self.extra_defs.push_str(&env_drop_body);
                    self.extra_defs.push_str("  ret void\n}\n");
                    Some(sym)
                } else {
                    None
                };

                // Allocate frame via calloc(1, sizeof(frame_ty)).
                let sz_ptr = self.fresh();
                let sz_i64 = self.fresh();
                let raw = self.fresh();
                let is_oom = self.fresh();
                let l_oom = format!("areg_oom_{tid}");
                let l_init = format!("areg_init_{tid}");
                let l_fail = format!("areg_fail_{tid}");
                let l_ok = format!("areg_ok_{tid}");
                let l_done = format!("areg_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {frame_ty}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz_i64} = ptrtoint ptr {sz_ptr} to i64");
                let _ = writeln!(self.out, "  {raw} = call ptr @calloc(i64 1, i64 {sz_i64})");
                let _ = writeln!(self.out, "  {is_oom} = icmp eq ptr {raw}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_oom}, label %{l_oom}, label %{l_init}"
                );

                // OOM: drop untransferred env in place, store null handle.
                let _ = writeln!(self.out, "{l_oom}:");
                if env_lt != "void" && drop_sym.is_some() {
                    let tmp_env = self.fresh();
                    let _ = writeln!(self.out, "  {tmp_env} = alloca {env_st}");
                    let _ = writeln!(self.out, "  store {env_lt} {env_val}, ptr {tmp_env}");
                    self.emit_drop_ptr(&tmp_env, env_ty)?;
                }
                let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Initialize header + env, release-publish OpenIdle(0), then call C register_fn.
                let _ = writeln!(self.out, "{l_init}:");
                let gate_p = self.fresh();
                let rfn_p = self.fresh();
                let pfn_p = self.fresh();
                let dfn_p = self.fresh();
                let env_p = self.fresh();
                let tok = self.fresh();
                let tok_null = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {rfn_p} = getelementptr inbounds %__zil_areg_hdr, ptr {raw}, i32 0, i32 4"
                );
                let _ = writeln!(self.out, "  store ptr {req_fn}, ptr {rfn_p}");
                let _ = writeln!(
                    self.out,
                    "  {pfn_p} = getelementptr inbounds %__zil_areg_hdr, ptr {raw}, i32 0, i32 5"
                );
                let _ = writeln!(self.out, "  store ptr {drain_fn}, ptr {pfn_p}");
                let _ = writeln!(
                    self.out,
                    "  {dfn_p} = getelementptr inbounds %__zil_areg_hdr, ptr {raw}, i32 0, i32 6"
                );
                if let Some(dsym) = &drop_sym {
                    let _ = writeln!(self.out, "  store ptr @{dsym}, ptr {dfn_p}");
                } else {
                    let _ = writeln!(self.out, "  store ptr null, ptr {dfn_p}");
                }
                if env_lt != "void" {
                    let _ = writeln!(
                        self.out,
                        "  {env_p} = getelementptr inbounds {frame_ty}, ptr {raw}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  store {env_lt} {env_val}, ptr {env_p}");
                }
                let _ = writeln!(
                    self.out,
                    "  {gate_p} = getelementptr inbounds %__zil_areg_hdr, ptr {raw}, i32 0, i32 0"
                );
                let _ = writeln!(
                    self.out,
                    "  store atomic i32 0, ptr {gate_p} release, align 4"
                );
                let _ = writeln!(
                    self.out,
                    "  {tok} = call ptr {reg_fn}(ptr @{tramp_sym}, ptr {raw})"
                );
                let _ = writeln!(self.out, "  {tok_null} = icmp eq ptr {tok}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {tok_null}, label %{l_fail}, label %{l_ok}"
                );

                // Install failure: mark closing, drop env once, publish Closed(4), free frame.
                let _ = writeln!(self.out, "{l_fail}:");
                let _ = writeln!(self.out, "  call void @__zil_areg_mark_closing(ptr {raw})");
                if let Some(dsym) = &drop_sym {
                    let _ = writeln!(self.out, "  store ptr null, ptr {dfn_p}");
                    let _ = writeln!(self.out, "  call void @{dsym}(ptr {raw})");
                }
                let _ = writeln!(
                    self.out,
                    "  store atomic i32 4, ptr {gate_p} release, align 4"
                );
                let _ = writeln!(self.out, "  call void @free(ptr {raw})");
                let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Success: publish token and return frame handle.
                let _ = writeln!(self.out, "{l_ok}:");
                let tok_p = self.fresh();
                let tok_i64 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tok_p} = getelementptr inbounds %__zil_areg_hdr, ptr {raw}, i32 0, i32 3"
                );
                let _ = writeln!(self.out, "  {tok_i64} = ptrtoint ptr {tok} to i64");
                let _ = writeln!(
                    self.out,
                    "  store atomic i64 {tok_i64}, ptr {tok_p} release, align 8"
                );
                let _ = writeln!(self.out, "  store ptr {raw}, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::AsyncRegistrationValid => {
                let (frame, _, _) = self.emit_operand(&args[0])?;
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = icmp ne ptr {frame}, null");
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::AsyncRegistrationRequestClose => {
                let (reg_ref, _, _) = self.emit_operand(&args[0])?;
                let frame = self.fresh();
                let _ = writeln!(self.out, "  {frame} = load ptr, ptr {reg_ref}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_areg_request_close(ptr {frame})"
                );
                Ok(())
            }
            IntrinsicOp::AsyncRegistrationPollClose => {
                let (reg_ref, _, _) = self.emit_operand(&args[0])?;
                let frame = self.fresh();
                let ready = self.fresh();
                let tag = self.fresh();
                let _ = writeln!(self.out, "  {frame} = load ptr, ptr {reg_ref}");
                let _ = writeln!(
                    self.out,
                    "  {ready} = call i1 @__zil_areg_poll_close(ptr {frame})"
                );
                // Poll.Pending -> tag 0, Poll.Ready(()) -> tag 1
                let _ = writeln!(self.out, "  {tag} = zext i1 {ready} to i32");
                let _ = writeln!(self.out, "  store i32 {tag}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::AsyncRegistrationFinishDestroy => {
                let (frame, _, _) = self.emit_operand(&args[0])?;
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_areg_finish_destroy(ptr {frame})"
                );
                Ok(())
            }
            IntrinsicOp::ScopedCallback => {
                if args.len() != 4 {
                    return Err(BodyEmitError::new(
                        "ScopedCallback expects 4 arguments (reg, close, &mut f, body)",
                    ));
                }
                let (reg_fn, _, _) = self.emit_operand(&args[0])?;
                let (close_fn, _, _) = self.emit_operand(&args[1])?;
                let (f_ptr, _, f_ref_ty_opt) = self.emit_operand(&args[2])?;
                let f_ref_ty = f_ref_ty_opt.ok_or_else(|| {
                    BodyEmitError::new("ScopedCallback missing callback ref type")
                })?;
                let Some(TyKind::Ref { pointee: f_ty, .. }) = self.tys().get(f_ref_ty) else {
                    return Err(BodyEmitError::new("ScopedCallback arg 2 must be &mut F"));
                };
                let f_ty = *f_ty;
                let (body_ptr, body_ty) = match &args[3] {
                    Operand::Copy(p) | Operand::Move(p) => self.emit_place_ptr(p)?,
                    Operand::Const(_) | Operand::Pooled(_) => {
                        return Err(BodyEmitError::new(
                            "ScopedCallback body must be a closure or fn ptr place",
                        ));
                    }
                };

                let tid = self.tmp;
                self.tmp += 1;
                let tramp_sym = format!("__zil_scoped_tramp_f{}_{tid}", self.fn_id.0);
                let f_closure_sym = match self.tys().get(f_ty) {
                    Some(TyKind::Closure { def, .. }) => {
                        let c_fn_id = self
                            .module
                            .functions
                            .iter()
                            .position(|f| f.body.closure == Some(*def))
                            .map(FnId::from_index)
                            .ok_or_else(|| {
                                BodyEmitError::new("ScopedCallback callback closure body missing")
                            })?;
                        Some(self.use_fn(c_fn_id).to_owned())
                    }
                    Some(TyKind::FnPtr { .. }) => None,
                    _ => {
                        return Err(BodyEmitError::new(
                            "ScopedCallback callback must be a closure or fn ptr",
                        ));
                    }
                };

                let _ = writeln!(
                    self.extra_defs,
                    "\ndefine internal i64 @{tramp_sym}(ptr %ctx, i32 %arg) {{"
                );
                self.extra_defs.push_str(
                    "entry:\n\
  %is_null = icmp eq ptr %ctx, null\n\
  br i1 %is_null, label %reject, label %check\n\
check:\n\
  %gate_p = getelementptr inbounds { i32, ptr }, ptr %ctx, i32 0, i32 0\n\
  %g = load i32, ptr %gate_p\n\
  %is_open = icmp eq i32 %g, 0\n\
  br i1 %is_open, label %run, label %reject\n\
run:\n\
  store i32 1, ptr %gate_p\n\
  %env_slot = getelementptr inbounds { i32, ptr }, ptr %ctx, i32 0, i32 1\n\
  %env_p = load ptr, ptr %env_slot\n",
                );
                if let Some(csym) = f_closure_sym {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rv = call i32 @{csym}(ptr %env_p, i32 %arg)"
                    );
                } else {
                    self.extra_defs
                        .push_str("  %f_val = load ptr, ptr %env_p\n");
                    self.extra_defs
                        .push_str("  %rv = call i32 %f_val(i32 %arg)\n");
                }
                self.extra_defs.push_str(
                    "  %g_after = load i32, ptr %gate_p\n\
  %still_busy = icmp eq i32 %g_after, 1\n\
  br i1 %still_busy, label %restore, label %ret_ok\n\
restore:\n\
  store i32 0, ptr %gate_p\n\
  br label %ret_ok\n\
ret_ok:\n\
  %rv64 = zext i32 %rv to i64\n\
  ret i64 %rv64\n\
reject:\n\
  ret i64 4294967296\n\
}\n",
                );

                let (body_closure_sym, body_is_fn_once) = match self.tys().get(body_ty) {
                    Some(TyKind::Closure { def, .. }) => {
                        let c_fn_id = self
                            .module
                            .functions
                            .iter()
                            .position(|f| f.body.closure == Some(*def))
                            .map(FnId::from_index)
                            .ok_or_else(|| {
                                BodyEmitError::new("ScopedCallback body closure missing")
                            })?;
                        let is_once = self
                            .tys()
                            .closure(*def)
                            .is_some_and(|c| c.kind == zil_ir::body::ClosureKind::FnOnce);
                        (Some(self.use_fn(c_fn_id).to_owned()), is_once)
                    }
                    Some(TyKind::FnPtr { .. }) => (None, false),
                    _ => {
                        return Err(BodyEmitError::new(
                            "ScopedCallback body must be a closure or fn ptr",
                        ));
                    }
                };

                let frame = self.fresh();
                let gate_p = self.fresh();
                let env_slot = self.fresh();
                let tok = self.fresh();
                let is_null = self.fresh();
                let l_null = format!("sc_null_{tid}");
                let l_ok = format!("sc_ok_{tid}");
                let l_done = format!("sc_done_{tid}");
                let _ = writeln!(self.out, "  {frame} = alloca {{ i32, ptr }}");
                let _ = writeln!(
                    self.out,
                    "  {gate_p} = getelementptr inbounds {{ i32, ptr }}, ptr {frame}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {gate_p}");
                let _ = writeln!(
                    self.out,
                    "  {env_slot} = getelementptr inbounds {{ i32, ptr }}, ptr {frame}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store ptr {f_ptr}, ptr {env_slot}");
                let _ = writeln!(
                    self.out,
                    "  {tok} = call ptr {reg_fn}(ptr @{tramp_sym}, ptr {frame})"
                );
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {tok}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{l_null}, label %{l_ok}"
                );

                // Registration returned NULL: skip body, deterministically drop body environment, return (false, 0).
                let _ = writeln!(self.out, "{l_null}:");
                self.emit_drop_ptr(&body_ptr, body_ty)?;
                let p0_n = self.fresh();
                let p1_n = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {p0_n} = getelementptr inbounds {{ i1, i32 }}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 false, ptr {p0_n}");
                let _ = writeln!(
                    self.out,
                    "  {p1_n} = getelementptr inbounds {{ i1, i32 }}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {p1_n}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Registration succeeded: run body, clean up body before close, mark gate closed, call close, return (true, bres).
                let _ = writeln!(self.out, "{l_ok}:");
                let bres = self.fresh();
                if let Some(bsym) = body_closure_sym {
                    let _ = writeln!(self.out, "  {bres} = call i32 @{bsym}(ptr {body_ptr})");
                } else {
                    let bfp = self.fresh();
                    let _ = writeln!(self.out, "  {bfp} = load ptr, ptr {body_ptr}");
                    let _ = writeln!(self.out, "  {bres} = call i32 {bfp}()");
                }
                if !body_is_fn_once {
                    self.emit_drop_ptr(&body_ptr, body_ty)?;
                }
                let _ = writeln!(self.out, "  store i32 2, ptr {gate_p}");
                let _ = writeln!(self.out, "  call void {close_fn}(ptr {tok})");
                let p0_ok = self.fresh();
                let p1_ok = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {p0_ok} = getelementptr inbounds {{ i1, i32 }}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 true, ptr {p0_ok}");
                let _ = writeln!(
                    self.out,
                    "  {p1_ok} = getelementptr inbounds {{ i1, i32 }}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i32 {bres}, ptr {p1_ok}");
                let _ = writeln!(self.out, "  br label %{l_done}");

                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::TaskScopeNew => {
                let s = self.fresh();
                let _ = writeln!(self.out, "  {s} = call ptr @__zil_async_scope_new()");
                let _ = writeln!(self.out, "  store ptr {s}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::AsyncIsCancelled => {
                if self.is_stackless_frame {
                    let c = self.fresh();
                    let b = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
                    );
                    let _ = writeln!(self.out, "  {b} = icmp ne i32 {c}, 0");
                    let _ = writeln!(self.out, "  store i1 {b}, ptr {d_ptr}");
                } else {
                    let _ = writeln!(self.out, "  store i1 false, ptr {d_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::GoSpawn => {
                if args.len() != 2 {
                    return Err(BodyEmitError::new(
                        "GoSpawn expects (&mut AsyncTaskScope, closure)",
                    ));
                }
                let (sref_v, _, _) = self.emit_operand(&args[0])?;
                let scope_ptr = self.fresh();
                let _ = writeln!(self.out, "  {scope_ptr} = load ptr, ptr {sref_v}");

                let (cl_v, cl_lt, cl_ty_opt) = self.emit_operand(&args[1])?;
                let cl_ty = cl_ty_opt
                    .ok_or_else(|| BodyEmitError::new("GoSpawn closure operand missing type"))?;
                let Some(TyKind::Closure { def, .. }) = self.tys().get(cl_ty).cloned() else {
                    return Err(BodyEmitError::new("GoSpawn arg 1 is not a closure"));
                };
                let c_fn_id = self
                    .closure_to_fn
                    .get(&def)
                    .copied()
                    .map(FnId::from_index)
                    .ok_or_else(|| BodyEmitError::new("GoSpawn closure body function missing"))?;
                let csym = self.use_fn(c_fn_id).to_owned();
                let res_ty = match self.tys().get(d_ty) {
                    Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) => *result,
                    _ => return Err(BodyEmitError::new("GoSpawn dest is not AsyncTask")),
                };

                // Auto-pinning (`zil_async.md §4.4`): movable to OS worker thread iff
                // both closure captures and result type satisfy `Send`.
                let pinned = if self.tys().is_send(cl_ty) && self.tys().is_send(res_ty) {
                    0
                } else {
                    1
                };

                // Heap-allocate closure environment and move captured values into it.
                let cl_stor = llvm_storage_ty(self.tys(), cl_ty)?;
                let cl_sz_p = self.fresh();
                let cl_sz = self.fresh();
                let env_ptr = self.fresh();
                let env_oom = self.fresh();
                let tid = self.tmp;
                self.tmp += 1;
                let l_env_oom = format!("go_eoom_{tid}");
                let l_env_ok = format!("go_eok_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {cl_sz_p} = getelementptr {cl_stor}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {cl_sz} = ptrtoint ptr {cl_sz_p} to i64");
                let _ = writeln!(
                    self.out,
                    "  {env_ptr} = call ptr @calloc(i64 1, i64 {cl_sz})"
                );
                let _ = writeln!(self.out, "  {env_oom} = icmp eq ptr {env_ptr}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {env_oom}, label %{l_env_oom}, label %{l_env_ok}"
                );
                let _ = writeln!(self.out, "{l_env_oom}:");
                self.out.push_str("  call void @abort()\n  unreachable\n");
                let _ = writeln!(self.out, "{l_env_ok}:");
                if cl_lt != "void" {
                    let _ = writeln!(self.out, "  store {cl_lt} {cl_v}, ptr {env_ptr}");
                }

                // Allocate result slot if result is non-void.
                let res_llvm = llvm_ty(self.tys(), res_ty)?;
                let res_ptr = if res_llvm == "void" {
                    "null".to_string()
                } else {
                    let res_stor = llvm_storage_ty(self.tys(), res_ty)?;
                    let r_sz_p = self.fresh();
                    let r_sz = self.fresh();
                    let rp = self.fresh();
                    let r_oom = self.fresh();
                    let l_r_oom = format!("go_room_{tid}");
                    let l_r_ok = format!("go_rok_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {r_sz_p} = getelementptr {res_stor}, ptr null, i32 1"
                    );
                    let _ = writeln!(self.out, "  {r_sz} = ptrtoint ptr {r_sz_p} to i64");
                    let _ = writeln!(self.out, "  {rp} = call ptr @calloc(i64 1, i64 {r_sz})");
                    let _ = writeln!(self.out, "  {r_oom} = icmp eq ptr {rp}, null");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {r_oom}, label %{l_r_oom}, label %{l_r_ok}"
                    );
                    let _ = writeln!(self.out, "{l_r_oom}:");
                    self.out.push_str("  call void @abort()\n  unreachable\n");
                    let _ = writeln!(self.out, "{l_r_ok}:");
                    rp
                };
                let res_drop_fn = if res_llvm != "void"
                    && self.tys().needs_cleanup(res_ty, &ParamEnv::default())
                {
                    format!("@{}", self.use_slot_dtor(res_ty))
                } else {
                    "null".to_string()
                };

                let is_susp = self
                    .stackless_suspends
                    .get(c_fn_id.index())
                    .copied()
                    .unwrap_or(false);
                let (task_frame, poll_fn, drop_fn) = if is_susp {
                    let frame = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {frame} = call ptr @__zil_frame_new_{csym}(ptr {env_ptr})"
                    );
                    let drop_sym = format!("__zil_go_drop_f{}_{tid}", self.fn_id.0);
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal void @{drop_sym}(ptr %frame) {{\n\
entry:\n\
  %ep = getelementptr inbounds {{ i32, ptr, ptr }}, ptr %frame, i32 0, i32 2\n\
  %env = load ptr, ptr %ep\n\
  call void @__zil_frame_drop_{csym}(ptr %frame)\n\
  call void @free(ptr %env)\n\
  ret void\n\
}}"
                    );
                    (
                        frame,
                        format!("@__zil_frame_poll_{csym}"),
                        format!("@{drop_sym}"),
                    )
                } else {
                    let direct_sym = format!("__zil_go_direct_f{}_{tid}", self.fn_id.0);
                    let cancel_drop_ir = if self.tys().needs_cleanup(cl_ty, &ParamEnv::default()) {
                        let cl_dtor = self.use_slot_dtor(cl_ty);
                        format!("  call void @{cl_dtor}(ptr %env)\n")
                    } else {
                        String::new()
                    };
                    let run_ir = if res_llvm == "void" {
                        format!("  call void @{csym}(ptr %env)\n")
                    } else {
                        format!(
                            "  %rv = call {res_llvm} @{csym}(ptr %env)\n  store {res_llvm} %rv, ptr %out_ret\n"
                        )
                    };
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal i32 @{direct_sym}(ptr %env, ptr %out_ret, ptr %cancel_ptr) {{\n\
entry:\n\
  %c = load atomic i32, ptr %cancel_ptr acquire, align 4\n\
  %is_c = icmp ne i32 %c, 0\n\
  br i1 %is_c, label %cancelled, label %run\n\
cancelled:\n\
{cancel_drop_ir}\
  ret i32 2\n\
run:\n\
{run_ir}\
  ret i32 0\n\
}}"
                    );
                    (env_ptr, format!("@{direct_sym}"), "@free".to_string())
                };

                let task_h = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {task_h} = call ptr @__zil_async_task_spawn(ptr {scope_ptr}, i32 {pinned}, ptr {task_frame}, ptr {poll_fn}, ptr {drop_fn}, ptr {res_ptr}, ptr {res_drop_fn})"
                );
                let _ = writeln!(self.out, "  store ptr {task_h}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::SelectRace => Err(BodyEmitError::new(
                "suspending structured async intrinsic reached direct-ABI emitter",
            )),
            IntrinsicOp::ScopeArenaNew { .. }
            | IntrinsicOp::ScopeArenaReset
            | IntrinsicOp::ScopePlace { .. }
            | IntrinsicOp::ScopeTryPlace { .. }
            | IntrinsicOp::ScopeMergeBegin { .. }
            | IntrinsicOp::ScopeMergeCommit { .. }
            | IntrinsicOp::ScopeMergeRollback { .. }
            | IntrinsicOp::CellNew
            | IntrinsicOp::CellGet
            | IntrinsicOp::CellSet
            | IntrinsicOp::CellReplace
            | IntrinsicOp::YieldNow
            | IntrinsicOp::PoolNew
            | IntrinsicOp::PoolPut
            | IntrinsicOp::PoolGet { .. }
            | IntrinsicOp::PoolRemove
            | IntrinsicOp::PoolLen
            | IntrinsicOp::VecNew
            | IntrinsicOp::VecLen
            | IntrinsicOp::VecCapacity
            | IntrinsicOp::VecReserve
            | IntrinsicOp::VecPush
            | IntrinsicOp::VecTryPush
            | IntrinsicOp::VecPop
            | IntrinsicOp::VecTruncate
            | IntrinsicOp::VecBorrow { .. }
            | IntrinsicOp::VecSlice { .. }
            | IntrinsicOp::ManagedCreate
            | IntrinsicOp::ByteBufferNew
            | IntrinsicOp::StoreNew
            | IntrinsicOp::ByteBufferLen
            | IntrinsicOp::StoreLen
            | IntrinsicOp::ByteBufferCapacity
            | IntrinsicOp::StoreCapacity
            | IntrinsicOp::ByteBufferTruncate
            | IntrinsicOp::ByteBufferBorrow
            | IntrinsicOp::StoreSliceBorrow { .. }
            | IntrinsicOp::ByteBufferReserve
            | IntrinsicOp::StoreReserve
            | IntrinsicOp::ByteBufferPush
            | IntrinsicOp::StorePush
            | IntrinsicOp::StorePop
            | IntrinsicOp::StoreBorrow { .. }
            | IntrinsicOp::MutexCreate
            | IntrinsicOp::MutexLock
            | IntrinsicOp::MutexValue
            | IntrinsicOp::MutexUnlock
            | IntrinsicOp::SyncInit
            | IntrinsicOp::SyncLoad
            | IntrinsicOp::SyncLoadOrdered(_)
            | IntrinsicOp::SyncStore
            | IntrinsicOp::SyncStoreOrdered(_)
            | IntrinsicOp::SyncFetchAdd
            | IntrinsicOp::SyncFetchAddOrdered(_)
            | IntrinsicOp::SyncExchangeOrdered(_)
            | IntrinsicOp::SyncCompareExchange
            | IntrinsicOp::SyncCompareExchangeOrdered { .. }
            | IntrinsicOp::CNull
            | IntrinsicOp::CCallback
            | IntrinsicOp::ThreadScope => {
                unreachable!("core intrinsics handled in intrinsics_core")
            }
        }
    }
}
