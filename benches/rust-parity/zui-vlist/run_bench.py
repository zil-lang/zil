#!/usr/bin/env python3
"""Reproducible ZIL (-O2) vs Rust (-O) ZUI Virtual List + Async Search benchmark runner.

Compiles both `zil_zui_vlist_bench.zil` and `rust_zui_vlist.rs` into a temporary
directory, verifies 100% assertion parity in `--smoke` mode, measures cold compile
time, binary sizes (unstripped & stripped), source LOC / concurrency primitive counts,
and runs `--bench <rounds>` across multiple runs (reporting the median).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

BENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCH_DIR.parents[2]
ZIL_SOURCE = BENCH_DIR / "zil_zui_vlist_bench.zil"
RUST_SOURCE = BENCH_DIR / "rust_zui_vlist.rs"


def build_env() -> dict[str, str]:
    env = os.environ.copy()
    llvm_prefix = Path.home() / ".cache" / "zil-llvm" / "23.1.4"
    if llvm_prefix.is_dir():
        llvm_lib = str(llvm_prefix / "lib")
        llvm_bin = str(llvm_prefix / "bin")
        env.setdefault("ZIL_CLANG", str(llvm_prefix / "bin" / "clang"))
        env.setdefault("ZIL_LLVM_LIB_DIR", llvm_lib)
        ld = env.get("LD_LIBRARY_PATH", "")
        if llvm_lib not in ld.split(":"):
            env["LD_LIBRARY_PATH"] = f"{llvm_lib}:{ld}" if ld else llvm_lib
        path_val = env.get("PATH", "")
        if llvm_bin not in path_val.split(":"):
            env["PATH"] = f"{llvm_bin}:{path_val}" if path_val else llvm_bin
    env.setdefault("CARGO_BUILD_JOBS", "1")
    return env


def resolve_zil_bin(explicit: str | None, env: dict[str, str]) -> Path:
    if explicit:
        candidate = Path(explicit).expanduser().resolve()
        if not candidate.is_file():
            raise FileNotFoundError(f"--zil-bin not found: {candidate}")
        return candidate

    candidates: list[Path] = []
    if env.get("CARGO_TARGET_DIR"):
        td = Path(env["CARGO_TARGET_DIR"])
        candidates.extend([td / "release" / "zil", td / "debug" / "zil"])
    candidates.extend([
        REPO_ROOT / "target" / "release" / "zil",
        REPO_ROOT / "target" / "debug" / "zil",
    ])
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand

    # Build zil-cli if no prebuilt binary was found.
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "zil-cli", "--features", "llvm-api"],
        cwd=REPO_ROOT,
        env=env,
        check=True,
    )
    target_dir = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else REPO_ROOT / "target"
    built = target_dir / "debug" / "zil"
    if not built.is_file():
        raise FileNotFoundError(f"built zil binary not found at {built}")
    return built


def strip_comments_and_strings(text: str) -> str:
    out_lines: list[str] = []
    for line in text.splitlines():
        code = line.split("//", 1)[0]
        code = re.sub(r'"(?:\\.|[^"\\])*"', '""', code)
        out_lines.append(code)
    return "\n".join(out_lines)


def count_source_metrics(path: Path, lang: str) -> dict[str, Any]:
    raw = path.read_text(encoding="utf-8")
    total_lines = len(raw.splitlines())
    code_lines = sum(
        1 for ln in raw.splitlines()
        if ln.strip() and not ln.strip().startswith("//")
    )
    cleaned = strip_comments_and_strings(raw)

    if lang == "rust":
        primitives = {
            "Arc": len(re.findall(r"\bArc\b", cleaned)),
            "Mutex": len(re.findall(r"\bMutex\b", cleaned)),
            "mpsc": len(re.findall(r"\bmpsc\b", cleaned)),
            "Atomic": len(re.findall(r"\bAtomic(?:Bool|I32|I64|U64|Usize|Isize)\b", cleaned)),
            "thread_spawn": len(re.findall(r"\bthread::spawn\b", cleaned)),
            "JoinHandle": len(re.findall(r"\bJoinHandle\b", cleaned)),
            "Box_dyn": len(re.findall(r"\bBox\s*<\s*dyn\b", cleaned)),
            "Cell": len(re.findall(r"\bCell\b", cleaned)),
        }
        sync_total = (
            primitives["Arc"]
            + primitives["Mutex"]
            + primitives["mpsc"]
            + primitives["Atomic"]
            + primitives["thread_spawn"]
            + primitives["JoinHandle"]
        )
    else:
        primitives = {
            "scope_blocks": len(re.findall(r"\b(?:app|w|search_loop|bench_search|upd|rem|chk|rd|ht|snap)\s*:", cleaned)),
            "go_scope": len(re.findall(r"\bgo@[A-Za-z_][A-Za-z0-9_]*", cleaned)),
            "Chan": len(re.findall(r"\bChan\b", cleaned)),
            "select": len(re.findall(r"\bselect\s*\{", cleaned)),
            "Atomic": len(re.findall(r"\bAtomic(?:I32|I64|U64|Bool)\b", cleaned)),
            "dyn_scope": len(re.findall(r"\bdyn\s+(?:Widget|Fn\^)", cleaned)),
            "Cell": len(re.findall(r"\bCell\b", cleaned)),
        }
        sync_total = (
            primitives["go_scope"]
            + primitives["Chan"]
            + primitives["select"]
            + primitives["Atomic"]
        )

    return {
        "total_lines": total_lines,
        "code_loc": code_lines,
        "sync_primitive_mentions": sync_total,
        "primitives": primitives,
    }


def run_with_rusage(cmd: list[str], env: dict[str, str], cwd: Path) -> tuple[int, str, str, float, int]:
    """Executes cmd and returns (exit_code, stdout, stderr, wall_ms, max_rss_kb)."""
    t0 = time.perf_counter_ns()
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdout is not None and proc.stderr is not None
    out_bytes = proc.stdout.read()
    err_bytes = proc.stderr.read()
    proc.stdout.close()
    proc.stderr.close()
    _, status, rusage = os.wait4(proc.pid, 0)
    wall_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
    if os.WIFEXITED(status):
        exit_code = os.WEXITSTATUS(status)
    elif os.WIFSIGNALED(status):
        exit_code = -os.WTERMSIG(status)
    else:
        exit_code = 1
    # On Linux, rusage.ru_maxrss is in KiB.
    max_rss_kb = int(rusage.ru_maxrss)
    return (
        exit_code,
        out_bytes.decode("utf-8", errors="replace"),
        err_bytes.decode("utf-8", errors="replace"),
        wall_ms,
        max_rss_kb,
    )


def parse_kv(output: str) -> dict[str, Any]:
    parsed: dict[str, Any] = {}
    for line in output.splitlines():
        line = line.strip()
        if "=" not in line:
            continue
        k, v = line.split("=", 1)
        if re.fullmatch(r"-?[0-9]+", v):
            parsed[k] = int(v)
        else:
            parsed[k] = v
    return parsed


def compile_binary(cmd: list[str], out_bin: Path, env: dict[str, str]) -> dict[str, Any]:
    code, stdout, stderr, compile_ms, _ = run_with_rusage(cmd, env, REPO_ROOT)
    if code != 0:
        raise RuntimeError(
            f"Compile failed (exit {code}): {' '.join(cmd)}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    unstripped_bytes = out_bin.stat().st_size
    stripped_bin = out_bin.with_name(out_bin.name + "_stripped")
    shutil.copy2(out_bin, stripped_bin)
    strip_tool = shutil.which("strip")
    if strip_tool:
        subprocess.run([strip_tool, str(stripped_bin)], check=True)
        stripped_bytes = stripped_bin.stat().st_size
    else:
        stripped_bytes = unstripped_bytes
    return {
        "compile_ms": round(compile_ms, 2),
        "unstripped_bytes": unstripped_bytes,
        "stripped_bytes": stripped_bytes,
    }


def run_smoke(binary: Path, label: str, env: dict[str, str]) -> dict[str, Any]:
    code, stdout, stderr, wall_ms, ru_maxrss_kb = run_with_rusage(
        [str(binary), "--smoke"], env, REPO_ROOT
    )
    if code != 0:
        raise RuntimeError(
            f"{label} --smoke failed (exit {code})\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    kv = parse_kv(stdout)
    if kv.get("status") != "ok":
        raise RuntimeError(f"{label} --smoke missing status=ok: {stdout}")
    if kv.get("rows_created") != kv.get("rows_destroyed"):
        raise RuntimeError(f"{label} --smoke leaked rows: {kv}")
    if kv.get("tasks_started") != 5 or kv.get("tasks_finished") != 5:
        raise RuntimeError(f"{label} --smoke task count mismatch: {kv}")
    if int(kv.get("tasks_cancelled", 0)) < 2:
        raise RuntimeError(f"{label} --smoke cancelled count too low: {kv}")
    if int(kv.get("stale_batches_discarded", 0)) < 1:
        raise RuntimeError(f"{label} --smoke stale discard missing: {kv}")
    kv["wall_ms"] = round(wall_ms, 2)
    kv["wait4_rss_kb"] = ru_maxrss_kb
    return kv


def run_bench_series(
    binary: Path, label: str, rounds: int, runs: int, env: dict[str, str]
) -> dict[str, Any]:
    samples: list[dict[str, Any]] = []
    for idx in range(runs):
        code, stdout, stderr, wall_ms, ru_maxrss_kb = run_with_rusage(
            [str(binary), "--bench", str(rounds)], env, REPO_ROOT
        )
        if code != 0:
            raise RuntimeError(
                f"{label} --bench {rounds} run {idx + 1} failed (exit {code})\nstdout:\n{stdout}\nstderr:\n{stderr}"
            )
        kv = parse_kv(stdout)
        if kv.get("status") != "ok":
            raise RuntimeError(f"{label} --bench missing status=ok: {stdout}")
        if kv.get("rows_created") != kv.get("rows_destroyed"):
            raise RuntimeError(f"{label} --bench leaked rows: {kv}")
        if kv.get("tasks_started") != rounds or kv.get("tasks_finished") != rounds:
            raise RuntimeError(f"{label} --bench task count mismatch: {kv}")
        kv["wall_us"] = int(round(wall_ms * 1000.0))
        kv["wait4_rss_kb"] = ru_maxrss_kb
        samples.append(kv)

    def med(key: str) -> float:
        return float(statistics.median([s[key] for s in samples]))

    return {
        "runs": runs,
        "rounds": rounds,
        "scroll_ops": samples[0]["scroll_ops"],
        "rows_created": samples[0]["rows_created"],
        "rows_destroyed": samples[0]["rows_destroyed"],
        "tasks_started": samples[0]["tasks_started"],
        "tasks_finished": samples[0]["tasks_finished"],
        "tasks_cancelled": samples[0]["tasks_cancelled"],
        "checksum": samples[0]["checksum"],
        "median_elapsed_us": int(round(med("elapsed_us"))),
        "median_wall_us": int(round(med("wall_us"))),
        "median_scroll_sync_ns_per_op": int(round(med("scroll_sync_ns_per_op"))),
        "median_search_10k_us": int(round(med("search_10k_us"))),
        "median_wait4_rss_kb": int(round(med("wait4_rss_kb"))),
        "median_vmhwm_kb": int(round(med("peak_rss_kb"))),
        "samples": samples,
    }


def fmt_ratio(zil_val: float, rust_val: float) -> str:
    if rust_val == 0:
        return "n/a"
    return f"{zil_val / rust_val:.2f}x"


def format_markdown(summary: dict[str, Any]) -> str:
    z = summary["zil"]
    r = summary["rust"]
    zb = z["bench"]
    rb = r["bench"]
    zs = z["source"]
    rs = r["source"]
    zc = z["compile"]
    rc = r["compile"]

    lines = [
        f"## ZIL (`--opt O2`) vs Rust (`rustc -O`) — ZUI Virtual List + Async Search Parity ({zb['rounds']} rounds, median of {zb['runs']} runs)",
        "",
        "| Metric | ZIL (`--opt O2`) | Rust (`rustc -O`) | ZIL / Rust |",
        "| --- | ---: | ---: | ---: |",
        f"| Smoke scenario (`--smoke`) | PASS (`{z['smoke']['rows_created']}/{z['smoke']['rows_destroyed']}` rows, `{z['smoke']['tasks_cancelled']}` cancelled) | PASS (`{r['smoke']['rows_created']}/{r['smoke']['rows_destroyed']}` rows, `{r['smoke']['tasks_cancelled']}` cancelled) | 100% parity |",
        f"| Bench checksum (`--bench {zb['rounds']}`) | `{zb['checksum']}` | `{rb['checksum']}` | exact match |",
        f"| Cold compile time (ms) | {zc['compile_ms']:.1f} ms | {rc['compile_ms']:.1f} ms | {fmt_ratio(zc['compile_ms'], rc['compile_ms'])} |",
        f"| Binary size (unstripped) | {zc['unstripped_bytes']:,} B ({zc['unstripped_bytes']/1024:.1f} KiB) | {rc['unstripped_bytes']:,} B ({rc['unstripped_bytes']/1024:.1f} KiB) | {fmt_ratio(zc['unstripped_bytes'], rc['unstripped_bytes'])} |",
        f"| Binary size (stripped) | {zc['stripped_bytes']:,} B ({zc['stripped_bytes']/1024:.1f} KiB) | {rc['stripped_bytes']:,} B ({rc['stripped_bytes']/1024:.1f} KiB) | {fmt_ratio(zc['stripped_bytes'], rc['stripped_bytes'])} |",
        f"| Bench total elapsed (internal) | {zb['median_elapsed_us']:,} us ({zb['median_elapsed_us']/1000:.2f} ms) | {rb['median_elapsed_us']:,} us ({rb['median_elapsed_us']/1000:.2f} ms) | {fmt_ratio(zb['median_elapsed_us'], rb['median_elapsed_us'])} |",
        f"| Bench wall-clock (process) | {zb['median_wall_us']:,} us ({zb['median_wall_us']/1000:.2f} ms) | {rb['median_wall_us']:,} us ({rb['median_wall_us']/1000:.2f} ms) | {fmt_ratio(zb['median_wall_us'], rb['median_wall_us'])} |",
        f"| Scroll / resize / hit-test sync | {zb['median_scroll_sync_ns_per_op']:,} ns/op | {rb['median_scroll_sync_ns_per_op']:,} ns/op | {fmt_ratio(zb['median_scroll_sync_ns_per_op'], rb['median_scroll_sync_ns_per_op'])} |",
        f"| 10k chunked async search | {zb['median_search_10k_us']:,} us/search | {rb['median_search_10k_us']:,} us/search | {fmt_ratio(zb['median_search_10k_us'], rb['median_search_10k_us'])} |",
        f"| Peak RSS (`/proc/self/status` VmHWM) | {zb['median_vmhwm_kb']:,} KiB | {rb['median_vmhwm_kb']:,} KiB | {fmt_ratio(zb['median_vmhwm_kb'], rb['median_vmhwm_kb'])} |",
        f"| Source LOC (code / total) | {zs['code_loc']} / {zs['total_lines']} | {rs['code_loc']} / {rs['total_lines']} | {fmt_ratio(zs['code_loc'], rs['code_loc'])} |",
        f"| Concurrency/sync primitive mentions | {zs['sync_primitive_mentions']} (`go@`={zs['primitives']['go_scope']}, `Chan`={zs['primitives']['Chan']}, `select`={zs['primitives']['select']}, `Atomic`={zs['primitives']['Atomic']}) | {rs['sync_primitive_mentions']} (`Arc`={rs['primitives']['Arc']}, `mpsc`={rs['primitives']['mpsc']}, `Atomic`={rs['primitives']['Atomic']}, `spawn`={rs['primitives']['thread_spawn']}, `JoinHandle`={rs['primitives']['JoinHandle']}) | {fmt_ratio(zs['sync_primitive_mentions'], rs['sync_primitive_mentions'])} |",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil-bin", help="Path to compiled `zil` CLI executable")
    parser.add_argument("--rounds", type=int, default=50, help="Benchmark rounds per run (default: 50)")
    parser.add_argument("--runs", type=int, default=5, help="Number of timed runs for median (default: 5)")
    parser.add_argument("--json-only", action="store_true", help="Print only JSON summary to stdout")
    args = parser.parse_args(argv)

    env = build_env()
    zil_bin = resolve_zil_bin(args.zil_bin, env)

    rustc_ver = subprocess.check_output(["rustc", "--version"], env=env, text=True).strip()
    zil_ver = subprocess.check_output([str(zil_bin), "version"], env=env, text=True).strip()

    with tempfile.TemporaryDirectory(prefix="zui_vlist_bench_") as tmpdir:
        tmp = Path(tmpdir)
        zil_exe = tmp / "zil_zui_vlist_bench"
        rust_exe = tmp / "rust_zui_vlist"

        zil_compile = compile_binary(
            [str(zil_bin), "build", "--opt", "O2", str(ZIL_SOURCE), "-o", str(zil_exe)],
            zil_exe,
            env,
        )
        rust_compile = compile_binary(
            ["rustc", "-O", str(RUST_SOURCE), "-o", str(rust_exe)],
            rust_exe,
            env,
        )

        zil_smoke = run_smoke(zil_exe, "ZIL", env)
        rust_smoke = run_smoke(rust_exe, "Rust", env)
        if zil_smoke["rows_created"] != rust_smoke["rows_created"]:
            raise RuntimeError(
                f"Smoke row creation mismatch: ZIL={zil_smoke['rows_created']} vs Rust={rust_smoke['rows_created']}"
            )

        zil_bench = run_bench_series(zil_exe, "ZIL", args.rounds, args.runs, env)
        rust_bench = run_bench_series(rust_exe, "Rust", args.rounds, args.runs, env)

        if zil_bench["checksum"] != rust_bench["checksum"]:
            raise RuntimeError(
                f"Bench checksum mismatch: ZIL={zil_bench['checksum']} vs Rust={rust_bench['checksum']}"
            )
        if zil_bench["rows_created"] != rust_bench["rows_created"]:
            raise RuntimeError(
                f"Bench rows_created mismatch: ZIL={zil_bench['rows_created']} vs Rust={rust_bench['rows_created']}"
            )

    summary = {
        "toolchain": {
            "zil_version": zil_ver,
            "zil_bin": str(zil_bin),
            "rustc_version": rustc_ver,
        },
        "zil": {
            "source": count_source_metrics(ZIL_SOURCE, "zil"),
            "compile": zil_compile,
            "smoke": zil_smoke,
            "bench": zil_bench,
        },
        "rust": {
            "source": count_source_metrics(RUST_SOURCE, "rust"),
            "compile": rust_compile,
            "smoke": rust_smoke,
            "bench": rust_bench,
        },
    }

    if args.json_only:
        print(json.dumps(summary, indent=2))
    else:
        print(format_markdown(summary))
        print("\n```json")
        print(json.dumps(summary, indent=2))
        print("```")
    return 0


if __name__ == "__main__":
    sys.exit(main())
