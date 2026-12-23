# ZUI Virtual List + Async Search — 4-Way ZIL vs Rust Parity Benchmark

This directory contains a 4-way, apples-to-apples parity benchmark comparing four implementations of the [`examples/mainline/zui-vlist/`](../../../examples/mainline/zui-vlist/) specification alongside a reproducible Python 3 runner (`run_bench.py`) and saved raw benchmark output (`latest_results.json`):

1. **Legacy ZIL (`Chan + Atomic`)** — [`zil_zui_vlist_bench.zil`](zil_zui_vlist_bench.zil): standalone ZIL 0.10 driver using `task.Chan<SearchUpdate>`, `select`, `AtomicI64`/`AtomicI32`, and `Cell<i64>` (`zil build --opt O2`).
2. **Serial ZIL (`serial @w {}`)** — [`zil_zui_vlist_serial_bench.zil`](zil_zui_vlist_serial_bench.zil): standalone ZIL 0.10 driver mirroring [`examples/mainline/zui-vlist/`](../../../examples/mainline/zui-vlist/) with `serial @w {}` + `(dyn Fn^)@w` callbacks directly mutating `@w`/`@app` state (zero `Chan`, zero `select`, zero `Atomic*`/`atomic_*`, zero `Cell`, zero `SearchUpdate`, `zil build --opt O2`).
3. **Rust (`spawn`, `rustc -O`, pure `std`)** — [`rust_zui_vlist.rs`](rust_zui_vlist.rs) (`--worker-mode spawn`): zero-external-dependency Rust counterpart spawning a fresh OS thread per search (`std::thread::spawn`, `Arc`, `AtomicU64`/`AtomicI64`/`AtomicBool`, `std::sync::mpsc`, `Cell`, `Vec<Box<dyn Widget>>`).
4. **Rust (`persistent`, `rustc -O`, pure `std`)** — [`rust_zui_vlist.rs`](rust_zui_vlist.rs) (`--worker-mode persistent`): zero-external-dependency Rust best-practice baseline reusing a single persistent background worker thread + `mpsc::channel` request/reply queues + atomic generation cancellation (zero per-search `thread::spawn`, same workload and exact checksum).

## Workload Specification

All four implementations execute the exact same data model, layout geometry, viewport virtualization algorithm, async chunked search protocol, and scripted verification scenario:

- **Dataset**: 10,000 deterministic `CatalogItem` entries (`item_0 [ui]`, `item_1 [net]`, `item_2 [io]`, `item_3 [sys]`, ...).
- **Layout**: Flex/track vertical & horizontal split (`search_bar`, `list_viewport`, `scrollbar_track`/`scrollbar_thumb`, `footer_bar`) with visible slice `[first_visible, last_visible)` computation and hit testing.
- **Virtualized Row Pool**: Generational slot pool holding only visible rows (~16–20 live `RowWidget`s out of 10,000), verifying in-place reuse on incremental scroll, generational invalidation on removal, and exact `Drop` accounting (`rows_created == rows_destroyed`).
- **Dynamic Chrome & Callbacks**:
  - Legacy ZIL & Serial ZIL: zero-heap scope-allocated `Vec<dyn Widget@w>` (`SearchBarWidget`, `StatusBarWidget`) and `(dyn Fn^)@w` callbacks.
  - Rust (`spawn` & `persistent`): `Vec<Box<dyn Widget>>` and `Box<dyn Fn(i64, i64) -> i64 + '_>`.
- **Async Chunked Search**: 500-item chunks, monotonic generation superseding, and cooperative cancellation:
  - Legacy ZIL: `go@scope`, `task.Chan<SearchUpdate>`, `select`, `AtomicI64`/`AtomicI32`, `is_cancelled()`.
  - Serial ZIL: `serial @w {}`, `go@scope`, direct `(dyn Fn^)@w` chunk & generation callbacks, `is_cancelled()`.
  - Rust (`spawn`): `std::thread::spawn` per search, `Arc<Vec<CatalogItem>>`, `Arc<AtomicU64>` active generation, `Arc<AtomicBool>` cancel/shutdown flags, per-search `mpsc::channel`, explicit `JoinHandle` teardown.
  - Rust (`persistent`): one persistent background OS worker thread receiving `PersistentSearchReq` over a reused `mpsc::channel`, sending chunks over a reused `mpsc::channel`, with the same `Arc<AtomicU64>` generation / `Arc<AtomicBool>` cancellation protocol and zero per-search `thread::spawn`.
- **Event-dispatch to logical-render latency (P50 / P95)**: Every interactive event in Phase A (`20 * rounds` events: `ScrollBy`, `Resize`, `ClickAt` -> dispatch -> virtual row pool sync -> chrome & visible row logical render pass) is individually timed with a monotonic clock (`std.time.monotonic_ns()` in ZIL, `std::time::Instant::now()` in Rust), sorted after Phase A, and reported at exact nearest-rank P50 and P95 percentiles. This is a headless logical-render latency measurement; real OS window input-to-paint latency (including Win32 message dispatch and GDI/DWM presentation) is measured separately in the Win32 integration.

## Files

- `zil_zui_vlist_bench.zil`: Legacy ZIL (`Chan + Atomic + Cell`) standalone benchmark driver (`--smoke`, `--bench [N]`).
- `zil_zui_vlist_serial_bench.zil`: Serial ZIL (`serial @w {}`) standalone benchmark driver (`--smoke`, `--bench [N]`).
- `rust_zui_vlist.rs`: Zero-dependency pure-`std` Rust benchmark driver (`--smoke`, `--bench [N]`, `--worker-mode spawn|persistent`).
- `run_bench.py`: Reproducible 4-way benchmark runner with full per-sample cross-implementation validation (`validate_samples`, `validate_cross_parity`), `--self-test`, and `--json-out PATH`.
- `latest_results.json`: Raw saved output from the recorded run below, including environment metadata and all 5 individual samples for all 4 implementations.

## Running

```bash
LLVM_PREFIX="$HOME/.cache/zil-llvm/23.1.4"
export ZIL_CLANG="$LLVM_PREFIX/bin/clang"
export ZIL_LLVM_LIB_DIR="$LLVM_PREFIX/lib"
export LD_LIBRARY_PATH="$LLVM_PREFIX/lib"
export PATH="$LLVM_PREFIX/bin:$PATH"
export CARGO_BUILD_JOBS=1

# Build release `zil` CLI for fair cold compile timing against `rustc`
cargo build --release --locked -p zil-cli --features llvm-api

# Run validation self-tests (poisoned checksum, leaked rows, bad ops, clean 4-way parity)
python3 benches/rust-parity/zui-vlist/run_bench.py --self-test

# Run full 4-way parity benchmark and save raw JSON
python3 benches/rust-parity/zui-vlist/run_bench.py \
  --zil-bin target/release/zil \
  --rounds 50 --runs 5 \
  --json-out benches/rust-parity/zui-vlist/latest_results.json
```

Pass `--json-only` for machine-readable JSON output on stdout.

## Measured Results

All numbers below are copied verbatim from [`latest_results.json`](latest_results.json), measured on `Linux-6.18.65-x86_64-with-glibc2.39` (`Intel(R) Xeon(R) CPU @ 2.30GHz`, `4` vCPUs, commit `40df60fbf10c51132dd7feee2fdb8771758d71b7` + P1/persistent-worker patch) with `zil 0.10.0 (ZIL-0.10; Rust 2024; default backend: llvm-api)` (**`release`**-profile compiler binary building with `--opt O2`) and `rustc 1.100.0 (0ef1bc386 2026-11-09)` (`rustc -O`), `50` rounds (`1,000` interactive scroll/resize/hit-test operations + `50` full 10,000-item chunked async searches with `chunk_delay_ms = 0`), median over `5` runs:

### Runtime & Build Metrics

| Metric | Legacy ZIL (`Chan + Atomic`, `-O2`) | Serial ZIL (`serial @w {}`, `-O2`) | Rust (`spawn`, `rustc -O`) | Rust (`persistent`, `rustc -O`) | Serial ZIL / Rust-persistent |
| --- | ---: | ---: | ---: | ---: | ---: |
| Smoke scenario (`--smoke`) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | 100% parity |
| Bench checksum (`--bench 50`, all 5/5 runs) | `293973952` | `293973952` | `293973952` | `293973952` | exact 4-way match |
| Bench row lifecycle (all 5/5 runs) | `6016/6016` | `6016/6016` | `6016/6016` | `6016/6016` | exact 4-way match |
| Cold compile time (`release` `zil` vs `rustc`) | 2,366.6 ms | 1,846.6 ms | 1,972.5 ms | 1,972.5 ms (same bin) | 0.94x |
| Binary size (unstripped) | 140,760 B (137.5 KiB) | 103,064 B (100.6 KiB) | 4,753,392 B (4,642.0 KiB) | 4,753,392 B (4,642.0 KiB) | 0.02x |
| Binary size (stripped) | 132,280 B (129.2 KiB) | 94,152 B (91.9 KiB) | 535,800 B (523.2 KiB) | 535,800 B (523.2 KiB) | 0.18x |
| Bench total elapsed (internal) | 29,457 us (29.46 ms) | 24,029 us (24.03 ms) | 36,033 us (36.03 ms) | 28,551 us (28.55 ms) | 0.84x |
| Bench wall-clock (process) | 33,295 us (33.30 ms) | 27,517 us (27.52 ms) | 39,944 us (39.94 ms) | 32,429 us (32.43 ms) | 0.85x |
| Scroll / resize / hit-test sync (mean) | 1,289 ns/op | 1,137 ns/op | 1,231 ns/op | 1,218 ns/op | 0.93x |
| Event-dispatch to logical-render latency P50 | 1,112 ns (1.112 us) | 1,076 ns (1.076 us) | 1,098 ns (1.098 us) | 1,099 ns (1.099 us) | 0.98x |
| Event-dispatch to logical-render latency P95 | 1,362 ns (1.362 us) | 1,248 ns (1.248 us) | 1,368 ns (1.368 us) | 1,369 ns (1.369 us) | 0.91x |
| 10k chunked async search | 521 us/search | 409 us/search | 670 us/search | 514 us/search | 0.80x |
| Peak RSS (`/proc/self/status` VmHWM) | 2,876 KiB | 2,488 KiB | 3,324 KiB | 3,372 KiB | 0.74x |

### Source Code Complexity Metrics (NOT runtime overhead)

The metrics below measure static source-level surface area only and are **not** runtime overhead measurements:

| Static Metric | Legacy ZIL (`Chan + Atomic`) | Serial ZIL (`serial @w {}`) | Rust (pure `std`, both modes) | Serial ZIL / Rust |
| --- | ---: | ---: | ---: | ---: |
| Source LOC (code / total) | 1,799 / 2,007 | 1,766 / 1,968 | 2,007 / 2,226 | 0.88x |
| Concurrency/sync primitive mentions | 29 (`go@`=3, `Chan`=6, `select`=1, `Atomic`=19) | 8 (`serial @w`=2, `go@`=6, `Chan`=0, `select`=0, `Atomic`=0) | 94 (`Arc`=49, `mpsc`=6, `Atomic`=32, `spawn`=5, `JoinHandle`=2) | 0.09x |
| Interior mutability (`Cell`) mentions | 8 | 0 | 9 | 0.00x |

## Profiling Breakdown & BEFORE vs AFTER Optimizations

Micro-profiling the `558071a` baseline (`43.58 ms` Serial ZIL vs `30.99 ms` Rust `spawn`) decomposed the gap into four measured buckets:

1. **Task scheduling & `serial @w {}` (`26,016 us`, 59.7% of total ZIL time)**: `yield_now()` inside a worker thread called `@__zil_ws_push_local`, which checked `sleeping > 0 && searching == 0` and woke a sleeping worker via `pthread_cond_signal` even when this worker had only the single self-requeued task locally and was immediately looping back to `next_work` to pop it (`22,903 us` across 950 yields = `24.1 us/yield` vs Rust's `1.84 us/yield`). Adding `@__zil_ws_push_local_requeue`—which adds a local runnable-work check (`>= 2` local items) on top of the existing sleeper/searching check while preserving `periodic_inj` wakeup safety—plus an uncontended fast path in `@__zil_serial_exec_yield` eliminated those spurious futex wakeups for both Serial ZIL and Legacy ZIL.
2. **Bounds checking, exact `!range` metadata, and checked `Vec` allocation arithmetic (`9,051 us` scan + Phase A)**: `Vec.len()`, `Vec.capacity()`, and `[T].len()` loads lacked non-negative `!range` metadata, preventing LLVM `-O2` from proving `len >= 0` and leaving redundant `abort()` bounds checks in `has_item_prefix_digits`, `is_all_ascii_digits`, and slice/Vec loops. Emitting the exact proven non-negative invariant `!range !{i64 0, i64 -9223372036854775808}` (`[0, i64::MIN)` mod $2^{64}$ = `[0, i64::MAX]`, matching `_zil_design.md §4.4`), enforcing unified checked `Vec` growth and byte-size arithmetic (`llvm.sadd.with.overflow.i64` / `llvm.smul.with.overflow.i64`, negative-capacity rejection in `Vec.reserve`, safe `elem_sz == 0` handling), annotating `@calloc`/`@realloc`/`@free`/`@abort`/`@__zil_vec_*` with `noalias`/`cold`/`nounwind`/`willreturn`, and simplifying `VecBorrow` to a single `icmp ult` cut O2 IR size, stripped binary size (`102.5 KiB` -> `91.9 KiB`), and cold compile time (`2,556.6 ms` -> `1,846.6 ms`).
3. **Stdlib fast paths (`lib/std/ui_layout.zil`, `lib/std/string.zil`)**: Added an O(1) fast path for 0/1 flex tracks in `std.ui_layout.arrange` (cutting Phase A layout time from `247 us` to `151 us`) and replaced per-byte `try_push` + `Result` matching after successful `reserve` in `std.string` with `push`.
4. **Memory allocation parity (`Viewport.sync`)**: `rust_zui_vlist.rs` pre-allocated `kept` (`Vec::with_capacity(old_visible.len())`) and `rest` (`Vec::with_capacity(kept.len())`), whereas `examples/mainline/zui-vlist/model.zil` and both ZIL benchmarks created them with `Vec.new()`, triggering 2–3 `realloc` calls per visible row. Adding the matching `reserve` calls restored 1:1 allocation parity.

| Serial ZIL (`-O2`) Metric | BEFORE (`558071a`) | AFTER (this branch) | Rust (`spawn`, `-O`) | Rust (`persistent`, `-O`) |
| --- | ---: | ---: | ---: | ---: |
| Bench total elapsed | 43.58 ms | **24.03 ms** | 36.03 ms | 28.55 ms |
| 10k chunked async search | 800 us/search | **409 us/search** | 670 us/search | 514 us/search |
| Scroll / resize / hit-test sync | 1,484 ns/op | **1,137 ns/op** | 1,231 ns/op | 1,218 ns/op |
| Event-dispatch to logical-render P50 / P95 | 1,455 / 1,807 ns | **1,076 / 1,248 ns** | 1,098 / 1,368 ns | 1,099 / 1,369 ns |
| Stripped binary size | 102.5 KiB | **91.9 KiB** | 523.2 KiB | 523.2 KiB |

## Methodology & Honesty Notes

- **Two pure-`std` Rust baselines (`spawn` and `persistent`)**: `rust_zui_vlist.rs` uses zero external crates and runs in two modes: `--worker-mode spawn` (spawning an OS thread per search) and `--worker-mode persistent` (reusing a single persistent background worker thread + `mpsc::channel` request/reply queues with zero per-search `thread::spawn`, matching idiomatic persistent-worker Rust without external dependencies). Comparing Serial ZIL against `rust-persistent` removes per-search OS thread spawn overhead from the Rust side for an apples-to-apples steady-state comparison against ZIL's persistent M:N runtime pool.
- **Headless logical-render vs OS window paint latency**: Phase A measures headless `Event-dispatch to logical-render latency` (dispatch -> virtual row pool sync -> chrome and visible row logical render pass). Real OS window input-to-paint latency (including Win32 message pump and GDI/DWM presentation) is measured separately in the Win32 integration.
- **Full per-sample validation**: `run_bench.py` validates **every individual sample** (`0..runs-1`) across all 4 implementations (`validate_samples` and `validate_cross_parity`): exact checksum (`293973952`), exact row lifecycle (`6016/6016`), exact task lifecycle (`50/50`), exact interactive op count (`1000`), and valid latency percentiles (`0 <= p50 <= p95`). Run `python3 benches/rust-parity/zui-vlist/run_bench.py --self-test` to verify rejection of poisoned checksums, leaked rows, bad op counts, and inverted percentiles across all 4 variants.
- **Fair release compiler timing**: Cold compile times compare a **`release`**-profile `zil` CLI executable (`cargo build --release --locked -p zil-cli --features llvm-api`) against release `rustc`.
- **Peak RSS measurement**: All binaries read Linux `/proc/self/status` `VmHWM` directly at exit rather than relying on parent `wait4`/`getrusage(RUSAGE_CHILDREN)`, because Linux initializes a `fork()`ed child's `ru_maxrss` from the Python runner's RSS (~16.5 MiB) prior to `execve`. `VmHWM` resets on `execve` and reflects each binary's true peak resident set.
