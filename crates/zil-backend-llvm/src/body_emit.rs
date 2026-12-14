//! LLVM 23 opaque-pointer IR emitter directly consuming `zil_check::VerifiedModule`.
//!
//! Only a `VerifiedModule` constructed by `zil_check::check_module` can enter
//! this emitter. Every `InstructionKind`, `Rvalue`, `Terminator`, and `TyKind`
//! is matched exhaustively without wildcard arms.

#![deny(clippy::wildcard_enum_match_arm)]

use std::fmt::Write as _;
use zil_check::VerifiedModule;
use zil_ir::body::{
    AdtKind, AggregateKind, BinOp, Block, Body, Callee, ClosureCallMode, ConstValue, FieldRef,
    FloatTy, FnId, FnRole, Function, InstructionKind, IntTy, IntrinsicOp, Local, Module, OpaqueTy,
    Operand, ParamEnv, Place, PlaceRoot, Projection, Rvalue, ScopeAddr, ScopeExit, Terminator,
    TrapKind, TyId, TyKind, TyTable, UnOp,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BodyEmitError {
    pub message: String,
    pub unsupported: bool,
}

impl BodyEmitError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            unsupported: false,
        }
    }
}

/// Emits LLVM 23 opaque-pointer IR for a verified Body IR module as a single unit
/// targeting the host LLVM triple.
///
/// When `emit_c_main` is true and a zero-argument `main` function exists, a C
/// `main()` entry wrapper is emitted that invokes it and returns its `i32`
/// result (or 0 for unit).
pub fn emit_verified_body(
    verified: &VerifiedModule,
    emit_c_main: bool,
) -> Result<String, BodyEmitError> {
    let host = zil_base::TargetProfile::host_llvm();
    emit_verified_body_for_target(verified, emit_c_main, &host.triple)
}

/// Emits LLVM 23 opaque-pointer IR for a verified Body IR module as a single unit
/// for an explicit LLVM target triple (for example `"x86_64-pc-windows-msvc"`).
pub fn emit_verified_body_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    target_triple: &str,
) -> Result<String, BodyEmitError> {
    let mut units = emit_verified_body_units_for_target(verified, emit_c_main, 1, target_triple)?;
    Ok(units.pop().unwrap_or_default())
}

/// Partitions `verified` into `actual_units = requested_units.max(1)`
/// independent LLVM 23 IR modules suitable for parallel per-unit object generation.
///
/// The CGU bucket space depends strictly on `requested_units` (never on total function
/// count or unreachable dead functions) so adding/removing functions or modules never
/// shifts existing modules' bucket assignments. Every unit emits only its referenced
/// external `declare` prototypes and `private` SHA-256 static byte constants.
/// The C `main()` wrapper (when requested) is emitted in unit 0.
pub fn emit_verified_body_units(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
) -> Result<Vec<String>, BodyEmitError> {
    let host = zil_base::TargetProfile::host_llvm();
    emit_verified_body_units_with_entry_for_target(
        verified,
        emit_c_main,
        requested_units,
        None,
        &host.triple,
    )
}

/// Partitions `verified` into independent LLVM 23 IR modules for an explicit target triple.
pub fn emit_verified_body_units_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    target_triple: &str,
) -> Result<Vec<String>, BodyEmitError> {
    emit_verified_body_units_with_entry_for_target(
        verified,
        emit_c_main,
        requested_units,
        None,
        target_triple,
    )
}

/// Pre-partitioned CGU emission plan built from a [`VerifiedModule`].
///
/// Allows computing direct Body-IR object-cache keys via
/// [`PreparedBodyUnits::unit_body_fingerprint`] and lazily emitting LLVM IR
/// ONLY for dirty (cache-miss) CGUs via [`PreparedBodyUnits::emit_unit_ir`].
pub struct PreparedBodyUnits<'a> {
    pub(crate) module: &'a Module,
    pub(crate) is_windows: bool,
    pub(crate) emit_c_main: bool,
    pub(crate) custom_entry: bool,
    pub(crate) actual_units: usize,
    pub(crate) single_exe: bool,
    pub(crate) header: String,
    pub(crate) runtime_defs: String,
    pub(crate) runtime_decls: String,
    pub(crate) foreign_header: String,
    pub(crate) header_fp: zil_base::Fingerprint,
    pub(crate) runtime_defs_fp: zil_base::Fingerprint,
    pub(crate) runtime_decls_fp: zil_base::Fingerprint,
    pub(crate) foreign_header_fp: zil_base::Fingerprint,
    pub(crate) syms: Vec<String>,
    pub(crate) static_syms: Vec<String>,
    pub(crate) main_fn: Option<(FnId, String, TyId)>,
    pub(crate) reach: CodegenReachability,
    pub(crate) unit_of_fn: Vec<usize>,
    pub(crate) unit_fn_lists: Vec<Vec<usize>>,
    pub(crate) closure_fn_by_def: std::collections::HashMap<zil_ir::body::ClosureId, usize>,
    pub(crate) drop_fn_by_adt: std::collections::HashMap<zil_ir::body::AdtId, usize>,
}

impl<'a> PreparedBodyUnits<'a> {
    pub fn actual_units(&self) -> usize {
        self.actual_units
    }
}

pub fn emit_verified_body_units_with_entry_for_target(
    verified: &VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
) -> Result<Vec<String>, BodyEmitError> {
    let plan = prepare_verified_body_units(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
    )?;
    plan.emit_all_units_ir()
}

/// Partitions `verified` into `actual_units = requested_units.max(1)` CGUs and
/// prepares shared headers/symbols WITHOUT emitting per-function LLVM IR yet.
pub fn prepare_verified_body_units<'a>(
    verified: &'a VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
) -> Result<PreparedBodyUnits<'a>, BodyEmitError> {
    let module = verified.module();
    let is_windows = target_triple.contains("windows");
    let fn_count = module.functions.len();
    let actual_units = requested_units.max(1);

    // Precompute header (target triple, runtime decls, named types, private statics).
    let mut header = String::with_capacity(2048);
    header.push_str("; ZIL Verified Body IR -> LLVM 23 IR\n");
    let _ = writeln!(header, "target triple = \"{target_triple}\"\n");
    header.push_str("declare ptr @calloc(i64, i64) nobuiltin\n");
    header.push_str("declare ptr @realloc(ptr, i64) nobuiltin\n");
    header.push_str("declare void @free(ptr) nobuiltin\n");
    header.push_str("declare void @abort() noreturn\n");
    header.push_str("declare i32 @printf(ptr, ...)\n");
    if is_windows {
        header.push_str("declare void @InitializeSRWLock(ptr)\n");
        header.push_str("declare void @AcquireSRWLockExclusive(ptr)\n");
        header.push_str("declare void @ReleaseSRWLockExclusive(ptr)\n");
        header.push_str("declare ptr @_beginthreadex(ptr, i32, ptr, ptr, i32, ptr)\n");
        header.push_str("declare i32 @WaitForSingleObject(ptr, i32)\n");
        header.push_str("declare i32 @CloseHandle(ptr)\n");
        header.push_str("declare ptr @ConvertThreadToFiber(ptr)\n");
        header.push_str("declare ptr @CreateFiberEx(i64, i64, i32, ptr, ptr)\n");
        header.push_str("declare void @SwitchToFiber(ptr)\n");
        header.push_str("declare void @DeleteFiber(ptr)\n");
        header.push_str("%__zil_task_hdr = type { i32, ptr, ptr, ptr, ptr, ptr, ptr }\n");
    } else {
        header.push_str("declare i32 @getcontext(ptr)\n");
        header.push_str("declare void @makecontext(ptr, ptr, i32, ...)\n");
        header.push_str("declare i32 @swapcontext(ptr, ptr)\n");
        header.push_str("declare i32 @mprotect(ptr, i64, i32)\n");
        header.push_str("declare i32 @pthread_create(ptr, ptr, ptr, ptr)\n");
        header.push_str("declare i32 @pthread_join(i64, ptr)\n");
        header.push_str("declare i32 @pthread_mutex_init(ptr, ptr)\n");
        header.push_str("declare i32 @pthread_mutex_destroy(ptr)\n");
        header.push_str("declare i32 @pthread_mutex_lock(ptr)\n");
        header.push_str("declare i32 @pthread_mutex_unlock(ptr)\n");
        header.push_str(
            "%__zil_task_hdr = type { i32, ptr, [128 x i64], [128 x i64], [9216 x i64], ptr, ptr }\n",
        );
    }
    header.push_str("%__zil_reg_hdr = type { i32, ptr, ptr, ptr }\n");
    header.push_str("%__zil_areg_hdr = type { i32, i32, i32, ptr, ptr, ptr, ptr }\n");
    header.push_str("%__zil_scope_arena = type { ptr, ptr, ptr, ptr, ptr, i64 }\n");
    header.push_str("%__zil_scope_seg = type { ptr, i64 }\n");
    header.push_str("%__zil_scope_dtor = type { ptr, ptr, ptr }\n");
    header.push_str("%__zil_compact_arena = type { ptr, ptr, i64, i64, ptr, i64 }\n");
    header.push_str("%__zil_pool = type { ptr, ptr, i64, i64, i64, i64, ptr }\n");
    header.push_str("%__zil_pool_meta = type { i32, i8 }\n");

    let target_entry = entry_name.unwrap_or("main");
    let custom_entry = target_entry != "main";
    let syms = compute_stable_fn_symbols(module);
    let static_syms = compute_stable_static_symbols(module);
    let mut main_fn: Option<(FnId, String, TyId)> = None;
    for (idx, func) in module.functions.iter().enumerate() {
        let fn_id = FnId::from_index(idx);
        if (func.name == target_entry || func.name.ends_with(&format!(".{target_entry}")))
            && func.sig.params.is_empty()
            && func.sig.role == FnRole::Normal
        {
            main_fn = Some((fn_id, syms[idx].clone(), func.sig.result));
        }
    }

    let prune_exe = emit_c_main && main_fn.is_some();
    let single_exe = actual_units == 1 && prune_exe;
    let mut reach = if prune_exe {
        compute_codegen_reachability(module, main_fn.as_ref().map(|(id, _, _)| *id))
    } else {
        CodegenReachability::all(module)
    };
    if actual_units > 1 {
        // Preserve multi-unit runtime helper definitions/declarations in unit 0..N
        // while pruning all unreachable ZIL/std functions across units.
        reach.uses_regs = true;
        reach.uses_aregs = true;
    }
    let runtime_linkage = if single_exe { "internal " } else { "" };

    let mut runtime_defs = String::with_capacity(4096);
    runtime_defs.push_str("@__zil_current_task = thread_local global ptr null\n");
    runtime_defs.push_str("@__zil_task_cancel_trap = thread_local global i1 false\n");
    if is_windows {
        runtime_defs.push_str("@__zil_current_fiber = thread_local global ptr null\n");
    }
    runtime_defs.push_str("@zil_process_argc = global i32 0\n");
    runtime_defs.push_str("@zil_process_argv = global ptr null\n");

    let mut runtime_decls = String::with_capacity(512);
    runtime_decls.push_str("@__zil_current_task = external thread_local global ptr\n");
    runtime_decls.push_str("@__zil_task_cancel_trap = external thread_local global i1\n");
    if is_windows {
        runtime_decls.push_str("@__zil_current_fiber = external thread_local global ptr\n");
        runtime_decls.push_str("declare ptr @__zil_ensure_fiber()\n");
    }
    runtime_decls.push_str("@zil_process_argc = external global i32\n");
    runtime_decls.push_str("@zil_process_argv = external global ptr\n");
    runtime_decls.push_str("declare void @__zil_reg_drop_frame(ptr)\n");
    runtime_decls.push_str("declare void @__zil_task_drop_frame(ptr)\n");
    runtime_decls.push_str("declare void @__zil_areg_mark_closing(ptr)\n");
    runtime_decls.push_str("declare void @__zil_areg_request_close(ptr)\n");
    runtime_decls.push_str("declare i1 @__zil_areg_poll_close(ptr)\n");
    runtime_decls.push_str("declare void @__zil_areg_finish_destroy(ptr)\n");
    runtime_decls.push_str("declare void @__zil_areg_drop_frame(ptr)\n");
    if reach.uses_scope_arena {
        runtime_decls.push_str("declare ptr @__zil_scope_arena_new(i64)\n");
        runtime_decls.push_str("declare ptr @__zil_scope_arena_alloc(ptr, i64, i64)\n");
        runtime_decls.push_str("declare i1 @__zil_scope_arena_push_dtor(ptr, ptr, ptr)\n");
        runtime_decls.push_str("declare void @__zil_scope_arena_reset(ptr)\n");
        runtime_decls.push_str("declare void @__zil_scope_arena_drop(ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_scope_merge_begin(ptr)\n");
        runtime_decls.push_str("declare void @__zil_scope_merge_commit(ptr, ptr)\n");
        runtime_decls.push_str("declare void @__zil_scope_merge_rollback(ptr, ptr)\n");
    }
    if reach.uses_compact_arena {
        runtime_decls.push_str("declare ptr @__zil_compact_arena_new(i64, i64)\n");
        runtime_decls.push_str("declare i64 @__zil_compact_arena_alloc(ptr, i64, i64)\n");
        runtime_decls.push_str("declare i1 @__zil_compact_arena_push_dtor(ptr, ptr, ptr)\n");
        runtime_decls.push_str("declare void @__zil_compact_arena_reset(ptr)\n");
        runtime_decls.push_str("declare void @__zil_compact_arena_drop(ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_compact_merge_begin(ptr)\n");
        runtime_decls.push_str("declare void @__zil_compact_merge_commit(ptr, ptr)\n");
        runtime_decls.push_str("declare void @__zil_compact_merge_rollback(ptr, ptr)\n");
    }
    if reach.uses_pool {
        runtime_decls.push_str("declare ptr @__zil_pool_new(i64, ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_alloc_slot(ptr, ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_lookup(ptr, i64)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_remove(ptr, i64)\n");
        runtime_decls.push_str("declare i64 @__zil_pool_len(ptr)\n");
        runtime_decls.push_str("declare void @__zil_pool_drop(ptr)\n");
    }

    if reach.uses_tasks && is_windows {
        runtime_defs.push_str(
            "define ptr @__zil_ensure_fiber() {\n\
entry:\n\
  %cur = load ptr, ptr @__zil_current_fiber\n\
  %has = icmp ne ptr %cur, null\n\
  br i1 %has, label %ret_cur, label %convert\n\
convert:\n\
  %fib = call ptr @ConvertThreadToFiber(ptr null)\n\
  %ok = icmp ne ptr %fib, null\n\
  br i1 %ok, label %save, label %fail\n\
save:\n\
  store ptr %fib, ptr @__zil_current_fiber\n\
  ret ptr %fib\n\
ret_cur:\n\
  ret ptr %cur\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
}\n\
define void @__zil_task_drop_frame(ptr %child) {\n\
entry:\n\
  %is_null = icmp eq ptr %child, null\n\
  br i1 %is_null, label %done, label %check\n\
check:\n\
  %st_p = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 0\n\
  %st = load i32, ptr %st_p\n\
  switch i32 %st, label %close_unstarted [\n\
    i32 1, label %req_close\n\
    i32 2, label %close_ready\n\
    i32 4, label %drive_close\n\
    i32 5, label %do_free\n\
    i32 6, label %done\n\
  ]\n\
req_close:\n\
  store i32 4, ptr %st_p\n\
  br label %drive_close\n\
drive_close:\n\
  %prev = load ptr, ptr @__zil_current_task\n\
  %cfib = call ptr @__zil_ensure_fiber()\n\
  %cctx = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 2\n\
  store ptr %cfib, ptr %cctx\n\
  %wctx = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 3\n\
  %wfib = load ptr, ptr %wctx\n\
  store ptr %child, ptr @__zil_current_task\n\
  store ptr %wfib, ptr @__zil_current_fiber\n\
  call void @SwitchToFiber(ptr %wfib)\n\
  store ptr %cfib, ptr @__zil_current_fiber\n\
  store ptr %prev, ptr @__zil_current_task\n\
  %st2 = load i32, ptr %st_p\n\
  %is_closed = icmp eq i32 %st2, 5\n\
  br i1 %is_closed, label %do_free, label %maybe_yield\n\
maybe_yield:\n\
  %has_parent = icmp ne ptr %prev, null\n\
  br i1 %has_parent, label %yield_parent, label %drive_close\n\
yield_parent:\n\
  %pcctx = getelementptr inbounds %__zil_task_hdr, ptr %prev, i32 0, i32 2\n\
  %pcfib = load ptr, ptr %pcctx\n\
  call void @SwitchToFiber(ptr %pcfib)\n\
  br label %drive_close\n\
close_unstarted:\n\
  %da_slot = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 6\n\
  %da_fn = load ptr, ptr %da_slot\n\
  %has_da = icmp ne ptr %da_fn, null\n\
  br i1 %has_da, label %call_da, label %close_ready\n\
call_da:\n\
  store ptr null, ptr %da_slot\n\
  call void %da_fn(ptr %child)\n\
  br label %close_ready\n\
close_ready:\n\
  store i32 5, ptr %st_p\n\
  br label %do_free\n\
do_free:\n\
  store i32 6, ptr %st_p\n\
  %wf_slot = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 3\n\
  %wf = load ptr, ptr %wf_slot\n\
  %has_wf = icmp ne ptr %wf, null\n\
  br i1 %has_wf, label %del_fiber, label %free_now\n\
del_fiber:\n\
  store ptr null, ptr %wf_slot\n\
  call void @DeleteFiber(ptr %wf)\n\
  br label %free_now\n\
free_now:\n\
  call void @free(ptr %child)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n",
        );
    } else if reach.uses_tasks {
        runtime_defs.push_str(
            "define void @__zil_task_drop_frame(ptr %child) {\n\
entry:\n\
  %is_null = icmp eq ptr %child, null\n\
  br i1 %is_null, label %done, label %check\n\
check:\n\
  %st_p = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 0\n\
  %st = load i32, ptr %st_p\n\
  switch i32 %st, label %close_unstarted [\n\
    i32 1, label %req_close\n\
    i32 2, label %close_ready\n\
    i32 4, label %drive_close\n\
    i32 5, label %do_free\n\
    i32 6, label %done\n\
  ]\n\
req_close:\n\
  store i32 4, ptr %st_p\n\
  br label %drive_close\n\
drive_close:\n\
  %prev = load ptr, ptr @__zil_current_task\n\
  store ptr %child, ptr @__zil_current_task\n\
  %cctx = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 2\n\
  %wctx = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 3\n\
  %sc1 = call i32 @swapcontext(ptr %cctx, ptr %wctx)\n\
  %sc1_ok = icmp eq i32 %sc1, 0\n\
  br i1 %sc1_ok, label %after_sc1, label %sys_abort\n\
after_sc1:\n\
  store ptr %prev, ptr @__zil_current_task\n\
  %st2 = load i32, ptr %st_p\n\
  %is_closed = icmp eq i32 %st2, 5\n\
  br i1 %is_closed, label %do_free, label %maybe_yield\n\
maybe_yield:\n\
  %has_parent = icmp ne ptr %prev, null\n\
  br i1 %has_parent, label %yield_parent, label %drive_close\n\
yield_parent:\n\
  %pcctx = getelementptr inbounds %__zil_task_hdr, ptr %prev, i32 0, i32 2\n\
  %pwctx = getelementptr inbounds %__zil_task_hdr, ptr %prev, i32 0, i32 3\n\
  %sc2 = call i32 @swapcontext(ptr %pwctx, ptr %pcctx)\n\
  %sc2_ok = icmp eq i32 %sc2, 0\n\
  br i1 %sc2_ok, label %drive_close, label %sys_abort\n\
close_unstarted:\n\
  %da_slot = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 6\n\
  %da_fn = load ptr, ptr %da_slot\n\
  %has_da = icmp ne ptr %da_fn, null\n\
  br i1 %has_da, label %call_da, label %close_ready\n\
call_da:\n\
  store ptr null, ptr %da_slot\n\
  call void %da_fn(ptr %child)\n\
  br label %close_ready\n\
close_ready:\n\
  store i32 5, ptr %st_p\n\
  br label %do_free\n\
do_free:\n\
  store i32 6, ptr %st_p\n\
  %gp_slot = getelementptr inbounds %__zil_task_hdr, ptr %child, i32 0, i32 5\n\
  %gp = load ptr, ptr %gp_slot\n\
  %has_gp = icmp ne ptr %gp, null\n\
  br i1 %has_gp, label %unprotect, label %free_now\n\
unprotect:\n\
  %up_rc = call i32 @mprotect(ptr %gp, i64 4096, i32 3)\n\
  %up_ok = icmp eq i32 %up_rc, 0\n\
  br i1 %up_ok, label %free_now, label %sys_abort\n\
free_now:\n\
  call void @free(ptr %child)\n\
  br label %done\n\
sys_abort:\n\
  call void @abort()\n\
  unreachable\n\
done:\n\
  ret void\n\
}\n",
        );
    }
    if reach.uses_regs {
        runtime_defs.push_str(
            "define void @__zil_reg_drop_frame(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %done, label %close_step\n\
close_step:\n\
  %gate_p = getelementptr inbounds %__zil_reg_hdr, ptr %frame, i32 0, i32 0\n\
  store i32 2, ptr %gate_p\n\
  %cfn_p = getelementptr inbounds %__zil_reg_hdr, ptr %frame, i32 0, i32 2\n\
  %cfn = load ptr, ptr %cfn_p\n\
  %has_cfn = icmp ne ptr %cfn, null\n\
  br i1 %has_cfn, label %check_tok, label %drop_env\n\
check_tok:\n\
  store ptr null, ptr %cfn_p\n\
  %tok_p = getelementptr inbounds %__zil_reg_hdr, ptr %frame, i32 0, i32 1\n\
  %tok = load ptr, ptr %tok_p\n\
  %has_tok = icmp ne ptr %tok, null\n\
  br i1 %has_tok, label %call_close, label %drop_env\n\
call_close:\n\
  call void %cfn(ptr %tok)\n\
  br label %drop_env\n\
drop_env:\n\
  %dfn_p = getelementptr inbounds %__zil_reg_hdr, ptr %frame, i32 0, i32 3\n\
  %dfn = load ptr, ptr %dfn_p\n\
  %has_dfn = icmp ne ptr %dfn, null\n\
  br i1 %has_dfn, label %call_drop, label %do_free\n\
call_drop:\n\
  store ptr null, ptr %dfn_p\n\
  call void %dfn(ptr %frame)\n\
  br label %do_free\n\
do_free:\n\
  call void @free(ptr %frame)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n",
        );
    }
    if reach.uses_aregs {
        runtime_defs.push_str(
            "define void @__zil_areg_mark_closing(ptr %frame) {\n\
entry:\n\
  %gate_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 0\n\
  %g0 = load atomic i32, ptr %gate_p acquire, align 4\n\
  br label %loop\n\
loop:\n\
  %g = phi i32 [ %g0, %entry ], [ %g_next, %retry ]\n\
  %already = icmp uge i32 %g, 2\n\
  br i1 %already, label %done, label %try_cas\n\
try_cas:\n\
  %target = or i32 %g, 2\n\
  %res = cmpxchg ptr %gate_p, i32 %g, i32 %target acq_rel acquire\n\
  %ok = extractvalue { i32, i1 } %res, 1\n\
  br i1 %ok, label %done, label %retry\n\
retry:\n\
  %g_next = extractvalue { i32, i1 } %res, 0\n\
  br label %loop\n\
done:\n\
  ret void\n\
}\n\
define void @__zil_areg_request_close(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %done, label %mark\n\
mark:\n\
  call void @__zil_areg_mark_closing(ptr %frame)\n\
  %drv_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 1\n\
  %lock_res = cmpxchg ptr %drv_p, i32 0, i32 1 acq_rel acquire\n\
  %got_lock = extractvalue { i32, i1 } %lock_res, 1\n\
  br i1 %got_lock, label %check_sent, label %done\n\
check_sent:\n\
  %sent_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 2\n\
  %sent = load i32, ptr %sent_p\n\
  %need_send = icmp eq i32 %sent, 0\n\
  br i1 %need_send, label %do_send, label %unlock\n\
do_send:\n\
  store i32 1, ptr %sent_p\n\
  %rfn_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 4\n\
  %rfn = load ptr, ptr %rfn_p\n\
  %tok_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 3\n\
  %tok_i64 = load atomic i64, ptr %tok_p acquire, align 8\n\
  %tok = inttoptr i64 %tok_i64 to ptr\n\
  %has_rfn = icmp ne ptr %rfn, null\n\
  %has_tok = icmp ne ptr %tok, null\n\
  %can_call = and i1 %has_rfn, %has_tok\n\
  br i1 %can_call, label %call_req, label %unlock\n\
call_req:\n\
  call void %rfn(ptr %tok)\n\
  br label %unlock\n\
unlock:\n\
  store atomic i32 0, ptr %drv_p release, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n\
define i1 @__zil_areg_poll_close(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %ret_ready, label %try_lock\n\
try_lock:\n\
  %drv_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 1\n\
  %lock_res = cmpxchg ptr %drv_p, i32 0, i32 1 acq_rel acquire\n\
  %got_lock = extractvalue { i32, i1 } %lock_res, 1\n\
  br i1 %got_lock, label %ensure_req, label %ret_pending\n\
ensure_req:\n\
  %sent_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 2\n\
  %sent = load i32, ptr %sent_p\n\
  %need_send = icmp eq i32 %sent, 0\n\
  br i1 %need_send, label %do_req, label %check_gate\n\
do_req:\n\
  call void @__zil_areg_mark_closing(ptr %frame)\n\
  store i32 1, ptr %sent_p\n\
  %rfn_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 4\n\
  %rfn = load ptr, ptr %rfn_p\n\
  %tok_p0 = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 3\n\
  %tok0_i64 = load atomic i64, ptr %tok_p0 acquire, align 8\n\
  %tok0 = inttoptr i64 %tok0_i64 to ptr\n\
  %has_rfn = icmp ne ptr %rfn, null\n\
  %has_tok0 = icmp ne ptr %tok0, null\n\
  %can_req = and i1 %has_rfn, %has_tok0\n\
  br i1 %can_req, label %call_req, label %check_gate\n\
call_req:\n\
  call void %rfn(ptr %tok0)\n\
  br label %check_gate\n\
check_gate:\n\
  %gate_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 0\n\
  %g = load atomic i32, ptr %gate_p acquire, align 4\n\
  %is_closed = icmp eq i32 %g, 4\n\
  br i1 %is_closed, label %unlock_ready, label %check_idle\n\
check_idle:\n\
  %is_idle = icmp eq i32 %g, 2\n\
  br i1 %is_idle, label %call_drain, label %unlock_pending\n\
call_drain:\n\
  %pfn_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 5\n\
  %pfn = load ptr, ptr %pfn_p\n\
  %tok_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 3\n\
  %tok_i64 = load atomic i64, ptr %tok_p acquire, align 8\n\
  %tok = inttoptr i64 %tok_i64 to ptr\n\
  %has_pfn = icmp ne ptr %pfn, null\n\
  %has_tok = icmp ne ptr %tok, null\n\
  %can_drain = and i1 %has_pfn, %has_tok\n\
  br i1 %can_drain, label %do_drain, label %cleanup\n\
do_drain:\n\
  %rc = call i32 %pfn(ptr %tok)\n\
  %rc_pend = icmp eq i32 %rc, 0\n\
  br i1 %rc_pend, label %unlock_pending, label %check_rc_one\n\
check_rc_one:\n\
  %rc_done = icmp eq i32 %rc, 1\n\
  br i1 %rc_done, label %recheck_idle, label %invalid_drain\n\
recheck_idle:\n\
  %g2 = load atomic i32, ptr %gate_p acquire, align 4\n\
  %still_idle = icmp eq i32 %g2, 2\n\
  br i1 %still_idle, label %cleanup, label %unlock_pending\n\
cleanup:\n\
  %dfn_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 6\n\
  %dfn = load ptr, ptr %dfn_p\n\
  %has_dfn = icmp ne ptr %dfn, null\n\
  br i1 %has_dfn, label %call_drop, label %publish_closed\n\
call_drop:\n\
  store ptr null, ptr %dfn_p\n\
  call void %dfn(ptr %frame)\n\
  br label %publish_closed\n\
publish_closed:\n\
  store atomic i32 4, ptr %gate_p release, align 4\n\
  br label %unlock_ready\n\
invalid_drain:\n\
  store atomic i32 0, ptr %drv_p release, align 4\n\
  call void @abort()\n\
  unreachable\n\
unlock_pending:\n\
  store atomic i32 0, ptr %drv_p release, align 4\n\
  br label %ret_pending\n\
unlock_ready:\n\
  store atomic i32 0, ptr %drv_p release, align 4\n\
  br label %ret_ready\n\
ret_pending:\n\
  ret i1 0\n\
ret_ready:\n\
  ret i1 1\n\
}\n\
define void @__zil_areg_finish_destroy(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %done, label %check\n\
check:\n\
  %gate_p = getelementptr inbounds %__zil_areg_hdr, ptr %frame, i32 0, i32 0\n\
  %g = load atomic i32, ptr %gate_p acquire, align 4\n\
  %is_closed = icmp eq i32 %g, 4\n\
  br i1 %is_closed, label %do_free, label %early_abort\n\
early_abort:\n\
  call void @abort()\n\
  unreachable\n\
do_free:\n\
  call void @free(ptr %frame)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n",
        );
        if is_windows {
            runtime_defs.push_str(
                "define void @__zil_areg_drop_frame(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %done, label %loop\n\
loop:\n\
  %ready = call i1 @__zil_areg_poll_close(ptr %frame)\n\
  br i1 %ready, label %finish, label %maybe_yield\n\
maybe_yield:\n\
  %cur = load ptr, ptr @__zil_current_task\n\
  %in_task = icmp ne ptr %cur, null\n\
  br i1 %in_task, label %yield_task, label %loop\n\
yield_task:\n\
  %st_p = getelementptr inbounds %__zil_task_hdr, ptr %cur, i32 0, i32 0\n\
  %cur_st = load i32, ptr %st_p\n\
  %is_cl = icmp eq i32 %cur_st, 4\n\
  %next_st = select i1 %is_cl, i32 4, i32 1\n\
  store i32 %next_st, ptr %st_p\n\
  %cctx = getelementptr inbounds %__zil_task_hdr, ptr %cur, i32 0, i32 2\n\
  %cfib = load ptr, ptr %cctx\n\
  call void @SwitchToFiber(ptr %cfib)\n\
  br label %loop\n\
finish:\n\
  call void @__zil_areg_finish_destroy(ptr %frame)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n",
            );
        } else {
            runtime_defs.push_str(
                "define void @__zil_areg_drop_frame(ptr %frame) {\n\
entry:\n\
  %is_null = icmp eq ptr %frame, null\n\
  br i1 %is_null, label %done, label %loop\n\
loop:\n\
  %ready = call i1 @__zil_areg_poll_close(ptr %frame)\n\
  br i1 %ready, label %finish, label %maybe_yield\n\
maybe_yield:\n\
  %cur = load ptr, ptr @__zil_current_task\n\
  %in_task = icmp ne ptr %cur, null\n\
  br i1 %in_task, label %yield_task, label %loop\n\
yield_task:\n\
  %st_p = getelementptr inbounds %__zil_task_hdr, ptr %cur, i32 0, i32 0\n\
  %cur_st = load i32, ptr %st_p\n\
  %is_cl = icmp eq i32 %cur_st, 4\n\
  %next_st = select i1 %is_cl, i32 4, i32 1\n\
  store i32 %next_st, ptr %st_p\n\
  %cctx = getelementptr inbounds %__zil_task_hdr, ptr %cur, i32 0, i32 2\n\
  %wctx = getelementptr inbounds %__zil_task_hdr, ptr %cur, i32 0, i32 3\n\
  %sc = call i32 @swapcontext(ptr %wctx, ptr %cctx)\n\
  %sc_ok = icmp eq i32 %sc, 0\n\
  br i1 %sc_ok, label %loop, label %sys_abort\n\
sys_abort:\n\
  call void @abort()\n\
  unreachable\n\
finish:\n\
  call void @__zil_areg_finish_destroy(ptr %frame)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n",
            );
        }
    }
    if reach.uses_scope_arena {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}ptr @__zil_scope_arena_new(i64 %_cap) {{\n\
entry:\n\
  %a = call ptr @calloc(i64 1, i64 48)\n\
  %ok = icmp ne ptr %a, null\n\
  br i1 %ok, label %ret_ok, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
ret_ok:\n\
  ret ptr %a\n\
}}\n\
define {runtime_linkage}ptr @__zil_scope_arena_alloc(ptr %a, i64 %sz, i64 %al) {{\n\
entry:\n\
  %zsz = icmp eq i64 %sz, 0\n\
  %eff = select i1 %zsz, i64 1, i64 %sz\n\
  %zal = icmp ule i64 %al, 1\n\
  %align = select i1 %zal, i64 1, i64 %al\n\
  %mask = sub i64 %align, 1\n\
  %inv = xor i64 %mask, -1\n\
  %cur_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 0\n\
  %end_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 1\n\
  %cur = load ptr, ptr %cur_p\n\
  %has_cur = icmp ne ptr %cur, null\n\
  br i1 %has_cur, label %fast, label %slow\n\
fast:\n\
  %end = load ptr, ptr %end_p\n\
  %ci = ptrtoint ptr %cur to i64\n\
  %ei = ptrtoint ptr %end to i64\n\
  %cadd = add i64 %ci, %mask\n\
  %ai = and i64 %cadd, %inv\n\
  %ok1 = icmp uge i64 %ai, %ci\n\
  %ok2 = icmp ule i64 %ai, %ei\n\
  %rem = sub i64 %ei, %ai\n\
  %ok3 = icmp ule i64 %eff, %rem\n\
  %ok12 = and i1 %ok1, %ok2\n\
  %fit = and i1 %ok12, %ok3\n\
  br i1 %fit, label %fast_hit, label %slow\n\
fast_hit:\n\
  %ni = add i64 %ai, %eff\n\
  %np = inttoptr i64 %ni to ptr\n\
  store ptr %np, ptr %cur_p\n\
  %res = inttoptr i64 %ai to ptr\n\
  ret ptr %res\n\
slow:\n\
  %need = add i64 %eff, %align\n\
  %rseg_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 4\n\
  %rcap_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 5\n\
  %rseg = load ptr, ptr %rseg_p\n\
  %has_rseg = icmp ne ptr %rseg, null\n\
  br i1 %has_rseg, label %check_reuse, label %alloc_seg\n\
check_reuse:\n\
  %rcap = load i64, ptr %rcap_p\n\
  %rcap_ok = icmp uge i64 %rcap, %need\n\
  br i1 %rcap_ok, label %take_reuse, label %alloc_seg\n\
take_reuse:\n\
  store ptr null, ptr %rseg_p\n\
  store i64 0, ptr %rcap_p\n\
  %segs_p1 = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 2\n\
  %old_segs1 = load ptr, ptr %segs_p1\n\
  %rnext_p = getelementptr inbounds %__zil_scope_seg, ptr %rseg, i32 0, i32 0\n\
  store ptr %old_segs1, ptr %rnext_p\n\
  store ptr %rseg, ptr %segs_p1\n\
  br label %use_seg\n\
alloc_seg:\n\
  %small = icmp ult i64 %need, 4096\n\
  %cap = select i1 %small, i64 4096, i64 %need\n\
  %tot = add i64 %cap, 16\n\
  %nseg = call ptr @calloc(i64 1, i64 %tot)\n\
  %nseg_ok = icmp ne ptr %nseg, null\n\
  br i1 %nseg_ok, label %alloc_ok, label %alloc_fail\n\
alloc_fail:\n\
  ret ptr null\n\
alloc_ok:\n\
  %segs_p2 = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 2\n\
  %old_segs2 = load ptr, ptr %segs_p2\n\
  %nnext_p = getelementptr inbounds %__zil_scope_seg, ptr %nseg, i32 0, i32 0\n\
  %ncap_p = getelementptr inbounds %__zil_scope_seg, ptr %nseg, i32 0, i32 1\n\
  store ptr %old_segs2, ptr %nnext_p\n\
  store i64 %cap, ptr %ncap_p\n\
  store ptr %nseg, ptr %segs_p2\n\
  br label %use_seg\n\
use_seg:\n\
  %seg = phi ptr [ %rseg, %take_reuse ], [ %nseg, %alloc_ok ]\n\
  %scap = phi i64 [ %rcap, %take_reuse ], [ %cap, %alloc_ok ]\n\
  %sstart = getelementptr inbounds i8, ptr %seg, i64 16\n\
  %send = getelementptr inbounds i8, ptr %sstart, i64 %scap\n\
  %si = ptrtoint ptr %sstart to i64\n\
  %sadd = add i64 %si, %mask\n\
  %sai = and i64 %sadd, %inv\n\
  %sni = add i64 %sai, %eff\n\
  %snp = inttoptr i64 %sni to ptr\n\
  store ptr %snp, ptr %cur_p\n\
  store ptr %send, ptr %end_p\n\
  %sres = inttoptr i64 %sai to ptr\n\
  ret ptr %sres\n\
}}\n\
define {runtime_linkage}i1 @__zil_scope_arena_push_dtor(ptr %a, ptr %fn, ptr %slot) {{\n\
entry:\n\
  %node = call ptr @calloc(i64 1, i64 24)\n\
  %ok = icmp ne ptr %node, null\n\
  br i1 %ok, label %link, label %fail\n\
link:\n\
  %dp = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 3\n\
  %old = load ptr, ptr %dp\n\
  %n0 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 0\n\
  %n1 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 1\n\
  %n2 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 2\n\
  store ptr %old, ptr %n0\n\
  store ptr %fn, ptr %n1\n\
  store ptr %slot, ptr %n2\n\
  store ptr %node, ptr %dp\n\
  ret i1 1\n\
fail:\n\
  ret i1 0\n\
}}\n\
define {runtime_linkage}void @__zil_scope_arena_reset(ptr %a) {{\n\
entry:\n\
  %is_null = icmp eq ptr %a, null\n\
  br i1 %is_null, label %done, label %dtor_loop\n\
dtor_loop:\n\
  %dp = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 3\n\
  %dh = load ptr, ptr %dp\n\
  %has_d = icmp ne ptr %dh, null\n\
  br i1 %has_d, label %dtor_body, label %segs_init\n\
dtor_body:\n\
  %d0 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 0\n\
  %d1 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 1\n\
  %d2 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 2\n\
  %dnext = load ptr, ptr %d0\n\
  %dfn = load ptr, ptr %d1\n\
  %dslot = load ptr, ptr %d2\n\
  store ptr %dnext, ptr %dp\n\
  call void %dfn(ptr %dslot)\n\
  call void @free(ptr %dh)\n\
  br label %dtor_loop\n\
segs_init:\n\
  %cur_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 0\n\
  %end_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 1\n\
  %segs_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 2\n\
  %rseg_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 4\n\
  %rcap_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 5\n\
  store ptr null, ptr %cur_p\n\
  store ptr null, ptr %end_p\n\
  %s0 = load ptr, ptr %segs_p\n\
  store ptr null, ptr %segs_p\n\
  br label %seg_loop\n\
seg_loop:\n\
  %seg = phi ptr [ %s0, %segs_init ], [ %snext, %seg_cont ]\n\
  %has_s = icmp ne ptr %seg, null\n\
  br i1 %has_s, label %seg_body, label %done\n\
seg_body:\n\
  %sn_p = getelementptr inbounds %__zil_scope_seg, ptr %seg, i32 0, i32 0\n\
  %sc_p = getelementptr inbounds %__zil_scope_seg, ptr %seg, i32 0, i32 1\n\
  %snext = load ptr, ptr %sn_p\n\
  %scap = load i64, ptr %sc_p\n\
  %cur_r = load ptr, ptr %rseg_p\n\
  %no_r = icmp eq ptr %cur_r, null\n\
  %small_r = icmp ule i64 %scap, 65536\n\
  %keep = and i1 %no_r, %small_r\n\
  br i1 %keep, label %keep_seg, label %free_seg\n\
keep_seg:\n\
  store ptr null, ptr %sn_p\n\
  store ptr %seg, ptr %rseg_p\n\
  store i64 %scap, ptr %rcap_p\n\
  br label %seg_cont\n\
free_seg:\n\
  call void @free(ptr %seg)\n\
  br label %seg_cont\n\
seg_cont:\n\
  br label %seg_loop\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}void @__zil_scope_arena_drop(ptr %a) {{\n\
entry:\n\
  %is_null = icmp eq ptr %a, null\n\
  br i1 %is_null, label %done, label %run_reset\n\
run_reset:\n\
  call void @__zil_scope_arena_reset(ptr %a)\n\
  %rseg_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 4\n\
  %rseg = load ptr, ptr %rseg_p\n\
  %has_r = icmp ne ptr %rseg, null\n\
  br i1 %has_r, label %free_r, label %free_hdr\n\
free_r:\n\
  call void @free(ptr %rseg)\n\
  br label %free_hdr\n\
free_hdr:\n\
  call void @free(ptr %a)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}ptr @__zil_scope_merge_begin(ptr %_parent) {{\n\
entry:\n\
  %lane = call ptr @__zil_scope_arena_new(i64 0)\n\
  ret ptr %lane\n\
}}\n\
define {runtime_linkage}void @__zil_scope_merge_commit(ptr %parent, ptr %lane) {{\n\
entry:\n\
  %is_null = icmp eq ptr %lane, null\n\
  br i1 %is_null, label %done, label %splice_dtors\n\
splice_dtors:\n\
  %ldp = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 3\n\
  %ld = load ptr, ptr %ldp\n\
  %has_ld = icmp ne ptr %ld, null\n\
  br i1 %has_ld, label %dtor_walk, label %splice_segs\n\
dtor_walk:\n\
  %dc = phi ptr [ %ld, %splice_dtors ], [ %dn, %dtor_step ]\n\
  %dn_p = getelementptr inbounds %__zil_scope_dtor, ptr %dc, i32 0, i32 0\n\
  %dn = load ptr, ptr %dn_p\n\
  %more_d = icmp ne ptr %dn, null\n\
  br i1 %more_d, label %dtor_step, label %dtor_link\n\
dtor_step:\n\
  br label %dtor_walk\n\
dtor_link:\n\
  %pdp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 3\n\
  %pd = load ptr, ptr %pdp\n\
  store ptr %pd, ptr %dn_p\n\
  store ptr %ld, ptr %pdp\n\
  store ptr null, ptr %ldp\n\
  br label %splice_segs\n\
splice_segs:\n\
  %lsp = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 2\n\
  %ls = load ptr, ptr %lsp\n\
  %has_ls = icmp ne ptr %ls, null\n\
  br i1 %has_ls, label %seg_walk, label %free_lane\n\
seg_walk:\n\
  %sc = phi ptr [ %ls, %splice_segs ], [ %sn, %seg_step ]\n\
  %sn_p = getelementptr inbounds %__zil_scope_seg, ptr %sc, i32 0, i32 0\n\
  %sn = load ptr, ptr %sn_p\n\
  %more_s = icmp ne ptr %sn, null\n\
  br i1 %more_s, label %seg_step, label %seg_link\n\
seg_step:\n\
  br label %seg_walk\n\
seg_link:\n\
  %psp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 2\n\
  %ps = load ptr, ptr %psp\n\
  store ptr %ps, ptr %sn_p\n\
  store ptr %ls, ptr %psp\n\
  store ptr null, ptr %lsp\n\
  br label %free_lane\n\
free_lane:\n\
  %rseg_p = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 4\n\
  %rseg = load ptr, ptr %rseg_p\n\
  %has_r = icmp ne ptr %rseg, null\n\
  br i1 %has_r, label %free_r, label %free_hdr\n\
free_r:\n\
  call void @free(ptr %rseg)\n\
  br label %free_hdr\n\
free_hdr:\n\
  call void @free(ptr %lane)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}void @__zil_scope_merge_rollback(ptr %_parent, ptr %lane) {{\n\
entry:\n\
  call void @__zil_scope_arena_drop(ptr %lane)\n\
  ret void\n\
}}\n"
        );
    }
    if reach.uses_compact_arena {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}ptr @__zil_compact_arena_new(i64 %cap, i64 %base_align) {{\n\
entry:\n\
  %a = call ptr @calloc(i64 1, i64 48)\n\
  %ok = icmp ne ptr %a, null\n\
  br i1 %ok, label %init, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
init:\n\
  %cur_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 2\n\
  %cap_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 3\n\
  %ba_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 5\n\
  store i64 1, ptr %cur_p\n\
  store i64 %cap, ptr %cap_p\n\
  store i64 %base_align, ptr %ba_p\n\
  ret ptr %a\n\
}}\n\
define {runtime_linkage}i64 @__zil_compact_arena_alloc(ptr %a, i64 %sz, i64 %al) {{\n\
entry:\n\
  %base_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 0\n\
  %raw_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 1\n\
  %cur_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 2\n\
  %cap_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 3\n\
  %ba_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 5\n\
  %base = load ptr, ptr %base_p\n\
  %has_base = icmp ne ptr %base, null\n\
  br i1 %has_base, label %bump, label %init_buf\n\
init_buf:\n\
  %cap0 = load i64, ptr %cap_p\n\
  %ba = load i64, ptr %ba_p\n\
  %tot = add i64 %cap0, %ba\n\
  %raw = call ptr @calloc(i64 1, i64 %tot)\n\
  %raw_ok = icmp ne ptr %raw, null\n\
  br i1 %raw_ok, label %align_base, label %fail\n\
align_base:\n\
  %ri = ptrtoint ptr %raw to i64\n\
  %bm = sub i64 %ba, 1\n\
  %bi = xor i64 %bm, -1\n\
  %radd = add i64 %ri, %bm\n\
  %abi = and i64 %radd, %bi\n\
  %abp = inttoptr i64 %abi to ptr\n\
  store ptr %abp, ptr %base_p\n\
  store ptr %raw, ptr %raw_p\n\
  br label %bump\n\
bump:\n\
  %zsz = icmp eq i64 %sz, 0\n\
  %eff = select i1 %zsz, i64 1, i64 %sz\n\
  %zal = icmp ule i64 %al, 1\n\
  %align = select i1 %zal, i64 1, i64 %al\n\
  %mask = sub i64 %align, 1\n\
  %inv = xor i64 %mask, -1\n\
  %cur = load i64, ptr %cur_p\n\
  %cap = load i64, ptr %cap_p\n\
  %cadd = add i64 %cur, %mask\n\
  %o = and i64 %cadd, %inv\n\
  %ok_gt0 = icmp ugt i64 %o, 0\n\
  %ok_wrap = icmp uge i64 %o, %cur\n\
  %ok_lt = icmp ult i64 %o, %cap\n\
  %rem = sub i64 %cap, %o\n\
  %ok_fit = icmp ule i64 %eff, %rem\n\
  %ok_a = and i1 %ok_gt0, %ok_wrap\n\
  %ok_b = and i1 %ok_lt, %ok_fit\n\
  %ok_all = and i1 %ok_a, %ok_b\n\
  br i1 %ok_all, label %hit, label %fail\n\
hit:\n\
  %next = add i64 %o, %eff\n\
  store i64 %next, ptr %cur_p\n\
  ret i64 %o\n\
fail:\n\
  ret i64 0\n\
}}\n\
define {runtime_linkage}i1 @__zil_compact_arena_push_dtor(ptr %a, ptr %fn, ptr %slot) {{\n\
entry:\n\
  %node = call ptr @calloc(i64 1, i64 24)\n\
  %ok = icmp ne ptr %node, null\n\
  br i1 %ok, label %link, label %fail\n\
link:\n\
  %dp = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 4\n\
  %old = load ptr, ptr %dp\n\
  %n0 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 0\n\
  %n1 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 1\n\
  %n2 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 2\n\
  store ptr %old, ptr %n0\n\
  store ptr %fn, ptr %n1\n\
  store ptr %slot, ptr %n2\n\
  store ptr %node, ptr %dp\n\
  ret i1 1\n\
fail:\n\
  ret i1 0\n\
}}\n\
define {runtime_linkage}void @__zil_compact_arena_reset(ptr %a) {{\n\
entry:\n\
  %is_null = icmp eq ptr %a, null\n\
  br i1 %is_null, label %done, label %dtor_loop\n\
dtor_loop:\n\
  %dp = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 4\n\
  %dh = load ptr, ptr %dp\n\
  %has_d = icmp ne ptr %dh, null\n\
  br i1 %has_d, label %dtor_body, label %reset_cur\n\
dtor_body:\n\
  %d0 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 0\n\
  %d1 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 1\n\
  %d2 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 2\n\
  %dnext = load ptr, ptr %d0\n\
  %dfn = load ptr, ptr %d1\n\
  %dslot = load ptr, ptr %d2\n\
  store ptr %dnext, ptr %dp\n\
  call void %dfn(ptr %dslot)\n\
  call void @free(ptr %dh)\n\
  br label %dtor_loop\n\
reset_cur:\n\
  %cur_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 2\n\
  store i64 1, ptr %cur_p\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}void @__zil_compact_arena_drop(ptr %a) {{\n\
entry:\n\
  %is_null = icmp eq ptr %a, null\n\
  br i1 %is_null, label %done, label %run_reset\n\
run_reset:\n\
  call void @__zil_compact_arena_reset(ptr %a)\n\
  %raw_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 1\n\
  %raw = load ptr, ptr %raw_p\n\
  %has_raw = icmp ne ptr %raw, null\n\
  br i1 %has_raw, label %free_raw, label %free_hdr\n\
free_raw:\n\
  call void @free(ptr %raw)\n\
  br label %free_hdr\n\
free_hdr:\n\
  call void @free(ptr %a)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}ptr @__zil_compact_merge_begin(ptr %parent) {{\n\
entry:\n\
  %pbase_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 0\n\
  %praw_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 1\n\
  %pcur_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 2\n\
  %pcap_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 3\n\
  %pba_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 5\n\
  %pbase0 = load ptr, ptr %pbase_p\n\
  %has_base = icmp ne ptr %pbase0, null\n\
  br i1 %has_base, label %alloc_lane, label %init_parent\n\
init_parent:\n\
  %cap0 = load i64, ptr %pcap_p\n\
  %ba0 = load i64, ptr %pba_p\n\
  %tot = add i64 %cap0, %ba0\n\
  %raw = call ptr @calloc(i64 1, i64 %tot)\n\
  %raw_ok = icmp ne ptr %raw, null\n\
  br i1 %raw_ok, label %align_base, label %oom\n\
align_base:\n\
  %ri = ptrtoint ptr %raw to i64\n\
  %bm = sub i64 %ba0, 1\n\
  %bi = xor i64 %bm, -1\n\
  %radd = add i64 %ri, %bm\n\
  %abi = and i64 %radd, %bi\n\
  %abp = inttoptr i64 %abi to ptr\n\
  store ptr %abp, ptr %pbase_p\n\
  store ptr %raw, ptr %praw_p\n\
  br label %alloc_lane\n\
alloc_lane:\n\
  %lane = call ptr @calloc(i64 1, i64 48)\n\
  %lok = icmp ne ptr %lane, null\n\
  br i1 %lok, label %init_lane, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
init_lane:\n\
  %pbase = load ptr, ptr %pbase_p\n\
  %pcur = load i64, ptr %pcur_p\n\
  %pcap = load i64, ptr %pcap_p\n\
  %pba = load i64, ptr %pba_p\n\
  %lbase_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 0\n\
  %lcur_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 2\n\
  %lcap_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 3\n\
  %lba_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 5\n\
  store ptr %pbase, ptr %lbase_p\n\
  store i64 %pcur, ptr %lcur_p\n\
  store i64 %pcap, ptr %lcap_p\n\
  store i64 %pba, ptr %lba_p\n\
  ret ptr %lane\n\
}}\n\
define {runtime_linkage}void @__zil_compact_merge_commit(ptr %parent, ptr %lane) {{\n\
entry:\n\
  %is_null = icmp eq ptr %lane, null\n\
  br i1 %is_null, label %done, label %advance_cur\n\
advance_cur:\n\
  %pcur_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 2\n\
  %lcur_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 2\n\
  %pcur = load i64, ptr %pcur_p\n\
  %lcur = load i64, ptr %lcur_p\n\
  %gt = icmp ugt i64 %lcur, %pcur\n\
  %ncur = select i1 %gt, i64 %lcur, i64 %pcur\n\
  store i64 %ncur, ptr %pcur_p\n\
  %ldp = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 4\n\
  %ld = load ptr, ptr %ldp\n\
  %has_ld = icmp ne ptr %ld, null\n\
  br i1 %has_ld, label %dtor_walk, label %free_lane\n\
dtor_walk:\n\
  %dc = phi ptr [ %ld, %advance_cur ], [ %dn, %dtor_step ]\n\
  %dn_p = getelementptr inbounds %__zil_scope_dtor, ptr %dc, i32 0, i32 0\n\
  %dn = load ptr, ptr %dn_p\n\
  %more_d = icmp ne ptr %dn, null\n\
  br i1 %more_d, label %dtor_step, label %dtor_link\n\
dtor_step:\n\
  br label %dtor_walk\n\
dtor_link:\n\
  %pdp = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 4\n\
  %pd = load ptr, ptr %pdp\n\
  store ptr %pd, ptr %dn_p\n\
  store ptr %ld, ptr %pdp\n\
  store ptr null, ptr %ldp\n\
  br label %free_lane\n\
free_lane:\n\
  call void @free(ptr %lane)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}void @__zil_compact_merge_rollback(ptr %parent, ptr %lane) {{\n\
entry:\n\
  %is_null = icmp eq ptr %lane, null\n\
  br i1 %is_null, label %done, label %keep_cur\n\
keep_cur:\n\
  %pcur_p = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 2\n\
  %lcur_p = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 2\n\
  %pcur = load i64, ptr %pcur_p\n\
  %lcur = load i64, ptr %lcur_p\n\
  %gt = icmp ugt i64 %lcur, %pcur\n\
  %ncur = select i1 %gt, i64 %lcur, i64 %pcur\n\
  store i64 %ncur, ptr %pcur_p\n\
  br label %dtor_loop\n\
dtor_loop:\n\
  %dp = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 4\n\
  %dh = load ptr, ptr %dp\n\
  %has_d = icmp ne ptr %dh, null\n\
  br i1 %has_d, label %dtor_body, label %free_lane\n\
dtor_body:\n\
  %d0 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 0\n\
  %d1 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 1\n\
  %d2 = getelementptr inbounds %__zil_scope_dtor, ptr %dh, i32 0, i32 2\n\
  %dnext = load ptr, ptr %d0\n\
  %dfn = load ptr, ptr %d1\n\
  %dslot = load ptr, ptr %d2\n\
  store ptr %dnext, ptr %dp\n\
  call void %dfn(ptr %dslot)\n\
  call void @free(ptr %dh)\n\
  br label %dtor_loop\n\
free_lane:\n\
  call void @free(ptr %lane)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    }
    if reach.uses_pool {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}ptr @__zil_pool_new(i64 %stride, ptr %dtor) {{\n\
entry:\n\
  %p = call ptr @calloc(i64 1, i64 56)\n\
  %ok = icmp ne ptr %p, null\n\
  br i1 %ok, label %init, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
init:\n\
  %zs = icmp eq i64 %stride, 0\n\
  %eff = select i1 %zs, i64 1, i64 %stride\n\
  %sp = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 5\n\
  %dp = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 6\n\
  store i64 %eff, ptr %sp\n\
  store ptr %dtor, ptr %dp\n\
  ret ptr %p\n\
}}\n\
define {runtime_linkage}ptr @__zil_pool_alloc_slot(ptr %p, ptr %out_key) {{\n\
entry:\n\
  %meta_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 0\n\
  %data_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 1\n\
  %len_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 2\n\
  %cnt_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 3\n\
  %cap_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 4\n\
  %str_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 5\n\
  %meta0 = load ptr, ptr %meta_p\n\
  %cnt0 = load i64, ptr %cnt_p\n\
  %stride = load i64, ptr %str_p\n\
  br label %scan\n\
scan:\n\
  %i = phi i64 [ 0, %entry ], [ %inext, %scan_next ]\n\
  %more = icmp ult i64 %i, %cnt0\n\
  br i1 %more, label %scan_chk, label %append\n\
scan_chk:\n\
  %st_p = getelementptr inbounds %__zil_pool_meta, ptr %meta0, i64 %i, i32 1\n\
  %st = load i8, ptr %st_p\n\
  %is_free = icmp eq i8 %st, 0\n\
  br i1 %is_free, label %reuse, label %scan_next\n\
scan_next:\n\
  %inext = add i64 %i, 1\n\
  br label %scan\n\
reuse:\n\
  store i8 1, ptr %st_p\n\
  %rgen_p = getelementptr inbounds %__zil_pool_meta, ptr %meta0, i64 %i, i32 0\n\
  %rgen = load i32, ptr %rgen_p\n\
  %rlen = load i64, ptr %len_p\n\
  %rlen1 = add i64 %rlen, 1\n\
  store i64 %rlen1, ptr %len_p\n\
  %rgen64 = zext i32 %rgen to i64\n\
  %rhi = shl i64 %rgen64, 32\n\
  %rlo = and i64 %i, 4294967295\n\
  %rkey = or i64 %rhi, %rlo\n\
  store i64 %rkey, ptr %out_key\n\
  %rdata = load ptr, ptr %data_p\n\
  %roff = mul i64 %i, %stride\n\
  %rslot = getelementptr inbounds i8, ptr %rdata, i64 %roff\n\
  ret ptr %rslot\n\
append:\n\
  %cap0 = load i64, ptr %cap_p\n\
  %need_grow = icmp eq i64 %cnt0, %cap0\n\
  br i1 %need_grow, label %grow, label %commit_new\n\
grow:\n\
  %zcap = icmp eq i64 %cap0, 0\n\
  %dbl = shl i64 %cap0, 1\n\
  %ncap = select i1 %zcap, i64 8, i64 %dbl\n\
  %mbytes = mul i64 %ncap, 8\n\
  %nmeta = call ptr @realloc(ptr %meta0, i64 %mbytes)\n\
  %m_ok = icmp ne ptr %nmeta, null\n\
  br i1 %m_ok, label %grow_data, label %oom\n\
grow_data:\n\
  store ptr %nmeta, ptr %meta_p\n\
  %old_data = load ptr, ptr %data_p\n\
  %dbytes = mul i64 %ncap, %stride\n\
  %ndata = call ptr @realloc(ptr %old_data, i64 %dbytes)\n\
  %d_ok = icmp ne ptr %ndata, null\n\
  br i1 %d_ok, label %grow_ok, label %oom\n\
grow_ok:\n\
  store ptr %ndata, ptr %data_p\n\
  store i64 %ncap, ptr %cap_p\n\
  br label %commit_new\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
commit_new:\n\
  %meta1 = load ptr, ptr %meta_p\n\
  %data1 = load ptr, ptr %data_p\n\
  %cnt1 = add i64 %cnt0, 1\n\
  store i64 %cnt1, ptr %cnt_p\n\
  %ng_p = getelementptr inbounds %__zil_pool_meta, ptr %meta1, i64 %cnt0, i32 0\n\
  %ns_p = getelementptr inbounds %__zil_pool_meta, ptr %meta1, i64 %cnt0, i32 1\n\
  store i32 1, ptr %ng_p\n\
  store i8 1, ptr %ns_p\n\
  %nlen = load i64, ptr %len_p\n\
  %nlen1 = add i64 %nlen, 1\n\
  store i64 %nlen1, ptr %len_p\n\
  %nlo = and i64 %cnt0, 4294967295\n\
  %nkey = or i64 4294967296, %nlo\n\
  store i64 %nkey, ptr %out_key\n\
  %noff = mul i64 %cnt0, %stride\n\
  %nslot = getelementptr inbounds i8, ptr %data1, i64 %noff\n\
  ret ptr %nslot\n\
}}\n\
define {runtime_linkage}ptr @__zil_pool_lookup(ptr %p, i64 %key) {{\n\
entry:\n\
  %idx32 = trunc i64 %key to i32\n\
  %idx = zext i32 %idx32 to i64\n\
  %hi = lshr i64 %key, 32\n\
  %gen = trunc i64 %hi to i32\n\
  %cnt_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 3\n\
  %cnt = load i64, ptr %cnt_p\n\
  %in_range = icmp ult i64 %idx, %cnt\n\
  br i1 %in_range, label %chk, label %miss\n\
chk:\n\
  %meta_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 0\n\
  %meta = load ptr, ptr %meta_p\n\
  %g_p = getelementptr inbounds %__zil_pool_meta, ptr %meta, i64 %idx, i32 0\n\
  %s_p = getelementptr inbounds %__zil_pool_meta, ptr %meta, i64 %idx, i32 1\n\
  %st = load i8, ptr %s_p\n\
  %sg = load i32, ptr %g_p\n\
  %live = icmp eq i8 %st, 1\n\
  %same = icmp eq i32 %sg, %gen\n\
  %hit_ok = and i1 %live, %same\n\
  br i1 %hit_ok, label %hit, label %miss\n\
hit:\n\
  %data_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 1\n\
  %str_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 5\n\
  %data = load ptr, ptr %data_p\n\
  %stride = load i64, ptr %str_p\n\
  %off = mul i64 %idx, %stride\n\
  %slot = getelementptr inbounds i8, ptr %data, i64 %off\n\
  ret ptr %slot\n\
miss:\n\
  ret ptr null\n\
}}\n\
define {runtime_linkage}ptr @__zil_pool_remove(ptr %p, i64 %key) {{\n\
entry:\n\
  %idx32 = trunc i64 %key to i32\n\
  %idx = zext i32 %idx32 to i64\n\
  %hi = lshr i64 %key, 32\n\
  %gen = trunc i64 %hi to i32\n\
  %cnt_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 3\n\
  %cnt = load i64, ptr %cnt_p\n\
  %in_range = icmp ult i64 %idx, %cnt\n\
  br i1 %in_range, label %chk, label %miss\n\
chk:\n\
  %meta_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 0\n\
  %meta = load ptr, ptr %meta_p\n\
  %g_p = getelementptr inbounds %__zil_pool_meta, ptr %meta, i64 %idx, i32 0\n\
  %s_p = getelementptr inbounds %__zil_pool_meta, ptr %meta, i64 %idx, i32 1\n\
  %st = load i8, ptr %s_p\n\
  %sg = load i32, ptr %g_p\n\
  %live = icmp eq i8 %st, 1\n\
  %same = icmp eq i32 %sg, %gen\n\
  %hit_ok = and i1 %live, %same\n\
  br i1 %hit_ok, label %hit, label %miss\n\
hit:\n\
  %len_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 2\n\
  %len = load i64, ptr %len_p\n\
  %len1 = sub i64 %len, 1\n\
  store i64 %len1, ptr %len_p\n\
  %is_max = icmp eq i32 %sg, -1\n\
  br i1 %is_max, label %retire, label %bump_gen\n\
retire:\n\
  store i8 2, ptr %s_p\n\
  br label %ret_slot\n\
bump_gen:\n\
  %ng = add i32 %sg, 1\n\
  store i32 %ng, ptr %g_p\n\
  store i8 0, ptr %s_p\n\
  br label %ret_slot\n\
ret_slot:\n\
  %data_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 1\n\
  %str_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 5\n\
  %data = load ptr, ptr %data_p\n\
  %stride = load i64, ptr %str_p\n\
  %off = mul i64 %idx, %stride\n\
  %slot = getelementptr inbounds i8, ptr %data, i64 %off\n\
  ret ptr %slot\n\
miss:\n\
  ret ptr null\n\
}}\n\
define {runtime_linkage}i64 @__zil_pool_len(ptr %p) {{\n\
entry:\n\
  %len_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 2\n\
  %len = load i64, ptr %len_p\n\
  ret i64 %len\n\
}}\n\
define {runtime_linkage}void @__zil_pool_drop(ptr %p) {{\n\
entry:\n\
  %is_null = icmp eq ptr %p, null\n\
  br i1 %is_null, label %done, label %chk_dtor\n\
chk_dtor:\n\
  %meta_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 0\n\
  %data_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 1\n\
  %cnt_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 3\n\
  %str_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 5\n\
  %dtor_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 6\n\
  %meta = load ptr, ptr %meta_p\n\
  %data = load ptr, ptr %data_p\n\
  %cnt = load i64, ptr %cnt_p\n\
  %stride = load i64, ptr %str_p\n\
  %dtor = load ptr, ptr %dtor_p\n\
  %has_dtor = icmp ne ptr %dtor, null\n\
  br i1 %has_dtor, label %dloop, label %free_all\n\
dloop:\n\
  %i = phi i64 [ 0, %chk_dtor ], [ %inext, %dnext ]\n\
  %more = icmp ult i64 %i, %cnt\n\
  br i1 %more, label %dchk, label %free_all\n\
dchk:\n\
  %s_p = getelementptr inbounds %__zil_pool_meta, ptr %meta, i64 %i, i32 1\n\
  %st = load i8, ptr %s_p\n\
  %live = icmp eq i8 %st, 1\n\
  br i1 %live, label %dcall, label %dnext\n\
dcall:\n\
  %off = mul i64 %i, %stride\n\
  %slot = getelementptr inbounds i8, ptr %data, i64 %off\n\
  call void %dtor(ptr %slot)\n\
  br label %dnext\n\
dnext:\n\
  %inext = add i64 %i, 1\n\
  br label %dloop\n\
free_all:\n\
  call void @free(ptr %meta)\n\
  call void @free(ptr %data)\n\
  call void @free(ptr %p)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    }
    let _ = runtime_linkage;
    if reach.uses_bytes_grow {
        header.push_str(
            "define internal i1 @__zil_bytes_grow(ptr %h, i64 %cap) {\n\
entry:\n\
  %is_zero = icmp eq i64 %cap, 0\n\
  %doubled = shl i64 %cap, 1\n\
  %new_cap = select i1 %is_zero, i64 8, i64 %doubled\n\
  %data_slot = getelementptr inbounds { ptr, i64, i64 }, ptr %h, i32 0, i32 0\n\
  %old_data = load ptr, ptr %data_slot\n\
  %new_data = call ptr @realloc(ptr %old_data, i64 %new_cap)\n\
  %ok_alloc = icmp ne ptr %new_data, null\n\
  br i1 %ok_alloc, label %commit, label %fail\n\
commit:\n\
  store ptr %new_data, ptr %data_slot\n\
  %cap_slot = getelementptr inbounds { ptr, i64, i64 }, ptr %h, i32 0, i32 2\n\
  store i64 %new_cap, ptr %cap_slot\n\
  ret i1 1\n\
fail:\n\
  ret i1 0\n\
}\n\n",
        );
    }
    header.push_str(
        "@__zil_fmt_i64 = private unnamed_addr constant [6 x i8] c\"%lld\\0A\\00\", align 1\n\n",
    );

    let mut foreign_header = String::new();
    let mut emitted_foreigns = std::collections::BTreeSet::new();
    for f in &module.foreigns {
        if !emitted_foreigns.insert(f.symbol.as_str()) {
            continue;
        }
        if f.symbol == "zil_glibc_errno_exchange" {
            let errno_fn = if is_windows {
                "_errno"
            } else {
                "__errno_location"
            };
            let _ = writeln!(foreign_header, "declare ptr @{errno_fn}()");
            let _ = writeln!(
                foreign_header,
                "define internal i32 @zil_glibc_errno_exchange(i32 %next) {{"
            );
            let _ = writeln!(foreign_header, "entry:");
            let _ = writeln!(foreign_header, "  %p = call ptr @{errno_fn}()");
            let _ = writeln!(foreign_header, "  %old = load i32, ptr %p");
            let _ = writeln!(foreign_header, "  store i32 %next, ptr %p");
            let _ = writeln!(foreign_header, "  ret i32 %old");
            let _ = writeln!(foreign_header, "}}");
            continue;
        }
        if f.symbol == "zil_process_arg_count" {
            let _ = writeln!(
                foreign_header,
                "define internal i64 @zil_process_arg_count() {{"
            );
            let _ = writeln!(foreign_header, "entry:");
            let _ = writeln!(foreign_header, "  %argv = load ptr, ptr @zil_process_argv");
            let _ = writeln!(foreign_header, "  %is_null = icmp eq ptr %argv, null");
            let _ = writeln!(
                foreign_header,
                "  br i1 %is_null, label %zero, label %check_argc"
            );
            let _ = writeln!(foreign_header, "check_argc:");
            let _ = writeln!(foreign_header, "  %c = load i32, ptr @zil_process_argc");
            let _ = writeln!(foreign_header, "  %neg = icmp slt i32 %c, 0");
            let _ = writeln!(foreign_header, "  br i1 %neg, label %zero, label %ok");
            let _ = writeln!(foreign_header, "ok:");
            let _ = writeln!(foreign_header, "  %ext = sext i32 %c to i64");
            let _ = writeln!(foreign_header, "  ret i64 %ext");
            let _ = writeln!(foreign_header, "zero:");
            let _ = writeln!(foreign_header, "  ret i64 0");
            let _ = writeln!(foreign_header, "}}");
            continue;
        }
        if f.symbol == "zil_process_arg_ptr" {
            let _ = writeln!(
                foreign_header,
                "define internal ptr @zil_process_arg_ptr(i64 %idx) {{"
            );
            let _ = writeln!(foreign_header, "entry:");
            let _ = writeln!(foreign_header, "  %argv = load ptr, ptr @zil_process_argv");
            let _ = writeln!(foreign_header, "  %is_null = icmp eq ptr %argv, null");
            let _ = writeln!(
                foreign_header,
                "  br i1 %is_null, label %ret_null, label %check_bounds"
            );
            let _ = writeln!(foreign_header, "check_bounds:");
            let _ = writeln!(foreign_header, "  %c = load i32, ptr @zil_process_argc");
            let _ = writeln!(foreign_header, "  %c64 = sext i32 %c to i64");
            let _ = writeln!(foreign_header, "  %neg = icmp slt i64 %idx, 0");
            let _ = writeln!(
                foreign_header,
                "  br i1 %neg, label %ret_null, label %check_upper"
            );
            let _ = writeln!(foreign_header, "check_upper:");
            let _ = writeln!(foreign_header, "  %in_range = icmp slt i64 %idx, %c64");
            let _ = writeln!(
                foreign_header,
                "  br i1 %in_range, label %load_arg, label %ret_null"
            );
            let _ = writeln!(foreign_header, "load_arg:");
            let _ = writeln!(
                foreign_header,
                "  %slot = getelementptr inbounds ptr, ptr %argv, i64 %idx"
            );
            let _ = writeln!(foreign_header, "  %arg = load ptr, ptr %slot");
            let _ = writeln!(foreign_header, "  ret ptr %arg");
            let _ = writeln!(foreign_header, "ret_null:");
            let _ = writeln!(foreign_header, "  ret ptr null");
            let _ = writeln!(foreign_header, "}}");
            continue;
        }
        let ret = llvm_ty(&module.tys, f.result)?;
        let mut params = Vec::with_capacity(f.params.len());
        for &p in &f.params {
            let t = llvm_ty(&module.tys, p)?;
            if t != "void" {
                params.push(t);
            }
        }
        let _ = writeln!(
            foreign_header,
            "declare {ret} @{}({})",
            sanitize_symbol(&f.symbol),
            params.join(", ")
        );
    }
    if !module.foreigns.is_empty() {
        foreign_header.push('\n');
    }

    let mut unit_of_fn = vec![0usize; fn_count];
    if actual_units > 1 {
        // Assign CGUs deterministically by module key (multi-module) or canonical function
        // symbol (single-module), independent of module count, function count, or import
        // order. Never fall back to global function-index round-robin when mod_count < actual_units.
        let main_mod_key = main_fn
            .as_ref()
            .map(|(id, _, _)| fn_module_key(&module.functions[id.index()].name));
        let main_fn_idx = main_fn.as_ref().map(|(id, _, _)| id.index());
        let mut seen_mods: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for idx in 0..fn_count {
            if reach.fns[idx] {
                seen_mods.insert(fn_module_key(&module.functions[idx].name));
            }
        }
        let worker_buckets = actual_units - 1;
        if seen_mods.len() > 1 {
            for idx in 0..fn_count {
                if reach.fns[idx] {
                    let fn_name = &module.functions[idx].name;
                    let mk = fn_module_key(fn_name);
                    if main_mod_key == Some(mk) && !fn_name.contains("::<") {
                        unit_of_fn[idx] = 0;
                    } else if fn_name.contains("::<") {
                        // Distribute monomorphized generic instantiations across CGUs by
                        // canonical instantiated symbol so all instantiations of a shared
                        // generic helper do not collapse into one hot CGU bucket.
                        unit_of_fn[idx] =
                            1 + ((stable_module_hash(&syms[idx]) as usize) % worker_buckets);
                    } else {
                        unit_of_fn[idx] = 1 + ((stable_module_hash(mk) as usize) % worker_buckets);
                    }
                }
            }
        } else {
            for idx in 0..fn_count {
                if reach.fns[idx] {
                    if main_fn_idx == Some(idx) {
                        unit_of_fn[idx] = 0;
                    } else {
                        unit_of_fn[idx] =
                            1 + ((stable_module_hash(&syms[idx]) as usize) % worker_buckets);
                    }
                }
            }
        }
    }

    let mut unit_fn_lists: Vec<Vec<usize>> = vec![Vec::new(); actual_units];
    for idx in 0..fn_count {
        if reach.fns[idx] {
            unit_fn_lists[unit_of_fn[idx]].push(idx);
        }
    }
    for list in &mut unit_fn_lists {
        list.sort_by(|&a, &b| syms[a].cmp(&syms[b]));
    }

    let mut closure_fn_by_def = std::collections::HashMap::new();
    let mut drop_fn_by_adt = std::collections::HashMap::new();
    for (idx, f) in module.functions.iter().enumerate() {
        if let Some(cid) = f.body.closure {
            closure_fn_by_def.entry(cid).or_insert(idx);
        }
        if let FnRole::Drop(adt) = f.sig.role {
            drop_fn_by_adt.entry(adt).or_insert(idx);
        }
    }

    let header_fp = zil_base::Fingerprint::of(header.as_bytes());
    let runtime_defs_fp = zil_base::Fingerprint::of(runtime_defs.as_bytes());
    let runtime_decls_fp = zil_base::Fingerprint::of(runtime_decls.as_bytes());
    let foreign_header_fp = zil_base::Fingerprint::of(foreign_header.as_bytes());

    Ok(PreparedBodyUnits {
        module,
        is_windows,
        emit_c_main,
        custom_entry,
        actual_units,
        single_exe,
        header,
        runtime_defs,
        runtime_decls,
        foreign_header,
        header_fp,
        runtime_defs_fp,
        runtime_decls_fp,
        foreign_header_fp,
        syms,
        static_syms,
        main_fn,
        reach,
        unit_of_fn,
        unit_fn_lists,
        closure_fn_by_def,
        drop_fn_by_adt,
    })
}

impl<'a> PreparedBodyUnits<'a> {
    /// Emits LLVM 23 IR lazily for a single CGU `unit_idx`.
    pub fn emit_unit_ir(&self, unit_idx: usize) -> Result<String, BodyEmitError> {
        let module = self.module;
        let unit_fns = &self.unit_fn_lists[unit_idx];
        let fn_cfg = FnEmitConfig {
            is_windows: self.is_windows,
            internalize: self.single_exe,
            emit_cancel_clear: self.reach.uses_tasks,
            syms: &self.syms,
            static_syms: &self.static_syms,
        };
        let mut defs_buf = String::with_capacity(4096);
        let mut refs = UnitRefs::default();

        // 1. Emit definitions owned by this unit in canonical symbol order, recording exact references.
        for &idx in unit_fns {
            let func = &module.functions[idx];
            emit_function(
                module,
                FnId::from_index(idx),
                func,
                fn_cfg,
                &mut refs,
                &mut defs_buf,
            )?;
            defs_buf.push('\n');
        }

        // Emit dyn Trait vtables, drop shims, and slot thunks in unit 0.
        if unit_idx == 0 && !module.dyn_impls.is_empty() {
            emit_dyn_vtables(
                module,
                fn_cfg,
                &self.reach.dyn_impls,
                &mut refs,
                &mut defs_buf,
            )?;
        }

        // Emit internal per-type slot destructor thunks referenced by ScopePlace/PoolNew in this CGU.
        if !refs.slot_dtors.is_empty() {
            emit_slot_dtors(module, fn_cfg, &mut refs, &mut defs_buf)?;
        }

        // Emit C `main()` wrapper in unit 0.
        if unit_idx == 0
            && self.emit_c_main
            && let Some((main_id, ref sym, res_ty)) = self.main_fn
        {
            refs.fns.push(main_id.index());
            let ret = llvm_ty(&module.tys, res_ty)?;
            let mut main_extra_defs = String::new();
            defs_buf.push_str(
                "define i32 @main(i32 %argc, ptr %argv) {\nentry:\n  store i32 %argc, ptr @zil_process_argc\n  store ptr %argv, ptr @zil_process_argv\n",
            );
            if let Some(TyKind::ErrorUnion { ok, err }) = module.tys.get(res_ty) {
                let ok_ty = *ok;
                let err_ty = *err;
                let ok_llvm = llvm_ty(&module.tys, ok_ty)?;
                let ret_storage = llvm_storage_ty(&module.tys, res_ty)?;
                let _ = writeln!(defs_buf, "  %r_slot = alloca {ret_storage}");
                let _ = writeln!(defs_buf, "  %r = call {ret} @{sym}()");
                let _ = writeln!(defs_buf, "  store {ret} %r, ptr %r_slot");
                let _ = writeln!(defs_buf, "  %tag = extractvalue {ret} %r, 0");
                defs_buf.push_str("  br i1 %tag, label %ok_bb, label %err_bb\n");
                defs_buf.push_str("ok_bb:\n");
                if ok_llvm == "void" {
                    defs_buf.push_str("  ret i32 0\n");
                } else if ok_llvm == "i32" {
                    let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, 1");
                    if self.custom_entry {
                        defs_buf.push_str("  %ext = sext i32 %v to i64\n");
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %ext)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  ret i32 %v\n");
                    }
                } else if ok_llvm == "i64" {
                    let _ = writeln!(defs_buf, "  %v = extractvalue {ret} %r, 1");
                    if self.custom_entry {
                        defs_buf.push_str(
                            "  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %v)\n",
                        );
                        defs_buf.push_str("  ret i32 0\n");
                    } else {
                        defs_buf.push_str("  %t = trunc i64 %v to i32\n  ret i32 %t\n");
                    }
                } else {
                    defs_buf.push_str("  ret i32 0\n");
                }
                defs_buf.push_str("err_bb:\n");
                let _ = writeln!(
                    defs_buf,
                    "  %err_ptr = getelementptr inbounds {ret_storage}, ptr %r_slot, i32 0, i32 2"
                );
                let empty_body = Body {
                    locals: Vec::new(),
                    blocks: Vec::new(),
                    param_count: 0,
                    result: TyId(0),
                    captures: Vec::new(),
                    closure: None,
                    drop_flags: Vec::new(),
                    param_env: zil_ir::body::ParamEnv::default(),
                };
                {
                    let mut emitter = FnEmitter {
                        module,
                        fn_id: FnId(0),
                        body: &empty_body,
                        is_windows: self.is_windows,
                        emit_cancel_clear: false,
                        syms: &self.syms,
                        static_syms: &self.static_syms,
                        refs: &mut refs,
                        out: &mut defs_buf,
                        entry_allocas: None,
                        extra_defs: String::new(),
                        tmp: 0,
                    };
                    emitter.emit_drop_ptr("%err_ptr", err_ty)?;
                    main_extra_defs = emitter.extra_defs;
                }
                defs_buf.push_str("  ret i32 1\n");
            } else if ret == "void" {
                let _ = writeln!(defs_buf, "  call void @{sym}()");
                defs_buf.push_str("  ret i32 0\n");
            } else if ret == "i32" {
                let _ = writeln!(defs_buf, "  %r = call i32 @{sym}()");
                if self.custom_entry {
                    defs_buf.push_str("  %ext = sext i32 %r to i64\n");
                    defs_buf
                        .push_str("  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %ext)\n");
                    defs_buf.push_str("  ret i32 0\n");
                } else {
                    defs_buf.push_str("  ret i32 %r\n");
                }
            } else if ret == "i64" {
                let _ = writeln!(defs_buf, "  %r = call i64 @{sym}()");
                if self.custom_entry {
                    defs_buf
                        .push_str("  call i32 (ptr, ...) @printf(ptr @__zil_fmt_i64, i64 %r)\n");
                    defs_buf.push_str("  ret i32 0\n");
                } else {
                    defs_buf.push_str("  %t = trunc i64 %r to i32\n  ret i32 %t\n");
                }
            } else if ret == "i1" {
                let _ = writeln!(defs_buf, "  %r = call i1 @{sym}()");
                defs_buf.push_str("  %t = zext i1 %r to i32\n  ret i32 %t\n");
            } else {
                let _ = writeln!(defs_buf, "  %r = call {ret} @{sym}()");
                defs_buf.push_str("  ret i32 0\n");
            }
            defs_buf.push_str("}\n");
            if !main_extra_defs.is_empty() {
                defs_buf.push_str(&main_extra_defs);
            }
        }

        // 2. Assemble unit with minimal referenced statics and minimal cross-unit decls.
        let mut out = String::with_capacity(
            self.header.len()
                + self.runtime_defs.len()
                + self.foreign_header.len()
                + defs_buf.len()
                + 512,
        );
        out.push_str(&self.header);
        if !refs.statics.is_empty() {
            refs.statics
                .sort_by(|&a, &b| self.static_syms[a].cmp(&self.static_syms[b]));
            let mut emitted_static_syms = std::collections::HashSet::new();
            for &sidx in &refs.statics {
                let ssym = &self.static_syms[sidx];
                if emitted_static_syms.insert(ssym.as_str()) {
                    let bytes = &module.statics[sidx];
                    let escaped = escape_llvm_bytes(bytes);
                    let _ = writeln!(
                        out,
                        "@{ssym} = private unnamed_addr constant [{} x i8] c\"{escaped}\", align 1",
                        bytes.len()
                    );
                }
            }
            out.push('\n');
        }
        if unit_idx == 0 {
            out.push_str(&self.runtime_defs);
        } else {
            out.push_str(&self.runtime_decls);
        }
        out.push_str(&self.foreign_header);

        if self.actual_units > 1 {
            refs.fns.sort_by(|&a, &b| self.syms[a].cmp(&self.syms[b]));
            refs.fns.dedup();
            let mut wrote_decl = false;
            for &idx in &refs.fns {
                if self.reach.fns[idx] && self.unit_of_fn[idx] != unit_idx {
                    emit_function_decl(module, &module.functions[idx], &self.syms[idx], &mut out)?;
                    wrote_decl = true;
                }
            }
            if unit_idx != 0 && !refs.dyns.is_empty() {
                refs.dyns.sort_unstable();
                refs.dyns.dedup();
                for &i in &refs.dyns {
                    if !self.reach.dyn_impls[i] {
                        continue;
                    }
                    let n = module.dyn_impls[i].methods.len() + 1;
                    let _ = writeln!(out, "@__zil_vtable_{i} = external constant [{n} x ptr]");
                    wrote_decl = true;
                }
            }
            if wrote_decl {
                out.push('\n');
            }
        }

        out.push_str(&defs_buf);
        refs.tbaa.write_ir(&mut out);
        Ok(out)
    }

    /// Emits LLVM 23 IR for every CGU in parallel.
    pub fn emit_all_units_ir(&self) -> Result<Vec<String>, BodyEmitError> {
        let actual_units = self.actual_units;
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 16)
            .min(actual_units);
        let mut units = Vec::with_capacity(actual_units);
        if workers <= 1 || actual_units <= 2 {
            for unit_idx in 0..actual_units {
                units.push(self.emit_unit_ir(unit_idx)?);
            }
        } else {
            use std::sync::Mutex;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            let next_idx = AtomicUsize::new(0);
            let any_failed = AtomicBool::new(false);
            let slots: Vec<Mutex<Option<Result<String, BodyEmitError>>>> =
                (0..actual_units).map(|_| Mutex::new(None)).collect();
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        loop {
                            if any_failed.load(Ordering::Relaxed) {
                                break;
                            }
                            let unit_idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if unit_idx >= actual_units {
                                break;
                            }
                            let res = self.emit_unit_ir(unit_idx);
                            if res.is_err() {
                                any_failed.store(true, Ordering::Relaxed);
                            }
                            if let Ok(mut guard) = slots[unit_idx].lock() {
                                *guard = Some(res);
                            }
                        }
                    });
                }
            });
            for (unit_idx, slot) in slots.into_iter().enumerate() {
                match slot.into_inner().ok().flatten() {
                    Some(Ok(ir)) => units.push(ir),
                    Some(Err(err)) => return Err(err),
                    None => units.push(self.emit_unit_ir(unit_idx)?),
                }
            }
        }

        Ok(units)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TbaaScalarKind {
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
    fn label(self) -> &'static str {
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

    fn size_align(self) -> (u64, u64) {
        match self {
            Self::Bool | Self::I8 | Self::U8 => (1, 1),
            Self::I16 | Self::U16 | Self::ScopePtrU16 => (2, 2),
            Self::I32 | Self::U32 | Self::F32 | Self::ScopePtrU32 => (4, 4),
            Self::I64 | Self::Isize | Self::U64 | Self::Usize | Self::F64 | Self::Ptr => (8, 8),
        }
    }
}

fn tbaa_scalar_kind(tys: &TyTable, id: TyId) -> Option<TbaaScalarKind> {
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
            if matches!(tys.get(*pointee), Some(TyKind::Slice(_))) {
                None
            } else {
                Some(TbaaScalarKind::Ptr)
            }
        }
        TyKind::ScopePtr { addr, .. } => Some(match addr {
            ScopeAddr::Native => TbaaScalarKind::Ptr,
            ScopeAddr::U32 => TbaaScalarKind::ScopePtrU32,
            ScopeAddr::U16 => TbaaScalarKind::ScopePtrU16,
        }),
        TyKind::FnPtr { .. } => Some(TbaaScalarKind::Ptr),
        TyKind::Unit
        | TyKind::Never
        | TyKind::RawPtr { .. }
        | TyKind::Managed(_)
        | TyKind::Desc(_)
        | TyKind::Opaque(_)
        | TyKind::Dyn { .. }
        | TyKind::OwnedDyn { .. }
        | TyKind::Slice(_)
        | TyKind::Array { .. }
        | TyKind::Tuple(_)
        | TyKind::ErrorUnion { .. }
        | TyKind::Adt { .. }
        | TyKind::Closure { .. }
        | TyKind::Param(_) => None,
    }
}

struct TbaaRecordLayout {
    size: u64,
    align: u64,
    field_tys: Vec<TyId>,
    field_offsets: Vec<u64>,
}

fn align_up_u64(val: u64, align: u64) -> u64 {
    if align <= 1 {
        val
    } else {
        (val + align - 1) & !(align - 1)
    }
}

/// Computes exact x86_64 LLVM struct layout for a TBAA-eligible `AdtKind::Record`.
/// Returns `None` if the type is not an eligible record (for example, enums,
/// interior-mutable types, raw pointers, arrays/slices, or zero-sized fields).
fn tbaa_record_layout(
    tys: &TyTable,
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
    let mut max_align: u64 = 1;
    let mut field_tys = Vec::with_capacity(fields.len());
    let mut field_offsets = Vec::with_capacity(fields.len());
    for f in fields {
        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
        let (fsz, fal) = if let Some(sc) = tbaa_scalar_kind(tys, fty) {
            sc.size_align()
        } else if let Some(sub) = tbaa_record_layout(tys, fty, visiting) {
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

#[derive(Default)]
struct TbaaTable {
    nodes: Vec<String>,
    char_node: Option<u32>,
    scalar_nodes: std::collections::HashMap<TbaaScalarKind, u32>,
    struct_nodes: std::collections::HashMap<TyId, u32>,
    access_tags: std::collections::HashMap<(u32, u32, u64), u32>,
}

impl TbaaTable {
    fn push_node(&mut self, body: String) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(body);
        id
    }

    fn ensure_char_node(&mut self) -> u32 {
        if let Some(id) = self.char_node {
            return id;
        }
        let root = self.push_node("!{!\"ZIL TBAA\"}".to_string());
        let char_id = self.push_node(format!("!{{!\"omnipotent char\", !{root}, i64 0}}"));
        self.char_node = Some(char_id);
        char_id
    }

    fn scalar_node(&mut self, sc: TbaaScalarKind) -> u32 {
        if let Some(&id) = self.scalar_nodes.get(&sc) {
            return id;
        }
        let char_id = self.ensure_char_node();
        let id = self.push_node(format!("!{{!\"{}\", !{char_id}, i64 0}}", sc.label()));
        self.scalar_nodes.insert(sc, id);
        id
    }

    fn struct_node(&mut self, tys: &TyTable, id: TyId) -> Option<u32> {
        if let Some(&nid) = self.struct_nodes.get(&id) {
            return Some(nid);
        }
        let mut visiting = Vec::new();
        let layout = tbaa_record_layout(tys, id, &mut visiting)?;
        let mut entries = Vec::with_capacity(layout.field_tys.len());
        for (&fty, &off) in layout.field_tys.iter().zip(layout.field_offsets.iter()) {
            let fnid = if let Some(sc) = tbaa_scalar_kind(tys, fty) {
                self.scalar_node(sc)
            } else {
                self.struct_node(tys, fty)?
            };
            entries.push((fnid, off));
        }
        let mut body = format!("!{{!\"zil.struct.{}\"", id.0);
        for (fnid, off) in entries {
            let _ = write!(body, ", !{fnid}, i64 {off}");
        }
        body.push('}');
        let nid = self.push_node(body);
        self.struct_nodes.insert(id, nid);
        Some(nid)
    }

    fn access_tag(
        &mut self,
        tys: &TyTable,
        base_struct: TyId,
        scalar: TbaaScalarKind,
        offset: u64,
    ) -> Option<u32> {
        let base_nid = self.struct_node(tys, base_struct)?;
        let scalar_nid = self.scalar_node(scalar);
        let key = (base_nid, scalar_nid, offset);
        if let Some(&tid) = self.access_tags.get(&key) {
            return Some(tid);
        }
        let tid = self.push_node(format!("!{{!{base_nid}, !{scalar_nid}, i64 {offset}}}"));
        self.access_tags.insert(key, tid);
        Some(tid)
    }

    fn write_ir(&self, out: &mut String) {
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
fn ty_disqualifies_noalias(tys: &TyTable, id: TyId, visiting: &mut Vec<TyId>) -> bool {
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
        | TyKind::Managed(_)
        | TyKind::Desc(_)
        | TyKind::Opaque(_)
        | TyKind::Dyn { .. }
        | TyKind::OwnedDyn { .. }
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
fn eligible_noalias_params(module: &Module, func: &Function) -> Vec<bool> {
    let n = func.sig.params.len();
    let mut flags = vec![false; n];
    if func.sig.role != FnRole::Normal
        || func.body.closure.is_some()
        || !func.sig.state_contracts.is_empty()
        || func.name.contains("::")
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
                    | Rvalue::Describe { .. }
                    | Rvalue::FnRef(_)
                    | Rvalue::ForeignFnRef(_)
                    | Rvalue::StaticUtf(_) => return flags,
                    Rvalue::Use(_)
                    | Rvalue::Ref { .. }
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
                | InstructionKind::ScopeExit { .. } => {}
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

#[derive(Default)]
struct UnitRefs {
    fns: Vec<usize>,
    dyns: Vec<usize>,
    statics: Vec<usize>,
    slot_dtors: Vec<TyId>,
    tbaa: TbaaTable,
}

fn fn_module_key(name: &str) -> &str {
    let head = name.split("::").next().unwrap_or(name);
    let base = head.split(".__closure_").next().unwrap_or(head);
    base.rsplit_once('.').map_or("", |(m, _)| m)
}

/// Deterministic 64-bit hash (FNV-1a + Murmur3 fmix64 finalizer) for stable
/// module-to-CGU bucketing independent of total module count or import order.
fn stable_module_hash(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

fn compute_stable_fn_symbols(module: &Module) -> Vec<String> {
    let mut sanitized_names: Vec<String> = Vec::with_capacity(module.functions.len());
    let mut counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(module.functions.len());
    for f in &module.functions {
        let s = sanitize_symbol(&f.name);
        *counts.entry(s.clone()).or_insert(0) += 1;
        sanitized_names.push(s);
    }
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(module.functions.len());
    for s in sanitized_names {
        let total = counts[&s];
        if total == 1 {
            out.push(format!("__zil_fn_{s}"));
        } else {
            let ord = seen.entry(s.clone()).or_insert(0);
            let cur = *ord;
            *ord += 1;
            out.push(format!("__zil_fn_{s}_{cur}"));
        }
    }
    out
}

fn compute_stable_static_symbols(module: &Module) -> Vec<String> {
    module
        .statics
        .iter()
        .map(|bytes| {
            let hex = zil_base::Fingerprint::of(bytes).to_hex();
            format!("__zil_str_{hex}")
        })
        .collect()
}

fn sanitize_symbol(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn escape_llvm_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        let _ = write!(out, "\\{b:02X}");
    }
    out
}

fn llvm_int_ty(i: IntTy) -> &'static str {
    match i {
        IntTy::I8 | IntTy::U8 => "i8",
        IntTy::I16 | IntTy::U16 => "i16",
        IntTy::I32 | IntTy::U32 => "i32",
        IntTy::I64 | IntTy::U64 | IntTy::Isize | IntTy::Usize => "i64",
    }
}

fn is_inline_managed(tys: &TyTable, inner: TyId) -> bool {
    matches!(
        tys.get(inner),
        Some(
            TyKind::Adt { .. } | TyKind::Opaque(OpaqueTy::ByteBuffer | OpaqueTy::OwnedStore { .. })
        )
    )
}

/// Returns `(inner_ty, llvm_ty_str, zero_const_str)` when `adt`/`args` is a
/// niche-zero `Option<T>` (`T^&?`, `T~&?`, `T@?` native/u32/u16; `zil_scope.md §3.3, §4.4, §11`).
fn niche_zero_option(
    tys: &TyTable,
    adt: zil_ir::body::AdtId,
    args: zil_ir::body::ArgsId,
) -> Option<(TyId, &'static str, &'static str)> {
    if !tys.is_option_adt(adt) {
        return None;
    }
    let ga = tys.get_args(args)?;
    let &inner = ga.tys.first()?;
    match tys.get(inner) {
        Some(TyKind::RawPtr { .. })
        | Some(TyKind::ScopePtr {
            addr: ScopeAddr::Native,
            ..
        }) => Some((inner, "ptr", "null")),
        Some(TyKind::ScopePtr {
            addr: ScopeAddr::U32,
            ..
        }) => Some((inner, "i32", "0")),
        Some(TyKind::ScopePtr {
            addr: ScopeAddr::U16,
            ..
        }) => Some((inner, "i16", "0")),
        _ => None,
    }
}

fn llvm_ty(tys: &TyTable, id: TyId) -> Result<String, BodyEmitError> {
    let kind = tys
        .get(id)
        .ok_or_else(|| BodyEmitError::new(format!("missing type {id:?}")))?;
    Ok(match kind {
        TyKind::Unit | TyKind::Never => "void".into(),
        TyKind::Bool => "i1".into(),
        TyKind::Int(i) => llvm_int_ty(*i).into(),
        TyKind::Float(FloatTy::F32) => "float".into(),
        TyKind::Float(FloatTy::F64) => "double".into(),
        TyKind::Ref { pointee, .. } => {
            if matches!(tys.get(*pointee), Some(TyKind::Slice(_))) {
                "{ ptr, i64 }".into()
            } else {
                "ptr".into()
            }
        }
        TyKind::ScopePtr { addr, .. } => match addr {
            ScopeAddr::Native => "ptr".into(),
            ScopeAddr::U32 => "i32".into(),
            ScopeAddr::U16 => "i16".into(),
        },
        TyKind::RawPtr { .. } => "ptr".into(),
        TyKind::Managed(inner) => match tys.get(*inner) {
            Some(TyKind::Adt { .. }) => llvm_storage_ty(tys, *inner)?,
            Some(TyKind::Opaque(OpaqueTy::ByteBuffer | OpaqueTy::OwnedStore { .. })) => {
                "{ ptr, i64, i64 }".into()
            }
            Some(TyKind::OwnedDyn { .. } | TyKind::Dyn { .. }) => "{ ptr, ptr }".into(),
            _ => "ptr".into(),
        },
        TyKind::Dyn { .. } | TyKind::OwnedDyn { .. } => "{ ptr, ptr }".into(),
        TyKind::Opaque(OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. }) => "i64".into(),
        TyKind::Opaque(OpaqueTy::Cell { inner }) => llvm_storage_ty(tys, *inner)?,
        TyKind::Desc(_) | TyKind::FnPtr { .. } | TyKind::Opaque(_) => "ptr".into(),
        TyKind::Slice(_) => "{ ptr, i64 }".into(),
        TyKind::Array { element, length } => {
            let elem = llvm_storage_ty(tys, *element)?;
            format!("[{length} x {elem}]")
        }
        TyKind::Tuple(items) => {
            if items.is_empty() {
                "void".into()
            } else {
                let mut fields = Vec::with_capacity(items.len());
                for &item in items {
                    fields.push(llvm_storage_ty(tys, item)?);
                }
                format!("{{ {} }}", fields.join(", "))
            }
        }
        TyKind::ErrorUnion { ok, err } => {
            let ok_t = llvm_storage_ty(tys, *ok)?;
            let err_t = llvm_storage_ty(tys, *err)?;
            format!("{{ i1, {ok_t}, {err_t} }}")
        }
        TyKind::Adt { adt, args } => {
            if let Some((_, lt, _)) = niche_zero_option(tys, *adt, *args) {
                return Ok(lt.into());
            }
            let def = tys
                .get_adt(*adt)
                .ok_or_else(|| BodyEmitError::new(format!("missing ADT {adt:?}")))?;
            match def.kind {
                AdtKind::Record | AdtKind::Package | AdtKind::Resource => {
                    let fields = def
                        .variants
                        .first()
                        .map(|v| &v.fields)
                        .ok_or_else(|| BodyEmitError::new("ADT has no variant"))?;
                    if fields.is_empty() {
                        "{ i8 }".into()
                    } else {
                        let mut parts = Vec::with_capacity(fields.len());
                        for f in fields {
                            let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                            parts.push(llvm_storage_ty(tys, fty)?);
                        }
                        format!("{{ {} }}", parts.join(", "))
                    }
                }
                AdtKind::Enum => {
                    // Tagged layout: `{ i32, <v0>, <v1>, ... }` so every variant
                    // payload has a statically typed GEP slot without bitcast UB.
                    let mut parts = vec!["i32".to_string()];
                    for v in &def.variants {
                        if v.fields.is_empty() {
                            parts.push("i8".into());
                        } else {
                            let mut vfields = Vec::with_capacity(v.fields.len());
                            for f in &v.fields {
                                let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                                vfields.push(llvm_storage_ty(tys, fty)?);
                            }
                            parts.push(format!("{{ {} }}", vfields.join(", ")));
                        }
                    }
                    format!("{{ {} }}", parts.join(", "))
                }
            }
        }
        TyKind::Closure { def, args } => {
            let cdef = tys
                .closure(*def)
                .ok_or_else(|| BodyEmitError::new(format!("missing closure {def:?}")))?;
            if cdef.captures.is_empty() {
                "{ i8 }".into()
            } else {
                let mut parts = Vec::with_capacity(cdef.captures.len());
                for &cap in &cdef.captures {
                    let cty = tys.subst_lookup(cap, *args).unwrap_or(cap);
                    parts.push(llvm_storage_ty(tys, cty)?);
                }
                format!("{{ {} }}", parts.join(", "))
            }
        }
        TyKind::Param(_) => {
            return Err(BodyEmitError::new(
                "unmonomorphized generic type parameter in body IR",
            ));
        }
    })
}

fn llvm_storage_ty(tys: &TyTable, id: TyId) -> Result<String, BodyEmitError> {
    let t = llvm_ty(tys, id)?;
    if t == "void" { Ok("i8".into()) } else { Ok(t) }
}

struct FnEmitter<'a> {
    module: &'a Module,
    fn_id: FnId,
    body: &'a Body,
    is_windows: bool,
    emit_cancel_clear: bool,
    syms: &'a [String],
    static_syms: &'a [String],
    refs: &'a mut UnitRefs,
    out: &'a mut String,
    entry_allocas: Option<&'a mut String>,
    extra_defs: String,
    tmp: u32,
}

impl<'a> FnEmitter<'a> {
    fn use_fn(&mut self, fid: FnId) -> &'a str {
        self.refs.fns.push(fid.index());
        &self.syms[fid.index()]
    }

    fn use_static(&mut self, idx: usize) -> &'a str {
        self.refs.statics.push(idx);
        &self.static_syms[idx]
    }

    fn use_vtable(&mut self, vt_idx: usize) -> usize {
        self.refs.dyns.push(vt_idx);
        vt_idx
    }

    fn fresh(&mut self) -> String {
        let id = self.tmp;
        self.tmp += 1;
        format!("%t{id}")
    }

    fn alloc_entry(&mut self, storage_ty: &str) -> String {
        let slot = self.fresh();
        if let Some(entry) = &mut self.entry_allocas {
            let _ = writeln!(entry, "  {slot} = alloca {storage_ty}");
        } else {
            let _ = writeln!(self.out, "  {slot} = alloca {storage_ty}");
        }
        slot
    }

    fn tys(&self) -> &'a TyTable {
        &self.module.tys
    }

    fn local_ty(&self, local: Local) -> Result<TyId, BodyEmitError> {
        self.body
            .locals
            .get(local.index())
            .map(|l| l.ty)
            .ok_or_else(|| BodyEmitError::new(format!("unknown local {local:?}")))
    }

    fn step_ty(&self, base: TyId, step: Projection) -> Result<TyId, BodyEmitError> {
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
                Some(TyKind::Array { element, .. } | TyKind::Slice(element)) => Ok(*element),
                _ => Err(BodyEmitError::new("index on non-array/slice")),
            },
            Projection::Deref => match tys.get(base) {
                Some(
                    TyKind::Ref { pointee, .. }
                    | TyKind::ScopePtr { pointee, .. }
                    | TyKind::RawPtr { pointee, .. }
                    | TyKind::Managed(pointee)
                    | TyKind::Desc(pointee),
                ) => Ok(*pointee),
                _ => Err(BodyEmitError::new("deref on non-pointer")),
            },
            Projection::CompactDeref(_) => match tys.get(base) {
                Some(TyKind::ScopePtr { pointee, .. }) => Ok(*pointee),
                _ => Err(BodyEmitError::new("compact deref on non-scope-pointer")),
            },
        }
    }

    fn use_slot_dtor(&mut self, ty: TyId) -> String {
        self.refs.slot_dtors.push(ty);
        format!("__zil_slot_dtor_{}", ty.0)
    }

    /// Loads the aligned base pointer (`field 0` of `%__zil_compact_arena`) from an
    /// arena-bearing local (`ScopeArena`, `&ScopeArena`, `&mut ScopeArena`, `struct @S`, `&S`, `&mut S`).
    fn emit_compact_arena_base(&mut self, arena_local: Local) -> Result<String, BodyEmitError> {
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
                Some(TyKind::Adt { adt, .. }) => {
                    let def = self
                        .tys()
                        .get_adt(adt)
                        .ok_or_else(|| BodyEmitError::new("missing compact struct ADT"))?;
                    let arena_fi = def
                        .variants
                        .first()
                        .and_then(|v| v.fields.len().checked_sub(1))
                        .ok_or_else(|| BodyEmitError::new("compact struct has no arena field"))?;
                    let st_llvm = llvm_storage_ty(self.tys(), pointee)?;
                    let sptr = self.fresh();
                    let _ = writeln!(self.out, "  {sptr} = load ptr, ptr {local_ptr}");
                    let fptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {fptr} = getelementptr inbounds {st_llvm}, ptr {sptr}, i32 0, i32 {arena_fi}"
                    );
                    let h = self.fresh();
                    let _ = writeln!(self.out, "  {h} = load ptr, ptr {fptr}");
                    h
                }
                _ => return Err(BodyEmitError::new("invalid compact arena ref local")),
            },
            Some(TyKind::Adt { adt, .. }) => {
                let def = self
                    .tys()
                    .get_adt(adt)
                    .ok_or_else(|| BodyEmitError::new("missing compact struct ADT"))?;
                let arena_fi = def
                    .variants
                    .first()
                    .and_then(|v| v.fields.len().checked_sub(1))
                    .ok_or_else(|| BodyEmitError::new("compact struct has no arena field"))?;
                let st_llvm = llvm_storage_ty(self.tys(), local_ty)?;
                let fptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {fptr} = getelementptr inbounds {st_llvm}, ptr {local_ptr}, i32 0, i32 {arena_fi}"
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
    fn emit_place_ptr(&mut self, place: &Place) -> Result<(String, TyId), BodyEmitError> {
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
                let mut fields = Vec::with_capacity(cdef.captures.len());
                for &ct in &cdef.captures {
                    fields.push(llvm_storage_ty(self.tys(), ct)?);
                }
                let env_ty = if fields.is_empty() {
                    "{ i8 }".to_string()
                } else {
                    format!("{{ {} }}", fields.join(", "))
                };
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {gep} = getelementptr inbounds {env_ty}, ptr %__env, i32 0, i32 {i}"
                );
                gep
            }
        };

        for step in &place.projections {
            let base_llvm = llvm_storage_ty(self.tys(), ty)?;
            match *step {
                Projection::Deref => {
                    let is_transparent = match self.tys().get(ty) {
                        Some(TyKind::Ref { pointee, .. }) => {
                            matches!(self.tys().get(*pointee), Some(TyKind::Slice(_)))
                        }
                        Some(TyKind::Managed(pointee)) => is_inline_managed(self.tys(), *pointee),
                        _ => false,
                    };
                    if is_transparent {
                        // Inline Managed or slice ref already resides at `ptr`.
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
                        AdtKind::Record | AdtKind::Package | AdtKind::Resource => {
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {}",
                                field.0
                            );
                            ptr = gep;
                        }
                        AdtKind::Enum => {
                            let v_slot = variant.0 + 1;
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {v_slot}, i32 {}",
                                field.0
                            );
                            ptr = gep;
                        }
                    }
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::TupleField(i) => {
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {i}"
                    );
                    ptr = gep;
                    ty = self.step_ty(ty, *step)?;
                }
                Projection::ErrorArm(ok) => {
                    let slot = if ok { 1 } else { 2 };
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
                    let elem_llvm = llvm_storage_ty(self.tys(), elem_ty)?;
                    if matches!(self.tys().get(ty), Some(TyKind::Slice(_))) {
                        let data_ptr_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_ptr_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {ptr}, i32 0, i32 0"
                        );
                        let data_ptr = self.fresh();
                        let _ = writeln!(self.out, "  {data_ptr} = load ptr, ptr {data_ptr_slot}");
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {elem_llvm}, ptr {data_ptr}, i64 {idx}"
                        );
                        ptr = gep;
                    } else {
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i64 0, i64 {idx}"
                        );
                        ptr = gep;
                    }
                    ty = elem_ty;
                }
                Projection::Index(idx_local) => {
                    let elem_ty = self.step_ty(ty, *step)?;
                    let elem_llvm = llvm_storage_ty(self.tys(), elem_ty)?;
                    let idx_val = self.fresh();
                    let _ = writeln!(self.out, "  {idx_val} = load i64, ptr %l{}", idx_local.0);
                    let tid = self.tmp;
                    self.tmp += 1;
                    let l_ok = format!("idx_ok_{tid}");
                    let l_oob = format!("idx_oob_{tid}");
                    if matches!(self.tys().get(ty), Some(TyKind::Slice(_))) {
                        let len_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {ptr}, i32 0, i32 1"
                        );
                        let len_val = self.fresh();
                        let _ = writeln!(self.out, "  {len_val} = load i64, ptr {len_slot}");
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
                        let _ = writeln!(self.out, "  call void @abort()");
                        let _ = writeln!(self.out, "  unreachable");
                        let _ = writeln!(self.out, "{l_ok}:");
                        let data_ptr_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_ptr_slot} = getelementptr inbounds {{ ptr, i64 }}, ptr {ptr}, i32 0, i32 0"
                        );
                        let data_ptr = self.fresh();
                        let _ = writeln!(self.out, "  {data_ptr} = load ptr, ptr {data_ptr_slot}");
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {elem_llvm}, ptr {data_ptr}, i64 {idx_val}"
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
                            let _ = writeln!(self.out, "  call void @abort()");
                            let _ = writeln!(self.out, "  unreachable");
                            let _ = writeln!(self.out, "{l_ok}:");
                        }
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i64 0, i64 {idx_val}"
                        );
                        ptr = gep;
                    }
                    ty = elem_ty;
                }
            }
        }
        Ok((ptr, ty))
    }

    fn place_tbaa_tag(&mut self, place: &Place) -> Option<u32> {
        let mut ty = match place.root {
            PlaceRoot::Local(l) => self.local_ty(l).ok()?,
            PlaceRoot::Capture(i) => *self.body.captures.get(i as usize)?,
        };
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
                    if let Some(layout) = tbaa_record_layout(self.tys(), ty, &mut visiting)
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
            .access_tag(&self.module.tys, base_ty, scalar, total_off)
    }

    fn emit_operand(
        &mut self,
        op: &Operand,
    ) -> Result<(String, String, Option<TyId>), BodyEmitError> {
        match op {
            Operand::Copy(p) | Operand::Move(p) => {
                let (ptr, ty) = self.emit_place_ptr(p)?;
                let lt = llvm_ty(self.tys(), ty)?;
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
                    let lt = llvm_int_ty(*ty);
                    let val = match ty {
                        IntTy::I8 => (*bits as i8).to_string(),
                        IntTy::I16 => (*bits as i16).to_string(),
                        IntTy::I32 => (*bits as i32).to_string(),
                        IntTy::I64 | IntTy::Isize => (*bits as i64).to_string(),
                        IntTy::U8 => (*bits as u8).to_string(),
                        IntTy::U16 => (*bits as u16).to_string(),
                        IntTy::U32 => (*bits as u32).to_string(),
                        IntTy::U64 | IntTy::Usize => (*bits as u64).to_string(),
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

    fn emit_instruction(&mut self, kind: &InstructionKind) -> Result<(), BodyEmitError> {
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
                let lt = llvm_ty(self.tys(), p_ty)?;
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
                let lt = llvm_ty(self.tys(), l_ty)?;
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
            | InstructionKind::RegisterDefer { .. } => Ok(()),
        }
    }

    fn emit_drop_ptr(&mut self, ptr: &str, ty: TyId) -> Result<(), BodyEmitError> {
        self.emit_cleanup_ptr(ptr, ty, false)
    }

    fn emit_abandon_ptr(&mut self, ptr: &str, ty: TyId) -> Result<(), BodyEmitError> {
        self.emit_cleanup_ptr(ptr, ty, true)
    }

    fn emit_cleanup_ptr(
        &mut self,
        ptr: &str,
        ty: TyId,
        abandon_mode: bool,
    ) -> Result<(), BodyEmitError> {
        let Some(kind) = self.tys().get(ty).cloned() else {
            return Ok(());
        };
        match kind {
            TyKind::Managed(inner) => {
                let inline = is_inline_managed(self.tys(), inner);
                let handle = if inline {
                    ptr.to_string()
                } else {
                    let h = self.fresh();
                    let _ = writeln!(self.out, "  {h} = load ptr, ptr {ptr}");
                    h
                };
                match self.tys().get(inner).cloned() {
                    Some(TyKind::Adt { adt, .. }) => {
                        if abandon_mode && let Some(abandon_fn_id) = self.module.abandon_fn(adt) {
                            let sym = self.use_fn(abandon_fn_id);
                            let _ = writeln!(self.out, "  call void @{sym}(ptr {handle})");
                        } else if let Some(drop_fn_id) = self.module.drop_fn(adt) {
                            let sym = self.use_fn(drop_fn_id);
                            let _ = writeln!(self.out, "  call void @{sym}(ptr {handle})");
                        }
                    }
                    Some(TyKind::Opaque(OpaqueTy::ByteBuffer)) => {
                        let data_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {handle}, i32 0, i32 0"
                        );
                        let data = self.fresh();
                        let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                        let _ = writeln!(self.out, "  call void @free(ptr {data})");
                    }
                    Some(TyKind::Opaque(OpaqueTy::OwnedStore { element: elem })) => {
                        let data_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {handle}, i32 0, i32 0"
                        );
                        let data = self.fresh();
                        let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                        let len_slot = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {handle}, i32 0, i32 1"
                        );
                        let len = self.fresh();
                        let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                        let elem_llvm = llvm_storage_ty(self.tys(), elem)?;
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
                        self.emit_cleanup_ptr(&elem_ptr, elem, abandon_mode)?;
                        let next = self.fresh();
                        let _ = writeln!(self.out, "  {next} = add i64 {cur}, 1");
                        let _ = writeln!(self.out, "  store i64 {next}, ptr {idx_slot}");
                        let _ = writeln!(self.out, "  br label %{hl}");
                        let _ = writeln!(self.out, "{dl}:");
                        let _ = writeln!(self.out, "  call void @free(ptr {data})");
                    }
                    Some(TyKind::Opaque(OpaqueTy::Mutex { payload: elem })) => {
                        if !self.is_windows {
                            let rc = self.fresh();
                            let ok = self.fresh();
                            let tid = self.tmp;
                            self.tmp += 1;
                            let l_ok = format!("md_ok_{tid}");
                            let l_ab = format!("md_ab_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {rc} = call i32 @pthread_mutex_destroy(ptr {handle})"
                            );
                            let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                            let _ =
                                writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                            let _ = writeln!(self.out, "{l_ab}:");
                            let _ = writeln!(self.out, "  call void @abort()");
                            let _ = writeln!(self.out, "  unreachable");
                            let _ = writeln!(self.out, "{l_ok}:");
                        }
                        let pay_ptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {pay_ptr} = getelementptr inbounds i8, ptr {handle}, i64 64"
                        );
                        self.emit_cleanup_ptr(&pay_ptr, elem, abandon_mode)?;
                    }
                    Some(TyKind::Opaque(OpaqueTy::MutexGuard { .. })) => {
                        if self.is_windows {
                            let _ = writeln!(
                                self.out,
                                "  call void @ReleaseSRWLockExclusive(ptr {handle})"
                            );
                        } else {
                            let rc = self.fresh();
                            let ok = self.fresh();
                            let tid = self.tmp;
                            self.tmp += 1;
                            let l_ok = format!("mgu_ok_{tid}");
                            let l_ab = format!("mgu_ab_{tid}");
                            let _ = writeln!(
                                self.out,
                                "  {rc} = call i32 @pthread_mutex_unlock(ptr {handle})"
                            );
                            let _ = writeln!(self.out, "  {ok} = icmp eq i32 {rc}, 0");
                            let _ =
                                writeln!(self.out, "  br i1 {ok}, label %{l_ok}, label %{l_ab}");
                            let _ = writeln!(self.out, "{l_ab}:");
                            let _ = writeln!(self.out, "  call void @abort()");
                            let _ = writeln!(self.out, "  unreachable");
                            let _ = writeln!(self.out, "{l_ok}:");
                        }
                        return Ok(());
                    }
                    Some(TyKind::Opaque(OpaqueTy::Task { .. })) => {
                        let _ =
                            writeln!(self.out, "  call void @__zil_task_drop_frame(ptr {handle})");
                        return Ok(());
                    }
                    Some(TyKind::Opaque(OpaqueTy::Registration { .. })) => {
                        let _ =
                            writeln!(self.out, "  call void @__zil_reg_drop_frame(ptr {handle})");
                        return Ok(());
                    }
                    Some(TyKind::Opaque(OpaqueTy::AsyncRegistration { .. })) => {
                        let _ =
                            writeln!(self.out, "  call void @__zil_areg_drop_frame(ptr {handle})");
                        return Ok(());
                    }
                    Some(TyKind::OwnedDyn { .. }) => {
                        self.emit_owned_dyn_drop(ptr);
                        return Ok(());
                    }
                    Some(
                        TyKind::Unit
                        | TyKind::Bool
                        | TyKind::Never
                        | TyKind::Int(_)
                        | TyKind::Float(_)
                        | TyKind::Tuple(_)
                        | TyKind::Array { .. }
                        | TyKind::Slice(_)
                        | TyKind::Ref { .. }
                        | TyKind::ScopePtr { .. }
                        | TyKind::RawPtr { .. }
                        | TyKind::Managed(_)
                        | TyKind::Desc(_)
                        | TyKind::ErrorUnion { .. }
                        | TyKind::FnPtr { .. }
                        | TyKind::Closure { .. }
                        | TyKind::Dyn { .. }
                        | TyKind::Param(_)
                        | TyKind::Opaque(
                            OpaqueTy::SyncCell { .. }
                            | OpaqueTy::ForeignHandle
                            | OpaqueTy::CWideString
                            | OpaqueTy::CVoid
                            | OpaqueTy::ForeignCallback { .. }
                            | OpaqueTy::ScopeArena { .. }
                            | OpaqueTy::Pool { .. }
                            | OpaqueTy::PoolKey { .. }
                            | OpaqueTy::Cell { .. },
                        ),
                    )
                    | None => {}
                }
                if !inline {
                    let _ = writeln!(self.out, "  call void @free(ptr {handle})");
                }
                Ok(())
            }
            TyKind::Adt { adt, args } => {
                let Some(def) = self.tys().get_adt(adt) else {
                    return Ok(());
                };
                // `zil_scope.md §5.1`: custom `impl Linear` calls `abandon(self)` by value and
                // does NOT auto-forward fields (custom `abandon` handles its own fields).
                if abandon_mode && let Some(abandon_fn_id) = self.module.abandon_fn(adt) {
                    let sym = self.use_fn(abandon_fn_id);
                    let lt = llvm_ty(self.tys(), ty)?;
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
                    AdtKind::Package | AdtKind::Record => {
                        // Run user `impl Drop` FIRST while all fields and any `__scope_arena`
                        // slots are still alive (`zil_scope.md §9`), then drop fields in
                        // declaration order (so `__scope_arena` drops LAST).
                        if let Some(drop_fn_id) = self.module.drop_fn(adt) {
                            let sym = self.use_fn(drop_fn_id);
                            let _ = writeln!(self.out, "  call void @{sym}(ptr {ptr})");
                        }
                        let base_llvm = llvm_storage_ty(self.tys(), ty)?;
                        if let Some(v) = def.variants.first() {
                            for (fi, f) in v.fields.iter().enumerate() {
                                let fty = self.tys().subst_lookup(f.ty, args).unwrap_or(f.ty);
                                let gep = self.fresh();
                                let _ = writeln!(
                                    self.out,
                                    "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {fi}"
                                );
                                self.emit_cleanup_ptr(&gep, fty, abandon_mode)?;
                            }
                        }
                        Ok(())
                    }
                    AdtKind::Enum => {
                        let base_llvm = llvm_storage_ty(self.tys(), ty)?;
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
                            let mut v_parts = Vec::with_capacity(ftys.len());
                            for &fty in &ftys {
                                v_parts.push(llvm_storage_ty(self.tys(), fty)?);
                            }
                            let v_llvm = format!("{{ {} }}", v_parts.join(", "));
                            let vp = self.fresh();
                            let saved_len = self.out.len();
                            let mut any_drop = false;
                            for (fi, fty) in ftys.into_iter().enumerate() {
                                let fgep = self.fresh();
                                let f_saved = self.out.len();
                                let res = self.emit_cleanup_ptr(&fgep, fty, abandon_mode);
                                let f_ir = self.out.split_off(f_saved);
                                res?;
                                if !f_ir.is_empty() {
                                    any_drop = true;
                                    let _ = writeln!(
                                        self.out,
                                        "  {fgep} = getelementptr inbounds {v_llvm}, ptr {vp}, i32 0, i32 {fi}"
                                    );
                                    self.out.push_str(&f_ir);
                                }
                            }
                            let v_ir = self.out.split_off(saved_len);
                            if any_drop {
                                let mut full_v_ir = String::new();
                                let _ = writeln!(
                                    full_v_ir,
                                    "  {vp} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {}",
                                    1 + vi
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
                    AdtKind::Resource => Ok(()),
                }
            }
            TyKind::Tuple(elems) => {
                let base_llvm = llvm_storage_ty(self.tys(), ty)?;
                for (i, ety) in elems.into_iter().enumerate().rev() {
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {i}"
                    );
                    self.emit_cleanup_ptr(&gep, ety, abandon_mode)?;
                }
                Ok(())
            }
            TyKind::Array { element, length } => {
                if self.tys().needs_cleanup(element, &ParamEnv::default()) && length > 0 {
                    let elem_llvm = llvm_storage_ty(self.tys(), element)?;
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
                let base_llvm = llvm_storage_ty(self.tys(), ty)?;
                for (i, &cty) in cdef.captures.iter().enumerate() {
                    let fty = self.tys().subst_lookup(cty, args).unwrap_or(cty);
                    let gep = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {gep} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 {i}"
                    );
                    self.emit_cleanup_ptr(&gep, fty, abandon_mode)?;
                }
                Ok(())
            }
            TyKind::ErrorUnion { ok, err } => {
                let base_llvm = llvm_storage_ty(self.tys(), ty)?;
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
                    "  {ok_ptr} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 1"
                );
                self.emit_cleanup_ptr(&ok_ptr, ok, abandon_mode)?;
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{el}:");
                let err_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {err_ptr} = getelementptr inbounds {base_llvm}, ptr {ptr}, i32 0, i32 2"
                );
                self.emit_cleanup_ptr(&err_ptr, err, abandon_mode)?;
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            TyKind::Opaque(OpaqueTy::MutexGuard { .. }) => {
                let handle = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {ptr}");
                if self.is_windows {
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
                    let _ = writeln!(self.out, "  call void @abort()");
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
            TyKind::Opaque(OpaqueTy::Cell { inner }) => {
                self.emit_cleanup_ptr(ptr, inner, abandon_mode)
            }
            TyKind::OwnedDyn { .. } => {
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
            | TyKind::Desc(_)
            | TyKind::FnPtr { .. }
            | TyKind::Dyn { .. }
            | TyKind::Param(_)
            | TyKind::Opaque(_) => Ok(()),
        }
    }

    fn emit_owned_dyn_drop(&mut self, ptr: &str) {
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

    fn emit_assign(&mut self, dest: &Place, value: &Rvalue) -> Result<(), BodyEmitError> {
        let (d_ptr, d_ty) = self.emit_place_ptr(dest)?;
        let d_llvm = llvm_ty(self.tys(), d_ty)?;
        match value {
            Rvalue::Use(op) => {
                let (v, lt, _) = self.emit_operand(op)?;
                if lt != "void" && d_llvm != "void" {
                    if let Some(tag) = self.place_tbaa_tag(dest) {
                        let _ =
                            writeln!(self.out, "  store {d_llvm} {v}, ptr {d_ptr}, !tbaa !{tag}");
                    } else {
                        let _ = writeln!(self.out, "  store {d_llvm} {v}, ptr {d_ptr}");
                    }
                }
                Ok(())
            }
            Rvalue::Ref { place, .. } => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                if matches!(self.tys().get(p_ty), Some(TyKind::Slice(_))) {
                    let fat = self.fresh();
                    let _ = writeln!(self.out, "  {fat} = load {{ ptr, i64 }}, ptr {p_ptr}");
                    let _ = writeln!(self.out, "  store {{ ptr, i64 }} {fat}, ptr {d_ptr}");
                } else {
                    let _ = writeln!(self.out, "  store ptr {p_ptr}, ptr {d_ptr}");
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
                        let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                        (dp, len, *element)
                    }
                    _ => return Err(BodyEmitError::new("SliceRef on non-array/slice")),
                };
                let start_v = match start {
                    Some(op) => self.emit_operand(op)?.0,
                    None => "0".into(),
                };
                let end_v = match end {
                    Some(op) => self.emit_operand(op)?.0,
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
                let _ = writeln!(self.out, "  call void @abort()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{l_ok}:");
                let elem_llvm = llvm_storage_ty(self.tys(), elem_ty)?;
                let new_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {new_ptr} = getelementptr inbounds {elem_llvm}, ptr {base_data}, i64 {start_v}"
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
                let to_lt = llvm_ty(self.tys(), *to)?;
                if from_lt == to_lt {
                    let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                } else if from_lt == "{ ptr, i64 }" && to_lt == "ptr" {
                    let data = self.fresh();
                    let _ = writeln!(self.out, "  {data} = extractvalue {{ ptr, i64 }} {v}, 0");
                    let _ = writeln!(self.out, "  store ptr {data}, ptr {d_ptr}");
                } else if from_lt == "ptr" && to_lt == "i64" {
                    let addr = self.fresh();
                    let _ = writeln!(self.out, "  {addr} = ptrtoint ptr {v} to i64");
                    let _ = writeln!(self.out, "  store i64 {addr}, ptr {d_ptr}");
                } else {
                    return Err(BodyEmitError::new(format!(
                        "unsupported PtrCast from {from_lt} to {to_lt}"
                    )));
                }
                Ok(())
            }
            Rvalue::PtrAdd { ptr, count } => {
                let (p_val, _, p_ty) = self.emit_operand(ptr)?;
                let (c_val, _, _) = self.emit_operand(count)?;
                let pointee = match p_ty.and_then(|t| self.tys().get(t)) {
                    Some(TyKind::RawPtr { pointee, .. }) => *pointee,
                    _ => return Err(BodyEmitError::new("PtrAdd on non-raw-pointer")),
                };
                let elem_llvm = llvm_storage_ty(self.tys(), pointee)?;
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {res} = getelementptr {elem_llvm}, ptr {p_val}, i64 {c_val}"
                );
                let _ = writeln!(self.out, "  store ptr {res}, ptr {d_ptr}");
                Ok(())
            }
            Rvalue::Describe { place } => {
                let (p_ptr, p_ty) = self.emit_place_ptr(place)?;
                let inline = matches!(
                    self.tys().get(p_ty),
                    Some(TyKind::Managed(inner)) if is_inline_managed(self.tys(), *inner)
                );
                if inline {
                    let _ = writeln!(self.out, "  store ptr {p_ptr}, ptr {d_ptr}");
                } else {
                    let handle = self.fresh();
                    let _ = writeln!(self.out, "  {handle} = load ptr, ptr {p_ptr}");
                    let _ = writeln!(self.out, "  store ptr {handle}, ptr {d_ptr}");
                }
                Ok(())
            }
            Rvalue::Aggregate { kind, operands } => {
                if d_llvm == "void" {
                    return Ok(());
                }
                match kind {
                    AggregateKind::Tuple | AggregateKind::Closure { .. } => {
                        for (i, op) in operands.iter().enumerate() {
                            let (v, lt, _) = self.emit_operand(op)?;
                            let gep = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {i}"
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
                            AdtKind::Record | AdtKind::Package | AdtKind::Resource => {
                                for (i, op) in operands.iter().enumerate() {
                                    let (v, lt, _) = self.emit_operand(op)?;
                                    let gep = self.fresh();
                                    let _ = writeln!(
                                        self.out,
                                        "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {i}"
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
                                let v_slot = variant.0 + 1;
                                for (i, op) in operands.iter().enumerate() {
                                    let (v, lt, _) = self.emit_operand(op)?;
                                    let gep = self.fresh();
                                    let _ = writeln!(
                                        self.out,
                                        "  {gep} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 {v_slot}, i32 {i}"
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
                let slot = if *ok { 1 } else { 2 };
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
                let (v, lt, _) = self.emit_operand(operand)?;
                let res = self.fresh();
                match op {
                    UnOp::Not => {
                        let _ = writeln!(self.out, "  {res} = xor {lt} {v}, -1");
                    }
                    UnOp::Neg | UnOp::WrappingNeg => {
                        if lt == "float" || lt == "double" {
                            let _ = writeln!(self.out, "  {res} = fneg {lt} {v}");
                        } else {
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
                let signed = match lhs {
                    Operand::Const(ConstValue::Int { ty, .. }) => ty.signed(),
                    Operand::Copy(_)
                    | Operand::Move(_)
                    | Operand::Const(_)
                    | Operand::Pooled(_) => l_ty
                        .and_then(|t| self.tys().get(t))
                        .is_some_and(|k| matches!(k, TyKind::Int(i) if i.signed())),
                };
                let is_float = lt == "float" || lt == "double";
                let res = self.fresh();
                let instr = match op {
                    BinOp::Add | BinOp::WrappingAdd => {
                        if is_float {
                            "fadd"
                        } else {
                            "add"
                        }
                    }
                    BinOp::Sub | BinOp::WrappingSub => {
                        if is_float {
                            "fsub"
                        } else {
                            "sub"
                        }
                    }
                    BinOp::Mul | BinOp::WrappingMul => {
                        if is_float {
                            "fmul"
                        } else {
                            "mul"
                        }
                    }
                    BinOp::Div => {
                        if is_float {
                            "fdiv"
                        } else if signed {
                            "sdiv"
                        } else {
                            "udiv"
                        }
                    }
                    BinOp::Rem => {
                        if is_float {
                            "frem"
                        } else if signed {
                            "srem"
                        } else {
                            "urem"
                        }
                    }
                    BinOp::BitAnd => "and",
                    BinOp::BitOr => "or",
                    BinOp::BitXor => "xor",
                    BinOp::Shl => "shl",
                    BinOp::Shr => {
                        if signed {
                            "ashr"
                        } else {
                            "lshr"
                        }
                    }
                    BinOp::Eq => {
                        if is_float {
                            "fcmp oeq"
                        } else {
                            "icmp eq"
                        }
                    }
                    BinOp::Ne => {
                        if is_float {
                            "fcmp one"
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
                let to_lt = llvm_ty(self.tys(), *to)?;
                if from_lt == to_lt {
                    let _ = writeln!(self.out, "  store {to_lt} {v}, ptr {d_ptr}");
                    return Ok(());
                }
                let res = self.fresh();
                let from_int = match operand {
                    Operand::Const(ConstValue::Int { ty, .. }) => Some(*ty),
                    Operand::Copy(_)
                    | Operand::Move(_)
                    | Operand::Const(_)
                    | Operand::Pooled(_) => from_ty.and_then(|t| match self.tys().get(t) {
                        Some(TyKind::Int(i)) => Some(*i),
                        _ => None,
                    }),
                };
                let from_float = match operand {
                    Operand::Const(ConstValue::Float { ty, .. }) => Some(*ty),
                    Operand::Copy(_)
                    | Operand::Move(_)
                    | Operand::Const(_)
                    | Operand::Pooled(_) => from_ty.and_then(|t| {
                        if let Some(TyKind::Float(f)) = self.tys().get(t) {
                            Some(*f)
                        } else {
                            None
                        }
                    }),
                };
                let to_kind = self.tys().get(*to);
                let cast = match (from_int, from_float, to_kind) {
                    (Some(a), _, Some(TyKind::Int(b))) => {
                        let ab = a.bits(64);
                        let bb = b.bits(64);
                        if ab < bb {
                            if a.signed() { "sext" } else { "zext" }
                        } else {
                            "trunc"
                        }
                    }
                    (Some(a), _, Some(TyKind::Float(_))) => {
                        if a.signed() {
                            "sitofp"
                        } else {
                            "uitofp"
                        }
                    }
                    (_, Some(_), Some(TyKind::Int(b))) => {
                        if b.signed() {
                            "fptosi"
                        } else {
                            "fptoui"
                        }
                    }
                    (_, Some(FloatTy::F32), Some(TyKind::Float(FloatTy::F64))) => "fpext",
                    (_, Some(FloatTy::F64), Some(TyKind::Float(FloatTy::F32))) => "fptrunc",
                    _ => "bitcast",
                };
                let _ = writeln!(self.out, "  {res} = {cast} {from_lt} {v} to {to_lt}");
                let _ = writeln!(self.out, "  store {to_lt} {res}, ptr {d_ptr}");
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
                let p_llvm = llvm_storage_ty(self.tys(), p_ty)?;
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
                let p_llvm = llvm_storage_ty(self.tys(), p_ty)?;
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
                match self.tys().get(p_ty) {
                    Some(TyKind::Array { length, .. }) => {
                        let _ = writeln!(self.out, "  store i64 {length}, ptr {d_ptr}");
                    }
                    Some(TyKind::Slice(_)) => {
                        let len_ptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {len_ptr} = getelementptr inbounds {{ ptr, i64 }}, ptr {p_ptr}, i32 0, i32 1"
                        );
                        let len = self.fresh();
                        let _ = writeln!(self.out, "  {len} = load i64, ptr {len_ptr}");
                        let _ = writeln!(self.out, "  store i64 {len}, ptr {d_ptr}");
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

    fn emit_terminator(&mut self, term: &Terminator) -> Result<(), BodyEmitError> {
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
                if self.emit_cancel_clear {
                    self.out
                        .push_str("  store i1 false, ptr @__zil_task_cancel_trap\n");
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
                let (d_ptr, d_ty) = self.emit_place_ptr(dest)?;
                let d_llvm = llvm_ty(self.tys(), d_ty)?;
                let was_closing_slot = if cancel.is_some() {
                    let pre_slot = self.fresh();
                    let pre_ct = self.fresh();
                    let pre_has = self.fresh();
                    let pre_chk = format!("cc_pre_{}", self.tmp);
                    let pre_done = format!("cc_predone_{}", self.tmp);
                    self.tmp += 1;
                    let pre_stp = self.fresh();
                    let pre_st = self.fresh();
                    let pre_is = self.fresh();
                    let _ = writeln!(self.out, "  {pre_slot} = alloca i1");
                    let _ = writeln!(self.out, "  store i1 0, ptr {pre_slot}");
                    let _ = writeln!(self.out, "  {pre_ct} = load ptr, ptr @__zil_current_task");
                    let _ = writeln!(self.out, "  {pre_has} = icmp ne ptr {pre_ct}, null");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {pre_has}, label %{pre_chk}, label %{pre_done}"
                    );
                    let _ = writeln!(self.out, "{pre_chk}:");
                    let _ = writeln!(
                        self.out,
                        "  {pre_stp} = getelementptr inbounds %__zil_task_hdr, ptr {pre_ct}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  {pre_st} = load i32, ptr {pre_stp}");
                    let _ = writeln!(self.out, "  {pre_is} = icmp eq i32 {pre_st}, 4");
                    let _ = writeln!(self.out, "  store i1 {pre_is}, ptr {pre_slot}");
                    let _ = writeln!(self.out, "  br label %{pre_done}");
                    let _ = writeln!(self.out, "{pre_done}:");
                    Some(pre_slot)
                } else {
                    None
                };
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
                        let mut arg_strs = Vec::new();
                        for a in args {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                arg_strs.push(format!("{lt} {v}"));
                            }
                        }
                        let sym = sanitize_symbol(&self.module.foreigns[fid.index()].symbol);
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
                    Callee::Indirect(op) => {
                        let (fptr, _, _) = self.emit_operand(op)?;
                        let mut arg_strs = Vec::new();
                        for a in args {
                            let (v, lt, _) = self.emit_operand(a)?;
                            if lt != "void" {
                                arg_strs.push(format!("{lt} {v}"));
                            }
                        }
                        if d_llvm == "void" {
                            let _ =
                                writeln!(self.out, "  call void {fptr}({})", arg_strs.join(", "));
                        } else {
                            let r = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {r} = call {d_llvm} {fptr}({})",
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
                        let slot_idx = (*slot as u64) + 1;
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
                if let Some(cancel_bb) = cancel {
                    let was_cl = self.fresh();
                    let ct = self.fresh();
                    let has_ct = self.fresh();
                    let not_pre = self.fresh();
                    let can_chk = self.fresh();
                    let chk_lbl = format!("cc_chk_{}", self.tmp);
                    self.tmp += 1;
                    let cst_p = self.fresh();
                    let cst = self.fresh();
                    let is_canc = self.fresh();
                    let pre_slot = was_closing_slot.as_deref().unwrap();
                    let _ = writeln!(self.out, "  {was_cl} = load i1, ptr {pre_slot}");
                    let _ = writeln!(self.out, "  {not_pre} = xor i1 {was_cl}, true");
                    let _ = writeln!(self.out, "  {ct} = load ptr, ptr @__zil_current_task");
                    let _ = writeln!(self.out, "  {has_ct} = icmp ne ptr {ct}, null");
                    let _ = writeln!(self.out, "  {can_chk} = and i1 {not_pre}, {has_ct}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {can_chk}, label %{chk_lbl}, label %bb{}",
                        target.0
                    );
                    let _ = writeln!(self.out, "{chk_lbl}:");
                    let _ = writeln!(
                        self.out,
                        "  {cst_p} = getelementptr inbounds %__zil_task_hdr, ptr {ct}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  {cst} = load i32, ptr {cst_p}");
                    let _ = writeln!(self.out, "  {is_canc} = icmp eq i32 {cst}, 4");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_canc}, label %bb{}, label %bb{}",
                        cancel_bb.0, target.0
                    );
                } else {
                    let _ = writeln!(self.out, "  br label %bb{}", target.0);
                }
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
                let _ = writeln!(
                    self.out,
                    "{fail_label}:\n  call void @abort()\n  unreachable"
                );
                Ok(())
            }
            Terminator::Unreachable => {
                self.out.push_str("  unreachable\n");
                Ok(())
            }
            Terminator::Trap(TrapKind::Cancel) => {
                self.out
                    .push_str("  store i1 true, ptr @__zil_task_cancel_trap\n");
                let ret_llvm = llvm_ty(self.tys(), self.body.result)?;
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
                self.out.push_str("  call void @abort()\n  unreachable\n");
                Ok(())
            }
        }
    }

    fn emit_intrinsic(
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
                    let st = llvm_storage_ty(self.tys(), val_ty)?;
                    let sz_p = self.fresh();
                    let sz_i = self.fresh();
                    let al_p = self.fresh();
                    let al_i = self.fresh();
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr {st}, ptr null, i32 1");
                    let _ = writeln!(self.out, "  {sz_i} = ptrtoint ptr {sz_p} to i64");
                    let _ = writeln!(
                        self.out,
                        "  {al_p} = getelementptr {{ i8, {st} }}, ptr null, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  {al_i} = ptrtoint ptr {al_p} to i64");
                    (sz_i, al_i)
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
                        let _ = writeln!(self.out, "  call void @abort()");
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
                        let _ = writeln!(self.out, "  call void @abort()");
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
                    let st = llvm_storage_ty(self.tys(), val_ty)?;
                    let sz_p = self.fresh();
                    let sz_i = self.fresh();
                    let al_p = self.fresh();
                    let al_i = self.fresh();
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr {st}, ptr null, i32 1");
                    let _ = writeln!(self.out, "  {sz_i} = ptrtoint ptr {sz_p} to i64");
                    let _ = writeln!(
                        self.out,
                        "  {al_p} = getelementptr {{ i8, {st} }}, ptr null, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  {al_i} = ptrtoint ptr {al_p} to i64");
                    (sz_i, al_i)
                };
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                let err_ty = match self.tys().get(d_ty) {
                    Some(TyKind::ErrorUnion { err, .. }) => *err,
                    _ => return Err(BodyEmitError::new("ScopeTryPlace dest not ErrorUnion")),
                };
                let err_llvm = llvm_storage_ty(self.tys(), err_ty)?;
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
                        let _ = writeln!(
                            self.out,
                            "  {ok_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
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
                        let _ = writeln!(
                            self.out,
                            "  {ok_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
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
                let _ = writeln!(
                    self.out,
                    "  {err_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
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
                let d_lt = llvm_ty(self.tys(), d_ty)?;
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
                let elem_st = llvm_storage_ty(self.tys(), elem_ty)?;
                let sz_p = self.fresh();
                let sz_i = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {sz_p} = getelementptr {elem_st}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz_i} = ptrtoint ptr {sz_p} to i64");
                let dtor_arg = if self.tys().needs_cleanup(elem_ty, &ParamEnv::default()) {
                    format!("@{}", self.use_slot_dtor(elem_ty))
                } else {
                    "null".to_string()
                };
                let hdr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {hdr} = call ptr @__zil_pool_new(i64 {sz_i}, ptr {dtor_arg})"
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
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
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
                let _ = writeln!(
                    self.out,
                    "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 0"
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
                    let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                    let elem_lt = llvm_ty(self.tys(), elem_ty)?;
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
                        let _ = writeln!(self.out, "  {v} = load {elem_lt}, ptr {slot}");
                        let _ = writeln!(
                            self.out,
                            "  {pay1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 0"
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
            IntrinsicOp::ManagedCreate => {
                // Initialize inline resource payload directly in `d_ptr` with zero heap allocation.
                let Some(TyKind::Managed(inner)) = self.tys().get(d_ty) else {
                    return Err(BodyEmitError::new("ManagedCreate dest is not Managed"));
                };
                let inner_llvm = llvm_storage_ty(self.tys(), *inner)?;
                if args.is_empty() {
                    let _ = writeln!(
                        self.out,
                        "  store {inner_llvm} zeroinitializer, ptr {d_ptr}"
                    );
                } else {
                    for (i, a) in args.iter().enumerate() {
                        let (v, lt, _) = self.emit_operand(a)?;
                        let gep = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {gep} = getelementptr inbounds {inner_llvm}, ptr {d_ptr}, i32 0, i32 {i}"
                        );
                        if lt == "void" {
                            let _ = writeln!(self.out, "  store i8 0, ptr {gep}");
                        } else {
                            let _ = writeln!(self.out, "  store {lt} {v}, ptr {gep}");
                        }
                    }
                }
                Ok(())
            }
            IntrinsicOp::ByteBufferNew | IntrinsicOp::StoreNew => {
                // Inline header `{ ptr data, i64 len, i64 cap }`, zero-initialized without heap allocation.
                let _ = writeln!(
                    self.out,
                    "  store {{ ptr, i64, i64 }} zeroinitializer, ptr {d_ptr}"
                );
                Ok(())
            }
            IntrinsicOp::ByteBufferLen | IntrinsicOp::StoreLen => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let val = self.fresh();
                let _ = writeln!(self.out, "  {val} = load i64, ptr {slot}");
                let _ = writeln!(self.out, "  store i64 {val}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ByteBufferCapacity | IntrinsicOp::StoreCapacity => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let val = self.fresh();
                let _ = writeln!(self.out, "  {val} = load i64, ptr {slot}");
                let _ = writeln!(self.out, "  store i64 {val}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ByteBufferTruncate => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let (new_len, _, _) = self.emit_operand(&args[1])?;
                let len_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {len_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 1"
                );
                let cur_len = self.fresh();
                let _ = writeln!(self.out, "  {cur_len} = load i64, ptr {len_slot}");
                let non_neg = self.fresh();
                let _ = writeln!(self.out, "  {non_neg} = icmp sge i64 {new_len}, 0");
                let le_cur = self.fresh();
                let _ = writeln!(self.out, "  {le_cur} = icmp sle i64 {new_len}, {cur_len}");
                let ok = self.fresh();
                let _ = writeln!(self.out, "  {ok} = and i1 {non_neg}, {le_cur}");
                let set_bb = self.fresh();
                let done_bb = self.fresh();
                let (sl, dl) = (&set_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {ok}, label %{sl}, label %{dl}");
                let _ = writeln!(self.out, "{sl}:");
                let _ = writeln!(self.out, "  store i64 {new_len}, ptr {len_slot}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                let _ = writeln!(self.out, "  store i1 {ok}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ByteBufferBorrow | IntrinsicOp::StoreSliceBorrow { .. } => {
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
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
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
            IntrinsicOp::ByteBufferReserve | IntrinsicOp::StoreReserve => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (need, _, _) = self.emit_operand(&args[1])?;
                let elem_llvm = if op == IntrinsicOp::ByteBufferReserve {
                    "i8".to_string()
                } else {
                    let elem = self.store_elem_ty(h_ty)?;
                    llvm_storage_ty(self.tys(), elem)?
                };
                let data_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {data_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 0"
                );
                let cap_slot = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {cap_slot} = getelementptr inbounds {{ ptr, i64, i64 }}, ptr {h}, i32 0, i32 2"
                );
                let cur_cap = self.fresh();
                let _ = writeln!(self.out, "  {cur_cap} = load i64, ptr {cap_slot}");
                let need_grow = self.fresh();
                let _ = writeln!(self.out, "  {need_grow} = icmp sgt i64 {need}, {cur_cap}");
                let grow_bb = self.fresh();
                let ok_bb = self.fresh();
                let done_bb = self.fresh();
                let (gl, ol, dl) = (&grow_bb[1..], &ok_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {need_grow}, label %{gl}, label %{ol}");
                let _ = writeln!(self.out, "{gl}:");
                let sz_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {elem_llvm}, ptr null, i32 1"
                );
                let elem_sz = self.fresh();
                let _ = writeln!(self.out, "  {elem_sz} = ptrtoint ptr {sz_ptr} to i64");
                let total_bytes = self.fresh();
                let _ = writeln!(self.out, "  {total_bytes} = mul i64 {need}, {elem_sz}");
                let old_data = self.fresh();
                let _ = writeln!(self.out, "  {old_data} = load ptr, ptr {data_slot}");
                let new_data = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {new_data} = call ptr @realloc(ptr {old_data}, i64 {total_bytes})"
                );
                let not_null = self.fresh();
                let _ = writeln!(self.out, "  {not_null} = icmp ne ptr {new_data}, null");
                let commit_bb = self.fresh();
                let fail_bb = self.fresh();
                let (cl, fl) = (&commit_bb[1..], &fail_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {not_null}, label %{cl}, label %{fl}");
                let _ = writeln!(self.out, "{cl}:");
                let _ = writeln!(self.out, "  store ptr {new_data}, ptr {data_slot}");
                let _ = writeln!(self.out, "  store i64 {need}, ptr {cap_slot}");
                let _ = writeln!(self.out, "  br label %{ol}");
                let _ = writeln!(self.out, "{ol}:");
                let _ = writeln!(self.out, "  store i1 1, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{fl}:");
                let _ = writeln!(self.out, "  store i1 0, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            IntrinsicOp::ByteBufferPush => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                let (byte_v, _, _) = self.emit_operand(&args[1])?;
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
                let len = self.fresh();
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let cap = self.fresh();
                let _ = writeln!(self.out, "  {cap} = load i64, ptr {cap_slot}");
                let full = self.fresh();
                let _ = writeln!(self.out, "  {full} = icmp eq i64 {len}, {cap}");
                let grow_bb = self.fresh();
                let write_bb = self.fresh();
                let fail_bb = self.fresh();
                let done_bb = self.fresh();
                let (gl, wl, fl, dl) =
                    (&grow_bb[1..], &write_bb[1..], &fail_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {full}, label %{gl}, label %{wl}");
                let _ = writeln!(self.out, "{gl}:");
                let ok_alloc = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_alloc} = call i1 @__zil_bytes_grow(ptr {h}, i64 {cap})"
                );
                let _ = writeln!(self.out, "  br i1 {ok_alloc}, label %{wl}, label %{fl}");
                let _ = writeln!(self.out, "{wl}:");
                let data = self.fresh();
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_slot}");
                let dst = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {dst} = getelementptr inbounds i8, ptr {data}, i64 {len}"
                );
                let _ = writeln!(self.out, "  store i8 {byte_v}, ptr {dst}");
                let next_len = self.fresh();
                let _ = writeln!(self.out, "  {next_len} = add i64 {len}, 1");
                let _ = writeln!(self.out, "  store i64 {next_len}, ptr {len_slot}");
                let _ = writeln!(self.out, "  store i1 1, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{fl}:");
                let _ = writeln!(self.out, "  store i1 0, ptr {d_ptr}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            IntrinsicOp::StorePush => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (val, val_lt, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.tys(), elem)?;
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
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
                let len = self.fresh();
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let cap = self.fresh();
                let _ = writeln!(self.out, "  {cap} = load i64, ptr {cap_slot}");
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
                let _ = writeln!(
                    self.out,
                    "  {err_val} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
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
            IntrinsicOp::StorePop => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.tys(), elem)?;
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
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
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let has = self.fresh();
                let _ = writeln!(self.out, "  {has} = icmp sgt i64 {len}, 0");
                let ok_bb = self.fresh();
                let empty_bb = self.fresh();
                let done_bb = self.fresh();
                let (ol, el, dl) = (&ok_bb[1..], &empty_bb[1..], &done_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {has}, label %{ol}, label %{el}");
                let _ = writeln!(self.out, "{ol}:");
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
                let loaded = self.fresh();
                let _ = writeln!(self.out, "  {loaded} = load {elem_llvm}, ptr {src}");
                let ok_tag = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 1, ptr {ok_tag}");
                let ok_val = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {ok_val} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store {elem_llvm} {loaded}, ptr {ok_val}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{el}:");
                let err_tag = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {err_tag} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store i1 0, ptr {err_tag}");
                let _ = writeln!(self.out, "  br label %{dl}");
                let _ = writeln!(self.out, "{dl}:");
                Ok(())
            }
            IntrinsicOp::StoreBorrow { .. } => {
                let (h, _, h_ty) = self.emit_operand(&args[0])?;
                let (idx, _, _) = self.emit_operand(&args[1])?;
                let elem = self.store_elem_ty(h_ty)?;
                let elem_llvm = llvm_storage_ty(self.tys(), elem)?;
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
                let _ = writeln!(self.out, "  {len} = load i64, ptr {len_slot}");
                let non_neg = self.fresh();
                let _ = writeln!(self.out, "  {non_neg} = icmp sge i64 {idx}, 0");
                let in_len = self.fresh();
                let _ = writeln!(self.out, "  {in_len} = icmp slt i64 {idx}, {len}");
                let in_bounds = self.fresh();
                let _ = writeln!(self.out, "  {in_bounds} = and i1 {non_neg}, {in_len}");
                let ok_bb = self.fresh();
                let oob_bb = self.fresh();
                let (ol, fl) = (&ok_bb[1..], &oob_bb[1..]);
                let _ = writeln!(self.out, "  br i1 {in_bounds}, label %{ol}, label %{fl}");
                let _ = writeln!(self.out, "{fl}:\n  call void @abort()\n  unreachable");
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
                let (val, val_lt, _) = self.emit_operand(&args[0])?;
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                let store_lt = if val_lt == "void" { "i8" } else { &val_lt };
                let box_ty = format!("{{ [8 x i64], {store_lt} }}");
                let tid = self.tmp;
                self.tmp += 1;
                let sz_ptr = self.fresh();
                let sz = self.fresh();
                let raw = self.fresh();
                let is_null = self.fresh();
                let l_alloc_ok = format!("mc_aok_{tid}");
                let l_init_ok = format!("mc_iok_{tid}");
                let l_init_fail = format!("mc_ifail_{tid}");
                let l_fail = format!("mc_fail_{tid}");
                let l_done = format!("mc_done_{tid}");
                let _ = writeln!(
                    self.out,
                    "  {sz_ptr} = getelementptr {box_ty}, ptr null, i32 1"
                );
                let _ = writeln!(self.out, "  {sz} = ptrtoint ptr {sz_ptr} to i64");
                let _ = writeln!(self.out, "  {raw} = call ptr @calloc(i64 1, i64 {sz})");
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {raw}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{l_fail}, label %{l_alloc_ok}"
                );
                let _ = writeln!(self.out, "{l_alloc_ok}:");
                if self.is_windows {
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
                    let _ = writeln!(self.out, "  call void @free(ptr {raw})");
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
                    "  {e_slot} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                );
                let _ = writeln!(self.out, "  store i32 0, ptr {e_slot}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_init_ok}:");
                let pay_p = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {pay_p} = getelementptr inbounds {box_ty}, ptr {raw}, i32 0, i32 1"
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
                    "  {ok_val} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                );
                let _ = writeln!(self.out, "  store ptr {raw}, ptr {ok_val}");
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
            IntrinsicOp::MutexLock => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                if self.is_windows {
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
                    let _ = writeln!(self.out, "  call void @abort()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                let _ = writeln!(self.out, "  store ptr {h}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::MutexValue => {
                let (guard_ptr, _, _) = self.emit_operand(&args[0])?;
                let handle = self.fresh();
                let pay = self.fresh();
                let _ = writeln!(self.out, "  {handle} = load ptr, ptr {guard_ptr}");
                let _ = writeln!(
                    self.out,
                    "  {pay} = getelementptr inbounds i8, ptr {handle}, i64 64"
                );
                let _ = writeln!(self.out, "  store ptr {pay}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::MutexUnlock => {
                let (h, _, _) = self.emit_operand(&args[0])?;
                if self.is_windows {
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
                    let _ = writeln!(self.out, "  call void @abort()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{l_ok}:");
                }
                Ok(())
            }
            IntrinsicOp::SyncInit => {
                let (val, lt, _) = self.emit_operand(&args[0])?;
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
                let lt = llvm_ty(self.tys(), d_ty)?;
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
                let (fn_ptr, _, _) = self.emit_operand(&args[0])?;
                let _ = writeln!(self.out, "  store ptr {fn_ptr}, ptr {d_ptr}");
                Ok(())
            }
            IntrinsicOp::ThreadScope => {
                // Real OS-thread execution of scoped worker(arg) concurrently with parent().
                let (worker_fn, _, _) = self.emit_operand(&args[0])?;
                let (cell_v, cell_lt, _) = self.emit_operand(&args[1])?;
                let (is_enum_dest, r1_ty_id, r2_ty_id) = match self.tys().get(d_ty).cloned() {
                    Some(TyKind::Tuple(ret_elems)) if ret_elems.len() == 3 => {
                        (false, ret_elems[1], ret_elems[2])
                    }
                    Some(TyKind::Adt {
                        adt,
                        args: dest_args,
                    }) => {
                        let adef = self
                            .tys()
                            .get_adt(adt)
                            .ok_or_else(|| BodyEmitError::new("ThreadScope missing result ADT"))?;
                        if adef.kind != AdtKind::Enum
                            || adef.variants.len() != 2
                            || adef.variants[1].fields.len() != 2
                        {
                            return Err(BodyEmitError::new(
                                "ThreadScope enum dest must be TaskThreadScopeResult",
                            ));
                        }
                        let r1_id = self
                            .tys()
                            .subst_lookup(adef.variants[1].fields[0].ty, dest_args)
                            .ok_or_else(|| BodyEmitError::new("ThreadScope missing R1 type"))?;
                        let r2_id = self
                            .tys()
                            .subst_lookup(adef.variants[1].fields[1].ty, dest_args)
                            .ok_or_else(|| BodyEmitError::new("ThreadScope missing R2 type"))?;
                        (true, r1_id, r2_id)
                    }
                    _ => {
                        return Err(BodyEmitError::new(
                            "ThreadScope dest must be 3-tuple or TaskThreadScopeResult",
                        ));
                    }
                };
                let r1_ty = llvm_ty(self.tys(), r1_ty_id)?;
                let r1_stor = llvm_storage_ty(self.tys(), r1_ty_id)?;
                let r2_ty = llvm_ty(self.tys(), r2_ty_id)?;
                let d_llvm = llvm_storage_ty(self.tys(), d_ty)?;
                let (env_ptr, env_ty) = match &args[2] {
                    Operand::Copy(p) | Operand::Move(p) => self.emit_place_ptr(p)?,
                    Operand::Const(_) | Operand::Pooled(_) => {
                        return Err(BodyEmitError::new("ThreadScope parent must be a closure"));
                    }
                };
                let Some(TyKind::Closure { def, .. }) = self.tys().get(env_ty) else {
                    return Err(BodyEmitError::new("ThreadScope parent is not a closure"));
                };
                let c_fn_id = self
                    .module
                    .functions
                    .iter()
                    .position(|f| f.body.closure == Some(*def))
                    .map(FnId::from_index)
                    .ok_or_else(|| BodyEmitError::new("ThreadScope closure body missing"))?;
                let sym = self.use_fn(c_fn_id).to_owned();

                let cell_stor = if cell_lt == "void" { "i8" } else { &cell_lt };
                let ctx_ty = format!("{{ ptr, {cell_stor}, {r1_stor} }}");
                let tid = self.tmp;
                self.tmp += 1;
                let entry_sym = format!("__zil_thread_entry_f{}_{tid}", self.fn_id.0);

                // Emit worker trampoline into extra_defs.
                if self.is_windows {
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal i32 @{entry_sym}(ptr %arg) {{"
                    );
                } else {
                    let _ = writeln!(
                        self.extra_defs,
                        "\ndefine internal ptr @{entry_sym}(ptr %arg) {{"
                    );
                }
                self.extra_defs.push_str("entry:\n");
                let _ = writeln!(
                    self.extra_defs,
                    "  %fn_p = getelementptr inbounds {ctx_ty}, ptr %arg, i32 0, i32 0"
                );
                self.extra_defs.push_str("  %wfn = load ptr, ptr %fn_p\n");
                let call_arg = if cell_lt == "void" {
                    String::new()
                } else {
                    let _ = writeln!(
                        self.extra_defs,
                        "  %ap = getelementptr inbounds {ctx_ty}, ptr %arg, i32 0, i32 1"
                    );
                    let _ = writeln!(self.extra_defs, "  %av = load {cell_lt}, ptr %ap");
                    format!("{cell_lt} %av")
                };
                if r1_ty == "void" {
                    let _ = writeln!(self.extra_defs, "  call void %wfn({call_arg})");
                } else {
                    let _ = writeln!(self.extra_defs, "  %rv = call {r1_ty} %wfn({call_arg})");
                    let _ = writeln!(
                        self.extra_defs,
                        "  %rp = getelementptr inbounds {ctx_ty}, ptr %arg, i32 0, i32 2"
                    );
                    let _ = writeln!(self.extra_defs, "  store {r1_ty} %rv, ptr %rp");
                }
                if self.is_windows {
                    self.extra_defs.push_str("  ret i32 0\n}\n");
                } else {
                    self.extra_defs.push_str("  ret ptr null\n}\n");
                }

                let ctx = self.fresh();
                let c_fn_p = self.fresh();
                let pc_ok = self.fresh();
                let l_ok = format!("ts_ok_{tid}");
                let l_fail = format!("ts_fail_{tid}");
                let l_joined = format!("ts_join_{tid}");
                let l_abort = format!("ts_ab_{tid}");
                let l_done = format!("ts_done_{tid}");

                let _ = writeln!(self.out, "  {ctx} = alloca {ctx_ty}");
                let (tid_slot, win_thread_handle) = if self.is_windows {
                    (String::new(), self.fresh())
                } else {
                    let slot = self.fresh();
                    let _ = writeln!(self.out, "  {slot} = alloca i64");
                    (slot, String::new())
                };
                let _ = writeln!(
                    self.out,
                    "  {c_fn_p} = getelementptr inbounds {ctx_ty}, ptr {ctx}, i32 0, i32 0"
                );
                let _ = writeln!(self.out, "  store ptr {worker_fn}, ptr {c_fn_p}");
                if cell_lt != "void" {
                    let c_arg_p = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {c_arg_p} = getelementptr inbounds {ctx_ty}, ptr {ctx}, i32 0, i32 1"
                    );
                    let _ = writeln!(self.out, "  store {cell_lt} {cell_v}, ptr {c_arg_p}");
                }
                if self.is_windows {
                    let _ = writeln!(
                        self.out,
                        "  {win_thread_handle} = call ptr @_beginthreadex(ptr null, i32 0, ptr @{entry_sym}, ptr {ctx}, i32 0, ptr null)"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {pc_ok} = icmp ne ptr {win_thread_handle}, null"
                    );
                } else {
                    let pc_rc = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {pc_rc} = call i32 @pthread_create(ptr {tid_slot}, ptr null, ptr @{entry_sym}, ptr {ctx})"
                    );
                    let _ = writeln!(self.out, "  {pc_ok} = icmp eq i32 {pc_rc}, 0");
                }
                let _ = writeln!(self.out, "  br i1 {pc_ok}, label %{l_ok}, label %{l_fail}");

                // Thread creation failed:
                // - Tuple dest: (false, zero, zero)
                // - TaskThreadScopeResult enum dest: Failed(cell_v) (tag 0, returning unconsumed Task)
                let _ = writeln!(self.out, "{l_fail}:");
                let _ = writeln!(self.out, "  store {d_llvm} zeroinitializer, ptr {d_ptr}");
                if is_enum_dest && cell_lt != "void" {
                    let tag_p = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 0, ptr {tag_p}");
                    let fail_p = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {fail_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1, i32 0"
                    );
                    let _ = writeln!(self.out, "  store {cell_lt} {cell_v}, ptr {fail_p}");
                }
                let _ = writeln!(self.out, "  br label %{l_done}");

                // Thread created -> run parent concurrently, then join.
                let _ = writeln!(self.out, "{l_ok}:");
                let r2 = if r2_ty == "void" {
                    let _ = writeln!(self.out, "  call void @{sym}(ptr {env_ptr})");
                    "0".to_string()
                } else {
                    let r = self.fresh();
                    let _ = writeln!(self.out, "  {r} = call {r2_ty} @{sym}(ptr {env_ptr})");
                    r
                };
                if self.is_windows {
                    let wrc = self.fresh();
                    let crc = self.fresh();
                    let w_ok = self.fresh();
                    let c_ok = self.fresh();
                    let pj_ok = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {wrc} = call i32 @WaitForSingleObject(ptr {win_thread_handle}, i32 -1)"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {crc} = call i32 @CloseHandle(ptr {win_thread_handle})"
                    );
                    let _ = writeln!(self.out, "  {w_ok} = icmp eq i32 {wrc}, 0");
                    let _ = writeln!(self.out, "  {c_ok} = icmp ne i32 {crc}, 0");
                    let _ = writeln!(self.out, "  {pj_ok} = and i1 {w_ok}, {c_ok}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {pj_ok}, label %{l_joined}, label %{l_abort}"
                    );
                } else {
                    let tid_val = self.fresh();
                    let pj_rc = self.fresh();
                    let pj_ok = self.fresh();
                    let _ = writeln!(self.out, "  {tid_val} = load i64, ptr {tid_slot}");
                    let _ = writeln!(
                        self.out,
                        "  {pj_rc} = call i32 @pthread_join(i64 {tid_val}, ptr null)"
                    );
                    let _ = writeln!(self.out, "  {pj_ok} = icmp eq i32 {pj_rc}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {pj_ok}, label %{l_joined}, label %{l_abort}"
                    );
                }
                let _ = writeln!(self.out, "{l_abort}:");
                let _ = writeln!(self.out, "  call void @abort()");
                let _ = writeln!(self.out, "  unreachable");

                let _ = writeln!(self.out, "{l_joined}:");
                if is_enum_dest {
                    let tag_p = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {tag_p} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i32 1, ptr {tag_p}");
                    let f1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {f1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 0"
                    );
                    if r1_ty == "void" {
                        let _ = writeln!(self.out, "  store i8 0, ptr {f1}");
                    } else {
                        let r1_p = self.fresh();
                        let r1 = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {r1_p} = getelementptr inbounds {ctx_ty}, ptr {ctx}, i32 0, i32 2"
                        );
                        let _ = writeln!(self.out, "  {r1} = load {r1_ty}, ptr {r1_p}");
                        let _ = writeln!(self.out, "  store {r1_ty} {r1}, ptr {f1}");
                    }
                    let f2 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {f2} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2, i32 1"
                    );
                    if r2_ty == "void" {
                        let _ = writeln!(self.out, "  store i8 0, ptr {f2}");
                    } else {
                        let _ = writeln!(self.out, "  store {r2_ty} {r2}, ptr {f2}");
                    }
                } else {
                    let f0 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {f0} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 0"
                    );
                    let _ = writeln!(self.out, "  store i1 1, ptr {f0}");
                    let f1 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {f1} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 1"
                    );
                    if r1_ty == "void" {
                        let _ = writeln!(self.out, "  store i8 0, ptr {f1}");
                    } else {
                        let r1_p = self.fresh();
                        let r1 = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {r1_p} = getelementptr inbounds {ctx_ty}, ptr {ctx}, i32 0, i32 2"
                        );
                        let _ = writeln!(self.out, "  {r1} = load {r1_ty}, ptr {r1_p}");
                        let _ = writeln!(self.out, "  store {r1_ty} {r1}, ptr {f1}");
                    }
                    let f2 = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {f2} = getelementptr inbounds {d_llvm}, ptr {d_ptr}, i32 0, i32 2"
                    );
                    if r2_ty == "void" {
                        let _ = writeln!(self.out, "  store i8 0, ptr {f2}");
                    } else {
                        let _ = writeln!(self.out, "  store {r2_ty} {r2}, ptr {f2}");
                    }
                }
                let _ = writeln!(self.out, "  br label %{l_done}");
                let _ = writeln!(self.out, "{l_done}:");
                Ok(())
            }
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
        }
    }

    fn store_elem_ty(&self, handle_ty: Option<TyId>) -> Result<TyId, BodyEmitError> {
        let ty = handle_ty.ok_or_else(|| BodyEmitError::new("Store handle missing type"))?;
        let Some(TyKind::Desc(inner) | TyKind::Managed(inner)) = self.tys().get(ty) else {
            return Err(BodyEmitError::new("Store handle is not Desc/Managed"));
        };
        if let Some(TyKind::Opaque(OpaqueTy::OwnedStore { element: elem })) = self.tys().get(*inner)
        {
            Ok(*elem)
        } else {
            Err(BodyEmitError::new("Store handle inner is not OwnedStore"))
        }
    }
}

fn emit_function_decl(
    module: &Module,
    func: &Function,
    sym: &str,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let tys = &module.tys;
    let ret = llvm_ty(tys, func.sig.result)?;
    let noalias_flags = eligible_noalias_params(module, func);
    let mut param_tys = Vec::new();
    if func.body.closure.is_some() {
        param_tys.push("ptr".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            if noalias_flags.get(i).copied().unwrap_or(false) && lt == "ptr" {
                param_tys.push("ptr noalias".to_string());
            } else {
                param_tys.push(lt);
            }
        }
    }
    let _ = writeln!(out, "declare {ret} @{sym}({})", param_tys.join(", "));
    Ok(())
}

#[derive(Clone, Copy)]
struct FnEmitConfig<'a> {
    is_windows: bool,
    internalize: bool,
    emit_cancel_clear: bool,
    syms: &'a [String],
    static_syms: &'a [String],
}

fn emit_function(
    module: &Module,
    fn_id: FnId,
    func: &Function,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let sym = &cfg.syms[fn_id.index()];
    let is_windows = cfg.is_windows;
    let internalize = cfg.internalize;
    let emit_cancel_clear = cfg.emit_cancel_clear;
    let tys = &module.tys;
    let ret = llvm_ty(tys, func.sig.result)?;
    let noalias_flags = eligible_noalias_params(module, func);
    let mut param_sigs = Vec::new();
    if func.body.closure.is_some() {
        param_sigs.push("ptr %__env".to_string());
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            if noalias_flags.get(i).copied().unwrap_or(false) && lt == "ptr" {
                param_sigs.push(format!("ptr noalias %p{i}"));
            } else {
                param_sigs.push(format!("{lt} %p{i}"));
            }
        }
    }
    let linkage = if internalize { "internal " } else { "" };
    let _ = writeln!(
        out,
        "define {linkage}{ret} @{sym}({}) {{",
        param_sigs.join(", ")
    );
    out.push_str("entry:\n");
    for (i, local) in func.body.locals.iter().enumerate() {
        let st = llvm_storage_ty(tys, local.ty)?;
        let _ = writeln!(out, "  %l{i} = alloca {st}");
    }
    for (i, &pt) in func.sig.params.iter().enumerate() {
        let lt = llvm_ty(tys, pt)?;
        if lt != "void" {
            let _ = writeln!(out, "  store {lt} %p{i}, ptr %l{i}");
        }
    }
    let mut entry_allocas = String::new();
    let mut body_out = String::new();
    let extra = {
        let mut emitter = FnEmitter {
            module,
            fn_id,
            body: &func.body,
            is_windows,
            emit_cancel_clear,
            syms: cfg.syms,
            static_syms: cfg.static_syms,
            refs,
            out: &mut body_out,
            entry_allocas: Some(&mut entry_allocas),
            extra_defs: String::new(),
            tmp: 0,
        };
        for (bi, block) in func.body.blocks.iter().enumerate() {
            emit_block(&mut emitter, bi, block)?;
        }
        emitter.extra_defs
    };
    out.push_str(&entry_allocas);
    out.push_str("  br label %bb0\n");
    out.push_str(&body_out);
    out.push_str("}\n");
    out.push_str(&extra);
    Ok(())
}

fn emit_block(emitter: &mut FnEmitter<'_>, bi: usize, block: &Block) -> Result<(), BodyEmitError> {
    let _ = writeln!(emitter.out, "bb{bi}:");
    for inst in &block.instructions {
        emitter.emit_instruction(&inst.kind)?;
    }
    emitter.emit_terminator(&block.terminator)
}

fn emit_dyn_vtables(
    module: &Module,
    cfg: FnEmitConfig<'_>,
    reachable_dyn_impls: &[bool],
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let empty_body = Body {
        locals: Vec::new(),
        blocks: Vec::new(),
        param_count: 0,
        result: TyId(0),
        captures: Vec::new(),
        closure: None,
        drop_flags: Vec::new(),
        param_env: zil_ir::body::ParamEnv::default(),
    };
    let vtable_linkage = if cfg.internalize { "internal " } else { "" };
    for (idx, dimpl) in module.dyn_impls.iter().enumerate() {
        if !reachable_dyn_impls.get(idx).copied().unwrap_or(true) {
            continue;
        }
        let def = module
            .tys
            .get_dyn(dimpl.dyn_id)
            .ok_or_else(|| BodyEmitError::new(format!("missing DynDef {:?}", dimpl.dyn_id)))?;
        // 1. Drop shim: destruct concrete value and free heap allocation.
        let drop_sym = format!("__zil_dyn_drop_{idx}");
        let _ = writeln!(out, "define internal void @{drop_sym}(ptr %data) {{");
        let _ = writeln!(out, "entry:");
        let extra_defs = {
            let mut emitter = FnEmitter {
                module,
                fn_id: FnId(0),
                body: &empty_body,
                is_windows: cfg.is_windows,
                emit_cancel_clear: false,
                syms: cfg.syms,
                static_syms: cfg.static_syms,
                refs,
                out,
                entry_allocas: None,
                extra_defs: String::new(),
                tmp: 0,
            };
            emitter.emit_drop_ptr("%data", dimpl.concrete_ty)?;
            emitter.extra_defs
        };
        let _ = writeln!(out, "  call void @free(ptr %data)");
        let _ = writeln!(out, "  ret void");
        let _ = writeln!(out, "}}\n");
        if !extra_defs.is_empty() {
            out.push_str(&extra_defs);
        }

        // 2. Method slot thunks.
        let mut entries = Vec::with_capacity(1 + dimpl.methods.len());
        entries.push(format!("ptr @{drop_sym}"));
        let concrete_llvm = llvm_ty(&module.tys, dimpl.concrete_ty)?;
        for (slot_idx, (slot, &fn_id)) in def.slots.iter().zip(&dimpl.methods).enumerate() {
            refs.fns.push(fn_id.index());
            let thunk_sym = format!("__zil_dyn_slot_{idx}_{slot_idx}");
            let target_sym = &cfg.syms[fn_id.index()];
            let ret_llvm = llvm_ty(&module.tys, slot.result)?;
            let mut thunk_params = vec!["ptr %data".to_string()];
            let mut call_args = Vec::with_capacity(1 + slot.params.len());
            let mut body_prefix = String::new();
            if slot.receiver.is_some() {
                call_args.push("ptr %data".to_string());
            } else {
                if concrete_llvm != "void" {
                    let _ = writeln!(body_prefix, "  %self_val = load {concrete_llvm}, ptr %data");
                    call_args.push(format!("{concrete_llvm} %self_val"));
                }
                let _ = writeln!(body_prefix, "  call void @free(ptr %data)");
            }
            for (pi, &pty) in slot.params.iter().enumerate() {
                let plt = llvm_ty(&module.tys, pty)?;
                if plt != "void" {
                    thunk_params.push(format!("{plt} %a{pi}"));
                    call_args.push(format!("{plt} %a{pi}"));
                }
            }
            let _ = writeln!(
                out,
                "define internal {ret_llvm} @{thunk_sym}({}) {{",
                thunk_params.join(", ")
            );
            let _ = writeln!(out, "entry:");
            out.push_str(&body_prefix);
            if ret_llvm == "void" {
                let _ = writeln!(out, "  call void @{target_sym}({})", call_args.join(", "));
                let _ = writeln!(out, "  ret void");
            } else {
                let _ = writeln!(
                    out,
                    "  %r = call {ret_llvm} @{target_sym}({})",
                    call_args.join(", ")
                );
                let _ = writeln!(out, "  ret {ret_llvm} %r");
            }
            let _ = writeln!(out, "}}\n");
            entries.push(format!("ptr @{thunk_sym}"));
        }

        // 3. Static constant vtable global.
        let n = entries.len();
        let _ = writeln!(
            out,
            "@__zil_vtable_{idx} = {vtable_linkage}constant [{n} x ptr] [{}]\n",
            entries.join(", ")
        );
    }
    Ok(())
}

fn emit_slot_dtors(
    module: &Module,
    cfg: FnEmitConfig<'_>,
    refs: &mut UnitRefs,
    out: &mut String,
) -> Result<(), BodyEmitError> {
    let empty_body = Body {
        locals: Vec::new(),
        blocks: Vec::new(),
        param_count: 0,
        result: TyId(0),
        captures: Vec::new(),
        closure: None,
        drop_flags: Vec::new(),
        param_env: ParamEnv::default(),
    };
    let mut emitted = std::collections::BTreeSet::<TyId>::new();
    let mut cursor = 0usize;
    while cursor < refs.slot_dtors.len() {
        let tid = refs.slot_dtors[cursor];
        cursor += 1;
        if !emitted.insert(tid) {
            continue;
        }
        let sym = format!("__zil_slot_dtor_{}", tid.0);
        let mut entry_allocas = String::new();
        let mut body_out = String::new();
        let extra_defs = {
            let mut emitter = FnEmitter {
                module,
                fn_id: FnId(0),
                body: &empty_body,
                is_windows: cfg.is_windows,
                emit_cancel_clear: false,
                syms: cfg.syms,
                static_syms: cfg.static_syms,
                refs,
                out: &mut body_out,
                entry_allocas: Some(&mut entry_allocas),
                extra_defs: String::new(),
                tmp: 0,
            };
            emitter.emit_drop_ptr("%data", tid)?;
            emitter.extra_defs
        };
        let _ = writeln!(out, "define internal void @{sym}(ptr %data) {{");
        let _ = writeln!(out, "entry:");
        out.push_str(&entry_allocas);
        out.push_str(&body_out);
        let _ = writeln!(out, "  ret void");
        let _ = writeln!(out, "}}\n");
        if !extra_defs.is_empty() {
            out.push_str(&extra_defs);
        }
    }
    Ok(())
}

pub(crate) struct CodegenReachability {
    pub(crate) fns: Vec<bool>,
    pub(crate) dyn_impls: Vec<bool>,
    pub(crate) uses_tasks: bool,
    pub(crate) uses_regs: bool,
    pub(crate) uses_aregs: bool,
    pub(crate) uses_bytes_grow: bool,
    pub(crate) uses_scope_arena: bool,
    pub(crate) uses_compact_arena: bool,
    pub(crate) uses_pool: bool,
}

impl CodegenReachability {
    fn all(module: &Module) -> Self {
        let mut uses_bytes_grow = false;
        let mut uses_scope_arena = false;
        let mut uses_compact_arena = false;
        let mut uses_pool = false;
        for f in &module.functions {
            for b in &f.body.blocks {
                if let Terminator::Call {
                    callee: Callee::Intrinsic(op),
                    ..
                } = &b.terminator
                {
                    if matches!(op, IntrinsicOp::ByteBufferPush) {
                        uses_bytes_grow = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::Native,
                        } | IntrinsicOp::ScopePlace {
                            addr: ScopeAddr::Native,
                        } | IntrinsicOp::ScopeTryPlace {
                            addr: ScopeAddr::Native,
                        }
                    ) {
                        uses_scope_arena = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::ScopeArenaNew {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        } | IntrinsicOp::ScopePlace {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        } | IntrinsicOp::ScopeTryPlace {
                            addr: ScopeAddr::U32 | ScopeAddr::U16,
                        }
                    ) {
                        uses_compact_arena = true;
                    } else if matches!(op, IntrinsicOp::ScopeArenaReset) {
                        uses_scope_arena = true;
                        uses_compact_arena = true;
                    } else if matches!(
                        op,
                        IntrinsicOp::PoolNew
                            | IntrinsicOp::PoolPut
                            | IntrinsicOp::PoolGet { .. }
                            | IntrinsicOp::PoolRemove
                            | IntrinsicOp::PoolLen
                    ) {
                        uses_pool = true;
                    }
                }
            }
            for l in &f.body.locals {
                if let Some(TyKind::Opaque(OpaqueTy::ScopeArena { addr })) = module.tys.get(l.ty) {
                    match addr {
                        ScopeAddr::Native => uses_scope_arena = true,
                        ScopeAddr::U32 | ScopeAddr::U16 => uses_compact_arena = true,
                    }
                } else if matches!(
                    module.tys.get(l.ty),
                    Some(TyKind::Opaque(OpaqueTy::Pool { .. }))
                ) {
                    uses_pool = true;
                }
            }
        }
        Self {
            fns: vec![true; module.functions.len()],
            dyn_impls: vec![true; module.dyn_impls.len()],
            uses_tasks: true,
            uses_regs: true,
            uses_aregs: true,
            uses_bytes_grow,
            uses_scope_arena,
            uses_compact_arena,
            uses_pool,
        }
    }
}

fn compute_codegen_reachability(module: &Module, root: Option<FnId>) -> CodegenReachability {
    let Some(root) = root else {
        return CodegenReachability::all(module);
    };
    let mut closure_to_fn = std::collections::HashMap::new();
    for (idx, f) in module.functions.iter().enumerate() {
        if let Some(cid) = f.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(idx));
        }
    }

    let mut reach = CodegenReachability {
        fns: vec![false; module.functions.len()],
        dyn_impls: vec![false; module.dyn_impls.len()],
        uses_tasks: false,
        uses_regs: false,
        uses_aregs: false,
        uses_bytes_grow: false,
        uses_scope_arena: false,
        uses_compact_arena: false,
        uses_pool: false,
    };
    let mut visited_tys = std::collections::HashSet::<TyId>::new();
    let mut fn_queue = std::collections::VecDeque::<FnId>::new();
    let mut ty_queue = std::collections::VecDeque::<TyId>::new();

    let enqueue_fn =
        |fid: FnId, reach: &mut CodegenReachability, q: &mut std::collections::VecDeque<FnId>| {
            if let Some(slot) = reach.fns.get_mut(fid.index())
                && !*slot
            {
                *slot = true;
                q.push_back(fid);
            }
        };
    let enqueue_ty = |tid: TyId,
                      visited: &mut std::collections::HashSet<TyId>,
                      q: &mut std::collections::VecDeque<TyId>| {
        if visited.insert(tid) {
            q.push_back(tid);
        }
    };

    enqueue_fn(root, &mut reach, &mut fn_queue);

    while !fn_queue.is_empty() || !ty_queue.is_empty() {
        while let Some(fid) = fn_queue.pop_front() {
            let func = &module.functions[fid.index()];
            enqueue_ty(func.sig.result, &mut visited_tys, &mut ty_queue);
            for &pt in &func.sig.params {
                enqueue_ty(pt, &mut visited_tys, &mut ty_queue);
            }
            for loc in &func.body.locals {
                enqueue_ty(loc.ty, &mut visited_tys, &mut ty_queue);
            }
            for &cap in &func.body.captures {
                enqueue_ty(cap, &mut visited_tys, &mut ty_queue);
            }
            for block in &func.body.blocks {
                for inst in &block.instructions {
                    match &inst.kind {
                        InstructionKind::Assign { value, .. } => match value {
                            Rvalue::FnRef(target) => enqueue_fn(*target, &mut reach, &mut fn_queue),
                            Rvalue::ErrorUnion { ty, .. } => {
                                enqueue_ty(*ty, &mut visited_tys, &mut ty_queue);
                            }
                            Rvalue::Convert { to, .. } | Rvalue::PtrCast { to, .. } => {
                                enqueue_ty(*to, &mut visited_tys, &mut ty_queue);
                            }
                            Rvalue::Aggregate { kind, .. } => match kind {
                                AggregateKind::Closure { def, .. } => {
                                    if let Some(&cfn) = closure_to_fn.get(def) {
                                        enqueue_fn(cfn, &mut reach, &mut fn_queue);
                                    }
                                }
                                AggregateKind::Adt { adt, args, .. } => {
                                    if let Some(drop_fn) = module.drop_fn(*adt) {
                                        enqueue_fn(drop_fn, &mut reach, &mut fn_queue);
                                    }
                                    if let Some(abandon_fn) = module.abandon_fn(*adt) {
                                        enqueue_fn(abandon_fn, &mut reach, &mut fn_queue);
                                    }
                                    if let Some(ga) = module.tys.get_args(*args) {
                                        for &t in &ga.tys {
                                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                                        }
                                    }
                                }
                                AggregateKind::Array { element } => {
                                    enqueue_ty(*element, &mut visited_tys, &mut ty_queue);
                                }
                                AggregateKind::Tuple => {}
                            },
                            Rvalue::Use(_)
                            | Rvalue::Ref { .. }
                            | Rvalue::SliceRef { .. }
                            | Rvalue::AddrOf { .. }
                            | Rvalue::PtrAdd { .. }
                            | Rvalue::Describe { .. }
                            | Rvalue::Unary { .. }
                            | Rvalue::Binary { .. }
                            | Rvalue::Discriminant(_)
                            | Rvalue::ErrorArm(_)
                            | Rvalue::Len(_)
                            | Rvalue::ForeignFnRef(_)
                            | Rvalue::StaticUtf(_) => {}
                        },
                        InstructionKind::Drop { .. }
                        | InstructionKind::Abandon { .. }
                        | InstructionKind::Replace { .. }
                        | InstructionKind::Swap { .. }
                        | InstructionKind::StorageLive(_)
                        | InstructionKind::StorageDead(_)
                        | InstructionKind::ScopeEnter(_)
                        | InstructionKind::ScopeExit { .. }
                        | InstructionKind::UnsafeEnter
                        | InstructionKind::UnsafeExit
                        | InstructionKind::RegisterDefer { .. } => {}
                    }
                }
                match &block.terminator {
                    Terminator::Call { callee, .. } => match callee {
                        Callee::Direct(target) => enqueue_fn(*target, &mut reach, &mut fn_queue),
                        Callee::Intrinsic(op) => match op {
                            IntrinsicOp::ByteBufferPush => {
                                reach.uses_bytes_grow = true;
                            }
                            IntrinsicOp::TaskStart
                            | IntrinsicOp::TaskCreate
                            | IntrinsicOp::TaskYield
                            | IntrinsicOp::TaskValid
                            | IntrinsicOp::TaskPoll
                            | IntrinsicOp::TaskRequestCancel
                            | IntrinsicOp::TaskPollClose
                            | IntrinsicOp::TaskFinishDestroy => {
                                reach.uses_tasks = true;
                            }
                            IntrinsicOp::RegistrationStart
                            | IntrinsicOp::RegistrationValid
                            | IntrinsicOp::RegistrationClose => {
                                reach.uses_regs = true;
                            }
                            IntrinsicOp::AsyncRegistrationStart
                            | IntrinsicOp::AsyncRegistrationValid
                            | IntrinsicOp::AsyncRegistrationRequestClose
                            | IntrinsicOp::AsyncRegistrationPollClose
                            | IntrinsicOp::AsyncRegistrationFinishDestroy => {
                                reach.uses_aregs = true;
                            }
                            IntrinsicOp::ScopeArenaNew {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopePlace {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeTryPlace {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeBegin {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeCommit {
                                addr: ScopeAddr::Native,
                            }
                            | IntrinsicOp::ScopeMergeRollback {
                                addr: ScopeAddr::Native,
                            } => {
                                reach.uses_scope_arena = true;
                            }
                            IntrinsicOp::ScopeArenaNew {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopePlace {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeTryPlace {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeBegin {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeCommit {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            }
                            | IntrinsicOp::ScopeMergeRollback {
                                addr: ScopeAddr::U32 | ScopeAddr::U16,
                            } => {
                                reach.uses_compact_arena = true;
                            }
                            IntrinsicOp::ScopeArenaReset => {
                                reach.uses_scope_arena = true;
                                reach.uses_compact_arena = true;
                            }
                            IntrinsicOp::PoolNew
                            | IntrinsicOp::PoolPut
                            | IntrinsicOp::PoolGet { .. }
                            | IntrinsicOp::PoolRemove
                            | IntrinsicOp::PoolLen => {
                                reach.uses_pool = true;
                            }
                            IntrinsicOp::CellNew
                            | IntrinsicOp::CellGet
                            | IntrinsicOp::CellSet
                            | IntrinsicOp::CellReplace
                            | IntrinsicOp::StoreNew
                            | IntrinsicOp::StoreReserve
                            | IntrinsicOp::StorePush
                            | IntrinsicOp::StorePop
                            | IntrinsicOp::StoreLen
                            | IntrinsicOp::StoreCapacity
                            | IntrinsicOp::StoreBorrow { .. }
                            | IntrinsicOp::StoreSliceBorrow { .. }
                            | IntrinsicOp::ByteBufferNew
                            | IntrinsicOp::ByteBufferReserve
                            | IntrinsicOp::ByteBufferTruncate
                            | IntrinsicOp::ByteBufferLen
                            | IntrinsicOp::ByteBufferCapacity
                            | IntrinsicOp::ByteBufferBorrow
                            | IntrinsicOp::MutexCreate
                            | IntrinsicOp::MutexLock
                            | IntrinsicOp::MutexValue
                            | IntrinsicOp::MutexUnlock
                            | IntrinsicOp::SyncLoad
                            | IntrinsicOp::SyncStore
                            | IntrinsicOp::SyncFetchAdd
                            | IntrinsicOp::SyncCompareExchange
                            | IntrinsicOp::ManagedCreate
                            | IntrinsicOp::OwnedDynCreate
                            | IntrinsicOp::ThreadScope
                            | IntrinsicOp::SyncInit
                            | IntrinsicOp::ScopedCallback
                            | IntrinsicOp::SyncLoadOrdered(_)
                            | IntrinsicOp::SyncStoreOrdered(_)
                            | IntrinsicOp::SyncFetchAddOrdered(_)
                            | IntrinsicOp::SyncExchangeOrdered(_)
                            | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                            | IntrinsicOp::CNull
                            | IntrinsicOp::CCallback => {}
                        },
                        Callee::Indirect(_)
                        | Callee::Closure { .. }
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_) => {}
                    },
                    Terminator::Goto { .. }
                    | Terminator::Switch { .. }
                    | Terminator::Return { .. }
                    | Terminator::Assert { .. }
                    | Terminator::Unreachable
                    | Terminator::Trap(_) => {}
                }
            }
        }

        while let Some(tid) = ty_queue.pop_front() {
            let Some(kind) = module.tys.get(tid) else {
                continue;
            };
            match kind {
                TyKind::Adt { adt, args } => {
                    if let Some(drop_fn) = module.drop_fn(*adt) {
                        enqueue_fn(drop_fn, &mut reach, &mut fn_queue);
                    }
                    if let Some(abandon_fn) = module.abandon_fn(*adt) {
                        enqueue_fn(abandon_fn, &mut reach, &mut fn_queue);
                    }
                    if let Some(ga) = module.tys.get_args(*args) {
                        for &t in &ga.tys {
                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                        }
                    }
                    if let Some(def) = module.tys.get_adt(*adt) {
                        for v in &def.variants {
                            for f in &v.fields {
                                enqueue_ty(f.ty, &mut visited_tys, &mut ty_queue);
                            }
                        }
                    }
                }
                TyKind::Closure { def, args } => {
                    if let Some(&cfn) = closure_to_fn.get(def) {
                        enqueue_fn(cfn, &mut reach, &mut fn_queue);
                    }
                    if let Some(ga) = module.tys.get_args(*args) {
                        for &t in &ga.tys {
                            enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                        }
                    }
                }
                TyKind::Dyn { def, .. } | TyKind::OwnedDyn { def, .. } => {
                    if let TyKind::OwnedDyn {
                        context: Some(ctx), ..
                    } = kind
                    {
                        enqueue_ty(*ctx, &mut visited_tys, &mut ty_queue);
                    }
                    for (idx, dimpl) in module.dyn_impls.iter().enumerate() {
                        if dimpl.dyn_id == *def && !reach.dyn_impls[idx] {
                            reach.dyn_impls[idx] = true;
                            enqueue_ty(dimpl.concrete_ty, &mut visited_tys, &mut ty_queue);
                            for &mfn in &dimpl.methods {
                                enqueue_fn(mfn, &mut reach, &mut fn_queue);
                            }
                        }
                    }
                }
                TyKind::Tuple(elems) => {
                    for &t in elems {
                        enqueue_ty(t, &mut visited_tys, &mut ty_queue);
                    }
                }
                TyKind::Array { element, .. }
                | TyKind::Slice(element)
                | TyKind::Ref {
                    pointee: element, ..
                }
                | TyKind::ScopePtr {
                    pointee: element, ..
                }
                | TyKind::RawPtr {
                    pointee: element, ..
                }
                | TyKind::Managed(element)
                | TyKind::Desc(element) => {
                    enqueue_ty(*element, &mut visited_tys, &mut ty_queue);
                }
                TyKind::ErrorUnion { ok, err } => {
                    enqueue_ty(*ok, &mut visited_tys, &mut ty_queue);
                    enqueue_ty(*err, &mut visited_tys, &mut ty_queue);
                }
                TyKind::FnPtr { params, result } => {
                    for &p in params {
                        enqueue_ty(p, &mut visited_tys, &mut ty_queue);
                    }
                    enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                }
                TyKind::Opaque(op) => match op {
                    OpaqueTy::Task { result, context } => {
                        reach.uses_tasks = true;
                        enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                        if let Some(ctx) = context {
                            enqueue_ty(*ctx, &mut visited_tys, &mut ty_queue);
                        }
                    }
                    OpaqueTy::Registration { environment } => {
                        reach.uses_regs = true;
                        enqueue_ty(*environment, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::AsyncRegistration { environment } => {
                        reach.uses_aregs = true;
                        enqueue_ty(*environment, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ScopeArena { addr } => match addr {
                        ScopeAddr::Native => reach.uses_scope_arena = true,
                        ScopeAddr::U32 | ScopeAddr::U16 => reach.uses_compact_arena = true,
                    },
                    OpaqueTy::Pool { element: elem } => {
                        reach.uses_pool = true;
                        enqueue_ty(*elem, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::OwnedStore { element: elem }
                    | OpaqueTy::Cell { inner: elem }
                    | OpaqueTy::Mutex { payload: elem }
                    | OpaqueTy::MutexGuard { payload: elem, .. } => {
                        enqueue_ty(*elem, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ForeignCallback { params, result } => {
                        for &p in params {
                            enqueue_ty(p, &mut visited_tys, &mut ty_queue);
                        }
                        enqueue_ty(*result, &mut visited_tys, &mut ty_queue);
                    }
                    OpaqueTy::ByteBuffer
                    | OpaqueTy::ForeignHandle
                    | OpaqueTy::CWideString
                    | OpaqueTy::CVoid
                    | OpaqueTy::SyncCell(_)
                    | OpaqueTy::PoolKey { .. } => {}
                },
                TyKind::Unit
                | TyKind::Bool
                | TyKind::Never
                | TyKind::Int(_)
                | TyKind::Float(_)
                | TyKind::Param(_) => {}
            }
        }
    }

    reach
}
