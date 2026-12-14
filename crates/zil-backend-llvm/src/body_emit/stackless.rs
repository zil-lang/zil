//! Stackless resumable ABI and stable frame codegen (`zil_async.md §10.1, §10.2`).
//!
//! Functions that cannot suspend keep their direct LLVM ABI (`§10.2`) with zero
//! frame overhead. Functions that transitively reach `IntrinsicOp::YieldNow` are
//! lowered into a 3-function resumable state-machine protocol operating on a
//! heap-allocated, fixed-address ("stable") frame (`§10.1`):
//!
//! - `@__zil_frame_new_<sym>(params...) -> ptr`
//! - `@__zil_frame_poll_<sym>(ptr %__frame, ptr %__out_ret) -> i32` (`0` = Ready, `1` = Pending)
//! - `@__zil_frame_drop_<sym>(ptr %__frame) -> void`
//!
//! Every Body IR local lives at a fixed GEP offset inside `%__frame`, so pointers
//! and borrows across suspension points retain bit-for-bit identical addresses.

use std::collections::HashMap;
use zil_ir::body::{ClosureId, PlaceTypes, type_place};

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
            | TyKind::Managed(_)
            | TyKind::Desc(_)
            | TyKind::ErrorUnion { .. }
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::OwnedDyn { .. }
            | TyKind::Opaque(_)
            | TyKind::Param(_) => return None,
        }
    }
    None
}

/// Computes `stackless_suspends[fn_idx]` via transitive fixed-point over
/// `IntrinsicOp::YieldNow`, `Callee::Direct`, and statically resolved closures.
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
                        Callee::Intrinsic(IntrinsicOp::YieldNow) => {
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
    let _ = writeln!(out, "declare i32 @__zil_frame_poll_{sym}(ptr, ptr)");
    let _ = writeln!(out, "declare void @__zil_frame_drop_{sym}(ptr)");
    Ok(())
}

/// Returns the resume state index (`1..=K`) assigned to block `bi`, if block
/// `bi`'s terminator is a stackless suspension point.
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
        Callee::Intrinsic(IntrinsicOp::YieldNow) => true,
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

    // Frame layout: `{ i32 state, ptr child_frame, ptr closure_env, <local_0>, ..., <local_{L-1}> }`.
    let mut frame_fields = Vec::with_capacity(3 + func.body.locals.len());
    frame_fields.push("i32".to_string());
    frame_fields.push("ptr".to_string());
    frame_fields.push("ptr".to_string());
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
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            let field_idx = 3 + i;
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
    out.push_str("  call void @free(ptr %__frame)\n");
    out.push_str("  br label %done\n");
    out.push_str("done:\n");
    out.push_str("  ret void\n");
    out.push_str("}\n\n");

    // 3. `@__zil_frame_poll_<sym>`
    // Assign consecutive resume state IDs 1..=K to blocks whose terminator suspends.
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
        "define {linkage}i32 @__zil_frame_poll_{sym}(ptr %__frame, ptr %__out_ret) {{"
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
    if func.body.closure.is_some() {
        let _ = writeln!(
            out,
            "  %__env_p = getelementptr inbounds {frame_ty}, ptr %__frame, i32 0, i32 2"
        );
        out.push_str("  %__env = load ptr, ptr %__env_p\n");
    }
    for i in 0..func.body.locals.len() {
        let field_idx = 3 + i;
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
            emit_cancel_clear: false,
            is_stackless_frame: true,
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
    /// Attempts to emit a stackless suspension terminator for `Terminator::Call`.
    /// Returns `Ok(true)` if handled as a stackless suspend point, `Ok(false)` otherwise.
    pub(super) fn try_emit_stackless_call(
        &mut self,
        callee: &Callee,
        args: &[Operand],
        dest: &Place,
        target: zil_ir::body::BlockId,
    ) -> Result<bool, BodyEmitError> {
        if !self.is_stackless_frame {
            return Ok(false);
        }
        let Some(state_id) = self.cur_resume_state else {
            return Ok(false);
        };
        match callee {
            Callee::Intrinsic(IntrinsicOp::YieldNow) => {
                let _ = writeln!(self.out, "  store i32 {state_id}, ptr %__st_ptr");
                self.out.push_str("  ret i32 1\n");
                let _ = writeln!(self.out, "__zil_resume_{state_id}:");
                let _ = writeln!(self.out, "  br label %bb{}", target.0);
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
                self.emit_stackless_child_poll_resume(state_id, &callee_sym, dest, target)?;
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
                self.emit_stackless_child_poll_resume(state_id, &callee_sym, dest, target)?;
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
        target: zil_ir::body::BlockId,
    ) -> Result<(), BodyEmitError> {
        let _ = writeln!(self.out, "__zil_resume_{state_id}:");
        let ch = self.fresh();
        let _ = writeln!(self.out, "  {ch} = load ptr, ptr %__ch_ptr");
        // Compute `dest` pointer INSIDE `__zil_resume_{state_id}` so all SSA values
        // are dominated by `entry:` when resumed via `switch`!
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
        let is_pend = self.fresh();
        let _ = writeln!(
            self.out,
            "  {pst} = call i32 @__zil_frame_poll_{callee_sym}(ptr {ch}, ptr {out_ptr})"
        );
        let _ = writeln!(self.out, "  {is_pend} = icmp ne i32 {pst}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {is_pend}, label %__zil_pend_{state_id}, label %__zil_ready_{state_id}"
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
        Ok(())
    }
}
