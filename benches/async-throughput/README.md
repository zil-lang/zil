# Async Throughput Benchmarks (ZIL 0.9 vs Rust/Tokio & Go)

Reproducible M:N stackless async throughput and colorless ABI control suite:

- `task_spawn`: 100,000 `go` tasks spawn + wait (tasks/sec, peak RSS, max OS threads, exact 64-bit checksum)
- `chan_spsc`: 1,000,000 `i64` messages through bounded(256) channel, 1P1C
- `chan_mpmc`: 1,000,000 `i64` messages through bounded(256) channel, 4P4C
- `select_cancel`: 10,000 fan-out `select` wake latency (p50/p99) + 10,000 live waiting tasks cancel & quiescence drain
- `direct_abi`: 50,000,000 pure non-suspending compute calls (ZIL direct ABI vs Rust, C, Go)

## Usage

```sh
python3 benches/async-throughput/run_bench.py --zil /path/to/zil --samples 5 --with-tokio --json-out out.json
```
