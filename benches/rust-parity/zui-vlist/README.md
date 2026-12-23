# ZUI Virtual List + Async Search — ZIL vs Rust Parity Benchmark

This directory contains an apples-to-apples, zero-external-dependency Rust (`rustc -O`, pure `std`) counterpart to [`examples/mainline/zui-vlist/`](../../../examples/mainline/zui-vlist/) alongside a standalone single-file ZIL (`zil build --opt O2`) benchmark driver and a reproducible Python 3 runner.

## Workload Specification

Both implementations execute the exact same data model, layout geometry, viewport virtualization algorithm, async chunked search protocol, and scripted verification scenario:

- **Dataset**: 10,000 deterministic `CatalogItem` entries (`item_0 [ui]`, `item_1 [net]`, `item_2 [io]`, `item_3 [sys]`, ...).
- **Layout**: Flex/track vertical & horizontal split (`search_bar`, `list_viewport`, `scrollbar_track`/`scrollbar_thumb`, `footer_bar`) with visible slice `[first_visible, last_visible)` computation and hit testing.
- **Virtualized Row Pool**: Generational slot pool holding only visible rows (~16–20 live `RowWidget`s out of 10,000), verifying in-place reuse on incremental scroll, generational invalidation on removal, and exact `Drop` accounting (`rows_created == rows_destroyed`).
- **Dynamic Chrome & Callbacks**:
  - ZIL: zero-heap scope-allocated `Vec<dyn Widget@w>` (`SearchBarWidget`, `StatusBarWidget`) and `(dyn Fn^)@w` row-selection callback.
  - Rust: idiomatic `Vec<Box<dyn Widget>>` and `Box<dyn Fn(i64, i64) -> i64 + '_>`.
- **Async Chunked Search**: 500-item chunks, monotonic generation superseding, cooperative cancellation, and channel-delivered `SearchUpdate` batches:
  - ZIL: `go@scope`, `task.Chan<SearchUpdate>`, `select`, `AtomicI64`/`AtomicI32`, `is_cancelled()`.
  - Rust: `std::thread::spawn`, `Arc<Vec<CatalogItem>>`, `Arc<AtomicU64>` active generation, `Arc<AtomicBool>` cancel/shutdown flags, `std::sync::mpsc::channel`, explicit `JoinHandle` teardown.

## Files

- `rust_zui_vlist.rs`: Zero-dependency Rust implementation supporting `--smoke` and `--bench [N]`.
- `zil_zui_vlist_bench.zil`: Standalone ZIL 0.10 implementation supporting the identical `--smoke` and `--bench [N]` CLI and metrics format.
- `run_bench.py`: Reproducible benchmark runner that compiles both programs into a temporary directory, verifies 100% `--smoke` assertion parity and exact `--bench` checksum parity, and reports median metrics across repeated runs.

## Running

```bash
export CARGO_TARGET_DIR=/home/antigravity/zil-lang/target-010-rust-bench
LLVM_PREFIX="$HOME/.cache/zil-llvm/23.1.4"
export ZIL_CLANG="$LLVM_PREFIX/bin/clang"
export ZIL_LLVM_LIB_DIR="$LLVM_PREFIX/lib"
export LD_LIBRARY_PATH="$LLVM_PREFIX/lib"
export PATH="$LLVM_PREFIX/bin:$PATH"

python3 benches/rust-parity/zui-vlist/run_bench.py --rounds 50 --runs 5
```

Pass `--zil-bin /path/to/zil` to use a specific prebuilt `zil` CLI binary, or `--json-only` for machine-readable JSON output.

## Measured Results

Measured on Linux x86_64 with `zil 0.10.0` (`llvm-api` backend, LLVM 23.1.4, `debug`-profile compiler binary building with `--opt O2`) and `rustc 1.100.0 (0ef1bc386 2026-11-09)` (`rustc -O`), `50` rounds (`1,000` scroll/resize/hit-test UI operations + `50` full 10,000-item chunked async searches with `chunk_delay_ms = 0`), median over `5` runs:

| Metric | ZIL (`--opt O2`) | Rust (`rustc -O`) | ZIL / Rust |
| --- | ---: | ---: | ---: |
| Smoke scenario (`--smoke`) | PASS (`123/123` rows, `2` cancelled) | PASS (`123/123` rows, `2` cancelled) | 100% parity |
| Bench checksum (`--bench 50`) | `293973952` | `293973952` | exact match |
| Cold compile time (ms) | 4,110.9 ms | 1,719.5 ms | 2.39x |
| Binary size (unstripped) | 148,936 B (145.4 KiB) | 4,687,352 B (4,577.5 KiB) | 0.03x |
| Binary size (stripped) | 140,744 B (137.4 KiB) | 484,648 B (473.3 KiB) | 0.29x |
| Bench total elapsed (internal) | 54,921 us (54.92 ms) | 32,158 us (32.16 ms) | 1.71x |
| Bench wall-clock (process) | 58,165 us (58.16 ms) | 35,777 us (35.78 ms) | 1.63x |
| Scroll / resize / hit-test sync | 1,532 ns/op | 1,258 ns/op | 1.22x |
| 10k chunked async search | 1,032 us/search | 590 us/search | 1.75x |
| Peak RSS (`/proc/self/status` VmHWM) | 2,772 KiB | 3,308 KiB | 0.84x |
| Source LOC (code / total) | 1,724 / 1,928 | 1,815 / 2,018 | 0.95x |
| Concurrency/sync primitive mentions | 29 (`go@`=3, `Chan`=6, `select`=1, `Atomic`=19) | 66 (`Arc`=29, `mpsc`=3, `Atomic`=29, `spawn`=3, `JoinHandle`=2) | 0.44x |

### Methodology Notes

- **Bit-for-bit workload equivalence**: Both binaries assert identical smoke invariants (`123/123` materialized/destroyed rows, `5/5` tasks, `>= 2` cancelled, `>= 1` stale batch discarded) and identical benchmark row lifecycle (`6,016/6,016` rows) and render/hit-test checksum (`293973952`).
- **Peak RSS measurement**: Both programs read Linux `/proc/self/status` `VmHWM` at exit rather than relying on parent `wait4`/`getrusage(RUSAGE_CHILDREN)`, because Linux initializes a `fork()`ed child's `ru_maxrss` from the Python runner's RSS (~15 MiB) prior to `execve`. `VmHWM` resets on `execve` and reflects each binary's true peak resident set.
- **Compiler build profile**: The measured ZIL cold compile time above uses a `debug`-profile `zil` CLI executable, whereas `rustc` is a release build.
