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
            IntrinsicOp::BoxDynCreate => {
                let arg0 = args
                    .first()
                    .ok_or_else(|| BodyEmitError::new("BoxDynCreate missing value operand"))?;
                let (v0, lt0, concrete_ty_opt) = self.emit_operand(arg0)?;
                let concrete_ty = concrete_ty_opt
                    .ok_or_else(|| BodyEmitError::new("BoxDynCreate missing concrete type"))?;
                let dyn_id = if let Some(TyKind::ErrorUnion { ok, .. }) = self.tys().get(d_ty) {
                    if let Some(TyKind::BoxDyn { def: id, .. }) = self.tys().get(*ok) {
                        *id
                    } else {
                        return Err(BodyEmitError::new("BoxDynCreate ok arm is not BoxDyn"));
                    }
                } else {
                    return Err(BodyEmitError::new(
                        "BoxDynCreate destination is not ErrorUnion",
                    ));
                };
                let vt_idx = self
                    .module
                    .dyn_impls
                    .iter()
                    .position(|d| d.dyn_id == dyn_id && d.concrete_ty == concrete_ty)
                    .ok_or_else(|| {
                        BodyEmitError::new(format!(
                            "BoxDynCreate missing DynImpl for ({dyn_id:?}, {concrete_ty:?})"
                        ))
                    })?;
                let d_llvm = llvm_ty(self.module, d_ty)?;
                let c_stor = llvm_storage_ty(self.module, concrete_ty)?;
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
            IntrinsicOp::SerialExecNew => {
                let s = self.fresh();
                let _ = writeln!(self.out, "  {s} = call ptr @__zil_serial_exec_new()");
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
            IntrinsicOp::GoSpawn | IntrinsicOp::TaskReserveStart => {
                let is_reserved = op == IntrinsicOp::TaskReserveStart;
                let expected_args = if is_reserved { 3 } else { 2 };
                if args.len() != expected_args {
                    return Err(BodyEmitError::new(if is_reserved {
                        "TaskReserveStart expects (&mut AsyncTaskScope, AsyncTaskReservation, closure)"
                    } else {
                        "GoSpawn expects (&mut AsyncTaskScope, closure)"
                    }));
                }
                let (sref_v, _, _) = self.emit_operand(&args[0])?;
                let scope_ptr = self.fresh();
                let _ = writeln!(self.out, "  {scope_ptr} = load ptr, ptr {sref_v}");

                let res_ptr_arg = if is_reserved {
                    let (rv, _, _) = self.emit_operand(&args[1])?;
                    Some(rv)
                } else {
                    None
                };

                let cl_arg_idx = if is_reserved { 2 } else { 1 };
                let (cl_v, cl_lt, cl_ty_opt) = self.emit_operand(&args[cl_arg_idx])?;
                let cl_ty = cl_ty_opt
                    .ok_or_else(|| BodyEmitError::new("GoSpawn closure operand missing type"))?;
                let Some(TyKind::Closure { def, .. }) = self.tys().get(cl_ty).cloned() else {
                    return Err(BodyEmitError::new(
                        "GoSpawn closure argument is not a closure",
                    ));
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

                // Allocate one contiguous zeroed block `(task + env + res + inline_frame)`
                // from the owning scope (reusing finished detached task blocks in O(1)).
                let cl_stor = llvm_storage_ty(self.module, cl_ty)?;
                let tid = self.tmp;
                self.tmp += 1;

                let t_sz_p = self.fresh();
                let t_sz_raw = self.fresh();
                let t_sz_a0 = self.fresh();
                let env_off = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {t_sz_p} = getelementptr %__zil_async_task, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {t_sz_raw} = ptrtoint ptr {t_sz_p} to i64");
                let _ = writeln!(self.out, "  {t_sz_a0} = add i64 {t_sz_raw}, 15");
                let _ = writeln!(self.out, "  {env_off} = and i64 {t_sz_a0}, -16");

                let cl_sz_p = self.fresh();
                let cl_sz_raw = self.fresh();
                let cl_sz_a0 = self.fresh();
                let cl_sz_al = self.fresh();
                let res_off = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cl_sz_p} = getelementptr {cl_stor}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {cl_sz_raw} = ptrtoint ptr {cl_sz_p} to i64");
                let _ = writeln!(self.out, "  {cl_sz_a0} = add i64 {cl_sz_raw}, 15");
                let _ = writeln!(self.out, "  {cl_sz_al} = and i64 {cl_sz_a0}, -16");
                let _ = writeln!(self.out, "  {res_off} = add i64 {env_off}, {cl_sz_al}");

                let res_llvm = llvm_ty(self.module, res_ty)?;
                let frame_off = if res_llvm == "void" {
                    res_off.clone()
                } else {
                    let res_stor = llvm_storage_ty(self.module, res_ty)?;
                    let r_sz_p = self.fresh();
                    let r_sz_raw = self.fresh();
                    let r_sz_a0 = self.fresh();
                    let r_sz_al = self.fresh();
                    let fo = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {r_sz_p} = getelementptr {res_stor}, ptr null, i32 1"
                    );
                    let _ = writeln!(self.out, "  {r_sz_raw} = ptrtoint ptr {r_sz_p} to i64");
                    let _ = writeln!(self.out, "  {r_sz_a0} = add i64 {r_sz_raw}, 15");
                    let _ = writeln!(self.out, "  {r_sz_al} = and i64 {r_sz_a0}, -16");
                    let _ = writeln!(self.out, "  {fo} = add i64 {res_off}, {r_sz_al}");
                    fo
                };

                let is_susp = self
                    .stackless_suspends
                    .get(c_fn_id.index())
                    .copied()
                    .unwrap_or(false);
                let inline_layout = if is_susp {
                    self.inline_frames
                        .layout(c_fn_id)
                        .filter(|layout| layout.inlineable)
                } else {
                    None
                };

                let total_sz = if let Some(layout) = inline_layout {
                    let fsz_p = self.fresh();
                    let fsz_raw = self.fresh();
                    let fsz_a0 = self.fresh();
                    let fsz_al = self.fresh();
                    let tot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {fsz_p} = getelementptr {}, ptr null, i32 1",
                        layout.frame_ty
                    );
                    let _ = writeln!(self.out, "  {fsz_raw} = ptrtoint ptr {fsz_p} to i64");
                    let _ = writeln!(self.out, "  {fsz_a0} = add i64 {fsz_raw}, 15");
                    let _ = writeln!(self.out, "  {fsz_al} = and i64 {fsz_a0}, -16");
                    let _ = writeln!(self.out, "  {tot} = add i64 {frame_off}, {fsz_al}");
                    tot
                } else {
                    frame_off.clone()
                };

                let task_mem = self.fresh();
                if let Some(res_arg) = res_ptr_arg.as_deref() {
                    let _ = writeln!(
                        self.out,
                        "  {task_mem} = call ptr @__zil_async_scope_alloc_task_reserved(ptr {scope_ptr}, ptr {res_arg}, i64 {total_sz})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {task_mem} = call ptr @__zil_async_scope_alloc_task(ptr {scope_ptr}, i64 {total_sz})"
                    );
                }
                let env_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {env_ptr} = getelementptr inbounds i8, ptr {task_mem}, i64 {env_off}"
                );
                if cl_lt != "void" {
                    let _ = writeln!(self.out, "  store {cl_lt} {cl_v}, ptr {env_ptr}");
                }

                let res_ptr = if res_llvm == "void" {
                    "null".to_string()
                } else {
                    let rp = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {rp} = getelementptr inbounds i8, ptr {task_mem}, i64 {res_off}"
                    );
                    rp
                };
                let res_drop_fn = if res_llvm != "void"
                    && self.tys().needs_cleanup(res_ty, &ParamEnv::default())
                {
                    format!("@{}", self.use_slot_dtor(res_ty))
                } else {
                    "null".to_string()
                };

                let (task_frame, poll_fn, drop_fn) = if is_susp {
                    if let Some(layout) = inline_layout {
                        let frame = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {frame} = getelementptr inbounds i8, ptr {task_mem}, i64 {frame_off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_frame_init_{csym}(ptr {frame}, ptr {env_ptr})"
                        );
                        let drop_sym = if layout.uses_wait_node {
                            format!("@__zil_frame_deinit_{csym}")
                        } else {
                            "null".to_string()
                        };
                        (frame, format!("@__zil_frame_poll_{csym}"), drop_sym)
                    } else {
                        let frame = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {frame} = call ptr @__zil_frame_new_{csym}(ptr {env_ptr})"
                        );
                        (
                            frame,
                            format!("@__zil_frame_poll_{csym}"),
                            format!("@__zil_frame_drop_{csym}"),
                        )
                    }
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
                    (env_ptr, format!("@{direct_sym}"), "null".to_string())
                };

                let task_h = self.fresh();
                if let Some(res_arg) = res_ptr_arg {
                    let _ = writeln!(
                        self.out,
                        "  {task_h} = call ptr @__zil_async_task_spawn_reserved(ptr {scope_ptr}, ptr {res_arg}, ptr {task_mem}, i32 {pinned}, ptr {task_frame}, ptr {poll_fn}, ptr {drop_fn}, ptr {res_ptr}, ptr {res_drop_fn})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {task_h} = call ptr @__zil_async_task_spawn(ptr {scope_ptr}, ptr {task_mem}, i32 {pinned}, ptr {task_frame}, ptr {poll_fn}, ptr {drop_fn}, ptr {res_ptr}, ptr {res_drop_fn})"
                    );
                }
                let _ = writeln!(self.out, "  store ptr {task_h}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskGroupNew => {
                let (cap_v, _, _) = self.emit_operand(&args[0])?;
                let grp = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {grp} = call ptr @__zil_async_group_new(i64 {cap_v})"
                );
                let _ = writeln!(self.out, "  store ptr {grp}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskGroupCapacity => {
                let (gref_v, _, _) = self.emit_operand(&args[0])?;
                let grp = self.fresh();
                let cap = self.fresh();
                let _ = writeln!(self.out, "  {grp} = load ptr, ptr {gref_v}");
                let _ = writeln!(
                    self.out,
                    "  {cap} = call i64 @__zil_async_group_capacity(ptr {grp})"
                );
                let _ = writeln!(self.out, "  store i64 {cap}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskGroupAvailable => {
                let (gref_v, _, _) = self.emit_operand(&args[0])?;
                let grp = self.fresh();
                let avail = self.fresh();
                let _ = writeln!(self.out, "  {grp} = load ptr, ptr {gref_v}");
                let _ = writeln!(
                    self.out,
                    "  {avail} = call i64 @__zil_async_group_available(ptr {grp})"
                );
                let _ = writeln!(self.out, "  store i64 {avail}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::TaskTryReserve => {
                let grp_ptr = if let Some(garg) = args.get(1) {
                    let (gref_v, _, _) = self.emit_operand(garg)?;
                    let g = self.fresh();
                    let _ = writeln!(self.out, "  {g} = load ptr, ptr {gref_v}");
                    g
                } else {
                    "null".to_string()
                };
                let res_h = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {res_h} = call ptr @__zil_async_group_try_reserve(ptr {grp_ptr})"
                );
                let is_some = self.fresh();
                let _ = writeln!(self.out, "  {is_some} = icmp ne ptr {res_h}, null");
                let niche = if let Some(TyKind::Adt { adt, args: d_args }) = self.tys().get(d_ty) {
                    niche_zero_option(self.tys(), *adt, *d_args)
                } else {
                    None
                };
                if niche.is_some() {
                    let _ = writeln!(self.out, "  store ptr {res_h}, ptr {d_ptr}");
                } else {
                    let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                    let tid = self.tmp;
                    self.tmp += 1;
                    let l_some = format!("tr_some_{tid}");
                    let l_none = format!("tr_none_{tid}");
                    let l_done = format!("tr_done_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_some}, label %{l_some}, label %{l_none}"
                    );
                    let _ = writeln!(self.out, "{l_some}:");
                    let tag1 = self.fresh();
                    let pay1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 1, ptr {tag1}");
                    let _ = writeln!(
                        self.out,
                        "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 0"
                    );
                    let _ = writeln!(self.out, "  store ptr {res_h}, ptr {pay1}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let tag0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_done}:");
                }
                Ok(())
            }
            IntrinsicOp::TaskIsReady => {
                if args.len() != 1 {
                    return Err(BodyEmitError::new("TaskIsReady expects (&Task<@s, T>)"));
                }
                let (tref_v, _, _) = self.emit_operand(&args[0])?;
                let task_ptr = self.fresh();
                let ready = self.fresh();
                let _ = writeln!(self.out, "  {task_ptr} = load ptr, ptr {tref_v}");
                let _ = writeln!(
                    self.out,
                    "  {ready} = call i1 @__zil_async_task_is_ready(ptr {task_ptr})"
                );
                let _ = writeln!(self.out, "  store i1 {ready}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::AsyncWakeI32 | IntrinsicOp::AsyncWakeI64 => {
                let (addr_v, _, _) = self.emit_operand(&args[0])?;
                let (all_v, _, _) = self.emit_operand(&args[1])?;
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_wake_addr(ptr {addr_v}, i1 {all_v})"
                );
                Ok(())
            }
            IntrinsicOp::AsyncTaskScopeEpoch => {
                let (tref_v, _, _) = self.emit_operand(&args[0])?;
                let t = self.fresh();
                let ep = self.fresh();
                let _ = writeln!(self.out, "  {t} = load ptr, ptr {tref_v}");
                let _ = writeln!(
                    self.out,
                    "  {ep} = call i32 @__zil_async_task_scope_epoch(ptr {t})"
                );
                let _ = writeln!(self.out, "  store i32 {ep}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::AsyncIoClose => {
                let Some(fd_arg) = args.first() else {
                    return Err(BodyEmitError::new("async.io_close expects 1 argument (fd)"));
                };
                let (fd_v, _, _) = self.emit_operand(fd_arg)?;
                let _ = writeln!(self.out, "  call void @__zil_async_io_close(i64 {fd_v})");
                Ok(())
            }
            IntrinsicOp::TaskScopeWait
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
            | IntrinsicOp::AsyncIoWait => Err(BodyEmitError::new(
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
            | IntrinsicOp::VecIntoIter
            | IntrinsicOp::VecIntoIterNext
            | IntrinsicOp::VecIntoIterLen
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
            | IntrinsicOp::CCallback => {
                unreachable!("core intrinsics handled in intrinsics_core")
            }
        }
    }
}
