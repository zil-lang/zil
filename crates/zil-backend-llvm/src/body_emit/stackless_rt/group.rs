//! Optional bounded `TaskGroup` (`task.Group`) & one-shot reservation helpers
//! (`spec/async.md §4.5–§4.6, §10.2`).
//!
//! Emitted ONLY when `uses_bounded_async == true` so ordinary host builds pay
//! zero code-size or field-layout overhead.
//!
//! Layout `%__zil_async_group = { i64 cap, i64 avail, i64 reserved, i64 active, i64 pending }`.
//! Bounded fields on `%__zil_async_task`: `16: ptr group`, `17: i32 group_released`.

use std::fmt::Write as _;

pub(super) fn emit_decls(out: &mut String) {
    out.push_str("declare ptr @__zil_async_group_new(i64)\n");
    out.push_str("declare void @__zil_async_group_drop(ptr)\n");
    out.push_str("declare i64 @__zil_async_group_capacity(ptr)\n");
    out.push_str("declare i64 @__zil_async_group_available(ptr)\n");
    out.push_str("declare ptr @__zil_async_group_try_reserve(ptr)\n");
    out.push_str("declare void @__zil_async_reservation_drop(ptr)\n");
    out.push_str("declare ptr @__zil_async_scope_alloc_task_reserved(ptr, ptr, i64)\n");
    out.push_str(
        "declare ptr @__zil_async_task_spawn_reserved(ptr, ptr, ptr, i32, ptr, ptr, ptr, ptr, ptr)\n",
    );
    out.push_str("declare void @__zil_async_task_release_group(ptr)\n");
}

pub(super) fn emit_defs(
    out: &mut String,
    linkage: &str,
    no_heap: Option<zil_base::NoHeapAsyncStoragePlan>,
) {
    if let Some(plan) = no_heap {
        let g_slots = plan.group_slots.max(1);
        let _ = write!(
            out,
            "\n@__zil_noheap_groups = internal global [{g_slots} x %__zil_async_group] zeroinitializer, align 8\n\
@__zil_noheap_group_used = internal global [{g_slots} x i32] zeroinitializer, align 4\n\
define {linkage}ptr @__zil_async_group_new(i64 %cap) {{\n\
entry:\n\
  %is_pos = icmp sgt i64 %cap, 0\n\
  %eff = select i1 %is_pos, i64 %cap, i64 0\n\
  br label %scan\n\
scan:\n\
  %idx = phi i64 [ 0, %entry ], [ %idx1, %next ]\n\
  %more = icmp ult i64 %idx, {g_slots}\n\
  br i1 %more, label %try_slot, label %fail\n\
try_slot:\n\
  %up = getelementptr inbounds [{g_slots} x i32], ptr @__zil_noheap_group_used, i64 0, i64 %idx\n\
  %cas = cmpxchg ptr %up, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %ok, label %next\n\
next:\n\
  %idx1 = add i64 %idx, 1\n\
  br label %scan\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
ok:\n\
  %g = getelementptr inbounds [{g_slots} x %__zil_async_group], ptr @__zil_noheap_groups, i64 0, i64 %idx\n\
  %cap_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 0\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 2\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 3\n\
  %pd_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 4\n\
  store i64 %eff, ptr %cap_p\n\
  store atomic i64 %eff, ptr %av_p release, align 8\n\
  store i64 0, ptr %rs_p\n\
  store i64 0, ptr %ac_p\n\
  store i64 0, ptr %pd_p\n\
  ret ptr %g\n\
}}\n\
define {linkage}void @__zil_async_group_drop(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  %base_i = ptrtoint ptr @__zil_noheap_groups to i64\n\
  %g_i = ptrtoint ptr %g to i64\n\
  %diff = sub i64 %g_i, %base_i\n\
  %sz_p = getelementptr %__zil_async_group, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %idx = udiv i64 %diff, %sz\n\
  %ok = icmp ult i64 %idx, {g_slots}\n\
  br i1 %ok, label %rel, label %done\n\
rel:\n\
  %up = getelementptr inbounds [{g_slots} x i32], ptr @__zil_noheap_group_used, i64 0, i64 %idx\n\
  store atomic i32 0, ptr %up release, align 4\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    } else {
        let _ = write!(
            out,
            "\ndefine {linkage}ptr @__zil_async_group_new(i64 %cap) {{\n\
entry:\n\
  %is_pos = icmp sgt i64 %cap, 0\n\
  %eff = select i1 %is_pos, i64 %cap, i64 0\n\
  %sz_p = getelementptr %__zil_async_group, ptr null, i32 1\n\
  %sz = ptrtoint ptr %sz_p to i64\n\
  %g = call ptr @calloc(i64 1, i64 %sz)\n\
  %oom = icmp eq ptr %g, null\n\
  br i1 %oom, label %fail, label %ok\n\
fail:\n\
  call void @abort()\n\
  unreachable\n\
ok:\n\
  %cap_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 0\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  store i64 %eff, ptr %cap_p\n\
  store atomic i64 %eff, ptr %av_p release, align 8\n\
  ret ptr %g\n\
}}\n\
define {linkage}void @__zil_async_group_drop(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %done, label %do_free\n\
do_free:\n\
  call void @free(ptr %g)\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n"
        );
    }
    let try_reserve_null_ir = if no_heap.is_some() {
        "  %slot = call ptr @__zil_noheap_try_reserve_slot()\n\
  ret ptr %slot\n"
    } else {
        "  %sent = inttoptr i64 1 to ptr\n\
  ret ptr %sent\n"
    };
    let try_reserve_acquired_ir = if no_heap.is_some() {
        "  %gslot = call ptr @__zil_noheap_try_reserve_group_slot()\n\
  %got_gslot = icmp ne ptr %gslot, null\n\
  br i1 %got_gslot, label %bind_gslot, label %rollback_avail\n\
rollback_avail:\n\
  %__rb = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  ret ptr null\n\
bind_gslot:\n\
  %sgrp_p = getelementptr inbounds %__zil_async_task, ptr %gslot, i32 0, i32 16\n\
  store ptr %g, ptr %sgrp_p\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 2\n\
  %__r1 = atomicrmw add ptr %rs_p, i64 1 release, align 8\n\
  ret ptr %gslot\n"
    } else {
        "  %rs_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 2\n\
  %__r1 = atomicrmw add ptr %rs_p, i64 1 release, align 8\n\
  ret ptr %g\n"
    };
    let res_drop_ir = if no_heap.is_some() {
        "entry:\n\
  %is_null = icmp eq ptr %res, null\n\
  br i1 %is_null, label %done, label %chk_slot\n\
chk_slot:\n\
  %is_slot = call i1 @__zil_noheap_is_task_slot(ptr %res)\n\
  br i1 %is_slot, label %release_noheap_slot, label %chk_grp\n\
release_noheap_slot:\n\
  %sgrp_p = getelementptr inbounds %__zil_async_task, ptr %res, i32 0, i32 16\n\
  %sg = load ptr, ptr %sgrp_p\n\
  store ptr null, ptr %sgrp_p\n\
  call void @__zil_noheap_unreserve_slot(ptr %res)\n\
  %has_sg = icmp ne ptr %sg, null\n\
  br i1 %has_sg, label %release_slot, label %done\n\
chk_grp:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %skip = icmp ule i64 %ri, 1\n\
  br i1 %skip, label %done, label %release_slot\n\
release_slot:\n\
  %grp_rel = phi ptr [ %sg, %release_noheap_slot ], [ %res, %chk_grp ]\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %grp_rel, i32 0, i32 2\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %grp_rel, i32 0, i32 1\n\
  %__r1 = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__r2 = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n"
    } else {
        "entry:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %skip = icmp ule i64 %ri, 1\n\
  br i1 %skip, label %done, label %release_slot\n\
release_slot:\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 2\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 1\n\
  %__r1 = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__r2 = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n"
    };
    let spawn_res_ir = if no_heap.is_some() {
        "entry:\n\
  %is_slot = call i1 @__zil_noheap_is_task_slot(ptr %res)\n\
  br i1 %is_slot, label %slot_check, label %chk_grp\n\
slot_check:\n\
  %sgrp_p = getelementptr inbounds %__zil_async_task, ptr %task_mem, i32 0, i32 16\n\
  %sg = load ptr, ptr %sgrp_p\n\
  %has_sg = icmp ne ptr %sg, null\n\
  br i1 %has_sg, label %bounded, label %unbounded\n\
chk_grp:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %is_grp = icmp ugt i64 %ri, 1\n\
  br i1 %is_grp, label %bounded, label %unbounded\n\
bounded:\n\
  %grp_use = phi ptr [ %sg, %slot_check ], [ %res, %chk_grp ]\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %grp_use, i32 0, i32 2\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %grp_use, i32 0, i32 3\n\
  %__r = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__a = atomicrmw add ptr %ac_p, i64 1 release, align 8\n\
  %tb = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %grp_use, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tb\n\
unbounded:\n\
  %tu = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tu\n"
    } else {
        "entry:\n\
  %ri = ptrtoint ptr %res to i64\n\
  %is_grp = icmp ugt i64 %ri, 1\n\
  br i1 %is_grp, label %bounded, label %unbounded\n\
bounded:\n\
  %rs_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 2\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %res, i32 0, i32 3\n\
  %__r = atomicrmw sub ptr %rs_p, i64 1 acq_rel, align 8\n\
  %__a = atomicrmw add ptr %ac_p, i64 1 release, align 8\n\
  %tb = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr %res, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tb\n\
unbounded:\n\
  %tu = call ptr @__zil_async_task_spawn_impl(ptr %scope, ptr null, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn)\n\
  ret ptr %tu\n"
    };
    let _ = write!(
        out,
        "define {linkage}i64 @__zil_async_group_capacity(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %zero, label %load_cap\n\
zero:\n\
  ret i64 0\n\
load_cap:\n\
  %cap_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 0\n\
  %cap = load i64, ptr %cap_p\n\
  ret i64 %cap\n\
}}\n\
define {linkage}i64 @__zil_async_group_available(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %zero, label %load_av\n\
zero:\n\
  ret i64 0\n\
load_av:\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  %av = load atomic i64, ptr %av_p acquire, align 8\n\
  ret i64 %av\n\
}}\n\
define {linkage}ptr @__zil_async_group_try_reserve(ptr %g) {{\n\
entry:\n\
  %is_null = icmp eq ptr %g, null\n\
  br i1 %is_null, label %host_unbounded, label %try_loop\n\
host_unbounded:\n\
{try_reserve_null_ir}\
try_loop:\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %g, i32 0, i32 1\n\
  %cur = load atomic i64, ptr %av_p acquire, align 8\n\
  %empty = icmp sle i64 %cur, 0\n\
  br i1 %empty, label %full, label %cas\n\
cas:\n\
  %next = sub i64 %cur, 1\n\
  %res = cmpxchg ptr %av_p, i64 %cur, i64 %next acq_rel acquire\n\
  %ok = extractvalue {{ i64, i1 }} %res, 1\n\
  br i1 %ok, label %acquired, label %try_loop\n\
acquired:\n\
{try_reserve_acquired_ir}\
full:\n\
  ret ptr null\n\
}}\n\
define {linkage}void @__zil_async_reservation_drop(ptr %res) {{\n\
{res_drop_ir}\
}}\n\
define internal void @__zil_async_task_mark_pending(ptr %task) {{\n\
entry:\n\
  %grp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 16\n\
  %grp = load ptr, ptr %grp_p\n\
  %is_null = icmp eq ptr %grp, null\n\
  br i1 %is_null, label %done, label %shift\n\
shift:\n\
  %ac_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 3\n\
  %pd_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 4\n\
  %__a = atomicrmw sub ptr %ac_p, i64 1 acq_rel, align 8\n\
  %__p = atomicrmw add ptr %pd_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define internal ptr @__zil_async_task_claim_group(ptr %task) {{\n\
entry:\n\
  %is_null = icmp eq ptr %task, null\n\
  br i1 %is_null, label %ret_null, label %load_g\n\
load_g:\n\
  %grp_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 16\n\
  %grp = load ptr, ptr %grp_p\n\
  %no_g = icmp eq ptr %grp, null\n\
  br i1 %no_g, label %ret_null, label %once\n\
once:\n\
  %rel_p = getelementptr inbounds %__zil_async_task, ptr %task, i32 0, i32 17\n\
  %cas = cmpxchg ptr %rel_p, i32 0, i32 1 acq_rel acquire\n\
  %won = extractvalue {{ i32, i1 }} %cas, 1\n\
  br i1 %won, label %ret_grp, label %ret_null\n\
ret_grp:\n\
  ret ptr %grp\n\
ret_null:\n\
  ret ptr null\n\
}}\n\
define internal void @__zil_async_group_finish_release(ptr %grp) {{\n\
entry:\n\
  %is_null = icmp eq ptr %grp, null\n\
  br i1 %is_null, label %done, label %ret_slot\n\
ret_slot:\n\
  %pd_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 4\n\
  %av_p = getelementptr inbounds %__zil_async_group, ptr %grp, i32 0, i32 1\n\
  %__p = atomicrmw sub ptr %pd_p, i64 1 acq_rel, align 8\n\
  %__a = atomicrmw add ptr %av_p, i64 1 release, align 8\n\
  br label %done\n\
done:\n\
  ret void\n\
}}\n\
define {linkage}void @__zil_async_task_release_group(ptr %task) {{\n\
entry:\n\
  %grp = call ptr @__zil_async_task_claim_group(ptr %task)\n\
  call void @__zil_async_group_finish_release(ptr %grp)\n\
  ret void\n\
}}\n\
define {linkage}ptr @__zil_async_task_spawn_reserved(ptr %scope, ptr %res, ptr %task_mem, i32 %pinned, ptr %frame, ptr %poll_fn, ptr %drop_fn, ptr %res_ptr, ptr %res_drop_fn) {{\n\
{spawn_res_ir}\
}}\n"
    );
}
