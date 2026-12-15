# ZIL 0.9 High-Concurrency Network Throughput Benchmark Suite

Reproducible O2 benchmarks comparing ZIL 0.9 colorless non-blocking `std.net` (`epoll` reactor + M:N stackless Waker executor) against Go (`net` / `net/http`) and Rust (`tokio` multi-threaded runtime).

## Workloads

1. **`tcp_echo`**: High-concurrency persistent TCP Echo (`--echo-conns 1000,2000`, 64-byte deterministic payloads verified with FNV-1a 64-bit checksums, driven by a shared compiled Go `loadgen` process).
2. **`http_keepalive`**: Concurrent HTTP/1.1 Keep-Alive short-response server (`1,000` live connections × `50` requests = `50,000` `GET /ping` -> `200 OK` `"pong"` responses, comparing ZIL `std.net`, Go `net/http`, and Rust `tokio`).
3. **`net_cancel_stress`**: Concurrent connection timeout & cancellation quiescence stress (`1,000` connections in 2 waves of `500`: `500` immediate `"OK"` replies + `500` silent connections cancelled via `select` + `10 ms` timer), checking exact checksum parity and zero fd leaks (`fd_delta == 0`).

## Usage

```bash
python3 benches/net-throughput/run_bench.py \
  --zil-cli /path/to/zil \
  --samples 5 \
  --echo-conns 1000,2000 \
  --echo-reqs 50 \
  --http-conns 1000 \
  --http-reqs 50
```

Every run asserts exact 64-bit checksum parity across all three languages and zero server/process file-descriptor drift (`fd_delta == 0`).
