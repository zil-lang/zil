#!/usr/bin/env python3
"""High-concurrency network throughput benchmark suite for ZIL 0.9 vs Go vs Rust/Tokio.

Workloads (all O2, exact byte/checksum parity, >=5 samples median, zero fd leaks):
  1. tcp_echo        : 1,000 (and 2,000) concurrent TCP connections echoing 64-byte payloads
  2. http_keepalive  : 1,000 concurrent HTTP/1.1 Keep-Alive connections (50 reqs/conn = 50k reqs)
  3. net_cancel_stress: 1,000 concurrent connections (500 fast + 500 select/10ms timeout cancel)
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import resource
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

SUITE_DIR = Path(__file__).resolve().parent
REPO_ROOT = SUITE_DIR.parent.parent


def raise_nofile_limit() -> int:
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    target = min(hard, 65536) if hard != resource.RLIM_INFINITY else 65536
    if target > soft:
        try:
            resource.setrlimit(resource.RLIMIT_NOFILE, (target, hard))
            soft = target
        except OSError:
            pass
    return soft


def read_proc_metrics(pid: int) -> tuple[int, int, int]:
    """Returns (vm_hwm_kib, threads, fd_count) for a live Linux process."""
    vm_hwm = 0
    threads = 0
    fd_count = -1
    try:
        status_txt = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
        for line in status_txt.splitlines():
            if line.startswith("VmHWM:"):
                vm_hwm = int(line.split()[1])
            elif line.startswith("Threads:"):
                threads = int(line.split()[1])
    except OSError:
        pass
    try:
        fd_count = len(os.listdir(f"/proc/{pid}/fd"))
    except OSError:
        pass
    return vm_hwm, threads, fd_count


def run_cmd(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> str:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return proc.stdout


def build_binaries(zil_cli: Path, build_dir: Path, backend: str) -> dict[str, dict[str, Path]]:
    bins: dict[str, dict[str, Path]] = {"zil": {}, "go": {}, "rust": {}, "tool": {}}

    # 1. Build Go loadgen + Go servers/stress
    go_dir = SUITE_DIR / "go"
    for name in ("loadgen", "tcp_echo", "http_keepalive", "net_cancel_stress"):
        out = build_dir / f"go_{name}"
        run_cmd(["go", "build", "-o", str(out), f"./{name}"], cwd=go_dir)
        if name == "loadgen":
            bins["tool"]["loadgen"] = out
        else:
            bins["go"][name] = out

    # 2. Build ZIL 0.9 O2 binaries
    for name in ("tcp_echo", "http_keepalive", "net_cancel_stress"):
        src = SUITE_DIR / "zil" / f"{name}.zil"
        out = build_dir / f"zil_{name}"
        run_cmd(
            [
                str(zil_cli),
                "build",
                "--opt",
                "O2",
                "--backend",
                backend,
                "-o",
                str(out),
                str(src),
            ],
            cwd=REPO_ROOT,
        )
        bins["zil"][name] = out

    # 3. Build Rust/Tokio release (opt-level=2) binaries
    rust_dir = SUITE_DIR / "rust-tokio"
    rust_target = build_dir / "rust_target"
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(rust_target)
    run_cmd(["cargo", "build", "--release"], cwd=rust_dir, env=env)
    for name in ("tcp_echo", "http_keepalive", "net_cancel_stress"):
        bins["rust"][name] = rust_target / "release" / name

    return bins


def wait_for_fds_settle(pid: int, target_fds: int, timeout_s: float = 2.0) -> int:
    deadline = time.monotonic() + timeout_s
    last = -1
    while time.monotonic() < deadline:
        _, _, last = read_proc_metrics(pid)
        if last <= target_fds:
            return last
        time.sleep(0.02)
    return last


def run_server_sample(
    server_bin: Path,
    loadgen_bin: Path,
    mode: str,
    conns: int,
    reqs: int,
    payload: int,
) -> dict:
    srv = subprocess.Popen(
        [str(server_bin)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    peak_hwm = 0
    peak_threads = 0
    stop_poll = threading.Event()

    def sampler() -> None:
        nonlocal peak_hwm, peak_threads
        while not stop_poll.is_set():
            hwm, thr, _ = read_proc_metrics(srv.pid)
            if hwm > peak_hwm:
                peak_hwm = hwm
            if thr > peak_threads:
                peak_threads = thr
            time.sleep(0.01)

    poll_thread = threading.Thread(target=sampler, daemon=True)
    poll_thread.start()
    try:
        assert srv.stdout is not None
        ready_line = srv.stdout.readline().strip()
        if not ready_line.startswith("READY "):
            err = srv.stderr.read() if srv.stderr else ""
            raise RuntimeError(f"{server_bin.name} failed to start: {ready_line!r}\n{err}")
        port = int(ready_line.split()[1])
        addr = f"127.0.0.1:{port}"

        # Tiny warmup to initialize lazy worker pool / epoll reactor before baseline fd count.
        run_cmd(
            [
                str(loadgen_bin),
                "--mode",
                mode,
                "--addr",
                addr,
                "--conns",
                "4",
                "--reqs",
                "2",
                "--payload",
                str(payload),
            ]
        )
        time.sleep(0.05)
        _, _, fd_before = read_proc_metrics(srv.pid)

        # Measured loadgen run.
        raw_json = run_cmd(
            [
                str(loadgen_bin),
                "--mode",
                mode,
                "--addr",
                addr,
                "--conns",
                str(conns),
                "--reqs",
                str(reqs),
                "--payload",
                str(payload),
            ]
        )
        metrics = json.loads(raw_json)

        fd_after = wait_for_fds_settle(srv.pid, fd_before, timeout_s=2.0)
        hwm_end, thr_end, _ = read_proc_metrics(srv.pid)
        peak_hwm = max(peak_hwm, hwm_end)
        peak_threads = max(peak_threads, thr_end)
        metrics["server_peak_rss_kib"] = peak_hwm
        metrics["server_peak_threads"] = peak_threads
        metrics["server_fd_before"] = fd_before
        metrics["server_fd_after"] = fd_after
        metrics["server_fd_delta"] = fd_after - fd_before
        metrics["binary_bytes"] = server_bin.stat().st_size
        return metrics
    finally:
        stop_poll.set()
        poll_thread.join(timeout=1.0)
        srv.terminate()
        try:
            srv.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            srv.kill()
            srv.wait(timeout=2.0)


def run_cancel_stress_sample(binary: Path) -> dict:
    proc = subprocess.Popen(
        [str(binary)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    peak_hwm = 0
    peak_threads = 0
    stop_poll = threading.Event()

    def sampler() -> None:
        nonlocal peak_hwm, peak_threads
        while not stop_poll.is_set():
            hwm, thr, _ = read_proc_metrics(proc.pid)
            if hwm > peak_hwm:
                peak_hwm = hwm
            if thr > peak_threads:
                peak_threads = thr
            time.sleep(0.005)

    poll_thread = threading.Thread(target=sampler, daemon=True)
    poll_thread.start()
    try:
        stdout, stderr = proc.communicate(timeout=30.0)
    finally:
        stop_poll.set()
        poll_thread.join(timeout=1.0)
    if proc.returncode != 0:
        raise RuntimeError(
            f"{binary.name} failed ({proc.returncode}): stdout={stdout!r} stderr={stderr!r}"
        )
    line = stdout.strip().splitlines()[-1]
    if not line.startswith("OK "):
        raise RuntimeError(f"{binary.name} unexpected output: {line!r}")
    kv: dict[str, int] = {}
    for tok in line.split()[1:]:
        k, v = tok.split("=", 1)
        kv[k] = int(v)
    return {
        "ok": kv["ok"],
        "cancelled": kv["cancelled"],
        "checksum": kv["checksum"],
        "total_ms": kv["total_ns"] / 1e6,
        "quiesce_ms": kv["quiesce_ns"] / 1e6,
        "fd_delta": kv["fd_delta"],
        "peak_rss_kib": peak_hwm,
        "peak_threads": peak_threads,
        "binary_bytes": binary.stat().st_size,
    }


def summarize_server(samples: list[dict]) -> dict:
    checksums = {s["checksum"] for s in samples}
    if len(checksums) != 1:
        raise RuntimeError(f"inconsistent checksums across samples: {checksums}")
    return {
        "samples": len(samples),
        "checksum": next(iter(checksums)),
        "qps_median": statistics.median(s["qps"] for s in samples),
        "mb_per_sec_median": statistics.median(s["mb_per_sec"] for s in samples),
        "p50_us_median": statistics.median(s["p50_us"] for s in samples),
        "p95_us_median": statistics.median(s["p95_us"] for s in samples),
        "p99_us_median": statistics.median(s["p99_us"] for s in samples),
        "wall_ms_median": statistics.median(s["wall_sec"] * 1000.0 for s in samples),
        "server_peak_rss_mib": statistics.median(s["server_peak_rss_kib"] for s in samples) / 1024.0,
        "server_peak_threads": int(max(s["server_peak_threads"] for s in samples)),
        "server_max_fd_delta": int(max(s["server_fd_delta"] for s in samples)),
        "binary_kib": samples[0]["binary_bytes"] / 1024.0,
    }


def summarize_cancel(samples: list[dict]) -> dict:
    checksums = {s["checksum"] for s in samples}
    if len(checksums) != 1:
        raise RuntimeError(f"inconsistent cancel checksums: {checksums}")
    return {
        "samples": len(samples),
        "ok": samples[0]["ok"],
        "cancelled": samples[0]["cancelled"],
        "checksum": next(iter(checksums)),
        "total_ms_median": statistics.median(s["total_ms"] for s in samples),
        "quiesce_ms_median": statistics.median(s["quiesce_ms"] for s in samples),
        "peak_rss_mib": statistics.median(s["peak_rss_kib"] for s in samples) / 1024.0,
        "peak_threads": int(max(s["peak_threads"] for s in samples)),
        "max_fd_delta": int(max(s["fd_delta"] for s in samples)),
        "binary_kib": samples[0]["binary_bytes"] / 1024.0,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="ZIL 0.9 vs Go vs Rust/Tokio network throughput suite")
    parser.add_argument("--zil-cli", required=True, help="Path to zil binary")
    parser.add_argument("--backend", default="clang", choices=("clang", "llvm-api"))
    parser.add_argument("--samples", type=int, default=5, help="Measured samples per benchmark (>=5)")
    parser.add_argument("--echo-conns", default="1000", help="Comma-separated TCP echo concurrency levels")
    parser.add_argument("--echo-reqs", type=int, default=50, help="Echo requests per connection")
    parser.add_argument("--echo-payload", type=int, default=64, help="Echo payload bytes")
    parser.add_argument("--http-conns", type=int, default=1000, help="HTTP keep-alive concurrent connections")
    parser.add_argument("--http-reqs", type=int, default=50, help="HTTP requests per connection")
    parser.add_argument("--out-json", default="", help="Optional JSON report path")
    args = parser.parse_args()

    nofile = raise_nofile_limit()
    zil_cli = Path(args.zil_cli).resolve()
    commit = run_cmd(["git", "rev-parse", "HEAD"], cwd=REPO_ROOT).strip()
    zil_ver = run_cmd([str(zil_cli), "version"]).strip()
    go_ver = run_cmd(["go", "version"]).strip()
    rustc_ver = run_cmd(["rustc", "--version"]).strip()

    with tempfile.TemporaryDirectory(prefix="zil-net-bench-") as tmp:
        build_dir = Path(tmp)
        bins = build_binaries(zil_cli, build_dir, args.backend)
        loadgen = bins["tool"]["loadgen"]

        report: dict = {
            "commit": commit,
            "env": {
                "os": platform.platform(),
                "cpus": os.cpu_count(),
                "rlimit_nofile": nofile,
                "zil": zil_ver,
                "go": go_ver,
                "rustc": rustc_ver,
                "backend": args.backend,
                "samples": args.samples,
            },
            "tcp_echo": {},
            "http_keepalive": {},
            "net_cancel_stress": {},
        }

        # 1. TCP Echo at each requested concurrency level
        for c_str in args.echo_conns.split(","):
            conns = int(c_str.strip())
            key = f"{conns}_conns"
            level_res = {}
            ref_checksum = None
            for lang in ("zil", "go", "rust"):
                samples = [
                    run_server_sample(
                        bins[lang]["tcp_echo"],
                        loadgen,
                        "echo",
                        conns,
                        args.echo_reqs,
                        args.echo_payload,
                    )
                    for _ in range(args.samples)
                ]
                summ = summarize_server(samples)
                if ref_checksum is None:
                    ref_checksum = summ["checksum"]
                elif summ["checksum"] != ref_checksum:
                    raise RuntimeError(
                        f"tcp_echo {key} checksum mismatch: {lang}={summ['checksum']} vs ref={ref_checksum}"
                    )
                if summ["server_max_fd_delta"] != 0:
                    raise RuntimeError(
                        f"tcp_echo {key} {lang} leaked fds: delta={summ['server_max_fd_delta']}"
                    )
                level_res[lang] = summ
            report["tcp_echo"][key] = level_res

        # 2. HTTP/1.1 Keep-Alive short-response server
        http_ref = None
        for lang in ("zil", "go", "rust"):
            samples = [
                run_server_sample(
                    bins[lang]["http_keepalive"],
                    loadgen,
                    "http",
                    args.http_conns,
                    args.http_reqs,
                    0,
                )
                for _ in range(args.samples)
            ]
            summ = summarize_server(samples)
            if http_ref is None:
                http_ref = summ["checksum"]
            elif summ["checksum"] != http_ref:
                raise RuntimeError(
                    f"http_keepalive checksum mismatch: {lang}={summ['checksum']} vs ref={http_ref}"
                )
            if summ["server_max_fd_delta"] != 0:
                raise RuntimeError(
                    f"http_keepalive {lang} leaked fds: delta={summ['server_max_fd_delta']}"
                )
            report["http_keepalive"][lang] = summ

        # 3. Concurrent connection timeout & cancel stress
        cancel_ref = None
        for lang in ("zil", "go", "rust"):
            samples = [
                run_cancel_stress_sample(bins[lang]["net_cancel_stress"])
                for _ in range(args.samples)
            ]
            summ = summarize_cancel(samples)
            if cancel_ref is None:
                cancel_ref = summ["checksum"]
            elif summ["checksum"] != cancel_ref:
                raise RuntimeError(
                    f"net_cancel_stress checksum mismatch: {lang}={summ['checksum']} vs ref={cancel_ref}"
                )
            if summ["max_fd_delta"] != 0:
                raise RuntimeError(
                    f"net_cancel_stress {lang} leaked fds: delta={summ['max_fd_delta']}"
                )
            report["net_cancel_stress"][lang] = summ

    if args.out_json:
        Path(args.out_json).write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
