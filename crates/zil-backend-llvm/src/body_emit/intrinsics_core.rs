use super::*;

impl<'a> FnEmitter<'a> {
    pub(super) fn emit_intrinsic(
        &mut self,
        op: IntrinsicOp,
        args: &[Operand],
        d_ptr: &str,
        d_ty: TyId,
    ) -> Result<(), BodyEmitError> {
        match op {
            IntrinsicOp::ScopeArenaNew { addr } => {
                let (cap_v, _, _) = self.emit_operand(&args[0])?;
                let hdr = self.fresh();
                match addr {
                    ScopeAddr::Native => {
                        let _ = writeln!(
                            self.out,
                            "  {hdr} = call ptr @__zil_scope_arena_new(i64 {cap_v})"
                        );
                    }
                    ScopeAddr::U32 => {
                        let is_z = self.fresh();
                        let cap_eff = self.fresh();
                        let _ = writeln!(self.out, "  {is_z} = icmp eq i64 {cap_v}, 0");
                        let _ = writeln!(
                            self.out,
                            "  {cap_eff} = select i1 {is_z}, i64 16777216, i64 {cap_v}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  {hdr} = call ptr @__zil_compact_arena_new(i64 {cap_eff}, i64 4096)"
                        );
                    }
                    ScopeAddr::U16 => {
                        let is_z = self.fresh();
                        let cap_eff = self.fresh();
                        let _ = writeln!(self.out, "  {is_z} = icmp eq i64 {cap_v}, 0");
                        let _ = writeln!(
                            self.out,
                            "  {cap_eff} = select i1 {is_z}, i64 65536, i64 {cap_v}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  {hdr} = call ptr @__zil_compact_arena_new(i64 {cap_eff}, i64 64)"
                        );
                    }
                }
                let _ = writeln!(self.out, "  store ptr {hdr}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ScopeArenaReset => {
                let (aref, _, aref_ty) = self.emit_operand(&args[0])?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {aref}");
                let addr = aref_ty
                    .and_then(|t| match self.tys().get(t) {
                        Some(TyKind::Ref { pointee, .. }) => match self.tys().get(*pointee) {
                            Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr })) => Some(*addr),
                            _ => None,
                        },
                        _ => None,
                    })
                    .unwrap_or(ScopeAddr::Native);
                match addr {
                    ScopeAddr::Native => {
                        let _ =
                            writeln!(self.out, "  call void @__zil_scope_arena_reset(ptr {hdr})");
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_compact_arena_reset(ptr {hdr})"
                        );
                    }
                }
                Ok(())
            }
            IntrinsicOp::ScopePlace { addr } => {
                let (aref, _, _) = self.emit_operand(&args[0])?;
                let (val, val_lt, val_ty_opt) = self.emit_operand(&args[1])?;
                let val_ty = val_ty_opt
                    .or_else(|| match self.tys().get(d_ty) {
                        Some(TyKind::ScopePtr { pointee, .. }) => Some(*pointee),
                        _ => None,
                    })
                    .ok_or_else(|| BodyEmitError::new("ScopePlace missing value type"))?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {aref}");
                let (sz, al) = if val_lt == "void" {
                    ("0".to_string(), "1".to_string())
                } else {
                    let (sz_u, al_u) = type_storage_size_align(self.module, val_ty)?;
                    (sz_u.to_string(), al_u.to_string())
                };
                let needs_drop = self.tys().needs_cleanup(val_ty, &ParamEnv::default());
                let tid = self.tmp;
                self.tmp += 1;
                let l_ok = format!("sp_ok_{tid}");
                let l_oom = format!("sp_oom_{tid}");
                match addr {
                    ScopeAddr::Native => {
                        let slot = self.fresh();
                        let ok = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {slot} = call ptr @__zil_scope_arena_alloc(ptr {hdr}, i64 {sz}, i64 {al})"
                        );
                        let _ = writeln!(self.out, "  {ok} = icmp ne ptr {slot}, null");
                        let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_oom}");
                        let _ = writeln!(self.out, "{l_oom}:");
                        self.emit_trap();
                        let _ = writeln!(self.out, "  unreachable");
                        let _ = writeln!(self.out, "{l_ok}:");
                        if val_lt != "void" {
                            let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {slot}");
                        }
                        if needs_drop {
                            let dtor_sym = self.use_slot_dtor(val_ty);
                            let dok = self.fresh();
                            let l_dok = format!("sp_dok_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {dok} = call i1 @__zil_scope_arena_push_dtor(ptr {hdr}, ptr @{dtor_sym}, ptr {slot})"
                            );
                            let _ =
                                writeln!(self.out, "  br i1 {dok}, label %{l_dok}, label %{l_oom}");
                            let _ = writeln!(self.out, "{l_dok}:");
                        }
                        let _ = writeln!(self.out, "  store ptr {slot}, ptr {d_ptr}");
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let off_lt = if addr == ScopeAddr::U32 { "i32" } else { "i16" };
                        let off64 = self.fresh();
                        let ok = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {off64} = call i64 @__zil_compact_arena_alloc(ptr {hdr}, i64 {sz}, i64 {al})"
                        );
                        let _ = writeln!(self.out, "  {ok} = icmp ne i64 {off64}, 0");
                        let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_oom}");
                        let _ = writeln!(self.out, "{l_oom}:");
                        self.emit_trap();
                        let _ = writeln!(self.out, "  unreachable");
                        let _ = writeln!(self.out, "{l_ok}:");
                        let base = self.fresh();
                        let slot = self.fresh();
                        let _ = writeln!(self.out, "  {base} = load ptr, ptr {hdr}");
                        let _ = writeln!(
                            self.out,
                            "  {slot} = getelementptr inbounds i8, ptr {base}, i64 {off64}"
                        );
                        if val_lt != "void" {
                            let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {slot}");
                        }
                        if needs_drop {
                            let dtor_sym = self.use_slot_dtor(val_ty);
                            let dok = self.fresh();
                            let l_dok = format!("sp_dok_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {dok} = call i1 @__zil_compact_arena_push_dtor(ptr {hdr}, ptr @{dtor_sym}, ptr {slot})"
                            );
                            let _ =
                                writeln!(self.out, "  br i1 {dok}, label %{l_dok}, label %{l_oom}");
                            let _ = writeln!(self.out, "{l_dok}:");
                        }
                        let off_tr = self.fresh();
                        let _ = writeln!(self.out, "  {off_tr} = trunc i64 {off64} to {off_lt}");
                        let _ = writeln!(self.out, "  store {off_lt} {off_tr}, ptr {d_ptr}");
                    }
                }
                Ok(())
            }
            IntrinsicOp::ScopeTryPlace { addr } => {
                let (aref, _, _) = self.emit_operand(&args[0])?;
                let (val, val_lt, val_ty_opt) = self.emit_operand(&args[1])?;
                let val_ty = val_ty_opt
                    .or_else(|| match self.tys().get(d_ty) {
                        Some(TyKind::ErrorUnion { ok, .. }) => match self.tys().get(*ok) {
                            Some(TyKind::ScopePtr { pointee, .. }) => Some(*pointee),
                            _ => None,
                        },
                        _ => None,
                    })
                    .ok_or_else(|| BodyEmitError::new("ScopeTryPlace missing value type"))?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {aref}");
                let (sz, al) = if val_lt == "void" {
                    ("0".to_string(), "1".to_string())
                } else {
                    let (sz_u, al_u) = type_storage_size_align(self.module, val_ty)?;
                    (sz_u.to_string(), al_u.to_string())
                };
                let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                let err_ty = match self.tys().get(d_ty) {
                    Some(TyKind::ErrorUnion { err, .. }) => *err,
                    _ => return Err(BodyEmitError::new("ScopeTryPlace dest not ErrorUnion")),
                };
                let err_llvm = llvm_storage_ty(self.module, err_ty)?;
                let needs_drop = self.tys().needs_cleanup(val_ty, &ParamEnv::default());
                let tid = self.tmp;
                self.tmp += 1;
                let l_ok = format!("stp_ok_{tid}");
                let l_err = format!("stp_err_{tid}");
                let l_done = format!("stp_done_{tid}");
                match addr {
                    ScopeAddr::Native => {
                        let slot = self.fresh();
                        let ok = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {slot} = call ptr @__zil_scope_arena_alloc(ptr {hdr}, i64 {sz}, i64 {al})"
                        );
                        let _ = writeln!(self.out, "  {ok} = icmp ne ptr {slot}, null");
                        let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_err}");
                        let _ = writeln!(self.out, "{l_ok}:");
                        if needs_drop {
                            let dtor_sym = self.use_slot_dtor(val_ty);
                            let dok = self.fresh();
                            let l_dok = format!("stp_dok_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {dok} = call i1 @__zil_scope_arena_push_dtor(ptr {hdr}, ptr @{dtor_sym}, ptr {slot})"
                            );
                            let _ =
                                writeln!(self.out, "  br i1 {dok}, label %{l_dok}, label %{l_err}");
                            let _ = writeln!(self.out, "{l_dok}:");
                        }
                        if val_lt != "void" {
                            let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {slot}");
                        }
                        let tag_p = self.fresh();
                        let ok_p = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {tag_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                        );
                        let _ = writeln!(self.out, "  store i1 1, ptr {tag_p}");
                        let ok_slot = error_union_arm_llvm_slot_from_ty(self.module, d_ty, true)?;
                        let _ = writeln!(
                            self.out,
                            "  {ok_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {ok_slot}"
                        );
                        let _ = writeln!(self.out, "  store ptr {slot}, ptr {ok_p}");
                        let _ = writeln!(self.out, "  br label %{l_done}");
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let off_lt = if addr == ScopeAddr::U32 { "i32" } else { "i16" };
                        let off64 = self.fresh();
                        let ok = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {off64} = call i64 @__zil_compact_arena_alloc(ptr {hdr}, i64 {sz}, i64 {al})"
                        );
                        let _ = writeln!(self.out, "  {ok} = icmp ne i64 {off64}, 0");
                        let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_err}");
                        let _ = writeln!(self.out, "{l_ok}:");
                        let base = self.fresh();
                        let slot = self.fresh();
                        let _ = writeln!(self.out, "  {base} = load ptr, ptr {hdr}");
                        let _ = writeln!(
                            self.out,
                            "  {slot} = getelementptr inbounds i8, ptr {base}, i64 {off64}"
                        );
                        if needs_drop {
                            let dtor_sym = self.use_slot_dtor(val_ty);
                            let dok = self.fresh();
                            let l_dok = format!("stp_dok_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {dok} = call i1 @__zil_compact_arena_push_dtor(ptr {hdr}, ptr @{dtor_sym}, ptr {slot})"
                            );
                            let _ =
                                writeln!(self.out, "  br i1 {dok}, label %{l_dok}, label %{l_err}");
                            let _ = writeln!(self.out, "{l_dok}:");
                        }
                        if val_lt != "void" {
                            let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {slot}");
                        }
                        let tag_p = self.fresh();
                        let ok_p = self.fresh();
                        let off_tr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {tag_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                        );
                        let _ = writeln!(self.out, "  store i1 1, ptr {tag_p}");
                        let ok_slot = error_union_arm_llvm_slot_from_ty(self.module, d_ty, true)?;
                        let _ = writeln!(
                            self.out,
                            "  {ok_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {ok_slot}"
                        );
                        let _ = writeln!(self.out, "  {off_tr} = trunc i64 {off64} to {off_lt}");
                        let _ = writeln!(self.out, "  store {off_lt} {off_tr}, ptr {ok_p}");
                        let _ = writeln!(self.out, "  br label %{l_done}");
                    }
                }
                let _ = writeln!(self.out, "{l_err}:");
                let etag_p = self.fresh();
                let err_p = self.fresh();
                let ef_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {etag_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {etag_p}");
                let err_slot = error_union_arm_llvm_slot_from_ty(self.module, d_ty, false)?;
                let _ = writeln!(
                    self.out,
                    "  {err_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {err_slot}"
                );
                let _ = writeln!(
                    self.out,
                    "  {ef_p} = getelementptr inbounds {err_llvm}, ptr {err_p}, i32 0, i32 0"
                );
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {ef_p}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {ef_p}");
                }
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::ScopeMergeBegin { addr } => {
                let (parent_ref, _, _) = self.emit_operand(&args[0])?;
                let parent_hdr = self.fresh();
                let _ = writeln!(self.out, "  {parent_hdr} = load ptr, ptr {parent_ref}");
                let lane_hdr = self.fresh();
                match addr {
                    ScopeAddr::Native => {
                        let _ = writeln!(
                            self.out,
                            "  {lane_hdr} = call ptr @__zil_scope_merge_begin(ptr {parent_hdr})"
                        );
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let _ = writeln!(
                            self.out,
                            "  {lane_hdr} = call ptr @__zil_compact_merge_begin(ptr {parent_hdr})"
                        );
                    }
                }
                let _ = writeln!(self.out, "  store ptr {lane_hdr}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ScopeMergeCommit { addr } => {
                let (parent_ref, _, _) = self.emit_operand(&args[0])?;
                let (lane_hdr, _, _) = self.emit_operand(&args[1])?;
                let (res_val, res_lt, _) = self.emit_operand(&args[2])?;
                let parent_hdr = self.fresh();
                let _ = writeln!(self.out, "  {parent_hdr} = load ptr, ptr {parent_ref}");
                match addr {
                    ScopeAddr::Native => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_scope_merge_commit(ptr {parent_hdr}, ptr {lane_hdr})"
                        );
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_compact_merge_commit(ptr {parent_hdr}, ptr {lane_hdr})"
                        );
                    }
                }
                if res_lt != "void" {
                    let _ = writeln!(self.out, "  store {res_lt} {res_val}, ptr {d_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::ScopeMergeRollback { addr } => {
                let (parent_ref, _, _) = self.emit_operand(&args[0])?;
                let (lane_hdr, _, _) = self.emit_operand(&args[1])?;
                let parent_hdr = self.fresh();
                let _ = writeln!(self.out, "  {parent_hdr} = load ptr, ptr {parent_ref}");
                match addr {
                    ScopeAddr::Native => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_scope_merge_rollback(ptr {parent_hdr}, ptr {lane_hdr})"
                        );
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_compact_merge_rollback(ptr {parent_hdr}, ptr {lane_hdr})"
                        );
                    }
                }
                Ok(())
            }
            IntrinsicOp::CellNew => {
                let (val, val_lt, _) = self.emit_operand(&args[0])?;
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {d_ptr}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {d_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::CellGet => {
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let d_lt = llvm_ty(self.module, d_ty)?;
                if d_lt != "void" {
                    let v = self.fresh();
                    let _ = writeln!(self.out, "  {v} = load {d_lt}, ptr {cell_ptr}");
                    let _ = writeln!(self.out, "  store {d_lt} {v}, ptr {d_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::CellSet => {
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (val, val_lt, val_ty) = self.emit_operand(&args[1])?;
                if let Some(vt) = val_ty {
                    self.emit_drop_ptr(&cell_ptr, vt)?;
                }
                if val_lt != "void" {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {cell_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::CellReplace => {
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (val, val_lt, _) = self.emit_operand(&args[1])?;
                if val_lt != "void" {
                    let old = self.fresh();
                    let _ = writeln!(self.out, "  {old} = load {val_lt}, ptr {cell_ptr}");
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {cell_ptr}");
                    let _ = writeln!(self.out, "  store {val_lt} {old}, ptr {d_ptr}");
                }
                Ok(())
            }
            IntrinsicOp::PoolNew => {
                let elem_ty = match self.tys().get(d_ty) {
                    Some(TyKind::Opaque(OpaqueTy::Pool { element })) => *element,
                    _ => return Err(BodyEmitError::new("PoolNew dest is not Pool<T>")),
                };
                let (elem_sz, elem_al) = type_storage_size_align(self.module, elem_ty)?;
                let dtor_arg = if self.tys().needs_cleanup(elem_ty, &ParamEnv::default()) {
                    format!("@{}", self.use_slot_dtor(elem_ty))
                } else {
                    "null".to_string()
                };
                let hdr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {hdr} = call ptr @__zil_pool_new(i64 {elem_sz}, i64 {elem_al}, ptr {dtor_arg})"
                );
                let _ = writeln!(self.out, "  store ptr {hdr}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::PoolPut => {
                let (pref, _, _) = self.emit_operand(&args[0])?;
                let (val, val_lt, _) = self.emit_operand(&args[1])?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {pref}");
                let key_slot = self.alloc_entry("i64");
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = call ptr @__zil_pool_alloc_slot(ptr {hdr}, ptr {key_slot})"
                );
                if val_lt != "void" {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {slot}");
                }
                let key = self.fresh();
                let _ = writeln!(self.out, "  {key} = load i64, ptr {key_slot}");
                let _ = writeln!(self.out, "  store i64 {key}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::PoolGet { .. } => {
                let (pref, _, _) = self.emit_operand(&args[0])?;
                let (key, _, _) = self.emit_operand(&args[1])?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {pref}");
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = call ptr @__zil_pool_lookup(ptr {hdr}, i64 {key})"
                );
                let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                let is_some = self.fresh();
                let _ = writeln!(self.out, "  {is_some} = icmp ne ptr {slot}, null");
                let tid = self.tmp;
                self.tmp += 1;
                let l_some = format!("pg_some_{tid}");
                let l_none = format!("pg_none_{tid}");
                let l_done = format!("pg_done_{tid}");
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
                let (some_slot, some_field) = option_some_llvm_slot(self.module, d_ty)?;
                let _ = writeln!(
                    self.out,
                    "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {some_slot}, i32 {some_field}"
                );
                let _ = writeln!(self.out, "  store ptr {slot}, ptr {pay1}");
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
                Ok(())
            }
            IntrinsicOp::PoolRemove => {
                let (pref, _, pref_ty) = self.emit_operand(&args[0])?;
                let (key, _, _) = self.emit_operand(&args[1])?;
                let elem_ty = pref_ty
                    .and_then(|t| match self.tys().get(t) {
                        Some(TyKind::Ref { pointee, .. }) => match self.tys().get(*pointee) {
                            Some(TyKind::Opaque(OpaqueTy::Pool { element })) => Some(*element),
                            _ => None,
                        },
                        _ => None,
                    })
                    .ok_or_else(|| BodyEmitError::new("PoolRemove arg0 is not &mut Pool<T>"))?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {pref}");
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = call ptr @__zil_pool_remove(ptr {hdr}, i64 {key})"
                );
                let is_some = self.fresh();
                let _ = writeln!(self.out, "  {is_some} = icmp ne ptr {slot}, null");
                let tid = self.tmp;
                self.tmp += 1;
                let l_some = format!("pr_some_{tid}");
                let l_none = format!("pr_none_{tid}");
                let l_done = format!("pr_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_some}, label %{l_some}, label %{l_none}"
                );
                let niche = if let Some(TyKind::Adt { adt, args: d_args }) = self.tys().get(d_ty) {
                    niche_zero_option(self.tys(), *adt, *d_args)
                } else {
                    None
                };
                if let Some((_, lt, zero)) = niche {
                    let _ = writeln!(self.out, "{l_some}:");
                    let v = self.fresh();
                    let _ = writeln!(self.out, "  {v} = load {lt}, ptr {slot}");
                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                } else {
                    let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                    let elem_lt = llvm_ty(self.module, elem_ty)?;
                    let _ = writeln!(self.out, "{l_some}:");
                    let tag1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 1, ptr {tag1}");
                    if elem_lt != "void" {
                        let v = self.fresh();
                        let pay1 = self.fresh();
                        let (some_slot, some_field) = option_some_llvm_slot(self.module, d_ty)?;
                        let _ = writeln!(self.out, "  {v} = load {elem_lt}, ptr {slot}");
                        let _ = writeln!(
                            self.out,
                            "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {some_slot}, i32 {some_field}"
                        );
                        let _ = writeln!(self.out, "  store {elem_lt} {v}, ptr {pay1}");
                    }
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let tag0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                }
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::PoolLen => {
                let (pref, _, _) = self.emit_operand(&args[0])?;
                let hdr = self.fresh();
                let _ = writeln!(self.out, "  {hdr} = load ptr, ptr {pref}");
                let len = self.fresh();
                let _ = writeln!(self.out, "  {len} = call i64 @__zil_pool_len(ptr {hdr})");
                let _ = writeln!(self.out, "  store i64 {len}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecNew => {
                // Inline header `{ ptr data, i64 len, i64 cap }`, zero-initialized without heap allocation.
                let _ = writeln!(
                    self.out,
                    "  store {{ ptr, i64, i64 }} zeroinitializer, ptr {d_ptr}"
                );
                Ok(())
            }
            IntrinsicOp::VecLen => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let val = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {val} = load i64, ptr {slot}, !range !{len_range}"
                );
                let _ = writeln!(self.out, "  store i64 {val}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecCapacity => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let val = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {val} = load i64, ptr {slot}, !range !{len_range}"
                );
                let _ = writeln!(self.out, "  store i64 {val}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecSlice { .. } => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let len = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let out_p0 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {out_p0} = getelementptr inbounds {{ ptr, i64 }}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store ptr {data}, ptr {out_p0}");
                let out_p1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {out_p1} = getelementptr inbounds {{ ptr, i64 }}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i64 {len}, ptr {out_p1}");
                Ok(())
            }
            IntrinsicOp::VecReserve => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (need, _, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let cap_slot = self.fresh();
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {cap_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let cur_cap = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {cur_cap} = load i64, ptr {cap_slot}, !range !{len_range}"
                );
                let is_neg = self.fresh();
                let _ = writeln!(self.out, "  {is_neg} = icmp slt i64 {need}, 0");
                let check_bb = self.fresh();
                let grow_bb = self.fresh();
                let commit_bb = self.fresh();
                let fail_bb = self.fresh();
                let ok_bb = self.fresh();
                let done_bb = self.fresh();
                let (ckl, gl, cl, fl, ol, dl) = (
                    &check_bb[1..],
                    &grow_bb[1..],
                    &commit_bb[1..],
                    &fail_bb[1..],
                    &ok_bb[1..],
                    &done_bb[1..],
                );
                let _ = writeln!(self.out, "  br i1 {is_neg}, label %{fl}, label %{ckl}");
                let _ = writeln!(self.out, "{ckl}:");
                let need_grow = self.fresh();
                let _ = writeln!(self.out, "  {need_grow} = icmp sgt i64 {need}, {cur_cap}");
                let _ = writeln!(self.out, "  br i1 {need_grow}, label %{gl}, label %{ol}");
                let _ = writeln!(self.out, "{gl}:");
                let sz_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {elem_llvm}, ptr null, i32 1"
                );
                let elem_sz = self.fresh();
                let _ = writeln!(self.out, "  {elem_sz} = ptrtoint ptr {sz_ptr} to i64");
                let old_data = self.fresh();
                let _ = writeln!(self.out, "  {old_data} = load ptr, ptr {data_slot}");
                let new_data = self.fresh();
                if type_needs_aligned_heap(self.module, elem)? {
                    let (_, elem_al) = type_storage_size_align(self.module, elem)?;
                    let _ = writeln!(
                        self.out,
                        "  {new_data} = call ptr @__zil_vec_try_realloc_aligned(ptr {old_data}, i64 {cur_cap}, i64 {need}, i64 {elem_sz}, i64 {elem_al})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {new_data} = call ptr @__zil_vec_try_realloc(ptr {old_data}, i64 {need}, i64 {elem_sz})"
                    );
                }
                let ok_grow = self.fresh();
                let _ = writeln!(self.out, "  {ok_grow} = icmp ne ptr {new_data}, null");
                let _ = writeln!(self.out, "  br i1 {ok_grow}, label %{cl}, label %{fl}");
                let _ = writeln!(self.out, "{cl}:");
                let _ = writeln!(self.out, "  store ptr {new_data}, ptr {data_slot}");
                let _ = writeln!(self.out, "  store i64 {need}, ptr {cap_slot}");
                let _ = writeln!(self.out, "  store i1 1, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{fl}:");
                let _ = writeln!(self.out, "  store i1 0, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{ol}:");
                let _ = writeln!(self.out, "  store i1 1, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            IntrinsicOp::VecTryPush => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (val, val_lt, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let cap_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cap_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let len = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let cap = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cap} = load i64, ptr {cap_slot}, !range !{len_range}"
                );
                let has_space = self.fresh();
                let _ = writeln!(self.out, "  {has_space} = icmp slt i64 {len}, {cap}");
                let write_bb = self.fresh();
                let fail_bb = self.fresh();
                let done_bb = self.fresh();
                let (wl, fl, dl) = (&write_bb[1..], &fail_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {has_space}, label %{wl}, label %{fl}");
                let _ = writeln!(self.out, "{wl}:");
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                let dst = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dst} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {len}"
                );
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {dst}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {dst}");
                }
                let next_len = self.fresh();
                let _ = writeln!(self.out, "  {next_len} = add i64 {len}, 1");
                let _ = writeln!(self.out, "  store i64 {next_len}, ptr {len_slot}");
                let ok_tag = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 1, ptr {ok_tag}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{fl}:");
                let err_tag = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {err_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {err_tag}");
                let err_val = self.fresh();
                let err_slot = error_union_arm_llvm_slot_from_ty(self.module, d_ty, false)?;
                let _ = writeln!(
                    self.out,
                    "  {err_val} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {err_slot}"
                );
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {err_val}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {err_val}");
                }
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            IntrinsicOp::VecPush => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (val, val_lt, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let cap_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cap_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let len = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let cap = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cap} = load i64, ptr {cap_slot}, !range !{len_range}"
                );
                let full = self.fresh();
                let _ = writeln!(self.out, "  {full} = icmp eq i64 {len}, {cap}");
                let grow_bb = self.fresh();
                let cap_ov_bb = self.fresh();
                let calc_cap_bb = self.fresh();
                let write_bb = self.fresh();
                let (gl, ovl, calcl, wl) = (
                    &grow_bb[1..],
                    &cap_ov_bb[1..],
                    &calc_cap_bb[1..],
                    &write_bb[1..],
                );
                let _ = writeln!(self.out, "  br i1 {full}, label %{gl}, label %{wl}");
                let _ = writeln!(self.out, "{gl}:");
                let at_max = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {at_max} = icmp eq i64 {cap}, 9223372036854775807"
                );
                let _ = writeln!(self.out, "  br i1 {at_max}, label %{ovl}, label %{calcl}");
                let _ = writeln!(self.out, "{ovl}:");
                self.emit_trap();
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{calcl}:");
                let sz_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {elem_llvm}, ptr null, i32 1"
                );
                let elem_sz = self.fresh();
                let _ = writeln!(self.out, "  {elem_sz} = ptrtoint ptr {sz_ptr} to i64");
                let is_zero = self.fresh();
                let _ = writeln!(self.out, "  {is_zero} = icmp eq i64 {cap}, 0");
                self.refs
                    .llvm_intrinsics
                    .insert("declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)");
                let dbl_pair = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dbl_pair} = call {{ i64, i1 }} @llvm.sadd.with.overflow.i64(i64 {cap}, i64 {cap})"
                );
                let doubled = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {doubled} = extractvalue {{ i64, i1 }} {dbl_pair}, 0"
                );
                let dbl_ov = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dbl_ov} = extractvalue {{ i64, i1 }} {dbl_pair}, 1"
                );
                let grown = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {grown} = select i1 {dbl_ov}, i64 9223372036854775807, i64 {doubled}"
                );
                let new_cap = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {new_cap} = select i1 {is_zero}, i64 8, i64 {grown}"
                );
                let old_data = self.fresh();
                let _ = writeln!(self.out, "  {old_data} = load ptr, ptr {data_slot}");
                let new_data = self.fresh();
                if type_needs_aligned_heap(self.module, elem)? {
                    let (_, elem_al) = type_storage_size_align(self.module, elem)?;
                    let _ = writeln!(
                        self.out,
                        "  {new_data} = call ptr @__zil_vec_realloc_aligned_or_abort(ptr {old_data}, i64 {cap}, i64 {new_cap}, i64 {elem_sz}, i64 {elem_al})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {new_data} = call ptr @__zil_vec_realloc_or_abort(ptr {old_data}, i64 {new_cap}, i64 {elem_sz})"
                    );
                }
                let _ = writeln!(self.out, "  store ptr {new_data}, ptr {data_slot}");
                let _ = writeln!(self.out, "  store i64 {new_cap}, ptr {cap_slot}");
                let _ = writeln!(self.out, "  br label %{wl}");
                let _ = writeln!(self.out, "{wl}:");
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                let dst = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dst} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {len}"
                );
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {dst}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {dst}");
                }
                let next_len = self.fresh();
                let _ = writeln!(self.out, "  {next_len} = add i64 {len}, 1");
                let _ = writeln!(self.out, "  store i64 {next_len}, ptr {len_slot}");
                Ok(())
            }
            IntrinsicOp::VecPop => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let len = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let has = self.fresh();
                let _ = writeln!(self.out, "  {has} = icmp sgt i64 {len}, 0");
                let tid = self.tmp;
                self.tmp += 1;
                let l_some = format!("vp_some_{tid}");
                let l_none = format!("vp_none_{tid}");
                let l_done = format!("vp_done_{tid}");
                let _ = writeln!(self.out, "  br i1 {has}, label %{l_some}, label %{l_none}");
                let niche = if let Some(TyKind::Adt { adt, args: d_args }) = self.tys().get(d_ty) {
                    niche_zero_option(self.tys(), *adt, *d_args)
                } else {
                    None
                };
                if let Some((_, lt, zero)) = niche {
                    let _ = writeln!(self.out, "{l_some}:");
                    let next_len = self.fresh();
                    let _ = writeln!(self.out, "  {next_len} = sub i64 {len}, 1");
                    let _ = writeln!(self.out, "  store i64 {next_len}, ptr {len_slot}");
                    let data = self.fresh();
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                    let src = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {src} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {next_len}"
                    );
                    let v = self.fresh();
                    let _ = writeln!(self.out, "  {v} = load {lt}, ptr {src}");
                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                } else {
                    let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                    let elem_lt = llvm_ty(self.module, elem)?;
                    let _ = writeln!(self.out, "{l_some}:");
                    let next_len = self.fresh();
                    let _ = writeln!(self.out, "  {next_len} = sub i64 {len}, 1");
                    let _ = writeln!(self.out, "  store i64 {next_len}, ptr {len_slot}");
                    let tag1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 1, ptr {tag1}");
                    if elem_lt != "void" {
                        let data = self.fresh();
                        let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                        let src = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {src} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {next_len}"
                        );
                        let v = self.fresh();
                        let _ = writeln!(self.out, "  {v} = load {elem_lt}, ptr {src}");
                        let pay1 = self.fresh();
                        let (some_slot, some_field) = option_some_llvm_slot(self.module, d_ty)?;
                        let _ = writeln!(
                            self.out,
                            "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {some_slot}, i32 {some_field}"
                        );
                        let _ = writeln!(self.out, "  store {elem_lt} {v}, ptr {pay1}");
                    }
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let tag0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                }
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::VecIntoIter => {
                let (v, _, _) = self.emit_operand(&args[0])?;
                let data = self.fresh();
                let len = self.fresh();
                let s0 = self.fresh();
                let s1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data} = extractvalue {{ ptr, i64, i64 }} {v}, 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {len} = extractvalue {{ ptr, i64, i64 }} {v}, 1"
                );
                let _ = writeln!(
                    self.out,
                    "  {s0} = insertvalue {{ ptr, i64, i64 }} zeroinitializer, ptr {data}, 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {s1} = insertvalue {{ ptr, i64, i64 }} {s0}, i64 {len}, 2"
                );
                let _ = writeln!(self.out, "  store {{ ptr, i64, i64 }} {s1}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecIntoIterNext => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let head_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {head_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let head = self.fresh();
                let _ = writeln!(self.out, "  {head} = load i64, ptr {head_slot}");
                let len = self.fresh();
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let has = self.fresh();
                let _ = writeln!(self.out, "  {has} = icmp slt i64 {head}, {len}");
                let tid = self.tmp;
                self.tmp += 1;
                let l_some = format!("vi_some_{tid}");
                let l_none = format!("vi_none_{tid}");
                let l_done = format!("vi_done_{tid}");
                let _ = writeln!(self.out, "  br i1 {has}, label %{l_some}, label %{l_none}");
                let niche = if let Some(TyKind::Adt { adt, args: d_args }) = self.tys().get(d_ty) {
                    niche_zero_option(self.tys(), *adt, *d_args)
                } else {
                    None
                };
                if let Some((_, lt, zero)) = niche {
                    let _ = writeln!(self.out, "{l_some}:");
                    let next_head = self.fresh();
                    let _ = writeln!(self.out, "  {next_head} = add i64 {head}, 1");
                    let _ = writeln!(self.out, "  store i64 {next_head}, ptr {head_slot}");
                    let data = self.fresh();
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                    let src = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {src} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {head}"
                    );
                    let v = self.fresh();
                    let _ = writeln!(self.out, "  {v} = load {lt}, ptr {src}");
                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                } else {
                    let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                    let elem_lt = llvm_ty(self.module, elem)?;
                    let _ = writeln!(self.out, "{l_some}:");
                    let next_head = self.fresh();
                    let _ = writeln!(self.out, "  {next_head} = add i64 {head}, 1");
                    let _ = writeln!(self.out, "  store i64 {next_head}, ptr {head_slot}");
                    let tag1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 1, ptr {tag1}");
                    if elem_lt != "void" {
                        let data = self.fresh();
                        let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                        let src = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {src} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {head}"
                        );
                        let v = self.fresh();
                        let _ = writeln!(self.out, "  {v} = load {elem_lt}, ptr {src}");
                        let pay1 = self.fresh();
                        let (some_slot, some_field) = option_some_llvm_slot(self.module, d_ty)?;
                        let _ = writeln!(
                            self.out,
                            "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {some_slot}, i32 {some_field}"
                        );
                        let _ = writeln!(self.out, "  store {elem_lt} {v}, ptr {pay1}");
                    }
                    let _ = writeln!(self.out, "  br label %{l_done}");
                    let _ = writeln!(self.out, "{l_none}:");
                    let tag0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
                    let _ = writeln!(self.out, "  br label %{l_done}");
                }
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::VecIntoIterLen => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let head_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {head_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let head = self.fresh();
                let _ = writeln!(self.out, "  {head} = load i64, ptr {head_slot}");
                let len = self.fresh();
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let rem = self.fresh();
                let _ = writeln!(self.out, "  {rem} = sub i64 {len}, {head}");
                let _ = writeln!(self.out, "  store i64 {rem}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecTruncate => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (new_len, _, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let cur_len = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {cur_len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = icmp ule i64 {new_len}, {cur_len}");
                let set_bb = self.fresh();
                let done_bb = self.fresh();
                let (sl, dl) = (&set_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {ok}, label %{sl}, label %{dl}");
                let _ = writeln!(self.out, "{sl}:");
                if self.tys().needs_cleanup(elem, &ParamEnv::default()) {
                    let data_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                    );
                    let data = self.fresh();
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                    let elem_llvm = llvm_storage_ty(self.module, elem)?;
                    let idx_slot = self.alloc_entry("i64");
                    let _ = writeln!(self.out, "  store i64 {new_len}, ptr {idx_slot}");
                    let head = self.fresh();
                    let body_bb = self.fresh();
                    let loop_done = self.fresh();
                    let (hl, bl, ldl) = (&head[1..], &body_bb[1..], &loop_done[1..]);
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{hl}:");
                    let cur = self.fresh();
                    let _ = writeln!(self.out, "  {cur} = load i64, ptr {idx_slot}");
                    let cond = self.fresh();
                    let _ = writeln!(self.out, "  {cond} = icmp slt i64 {cur}, {cur_len}");
                    let _ = writeln!(self.out, "  br i1 {cond}, label %{bl}, label %{ldl}");
                    let _ = writeln!(self.out, "{bl}:");
                    let elem_ptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {elem_ptr} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {cur}"
                    );
                    self.emit_cleanup_ptr(&elem_ptr, elem, false)?;
                    let next = self.fresh();
                    let _ = writeln!(self.out, "  {next} = add i64 {cur}, 1");
                    let _ = writeln!(self.out, "  store i64 {next}, ptr {idx_slot}");
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{ldl}:");
                }
                let _ = writeln!(self.out, "  store i64 {new_len}, ptr {len_slot}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::VecBorrow { .. } => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (idx, _, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.module, elem)?;
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let len = self.fresh();
                let len_range = self.refs.tbaa.nonneg_len_range_id();
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                );
                let in_bounds = self.fresh();
                let _ = writeln!(self.out, "  {in_bounds} = icmp ult i64 {idx}, {len}");
                let ok_bb = self.fresh();
                let oob_bb = self.fresh();
                let (ol, fl) = (&ok_bb[1..], &oob_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {in_bounds}, label %{ol}, label %{fl}");
                let _ = writeln!(self.out, "{fl}:");
                self.emit_trap();
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ol}:");
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {gep} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {idx}"
                );
                let _ = writeln!(self.out, "  store ptr {gep}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::MutexCreate => {
                let (val, val_lt, val_ty_opt) = self.emit_operand(&args[0])?;
                let payload_ty = val_ty_opt
                    .or_else(|| match self.tys().get(d_ty) {
                        Some(TyKind::ErrorUnion { ok, .. }) => match self.tys().get(*ok) {
                            Some(TyKind::Opaque(OpaqueTy::Mutex { payload })) => Some(*payload),
                            _ => None,
                        },
                        _ => None,
                    })
                    .ok_or_else(|| BodyEmitError::new("MutexCreate missing payload type"))?;
                let (p_sz, p_al) = type_storage_size_align(self.module, payload_ty)?;
                let payload_off = align_up_u64(64, p_al);
                let total_sz = payload_off
                    .checked_add(p_sz)
                    .ok_or_else(|| BodyEmitError::new("Mutex box size overflow"))?;
                let needs_aligned = type_needs_aligned_heap(self.module, payload_ty)?;
                let d_llvm = llvm_storage_ty(self.module, d_ty)?;
                let (ok_ty, err_ty) = match self.tys().get(d_ty) {
                    Some(TyKind::ErrorUnion { ok, err }) => (*ok, *err),
                    _ => return Err(BodyEmitError::new("MutexCreate dest not ErrorUnion")),
                };
                let ok_slot = error_union_arm_llvm_slot(self.module, ok_ty, err_ty, true)?;
                let err_slot = error_union_arm_llvm_slot(self.module, ok_ty, err_ty, false)?;
                let tid = self.tmp;
                self.tmp += 1;
                let raw = self.fresh();
                let is_null = self.fresh();
                let l_alloc_ok = format!("mc_aok_{tid}");
                let l_init_ok = format!("mc_iok_{tid}");
                let l_init_fail = format!("mc_ifail_{tid}");
                let l_fail = format!("mc_fail_{tid}");
                let l_done = format!("mc_done_{tid}");
                if needs_aligned {
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call ptr @__zil_aligned_alloc(i64 {total_sz}, i64 {p_al})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call ptr @calloc(i64 1, i64 {total_sz})"
                    );
                }
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {raw}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{l_fail}, label %{l_alloc_ok}"
                );
                let _ = writeln!(self.out, "{l_alloc_ok}:");
                if self.is_windows() {
                    let _ = writeln!(self.out, "  call void @InitializeSRWLock(ptr {raw})");
                    let _ = writeln!(self.out, "  br label %{l_init_ok}");
                } else {
                    let init_rc = self.fresh();
                    let init_ok = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {init_rc} = call i32 @pthread_mutex_init(ptr {raw}, ptr null)"
                    );
                    let _ = writeln!(self.out, "  {init_ok} = icmp eq i32 {init_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {init_ok}, label %{l_init_ok}, label %{l_init_fail}"
                    );
                    let _ = writeln!(self.out, "{l_init_fail}:");
                    if needs_aligned {
                        let _ = writeln!(self.out, "  call void @__zil_aligned_free(ptr {raw})");
                    } else {
                        let _ = writeln!(self.out, "  call void @free(ptr {raw})");
                    }
                    let _ = writeln!(self.out, "  br label %{l_fail}");
                }
                let _ = writeln!(self.out, "{l_fail}:");
                let e_tag = self.fresh();
                let e_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {e_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {e_tag}");
                let _ = writeln!(
                    self.out,
                    "  {e_slot} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {err_slot}"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {e_slot}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_init_ok}:");
                let pay_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {pay_p} = getelementptr inbounds i8, ptr {raw}, i64 {payload_off}"
                );
                if val_lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {pay_p}");
                } else {
                    let _ = writeln!(self.out, "  store {val_lt} {val}, ptr {pay_p}");
                }
                let ok_tag = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 1, ptr {ok_tag}");
                let ok_val = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_val} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {ok_slot}"
                );
                let _ = writeln!(self.out, "  store ptr {raw}, ptr {ok_val}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::MutexLock => {
                let (m_ref, _, _) = self.emit_operand(&args[0])?;
                let h = self.fresh();
                let _ = writeln!(self.out, "  {h} = load ptr, ptr {m_ref}");
                if self.is_windows() {
                    let _ = writeln!(self.out, "  call void @AcquireSRWLockExclusive(ptr {h})");
                } else {
                    let tid = self.tmp;
                    self.tmp += 1;
                    let rc = self.fresh();
                    let ok = self.fresh();
                    let l_ok = format!("ml_ok_{tid}");
                    let l_ab = format!("ml_ab_{tid}");
                    let _ = writeln!(self.out, "  {rc} = call i32 @pthread_mutex_lock(ptr {h})");
                    let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                    let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                    let _ = writeln!(self.out, "{l_ab}:");
                    self.emit_trap();
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                let _ = writeln!(self.out, "  store ptr {h}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::MutexValue => {
                let (guard_ptr, _, _) = self.emit_operand(&args[0])?;
                let payload_off = match self.tys().get(d_ty) {
                    Some(TyKind::Ref { pointee, .. }) => {
                        let (_, p_al) = type_storage_size_align(self.module, *pointee)?;
                        align_up_u64(64, p_al)
                    }
                    _ => 64,
                };
                let handle = self.fresh();
                let pay = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {guard_ptr}");
                let _ = writeln!(
                    self.out,
                    "  {pay} = getelementptr inbounds i8, ptr {handle}, i64 {payload_off}"
                );
                let _ = writeln!(self.out, "  store ptr {pay}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::MutexUnlock => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                if self.is_windows() {
                    let _ = writeln!(self.out, "  call void @ReleaseSRWLockExclusive(ptr {h})");
                } else {
                    let tid = self.tmp;
                    self.tmp += 1;
                    let rc = self.fresh();
                    let ok = self.fresh();
                    let l_ok = format!("mu_ok_{tid}");
                    let l_ab = format!("mu_ab_{tid}");
                    let _ = writeln!(self.out, "  {rc} = call i32 @pthread_mutex_unlock(ptr {h})");
                    let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                    let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                    let _ = writeln!(self.out, "{l_ab}:");
                    self.emit_trap();
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                Ok(())
            }
            IntrinsicOp::SyncInit => {
                let (val, lt, _) = self.emit_operand(&args[0])?;
                let _ = writeln!(self.out, "  store i64 0, ptr {d_ptr}");
                let _ = writeln!(
                    self.out,
                    "  store atomic {lt} {val}, ptr {d_ptr} seq_cst, align 8"
                );
                Ok(())
            }
            IntrinsicOp::SyncLoad | IntrinsicOp::SyncLoadOrdered(_) => {
                let ord = if let IntrinsicOp::SyncLoadOrdered(o) = op {
                    o.llvm_name()
                } else {
                    "seq_cst"
                };
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let lt = llvm_ty(self.module, d_ty)?;
                let val = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {val} = load atomic {lt}, ptr {cell_ptr} {ord}, align 8"
                );
                let _ = writeln!(self.out, "  store {lt} {val}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::SyncStore | IntrinsicOp::SyncStoreOrdered(_) => {
                let ord = if let IntrinsicOp::SyncStoreOrdered(o) = op {
                    o.llvm_name()
                } else {
                    "seq_cst"
                };
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (val, lt, _) = self.emit_operand(&args[1])?;
                let _ = writeln!(
                    self.out,
                    "  store atomic {lt} {val}, ptr {cell_ptr} {ord}, align 8"
                );
                Ok(())
            }
            IntrinsicOp::SyncFetchAdd | IntrinsicOp::SyncFetchAddOrdered(_) => {
                let ord = if let IntrinsicOp::SyncFetchAddOrdered(o) = op {
                    o.llvm_name()
                } else {
                    "seq_cst"
                };
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (delta, lt, _) = self.emit_operand(&args[1])?;
                let old = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {old} = atomicrmw add ptr {cell_ptr}, {lt} {delta} {ord}"
                );
                let _ = writeln!(self.out, "  store {lt} {old}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::SyncExchangeOrdered(o) => {
                let ord = o.llvm_name();
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (val, lt, _) = self.emit_operand(&args[1])?;
                let old = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {old} = atomicrmw xchg ptr {cell_ptr}, {lt} {val} {ord}"
                );
                let _ = writeln!(self.out, "  store {lt} {old}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::SyncCompareExchange | IntrinsicOp::SyncCompareExchangeOrdered { .. } => {
                let (succ_ord, fail_ord) =
                    if let IntrinsicOp::SyncCompareExchangeOrdered { success, failure } = op {
                        (success.llvm_name(), failure.llvm_name())
                    } else {
                        ("seq_cst", "seq_cst")
                    };
                let (cell_ptr, _, _) = self.emit_operand(&args[0])?;
                let (expected, lt, _) = self.emit_operand(&args[1])?;
                let (desired, _, _) = self.emit_operand(&args[2])?;
                let pair = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {pair} = cmpxchg ptr {cell_ptr}, {lt} {expected}, {lt} {desired} {succ_ord} {fail_ord}"
                );
                let obs = self.fresh();
                let ok = self.fresh();
                let p0 = self.fresh();
                let p1 = self.fresh();
                let _ = writeln!(self.out, "  {obs} = extractvalue {{ {lt}, i1 }} {pair}, 0");
                let _ = writeln!(self.out, "  {ok} = extractvalue {{ {lt}, i1 }} {pair}, 1");
                let _ = writeln!(
                    self.out,
                    "  {p0} = getelementptr inbounds {{ {lt}, i1 }}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store {lt} {obs}, ptr {p0}");
                let _ = writeln!(
                    self.out,
                    "  {p1} = getelementptr inbounds {{ {lt}, i1 }}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {p1}");
                Ok(())
            }
            IntrinsicOp::CNull => {
                let _ = writeln!(self.out, "  store ptr null, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::CCallback => {
                let needs_wrapper = match self.tys().get(d_ty) {
                    Some(TyKind::Opaque(OpaqueTy::ForeignCallback { params, result })) => {
                        c_abi_sig_needs_ext(self.target, self.tys(), params, *result)
                    }
                    _ => false,
                };
                if needs_wrapper {
                    let fid = resolve_c_callback_fn_id(self.body, self.cur_block_idx, &args[0])
                        .ok_or_else(|| {
                            BodyEmitError::new(
                                "c_callback with narrow C-ABI scalar types requires a static function item",
                            )
                        })?;
                    let wsym = self.use_c_callback_wrapper(fid);
                    let _ = writeln!(self.out, "  store ptr @{wsym}, ptr {d_ptr}");
                } else {
                    let (fn_ptr, _, _) = self.emit_operand(&args[0])?;
                    let _ = writeln!(self.out, "  store ptr {fn_ptr}, ptr {d_ptr}");
                }
                Ok(())
            }
            op @ (IntrinsicOp::YieldNow
            | IntrinsicOp::TaskScopeNew
            | IntrinsicOp::SerialExecNew
            | IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::GoSpawn
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::SelectRace
            | IntrinsicOp::TryJoin
            | IntrinsicOp::AsyncIsCancelled
            | IntrinsicOp::TaskIsReady
            | IntrinsicOp::AsyncBlocking
            | IntrinsicOp::TaskGroupNew
            | IntrinsicOp::TaskGroupCapacity
            | IntrinsicOp::TaskGroupAvailable
            | IntrinsicOp::TaskTryReserve
            | IntrinsicOp::TaskReserveStart
            | IntrinsicOp::AsyncSleepUntil
            | IntrinsicOp::AsyncWaitI32
            | IntrinsicOp::AsyncWakeI32
            | IntrinsicOp::AsyncWaitI64
            | IntrinsicOp::AsyncWakeI64
            | IntrinsicOp::AsyncTaskScopeEpoch
            | IntrinsicOp::AsyncWaitTaskScope
            | IntrinsicOp::AsyncIoWait
            | IntrinsicOp::AsyncIoClose
            | IntrinsicOp::BoxDynCreate
            | IntrinsicOp::ScopedCallback) => {
                self.emit_async_and_reg_intrinsic(op, args, d_ptr, d_ty)
            }
        }
    }

    pub(super) fn store_elem_ty(&self, handle_ty: Option<TyId>) -> Result<TyId, BodyEmitError> {
        let ty = handle_ty.ok_or_else(|| BodyEmitError::new("Vec handle missing type"))?;
        match self.tys().get(ty) {
            Some(TyKind::Ref { pointee, .. }) => {
                if let Some(TyKind::Opaque(
                    OpaqueTy::Vec { element: elem } | OpaqueTy::VecIntoIter { element: elem },
                )) = self.tys().get(*pointee)
                {
                    Ok(*elem)
                } else {
                    Err(BodyEmitError::new(
                        "Vec handle pointee is not Vec<T> or VecIntoIter<T>",
                    ))
                }
            }
            _ => Err(BodyEmitError::new("Vec handle is not Ref")),
        }
    }
}
