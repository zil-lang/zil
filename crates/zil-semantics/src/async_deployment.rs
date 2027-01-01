//! Static deployment-policy, capacity, and RAM upper-bound verifier
//! (`spec/async.md §10.3–§10.4`).
//!
//! Shared by `zil-semantics` and `zil-check` so the independent checker enforces
//! bare-metal, zero-heap, fallible-capacity, and RAM-budget constraints directly
//! from Body IR without trusting solver certificates. Ordinary host builds where
//! `AsyncDeploymentPolicy::is_active() == false` skip this pass completely (`§10.2`).

use std::collections::{HashMap, HashSet, VecDeque};

use zil_base::{
    AsyncCapacityReport, AsyncDeploymentPolicy, AsyncEntryLayout, NoHeapAsyncStoragePlan,
};
use zil_ir::body::{
    AdtKind, Callee, ClosureId, ConstValue, FnId, InstructionKind, IntrinsicOp, Local, Module,
    Mutability, OpaqueTy, Operand, PlaceRoot, Rvalue, ScopeAddr, Terminator, TyId, TyKind, TyTable,
};

use crate::async_verify::compute_stackless_suspend_summary;

/// Diagnostic error returned when a module violates an active `AsyncDeploymentPolicy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsyncDeploymentViolation {
    pub function: FnId,
    pub code: &'static str,
    pub message: String,
}

/// Physical `sizeof(%__zil_async_task)` without bounded-group fields (`runtime.rs`).
pub const ASYNC_TASK_HEADER_NORMAL_BYTES: u64 = 144;
/// 16-byte aligned `%__zil_async_task` prefix offset (`intrinsics_async.rs`).
pub const ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES: u64 = 144;
/// Physical `sizeof(%__zil_async_task)` with bounded-group fields (`runtime.rs`).
pub const ASYNC_TASK_HEADER_BOUNDED_BYTES: u64 = 160;
/// 16-byte aligned bounded `%__zil_async_task` prefix offset (`intrinsics_async.rs`).
pub const ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES: u64 = 160;
/// Physical `sizeof(%__zil_async_scope)` (`runtime.rs`).
pub const ASYNC_SCOPE_BYTES: u64 = 72;
/// Physical `sizeof(%__zil_async_group)` (`runtime.rs`).
pub const ASYNC_GROUP_BYTES: u64 = 40;
/// Physical `sizeof(%__zil_waker)` allocated on stack by `@__zil_async_block_on`.
pub const ASYNC_WAKER_BYTES: u64 = 48;
/// Physical `sizeof(%__zil_wait_node)` embedded in suspending frames (`runtime.rs`).
pub const ASYNC_WAIT_NODE_BYTES: u64 = 64;
/// Physical `sizeof(%__zil_timer_shard)` (`runtime.rs`) and shard count (`timer.rs`).
pub const ASYNC_TIMER_SHARD_BYTES: u64 = 128;
pub const ASYNC_TIMER_SHARDS_COUNT: u64 = 16;
/// Physical `sizeof(%__zil_park_bucket)` (`runtime.rs`) and bucket count (`park.rs`).
pub const ASYNC_PARK_BUCKET_BYTES: u64 = 128;
pub const ASYNC_PARK_BUCKETS_COUNT: u64 = 64;
/// Physical `sizeof(%__zil_worker_q)` (`runtime.rs`) and worker-queue slot count (`pool.rs`).
pub const ASYNC_WORKER_Q_BYTES: u64 = 2176;
pub const ASYNC_WORKER_QS_COUNT: u64 = 16;
/// Sum of the three static stackless-runtime BSS tables emitted whenever stackless async is used:
/// `16 * 128` (timer shards = 2,048 B) + `64 * 128` (park buckets = 8,192 B)
/// + `16 * 2,176` (worker queues = 34,816 B) = `45,056` bytes.
pub const ASYNC_RUNTIME_GLOBAL_TABLES_BYTES: u64 = ASYNC_TIMER_SHARDS_COUNT
    * ASYNC_TIMER_SHARD_BYTES
    + ASYNC_PARK_BUCKETS_COUNT * ASYNC_PARK_BUCKET_BYTES
    + ASYNC_WORKER_QS_COUNT * ASYNC_WORKER_Q_BYTES;
/// Upper bound covering remaining scalar/mutex/condvar/TLS runtime globals emitted with stackless async.
pub const ASYNC_RUNTIME_MISC_GLOBALS_BYTES: u64 = 1024;
/// Static I/O reactor chunk tables (`@__zil_io_chunks` + `@__zil_io_fd_chunks` + `@__zil_io_mu`)
/// emitted only when async I/O intrinsics are reachable in host mode.
pub const ASYNC_IO_REACTOR_TABLES_BYTES: u64 = 16_512;
/// Host-mode `@__zil_async_scope_alloc` initial bump-slab minimum (`task.rs`).
pub const HOST_SCOPE_SLAB_MIN_BYTES: u64 = 4096;
/// Host-mode `@__zil_async_scope_alloc` doubling bump-slab cap (`task.rs`).
pub const HOST_SCOPE_SLAB_MAX_BYTES: u64 = 65_536;
/// Host-mode bump-slab chunk header (`{ ptr next, i64 _pad }`, `task.rs`).
pub const HOST_SCOPE_SLAB_HEADER_BYTES: u64 = 16;
/// Under `--no-heap`, timer shards link `%__zil_wait_node` intrusively (zero extra BSS, no per-shard cap).
pub const NO_HEAP_TIMER_POOL_BYTES: u64 = 0;
const DIRECT_FRAME_OVERHEAD_BYTES: u64 = 16;
const BASE_SYNC_STACK_RESERVE_BYTES: u64 = 1024;
const LOOP_WIDEN_LIMIT: u32 = 32;

fn align_up(offset: u64, align: u64) -> Option<u64> {
    let a = align.max(1);
    let rem = offset % a;
    if rem == 0 {
        Some(offset)
    } else {
        offset.checked_add(a - rem)
    }
}

/// Exact total slab bytes allocated by host `@__zil_async_scope_alloc` (`task.rs`) for `count`
/// fresh task blocks of size `block_bytes` inside a single `%__zil_async_scope`.
///
/// Mirrors the runtime's doubling bump-slab policy (`4096 -> 8192 -> 16384 -> 32768 -> 65536`
/// with a 16-byte slab header per chunk and 16-byte alignment per allocation).
pub fn host_single_scope_slabs_bytes(count: u64, block_bytes: u64) -> Option<u64> {
    if count == 0 {
        return Some(0);
    }
    let aligned = align_up(block_bytes, 16)?.max(16);
    let need = aligned.checked_add(HOST_SCOPE_SLAB_HEADER_BYTES)?;
    let mut next_slab = HOST_SCOPE_SLAB_MIN_BYTES;
    let mut rem = 0u64;
    let mut total = 0u64;
    let mut placed = 0u64;
    while placed < count {
        if rem >= aligned {
            let take = (rem / aligned).min(count - placed);
            rem -= take * aligned;
            placed += take;
            continue;
        }
        if next_slab >= HOST_SCOPE_SLAB_MAX_BYTES {
            let slab_sz = need.max(HOST_SCOPE_SLAB_MAX_BYTES);
            let per_slab = (slab_sz - HOST_SCOPE_SLAB_HEADER_BYTES) / aligned;
            let left = count - placed;
            let num_slabs = left.div_ceil(per_slab);
            let add_bytes = num_slabs.checked_mul(slab_sz)?;
            total = total.checked_add(add_bytes)?;
            break;
        }
        let slab_sz = need.max(next_slab);
        total = total.checked_add(slab_sz)?;
        rem = slab_sz - HOST_SCOPE_SLAB_HEADER_BYTES - aligned;
        placed += 1;
        next_slab = slab_sz
            .checked_mul(2)
            .map_or(HOST_SCOPE_SLAB_MAX_BYTES, |d| {
                d.min(HOST_SCOPE_SLAB_MAX_BYTES)
            });
    }
    Some(total)
}

/// Provably sound worst-case total slab bytes allocated by host `@__zil_async_scope_alloc`
/// (`task.rs`) for `count` fresh task blocks of heterogeneous sizes each `<= max_block_bytes`
/// inside a single `%__zil_async_scope`.
///
/// Any sequence of `count` allocations `a_1, ..., a_count <= M` (16-byte aligned) allocates
/// `r` pre-cap slabs (`s_1, ..., s_r < 65_536`, with `0 <= r <= 4` because `s_1 >= 4096` and
/// `s_{i+1} >= 2 * s_i`) followed by `c >= 0` capped slabs each `<= S_cap = max(M + 16, 65_536)`.
/// - Every pre-cap slab `i` (`1 <= i <= r`) satisfies `4096 << (i - 1) <= s_i <= min(B0 << (i - 1), 65_536 >> (r - i))`
///   where `B0 = max(M + 16, 4096)`.
/// - Any overflowing slab `i` MUST have absorbed at least `min_per(i) = (((4096 << (i - 1)) - 16) / M).max(1)`
///   allocations before a subsequent allocation `a <= M` could fail to fit (otherwise
///   `(k + 1) * M <= s_i - 16`, contradicting overflow).
/// - Case A (`c == 0`, `1 <= r <= 4`): reachable only when `count > sum_{i=1..=r-1} min_per(i)`,
///   yielding total `<= pre_sum(r)`.
/// - Case B (`c >= 1`, `0 <= r <= 4`): reachable only when `(B0 << r) >= 65_536` (so `next_slab`
///   can actually reach the 64 KiB cap after `r` pre-cap slabs) AND `count > sum_{i=1..=r} min_per(i)`,
///   leaving `rem = count - sum_{i=1..=r} min_per(i)` allocations for at most `ceil(rem / per_cap)`
///   capped slabs.
/// - Eliminates the 17x small-task overestimation (`(2, 256) == 4,096 B` exact, `(12, 2048) == 61,440 B`
///   exact) while covering adversarial heterogeneous mixes (`(6, 11_264) == 144,496 B >= 122,992 B`).
pub fn host_heterogeneous_scope_slabs_upper_bound(count: u64, max_block_bytes: u64) -> Option<u64> {
    if count == 0 {
        return Some(0);
    }
    let aligned = align_up(max_block_bytes, 16)?.max(16);
    let need = aligned.checked_add(HOST_SCOPE_SLAB_HEADER_BYTES)?;
    let b0 = need.max(HOST_SCOPE_SLAB_MIN_BYTES);
    let s_cap = need.max(HOST_SCOPE_SLAB_MAX_BYTES);
    let per_cap = ((s_cap - HOST_SCOPE_SLAB_HEADER_BYTES) / aligned).max(1);
    let mut pre_absorbed = [0u64; 5]; // pre_absorbed[k] = sum_{i=1..=k} min_per(i)
    for i in 1..=4usize {
        let s_min = HOST_SCOPE_SLAB_MIN_BYTES << (i - 1);
        let min_per = ((s_min - HOST_SCOPE_SLAB_HEADER_BYTES) / aligned).max(1);
        pre_absorbed[i] = pre_absorbed[i - 1].saturating_add(min_per);
    }
    let pre_sum = |r: usize| -> Option<u64> {
        let mut sum = 0u64;
        for i in 1..=r {
            let by_b0 = b0.checked_shl((i - 1) as u32).unwrap_or(u64::MAX);
            let by_cap = HOST_SCOPE_SLAB_MAX_BYTES >> (r - i);
            sum = sum.checked_add(by_b0.min(by_cap))?;
        }
        Some(sum)
    };
    let mut worst = 0u64;
    // Case A: zero capped slabs (1 <= r <= 4 pre-cap slabs).
    for r in 1..=4usize {
        if count > pre_absorbed[r - 1] {
            let ps = pre_sum(r)?;
            worst = worst.max(ps);
        }
    }
    // Case B: at least one capped slab after 0 <= r <= 4 pre-cap slabs.
    for (r, &absorbed) in pre_absorbed.iter().enumerate() {
        let max_next_after_r = b0.checked_shl(r as u32).unwrap_or(u64::MAX);
        if max_next_after_r >= HOST_SCOPE_SLAB_MAX_BYTES && count > absorbed {
            let ps = pre_sum(r)?;
            let rem = count - absorbed;
            let cap_slabs = rem.div_ceil(per_cap);
            let cap_bytes = cap_slabs.checked_mul(s_cap)?;
            let total = ps.checked_add(cap_bytes)?;
            worst = worst.max(total);
        }
    }
    let trivial_cap = count.checked_mul(s_cap)?;
    Some(worst.min(trivial_cap))
}

/// Sound worst-case total host bump-slab bytes across `live_scopes` scopes sharing `total_tasks`
/// fresh allocations of max aligned size `block_bytes`.
///
/// Uses exact 1D knapsack DP over `host_single_scope_slabs_bytes(k, block_bytes)` when
/// `live_scopes <= 64 && total_tasks <= 256`, and a provably sound closed-form upper bound
/// otherwise.
pub fn host_multi_scope_slabs_upper_bound(
    live_scopes: u64,
    total_tasks: u64,
    block_bytes: u64,
) -> Option<u64> {
    if total_tasks == 0 || live_scopes == 0 {
        return Some(0);
    }
    if live_scopes == 1 {
        return host_single_scope_slabs_bytes(total_tasks, block_bytes);
    }
    let eff_scopes = live_scopes.min(total_tasks);
    if eff_scopes <= 64 && total_tasks <= 256 {
        let s = eff_scopes as usize;
        let n = total_tasks as usize;
        let mut single = vec![0u64; n + 1];
        for (k, slot) in single.iter_mut().enumerate() {
            *slot = host_single_scope_slabs_bytes(k as u64, block_bytes)?;
        }
        let mut dp = single.clone();
        for _ in 1..s {
            let mut next = dp.clone();
            for tot in 1..=n {
                let mut best = dp[tot];
                for take in 1..=tot {
                    let cand = dp[tot - take].checked_add(single[take])?;
                    if cand > best {
                        best = cand;
                    }
                }
                next[tot] = best;
            }
            dp = next;
        }
        return Some(dp[n]);
    }
    // Provably sound closed-form bound for large `(S, N)`:
    // Every non-final slab of size `s` holds `m >= 1` tasks with `s < (m + 1) * B + 16 <= 2*m*B + 16`,
    // and each of the at most `min(S, N)` active scopes has one final slab `<= max(B + 16, 65536)`.
    let aligned = align_up(block_bytes, 16)?.max(16);
    let max_last_slab = aligned
        .checked_add(HOST_SCOPE_SLAB_HEADER_BYTES)?
        .max(HOST_SCOPE_SLAB_MAX_BYTES);
    let per_task = aligned
        .checked_mul(2)?
        .checked_add(HOST_SCOPE_SLAB_HEADER_BYTES)?;
    total_tasks
        .checked_mul(per_task)?
        .checked_add(eff_scopes.checked_mul(max_last_slab)?)
}

/// Storage layout `(size, align)` matching `zil-backend-llvm`'s `llvm_storage_ty`:
/// `void` (`Unit` / `Never` / empty tuple) lowers to `i8` `(1, 1)` when stored in composites,
/// while zero-length arrays `[T; 0]` retain size `0` and element alignment `ea`.
fn storage_size_align(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    ty: TyId,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), &'static str> {
    if matches!(tys.get(ty), None | Some(TyKind::Unit | TyKind::Never))
        || matches!(tys.get(ty), Some(TyKind::Tuple(v)) if v.is_empty())
    {
        return Ok((1, 1));
    }
    ty_size_align_for_layout(tys, layout, ty, seen)
}

/// Sequential C/LLVM struct layout for pre-computed `(size, align)` field descriptors.
fn layout_pairs(pairs: &[(u64, u64)]) -> Result<(u64, u64), &'static str> {
    layout_pairs_with_min_align(pairs, 1)
}

fn layout_pairs_with_min_align(
    pairs: &[(u64, u64)],
    min_align: u64,
) -> Result<(u64, u64), &'static str> {
    let mut offset = 0u64;
    let mut max_align = min_align.max(1);
    for &(sz, al) in pairs {
        let a = al.max(1);
        max_align = max_align.max(a);
        offset = align_up(offset, a).ok_or("struct field offset overflow")?;
        offset = offset.checked_add(sz).ok_or("struct size overflow")?;
    }
    let total = align_up(offset, max_align).ok_or("struct tail padding overflow")?;
    Ok((total, max_align))
}

#[cfg(test)]
fn ty_size_align(
    tys: &TyTable,
    ty: TyId,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), &'static str> {
    ty_size_align_for_layout(tys, zil_base::TargetLayout::X64_LITTLE, ty, seen)
}

/// Checked-widening `(size, align)` calculation for Body IR types (`spec/async.md §10.4.1`),
/// matching `zil-backend-llvm`'s concrete LLVM struct layouts (including `#[align(N)]`)
/// so static RAM budgets never underestimate emitted frame storage.
fn ty_size_align_for_layout(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    ty: TyId,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), &'static str> {
    let ptr_sz = u64::from(layout.pointer_bytes());
    let ptr_al = u64::from(layout.pointer_abi_align);
    let fat_ptr = (ptr_sz * 2, ptr_al);
    let slice_lay = layout.slice_size_align();
    let vec_lay = layout.vec_size_align();

    if seen.contains(&ty) {
        return Ok((ptr_sz, ptr_al));
    }
    seen.push(ty);
    let res = match tys.get(ty) {
        None | Some(TyKind::Unit | TyKind::Never) => Ok((0, 1)),
        Some(TyKind::Bool) => Ok((1, 1)),
        Some(TyKind::Int(it)) => {
            use zil_ir::body::IntTy;
            match it {
                IntTy::I8 | IntTy::U8 => Ok((1, 1)),
                IntTy::I16 | IntTy::U16 => Ok((2, 2)),
                IntTy::I32 | IntTy::U32 => Ok((4, 4)),
                IntTy::I64 | IntTy::U64 => Ok((8, 8)),
                IntTy::Isize | IntTy::Usize => Ok((ptr_sz, ptr_al)),
            }
        }
        Some(TyKind::Float(ft)) => {
            use zil_ir::body::FloatTy;
            match ft {
                FloatTy::F32 => Ok((4, 4)),
                FloatTy::F64 => Ok((8, 8)),
            }
        }
        Some(TyKind::Ref { pointee, .. }) => match tys.get(*pointee) {
            Some(TyKind::Slice(_)) => Ok(slice_lay),
            Some(TyKind::Dyn { .. }) => Ok(fat_ptr),
            _ => Ok((ptr_sz, ptr_al)),
        },
        Some(TyKind::ScopePtr { addr, pointee, .. }) => {
            if matches!(tys.get(*pointee), Some(TyKind::Dyn { .. })) {
                Ok(fat_ptr)
            } else {
                match addr {
                    ScopeAddr::Native => Ok((ptr_sz, ptr_al)),
                    ScopeAddr::U32 => Ok((4, 4)),
                    ScopeAddr::U16 => Ok((2, 2)),
                }
            }
        }
        Some(TyKind::RawPtr { .. } | TyKind::FnPtr { .. } | TyKind::Param(_)) => {
            Ok((ptr_sz, ptr_al))
        }
        Some(TyKind::Opaque(op)) => match op {
            // `{ ptr, i64, i64 }` in `body_emit::llvm_ty`
            OpaqueTy::Vec { .. } | OpaqueTy::VecIntoIter { .. } => Ok(vec_lay),
            // `llvm_storage_ty(inner)` in `body_emit::llvm_ty`
            OpaqueTy::Cell { inner } => storage_size_align(tys, layout, *inner, seen),
            // `i64` in `body_emit::llvm_ty`
            OpaqueTy::SyncCell(_) | OpaqueTy::PoolKey { .. } => Ok((8, 8)),
            // Opaque handle pointers (`ptr`) in `body_emit::llvm_ty`
            OpaqueTy::Mutex { .. }
            | OpaqueTy::MutexGuard { .. }
            | OpaqueTy::ForeignHandle
            | OpaqueTy::CWideString
            | OpaqueTy::CVoid
            | OpaqueTy::ForeignCallback { .. }
            | OpaqueTy::ScopeArena { .. }
            | OpaqueTy::Pool { .. }
            | OpaqueTy::AsyncTaskScope { .. }
            | OpaqueTy::AsyncTask { .. }
            | OpaqueTy::AsyncTaskGroup
            | OpaqueTy::AsyncTaskReservation { .. }
            | OpaqueTy::SerialExec => Ok((ptr_sz, ptr_al)),
        },
        Some(TyKind::Slice(_)) => Ok(slice_lay),
        Some(TyKind::Dyn { .. } | TyKind::BoxDyn { .. }) => Ok(fat_ptr),
        Some(TyKind::Array { element, length }) => {
            let (es, ea) = storage_size_align(tys, layout, *element, seen)?;
            let stride = align_up(es, ea).ok_or("array stride overflow")?;
            let total = stride
                .checked_mul(*length as u64)
                .ok_or("array size overflow")?;
            Ok((total, ea))
        }
        Some(TyKind::Tuple(elems)) => {
            if elems.is_empty() {
                Ok((0, 1))
            } else {
                layout_seq(tys, layout, elems.iter().copied(), seen)
            }
        }
        Some(TyKind::ErrorUnion { ok, err }) => {
            // Matches `body_emit::llvm_ty`: `{ i1, <ok_storage>, <err_storage> }`.
            let ok_lay = storage_size_align(tys, layout, *ok, seen)?;
            let err_lay = storage_size_align(tys, layout, *err, seen)?;
            layout_pairs(&[(1, 1), ok_lay, err_lay])
        }
        Some(TyKind::Adt { adt, args }) => {
            if let Some(def) = tys.get_adt(*adt) {
                let min_al = u64::from(def.min_align.unwrap_or(1));
                match def.kind {
                    AdtKind::Record => {
                        let fields = def
                            .variants
                            .first()
                            .map(|v| v.fields.as_slice())
                            .unwrap_or(&[]);
                        if fields.is_empty() {
                            // Matches `body_emit::llvm_ty`: `{ i8 }` (plus tail padding if `min_al > 1`).
                            align_up(1, min_al)
                                .map(|sz| (sz, min_al))
                                .ok_or("struct tail padding overflow")
                        } else {
                            let field_tys: Vec<TyId> = fields
                                .iter()
                                .map(|f| tys.subst_lookup(f.ty, *args).unwrap_or(f.ty))
                                .collect();
                            layout_seq_with_min_align(
                                tys,
                                layout,
                                field_tys.into_iter(),
                                min_al,
                                seen,
                            )
                        }
                    }
                    AdtKind::Enum => {
                        // Matches `body_emit::llvm_ty`: `{ i32, <v0>, <v1>, ... }` where each empty
                        // variant is `i8` and each non-empty variant is `{ <f0>, <f1>, ... }`.
                        // (Niche-optimized `Option` is strictly smaller, so this is a sound upper bound.)
                        let mut parts: Vec<(u64, u64)> = Vec::with_capacity(def.variants.len() + 1);
                        parts.push((4, 4));
                        for variant in &def.variants {
                            if variant.fields.is_empty() {
                                parts.push((1, 1));
                            } else {
                                let field_tys: Vec<TyId> = variant
                                    .fields
                                    .iter()
                                    .map(|f| tys.subst_lookup(f.ty, *args).unwrap_or(f.ty))
                                    .collect();
                                parts.push(layout_seq(tys, layout, field_tys.into_iter(), seen)?);
                            }
                        }
                        layout_pairs_with_min_align(&parts, min_al)
                    }
                }
            } else {
                Ok((ptr_sz, ptr_al))
            }
        }
        Some(TyKind::Closure { def, args }) => {
            if let Some(cdef) = tys.closure(*def) {
                if cdef.captures.is_empty() {
                    // Matches `body_emit::llvm_ty`: `{ i8 }`.
                    Ok((1, 1))
                } else {
                    let cap_tys: Vec<TyId> = cdef
                        .captures
                        .iter()
                        .map(|c| tys.subst_lookup(*c, *args).unwrap_or(*c))
                        .collect();
                    layout_seq(tys, layout, cap_tys.into_iter(), seen)
                }
            } else {
                Ok((ptr_sz, ptr_al))
            }
        }
    };
    seen.pop();
    res
}

fn layout_seq(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    items: impl Iterator<Item = TyId>,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), &'static str> {
    layout_seq_with_min_align(tys, layout, items, 1, seen)
}

fn layout_seq_with_min_align(
    tys: &TyTable,
    layout: zil_base::TargetLayout,
    items: impl Iterator<Item = TyId>,
    min_align: u64,
    seen: &mut Vec<TyId>,
) -> Result<(u64, u64), &'static str> {
    let mut offset = 0u64;
    let mut max_align = min_align.max(1);
    for ty in items {
        let (sz, al) = storage_size_align(tys, layout, ty, seen)?;
        max_align = max_align.max(al);
        offset = align_up(offset, al).ok_or("struct field offset overflow")?;
        offset = offset.checked_add(sz).ok_or("struct size overflow")?;
    }
    let total = align_up(offset, max_align).ok_or("struct tail padding overflow")?;
    Ok((total, max_align))
}

fn resolve_closure_place_fn(
    module: &Module,
    body: &zil_ir::body::Body,
    p: &zil_ir::body::Place,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Option<FnId> {
    let cx = body.cx(&module.tys);
    let mut ty = zil_ir::body::type_place(p, &cx).ok()?.ty();
    for _ in 0..4 {
        match module.tys.get(ty)? {
            TyKind::Ref { pointee, .. } => ty = *pointee,
            TyKind::Closure { def, .. } => return closure_to_fn.get(def).copied(),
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

fn resolve_closure_operand_fn(
    module: &Module,
    body: &zil_ir::body::Body,
    op: &Operand,
    closure_to_fn: &HashMap<ClosureId, FnId>,
) -> Option<FnId> {
    let p = match op {
        Operand::Copy(p) | Operand::Move(p) => p,
        Operand::Const(_) | Operand::Pooled(_) => return None,
    };
    resolve_closure_place_fn(module, body, p, closure_to_fn)
}

fn is_general_heap_op(op: IntrinsicOp) -> bool {
    matches!(
        op,
        IntrinsicOp::VecReserve
            | IntrinsicOp::VecPush
            | IntrinsicOp::VecTryPush
            | IntrinsicOp::BoxDynCreate
            | IntrinsicOp::MutexCreate
            | IntrinsicOp::ScopeArenaNew { .. }
            | IntrinsicOp::ScopePlace { .. }
            | IntrinsicOp::ScopeTryPlace { .. }
            | IntrinsicOp::PoolNew
            | IntrinsicOp::PoolPut
            | IntrinsicOp::AsyncIoWait
            | IntrinsicOp::AsyncIoClose
            | IntrinsicOp::SerialExecNew
    )
}

/// Computes reachable functions starting from `explicit_root` (if provided),
/// otherwise `main` (if present), or all module functions.
fn compute_reachable(
    module: &Module,
    closure_to_fn: &HashMap<ClosureId, FnId>,
    explicit_root: Option<FnId>,
) -> (Vec<usize>, Vec<bool>, Vec<Vec<usize>>) {
    let n = module.functions.len();
    let mut roots = Vec::new();
    if let Some(root) = explicit_root {
        if root.index() < n {
            roots.push(root.index());
        }
    } else {
        for (i, func) in module.functions.iter().enumerate() {
            let name = func.name.as_str();
            if name == "main" || name.ends_with("::main") || name.ends_with(".main") {
                roots.push(i);
            }
        }
        if roots.is_empty() {
            roots.extend(0..n);
        }
    }

    let mut edges = vec![Vec::new(); n];
    for (fi, func) in module.functions.iter().enumerate() {
        let mut out = Vec::new();
        for block in &func.body.blocks {
            for inst in &block.instructions {
                match &inst.kind {
                    InstructionKind::Assign {
                        value: Rvalue::FnRef(target),
                        ..
                    } if target.index() < n => {
                        out.push(target.index());
                    }
                    InstructionKind::RegisterDefer { closure, .. } => {
                        if let Some(cfn) =
                            resolve_closure_operand_fn(module, &func.body, closure, closure_to_fn)
                        {
                            out.push(cfn.index());
                        }
                    }
                    InstructionKind::Assign { .. }
                    | InstructionKind::Drop { .. }
                    | InstructionKind::Abandon { .. }
                    | InstructionKind::Replace { .. }
                    | InstructionKind::Swap { .. }
                    | InstructionKind::StorageLive(_)
                    | InstructionKind::StorageDead(_)
                    | InstructionKind::ScopeEnter(_)
                    | InstructionKind::ScopeExit { .. }
                    | InstructionKind::UnsafeEnter
                    | InstructionKind::UnsafeExit
                    | InstructionKind::SyncEnter
                    | InstructionKind::SyncExit
                    | InstructionKind::SerialEnter { .. }
                    | InstructionKind::SerialExit { .. } => {}
                }
            }
            if let Terminator::Call { callee, args, .. } = &block.terminator {
                match callee {
                    Callee::Direct(target) if target.index() < n => {
                        out.push(target.index());
                    }
                    Callee::Closure { closure, .. } => {
                        let op = Operand::Copy(closure.clone());
                        if let Some(cfn) =
                            resolve_closure_operand_fn(module, &func.body, &op, closure_to_fn)
                        {
                            out.push(cfn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::GoSpawn) => {
                        if let Some(a1) = args.get(1)
                            && let Some(cfn) =
                                resolve_closure_operand_fn(module, &func.body, a1, closure_to_fn)
                        {
                            out.push(cfn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::TaskReserveStart) => {
                        if let Some(a2) = args.get(2)
                            && let Some(cfn) =
                                resolve_closure_operand_fn(module, &func.body, a2, closure_to_fn)
                        {
                            out.push(cfn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                        for arg in args {
                            if let Some(cfn) =
                                resolve_closure_operand_fn(module, &func.body, arg, closure_to_fn)
                            {
                                out.push(cfn.index());
                            }
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncBlocking) => {
                        if let Some(a0) = args.first()
                            && let Some(cfn) =
                                resolve_closure_operand_fn(module, &func.body, a0, closure_to_fn)
                        {
                            out.push(cfn.index());
                        }
                    }
                    Callee::DynSlot { object, slot } => {
                        if let Some(dyn_id) =
                            crate::async_verify::resolve_dyn_id(module, &func.body, object)
                        {
                            for dimpl in &module.dyn_impls {
                                if dimpl.dyn_id == dyn_id
                                    && let Some(&target_fn) = dimpl.methods.get(*slot as usize)
                                    && target_fn.index() < n
                                {
                                    out.push(target_fn.index());
                                }
                            }
                        }
                    }
                    Callee::Direct(_)
                    | Callee::Indirect(_)
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {}
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        edges[fi] = out;
    }

    let mut reachable = vec![false; n];
    let mut queue = VecDeque::new();
    for &r in &roots {
        if r < n && !reachable[r] {
            reachable[r] = true;
            queue.push_back(r);
        }
    }
    while let Some(u) = queue.pop_front() {
        for &v in &edges[u] {
            if v < n && !reachable[v] {
                reachable[v] = true;
                queue.push_back(v);
            }
        }
    }

    (roots, reachable, edges)
}

/// Computes local infallible `GoSpawn` peak concurrency inside a single function body.
/// Returns `None` when a loop spawns without waiting inside the loop (unbounded).
fn compute_local_infallible_spawn_peak(body: &zil_ir::body::Body) -> Option<u32> {
    if body.blocks.is_empty() {
        return Some(0);
    }

    #[derive(Clone, PartialEq, Eq)]
    struct SpawnFlow {
        /// Number of live unwaited `GoSpawn` tasks (None = Unbounded).
        live_count: Option<u32>,
        /// Locals currently holding an unwaited `GoSpawn` task handle.
        active_locals: Vec<bool>,
    }

    let num_locals = body.locals.len();
    let mut in_state: Vec<Option<SpawnFlow>> = vec![None; body.blocks.len()];
    in_state[0] = Some(SpawnFlow {
        live_count: Some(0),
        active_locals: vec![false; num_locals],
    });
    let mut worklist = vec![0usize];
    let mut peak: Option<u32> = Some(0);

    while let Some(bi) = worklist.pop() {
        let mut st = in_state[bi].clone().unwrap();
        let block = &body.blocks[bi];

        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if let Some(dl) = dest.as_local()
                        && dl.index() < num_locals
                    {
                        let moved_active =
                            if let Rvalue::Use(Operand::Move(p) | Operand::Copy(p)) = value {
                                p.as_local().is_some_and(|sl| {
                                    sl.index() < num_locals && st.active_locals[sl.index()]
                                })
                            } else {
                                false
                            };
                        if let Rvalue::Use(Operand::Move(p)) = value
                            && let Some(sl) = p.as_local()
                            && sl.index() < num_locals
                        {
                            st.active_locals[sl.index()] = false;
                        }
                        st.active_locals[dl.index()] = moved_active;
                    }
                }
                InstructionKind::Drop { place } => {
                    // Dropping a Task handle does NOT release its slot until TaskScopeWait (`§4.6`)!
                    if let Some(l) = place.as_local()
                        && l.index() < num_locals
                    {
                        st.active_locals[l.index()] = false;
                    }
                }
                InstructionKind::Abandon { .. }
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. }
                | InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. }
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }

        if let Terminator::Call {
            callee: Callee::Intrinsic(op),
            args,
            dest,
            ..
        } = &block.terminator
        {
            match op {
                IntrinsicOp::GoSpawn => {
                    st.live_count = st.live_count.and_then(|c| {
                        let next = c.saturating_add(1);
                        if next > LOOP_WIDEN_LIMIT {
                            None
                        } else {
                            Some(next)
                        }
                    });
                    peak = match (peak, st.live_count) {
                        (Some(p), Some(c)) => Some(p.max(c)),
                        _ => None,
                    };
                    if let Some(dl) = dest.as_local()
                        && dl.index() < num_locals
                    {
                        st.active_locals[dl.index()] = true;
                    }
                }
                IntrinsicOp::TaskWait | IntrinsicOp::TaskCancel => {
                    if let Some(Operand::Move(p) | Operand::Copy(p)) = args.first()
                        && let Some(tl) = p.as_local()
                        && tl.index() < num_locals
                        && st.active_locals[tl.index()]
                    {
                        st.active_locals[tl.index()] = false;
                        if let Some(c) = st.live_count {
                            st.live_count = Some(c.saturating_sub(1));
                        }
                    }
                }
                IntrinsicOp::TaskScopeWait | IntrinsicOp::TaskScopeCancelWait => {
                    // Waiting the task scope drains all tasks owned by the scope (`§5.1`).
                    st.live_count = Some(0);
                    st.active_locals.fill(false);
                }
                IntrinsicOp::BoxDynCreate
                | IntrinsicOp::MutexCreate
                | IntrinsicOp::MutexLock
                | IntrinsicOp::MutexValue
                | IntrinsicOp::MutexUnlock
                | IntrinsicOp::SyncInit
                | IntrinsicOp::SyncLoad
                | IntrinsicOp::SyncStore
                | IntrinsicOp::SyncFetchAdd
                | IntrinsicOp::SyncCompareExchange
                | IntrinsicOp::SyncLoadOrdered(_)
                | IntrinsicOp::SyncStoreOrdered(_)
                | IntrinsicOp::SyncFetchAddOrdered(_)
                | IntrinsicOp::SyncExchangeOrdered(_)
                | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                | IntrinsicOp::CNull
                | IntrinsicOp::CCallback
                | IntrinsicOp::ScopedCallback
                | IntrinsicOp::ScopeArenaNew { .. }
                | IntrinsicOp::ScopeArenaReset
                | IntrinsicOp::ScopePlace { .. }
                | IntrinsicOp::ScopeTryPlace { .. }
                | IntrinsicOp::ScopeMergeBegin { .. }
                | IntrinsicOp::ScopeMergeCommit { .. }
                | IntrinsicOp::ScopeMergeRollback { .. }
                | IntrinsicOp::PoolNew
                | IntrinsicOp::PoolPut
                | IntrinsicOp::PoolGet { .. }
                | IntrinsicOp::PoolRemove
                | IntrinsicOp::PoolLen
                | IntrinsicOp::CellNew
                | IntrinsicOp::CellGet
                | IntrinsicOp::CellSet
                | IntrinsicOp::CellReplace
                | IntrinsicOp::VecNew
                | IntrinsicOp::VecLen
                | IntrinsicOp::VecCapacity
                | IntrinsicOp::VecReserve
                | IntrinsicOp::VecPush
                | IntrinsicOp::VecTryPush
                | IntrinsicOp::VecPop
                | IntrinsicOp::VecTruncate
                | IntrinsicOp::VecBorrow { .. }
                | IntrinsicOp::VecSlice { .. }
                | IntrinsicOp::VecIntoIter
                | IntrinsicOp::VecIntoIterNext
                | IntrinsicOp::VecIntoIterLen
                | IntrinsicOp::YieldNow
                | IntrinsicOp::TaskScopeNew
                | IntrinsicOp::SelectRace
                | IntrinsicOp::TryJoin
                | IntrinsicOp::SerialExecNew
                | IntrinsicOp::AsyncIsCancelled
                | IntrinsicOp::TaskIsReady
                | IntrinsicOp::AsyncBlocking
                | IntrinsicOp::TaskGroupNew
                | IntrinsicOp::TaskGroupCapacity
                | IntrinsicOp::TaskGroupAvailable
                | IntrinsicOp::TaskTryReserve
                | IntrinsicOp::TaskReserveStart
                | IntrinsicOp::AsyncSleepUntil
                | IntrinsicOp::AsyncWaitI32
                | IntrinsicOp::AsyncWakeI32
                | IntrinsicOp::AsyncWaitI64
                | IntrinsicOp::AsyncWakeI64
                | IntrinsicOp::AsyncTaskScopeEpoch
                | IntrinsicOp::AsyncWaitTaskScope
                | IntrinsicOp::AsyncIoWait
                | IntrinsicOp::AsyncIoClose => {}
            }
        }

        for (_, target) in block.terminator.edges() {
            let ti = target.index();
            if ti >= body.blocks.len() {
                continue;
            }
            match &mut in_state[ti] {
                None => {
                    in_state[ti] = Some(st.clone());
                    worklist.push(ti);
                }
                Some(existing) => {
                    let mut changed = false;
                    // Monotone widening: if a revisit strictly raises `live_count`, widen to None (unbounded loop).
                    match (existing.live_count, st.live_count) {
                        (None, _) => {}
                        (Some(_), None) => {
                            existing.live_count = None;
                            peak = None;
                            changed = true;
                        }
                        (Some(old), Some(new)) if new > old => {
                            // Strictly increasing count on merge/back-edge -> check if revisiting a loop header.
                            if ti <= bi || block_in_loop(body, ti) {
                                existing.live_count = None;
                                peak = None;
                            } else {
                                existing.live_count = Some(new);
                            }
                            changed = true;
                        }
                        (Some(_), Some(_)) => {}
                    }
                    // For active_locals, intersect on merge (must-be-active to safely decrement on wait).
                    for (e, &n_val) in existing.active_locals.iter_mut().zip(&st.active_locals) {
                        if *e && !n_val {
                            *e = false;
                            changed = true;
                        }
                    }
                    if changed {
                        worklist.push(ti);
                    }
                }
            }
        }
    }

    peak
}

fn ty_contains_task_group_or_reservation(tys: &zil_ir::body::TyTable, ty: TyId) -> bool {
    fn inner(tys: &zil_ir::body::TyTable, ty: TyId, seen: &mut Vec<TyId>) -> bool {
        if seen.contains(&ty) {
            return false;
        }
        seen.push(ty);
        let res = match tys.get(ty) {
            Some(TyKind::Opaque(
                OpaqueTy::AsyncTaskGroup | OpaqueTy::AsyncTaskReservation { .. },
            )) => true,
            Some(TyKind::Opaque(
                OpaqueTy::Vec { element: t }
                | OpaqueTy::VecIntoIter { element: t }
                | OpaqueTy::Pool { element: t }
                | OpaqueTy::Cell { inner: t }
                | OpaqueTy::Mutex { payload: t }
                | OpaqueTy::MutexGuard { payload: t, .. }
                | OpaqueTy::AsyncTask { result: t, .. },
            )) => inner(tys, *t, seen),
            Some(TyKind::Opaque(
                OpaqueTy::ForeignHandle
                | OpaqueTy::CWideString
                | OpaqueTy::CVoid
                | OpaqueTy::ForeignCallback { .. }
                | OpaqueTy::SyncCell(_)
                | OpaqueTy::ScopeArena { .. }
                | OpaqueTy::PoolKey { .. }
                | OpaqueTy::AsyncTaskScope { .. }
                | OpaqueTy::SerialExec,
            )) => false,
            Some(
                TyKind::Ref { pointee: t, .. }
                | TyKind::ScopePtr { pointee: t, .. }
                | TyKind::Array { element: t, .. }
                | TyKind::Slice(t),
            ) => inner(tys, *t, seen),
            Some(TyKind::Tuple(elems)) => elems.iter().any(|&e| inner(tys, e, seen)),
            Some(TyKind::ErrorUnion { ok, err }) => inner(tys, *ok, seen) || inner(tys, *err, seen),
            Some(TyKind::Adt { adt, args }) => tys.get_adt(*adt).is_some_and(|def| {
                def.variants.iter().any(|v| {
                    v.fields.iter().any(|f| {
                        let fty = tys.subst_lookup(f.ty, *args).unwrap_or(f.ty);
                        inner(tys, fty, seen)
                    })
                })
            }),
            Some(TyKind::Closure { def, args }) => tys.closure(*def).is_some_and(|cd| {
                cd.captures.iter().any(|&c| {
                    let cty = tys.subst_lookup(c, *args).unwrap_or(c);
                    inner(tys, cty, seen)
                })
            }),
            Some(
                TyKind::Unit
                | TyKind::Bool
                | TyKind::Never
                | TyKind::Int(_)
                | TyKind::Float(_)
                | TyKind::RawPtr { .. }
                | TyKind::FnPtr { .. }
                | TyKind::Dyn { .. }
                | TyKind::BoxDyn { .. }
                | TyKind::Param(_),
            )
            | None => false,
        };
        seen.pop();
        res
    }
    let mut seen = Vec::new();
    inner(tys, ty, &mut seen)
}

/// Computes a provable upper bound on concurrently live explicit-`TaskGroup` parent tasks
/// (`TaskReserveStart`) inside `body` when no `TaskGroup` or `TaskReservation` escapes `body`.
/// Returns `None` whenever a group/reservation escapes (e.g. passed to a helper `TaskGroup^`,
/// captured by a closure, stored in an aggregate, or returned) or when a loop spawns without
/// waiting inside the loop, so callers conservatively fall back to the declared capacity `C`.
fn compute_local_group_parent_peak(module: &Module, body: &zil_ir::body::Body) -> Option<u32> {
    if body.blocks.is_empty() {
        return Some(0);
    }
    let cx = body.cx(&module.tys);
    let op_has_group = |op: &Operand| -> bool {
        match op {
            Operand::Copy(p) | Operand::Move(p) => zil_ir::body::type_place(p, &cx)
                .ok()
                .is_some_and(|pt| ty_contains_task_group_or_reservation(&module.tys, pt.ty())),
            Operand::Const(_) | Operand::Pooled(_) => false,
        }
    };

    // 1. Escape check: if any `TaskGroup` or `TaskReservation` leaves direct local
    //    intrinsic control in `body`, fall back conservatively to declared capacity `C`.
    for block in &body.blocks {
        for inst in &block.instructions {
            if let InstructionKind::Assign { dest, value } = &inst.kind {
                if !dest.projections.is_empty()
                    && zil_ir::body::type_place(dest, &cx).ok().is_some_and(|pt| {
                        ty_contains_task_group_or_reservation(&module.tys, pt.ty())
                    })
                {
                    return None;
                }
                match value {
                    Rvalue::Aggregate { operands, .. } => {
                        if operands.iter().any(&op_has_group) {
                            return None;
                        }
                    }
                    Rvalue::ErrorUnion { value: inner, .. } => {
                        if op_has_group(inner) {
                            return None;
                        }
                    }
                    Rvalue::AddrOf { place, .. } => {
                        if zil_ir::body::type_place(place, &cx).ok().is_some_and(|pt| {
                            ty_contains_task_group_or_reservation(&module.tys, pt.ty())
                        }) {
                            return None;
                        }
                    }
                    Rvalue::Use(_)
                    | Rvalue::Ref { .. }
                    | Rvalue::Reserve { .. }
                    | Rvalue::SliceRef { .. }
                    | Rvalue::PtrCast { .. }
                    | Rvalue::PtrAdd { .. }
                    | Rvalue::UnsizeDyn { .. }
                    | Rvalue::Unary { .. }
                    | Rvalue::Binary { .. }
                    | Rvalue::Convert { .. }
                    | Rvalue::Discriminant(_)
                    | Rvalue::ErrorArm(_)
                    | Rvalue::Len(_)
                    | Rvalue::FnRef(_)
                    | Rvalue::ForeignFnRef(_)
                    | Rvalue::StaticUtf(_) => {}
                }
            }
        }
        match &block.terminator {
            Terminator::Return { value } => {
                if op_has_group(value) {
                    return None;
                }
            }
            Terminator::Call { callee, args, .. } => {
                let allowed_group_intrinsic = matches!(
                    callee,
                    Callee::Intrinsic(
                        IntrinsicOp::TaskGroupNew
                            | IntrinsicOp::TaskGroupCapacity
                            | IntrinsicOp::TaskGroupAvailable
                            | IntrinsicOp::TaskTryReserve
                            | IntrinsicOp::TaskReserveStart
                    )
                );
                if !allowed_group_intrinsic && args.iter().any(&op_has_group) {
                    return None;
                }
            }
            Terminator::Goto { .. }
            | Terminator::Switch { .. }
            | Terminator::Assert { .. }
            | Terminator::Unreachable
            | Terminator::Trap(_) => {}
        }
    }

    // 2. Map `&mut AsyncTaskScope` ref locals back to their underlying scope local
    //    so nested `TaskScopeWait` only drains tasks belonging to that exact scope.
    let num_locals = body.locals.len();
    let mut is_scope_local = vec![false; num_locals];
    for (li, decl) in body.locals.iter().enumerate() {
        if matches!(
            module.tys.get(decl.ty),
            Some(TyKind::Opaque(OpaqueTy::AsyncTaskScope { .. }))
        ) {
            is_scope_local[li] = true;
        }
    }
    let mut ref_to_scope: HashMap<Local, Local> = HashMap::new();
    for block in &body.blocks {
        for inst in &block.instructions {
            if let InstructionKind::Assign {
                dest,
                value: Rvalue::Ref { place, .. },
            } = &inst.kind
                && let Some(dl) = dest.as_local()
                && let PlaceRoot::Local(src_l) = place.root
                && is_scope_local.get(src_l.index()).copied().unwrap_or(false)
            {
                ref_to_scope.insert(dl, src_l);
            }
        }
    }
    let resolve_scope_arg = |arg: &Operand| -> Option<Local> {
        let p = match arg {
            Operand::Copy(p) | Operand::Move(p) => p,
            Operand::Const(_) | Operand::Pooled(_) => return None,
        };
        let l = p.as_local()?;
        if let Some(&target) = ref_to_scope.get(&l) {
            return Some(target);
        }
        is_scope_local
            .get(l.index())
            .copied()
            .unwrap_or(false)
            .then_some(l)
    };

    #[derive(Clone, PartialEq, Eq)]
    struct GroupSpawnFlow {
        /// Per-scope live `TaskReserveStart` count (`None` = unbounded).
        scope_live: Vec<Option<u32>>,
        /// Live `TaskReserveStart` tasks whose scope could not be resolved locally.
        unknown_live: Option<u32>,
        /// Locals known to hold an unwaited `TaskReserveStart` handle (`Some(scope_opt)`).
        active_locals: Vec<Option<Option<Local>>>,
    }
    impl GroupSpawnFlow {
        fn total_live(&self) -> Option<u32> {
            let mut sum = self.unknown_live?;
            for &c in &self.scope_live {
                sum = sum.checked_add(c?)?;
                if sum > LOOP_WIDEN_LIMIT {
                    return None;
                }
            }
            Some(sum)
        }
    }

    let mut in_state: Vec<Option<GroupSpawnFlow>> = vec![None; body.blocks.len()];
    in_state[0] = Some(GroupSpawnFlow {
        scope_live: vec![Some(0); num_locals],
        unknown_live: Some(0),
        active_locals: vec![None; num_locals],
    });
    let mut worklist = vec![0usize];
    let mut peak: Option<u32> = Some(0);

    while let Some(bi) = worklist.pop() {
        let mut st = in_state[bi].clone().unwrap();
        let block = &body.blocks[bi];

        for inst in &block.instructions {
            match &inst.kind {
                InstructionKind::Assign { dest, value } => {
                    if let Some(dl) = dest.as_local()
                        && dl.index() < num_locals
                    {
                        let moved_active = if let Rvalue::Use(Operand::Move(p)) = value {
                            p.as_local().and_then(|sl| {
                                if sl.index() < num_locals {
                                    st.active_locals[sl.index()].take()
                                } else {
                                    None
                                }
                            })
                        } else {
                            None
                        };
                        st.active_locals[dl.index()] = moved_active;
                    }
                }
                InstructionKind::Drop { place } => {
                    // Dropping a Task handle does NOT release its live parent slot until scope drain (`§4.6`).
                    if let Some(l) = place.as_local()
                        && l.index() < num_locals
                    {
                        st.active_locals[l.index()] = None;
                    }
                }
                InstructionKind::Abandon { .. }
                | InstructionKind::Replace { .. }
                | InstructionKind::Swap { .. }
                | InstructionKind::StorageLive(_)
                | InstructionKind::StorageDead(_)
                | InstructionKind::ScopeEnter(_)
                | InstructionKind::ScopeExit { .. }
                | InstructionKind::UnsafeEnter
                | InstructionKind::UnsafeExit
                | InstructionKind::SyncEnter
                | InstructionKind::SyncExit
                | InstructionKind::SerialEnter { .. }
                | InstructionKind::SerialExit { .. }
                | InstructionKind::RegisterDefer { .. } => {}
            }
        }

        if let Terminator::Call {
            callee: Callee::Intrinsic(op),
            args,
            dest,
            ..
        } = &block.terminator
        {
            match op {
                IntrinsicOp::TaskReserveStart => {
                    let sc = args.first().and_then(resolve_scope_arg);
                    if let Some(sl) = sc {
                        st.scope_live[sl.index()] = st.scope_live[sl.index()].and_then(|c| {
                            let next = c.saturating_add(1);
                            (next <= LOOP_WIDEN_LIMIT).then_some(next)
                        });
                    } else {
                        st.unknown_live = st.unknown_live.and_then(|c| {
                            let next = c.saturating_add(1);
                            (next <= LOOP_WIDEN_LIMIT).then_some(next)
                        });
                    }
                    let tot = st.total_live();
                    peak = match (peak, tot) {
                        (Some(p), Some(c)) => Some(p.max(c)),
                        _ => None,
                    };
                    if let Some(dl) = dest.as_local()
                        && dl.index() < num_locals
                    {
                        st.active_locals[dl.index()] = Some(sc);
                    }
                }
                IntrinsicOp::TaskWait | IntrinsicOp::TaskCancel => {
                    if let Some(Operand::Move(p) | Operand::Copy(p)) = args.first()
                        && let Some(tl) = p.as_local()
                        && tl.index() < num_locals
                        && let Some(sc) = st.active_locals[tl.index()]
                    {
                        st.active_locals[tl.index()] = None;
                        if let Some(sl) = sc {
                            if let Some(c) = st.scope_live[sl.index()] {
                                st.scope_live[sl.index()] = Some(c.saturating_sub(1));
                            }
                        } else if let Some(c) = st.unknown_live {
                            st.unknown_live = Some(c.saturating_sub(1));
                        }
                    }
                }
                IntrinsicOp::TaskScopeWait | IntrinsicOp::TaskScopeCancelWait => {
                    if let Some(sl) = args.first().and_then(resolve_scope_arg) {
                        st.scope_live[sl.index()] = Some(0);
                        for slot in &mut st.active_locals {
                            if *slot == Some(Some(sl)) {
                                *slot = None;
                            }
                        }
                    }
                }
                IntrinsicOp::BoxDynCreate
                | IntrinsicOp::MutexCreate
                | IntrinsicOp::MutexLock
                | IntrinsicOp::MutexValue
                | IntrinsicOp::MutexUnlock
                | IntrinsicOp::SyncInit
                | IntrinsicOp::SyncLoad
                | IntrinsicOp::SyncStore
                | IntrinsicOp::SyncFetchAdd
                | IntrinsicOp::SyncCompareExchange
                | IntrinsicOp::SyncLoadOrdered(_)
                | IntrinsicOp::SyncStoreOrdered(_)
                | IntrinsicOp::SyncFetchAddOrdered(_)
                | IntrinsicOp::SyncExchangeOrdered(_)
                | IntrinsicOp::SyncCompareExchangeOrdered { .. }
                | IntrinsicOp::CNull
                | IntrinsicOp::CCallback
                | IntrinsicOp::ScopedCallback
                | IntrinsicOp::ScopeArenaNew { .. }
                | IntrinsicOp::ScopeArenaReset
                | IntrinsicOp::ScopePlace { .. }
                | IntrinsicOp::ScopeTryPlace { .. }
                | IntrinsicOp::ScopeMergeBegin { .. }
                | IntrinsicOp::ScopeMergeCommit { .. }
                | IntrinsicOp::ScopeMergeRollback { .. }
                | IntrinsicOp::PoolNew
                | IntrinsicOp::PoolPut
                | IntrinsicOp::PoolGet { .. }
                | IntrinsicOp::PoolRemove
                | IntrinsicOp::PoolLen
                | IntrinsicOp::CellNew
                | IntrinsicOp::CellGet
                | IntrinsicOp::CellSet
                | IntrinsicOp::CellReplace
                | IntrinsicOp::VecNew
                | IntrinsicOp::VecLen
                | IntrinsicOp::VecCapacity
                | IntrinsicOp::VecReserve
                | IntrinsicOp::VecPush
                | IntrinsicOp::VecTryPush
                | IntrinsicOp::VecPop
                | IntrinsicOp::VecTruncate
                | IntrinsicOp::VecBorrow { .. }
                | IntrinsicOp::VecSlice { .. }
                | IntrinsicOp::VecIntoIter
                | IntrinsicOp::VecIntoIterNext
                | IntrinsicOp::VecIntoIterLen
                | IntrinsicOp::YieldNow
                | IntrinsicOp::TaskScopeNew
                | IntrinsicOp::GoSpawn
                | IntrinsicOp::SelectRace
                | IntrinsicOp::TryJoin
                | IntrinsicOp::SerialExecNew
                | IntrinsicOp::AsyncIsCancelled
                | IntrinsicOp::TaskIsReady
                | IntrinsicOp::AsyncBlocking
                | IntrinsicOp::TaskGroupNew
                | IntrinsicOp::TaskGroupCapacity
                | IntrinsicOp::TaskGroupAvailable
                | IntrinsicOp::TaskTryReserve
                | IntrinsicOp::AsyncSleepUntil
                | IntrinsicOp::AsyncWaitI32
                | IntrinsicOp::AsyncWakeI32
                | IntrinsicOp::AsyncWaitI64
                | IntrinsicOp::AsyncWakeI64
                | IntrinsicOp::AsyncTaskScopeEpoch
                | IntrinsicOp::AsyncWaitTaskScope
                | IntrinsicOp::AsyncIoWait
                | IntrinsicOp::AsyncIoClose => {}
            }
        }

        for (_, target) in block.terminator.edges() {
            let ti = target.index();
            if ti >= body.blocks.len() {
                continue;
            }
            match &mut in_state[ti] {
                None => {
                    in_state[ti] = Some(st.clone());
                    worklist.push(ti);
                }
                Some(existing) => {
                    let mut changed = false;
                    let is_loop_hdr = ti <= bi || block_in_loop(body, ti);
                    let merge_count = |old: &mut Option<u32>, new: Option<u32>| -> bool {
                        match (*old, new) {
                            (None, _) => false,
                            (Some(_), None) => {
                                *old = None;
                                true
                            }
                            (Some(o), Some(n)) if n > o => {
                                *old = if is_loop_hdr { None } else { Some(n) };
                                true
                            }
                            (Some(_), Some(_)) => false,
                        }
                    };
                    if merge_count(&mut existing.unknown_live, st.unknown_live) {
                        changed = true;
                    }
                    for (eo, &sn) in existing.scope_live.iter_mut().zip(&st.scope_live) {
                        if merge_count(eo, sn) {
                            changed = true;
                        }
                    }
                    if existing.total_live().is_none() {
                        peak = None;
                    }
                    for (e, &n_val) in existing.active_locals.iter_mut().zip(&st.active_locals) {
                        if *e != n_val && e.is_some() {
                            *e = None;
                            changed = true;
                        }
                    }
                    if changed {
                        worklist.push(ti);
                    }
                }
            }
        }
    }

    peak
}

/// Returns `true` iff `start_bi` lies on a non-empty directed CFG cycle inside `body`.
fn block_in_loop(body: &zil_ir::body::Body, start_bi: usize) -> bool {
    let n = body.blocks.len();
    if start_bi >= n {
        return false;
    }
    let mut visited = vec![false; n];
    let mut stack = Vec::new();
    for (_, target) in body.blocks[start_bi].terminator.edges() {
        let ti = target.index();
        if ti == start_bi {
            return true;
        }
        if ti < n && !visited[ti] {
            visited[ti] = true;
            stack.push(ti);
        }
    }
    while let Some(bi) = stack.pop() {
        for (_, target) in body.blocks[bi].terminator.edges() {
            let ti = target.index();
            if ti == start_bi {
                return true;
            }
            if ti < n && !visited[ti] {
                visited[ti] = true;
                stack.push(ti);
            }
        }
    }
    false
}

/// Proves that `op` evaluates to a single non-negative constant `i64` in `body`
/// (for static `TaskGroup.new(N)` sizing).
///
/// Rejects function parameters, locals with multiple assignments or non-constant
/// assignments, `Call` outputs, `Replace`/`Swap` targets, and any local whose
/// mutable reference or raw address is taken.
fn resolve_const_i64(body: &zil_ir::body::Body, op: &Operand) -> Option<u64> {
    resolve_const_i64_inner(body, op, 8)
}

fn resolve_const_i64_inner(body: &zil_ir::body::Body, op: &Operand, depth: u8) -> Option<u64> {
    if depth == 0 {
        return None;
    }
    match op {
        Operand::Const(ConstValue::Int { bits, .. }) => {
            let signed = *bits as i64;
            if signed >= 0 {
                Some(signed as u64)
            } else {
                None
            }
        }
        Operand::Copy(p) | Operand::Move(p) => {
            let l: Local = p.as_local()?;
            if body.is_param(l) {
                return None;
            }
            let target_root = PlaceRoot::Local(l);
            let mut assign_count = 0usize;
            let mut unique_rhs: Option<&Operand> = None;
            for block in &body.blocks {
                for inst in &block.instructions {
                    match &inst.kind {
                        InstructionKind::Assign { dest, value } => {
                            if matches!(
                                value,
                                Rvalue::Ref {
                                    mutability: Mutability::Exclusive,
                                    place,
                                    ..
                                } | Rvalue::SliceRef {
                                    mutability: Mutability::Exclusive,
                                    place,
                                    ..
                                } | Rvalue::AddrOf { place, .. }
                                if place.root == target_root
                            ) {
                                return None;
                            }
                            if dest.root == target_root {
                                assign_count += 1;
                                if assign_count > 1 || dest.as_local() != Some(l) {
                                    return None;
                                }
                                if let Rvalue::Use(inner) = value {
                                    unique_rhs = Some(inner);
                                } else {
                                    return None;
                                }
                            }
                        }
                        InstructionKind::Replace { place, old, .. } => {
                            if place.root == target_root || *old == l {
                                return None;
                            }
                        }
                        InstructionKind::Swap { left, right } => {
                            if left.root == target_root || right.root == target_root {
                                return None;
                            }
                        }
                        InstructionKind::Drop { .. }
                        | InstructionKind::Abandon { .. }
                        | InstructionKind::StorageLive(_)
                        | InstructionKind::StorageDead(_)
                        | InstructionKind::ScopeEnter(_)
                        | InstructionKind::ScopeExit { .. }
                        | InstructionKind::UnsafeEnter
                        | InstructionKind::UnsafeExit
                        | InstructionKind::SyncEnter
                        | InstructionKind::SyncExit
                        | InstructionKind::SerialEnter { .. }
                        | InstructionKind::SerialExit { .. }
                        | InstructionKind::RegisterDefer { .. } => {}
                    }
                }
                if let Terminator::Call { dest, .. } = &block.terminator
                    && dest.root == target_root
                {
                    return None;
                }
            }
            if assign_count == 1 {
                resolve_const_i64_inner(body, unique_rhs?, depth - 1)
            } else {
                None
            }
        }
        Operand::Const(_) | Operand::Pooled(_) => None,
    }
}

/// Verifies `module` against an active `AsyncDeploymentPolicy` (`spec/async.md §10.3–§10.4`)
/// and computes the static per-entry frame layout and RAM upper-bound report.
pub fn verify_async_deployment(
    module: &Module,
    policy: &AsyncDeploymentPolicy,
) -> Result<AsyncCapacityReport, AsyncDeploymentViolation> {
    verify_async_deployment_for_entry(module, policy, None)
}

/// Entry-aware variant of [`verify_async_deployment`] rooted at an explicit resolved `FnId`.
pub fn verify_async_deployment_for_entry(
    module: &Module,
    policy: &AsyncDeploymentPolicy,
    entry: Option<FnId>,
) -> Result<AsyncCapacityReport, AsyncDeploymentViolation> {
    let mut closure_to_fn: HashMap<ClosureId, FnId> = HashMap::new();
    for (i, func) in module.functions.iter().enumerate() {
        if let Some(cid) = func.body.closure {
            closure_to_fn.insert(cid, FnId::from_index(i));
        }
    }

    let suspends = compute_stackless_suspend_summary(module);
    let (roots, reachable, edges) = compute_reachable(module, &closure_to_fn, entry);
    let n = module.functions.len();

    // 1. Check bare_metal & no_heap violations across all reachable functions (`§10.3`)
    //    and collect exact runtime storage metadata (`uses_bounded_async`, `uses_timer`,
    //    scope/group counts, and every reachable spawn site's `(cl_ty, res_ty, c_fn_id)`).
    let mut unverified_chains: Vec<String> = Vec::new();
    let mut static_group_slots_total: u64 = 0;
    let mut uses_bounded_async = false;
    let mut uses_timer = false;
    let mut uses_async_io = false;
    let mut uses_serial_exec = false;
    let mut has_any_go_spawn = false;
    let mut has_infallible_go_spawn = false;
    let mut has_unbounded_host_try_reserve = false;
    let mut own_scope_new = vec![0u64; n];
    let mut own_group_new = vec![0u64; n];
    let mut own_group_slots = vec![0u64; n];
    let mut spawn_sites: Vec<(TyId, TyId, FnId)> = Vec::new();
    let mut fn_go_spawn_callees: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut fn_group_spawn_callees: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (fi, func) in module.functions.iter().enumerate() {
        if !reachable[fi] {
            continue;
        }
        let fid = FnId::from_index(fi);
        for decl in &func.body.locals {
            if matches!(
                module.tys.get(decl.ty),
                Some(TyKind::Opaque(
                    OpaqueTy::AsyncTaskGroup | OpaqueTy::AsyncTaskReservation { .. }
                ))
            ) {
                uses_bounded_async = true;
            }
        }
        for (bi, block) in func.body.blocks.iter().enumerate() {
            if block
                .instructions
                .iter()
                .any(|inst| matches!(inst.kind, InstructionKind::SerialEnter { .. }))
            {
                uses_serial_exec = true;
            }
            if let Terminator::Call {
                callee, args, dest, ..
            } = &block.terminator
            {
                match callee {
                    Callee::Intrinsic(IntrinsicOp::AsyncBlocking) => {
                        if policy.bare_metal && !policy.has_blocking_pool {
                            return Err(AsyncDeploymentViolation {
                                function: fid,
                                code: "E-ASYNC-BARE-METAL-BLOCKING",
                                message: format!(
                                    "`blocking(...)` in `{}` requires a blocking thread pool unavailable on bare-metal target (`spec/async.md §10.3`)",
                                    func.name
                                ),
                            });
                        }
                        if policy.no_heap {
                            return Err(AsyncDeploymentViolation {
                                function: fid,
                                code: "E-ASYNC-NO-HEAP",
                                message: format!(
                                    "`blocking(...)` in `{}` requires heap allocation for offloaded closure/result storage and is forbidden under `--no-heap` (`spec/async.md §10.3`)",
                                    func.name
                                ),
                            });
                        }
                    }
                    Callee::Intrinsic(op) if is_general_heap_op(*op) => {
                        if matches!(op, IntrinsicOp::AsyncIoWait | IntrinsicOp::AsyncIoClose) {
                            uses_async_io = true;
                        }
                        if matches!(op, IntrinsicOp::SerialExecNew) {
                            uses_serial_exec = true;
                        }
                        if policy.no_heap {
                            return Err(AsyncDeploymentViolation {
                                function: fid,
                                code: "E-ASYNC-NO-HEAP",
                                message: format!(
                                    "reachable general-heap operation `{op:?}` in `{}` is forbidden under `--no-heap` (`spec/async.md §10.3`)",
                                    func.name
                                ),
                            });
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::TaskScopeNew) => {
                        own_scope_new[fi] = own_scope_new[fi].saturating_add(1);
                    }
                    Callee::Intrinsic(IntrinsicOp::AsyncSleepUntil) => {
                        uses_timer = true;
                    }
                    Callee::Intrinsic(IntrinsicOp::GoSpawn) => {
                        has_any_go_spawn = true;
                        has_infallible_go_spawn = true;
                        if policy.no_heap && policy.default_group_capacity.unwrap_or(0) == 0 {
                            return Err(AsyncDeploymentViolation {
                                function: fid,
                                code: "E-ASYNC-NO-HEAP",
                                message: format!(
                                    "unbounded `go` in `{}` requires general heap allocation under `--no-heap`; configure a non-zero `--default-task-capacity` or use a bounded `task.Group` (`spec/async.md §10.3`)",
                                    func.name
                                ),
                            });
                        }
                        if policy.fallible_capacity && policy.default_group_capacity.is_none() {
                            return Err(AsyncDeploymentViolation {
                                function: fid,
                                code: "E-ASYNC-CAPACITY-EXCEEDED",
                                message: format!(
                                    "infallible `go` in `{}` requires a bounded `--default-task-capacity` when `--fallible-capacity` is active (`spec/async.md §4.5, §10.3`)",
                                    func.name
                                ),
                            });
                        }
                        let cx = func.body.cx(&module.tys);
                        if let Some(Operand::Copy(cl_p) | Operand::Move(cl_p)) = args.get(1)
                            && let Ok(cl_pt) = zil_ir::body::type_place(cl_p, &cx)
                            && let Ok(d_pt) = zil_ir::body::type_place(dest, &cx)
                            && let Some(c_fn) =
                                resolve_closure_place_fn(module, &func.body, cl_p, &closure_to_fn)
                        {
                            let res_ty = match module.tys.get(d_pt.ty()) {
                                Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) => *result,
                                _ => d_pt.ty(),
                            };
                            spawn_sites.push((cl_pt.ty(), res_ty, c_fn));
                            fn_go_spawn_callees[fi].push(c_fn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::TaskReserveStart) => {
                        has_any_go_spawn = true;
                        uses_bounded_async = true;
                        let cx = func.body.cx(&module.tys);
                        if let Some(Operand::Copy(cl_p) | Operand::Move(cl_p)) = args.get(2)
                            && let Ok(cl_pt) = zil_ir::body::type_place(cl_p, &cx)
                            && let Ok(d_pt) = zil_ir::body::type_place(dest, &cx)
                            && let Some(c_fn) =
                                resolve_closure_place_fn(module, &func.body, cl_p, &closure_to_fn)
                        {
                            let res_ty = match module.tys.get(d_pt.ty()) {
                                Some(TyKind::Opaque(OpaqueTy::AsyncTask { result, .. })) => *result,
                                _ => d_pt.ty(),
                            };
                            spawn_sites.push((cl_pt.ty(), res_ty, c_fn));
                            fn_group_spawn_callees[fi].push(c_fn.index());
                        }
                    }
                    Callee::Intrinsic(IntrinsicOp::TaskTryReserve) => {
                        uses_bounded_async = true;
                        if args.len() < 2 {
                            has_unbounded_host_try_reserve = true;
                            if policy.no_heap && policy.default_group_capacity.unwrap_or(0) == 0 {
                                return Err(AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-NO-HEAP",
                                    message: format!(
                                        "default-pool `task.try_reserve` in `{}` requires a non-zero `--default-task-capacity` under `--no-heap` (or use a bounded `TaskGroup`) (`spec/async.md §4.6, §10.3`)",
                                        func.name
                                    ),
                                });
                            }
                        }
                    }
                    Callee::Intrinsic(
                        IntrinsicOp::TaskGroupCapacity | IntrinsicOp::TaskGroupAvailable,
                    ) => {
                        uses_bounded_async = true;
                    }
                    Callee::Intrinsic(IntrinsicOp::TaskGroupNew) => {
                        uses_bounded_async = true;
                        own_group_new[fi] = own_group_new[fi].saturating_add(1);
                        if block_in_loop(&func.body, bi)
                            && (policy.no_heap
                                || policy.fallible_capacity
                                || policy.ram_budget_bytes.is_some())
                        {
                            unverified_chains
                                .push(format!("{}: task.Group.new inside loop", func.name));
                        }
                        if let Some(a0) = args.first()
                            && let Some(cap) = resolve_const_i64(&func.body, a0)
                        {
                            own_group_slots[fi] = own_group_slots[fi].checked_add(cap).ok_or(
                                AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-RAM-BUDGET",
                                    message: "bounded task group slot count overflow".into(),
                                },
                            )?;
                            static_group_slots_total = static_group_slots_total
                                .checked_add(cap)
                                .ok_or(AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-RAM-BUDGET",
                                    message: "bounded task group slot count overflow".into(),
                                })?;
                        } else if policy.no_heap
                            || policy.fallible_capacity
                            || policy.ram_budget_bytes.is_some()
                        {
                            unverified_chains
                                .push(format!("{}: dynamic task.Group capacity", func.name));
                        }
                    }
                    Callee::DynSlot { object, slot } => {
                        if crate::async_verify::dyn_slot_suspends(module, &func.body, object, *slot)
                        {
                            if policy.no_heap {
                                return Err(AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-NO-HEAP",
                                    message: format!(
                                        "resumable dynamic trait dispatch in `{}` has statically unknown child frame layout and is forbidden under `--no-heap` (`zil_async.md §10.4`)",
                                        func.name
                                    ),
                                });
                            }
                            unverified_chains
                                .push(format!("{}: resumable dynamic dispatch", func.name));
                        }
                    }
                    Callee::Indirect(_) => {
                        if suspends[fi] {
                            unverified_chains.push(format!("{}: indirect call", func.name));
                        }
                    }
                    Callee::Direct(_)
                    | Callee::Closure { .. }
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {}
                }
            }
        }
    }

    // 2. Detect cycles among reachable suspending functions (`§10.4.4`).
    let mut color = vec![0u8; n]; // 0 = white, 1 = gray, 2 = black
    let mut in_cycle = vec![false; n];
    fn dfs_cycle(
        u: usize,
        edges: &[Vec<usize>],
        reachable: &[bool],
        suspends: &[bool],
        color: &mut [u8],
        in_cycle: &mut [bool],
    ) {
        color[u] = 1;
        for &v in &edges[u] {
            if !reachable[v] {
                continue;
            }
            if color[v] == 1 {
                if suspends[u] || suspends[v] {
                    in_cycle[u] = true;
                    in_cycle[v] = true;
                }
            } else if color[v] == 0 {
                dfs_cycle(v, edges, reachable, suspends, color, in_cycle);
            }
        }
        color[u] = 2;
    }
    for i in 0..n {
        if reachable[i] && color[i] == 0 {
            dfs_cycle(i, &edges, &reachable, &suspends, &mut color, &mut in_cycle);
        }
    }
    for (fi, &cyc) in in_cycle.iter().enumerate() {
        if cyc {
            if policy.no_heap {
                return Err(AsyncDeploymentViolation {
                    function: FnId::from_index(fi),
                    code: "E-ASYNC-NO-HEAP",
                    message: format!(
                        "recursive suspending call chain involving `{}` requires heap frame allocation and is forbidden under `--no-heap` (`spec/async.md §10.4`)",
                        module.functions[fi].name
                    ),
                });
            }
            unverified_chains.push(format!(
                "{}: recursive suspending call chain",
                module.functions[fi].name
            ));
        }
    }

    // 3. Compute local self-frame size & alignment for each reachable function (`§10.4.1`).
    // 3. Compute per-function self frame storage layouts matching `stackless.rs`:
    //    - Suspending functions emit `%__zil_frame_<u> = type { i32, ptr, ptr, <wait_node|i8>, <locals...>, <child_frames...>, <select_states...>, <dyn_slot?>, <serial_slot?> }`
    //    - Non-suspending functions run on the direct stack (`DIRECT_FRAME_OVERHEAD_BYTES + locals`).
    let fn_uses_wait_node = |func: &zil_ir::body::Function| -> bool {
        func.body.blocks.iter().any(|b| {
            matches!(
                &b.terminator,
                Terminator::Call {
                    callee: Callee::Intrinsic(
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
                    ),
                    ..
                }
            )
        })
    };
    let fn_uses_serial_exec = |func: &zil_ir::body::Function| -> bool {
        func.body.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|inst| matches!(inst.kind, InstructionKind::SerialEnter { .. }))
        })
    };

    let mut self_base_fields: Vec<Vec<(u64, u64)>> = vec![Vec::new(); n];
    let mut self_frame_bytes = vec![0u64; n];
    let mut self_frame_align = vec![8u64; n];
    for (fi, func) in module.functions.iter().enumerate() {
        if !reachable[fi] {
            continue;
        }
        let fid = FnId::from_index(fi);
        let mut seen = Vec::new();
        if suspends[fi] {
            let mut fields = Vec::with_capacity(4 + func.body.locals.len());
            fields.push((4, 4)); // state: i32
            fields.push((8, 8)); // resume: ptr
            fields.push((8, 8)); // cancel: ptr
            // `%__zil_wait_node` = `{ i32, i32, i32, i32, ptr, ptr, ptr, ptr, ptr, i64 }` = (64, 8), else `i8` (1, 1).
            fields.push(if fn_uses_wait_node(func) {
                (64, 8)
            } else {
                (1, 1)
            });
            let layout = module.target.target.layout();
            for local in &func.body.locals {
                let lay = storage_size_align(&module.tys, layout, local.ty, &mut seen).map_err(
                    |reason| AsyncDeploymentViolation {
                        function: fid,
                        code: "E-ASYNC-RAM-BUDGET",
                        message: format!("frame layout overflow in `{}`: {reason}", func.name),
                    },
                )?;
                fields.push(lay);
            }
            let mut self_fields = fields.clone();
            if fn_uses_serial_exec(func) {
                // Matches `stackless.rs`: `serial_slot_field: { ptr, ptr }` (16 bytes, align 8).
                self_fields.push((16, 8));
            }
            let (sz, al) =
                layout_pairs(&self_fields).map_err(|reason| AsyncDeploymentViolation {
                    function: fid,
                    code: "E-ASYNC-RAM-BUDGET",
                    message: format!("frame layout overflow in `{}`: {reason}", func.name),
                })?;
            self_base_fields[fi] = fields;
            self_frame_bytes[fi] = sz;
            self_frame_align[fi] = al.max(8);
        } else {
            let layout = module.target.target.layout();
            let (locals_bytes, locals_align) = layout_seq(
                &module.tys,
                layout,
                func.body.locals.iter().map(|l| l.ty),
                &mut seen,
            )
            .map_err(|reason| AsyncDeploymentViolation {
                function: fid,
                code: "E-ASYNC-RAM-BUDGET",
                message: format!("frame layout overflow in `{}`: {reason}", func.name),
            })?;
            let align = locals_align.max(8);
            let off =
                align_up(DIRECT_FRAME_OVERHEAD_BYTES, align).ok_or(AsyncDeploymentViolation {
                    function: fid,
                    code: "E-ASYNC-RAM-BUDGET",
                    message: format!("frame header alignment overflow in `{}`", func.name),
                })?;
            let total = off
                .checked_add(locals_bytes)
                .and_then(|v| align_up(v, align))
                .ok_or(AsyncDeploymentViolation {
                    function: fid,
                    code: "E-ASYNC-RAM-BUDGET",
                    message: format!("frame size overflow in `{}`", func.name),
                })?;
            self_frame_bytes[fi] = total;
            self_frame_align[fi] = align;
        }
    }

    // 4. Compute exact transitive physical frame sizes matching `stackless.rs`:
    //    - Suspending functions physically embed ONE field per distinct inlineable suspending
    //      direct/closure callee (`callee_to_field`), PLUS ONE state field per `SelectRace`/
    //      `TryJoin` site (containing arm headers, result/closure storage, and inline arm frames),
    //      PLUS an optional `{ ptr, ptr }` slot for resumable `DynSlot` calls.
    //    - Synchronous functions take `self + max(sync child)` on the call stack.
    let mut local_peaks: Vec<Option<u32>> = vec![Some(0); n];
    for (fi, func) in module.functions.iter().enumerate() {
        if reachable[fi] {
            local_peaks[fi] = compute_local_infallible_spawn_peak(&func.body);
        }
    }

    let mut total_frame_bytes = self_frame_bytes.clone();
    let mut total_frame_align = self_frame_align.clone();
    let mut total_peaks = local_peaks.clone();
    let mut susp_inline_depth = vec![0usize; n];

    // Fixed-point propagation over non-cyclic call edges (bounded rounds for safety).
    for _ in 0..n.max(1) {
        let mut changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if !reachable[fi] || in_cycle[fi] {
                continue;
            }
            let fid = FnId::from_index(fi);
            let mut max_child_peak: Option<u32> = Some(0);
            let mut max_child_susp_depth = 0usize;
            let mut seen_inline_callees: HashSet<usize> = HashSet::new();
            let mut has_dyn_slot = false;
            let mut frame_fields = if suspends[fi] {
                self_base_fields[fi].clone()
            } else {
                Vec::new()
            };
            let mut max_sync_child = 0u64;
            let mut max_sync_align = self_frame_align[fi];
            let cx = func.body.cx(&module.tys);
            let mut seen_tys = Vec::new();

            for block in &func.body.blocks {
                let Terminator::Call {
                    callee, args, dest, ..
                } = &block.terminator
                else {
                    continue;
                };
                match callee {
                    Callee::Direct(target) if target.index() < n && target.index() != fi => {
                        let ti = target.index();
                        if suspends[fi] && suspends[ti] {
                            max_child_susp_depth =
                                max_child_susp_depth.max(susp_inline_depth[ti].saturating_add(1));
                            if seen_inline_callees.insert(ti) {
                                frame_fields.push((total_frame_bytes[ti], total_frame_align[ti]));
                            }
                        } else if !suspends[fi] && !suspends[ti] {
                            max_sync_child = max_sync_child.max(total_frame_bytes[ti]);
                            max_sync_align = max_sync_align.max(total_frame_align[ti]);
                        }
                        max_child_peak = match (max_child_peak, total_peaks[ti]) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            _ => None,
                        };
                    }
                    Callee::Closure { closure, .. } => {
                        if let Some(cfn) =
                            resolve_closure_place_fn(module, &func.body, closure, &closure_to_fn)
                            && cfn.index() < n
                            && cfn.index() != fi
                        {
                            let ci = cfn.index();
                            if suspends[fi] && suspends[ci] {
                                max_child_susp_depth = max_child_susp_depth
                                    .max(susp_inline_depth[ci].saturating_add(1));
                                if seen_inline_callees.insert(ci) {
                                    frame_fields
                                        .push((total_frame_bytes[ci], total_frame_align[ci]));
                                }
                            } else if !suspends[fi] && !suspends[ci] {
                                max_sync_child = max_sync_child.max(total_frame_bytes[ci]);
                                max_sync_align = max_sync_align.max(total_frame_align[ci]);
                            }
                            max_child_peak = match (max_child_peak, total_peaks[ci]) {
                                (Some(a), Some(b)) => Some(a.max(b)),
                                _ => None,
                            };
                        }
                    }
                    Callee::Intrinsic(op @ (IntrinsicOp::SelectRace | IntrinsicOp::TryJoin)) => {
                        // Exact mirror of `stackless.rs::build_select_race_state_ty`:
                        // `{ i32, i32, { i32, i32, ptr, <res>, <cl>, [child_frame] }, ... }`.
                        let mut st_fields: Vec<(u64, u64)> = Vec::with_capacity(2 + args.len());
                        st_fields.push((4, 4));
                        st_fields.push((4, 4));
                        let mut arm_peak: Option<u32> = Some(0);
                        let dest_ty_opt = zil_ir::body::type_place(dest, &cx).ok().map(|p| p.ty());
                        for (arm_idx, arg) in args.iter().enumerate() {
                            let cl_ty_opt = match arg {
                                Operand::Copy(p) | Operand::Move(p) => {
                                    zil_ir::body::type_place(p, &cx).ok().map(|pt| pt.ty())
                                }
                                Operand::Const(_) | Operand::Pooled(_) => None,
                            };
                            let layout = module.target.target.layout();
                            let cl_lay = match cl_ty_opt {
                                Some(ct) => {
                                    storage_size_align(&module.tys, layout, ct, &mut seen_tys).map_err(
                                        |reason| AsyncDeploymentViolation {
                                            function: fid,
                                            code: "E-ASYNC-RAM-BUDGET",
                                            message: format!(
                                                "select/try_join closure layout overflow in `{}`: {reason}",
                                                func.name
                                            ),
                                        },
                                    )?
                                }
                                None => (8, 8),
                            };
                            let res_ty_opt = if *op == IntrinsicOp::SelectRace {
                                dest_ty_opt.and_then(|dt| {
                                    if let Some(TyKind::Adt {
                                        adt: out_adt,
                                        args: out_args,
                                    }) = module.tys.get(dt)
                                    {
                                        module
                                            .tys
                                            .get_adt(*out_adt)
                                            .and_then(|d| d.variants.get(arm_idx))
                                            .and_then(|v| v.fields.first())
                                            .map(|f| {
                                                module
                                                    .tys
                                                    .subst_lookup(f.ty, *out_args)
                                                    .unwrap_or(f.ty)
                                            })
                                    } else {
                                        None
                                    }
                                })
                            } else {
                                cl_ty_opt.and_then(|ct| {
                                    if let Some(TyKind::Closure { def, args: cargs }) =
                                        module.tys.get(ct)
                                    {
                                        module.tys.closure(*def).map(|cd| {
                                            module
                                                .tys
                                                .subst_lookup(cd.result, *cargs)
                                                .unwrap_or(cd.result)
                                        })
                                    } else {
                                        None
                                    }
                                })
                            };
                            let res_lay = match res_ty_opt {
                                Some(rt) => {
                                    storage_size_align(&module.tys, layout, rt, &mut seen_tys).map_err(
                                        |reason| AsyncDeploymentViolation {
                                            function: fid,
                                            code: "E-ASYNC-RAM-BUDGET",
                                            message: format!(
                                                "select/try_join result layout overflow in `{}`: {reason}",
                                                func.name
                                            ),
                                        },
                                    )?
                                }
                                None => (8, 8),
                            };
                            let mut arm_fields = vec![(4, 4), (4, 4), (8, 8), res_lay, cl_lay];
                            if let Some(cfn) =
                                resolve_closure_operand_fn(module, &func.body, arg, &closure_to_fn)
                            {
                                let ci = cfn.index();
                                if suspends[ci] {
                                    if suspends[fi] {
                                        max_child_susp_depth = max_child_susp_depth
                                            .max(susp_inline_depth[ci].saturating_add(1));
                                    }
                                    arm_fields.push((total_frame_bytes[ci], total_frame_align[ci]));
                                }
                                arm_peak = match (arm_peak, total_peaks[ci]) {
                                    (Some(a), Some(b)) => a.checked_add(b),
                                    _ => None,
                                };
                            }
                            let arm_lay = layout_pairs(&arm_fields).map_err(|reason| {
                                AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-RAM-BUDGET",
                                    message: format!(
                                        "select/try_join arm frame overflow in `{}`: {reason}",
                                        func.name
                                    ),
                                }
                            })?;
                            st_fields.push(arm_lay);
                        }
                        if suspends[fi] {
                            let st_lay = layout_pairs(&st_fields).map_err(|reason| {
                                AsyncDeploymentViolation {
                                    function: fid,
                                    code: "E-ASYNC-RAM-BUDGET",
                                    message: format!(
                                        "select/try_join state overflow in `{}`: {reason}",
                                        func.name
                                    ),
                                }
                            })?;
                            frame_fields.push(st_lay);
                        }
                        max_child_peak = match (max_child_peak, arm_peak) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            _ => None,
                        };
                    }
                    Callee::DynSlot { .. } => {
                        if suspends[fi] && !has_dyn_slot {
                            has_dyn_slot = true;
                            frame_fields.push((16, 8));
                        }
                    }
                    Callee::Direct(_)
                    | Callee::Indirect(_)
                    | Callee::Foreign(_)
                    | Callee::Intrinsic(_) => {}
                }
            }
            if suspends[fi] && fn_uses_serial_exec(func) {
                // Matches `stackless.rs`: `serial_slot_field: { ptr, ptr }` (16 bytes, align 8).
                frame_fields.push((16, 8));
            }

            if suspends[fi] && max_child_susp_depth > susp_inline_depth[fi] {
                susp_inline_depth[fi] = max_child_susp_depth;
                changed = true;
            }
            let (combined_frame, combined_align) = if suspends[fi] {
                let (sz, al) =
                    layout_pairs(&frame_fields).map_err(|reason| AsyncDeploymentViolation {
                        function: fid,
                        code: "E-ASYNC-RAM-BUDGET",
                        message: format!(
                            "transitive frame size overflow in `{}`: {reason}",
                            func.name
                        ),
                    })?;
                (sz, al.max(8))
            } else {
                let sz = self_frame_bytes[fi]
                    .checked_add(max_sync_child)
                    .and_then(|v| align_up(v, max_sync_align))
                    .ok_or(AsyncDeploymentViolation {
                        function: fid,
                        code: "E-ASYNC-RAM-BUDGET",
                        message: format!("sync stack size overflow in `{}`", func.name),
                    })?;
                (sz, max_sync_align)
            };
            if combined_frame > total_frame_bytes[fi] {
                total_frame_bytes[fi] = combined_frame;
                changed = true;
            }
            if combined_align > total_frame_align[fi] {
                total_frame_align[fi] = combined_align;
                changed = true;
            }
            let combined_peak = match (local_peaks[fi], max_child_peak) {
                (Some(lp), Some(cp)) => lp.checked_add(cp),
                _ => None,
            };
            if combined_peak != total_peaks[fi] {
                total_peaks[fi] = combined_peak;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // 4b. Enforce inline child-frame depth limit matching `stackless.rs` (`MAX_INLINE_FRAME_DEPTH`).
    //     Any suspending function exceeding this depth cannot be inlined into callers and would
    //     fall back to heap `@__zil_async_frame_alloc`, which aborts under `--no-heap`.
    for (fi, &depth) in susp_inline_depth.iter().enumerate() {
        if reachable[fi] && suspends[fi] && depth > zil_base::MAX_INLINE_FRAME_DEPTH {
            if policy.no_heap {
                return Err(AsyncDeploymentViolation {
                    function: FnId::from_index(fi),
                    code: "E-ASYNC-NO-HEAP",
                    message: format!(
                        "suspending call chain in `{}` reaches inline frame depth {}, exceeding maximum inline depth {} under `--no-heap` (`spec/async.md §10.4`)",
                        module.functions[fi].name,
                        depth,
                        zil_base::MAX_INLINE_FRAME_DEPTH
                    ),
                });
            }
            unverified_chains.push(format!(
                "{}: suspending inline depth {} exceeds {}",
                module.functions[fi].name,
                depth,
                zil_base::MAX_INLINE_FRAME_DEPTH
            ));
        }
    }

    // Bottom-up upper bound on concurrently live `AsyncTaskScope`, `TaskGroup`, and group slot
    // allocations along any call tree (computed BEFORE Step 5 so `--fallible-capacity` and
    // host `--ram-budget` share one unified capacity proof across `go`, `TaskGroup`, and
    // concurrent `try_join`/`select` arms).
    let mut tree_scopes = own_scope_new.clone();
    let mut tree_groups = own_group_new.clone();
    let mut tree_group_slots = own_group_slots.clone();
    for _ in 0..=n {
        let mut changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if !reachable[fi] || in_cycle[fi] {
                continue;
            }
            let mut max_child_scopes = 0u64;
            let mut sum_child_groups = 0u64;
            let mut sum_child_group_slots = 0u64;
            for block in &func.body.blocks {
                if let Terminator::Call { callee, args, .. } = &block.terminator {
                    match callee {
                        Callee::Direct(target) if target.index() < n && target.index() != fi => {
                            let ti = target.index();
                            max_child_scopes = max_child_scopes.max(tree_scopes[ti]);
                            sum_child_groups = sum_child_groups.saturating_add(tree_groups[ti]);
                            sum_child_group_slots =
                                sum_child_group_slots.saturating_add(tree_group_slots[ti]);
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) = resolve_closure_place_fn(
                                module,
                                &func.body,
                                closure,
                                &closure_to_fn,
                            ) && cfn.index() < n
                                && cfn.index() != fi
                            {
                                let ci = cfn.index();
                                max_child_scopes = max_child_scopes.max(tree_scopes[ci]);
                                sum_child_groups = sum_child_groups.saturating_add(tree_groups[ci]);
                                sum_child_group_slots =
                                    sum_child_group_slots.saturating_add(tree_group_slots[ci]);
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            let mut arm_s = 0u64;
                            for arg in args {
                                if let Some(cfn) = resolve_closure_operand_fn(
                                    module,
                                    &func.body,
                                    arg,
                                    &closure_to_fn,
                                ) && cfn.index() < n
                                    && cfn.index() != fi
                                {
                                    let ci = cfn.index();
                                    arm_s = arm_s.saturating_add(tree_scopes[ci]);
                                    sum_child_groups =
                                        sum_child_groups.saturating_add(tree_groups[ci]);
                                    sum_child_group_slots =
                                        sum_child_group_slots.saturating_add(tree_group_slots[ci]);
                                }
                            }
                            max_child_scopes = max_child_scopes.max(arm_s);
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
            }
            let ns = own_scope_new[fi].saturating_add(max_child_scopes);
            let ng = own_group_new[fi].saturating_add(sum_child_groups);
            let ngs = own_group_slots[fi].saturating_add(sum_child_group_slots);
            if ns > tree_scopes[fi] {
                tree_scopes[fi] = ns;
                changed = true;
            }
            if ng > tree_groups[fi] {
                tree_groups[fi] = ng;
                changed = true;
            }
            if ngs > tree_group_slots[fi] {
                tree_group_slots[fi] = ngs;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    if policy.no_heap || policy.fallible_capacity || policy.ram_budget_bytes.is_some() {
        for (fi, func) in module.functions.iter().enumerate() {
            if !reachable[fi] || in_cycle[fi] {
                continue;
            }
            for (bi, block) in func.body.blocks.iter().enumerate() {
                if !block_in_loop(&func.body, bi) {
                    continue;
                }
                if let Terminator::Call { callee, args, .. } = &block.terminator {
                    match callee {
                        Callee::Direct(target) if target.index() < n => {
                            let ti = target.index();
                            if tree_groups[ti] > 0 || tree_group_slots[ti] > 0 {
                                unverified_chains.push(format!(
                                    "{}: task.Group creation inside loop via `{}`",
                                    func.name, module.functions[ti].name
                                ));
                            }
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) = resolve_closure_place_fn(
                                module,
                                &func.body,
                                closure,
                                &closure_to_fn,
                            ) && cfn.index() < n
                                && (tree_groups[cfn.index()] > 0
                                    || tree_group_slots[cfn.index()] > 0)
                            {
                                unverified_chains.push(format!(
                                    "{}: task.Group creation inside loop via `{}`",
                                    func.name,
                                    module.functions[cfn.index()].name
                                ));
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            for arg in args {
                                if let Some(cfn) = resolve_closure_operand_fn(
                                    module,
                                    &func.body,
                                    arg,
                                    &closure_to_fn,
                                ) && cfn.index() < n
                                    && (tree_groups[cfn.index()] > 0
                                        || tree_group_slots[cfn.index()] > 0)
                                {
                                    unverified_chains.push(format!(
                                        "{}: task.Group creation inside loop via `{}`",
                                        func.name,
                                        module.functions[cfn.index()].name
                                    ));
                                }
                            }
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
            }
        }
    }

    // Unified default-pool `go` demand across direct calls, concurrent `try_join`/`select` arms,
    // nested `go` children, AND concurrent explicit `TaskGroup` parent tasks (including when
    // `TaskGroup^` is passed to helpers or captured by spawned children).
    let opt_max = |a: Option<u64>, b: Option<u64>| -> Option<u64> {
        match (a, b) {
            (Some(x), Some(y)) => Some(x.max(y)),
            _ => None,
        }
    };
    let opt_add = |a: Option<u64>, b: Option<u64>| -> Option<u64> {
        match (a, b) {
            (Some(x), Some(y)) => x.checked_add(y),
            _ => None,
        }
    };
    let opt_mul_u64 = |count: u64, per_item: Option<u64>| -> Option<u64> {
        if count == 0 {
            Some(0)
        } else {
            per_item.and_then(|v| count.checked_mul(v))
        }
    };
    let local_group_peaks: Vec<Option<u32>> = module
        .functions
        .iter()
        .enumerate()
        .map(|(fi, func)| {
            if reachable[fi] && own_group_slots[fi] > 0 {
                compute_local_group_parent_peak(module, &func.body)
            } else {
                Some(0)
            }
        })
        .collect();
    let mut go_demand: Vec<Option<u64>> = local_peaks.iter().map(|p| p.map(u64::from)).collect();
    let mut tree_max_grp_child_go: Vec<Option<u64>> = vec![Some(0); n];
    for _ in 0..=(2 * n) {
        let mut changed = false;
        for (fi, func) in module.functions.iter().enumerate() {
            if !reachable[fi] || in_cycle[fi] {
                continue;
            }
            let mut max_call_go: Option<u64> = Some(0);
            let mut max_grp_child: Option<u64> = Some(0);
            for &ci in &fn_group_spawn_callees[fi] {
                if ci < n && ci != fi {
                    max_grp_child = opt_max(max_grp_child, go_demand[ci]);
                    max_grp_child = opt_max(max_grp_child, tree_max_grp_child_go[ci]);
                }
            }
            let mut max_go_child: Option<u64> = Some(0);
            for &ci in &fn_go_spawn_callees[fi] {
                if ci < n && ci != fi {
                    max_go_child = opt_max(max_go_child, go_demand[ci]);
                    max_grp_child = opt_max(max_grp_child, tree_max_grp_child_go[ci]);
                }
            }
            for block in &func.body.blocks {
                if let Terminator::Call { callee, args, .. } = &block.terminator {
                    match callee {
                        Callee::Direct(target) if target.index() < n && target.index() != fi => {
                            let ti = target.index();
                            max_call_go = opt_max(max_call_go, go_demand[ti]);
                            max_grp_child = opt_max(max_grp_child, tree_max_grp_child_go[ti]);
                        }
                        Callee::Closure { closure, .. } => {
                            if let Some(cfn) = resolve_closure_place_fn(
                                module,
                                &func.body,
                                closure,
                                &closure_to_fn,
                            ) && cfn.index() < n
                                && cfn.index() != fi
                            {
                                let ci = cfn.index();
                                max_call_go = opt_max(max_call_go, go_demand[ci]);
                                max_grp_child = opt_max(max_grp_child, tree_max_grp_child_go[ci]);
                            }
                        }
                        Callee::Intrinsic(IntrinsicOp::SelectRace | IntrinsicOp::TryJoin) => {
                            let mut arm_sum: Option<u64> = Some(0);
                            for arg in args {
                                if let Some(cfn) = resolve_closure_operand_fn(
                                    module,
                                    &func.body,
                                    arg,
                                    &closure_to_fn,
                                ) && cfn.index() < n
                                    && cfn.index() != fi
                                {
                                    let ci = cfn.index();
                                    arm_sum = opt_add(arm_sum, go_demand[ci]);
                                    max_grp_child =
                                        opt_max(max_grp_child, tree_max_grp_child_go[ci]);
                                }
                            }
                            max_call_go = opt_max(max_call_go, arm_sum);
                        }
                        Callee::Direct(_)
                        | Callee::Indirect(_)
                        | Callee::DynSlot { .. }
                        | Callee::Foreign(_)
                        | Callee::Intrinsic(_) => {}
                    }
                }
            }
            let own_go_with_children = match local_peaks[fi] {
                None => None,
                Some(lp) => {
                    let lp64 = u64::from(lp);
                    opt_add(Some(lp64), opt_mul_u64(lp64, max_go_child))
                }
            };
            let effective_own_group_parents = match local_group_peaks[fi] {
                Some(lp) => own_group_slots[fi].min(u64::from(lp)),
                None => own_group_slots[fi],
            };
            let own_grp_children_go = opt_mul_u64(effective_own_group_parents, max_grp_child);
            let next_demand = opt_add(
                opt_add(own_go_with_children, own_grp_children_go),
                max_call_go,
            );
            if max_grp_child != tree_max_grp_child_go[fi] {
                tree_max_grp_child_go[fi] = max_grp_child;
                changed = true;
            }
            if next_demand != go_demand[fi] {
                go_demand[fi] = next_demand;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // 5. Enforce `--fallible-capacity` proof obligations (`§4.5, §4.6, §10.3, §10.4.3–4`).
    if policy.fallible_capacity {
        if !unverified_chains.is_empty() {
            let fid = FnId::from_index(*roots.first().unwrap_or(&0));
            return Err(AsyncDeploymentViolation {
                function: fid,
                code: "E-ASYNC-CAPACITY-EXCEEDED",
                message: format!(
                    "cannot statically prove async capacity due to unverified call chain(s): {} (`spec/async.md §10.4`)",
                    unverified_chains.join("; ")
                ),
            });
        }
        if has_infallible_go_spawn && has_unbounded_host_try_reserve {
            let fid = FnId::from_index(*roots.first().unwrap_or(&0));
            return Err(AsyncDeploymentViolation {
                function: fid,
                code: "E-ASYNC-CAPACITY-EXCEEDED",
                message: "cannot mix infallible `go` and default-pool `task.try_reserve` under `--fallible-capacity` because default-pool reservations can starve infallible `go`; use an explicit `TaskGroup` (`spec/async.md §4.5, §4.6, §10.3`)".into(),
            });
        }
        if let Some(cap) = policy.default_group_capacity {
            let cap64 = u64::from(cap);
            for (fi, func) in module.functions.iter().enumerate() {
                if !reachable[fi] {
                    continue;
                }
                let fid = FnId::from_index(fi);
                match go_demand[fi] {
                    None => {
                        return Err(AsyncDeploymentViolation {
                            function: fid,
                            code: "E-ASYNC-CAPACITY-EXCEEDED",
                            message: format!(
                                "infallible `go` in `{}` has unbounded concurrent spawns under `--fallible-capacity` (default capacity = {}); use `task.try_reserve` or wait inside the loop (`spec/async.md §4.5, §10.4`)",
                                func.name, cap
                            ),
                        });
                    }
                    Some(peak) if peak > cap64 => {
                        return Err(AsyncDeploymentViolation {
                            function: fid,
                            code: "E-ASYNC-CAPACITY-EXCEEDED",
                            message: format!(
                                "infallible `go` in `{}` requires peak {} concurrent task slots, exceeding bounded default capacity {} (`spec/async.md §4.5, §12`)",
                                func.name, peak, cap
                            ),
                        });
                    }
                    Some(_) => {}
                }
            }
        }
    }

    // 6. Assemble report and enforce `--ram-budget` (`§10.4`).
    //    - Root entrypoints run on the C stack (`alloca %__zil_frame_<root>` + 40 B `%__zil_waker`
    //      inside `@__zil_async_block_on`).
    //    - Every spawned task allocates one contiguous 16-byte-aligned block matching
    //      `intrinsics_async.rs`: `align16(sizeof(%__zil_async_task)) + align16(env) + align16(res) + align16(frame)`
    //      where `sizeof(%__zil_async_task)` is 136 B (aligned 144 B) normally or 152 B (aligned 160 B)
    //      when bounded groups are used.
    //    - Whenever stackless async runtime defs are emitted, the three static BSS tables
    //      (`16 * 128` timer shards + `64 * 128` park buckets + `16 * 2176` worker queues = 45,056 B)
    //      plus misc globals (1,024 B) are explicitly accounted for in `static_runtime_tables_bytes`.
    //    - Under `--no-heap`, scopes (72 B + 8 B flags), groups (40 B + 4 B flags), uniform task
    //      slots (`max_task_block_bytes + 4 B`), and the static timer heap (`8,192 B`) live in BSS.
    //    - Under host mode (`--ram-budget` without `--no-heap`), live scopes (72 B), groups (40 B),
    //      and worst-case doubling bump slabs (`host_multi_scope_slabs_upper_bound`) plus distinct
    //      size-class recycle headroom are accounted for.
    let task_hdr_aligned = if uses_bounded_async {
        ASYNC_TASK_HEADER_BOUNDED_ALIGNED_BYTES
    } else {
        ASYNC_TASK_HEADER_NORMAL_ALIGNED_BYTES
    };

    let mut entries = Vec::new();
    let mut root_frames_sum = 0u64;
    let mut sync_stack_max = 0u64;
    let mut any_reachable_suspends = false;
    let root_set: HashSet<usize> = roots.iter().copied().collect();

    for (fi, func) in module.functions.iter().enumerate() {
        if !reachable[fi] {
            continue;
        }
        if suspends[fi] {
            any_reachable_suspends = true;
        } else {
            sync_stack_max = sync_stack_max.max(total_frame_bytes[fi]);
        }
        if root_set.contains(&fi) {
            let root_bytes = if suspends[fi] {
                total_frame_bytes[fi].checked_add(ASYNC_WAKER_BYTES).ok_or(
                    AsyncDeploymentViolation {
                        function: FnId::from_index(fi),
                        code: "E-ASYNC-RAM-BUDGET",
                        message: "root task frame sum overflow".into(),
                    },
                )?
            } else {
                total_frame_bytes[fi]
            };
            root_frames_sum =
                root_frames_sum
                    .checked_add(root_bytes)
                    .ok_or(AsyncDeploymentViolation {
                        function: FnId::from_index(fi),
                        code: "E-ASYNC-RAM-BUDGET",
                        message: "root task frame sum overflow".into(),
                    })?;
        }
        entries.push(AsyncEntryLayout {
            fn_index: fi as u32,
            name: func.name.clone(),
            suspends: suspends[fi],
            frame_bytes: total_frame_bytes[fi],
            frame_align: total_frame_align[fi],
            peak_concurrent_spawns: total_peaks[fi],
            bounded_group_capacity: policy.default_group_capacity,
        });
    }

    // Exact maximum contiguous task block size across all reachable spawn sites
    // (mirrors `intrinsics_async.rs` `GoSpawn` / `TaskReserveStart` byte-for-byte,
    // including runtime alignment slack for over-aligned closure envs, results, or inline frames).
    let mut max_task_block_bytes = 0u64;
    let mut distinct_block_sizes: HashSet<u64> = HashSet::new();
    let layout = module.target.target.layout();
    for &(cl_ty, res_ty, c_fn) in &spawn_sites {
        let mut seen = Vec::new();
        let (cl_sz, cl_align) =
            storage_size_align(&module.tys, layout, cl_ty, &mut seen).map_err(|msg| {
                AsyncDeploymentViolation {
                    function: c_fn,
                    code: "E-ASYNC-RAM-BUDGET",
                    message: format!("spawn closure env layout error: {msg}"),
                }
            })?;
        let (res_sz, res_align) = match module.tys.get(res_ty) {
            None | Some(TyKind::Unit | TyKind::Never) => (0u64, 1u64),
            _ => {
                seen.clear();
                storage_size_align(&module.tys, layout, res_ty, &mut seen).map_err(|msg| {
                    AsyncDeploymentViolation {
                        function: c_fn,
                        code: "E-ASYNC-RAM-BUDGET",
                        message: format!("spawn result layout error: {msg}"),
                    }
                })?
            }
        };
        let (frame_sz, frame_align) = if c_fn.index() < n && suspends[c_fn.index()] {
            (
                total_frame_bytes[c_fn.index()],
                total_frame_align[c_fn.index()],
            )
        } else {
            (0u64, 1u64)
        };
        let payload_align = 16u64.max(cl_align).max(res_align).max(frame_align);
        let payload_slack = payload_align.saturating_sub(16);
        let res_rel = align_up(cl_sz, res_align.max(16)).ok_or(AsyncDeploymentViolation {
            function: c_fn,
            code: "E-ASYNC-RAM-BUDGET",
            message: "spawn closure env size overflow".into(),
        })?;
        let frame_rel = res_rel
            .checked_add(res_sz)
            .and_then(|v| align_up(v, frame_align.max(16)))
            .ok_or(AsyncDeploymentViolation {
                function: c_fn,
                code: "E-ASYNC-RAM-BUDGET",
                message: "spawn result size overflow".into(),
            })?;
        let payload_sz = frame_rel
            .checked_add(frame_sz)
            .and_then(|v| align_up(v, 16))
            .ok_or(AsyncDeploymentViolation {
                function: c_fn,
                code: "E-ASYNC-RAM-BUDGET",
                message: "spawn frame size overflow".into(),
            })?;
        let block_sz = task_hdr_aligned
            .checked_add(payload_slack)
            .and_then(|v| v.checked_add(payload_sz))
            .and_then(|v| align_up(v, 16))
            .ok_or(AsyncDeploymentViolation {
                function: c_fn,
                code: "E-ASYNC-RAM-BUDGET",
                message: "contiguous task block size overflow".into(),
            })?;
        distinct_block_sizes.insert(block_sz);
        max_task_block_bytes = max_task_block_bytes.max(block_sz);
    }

    let default_slots = u64::from(policy.default_group_capacity.unwrap_or(0));
    let mut root_peak_spawns: Option<u64> = Some(0);
    let mut root_go_demand: Option<u64> = Some(0);
    for &r in &roots {
        root_peak_spawns = match (root_peak_spawns, total_peaks[r]) {
            (Some(acc), Some(p)) => acc.checked_add(u64::from(p)),
            _ => None,
        };
        root_go_demand = match (root_go_demand, go_demand[r]) {
            (Some(acc), Some(g)) => acc.checked_add(g),
            _ => None,
        };
    }
    let root_group_slots_sum: u64 = roots
        .iter()
        .map(|&r| tree_group_slots[r])
        .fold(0u64, u64::saturating_add);
    let max_spawned_group_slots = spawn_sites
        .iter()
        .filter_map(|&(_, _, c_fn)| tree_group_slots.get(c_fn.index()).copied())
        .max()
        .unwrap_or(0);

    let overflow_err = || AsyncDeploymentViolation {
        function: FnId::from_index(*roots.first().unwrap_or(&0)),
        code: "E-ASYNC-RAM-BUDGET",
        message: "total bounded group slots overflow".into(),
    };
    let effective_task_slots = if policy.no_heap {
        let base_noheap = default_slots
            .checked_add(root_group_slots_sum)
            .ok_or_else(overflow_err)?;
        let live_group_slots_bound = base_noheap
            .checked_mul(max_spawned_group_slots)
            .and_then(|m| root_group_slots_sum.checked_add(m))
            .ok_or_else(overflow_err)?
            .max(static_group_slots_total);
        let configured = default_slots
            .checked_add(live_group_slots_bound)
            .ok_or_else(overflow_err)?;
        if configured > 0 {
            configured
        } else if has_any_go_spawn {
            match root_go_demand.or(root_peak_spawns) {
                Some(p) => p.max(1),
                None => {
                    unverified_chains
                        .push("unbounded `go` spawns without bounded group capacity".to_string());
                    0
                }
            }
        } else {
            0
        }
    } else {
        // Host mode (`!policy.no_heap`): `default_group_capacity` does NOT cap `go` at runtime,
        // so infallible `go` spawns (including nested `go` inside `TaskGroup` parents) and
        // unbounded host `task.try_reserve` without a `TaskGroup` must each be proven bounded.
        if has_unbounded_host_try_reserve && policy.ram_budget_bytes.is_some() {
            unverified_chains.push("unbounded host task.try_reserve without TaskGroup".to_string());
        }
        let host_go_slots = if has_infallible_go_spawn {
            match root_go_demand {
                Some(g) => g.max(default_slots),
                None => {
                    unverified_chains.push("unbounded `go` spawns in host mode".to_string());
                    default_slots
                }
            }
        } else {
            0
        };
        let base_host = host_go_slots
            .checked_add(root_group_slots_sum)
            .ok_or_else(overflow_err)?;
        let live_group_slots_bound = base_host
            .checked_mul(max_spawned_group_slots)
            .and_then(|m| root_group_slots_sum.checked_add(m))
            .ok_or_else(overflow_err)?
            .max(static_group_slots_total);
        host_go_slots
            .checked_add(live_group_slots_bound)
            .ok_or_else(overflow_err)?
    };
    if effective_task_slots > 0 && max_task_block_bytes == 0 {
        max_task_block_bytes = task_hdr_aligned;
    }

    let max_spawned_scopes = spawn_sites
        .iter()
        .filter_map(|&(_, _, c_fn)| tree_scopes.get(c_fn.index()).copied())
        .max()
        .unwrap_or(0);
    let max_spawned_groups = spawn_sites
        .iter()
        .filter_map(|&(_, _, c_fn)| tree_groups.get(c_fn.index()).copied())
        .max()
        .unwrap_or(0);
    let root_scopes_sum: u64 = roots
        .iter()
        .map(|&r| tree_scopes[r])
        .fold(0u64, u64::saturating_add);
    let root_groups_sum: u64 = roots
        .iter()
        .map(|&r| tree_groups[r])
        .fold(0u64, u64::saturating_add);
    let live_scopes_bound =
        root_scopes_sum.saturating_add(effective_task_slots.saturating_mul(max_spawned_scopes));
    let live_groups_bound =
        root_groups_sum.saturating_add(effective_task_slots.saturating_mul(max_spawned_groups));

    let uses_stackless_async = any_reachable_suspends
        || has_any_go_spawn
        || uses_bounded_async
        || uses_timer
        || uses_async_io
        || uses_serial_exec
        || live_scopes_bound > 0;

    let static_runtime_tables_bytes = if uses_stackless_async {
        let base = ASYNC_RUNTIME_GLOBAL_TABLES_BYTES
            .checked_add(ASYNC_RUNTIME_MISC_GLOBALS_BYTES)
            .ok_or(AsyncDeploymentViolation {
                function: FnId::from_index(*roots.first().unwrap_or(&0)),
                code: "E-ASYNC-RAM-BUDGET",
                message: "static runtime table RAM overflow".into(),
            })?;
        if uses_async_io {
            base.checked_add(ASYNC_IO_REACTOR_TABLES_BYTES)
                .ok_or(AsyncDeploymentViolation {
                    function: FnId::from_index(*roots.first().unwrap_or(&0)),
                    code: "E-ASYNC-RAM-BUDGET",
                    message: "static I/O reactor table RAM overflow".into(),
                })?
        } else {
            base
        }
    } else {
        0
    };

    let (static_groups_bytes, no_heap_storage) =
        if policy.no_heap {
            if uses_stackless_async {
                let s_slots = live_scopes_bound.max(1);
                let t_slots = effective_task_slots.max(1);
                let d_slots = default_slots.min(t_slots);
                let t_bytes = max_task_block_bytes.max(160);
                let g_slots = if uses_bounded_async {
                    live_groups_bound.max(1)
                } else {
                    0
                };
                // Matches `task.rs` + `group.rs` + `timer.rs` BSS allocations verbatim:
                // scopes (`72 + 4 used + 4 busy`), tasks (`t_bytes + 4 used`),
                // groups (`40 + 4 used`), and intrusive timers (`0 B` extra).
                let scope_pool_bytes = s_slots.checked_mul(ASYNC_SCOPE_BYTES + 8);
                let task_pool_bytes = t_bytes
                    .checked_add(4)
                    .and_then(|per| t_slots.checked_mul(per));
                let group_pool_bytes = g_slots.checked_mul(ASYNC_GROUP_BYTES + 4);
                let total = scope_pool_bytes
                    .and_then(|v| v.checked_add(task_pool_bytes?))
                    .and_then(|v| v.checked_add(group_pool_bytes?))
                    .and_then(|v| v.checked_add(NO_HEAP_TIMER_POOL_BYTES))
                    .ok_or(AsyncDeploymentViolation {
                        function: FnId::from_index(*roots.first().unwrap_or(&0)),
                        code: "E-ASYNC-RAM-BUDGET",
                        message: "no-heap static async storage overflow".into(),
                    })?;
                (
                    total,
                    Some(NoHeapAsyncStoragePlan {
                        scope_slots: s_slots,
                        group_slots: g_slots,
                        default_task_slots: d_slots,
                        task_slots: t_slots,
                        task_slot_bytes: t_bytes,
                    }),
                )
            } else {
                (0, Some(NoHeapAsyncStoragePlan::default()))
            }
        } else {
            let scope_structs_bytes = live_scopes_bound.checked_mul(ASYNC_SCOPE_BYTES).ok_or(
                AsyncDeploymentViolation {
                    function: FnId::from_index(*roots.first().unwrap_or(&0)),
                    code: "E-ASYNC-RAM-BUDGET",
                    message: "async scope storage size overflow".into(),
                },
            )?;
            let group_structs_bytes = live_groups_bound.checked_mul(ASYNC_GROUP_BYTES).ok_or(
                AsyncDeploymentViolation {
                    function: FnId::from_index(*roots.first().unwrap_or(&0)),
                    code: "E-ASYNC-RAM-BUDGET",
                    message: "async group storage size overflow".into(),
                },
            )?;
            // Sound multi-size-class bound: with full detached-task sweep and full recycle-list
            // scan (including smallest-oversize fallback), a scope with peak `N` live tasks and
            // `K` distinct spawn block sizes allocates at most `N * K` fresh blocks across its
            // lifetime (`N` when homogeneous `K == 1`). When `K == 1`, `host_single_scope_slabs_bytes`
            // is exact; when `K > 1`, smaller initial allocations can shift the doubling progression
            // base (e.g. 3 x 8,192 B followed by 3 x 11,264 B), so we use the provably sound
            // `host_heterogeneous_scope_slabs_upper_bound(N * K, max_block_sz)`.
            let size_classes = (distinct_block_sizes.len() as u64).max(1);
            let host_alloc_slots =
                effective_task_slots
                    .checked_mul(size_classes)
                    .ok_or(AsyncDeploymentViolation {
                        function: FnId::from_index(*roots.first().unwrap_or(&0)),
                        code: "E-ASYNC-RAM-BUDGET",
                        message: "host task slot count overflow".into(),
                    })?;
            let slab_bytes = if has_any_go_spawn || host_alloc_slots > 0 {
                let active_scopes = live_scopes_bound.max(1);
                let block_sz = max_task_block_bytes.max(task_hdr_aligned);
                let per_scope = if distinct_block_sizes.len() <= 1 {
                    host_single_scope_slabs_bytes(host_alloc_slots.max(1), block_sz)
                } else {
                    host_heterogeneous_scope_slabs_upper_bound(host_alloc_slots.max(1), block_sz)
                };
                per_scope
                    .and_then(|per_scope| active_scopes.checked_mul(per_scope))
                    .ok_or(AsyncDeploymentViolation {
                        function: FnId::from_index(*roots.first().unwrap_or(&0)),
                        code: "E-ASYNC-RAM-BUDGET",
                        message: "host scope slab RAM overflow".into(),
                    })?
            } else {
                0
            };
            let total = slab_bytes
                .checked_add(scope_structs_bytes)
                .and_then(|v| v.checked_add(group_structs_bytes))
                .ok_or(AsyncDeploymentViolation {
                    function: FnId::from_index(*roots.first().unwrap_or(&0)),
                    code: "E-ASYNC-RAM-BUDGET",
                    message: "host async runtime RAM overflow".into(),
                })?;
            (total, None)
        };

    let sync_stack_reserve_bytes = BASE_SYNC_STACK_RESERVE_BYTES
        .checked_add(sync_stack_max)
        .ok_or(AsyncDeploymentViolation {
            function: FnId::from_index(*roots.first().unwrap_or(&0)),
            code: "E-ASYNC-RAM-BUDGET",
            message: "sync stack reserve overflow".into(),
        })?;
    let total_ram_upper_bound = root_frames_sum
        .checked_add(static_groups_bytes)
        .and_then(|v| v.checked_add(static_runtime_tables_bytes))
        .and_then(|v| v.checked_add(sync_stack_reserve_bytes))
        .ok_or(AsyncDeploymentViolation {
            function: FnId::from_index(*roots.first().unwrap_or(&0)),
            code: "E-ASYNC-RAM-BUDGET",
            message: "total RAM upper bound overflow".into(),
        })?;

    if let Some(budget) = policy.ram_budget_bytes {
        if !unverified_chains.is_empty() {
            return Err(AsyncDeploymentViolation {
                function: FnId::from_index(*roots.first().unwrap_or(&0)),
                code: "E-ASYNC-RAM-BUDGET",
                message: format!(
                    "cannot prove static RAM upper bound within {} bytes due to unverified call chain(s): {} (`spec/async.md §10.4`)",
                    budget,
                    unverified_chains.join("; ")
                ),
            });
        }
        if total_ram_upper_bound > budget {
            return Err(AsyncDeploymentViolation {
                function: FnId::from_index(*roots.first().unwrap_or(&0)),
                code: "E-ASYNC-RAM-BUDGET",
                message: format!(
                    "static RAM upper bound {} bytes exceeds configured budget {} bytes (`spec/async.md §10.4`)",
                    total_ram_upper_bound, budget
                ),
            });
        }
    }

    Ok(AsyncCapacityReport {
        entries,
        static_groups_bytes,
        static_runtime_tables_bytes,
        sync_stack_reserve_bytes,
        total_ram_upper_bound,
        ram_budget_bytes: policy.ram_budget_bytes,
        unverified_chains,
        no_heap_storage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zil_ir::body::{AdtDef, FieldDef, IntTy, VariantDef};

    #[test]
    fn ty_size_align_matches_llvm_layouts() {
        let mut tys = TyTable::new();
        let i64_ty = tys.intern(TyKind::Int(IntTy::I64));
        let vec_ty = tys.intern(TyKind::Opaque(OpaqueTy::Vec { element: i64_ty }));
        let iter_ty = tys.intern(TyKind::Opaque(OpaqueTy::VecIntoIter { element: i64_ty }));
        let arr_iter_ty = tys.intern(TyKind::Array {
            element: iter_ty,
            length: 128,
        });
        let arr_4096_ty = tys.intern(TyKind::Array {
            element: i64_ty,
            length: 512,
        });
        let arr4_ty = tys.intern(TyKind::Array {
            element: i64_ty,
            length: 4,
        });
        let cell_arr_ty = tys.intern(TyKind::Opaque(OpaqueTy::Cell { inner: arr4_ty }));
        let err_i64_ty = tys.intern(TyKind::ErrorUnion {
            ok: i64_ty,
            err: i64_ty,
        });
        let err_big_ty = tys.intern(TyKind::ErrorUnion {
            ok: arr_4096_ty,
            err: arr_4096_ty,
        });
        let enum_id = tys.add_adt(AdtDef {
            name: "E".into(),
            kind: AdtKind::Enum,
            variants: vec![
                VariantDef {
                    name: "Empty".into(),
                    fields: vec![],
                },
                VariantDef {
                    name: "One".into(),
                    fields: vec![FieldDef {
                        name: "x".into(),
                        ty: i64_ty,
                        self_pool_field: None,
                    }],
                },
                VariantDef {
                    name: "Four".into(),
                    fields: vec![FieldDef {
                        name: "a".into(),
                        ty: arr4_ty,
                        self_pool_field: None,
                    }],
                },
            ],
            type_params: 0,
            region_params: 0,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            user_drop: false,
            min_align: None,
        });
        let empty_args = tys.intern_args(zil_ir::body::GenericArgs {
            tys: Vec::new(),
            regions: Vec::new(),
        });
        let enum_ty = tys.intern(TyKind::Adt {
            adt: enum_id,
            args: empty_args,
        });

        let mut seen = Vec::new();
        assert_eq!(ty_size_align(&tys, vec_ty, &mut seen).unwrap(), (24, 8));
        assert_eq!(ty_size_align(&tys, iter_ty, &mut seen).unwrap(), (24, 8));
        assert_eq!(
            ty_size_align(&tys, arr_iter_ty, &mut seen).unwrap(),
            (3072, 8)
        );
        assert_eq!(
            ty_size_align(&tys, cell_arr_ty, &mut seen).unwrap(),
            (32, 8)
        );
        assert_eq!(ty_size_align(&tys, err_i64_ty, &mut seen).unwrap(), (24, 8));
        assert_eq!(
            ty_size_align(&tys, err_big_ty, &mut seen).unwrap(),
            (8200, 8)
        );
        // `{ i32 (0..4), i8 (4..5), pad(5..8), { i64 } (8..16), { [4 x i64] } (16..48) }` = (48, 8)
        assert_eq!(ty_size_align(&tys, enum_ty, &mut seen).unwrap(), (48, 8));
    }

    #[test]
    fn host_doubling_bump_slab_upper_bound_matches_measured_slabs() {
        assert_eq!(ASYNC_RUNTIME_GLOBAL_TABLES_BYTES, 45_056);
        assert_eq!(host_single_scope_slabs_bytes(0, 2048), Some(0));
        assert_eq!(host_single_scope_slabs_bytes(1, 2048), Some(4_096));
        // Exact match for host `calloc` sequence `[4096, 8192]` when 2 x 2048 B blocks are allocated.
        assert_eq!(host_single_scope_slabs_bytes(2, 2048), Some(12_288));
        assert_eq!(host_single_scope_slabs_bytes(4, 2048), Some(12_288));
        assert_eq!(host_single_scope_slabs_bytes(5, 2048), Some(28_672));
        // 8 retained + 1 looped = 9 x 2048 B blocks fit in [4096, 8192, 16384] = 28,672 B
        // (1 + 3 + 7 = 11 total 2048 B slots across the three slabs).
        assert_eq!(host_single_scope_slabs_bytes(9, 2048), Some(28_672));
        assert_eq!(host_single_scope_slabs_bytes(11, 2048), Some(28_672));
        assert_eq!(host_single_scope_slabs_bytes(12, 2048), Some(61_440));
        // Large count parity with naive step-by-step simulation:
        let naive = |count: u64, block: u64| -> u64 {
            let aligned = align_up(block, 16).unwrap().max(16);
            let need = aligned + HOST_SCOPE_SLAB_HEADER_BYTES;
            let mut next_slab = HOST_SCOPE_SLAB_MIN_BYTES;
            let mut rem = 0u64;
            let mut total = 0u64;
            for _ in 0..count {
                if rem >= aligned {
                    rem -= aligned;
                } else {
                    let slab_sz = need.max(next_slab);
                    total += slab_sz;
                    rem = slab_sz - HOST_SCOPE_SLAB_HEADER_BYTES - aligned;
                    next_slab = (slab_sz * 2).min(HOST_SCOPE_SLAB_MAX_BYTES);
                }
            }
            total
        };
        for &(cnt, blk) in &[(1, 256), (17, 2048), (128, 2048), (500, 384), (64, 70_000)] {
            assert_eq!(
                host_single_scope_slabs_bytes(cnt, blk),
                Some(naive(cnt, blk)),
                "O(1) mismatch for count={cnt}, block={blk}"
            );
        }
        // Worst-case split across 2 scopes: 2 in one scope = 12,288 > 2 * 4,096.
        assert_eq!(host_multi_scope_slabs_upper_bound(2, 2, 2048), Some(12_288));
        // 3 tasks across 2 scopes: (2 in A = 12,288) + (1 in B = 4,096) = 16,384.
        assert_eq!(host_multi_scope_slabs_upper_bound(2, 3, 2048), Some(16_384));

        // Heterogeneous bump-slab simulation helper mirroring host `@__zil_async_scope_alloc`.
        let sim_seq = |sizes: &[u64]| -> u64 {
            let mut next_slab = HOST_SCOPE_SLAB_MIN_BYTES;
            let mut rem = 0u64;
            let mut total = 0u64;
            for &raw in sizes {
                let aligned = align_up(raw, 16).unwrap().max(16);
                if rem >= aligned {
                    rem -= aligned;
                } else {
                    let need = aligned + HOST_SCOPE_SLAB_HEADER_BYTES;
                    let slab_sz = need.max(next_slab);
                    total += slab_sz;
                    rem = slab_sz - HOST_SCOPE_SLAB_HEADER_BYTES - aligned;
                    next_slab = (slab_sz * 2).min(HOST_SCOPE_SLAB_MAX_BYTES);
                }
            }
            total
        };
        // Exact counterexample: 3 x 8,192 B followed by 3 x 11,264 B allocates 122,992 B
        // (8,208 + 16,416 + 32,832 + 65,536), exceeding 6 x 11,264 B homogeneous = 78,960 B.
        let mix_3_3 = [8192, 8192, 8192, 11264, 11264, 11264];
        assert_eq!(sim_seq(&mix_3_3), 122_992);
        let het_bound = host_heterogeneous_scope_slabs_upper_bound(6, 11_264).unwrap();
        assert!(
            (122_992..6 * 65_536).contains(&het_bound),
            "heterogeneous bound ({het_bound}) must cover 122,992 B while staying tighter than trivial 6*64KiB"
        );
        // Verify soundness over adversarial mixed sequences across 4 KiB / 64 KiB / >64 KiB boundaries.
        let adversarial: &[(&[u64], u64)] = &[
            (&[11264, 11264, 11264, 8192, 8192, 8192], 11264),
            (&[2048, 4096, 8192, 16384, 32768, 32768], 32768),
            (&[4080, 8176, 16368, 32752, 32768, 32768], 32768),
            (&[256, 70_000, 256, 70_000], 70_000),
            (&[16, 16, 16, 2048, 2048, 2048, 2048, 2048], 2048),
            (&[5120, 5120, 5120, 5120, 12000, 12000, 12000, 12000], 12000),
        ];
        for &(seq, max_blk) in adversarial {
            let actual = sim_seq(seq);
            let bound = host_heterogeneous_scope_slabs_upper_bound(seq.len() as u64, max_blk)
                .expect("bound");
            assert!(
                bound >= actual,
                "heterogeneous bound ({bound}) underestimated actual ({actual}) for {seq:?}"
            );
            let single = host_single_scope_slabs_bytes(seq.len() as u64, max_blk).unwrap();
            assert!(
                bound >= single,
                "heterogeneous bound ({bound}) must dominate homogeneous ({single})"
            );
        }

        // Tightness checks eliminating the 17x small-task overestimation:
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(2, 256),
            Some(4_096)
        );
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(15, 256),
            Some(4_096)
        );
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(16, 256),
            Some(12_288)
        );
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(12, 2048),
            Some(61_440)
        );
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(6, 11_264),
            Some(188_416)
        );
        assert_eq!(
            host_heterogeneous_scope_slabs_upper_bound(1, 80_000),
            Some(80_016)
        );

        // Exhaustive deterministic PRNG property test across 3,000 mixed/adversarial sequences
        // spanning 16 B..80 KiB and lengths 1..=64 (ascending, descending, bimodal, random).
        let palette: &[u64] = &[
            16, 32, 64, 144, 160, 256, 384, 512, 1024, 1600, 2048, 4080, 4096, 5120, 8176, 8192,
            11264, 16368, 16384, 24576, 32752, 32768, 49152, 65520, 65536, 70000, 80000,
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_rand = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut seq = Vec::with_capacity(64);
        for case in 0..3000u32 {
            seq.clear();
            let len = ((next_rand() % 64) + 1) as usize;
            let max_idx = (next_rand() as usize) % palette.len();
            let max_blk = palette[max_idx];
            let mode = case % 4;
            match mode {
                0 => {
                    // Random mixed sizes <= max_blk
                    for _ in 0..len {
                        let pick = palette[(next_rand() as usize) % (max_idx + 1)];
                        seq.push(pick);
                    }
                }
                1 => {
                    // Small-first then large (triggers worst-case doubling-base shift)
                    let split = len / 2;
                    let small = palette[(next_rand() as usize) % (max_idx + 1)];
                    for i in 0..len {
                        seq.push(if i < split { small } else { max_blk });
                    }
                }
                2 => {
                    // Ascending ramp
                    for i in 0..len {
                        let idx = (i * (max_idx + 1)) / len;
                        seq.push(palette[idx.min(max_idx)]);
                    }
                }
                _ => {
                    // Descending ramp
                    for i in 0..len {
                        let idx = ((len - 1 - i) * (max_idx + 1)) / len;
                        seq.push(palette[idx.min(max_idx)]);
                    }
                }
            }
            let actual = sim_seq(&seq);
            let bound = host_heterogeneous_scope_slabs_upper_bound(seq.len() as u64, max_blk)
                .expect("bound");
            assert!(
                bound >= actual,
                "PRNG case {case} (mode={mode}, len={len}, max_blk={max_blk}): bound {bound} < actual {actual}, seq={seq:?}"
            );
        }
    }

    #[test]
    fn min_align_record_and_array_size_align() {
        let mut tys = TyTable::new();
        let u8_ty = tys.intern(TyKind::Int(IntTy::U8));
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let empty_args = tys.intern_args(zil_ir::body::GenericArgs {
            tys: Vec::new(),
            regions: Vec::new(),
        });

        let payload_adt = tys.add_adt(AdtDef {
            name: "Payload".into(),
            kind: AdtKind::Record,
            variants: vec![VariantDef {
                name: "Payload".into(),
                fields: vec![FieldDef {
                    name: "id".into(),
                    ty: i32_ty,
                    self_pool_field: None,
                }],
            }],
            type_params: 0,
            region_params: 0,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            user_drop: false,
            min_align: Some(64),
        });
        let payload_ty = tys.intern(TyKind::Adt {
            adt: payload_adt,
            args: empty_args,
        });
        let arr_1024_ty = tys.intern(TyKind::Array {
            element: payload_ty,
            length: 1024,
        });
        let arr_0_ty = tys.intern(TyKind::Array {
            element: payload_ty,
            length: 0,
        });
        let outer_adt = tys.add_adt(AdtDef {
            name: "Outer".into(),
            kind: AdtKind::Record,
            variants: vec![VariantDef {
                name: "Outer".into(),
                fields: vec![
                    FieldDef {
                        name: "lead".into(),
                        ty: u8_ty,
                        self_pool_field: None,
                    },
                    FieldDef {
                        name: "line".into(),
                        ty: payload_ty,
                        self_pool_field: None,
                    },
                    FieldDef {
                        name: "tail".into(),
                        ty: u8_ty,
                        self_pool_field: None,
                    },
                ],
            }],
            type_params: 0,
            region_params: 0,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            user_drop: false,
            min_align: None,
        });
        let outer_ty = tys.intern(TyKind::Adt {
            adt: outer_adt,
            args: empty_args,
        });
        let empty_wide_adt = tys.add_adt(AdtDef {
            name: "EmptyWide".into(),
            kind: AdtKind::Record,
            variants: vec![VariantDef {
                name: "EmptyWide".into(),
                fields: vec![],
            }],
            type_params: 0,
            region_params: 0,
            scope_addr: None,
            is_linear: false,
            not_send: false,
            not_share: false,
            user_drop: false,
            min_align: Some(128),
        });
        let empty_wide_ty = tys.intern(TyKind::Adt {
            adt: empty_wide_adt,
            args: empty_args,
        });

        let layout = zil_base::ResolvedTarget::LinuxX64.layout();
        let mut seen = Vec::new();
        assert_eq!(
            storage_size_align(&tys, layout, payload_ty, &mut seen),
            Ok((64, 64))
        );
        assert_eq!(
            storage_size_align(&tys, layout, arr_1024_ty, &mut seen),
            Ok((65_536, 64))
        );
        assert_eq!(
            storage_size_align(&tys, layout, arr_0_ty, &mut seen),
            Ok((0, 64))
        );
        assert_eq!(
            storage_size_align(&tys, layout, outer_ty, &mut seen),
            Ok((192, 64))
        );
        assert_eq!(
            storage_size_align(&tys, layout, empty_wide_ty, &mut seen),
            Ok((128, 128))
        );
    }
}
