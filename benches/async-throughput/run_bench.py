#!/usr/bin/env python3
"""Reproducible Group B benchmark runner: M:N stackless async throughput & colorless ABI control.

Compares ZIL 0.9 (O2) against Go and Rust/Tokio (plus Rust & C for direct_abi):
  1. task_spawn:     100,000 concurrent tasks spawn + wait (tasks/sec, RSS, max OS threads)
  2. chan_spsc:      1,000,000 messages 1P1C bounded(256) channel (msgs/sec, RSS)
  3. chan_mpmc:      1,000,000 messages 4P4C bounded(256) channel (msgs/sec, RSS)
  4. select_cancel:  10,000 fan-out select race (p50/p99 latency) + 10,000 cancel quiescence drain
  5. direct_abi:     50,000,000 non-suspending pure compute calls (calls/sec, zero-frame ABI control)
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


SUITE_DIR = Path(__file__).resolve().parent
REPO_ROOT = SUITE_DIR.parents[1]

WORKLOADS = [
    ("task_spawn", 100_000, "tasks/s"),
    ("chan_spsc", 1_000_000, "msgs/s"),
    ("chan_mpmc", 1_000_000, "msgs/s"),
    ("select_cancel", 10_000, "tasks/s"),
    ("direct_abi", 50_000_000, "calls/s"),
]


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    idx = min(len(ordered) - 1, max(0, int(round((len(ordered) - 1) * p))))
    return ordered[idx]


def parse_result_line(stdout: str) -> dict[str, int]:
    for line in stdout.splitlines():
        if line.startswith("RESULT "):
            parsed: dict[str, int] = {}
            for tok in line.split()[1:]:
                if "=" in tok:
                    k, v = tok.split("=", 1)
                    parsed[k] = int(v)
            return parsed
    raise RuntimeError(f"missing RESULT line in output:\n{stdout}")


MEASURE_HELPER_C = r"""
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc < 2) return 2;
    pid_t pid = fork();
    if (pid < 0) return 3;
    if (pid == 0) {
        execvp(argv[1], &argv[1]);
        _exit(127);
    }
    int status = 0;
    struct rusage ru;
    if (wait4(pid, &status, 0, &ru) < 0) return 4;
    fprintf(stderr, "__MAXRSS_KB__=%ld\n", ru.ru_maxrss);
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    return 128 + WTERMSIG(status);
}
"""


def build_measure_helper(out_dir: Path, clang_bin: str | None) -> Path | None:
    if not clang_bin:
        return None
    src = out_dir / "measure_child.c"
    exe = out_dir / "measure_child"
    src.write_text(MEASURE_HELPER_C, encoding="utf-8")
    subprocess.run([clang_bin, "-O2", str(src), "-o", str(exe)], check=True)
    return exe


def run_with_vmhwm(
    cmd: list[str],
    helper: Path | None = None,
    env: dict[str, str] | None = None,
) -> tuple[str, float, float]:
    """Run command, returning (stdout, wall_ms, peak_rss_mb) using a tiny C wait4 wrapper so Python's RSS never pollutes child ru_maxrss."""
    t0 = time.perf_counter()
    if helper is not None:
        proc = subprocess.run(
            [str(helper), *cmd],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
            check=True,
        )
        wall_ms = (time.perf_counter() - t0) * 1000.0
        m = re.search(r"__MAXRSS_KB__=(\d+)", proc.stderr)
        rss_mb = (int(m.group(1)) / 1024.0) if m else 0.0
        return proc.stdout, wall_ms, rss_mb

    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
    assert proc.stdout is not None and proc.stderr is not None
    out = proc.stdout.read()
    err = proc.stderr.read()
    _, status, rusage = os.wait4(proc.pid, 0)
    wall_ms = (time.perf_counter() - t0) * 1000.0
    if not os.WIFEXITED(status) or os.WEXITSTATUS(status) != 0:
        raise RuntimeError(f"command {cmd} failed (status={status}): {err}")
    rss_mb = rusage.ru_maxrss / 1024.0
    return out, wall_ms, rss_mb


def measure_binary(
    binary: Path,
    ops: int,
    samples: int,
    helper: Path | None = None,
    warmup: int = 1,
    env: dict[str, str] | None = None,
) -> dict[str, object]:
    for _ in range(warmup):
        run_with_vmhwm([str(binary)], helper=helper, env=env)

    elapsed_ms_list: list[float] = []
    wall_ms_list: list[float] = []
    rss_mb_list: list[float] = []
    p50_ns_list: list[float] = []
    p99_ns_list: list[float] = []
    quiesce_ms_list: list[float] = []
    max_threads_seen = 0
    checksum: int | None = None

    for _ in range(samples):
        stdout, wall_ms, rss_mb = run_with_vmhwm([str(binary)], helper=helper, env=env)
        parsed = parse_result_line(stdout)
        cs = parsed["checksum"]
        if checksum is None:
            checksum = cs
        elif cs != checksum:
            raise RuntimeError(f"nondeterministic checksum for {binary}: {cs} != {checksum}")
        elapsed_ms = parsed["elapsed_ns"] / 1_000_000.0
        elapsed_ms_list.append(elapsed_ms)
        wall_ms_list.append(wall_ms)
        rss_mb_list.append(rss_mb)
        max_threads_seen = max(max_threads_seen, parsed.get("max_threads", 1))
        if "p50_ns" in parsed:
            p50_ns_list.append(float(parsed["p50_ns"]))
        if "p99_ns" in parsed:
            p99_ns_list.append(float(parsed["p99_ns"]))
        if "quiesce_ns" in parsed:
            quiesce_ms_list.append(parsed["quiesce_ns"] / 1_000_000.0)

    med_ms = statistics.median(elapsed_ms_list)
    throughput = (ops / (med_ms / 1000.0)) if med_ms > 0 else 0.0
    res: dict[str, object] = {
        "checksum": checksum,
        "binary_bytes": binary.stat().st_size,
        "samples": samples,
        "median_ms": round(med_ms, 3),
        "p95_ms": round(percentile(elapsed_ms_list, 0.95), 3),
        "p99_ms": round(percentile(elapsed_ms_list, 0.99), 3),
        "wall_median_ms": round(statistics.median(wall_ms_list), 3),
        "throughput_ops_s": round(throughput, 1),
        "peak_rss_mb": round(statistics.median(rss_mb_list), 2),
        "max_os_threads": max_threads_seen,
    }
    if p50_ns_list:
        res["select_p50_us"] = round(statistics.median(p50_ns_list) / 1000.0, 2)
    if p99_ns_list:
        res["select_p99_us"] = round(statistics.median(p99_ns_list) / 1000.0, 2)
    if quiesce_ms_list:
        res["quiesce_median_ms"] = round(statistics.median(quiesce_ms_list), 3)
    return res


def cmd_version(cmd: list[str]) -> str:
    try:
        out = subprocess.check_output(cmd, text=True, stderr=subprocess.STDOUT).strip()
        return out.splitlines()[0] if out else "unknown"
    except Exception:
        return "unavailable"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--zil", type=Path, required=True, help="Path to zil compiler binary")
    ap.add_argument("--samples", type=int, default=5, help="Timed samples per binary (default: 5)")
    ap.add_argument("--with-tokio", action="store_true", help="Build and run Rust/Tokio crate (requires crates.io or cached deps)")
    ap.add_argument("--skip-go", action="store_true", help="Skip Go reference benchmarks")
    ap.add_argument("--json-out", type=Path, default=None, help="Write JSON summary to file")
    args = ap.parse_args()

    zil_bin = args.zil.resolve()
    go_bin = shutil.which("go")
    rustc_bin = shutil.which("rustc")
    cargo_bin = shutil.which("cargo")
    clang_bin = shutil.which("clang")

    commit = cmd_version(["git", "-C", str(REPO_ROOT), "rev-parse", "HEAD"])
    env_info = {
        "commit": commit,
        "platform": platform.platform(),
        "cpus": os.cpu_count(),
        "zil": cmd_version([str(zil_bin), "version"]),
        "rustc": cmd_version([rustc_bin, "--version"]) if rustc_bin else "unavailable",
        "go": cmd_version([go_bin, "version"]) if go_bin else "unavailable",
        "clang": cmd_version([clang_bin, "--version"]) if clang_bin else "unavailable",
    }
    print(f"Environment: {json.dumps(env_info, ensure_ascii=False)}")

    results: dict[str, dict[str, object]] = {}
    with tempfile.TemporaryDirectory(prefix="zil_async_bench_") as td:
        out_dir = Path(td)
        helper = build_measure_helper(out_dir, clang_bin)

        # Build Rust/Tokio crate once if requested
        tokio_bins: dict[str, Path] = {}
        if args.with_tokio and cargo_bin:
            tokio_dir = SUITE_DIR / "rust-tokio"
            tokio_target = out_dir / "tokio-target"
            print("Building Rust/Tokio benchmark crate (release, O2)...")
            subprocess.run(
                [cargo_bin, "build", "--release"],
                cwd=tokio_dir,
                env={**os.environ, "CARGO_TARGET_DIR": str(tokio_target)},
                check=True,
            )
            for name in ("task_spawn", "chan_spsc", "chan_mpmc", "select_cancel"):
                tokio_bins[name] = tokio_target / "release" / name

        for name, ops, unit in WORKLOADS:
            print(f"\n=== Benchmark: {name} ({ops:,} ops, {args.samples} samples) ===")
            row: dict[str, object] = {"ops": ops, "unit": unit, "impls": {}}
            impls: dict[str, dict[str, object]] = {}

            # 1. ZIL 0.9 O2
            zil_exe = out_dir / f"zil_{name}"
            subprocess.run(
                [str(zil_bin), "build", str(SUITE_DIR / "zil" / f"{name}.zil"), "--opt", "O2", "-o", str(zil_exe)],
                cwd=REPO_ROOT,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            impls["zil"] = measure_binary(zil_exe, ops, args.samples, helper=helper)

            # 2. Go
            if not args.skip_go and go_bin:
                go_exe = out_dir / f"go_{name}"
                subprocess.run(
                    [go_bin, "build", "-o", str(go_exe), str(SUITE_DIR / "go" / name / "main.go")],
                    cwd=REPO_ROOT,
                    check=True,
                )
                impls["go"] = measure_binary(go_exe, ops, args.samples, helper=helper)

            # 3. Rust/Tokio or standalone Rust/C for direct_abi
            if name in tokio_bins:
                impls["rust_tokio"] = measure_binary(tokio_bins[name], ops, args.samples, helper=helper)
            elif name == "direct_abi":
                if rustc_bin:
                    rs_exe = out_dir / "rust_direct_abi"
                    subprocess.run(
                        [
                            rustc_bin,
                            "-C", "opt-level=2",
                            "-C", "overflow-checks=on",
                            "-C", "panic=abort",
                            str(SUITE_DIR / "rust" / "direct_abi.rs"),
                            "-o", str(rs_exe),
                        ],
                        check=True,
                    )
                    impls["rust"] = measure_binary(rs_exe, ops, args.samples, helper=helper)
                if clang_bin:
                    c_exe = out_dir / "c_direct_abi"
                    subprocess.run(
                        [clang_bin, "-O2", str(SUITE_DIR / "c" / "direct_abi.c"), "-o", str(c_exe)],
                        check=True,
                    )
                    impls["c"] = measure_binary(c_exe, ops, args.samples, helper=helper)

            # Verify exact checksum parity across all implementations
            checksums = {k: v["checksum"] for k, v in impls.items()}
            if len(set(checksums.values())) != 1:
                raise RuntimeError(f"checksum mismatch in {name}: {checksums}")

            for impl_name, metrics in impls.items():
                extra = ""
                if "select_p50_us" in metrics:
                    extra = (
                        f" | p50={metrics['select_p50_us']}us p99={metrics['select_p99_us']}us"
                        f" quiesce={metrics['quiesce_median_ms']}ms"
                    )
                print(
                    f"  {impl_name:10s} | med={metrics['median_ms']:8.2f}ms (p95={metrics['p95_ms']:7.2f}ms)"
                    f" | {metrics['throughput_ops_s']:12,.1f} {unit}"
                    f" | RSS={metrics['peak_rss_mb']:5.2f}MiB | threads={metrics['max_os_threads']}"
                    f" | bin={metrics['binary_bytes']:,}B | cs={metrics['checksum']}{extra}"
                )
            row["impls"] = impls
            results[name] = row

    payload = {"suite": "async-throughput", "env": env_info, "results": results}
    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
