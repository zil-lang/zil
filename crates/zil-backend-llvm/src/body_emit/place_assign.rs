use super::*;

impl<'a> FnEmitter<'a> {
    pub(super) fn use_fn(&mut self, fid: FnId) -> &'a str {
        self.refs.fns.push(fid.index());
        &self.syms[fid.index()]
    }

    pub(super) fn use_c_callback_wrapper(&mut self, fid: FnId) -> String {
        self.refs.c_callback_wrappers.push(fid.index());
        c_callback_wrapper_sym(&self.syms[fid.index()])
    }

    pub(super) fn use_static(&mut self, idx: usize) -> &'a str {
        self.refs.statics.push(idx);
        &self.static_syms[idx]
    }

    pub(super) fn use_vtable(&mut self, vt_idx: usize) -> usize {
        self.refs.dyns.push(vt_idx);
        vt_idx
    }

    pub(super) fn fresh(&mut self) -> String {
        let id = self.tmp;
        self.tmp += 1;
        format!("%t{id}")
    }

    pub(super) fn alloc_entry(&mut self, storage_ty: &str) -> String {
        let slot = self.fresh();
        if let Some(entry) = &mut self.entry_allocas {
            let _ = writeln!(entry, "  {slot} = alloca {storage_ty}");
        } else {
            let _ = writeln!(self.out, "  {slot} = alloca {storage_ty}");
        }
        slot
    }

    pub(super) fn alloc_entry_ty(&mut self, ty: TyId) -> Result<String, BodyEmitError> {
        let storage_ty = llvm_storage_ty(self.module, ty)?;
        let al_sfx = over_align_suffix(self.module, ty)?;
        let slot = self.fresh();
        if let Some(entry) = &mut self.entry_allocas {
            let _ = writeln!(entry, "  {slot} = alloca {storage_ty}{al_sfx}");
        } else {
            let _ = writeln!(self.out, "  {slot} = alloca {storage_ty}{al_sfx}");
        }
        Ok(slot)
    }

    pub(super) fn tys(&self) -> &'a TyTable {
        &self.module.tys
    }

    pub(super) fn local_ty(&self, local: Local) -> Result<TyId, BodyEmitError> {
        self.body
            .locals
            .get(local.index())
            .map(|l| l.ty)
            .ok_or_else(|| BodyEmitError::new(format!("unknown local {local:?}")))
    }

    pub(super) fn step_ty(&self, base: TyId, step: Projection) -> Result<TyId, BodyEmitError> {
        let tys = self.tys();
        match step {
            Projection::Field(FieldRef {
                adt,
                variant,
                field,
                args,
            }) => tys
                .field_ty(adt, variant, field, args)
                .ok_or_else(|| BodyEmitError::new("missing field type")),
            Projection::TupleField(i) => match tys.get(base) {
                Some(TyKind::Tuple(items)) => items
                    .get(i as usize)
                    .copied()
                    .ok_or_else(|| BodyEmitError::new("tuple field out of range")),
                _ => Err(BodyEmitError::new("tuple field on non-tuple")),
            },
            Projection::ErrorArm(ok) => match tys.get(base) {
                Some(TyKind::ErrorUnion { ok: o, err: e }) => Ok(if ok { *o } else { *e }),
                _ => Err(BodyEmitError::new("error arm on non-error-union")),
            },
            Projection::Index(_) | Projection::ConstIndex(_) => match tys.get(base) {
                Some(
                    TyKind::Array { element, .. }
                    | TyKind::Slice(element)
                    | TyKind::Opaque(OpaqueTy::Vec { element }),
                ) => Ok(*element),
                _ => Err(BodyEmitError::new("index on non-array/slice/vec")),
            },
            Projection::Deref => match tys.get(base) {
                Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. },
                ) => Ok(*pointee),
                _ => Err(BodyEmitError::new("deref on non-pointer")),
            },
            Projection::CompactDeref(_) => match tys.get(base) {
                Some(TyKind::ScopePtr { pointee, .. }) => Ok(*pointee),
                _ => Err(BodyEmitError::new("compact deref on non-scope-pointer")),
            },
        }
    }

    pub(super) fn use_slot_dtor(&mut self, ty: TyId) -> String {
        self.refs.slot_dtors.push(ty);
        format!("__zil_slot_dtor_{}", ty.0)
    }

    /// Loads the aligned base pointer (`field 0` of `%__zil_compact_arena`) from an
    /// arena-bearing local (`ScopeArena`, `&ScopeArena`, `&mut ScopeArena`, `struct @S`, `&S`, `&mut S`).
    pub(super) fn emit_compact_arena_base(
        &mut self,
        arena_local: Local,
    ) -> Result<String, BodyEmitError> {
        let local_ty = self.local_ty(arena_local)?;
        let local_ptr = format!("%l{}", arena_local.0);
        let hdr_ptr = match self.tys().get(local_ty).cloned() {
            Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => {
                let h = self.fresh();
                let _ = writeln!(self.out, "  {h} = load ptr, ptr {local_ptr}");
                h
            }
            Some(TyKind::Ref { pointee, .. }) => match self.tys().get(pointee).cloned() {
                Some(TyKind::Opaque(OpaqueTy::ScopeArena { .. })) => {
                    let aref = self.fresh();
                    let _ = writeln!(self.out, "  {aref} = load ptr, ptr {local_ptr}");
                    let h = self.fresh();
                    let _ = writeln!(self.out, "  {h} = load ptr, ptr {aref}");
                    h
                }
                Some(TyKind::Adt { adt, args }) => {
                    let def = self
                        .tys()
                        .get_adt(adt)
                        .ok_or_else(|| BodyEmitError::new("missing compact struct ADT"))?;
                    let arena_fi = def
                        .variants
                        .first()
                        .and_then(|v| v.fields.len().checked_sub(1))
                        .ok_or_else(|| BodyEmitError::new("compact struct has no arena field"))?;
                    let arena_llvm_fi = record_field_llvm_idx(self.module, adt, args, arena_fi)?;
                    let st_llvm = llvm_storage_ty(self.module, pointee)?;
                    let sptr = self.fresh();
                    let _ = writeln!(self.out, "  {sptr} = load ptr, ptr {local_ptr}");
                    let fptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {fptr} = getelementptr inbounds {st_llvm}, ptr {sptr}, i32 0, i32 {arena_llvm_fi}"
                    );
                    let h = self.fresh();
                    let _ = writeln!(self.out, "  {h} = load ptr, ptr {fptr}");
                    h
                }
                _ => return Err(BodyEmitError::new("invalid compact arena ref local")),
            },
            Some(TyKind::Adt { adt, args }) => {
                let def = self
                    .tys()
                    .get_adt(adt)
                    .ok_or_else(|| BodyEmitError::new("missing compact struct ADT"))?;
                let arena_fi = def
                    .variants
                    .first()
                    .and_then(|v| v.fields.len().checked_sub(1))
                    .ok_or_else(|| BodyEmitError::new("compact struct has no arena field"))?;
                let arena_llvm_fi = record_field_llvm_idx(self.module, adt, args, arena_fi)?;
                let st_llvm = llvm_storage_ty(self.module, local_ty)?;
                let fptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {fptr} = getelementptr inbounds {st_llvm}, ptr {local_ptr}, i32 0, i32 {arena_llvm_fi}"
                );
                let h = self.fresh();
                let _ = writeln!(self.out, "  {h} = load ptr, ptr {fptr}");
                h
            }
            _ => return Err(BodyEmitError::new("invalid compact arena local")),
        };
        let base = self.fresh();
        let _ = writeln!(self.out, "  {base} = load ptr, ptr {hdr_ptr}");
        Ok(base)
    }

    /// Emits a pointer to the storage of `place` and returns `(ptr_ssa, place_ty_id)`.
    pub(super) fn emit_place_ptr(
        &mut self,
        place: &Place,
    ) -> Result<(String, TyId), BodyEmitError> {
        let mut ty = match place.root {
            PlaceRoot::Local(l) => self.local_ty(l)?,
            PlaceRoot::Capture(i) => *self
                .body
                .captures
                .get(i as usize)
                .ok_or_else(|| BodyEmitError::new(format!("unknown capture {i}")))?,
        };
        let mut ptr = match place.root {
            PlaceRoot::Local(l) => format!("%l{}", l.0),
            PlaceRoot::Capture(i) => {
                let Some(cid) = self.body.closure else {
                    return Err(BodyEmitError::new("capture root outside closure"));
                };
                let cdef = self
                    .tys()
                    .closure(cid)
                    .ok_or_else(|| BodyEmitError::new("missing closure def"))?;
                let clay = closure_capture_llvm_layout(self.module, &cdef.captures)?;
                let llvm_i = clay
                    .llvm_indices
                    .get(i as usize)
                    .copied()
                    .ok_or_else(|| BodyEmitError::new("closure capture index out of bounds"))?;
                let env_ty = clay.llvm_ty;
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {gep} = getelementptr inbounds {env_ty}, ptr %__env, i32 0, i32 {llvm_i}"
                );
                gep
            }
        };

        for step in &place.projections {
            let base_llvm = llvm_storage_ty(self.module, ty)?;
            match *step {
                Projection::Deref => {
                    let is_transparent = match self.tys().get(ty) {
                        Some(TyKind::Ref { pointee, .. }) => matches!(
                            self.tys().get(*pointee),
                            Some(TyKind::Slice(_) | TyKind::Dyn { .. })
                        ),
                        Some(TyKind::ScopePtr {
                            addr: ScopeAddr::Native,
                            pointee,
                            ..
                        }) => matches!(self.tys().get(*pointee), Some(TyKind::Dyn { .. })),
                        Some(TyKind::BoxDyn { .. }) => true,
                        _ => false,
                    };
                    if is_transparent {
                        // Slice ref already resides at `ptr`.
                        ty = self.step_ty(ty, *step)?;
                    } else {
                        let loaded = self.fresh();
                        let _ = writeln!(self.out, "  {loaded} = load ptr, ptr {ptr}");
                        ptr = loaded;
                        ty = self.step_ty(ty, *step)?;
                    }
                }
                Projection::CompactDeref(arena_local) => {
                    let addr = match self.tys().get(ty) {
                        Some(TyKind::ScopePtr { addr, .. }) => *addr,
                        _ => return Err(BodyEmitError::new("compact deref on non-scope-pointer")),
                    };
                    let off_lt = match addr {
                        ScopeAddr::U32 => "i32",
                        ScopeAddr::U16 => "i16",
                        ScopeAddr::Native => {
                            return Err(BodyEmitError::new("compact deref on native scope ptr"));
                        }
                    };
                    let base = self.emit_compact_arena_base(arena_local)?;
                    let off = self.fresh();
                    let _ = writeln!(self.out, "  {off} = load {off_lt}, ptr {ptr}");
                    let off64 = self.fresh();
                    let _ = writeln!(self.out, "  {off64} = zext {off_lt} {off} to i64");
                    let slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {slot} = getelementptr inbounds i8, ptr {base}, i64 {off64}"
                    );
                    ptr = slot;
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::Field(FieldRef {
                    adt,
                    variant,
                    field,
                    args,
                }) => {
                    if let Some((inner_ty, _, _)) = niche_zero_option(self.tys(), adt, args) {
                        // Niche-zero Option stores the inner pointer/offset directly at `ptr`.
                        ty = inner_ty;
                        continue;
                    }
                    let def = self
                        .tys()
                        .get_adt(adt)
                        .ok_or_else(|| BodyEmitError::new("missing ADT"))?;
                    match def.kind {
                        AdtKind::Record => {
                            let llvm_fi =
                                record_field_llvm_idx(self.module, adt, args, field.0 as usize)?;
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {llvm_fi}"
                            );
                            ptr = gep;
                        }
                        AdtKind::Enum => {
                            let (v_slot, f_slot) = enum_variant_llvm_slot_and_field(
                                self.module,
                                adt,
                                args,
                                variant.0 as usize,
                                field.0 as usize,
                            )?;
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {v_slot}, i32 {f_slot}"
                            );
                            ptr = gep;
                        }
                    }
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::TupleField(i) => {
                    let llvm_i = match self.tys().get(ty) {
                        Some(TyKind::Tuple(elems)) => {
                            tuple_field_llvm_idx(self.module, elems, i as usize)?
                        }
                        _ => i as usize,
                    };
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {llvm_i}"
                    );
                    ptr = gep;
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::ErrorArm(ok) => {
                    let slot = match self.tys().get(ty) {
                        Some(TyKind::ErrorUnion {
                            ok: ok_ty,
                            err: err_ty,
                        }) => error_union_arm_llvm_slot(self.module, *ok_ty, *err_ty, ok)?,
                        _ => {
                            if ok {
                                1
                            } else {
                                2
                            }
                        }
                    };
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {slot}"
                    );
                    ptr = gep;
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::ConstIndex(idx) => {
                    let elem_ty = self.step_ty(ty, *step)?;
                    let elem_llvm = llvm_storage_ty(self.module, elem_ty)?;
                    if matches!(self.tys().get(ty), Some(TyKind::Slice(_))) {
                        let data_ptr_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_ptr_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {ptr}, i32 0, i32 0"
                        );
                        let data_ptr = self.fresh();
                        let _ = writeln!(self.out, "  {data_ptr} = load ptr, ptr {data_ptr_slot}");
                        let idx_str = idx.to_string();
                        let (gep_idx_ty, gep_idx_val) =
                            self.emit_checked_gep_index(&data_ptr, &idx_str, elem_ty)?;
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {elem_llvm}, ptr {data_ptr}, {gep_idx_ty} {gep_idx_val}"
                        );
                        ptr = gep;
                    } else {
                        let idx_str = idx.to_string();
                        let (gep_idx_ty, gep_idx_val) =
                            self.emit_checked_gep_index(&ptr, &idx_str, elem_ty)?;
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, {gep_idx_ty} 0, {gep_idx_ty} {gep_idx_val}"
                        );
                        ptr = gep;
                    }
                    ty = elem_ty;
                }
                Projection::Index(idx_local) => {
                    let elem_ty = self.step_ty(ty, *step)?;
                    let elem_llvm = llvm_storage_ty(self.module, elem_ty)?;
                    let idx_local_ty = self.local_ty(idx_local)?;
                    let idx_lt = llvm_ty(self.module, idx_local_ty)?;
                    let raw_idx = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {raw_idx} = load {idx_lt}, ptr %l{}",
                        idx_local.0
                    );
                    let idx_val = if idx_lt == "i32" {
                        let ext = self.fresh();
                        let _ = writeln!(self.out, "  {ext} = zext i32 {raw_idx} to i64");
                        ext
                    } else {
                        raw_idx
                    };
                    let tid = self.tmp;
                    self.tmp += 1;
                    let l_ok = format!("idx_ok_{tid}");
                    let l_oob = format!("idx_oob_{tid}");
                    let vec_or_slice_ty = match self.tys().get(ty) {
                        Some(TyKind::Slice(_)) => Some("{ ptr, i64 }"),
                        Some(TyKind::Opaque(OpaqueTy::Vec { .. })) => Some("{ ptr, i64, i64 }"),
                        _ => None,
                    };
                    if let Some(hdr_ty) = vec_or_slice_ty {
                        let len_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_slot} = getelementptr inbounds {hdr_ty}, ptr {ptr}, i32 0, i32 1"
                        );
                        let len_val = self.fresh();
                        let len_range = self.refs.tbaa.nonneg_len_range_id();
                        let _ = writeln!(
                            self.out,
                            "  {len_val} = load i64, ptr {len_slot}, !range !{len_range}"
                        );
                        let in_bounds = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {in_bounds} = icmp ult i64 {idx_val}, {len_val}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  br i1 {in_bounds}, label %{l_ok}, label %{l_oob}"
                        );
                        let _ = writeln!(self.out, "{l_oob}:");
                        self.emit_trap();
                        let _ = writeln!(self.out, "  unreachable");
                        let _ = writeln!(self.out, "{l_ok}:");
                        let data_ptr_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_ptr_slot} = getelementptr inbounds {hdr_ty}, ptr {ptr}, i32 0, i32 0"
                        );
                        let data_ptr = self.fresh();
                        let _ = writeln!(self.out, "  {data_ptr} = load ptr, ptr {data_ptr_slot}");
                        let (gep_idx_ty, gep_idx_val) =
                            self.emit_checked_gep_index(&data_ptr, &idx_val, elem_ty)?;
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {elem_llvm}, ptr {data_ptr}, {gep_idx_ty} {gep_idx_val}"
                        );
                        ptr = gep;
                    } else {
                        if let Some(TyKind::Array { length, .. }) = self.tys().get(ty) {
                            let len_val = *length as i64;
                            let in_bounds = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {in_bounds} = icmp ult i64 {idx_val}, {len_val}"
                            );
                            let _ = writeln!(
                                self.out,
                                "  br i1 {in_bounds}, label %{l_ok}, label %{l_oob}"
                            );
                            let _ = writeln!(self.out, "{l_oob}:");
                            self.emit_trap();
                            let _ = writeln!(self.out, "  unreachable");
                            let _ = writeln!(self.out, "{l_ok}:");
                        }
                        let (gep_idx_ty, gep_idx_val) =
                            self.emit_checked_gep_index(&ptr, &idx_val, elem_ty)?;
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, {gep_idx_ty} 0, {gep_idx_ty} {gep_idx_val}"
                        );
                        ptr = gep;
                    }
                    ty = elem_ty;
                }
            }
        }
        Ok((ptr, ty))
    }

    /// Checked 32-bit narrowing and linear-memory bounds verification for non-ZST
    /// element indexing (`offset = i * stride`, `end = base + offset + access_size <= 2^32`)
    /// before forming any `inbounds` GEP. On 64-bit targets this is a zero-overhead no-op.
    fn emit_checked_gep_index(
        &mut self,
        base_ptr: &str,
        idx_val: &str,
        elem_ty: TyId,
    ) -> Result<(&'static str, String), BodyEmitError> {
        if self.pointer_bits() != 32 {
            return Ok(("i64", idx_val.to_owned()));
        }
        let mut seen = Vec::new();
        let (elem_sz, elem_al) =
            target_storage_size_align(self.tys(), self.layout(), elem_ty, &mut seen)?;
        let stride = align_up_u64(elem_sz, elem_al);

        let idx_ok = self.fresh();
        let _ = writeln!(self.out, "  {idx_ok} = icmp ule i64 {idx_val}, 2147483647");
        self.emit_trap_unless("idx32", &idx_ok);

        let offset = if stride <= 1 {
            idx_val.to_owned()
        } else {
            self.refs
                .llvm_intrinsics
                .insert("declare { i64, i1 } @llvm.umul.with.overflow.i64(i64, i64)");
            let pair = self.fresh();
            let _ = writeln!(
                self.out,
                "  {pair} = call {{ i64, i1 }} @llvm.umul.with.overflow.i64(i64 {idx_val}, i64 {stride})"
            );
            let off = self.fresh();
            let _ = writeln!(self.out, "  {off} = extractvalue {{ i64, i1 }} {pair}, 0");
            let ov = self.fresh();
            let _ = writeln!(self.out, "  {ov} = extractvalue {{ i64, i1 }} {pair}, 1");
            self.emit_trap_if("idx32_mul", &ov);
            let off_ok = self.fresh();
            let _ = writeln!(self.out, "  {off_ok} = icmp ule i64 {off}, 2147483647");
            self.emit_trap_unless("idx32_off", &off_ok);
            off
        };

        let base32 = self.fresh();
        let _ = writeln!(self.out, "  {base32} = ptrtoint ptr {base_ptr} to i32");
        let base64 = self.fresh();
        let _ = writeln!(self.out, "  {base64} = zext i32 {base32} to i64");
        let addr64 = self.fresh();
        let _ = writeln!(self.out, "  {addr64} = add i64 {base64}, {offset}");
        let end64 = self.fresh();
        let _ = writeln!(self.out, "  {end64} = add i64 {addr64}, {elem_sz}");
        let mem_ok = self.fresh();
        let _ = writeln!(self.out, "  {mem_ok} = icmp ule i64 {end64}, 4294967296");
        self.emit_trap_unless("idx32_mem", &mem_ok);

        let idx32 = self.fresh();
        let _ = writeln!(self.out, "  {idx32} = trunc i64 {idx_val} to i32");
        Ok(("i32", idx32))
    }

    pub(super) fn place_tbaa_tag(&mut self, place: &Place) -> Option<u32> {
        let mut ty = match place.root {
            PlaceRoot::Local(l) => self.local_ty(l).ok()?,
            PlaceRoot::Capture(i) => *self.body.captures.get(i as usize)?,
        };
        let target_layout = self.layout();
        let mut base_struct: Option<(TyId, u64)> = None;
        for step in &place.projections {
            match *step {
                Projection::Deref => {
                    if matches!(self.tys().get(ty), Some(TyKind::RawPtr { .. })) {
                        return None;
                    }
                    base_struct = None;
                    ty = self.step_ty(ty, *step).ok()?;
                }
                Projection::CompactDeref(_) => {
                    base_struct = None;
                    ty = self.step_ty(ty, *step).ok()?;
                }
                Projection::Field(FieldRef { field, .. }) => {
                    let mut visiting = Vec::new();
                    if let Some(layout) =
                        tbaa_record_layout(self.tys(), target_layout, ty, &mut visiting)
                        && let Some(&off) = layout.field_offsets.get(field.0 as usize)
                    {
                        base_struct = match base_struct {
                            None => Some((ty, off)),
                            Some((root_ty, cur_off)) => Some((root_ty, cur_off + off)),
                        };
                    } else {
                        base_struct = None;
                    }
                    ty = self.step_ty(ty, *step).ok()?;
                }
                Projection::TupleField(_)
                | Projection::ErrorArm(_)
                | Projection::Index(_)
                | Projection::ConstIndex(_) => {
                    base_struct = None;
                    ty = self.step_ty(ty, *step).ok()?;
                }
            }
        }
        let (base_ty, total_off) = base_struct?;
        let scalar = tbaa_scalar_kind(self.tys(), ty)?;
        self.refs
            .tbaa
            .access_tag(&self.module.tys, target_layout, base_ty, scalar, total_off)
    }

    pub(super) fn emit_operand(
        &mut self,
        op: &Operand,
    ) -> Result<(String, String, Option<TyId>), BodyEmitError> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => {
                let (ptr, ty) = self.emit_place_ptr(p)?;
                let lt = llvm_ty(self.module, ty)?;
                if lt == "void" {
                    Ok(("0".into(), "void".into(), Some(ty)))
                } else {
                    let val = self.fresh();
                    if let Some(tag) = self.place_tbaa_tag(p) {
                        let _ = writeln!(self.out, "  {val} = load {lt}, ptr {ptr}, !tbaa !{tag}");
                    } else {
                        let _ = writeln!(self.out, "  {val} = load {lt}, ptr {ptr}");
                    }
                    Ok((val, lt, Some(ty)))
                }
            }
            Operand::Const(c) => match c {
                ConstValue::Unit => Ok(("0".into(), "void".into(), None)),
                ConstValue::Bool(b) => Ok((if *b { "1" } else { "0" }.into(), "i1".into(), None)),
                ConstValue::Int { ty, bits } => {
                    let pbits = self.pointer_bits();
                    let lt = llvm_int_ty(*ty, pbits);
                    let val = match ty {
                        IntTy::I8 => (*bits as i8).to_string(),
                        IntTy::I16 => (*bits as i16).to_string(),
                        IntTy::I32 => (*bits as i32).to_string(),
                        IntTy::I64 => (*bits as i64).to_string(),
                        IntTy::Isize => {
                            if pbits == 32 {
                                (*bits as i32).to_string()
                            } else {
                                (*bits as i64).to_string()
                            }
                        }
                        IntTy::U8 => (*bits as u8).to_string(),
                        IntTy::U16 => (*bits as u16).to_string(),
                        IntTy::U32 => (*bits as u32).to_string(),
                        IntTy::U64 => (*bits as u64).to_string(),
                        IntTy::Usize => {
                            if pbits == 32 {
                                (*bits as u32).to_string()
                            } else {
                                (*bits as u64).to_string()
                            }
                        }
                    };
                    Ok((val, lt.into(), None))
                }
                ConstValue::Float { ty, bits } => match ty {
                    FloatTy::F32 => {
                        let f = f32::from_bits(*bits as u32) as f64;
                        let hex = f.to_bits();
                        Ok((format!("0x{hex:016X}"), "float".into(), None))
                    }
                    FloatTy::F64 => Ok((format!("0x{bits:016X}"), "double".into(), None)),
                },
            },
            Operand::Pooled(_) => Err(BodyEmitError::new("pooled constants not yet emitted")),
        }
    }

    pub(super) fn emit_instruction(&mut self, kind: &InstructionKind) -> Result<(), BodyEmitError> {
        match kind {
            InstructionKind::Assign { dest, value } => self.emit_assign(dest, value),
            InstructionKind::Drop { place } => {
                let (ptr, ty) = self.emit_place_ptr(place)?;
                self.emit_drop_ptr(&ptr, ty)
            }
            InstructionKind::Abandon { place } => {
                let (ptr, ty) = self.emit_place_ptr(place)?;
                self.emit_abandon_ptr(&ptr, ty)
            }
            InstructionKind::Replace { place, value, old } => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                let lt = llvm_ty(self.module, p_ty)?;
                let (new_val, _, _) = self.emit_operand(value)?;
                if lt != "void" {
                    let old_val = self.fresh();
                    let _ = writeln!(self.out, "  {old_val} = load {lt}, ptr {p_ptr}");
                    let _ = writeln!(self.out, "  store {lt} {old_val}, ptr %l{}", old.0);
                    let _ = writeln!(self.out, "  store {lt} {new_val}, ptr {p_ptr}");
                }
                Ok(())
            }
            InstructionKind::Swap { left, right } => {
                let (l_ptr, l_ty) = self.emit_place_ptr(left)?;
                let (r_ptr, _) = self.emit_place_ptr(right)?;
                let lt = llvm_ty(self.module, l_ty)?;
                if lt != "void" {
                    let lv = self.fresh();
                    let rv = self.fresh();
                    let _ = writeln!(self.out, "  {lv} = load {lt}, ptr {l_ptr}");
                    let _ = writeln!(self.out, "  {rv} = load {lt}, ptr {r_ptr}");
                    let _ = writeln!(self.out, "  store {lt} {rv}, ptr {l_ptr}");
                    let _ = writeln!(self.out, "  store {lt} {lv}, ptr {r_ptr}");
                }
                Ok(())
            }
            InstructionKind::StorageLive(_)
            | InstructionKind::StorageDead(_)
            | InstructionKind::ScopeEnter(_)
            | InstructionKind::ScopeExit {
                scope: _,
                exit:
                    ScopeExit::Fallthrough
                    | ScopeExit::Return
                    | ScopeExit::Error
                    | ScopeExit::Break
                    | ScopeExit::Continue,
            }
            | InstructionKind::UnsafeEnter
            | InstructionKind::UnsafeExit
            | InstructionKind::SyncEnter
            | InstructionKind::SyncExit
            | InstructionKind::RegisterDefer { .. } => Ok(()),
            InstructionKind::SerialEnter { exec, .. } => {
                let exec_ptr = format!("%l{}", exec.index());
                let exec_val = self.fresh();
                let prev_val = self.fresh();
                let _ = writeln!(self.out, "  {exec_val} = load ptr, ptr {exec_ptr}");
                let _ = writeln!(
                    self.out,
                    "  {prev_val} = call ptr @__zil_serial_exec_enter(ptr {exec_val})"
                );
                if self.has_serial_exec {
                    let _ = writeln!(self.out, "  store ptr {exec_val}, ptr %__se_ptr");
                    let _ = writeln!(self.out, "  store ptr {prev_val}, ptr %__prev_se_ptr");
                }
                Ok(())
            }
            InstructionKind::SerialExit { exec } => {
                let exec_ptr = format!("%l{}", exec.index());
                let exec_val = self.fresh();
                let _ = writeln!(self.out, "  {exec_val} = load ptr, ptr {exec_ptr}");
                if self.has_serial_exec {
                    let prev_val = self.fresh();
                    let _ = writeln!(self.out, "  {prev_val} = load ptr, ptr %__prev_se_ptr");
                    let _ = writeln!(self.out, "  store ptr null, ptr %__se_ptr");
                    let _ = writeln!(self.out, "  store ptr null, ptr %__prev_se_ptr");
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_serial_exec_exit(ptr {exec_val}, ptr {prev_val})"
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_serial_exec_exit(ptr {exec_val}, ptr null)"
                    );
                }
                Ok(())
            }
        }
    }

    pub(super) fn emit_drop_ptr(&mut self, ptr: &str, ty: TyId) -> Result<(), BodyEmitError> {
        self.emit_cleanup_ptr(ptr, ty, false)
    }

    pub(super) fn emit_abandon_ptr(&mut self, ptr: &str, ty: TyId) -> Result<(), BodyEmitError> {
        self.emit_cleanup_ptr(ptr, ty, true)
    }

    pub(super) fn emit_cleanup_ptr(
        &mut self,
        ptr: &str,
        ty: TyId,
        abandon_mode: bool,
    ) -> Result<(), BodyEmitError> {
        let Some(kind) = self.tys().get(ty).cloned() else {
            return Ok(());
        };
        match kind {
            TyKind::Adt { adt, args } => {
                let Some(def) = self.tys().get_adt(adt) else {
                    return Ok(());
                };
                // `zil_scope.md §5.1`: custom `impl Linear` calls `abandon(self)` by value and
                // does NOT auto-forward fields (custom `abandon` handles its own fields).
                if abandon_mode && let Some(abandon_fn_id) = self.module.abandon_fn(adt) {
                    let sym = self.use_fn(abandon_fn_id);
                    let lt = llvm_ty(self.module, ty)?;
                    if lt == "void" {
                        let _ = writeln!(self.out, "  call void @{sym}()");
                    } else {
                        let val = self.fresh();
                        let _ = writeln!(self.out, "  {val} = load {lt}, ptr {ptr}");
                        let _ = writeln!(self.out, "  call void @{sym}({lt} {val})");
                    }
                    return Ok(());
                }
                match def.kind {
                    AdtKind::Record => {
                        // Run user `impl Drop` FIRST while all fields and any `__scope_arena`
                        // slots are still alive (`zil_scope.md §9`), then drop fields in
                        // declaration order (so `__scope_arena` drops LAST).
                        if let Some(drop_fn_id) = self.module.drop_fn(adt) {
                            let sym = self.use_fn(drop_fn_id);
                            let _ = writeln!(self.out, "  call void @{sym}(ptr {ptr})");
                        }
                        let base_llvm = llvm_storage_ty(self.module, ty)?;
                        if let Some(v) = def.variants.first() {
                            for (fi, f) in v.fields.iter().enumerate() {
                                let fty = self.tys().subst_lookup(f.ty, args).unwrap_or(f.ty);
                                let llvm_fi = record_field_llvm_idx(self.module, adt, args, fi)?;
                                let gep = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {llvm_fi}"
                                );
                                self.emit_cleanup_ptr(&gep, fty, abandon_mode)?;
                            }
                        }
                        Ok(())
                    }
                    AdtKind::Enum => {
                        let base_llvm = llvm_storage_ty(self.module, ty)?;
                        let variants: Vec<(usize, Vec<TyId>)> = def
                            .variants
                            .iter()
                            .enumerate()
                            .filter(|(_, v)| !v.fields.is_empty())
                            .map(|(vi, v)| {
                                let ftys = v
                                    .fields
                                    .iter()
                                    .map(|f| self.tys().subst_lookup(f.ty, args).unwrap_or(f.ty))
                                    .collect();
                                (vi, ftys)
                            })
                            .collect();
                        let mut variant_drops: Vec<(usize, String)> = Vec::new();
                        for (vi, ftys) in variants {
                            let (v_slot, v_lay_opt) =
                                enum_variant_llvm_layout(self.module, adt, args, vi)?;
                            let v_lay = v_lay_opt.ok_or_else(|| {
                                BodyEmitError::new("non-empty enum variant missing layout")
                            })?;
                            let v_llvm = v_lay.llvm_ty;
                            let vp = self.fresh();
                            let saved_len = self.out.len();
                            let mut any_drop = false;
                            for (fi, fty) in ftys.into_iter().enumerate() {
                                let f_llvm_i = v_lay.llvm_indices[fi];
                                let fgep = self.fresh();
                                let f_saved = self.out.len();
                                let res = self.emit_cleanup_ptr(&fgep, fty, abandon_mode);
                                let f_ir = self.out.split_off(f_saved);
                                res?;
                                if !f_ir.is_empty() {
                                    any_drop = true;
                                    let _ = writeln!(
                                        self.out,
                                        "  {fgep} = getelementptr inbounds {v_llvm}, ptr {vp}, i32 0, i32 {f_llvm_i}"
                                    );
                                    self.out.push_str(&f_ir);
                                }
                            }
                            let v_ir = self.out.split_off(saved_len);
                            if any_drop {
                                let mut full_v_ir = String::new();
                                let _ = writeln!(
                                    full_v_ir,
                                    "  {vp} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {v_slot}"
                                );
                                full_v_ir.push_str(&v_ir);
                                variant_drops.push((vi, full_v_ir));
                            }
                        }
                        if variant_drops.is_empty() {
                            return Ok(());
                        }
                        let tag_p = self.fresh();
                        let tag = self.fresh();
                        let done_bb = self.fresh();
                        let done_lbl = done_bb[1..].to_string();
                        let _ = writeln!(
                            self.out,
                            "  {tag_p} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 0"
                        );
                        let _ = writeln!(self.out, "  {tag} = load i32, ptr {tag_p}");
                        let mut arm_lbls = Vec::with_capacity(variant_drops.len());
                        for _ in &variant_drops {
                            let bb = self.fresh();
                            arm_lbls.push(bb[1..].to_string());
                        }
                        let _ = writeln!(self.out, "  switch i32 {tag}, label %{done_lbl} [");
                        for ((vi, _), lbl) in variant_drops.iter().zip(&arm_lbls) {
                            let _ = writeln!(self.out, "    i32 {vi}, label %{lbl}");
                        }
                        let _ = writeln!(self.out, "  ]");
                        for ((_, v_ir), lbl) in variant_drops.into_iter().zip(&arm_lbls) {
                            let _ = writeln!(self.out, "{lbl}:");
                            self.out.push_str(&v_ir);
                            let _ = writeln!(self.out, "  br label %{done_lbl}");
                        }
                        let _ = writeln!(self.out, "{done_lbl}:");
                        Ok(())
                    }
                }
            }
            TyKind::Tuple(elems) => {
                let base_llvm = llvm_storage_ty(self.module, ty)?;
                for (i, &ety) in elems.iter().enumerate().rev() {
                    let llvm_i = tuple_field_llvm_idx(self.module, &elems, i)?;
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {llvm_i}"
                    );
                    self.emit_cleanup_ptr(&gep, ety, abandon_mode)?;
                }
                Ok(())
            }
            TyKind::Array { element, length } => {
                if self.tys().needs_cleanup(element, &ParamEnv::default()) && length > 0 {
                    let elem_llvm = llvm_storage_ty(self.module, element)?;
                    let idx_slot = self.alloc_entry("i64");
                    let _ = writeln!(self.out, "  store i64 0, ptr {idx_slot}");
                    let head = self.fresh();
                    let body_bb = self.fresh();
                    let done = self.fresh();
                    let (hl, bl, dl) = (&head[1..], &body_bb[1..], &done[1..]);
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{hl}:");
                    let cur = self.fresh();
                    let _ = writeln!(self.out, "  {cur} = load i64, ptr {idx_slot}");
                    let cond = self.fresh();
                    let _ = writeln!(self.out, "  {cond} = icmp ult i64 {cur}, {length}");
                    let _ = writeln!(self.out, "  br i1 {cond}, label %{bl}, label %{dl}");
                    let _ = writeln!(self.out, "{bl}:");
                    let elem_ptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {elem_ptr} = getelementptr inbounds {elem_llvm}, ptr {ptr}, i64 {cur}"
                    );
                    self.emit_cleanup_ptr(&elem_ptr, element, abandon_mode)?;
                    let next = self.fresh();
                    let _ = writeln!(self.out, "  {next} = add i64 {cur}, 1");
                    let _ = writeln!(self.out, "  store i64 {next}, ptr {idx_slot}");
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{dl}:");
                }
                Ok(())
            }
            TyKind::Closure { def, args } => {
                let Some(cdef) = self.tys().closure(def).cloned() else {
                    return Ok(());
                };
                let ctys: Vec<TyId> = cdef
                    .captures
                    .iter()
                    .map(|&cty| self.tys().subst_lookup(cty, args).unwrap_or(cty))
                    .collect();
                let clay = closure_capture_llvm_layout(self.module, &ctys)?;
                let base_llvm = clay.llvm_ty;
                for (i, fty) in ctys.into_iter().enumerate() {
                    let llvm_i = clay.llvm_indices[i];
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {llvm_i}"
                    );
                    self.emit_cleanup_ptr(&gep, fty, abandon_mode)?;
                }
                Ok(())
            }
            TyKind::ErrorUnion { ok, err } => {
                let base_llvm = llvm_storage_ty(self.module, ty)?;
                let ok_slot = error_union_arm_llvm_slot(self.module, ok, err, true)?;
                let err_slot = error_union_arm_llvm_slot(self.module, ok, err, false)?;
                let tag_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tag_ptr} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 0"
                );
                let tag = self.fresh();
                let _ = writeln!(self.out, "  {tag} = load i1, ptr {tag_ptr}");
                let ok_bb = self.fresh();
                let err_bb = self.fresh();
                let done_bb = self.fresh();
                let (ol, el, dl) = (&ok_bb[1..], &err_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {tag}, label %{ol}, label %{el}");
                let _ = writeln!(self.out, "{ol}:");
                let ok_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_ptr} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {ok_slot}"
                );
                self.emit_cleanup_ptr(&ok_ptr, ok, abandon_mode)?;
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{el}:");
                let err_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {err_ptr} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {err_slot}"
                );
                self.emit_cleanup_ptr(&err_ptr, err, abandon_mode)?;
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::Mutex { payload: elem }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                if !self.is_windows() {
                    let rc = self.fresh();
                    let ok = self.fresh();
                    let tid = self.tmp;
                    self.tmp += 1;
                    let l_ok = format!("mdo_ok_{tid}");
                    let l_ab = format!("mdo_ab_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {rc} = call i32 @pthread_mutex_destroy(ptr {handle})"
                    );
                    let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                    let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                    let _ = writeln!(self.out, "{l_ab}:");
                    self.emit_trap();
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                let (_, elem_al) = type_storage_size_align(self.module, elem)?;
                let payload_off = align_up_u64(64, elem_al);
                let pay_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {pay_ptr} = getelementptr inbounds i8, ptr {handle}, i64 {payload_off}"
                );
                self.emit_cleanup_ptr(&pay_ptr, elem, abandon_mode)?;
                if type_needs_aligned_heap(self.module, elem)? {
                    let _ = writeln!(self.out, "  call void @__zil_aligned_free(ptr {handle})");
                } else {
                    let _ = writeln!(self.out, "  call void @free(ptr {handle})");
                }
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::MutexGuard { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                if self.is_windows() {
                    let _ = writeln!(
                        self.out,
                        "  call void @ReleaseSRWLockExclusive(ptr {handle})"
                    );
                } else {
                    let rc = self.fresh();
                    let ok = self.fresh();
                    let tid = self.tmp;
                    self.tmp += 1;
                    let l_ok = format!("mgo_ok_{tid}");
                    let l_ab = format!("mgo_ab_{tid}");
                    let _ = writeln!(
                        self.out,
                        "  {rc} = call i32 @pthread_mutex_unlock(ptr {handle})"
                    );
                    let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                    let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                    let _ = writeln!(self.out, "{l_ab}:");
                    self.emit_trap();
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::ScopeArena { addr }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                match addr {
                    ScopeAddr::Native => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_scope_arena_drop(ptr {handle})"
                        );
                    }
                    ScopeAddr::U32 | ScopeAddr::U16 => {
                        let _ = writeln!(
                            self.out,
                            "  call void @__zil_compact_arena_drop(ptr {handle})"
                        );
                    }
                }
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::Pool { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(self.out, "  call void @__zil_pool_drop(ptr {handle})");
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::Vec { element }) => {
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {ptr}, i32 0, i32 0"
                );
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                if self.tys().needs_cleanup(element, &ParamEnv::default()) {
                    let len_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {ptr}, i32 0, i32 1"
                    );
                    let len = self.fresh();
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                    let elem_llvm = llvm_storage_ty(self.module, element)?;
                    let idx_slot = self.alloc_entry("i64");
                    let _ = writeln!(self.out, "  store i64 0, ptr {idx_slot}");
                    let head = self.fresh();
                    let body_bb = self.fresh();
                    let done = self.fresh();
                    let (hl, bl, dl) = (&head[1..], &body_bb[1..], &done[1..]);
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{hl}:");
                    let cur = self.fresh();
                    let _ = writeln!(self.out, "  {cur} = load i64, ptr {idx_slot}");
                    let cond = self.fresh();
                    let _ = writeln!(self.out, "  {cond} = icmp slt i64 {cur}, {len}");
                    let _ = writeln!(self.out, "  br i1 {cond}, label %{bl}, label %{dl}");
                    let _ = writeln!(self.out, "{bl}:");
                    let elem_ptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {elem_ptr} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {cur}"
                    );
                    self.emit_cleanup_ptr(&elem_ptr, element, abandon_mode)?;
                    let next = self.fresh();
                    let _ = writeln!(self.out, "  {next} = add i64 {cur}, 1");
                    let _ = writeln!(self.out, "  store i64 {next}, ptr {idx_slot}");
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{dl}:");
                }
                if type_needs_aligned_heap(self.module, element)? {
                    let _ = writeln!(self.out, "  call void @__zil_aligned_free(ptr {data})");
                } else {
                    let _ = writeln!(self.out, "  call void @free(ptr {data})");
                }
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::VecIntoIter { element }) => {
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {ptr}, i32 0, i32 0"
                );
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                if self.tys().needs_cleanup(element, &ParamEnv::default()) {
                    let head_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {head_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {ptr}, i32 0, i32 1"
                    );
                    let len_slot = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {ptr}, i32 0, i32 2"
                    );
                    let head_val = self.fresh();
                    let _ = writeln!(self.out, "  {head_val} = load i64, ptr {head_slot}");
                    let len = self.fresh();
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                    let elem_llvm = llvm_storage_ty(self.module, element)?;
                    let idx_slot = self.alloc_entry("i64");
                    let _ = writeln!(self.out, "  store i64 {len}, ptr {idx_slot}");
                    let head_bb = self.fresh();
                    let body_bb = self.fresh();
                    let done = self.fresh();
                    let (hl, bl, dl) = (&head_bb[1..], &body_bb[1..], &done[1..]);
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{hl}:");
                    let cur = self.fresh();
                    let _ = writeln!(self.out, "  {cur} = load i64, ptr {idx_slot}");
                    let cond = self.fresh();
                    let _ = writeln!(self.out, "  {cond} = icmp sgt i64 {cur}, {head_val}");
                    let _ = writeln!(self.out, "  br i1 {cond}, label %{bl}, label %{dl}");
                    let _ = writeln!(self.out, "{bl}:");
                    let prev = self.fresh();
                    let _ = writeln!(self.out, "  {prev} = sub i64 {cur}, 1");
                    let _ = writeln!(self.out, "  store i64 {prev}, ptr {idx_slot}");
                    let elem_ptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {elem_ptr} = getelementptr inbounds {elem_llvm}, ptr {data}, i64 {prev}"
                    );
                    self.emit_cleanup_ptr(&elem_ptr, element, abandon_mode)?;
                    let _ = writeln!(self.out, "  br label %{hl}");
                    let _ = writeln!(self.out, "{dl}:");
                }
                if type_needs_aligned_heap(self.module, element)? {
                    let _ = writeln!(self.out, "  call void @__zil_aligned_free(ptr {data})");
                } else {
                    let _ = writeln!(self.out, "  call void @free(ptr {data})");
                }
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::Cell { inner }) => {
                self.emit_cleanup_ptr(ptr, inner, abandon_mode)
            }
            TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_scope_drop(ptr {handle})"
                );
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::SerialExec) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_serial_exec_destroy(ptr {handle})"
                );
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::AsyncTask { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_task_drop_handle(ptr {handle})"
                );
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::AsyncTaskGroup) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_group_drop(ptr {handle})"
                );
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::AsyncTaskReservation { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_reservation_drop(ptr {handle})"
                );
                Ok(())
            }
            TyKind::BoxDyn { .. } => {
                self.emit_owned_dyn_drop(ptr);
                Ok(())
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Never
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Slice(_)
            | TyKind::Ref { .. }
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => Ok(()),
        }
    }

    pub(super) fn emit_owned_dyn_drop(&mut self, ptr: &str) {
        let fat = self.fresh();
        let data = self.fresh();
        let vt = self.fresh();
        let nonnull = self.fresh();
        let drop_fn = self.fresh();
        let lbl_drop = format!("od_drop_{}", self.tmp);
        let lbl_done = format!("od_drop_done_{}", self.tmp);
        self.tmp += 1;
        let _ = writeln!(self.out, "  {fat} = load {{ ptr, ptr }}, ptr {ptr}");
        let _ = writeln!(self.out, "  {data} = extractvalue {{ ptr, ptr }} {fat}, 0");
        let _ = writeln!(self.out, "  {vt} = extractvalue {{ ptr, ptr }} {fat}, 1");
        let _ = writeln!(self.out, "  {nonnull} = icmp ne ptr {data}, null");
        let _ = writeln!(
            self.out,
            "  br i1 {nonnull}, label %{lbl_drop}, label %{lbl_done}"
        );
        let _ = writeln!(self.out, "{lbl_drop}:");
        let _ = writeln!(self.out, "  {drop_fn} = load ptr, ptr {vt}");
        let _ = writeln!(self.out, "  call void {drop_fn}(ptr {data})");
        let _ = writeln!(self.out, "  br label %{lbl_done}");
        let _ = writeln!(self.out, "{lbl_done}:");
    }

    pub(super) fn emit_assign(
        &mut self,
        dest: &Place,
        value: &Rvalue,
    ) -> Result<(), BodyEmitError> {
        let (d_ptr, d_ty) = self.emit_place_ptr(dest)?;
        self.emit_assign_to_ptr(&d_ptr, d_ty, Some(dest), value)
    }

    pub(super) fn emit_assign_to_ptr(
        &mut self,
        d_ptr: &str,
        d_ty: TyId,
        tbaa_dest: Option<&Place>,
        value: &Rvalue,
    ) -> Result<(), BodyEmitError> {
        let d_llvm = llvm_ty(self.module, d_ty)?;
        match value {
            Rvalue::Use(op) => {
                let (v, lt, _) = self.emit_operand(op)?;
                if lt != "void" && d_llvm != "void" {
                    if let Some(tag) = tbaa_dest.and_then(|d| self.place_tbaa_tag(d)) {
                        let _ =
                            writeln!(self.out, "  store {d_llvm} {v}, ptr {d_ptr}, !tbaa !{tag}");
                    } else {
                        let _ = writeln!(self.out, "  store {d_llvm} {v}, ptr {d_ptr}");
                    }
                }
                Ok(())
            }
            Rvalue::Ref { place, .. } | Rvalue::Reserve { place, .. } => {
                // Compact `dyn Trait@p` (`{ i32/i16, ptr }`) borrowed as `dyn Trait^`/`~` (`{ ptr, ptr }`):
                // resolve field 0 (offset) against the compact arena base and preserve field 1 (vtable).
                if let Some((&Projection::CompactDeref(arena_local), prefix_projs)) =
                    place.projections.split_last()
                {
                    let prefix = Place {
                        root: place.root,
                        projections: prefix_projs.to_vec(),
                    };
                    let (base_ptr, base_ty) = self.emit_place_ptr(&prefix)?;
                    if let Some(TyKind::ScopePtr { addr, pointee, .. }) = self.tys().get(base_ty)
                        && matches!(self.tys().get(*pointee), Some(TyKind::Dyn { .. }))
                    {
                        let off_lt = match addr {
                            ScopeAddr::U32 => "i32",
                            ScopeAddr::U16 => "i16",
                            ScopeAddr::Native => {
                                return Err(BodyEmitError::new(
                                    "compact deref on native dyn scope ptr",
                                ));
                            }
                        };
                        let fat_off_lt = format!("{{ {off_lt}, ptr }}");
                        let fat_off = self.fresh();
                        let _ =
                            writeln!(self.out, "  {fat_off} = load {fat_off_lt}, ptr {base_ptr}");
                        let off = self.fresh();
                        let vt = self.fresh();
                        let _ =
                            writeln!(self.out, "  {off} = extractvalue {fat_off_lt} {fat_off}, 0");
                        let _ =
                            writeln!(self.out, "  {vt} = extractvalue {fat_off_lt} {fat_off}, 1");
                        let arena_base = self.emit_compact_arena_base(arena_local)?;
                        let off64 = self.fresh();
                        let _ = writeln!(self.out, "  {off64} = zext {off_lt} {off} to i64");
                        let data_ptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_ptr} = getelementptr inbounds i8, ptr {arena_base}, i64 {off64}"
                        );
                        let p0 = self.fresh();
                        let p1 = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {p0} = insertvalue {{ ptr, ptr }} undef, ptr {data_ptr}, 0"
                        );
                        let _ = writeln!(
                            self.out,
                            "  {p1} = insertvalue {{ ptr, ptr }} {p0}, ptr {vt}, 1"
                        );
                        let _ = writeln!(self.out, "  store {{ ptr, ptr }} {p1}, ptr {d_ptr}");
                        return Ok(());
                    }
                }
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                match self.tys().get(p_ty) {
                    Some(TyKind::Slice(_)) => {
                        let fat = self.fresh();
                        let _ = writeln!(self.out, "  {fat} = load {{ ptr, i64 }}, ptr {p_ptr}");
                        let _ = writeln!(self.out, "  store {{ ptr, i64 }} {fat}, ptr {d_ptr}");
                    }
                    Some(TyKind::Dyn { .. }) => {
                        let fat = self.fresh();
                        let _ = writeln!(self.out, "  {fat} = load {{ ptr, ptr }}, ptr {p_ptr}");
                        let _ = writeln!(self.out, "  store {{ ptr, ptr }} {fat}, ptr {d_ptr}");
                    }
                    _ => {
                        let _ = writeln!(self.out, "  store ptr {p_ptr}, ptr {d_ptr}");
                    }
                }
                Ok(())
            }
            Rvalue::SliceRef {
                place, start, end, ..
            } => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                let (base_data, base_len, elem_ty) = match self.tys().get(p_ty) {
                    Some(TyKind::Array { element, length }) => {
                        (p_ptr, (*length as i64).to_string(), *element)
                    }
                    Some(TyKind::Slice(element)) => {
                        let dp_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {dp_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {p_ptr}, i32 0, i32 0"
                        );
                        let dp = self.fresh();
                        let _ = writeln!(self.out, "  {dp} = load ptr, ptr {dp_slot}");
                        let len_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {p_ptr}, i32 0, i32 1"
                        );
                        let len = self.fresh();
                        let len_range = self.refs.tbaa.nonneg_len_range_id();
                        let _ = writeln!(
                            self.out,
                            "  {len} = load i64, ptr {len_slot}, !range !{len_range}"
                        );
                        (dp, len, *element)
                    }
                    _ => return Err(BodyEmitError::new("SliceRef on non-array/slice")),
                };
                let start_v = match start {
                    Some(op) => {
                        let (v, lt, _) = self.emit_operand(op)?;
                        if lt == "i32" {
                            let ext = self.fresh();
                            let _ = writeln!(self.out, "  {ext} = zext i32 {v} to i64");
                            ext
                        } else {
                            v
                        }
                    }
                    None => "0".into(),
                };
                let end_v = match end {
                    Some(op) => {
                        let (v, lt, _) = self.emit_operand(op)?;
                        if lt == "i32" {
                            let ext = self.fresh();
                            let _ = writeln!(self.out, "  {ext} = zext i32 {v} to i64");
                            ext
                        } else {
                            v
                        }
                    }
                    None => base_len.clone(),
                };
                let tid = self.tmp;
                self.tmp += 1;
                let l_ok = format!("slice_ok_{tid}");
                let l_oob = format!("slice_oob_{tid}");
                let ok1 = self.fresh();
                let _ = writeln!(self.out, "  {ok1} = icmp ule i64 {start_v}, {end_v}");
                let ok2 = self.fresh();
                let _ = writeln!(self.out, "  {ok2} = icmp ule i64 {end_v}, {base_len}");
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = and i1 {ok1}, {ok2}");
                let _ = writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_oob}");
                let _ = writeln!(self.out, "{l_oob}:");
                self.emit_trap();
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{l_ok}:");
                let elem_llvm = llvm_storage_ty(self.module, elem_ty)?;
                let (gep_idx_ty, gep_start_val) = if self.pointer_bits() == 32 {
                    let mut seen = Vec::new();
                    let (elem_sz, elem_al) =
                        target_storage_size_align(self.tys(), self.layout(), elem_ty, &mut seen)?;
                    let stride = align_up_u64(elem_sz, elem_al);
                    let end_ok = self.fresh();
                    let _ = writeln!(self.out, "  {end_ok} = icmp ule i64 {end_v}, 2147483647");
                    self.emit_trap_unless("sl32_end", &end_ok);
                    let end_off = if stride <= 1 {
                        end_v.clone()
                    } else {
                        self.refs
                            .llvm_intrinsics
                            .insert("declare { i64, i1 } @llvm.umul.with.overflow.i64(i64, i64)");
                        let pair = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {pair} = call {{ i64, i1 }} @llvm.umul.with.overflow.i64(i64 {end_v}, i64 {stride})"
                        );
                        let off = self.fresh();
                        let _ =
                            writeln!(self.out, "  {off} = extractvalue {{ i64, i1 }} {pair}, 0");
                        let ov = self.fresh();
                        let _ = writeln!(self.out, "  {ov} = extractvalue {{ i64, i1 }} {pair}, 1");
                        self.emit_trap_if("sl32_mul", &ov);
                        let off_ok = self.fresh();
                        let _ = writeln!(self.out, "  {off_ok} = icmp ule i64 {off}, 2147483647");
                        self.emit_trap_unless("sl32_off", &off_ok);
                        off
                    };
                    let base32 = self.fresh();
                    let _ = writeln!(self.out, "  {base32} = ptrtoint ptr {base_data} to i32");
                    let base64 = self.fresh();
                    let _ = writeln!(self.out, "  {base64} = zext i32 {base32} to i64");
                    let end_addr = self.fresh();
                    let _ = writeln!(self.out, "  {end_addr} = add i64 {base64}, {end_off}");
                    let mem_ok = self.fresh();
                    let _ = writeln!(self.out, "  {mem_ok} = icmp ule i64 {end_addr}, 4294967296");
                    self.emit_trap_unless("sl32_mem", &mem_ok);
                    let start32 = self.fresh();
                    let _ = writeln!(self.out, "  {start32} = trunc i64 {start_v} to i32");
                    ("i32", start32)
                } else {
                    ("i64", start_v.clone())
                };
                let new_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {new_ptr} = getelementptr inbounds {elem_llvm}, ptr {base_data}, {gep_idx_ty} {gep_start_val}"
                );
                let new_len = self.fresh();
                let _ = writeln!(self.out, "  {new_len} = sub i64 {end_v}, {start_v}");
                let s0 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {s0} = insertvalue {{ ptr, i64 }} undef, ptr {new_ptr}, 0"
                );
                let s1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {s1} = insertvalue {{ ptr, i64 }} {s0}, i64 {new_len}, 1"
                );
                let _ = writeln!(self.out, "  store {{ ptr, i64 }} {s1}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::AddrOf { place, .. } => {
                let (p_ptr, _) = self.emit_place_ptr(place)?;
                let _ = writeln!(self.out, "  store ptr {p_ptr}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::PtrCast { operand, to } => {
                let (v, from_lt, _) = self.emit_operand(operand)?;
                let to_lt = llvm_ty(self.module, *to)?;
                if from_lt == to_lt {
                    let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                } else if from_lt == "{ ptr, i64 }" && to_lt == "ptr" {
                    let data = self.fresh();
                    let _ = writeln!(self.out, "  {data} = extractvalue {{ ptr, i64 }} {v}, 0");
                    let _ = writeln!(self.out, "  store ptr {data}, ptr {d_ptr}");
                } else if from_lt == "ptr" && (to_lt == "i64" || to_lt == "i32") {
                    let addr = self.fresh();
                    let _ = writeln!(self.out, "  {addr} = ptrtoint ptr {v} to {to_lt}");
                    let _ = writeln!(self.out, "  store {to_lt} {addr}, ptr {d_ptr}");
                } else {
                    return Err(BodyEmitError::new(format!(
                        "unsupported PtrCast from {from_lt} to {to_lt}"
                    )));
                }
                Ok(())
            }
            Rvalue::PtrAdd { ptr, count } => {
                let (p_val, _, p_ty) = self.emit_operand(ptr)?;
                let (c_val, c_lt, _) = self.emit_operand(count)?;
                let pointee = match p_ty.and_then(|t| self.tys().get(t)) {
                    Some(TyKind::RawPtr { pointee, .. }) => *pointee,
                    _ => return Err(BodyEmitError::new("PtrAdd on non-raw-pointer")),
                };
                let elem_llvm = llvm_storage_ty(self.module, pointee)?;
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {res} = getelementptr {elem_llvm}, ptr {p_val}, {c_lt} {c_val}"
                );
                let _ = writeln!(self.out, "  store ptr {res}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::UnsizeDyn { operand, to } => {
                let (val, val_lt, from_ty) = self.emit_operand(operand)?;
                let from_ty = from_ty
                    .ok_or_else(|| BodyEmitError::new("UnsizeDyn operand missing concrete type"))?;
                let (dyn_id, concrete_ty) =
                    zil_ir::body::unsize_dyn_target(self.tys(), from_ty, *to).ok_or_else(|| {
                        BodyEmitError::new("UnsizeDyn has invalid concrete/dyn target pair")
                    })?;
                let vt_idx = self
                    .module
                    .dyn_impls
                    .iter()
                    .position(|d| {
                        d.dyn_id == dyn_id
                            && self.tys().same_erased_region(d.concrete_ty, concrete_ty)
                    })
                    .ok_or_else(|| {
                        BodyEmitError::new(format!(
                            "UnsizeDyn missing DynImpl for ({dyn_id:?}, {concrete_ty:?})"
                        ))
                    })?;
                self.refs.dyns.push(vt_idx);
                let p0 = self.fresh();
                let p1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {p0} = insertvalue {d_llvm} undef, {val_lt} {val}, 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {p1} = insertvalue {d_llvm} {p0}, ptr @__zil_vtable_{vt_idx}, 1"
                );
                let _ = writeln!(self.out, "  store {d_llvm} {p1}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::Aggregate { kind, operands } => {
                if d_llvm == "void" {
                    return Ok(());
                }
                match kind {
                    AggregateKind::Tuple => {
                        let elems = match self.tys().get(d_ty) {
                            Some(TyKind::Tuple(elems)) => elems.clone(),
                            _ => Vec::new(),
                        };
                        for (i, op) in operands.iter().enumerate() {
                            let (v, lt, _) = self.emit_operand(op)?;
                            let llvm_i = if elems.is_empty() {
                                i
                            } else {
                                tuple_field_llvm_idx(self.module, &elems, i)?
                            };
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {llvm_i}"
                            );
                            if lt == "void" {
                                let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                            } else {
                                let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                            }
                        }
                        Ok(())
                    }
                    AggregateKind::Closure { def, args } => {
                        let ctys: Vec<TyId> = self
                            .tys()
                            .closure(*def)
                            .map(|cdef| {
                                cdef.captures
                                    .iter()
                                    .map(|&c| self.tys().subst_lookup(c, *args).unwrap_or(c))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let clay = closure_capture_llvm_layout(self.module, &ctys)?;
                        for (i, op) in operands.iter().enumerate() {
                            let (v, lt, _) = self.emit_operand(op)?;
                            let llvm_i = clay.llvm_indices.get(i).copied().unwrap_or(i);
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {llvm_i}"
                            );
                            if lt == "void" {
                                let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                            } else {
                                let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                            }
                        }
                        Ok(())
                    }
                    AggregateKind::Array { .. } => {
                        for (i, op) in operands.iter().enumerate() {
                            let (v, lt, _) = self.emit_operand(op)?;
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i64 0, i64 {i}"
                            );
                            if lt == "void" {
                                let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                            } else {
                                let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                            }
                        }
                        Ok(())
                    }
                    AggregateKind::Adt { adt, variant, args } => {
                        if let Some((_, lt, zero)) = niche_zero_option(self.tys(), *adt, *args) {
                            if variant.0 == 0 {
                                let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
                            } else if let Some(op) = operands.first() {
                                let (v, _, _) = self.emit_operand(op)?;
                                let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
                            }
                            return Ok(());
                        }
                        let def = self
                            .tys()
                            .get_adt(*adt)
                            .ok_or_else(|| BodyEmitError::new("missing ADT"))?;
                        match def.kind {
                            AdtKind::Record => {
                                for (i, op) in operands.iter().enumerate() {
                                    let (v, lt, _) = self.emit_operand(op)?;
                                    let llvm_i =
                                        record_field_llvm_idx(self.module, *adt, *args, i)?;
                                    let gep = self.fresh();
                                    let _ = writeln!(
                                        self.out,
                                        "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {llvm_i}"
                                    );
                                    if lt == "void" {
                                        let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                                    } else {
                                        let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                                    }
                                }
                            }
                            AdtKind::Enum => {
                                let tag_ptr = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {tag_ptr} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                                );
                                let _ =
                                    writeln!(self.out, "  store i32 {}, ptr {tag_ptr}", variant.0);
                                for (i, op) in operands.iter().enumerate() {
                                    let (v, lt, _) = self.emit_operand(op)?;
                                    let (v_slot, f_slot) = enum_variant_llvm_slot_and_field(
                                        self.module,
                                        *adt,
                                        *args,
                                        variant.0 as usize,
                                        i,
                                    )?;
                                    let gep = self.fresh();
                                    let _ = writeln!(
                                        self.out,
                                        "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {v_slot}, i32 {f_slot}"
                                    );
                                    if lt == "void" {
                                        let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                                    } else {
                                        let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                                    }
                                }
                            }
                        }
                        Ok(())
                    }
                }
            }
            Rvalue::ErrorUnion { ok, value, .. } => {
                let tag_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tag_ptr} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(
                    self.out,
                    "  store i1 {}, ptr {tag_ptr}",
                    if *ok { 1 } else { 0 }
                );
                let (v, lt, _) = self.emit_operand(value)?;
                let slot = match self.tys().get(d_ty) {
                    Some(TyKind::ErrorUnion {
                        ok: ok_ty,
                        err: err_ty,
                    }) => error_union_arm_llvm_slot(self.module, *ok_ty, *err_ty, *ok)?,
                    _ => {
                        if *ok {
                            1
                        } else {
                            2
                        }
                    }
                };
                let val_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {val_ptr} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {slot}"
                );
                if lt == "void" {
                    let _ = writeln!(self.out, "  store i8 0, ptr {val_ptr}");
                } else {
                    let _ = writeln!(self.out, "  store {lt} {v}, ptr {val_ptr}");
                }
                Ok(())
            }
            Rvalue::Unary { op, operand } => {
                let (v, lt, op_ty) = self.emit_operand(operand)?;
                let res = self.fresh();
                match op {
                    UnOp::Not => {
                        let _ = writeln!(self.out, "  {res} = xor {lt} {v}, -1");
                    }
                    UnOp::WrappingNeg => {
                        let _ = writeln!(self.out, "  {res} = sub {lt} 0, {v}");
                    }
                    UnOp::Neg => {
                        if lt == "float" || lt == "double" {
                            let _ = writeln!(self.out, "  {res} = fneg {lt} {v}");
                        } else {
                            let signed = operand_is_signed_int(self.tys(), operand, op_ty);
                            if signed && let Some(min_val) = llvm_int_signed_min(&lt) {
                                let is_min = self.fresh();
                                let _ =
                                    writeln!(self.out, "  {is_min} = icmp eq {lt} {v}, {min_val}");
                                self.emit_trap_if("neg", &is_min);
                            }
                            let _ = writeln!(self.out, "  {res} = sub {lt} 0, {v}");
                        }
                    }
                }
                let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::Binary { op, lhs, rhs } => {
                let (lv, lt, l_ty) = self.emit_operand(lhs)?;
                let (rv, _, _) = self.emit_operand(rhs)?;
                if matches!(op, BinOp::Eq | BinOp::Ne)
                    && let Some(TyKind::ScopePtr { addr, pointee, .. }) =
                        l_ty.and_then(|t| self.tys().get(t))
                    && matches!(self.tys().get(*pointee), Some(TyKind::Dyn { .. }))
                {
                    let data_lt = match addr {
                        ScopeAddr::Native => "ptr",
                        ScopeAddr::U32 => "i32",
                        ScopeAddr::U16 => "i16",
                    };
                    let l_data = self.fresh();
                    let r_data = self.fresh();
                    let res = self.fresh();
                    let pred = if *op == BinOp::Eq { "eq" } else { "ne" };
                    let _ = writeln!(self.out, "  {l_data} = extractvalue {lt} {lv}, 0");
                    let _ = writeln!(self.out, "  {r_data} = extractvalue {lt} {rv}, 0");
                    let _ = writeln!(
                        self.out,
                        "  {res} = icmp {pred} {data_lt} {l_data}, {r_data}"
                    );
                    let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                    return Ok(());
                }
                let signed = operand_is_signed_int(self.tys(), lhs, l_ty);
                let is_float = lt == "float" || lt == "double";
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul if !is_float => {
                        let (intr, decl) =
                            overflow_intrinsic(*op, signed, &lt).ok_or_else(|| {
                                BodyEmitError::new(format!(
                                    "unsupported checked integer arithmetic type {lt}"
                                ))
                            })?;
                        self.refs.llvm_intrinsics.insert(decl);
                        let pair = self.fresh();
                        let res = self.fresh();
                        let ov = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {pair} = call {{ {lt}, i1 }} @{intr}({lt} {lv}, {lt} {rv})"
                        );
                        let _ =
                            writeln!(self.out, "  {res} = extractvalue {{ {lt}, i1 }} {pair}, 0");
                        let _ =
                            writeln!(self.out, "  {ov} = extractvalue {{ {lt}, i1 }} {pair}, 1");
                        self.emit_trap_if("arith", &ov);
                        let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        return Ok(());
                    }
                    BinOp::Div if !is_float => {
                        let is_zero = self.fresh();
                        let _ = writeln!(self.out, "  {is_zero} = icmp eq {lt} {rv}, 0");
                        if signed {
                            let min_val = llvm_int_signed_min(&lt).ok_or_else(|| {
                                BodyEmitError::new(format!(
                                    "unsupported signed division integer type {lt}"
                                ))
                            })?;
                            let is_min = self.fresh();
                            let _ = writeln!(self.out, "  {is_min} = icmp eq {lt} {lv}, {min_val}");
                            let is_neg1 = self.fresh();
                            let _ = writeln!(self.out, "  {is_neg1} = icmp eq {lt} {rv}, -1");
                            let is_ov = self.fresh();
                            let _ = writeln!(self.out, "  {is_ov} = and i1 {is_min}, {is_neg1}");
                            let bad = self.fresh();
                            let _ = writeln!(self.out, "  {bad} = or i1 {is_zero}, {is_ov}");
                            self.emit_trap_if("div", &bad);
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = sdiv {lt} {lv}, {rv}");
                            let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        } else {
                            self.emit_trap_if("div", &is_zero);
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = udiv {lt} {lv}, {rv}");
                            let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        }
                        return Ok(());
                    }
                    BinOp::Rem if !is_float => {
                        let is_zero = self.fresh();
                        let _ = writeln!(self.out, "  {is_zero} = icmp eq {lt} {rv}, 0");
                        if signed {
                            let min_val = llvm_int_signed_min(&lt).ok_or_else(|| {
                                BodyEmitError::new(format!(
                                    "unsupported signed remainder integer type {lt}"
                                ))
                            })?;
                            let tid = self.tmp;
                            self.tmp += 1;
                            let l_fail = format!("rem_fail_{tid}");
                            let l_nz = format!("rem_nz_{tid}");
                            let l_do = format!("rem_do_{tid}");
                            let l_merge = format!("rem_merge_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  br i1 {is_zero}, label %{l_fail}, label %{l_nz}"
                            );
                            let _ = writeln!(self.out, "{l_fail}:");
                            self.emit_trap();
                            let _ = writeln!(self.out, "  unreachable");
                            let _ = writeln!(self.out, "{l_nz}:");
                            let is_min = self.fresh();
                            let _ = writeln!(self.out, "  {is_min} = icmp eq {lt} {lv}, {min_val}");
                            let is_neg1 = self.fresh();
                            let _ = writeln!(self.out, "  {is_neg1} = icmp eq {lt} {rv}, -1");
                            let is_ov = self.fresh();
                            let _ = writeln!(self.out, "  {is_ov} = and i1 {is_min}, {is_neg1}");
                            let _ = writeln!(
                                self.out,
                                "  br i1 {is_ov}, label %{l_merge}, label %{l_do}"
                            );
                            let _ = writeln!(self.out, "{l_do}:");
                            let rem_val = self.fresh();
                            let _ = writeln!(self.out, "  {rem_val} = srem {lt} {lv}, {rv}");
                            let _ = writeln!(self.out, "  br label %{l_merge}");
                            let _ = writeln!(self.out, "{l_merge}:");
                            let res = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {res} = phi {lt} [ 0, %{l_nz} ], [ {rem_val}, %{l_do} ]"
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        } else {
                            self.emit_trap_if("rem", &is_zero);
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = urem {lt} {lv}, {rv}");
                            let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        }
                        return Ok(());
                    }
                    BinOp::Shl | BinOp::Shr => {
                        let bits = llvm_int_bits(&lt).ok_or_else(|| {
                            BodyEmitError::new(format!("unsupported shift integer type {lt}"))
                        })?;
                        let in_bounds = self.fresh();
                        let _ = writeln!(self.out, "  {in_bounds} = icmp ult {lt} {rv}, {bits}");
                        self.emit_trap_unless("shift", &in_bounds);
                        let res = self.fresh();
                        let shift_op = match op {
                            BinOp::Shl => "shl",
                            BinOp::Shr => {
                                if signed {
                                    "ashr"
                                } else {
                                    "lshr"
                                }
                            }
                            BinOp::Add
                            | BinOp::Sub
                            | BinOp::Mul
                            | BinOp::Div
                            | BinOp::Rem
                            | BinOp::WrappingAdd
                            | BinOp::WrappingSub
                            | BinOp::WrappingMul
                            | BinOp::BitAnd
                            | BinOp::BitOr
                            | BinOp::BitXor
                            | BinOp::Eq
                            | BinOp::Ne
                            | BinOp::Lt
                            | BinOp::Le
                            | BinOp::Gt
                            | BinOp::Ge => unreachable!(),
                        };
                        let _ = writeln!(self.out, "  {res} = {shift_op} {lt} {lv}, {rv}");
                        let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                        return Ok(());
                    }
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Rem
                    | BinOp::WrappingAdd
                    | BinOp::WrappingSub
                    | BinOp::WrappingMul
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::Eq
                    | BinOp::Ne
                    | BinOp::Lt
                    | BinOp::Le
                    | BinOp::Gt
                    | BinOp::Ge => {}
                }
                let res = self.fresh();
                let instr = match op {
                    BinOp::Add => "fadd",
                    BinOp::Sub => "fsub",
                    BinOp::Mul => "fmul",
                    BinOp::Div => "fdiv",
                    BinOp::Rem => "frem",
                    BinOp::WrappingAdd => "add",
                    BinOp::WrappingSub => "sub",
                    BinOp::WrappingMul => "mul",
                    BinOp::BitAnd => "and",
                    BinOp::BitOr => "or",
                    BinOp::BitXor => "xor",
                    BinOp::Shl | BinOp::Shr => unreachable!(),
                    BinOp::Eq => {
                        if is_float {
                            "fcmp oeq"
                        } else {
                            "icmp eq"
                        }
                    }
                    BinOp::Ne => {
                        if is_float {
                            "fcmp une"
                        } else {
                            "icmp ne"
                        }
                    }
                    BinOp::Lt => {
                        if is_float {
                            "fcmp olt"
                        } else if signed {
                            "icmp slt"
                        } else {
                            "icmp ult"
                        }
                    }
                    BinOp::Le => {
                        if is_float {
                            "fcmp ole"
                        } else if signed {
                            "icmp sle"
                        } else {
                            "icmp ule"
                        }
                    }
                    BinOp::Gt => {
                        if is_float {
                            "fcmp ogt"
                        } else if signed {
                            "icmp sgt"
                        } else {
                            "icmp ugt"
                        }
                    }
                    BinOp::Ge => {
                        if is_float {
                            "fcmp oge"
                        } else if signed {
                            "icmp sge"
                        } else {
                            "icmp uge"
                        }
                    }
                };
                let _ = writeln!(self.out, "  {res} = {instr} {lt} {lv}, {rv}");
                let _ = writeln!(self.out, "  store {d_llvm} {res}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::Convert { operand, to } => {
                let (v, from_lt, from_ty) = self.emit_operand(operand)?;
                let to_lt = llvm_ty(self.module, *to)?;
                let from_int = match operand {
                    Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
                    Operand::Copy(_)
                    | Operand::Move(_)
                    | Operand::Const(
                        ConstValue::Unit | ConstValue::Bool(_) | ConstValue::Float { .. },
                    )
                    | Operand::Pooled(_) => from_ty.and_then(|t| match self.tys().get(t) {
                        Some(TyKind::Int(i)) => Some(*i),
                        _ => None,
                    }),
                };
                let from_float = match operand {
                    Operand::Const(ConstValue::Float { ty, .. }) => Some(*ty),
                    Operand::Copy(_)
                    | Operand::Move(_)
                    | Operand::Const(
                        ConstValue::Unit | ConstValue::Bool(_) | ConstValue::Int { .. },
                    )
                    | Operand::Pooled(_) => from_ty.and_then(|t| {
                        if let Some(TyKind::Float(f)) = self.tys().get(t) {
                            Some(*f)
                        } else {
                            None
                        }
                    }),
                };
                let to_kind = self.tys().get(*to);
                match (from_int, from_float, to_kind) {
                    (Some(a), _, Some(TyKind::Int(b))) => {
                        let a_spec = a.spec(self.pointer_bits());
                        let b_spec = b.spec(self.pointer_bits());
                        let ab = a_spec.bits;
                        let bb = b_spec.bits;
                        if let Operand::Const(ConstValue::Int { ty: cty, bits }) = operand {
                            let val = cty.spec(self.pointer_bits()).decode_twos_complement(*bits);
                            if b_spec.contains(val) {
                                let _ = writeln!(self.out, "  store {to_lt} {val}, ptr {d_ptr}");
                                return Ok(());
                            }
                        }
                        if a.signed() == b.signed() && ab == bb {
                            let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                            return Ok(());
                        }
                        if a.signed() && !b.signed() {
                            let ok_lo = self.fresh();
                            let _ = writeln!(self.out, "  {ok_lo} = icmp sge {from_lt} {v}, 0");
                            let ok = if ab > bb {
                                let b_max = b_spec.max();
                                let ok_hi = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {ok_hi} = icmp sle {from_lt} {v}, {b_max}"
                                );
                                let both = self.fresh();
                                let _ = writeln!(self.out, "  {both} = and i1 {ok_lo}, {ok_hi}");
                                both
                            } else {
                                ok_lo
                            };
                            self.emit_trap_unless("conv", &ok);
                        } else if !a.signed() && b.signed() {
                            if ab >= bb {
                                let b_smax = b_spec.max();
                                let ok = self.fresh();
                                let _ =
                                    writeln!(self.out, "  {ok} = icmp ule {from_lt} {v}, {b_smax}");
                                self.emit_trap_unless("conv", &ok);
                            }
                        } else if a.signed() && b.signed() {
                            if ab > bb {
                                let b_smin = b_spec.min();
                                let b_smax = b_spec.max();
                                let ok_lo = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {ok_lo} = icmp sge {from_lt} {v}, {b_smin}"
                                );
                                let ok_hi = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {ok_hi} = icmp sle {from_lt} {v}, {b_smax}"
                                );
                                let ok = self.fresh();
                                let _ = writeln!(self.out, "  {ok} = and i1 {ok_lo}, {ok_hi}");
                                self.emit_trap_unless("conv", &ok);
                            }
                        } else if ab > bb {
                            let b_umax = b_spec.max();
                            let ok = self.fresh();
                            let _ = writeln!(self.out, "  {ok} = icmp ule {from_lt} {v}, {b_umax}");
                            self.emit_trap_unless("conv", &ok);
                        }
                        if ab == bb {
                            let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                        } else {
                            let cast = if ab < bb {
                                if a.signed() { "sext" } else { "zext" }
                            } else {
                                "trunc"
                            };
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = {cast} {from_lt} {v} to {to_lt}");
                            let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
                        }
                    }
                    (Some(a), _, Some(TyKind::Float(_))) => {
                        let cast = if a.signed() { "sitofp" } else { "uitofp" };
                        let res = self.fresh();
                        let _ = writeln!(self.out, "  {res} = {cast} {from_lt} {v} to {to_lt}");
                        let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
                    }
                    (_, Some(fa), Some(TyKind::Float(fb))) => {
                        if fa == *fb {
                            let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                        } else if fa == FloatTy::F32 {
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = fpext {from_lt} {v} to {to_lt}");
                            let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
                        } else {
                            // f64 -> f32: finite source that rounds to infinity traps; NaN/inf preserve category.
                            let src_diff = self.fresh();
                            let _ = writeln!(self.out, "  {src_diff} = fsub double {v}, {v}");
                            let src_fin = self.fresh();
                            let _ =
                                writeln!(self.out, "  {src_fin} = fcmp oeq double {src_diff}, 0.0");
                            let res = self.fresh();
                            let _ = writeln!(self.out, "  {res} = fptrunc double {v} to float");
                            let res_diff = self.fresh();
                            let _ = writeln!(self.out, "  {res_diff} = fsub float {res}, {res}");
                            let res_fin = self.fresh();
                            let _ =
                                writeln!(self.out, "  {res_fin} = fcmp oeq float {res_diff}, 0.0");
                            let src_nonfin = self.fresh();
                            let _ = writeln!(self.out, "  {src_nonfin} = xor i1 {src_fin}, true");
                            let ok = self.fresh();
                            let _ = writeln!(self.out, "  {ok} = or i1 {src_nonfin}, {res_fin}");
                            self.emit_trap_unless("conv", &ok);
                            let _ = writeln!(self.out, "  store float {res}, ptr {d_ptr}");
                        }
                    }
                    (_, Some(_), Some(TyKind::Int(b))) => {
                        // Float -> Int: check finite, in half-open range [min, upper_excl), AND
                        // exact integer (v == trunc(v)) BEFORE executing fptosi/fptoui (`-0.0 -> 0`).
                        let b_spec = b.spec(self.pointer_bits());
                        let min_f = b_spec.float_lower_inclusive();
                        let upper_excl_f = b_spec.float_upper_exclusive();
                        let min_hex = format!("0x{:016X}", min_f.to_bits());
                        let upper_hex = format!("0x{:016X}", upper_excl_f.to_bits());
                        let (trunc_intr, trunc_decl) =
                            trunc_intrinsic(&from_lt).ok_or_else(|| {
                                BodyEmitError::new(format!(
                                    "unsupported float-to-int source type {from_lt}"
                                ))
                            })?;
                        self.refs.llvm_intrinsics.insert(trunc_decl);
                        let trunc_v = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {trunc_v} = call {from_lt} @{trunc_intr}({from_lt} {v})"
                        );
                        let is_int = self.fresh();
                        let _ =
                            writeln!(self.out, "  {is_int} = fcmp oeq {from_lt} {trunc_v}, {v}");
                        let ok_lo = self.fresh();
                        let _ = writeln!(self.out, "  {ok_lo} = fcmp oge {from_lt} {v}, {min_hex}");
                        let ok_hi = self.fresh();
                        let _ =
                            writeln!(self.out, "  {ok_hi} = fcmp olt {from_lt} {v}, {upper_hex}");
                        let in_range = self.fresh();
                        let _ = writeln!(self.out, "  {in_range} = and i1 {ok_lo}, {ok_hi}");
                        let ok = self.fresh();
                        let _ = writeln!(self.out, "  {ok} = and i1 {in_range}, {is_int}");
                        self.emit_trap_unless("conv", &ok);
                        let to_int_op = if b.signed() { "fptosi" } else { "fptoui" };
                        let res = self.fresh();
                        let _ =
                            writeln!(self.out, "  {res} = {to_int_op} {from_lt} {v} to {to_lt}");
                        let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
                    }
                    _ => {
                        if from_lt == to_lt {
                            let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                        } else {
                            let res = self.fresh();
                            let _ =
                                writeln!(self.out, "  {res} = bitcast {from_lt} {v} to {to_lt}");
                            let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
                        }
                    }
                }
                Ok(())
            }
            Rvalue::Discriminant(place) => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                if let Some(TyKind::Adt { adt, args }) = self.tys().get(p_ty)
                    && let Some((_, lt, zero)) = niche_zero_option(self.tys(), *adt, *args)
                {
                    let p_val = self.fresh();
                    let _ = writeln!(self.out, "  {p_val} = load {lt}, ptr {p_ptr}");
                    let is_some = self.fresh();
                    let _ = writeln!(self.out, "  {is_some} = icmp ne {lt} {p_val}, {zero}");
                    let tag = self.fresh();
                    let _ = writeln!(self.out, "  {tag} = zext i1 {is_some} to i32");
                    let _ = writeln!(self.out, "  store i32 {tag}, ptr {d_ptr}");
                    return Ok(());
                }
                let p_llvm = llvm_storage_ty(self.module, p_ty)?;
                let tag_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tag_ptr} = getelementptr inbounds {p_llvm}, ptr {p_ptr}, i32 0, i32 0"
                );
                let tag = self.fresh();
                let _ = writeln!(self.out, "  {tag} = load i32, ptr {tag_ptr}");
                let _ = writeln!(self.out, "  store i32 {tag}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::ErrorArm(place) => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                let p_llvm = llvm_storage_ty(self.module, p_ty)?;
                let tag_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {tag_ptr} = getelementptr inbounds {p_llvm}, ptr {p_ptr}, i32 0, i32 0"
                );
                let tag = self.fresh();
                let _ = writeln!(self.out, "  {tag} = load i1, ptr {tag_ptr}");
                let _ = writeln!(self.out, "  store i1 {tag}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::Len(place) => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                let dst_lt = llvm_ty(self.module, d_ty)?;
                match self.tys().get(p_ty) {
                    Some(TyKind::Array { length, .. }) => {
                        let _ = writeln!(self.out, "  store {dst_lt} {length}, ptr {d_ptr}");
                    }
                    Some(TyKind::Slice(_)) => {
                        let len_ptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_ptr} = getelementptr inbounds {{ ptr, i64 }}, ptr {p_ptr}, i32 0, i32 1"
                        );
                        let len = self.fresh();
                        let len_range = self.refs.tbaa.nonneg_len_range_id();
                        let _ = writeln!(
                            self.out,
                            "  {len} = load i64, ptr {len_ptr}, !range !{len_range}"
                        );
                        if dst_lt == "i32" {
                            let ok = self.fresh();
                            let _ = writeln!(self.out, "  {ok} = icmp ule i64 {len}, 4294967295");
                            self.emit_trap_unless("len32", &ok);
                            let len32 = self.fresh();
                            let _ = writeln!(self.out, "  {len32} = trunc i64 {len} to i32");
                            let _ = writeln!(self.out, "  store i32 {len32}, ptr {d_ptr}");
                        } else {
                            let _ = writeln!(self.out, "  store {dst_lt} {len}, ptr {d_ptr}");
                        }
                    }
                    _ => return Err(BodyEmitError::new("Len on non-array/slice")),
                }
                Ok(())
            }
            Rvalue::FnRef(fid) => {
                let sym = self.use_fn(*fid);
                let _ = writeln!(self.out, "  store ptr @{sym}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::ForeignFnRef(fid) => {
                let sym = sanitize_symbol(&self.module.foreigns[fid.index()].symbol);
                let _ = writeln!(self.out, "  store ptr @{sym}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::StaticUtf(sid) => {
                let len = self.module.statics[sid.index()].len();
                let ssym = self.use_static(sid.index());
                let s0 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {s0} = insertvalue {{ ptr, i64 }} undef, ptr @{ssym}, 0"
                );
                let s1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {s1} = insertvalue {{ ptr, i64 }} {s0}, i64 {len}, 1"
                );
                let _ = writeln!(self.out, "  store {{ ptr, i64 }} {s1}, ptr {d_ptr}");
                Ok(())
            }
        }
    }

    pub(super) fn emit_terminator(&mut self, term: &Terminator) -> Result<(), BodyEmitError> {
        match term {
            Terminator::Goto { target } => {
                let _ = writeln!(self.out, "  br label %bb{}", target.0);
                Ok(())
            }
            Terminator::Switch {
                discr,
                arms,
                otherwise,
            } => {
                let (v, lt, _) = self.emit_operand(discr)?;
                let _ = writeln!(self.out, "  switch {lt} {v}, label %bb{} [", otherwise.0);
                for (val, target) in arms {
                    let _ = writeln!(self.out, "    {lt} {val}, label %bb{}", target.0);
                }
                self.out.push_str("  ]\n");
                Ok(())
            }
            Terminator::Return { value } => {
                let (v, lt, _) = self.emit_operand(value)?;
                if self.is_stackless_frame {
                    if lt != "void" {
                        let _ = writeln!(self.out, "  store {lt} {v}, ptr %__out_ret");
                    }
                    self.out.push_str("  store i32 -1, ptr %__st_ptr\n");
                    self.out.push_str("  ret i32 0\n");
                    return Ok(());
                }
                if lt == "void" {
                    self.out.push_str("  ret void\n");
                } else {
                    let _ = writeln!(self.out, "  ret {lt} {v}");
                }
                Ok(())
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                cancel,
            } => {
                if self.try_emit_stackless_call(callee, args, dest, *target, *cancel)? {
                    return Ok(());
                }
                let (d_ptr, d_ty) = self.emit_place_ptr(dest)?;
                let d_llvm = llvm_ty(self.module, d_ty)?;
                match callee {
                    Callee::Direct(fid) => {
                        let mut arg_strs = Vec::new();
                        for a in args {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                arg_strs.push(format!("{lt} {v}"));
                            }
                        }
                        let sym = self.use_fn(*fid);
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void @{sym}({})", arg_strs.join(", "));
                        } else {
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {d_llvm} @{sym}({})",
                                arg_strs.join(", ")
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {r}, ptr {d_ptr}");
                        }
                    }
                    Callee::Foreign(fid) => {
                        let fdecl = &self.module.foreigns[fid.index()];
                        if args.len() != fdecl.params.len() {
                            return Err(BodyEmitError::new("foreign call arity mismatch"));
                        }
                        let f_params = fdecl.params.clone();
                        let f_result = fdecl.result;
                        let sym = sanitize_symbol(&fdecl.symbol);
                        let mut arg_strs = Vec::with_capacity(args.len());
                        for (a, pty) in args.iter().zip(f_params) {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                let ext = c_abi_param_suffix(self.target, self.tys(), pty);
                                arg_strs.push(format!("{lt}{ext} {v}"));
                            }
                        }
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void @{sym}({})", arg_strs.join(", "));
                        } else {
                            let ret_ext = c_abi_ret_prefix(self.target, self.tys(), f_result);
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {ret_ext}{d_llvm} @{sym}({})",
                                arg_strs.join(", ")
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {r}, ptr {d_ptr}");
                        }
                    }
                    Callee::Indirect(op) => {
                        let (fptr, _, fptr_ty) = self.emit_operand(op)?;
                        let c_abi_sig = fptr_ty.and_then(|tid| match self.tys().get(tid) {
                            Some(TyKind::Opaque(OpaqueTy::ForeignCallback { params, result })) => {
                                Some((params.clone(), *result))
                            }
                            _ => None,
                        });
                        if let Some((ref c_params, _)) = c_abi_sig
                            && args.len() != c_params.len()
                        {
                            return Err(BodyEmitError::new(
                                "indirect extern \"C\" call arity mismatch",
                            ));
                        }
                        let mut arg_strs = Vec::with_capacity(args.len());
                        for (idx, a) in args.iter().enumerate() {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                let ext = c_abi_sig.as_ref().map_or("", |(c_params, _)| {
                                    c_abi_param_suffix(self.target, self.tys(), c_params[idx])
                                });
                                arg_strs.push(format!("{lt}{ext} {v}"));
                            }
                        }
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void {fptr}({})", arg_strs.join(", "));
                        } else {
                            let ret_ext = c_abi_sig.as_ref().map_or("", |(_, c_result)| {
                                c_abi_ret_prefix(self.target, self.tys(), *c_result)
                            });
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {ret_ext}{d_llvm} {fptr}({})",
                                arg_strs.join(", ")
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {r}, ptr {d_ptr}");
                        }
                    }
                    Callee::Closure {
                        closure,
                        mode: ClosureCallMode::Shared | ClosureCallMode::Mut | ClosureCallMode::Once,
                    } => {
                        let (env_ptr, c_ty) = self.emit_place_ptr(closure)?;
                        let Some(TyKind::Closure { def, .. }) = self.tys().get(c_ty) else {
                            return Err(BodyEmitError::new("closure call on non-closure"));
                        };
                        let c_fn_id = self
                            .module
                            .functions
                            .iter()
                            .position(|f| f.body.closure == Some(*def))
                            .map(FnId::from_index)
                            .ok_or_else(|| BodyEmitError::new("closure body function missing"))?;
                        let sym = self.use_fn(c_fn_id).to_owned();
                        let mut arg_strs = vec![format!("ptr {env_ptr}")];
                        for a in args {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                arg_strs.push(format!("{lt} {v}"));
                            }
                        }
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void @{sym}({})", arg_strs.join(", "));
                        } else {
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {d_llvm} @{sym}({})",
                                arg_strs.join(", ")
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {r}, ptr {d_ptr}");
                        }
                    }
                    Callee::Intrinsic(op) => self.emit_intrinsic(*op, args, &d_ptr, d_ty)?,
                    Callee::DynSlot { object, slot } => {
                        let (obj_v, obj_lt, _obj_ty) = self.emit_operand(object)?;
                        let dyn_id =
                            resolve_dyn_id(self.module, self.body, object).ok_or_else(|| {
                                BodyEmitError::new("unable to resolve DynId for DynSlot call")
                            })?;
                        let dyn_def = self.module.tys.get_dyn(dyn_id).ok_or_else(|| {
                            BodyEmitError::new(format!("missing DynDef {dyn_id:?}"))
                        })?;
                        let slot_idx = vtable_slot_offset(dyn_def, *slot as usize) as u64;
                        let fat = if obj_lt == "ptr" {
                            let f = self.fresh();
                            let _ = writeln!(self.out, "  {f} = load {{ ptr, ptr }}, ptr {obj_v}");
                            f
                        } else {
                            obj_v
                        };
                        let data = self.fresh();
                        let vt = self.fresh();
                        let slot_p = self.fresh();
                        let fn_p = self.fresh();
                        let _ =
                            writeln!(self.out, "  {data} = extractvalue {{ ptr, ptr }} {fat}, 0");
                        let _ = writeln!(self.out, "  {vt} = extractvalue {{ ptr, ptr }} {fat}, 1");
                        let _ = writeln!(
                            self.out,
                            "  {slot_p} = getelementptr inbounds ptr, ptr {vt}, i64 {slot_idx}"
                        );
                        let _ = writeln!(self.out, "  {fn_p} = load ptr, ptr {slot_p}");
                        let mut arg_strs = Vec::with_capacity(1 + args.len());
                        arg_strs.push(format!("ptr {data}"));
                        for a in args {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                arg_strs.push(format!("{lt} {v}"));
                            }
                        }
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void {fn_p}({})", arg_strs.join(", "));
                        } else {
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {d_llvm} {fn_p}({})",
                                arg_strs.join(", ")
                            );
                            let _ = writeln!(self.out, "  store {d_llvm} {r}, ptr {d_ptr}");
                        }
                    }
                }
                let _ = writeln!(self.out, "  br label %bb{}", target.0);
                Ok(())
            }
            Terminator::Assert {
                cond,
                expected,
                target,
                trap:
                    TrapKind::Bounds
                    | TrapKind::Overflow
                    | TrapKind::DivideByZero
                    | TrapKind::Conversion
                    | TrapKind::Explicit
                    | TrapKind::Cancel,
            } => {
                let (cv, _, _) = self.emit_operand(cond)?;
                let fail_bb = self.fresh();
                let fail_label = &fail_bb[1..];
                if *expected {
                    let _ = writeln!(
                        self.out,
                        "  br i1 {cv}, label %bb{}, label %{fail_label}",
                        target.0
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  br i1 {cv}, label %{fail_label}, label %bb{}",
                        target.0
                    );
                }
                let _ = writeln!(self.out, "{fail_label}:");
                self.emit_trap();
                let _ = writeln!(self.out, "  unreachable");
                Ok(())
            }
            Terminator::Unreachable => {
                self.out.push_str("  unreachable\n");
                Ok(())
            }
            Terminator::Trap(TrapKind::Cancel) => {
                if self.is_stackless_frame {
                    self.out.push_str("  store i32 -1, ptr %__st_ptr\n");
                    self.out.push_str("  ret i32 2\n");
                    return Ok(());
                }
                let ret_llvm = llvm_ty(self.module, self.body.result)?;
                if ret_llvm == "void" {
                    self.out.push_str("  ret void\n");
                } else {
                    let _ = writeln!(self.out, "  ret {ret_llvm} zeroinitializer");
                }
                Ok(())
            }
            Terminator::Trap(
                TrapKind::Bounds
                | TrapKind::Overflow
                | TrapKind::DivideByZero
                | TrapKind::Conversion
                | TrapKind::Explicit,
            ) => {
                self.emit_trap();
                self.out.push_str("  unreachable\n");
                Ok(())
            }
        }
    }

    fn emit_trap_unless(&mut self, prefix: &str, cond: &str) {
        let tid = self.tmp;
        self.tmp += 1;
        let l_ok = format!("{prefix}_ok_{tid}");
        let l_fail = format!("{prefix}_fail_{tid}");
        let _ = writeln!(self.out, "  br i1 {cond}, label %{l_ok}, label %{l_fail}");
        let _ = writeln!(self.out, "{l_fail}:");
        self.emit_trap();
        let _ = writeln!(self.out, "  unreachable");
        let _ = writeln!(self.out, "{l_ok}:");
    }

    fn emit_trap_if(&mut self, prefix: &str, trap_cond: &str) {
        let tid = self.tmp;
        self.tmp += 1;
        let l_ok = format!("{prefix}_ok_{tid}");
        let l_fail = format!("{prefix}_fail_{tid}");
        let _ = writeln!(
            self.out,
            "  br i1 {trap_cond}, label %{l_fail}, label %{l_ok}"
        );
        let _ = writeln!(self.out, "{l_fail}:");
        self.emit_trap();
        let _ = writeln!(self.out, "  unreachable");
        let _ = writeln!(self.out, "{l_ok}:");
    }
}

fn operand_is_signed_int(tys: &TyTable, operand: &Operand, ty: Option<TyId>) -> bool {
    match operand {
        Operand::Const(ConstValue::Int { ty, .. }) => ty.signed(),
        Operand::Copy(_)
        | Operand::Move(_)
        | Operand::Const(ConstValue::Unit | ConstValue::Bool(_) | ConstValue::Float { .. })
        | Operand::Pooled(_) => ty
            .and_then(|t| tys.get(t))
            .is_some_and(|k| matches!(k, TyKind::Int(i) if i.signed())),
    }
}

fn llvm_int_bits(lt: &str) -> Option<u32> {
    match lt {
        "i8" => Some(8),
        "i16" => Some(16),
        "i32" => Some(32),
        "i64" => Some(64),
        _ => None,
    }
}

fn llvm_int_signed_min(lt: &str) -> Option<i128> {
    llvm_int_bits(lt)
        .and_then(|bits| zil_base::numeric::IntSpec::new(true, bits))
        .map(zil_base::numeric::IntSpec::min)
}

fn overflow_intrinsic(op: BinOp, signed: bool, lt: &str) -> Option<(&'static str, &'static str)> {
    match (op, signed, lt) {
        (BinOp::Add, true, "i8") => Some((
            "llvm.sadd.with.overflow.i8",
            "declare { i8, i1 } @llvm.sadd.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Add, true, "i16") => Some((
            "llvm.sadd.with.overflow.i16",
            "declare { i16, i1 } @llvm.sadd.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Add, true, "i32") => Some((
            "llvm.sadd.with.overflow.i32",
            "declare { i32, i1 } @llvm.sadd.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Add, true, "i64") => Some((
            "llvm.sadd.with.overflow.i64",
            "declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)",
        )),
        (BinOp::Add, false, "i8") => Some((
            "llvm.uadd.with.overflow.i8",
            "declare { i8, i1 } @llvm.uadd.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Add, false, "i16") => Some((
            "llvm.uadd.with.overflow.i16",
            "declare { i16, i1 } @llvm.uadd.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Add, false, "i32") => Some((
            "llvm.uadd.with.overflow.i32",
            "declare { i32, i1 } @llvm.uadd.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Add, false, "i64") => Some((
            "llvm.uadd.with.overflow.i64",
            "declare { i64, i1 } @llvm.uadd.with.overflow.i64(i64, i64)",
        )),
        (BinOp::Sub, true, "i8") => Some((
            "llvm.ssub.with.overflow.i8",
            "declare { i8, i1 } @llvm.ssub.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Sub, true, "i16") => Some((
            "llvm.ssub.with.overflow.i16",
            "declare { i16, i1 } @llvm.ssub.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Sub, true, "i32") => Some((
            "llvm.ssub.with.overflow.i32",
            "declare { i32, i1 } @llvm.ssub.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Sub, true, "i64") => Some((
            "llvm.ssub.with.overflow.i64",
            "declare { i64, i1 } @llvm.ssub.with.overflow.i64(i64, i64)",
        )),
        (BinOp::Sub, false, "i8") => Some((
            "llvm.usub.with.overflow.i8",
            "declare { i8, i1 } @llvm.usub.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Sub, false, "i16") => Some((
            "llvm.usub.with.overflow.i16",
            "declare { i16, i1 } @llvm.usub.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Sub, false, "i32") => Some((
            "llvm.usub.with.overflow.i32",
            "declare { i32, i1 } @llvm.usub.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Sub, false, "i64") => Some((
            "llvm.usub.with.overflow.i64",
            "declare { i64, i1 } @llvm.usub.with.overflow.i64(i64, i64)",
        )),
        (BinOp::Mul, true, "i8") => Some((
            "llvm.smul.with.overflow.i8",
            "declare { i8, i1 } @llvm.smul.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Mul, true, "i16") => Some((
            "llvm.smul.with.overflow.i16",
            "declare { i16, i1 } @llvm.smul.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Mul, true, "i32") => Some((
            "llvm.smul.with.overflow.i32",
            "declare { i32, i1 } @llvm.smul.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Mul, true, "i64") => Some((
            "llvm.smul.with.overflow.i64",
            "declare { i64, i1 } @llvm.smul.with.overflow.i64(i64, i64)",
        )),
        (BinOp::Mul, false, "i8") => Some((
            "llvm.umul.with.overflow.i8",
            "declare { i8, i1 } @llvm.umul.with.overflow.i8(i8, i8)",
        )),
        (BinOp::Mul, false, "i16") => Some((
            "llvm.umul.with.overflow.i16",
            "declare { i16, i1 } @llvm.umul.with.overflow.i16(i16, i16)",
        )),
        (BinOp::Mul, false, "i32") => Some((
            "llvm.umul.with.overflow.i32",
            "declare { i32, i1 } @llvm.umul.with.overflow.i32(i32, i32)",
        )),
        (BinOp::Mul, false, "i64") => Some((
            "llvm.umul.with.overflow.i64",
            "declare { i64, i1 } @llvm.umul.with.overflow.i64(i64, i64)",
        )),
        (
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::WrappingAdd
            | BinOp::WrappingSub
            | BinOp::WrappingMul
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::Shl
            | BinOp::Shr
            | BinOp::Eq
            | BinOp::Ne
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge,
            _,
            _,
        ) => None,
    }
}

fn trunc_intrinsic(from_lt: &str) -> Option<(&'static str, &'static str)> {
    match from_lt {
        "float" => Some(("llvm.trunc.f32", "declare float @llvm.trunc.f32(float)")),
        "double" => Some(("llvm.trunc.f64", "declare double @llvm.trunc.f64(double)")),
        _ => None,
    }
}
