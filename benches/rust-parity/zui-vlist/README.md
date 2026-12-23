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
- **Input-to-Paint Latency (P50 / P95)**: Every interactive event in Phase A (`20 * rounds` events: `ScrollBy`, `Resize`, `ClickAt` -> dispatch -> virtual row pool sync -> chrome & visible row render pass) is individually timed with a monotonic clock (`std.time.monotonic_ns()` in ZIL, `std::time::Instant::now()` in Rust), sorted after Phase A, and reported at exact nearest-rank P50 and P95 percentiles.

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

All numbers below are copied verbatim from [`latest_results.json`](latest_results.json), measured on `Linux-6.18.65-x86_64-with-glibc2.39` (`Intel(R) Xeon(R) CPU @ 2.30GHz`, `4` vCPUs, base commit `4ae65ec79361062155faf237dab26e73daa1997f`) with `zil 0.10.0 (ZIL-0.10; Rust 2024; default backend: llvm-api)` (**`release`**-profile compiler binary building with `--opt O2`) and `rustc 1.100.0 (0ef1bc386 2026-11-09)` (`rustc -O`), `50` rounds (`1,000` interactive scroll/resize/hit-test operations + `50` full 10,000-item chunked async searches with `chunk_delay_ms = 0`), median over `5` runs:

### Runtime & Build Metrics

| Metric | Legacy ZIL (`Chan + Atomic`, `-O2`) | Serial ZIL (`serial @w {}`, `-O2`) | Rust (`rustc -O`, pure `std`) | Serial ZIL / Rust |
| --- | ---: | ---: | ---: | ---: |
| Smoke scenario (`--smoke`) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | 100% parity |
| Bench checksum (`--bench 50`, all 5/5 runs) | `293973952` | `293973952` | `293973952` | exact 3-way match |
| Bench row lifecycle (all 5/5 runs) | `6016/6016` | `6016/6016` | `6016/6016` | exact 3-way match |
| Cold compile time (`release` `zil` vs `rustc`) | 4,024.0 ms | 2,556.6 ms | 1,852.6 ms | 1.38x |
| Binary size (unstripped) | 150,344 B (146.8 KiB) | 113,728 B (111.1 KiB) | 4,697,448 B (4,587.4 KiB) | 0.02x |
| Binary size (stripped) | 142,040 B (138.7 KiB) | 105,000 B (102.5 KiB) | 492,000 B (480.5 KiB) | 0.21x |
| Bench total elapsed (internal) | 47,611 us (47.61 ms) | 43,577 us (43.58 ms) | 30,991 us (30.99 ms) | 1.41x |
| Bench wall-clock (process) | 50,933 us (50.93 ms) | 46,372 us (46.37 ms) | 34,541 us (34.54 ms) | 1.34x |
| Scroll / resize / hit-test sync (mean) | 1,632 ns/op | 1,484 ns/op | 1,190 ns/op | 1.25x |
| Input-to-paint latency P50 | 1,544 ns (1.544 us) | 1,455 ns (1.455 us) | 1,098 ns (1.098 us) | 1.33x |
| Input-to-paint latency P95 | 1,947 ns (1.947 us) | 1,807 ns (1.807 us) | 1,362 ns (1.362 us) | 1.33x |
| 10k chunked async search | 881 us/search | 800 us/search | 571 us/search | 1.40x |
| Peak RSS (`/proc/self/status` VmHWM) | 2,848 KiB | 2,572 KiB | 3,292 KiB | 0.78x |

### Source Code Complexity Metrics (NOT runtime overhead)

The metrics below measure static source-level surface area only and are **not** runtime overhead measurements:

| Static Metric | Legacy ZIL (`Chan + Atomic`) | Serial ZIL (`serial @w {}`) | Rust (pure `std`) | Serial ZIL / Rust |
| --- | ---: | ---: | ---: | ---: |
| Source LOC (code / total) | 1,797 / 2,005 | 1,764 / 1,966 | 1,838 / 2,043 | 0.96x |
| Concurrency/sync primitive mentions | 29 (`go@`=3, `Chan`=6, `select`=1, `Atomic`=19) | 8 (`serial @w`=2, `go@`=6, `Chan`=0, `select`=0, `Atomic`=0) | 66 (`Arc`=29, `mpsc`=3, `Atomic`=29, `spawn`=3, `JoinHandle`=2) | 0.12x |
| Interior mutability (`Cell`) mentions | 8 | 0 | 9 | 0.00x |

## Methodology & Honesty Notes

- **Pure-`std` Rust baseline (not pooled Tokio/rayon)**: The Rust counterpart deliberately uses zero external crates (`std::thread::spawn` + `std::sync::mpsc` + `Arc`), which pays OS thread creation/teardown cost on every search task. A pooled Rust implementation (e.g., `rayon`, `tokio`, or a persistent worker thread pool) would avoid per-search OS thread spawn overhead and be faster still on Phase B. This benchmark measures zero-dependency pure-`std` Rust rather than best-case pooled Rust.
- **Where ZIL still trails Rust**: Rust remains faster in raw compute throughput across every runtime metric in this benchmark. Serial ZIL (`serial @w {}`) improves on Legacy ZIL (`Chan + Atomic`) across the board (cutting total elapsed from 47.61 ms to 43.58 ms, 10k search from 881 us to 800 us, input-to-paint P50/P95 from 1.544/1.947 us to 1.455/1.807 us, stripped binary size from 138.7 KiB to 102.5 KiB, and cold compile time from 4,024.0 ms to 2,556.6 ms), yet still achieves **~71.1%** of pure-`std` Rust total throughput (`43.58 ms` vs `30.99 ms`), **~71.4%** of Rust 10k async search throughput (`800 us` vs `571 us`; Legacy ZIL is **~64.8%**), and **~80.2%** of Rust scroll/resize/hit-test sync throughput (`1,484 ns/op` vs `1,190 ns/op`). Where Serial ZIL leads is binary size (`0.21x` stripped, `0.02x` unstripped), peak RSS (`0.78x`, 2,572 KiB vs 3,292 KiB), and eliminating `Arc`/`Atomic`/`Chan`/`Cell` ceremony via `serial @w {}`.
- **Full per-sample validation**: `run_bench.py` validates **every individual sample** (`0..runs-1`) across all 3 implementations (`validate_samples` and `validate_cross_parity`): exact checksum (`293973952`), exact row lifecycle (`6016/6016`), exact task lifecycle (`50/50`), exact interactive op count (`1000`), and valid latency percentiles (`0 <= p50 <= p95`). Run `python3 benches/rust-parity/zui-vlist/run_bench.py --self-test` to verify rejection of poisoned checksums, leaked rows, bad op counts, and inverted percentiles.
- **Fair release compiler timing**: Cold compile times compare a **`release`**-profile `zil` CLI executable (`cargo build --release --locked -p zil-cli --features llvm-api`) against release `rustc`.
- **Peak RSS measurement**: All three binaries read Linux `/proc/self/status` `VmHWM` directly at exit rather than relying on parent `wait4`/`getrusage(RUSAGE_CHILDREN)`, because Linux initializes a `fork()`ed child's `ru_maxrss` from the Python runner's RSS (~16.5 MiB) prior to `execve`. `VmHWM` resets on `execve` and reflects each binary's true peak resident set.
