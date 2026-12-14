#!/usr/bin/env python3
"""Reproducible Group C benchmark runner: Scope model data structures + Rust-Parity suite.

Runs:
  1. compact_graph:  200,000-node cyclic graph (800k edges) build + BFS + DFS
                     (ZIL struct @Graph: u32 vs Rust Vec-index arena vs Rust Rc<RefCell>)
  2. pool_churn:     50,000 items + 25,000 random delete/stale-check/re-insert + 50,000 lookups
                     (ZIL Pool<T> vs Rust generational Vec arena vs Rust Rc<RefCell>)
  3. parallel_merge: 200,000 nodes across 4 parallel shards + @g merge commit + cross-link + BFS
                     (ZIL @g + go vs Rust std::thread::scope + sharded Vec)
  4. rust-parity:    benches/rust-parity/original-programs/{stream,buffer,retained}
                     (ZIL O2 vs rustc -C opt-level=2, exact SHA-256 byte parity)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


SUITE_DIR = Path(__file__).resolve().parent
REPO_ROOT = SUITE_DIR.parents[1]
PARITY_ROOT = REPO_ROOT / "benches/rust-parity/original-programs"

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


def percentile(values: list[float], p: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return 0.0
    idx = min(len(ordered) - 1, max(0, int(round((len(ordered) - 1) * p))))
    return ordered[idx]


def build_measure_helper(out_dir: Path, clang_bin: str | None) -> Path | None:
    if not clang_bin:
        return None
    src = out_dir / "measure_child.c"
    exe = out_dir / "measure_child"
    src.write_text(MEASURE_HELPER_C, encoding="utf-8")
    subprocess.run([clang_bin, "-O2", str(src), "-o", str(exe)], check=True)
    return exe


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


def run_with_rss(
    cmd: list[str],
    helper: Path | None,
    stdin_path: Path | None = None,
    stdout_path: Path | None = None,
) -> tuple[str, float, float]:
    full_cmd = [str(helper), *cmd] if helper is not None else cmd
    stdin_f = open(stdin_path, "rb") if stdin_path is not None else None
    stdout_f = open(stdout_path, "wb") if stdout_path is not None else None
    try:
        t0 = time.perf_counter()
        proc = subprocess.run(
            full_cmd,
            stdin=stdin_f,
            stdout=stdout_f if stdout_f is not None else subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=True,
        )
        wall_ms = (time.perf_counter() - t0) * 1000.0
        stderr_txt = proc.stderr.decode("utf-8", errors="replace")
        m = re.search(r"__MAXRSS_KB__=(\d+)", stderr_txt)
        rss_mb = (int(m.group(1)) / 1024.0) if m else 0.0
        stdout_txt = "" if stdout_f is not None else proc.stdout.decode("utf-8", errors="replace")
        return stdout_txt, wall_ms, rss_mb
    finally:
        if stdin_f is not None:
            stdin_f.close()
        if stdout_f is not None:
            stdout_f.close()


def measure_scope_bin(binary: Path, ops: int, samples: int, helper: Path | None, warmup: int = 1) -> dict[str, object]:
    for _ in range(warmup):
        run_with_rss([str(binary)], helper)

    elapsed_ms_list: list[float] = []
    rss_mb_list: list[float] = []
    sub_metrics: dict[str, list[float]] = {}
    checksum: int | None = None

    for _ in range(samples):
        stdout, _, rss_mb = run_with_rss([str(binary)], helper)
        parsed = parse_result_line(stdout)
        cs = parsed["checksum"]
        if checksum is None:
            checksum = cs
        elif cs != checksum:
            raise RuntimeError(f"nondeterministic checksum for {binary}: {cs} != {checksum}")
        elapsed_ms_list.append(parsed["elapsed_ns"] / 1_000_000.0)
        rss_mb_list.append(rss_mb)
        for k, v in parsed.items():
            if k not in ("checksum", "elapsed_ns") and k.endswith("_ns"):
                sub_metrics.setdefault(k[:-3] + "_ms", []).append(v / 1_000_000.0)

    med_ms = statistics.median(elapsed_ms_list)
    out: dict[str, object] = {
        "checksum": checksum,
        "binary_bytes": binary.stat().st_size,
        "samples": samples,
        "median_ms": round(med_ms, 3),
        "p95_ms": round(percentile(elapsed_ms_list, 0.95), 3),
        "p99_ms": round(percentile(elapsed_ms_list, 0.99), 3),
        "throughput_ops_s": round((ops / (med_ms / 1000.0)) if med_ms > 0 else 0.0, 1),
        "peak_rss_mb": round(statistics.median(rss_mb_list), 2),
    }
    for k, vals in sub_metrics.items():
        out[k] = round(statistics.median(vals), 3)
    return out


def parity_input_bytes(scenario: str, size: int) -> bytes:
    if scenario == "retained":
        return bytes(0 if i % 257 == 256 else (i * 73 + 19) % 255 + 1 for i in range(size))
    return bytes((i * 73 + (i // 251) * 19) & 255 for i in range(size))


def measure_parity_bin(
    binary: Path,
    stdin_path: Path,
    stdout_path: Path,
    n_bytes: int,
    samples: int,
    helper: Path | None,
    warmup: int = 1,
) -> dict[str, object]:
    for _ in range(warmup):
        run_with_rss([str(binary)], helper, stdin_path=stdin_path, stdout_path=stdout_path)

    times_ms: list[float] = []
    rss_mb_list: list[float] = []
    digest: str | None = None
    for _ in range(samples):
        _, wall_ms, rss_mb = run_with_rss([str(binary)], helper, stdin_path=stdin_path, stdout_path=stdout_path)
        h = hashlib.sha256(stdout_path.read_bytes()).hexdigest()
        if digest is None:
            digest = h
        elif h != digest:
            raise RuntimeError(f"nondeterministic output digest for {binary}")
        times_ms.append(wall_ms)
        rss_mb_list.append(rss_mb)

    med_ms = statistics.median(times_ms)
    mb_s = (n_bytes / (1024.0 * 1024.0)) / (med_ms / 1000.0) if med_ms > 0 else 0.0
    return {
        "sha256": digest,
        "binary_bytes": binary.stat().st_size,
        "samples": samples,
        "median_ms": round(med_ms, 3),
        "p95_ms": round(percentile(times_ms, 0.95), 3),
        "p99_ms": round(percentile(times_ms, 0.99), 3),
        "throughput_mib_s": round(mb_s, 2),
        "peak_rss_mb": round(statistics.median(rss_mb_list), 2),
    }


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
    ap.add_argument("--parity-bytes", type=int, default=8 * 1024 * 1024, help="Input size in bytes for rust-parity (default: 8 MiB)")
    ap.add_argument("--skip-parity", action="store_true", help="Skip benches/rust-parity re-measurement")
    ap.add_argument("--json-out", type=Path, default=None, help="Write JSON summary to file")
    args = ap.parse_args()

    zil_bin = args.zil.resolve()
    rustc_bin = shutil.which("rustc")
    clang_bin = shutil.which("clang")
    if not rustc_bin:
        raise RuntimeError("rustc not found in PATH")

    commit = cmd_version(["git", "-C", str(REPO_ROOT), "rev-parse", "HEAD"])
    env_info = {
        "commit": commit,
        "platform": platform.platform(),
        "cpus": os.cpu_count(),
        "zil": cmd_version([str(zil_bin), "version"]),
        "rustc": cmd_version([rustc_bin, "--version"]),
        "clang": cmd_version([clang_bin, "--version"]) if clang_bin else "unavailable",
    }
    print(f"Environment: {json.dumps(env_info, ensure_ascii=False)}")

    scope_results: dict[str, dict[str, object]] = {}
    parity_results: dict[str, dict[str, object]] = {}

    with tempfile.TemporaryDirectory(prefix="zil_scope_bench_") as td:
        out_dir = Path(td)
        helper = build_measure_helper(out_dir, clang_bin)

        def build_zil(src: Path, out: Path) -> None:
            subprocess.run(
                [str(zil_bin), "build", str(src), "--opt", "O2", "-o", str(out)],
                cwd=REPO_ROOT,
                check=True,
                stdout=subprocess.DEVNULL,
            )

        def build_rs(src: Path, out: Path) -> None:
            subprocess.run(
                [rustc_bin, "-C", "opt-level=2", "-C", "overflow-checks=on", "-C", "panic=abort", str(src), "-o", str(out)],
                cwd=REPO_ROOT,
                check=True,
            )

        scope_specs = [
            (
                "compact_graph",
                200_000,
                "nodes/s",
                "compact_graph.zil",
                [("rust_vec_arena", "compact_graph_arena.rs"), ("rust_rc_refcell", "compact_graph_rc.rs")],
            ),
            (
                "pool_churn",
                125_000,
                "ops/s",
                "pool_churn.zil",
                [("rust_gen_arena", "pool_churn_arena.rs"), ("rust_rc_refcell", "pool_churn_rc.rs")],
            ),
            (
                "parallel_merge",
                200_000,
                "nodes/s",
                "parallel_merge.zil",
                [("rust_sharded", "parallel_merge.rs")],
            ),
        ]

        for name, ops, unit, zil_file, rust_variants in scope_specs:
            print(f"\n=== Scope Benchmark: {name} ({ops:,} ops, {args.samples} samples) ===")
            impls: dict[str, dict[str, object]] = {}
            z_exe = out_dir / f"zil_{name}"
            build_zil(SUITE_DIR / "zil" / zil_file, z_exe)
            impls["zil"] = measure_scope_bin(z_exe, ops, args.samples, helper)

            for r_name, r_file in rust_variants:
                r_exe = out_dir / f"{r_name}_{name}"
                build_rs(SUITE_DIR / "rust" / r_file, r_exe)
                impls[r_name] = measure_scope_bin(r_exe, ops, args.samples, helper)

            checksums = {k: v["checksum"] for k, v in impls.items()}
            if len(set(checksums.values())) != 1:
                raise RuntimeError(f"checksum mismatch in {name}: {checksums}")

            for k, m in impls.items():
                print(
                    f"  {k:16s} | med={m['median_ms']:8.2f}ms (p95={m['p95_ms']:7.2f}ms)"
                    f" | {m['throughput_ops_s']:12,.1f} {unit}"
                    f" | RSS={m['peak_rss_mb']:6.2f}MiB | bin={m['binary_bytes']:,}B | cs={m['checksum']}"
                )
            scope_results[name] = {"ops": ops, "unit": unit, "impls": impls}

        if not args.skip_parity:
            print(f"\n=== Rust-Parity Re-Measurement ({args.parity_bytes // (1024 * 1024)} MiB input, {args.samples} samples, O2) ===")
            ratios: list[float] = []
            for scenario in ("stream", "buffer", "retained"):
                inp = out_dir / f"{scenario}.in"
                inp.write_bytes(parity_input_bytes(scenario, args.parity_bytes))
                z_exe = out_dir / f"parity_zil_{scenario}"
                r_exe = out_dir / f"parity_rs_{scenario}"
                build_zil(PARITY_ROOT / scenario / "zil" / "main.zil", z_exe)
                build_rs(PARITY_ROOT / scenario / "rust" / "main.rs", r_exe)
                z_out = out_dir / f"{scenario}_z.out"
                r_out = out_dir / f"{scenario}_r.out"
                z_m = measure_parity_bin(z_exe, inp, z_out, args.parity_bytes, args.samples, helper)
                r_m = measure_parity_bin(r_exe, inp, r_out, args.parity_bytes, args.samples, helper)
                if z_m["sha256"] != r_m["sha256"]:
                    raise RuntimeError(f"parity byte mismatch in {scenario}: {z_m['sha256']} != {r_m['sha256']}")
                ratio = float(r_m["median_ms"]) / float(z_m["median_ms"]) if float(z_m["median_ms"]) > 0 else 0.0
                ratios.append(ratio)
                print(
                    f"  {scenario:10s} | ZIL={z_m['median_ms']:7.2f}ms ({z_m['throughput_mib_s']:6.1f} MiB/s, RSS={z_m['peak_rss_mb']:5.2f}MiB, {z_m['binary_bytes']:,}B)"
                    f" | Rust={r_m['median_ms']:7.2f}ms ({r_m['throughput_mib_s']:6.1f} MiB/s, RSS={r_m['peak_rss_mb']:5.2f}MiB, {r_m['binary_bytes']:,}B)"
                    f" | T_Rust/T_ZIL={ratio:.3f}x"
                )
                parity_results[scenario] = {
                    "input_bytes": args.parity_bytes,
                    "zil": z_m,
                    "rust": r_m,
                    "ratio_rust_over_zil": round(ratio, 4),
                }
            geomean = math.exp(sum(math.log(r) for r in ratios) / len(ratios))
            print(f"  Rust-Parity Geomean (T_Rust/T_ZIL): {geomean:.4f}x")
            parity_results["geomean_rust_over_zil"] = round(geomean, 4)

    payload = {
        "suite": "scope-throughput",
        "env": env_info,
        "scope_results": scope_results,
        "parity_results": parity_results,
    }
    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
