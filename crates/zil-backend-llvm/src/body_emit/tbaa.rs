use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TbaaScalarKind {
    Bool,
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
    F32,
    F64,
    Ptr,
    ScopePtrU32,
    ScopePtrU16,
}

impl TbaaScalarKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Bool => "zil.bool",
            Self::I8 => "zil.i8",
            Self::I16 => "zil.i16",
            Self::I32 => "zil.i32",
            Self::I64 => "zil.i64",
            Self::Isize => "zil.isize",
            Self::U8 => "zil.u8",
            Self::U16 => "zil.u16",
            Self::U32 => "zil.u32",
            Self::U64 => "zil.u64",
            Self::Usize => "zil.usize",
            Self::F32 => "zil.f32",
            Self::F64 => "zil.f64",
            Self::Ptr => "zil.ptr",
            Self::ScopePtrU32 => "zil.sptr32",
            Self::ScopePtrU16 => "zil.sptr16",
        }
    }

    pub(super) fn size_align(self, layout: zil_base::TargetLayout) -> (u64, u64) {
        let ptr_sz = u64::from(layout.pointer_bytes());
        let ptr_al = u64::from(layout.pointer_abi_align);
        match self {
            Self::Bool | Self::I8 | Self::U8 => (1, 1),
            Self::I16 | Self::U16 | Self::ScopePtrU16 => (2, 2),
            Self::I32 | Self::U32 | Self::F32 | Self::ScopePtrU32 => (4, 4),
            Self::I64 | Self::U64 | Self::F64 => (8, 8),
            Self::Isize | Self::Usize | Self::Ptr => (ptr_sz, ptr_al),
        }
    }
}

pub(super) fn tbaa_scalar_kind(tys: &TyTable, id: TyId) -> Option<TbaaScalarKind> {
    let kind = tys.get(id)?;
    match kind {
        TyKind::Bool => Some(TbaaScalarKind::Bool),
        TyKind::Int(i) => Some(match i {
            IntTy::I8 => TbaaScalarKind::I8,
            IntTy::I16 => TbaaScalarKind::I16,
            IntTy::I32 => TbaaScalarKind::I32,
            IntTy::I64 => TbaaScalarKind::I64,
            IntTy::Isize => TbaaScalarKind::Isize,
            IntTy::U8 => TbaaScalarKind::U8,
            IntTy::U16 => TbaaScalarKind::U16,
            IntTy::U32 => TbaaScalarKind::U32,
            IntTy::U64 => TbaaScalarKind::U64,
            IntTy::Usize => TbaaScalarKind::Usize,
        }),
        TyKind::Float(FloatTy::F32) => Some(TbaaScalarKind::F32),
        TyKind::Float(FloatTy::F64) => Some(TbaaScalarKind::F64),
        TyKind::Ref { pointee, .. } => {
            if matches!(
                tys.get(*pointee),
                Some(TyKind::Slice(_) | TyKind::Dyn { .. })
            ) {
                None
            } else {
                Some(TbaaScalarKind::Ptr)
            }
        }
        TyKind::ScopePtr { addr, pointee, .. } => {
            if matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) {
                None
            } else {
                Some(match addr {
                    ScopeAddr::Native => TbaaScalarKind::Ptr,
                    ScopeAddr::U32 => TbaaScalarKind::ScopePtrU32,
                    ScopeAddr::U16 => TbaaScalarKind::ScopePtrU16,
                })
            }
        }
        TyKind::FnPtr { .. } => Some(TbaaScalarKind::Ptr),
        TyKind::Unit
        | TyKind::Never
        | TyKind::RawPtr { .. }
        | TyKind::Opaque(_)
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::Slice(_)
        | TyKind::Array { .. }
        | TyKind::Tuple(_)
        | TyKind::ErrorUnion { .. }
        | TyKind::Adt { .. }
        | TyKind::Closure { .. }
        | TyKind::Param(_) => None,
    }
}

pub(super) struct TbaaRecordLayout {
    pub(super) size: u64,
    pub(super) align: u64,
    pub(super) field_tys: Vec<TyId>,
    pub(super) field_offsets: Vec<u64>,
}

pub(super) fn align_up_u64(val: u64, align: u64) -> u64 {
    if align <= 1 {
        val
    } else {
        (val + align - 1) & !(align - 1)
    }
}

/// Computes exact target LLVM struct layout for a TBAA-eligible `AdtKind::Record`.
/// Returns `None` if the type is not an eligible record (for example, enums,
/// interior-mutable types, raw pointers, arrays/slices, or zero-sized fields).
pub(super) fn tbaa_record_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    id: TyId,
    visiting: &mut Vec<TyId>,
) -> Option<TbaaRecordLayout> {
    if visiting.contains(&id) {
        return None;
    }
    let Some(TyKind::Adt { adt, args }) = tys.get(id) else {
        return None;
    };
    if niche_zero_option(tys, *adt, *args).is_some() {
        return None;
    }
    let def = tys.get_adt(*adt)?;
    if def.kind != AdtKind::Record {
        return None;
    }
    let fields = &def.variants.first()?.fields;
    if fields.is_empty() {
        return None;
    }
    visiting.push(id);
    let mut cur: u64 = 0;
    let mut max_align: u64 = u64::from(def.min_align.unwrap_or(1));
    let mut field_tys = Vec::with_capacity(fields.len());
    let mut field_offsets = Vec::with_capacity(fields.len());
    for f in fields {
        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
        let (fsz, fal) = if let Some(sc) = tbaa_scalar_kind(tys, fty) {
            sc.size_align(layout)
        } else if let Some(sub) = tbaa_record_layout(tys, layout, fty, visiting) {
            (sub.size, sub.align)
        } else {
            visiting.pop();
            return None;
        };
        cur = align_up_u64(cur, fal);
        field_tys.push(fty);
        field_offsets.push(cur);
        cur += fsz;
        if fal > max_align {
            max_align = fal;
        }
    }
    visiting.pop();
    let size = align_up_u64(cur, max_align);
    Some(TbaaRecordLayout {
        size,
        align: max_align,
        field_tys,
        field_offsets,
    })
}

/// Formats a deterministic, region-erased structural type key for TBAA struct nodes.
///
/// Erasing `Region` ensures that `Boxed<@a>`, `Boxed<@b>`, and `Boxed<@static>`
/// (same nominal `AdtId`, same non-region type arguments, same `ScopeAddr` layout)
/// map to the exact same TBAA struct node — keeping LLVM `-O2` TBAA 100% sound
/// across both aliased scope instantiations (`f<@s, @s>`) and inlining into
/// concrete-scope callers, while keeping distinct ADTs and distinct `ScopeAddr`
/// layouts (`Native` vs `U32` vs `U16`) separate.
fn format_tbaa_erased_ty(tys: &TyTable, id: TyId, visiting: &mut Vec<TyId>, out: &mut String) {
    if visiting.contains(&id) {
        let _ = write!(out, "rec{}", id.0);
        return;
    }
    let Some(kind) = tys.get(id) else {
        out.push_str("unk");
        return;
    };
    visiting.push(id);
    match kind {
        TyKind::Unit => out.push_str("unit"),
        TyKind::Bool => out.push_str("bool"),
        TyKind::Never => out.push_str("never"),
        TyKind::Int(i) => {
            let s = match i {
                IntTy::I8 => "i8",
                IntTy::I16 => "i16",
                IntTy::I32 => "i32",
                IntTy::I64 => "i64",
                IntTy::Isize => "isize",
                IntTy::U8 => "u8",
                IntTy::U16 => "u16",
                IntTy::U32 => "u32",
                IntTy::U64 => "u64",
                IntTy::Usize => "usize",
            };
            out.push_str(s);
        }
        TyKind::Float(f) => out.push_str(match f {
            FloatTy::F32 => "f32",
            FloatTy::F64 => "f64",
        }),
        TyKind::Ref {
            mutability,
            pointee,
            ..
        } => {
            out.push_str(match mutability {
                zil_ir::body::Mutability::Shared => "ref_s_",
                zil_ir::body::Mutability::Exclusive => "ref_m_",
            });
            format_tbaa_erased_ty(tys, *pointee, visiting, out);
        }
        TyKind::ScopePtr { addr, pointee, .. } => {
            out.push_str(match addr {
                ScopeAddr::Native => "sp_nat_",
                ScopeAddr::U32 => "sp_u32_",
                ScopeAddr::U16 => "sp_u16_",
            });
            format_tbaa_erased_ty(tys, *pointee, visiting, out);
        }
        TyKind::RawPtr { write, pointee } => {
            out.push_str(if *write { "raw_w_" } else { "raw_r_" });
            format_tbaa_erased_ty(tys, *pointee, visiting, out);
        }
        TyKind::Tuple(elems) => {
            out.push_str("tup(");
            for (i, &e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                format_tbaa_erased_ty(tys, e, visiting, out);
            }
            out.push(')');
        }
        TyKind::Array { element, length } => {
            out.push_str("arr[");
            format_tbaa_erased_ty(tys, *element, visiting, out);
            let _ = write!(out, ";{length}]");
        }
        TyKind::Slice(element) => {
            out.push_str("slice[");
            format_tbaa_erased_ty(tys, *element, visiting, out);
            out.push(']');
        }
        TyKind::Adt { adt, args } => {
            let _ = write!(out, "adt{}", adt.0);
            if let Some(ga) = tys.get_args(*args)
                && !ga.tys.is_empty()
            {
                out.push('<');
                for (i, &t) in ga.tys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    format_tbaa_erased_ty(tys, t, visiting, out);
                }
                out.push('>');
            }
        }
        TyKind::ErrorUnion { ok, err } => {
            out.push_str("eu(");
            format_tbaa_erased_ty(tys, *ok, visiting, out);
            out.push(',');
            format_tbaa_erased_ty(tys, *err, visiting, out);
            out.push(')');
        }
        TyKind::FnPtr { params, result } => {
            out.push_str("fn(");
            for (i, &p) in params.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                format_tbaa_erased_ty(tys, p, visiting, out);
            }
            out.push_str(")->");
            format_tbaa_erased_ty(tys, *result, visiting, out);
        }
        TyKind::Closure { def, .. } => {
            let _ = write!(out, "cl{}", def.0);
        }
        TyKind::Dyn { def, .. } => {
            let _ = write!(out, "dyn{}", def.0);
        }
        TyKind::BoxDyn { def, context, .. } => {
            let _ = write!(out, "bdyn{}", def.0);
            if let Some(c) = context {
                out.push('(');
                format_tbaa_erased_ty(tys, *c, visiting, out);
                out.push(')');
            }
        }
        TyKind::Param(i) => {
            let _ = write!(out, "p{i}");
        }
        TyKind::Opaque(op) => match op {
            OpaqueTy::ForeignHandle => out.push_str("op_fh"),
            OpaqueTy::CVoid => out.push_str("op_cvoid"),
            OpaqueTy::CWideString => out.push_str("op_cwstr"),
            OpaqueTy::SyncCell(k) => {
                let _ = write!(out, "op_sc_{k:?}");
            }
            OpaqueTy::ScopeArena { addr } => out.push_str(match addr {
                ScopeAddr::Native => "op_sa_nat",
                ScopeAddr::U32 => "op_sa_u32",
                ScopeAddr::U16 => "op_sa_u16",
            }),
            OpaqueTy::Mutex { payload } => {
                out.push_str("op_mtx(");
                format_tbaa_erased_ty(tys, *payload, visiting, out);
                out.push(')');
            }
            OpaqueTy::MutexGuard { payload, .. } => {
                out.push_str("op_mxg(");
                format_tbaa_erased_ty(tys, *payload, visiting, out);
                out.push(')');
            }
            OpaqueTy::ForeignCallback { params, result } => {
                out.push_str("op_fcb(");
                for (i, &p) in params.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    format_tbaa_erased_ty(tys, p, visiting, out);
                }
                out.push_str(")->");
                format_tbaa_erased_ty(tys, *result, visiting, out);
            }
            OpaqueTy::Pool { element } => {
                out.push_str("op_pool(");
                format_tbaa_erased_ty(tys, *element, visiting, out);
                out.push(')');
            }
            OpaqueTy::Vec { element } => {
                out.push_str("op_vec(");
                format_tbaa_erased_ty(tys, *element, visiting, out);
                out.push(')');
            }
            OpaqueTy::VecIntoIter { element } => {
                out.push_str("op_veci(");
                format_tbaa_erased_ty(tys, *element, visiting, out);
                out.push(')');
            }
            OpaqueTy::Cell { inner } => {
                out.push_str("op_cell(");
                format_tbaa_erased_ty(tys, *inner, visiting, out);
                out.push(')');
            }
            OpaqueTy::PoolKey { .. } => out.push_str("op_pkey"),
            OpaqueTy::AsyncTaskScope { .. } => out.push_str("op_ats"),
            OpaqueTy::AsyncTask { result, .. } => {
                out.push_str("op_at(");
                format_tbaa_erased_ty(tys, *result, visiting, out);
                out.push(')');
            }
            OpaqueTy::AsyncTaskGroup => out.push_str("op_atg"),
            OpaqueTy::AsyncTaskReservation { result, .. } => {
                out.push_str("op_atr(");
                format_tbaa_erased_ty(tys, *result, visiting, out);
                out.push(')');
            }
            OpaqueTy::SerialExec => out.push_str("op_ser"),
        },
    }
    visiting.pop();
}

#[derive(Default)]
pub(super) struct TbaaTable {
    pub(super) nodes: Vec<String>,
    pub(super) char_node: Option<u32>,
    pub(super) nonneg_len_range: Option<u32>,
    pub(super) scalar_nodes: std::collections::HashMap<TbaaScalarKind, u32>,
    pub(super) struct_nodes: std::collections::HashMap<String, u32>,
    pub(super) access_tags: std::collections::HashMap<(u32, u32, u64), u32>,
}

impl TbaaTable {
    pub(super) fn push_node(&mut self, body: String) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(body);
        id
    }

    pub(super) fn nonneg_len_range_id(&mut self) -> u32 {
        if let Some(id) = self.nonneg_len_range {
            return id;
        }
        // Any valid Vec/Slice length or capacity satisfies `0 <= x <= i64::MAX`
        // (`_zil_design.md §4.4`), which in LLVM half-open `!range` notation is
        // `[0, i64::MIN)` modulo 2^64 (`[0, 2^63)`).
        let id = self.push_node("!{i64 0, i64 -9223372036854775808}".to_string());
        self.nonneg_len_range = Some(id);
        id
    }

    pub(super) fn ensure_char_node(&mut self) -> u32 {
        if let Some(id) = self.char_node {
            return id;
        }
        let root = self.push_node("!{!\"ZIL TBAA\"}".to_string());
        let char_id = self.push_node(format!("!{{!\"omnipotent char\", !{root}, i64 0}}"));
        self.char_node = Some(char_id);
        char_id
    }

    pub(super) fn scalar_node(&mut self, sc: TbaaScalarKind) -> u32 {
        if let Some(&id) = self.scalar_nodes.get(&sc) {
            return id;
        }
        let char_id = self.ensure_char_node();
        let id = self.push_node(format!("!{{!\"{}\", !{char_id}, i64 0}}", sc.label()));
        self.scalar_nodes.insert(sc, id);
        id
    }

    pub(super) fn struct_node(
        &mut self,
        tys: &TyTable,
        target_layout: zil_base::TargetLayout,
        id: TyId,
    ) -> Option<u32> {
        let mut label = String::from("zil.struct.");
        let mut label_vis = Vec::new();
        format_tbaa_erased_ty(tys, id, &mut label_vis, &mut label);
        if let Some(&nid) = self.struct_nodes.get(&label) {
            return Some(nid);
        }
        let mut visiting = Vec::new();
        let layout = tbaa_record_layout(tys, target_layout, id, &mut visiting)?;
        let mut entries = Vec::with_capacity(layout.field_tys.len());
        for (&fty, &off) in layout.field_tys.iter().zip(layout.field_offsets.iter()) {
            let fnid = if let Some(sc) = tbaa_scalar_kind(tys, fty) {
                self.scalar_node(sc)
            } else {
                self.struct_node(tys, target_layout, fty)?
            };
            entries.push((fnid, off));
        }
        let mut body = format!("!{{!\"{label}\"");
        for (fnid, off) in entries {
            let _ = write!(body, ", !{fnid}, i64 {off}");
        }
        body.push('}');
        let nid = self.push_node(body);
        self.struct_nodes.insert(label, nid);
        Some(nid)
    }

    pub(super) fn access_tag(
        &mut self,
        tys: &TyTable,
        target_layout: zil_base::TargetLayout,
        base_struct: TyId,
        scalar: TbaaScalarKind,
        offset: u64,
    ) -> Option<u32> {
        let base_nid = self.struct_node(tys, target_layout, base_struct)?;
        let scalar_nid = self.scalar_node(scalar);
        let key = (base_nid, scalar_nid, offset);
        if let Some(&tid) = self.access_tags.get(&key) {
            return Some(tid);
        }
        let tid = self.push_node(format!("!{{!{base_nid}, !{scalar_nid}, i64 {offset}}}"));
        self.access_tags.insert(key, tid);
        Some(tid)
    }

    pub(super) fn write_ir(&self, out: &mut String) {
        if self.nodes.is_empty() {
            return;
        }
        out.push('\n');
        for (id, body) in self.nodes.iter().enumerate() {
            let _ = writeln!(out, "!{id} = {body}");
        }
    }
}

/// Returns true if `ty` recursively contains any type that disqualifies
/// conservative LLVM `noalias` emission (raw pointers, scope pointers,
/// interior-mutable/opaque handles, dynamic objects, or function pointers).
pub(super) fn ty_disqualifies_noalias(tys: &TyTable, id: TyId, visiting: &mut Vec<TyId>) -> bool {
    if visiting.contains(&id) {
        return false;
    }
    let Some(kind) = tys.get(id) else {
        return true;
    };
    visiting.push(id);
    let res = match kind {
        TyKind::Unit | TyKind::Never | TyKind::Bool | TyKind::Int(_) | TyKind::Float(_) => false,
        TyKind::Ref { pointee, .. } => ty_disqualifies_noalias(tys, *pointee, visiting),
        TyKind::Array { element, .. } | TyKind::Slice(element) => {
            ty_disqualifies_noalias(tys, *element, visiting)
        }
        TyKind::Tuple(items) => items
            .iter()
            .any(|&it| ty_disqualifies_noalias(tys, it, visiting)),
        TyKind::ErrorUnion { ok, err } => {
            ty_disqualifies_noalias(tys, *ok, visiting)
                || ty_disqualifies_noalias(tys, *err, visiting)
        }
        TyKind::Adt { adt, args } => tys.get_adt(*adt).is_none_or(|def| {
            def.kind != AdtKind::Record
                || def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        ty_disqualifies_noalias(tys, fty, visiting)
                    })
                })
        }),
        TyKind::RawPtr { .. }
        | TyKind::ScopePtr { .. }
        | TyKind::Opaque(_)
        | TyKind::Dyn { .. }
        | TyKind::BoxDyn { .. }
        | TyKind::FnPtr { .. }
        | TyKind::Closure { .. }
        | TyKind::Param(_) => true,
    };
    visiting.pop();
    res
}

/// Computes which parameters of `func` may safely carry LLVM `noalias`
/// under conservative scope/raw-pointer aliasing rules:
/// - Never on methods (`::`) or functions with `with self{...}` / `with @p` contracts
///   (receiver field summaries permit sibling field borrows from the same struct).
/// - Never on functions touching raw pointers, scope pointers, interior-mutable/opaque
///   handles, foreign/indirect/dyn calls, or `AddrOf`/`PtrCast`.
/// - Only on non-slice unique borrows (`T~`) with non-void pointee.
pub(super) fn eligible_noalias_params(module: &Module, func: &Function) -> Vec<bool> {
    let n = func.sig.params.len();
    let mut flags = vec![false; n];
    if func.sig.role != FnRole::Normal
        || func.body.closure.is_some()
        || !func.sig.state_contracts.is_empty()
        || func.name.contains("::")
        || func.name.contains("$seq_")
    {
        return flags;
    }
    let tys = &module.tys;
    let mut visiting = Vec::new();
    for &pt in &func.sig.params {
        if ty_disqualifies_noalias(tys, pt, &mut visiting) {
            return flags;
        }
    }
    for local in &func.body.locals {
        if ty_disqualifies_noalias(tys, local.ty, &mut visiting) {
            return flags;
        }
    }
    for block in &func.body.blocks {
        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::Assign { value, .. } => match value {
                    Rvalue::AddrOf { .. }
                    | Rvalue::PtrCast { .. }
                    | Rvalue::PtrAdd { .. }
                    | Rvalue::UnsizeDyn { .. }
                    | Rvalue::FnRef(_)
                    | Rvalue::ForeignFnRef(_)
                    | Rvalue::StaticUtf(_) => return flags,
                    Rvalue::Use(_)
                    | Rvalue::Ref { .. }
                    | Rvalue::Reserve { .. }
                    | Rvalue::SliceRef { .. }
                    | Rvalue::Aggregate { .. }
                    | Rvalue::ErrorUnion { .. }
                    | Rvalue::Unary { .. }
                    | Rvalue::Binary { .. }
                    | Rvalue::Convert { .. }
                    | Rvalue::Discriminant(_)
                    | Rvalue::ErrorArm(_)
                    | Rvalue::Len(_) => {}
                },
                InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::RegisterDefer { .. } => return flags,
                InstructionKind::Drop { .. }
                | InstructionKind::Abandon { .. }
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. }
                | InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. } => {}
            }
        }
        match &block.terminator {
            Terminator::Call { callee, .. } => match callee {
                Callee::Direct(_) | Callee::Intrinsic(_) => {}
                Callee::Indirect(_)
                | Callee::Closure { .. }
                | Callee::DynSlot { .. }
                | Callee::Foreign(_) => return flags,
            },
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Return { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => {}
        }
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        if let Some(TyKind::Ref {
            mutability: zil_ir::body::Mutability::Exclusive,
            pointee,
            ..
        }) = tys.get(pt)
            && !matches!(
                tys.get(*pointee),
                Some(TyKind::Slice(_) | TyKind::Unit | TyKind::Never) | None
            )
        {
            flags[i] = true;
        }
    }
    flags
}
