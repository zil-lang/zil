# ZUI Virtual List + Async Search — 3-Way ZIL vs Rust Parity Benchmark

This directory contains a 3-way, apples-to-apples parity benchmark comparing three implementations of the [`examples/mainline/zui-vlist/`](../../../examples/mainline/zui-vlist/) specification alongside a reproducible Python 3 runner (`run_bench.py`) and saved raw benchmark output (`latest_results.json`):

1. **Legacy ZIL (`Chan + Atomic`)** — [`zil_zui_vlist_bench.zil`](zil_zui_vlist_bench.zil): standalone ZIL 0.10 driver using `task.Chan<SearchUpdate>`, `select`, `AtomicI64`/`AtomicI32`, and `Cell<i64>` (`zil build --opt O2`).
2. **Serial ZIL (`serial @w {}`)** — [`zil_zui_vlist_serial_bench.zil`](zil_zui_vlist_serial_bench.zil): standalone ZIL 0.10 driver mirroring [`examples/mainline/zui-vlist/`](../../../examples/mainline/zui-vlist/) with `serial @w {}` + `(dyn Fn^)@w` callbacks directly mutating `@w`/`@app` state (zero `Chan`, zero `select`, zero `Atomic*`/`atomic_*`, zero `Cell`, zero `SearchUpdate`, `zil build --opt O2`).
3. **Rust (`rustc -O`, pure `std`)** — [`rust_zui_vlist.rs`](rust_zui_vlist.rs): zero-external-dependency Rust counterpart using `std::thread::spawn`, `Arc`, `AtomicU64`/`AtomicI64`/`AtomicBool`, `std::sync::mpsc`, `Cell`, and `Vec<Box<dyn Widget>>`.

## Workload Specification

All three implementations execute the exact same data model, layout geometry, viewport virtualization algorithm, async chunked search protocol, and scripted verification scenario:

- **Dataset**: 10,000 deterministic `CatalogItem` entries (`item_0 [ui]`, `item_1 [net]`, `item_2 [io]`, `item_3 [sys]`, ...).
- **Layout**: Flex/track vertical & horizontal split (`search_bar`, `list_viewport`, `scrollbar_track`/`scrollbar_thumb`, `footer_bar`) with visible slice `[first_visible, last_visible)` computation and hit testing.
- **Virtualized Row Pool**: Generational slot pool holding only visible rows (~16–20 live `RowWidget`s out of 10,000), verifying in-place reuse on incremental scroll, generational invalidation on removal, and exact `Drop` accounting (`rows_created == rows_destroyed`).
- **Dynamic Chrome & Callbacks**:
  - Legacy ZIL & Serial ZIL: zero-heap scope-allocated `Vec<dyn Widget@w>` (`SearchBarWidget`, `StatusBarWidget`) and `(dyn Fn^)@w` callbacks.
  - Rust: `Vec<Box<dyn Widget>>` and `Box<dyn Fn(i64, i64) -> i64 + '_>`.
- **Async Chunked Search**: 500-item chunks, monotonic generation superseding, and cooperative cancellation:
  - Legacy ZIL: `go@scope`, `task.Chan<SearchUpdate>`, `select`, `AtomicI64`/`AtomicI32`, `is_cancelled()`.
  - Serial ZIL: `serial @w {}`, `go@scope`, direct `(dyn Fn^)@w` chunk & generation callbacks, `is_cancelled()`.
  - Rust: `std::thread::spawn`, `Arc<Vec<CatalogItem>>`, `Arc<AtomicU64>` active generation, `Arc<AtomicBool>` cancel/shutdown flags, `std::sync::mpsc::channel`, explicit `JoinHandle` teardown.
- **Event-dispatch to logical-render latency (P50 / P95)**: Every interactive event in Phase A (`20 * rounds` events: `ScrollBy`, `Resize`, `ClickAt` -> dispatch -> virtual row pool sync -> chrome & visible row logical render pass) is individually timed with a monotonic clock (`std.time.monotonic_ns()` in ZIL, `std::time::Instant::now()` in Rust), sorted after Phase A, and reported at exact nearest-rank P50 and P95 percentiles. This is a headless logical-render latency measurement; real OS window input-to-paint latency (including Win32 message dispatch and GDI/DWM presentation) is measured separately in the Win32 integration.

## Files

- `zil_zui_vlist_bench.zil`: Legacy ZIL (`Chan + Atomic + Cell`) standalone benchmark driver (`--smoke`, `--bench [N]`).
- `zil_zui_vlist_serial_bench.zil`: Serial ZIL (`serial @w {}`) standalone benchmark driver (`--smoke`, `--bench [N]`).
- `rust_zui_vlist.rs`: Zero-dependency pure-`std` Rust benchmark driver (`--smoke`, `--bench [N]`).
- `run_bench.py`: Reproducible 3-way benchmark runner with full per-sample cross-implementation validation (`validate_samples`, `validate_cross_parity`), `--self-test`, and `--json-out PATH`.
- `latest_results.json`: Raw saved output from the recorded run below, including environment metadata and all 5 individual samples for all 3 implementations.

## Running

```bash
export CARGO_TARGET_DIR=/home/antigravity/zil-lang/target-010-rust-bench
LLVM_PREFIX="$HOME/.cache/zil-llvm/23.1.4"
export ZIL_CLANG="$LLVM_PREFIX/bin/clang"
export ZIL_LLVM_LIB_DIR="$LLVM_PREFIX/lib"
export LD_LIBRARY_PATH="$LLVM_PREFIX/lib"
export PATH="$LLVM_PREFIX/bin:$PATH"
export CARGO_BUILD_JOBS=1

# Build release `zil` CLI for fair cold compile timing against `rustc`
cargo build --release --locked -p zil-cli --features llvm-api

# Run validation self-tests (poisoned checksum, leaked rows, bad ops, clean parity)
python3 benches/rust-parity/zui-vlist/run_bench.py --self-test

# Run full 3-way parity benchmark and save raw JSON
python3 benches/rust-parity/zui-vlist/run_bench.py \
  --zil-bin /home/antigravity/zil-lang/target-010-rust-bench/release/zil \
  --rounds 50 --runs 5 \
  --json-out benches/rust-parity/zui-vlist/latest_results.json
```

Pass `--json-only` for machine-readable JSON output on stdout.

## Measured Results

All numbers below are copied verbatim from [`latest_results.json`](latest_results.json), measured on `Linux-6.18.65-x86_64-with-glibc2.39` (`Intel(R) Xeon(R) CPU @ 2.30GHz`, `4` vCPUs, base commit `558071aba19c25fa8fbace31e00d34c1969738d4`) with `zil 0.10.0 (ZIL-0.10; Rust 2024; default backend: llvm-api)` (**`release`**-profile compiler binary building with `--opt O2`) and `rustc 1.100.0 (0ef1bc386 2026-11-09)` (`rustc -O`), `50` rounds (`1,000` interactive scroll/resize/hit-test operations + `50` full 10,000-item chunked async searches with `chunk_delay_ms = 0`), median over `5` runs:

### Runtime & Build Metrics

| Metric | Legacy ZIL (`Chan + Atomic`, `-O2`) | Serial ZIL (`serial @w {}`, `-O2`) | Rust (`rustc -O`, pure `std`) | Serial ZIL / Rust |
| --- | ---: | ---: | ---: | ---: |
| Smoke scenario (`--smoke`) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | 100% parity |
| Bench checksum (`--bench 50`, all 5/5 runs) | `293973952` | `293973952` | `293973952` | exact 3-way match |
| Bench row lifecycle (all 5/5 runs) | `6016/6016` | `6016/6016` | `6016/6016` | exact 3-way match |
| Cold compile time (`release` `zil` vs `rustc`) | 2,509.2 ms | 1,906.9 ms | 1,742.2 ms | 1.09x |
| Binary size (unstripped) | 144,888 B (141.5 KiB) | 107,464 B (104.9 KiB) | 4,697,448 B (4,587.4 KiB) | 0.02x |
| Binary size (stripped) | 136,376 B (133.2 KiB) | 98,632 B (96.3 KiB) | 492,000 B (480.5 KiB) | 0.20x |
| Bench total elapsed (internal) | 22,616 us (22.62 ms) | 20,767 us (20.77 ms) | 31,535 us (31.54 ms) | 0.66x |
| Bench wall-clock (process) | 26,407 us (26.41 ms) | 23,968 us (23.97 ms) | 35,041 us (35.04 ms) | 0.68x |
| Scroll / resize / hit-test sync (mean) | 1,286 ns/op | 1,114 ns/op | 1,216 ns/op | 0.92x |
| Event-dispatch to logical-render latency P50 | 1,115 ns (1.115 us) | 1,012 ns (1.012 us) | 1,097 ns (1.097 us) | 0.92x |
| Event-dispatch to logical-render latency P95 | 1,399 ns (1.399 us) | 1,211 ns (1.211 us) | 1,364 ns (1.364 us) | 0.89x |
| 10k chunked async search | 381 us/search | 351 us/search | 579 us/search | 0.61x |
| Peak RSS (`/proc/self/status` VmHWM) | 2,812 KiB | 2,548 KiB | 3,320 KiB | 0.77x |

### Source Code Complexity Metrics (NOT runtime overhead)

The metrics below measure static source-level surface area only and are **not** runtime overhead measurements:

| Static Metric | Legacy ZIL (`Chan + Atomic`) | Serial ZIL (`serial @w {}`) | Rust (pure `std`) | Serial ZIL / Rust |
| --- | ---: | ---: | ---: | ---: |
| Source LOC (code / total) | 1,799 / 2,007 | 1,766 / 1,968 | 1,838 / 2,043 | 0.96x |
| Concurrency/sync primitive mentions | 29 (`go@`=3, `Chan`=6, `select`=1, `Atomic`=19) | 8 (`serial @w`=2, `go@`=6, `Chan`=0, `select`=0, `Atomic`=0) | 66 (`Arc`=29, `mpsc`=3, `Atomic`=29, `spawn`=3, `JoinHandle`=2) | 0.12x |
| Interior mutability (`Cell`) mentions | 8 | 0 | 9 | 0.00x |

## Profiling Breakdown & BEFORE vs AFTER Optimizations

Micro-profiling the `558071a` baseline (`43.58 ms` Serial ZIL vs `30.99 ms` Rust) decomposed the gap into four measured buckets:

1. **Task scheduling & `serial @w {}` (`26,016 us`, 59.7% of total ZIL time)**: `yield_now()` inside a worker thread called `@__zil_ws_push_local`, which unconditionally woke a sleeping worker via `pthread_cond_signal` even when this worker had no other local work and was immediately looping back to `next_work` to pop the same task (`22,903 us` across 950 yields = `24.1 us/yield` vs Rust's `1.84 us/yield`). Adding `@__zil_ws_push_local_requeue` (only waking sleepers when `>= 2` local items exist, while preserving `periodic_inj` wakeup safety) plus an uncontended fast path in `@__zil_serial_exec_yield` eliminated the spurious futex wakeups for both Serial ZIL and Legacy ZIL.
2. **Bounds checking & LLVM IR metadata (`9,051 us` scan + Phase A)**: `Vec.len()`, `Vec.capacity()`, and `[T].len()` loads lacked non-negative `!range` metadata, preventing LLVM `-O2` from proving `len >= 0` and leaving redundant `abort()` bounds checks in `has_item_prefix_digits` (5 checks eliminated), `is_all_ascii_digits`, and slice/Vec loops. Emitting `!range !{i64 0, i64 4611686018427387904}` on Vec/slice length & capacity loads, annotating `@calloc`/`@realloc`/`@free`/`@abort`/`@__zil_vec_*` with `noalias`/`cold`/`nounwind`/`willreturn`, and simplifying `VecBorrow` to a single `icmp ult` cut O2 IR size, stripped binary size (`102.5 KiB` -> `96.3 KiB`), and cold compile time (`2,556.6 ms` -> `1,906.9 ms`).
3. **Stdlib fast paths (`lib/std/ui_layout.zil`, `lib/std/string.zil`)**: Added an O(1) fast path for 0/1 flex tracks in `std.ui_layout.arrange` (cutting Phase A layout time from `247 us` to `151 us`) and replaced per-byte `try_push` + `Result` matching after successful `reserve` in `std.string` with `push`.
4. **Memory allocation parity (`Viewport.sync`)**: `rust_zui_vlist.rs` pre-allocated `kept` (`Vec::with_capacity(old_visible.len())`) and `rest` (`Vec::with_capacity(kept.len())`), whereas `examples/mainline/zui-vlist/model.zil` and both ZIL benchmarks created them with `Vec.new()`, triggering 2–3 `realloc` calls per visible row. Adding the matching `reserve` calls restored 1:1 allocation parity.

| Serial ZIL (`-O2`) Metric | BEFORE (`558071a`) | AFTER (compiler + runtime + stdlib only) | AFTER (+ `Viewport.sync` `reserve` parity) | Rust (`rustc -O`, pure `std`) |
| --- | ---: | ---: | ---: | ---: |
| Bench total elapsed | 43.58 ms | 22.61 ms | 20.77 ms | 31.54 ms |
| 10k chunked async search | 800 us/search | 377 us/search | 351 us/search | 579 us/search |
| Scroll / resize / hit-test sync | 1,484 ns/op | 1,421 ns/op | 1,114 ns/op | 1,216 ns/op |
| Event-dispatch to logical-render P50 / P95 | 1,455 / 1,807 ns | 1,469 / 1,725 ns | 1,012 / 1,211 ns | 1,097 / 1,364 ns |
| Stripped binary size | 102.5 KiB | 96.3 KiB | 96.3 KiB | 480.5 KiB |

## Methodology & Honesty Notes

- **Pure-`std` Rust baseline (not pooled Tokio/rayon)**: The Rust counterpart deliberately uses zero external crates (`std::thread::spawn` + `std::sync::mpsc` + `Arc`), which pays OS thread creation/teardown cost on every search task. A pooled Rust implementation (e.g., `rayon`, `tokio`, or a persistent worker thread pool) would avoid per-search OS thread spawn overhead and be significantly faster on Phase B. This benchmark measures zero-dependency pure-`std` Rust rather than best-case pooled Rust.
- **Headless logical-render vs OS window paint latency**: Phase A measures headless `Event-dispatch to logical-render latency` (dispatch -> virtual row pool sync -> chrome and visible row logical render pass). Real OS window input-to-paint latency (including Win32 message pump and GDI/DWM presentation) is measured separately in the Win32 integration.
- **Full per-sample validation**: `run_bench.py` validates **every individual sample** (`0..runs-1`) across all 3 implementations (`validate_samples` and `validate_cross_parity`): exact checksum (`293973952`), exact row lifecycle (`6016/6016`), exact task lifecycle (`50/50`), exact interactive op count (`1000`), and valid latency percentiles (`0 <= p50 <= p95`). Run `python3 benches/rust-parity/zui-vlist/run_bench.py --self-test` to verify rejection of poisoned checksums, leaked rows, bad op counts, and inverted percentiles.
- **Fair release compiler timing**: Cold compile times compare a **`release`**-profile `zil` CLI executable (`cargo build --release --locked -p zil-cli --features llvm-api`) against release `rustc`.
- **Peak RSS measurement**: All three binaries read Linux `/proc/self/status` `VmHWM` directly at exit rather than relying on parent `wait4`/`getrusage(RUSAGE_CHILDREN)`, because Linux initializes a `fork()`ed child's `ru_maxrss` from the Python runner's RSS (~16.5 MiB) prior to `execve`. `VmHWM` resets on `execve` and reflects each binary's true peak resident set.
