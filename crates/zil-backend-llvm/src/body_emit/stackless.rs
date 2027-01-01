//! Stackless resumable ABI and stable frame codegen (`zil_async.md §4–§7, §10.1, §10.2`).
//!
//! Functions that cannot suspend keep their direct LLVM ABI (`§10.2`) with zero
//! frame overhead. Functions that transitively reach a stackless suspension
//! intrinsic (`YieldNow`, `TaskScopeWait`, `TaskScopeCancelWait`, `TaskWait`,
//! `TaskCancel`, `SelectRace`) are lowered into a 3-function resumable
//! state-machine protocol operating on a heap-allocated, fixed-address
//! ("stable") frame (`§10.1`):
//!
//! - `@__zil_frame_new_<sym>(params...) -> ptr`
//! - `@__zil_frame_poll_<sym>(ptr %__frame, ptr %__out_ret, ptr %__cancel_ptr) -> i32`
//!   (`0` = Ready, `1` = Pending, `2` = Cancelled)
//! - `@__zil_frame_drop_<sym>(ptr %__frame) -> void`
//!
//! Every Body IR local lives at a fixed GEP offset inside `%__frame`, so pointers
//! and borrows across suspension points retain bit-for-bit identical addresses.

use std::collections::{HashMap, HashSet};
use zil_ir::body::{BlockId, ClosureId, PlaceTypes, type_place};

use super::*;

const MAX_INLINE_FRAME_DEPTH: usize = zil_base::MAX_INLINE_FRAME_DEPTH;

pub(super) struct BackendPlaceCx<'a> {
    pub(super) body: &'a Body,
    pub(super) tys: &'a TyTable,
}

impl PlaceTypes for BackendPlaceCx<'_> {
    fn local_ty(&self, local: Local) -> Option<TyId> {
        self.body.locals.get(local.index()).map(|d| d.ty)
    }

    fn capture_ty(&self, index: u32) -> Option<TyId> {
        let cid = self.body.closure?;
        self.tys.closure(cid)?.captures.get(index as usize).copied()
    }

    fn tys(&self) -> &TyTable {
        self.tys
    }
}

fn is_stackless_suspend_intrinsic(op: IntrinsicOp) -> bool {
    matches!(
        op,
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
            | IntrinsicOp::AsyncIoWait
    )
}

fn intrinsic_uses_wait_node(op: IntrinsicOp) -> bool {
    matches!(
        op,
        IntrinsicOp::TaskScopeWait
            | IntrinsicOp::TaskScopeCancelWait
            | IntrinsicOp::TaskWait
            | IntrinsicOp::TaskCancel
            | IntrinsicOp::AsyncBlocking
            | IntrinsicOp::AsyncSleepUntil
            | IntrinsicOp::AsyncWaitI32
            | IntrinsicOp::AsyncWaitI64
            | IntrinsicOp::AsyncWaitTaskScope
            | IntrinsicOp::AsyncIoWait
    )
}

fn fn_uses_wait_node(func: &Function) -> bool {
    func.body.blocks.iter().any(|b| {
        matches!(
            &b.terminator,
            Terminator::Call {
                callee: Callee::Intrinsic(op),
                ..
            } if intrinsic_uses_wait_node(*op)
        )
    })
}

fn fn_uses_serial_exec(func: &Function) -> bool {
    func.body.blocks.iter().any(|b| {
        b.instructions
            .iter()
            .any(|inst| matches!(inst.kind, InstructionKind::SerialEnter { .. }))
    })
}

#[derive(Clone, Debug)]
pub(super) struct SelectArmLayout {
    pub(super) arm_slot: usize,
    pub(super) res_idx: usize,
    pub(super) cl_idx: usize,
    pub(super) frame_idx: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct SelectStateLayout {
    pub(super) st_ty: String,
    pub(super) size: u64,
    pub(super) align: u64,
    pub(super) llvm_abi_align: u64,
    pub(super) arms: Vec<SelectArmLayout>,
}

pub(super) struct FnInlineFrameLayout {
    pub(super) frame_ty: String,
    pub(super) frame_size: u64,
    pub(super) frame_align: u64,
    pub(super) frame_llvm_align: u64,
    pub(super) local_fields: Vec<usize>,
    pub(super) uses_wait_node: bool,
    pub(super) dyn_call_slot_field: Option<usize>,
    pub(super) serial_slot_field: Option<usize>,
    pub(super) inlineable: bool,
    pub(super) call_child_field: HashMap<usize, (usize, FnId)>,
    pub(super) select_state_field: HashMap<usize, (usize, SelectStateLayout)>,
}

impl FnInlineFrameLayout {
    pub(super) fn needs_deinit(&self) -> bool {
        self.uses_wait_node || self.dyn_call_slot_field.is_some()
    }
}

#[derive(Default)]
pub(super) struct UnitInlineFramePlan {
    pub(super) type_defs: String,
    pub(super) layouts: HashMap<usize, FnInlineFrameLayout>,
}

impl UnitInlineFramePlan {
    pub(super) fn layout(&self, fn_id: FnId) -> Option<&FnInlineFrameLayout> {
        self.layouts.get(&fn_id.index())
    }
}

fn resolve_select_race_arms(
    module: &Module,
    body: &Body,
    args: &[Operand],
    dest: &Place,
    closure_to_fn: &HashMap<ClosureId, usize>,
) -> Option<Vec<(TyId, TyId, FnId)>> {
    if args.is_empty() {
        return None;
    }
    let cx = BackendPlaceCx {
        body,
        tys: &module.tys,
    };
    let dest_ty = type_place(dest, &cx).ok()?.ty();
    let TyKind::Adt {
        adt: out_adt,
        args: out_args,
    } = module.tys.get(dest_ty).cloned()?
    else {
        return None;
    };
    let mut arms = Vec::with_capacity(args.len());
    for (i, arg) in args.iter().enumerate() {
        let cl_ty = match arg {
            Operand::Copy(p) | Operand::Move(p) => type_place(p, &cx).ok()?.ty(),
            Operand::Const(_) | Operand::Pooled(_) => return None,
        };
        let TyKind::Closure { def, .. } = module.tys.get(cl_ty).cloned()? else {
            return None;
        };
        let c_fn_id = FnId::from_index(*closure_to_fn.get(&def)?);
        let res_ty = module.tys.field_ty(
            out_adt,
            zil_ir::body::VariantIdx::from_index(i),
            zil_ir::body::FieldIdx(0),
            out_args,
        )?;
        arms.push((cl_ty, res_ty, c_fn_id));
    }
    Some(arms)
}

fn resolve_try_join_arms(
    module: &Module,
    body: &Body,
    args: &[Operand],
    closure_to_fn: &HashMap<ClosureId, usize>,
) -> Option<Vec<(TyId, TyId, FnId)>> {
    if args.len() != 2 {
        return None;
    }
    let cx = BackendPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut arms = Vec::with_capacity(2);
    for arg in args {
        let cl_ty = match arg {
            Operand::Copy(p) | Operand::Move(p) => type_place(p, &cx).ok()?.ty(),
            Operand::Const(_) | Operand::Pooled(_) => return None,
        };
        let TyKind::Closure { def, args: cargs } = module.tys.get(cl_ty).cloned()? else {
            return None;
        };
        let c_fn_id = FnId::from_index(*closure_to_fn.get(&def)?);
        let cdef = module.tys.closure(def)?;
        let res_ty = module
            .tys
            .subst_lookup(cdef.result, cargs)
            .unwrap_or(cdef.result);
        arms.push((cl_ty, res_ty, c_fn_id));
    }
    Some(arms)
}

pub(super) type SelectArmSpec = (TyId, TyId, Option<(String, u64, u64, u64)>);

pub(super) fn build_select_state_layout(
    module: &Module,
    arms: &[SelectArmSpec],
) -> Result<SelectStateLayout, BodyEmitError> {
    let tlayout = module.target.target.layout();
    let ptr_sz = u64::from(tlayout.pointer_bytes());
    let ptr_al = u64::from(tlayout.pointer_abi_align);
    let mut st_fields = vec!["i32".to_string(), "i32".to_string()];
    let mut st_off = 8u64;
    let mut st_al = 4u64;
    let mut st_llvm_al = 4u64;
    let mut arm_layouts = Vec::with_capacity(arms.len());

    for (cl_ty, res_ty, inline_child) in arms {
        let mut arm_parts = vec!["i32".to_string(), "i32".to_string(), "ptr".to_string()];
        let mut aoff = align_up_u64(8, ptr_al) + ptr_sz;
        let mut a_al = ptr_al.max(4);
        let mut a_llvm_al = ptr_al.max(4);

        let (res_sz, res_al) = type_storage_size_align(module, *res_ty)?;
        let res_llvm_al = target_llvm_abi_align(&module.tys, tlayout, *res_ty, &mut Vec::new());
        let res_stor = llvm_storage_ty(module, *res_ty)?;
        let res_llvm_off = align_up_u64(aoff, res_llvm_al);
        let res_sem_off = align_up_u64(aoff, res_al);
        if res_sem_off > res_llvm_off {
            arm_parts.push(format!("[{} x i8]", res_sem_off - aoff));
        }
        let res_idx = arm_parts.len();
        arm_parts.push(res_stor);
        aoff = res_sem_off
            .checked_add(res_sz)
            .ok_or_else(|| BodyEmitError::new("select arm layout overflow"))?;
        a_al = a_al.max(res_al);
        a_llvm_al = a_llvm_al.max(res_llvm_al);

        let (cl_sz, cl_al) = type_storage_size_align(module, *cl_ty)?;
        let cl_llvm_al = target_llvm_abi_align(&module.tys, tlayout, *cl_ty, &mut Vec::new());
        let cl_stor = llvm_storage_ty(module, *cl_ty)?;
        let cl_llvm_off = align_up_u64(aoff, cl_llvm_al);
        let cl_sem_off = align_up_u64(aoff, cl_al);
        if cl_sem_off > cl_llvm_off {
            arm_parts.push(format!("[{} x i8]", cl_sem_off - aoff));
        }
        let cl_idx = arm_parts.len();
        arm_parts.push(cl_stor);
        aoff = cl_sem_off
            .checked_add(cl_sz)
            .ok_or_else(|| BodyEmitError::new("select arm layout overflow"))?;
        a_al = a_al.max(cl_al);
        a_llvm_al = a_llvm_al.max(cl_llvm_al);

        let frame_idx = if let Some((child_ty, child_sz, child_al, child_llvm_al)) = inline_child {
            let f_llvm_off = align_up_u64(aoff, *child_llvm_al);
            let f_sem_off = align_up_u64(aoff, *child_al);
            if f_sem_off > f_llvm_off {
                arm_parts.push(format!("[{} x i8]", f_sem_off - aoff));
            }
            let fidx = arm_parts.len();
            arm_parts.push(child_ty.clone());
            aoff = f_sem_off
                .checked_add(*child_sz)
                .ok_or_else(|| BodyEmitError::new("select arm child frame overflow"))?;
            a_al = a_al.max(*child_al);
            a_llvm_al = a_llvm_al.max(*child_llvm_al);
            Some(fidx)
        } else {
            None
        };

        let arm_final_sz = align_up_u64(aoff, a_al);
        let arm_nat_sz = align_up_u64(aoff, a_llvm_al);
        if arm_final_sz > arm_nat_sz {
            arm_parts.push(format!("[{} x i8]", arm_final_sz - aoff));
        }
        let arm_ty = format!("{{ {} }}", arm_parts.join(", "));

        let s_llvm_off = align_up_u64(st_off, a_llvm_al);
        let s_sem_off = align_up_u64(st_off, a_al);
        if s_sem_off > s_llvm_off {
            st_fields.push(format!("[{} x i8]", s_sem_off - st_off));
        }
        let arm_slot = st_fields.len();
        st_fields.push(arm_ty);
        st_off = s_sem_off
            .checked_add(arm_final_sz)
            .ok_or_else(|| BodyEmitError::new("select state layout overflow"))?;
        st_al = st_al.max(a_al);
        st_llvm_al = st_llvm_al.max(a_llvm_al);
        arm_layouts.push(SelectArmLayout {
            arm_slot,
            res_idx,
            cl_idx,
            frame_idx,
        });
    }

    let st_final_sz = align_up_u64(st_off, st_al);
    let st_nat_sz = align_up_u64(st_off, st_llvm_al);
    if st_final_sz > st_nat_sz {
        st_fields.push(format!("[{} x i8]", st_final_sz - st_off));
    }
    Ok(SelectStateLayout {
        st_ty: format!("{{ {} }}", st_fields.join(", ")),
        size: st_final_sz,
        align: st_al,
        llvm_abi_align: st_llvm_al,
        arms: arm_layouts,
    })
}

fn build_select_race_state_ty(
    module: &Module,
    arms: &[(TyId, TyId, FnId)],
    stackless_suspends: &[bool],
    inlineable: &HashMap<usize, bool>,
    plan_layouts: &HashMap<usize, FnInlineFrameLayout>,
) -> Result<SelectStateLayout, BodyEmitError> {
    let mut specs = Vec::with_capacity(arms.len());
    for &(cl_ty, res_ty, c_fn_id) in arms {
        let is_susp = stackless_suspends
            .get(c_fn_id.index())
            .copied()
            .unwrap_or(false);
        let is_inl = is_susp && inlineable.get(&c_fn_id.index()).copied().unwrap_or(false);
        let child = if is_inl {
            let l = plan_layouts.get(&c_fn_id.index()).ok_or_else(|| {
                BodyEmitError::new("inline select/try_join arm layout missing in topological order")
            })?;
            Some((
                l.frame_ty.clone(),
                l.frame_size,
                l.frame_align,
                l.frame_llvm_align,
            ))
        } else {
            None
        };
        specs.push((cl_ty, res_ty, child));
    }
    build_select_state_layout(module, &specs)
}

/// Computes intra-CGU inline child frame layouts and topological `%__zil_frame_<sym>`
/// named type definitions (callees before callers, cycles safely falling back to heap).
pub(super) fn build_unit_inline_frame_plan(
    module: &Module,
    unit_fns: &[usize],
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, usize>,
    syms: &[String],
) -> Result<UnitInlineFramePlan, BodyEmitError> {
    let susp_unit_fns: Vec<usize> = unit_fns
        .iter()
        .copied()
        .filter(|&idx| stackless_suspends.get(idx).copied().unwrap_or(false))
        .collect();
    if susp_unit_fns.is_empty() {
        return Ok(UnitInlineFramePlan::default());
    }
    let in_unit: HashSet<usize> = susp_unit_fns.iter().copied().collect();

    // 1. Collect intra-CGU suspending call edges.
    let mut edges: HashMap<usize, Vec<usize>> = HashMap::with_capacity(susp_unit_fns.len());
    for &u in &susp_unit_fns {
        let func = &module.functions[u];
        let mut adj = Vec::new();
        for block in &func.body.blocks {
            if let Terminator::Call {
                callee, args, dest, ..
            } = &block.terminator
            {
                match callee {
                    Callee::Direct(fid) => {
                        if in_unit.contains(&fid.index()) {
                            adj.push(fid.index());
                        }
                    }
                    Callee::Closure { closure, .. } => {
                        if let Some(cfn) =
                            resolve_closure_fn_id(module, &func.body, closure, closure_to_fn)
                            && in_unit.contains(&cfn.index())
                        {
                            adj.push(cfn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::SelectRace) => {
                        if let Some(arms) =
                            resolve_select_race_arms(module, &func.body, args, dest, closure_to_fn)
                        {
                            for (_, _, c_fn_id) in arms {
                                if in_unit.contains(&c_fn_id.index()) {
                                    adj.push(c_fn_id.index());
                                }
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::TryJoin) => {
                        if let Some(arms) =
                            resolve_try_join_arms(module, &func.body, args, closure_to_fn)
                        {
                            for (_, _, c_fn_id) in arms {
                                if in_unit.contains(&c_fn_id.index()) {
                                    adj.push(c_fn_id.index());
                                }
                            }
                        }
                    }
                    Callee::Indirect(_)
                    | Callee::DynSlot { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {}
                }
            }
        }
        adj.sort_unstable();
        adj.dedup();
        edges.insert(u, adj);
    }

    // 2. Tarjan SCC (outputs SCCs in reverse topological order: callees before callers).
    struct Tarjan<'a> {
        edges: &'a HashMap<usize, Vec<usize>>,
        next_idx: usize,
        index: HashMap<usize, usize>,
        lowlink: HashMap<usize, usize>,
        on_stack: HashSet<usize>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }
    impl<'a> Tarjan<'a> {
        fn strongconnect(&mut self, v: usize) {
            let idx = self.next_idx;
            self.next_idx += 1;
            self.index.insert(v, idx);
            self.lowlink.insert(v, idx);
            self.stack.push(v);
            self.on_stack.insert(v);
            if let Some(adj) = self.edges.get(&v) {
                for &w in adj {
                    if !self.index.contains_key(&w) {
                        self.strongconnect(w);
                        let lw = self.lowlink[&w];
                        if let Some(lv) = self.lowlink.get_mut(&v)
                            && lw < *lv
                        {
                            *lv = lw;
                        }
                    } else if self.on_stack.contains(&w) {
                        let iw = self.index[&w];
                        if let Some(lv) = self.lowlink.get_mut(&v)
                            && iw < *lv
                        {
                            *lv = iw;
                        }
                    }
                }
            }
            if self.lowlink[&v] == self.index[&v] {
                let mut scc = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack.remove(&w);
                    scc.push(w);
                    if w == v {
                        break;
                    }
                }
                self.sccs.push(scc);
            }
        }
    }
    let mut tarjan = Tarjan {
        edges: &edges,
        next_idx: 0,
        index: HashMap::with_capacity(susp_unit_fns.len()),
        lowlink: HashMap::with_capacity(susp_unit_fns.len()),
        on_stack: HashSet::with_capacity(susp_unit_fns.len()),
        stack: Vec::with_capacity(susp_unit_fns.len()),
        sccs: Vec::new(),
    };
    for &u in &susp_unit_fns {
        if !tarjan.index.contains_key(&u) {
            tarjan.strongconnect(u);
        }
    }

    // 3. Determine inlineability and nesting depth in reverse topological order.
    let mut inlineable: HashMap<usize, bool> = HashMap::with_capacity(susp_unit_fns.len());
    let mut depth: HashMap<usize, usize> = HashMap::with_capacity(susp_unit_fns.len());
    let mut ordered_fns: Vec<usize> = Vec::with_capacity(susp_unit_fns.len());
    for scc in &tarjan.sccs {
        let is_cyclic = scc.len() > 1
            || (scc.len() == 1 && edges.get(&scc[0]).is_some_and(|e| e.contains(&scc[0])));
        if is_cyclic {
            for &u in scc {
                inlineable.insert(u, false);
                depth.insert(u, 0);
                ordered_fns.push(u);
            }
        } else {
            let u = scc[0];
            let d = edges
                .get(&u)
                .map(|adj| {
                    adj.iter()
                        .filter(|v| inlineable.get(v).copied().unwrap_or(false))
                        .map(|v| depth.get(v).copied().unwrap_or(0) + 1)
                        .max()
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            inlineable.insert(u, d <= MAX_INLINE_FRAME_DEPTH);
            depth.insert(u, d);
            ordered_fns.push(u);
        }
    }

    // 4. Build %__zil_frame_<sym> definitions in topological order (every embedded
    //    child frame %__zil_frame_<v> is guaranteed to be defined before %__zil_frame_<u>).
    let tlayout = module.target.target.layout();
    let ptr_sz = u64::from(tlayout.pointer_bytes());
    let ptr_al = u64::from(tlayout.pointer_abi_align);
    let wait_node_al = ptr_al.max(8);
    let wait_node_sz = {
        let mut o = 16u64; // 4 x i32
        o = align_up_u64(o, ptr_al) + 5 * ptr_sz; // 5 x ptr
        o = align_up_u64(o, 8) + 8; // i64
        align_up_u64(o, wait_node_al)
    };
    let mut plan = UnitInlineFramePlan {
        type_defs: String::with_capacity(ordered_fns.len() * 128),
        layouts: HashMap::with_capacity(ordered_fns.len()),
    };
    for u in ordered_fns {
        let func = &module.functions[u];
        let sym = &syms[u];
        let uses_wait_node = fn_uses_wait_node(func);
        let mut frame_fields = Vec::with_capacity(4 + func.body.locals.len() + 4);
        frame_fields.push("i32".to_string());
        frame_fields.push("ptr".to_string());
        frame_fields.push("ptr".to_string());
        let mut off = align_up_u64(4, ptr_al) + 2 * ptr_sz;
        let mut frame_align = ptr_al.max(4);
        let mut frame_llvm_align = ptr_al.max(4);
        if uses_wait_node {
            frame_fields.push("%__zil_wait_node".to_string());
            off = align_up_u64(off, wait_node_al) + wait_node_sz;
            frame_align = frame_align.max(wait_node_al);
            frame_llvm_align = frame_llvm_align.max(wait_node_al);
        } else {
            frame_fields.push("i8".to_string());
            off += 1;
        }
        let mut local_fields = Vec::with_capacity(func.body.locals.len());
        for local in &func.body.locals {
            let (f_sz, f_al) = type_storage_size_align(module, local.ty)?;
            let f_llvm_al = target_llvm_abi_align(&module.tys, tlayout, local.ty, &mut Vec::new());
            let llvm_off = align_up_u64(off, f_llvm_al);
            let sem_off = align_up_u64(off, f_al);
            if sem_off > llvm_off {
                let pad = sem_off - off;
                frame_fields.push(format!("[{pad} x i8]"));
            }
            local_fields.push(frame_fields.len());
            frame_fields.push(llvm_storage_ty(module, local.ty)?);
            off = sem_off
                .checked_add(f_sz)
                .ok_or_else(|| BodyEmitError::new("async frame layout size overflow"))?;
            frame_align = frame_align.max(f_al);
            frame_llvm_align = frame_llvm_align.max(f_llvm_al);
        }

        let mut call_child_field = HashMap::new();
        let mut callee_to_field: HashMap<usize, usize> = HashMap::new();
        let mut select_state_field = HashMap::new();
        let mut dyn_call_slot_field: Option<usize> = None;

        for (bi, block) in func.body.blocks.iter().enumerate() {
            let Terminator::Call {
                callee, args, dest, ..
            } = &block.terminator
            else {
                continue;
            };
            match callee {
                Callee::Direct(fid) => {
                    if inlineable.get(&fid.index()).copied().unwrap_or(false) {
                        let field_idx = if let Some(&idx) = callee_to_field.get(&fid.index()) {
                            idx
                        } else {
                            let child = plan.layouts.get(&fid.index()).ok_or_else(|| {
                                BodyEmitError::new(
                                    "inline child frame layout missing in topological order",
                                )
                            })?;
                            let llvm_off = align_up_u64(off, child.frame_llvm_align);
                            let sem_off = align_up_u64(off, child.frame_align);
                            if sem_off > llvm_off {
                                let pad = sem_off - off;
                                frame_fields.push(format!("[{pad} x i8]"));
                            }
                            let idx = frame_fields.len();
                            frame_fields.push(child.frame_ty.clone());
                            off = sem_off.checked_add(child.frame_size).ok_or_else(|| {
                                BodyEmitError::new("async inline child frame size overflow")
                            })?;
                            frame_align = frame_align.max(child.frame_align);
                            frame_llvm_align = frame_llvm_align.max(child.frame_llvm_align);
                            callee_to_field.insert(fid.index(), idx);
                            idx
                        };
                        call_child_field.insert(bi, (field_idx, *fid));
                    }
                }
                Callee::Closure { closure, .. } => {
                    if let Some(cfn) =
                        resolve_closure_fn_id(module, &func.body, closure, closure_to_fn)
                        && inlineable.get(&cfn.index()).copied().unwrap_or(false)
                    {
                        let field_idx = if let Some(&idx) = callee_to_field.get(&cfn.index()) {
                            idx
                        } else {
                            let child = plan.layouts.get(&cfn.index()).ok_or_else(|| {
                                BodyEmitError::new(
                                    "inline closure child frame layout missing in topological order",
                                )
                            })?;
                            let llvm_off = align_up_u64(off, child.frame_llvm_align);
                            let sem_off = align_up_u64(off, child.frame_align);
                            if sem_off > llvm_off {
                                let pad = sem_off - off;
                                frame_fields.push(format!("[{pad} x i8]"));
                            }
                            let idx = frame_fields.len();
                            frame_fields.push(child.frame_ty.clone());
                            off = sem_off.checked_add(child.frame_size).ok_or_else(|| {
                                BodyEmitError::new("async inline child frame size overflow")
                            })?;
                            frame_align = frame_align.max(child.frame_align);
                            frame_llvm_align = frame_llvm_align.max(child.frame_llvm_align);
                            callee_to_field.insert(cfn.index(), idx);
                            idx
                        };
                        call_child_field.insert(bi, (field_idx, cfn));
                    }
                }
                Callee::Intrinsic(IntrinsicOp::SelectRace) => {
                    if let Some(arms) =
                        resolve_select_race_arms(module, &func.body, args, dest, closure_to_fn)
                    {
                        let st_lay = build_select_race_state_ty(
                            module,
                            &arms,
                            stackless_suspends,
                            &inlineable,
                            &plan.layouts,
                        )?;
                        let llvm_off = align_up_u64(off, st_lay.llvm_abi_align);
                        let sem_off = align_up_u64(off, st_lay.align);
                        if sem_off > llvm_off {
                            let pad = sem_off - off;
                            frame_fields.push(format!("[{pad} x i8]"));
                        }
                        let field_idx = frame_fields.len();
                        frame_fields.push(st_lay.st_ty.clone());
                        off = sem_off.checked_add(st_lay.size).ok_or_else(|| {
                            BodyEmitError::new("async select state size overflow")
                        })?;
                        frame_align = frame_align.max(st_lay.align);
                        frame_llvm_align = frame_llvm_align.max(st_lay.llvm_abi_align);
                        select_state_field.insert(bi, (field_idx, st_lay));
                    }
                }
                Callee::Intrinsic(IntrinsicOp::TryJoin) => {
                    if let Some(arms) =
                        resolve_try_join_arms(module, &func.body, args, closure_to_fn)
                    {
                        let st_lay = build_select_race_state_ty(
                            module,
                            &arms,
                            stackless_suspends,
                            &inlineable,
                            &plan.layouts,
                        )?;
                        let llvm_off = align_up_u64(off, st_lay.llvm_abi_align);
                        let sem_off = align_up_u64(off, st_lay.align);
                        if sem_off > llvm_off {
                            let pad = sem_off - off;
                            frame_fields.push(format!("[{pad} x i8]"));
                        }
                        let field_idx = frame_fields.len();
                        frame_fields.push(st_lay.st_ty.clone());
                        off = sem_off.checked_add(st_lay.size).ok_or_else(|| {
                            BodyEmitError::new("async try_join state size overflow")
                        })?;
                        frame_align = frame_align.max(st_lay.align);
                        frame_llvm_align = frame_llvm_align.max(st_lay.llvm_abi_align);
                        select_state_field.insert(bi, (field_idx, st_lay));
                    }
                }
                Callee::DynSlot { object, slot } => {
                    if dyn_call_slot_field.is_none()
                        && dyn_slot_suspends(module, &func.body, object, *slot)
                    {
                        let idx = frame_fields.len();
                        frame_fields.push("{ ptr, ptr }".to_string());
                        off = align_up_u64(off, ptr_al)
                            .checked_add(2 * ptr_sz)
                            .ok_or_else(|| {
                                BodyEmitError::new("async frame layout size overflow")
                            })?;
                        frame_align = frame_align.max(ptr_al);
                        frame_llvm_align = frame_llvm_align.max(ptr_al);
                        dyn_call_slot_field = Some(idx);
                    }
                }
                Callee::Indirect(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => {}
            }
        }

        let serial_slot_field = if fn_uses_serial_exec(func) {
            let idx = frame_fields.len();
            frame_fields.push("{ ptr, ptr }".to_string());
            off = align_up_u64(off, ptr_al)
                .checked_add(2 * ptr_sz)
                .ok_or_else(|| BodyEmitError::new("async frame layout size overflow"))?;
            frame_align = frame_align.max(ptr_al);
            frame_llvm_align = frame_llvm_align.max(ptr_al);
            Some(idx)
        } else {
            None
        };

        let frame_size = align_up_u64(off, frame_align);
        let frame_nat_size = align_up_u64(off, frame_llvm_align);
        if frame_size > frame_nat_size {
            let pad = frame_size - off;
            frame_fields.push(format!("[{pad} x i8]"));
        }

        let frame_ty = format!("%__zil_frame_{sym}");
        let _ = writeln!(
            plan.type_defs,
            "{frame_ty} = type {{ {} }}",
            frame_fields.join(", ")
        );
        plan.layouts.insert(
            u,
            FnInlineFrameLayout {
                frame_ty,
                frame_size,
                frame_align,
                frame_llvm_align,
                local_fields,
                uses_wait_node,
                dyn_call_slot_field,
                serial_slot_field,
                inlineable: inlineable.get(&u).copied().unwrap_or(false),
                call_child_field,
                select_state_field,
            },
        );
    }
    Ok(plan)
}

pub(super) fn resolve_closure_fn_id(
    module: &Module,
    body: &Body,
    place: &Place,
    closure_to_fn: &HashMap<ClosureId, usize>,
) -> Option<FnId> {
    let cx = BackendPlaceCx {
        body,
        tys: &module.tys,
    };
    let mut ty = type_place(place, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Closure { def, .. } => {
                return closure_to_fn.get(def).copied().map(FnId::from_index);
            }
            TyKind::Unit
            | TyKind::Bool
            | TyKind::Int(_)
            | TyKind::Float(_)
            | TyKind::Never
            | TyKind::Tuple(_)
            | TyKind::Array { .. }
            | TyKind::Slice(_)
            | TyKind::ScopePtr { .. }
            | TyKind::RawPtr { .. }
            | TyKind::Adt { .. }
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::BoxDyn { .. }
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return None,
        }
    }
    None
}

/// Computes `stackless_suspends[fn_idx]` via transitive fixed-point over
/// stackless suspension intrinsics, `Callee::Direct`, and statically resolved closures.
pub(super) fn compute_stackless_suspends(
    module: &Module,
    closure_to_fn: &HashMap<ClosureId, usize>,
) -> Vec<bool> {
    let n = module.functions.len();
    let mut suspends = vec![false; n];
    let mut changed = true;
    while changed {
        changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if suspends[fi] {
                continue;
            }
            let mut found = false;
            for block in &func.body.blocks {
                if block
                    .instructions
                    .iter()
                    .any(|inst| matches!(inst.kind, InstructionKind::SerialEnter { .. }))
                {
                    found = true;
                    break;
                }
                if let Terminator::Call { callee, .. } = &block.terminator {
                    match callee {
                        Callee::Intrinsic(op) if is_stackless_suspend_intrinsic(*op) => {
                            found = true;
                            break;
                        }
                        Callee::Direct(target) => {
                            if target.index() < n && suspends[target.index()] {
                                found = true;
                                break;
                            }
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) =
                                resolve_closure_fn_id(module, &func.body, closure, closure_to_fn)
                                && suspends[cfn.index()]
                            {
                                found = true;
                                break;
                            }
                        }
                        Callee::DynSlot { object, slot } => {
                            if dyn_slot_suspends(module, &func.body, object, *slot) {
                                found = true;
                                break;
                            }
                        }
                        Callee::Indirect(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => {}
                    }
                }
            }
            if found {
                suspends[fi] = true;
                changed = true;
            }
        }
    }
    suspends
}

/// Emits cross-CGU `declare` prototypes for a stackless resumable function.
pub(super) fn emit_stackless_function_decls(
    module: &Module,
    func: &Function,
    sym: &str,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let mut param_tys = Vec::new();
    if func.body.closure.is_some() {
        param_tys.push("ptr".to_string());
    }
    for &pt in &func.sig.params {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            param_tys.push(lt);
        }
    }
    let _ = writeln!(
        out,
        "declare ptr @__zil_frame_new_{sym}({})",
        param_tys.join(", ")
    );
    let _ = writeln!(out, "declare i32 @__zil_frame_poll_{sym}(ptr, ptr, ptr)");
    let _ = writeln!(out, "declare void @__zil_frame_drop_{sym}(ptr)");
    Ok(())
}

/// Returns whether `term` is a stackless suspension point requiring a resume state ID.
fn block_is_stackless_suspend(
    module: &Module,
    body: &Body,
    term: &Terminator,
    stackless_suspends: &[bool],
    closure_to_fn: &HashMap<ClosureId, usize>,
) -> bool {
    let Terminator::Call { callee, .. } = term else {
        return false;
    };
    match callee {
        Callee::Intrinsic(op) if is_stackless_suspend_intrinsic(*op) => true,
        Callee::Direct(fid) => stackless_suspends
            .get(fid.index())
            .copied()
            .unwrap_or(false),
        Callee::Closure { closure, .. } => {
            resolve_closure_fn_id(module, body, closure, closure_to_fn)
                .and_then(|cfn| stackless_suspends.get(cfn.index()).copied())
                .unwrap_or(false)
        }
        Callee::DynSlot { object, slot } => dyn_slot_suspends(module, body, object, *slot),
        Callee::Indirect(_) | Callee::Foreign(_) | Callee::Intrinsic(_) => false,
    }
}

/// Emits the stackless resumable state machine for `func`:
/// - internal `@__zil_frame_init_<sym>` / `@__zil_frame_deinit_<sym>` for zero-alloc inline frames
/// - `@__zil_frame_new_<sym>`, `@__zil_frame_poll_<sym>`, `@__zil_frame_drop_<sym>` for heap/cross-CGU ABI
pub(super) fn emit_stackless_function(
    module: &Module,
    fn_id: FnId,
    func: &Function,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let sym = &cfg.syms[fn_id.index()];
    let linkage = if cfg.internalize { "internal " } else { "" };

    let layout = cfg
        .inline_frames
        .layout(fn_id)
        .ok_or_else(|| BodyEmitError::new("missing inline frame layout for stackless function"))?;
    let frame_ty = layout.frame_ty.as_str();
    let uses_wait_node = layout.uses_wait_node;

    // Collect parameter list for `@__zil_frame_new_<sym>` and `@__zil_frame_init_<sym>`.
    let mut param_sigs = Vec::new();
    let mut forward_args = Vec::new();
    if func.body.closure.is_some() {
        param_sigs.push("ptr %__env".to_string());
        forward_args.push("ptr %__env".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            param_sigs.push(format!("{lt} %p{i}"));
            forward_args.push(format!("{lt} %p{i}"));
        }
    }
    let mut init_sigs = Vec::with_capacity(1 + param_sigs.len());
    init_sigs.push("ptr %__frame".to_string());
    init_sigs.extend(param_sigs.iter().cloned());

    // 1. `define internal void @__zil_frame_init_<sym>(ptr %__frame, ...)`
    let _ = writeln!(
        out,
        "define internal void @__zil_frame_init_{sym}({}) {{",
        init_sigs.join(", ")
    );
    out.push_str("entry:\n");
    let _ = writeln!(
        out,
        "  %st_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 0"
    );
    out.push_str("  store i32 0, ptr %st_p\n");
    let _ = writeln!(
        out,
        "  %ch_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 1"
    );
    out.push_str("  store ptr null, ptr %ch_p\n");
    if func.body.closure.is_some() {
        let _ = writeln!(
            out,
            "  %env_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 2"
        );
        out.push_str("  store ptr %__env, ptr %env_p\n");
    }
    if uses_wait_node {
        let _ = writeln!(
            out,
            "  %wn_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 3"
        );
        out.push_str(
            "  %wn_in_p = getelementptr inbounds %__zil_wait_node, ptr %wn_p, i32 0, i32 0\n",
        );
        out.push_str("  store i32 0, ptr %wn_in_p\n");
        out.push_str(
            "  %wn_hi_p = getelementptr inbounds %__zil_wait_node, ptr %wn_p, i32 0, i32 1\n",
        );
        out.push_str("  store i32 -1, ptr %wn_hi_p\n");
        out.push_str(
            "  %wn_ta_p = getelementptr inbounds %__zil_wait_node, ptr %wn_p, i32 0, i32 2\n",
        );
        out.push_str("  store i32 0, ptr %wn_ta_p\n");
        out.push_str(
            "  %wn_bk_p = getelementptr inbounds %__zil_wait_node, ptr %wn_p, i32 0, i32 6\n",
        );
        out.push_str("  store ptr null, ptr %wn_bk_p\n");
    }
    if let Some(df) = layout.dyn_call_slot_field {
        let _ = writeln!(
            out,
            "  %dc_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {df}"
        );
        out.push_str("  %dc_pp = getelementptr inbounds { ptr, ptr }, ptr %dc_p, i32 0, i32 0\n");
        out.push_str("  store ptr null, ptr %dc_pp\n");
        out.push_str("  %dc_dp = getelementptr inbounds { ptr, ptr }, ptr %dc_p, i32 0, i32 1\n");
        out.push_str("  store ptr null, ptr %dc_dp\n");
    }
    if let Some(sf) = layout.serial_slot_field {
        let _ = writeln!(
            out,
            "  %se_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {sf}"
        );
        out.push_str("  store { ptr, ptr } zeroinitializer, ptr %se_p\n");
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(module, pt)?;
        if lt != "void" {
            let field_idx = layout.local_fields[i];
            let _ = writeln!(
                out,
                "  %l{i}_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {field_idx}"
            );
            let _ = writeln!(out, "  store {lt} %p{i}, ptr %l{i}_p");
        }
    }
    out.push_str("  ret void\n");
    out.push_str("}\n\n");

    // 2. `define internal void @__zil_frame_deinit_<sym>(ptr %__frame)`
    let _ = writeln!(
        out,
        "define internal void @__zil_frame_deinit_{sym}(ptr %__frame) {{"
    );
    out.push_str("entry:\n");
    if layout.needs_deinit() {
        out.push_str("  %is_null = icmp eq ptr %__frame, null\n");
        out.push_str("  br i1 %is_null, label %done, label %do_deinit\n");
        out.push_str("do_deinit:\n");
        if uses_wait_node {
            let _ = writeln!(
                out,
                "  %wn_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 3"
            );
            out.push_str("  call void @__zil_async_node_disarm(ptr %wn_p)\n");
        }
        if let Some(df) = layout.dyn_call_slot_field {
            let _ = writeln!(
                out,
                "  %dc_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {df}"
            );
            out.push_str(
                "  %dc_dp = getelementptr inbounds { ptr, ptr }, ptr %dc_p, i32 0, i32 1\n",
            );
            out.push_str("  %dc_drop = load ptr, ptr %dc_dp\n");
            let _ = writeln!(
                out,
                "  %ch_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 1"
            );
            out.push_str("  %ch = load ptr, ptr %ch_p\n");
            out.push_str("  %has_drop = icmp ne ptr %dc_drop, null\n");
            out.push_str("  %has_ch = icmp ne ptr %ch, null\n");
            out.push_str("  %need_dc = and i1 %has_drop, %has_ch\n");
            out.push_str("  br i1 %need_dc, label %do_dc_drop, label %done\n");
            out.push_str("do_dc_drop:\n");
            out.push_str("  call void %dc_drop(ptr %ch)\n");
            out.push_str("  store ptr null, ptr %ch_p\n");
            out.push_str("  store ptr null, ptr %dc_dp\n");
            out.push_str("  br label %done\n");
        } else {
            out.push_str("  br label %done\n");
        }
        out.push_str("done:\n");
    }
    out.push_str("  ret void\n");
    out.push_str("}\n\n");

    let over_aligned_frame =
        !cfg.no_heap && layout.frame_align > heap_default_align(module.target.target.layout());

    // 3. `@__zil_frame_new_<sym>` (heap/TLS-cached wrapper over `@__zil_frame_init_<sym>`)
    let _ = writeln!(
        out,
        "define {linkage}ptr @__zil_frame_new_{sym}({}) {{",
        param_sigs.join(", ")
    );
    out.push_str("entry:\n");
    let _ = writeln!(out, "  %sz_ptr = getelementptr {frame_ty}, ptr null, i32 1");
    out.push_str("  %sz = ptrtoint ptr %sz_ptr to i64\n");
    if over_aligned_frame {
        let _ = writeln!(
            out,
            "  %frame = call ptr @__zil_aligned_alloc(i64 %sz, i64 {})",
            layout.frame_align
        );
        out.push_str("  %ok = icmp ne ptr %frame, null\n");
        out.push_str("  br i1 %ok, label %init_ok, label %oom\n");
        out.push_str("oom:\n");
        out.push_str("  call void @abort()\n");
        out.push_str("  unreachable\n");
        out.push_str("init_ok:\n");
    } else {
        out.push_str("  %frame = call ptr @__zil_async_frame_alloc(i64 %sz)\n");
    }
    let mut call_init_args = Vec::with_capacity(1 + forward_args.len());
    call_init_args.push("ptr %frame".to_string());
    call_init_args.extend(forward_args.iter().cloned());
    let _ = writeln!(
        out,
        "  call void @__zil_frame_init_{sym}({})",
        call_init_args.join(", ")
    );
    out.push_str("  ret ptr %frame\n");
    out.push_str("}\n\n");

    // 4. `@__zil_frame_drop_<sym>`
    let _ = writeln!(
        out,
        "define {linkage}void @__zil_frame_drop_{sym}(ptr %__frame) {{"
    );
    out.push_str("entry:\n");
    out.push_str("  %is_null = icmp eq ptr %__frame, null\n");
    out.push_str("  br i1 %is_null, label %done, label %do_free\n");
    out.push_str("do_free:\n");
    if layout.needs_deinit() {
        let _ = writeln!(out, "  call void @__zil_frame_deinit_{sym}(ptr %__frame)");
    }
    if over_aligned_frame {
        out.push_str("  call void @__zil_aligned_free(ptr %__frame)\n");
    } else {
        let _ = writeln!(out, "  %fsz_p = getelementptr {frame_ty}, ptr null, i32 1");
        out.push_str("  %fsz = ptrtoint ptr %fsz_p to i64\n");
        out.push_str("  call void @__zil_async_frame_free(ptr %__frame, i64 %fsz)\n");
    }
    out.push_str("  br label %done\n");
    out.push_str("done:\n");
    out.push_str("  ret void\n");
    out.push_str("}\n\n");

    // 5. `@__zil_frame_poll_<sym>`
    let mut resume_state_of_block: Vec<Option<u32>> = vec![None; func.body.blocks.len()];
    let mut next_state = 1u32;
    for (bi, block) in func.body.blocks.iter().enumerate() {
        if block_is_stackless_suspend(
            module,
            &func.body,
            &block.terminator,
            cfg.stackless_suspends,
            cfg.closure_to_fn,
        ) {
            resume_state_of_block[bi] = Some(next_state);
            next_state += 1;
        }
    }
    let total_resume_states = next_state - 1;

    let _ = writeln!(
        out,
        "define {linkage}i32 @__zil_frame_poll_{sym}(ptr %__frame, ptr %__out_ret, ptr %__cancel_ptr) {{"
    );
    out.push_str("entry:\n");
    let _ = writeln!(
        out,
        "  %__st_ptr = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 0"
    );
    let _ = writeln!(
        out,
        "  %__ch_ptr = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 1"
    );
    if uses_wait_node {
        let _ = writeln!(
            out,
            "  %__wn_ptr = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 3"
        );
    }
    let has_serial_exec = layout.serial_slot_field.is_some();
    if let Some(sf) = layout.serial_slot_field {
        let _ = writeln!(
            out,
            "  %__se_slot = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {sf}"
        );
        out.push_str(
            "  %__se_ptr = getelementptr inbounds { ptr, ptr }, ptr %__se_slot, i32 0, i32 0\n",
        );
        out.push_str(
            "  %__prev_se_ptr = getelementptr inbounds { ptr, ptr }, ptr %__se_slot, i32 0, i32 1\n",
        );
    }
    if func.body.closure.is_some() {
        let _ = writeln!(
            out,
            "  %__env_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 2"
        );
        out.push_str("  %__env = load ptr, ptr %__env_p\n");
    }
    for (i, &field_idx) in layout.local_fields.iter().enumerate() {
        let _ = writeln!(
            out,
            "  %l{i} = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 {field_idx}"
        );
    }

    let mut entry_allocas = String::new();
    let mut body_out = String::new();
    let extra = {
        let mut emitter = FnEmitter {
            module,
            fn_id,
            body: &func.body,
            target: cfg.target,
            is_stackless_frame: true,
            no_heap: cfg.no_heap,
            has_serial_exec,
            stackless_suspends: cfg.stackless_suspends,
            closure_to_fn: cfg.closure_to_fn,
            inline_frames: cfg.inline_frames,
            cur_block_idx: 0,
            cur_resume_state: None,
            syms: cfg.syms,
            static_syms: cfg.static_syms,
            refs,
            out: &mut body_out,
            entry_allocas: Some(&mut entry_allocas),
            extra_defs: String::new(),
            tmp: 0,
        };
        for (bi, block) in func.body.blocks.iter().enumerate() {
            emitter.cur_block_idx = bi;
            emitter.cur_resume_state = resume_state_of_block[bi];
            emit_block(&mut emitter, bi, block)?;
        }
        emitter.extra_defs
    };

    out.push_str(&entry_allocas);
    if has_serial_exec {
        out.push_str("  %__se_cur = load ptr, ptr %__se_ptr\n");
        out.push_str("  %__se_active = icmp ne ptr %__se_cur, null\n");
        out.push_str(
            "  br i1 %__se_active, label %__zil_serial_reacquire, label %__zil_serial_dispatch\n",
        );
        out.push_str("__zil_serial_reacquire:\n");
        out.push_str(
            "  %__se_got = call i1 @__zil_serial_exec_try_acquire_parent(ptr %__se_cur)\n",
        );
        out.push_str("  br i1 %__se_got, label %__zil_serial_dispatch, label %__zil_serial_wait\n");
        out.push_str("__zil_serial_wait:\n");
        out.push_str("  ret i32 1\n");
        out.push_str("__zil_serial_dispatch:\n");
    }
    out.push_str("  %__st = load i32, ptr %__st_ptr\n");
    out.push_str("  switch i32 %__st, label %__zil_bad_state [\n");
    out.push_str("    i32 0, label %bb0\n");
    for state_id in 1..=total_resume_states {
        let _ = writeln!(out, "    i32 {state_id}, label %__zil_resume_{state_id}");
    }
    out.push_str("  ]\n");
    out.push_str(&body_out);
    if has_serial_exec {
        out.push_str("__zil_serial_pending_exit:\n");
        out.push_str("  %__se_pend = load ptr, ptr %__se_ptr\n");
        out.push_str("  %__se_pend_act = icmp ne ptr %__se_pend, null\n");
        out.push_str(
            "  br i1 %__se_pend_act, label %__zil_serial_pend_rel, label %__zil_serial_pend_ret\n",
        );
        out.push_str("__zil_serial_pend_rel:\n");
        out.push_str("  %__se_pend_prev = load ptr, ptr %__prev_se_ptr\n");
        out.push_str(
            "  call void @__zil_serial_exec_suspend_release(ptr %__se_pend, ptr %__se_pend_prev)\n",
        );
        out.push_str("  br label %__zil_serial_pend_ret\n");
        out.push_str("__zil_serial_pend_ret:\n");
        out.push_str("  ret i32 1\n");
    }
    out.push_str("__zil_bad_state:\n");
    out.push_str("  call void @abort()\n");
    out.push_str("  unreachable\n");
    out.push_str("}\n");
    out.push_str(&extra);
    Ok(())
}

impl<'a> FnEmitter<'a> {
    /// Emits a jump to `cancel_bb` (when present) or directly returns `2` (Cancelled).
    pub(super) fn emit_stackless_cancel_jump(&mut self, cancel: Option<BlockId>) {
        if let Some(cbb) = cancel {
            let _ = writeln!(self.out, "  br label %bb{}", cbb.0);
        } else {
            self.out.push_str("  store i32 -1, ptr %__st_ptr\n");
            self.out.push_str("  ret i32 2\n");
        }
    }

    /// Attempts to emit a stackless suspension terminator for `Terminator::Call`.
    /// Returns `Ok(true)` if handled as a stackless suspend point, `Ok(false)` otherwise.
    pub(super) fn try_emit_stackless_call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<bool, BodyEmitError> {
        if !self.is_stackless_frame {
            return Ok(false);
        }
        let Some(state_id) = self.cur_resume_state else {
            return Ok(false);
        };
        match callee {
            Callee::Intrinsic(IntrinsicOp::YieldNow) => {
                if let Some(cbb) = cancel {
                    let c0 = self.fresh();
                    let is_c0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {c0} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
                    );
                    let _ = writeln!(self.out, "  {is_c0} = icmp ne i32 {c0}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_c0}, label %bb{}, label %__zil_yn_susp_{state_id}",
                        cbb.0
                    );
                    let _ = writeln!(self.out, "__zil_yn_susp_{state_id}:");
                }
                self.out.push_str("  call void @__zil_async_yield_cur()\n");
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                self.emit_stackless_ret_pending();
                let _ = writeln!(self.out, "__zil_resume_{state_id}:");
                if let Some(cbb) = cancel {
                    let c1 = self.fresh();
                    let is_c1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {c1} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
                    );
                    let _ = writeln!(self.out, "  {is_c1} = icmp ne i32 {c1}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_c1}, label %bb{}, label %bb{}",
                        cbb.0, target.0
                    );
                } else {
                    let _ = writeln!(self.out, "  br label %bb{}", target.0);
                }
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::TaskScopeWait) => {
                self.emit_stackless_scope_wait(state_id, args, target, cancel, false)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::TaskScopeCancelWait) => {
                self.emit_stackless_scope_wait(state_id, args, target, None, true)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::TaskWait) => {
                self.emit_stackless_task_wait(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::TaskCancel) => {
                self.emit_stackless_task_cancel(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::SelectRace) => {
                self.emit_stackless_select_race(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::TryJoin) => {
                self.emit_stackless_try_join(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncBlocking) => {
                self.emit_stackless_blocking(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncSleepUntil) => {
                self.emit_stackless_sleep_until(state_id, args, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncWaitI32) => {
                self.emit_stackless_wait_int(state_id, args, target, cancel, false)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncWaitI64) => {
                self.emit_stackless_wait_int(state_id, args, target, cancel, true)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncWaitTaskScope) => {
                self.emit_stackless_wait_task_scope(state_id, args, target, cancel)?;
                Ok(true)
            }
            Callee::Intrinsic(IntrinsicOp::AsyncIoWait) => {
                self.emit_stackless_io_wait(state_id, args, dest, target, cancel)?;
                Ok(true)
            }
            Callee::Direct(fid)
                if self
                    .stackless_suspends
                    .get(fid.index())
                    .copied()
                    .unwrap_or(false) =>
            {
                let mut arg_strs = Vec::new();
                for a in args {
                    let (v, lt, _) = self.emit_operand(a)?;
                    if lt != "void" {
                        arg_strs.push(format!("{lt} {v}"));
                    }
                }
                let callee_sym = self.use_fn(*fid).to_owned();
                let inline_child = self.inline_frames.layout(self.fn_id).and_then(|l| {
                    let (field_idx, callee_fid) = *l.call_child_field.get(&self.cur_block_idx)?;
                    let callee_uses_wn = self
                        .inline_frames
                        .layout(callee_fid)
                        .is_some_and(|cl| cl.needs_deinit());
                    Some((l.frame_ty.clone(), field_idx, callee_uses_wn))
                });
                if let Some((ref parent_frame_ty, child_field, _)) = inline_child {
                    let child = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {child} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {child_field}"
                    );
                    let mut init_args = Vec::with_capacity(1 + arg_strs.len());
                    init_args.push(format!("ptr {child}"));
                    init_args.extend(arg_strs);
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_init_{callee_sym}({})",
                        init_args.join(", ")
                    );
                } else {
                    let child = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {child} = call ptr @__zil_frame_new_{callee_sym}({})",
                        arg_strs.join(", ")
                    );
                    let _ = writeln!(self.out, "  store ptr {child}, ptr %__ch_ptr");
                }
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
                self.emit_stackless_child_poll_resume(
                    state_id,
                    &callee_sym,
                    dest,
                    target,
                    cancel,
                    inline_child
                        .as_ref()
                        .map(|(ty, f, wn)| (ty.as_str(), *f, *wn)),
                )?;
                Ok(true)
            }
            Callee::Closure {
                closure,
                mode: ClosureCallMode::Shared | ClosureCallMode::Mut | ClosureCallMode::Once,
            } => {
                let Some(c_fn_id) =
                    resolve_closure_fn_id(self.module, self.body, closure, self.closure_to_fn)
                else {
                    return Ok(false);
                };
                if !self
                    .stackless_suspends
                    .get(c_fn_id.index())
                    .copied()
                    .unwrap_or(false)
                {
                    return Ok(false);
                }
                let (env_ptr, _) = self.emit_place_ptr(closure)?;
                let mut arg_strs = vec![format!("ptr {env_ptr}")];
                for a in args {
                    let (v, lt, _) = self.emit_operand(a)?;
                    if lt != "void" {
                        arg_strs.push(format!("{lt} {v}"));
                    }
                }
                let callee_sym = self.use_fn(c_fn_id).to_owned();
                let inline_child = self.inline_frames.layout(self.fn_id).and_then(|l| {
                    let (field_idx, callee_fid) = *l.call_child_field.get(&self.cur_block_idx)?;
                    let callee_uses_wn = self
                        .inline_frames
                        .layout(callee_fid)
                        .is_some_and(|cl| cl.needs_deinit());
                    Some((l.frame_ty.clone(), field_idx, callee_uses_wn))
                });
                if let Some((ref parent_frame_ty, child_field, _)) = inline_child {
                    let child = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {child} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {child_field}"
                    );
                    let mut init_args = Vec::with_capacity(1 + arg_strs.len());
                    init_args.push(format!("ptr {child}"));
                    init_args.extend(arg_strs);
                    let _ = writeln!(
                        self.out,
                        "  call void @__zil_frame_init_{callee_sym}({})",
                        init_args.join(", ")
                    );
                } else {
                    let child = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {child} = call ptr @__zil_frame_new_{callee_sym}({})",
                        arg_strs.join(", ")
                    );
                    let _ = writeln!(self.out, "  store ptr {child}, ptr %__ch_ptr");
                }
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
                self.emit_stackless_child_poll_resume(
                    state_id,
                    &callee_sym,
                    dest,
                    target,
                    cancel,
                    inline_child
                        .as_ref()
                        .map(|(ty, f, wn)| (ty.as_str(), *f, *wn)),
                )?;
                Ok(true)
            }
            Callee::DynSlot { object, slot }
                if dyn_slot_suspends(self.module, self.body, object, *slot) =>
            {
                let dyn_id = resolve_dyn_id(self.module, self.body, object).ok_or_else(|| {
                    BodyEmitError::new("unable to resolve DynId for resumable DynSlot call")
                })?;
                let dyn_def = self
                    .module
                    .tys
                    .get_dyn(dyn_id)
                    .ok_or_else(|| BodyEmitError::new(format!("missing DynDef {dyn_id:?}")))?;
                let slot_base = vtable_slot_offset(dyn_def, *slot as usize) as u64;
                let (parent_frame_ty, dyn_field) = self
                    .inline_frames
                    .layout(self.fn_id)
                    .and_then(|l| Some((l.frame_ty.clone(), l.dyn_call_slot_field?)))
                    .ok_or_else(|| {
                        BodyEmitError::new("missing dyn_call_slot_field in stackless frame layout")
                    })?;

                let (obj_v, obj_lt, _obj_ty) = self.emit_operand(object)?;
                let fat = if obj_lt == "ptr" {
                    let f = self.fresh();
                    let _ = writeln!(self.out, "  {f} = load {{ ptr, ptr }}, ptr {obj_v}");
                    f
                } else {
                    obj_v
                };
                let data = self.fresh();
                let vt = self.fresh();
                let start_p = self.fresh();
                let start_fn = self.fresh();
                let poll_p = self.fresh();
                let poll_fn = self.fresh();
                let drop_p = self.fresh();
                let drop_fn = self.fresh();
                let _ = writeln!(self.out, "  {data} = extractvalue {{ ptr, ptr }} {fat}, 0");
                let _ = writeln!(self.out, "  {vt} = extractvalue {{ ptr, ptr }} {fat}, 1");
                let _ = writeln!(
                    self.out,
                    "  {start_p} = getelementptr inbounds ptr, ptr {vt}, i64 {slot_base}"
                );
                let _ = writeln!(self.out, "  {start_fn} = load ptr, ptr {start_p}");
                let _ = writeln!(
                    self.out,
                    "  {poll_p} = getelementptr inbounds ptr, ptr {vt}, i64 {}",
                    slot_base + 1
                );
                let _ = writeln!(self.out, "  {poll_fn} = load ptr, ptr {poll_p}");
                let _ = writeln!(
                    self.out,
                    "  {drop_p} = getelementptr inbounds ptr, ptr {vt}, i64 {}",
                    slot_base + 2
                );
                let _ = writeln!(self.out, "  {drop_fn} = load ptr, ptr {drop_p}");

                let cx = BackendPlaceCx {
                    body: self.body,
                    tys: self.tys(),
                };
                let dest_ty = type_place(dest, &cx)
                    .map_err(|_| BodyEmitError::new("failed to type resumable DynSlot dest"))?
                    .ty();
                let dest_llvm = llvm_ty(self.module, dest_ty)?;
                let out_ptr = if dest_llvm == "void" {
                    "null".to_string()
                } else {
                    let (d_ptr, _) = self.emit_place_ptr(dest)?;
                    d_ptr
                };

                let mut arg_strs = Vec::with_capacity(4 + args.len());
                arg_strs.push(format!("ptr {data}"));
                for a in args {
                    let (v, lt, _) = self.emit_operand(a)?;
                    if lt != "void" {
                        arg_strs.push(format!("{lt} {v}"));
                    }
                }
                arg_strs.push(format!("ptr {out_ptr}"));
                arg_strs.push("ptr %__cancel_ptr".to_string());
                arg_strs.push("ptr %__ch_ptr".to_string());

                let st0 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {st0} = call i32 {start_fn}({})",
                    arg_strs.join(", ")
                );
                let _ = writeln!(
                    self.out,
                    "  switch i32 {st0}, label %__zil_dcanc_{state_id} [ i32 0, label %__zil_dready_{state_id} i32 1, label %__zil_dpend_{state_id} ]"
                );

                let _ = writeln!(self.out, "__zil_dpend_{state_id}:");
                let dc_p = self.fresh();
                let dc_pp = self.fresh();
                let dc_dp = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dc_p} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {dyn_field}"
                );
                let _ = writeln!(
                    self.out,
                    "  {dc_pp} = getelementptr inbounds {{ ptr, ptr }}, ptr {dc_p}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store ptr {poll_fn}, ptr {dc_pp}");
                let _ = writeln!(
                    self.out,
                    "  {dc_dp} = getelementptr inbounds {{ ptr, ptr }}, ptr {dc_p}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store ptr {drop_fn}, ptr {dc_dp}");
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                self.emit_stackless_ret_pending();

                let _ = writeln!(self.out, "__zil_dready_{state_id}:");
                let _ = writeln!(self.out, "  br label %bb{}", target.0);

                let _ = writeln!(self.out, "__zil_dcanc_{state_id}:");
                self.emit_stackless_cancel_jump(cancel);

                // Resume entry when woken after suspending in the dynamic callee.
                let _ = writeln!(self.out, "__zil_resume_{state_id}:");
                let rch = self.fresh();
                let rdc_p = self.fresh();
                let rdc_pp = self.fresh();
                let rdc_dp = self.fresh();
                let rpoll = self.fresh();
                let rdrop = self.fresh();
                let _ = writeln!(self.out, "  {rch} = load ptr, ptr %__ch_ptr");
                let _ = writeln!(
                    self.out,
                    "  {rdc_p} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {dyn_field}"
                );
                let _ = writeln!(
                    self.out,
                    "  {rdc_pp} = getelementptr inbounds {{ ptr, ptr }}, ptr {rdc_p}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  {rpoll} = load ptr, ptr {rdc_pp}");
                let _ = writeln!(
                    self.out,
                    "  {rdc_dp} = getelementptr inbounds {{ ptr, ptr }}, ptr {rdc_p}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  {rdrop} = load ptr, ptr {rdc_dp}");
                let rout_ptr = if dest_llvm == "void" {
                    "null".to_string()
                } else {
                    let (d_ptr, _) = self.emit_place_ptr(dest)?;
                    d_ptr
                };
                let rpst = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {rpst} = call i32 {rpoll}(ptr {rch}, ptr {rout_ptr}, ptr %__cancel_ptr)"
                );
                let _ = writeln!(
                    self.out,
                    "  switch i32 {rpst}, label %__zil_rcanc_{state_id} [ i32 0, label %__zil_rready_{state_id} i32 1, label %__zil_rpend_{state_id} ]"
                );

                let _ = writeln!(self.out, "__zil_rpend_{state_id}:");
                self.emit_stackless_ret_pending();

                let _ = writeln!(self.out, "__zil_rready_{state_id}:");
                let _ = writeln!(self.out, "  call void {rdrop}(ptr {rch})");
                self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
                let _ = writeln!(self.out, "  store ptr null, ptr {rdc_dp}");
                let _ = writeln!(self.out, "  br label %bb{}", target.0);

                let _ = writeln!(self.out, "__zil_rcanc_{state_id}:");
                let _ = writeln!(self.out, "  call void {rdrop}(ptr {rch})");
                self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
                let _ = writeln!(self.out, "  store ptr null, ptr {rdc_dp}");
                self.emit_stackless_cancel_jump(cancel);

                Ok(true)
            }
            Callee::Direct(_)
            | Callee::Indirect(_)
            | Callee::DynSlot { .. }
            | Callee::Foreign(_)
            | Callee::Intrinsic(_) => Ok(false),
        }
    }

    fn emit_stackless_child_poll_resume(
        &mut self,
        state_id: u32,
        callee_sym: &str,
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
        inline_child: Option<(&str, usize, bool)>,
    ) -> Result<(), BodyEmitError> {
        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let ch = self.fresh();
        if let Some((parent_frame_ty, child_field, _)) = inline_child {
            let _ = writeln!(
                self.out,
                "  {ch} = getelementptr inbounds {parent_frame_ty}, ptr %__frame, i32 0, i32 {child_field}"
            );
        } else {
            let _ = writeln!(self.out, "  {ch} = load ptr, ptr %__ch_ptr");
        }
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type stackless call dest"))?
            .ty();
        let dest_llvm = llvm_ty(self.module, dest_ty)?;
        let out_ptr = if dest_llvm == "void" {
            "null".to_string()
        } else {
            let (d_ptr, _) = self.emit_place_ptr(dest)?;
            d_ptr
        };
        let pst = self.fresh();
        let _ = writeln!(
            self.out,
            "  {pst} = call i32 @__zil_frame_poll_{callee_sym}(ptr {ch}, ptr {out_ptr}, ptr %__cancel_ptr)"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {pst}, label %__zil_canc_{state_id} [ i32 0, label %__zil_ready_{state_id} i32 1, label %__zil_pend_{state_id} ]"
        );
        let _ = writeln!(self.out, "__zil_pend_{state_id}:");
        self.emit_stackless_ret_pending();
        let _ = writeln!(self.out, "__zil_ready_{state_id}:");
        if let Some((_, _, callee_uses_wn)) = inline_child {
            if callee_uses_wn {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_deinit_{callee_sym}(ptr {ch})"
                );
            }
        } else {
            let _ = writeln!(
                self.out,
                "  call void @__zil_frame_drop_{callee_sym}(ptr {ch})"
            );
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        let _ = writeln!(self.out, "  br label %bb{}", target.0);
        let _ = writeln!(self.out, "__zil_canc_{state_id}:");
        if let Some((_, _, callee_uses_wn)) = inline_child {
            if callee_uses_wn {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_deinit_{callee_sym}(ptr {ch})"
                );
            }
        } else {
            let _ = writeln!(
                self.out,
                "  call void @__zil_frame_drop_{callee_sym}(ptr {ch})"
            );
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }

    fn emit_stackless_scope_wait(
        &mut self,
        state_id: u32,
        args: &[Operand],
        target: BlockId,
        cancel: Option<BlockId>,
        cancel_children_immediately: bool,
    ) -> Result<(), BodyEmitError> {
        let (sref_v, _, _) = self.emit_operand(&args[0])?;
        let sc = self.fresh();
        let _ = writeln!(self.out, "  {sc} = load ptr, ptr {sref_v}");
        if cancel_children_immediately {
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_scope_cancel_all(ptr {sc})"
            );
        } else if cancel.is_some() {
            // `spec/async.md §5.1`: Do not fabricate a cancellation point when there
            // are no unfinished child tasks to wait on; synchronously drain slabs and
            // continue to `target`.
            let has_unfin = self.fresh();
            let _ = writeln!(
                self.out,
                "  {has_unfin} = call i1 @__zil_async_scope_has_unfinished(ptr {sc})"
            );
            let _ = writeln!(
                self.out,
                "  br i1 {has_unfin}, label %__zil_sw_en_{state_id}, label %__zil_sw_em_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_sw_em_{state_id}:");
            let empty_dn = self.fresh();
            let _ = writeln!(
                self.out,
                "  {empty_dn} = call i1 @__zil_async_scope_poll_drain(ptr {sc}, ptr %__wn_ptr)"
            );
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
            let _ = writeln!(self.out, "__zil_sw_en_{state_id}:");
        }
        let _ = writeln!(self.out, "  store ptr {sc}, ptr %__ch_ptr");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let rsc = self.fresh();
        let _ = writeln!(self.out, "  {rsc} = load ptr, ptr %__ch_ptr");
        if !cancel_children_immediately {
            // If parent cancellation arrived while waiting for normal scope exit,
            // propagate cancellation to all remaining children and drain to quiescence.
            let c = self.fresh();
            let is_c = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c} = icmp ne i32 {c}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c}, label %__zil_sw_ca_{state_id}, label %__zil_sw_dr_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_sw_ca_{state_id}:");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_scope_cancel_all(ptr {rsc})"
            );
            let _ = writeln!(self.out, "  br label %__zil_sw_dr_{state_id}");
            let _ = writeln!(self.out, "__zil_sw_dr_{state_id}:");
        }
        let done = self.fresh();
        let _ = writeln!(
            self.out,
            "  {done} = call i1 @__zil_async_scope_poll_drain(ptr {rsc}, ptr %__wn_ptr)"
        );
        let _ = writeln!(
            self.out,
            "  br i1 {done}, label %__zil_sw_ok_{state_id}, label %__zil_sw_pd_{state_id}"
        );
        let _ = writeln!(self.out, "__zil_sw_pd_{state_id}:");
        self.emit_stackless_ret_pending();
        let _ = writeln!(self.out, "__zil_sw_ok_{state_id}:");
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        if let Some(cbb) = cancel {
            let c2 = self.fresh();
            let is_c2 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c2} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c2} = icmp ne i32 {c2}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c2}, label %bb{}, label %bb{}",
                cbb.0, target.0
            );
        } else {
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        }
        Ok(())
    }

    fn emit_stackless_task_wait(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        let (tv, _, _) = self.emit_operand(&args[0])?;
        let _ = writeln!(self.out, "  store ptr {tv}, ptr %__ch_ptr");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let t = self.fresh();
        let _ = writeln!(self.out, "  {t} = load ptr, ptr %__ch_ptr");
        if cancel.is_some() {
            let c = self.fresh();
            let is_c = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c} = icmp ne i32 {c}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c}, label %__zil_tw_cr_{state_id}, label %__zil_tw_st_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_tw_cr_{state_id}:");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_cancel_req(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %__zil_tw_st_{state_id}");
            let _ = writeln!(self.out, "__zil_tw_st_{state_id}:");
        }
        let st = self.fresh();
        let is_run = self.fresh();
        let _ = writeln!(
            self.out,
            "  {st} = call i32 @__zil_async_task_step(ptr {t}, ptr %__wn_ptr)"
        );
        let _ = writeln!(self.out, "  {is_run} = icmp eq i32 {st}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {is_run}, label %__zil_tw_pd_{state_id}, label %__zil_tw_dn_{state_id}"
        );
        let _ = writeln!(self.out, "__zil_tw_pd_{state_id}:");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_tw_dn_{state_id}:");
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        let is_ready = self.fresh();
        let _ = writeln!(self.out, "  {is_ready} = icmp eq i32 {st}, 1");
        if cancel.is_some() {
            let c2 = self.fresh();
            let not_c2 = self.fresh();
            let take_ok = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c2} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {not_c2} = icmp eq i32 {c2}, 0");
            let _ = writeln!(self.out, "  {take_ok} = and i1 {is_ready}, {not_c2}");
            let _ = writeln!(
                self.out,
                "  br i1 {take_ok}, label %__zil_tw_ok_{state_id}, label %__zil_tw_ca_{state_id}"
            );
        } else {
            let _ = writeln!(
                self.out,
                "  br i1 {is_ready}, label %__zil_tw_ok_{state_id}, label %__zil_tw_ca_{state_id}"
            );
        }

        let _ = writeln!(self.out, "__zil_tw_ok_{state_id}:");
        let rc_p = self.fresh();
        let _ = writeln!(
            self.out,
            "  {rc_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 5"
        );
        let _ = writeln!(
            self.out,
            "  store atomic i32 1, ptr {rc_p} release, align 4"
        );
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type TaskWait dest"))?
            .ty();
        let dest_llvm = llvm_ty(self.module, dest_ty)?;
        if dest_llvm != "void" {
            let (d_ptr, _) = self.emit_place_ptr(dest)?;
            let rp_p = self.fresh();
            let rp = self.fresh();
            let rv = self.fresh();
            let _ = writeln!(
                self.out,
                "  {rp_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 11"
            );
            let _ = writeln!(self.out, "  {rp} = load ptr, ptr {rp_p}");
            let _ = writeln!(self.out, "  {rv} = load {dest_llvm}, ptr {rp}");
            let _ = writeln!(self.out, "  store {dest_llvm} {rv}, ptr {d_ptr}");
        }
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_task_finish_wait(ptr {t})"
        );
        let _ = writeln!(self.out, "  br label %bb{}", target.0);

        let _ = writeln!(self.out, "__zil_tw_ca_{state_id}:");
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_task_drop_result(ptr {t})"
        );
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_task_finish_wait(ptr {t})"
        );
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }

    fn emit_stackless_task_cancel(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        let (tv, _, task_ty_opt) = self.emit_operand(&args[0])?;
        let elem_ty = match task_ty_opt.and_then(|t| self.tys().get(t)) {
            Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) => *result,
            _ => return Err(BodyEmitError::new("TaskCancel operand is not AsyncTask")),
        };
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_task_cancel_req(ptr {tv})"
        );
        let _ = writeln!(self.out, "  store ptr {tv}, ptr %__ch_ptr");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let t = self.fresh();
        let st = self.fresh();
        let is_run = self.fresh();
        let _ = writeln!(self.out, "  {t} = load ptr, ptr %__ch_ptr");
        let _ = writeln!(
            self.out,
            "  {st} = call i32 @__zil_async_task_step(ptr {t}, ptr %__wn_ptr)"
        );
        let _ = writeln!(self.out, "  {is_run} = icmp eq i32 {st}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {is_run}, label %__zil_tc_pd_{state_id}, label %__zil_tc_dn_{state_id}"
        );
        let _ = writeln!(self.out, "__zil_tc_pd_{state_id}:");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_tc_dn_{state_id}:");
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        if let Some(cbb) = cancel {
            let c = self.fresh();
            let is_c = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c} = icmp ne i32 {c}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c}, label %__zil_tc_pc_{state_id}, label %__zil_tc_mk_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_tc_pc_{state_id}:");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_drop_result(ptr {t})"
            );
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_finish_wait(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %bb{}", cbb.0);
            let _ = writeln!(self.out, "__zil_tc_mk_{state_id}:");
        }

        let (d_ptr, d_ty) = self.emit_place_ptr(dest)?;
        let is_some = self.fresh();
        let _ = writeln!(self.out, "  {is_some} = icmp eq i32 {st}, 1");
        let _ = writeln!(
            self.out,
            "  br i1 {is_some}, label %__zil_tc_some_{state_id}, label %__zil_tc_none_{state_id}"
        );
        let niche = if let Some(TyKind::Adt { adt, args: d_args }) = self.tys().get(d_ty) {
            niche_zero_option(self.tys(), *adt, *d_args)
        } else {
            None
        };
        if let Some((_, lt, zero)) = niche {
            let _ = writeln!(self.out, "__zil_tc_some_{state_id}:");
            let rc_p = self.fresh();
            let rp_p = self.fresh();
            let rp = self.fresh();
            let v = self.fresh();
            let _ = writeln!(
                self.out,
                "  {rc_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 5"
            );
            let _ = writeln!(
                self.out,
                "  store atomic i32 1, ptr {rc_p} release, align 4"
            );
            let _ = writeln!(
                self.out,
                "  {rp_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 11"
            );
            let _ = writeln!(self.out, "  {rp} = load ptr, ptr {rp_p}");
            let _ = writeln!(self.out, "  {v} = load {lt}, ptr {rp}");
            let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_finish_wait(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %bb{}", target.0);

            let _ = writeln!(self.out, "__zil_tc_none_{state_id}:");
            let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_finish_wait(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        } else {
            let d_llvm = llvm_storage_ty(self.module, d_ty)?;
            let elem_lt = llvm_ty(self.module, elem_ty)?;
            let _ = writeln!(self.out, "__zil_tc_some_{state_id}:");
            let rc_p = self.fresh();
            let tag1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {rc_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 5"
            );
            let _ = writeln!(
                self.out,
                "  store atomic i32 1, ptr {rc_p} release, align 4"
            );
            let _ = writeln!(
                self.out,
                "  {tag1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
            );
            let _ = writeln!(self.out, "  store i32 1, ptr {tag1}");
            if elem_lt != "void" {
                let rp_p = self.fresh();
                let rp = self.fresh();
                let v = self.fresh();
                let pay1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {rp_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 11"
                );
                let _ = writeln!(self.out, "  {rp} = load ptr, ptr {rp_p}");
                let _ = writeln!(self.out, "  {v} = load {elem_lt}, ptr {rp}");
                let (some_slot, some_field) = option_some_llvm_slot(self.module, d_ty)?;
                let _ = writeln!(
                    self.out,
                    "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {some_slot}, i32 {some_field}"
                );
                let _ = writeln!(self.out, "  store {elem_lt} {v}, ptr {pay1}");
            }
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_finish_wait(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %bb{}", target.0);

            let _ = writeln!(self.out, "__zil_tc_none_{state_id}:");
            let tag0 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
            );
            let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_finish_wait(ptr {t})"
            );
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        }
        Ok(())
    }

    fn emit_stackless_select_race(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        let arm_count = args.len();
        if arm_count == 0 {
            return Err(BodyEmitError::new("SelectRace requires at least 1 arm"));
        }
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type SelectRace dest"))?
            .ty();
        let dest_stor = llvm_storage_ty(self.module, dest_ty)?;
        let Some(TyKind::Adt {
            adt: out_adt,
            args: out_args,
        }) = self.tys().get(dest_ty).cloned()
        else {
            return Err(BodyEmitError::new("SelectRace dest must be enum ADT"));
        };

        let inline_sel = self.inline_frames.layout(self.fn_id).and_then(|l| {
            let (sel_field, st_lay) = l.select_state_field.get(&self.cur_block_idx)?;
            if st_lay.arms.len() != arm_count {
                return None;
            }
            Some((l.frame_ty.clone(), *sel_field, st_lay.clone()))
        });

        struct ArmInfo {
            cl_ty: TyId,
            cl_lt: String,
            res_ty: TyId,
            res_lt: String,
            csym: String,
            is_susp: bool,
            is_inline: bool,
            uses_wait_node: bool,
            cl_needs_drop: bool,
            res_needs_drop: bool,
        }

        let mut arms_info = Vec::with_capacity(arm_count);
        let mut evaluated_ops = Vec::with_capacity(arm_count);
        let mut fallback_specs = Vec::with_capacity(arm_count);
        for (i, arg) in args.iter().enumerate() {
            let (cl_v, cl_lt, cl_ty_opt) = self.emit_operand(arg)?;
            let cl_ty = cl_ty_opt
                .ok_or_else(|| BodyEmitError::new("SelectRace arm closure missing type"))?;
            let Some(TyKind::Closure { def, .. }) = self.tys().get(cl_ty).cloned() else {
                return Err(BodyEmitError::new("SelectRace arm is not a closure"));
            };
            let c_fn_id = self
                .closure_to_fn
                .get(&def)
                .copied()
                .map(FnId::from_index)
                .ok_or_else(|| BodyEmitError::new("SelectRace arm closure body missing"))?;
            let csym = self.use_fn(c_fn_id).to_owned();
            let is_susp = self
                .stackless_suspends
                .get(c_fn_id.index())
                .copied()
                .unwrap_or(false);
            let is_inline = is_susp
                && inline_sel
                    .as_ref()
                    .and_then(|(_, _, lay)| lay.arms.get(i).and_then(|a| a.frame_idx))
                    .is_some();
            let uses_wait_node = self
                .inline_frames
                .layout(c_fn_id)
                .is_some_and(|l| l.needs_deinit());
            let res_ty = self
                .tys()
                .field_ty(
                    out_adt,
                    zil_ir::body::VariantIdx::from_index(i),
                    zil_ir::body::FieldIdx(0),
                    out_args,
                )
                .ok_or_else(|| BodyEmitError::new("SelectOutcome variant field missing"))?;
            let res_lt = llvm_ty(self.module, res_ty)?;
            fallback_specs.push((cl_ty, res_ty, None));
            evaluated_ops.push(cl_v);
            arms_info.push(ArmInfo {
                cl_ty,
                cl_lt,
                res_ty,
                res_lt,
                csym,
                is_susp,
                is_inline,
                uses_wait_node,
                cl_needs_drop: self.tys().needs_cleanup(cl_ty, &ParamEnv::default()),
                res_needs_drop: self.tys().needs_cleanup(res_ty, &ParamEnv::default()),
            });
        }
        let st_lay = if let Some((_, _, ref planned_lay)) = inline_sel {
            planned_lay.clone()
        } else {
            build_select_state_layout(self.module, &fallback_specs)?
        };
        let st_ty = st_lay.st_ty.as_str();
        let over_aligned_st =
            !self.no_heap && st_lay.align > heap_default_align(self.module.target.target.layout());

        // Initialize select state struct (either inline inside `%__frame` or heap fallback).
        if let Some((ref parent_frame_ty, sel_field, _)) = inline_sel {
            let st_p = self.fresh();
            let ph_init = self.fresh();
            let w_init = self.fresh();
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
                "  {w_init} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 1"
            );
            let _ = writeln!(self.out, "  store i32 -1, ptr {w_init}");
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
                "  br i1 {oom}, label %__zil_sel_oom_{state_id}, label %__zil_sel_init_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_sel_oom_{state_id}:");
            self.out.push_str("  call void @abort()\n  unreachable\n");
            let _ = writeln!(self.out, "__zil_sel_init_{state_id}:");
            let w_init = self.fresh();
            let _ = writeln!(
                self.out,
                "  {w_init} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 1"
            );
            let _ = writeln!(self.out, "  store i32 -1, ptr {w_init}");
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
        let win_p = self.fresh();
        if let Some((ref parent_frame_ty, sel_field, _)) = inline_sel {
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
            "  {win_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 1"
        );

        // Check parent cancellation when still racing (phase == 0).
        if cancel.is_some() {
            let ph0 = self.fresh();
            let is_race = self.fresh();
            let c = self.fresh();
            let is_c = self.fresh();
            let do_pc = self.fresh();
            let _ = writeln!(self.out, "  {ph0} = load i32, ptr {phase_p}");
            let _ = writeln!(self.out, "  {is_race} = icmp eq i32 {ph0}, 0");
            let _ = writeln!(
                self.out,
                "  {c} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c} = icmp ne i32 {c}, 0");
            let _ = writeln!(self.out, "  {do_pc} = and i1 {is_race}, {is_c}");
            let _ = writeln!(
                self.out,
                "  br i1 {do_pc}, label %__zil_sel_pc_{state_id}, label %__zil_sel_disp_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_sel_pc_{state_id}:");
            let _ = writeln!(self.out, "  store i32 2, ptr {phase_p}");
            for arm_lay in st_lay.arms.iter().take(arm_count) {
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
            let _ = writeln!(self.out, "  br label %__zil_sel_disp_{state_id}");
            let _ = writeln!(self.out, "__zil_sel_disp_{state_id}:");
        }

        let ph_disp = self.fresh();
        let still_racing = self.fresh();
        let _ = writeln!(self.out, "  {ph_disp} = load i32, ptr {phase_p}");
        let _ = writeln!(self.out, "  {still_racing} = icmp eq i32 {ph_disp}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {still_racing}, label %__zil_sel_race_{state_id}_0, label %__zil_sel_drain_{state_id}_0"
        );

        // --- Phase 0: Lazy source-order racing across arms 0..N-1 ---
        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let res_idx = arm_lay.res_idx;
            let cl_idx = arm_lay.cl_idx;
            let next_race_lbl = if i + 1 < arm_count {
                format!("__zil_sel_race_{state_id}_{}", i + 1)
            } else {
                format!("__zil_sel_race_end_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_sel_race_{state_id}_{i}:");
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
                    "  switch i32 {ast}, label %{next_race_lbl} [ i32 0, label %__zil_sel_rstart_{state_id}_{i} i32 1, label %__zil_sel_rpoll_{state_id}_{i} ]"
                );
                let _ = writeln!(self.out, "__zil_sel_rstart_{state_id}_{i}:");
                if arm.is_inline {
                    let frame_idx = arm_lay.frame_idx.ok_or_else(|| {
                        BodyEmitError::new("SelectRace inline arm missing frame_idx")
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
                let _ = writeln!(self.out, "  br label %__zil_sel_rpoll_{state_id}_{i}");

                let _ = writeln!(self.out, "__zil_sel_rpoll_{state_id}_{i}:");
                let f = self.fresh();
                let out_p = if arm.res_lt == "void" {
                    "null"
                } else {
                    ars_p.as_str()
                };
                let pst = self.fresh();
                if arm.is_inline {
                    let frame_idx = arm_lay.frame_idx.ok_or_else(|| {
                        BodyEmitError::new("SelectRace inline arm missing frame_idx")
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
                    "  {pst} = call i32 @__zil_frame_poll_{}(ptr {f}, ptr {out_p}, ptr {acf_p})",
                    arm.csym
                );
                let _ = writeln!(
                    self.out,
                    "  switch i32 {pst}, label %__zil_sel_rcanc_{state_id}_{i} [ i32 0, label %__zil_sel_rwin_{state_id}_{i} i32 1, label %{next_race_lbl} ]"
                );

                let _ = writeln!(self.out, "__zil_sel_rcanc_{state_id}_{i}:");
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
                let _ = writeln!(self.out, "  store i32 3, ptr {ast_p}");
                let _ = writeln!(self.out, "  br label %{next_race_lbl}");

                let _ = writeln!(self.out, "__zil_sel_rwin_{state_id}_{i}:");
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
                let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
                let _ = writeln!(self.out, "  store i32 {i}, ptr {win_p}");
                let _ = writeln!(self.out, "  store i32 1, ptr {phase_p}");
                for (j, j_arm) in st_lay.arms.iter().enumerate().take(arm_count) {
                    if j != i {
                        let jfld = j_arm.arm_slot;
                        let jcf = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {jcf} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {jfld}, i32 1"
                        );
                        let _ =
                            writeln!(self.out, "  store atomic i32 1, ptr {jcf} release, align 4");
                    }
                }
                let _ = writeln!(self.out, "  br label %__zil_sel_drain_{state_id}_0");
            } else {
                // Direct (non-suspending) arm: completes immediately on first start!
                let is_unstarted = self.fresh();
                let _ = writeln!(self.out, "  {is_unstarted} = icmp eq i32 {ast}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_unstarted}, label %__zil_sel_dwin_{state_id}_{i}, label %{next_race_lbl}"
                );
                let _ = writeln!(self.out, "__zil_sel_dwin_{state_id}_{i}:");
                if arm.res_lt == "void" {
                    let _ = writeln!(self.out, "  call void @{}(ptr {aen_p})", arm.csym);
                } else {
                    let rv = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {rv} = call {} @{}(ptr {aen_p})",
                        arm.res_lt, arm.csym
                    );
                    let _ = writeln!(self.out, "  store {} {rv}, ptr {ars_p}", arm.res_lt);
                }
                let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
                let _ = writeln!(self.out, "  store i32 {i}, ptr {win_p}");
                let _ = writeln!(self.out, "  store i32 1, ptr {phase_p}");
                for (j, j_arm) in st_lay.arms.iter().enumerate().take(arm_count) {
                    if j != i {
                        let jfld = j_arm.arm_slot;
                        let jcf = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {jcf} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {jfld}, i32 1"
                        );
                        let _ =
                            writeln!(self.out, "  store atomic i32 1, ptr {jcf} release, align 4");
                    }
                }
                let _ = writeln!(self.out, "  br label %__zil_sel_drain_{state_id}_0");
            }
        }

        // End of racing pass: no arm won yet -> suspend (Pending).
        let _ = writeln!(self.out, "__zil_sel_race_end_{state_id}:");
        self.emit_stackless_ret_pending();

        // --- Phase 1 / Phase 2: Drain all running loser arms to quiescence ---
        let any_slot = self.alloc_entry("i1");
        let _ = writeln!(self.out, "__zil_sel_drain_{state_id}_0:");
        let _ = writeln!(self.out, "  store i1 false, ptr {any_slot}");
        let _ = writeln!(self.out, "  br label %__zil_sel_darm_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let res_idx = arm_lay.res_idx;
            let next_drain = if i + 1 < arm_count {
                format!("__zil_sel_darm_{state_id}_{}", i + 1)
            } else {
                format!("__zil_sel_drain_chk_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_sel_darm_{state_id}_{i}:");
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
                "  br i1 {is_run}, label %__zil_sel_dpoll_{state_id}_{i}, label %{next_drain}"
            );

            let _ = writeln!(self.out, "__zil_sel_dpoll_{state_id}_{i}:");
            let _ = writeln!(
                self.out,
                "  store atomic i32 1, ptr {acf_p} release, align 4"
            );
            let f = self.fresh();
            let out_p = if arm.res_lt == "void" {
                "null"
            } else {
                ars_p.as_str()
            };
            let pst = self.fresh();
            if arm.is_inline {
                let frame_idx = arm_lay
                    .frame_idx
                    .ok_or_else(|| BodyEmitError::new("SelectRace inline arm missing frame_idx"))?;
                let _ = writeln!(
                    self.out,
                    "  {f} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {frame_idx}"
                );
            } else {
                let _ = writeln!(self.out, "  {f} = load ptr, ptr {afr_p}");
            }
            let _ = writeln!(
                self.out,
                "  {pst} = call i32 @__zil_frame_poll_{}(ptr {f}, ptr {out_p}, ptr {acf_p})",
                arm.csym
            );
            let _ = writeln!(
                self.out,
                "  switch i32 {pst}, label %__zil_sel_dcanc_{state_id}_{i} [ i32 0, label %__zil_sel_drdy_{state_id}_{i} i32 1, label %__zil_sel_dpend_{state_id}_{i} ]"
            );

            let _ = writeln!(self.out, "__zil_sel_dpend_{state_id}_{i}:");
            let _ = writeln!(self.out, "  store i1 true, ptr {any_slot}");
            let _ = writeln!(self.out, "  br label %{next_drain}");

            let _ = writeln!(self.out, "__zil_sel_drdy_{state_id}_{i}:");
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
            let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_drain}");

            let _ = writeln!(self.out, "__zil_sel_dcanc_{state_id}_{i}:");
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
            let _ = writeln!(self.out, "  store i32 3, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_drain}");
        }

        let _ = writeln!(self.out, "__zil_sel_drain_chk_{state_id}:");
        let any_still = self.fresh();
        let _ = writeln!(self.out, "  {any_still} = load i1, ptr {any_slot}");
        let _ = writeln!(
            self.out,
            "  br i1 {any_still}, label %__zil_sel_drain_pd_{state_id}, label %__zil_sel_clean_{state_id}_0"
        );
        let _ = writeln!(self.out, "__zil_sel_drain_pd_{state_id}:");
        self.emit_stackless_ret_pending();

        // --- All arms are now quiescent: drop unstarted arm captures & loser results ---
        let ph_end = self.fresh();
        let win_end = self.fresh();
        let _ = writeln!(self.out, "__zil_sel_clean_{state_id}_0:");
        let _ = writeln!(self.out, "  {ph_end} = load i32, ptr {phase_p}");
        let _ = writeln!(self.out, "  {win_end} = load i32, ptr {win_p}");
        let _ = writeln!(self.out, "  br label %__zil_sel_cl_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let cl_idx = arm_lay.cl_idx;
            let res_idx = arm_lay.res_idx;
            let next_cl = if i + 1 < arm_count {
                format!("__zil_sel_cl_{state_id}_{}", i + 1)
            } else {
                format!("__zil_sel_finish_{state_id}")
            };
            let _ = writeln!(self.out, "__zil_sel_cl_{state_id}_{i}:");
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
                    format!("__zil_sel_cl_reschk_{state_id}_{i}")
                } else {
                    next_cl.clone()
                };
                let _ = writeln!(self.out, "  {is_unstarted} = icmp eq i32 {ast}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_unstarted}, label %__zil_sel_cl_env_{state_id}_{i}, label %{after_cl_drop}"
                );
                let _ = writeln!(self.out, "__zil_sel_cl_env_{state_id}_{i}:");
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
                let is_rdy = self.fresh();
                let is_pc = self.fresh();
                let not_win = self.fresh();
                let drop_cond_a = self.fresh();
                let drop_cond = self.fresh();
                let _ = writeln!(self.out, "  {is_rdy} = icmp eq i32 {ast}, 2");
                let _ = writeln!(self.out, "  {is_pc} = icmp eq i32 {ph_end}, 2");
                let _ = writeln!(self.out, "  {not_win} = icmp ne i32 {win_end}, {i}");
                let _ = writeln!(self.out, "  {drop_cond_a} = or i1 {is_pc}, {not_win}");
                let _ = writeln!(self.out, "  {drop_cond} = and i1 {is_rdy}, {drop_cond_a}");
                let _ = writeln!(
                    self.out,
                    "  br i1 {drop_cond}, label %__zil_sel_cl_res_{state_id}_{i}, label %{next_cl}"
                );
                let _ = writeln!(self.out, "__zil_sel_cl_res_{state_id}_{i}:");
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

        // --- Finish: either parent-cancelled or write winner into SelectOutcome dest ---
        let _ = writeln!(self.out, "__zil_sel_finish_{state_id}:");
        let was_pc = self.fresh();
        let _ = writeln!(self.out, "  {was_pc} = icmp eq i32 {ph_end}, 2");
        let _ = writeln!(
            self.out,
            "  br i1 {was_pc}, label %__zil_sel_fpc_{state_id}, label %__zil_sel_fw_{state_id}"
        );

        let free_fn = if over_aligned_st {
            "@__zil_aligned_free"
        } else {
            "@free"
        };

        let _ = writeln!(self.out, "__zil_sel_fpc_{state_id}:");
        if inline_sel.is_none() {
            let _ = writeln!(self.out, "  call void {free_fn}(ptr {r_st})");
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        }
        self.emit_stackless_cancel_jump(cancel);

        let _ = writeln!(self.out, "__zil_sel_fw_{state_id}:");
        let (d_ptr, _) = self.emit_place_ptr(dest)?;
        let _ = writeln!(
            self.out,
            "  switch i32 {win_end}, label %__zil_sel_badw_{state_id} ["
        );
        for i in 0..arm_count {
            let _ = writeln!(self.out, "    i32 {i}, label %__zil_sel_out_{state_id}_{i}");
        }
        self.out.push_str("  ]\n");
        let _ = writeln!(self.out, "__zil_sel_badw_{state_id}:");
        self.out.push_str("  call void @abort()\n  unreachable\n");

        for (i, arm) in arms_info.iter().enumerate() {
            let arm_lay = &st_lay.arms[i];
            let fld = arm_lay.arm_slot;
            let res_idx = arm_lay.res_idx;
            let _ = writeln!(self.out, "__zil_sel_out_{state_id}_{i}:");
            let tag_p = self.fresh();
            let _ = writeln!(
                self.out,
                "  {tag_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr}, i32 0, i32 0"
            );
            let _ = writeln!(self.out, "  store i32 {i}, ptr {tag_p}");
            if arm.res_lt != "void" {
                let ars_p = self.fresh();
                let rv = self.fresh();
                let pay_p = self.fresh();
                let (vslot, fslot) =
                    enum_variant_llvm_slot_and_field(self.module, out_adt, out_args, i, 0)?;
                let _ = writeln!(
                    self.out,
                    "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 {res_idx}"
                );
                let _ = writeln!(self.out, "  {rv} = load {}, ptr {ars_p}", arm.res_lt);
                let _ = writeln!(
                    self.out,
                    "  {pay_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr}, i32 0, i32 {vslot}, i32 {fslot}"
                );
                let _ = writeln!(self.out, "  store {} {rv}, ptr {pay_p}", arm.res_lt);
            }
            if inline_sel.is_none() {
                let _ = writeln!(self.out, "  call void {free_fn}(ptr {r_st})");
                self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
            }
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        }
        Ok(())
    }

    fn emit_stackless_blocking(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 1 {
            return Err(BodyEmitError::new(
                "AsyncBlocking expects 1 callable argument",
            ));
        }
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type AsyncBlocking dest"))?
            .ty();
        let dest_llvm = llvm_ty(self.module, dest_ty)?;

        let (f_v, f_lt, f_ty_opt) = self.emit_operand(&args[0])?;
        let f_ty = f_ty_opt
            .ok_or_else(|| BodyEmitError::new("AsyncBlocking callable operand missing type"))?;

        let tid = self.tmp;
        self.tmp += 1;
        let tramp_sym = format!("__zil_blk_tramp_f{}_{tid}", self.fn_id.0);

        let (env_ptr, env_dtor) = match self.tys().get(f_ty).cloned() {
            Some(TyKind::Closure { def, .. }) => {
                let c_fn_id = self
                    .closure_to_fn
                    .get(&def)
                    .copied()
                    .map(FnId::from_index)
                    .ok_or_else(|| {
                        BodyEmitError::new("AsyncBlocking closure body function missing")
                    })?;
                let csym = self.use_fn(c_fn_id).to_owned();
                let cl_stor = llvm_storage_ty(self.module, f_ty)?;
                let sz_p = self.fresh();
                let sz = self.fresh();
                let ep = self.fresh();
                let oom = self.fresh();
                let l_oom = format!("blk_eoom_{tid}");
                let l_ok = format!("blk_eok_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {sz_p} = getelementptr {cl_stor}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz} = ptrtoint ptr {sz_p} to i64");
                let _ = writeln!(self.out, "  {ep} = call ptr @calloc(i64 1, i64 {sz})");
                let _ = writeln!(self.out, "  {oom} = icmp eq ptr {ep}, null");
                let _ = writeln!(self.out, "  br i1 {oom}, label %{l_oom}, label %{l_ok}");
                let _ = writeln!(self.out, "{l_oom}:");
                self.out.push_str("  call void @abort()\n  unreachable\n");
                let _ = writeln!(self.out, "{l_ok}:");
                if f_lt != "void" {
                    let _ = writeln!(self.out, "  store {f_lt} {f_v}, ptr {ep}");
                }
                let run_ir = if dest_llvm == "void" {
                    format!("  call void @{csym}(ptr %env)\n")
                } else {
                    format!(
                        "  %rv = call {dest_llvm} @{csym}(ptr %env)\n  store {dest_llvm} %rv, ptr %out_ret\n"
                    )
                };
                let _ = writeln!(
                    self.extra_defs,
                    "\ndefine internal void @{tramp_sym}(ptr %env, ptr %out_ret) {{\n\
entry:\n\
{run_ir}\
  ret void\n\
}}"
                );
                let dtor = if self.tys().needs_cleanup(f_ty, &ParamEnv::default()) {
                    Some(self.use_slot_dtor(f_ty))
                } else {
                    None
                };
                (ep, dtor)
            }
            Some(TyKind::FnPtr { .. }) => {
                let ep = self.fresh();
                let oom = self.fresh();
                let l_oom = format!("blk_foom_{tid}");
                let l_ok = format!("blk_fok_{tid}");
                let _ = writeln!(self.out, "  {ep} = call ptr @calloc(i64 1, i64 8)");
                let _ = writeln!(self.out, "  {oom} = icmp eq ptr {ep}, null");
                let _ = writeln!(self.out, "  br i1 {oom}, label %{l_oom}, label %{l_ok}");
                let _ = writeln!(self.out, "{l_oom}:");
                self.out.push_str("  call void @abort()\n  unreachable\n");
                let _ = writeln!(self.out, "{l_ok}:");
                let _ = writeln!(self.out, "  store ptr {f_v}, ptr {ep}");
                let run_ir = if dest_llvm == "void" {
                    "  %fp = load ptr, ptr %env\n  call void %fp()\n".to_string()
                } else {
                    format!(
                        "  %fp = load ptr, ptr %env\n  %rv = call {dest_llvm} %fp()\n  store {dest_llvm} %rv, ptr %out_ret\n"
                    )
                };
                let _ = writeln!(
                    self.extra_defs,
                    "\ndefine internal void @{tramp_sym}(ptr %env, ptr %out_ret) {{\n\
entry:\n\
{run_ir}\
  ret void\n\
}}"
                );
                (ep, None)
            }
            _ => {
                return Err(BodyEmitError::new(
                    "AsyncBlocking arg must be closure or function pointer",
                ));
            }
        };

        // Check cancellation BEFORE spawning OS thread (`zil_async.md §9`).
        if cancel.is_some() {
            let c0 = self.fresh();
            let is_c0 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c0} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c0} = icmp ne i32 {c0}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c0}, label %__zil_blk_precanc_{state_id}, label %__zil_blk_start_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_blk_precanc_{state_id}:");
            if let Some(dtor) = &env_dtor {
                let _ = writeln!(self.out, "  call void @{dtor}(ptr {env_ptr})");
            }
            let _ = writeln!(self.out, "  call void @free(ptr {env_ptr})");
            self.emit_stackless_cancel_jump(cancel);
            let _ = writeln!(self.out, "__zil_blk_start_{state_id}:");
        }

        // Allocate result slot if non-void.
        let res_ptr = if dest_llvm == "void" {
            "null".to_string()
        } else {
            let dest_stor = llvm_storage_ty(self.module, dest_ty)?;
            let r_sz_p = self.fresh();
            let r_sz = self.fresh();
            let rp = self.fresh();
            let r_oom = self.fresh();
            let l_r_oom = format!("blk_room_{tid}");
            let l_r_ok = format!("blk_rok_{tid}");
            let _ = writeln!(
                self.out,
                "  {r_sz_p} = getelementptr {dest_stor}, ptr null, i32 1"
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
        let res_drop_fn =
            if dest_llvm != "void" && self.tys().needs_cleanup(dest_ty, &ParamEnv::default()) {
                format!("@{}", self.use_slot_dtor(dest_ty))
            } else {
                "null".to_string()
            };

        let blk_h = self.fresh();
        let _ = writeln!(
            self.out,
            "  {blk_h} = call ptr @__zil_async_blocking_spawn(ptr {env_ptr}, ptr @{tramp_sym}, ptr {res_ptr}, ptr {res_drop_fn})"
        );
        let _ = writeln!(self.out, "  store ptr {blk_h}, ptr %__ch_ptr");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let rb = self.fresh();
        let ready = self.fresh();
        let _ = writeln!(self.out, "  {rb} = load ptr, ptr %__ch_ptr");
        let _ = writeln!(
            self.out,
            "  {ready} = call i1 @__zil_async_blocking_poll(ptr {rb}, ptr %__wn_ptr)"
        );
        let _ = writeln!(
            self.out,
            "  br i1 {ready}, label %__zil_blk_done_{state_id}, label %__zil_blk_pend_{state_id}"
        );

        let _ = writeln!(self.out, "__zil_blk_pend_{state_id}:");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_blk_done_{state_id}:");
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        if cancel.is_some() {
            let c1 = self.fresh();
            let is_c1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c1} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c1} = icmp ne i32 {c1}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c1}, label %__zil_blk_postcanc_{state_id}, label %__zil_blk_ok_{state_id}"
            );
            let _ = writeln!(self.out, "__zil_blk_postcanc_{state_id}:");
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_blocking_finish(ptr {rb}, i1 true)"
            );
            self.emit_stackless_cancel_jump(cancel);
            let _ = writeln!(self.out, "__zil_blk_ok_{state_id}:");
        }
        if dest_llvm != "void" {
            let (d_ptr, _) = self.emit_place_ptr(dest)?;
            let rp_p = self.fresh();
            let rp = self.fresh();
            let rv = self.fresh();
            let _ = writeln!(
                self.out,
                "  {rp_p} = getelementptr inbounds %__zil_async_blocking, ptr {rb}, i32 0, i32 5"
            );
            let _ = writeln!(self.out, "  {rp} = load ptr, ptr {rp_p}");
            let _ = writeln!(self.out, "  {rv} = load {dest_llvm}, ptr {rp}");
            let _ = writeln!(self.out, "  store {dest_llvm} {rv}, ptr {d_ptr}");
        }
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_blocking_finish(ptr {rb}, i1 false)"
        );
        let _ = writeln!(self.out, "  br label %bb{}", target.0);
        Ok(())
    }

    fn emit_stackless_sleep_until(
        &mut self,
        state_id: u32,
        args: &[Operand],
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 1 {
            return Err(BodyEmitError::new(
                "AsyncSleepUntil expects 1 deadline argument",
            ));
        }
        let (dl_v, _, _) = self.emit_operand(&args[0])?;
        let cancel_arg = if cancel.is_some() {
            "%__cancel_ptr"
        } else {
            "null"
        };
        let dl_p = self.fresh();
        let r0 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {dl_p} = getelementptr inbounds %__zil_wait_node, ptr %__wn_ptr, i32 0, i32 9"
        );
        let _ = writeln!(self.out, "  store i64 {dl_v}, ptr {dl_p}");
        let _ = writeln!(
            self.out,
            "  {r0} = call i32 @__zil_async_sleep_arm(ptr %__wn_ptr, i64 {dl_v}, ptr {cancel_arg})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r0}, label %__zil_slp_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_slp_pend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_slp_pend_{state_id}:");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let r_dl_p = self.fresh();
        let r_dl = self.fresh();
        let r1 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {r_dl_p} = getelementptr inbounds %__zil_wait_node, ptr %__wn_ptr, i32 0, i32 9"
        );
        let _ = writeln!(self.out, "  {r_dl} = load i64, ptr {r_dl_p}");
        let _ = writeln!(
            self.out,
            "  {r1} = call i32 @__zil_async_sleep_poll(ptr %__wn_ptr, i64 {r_dl}, ptr {cancel_arg})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r1}, label %__zil_slp_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_slp_rpend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_slp_rpend_{state_id}:");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_slp_canc_{state_id}:");
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }

    fn emit_stackless_wait_int(
        &mut self,
        state_id: u32,
        args: &[Operand],
        target: BlockId,
        cancel: Option<BlockId>,
        is_i64: bool,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 2 {
            return Err(BodyEmitError::new(
                "AsyncWait expects (atomic_ref, expected)",
            ));
        }
        let (addr_v, _, _) = self.emit_operand(&args[0])?;
        let (exp_v, _, _) = self.emit_operand(&args[1])?;
        let cancel_arg = if cancel.is_some() {
            "%__cancel_ptr"
        } else {
            "null"
        };
        let (helper, ty) = if is_i64 {
            ("@__zil_async_park_i64", "i64")
        } else {
            ("@__zil_async_park_i32", "i32")
        };
        let r0 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {r0} = call i32 {helper}(ptr %__wn_ptr, ptr {addr_v}, {ty} {exp_v}, ptr {cancel_arg})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r0}, label %__zil_wi_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_wi_pend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_wi_pend_{state_id}:");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        self.out
            .push_str("  call void @__zil_async_node_disarm(ptr %__wn_ptr)\n");
        if let Some(cbb) = cancel {
            let c1 = self.fresh();
            let is_c1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c1} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c1} = icmp ne i32 {c1}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c1}, label %bb{}, label %bb{}",
                cbb.0, target.0
            );
        } else {
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        }

        let _ = writeln!(self.out, "__zil_wi_canc_{state_id}:");
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }

    fn emit_stackless_wait_task_scope(
        &mut self,
        state_id: u32,
        args: &[Operand],
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 2 {
            return Err(BodyEmitError::new(
                "AsyncWaitTaskScope expects (task_ref, expected_epoch)",
            ));
        }
        let (tref_v, _, _) = self.emit_operand(&args[0])?;
        let (ep_v, _, _) = self.emit_operand(&args[1])?;
        let t = self.fresh();
        let _ = writeln!(self.out, "  {t} = load ptr, ptr {tref_v}");
        let cancel_arg = if cancel.is_some() {
            "%__cancel_ptr"
        } else {
            "null"
        };
        let r0 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {r0} = call i32 @__zil_async_task_wait_scope(ptr {t}, i32 {ep_v}, ptr %__wn_ptr, ptr {cancel_arg})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r0}, label %__zil_wts_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_wts_pend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_wts_pend_{state_id}:");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        self.out
            .push_str("  call void @__zil_async_node_disarm(ptr %__wn_ptr)\n");
        if let Some(cbb) = cancel {
            let c1 = self.fresh();
            let is_c1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {c1} = load atomic i32, ptr %__cancel_ptr acquire, align 4"
            );
            let _ = writeln!(self.out, "  {is_c1} = icmp ne i32 {c1}, 0");
            let _ = writeln!(
                self.out,
                "  br i1 {is_c1}, label %bb{}, label %bb{}",
                cbb.0, target.0
            );
        } else {
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        }

        let _ = writeln!(self.out, "__zil_wts_canc_{state_id}:");
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }

    fn emit_stackless_io_wait(
        &mut self,
        state_id: u32,
        args: &[Operand],
        dest: &Place,
        target: BlockId,
        cancel: Option<BlockId>,
    ) -> Result<(), BodyEmitError> {
        if args.len() != 2 {
            return Err(BodyEmitError::new(
                "AsyncIoWait expects (fd: i64, events: i32)",
            ));
        }
        let (fd_v, _, _) = self.emit_operand(&args[0])?;
        let (ev_v, _, _) = self.emit_operand(&args[1])?;
        let (d_ptr0, _) = self.emit_place_ptr(dest)?;
        let cancel_arg = if cancel.is_some() {
            "%__cancel_ptr"
        } else {
            "null"
        };
        let r0 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {r0} = call i32 @__zil_async_io_arm(ptr %__wn_ptr, i64 {fd_v}, i32 {ev_v}, ptr {cancel_arg}, ptr {d_ptr0})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r0}, label %__zil_io_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_io_pend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_io_pend_{state_id}:");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let (d_ptr1, _) = self.emit_place_ptr(dest)?;
        let r1 = self.fresh();
        let _ = writeln!(
            self.out,
            "  {r1} = call i32 @__zil_async_io_poll(ptr %__wn_ptr, ptr {cancel_arg}, ptr {d_ptr1})"
        );
        let _ = writeln!(
            self.out,
            "  switch i32 {r1}, label %__zil_io_canc_{state_id} [ i32 0, label %bb{} i32 1, label %__zil_io_rpend_{state_id} ]",
            target.0
        );
        let _ = writeln!(self.out, "__zil_io_rpend_{state_id}:");
        self.emit_stackless_ret_pending();

        let _ = writeln!(self.out, "__zil_io_canc_{state_id}:");
        self.emit_stackless_cancel_jump(cancel);
        Ok(())
    }
}
