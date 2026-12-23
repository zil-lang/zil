#!/usr/bin/env python3
"""Reproducible 4-way ZUI Virtual List + Async Search parity benchmark runner.

Compiles and compares four implementations of the exact same workload:
1. Legacy ZIL (`zil_zui_vlist_bench.zil`, `Chan + Atomic + Cell`, `zil build --opt O2`)
2. Serial ZIL (`zil_zui_vlist_serial_bench.zil`, `serial @w {}` + `(dyn Fn^)@w`, `zil build --opt O2`)
3. Rust (`rust_zui_vlist.rs --worker-mode spawn`, zero-dependency pure `std`, per-search `thread::spawn`, `rustc -O`)
4. Rust Persistent (`rust_zui_vlist.rs --worker-mode persistent`, zero-dependency pure `std`, single persistent worker thread + `mpsc` request queue, `rustc -O`)

Verifies 100% assertion parity in `--smoke` mode, validates EVERY individual
sample across all runs and all 4 implementations in `--bench <rounds>` mode
(checksum, row lifecycle, task lifecycle, op counts, and event-dispatch to
logical-render P50/P95 latencies), and optionally writes the full raw results to
`--json-out PATH`.
"""

from __future__ import annotations

import argparse
import json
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
from typing import Any

BENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCH_DIR.parents[2]
ZIL_LEGACY_SOURCE = BENCH_DIR / "zil_zui_vlist_bench.zil"
ZIL_SERIAL_SOURCE = BENCH_DIR / "zil_zui_vlist_serial_bench.zil"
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


def detect_zil_build_profile(zil_bin: Path) -> str:
    parts = [p.lower() for p in zil_bin.parts]
    if "release" in parts:
        return "release"
    if "debug" in parts:
        return "debug"
    return "unknown"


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

    # Build release zil-cli if no prebuilt binary was found so cold compile timing is fair.
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", "zil-cli", "--features", "llvm-api"],
        cwd=REPO_ROOT,
        env=env,
        check=True,
    )
    target_dir = Path(env["CARGO_TARGET_DIR"]) if env.get("CARGO_TARGET_DIR") else REPO_ROOT / "target"
    built = target_dir / "release" / "zil"
    if not built.is_file():
        raise FileNotFoundError(f"built zil binary not found at {built}")
    return built


def read_cpu_model() -> str:
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.is_file():
        for line in cpuinfo.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.lower().startswith("model name"):
                _, _, val = line.partition(":")
                if val.strip():
                    return val.strip()
    return platform.processor() or "unknown"


def read_git_head() -> str:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, text=True
        ).strip()
    except subprocess.SubprocessError:
        return "unknown"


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
            "scope_blocks": len(
                re.findall(r"\b(?:app|w|search_loop|bench_search|upd|rem|chk|rd|ht|snap)\s*:", cleaned)
            ),
            "serial_blocks": len(re.findall(r"\bserial\s+@[A-Za-z_][A-Za-z0-9_]*", cleaned)),
            "go_scope": len(re.findall(r"\bgo@[A-Za-z_][A-Za-z0-9_]*", cleaned)),
            "Chan": len(re.findall(r"\bChan\b", cleaned)),
            "select": len(re.findall(r"\bselect\s*\{", cleaned)),
            "Atomic": len(re.findall(r"\bAtomic(?:I32|I64|U64|Bool)\b", cleaned)),
            "atomic_ops": len(re.findall(r"\batomic_[A-Za-z0-9_]+\b", cleaned)),
            "dyn_scope": len(re.findall(r"\bdyn\s+(?:Widget|Fn\^)", cleaned)),
            "Cell": len(re.findall(r"\bCell\b", cleaned)),
        }
        sync_total = (
            primitives["serial_blocks"]
            + primitives["go_scope"]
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


def validate_samples(
    impl_name: str,
    samples: list[dict[str, Any]],
    expected_checksum: int,
    expected_rounds: int,
    expected_ops: int,
    expected_runs: int | None = None,
    expected_rows_created: int | None = None,
) -> None:
    """Validates EVERY sample of an implementation against strict invariants."""
    if not samples:
        raise ValueError(f"{impl_name}: samples list must be non-empty")
    if expected_runs is not None and len(samples) != expected_runs:
        raise ValueError(
            f"{impl_name}: expected {expected_runs} samples, got {len(samples)}"
        )

    for idx, sample in enumerate(samples):
        tag = f"{impl_name}[sample {idx}]"
        if "status" in sample and sample["status"] != "ok":
            raise ValueError(f"{tag}: status must be 'ok', got {sample['status']!r}")

        if "checksum" not in sample or sample["checksum"] != expected_checksum:
            raise ValueError(
                f"{tag}: checksum mismatch (got {sample.get('checksum')!r}, expected {expected_checksum!r})"
            )

        rows_created = sample.get("rows_created")
        rows_destroyed = sample.get("rows_destroyed")
        if not isinstance(rows_created, int) or not isinstance(rows_destroyed, int):
            raise ValueError(f"{tag}: missing integer rows_created/rows_destroyed")
        if rows_created <= 0:
            raise ValueError(f"{tag}: rows_created must be > 0, got {rows_created}")
        if rows_created != rows_destroyed:
            raise ValueError(
                f"{tag}: leaked rows (rows_created={rows_created}, rows_destroyed={rows_destroyed})"
            )
        if expected_rows_created is not None and rows_created != expected_rows_created:
            raise ValueError(
                f"{tag}: rows_created mismatch (got {rows_created}, expected {expected_rows_created})"
            )

        tasks_started = sample.get("tasks_started")
        tasks_finished = sample.get("tasks_finished")
        if not isinstance(tasks_started, int) or not isinstance(tasks_finished, int):
            raise ValueError(f"{tag}: missing integer tasks_started/tasks_finished")
        if tasks_started != tasks_finished or tasks_started != expected_rounds:
            raise ValueError(
                f"{tag}: task lifecycle mismatch (started={tasks_started}, finished={tasks_finished}, expected={expected_rounds})"
            )

        ops = sample.get("ops")
        if ops != expected_ops:
            raise ValueError(f"{tag}: ops mismatch (got {ops!r}, expected {expected_ops!r})")

        p50_us = sample.get("input_to_paint_p50_us")
        p95_us = sample.get("input_to_paint_p95_us")
        if not isinstance(p50_us, (int, float)) or not isinstance(p95_us, (int, float)):
            raise ValueError(f"{tag}: missing numeric input_to_paint_p50_us/p95_us")
        if p50_us < 0:
            raise ValueError(f"{tag}: input_to_paint_p50_us must be >= 0, got {p50_us}")
        if p95_us < p50_us:
            raise ValueError(
                f"{tag}: input_to_paint_p95_us ({p95_us}) < input_to_paint_p50_us ({p50_us})"
            )

        if "input_to_paint_p50_ns" in sample or "input_to_paint_p95_ns" in sample:
            p50_ns = sample.get("input_to_paint_p50_ns")
            p95_ns = sample.get("input_to_paint_p95_ns")
            if not isinstance(p50_ns, int) or not isinstance(p95_ns, int):
                raise ValueError(f"{tag}: input_to_paint_*_ns must be integers")
            if p50_ns < 0 or p95_ns < p50_ns:
                raise ValueError(
                    f"{tag}: invalid nanosecond percentiles (p50={p50_ns}, p95={p95_ns})"
                )


def validate_cross_parity(
    impl_samples: dict[str, list[dict[str, Any]]],
    expected_rounds: int,
    expected_runs: int,
    expected_ops: int | None = None,
) -> tuple[int, int, int]:
    """Validates every sample of every implementation and asserts exact cross-impl parity."""
    if len(impl_samples) < 2:
        raise ValueError("validate_cross_parity requires at least 2 implementations")

    first_name = next(iter(impl_samples))
    first_list = impl_samples[first_name]
    if not first_list:
        raise ValueError(f"{first_name}: samples list must be non-empty")

    ref_sample = first_list[0]
    if "checksum" not in ref_sample or "rows_created" not in ref_sample or "ops" not in ref_sample:
        raise ValueError(f"{first_name}[sample 0]: missing reference checksum/rows_created/ops")

    ref_checksum = int(ref_sample["checksum"])
    ref_rows_created = int(ref_sample["rows_created"])
    ref_ops = int(expected_ops) if expected_ops is not None else int(ref_sample["ops"])

    for impl_name, samples in impl_samples.items():
        validate_samples(
            impl_name=impl_name,
            samples=samples,
            expected_checksum=ref_checksum,
            expected_rounds=expected_rounds,
            expected_ops=ref_ops,
            expected_runs=expected_runs,
            expected_rows_created=ref_rows_created,
        )

    return ref_checksum, ref_ops, ref_rows_created


def run_self_tests() -> int:
    """Runs deterministic unit tests for per-sample and cross-implementation validation."""
    def make_sample(
        checksum: int = 293973952,
        rows_created: int = 6016,
        rows_destroyed: int = 6016,
        tasks_started: int = 50,
        tasks_finished: int = 50,
        ops: int = 1000,
        p50_ns: int = 1450,
        p95_ns: int = 1850,
    ) -> dict[str, Any]:
        return {
            "status": "ok",
            "rounds": 50,
            "checksum": checksum,
            "rows_created": rows_created,
            "rows_destroyed": rows_destroyed,
            "tasks_started": tasks_started,
            "tasks_finished": tasks_finished,
            "ops": ops,
            "scroll_ops": ops,
            "input_to_paint_p50_ns": p50_ns,
            "input_to_paint_p95_ns": p95_ns,
            "input_to_paint_p50_us": round(p50_ns / 1000.0, 3),
            "input_to_paint_p95_us": round(p95_ns / 1000.0, 3),
        }

    def expect_fail(case_name: str, fn: Any) -> None:
        try:
            fn()
        except (AssertionError, ValueError) as exc:
            print(f"PASS [rejected as expected] {case_name}: {exc}")
            return
        raise AssertionError(f"FAIL [should have failed] {case_name}")

    # 1. Poisoned checksum on samples 1..4 (only sample 0 matches) -> MUST fail!
    poisoned_checksum = {
        "zil_legacy": [make_sample(checksum=293973952) for _ in range(5)],
        "zil_serial": [make_sample(checksum=293973952) for _ in range(5)],
        "rust": [make_sample(checksum=c) for c in [293973952, 0, 0, 0, 0]],
        "rust_persistent": [make_sample(checksum=293973952) for _ in range(5)],
    }
    expect_fail(
        "poisoned checksum [293973952, 0, 0, 0, 0] in Rust",
        lambda: validate_cross_parity(poisoned_checksum, expected_rounds=50, expected_runs=5, expected_ops=1000),
    )

    # 1b. Poisoned checksum on rust_persistent sample 4 -> MUST fail!
    poisoned_persistent = {
        "zil_legacy": [make_sample(checksum=293973952) for _ in range(5)],
        "zil_serial": [make_sample(checksum=293973952) for _ in range(5)],
        "rust": [make_sample(checksum=293973952) for _ in range(5)],
        "rust_persistent": [make_sample(checksum=c) for c in [293973952, 293973952, 293973952, 293973952, 12345]],
    }
    expect_fail(
        "poisoned checksum on sample 4 in rust_persistent",
        lambda: validate_cross_parity(poisoned_persistent, expected_rounds=50, expected_runs=5, expected_ops=1000),
    )

    # 2. Mismatched rows_created != rows_destroyed on sample 3 -> MUST fail!
    leaked_rows = [make_sample() for _ in range(5)]
    leaked_rows[3]["rows_destroyed"] = 6015
    expect_fail(
        "mismatched rows_created != rows_destroyed on sample 3",
        lambda: validate_samples(
            "zil_serial",
            leaked_rows,
            expected_checksum=293973952,
            expected_rounds=50,
            expected_ops=1000,
            expected_runs=5,
            expected_rows_created=6016,
        ),
    )

    # 3. Mismatched ops on sample 4 -> MUST fail!
    bad_ops = [make_sample() for _ in range(5)]
    bad_ops[4]["ops"] = 999
    expect_fail(
        "mismatched ops on sample 4",
        lambda: validate_samples(
            "zil_legacy",
            bad_ops,
            expected_checksum=293973952,
            expected_rounds=50,
            expected_ops=1000,
            expected_runs=5,
            expected_rows_created=6016,
        ),
    )

    # 4. Inverted latency percentiles (p95 < p50) on sample 2 -> MUST fail!
    bad_latency = [make_sample() for _ in range(5)]
    bad_latency[2]["input_to_paint_p50_us"] = 2.5
    bad_latency[2]["input_to_paint_p95_us"] = 1.9
    expect_fail(
        "inverted p95 < p50 on sample 2",
        lambda: validate_samples(
            "rust",
            bad_latency,
            expected_checksum=293973952,
            expected_rounds=50,
            expected_ops=1000,
            expected_runs=5,
            expected_rows_created=6016,
        ),
    )

    # 5. Mismatched task count on sample 1 -> MUST fail!
    bad_tasks = [make_sample() for _ in range(5)]
    bad_tasks[1]["tasks_finished"] = 49
    expect_fail(
        "mismatched tasks_started != tasks_finished on sample 1",
        lambda: validate_samples(
            "rust_persistent",
            bad_tasks,
            expected_checksum=293973952,
            expected_rounds=50,
            expected_ops=1000,
            expected_runs=5,
            expected_rows_created=6016,
        ),
    )

    # 6. Wrong sample count -> MUST fail!
    short_samples = [make_sample() for _ in range(4)]
    expect_fail(
        "wrong sample count (4 != 5)",
        lambda: validate_samples(
            "zil_legacy",
            short_samples,
            expected_checksum=293973952,
            expected_rounds=50,
            expected_ops=1000,
            expected_runs=5,
            expected_rows_created=6016,
        ),
    )

    # 7. Clean 5/5 matching samples across all 4 implementations -> MUST pass!
    clean_four_way = {
        "zil_legacy": [make_sample(p50_ns=1120, p95_ns=1400) for _ in range(5)],
        "zil_serial": [make_sample(p50_ns=1010, p95_ns=1210) for _ in range(5)],
        "rust": [make_sample(p50_ns=1100, p95_ns=1360) for _ in range(5)],
        "rust_persistent": [make_sample(p50_ns=1090, p95_ns=1350) for _ in range(5)],
    }
    chk, ops, rows = validate_cross_parity(
        clean_four_way, expected_rounds=50, expected_runs=5, expected_ops=1000
    )
    assert chk == 293973952 and ops == 1000 and rows == 6016
    print("PASS [accepted as expected] clean 5/5 matching samples across all 4 implementations")
    print("ALL SELF-TESTS PASSED")
    return 0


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


def run_smoke(
    binary: Path, label: str, env: dict[str, str], extra_args: list[str] | None = None
) -> dict[str, Any]:
    cmd = [str(binary), "--smoke"]
    if extra_args:
        cmd.extend(extra_args)
    code, stdout, stderr, wall_ms, ru_maxrss_kb = run_with_rusage(cmd, env, REPO_ROOT)
    if code != 0:
        raise RuntimeError(
            f"{label} --smoke failed (exit {code})\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    kv = parse_kv(stdout)
    if kv.get("status") != "ok":
        raise RuntimeError(f"{label} --smoke missing status=ok: {stdout}")
    if kv.get("rows_created") != kv.get("rows_destroyed") or int(kv.get("rows_created", 0)) <= 0:
        raise RuntimeError(f"{label} --smoke leaked or zero rows: {kv}")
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
    binary: Path,
    label: str,
    rounds: int,
    runs: int,
    env: dict[str, str],
    extra_args: list[str] | None = None,
) -> dict[str, Any]:
    samples: list[dict[str, Any]] = []
    for idx in range(runs):
        cmd = [str(binary), "--bench", str(rounds)]
        if extra_args:
            cmd.extend(extra_args)
        code, stdout, stderr, wall_ms, ru_maxrss_kb = run_with_rusage(cmd, env, REPO_ROOT)
        if code != 0:
            raise RuntimeError(
                f"{label} --bench {rounds} run {idx + 1} failed (exit {code})\nstdout:\n{stdout}\nstderr:\n{stderr}"
            )
        kv = parse_kv(stdout)
        if "ops" not in kv and "scroll_ops" in kv:
            kv["ops"] = kv["scroll_ops"]
        if "input_to_paint_p50_ns" not in kv or "input_to_paint_p95_ns" not in kv:
            raise RuntimeError(f"{label} --bench missing input_to_paint_p50_ns/p95_ns: {stdout}")
        kv["input_to_paint_p50_us"] = round(kv["input_to_paint_p50_ns"] / 1000.0, 3)
        kv["input_to_paint_p95_us"] = round(kv["input_to_paint_p95_ns"] / 1000.0, 3)
        kv["wall_us"] = int(round(wall_ms * 1000.0))
        kv["wait4_rss_kb"] = ru_maxrss_kb
        samples.append(kv)

    def med(key: str) -> float:
        return float(statistics.median([s[key] for s in samples]))

    return {
        "runs": runs,
        "rounds": rounds,
        "ops": samples[0]["ops"],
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
        "median_input_to_paint_p50_ns": int(round(med("input_to_paint_p50_ns"))),
        "median_input_to_paint_p95_ns": int(round(med("input_to_paint_p95_ns"))),
        "median_input_to_paint_p50_us": round(med("input_to_paint_p50_us"), 3),
        "median_input_to_paint_p95_us": round(med("input_to_paint_p95_us"), 3),
        "median_search_10k_us": int(round(med("search_10k_us"))),
        "median_wait4_rss_kb": int(round(med("wait4_rss_kb"))),
        "median_vmhwm_kb": int(round(med("peak_rss_kb"))),
        "samples": samples,
    }


def fmt_ratio(num: float, den: float) -> str:
    if den == 0:
        return "n/a"
    return f"{num / den:.2f}x"


def format_markdown(summary: dict[str, Any]) -> str:
    env_info = summary["environment"]
    zl = summary["zil_legacy"]
    zs = summary["zil_serial"]
    r = summary["rust"]
    rp = summary["rust_persistent"]

    zlb, zsb, rb, rpb = zl["bench"], zs["bench"], r["bench"], rp["bench"]
    zlc, zsc, rc, rpc = zl["compile"], zs["compile"], r["compile"], rp["compile"]
    zls, zss, rs = zl["source"], zs["source"], r["source"]

    lines = [
        f"## 4-Way ZUI Virtual List + Async Search Parity ({env_info['rounds']} rounds, median of {env_info['runs']} runs)",
        "",
        "### Runtime & Build Metrics",
        "",
        "| Metric | Legacy ZIL (`Chan + Atomic`, `-O2`) | Serial ZIL (`serial @w {}`, `-O2`) | Rust (`spawn`, `rustc -O`) | Rust (`persistent`, `rustc -O`) | Serial ZIL / Rust-persistent |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
        f"| Smoke scenario (`--smoke`) | PASS (`{zl['smoke']['rows_created']}/{zl['smoke']['rows_destroyed']}` rows, `{zl['smoke']['tasks_cancelled']}` cancelled) | PASS (`{zs['smoke']['rows_created']}/{zs['smoke']['rows_destroyed']}` rows, `{zs['smoke']['tasks_cancelled']}` cancelled) | PASS (`{r['smoke']['rows_created']}/{r['smoke']['rows_destroyed']}` rows, `{r['smoke']['tasks_cancelled']}` cancelled) | PASS (`{rp['smoke']['rows_created']}/{rp['smoke']['rows_destroyed']}` rows, `{rp['smoke']['tasks_cancelled']}` cancelled) | 100% parity |",
        f"| Bench checksum (`--bench {env_info['rounds']}`, all {env_info['runs']}/{env_info['runs']} runs) | `{zlb['checksum']}` | `{zsb['checksum']}` | `{rb['checksum']}` | `{rpb['checksum']}` | exact 4-way match |",
        f"| Bench row lifecycle (all {env_info['runs']}/{env_info['runs']} runs) | `{zlb['rows_created']}/{zlb['rows_destroyed']}` | `{zsb['rows_created']}/{zsb['rows_destroyed']}` | `{rb['rows_created']}/{rb['rows_destroyed']}` | `{rpb['rows_created']}/{rpb['rows_destroyed']}` | exact 4-way match |",
        f"| Cold compile time (`{env_info['zil_build_profile']}` `zil` vs `rustc`) | {zlc['compile_ms']:,.1f} ms | {zsc['compile_ms']:,.1f} ms | {rc['compile_ms']:,.1f} ms | {rpc['compile_ms']:,.1f} ms (same bin) | {fmt_ratio(zsc['compile_ms'], rpc['compile_ms'])} |",
        f"| Binary size (unstripped) | {zlc['unstripped_bytes']:,} B ({zlc['unstripped_bytes']/1024:,.1f} KiB) | {zsc['unstripped_bytes']:,} B ({zsc['unstripped_bytes']/1024:,.1f} KiB) | {rc['unstripped_bytes']:,} B ({rc['unstripped_bytes']/1024:,.1f} KiB) | {rpc['unstripped_bytes']:,} B ({rpc['unstripped_bytes']/1024:,.1f} KiB) | {fmt_ratio(zsc['unstripped_bytes'], rpc['unstripped_bytes'])} |",
        f"| Binary size (stripped) | {zlc['stripped_bytes']:,} B ({zlc['stripped_bytes']/1024:,.1f} KiB) | {zsc['stripped_bytes']:,} B ({zsc['stripped_bytes']/1024:,.1f} KiB) | {rc['stripped_bytes']:,} B ({rc['stripped_bytes']/1024:,.1f} KiB) | {rpc['stripped_bytes']:,} B ({rpc['stripped_bytes']/1024:,.1f} KiB) | {fmt_ratio(zsc['stripped_bytes'], rpc['stripped_bytes'])} |",
        f"| Bench total elapsed (internal) | {zlb['median_elapsed_us']:,} us ({zlb['median_elapsed_us']/1000:.2f} ms) | {zsb['median_elapsed_us']:,} us ({zsb['median_elapsed_us']/1000:.2f} ms) | {rb['median_elapsed_us']:,} us ({rb['median_elapsed_us']/1000:.2f} ms) | {rpb['median_elapsed_us']:,} us ({rpb['median_elapsed_us']/1000:.2f} ms) | {fmt_ratio(zsb['median_elapsed_us'], rpb['median_elapsed_us'])} |",
        f"| Bench wall-clock (process) | {zlb['median_wall_us']:,} us ({zlb['median_wall_us']/1000:.2f} ms) | {zsb['median_wall_us']:,} us ({zsb['median_wall_us']/1000:.2f} ms) | {rb['median_wall_us']:,} us ({rb['median_wall_us']/1000:.2f} ms) | {rpb['median_wall_us']:,} us ({rpb['median_wall_us']/1000:.2f} ms) | {fmt_ratio(zsb['median_wall_us'], rpb['median_wall_us'])} |",
        f"| Scroll / resize / hit-test sync (mean) | {zlb['median_scroll_sync_ns_per_op']:,} ns/op | {zsb['median_scroll_sync_ns_per_op']:,} ns/op | {rb['median_scroll_sync_ns_per_op']:,} ns/op | {rpb['median_scroll_sync_ns_per_op']:,} ns/op | {fmt_ratio(zsb['median_scroll_sync_ns_per_op'], rpb['median_scroll_sync_ns_per_op'])} |",
        f"| Event-dispatch to logical-render latency P50 | {zlb['median_input_to_paint_p50_ns']:,} ns ({zlb['median_input_to_paint_p50_us']:.3f} us) | {zsb['median_input_to_paint_p50_ns']:,} ns ({zsb['median_input_to_paint_p50_us']:.3f} us) | {rb['median_input_to_paint_p50_ns']:,} ns ({rb['median_input_to_paint_p50_us']:.3f} us) | {rpb['median_input_to_paint_p50_ns']:,} ns ({rpb['median_input_to_paint_p50_us']:.3f} us) | {fmt_ratio(zsb['median_input_to_paint_p50_ns'], rpb['median_input_to_paint_p50_ns'])} |",
        f"| Event-dispatch to logical-render latency P95 | {zlb['median_input_to_paint_p95_ns']:,} ns ({zlb['median_input_to_paint_p95_us']:.3f} us) | {zsb['median_input_to_paint_p95_ns']:,} ns ({zsb['median_input_to_paint_p95_us']:.3f} us) | {rb['median_input_to_paint_p95_ns']:,} ns ({rb['median_input_to_paint_p95_us']:.3f} us) | {rpb['median_input_to_paint_p95_ns']:,} ns ({rpb['median_input_to_paint_p95_us']:.3f} us) | {fmt_ratio(zsb['median_input_to_paint_p95_ns'], rpb['median_input_to_paint_p95_ns'])} |",
        f"| 10k chunked async search | {zlb['median_search_10k_us']:,} us/search | {zsb['median_search_10k_us']:,} us/search | {rb['median_search_10k_us']:,} us/search | {rpb['median_search_10k_us']:,} us/search | {fmt_ratio(zsb['median_search_10k_us'], rpb['median_search_10k_us'])} |",
        f"| Peak RSS (`/proc/self/status` VmHWM) | {zlb['median_vmhwm_kb']:,} KiB | {zsb['median_vmhwm_kb']:,} KiB | {rb['median_vmhwm_kb']:,} KiB | {rpb['median_vmhwm_kb']:,} KiB | {fmt_ratio(zsb['median_vmhwm_kb'], rpb['median_vmhwm_kb'])} |",
        "",
        "### Source Code Complexity Metrics (NOT runtime overhead)",
        "",
        "| Static Metric | Legacy ZIL (`Chan + Atomic`) | Serial ZIL (`serial @w {}`) | Rust (pure `std`, both modes) | Serial ZIL / Rust |",
        "| --- | ---: | ---: | ---: | ---: |",
        f"| Source LOC (code / total) | {zls['code_loc']:,} / {zls['total_lines']:,} | {zss['code_loc']:,} / {zss['total_lines']:,} | {rs['code_loc']:,} / {rs['total_lines']:,} | {fmt_ratio(zss['code_loc'], rs['code_loc'])} |",
        f"| Concurrency/sync primitive mentions | {zls['sync_primitive_mentions']} (`go@`={zls['primitives']['go_scope']}, `Chan`={zls['primitives']['Chan']}, `select`={zls['primitives']['select']}, `Atomic`={zls['primitives']['Atomic']}) | {zss['sync_primitive_mentions']} (`serial @w`={zss['primitives']['serial_blocks']}, `go@`={zss['primitives']['go_scope']}, `Chan`=0, `select`=0, `Atomic`=0) | {rs['sync_primitive_mentions']} (`Arc`={rs['primitives']['Arc']}, `mpsc`={rs['primitives']['mpsc']}, `Atomic`={rs['primitives']['Atomic']}, `spawn`={rs['primitives']['thread_spawn']}, `JoinHandle`={rs['primitives']['JoinHandle']}) | {fmt_ratio(zss['sync_primitive_mentions'], rs['sync_primitive_mentions'])} |",
        f"| Interior mutability (`Cell`) mentions | {zls['primitives']['Cell']} | {zss['primitives']['Cell']} | {rs['primitives']['Cell']} | {fmt_ratio(zss['primitives']['Cell'], rs['primitives']['Cell'])} |",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil-bin", help="Path to compiled `zil` CLI executable")
    parser.add_argument("--rounds", type=int, default=50, help="Benchmark rounds per run (default: 50)")
    parser.add_argument("--runs", type=int, default=5, help="Number of timed runs for median (default: 5)")
    parser.add_argument("--json-only", action="store_true", help="Print only JSON summary to stdout")
    parser.add_argument("--json-out", help="Write full JSON summary (including all samples) to PATH")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in validation self-tests (poisoned checksum, leaked rows, bad ops, clean 4-way parity)",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_tests()

    env = build_env()
    zil_bin = resolve_zil_bin(args.zil_bin, env)
    zil_profile = detect_zil_build_profile(zil_bin)

    rustc_ver = subprocess.check_output(["rustc", "--version"], env=env, text=True).strip()
    zil_ver = subprocess.check_output([str(zil_bin), "version"], env=env, text=True).strip()

    zil_legacy_src = count_source_metrics(ZIL_LEGACY_SOURCE, "zil")
    zil_serial_src = count_source_metrics(ZIL_SERIAL_SOURCE, "zil")
    rust_src = count_source_metrics(RUST_SOURCE, "rust")

    # Enforce serial ZIL architectural contract: zero Chan, select, Atomic*, atomic_*, Cell.
    sp = zil_serial_src["primitives"]
    if sp["Chan"] != 0 or sp["select"] != 0 or sp["Atomic"] != 0 or sp["atomic_ops"] != 0 or sp["Cell"] != 0:
        raise RuntimeError(f"zil_zui_vlist_serial_bench.zil violates zero-atomic/chan/cell contract: {sp}")
    if sp["serial_blocks"] < 2:
        raise RuntimeError(f"zil_zui_vlist_serial_bench.zil expected >= 2 serial @w blocks, got {sp}")

    with tempfile.TemporaryDirectory(prefix="zui_vlist_bench_") as tmpdir:
        tmp = Path(tmpdir)
        zil_legacy_exe = tmp / "zil_zui_vlist_bench"
        zil_serial_exe = tmp / "zil_zui_vlist_serial_bench"
        rust_exe = tmp / "rust_zui_vlist"

        zil_legacy_compile = compile_binary(
            [str(zil_bin), "build", "--opt", "O2", str(ZIL_LEGACY_SOURCE), "-o", str(zil_legacy_exe)],
            zil_legacy_exe,
            env,
        )
        zil_serial_compile = compile_binary(
            [str(zil_bin), "build", "--opt", "O2", str(ZIL_SERIAL_SOURCE), "-o", str(zil_serial_exe)],
            zil_serial_exe,
            env,
        )
        rust_compile = compile_binary(
            ["rustc", "-O", str(RUST_SOURCE), "-o", str(rust_exe)],
            rust_exe,
            env,
        )

        zil_legacy_smoke = run_smoke(zil_legacy_exe, "Legacy ZIL", env)
        zil_serial_smoke = run_smoke(zil_serial_exe, "Serial ZIL", env)
        rust_smoke = run_smoke(rust_exe, "Rust (spawn)", env, ["--worker-mode", "spawn"])
        rust_persistent_smoke = run_smoke(
            rust_exe, "Rust (persistent)", env, ["--worker-mode", "persistent"]
        )
        if not (
            zil_legacy_smoke["rows_created"]
            == zil_serial_smoke["rows_created"]
            == rust_smoke["rows_created"]
            == rust_persistent_smoke["rows_created"]
        ):
            raise RuntimeError(
                "Smoke row creation mismatch: "
                f"Legacy ZIL={zil_legacy_smoke['rows_created']}, "
                f"Serial ZIL={zil_serial_smoke['rows_created']}, "
                f"Rust (spawn)={rust_smoke['rows_created']}, "
                f"Rust (persistent)={rust_persistent_smoke['rows_created']}"
            )

        zil_legacy_bench = run_bench_series(zil_legacy_exe, "Legacy ZIL", args.rounds, args.runs, env)
        zil_serial_bench = run_bench_series(zil_serial_exe, "Serial ZIL", args.rounds, args.runs, env)
        rust_bench = run_bench_series(
            rust_exe, "Rust (spawn)", args.rounds, args.runs, env, ["--worker-mode", "spawn"]
        )
        rust_persistent_bench = run_bench_series(
            rust_exe,
            "Rust (persistent)",
            args.rounds,
            args.runs,
            env,
            ["--worker-mode", "persistent"],
        )

        validate_cross_parity(
            {
                "zil_legacy": zil_legacy_bench["samples"],
                "zil_serial": zil_serial_bench["samples"],
                "rust": rust_bench["samples"],
                "rust_persistent": rust_persistent_bench["samples"],
            },
            expected_rounds=args.rounds,
            expected_runs=args.runs,
            expected_ops=args.rounds * 20,
        )

    summary = {
        "environment": {
            "git_head": read_git_head(),
            "zil_version": zil_ver,
            "zil_bin": str(zil_bin),
            "zil_build_profile": zil_profile,
            "rustc_version": rustc_ver,
            "cpu_model": read_cpu_model(),
            "cpu_count": os.cpu_count() or 0,
            "os": platform.platform(),
            "rounds": args.rounds,
            "runs": args.runs,
        },
        "zil_legacy": {
            "source": zil_legacy_src,
            "compile": zil_legacy_compile,
            "smoke": zil_legacy_smoke,
            "bench": zil_legacy_bench,
        },
        "zil_serial": {
            "source": zil_serial_src,
            "compile": zil_serial_compile,
            "smoke": zil_serial_smoke,
            "bench": zil_serial_bench,
        },
        "rust": {
            "source": rust_src,
            "compile": rust_compile,
            "smoke": rust_smoke,
            "bench": rust_bench,
        },
        "rust_persistent": {
            "source": rust_src,
            "compile": rust_compile,
            "smoke": rust_persistent_smoke,
            "bench": rust_persistent_bench,
        },
    }

    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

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
