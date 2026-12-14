# Scope Model & Rust-Parity Throughput Benchmarks (ZIL 0.9 vs Rust O2)

Reproducible Group C benchmark suite comparing ZIL 0.9 scope-model data structures and `benches/rust-parity/original-programs/` against Rust (`rustc -C opt-level=2 -C overflow-checks=on -C panic=abort`):

- `compact_graph`: 200,000-node cyclic graph (800,000 edges), build + intrusive BFS + DFS (`struct @Graph: u32` vs Rust `Vec`-index arena vs Rust `Rc<RefCell>`)
- `pool_churn`: 50,000-item generational `Pool<T>` bulk random deletion, stale-key verification, re-insertion, and full scan (vs Rust generational `Vec` arena vs Rust `Rc<RefCell>`)
- `parallel_merge`: 200,000 nodes synthesized across 4 parallel shards (`go` + `@g { ... }` merge blocks + cross-linking + BFS vs Rust `std::thread::scope` + sharded `Vec`)
- `rust-parity`: `stream`, `buffer`, `retained` with deterministic 8 MiB canonical input and byte-for-byte SHA-256 verification

## Usage

```sh
python3 benches/scope-throughput/run_bench.py --zil /path/to/zil --samples 5 --json-out out.json
```
