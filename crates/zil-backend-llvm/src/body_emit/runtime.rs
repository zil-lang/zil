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
    prepare_verified_body_units_with_no_heap(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
        None,
    )
}

/// Prepares a single-CGU freestanding Wasm32 LLVM IR plan pruned strictly from
/// `deployment.fn_id()` with zero host runtime/libc/pthread/Win32 declarations.
///
/// Rejects any [`zil_check::VerifiedWasmDeployment`] whose module seal does not
/// match `verified`.
pub fn prepare_verified_body_units_for_wasm32<'a>(
    verified: &'a VerifiedModule,
    deployment: &zil_check::VerifiedWasmDeployment,
) -> Result<PreparedBodyUnits<'a>, BodyEmitError> {
    if !deployment.belongs_to(verified) {
        return Err(BodyEmitError::new(
            "wasm32 deployment specification does not belong to the supplied VerifiedModule",
        ));
    }
    let module = verified.module();
    if module.target.target != zil_base::ResolvedTarget::Wasm32Unknown {
        return Err(BodyEmitError::new(format!(
            "wasm32 emitter received module for target '{}'",
            module.target.target.canonical_id()
        )));
    }
    let entry = WasmEntryEmitSpec {
        fn_id: deployment.fn_id(),
        abi: deployment.abi(),
        input_window_cap: deployment.link_config().input_window_cap,
    };
    if entry.fn_id.index() >= module.functions.len() {
        return Err(BodyEmitError::new(format!(
            "wasm32 entry FnId({}) out of bounds",
            entry.fn_id.0
        )));
    }
    let fn_count = module.functions.len();
    let syms = compute_stable_fn_symbols(module);
    let static_syms = compute_stable_static_symbols(module);
    let reach = compute_codegen_reachability(module, Some(entry.fn_id));

    let header = format!(
        "; ZIL Verified Body IR -> LLVM 23 IR (wasm32 freestanding)\ntarget triple = \"{}\"\n\n",
        zil_base::ResolvedTarget::Wasm32Unknown.triple()
    );
    let runtime_defs = String::new();
    let runtime_decls = String::new();
    let foreign_header = String::new();

    let unit_of_fn = vec![0usize; fn_count];
    let mut unit_fn_list = Vec::new();
    for (idx, &reachable) in reach.fns.iter().enumerate().take(fn_count) {
        if reachable {
            unit_fn_list.push(idx);
        }
    }
    unit_fn_list.sort_by(|&a, &b| syms[a].cmp(&syms[b]));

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
    let stackless_suspends = vec![false; fn_count];
    let c_callback_wrappers_needed = compute_c_callback_wrappers_needed(
        module,
        &reach.fns,
        zil_base::ResolvedTarget::Wasm32Unknown,
    );

    let header_fp = zil_base::Fingerprint::of(header.as_bytes());
    let runtime_defs_fp = zil_base::Fingerprint::of(runtime_defs.as_bytes());
    let runtime_decls_fp = zil_base::Fingerprint::of(runtime_decls.as_bytes());
    let foreign_header_fp = zil_base::Fingerprint::of(foreign_header.as_bytes());

    Ok(PreparedBodyUnits {
        module,
        target: zil_base::ResolvedTarget::Wasm32Unknown,
        wasm_entry: Some(entry),
        emit_c_main: false,
        custom_entry: false,
        test_harness: false,
        actual_units: 1,
        single_exe: true,
        no_heap: false,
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
        main_fn: None,
        reach,
        unit_of_fn,
        unit_fn_lists: vec![unit_fn_list],
        closure_fn_by_def,
        drop_fn_by_adt,
        stackless_suspends,
        c_callback_wrappers_needed,
    })
}

pub fn prepare_verified_body_units_with_no_heap<'a>(
    verified: &'a VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) -> Result<PreparedBodyUnits<'a>, BodyEmitError> {
    prepare_verified_body_units_with_options(
        verified,
        emit_c_main,
        requested_units,
        entry_name,
        target_triple,
        no_heap,
        false,
    )
}

pub fn prepare_verified_body_units_with_options<'a>(
    verified: &'a VerifiedModule,
    emit_c_main: bool,
    requested_units: usize,
    entry_name: Option<&str>,
    target_triple: &str,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
    test_harness: bool,
) -> Result<PreparedBodyUnits<'a>, BodyEmitError> {
    let module = verified.module();
    let target = zil_base::ResolvedTarget::parse_cli(target_triple).unwrap_or_else(|_| {
        if target_triple.contains("windows") {
            zil_base::ResolvedTarget::WindowsX64
        } else {
            zil_base::ResolvedTarget::LinuxX64
        }
    });
    if module.target.target.is_wasm32() || target.is_wasm32() {
        return Err(BodyEmitError::new(
            "wasm32 modules must be emitted via prepare_verified_body_units_for_wasm32 with a sealed VerifiedWasmDeployment",
        ));
    }
    let is_windows = target == zil_base::ResolvedTarget::WindowsX64;
    let fn_count = module.functions.len();
    let actual_units = if no_heap.is_some() {
        1
    } else {
        requested_units.max(1)
    };

    // Precompute header (target triple, runtime decls, named types, private statics).
    let mut header = String::with_capacity(2048);
    header.push_str("; ZIL Verified Body IR -> LLVM 23 IR\n");
    let _ = writeln!(header, "target triple = \"{target_triple}\"\n");
    header.push_str("declare noalias ptr @calloc(i64, i64) nobuiltin nounwind willreturn\n");
    header.push_str("declare noalias ptr @realloc(ptr, i64) nobuiltin nounwind willreturn\n");
    header.push_str("declare void @free(ptr) nobuiltin nounwind willreturn\n");
    header.push_str("declare void @abort() noreturn cold nounwind\n");
    header.push_str("declare i32 @printf(ptr, ...)\n");
    if is_windows {
        header.push_str("declare void @InitializeSRWLock(ptr)\n");
        header.push_str("declare void @AcquireSRWLockExclusive(ptr)\n");
        header.push_str("declare void @ReleaseSRWLockExclusive(ptr)\n");
        header.push_str("declare void @InitializeConditionVariable(ptr)\n");
        header.push_str("declare i32 @SleepConditionVariableSRW(ptr, ptr, i32, i32)\n");
        header.push_str("declare void @WakeConditionVariable(ptr)\n");
        header.push_str("declare void @WakeAllConditionVariable(ptr)\n");
        header.push_str("declare ptr @_beginthreadex(ptr, i32, ptr, ptr, i32, ptr)\n");
        header.push_str("declare i32 @WaitForSingleObject(ptr, i32)\n");
        header.push_str("declare i32 @CloseHandle(ptr)\n");
        header.push_str("declare i32 @QueryPerformanceCounter(ptr)\n");
        header.push_str("declare i32 @QueryPerformanceFrequency(ptr)\n");
        header.push_str("declare void @GetSystemInfo(ptr)\n");
    } else {
        header.push_str("declare i32 @pthread_create(ptr, ptr, ptr, ptr)\n");
        header.push_str("declare i32 @pthread_detach(i64)\n");
        header.push_str("declare i32 @pthread_join(i64, ptr)\n");
        header.push_str("declare i32 @pthread_mutex_init(ptr, ptr)\n");
        header.push_str("declare i32 @pthread_mutex_destroy(ptr)\n");
        header.push_str("declare i32 @pthread_mutex_lock(ptr)\n");
        header.push_str("declare i32 @pthread_mutex_unlock(ptr)\n");
        header.push_str("declare i32 @pthread_condattr_init(ptr)\n");
        header.push_str("declare i32 @pthread_condattr_setclock(ptr, i32)\n");
        header.push_str("declare i32 @pthread_condattr_destroy(ptr)\n");
        header.push_str("declare i32 @pthread_cond_init(ptr, ptr)\n");
        header.push_str("declare i32 @pthread_cond_wait(ptr, ptr)\n");
        header.push_str("declare i32 @pthread_cond_timedwait(ptr, ptr, ptr)\n");
        header.push_str("declare i32 @pthread_cond_signal(ptr)\n");
        header.push_str("declare i32 @pthread_cond_broadcast(ptr)\n");
        header.push_str("declare i32 @clock_gettime(i32, ptr)\n");
        header.push_str("declare i64 @sysconf(i32)\n");
    }
    header.push_str("%__zil_scope_arena = type { ptr, ptr, ptr, ptr, ptr, i64, ptr, ptr }\n");
    header.push_str("%__zil_scope_seg = type { ptr, i64 }\n");
    header.push_str("%__zil_scope_dtor = type { ptr, ptr, ptr }\n");
    header.push_str("%__zil_compact_arena = type { ptr, ptr, i64, i64, ptr, i64, ptr }\n");
    header.push_str("%__zil_pool = type { ptr, ptr, i64, i64, i64, i64, ptr, i32, i64 }\n");
    header.push_str("%__zil_pool_meta = type { i32, i32 }\n");

    let target_entry = entry_name.unwrap_or("main");
    let custom_entry = target_entry != "main";
    let syms = compute_stable_fn_symbols(module);
    let static_syms = compute_stable_static_symbols(module);
    let mut main_fn: Option<(FnId, String, TyId)> = None;
    let entry_suffix = format!(".{target_entry}");
    for (idx, func) in module.functions.iter().enumerate() {
        let fn_id = FnId::from_index(idx);
        if func.name == target_entry
            && func.sig.params.is_empty()
            && func.sig.role == FnRole::Normal
        {
            main_fn = Some((fn_id, syms[idx].clone(), func.sig.result));
        }
    }
    if main_fn.is_none() {
        for (idx, func) in module.functions.iter().enumerate() {
            let fn_id = FnId::from_index(idx);
            if func.name.ends_with(&entry_suffix)
                && func.sig.params.is_empty()
                && func.sig.role == FnRole::Normal
            {
                main_fn = Some((fn_id, syms[idx].clone(), func.sig.result));
            }
        }
    }
    if test_harness && emit_c_main {
        let Some((_, _, res_ty)) = main_fn else {
            return Err(BodyEmitError::new(format!(
                "test entry `{target_entry}` not found"
            )));
        };
        validate_test_harness_return_type(module, target_entry, res_ty)?;
    }

    let prune_exe = emit_c_main && main_fn.is_some();
    let single_exe = actual_units == 1 && prune_exe;
    let mut reach = if prune_exe {
        compute_codegen_reachability(module, main_fn.as_ref().map(|(id, _, _)| *id))
    } else {
        CodegenReachability::all(module)
    };
    if no_heap.is_some() {
        reach.uses_aligned_heap = false;
    }
    header
        .push_str("%__zil_wait_node = type { i32, i32, i32, i32, ptr, ptr, ptr, ptr, ptr, i64 }\n");
    header.push_str("%__zil_waker = type { i32, i32, ptr, ptr, ptr, ptr, i32 }\n");
    header.push_str("%__zil_park_bucket = type { [8 x i64], ptr, ptr, i32, i32, [5 x i64] }\n");
    header.push_str("%__zil_timer_shard = type { [8 x i64], ptr, i64, i64, i64, [4 x i64] }\n");
    header.push_str("%__zil_worker_q = type { i64, [7 x i64], i64, [7 x i64], [256 x ptr] }\n");
    header.push_str(
        "%__zil_async_scope = type { ptr, i32, i32, ptr, ptr, ptr, i64, ptr, ptr, i32, i32 }\n",
    );
    header.push_str("%__zil_serial_exec = type { [8 x i64], ptr, ptr, i32, i32, ptr, i32 }\n");
    if reach.uses_bounded_async {
        header.push_str("%__zil_async_group = type { i64, i64, i64, i64, i64 }\n");
        header.push_str("%__zil_async_task = type { i32, i32, i32, i32, i32, i32, i32, i64, ptr, ptr, ptr, ptr, ptr, ptr, ptr, %__zil_waker, ptr, i32 }\n");
    } else {
        header.push_str("%__zil_async_task = type { i32, i32, i32, i32, i32, i32, i32, i64, ptr, ptr, ptr, ptr, ptr, ptr, ptr, %__zil_waker }\n");
    }
    header.push_str("%__zil_async_blocking = type { i32, i32, ptr, ptr, ptr, ptr, ptr }\n");
    let runtime_linkage = if single_exe { "internal " } else { "" };

    let mut runtime_defs = String::with_capacity(4096);
    runtime_defs.push_str("@zil_process_argc = global i32 0\n");
    runtime_defs.push_str("@zil_process_argv = global ptr null\n");

    let mut runtime_decls = String::with_capacity(512);
    runtime_decls.push_str("@zil_process_argc = external global i32\n");
    runtime_decls.push_str("@zil_process_argv = external global ptr\n");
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
    if reach.uses_aligned_heap {
        runtime_decls
            .push_str("declare noalias ptr @__zil_aligned_alloc(i64, i64) nounwind willreturn\n");
        runtime_decls.push_str(
            "declare noalias ptr @__zil_aligned_realloc(ptr, i64, i64, i64) nounwind willreturn\n",
        );
        runtime_decls.push_str("declare void @__zil_aligned_free(ptr) nounwind willreturn\n");
    }
    if reach.uses_pool {
        runtime_decls.push_str("declare ptr @__zil_pool_new(i64, i64, ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_alloc_slot(ptr, ptr)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_lookup(ptr, i64)\n");
        runtime_decls.push_str("declare ptr @__zil_pool_remove(ptr, i64)\n");
        runtime_decls.push_str("declare i64 @__zil_pool_len(ptr)\n");
        runtime_decls.push_str("declare void @__zil_pool_drop(ptr)\n");
    }
    if reach.uses_vec {
        runtime_decls
            .push_str("declare noalias ptr @__zil_vec_realloc_or_abort(ptr, i64, i64) nounwind\n");
        runtime_decls.push_str(
            "declare noalias ptr @__zil_vec_try_realloc(ptr, i64, i64) nounwind willreturn\n",
        );
        if reach.uses_aligned_heap {
            runtime_decls.push_str(
                "declare noalias ptr @__zil_vec_realloc_aligned_or_abort(ptr, i64, i64, i64, i64) nounwind\n",
            );
            runtime_decls.push_str(
                "declare noalias ptr @__zil_vec_try_realloc_aligned(ptr, i64, i64, i64, i64) nounwind willreturn\n",
            );
        }
    }
    if reach.uses_stackless_async {
        stackless_rt::emit_stackless_async_runtime_decls(
            &mut runtime_decls,
            reach.uses_bounded_async,
            reach.uses_async_io,
        );
    }
    if reach.uses_async_io {
        if is_windows {
            header.push_str("declare i32 @WSAPoll(ptr, i32, i32)\n");
            header.push_str("declare i32 @WSAStartup(i16, ptr)\n");
            header.push_str("declare i64 @socket(i32, i32, i32)\n");
            header.push_str("declare i32 @ioctlsocket(i64, i32, ptr)\n");
            header.push_str("declare i32 @bind(i64, ptr, i32)\n");
            header.push_str("declare i32 @getsockname(i64, ptr, ptr)\n");
            header.push_str("declare i32 @sendto(i64, ptr, i32, i32, ptr, i32)\n");
            header.push_str("declare i32 @recvfrom(i64, ptr, i32, i32, ptr, ptr)\n");
        } else {
            header.push_str("declare i32 @epoll_create1(i32)\n");
            header.push_str("declare i32 @epoll_ctl(i32, i32, i32, ptr)\n");
            header.push_str("declare i32 @epoll_wait(i32, ptr, i32, i32)\n");
            header.push_str("declare i32 @eventfd(i32, i32)\n");
            header.push_str("declare i32 @eventfd_read(i32, ptr)\n");
            header.push_str("declare i32 @eventfd_write(i32, i64)\n");
        }
    }

    if reach.uses_scope_arena {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}ptr @__zil_scope_arena_new(i64 %_cap) {{\n\
entry:\n\
  %a = call ptr @calloc(i64 1, i64 64)\n\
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
  %segs_tp1 = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 6\n\
  %old_segs1 = load ptr, ptr %segs_p1\n\
  %old_stail1 = load ptr, ptr %segs_tp1\n\
  %rnext_p = getelementptr inbounds %__zil_scope_seg, ptr %rseg, i32 0, i32 0\n\
  store ptr %old_segs1, ptr %rnext_p\n\
  store ptr %rseg, ptr %segs_p1\n\
  %segs_empty1 = icmp eq ptr %old_segs1, null\n\
  %new_stail1 = select i1 %segs_empty1, ptr %rseg, ptr %old_stail1\n\
  store ptr %new_stail1, ptr %segs_tp1\n\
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
  %segs_tp2 = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 6\n\
  %old_segs2 = load ptr, ptr %segs_p2\n\
  %old_stail2 = load ptr, ptr %segs_tp2\n\
  %nnext_p = getelementptr inbounds %__zil_scope_seg, ptr %nseg, i32 0, i32 0\n\
  %ncap_p = getelementptr inbounds %__zil_scope_seg, ptr %nseg, i32 0, i32 1\n\
  store ptr %old_segs2, ptr %nnext_p\n\
  store i64 %cap, ptr %ncap_p\n\
  store ptr %nseg, ptr %segs_p2\n\
  %segs_empty2 = icmp eq ptr %old_segs2, null\n\
  %new_stail2 = select i1 %segs_empty2, ptr %nseg, ptr %old_stail2\n\
  store ptr %new_stail2, ptr %segs_tp2\n\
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
  %dtp = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 7\n\
  %old = load ptr, ptr %dp\n\
  %old_dt = load ptr, ptr %dtp\n\
  %n0 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 0\n\
  %n1 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 1\n\
  %n2 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 2\n\
  store ptr %old, ptr %n0\n\
  store ptr %fn, ptr %n1\n\
  store ptr %slot, ptr %n2\n\
  store ptr %node, ptr %dp\n\
  %dt_empty = icmp eq ptr %old, null\n\
  %new_dt = select i1 %dt_empty, ptr %node, ptr %old_dt\n\
  store ptr %new_dt, ptr %dtp\n\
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
  %st_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 6\n\
  %dt_p = getelementptr inbounds %__zil_scope_arena, ptr %a, i32 0, i32 7\n\
  store ptr null, ptr %cur_p\n\
  store ptr null, ptr %end_p\n\
  %s0 = load ptr, ptr %segs_p\n\
  store ptr null, ptr %segs_p\n\
  store ptr null, ptr %st_p\n\
  store ptr null, ptr %dt_p\n\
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
  br i1 %has_ld, label %dtor_link, label %splice_segs\n\
dtor_link:\n\
  %ldtp = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 7\n\
  %ldt = load ptr, ptr %ldtp\n\
  %dn_p = getelementptr inbounds %__zil_scope_dtor, ptr %ldt, i32 0, i32 0\n\
  %pdp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 3\n\
  %pdtp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 7\n\
  %pd = load ptr, ptr %pdp\n\
  %pdt = load ptr, ptr %pdtp\n\
  store ptr %pd, ptr %dn_p\n\
  store ptr %ld, ptr %pdp\n\
  %pd_empty = icmp eq ptr %pd, null\n\
  %new_pdt = select i1 %pd_empty, ptr %ldt, ptr %pdt\n\
  store ptr %new_pdt, ptr %pdtp\n\
  store ptr null, ptr %ldp\n\
  store ptr null, ptr %ldtp\n\
  br label %splice_segs\n\
splice_segs:\n\
  %lsp = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 2\n\
  %ls = load ptr, ptr %lsp\n\
  %has_ls = icmp ne ptr %ls, null\n\
  br i1 %has_ls, label %seg_link, label %free_lane\n\
seg_link:\n\
  %lstp = getelementptr inbounds %__zil_scope_arena, ptr %lane, i32 0, i32 6\n\
  %lst = load ptr, ptr %lstp\n\
  %sn_p = getelementptr inbounds %__zil_scope_seg, ptr %lst, i32 0, i32 0\n\
  %psp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 2\n\
  %pstp = getelementptr inbounds %__zil_scope_arena, ptr %parent, i32 0, i32 6\n\
  %ps = load ptr, ptr %psp\n\
  %pst = load ptr, ptr %pstp\n\
  store ptr %ps, ptr %sn_p\n\
  store ptr %ls, ptr %psp\n\
  %ps_empty = icmp eq ptr %ps, null\n\
  %new_pst = select i1 %ps_empty, ptr %lst, ptr %pst\n\
  store ptr %new_pst, ptr %pstp\n\
  store ptr null, ptr %lsp\n\
  store ptr null, ptr %lstp\n\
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
  %a = call ptr @calloc(i64 1, i64 56)\n\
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
  %dtp = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 6\n\
  %old = load ptr, ptr %dp\n\
  %old_dt = load ptr, ptr %dtp\n\
  %n0 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 0\n\
  %n1 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 1\n\
  %n2 = getelementptr inbounds %__zil_scope_dtor, ptr %node, i32 0, i32 2\n\
  store ptr %old, ptr %n0\n\
  store ptr %fn, ptr %n1\n\
  store ptr %slot, ptr %n2\n\
  store ptr %node, ptr %dp\n\
  %dt_empty = icmp eq ptr %old, null\n\
  %new_dt = select i1 %dt_empty, ptr %node, ptr %old_dt\n\
  store ptr %new_dt, ptr %dtp\n\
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
  %dt_p = getelementptr inbounds %__zil_compact_arena, ptr %a, i32 0, i32 6\n\
  store i64 1, ptr %cur_p\n\
  store ptr null, ptr %dt_p\n\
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
  %lane = call ptr @calloc(i64 1, i64 56)\n\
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
  br i1 %has_ld, label %dtor_link, label %free_lane\n\
dtor_link:\n\
  %ldtp = getelementptr inbounds %__zil_compact_arena, ptr %lane, i32 0, i32 6\n\
  %ldt = load ptr, ptr %ldtp\n\
  %dn_p = getelementptr inbounds %__zil_scope_dtor, ptr %ldt, i32 0, i32 0\n\
  %pdp = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 4\n\
  %pdtp = getelementptr inbounds %__zil_compact_arena, ptr %parent, i32 0, i32 6\n\
  %pd = load ptr, ptr %pdp\n\
  %pdt = load ptr, ptr %pdtp\n\
  store ptr %pd, ptr %dn_p\n\
  store ptr %ld, ptr %pdp\n\
  %pd_empty = icmp eq ptr %pd, null\n\
  %new_pdt = select i1 %pd_empty, ptr %ldt, ptr %pdt\n\
  store ptr %new_pdt, ptr %pdtp\n\
  store ptr null, ptr %ldp\n\
  store ptr null, ptr %ldtp\n\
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
    if reach.uses_aligned_heap {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}noalias ptr @__zil_aligned_alloc(i64 %sz, i64 %al) noinline nounwind willreturn {{\n\
entry:\n\
  %bad_sz = icmp slt i64 %sz, 0\n\
  %bad_al = icmp sle i64 %al, 0\n\
  %bad = or i1 %bad_sz, %bad_al\n\
  br i1 %bad, label %fail, label %prep\n\
prep:\n\
  %al_sm = icmp ult i64 %al, 8\n\
  %eff_al = select i1 %al_sm, i64 8, i64 %al\n\
  %sz_z = icmp eq i64 %sz, 0\n\
  %eff_sz = select i1 %sz_z, i64 1, i64 %sz\n\
  %max_al = icmp ugt i64 %eff_al, 536870912\n\
  br i1 %max_al, label %fail, label %chk_ov\n\
chk_ov:\n\
  %extra = add i64 %eff_al, 8\n\
  %lim = sub i64 9223372036854775807, %extra\n\
  %ov = icmp ugt i64 %eff_sz, %lim\n\
  br i1 %ov, label %fail, label %do_alloc\n\
do_alloc:\n\
  %tot = add i64 %eff_sz, %extra\n\
  %raw = call ptr @calloc(i64 1, i64 %tot)\n\
  %is_null = icmp eq ptr %raw, null\n\
  br i1 %is_null, label %fail, label %align_ptr\n\
align_ptr:\n\
  %raw_i = ptrtoint ptr %raw to i64\n\
  %base = add i64 %raw_i, 8\n\
  %mask = sub i64 %eff_al, 1\n\
  %bumped = add i64 %base, %mask\n\
  %nmask = xor i64 %mask, -1\n\
  %aligned_i = and i64 %bumped, %nmask\n\
  %delta = sub i64 %aligned_i, %raw_i\n\
  %aligned = getelementptr inbounds i8, ptr %raw, i64 %delta\n\
  %hdr = getelementptr inbounds i8, ptr %aligned, i64 -8\n\
  store ptr %raw, ptr %hdr\n\
  ret ptr %aligned\n\
fail:\n\
  ret ptr null\n\
}}\n\
define {runtime_linkage}void @__zil_aligned_free(ptr %p) noinline nounwind willreturn {{\n\
entry:\n\
  %is_null = icmp eq ptr %p, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  %hdr = getelementptr inbounds i8, ptr %p, i64 -8\n\
  %raw = load ptr, ptr %hdr\n\
  call void @free(ptr %raw)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {runtime_linkage}noalias ptr @__zil_aligned_realloc(ptr %old, i64 %old_sz, i64 %new_sz, i64 %al) noinline nounwind willreturn {{\n\
entry:\n\
  %np = call ptr @__zil_aligned_alloc(i64 %new_sz, i64 %al)\n\
  %ok = icmp ne ptr %np, null\n\
  br i1 %ok, label %chk_old, label %fail\n\
chk_old:\n\
  %no_old = icmp eq ptr %old, null\n\
  br i1 %no_old, label %ret_np, label %prep_copy\n\
prep_copy:\n\
  %use_old = icmp ult i64 %old_sz, %new_sz\n\
  %copy_n = select i1 %use_old, i64 %old_sz, i64 %new_sz\n\
  br label %copy_loop\n\
copy_loop:\n\
  %i = phi i64 [ 0, %prep_copy ], [ %inext, %copy_step ]\n\
  %more = icmp ult i64 %i, %copy_n\n\
  br i1 %more, label %copy_step, label %free_old\n\
copy_step:\n\
  %sp = getelementptr inbounds i8, ptr %old, i64 %i\n\
  %dp = getelementptr inbounds i8, ptr %np, i64 %i\n\
  %b = load i8, ptr %sp\n\
  store i8 %b, ptr %dp\n\
  %inext = add i64 %i, 1\n\
  br label %copy_loop\n\
free_old:\n\
  call void @__zil_aligned_free(ptr %old)\n\
  br label %ret_np\n\
ret_np:\n\
  ret ptr %np\n\
fail:\n\
  ret ptr null\n\
}}\n"
        );
    }
    if reach.uses_vec {
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}noalias ptr @__zil_vec_try_realloc(ptr %old_data, i64 %need, i64 %elem_sz) noinline nounwind willreturn {{\n\
entry:\n\
  %bad_cap = icmp sle i64 %need, 0\n\
  %bad_elem = icmp slt i64 %elem_sz, 0\n\
  %bad = or i1 %bad_cap, %bad_elem\n\
  br i1 %bad, label %fail, label %check_zst\n\
check_zst:\n\
  %is_zst = icmp eq i64 %elem_sz, 0\n\
  br i1 %is_zst, label %zst_alloc, label %mul_check\n\
zst_alloc:\n\
  %zst_ptr = call ptr @realloc(ptr %old_data, i64 1)\n\
  ret ptr %zst_ptr\n\
mul_check:\n\
  %mul = call {{ i64, i1 }} @llvm.smul.with.overflow.i64(i64 %need, i64 %elem_sz)\n\
  %total_bytes = extractvalue {{ i64, i1 }} %mul, 0\n\
  %ov = extractvalue {{ i64, i1 }} %mul, 1\n\
  br i1 %ov, label %fail, label %do_alloc\n\
do_alloc:\n\
  %new_data = call ptr @realloc(ptr %old_data, i64 %total_bytes)\n\
  ret ptr %new_data\n\
fail:\n\
  ret ptr null\n\
}}\n\
define {runtime_linkage}noalias ptr @__zil_vec_realloc_or_abort(ptr %old_data, i64 %new_cap, i64 %elem_sz) noinline nounwind {{\n\
entry:\n\
  %new_data = call ptr @__zil_vec_try_realloc(ptr %old_data, i64 %new_cap, i64 %elem_sz)\n\
  %ok = icmp ne ptr %new_data, null\n\
  br i1 %ok, label %ret_ok, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
ret_ok:\n\
  ret ptr %new_data\n\
}}\n"
        );
        if reach.uses_aligned_heap {
            let _ = writeln!(
                runtime_defs,
                "define {runtime_linkage}noalias ptr @__zil_vec_try_realloc_aligned(ptr %old_data, i64 %old_cap, i64 %need, i64 %elem_sz, i64 %elem_al) noinline nounwind willreturn {{\n\
entry:\n\
  %bad_cap = icmp sle i64 %need, 0\n\
  %bad_elem = icmp slt i64 %elem_sz, 0\n\
  %bad = or i1 %bad_cap, %bad_elem\n\
  br i1 %bad, label %fail, label %check_zst\n\
check_zst:\n\
  %is_zst = icmp eq i64 %elem_sz, 0\n\
  br i1 %is_zst, label %zst_alloc, label %mul_check\n\
zst_alloc:\n\
  %zst_ptr = call ptr @__zil_aligned_realloc(ptr %old_data, i64 1, i64 1, i64 %elem_al)\n\
  ret ptr %zst_ptr\n\
mul_check:\n\
  %mul = call {{ i64, i1 }} @llvm.smul.with.overflow.i64(i64 %need, i64 %elem_sz)\n\
  %total_bytes = extractvalue {{ i64, i1 }} %mul, 0\n\
  %ov = extractvalue {{ i64, i1 }} %mul, 1\n\
  br i1 %ov, label %fail, label %do_alloc\n\
do_alloc:\n\
  %old_bytes = mul i64 %old_cap, %elem_sz\n\
  %new_data = call ptr @__zil_aligned_realloc(ptr %old_data, i64 %old_bytes, i64 %total_bytes, i64 %elem_al)\n\
  ret ptr %new_data\n\
fail:\n\
  ret ptr null\n\
}}\n\
define {runtime_linkage}noalias ptr @__zil_vec_realloc_aligned_or_abort(ptr %old_data, i64 %old_cap, i64 %new_cap, i64 %elem_sz, i64 %elem_al) noinline nounwind {{\n\
entry:\n\
  %new_data = call ptr @__zil_vec_try_realloc_aligned(ptr %old_data, i64 %old_cap, i64 %new_cap, i64 %elem_sz, i64 %elem_al)\n\
  %ok = icmp ne ptr %new_data, null\n\
  br i1 %ok, label %ret_ok, label %oom\n\
oom:\n\
  call void @abort()\n\
  unreachable\n\
ret_ok:\n\
  ret ptr %new_data\n\
}}\n"
            );
        }
    }
    if reach.uses_pool {
        // %__zil_pool = { meta, data, len, cnt, cap, stride, dtor, free_head, align } (72 bytes)
        // %__zil_pool_meta = { gen: i32, tag_or_next: i32 } (8 bytes):
        //   tag_or_next == -1 (0xffffffff): LIVE
        //   tag_or_next == -2 (0xfffffffe): RETIRED (gen wrapped u32::MAX)
        //   tag_or_next == -3 (0xfffffffd): FREE_END (tail of intrusive free list)
        //   tag_or_next in 0..0xfffffffd:   FREE (next free slot index)
        let default_al = heap_default_align(module.target.target.layout());
        let pool_grow_data = if reach.uses_aligned_heap {
            format!(
                "grow_data:\n\
  store ptr %nmeta, ptr %meta_p\n\
  %old_data = load ptr, ptr %data_p\n\
  %dbytes = mul i64 %ncap, %stride\n\
  %al_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 8\n\
  %pal = load i64, ptr %al_p\n\
  %over_al = icmp ugt i64 %pal, {default_al}\n\
  br i1 %over_al, label %grow_data_al, label %grow_data_std\n\
grow_data_al:\n\
  %old_dbytes = mul i64 %cap0, %stride\n\
  %ndata_al = call ptr @__zil_aligned_realloc(ptr %old_data, i64 %old_dbytes, i64 %dbytes, i64 %pal)\n\
  br label %grow_data_merge\n\
grow_data_std:\n\
  %ndata_std = call ptr @realloc(ptr %old_data, i64 %dbytes)\n\
  br label %grow_data_merge\n\
grow_data_merge:\n\
  %ndata = phi ptr [ %ndata_al, %grow_data_al ], [ %ndata_std, %grow_data_std ]\n\
  %d_ok = icmp ne ptr %ndata, null\n\
  br i1 %d_ok, label %grow_ok, label %oom\n"
            )
        } else {
            "grow_data:\n\
  store ptr %nmeta, ptr %meta_p\n\
  %old_data = load ptr, ptr %data_p\n\
  %dbytes = mul i64 %ncap, %stride\n\
  %ndata = call ptr @realloc(ptr %old_data, i64 %dbytes)\n\
  %d_ok = icmp ne ptr %ndata, null\n\
  br i1 %d_ok, label %grow_ok, label %oom\n"
                .to_string()
        };
        let pool_free_data = if reach.uses_aligned_heap {
            format!(
                "free_all:\n\
  call void @free(ptr %meta)\n\
  %fal_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 8\n\
  %fal = load i64, ptr %fal_p\n\
  %f_over = icmp ugt i64 %fal, {default_al}\n\
  br i1 %f_over, label %free_data_al, label %free_data_std\n\
free_data_al:\n\
  call void @__zil_aligned_free(ptr %data)\n\
  br label %free_hdr\n\
free_data_std:\n\
  call void @free(ptr %data)\n\
  br label %free_hdr\n\
free_hdr:\n\
  call void @free(ptr %p)\n\
  br label %done\n"
            )
        } else {
            "free_all:\n\
  call void @free(ptr %meta)\n\
  call void @free(ptr %data)\n\
  call void @free(ptr %p)\n\
  br label %done\n"
                .to_string()
        };
        let _ = writeln!(
            runtime_defs,
            "define {runtime_linkage}ptr @__zil_pool_new(i64 %stride, i64 %align, ptr %dtor) {{\n\
entry:\n\
  %p = call ptr @calloc(i64 1, i64 72)\n\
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
  %fp = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 7\n\
  %ap = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 8\n\
  store i64 %eff, ptr %sp\n\
  store ptr %dtor, ptr %dp\n\
  store i32 -3, ptr %fp\n\
  store i64 %align, ptr %ap\n\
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
  %fh_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 7\n\
  %meta0 = load ptr, ptr %meta_p\n\
  %stride = load i64, ptr %str_p\n\
  %fh = load i32, ptr %fh_p\n\
  %has_free = icmp ne i32 %fh, -3\n\
  br i1 %has_free, label %reuse, label %append\n\
reuse:\n\
  %i = zext i32 %fh to i64\n\
  %st_p = getelementptr inbounds %__zil_pool_meta, ptr %meta0, i64 %i, i32 1\n\
  %next_fh = load i32, ptr %st_p\n\
  store i32 %next_fh, ptr %fh_p\n\
  store i32 -1, ptr %st_p\n\
  %rgen_p = getelementptr inbounds %__zil_pool_meta, ptr %meta0, i64 %i, i32 0\n\
  %rgen = load i32, ptr %rgen_p\n\
  %rlen = load i64, ptr %len_p\n\
  %rlen1 = add i64 %rlen, 1\n\
  store i64 %rlen1, ptr %len_p\n\
  %rgen64 = zext i32 %rgen to i64\n\
  %rhi = shl i64 %rgen64, 32\n\
  %rkey = or i64 %rhi, %i\n\
  store i64 %rkey, ptr %out_key\n\
  %rdata = load ptr, ptr %data_p\n\
  %roff = mul i64 %i, %stride\n\
  %rslot = getelementptr inbounds i8, ptr %rdata, i64 %roff\n\
  ret ptr %rslot\n\
append:\n\
  %cnt0 = load i64, ptr %cnt_p\n\
  %full32 = icmp uge i64 %cnt0, 4294967293\n\
  br i1 %full32, label %oom, label %chk_cap\n\
chk_cap:\n\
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
{pool_grow_data}\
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
  store i32 -1, ptr %ns_p\n\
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
  %st = load i32, ptr %s_p\n\
  %sg = load i32, ptr %g_p\n\
  %live = icmp eq i32 %st, -1\n\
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
  %st = load i32, ptr %s_p\n\
  %sg = load i32, ptr %g_p\n\
  %live = icmp eq i32 %st, -1\n\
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
  store i32 -2, ptr %s_p\n\
  br label %ret_slot\n\
bump_gen:\n\
  %ng = add i32 %sg, 1\n\
  store i32 %ng, ptr %g_p\n\
  %fh_p = getelementptr inbounds %__zil_pool, ptr %p, i32 0, i32 7\n\
  %old_fh = load i32, ptr %fh_p\n\
  store i32 %old_fh, ptr %s_p\n\
  store i32 %idx32, ptr %fh_p\n\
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
  %st = load i32, ptr %s_p\n\
  %live = icmp eq i32 %st, -1\n\
  br i1 %live, label %dcall, label %dnext\n\
dcall:\n\
  %off = mul i64 %i, %stride\n\
  %slot = getelementptr inbounds i8, ptr %data, i64 %off\n\
  call void %dtor(ptr %slot)\n\
  br label %dnext\n\
dnext:\n\
  %inext = add i64 %i, 1\n\
  br label %dloop\n\
{pool_free_data}\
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
            reach.uses_bounded_async,
            reach.uses_async_io,
            no_heap,
        );
    }
    let _ = runtime_linkage;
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
            "InitializeConditionVariable",
            "SleepConditionVariableSRW",
            "WakeConditionVariable",
            "WakeAllConditionVariable",
            "_beginthreadex",
            "WaitForSingleObject",
            "CloseHandle",
            "QueryPerformanceCounter",
            "QueryPerformanceFrequency",
            "GetSystemInfo",
        ]);
        if reach.uses_async_io {
            emitted_foreigns.extend([
                "WSAPoll",
                "WSAStartup",
                "socket",
                "ioctlsocket",
                "bind",
                "getsockname",
                "sendto",
                "recvfrom",
            ]);
        }
    } else {
        emitted_foreigns.extend([
            "pthread_create",
            "pthread_detach",
            "pthread_join",
            "pthread_mutex_init",
            "pthread_mutex_destroy",
            "pthread_mutex_lock",
            "pthread_mutex_unlock",
            "pthread_condattr_init",
            "pthread_condattr_setclock",
            "pthread_condattr_destroy",
            "pthread_cond_init",
            "pthread_cond_wait",
            "pthread_cond_timedwait",
            "pthread_cond_signal",
            "pthread_cond_broadcast",
            "clock_gettime",
            "sysconf",
        ]);
        if reach.uses_async_io {
            emitted_foreigns.extend([
                "epoll_create1",
                "epoll_ctl",
                "epoll_wait",
                "eventfd",
                "eventfd_read",
                "eventfd_write",
            ]);
        }
    }
    if !is_windows
        && module
            .foreigns
            .iter()
            .any(|f| f.symbol == "zil_posix_openat_mode")
    {
        emitted_foreigns.insert("openat");
        let _ = writeln!(
            foreign_header,
            "declare i32 @openat(i32, ptr, i32, ...) nonlazybind"
        );
    }
    for f in &module.foreigns {
        if !emitted_foreigns.insert(f.symbol.as_str()) {
            continue;
        }
        if !is_windows && f.symbol == "zil_posix_openat_mode" {
            let _ = writeln!(
                foreign_header,
                "define internal i32 @zil_posix_openat_mode(i32 %dirfd, ptr %path, i32 %flags, i32 %mode) {{"
            );
            let _ = writeln!(foreign_header, "entry:");
            let _ = writeln!(
                foreign_header,
                "  %fd = call i32 (i32, ptr, i32, ...) @openat(i32 %dirfd, ptr %path, i32 %flags, i32 %mode)"
            );
            let _ = writeln!(foreign_header, "  ret i32 %fd");
            let _ = writeln!(foreign_header, "}}");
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
        let ret = llvm_ty(module, f.result)?;
        let ret_ext = if ret == "void" {
            ""
        } else {
            c_abi_ret_prefix(target, &module.tys, f.result)
        };
        let mut params = Vec::with_capacity(f.params.len());
        for &p in &f.params {
            let t = llvm_ty(module, p)?;
            if t != "void" {
                let ext = c_abi_param_suffix(target, &module.tys, p);
                params.push(format!("{t}{ext}"));
            }
        }
        let nonlazy = if is_windows { "" } else { " nonlazybind" };
        let _ = writeln!(
            foreign_header,
            "declare {ret_ext}{ret} @{}({}){nonlazy}",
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
    let c_callback_wrappers_needed = compute_c_callback_wrappers_needed(module, &reach.fns, target);

    let header_fp = zil_base::Fingerprint::of(header.as_bytes());
    let runtime_defs_fp = zil_base::Fingerprint::of(runtime_defs.as_bytes());
    let runtime_decls_fp = zil_base::Fingerprint::of(runtime_decls.as_bytes());
    let foreign_header_fp = zil_base::Fingerprint::of(foreign_header.as_bytes());

    Ok(PreparedBodyUnits {
        module,
        target,
        wasm_entry: None,
        emit_c_main,
        custom_entry,
        test_harness,
        actual_units,
        single_exe,
        no_heap: no_heap.is_some(),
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
        c_callback_wrappers_needed,
    })
}
