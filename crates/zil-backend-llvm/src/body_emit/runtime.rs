use super::*;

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
        header.push_str("declare void @Sleep(i32)\n");
        header.push_str("%__zil_task_hdr = type { i32, ptr, ptr, ptr, ptr, ptr, ptr }\n");
    } else {
        header.push_str("declare i32 @getcontext(ptr)\n");
        header.push_str("declare void @makecontext(ptr, ptr, i32, ...)\n");
        header.push_str("declare i32 @swapcontext(ptr, ptr)\n");
        header.push_str("declare i32 @mprotect(ptr, i64, i32)\n");
        header.push_str("declare i32 @pthread_create(ptr, ptr, ptr, ptr)\n");
        header.push_str("declare i32 @pthread_join(i64, ptr)\n");
        header.push_str("declare i32 @sched_yield()\n");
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
    header.push_str("%__zil_async_scope = type { ptr }\n");
    header.push_str("%__zil_async_task = type { i32, i32, i32, i32, i32, i32, i32, i64, ptr, ptr, ptr, ptr, ptr, ptr, ptr }\n");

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
    if reach.uses_stackless_async {
        stackless_rt::emit_stackless_async_runtime_decls(&mut runtime_decls);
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
    if reach.uses_stackless_async {
        stackless_rt::emit_stackless_async_runtime_defs(
            &mut runtime_defs,
            runtime_linkage,
            is_windows,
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
    let mut emitted_foreigns =
        std::collections::BTreeSet::from(["calloc", "realloc", "free", "abort", "printf"]);
    if is_windows {
        emitted_foreigns.extend([
            "InitializeSRWLock",
            "AcquireSRWLockExclusive",
            "ReleaseSRWLockExclusive",
            "_beginthreadex",
            "WaitForSingleObject",
            "CloseHandle",
            "ConvertThreadToFiber",
            "CreateFiberEx",
            "SwitchToFiber",
            "DeleteFiber",
            "Sleep",
        ]);
    } else {
        emitted_foreigns.extend([
            "getcontext",
            "makecontext",
            "swapcontext",
            "mprotect",
            "pthread_create",
            "pthread_join",
            "sched_yield",
            "pthread_mutex_init",
            "pthread_mutex_destroy",
            "pthread_mutex_lock",
            "pthread_mutex_unlock",
        ]);
    }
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

    let stackless_suspends = compute_stackless_suspends(module, &closure_fn_by_def);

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
        stackless_suspends,
    })
}
