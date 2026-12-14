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

use std::collections::HashMap;
use zil_ir::body::{BlockId, ClosureId, PlaceTypes, type_place};

use super::*;

struct BackendPlaceCx<'a> {
    body: &'a Body,
    tys: &'a TyTable,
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
            | IntrinsicOp::AsyncBlocking
            | IntrinsicOp::AsyncSleepUntil
            | IntrinsicOp::AsyncWaitI32
            | IntrinsicOp::AsyncWaitI64
            | IntrinsicOp::AsyncWaitTaskScope
    )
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
                        Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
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
    let tys = &module.tys;
    let mut param_tys = Vec::new();
    if func.body.closure.is_some() {
        param_tys.push("ptr".to_string());
    }
    for &pt in &func.sig.params {
        let lt = llvm_ty(tys, pt)?;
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
        Callee::Indirect(_)
        | Callee::DynSlot { .. }
        | Callee::Foreign(_)
        | Callee::Intrinsic(_) => false,
    }
}

/// Emits the 3-function stackless resumable state machine for `func`:
/// `@__zil_frame_new_<sym>`, `@__zil_frame_poll_<sym>`, `@__zil_frame_drop_<sym>`.
pub(super) fn emit_stackless_function(
    module: &Module,
    fn_id: FnId,
    func: &Function,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let sym = &cfg.syms[fn_id.index()];
    let tys = &module.tys;
    let linkage = if cfg.internalize { "internal " } else { "" };

    // Frame layout: `{ i32 state, ptr child_frame, ptr closure_env, %__zil_wait_node wait_node, <local_0>, ..., <local_{L-1}> }`.
    let mut frame_fields = Vec::with_capacity(4 + func.body.locals.len());
    frame_fields.push("i32".to_string());
    frame_fields.push("ptr".to_string());
    frame_fields.push("ptr".to_string());
    frame_fields.push("%__zil_wait_node".to_string());
    for local in &func.body.locals {
        frame_fields.push(llvm_storage_ty(tys, local.ty)?);
    }
    let frame_ty = format!("{{ {} }}", frame_fields.join(", "));

    // Collect parameter list for `@__zil_frame_new_<sym>`.
    let mut param_sigs = Vec::new();
    if func.body.closure.is_some() {
        param_sigs.push("ptr %__env".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            param_sigs.push(format!("{lt} %p{i}"));
        }
    }

    // 1. `@__zil_frame_new_<sym>`
    let _ = writeln!(
        out,
        "define {linkage}ptr @__zil_frame_new_{sym}({}) {{",
        param_sigs.join(", ")
    );
    out.push_str("entry:\n");
    let _ = writeln!(out, "  %sz_ptr = getelementptr {frame_ty}, ptr null, i32 1");
    out.push_str("  %sz = ptrtoint ptr %sz_ptr to i64\n");
    out.push_str("  %frame = call ptr @calloc(i64 1, i64 %sz)\n");
    out.push_str("  %oom = icmp eq ptr %frame, null\n");
    out.push_str("  br i1 %oom, label %oom_bb, label %init_bb\n");
    out.push_str("oom_bb:\n");
    out.push_str("  call void @abort()\n");
    out.push_str("  unreachable\n");
    out.push_str("init_bb:\n");
    let _ = writeln!(
        out,
        "  %st_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 0"
    );
    out.push_str("  store i32 0, ptr %st_p\n");
    let _ = writeln!(
        out,
        "  %ch_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 1"
    );
    out.push_str("  store ptr null, ptr %ch_p\n");
    if func.body.closure.is_some() {
        let _ = writeln!(
            out,
            "  %env_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 2"
        );
        out.push_str("  store ptr %__env, ptr %env_p\n");
    }
    let _ = writeln!(
        out,
        "  %wn_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 3"
    );
    out.push_str("  %wn_hi_p = getelementptr inbounds %__zil_wait_node, ptr %wn_p, i32 0, i32 1\n");
    out.push_str("  store i32 -1, ptr %wn_hi_p\n");
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            let field_idx = 4 + i;
            let _ = writeln!(
                out,
                "  %l{i}_p = getelementptr inbounds {frame_ty}, ptr %frame, i32 0, i32 {field_idx}"
            );
            let _ = writeln!(out, "  store {lt} %p{i}, ptr %l{i}_p");
        }
    }
    out.push_str("  ret ptr %frame\n");
    out.push_str("}\n\n");

    // 2. `@__zil_frame_drop_<sym>`
    let _ = writeln!(
        out,
        "define {linkage}void @__zil_frame_drop_{sym}(ptr %__frame) {{"
    );
    out.push_str("entry:\n");
    out.push_str("  %is_null = icmp eq ptr %__frame, null\n");
    out.push_str("  br i1 %is_null, label %done, label %do_free\n");
    out.push_str("do_free:\n");
    let _ = writeln!(
        out,
        "  %wn_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 3"
    );
    out.push_str("  call void @__zil_async_node_disarm(ptr %wn_p)\n");
    out.push_str("  call void @free(ptr %__frame)\n");
    out.push_str("  br label %done\n");
    out.push_str("done:\n");
    out.push_str("  ret void\n");
    out.push_str("}\n\n");

    // 3. `@__zil_frame_poll_<sym>`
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
    let _ = writeln!(
        out,
        "  %__wn_ptr = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 3"
    );
    if func.body.closure.is_some() {
        let _ = writeln!(
            out,
            "  %__env_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 2"
        );
        out.push_str("  %__env = load ptr, ptr %__env_p\n");
    }
    for i in 0..func.body.locals.len() {
        let field_idx = 4 + i;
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
            is_windows: cfg.is_windows,
            is_stackless_frame: true,
            uses_bounded_async: cfg.uses_bounded_async,
            stackless_suspends: cfg.stackless_suspends,
            closure_to_fn: cfg.closure_to_fn,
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
            emitter.cur_resume_state = resume_state_of_block[bi];
            emit_block(&mut emitter, bi, block)?;
        }
        emitter.extra_defs
    };

    out.push_str(&entry_allocas);
    out.push_str("  %__st = load i32, ptr %__st_ptr\n");
    out.push_str("  switch i32 %__st, label %__zil_bad_state [\n");
    out.push_str("    i32 0, label %bb0\n");
    for state_id in 1..=total_resume_states {
        let _ = writeln!(out, "    i32 {state_id}, label %__zil_resume_{state_id}");
    }
    out.push_str("  ]\n");
    out.push_str(&body_out);
    out.push_str("__zil_bad_state:\n");
    out.push_str("  call void @abort()\n");
    out.push_str("  unreachable\n");
    out.push_str("}\n");
    out.push_str(&extra);
    Ok(())
}

impl<'a> FnEmitter<'a> {
    /// Emits a jump to `cancel_bb` (when present) or directly returns `2` (Cancelled).
    fn emit_stackless_cancel_jump(&mut self, cancel: Option<BlockId>) {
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
                self.out.push_str("  ret i32 1\n");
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
                let child = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {child} = call ptr @__zil_frame_new_{callee_sym}({})",
                    arg_strs.join(", ")
                );
                let _ = writeln!(self.out, "  store ptr {child}, ptr %__ch_ptr");
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
                self.emit_stackless_child_poll_resume(state_id, &callee_sym, dest, target, cancel)?;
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
                let child = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {child} = call ptr @__zil_frame_new_{callee_sym}({})",
                    arg_strs.join(", ")
                );
                let _ = writeln!(self.out, "  store ptr {child}, ptr %__ch_ptr");
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");
                self.emit_stackless_child_poll_resume(state_id, &callee_sym, dest, target, cancel)?;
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
    ) -> Result<(), BodyEmitError> {
        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let ch = self.fresh();
        let _ = writeln!(self.out, "  {ch} = load ptr, ptr %__ch_ptr");
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type stackless call dest"))?
            .ty();
        let dest_llvm = llvm_ty(self.tys(), dest_ty)?;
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
        self.out.push_str("  ret i32 1\n");
        let _ = writeln!(self.out, "__zil_ready_{state_id}:");
        let _ = writeln!(
            self.out,
            "  call void @__zil_frame_drop_{callee_sym}(ptr {ch})"
        );
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
        let _ = writeln!(self.out, "  br label %bb{}", target.0);
        let _ = writeln!(self.out, "__zil_canc_{state_id}:");
        let _ = writeln!(
            self.out,
            "  call void @__zil_frame_drop_{callee_sym}(ptr {ch})"
        );
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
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
        self.out.push_str("  ret i32 1\n");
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
        self.out.push_str("  ret i32 1\n");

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
        let _ = writeln!(self.out, "  store i32 1, ptr {rc_p}");
        let cx = BackendPlaceCx {
            body: self.body,
            tys: self.tys(),
        };
        let dest_ty = type_place(dest, &cx)
            .map_err(|_| BodyEmitError::new("failed to type TaskWait dest"))?
            .ty();
        let dest_llvm = llvm_ty(self.tys(), dest_ty)?;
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
        if self.uses_bounded_async {
            let _ = writeln!(
                self.out,
                "  call void @__zil_async_task_release_group(ptr {t})"
            );
        }
        let _ = writeln!(self.out, "  br label %bb{}", target.0);

        let _ = writeln!(self.out, "__zil_tw_ca_{state_id}:");
        let _ = writeln!(
            self.out,
            "  call void @__zil_async_task_drop_result(ptr {t})"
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
        self.out.push_str("  ret i32 1\n");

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
            let _ = writeln!(self.out, "  store i32 1, ptr {rc_p}");
            let _ = writeln!(
                self.out,
                "  {rp_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 11"
            );
            let _ = writeln!(self.out, "  {rp} = load ptr, ptr {rp_p}");
            let _ = writeln!(self.out, "  {v} = load {lt}, ptr {rp}");
            let _ = writeln!(self.out, "  store {lt} {v}, ptr {d_ptr}");
            if self.uses_bounded_async {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_task_release_group(ptr {t})"
                );
            }
            let _ = writeln!(self.out, "  br label %bb{}", target.0);

            let _ = writeln!(self.out, "__zil_tc_none_{state_id}:");
            let _ = writeln!(self.out, "  store {lt} {zero}, ptr {d_ptr}");
            if self.uses_bounded_async {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_task_release_group(ptr {t})"
                );
            }
            let _ = writeln!(self.out, "  br label %bb{}", target.0);
        } else {
            let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
            let elem_lt = llvm_ty(self.tys(), elem_ty)?;
            let _ = writeln!(self.out, "__zil_tc_some_{state_id}:");
            let rc_p = self.fresh();
            let tag1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {rc_p} = getelementptr inbounds %__zil_async_task, ptr {t}, i32 0, i32 5"
            );
            let _ = writeln!(self.out, "  store i32 1, ptr {rc_p}");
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
                let _ = writeln!(
                    self.out,
                    "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 0"
                );
                let _ = writeln!(self.out, "  store {elem_lt} {v}, ptr {pay1}");
            }
            if self.uses_bounded_async {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_task_release_group(ptr {t})"
                );
            }
            let _ = writeln!(self.out, "  br label %bb{}", target.0);

            let _ = writeln!(self.out, "__zil_tc_none_{state_id}:");
            let tag0 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {tag0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
            );
            let _ = writeln!(self.out, "  store i32 0, ptr {tag0}");
            if self.uses_bounded_async {
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_async_task_release_group(ptr {t})"
                );
            }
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
        let dest_stor = llvm_storage_ty(self.tys(), dest_ty)?;
        let Some(TyKind::Adt {
            adt: out_adt,
            args: out_args,
        }) = self.tys().get(dest_ty).cloned()
        else {
            return Err(BodyEmitError::new("SelectRace dest must be enum ADT"));
        };

        struct ArmInfo {
            cl_ty: TyId,
            cl_lt: String,
            res_ty: TyId,
            res_lt: String,
            csym: String,
            is_susp: bool,
            cl_needs_drop: bool,
            res_needs_drop: bool,
        }

        let mut arms_info = Vec::with_capacity(arm_count);
        let mut evaluated_ops = Vec::with_capacity(arm_count);
        let mut st_fields = vec!["i32".to_string(), "i32".to_string()]; // 0: phase, 1: winner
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
            let res_ty = self
                .tys()
                .field_ty(
                    out_adt,
                    zil_ir::body::VariantIdx::from_index(i),
                    zil_ir::body::FieldIdx(0),
                    out_args,
                )
                .ok_or_else(|| BodyEmitError::new("SelectOutcome variant field missing"))?;
            let res_lt = llvm_ty(self.tys(), res_ty)?;
            let res_stor = llvm_storage_ty(self.tys(), res_ty)?;
            let cl_stor = llvm_storage_ty(self.tys(), cl_ty)?;
            // Per-arm slot: `{ i32 status, i32 arm_cancel, ptr frame, <res_stor>, <cl_stor> }`
            // status: 0 = unstarted, 1 = running, 2 = ready, 3 = cancelled
            st_fields.push(format!("{{ i32, i32, ptr, {res_stor}, {cl_stor} }}"));
            evaluated_ops.push(cl_v);
            arms_info.push(ArmInfo {
                cl_ty,
                cl_lt,
                res_ty,
                res_lt,
                csym,
                is_susp,
                cl_needs_drop: self.tys().needs_cleanup(cl_ty, &ParamEnv::default()),
                res_needs_drop: self.tys().needs_cleanup(res_ty, &ParamEnv::default()),
            });
        }
        let st_ty = format!("{{ {} }}", st_fields.join(", "));

        // Allocate single select state struct and store all arm closure environments.
        let sz_p = self.fresh();
        let sz = self.fresh();
        let st_p = self.fresh();
        let oom = self.fresh();
        let _ = writeln!(
            self.out,
            "  {sz_p} = getelementptr {st_ty}, ptr null, i32 1"
        );
        let _ = writeln!(self.out, "  {sz} = ptrtoint ptr {sz_p} to i64");
        let _ = writeln!(self.out, "  {st_p} = call ptr @calloc(i64 1, i64 {sz})");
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
                let fld = 2 + i;
                let _ = writeln!(
                    self.out,
                    "  {ep} = getelementptr inbounds {st_ty}, ptr {st_p}, i32 0, i32 {fld}, i32 4"
                );
                let _ = writeln!(self.out, "  store {} {cl_v}, ptr {ep}", arm.cl_lt);
            }
        }
        let _ = writeln!(self.out, "  store ptr {st_p}, ptr %__ch_ptr");
        let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
        let _ = writeln!(self.out, "  br label %__zil_resume_{state_id}");

        // --- Resume entry point ---
        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let r_st = self.fresh();
        let phase_p = self.fresh();
        let win_p = self.fresh();
        let _ = writeln!(self.out, "  {r_st} = load ptr, ptr %__ch_ptr");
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
            for i in 0..arm_count {
                let fld = 2 + i;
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
            let fld = 2 + i;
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
            let _ = writeln!(
                self.out,
                "  {afr_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 2"
            );
            let _ = writeln!(
                self.out,
                "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 3"
            );
            let _ = writeln!(
                self.out,
                "  {aen_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 4"
            );
            let _ = writeln!(self.out, "  {ast} = load i32, ptr {ast_p}");

            if arm.is_susp {
                let _ = writeln!(
                    self.out,
                    "  switch i32 {ast}, label %{next_race_lbl} [ i32 0, label %__zil_sel_rstart_{state_id}_{i} i32 1, label %__zil_sel_rpoll_{state_id}_{i} ]"
                );
                let _ = writeln!(self.out, "__zil_sel_rstart_{state_id}_{i}:");
                let nf = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {nf} = call ptr @__zil_frame_new_{}(ptr {aen_p})",
                    arm.csym
                );
                let _ = writeln!(self.out, "  store ptr {nf}, ptr {afr_p}");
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
                let _ = writeln!(self.out, "  {f} = load ptr, ptr {afr_p}");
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
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_drop_{}(ptr {f})",
                    arm.csym
                );
                let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
                let _ = writeln!(self.out, "  store i32 3, ptr {ast_p}");
                let _ = writeln!(self.out, "  br label %{next_race_lbl}");

                let _ = writeln!(self.out, "__zil_sel_rwin_{state_id}_{i}:");
                let _ = writeln!(
                    self.out,
                    "  call void @__zil_frame_drop_{}(ptr {f})",
                    arm.csym
                );
                let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
                let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
                let _ = writeln!(self.out, "  store i32 {i}, ptr {win_p}");
                let _ = writeln!(self.out, "  store i32 1, ptr {phase_p}");
                for j in 0..arm_count {
                    if j != i {
                        let jfld = 2 + j;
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
                for j in 0..arm_count {
                    if j != i {
                        let jfld = 2 + j;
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
        self.out.push_str("  ret i32 1\n");

        // --- Phase 1 / Phase 2: Drain all running loser arms to quiescence ---
        let any_slot = self.alloc_entry("i1");
        let _ = writeln!(self.out, "__zil_sel_drain_{state_id}_0:");
        let _ = writeln!(self.out, "  store i1 false, ptr {any_slot}");
        let _ = writeln!(self.out, "  br label %__zil_sel_darm_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let fld = 2 + i;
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
            let _ = writeln!(
                self.out,
                "  {afr_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 2"
            );
            let _ = writeln!(
                self.out,
                "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 3"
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
            let _ = writeln!(self.out, "  {f} = load ptr, ptr {afr_p}");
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
            let _ = writeln!(
                self.out,
                "  call void @__zil_frame_drop_{}(ptr {f})",
                arm.csym
            );
            let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
            let _ = writeln!(self.out, "  store i32 2, ptr {ast_p}");
            let _ = writeln!(self.out, "  br label %{next_drain}");

            let _ = writeln!(self.out, "__zil_sel_dcanc_{state_id}_{i}:");
            let _ = writeln!(
                self.out,
                "  call void @__zil_frame_drop_{}(ptr {f})",
                arm.csym
            );
            let _ = writeln!(self.out, "  store ptr null, ptr {afr_p}");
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
        self.out.push_str("  ret i32 1\n");

        // --- All arms are now quiescent: drop unstarted arm captures & loser results ---
        let ph_end = self.fresh();
        let win_end = self.fresh();
        let _ = writeln!(self.out, "__zil_sel_clean_{state_id}_0:");
        let _ = writeln!(self.out, "  {ph_end} = load i32, ptr {phase_p}");
        let _ = writeln!(self.out, "  {win_end} = load i32, ptr {win_p}");
        let _ = writeln!(self.out, "  br label %__zil_sel_cl_{state_id}_0");

        for (i, arm) in arms_info.iter().enumerate() {
            let fld = 2 + i;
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
                    "  {aen_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 4"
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
                    "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 3"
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

        let _ = writeln!(self.out, "__zil_sel_fpc_{state_id}:");
        let _ = writeln!(self.out, "  call void @free(ptr {r_st})");
        self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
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
            let fld = 2 + i;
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
                let vslot = 1 + i;
                let _ = writeln!(
                    self.out,
                    "  {ars_p} = getelementptr inbounds {st_ty}, ptr {r_st}, i32 0, i32 {fld}, i32 3"
                );
                let _ = writeln!(self.out, "  {rv} = load {}, ptr {ars_p}", arm.res_lt);
                let _ = writeln!(
                    self.out,
                    "  {pay_p} = getelementptr inbounds {dest_stor}, ptr {d_ptr}, i32 0, i32 {vslot}, i32 0"
                );
                let _ = writeln!(self.out, "  store {} {rv}, ptr {pay_p}", arm.res_lt);
            }
            let _ = writeln!(self.out, "  call void @free(ptr {r_st})");
            self.out.push_str("  store ptr null, ptr %__ch_ptr\n");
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
        let dest_llvm = llvm_ty(self.tys(), dest_ty)?;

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
                let cl_stor = llvm_storage_ty(self.tys(), f_ty)?;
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
            let dest_stor = llvm_storage_ty(self.tys(), dest_ty)?;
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
        self.out.push_str("  ret i32 1\n");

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
        self.out.push_str("  ret i32 1\n");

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
        self.out.push_str("  ret i32 1\n");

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
        self.out.push_str("  ret i32 1\n");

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
        self.out.push_str("  ret i32 1\n");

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
}
