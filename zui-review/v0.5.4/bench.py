"""ZUI v0.5.4 K2 CPU 微基准与峰值回落统计脚本（在临时目录编译运行）。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import argparse
import json
import os
import platform
import resource
import subprocess
import sys

HERE = Path(__file__).resolve().parent
KERNEL = HERE / "probes/zui_k2_reactive_proto.zil"
DRIVER = HERE / "bench_main.zil.in"
MARKER = "// ---------------------------------------------------------------------------\n// End-to-End Acceptance Suite"


def percentile(sorted_vals, pct):
    if not sorted_vals:
        return 0.0
    idx = int(round((len(sorted_vals) - 1) * pct))
    return sorted_vals[idx] / 1000.0  # ns -> us


def cpu_model():
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or platform.machine()


def run_bench(zil_bin, label, backend, opt):
    src = KERNEL.read_text()
    if src.count(MARKER) != 1:
        raise ValueError("K2 内核切分标记缺失")
    combined = src.split(MARKER)[0] + DRIVER.read_text()

    with TemporaryDirectory() as work:
        cwd = Path(work)
        zl = cwd / "k2_bench.zil"
        out = cwd / "k2_bench"
        zl.write_text(combined)
        ver = subprocess.run([zil_bin, "version"], cwd=cwd, capture_output=True, text=True, check=True)
        build = subprocess.run(
            [zil_bin, "build", "--backend", backend, "--opt", opt, zl, "-o", out],
            cwd=cwd, capture_output=True, text=True, timeout=120,
        )
        if build.returncode != 0 or not out.is_file():
            raise RuntimeError((label, backend, opt, build.stdout, build.stderr))
        bin_bytes = out.stat().st_size
        # Measure peak RSS of k2_bench ONLY in an isolated child process (excludes `zil build`!)
        rss_helper = (
            "import resource, subprocess, sys; "
            "p = subprocess.run([sys.argv[1]], capture_output=True, text=True, timeout=60); "
            "rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss; "
            "sys.stderr.write(f'RSS_KIB={rss}\\n'); "
            "sys.stdout.write(p.stdout); "
            "sys.exit(p.returncode)"
        )
        proc = subprocess.run([sys.executable, "-c", rss_helper, str(out)], cwd=cwd, capture_output=True, text=True, timeout=60)
        if proc.returncode != 0:
            raise RuntimeError((label, backend, opt, "exit", proc.returncode, proc.stderr))
        bench_rss_kib = 0
        for line in proc.stderr.splitlines():
            if line.startswith("RSS_KIB="):
                bench_rss_kib = int(line.split("=", 1)[1])

    samples = {1: [], 2: [], 3: [], 4: []}
    metrics = {}
    for line in proc.stdout.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        tag, k, v = parts[0], int(parts[1]), int(parts[2])
        if tag == "S":
            samples[k].append(v)
        elif tag == "M":
            metrics[k] = v

    for k in samples:
        samples[k].sort()

    def stats(key):
        arr = samples[key]
        return {
            "samples": len(arr),
            "p50_us": round(percentile(arr, 0.50), 3),
            "p95_us": round(percentile(arr, 0.95), 3),
            "p99_us": round(percentile(arr, 0.99), 3),
        }

    return {
        "compiler_label": label,
        "version": ver.stdout.strip(),
        "backend": backend,
        "opt": opt,
        "binary_bytes": bin_bytes,
        "bench_maxrss_kib": bench_rss_kib,
        "cold_mount_5rows": {
            "elapsed_us": round(samples[1][0] / 1000.0, 3),
            "row_builds": metrics[101],
            "drops": metrics[102],
            "live_nodes": metrics[103],
            "pool_actions": metrics[104],
        },
        "warm_scroll_1row": {
            "warmup": 200,
            **stats(2),
            "builds": metrics[201],
            "drops": metrics[202],
            "visited_rows": metrics[203],
        },
        "single_row_reactive_update": {
            "warmup": 200,
            **stats(3),
            "calc_runs": metrics[301],
            "attr_publishes": metrics[302],
            "keysel_notifies": metrics[303],
        },
        "candidate_rollback_reuse2_fail5th": {
            "warmup": 100,
            **stats(4),
            "rollbacks": metrics[401],
            "builds": metrics[402],
            "drops": metrics[403],
        },
        "peak_spike_5_to_64_to_5": {
            "at_peak_64": {
                "live_nodes": metrics[501],
                "pool_actions": metrics[502],
                "live_dep_edges": metrics[503],
                "retained_node_slots": metrics[504],
                "retained_action_slots": metrics[505],
                "retained_dep_slots": metrics[506],
            },
            "after_shrink_5": {
                "live_nodes": metrics[511],
                "pool_actions": metrics[512],
                "live_dep_edges": metrics[513],
                "retained_node_slots": metrics[514],
                "retained_action_slots": metrics[515],
                "retained_dep_slots": metrics[516],
            },
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil", default=os.environ.get("ZIL", "zil"))
    parser.add_argument("--label", default="release-fd29a73")
    parser.add_argument("--opt", default="O2", choices=["O0", "O2"])
    args = parser.parse_args()
    out = {
        "host": {
            "cpu": cpu_model(),
            "cpus": os.cpu_count(),
            "os": f"{platform.system()} {platform.release()}",
            "arch": platform.machine(),
        },
        "scope_note": "CPU-only K2 kernel microbenchmark (10,000-row Vec dataset, no layout/text/GPU/OS windowing); not extrapolatable to 120 Hz GPU or 1M-row end-to-end.",
        "runs": [
            run_bench(args.zil, args.label, "llvm-api", args.opt),
            run_bench(args.zil, args.label, "clang", args.opt),
        ],
    }
    print(json.dumps(out, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    sys.exit(main())
