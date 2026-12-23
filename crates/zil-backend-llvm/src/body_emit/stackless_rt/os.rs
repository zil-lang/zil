//! Cross-platform OS synchronization, monotonic clock, CPU count, and detached
//! thread primitives for Linux x86_64 (`pthread` + `CLOCK_MONOTONIC`) and
//! Windows x64 (`SRWLOCK` + `CONDITION_VARIABLE` + `QPC` + `_beginthreadex`).

pub(super) fn emit_defs(out: &mut String, is_windows: bool) {
    if is_windows {
        emit_windows_defs(out);
    } else {
        emit_linux_defs(out);
    }
}

fn emit_linux_defs(out: &mut String) {
    out.push_str(
        "\ndefine internal i64 @__zil_os_now_ns() {\n\
entry:\n\
  %ts = alloca { i64, i64 }\n\
  store { i64, i64 } zeroinitializer, ptr %ts\n\
  %rc = call i32 @clock_gettime(i32 1, ptr %ts)\n\
  %ok = icmp eq i32 %rc, 0\n\
  br i1 %ok, label %calc, label %zero\n\
calc:\n\
  %sp = getelementptr inbounds { i64, i64 }, ptr %ts, i32 0, i32 0\n\
  %np = getelementptr inbounds { i64, i64 }, ptr %ts, i32 0, i32 1\n\
  %sec = load i64, ptr %sp\n\
  %nsec = load i64, ptr %np\n\
  %s_ns = mul i64 %sec, 1000000000\n\
  %tot = add i64 %s_ns, %nsec\n\
  ret i64 %tot\n\
zero:\n\
  ret i64 0\n\
}\n\
define internal i32 @__zil_os_worker_count() {\n\
entry:\n\
  %raw = call i64 @sysconf(i32 84)\n\
  %lt2 = icmp slt i64 %raw, 2\n\
  %c1 = select i1 %lt2, i64 2, i64 %raw\n\
  %gt16 = icmp sgt i64 %c1, 16\n\
  %c2 = select i1 %gt16, i64 16, i64 %c1\n\
  %res = trunc i64 %c2 to i32\n\
  ret i32 %res\n\
}\n\
define internal void @__zil_os_mu_init(ptr %mu) {\n\
entry:\n\
  %rc = call i32 @pthread_mutex_init(ptr %mu, ptr null)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_lock(ptr %mu) {\n\
entry:\n\
  %rc = call i32 @pthread_mutex_lock(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_unlock(ptr %mu) {\n\
entry:\n\
  %rc = call i32 @pthread_mutex_unlock(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_destroy(ptr %mu) {\n\
entry:\n\
  %rc = call i32 @pthread_mutex_destroy(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_init(ptr %cv) {\n\
entry:\n\
  %attr = alloca [2 x i64]\n\
  store [2 x i64] zeroinitializer, ptr %attr\n\
  %r1 = call i32 @pthread_condattr_init(ptr %attr)\n\
  %r2 = call i32 @pthread_condattr_setclock(ptr %attr, i32 1)\n\
  %r3 = call i32 @pthread_cond_init(ptr %cv, ptr %attr)\n\
  %r4 = call i32 @pthread_condattr_destroy(ptr %attr)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_wait(ptr %cv, ptr %mu) {\n\
entry:\n\
  %rc = call i32 @pthread_cond_wait(ptr %cv, ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_timedwait_ns(ptr %cv, ptr %mu, i64 %deadline_ns) {\n\
entry:\n\
  %ts = alloca { i64, i64 }\n\
  %sec = udiv i64 %deadline_ns, 1000000000\n\
  %nsec = urem i64 %deadline_ns, 1000000000\n\
  %sp = getelementptr inbounds { i64, i64 }, ptr %ts, i32 0, i32 0\n\
  %np = getelementptr inbounds { i64, i64 }, ptr %ts, i32 0, i32 1\n\
  store i64 %sec, ptr %sp\n\
  store i64 %nsec, ptr %np\n\
  %rc = call i32 @pthread_cond_timedwait(ptr %cv, ptr %mu, ptr %ts)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_signal(ptr %cv) {\n\
entry:\n\
  %rc = call i32 @pthread_cond_signal(ptr %cv)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_broadcast(ptr %cv) {\n\
entry:\n\
  %rc = call i32 @pthread_cond_broadcast(ptr %cv)\n\
  ret void\n\
}\n\
define internal i1 @__zil_os_spawn_detached(ptr %fn_p, ptr %arg) {\n\
entry:\n\
  %tid = alloca i64\n\
  store i64 0, ptr %tid\n\
  %rc = call i32 @pthread_create(ptr %tid, ptr null, ptr %fn_p, ptr %arg)\n\
  %ok = icmp eq i32 %rc, 0\n\
  br i1 %ok, label %det, label %fail\n\
det:\n\
  %tval = load i64, ptr %tid\n\
  %drc = call i32 @pthread_detach(i64 %tval)\n\
  ret i1 true\n\
fail:\n\
  ret i1 false\n\
}\n",
    );
}

fn emit_windows_defs(out: &mut String) {
    out.push_str(
        "\ndefine internal i64 @__zil_os_now_ns() {\n\
entry:\n\
  %cp = alloca i64\n\
  %fp = alloca i64\n\
  store i64 0, ptr %cp\n\
  store i64 0, ptr %fp\n\
  %rc1 = call i32 @QueryPerformanceCounter(ptr %cp)\n\
  %rc2 = call i32 @QueryPerformanceFrequency(ptr %fp)\n\
  %c = load i64, ptr %cp\n\
  %f = load i64, ptr %fp\n\
  %f_pos = icmp sgt i64 %f, 0\n\
  br i1 %f_pos, label %calc, label %zero\n\
calc:\n\
  %sec = udiv i64 %c, %f\n\
  %rem = urem i64 %c, %f\n\
  %s_ns = mul i64 %sec, 1000000000\n\
  %r_scaled = mul i64 %rem, 1000000000\n\
  %r_ns = udiv i64 %r_scaled, %f\n\
  %tot = add i64 %s_ns, %r_ns\n\
  ret i64 %tot\n\
zero:\n\
  ret i64 0\n\
}\n\
define internal i32 @__zil_os_worker_count() {\n\
entry:\n\
  %si = alloca [16 x i32]\n\
  store [16 x i32] zeroinitializer, ptr %si\n\
  call void @GetSystemInfo(ptr %si)\n\
  %np = getelementptr inbounds [16 x i32], ptr %si, i32 0, i32 8\n\
  %raw = load i32, ptr %np\n\
  %lt2 = icmp slt i32 %raw, 2\n\
  %c1 = select i1 %lt2, i32 2, i32 %raw\n\
  %gt16 = icmp sgt i32 %c1, 16\n\
  %c2 = select i1 %gt16, i32 16, i32 %c1\n\
  ret i32 %c2\n\
}\n\
define internal void @__zil_os_mu_init(ptr %mu) {\n\
entry:\n\
  call void @InitializeSRWLock(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_lock(ptr %mu) {\n\
entry:\n\
  call void @AcquireSRWLockExclusive(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_unlock(ptr %mu) {\n\
entry:\n\
  call void @ReleaseSRWLockExclusive(ptr %mu)\n\
  ret void\n\
}\n\
define internal void @__zil_os_mu_destroy(ptr %mu) {\n\
entry:\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_init(ptr %cv) {\n\
entry:\n\
  call void @InitializeConditionVariable(ptr %cv)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_wait(ptr %cv, ptr %mu) {\n\
entry:\n\
  %rc = call i32 @SleepConditionVariableSRW(ptr %cv, ptr %mu, i32 -1, i32 0)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_timedwait_ns(ptr %cv, ptr %mu, i64 %deadline_ns) {\n\
entry:\n\
  %now = call i64 @__zil_os_now_ns()\n\
  %expired = icmp uge i64 %now, %deadline_ns\n\
  br i1 %expired, label %done, label %do_wait\n\
do_wait:\n\
  %delta = sub i64 %deadline_ns, %now\n\
  %round = add i64 %delta, 999999\n\
  %ms64 = udiv i64 %round, 1000000\n\
  %is0 = icmp eq i64 %ms64, 0\n\
  %ms1 = select i1 %is0, i64 1, i64 %ms64\n\
  %capped = icmp ugt i64 %ms1, 60000\n\
  %ms_clamped = select i1 %capped, i64 60000, i64 %ms1\n\
  %ms32 = trunc i64 %ms_clamped to i32\n\
  %rc = call i32 @SleepConditionVariableSRW(ptr %cv, ptr %mu, i32 %ms32, i32 0)\n\
  br label %done\n\
done:\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_signal(ptr %cv) {\n\
entry:\n\
  call void @WakeConditionVariable(ptr %cv)\n\
  ret void\n\
}\n\
define internal void @__zil_os_cv_broadcast(ptr %cv) {\n\
entry:\n\
  call void @WakeAllConditionVariable(ptr %cv)\n\
  ret void\n\
}\n\
define internal i1 @__zil_os_spawn_detached(ptr %fn_p, ptr %arg) {\n\
entry:\n\
  %h = call ptr @_beginthreadex(ptr null, i32 0, ptr %fn_p, ptr %arg, i32 0, ptr null)\n\
  %ok = icmp ne ptr %h, null\n\
  br i1 %ok, label %close_h, label %fail\n\
close_h:\n\
  %crc = call i32 @CloseHandle(ptr %h)\n\
  ret i1 true\n\
fail:\n\
  ret i1 false\n\
}\n",
    );
}
