#!/usr/bin/env python3
"""G10.11 paired Windows x64 performance verification harness.

Builds release binaries (`zil.exe` + `win_perf_probe.exe`) for each target Git
SHA on the SAME Windows x64 machine with the SAME pinned Rust 1.100.0 and LLVM
23.1.4 Windows SDK, then executes interleaved paired runs covering:
  1. Resident CompilationSession matrix (`small.check.noop`, `small.check.edit`,
     `split.check.noop`, `split.check.edit`, `split.check.edit10`,
     `split.check.edit50`, `split.build.edit`, `zui.check.edit`)
  2. 130-edit resident stall probe explicitly recording edit #64 and #128
  3. Cold-process & warm disk-cache CLI matrix (`cold_check`, `cold_debug_build`,
     `cold_release_build`, `private_edit_disk_cache`) with Windows PeakWorkingSetSize

Reports `0fa88bd` (Baseline B) vs `076abb5` (G10.11 Rework), `fd29a73` (v0.10.0
reference), and `current_main` strictly in separate comparison groups.
"""
from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PROBE_SRC = Path(__file__).resolve().parent / "win_perf_probe.rs"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = (len(ordered) - 1) * pct / 100.0
    lo = int(idx)
    hi = min(lo + 1, len(ordered) - 1)
    frac = idx - lo
    return ordered[lo] * (1.0 - frac) + ordered[hi] * frac


def summarize_ms(ns_values: list[int]) -> dict[str, float | int]:
    ms = [v / 1_000_000.0 for v in ns_values]
    return {
        "n": len(ms),
        "median_ms": round(statistics.median(ms), 3),
        "p95_ms": round(percentile(ms, 95.0), 3),
        "min_ms": round(min(ms), 3),
        "max_ms": round(max(ms), 3),
        "mean_ms": round(statistics.fmean(ms), 3),
    }


def run_with_peak_rss(
    cmd: list[str], cwd: Path, env: dict[str, str], timeout: int = 300
) -> tuple[int, str, str, int, int | None]:
    """Run subprocess, returning (rc, stdout, stderr, elapsed_ns, peak_rss_kib)."""
    if os.name == "nt":
        class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
            _fields_ = [
                ("cb", wintypes.DWORD),
                ("PageFaultCount", wintypes.DWORD),
                ("PeakWorkingSetSize", ctypes.c_size_t),
                ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                ("PagefileUsage", ctypes.c_size_t),
                ("PeakPagefileUsage", ctypes.c_size_t),
            ]

        psapi = ctypes.WinDLL("psapi")
        psapi.GetProcessMemoryInfo.argtypes = [
            wintypes.HANDLE,
            ctypes.POINTER(PROCESS_MEMORY_COUNTERS),
            wintypes.DWORD,
        ]
        psapi.GetProcessMemoryInfo.restype = wintypes.BOOL

        t0 = time.perf_counter_ns()
        proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        stdout, stderr = proc.communicate(timeout=timeout)
        elapsed_ns = time.perf_counter_ns() - t0
        pmc = PROCESS_MEMORY_COUNTERS()
        pmc.cb = ctypes.sizeof(PROCESS_MEMORY_COUNTERS)
        peak_kib = None
        if psapi.GetProcessMemoryInfo(int(proc._handle), ctypes.byref(pmc), pmc.cb):
            peak_kib = int(pmc.PeakWorkingSetSize // 1024)
        return proc.returncode, stdout, stderr, elapsed_ns, peak_kib

    t0 = time.perf_counter_ns()
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    stdout, stderr = proc.communicate(timeout=timeout)
    elapsed_ns = time.perf_counter_ns() - t0
    return proc.returncode, stdout, stderr, elapsed_ns, None


def collect_machine_metadata(env: dict[str, str]) -> dict[str, object]:
    def capture(cmd: list[str]) -> str:
        try:
            return subprocess.check_output(cmd, env=env, text=True, stderr=subprocess.STDOUT).strip()
        except Exception as exc:
            return f"unavailable: {exc}"

    meta: dict[str, object] = {
        "os": platform.platform(),
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "cpu_count_logical": os.cpu_count(),
        "python_version": sys.version,
        "rustc_vV": capture(["rustc", "-vV"]),
        "cargo_version": capture(["cargo", "--version"]),
    }
    clang = env.get("ZIL_CLANG")
    if clang:
        meta["clang_version"] = capture([clang, "--version"])
    llvm_lib = env.get("ZIL_LLVM_LIB_DIR")
    if llvm_lib:
        meta["zil_llvm_lib_dir"] = llvm_lib
        dll = Path(llvm_lib).parent / "bin" / "LLVM-C.dll"
        if dll.exists():
            meta["llvm_c_dll_sha256"] = sha256_file(dll)
    if os.name == "nt":
        meta["cpu_name"] = capture(
            ["pwsh", "-NoProfile", "-Command", "(Get-CimInstance Win32_Processor).Name"]
        )
        meta["ram_gb"] = capture(
            [
                "pwsh",
                "-NoProfile",
                "-Command",
                "[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 2)",
            ]
        )
    return meta


def build_sha_binaries(
    label: str,
    sha: str,
    staging: Path,
    worktrees_root: Path,
    target_dir: Path,
    env: dict[str, str],
) -> dict[str, object]:
    try:
        resolved = subprocess.check_output(
            ["git", "rev-parse", "--verify", f"{sha}^{{commit}}"],
            cwd=ROOT,
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except subprocess.CalledProcessError:
        subprocess.run(
            ["git", "fetch", "--no-tags", "origin", sha],
            cwd=ROOT,
            check=False,
        )
        resolved = subprocess.check_output(
            ["git", "rev-parse", "--verify", f"{sha}^{{commit}}"],
            cwd=ROOT,
            text=True,
        ).strip()
    wt = worktrees_root / f"wt-{label}-{resolved[:8]}"
    if wt.exists():
        subprocess.run(["git", "worktree", "remove", "--force", str(wt)], cwd=ROOT, check=False)
        shutil.rmtree(wt, ignore_errors=True)
    subprocess.run(
        ["git", "worktree", "add", "--detach", str(wt), resolved],
        cwd=ROOT,
        check=True,
    )
    try:
        bin_dir = wt / "crates" / "zil-cli" / "src" / "bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(PROBE_SRC, bin_dir / "win_perf_probe.rs")

        build_env = env.copy()
        build_env["CARGO_TARGET_DIR"] = str(target_dir)
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "-p", "zil-cli", "--bins"],
            cwd=wt,
            env=build_env,
            check=True,
        )
        ext = ".exe" if os.name == "nt" else ""
        src_zil = target_dir / "release" / f"zil{ext}"
        src_probe = target_dir / "release" / f"win_perf_probe{ext}"
        out_dir = staging / label
        out_dir.mkdir(parents=True, exist_ok=True)
        dst_zil = out_dir / f"zil{ext}"
        dst_probe = out_dir / f"win_perf_probe{ext}"
        shutil.copy2(src_zil, dst_zil)
        shutil.copy2(src_probe, dst_probe)
        return {
            "label": label,
            "requested_ref": sha,
            "resolved_sha": resolved,
            "zil_path": str(dst_zil),
            "zil_sha256": sha256_file(dst_zil),
            "zil_bytes": dst_zil.stat().st_size,
            "probe_path": str(dst_probe),
            "probe_sha256": sha256_file(dst_probe),
        }
    finally:
        subprocess.run(["git", "worktree", "remove", "--force", str(wt)], cwd=ROOT, check=False)


def write_cold_split_project(project_dir: Path, modules: int = 32, functions: int = 16, edit: int = 0) -> int:
    project_dir.mkdir(parents=True, exist_ok=True)
    main_lines = [f"import m{i};\n" for i in range(1, modules)]
    main_lines.append("pub fn main() -> i32 {\n    var total: i32 = 0;\n")
    for i in range(1, modules):
        main_lines.append(f"    total = total + m{i}.value();\n")
    main_lines.append("    return total % 100;\n}\n")
    (project_dir / "main.zil").write_text("".join(main_lines), encoding="utf-8")
    for i in range(1, modules):
        delta = edit if i == 1 else 0
        lines = [f"fn h0() -> i32 {{ return {i}" + (f" + {delta}" if delta else "") + "; }\n"]
        for f in range(1, functions - 1):
            lines.append(f"fn h{f}() -> i32 {{ return h{f - 1}(); }}\n")
        lines.append(f"pub fn value() -> i32 {{ return h{functions - 2}(); }}\n")
        (project_dir / f"m{i}.zil").write_text("".join(lines), encoding="utf-8")
    return (sum(range(1, modules)) + edit) % 100


def extract_report_telemetry(rep: dict[str, object]) -> dict[str, object]:
    """Extract real verification/cache/incremental counters from CompileReport JSON."""
    qevents = rep.get("query_events") or []
    executed = sum(1 for ev in qevents if isinstance(ev, dict) and ev.get("disposition") == "executed")
    reused = sum(1 for ev in qevents if isinstance(ev, dict) and ev.get("disposition") == "reused")
    verify_events = sum(1 for ev in qevents if isinstance(ev, dict) and ev.get("phase") == "verify")
    return {
        "cache_hit": bool(rep.get("cache_hit", False)),
        "verification_runs": int(rep.get("verification_runs", 0)),
        "verification_attempts": rep.get("verification_attempts"),
        "candidate_rejections": rep.get("candidate_rejections"),
        "full_fallback_rebuilds": rep.get("full_fallback_rebuilds"),
        "prover_calls": rep.get("prover_calls"),
        "external_solver_invocations": rep.get("external_solver_invocations"),
        "reused_typeck_fns": int(rep.get("reused_typeck_fns", 0)),
        "total_typeck_fns": int(rep.get("total_typeck_fns", 0)),
        "reused_cert_fns": int(rep.get("reused_cert_fns", 0)),
        "incremental_reuse": rep.get("incremental_reuse"),
        "fallback_reason": rep.get("fallback_reason"),
        "query_events_executed": executed,
        "query_events_reused": reused,
        "query_events_verify": verify_events,
    }


def run_cli_scenario_once(
    zil_bin: Path,
    scenario: str,
    run_dir: Path,
    env: dict[str, str],
) -> dict[str, object]:
    src_dir = run_dir / "src"
    expected_rc = write_cold_split_project(src_dir, modules=32, functions=16, edit=0)
    main_zil = src_dir / "main.zil"
    ext = ".exe" if os.name == "nt" else ""
    out_bin = run_dir / f"out{ext}"

    if scenario == "cold_check":
        cmd = [str(zil_bin), "check", str(main_zil), "--json"]
        rc, out, err, elapsed_ns, peak_kib = run_with_peak_rss(cmd, ROOT, env)
        if rc != 0:
            raise RuntimeError(f"cold_check failed rc={rc}: {out}\n{err}")
        rep = json.loads(out)
        if rep.get("status") != "Success":
            raise RuntimeError(f"cold_check non-Success: {rep}")
        return {
            "elapsed_ns": elapsed_ns,
            "peak_rss_kib": peak_kib,
            "status": rep["status"],
            "telemetry": extract_report_telemetry(rep),
        }

    if scenario in ("cold_debug_build", "cold_release_build"):
        opt = "O0" if scenario == "cold_debug_build" else "O2"
        cmd = [
            str(zil_bin),
            "build",
            str(main_zil),
            "--backend",
            "llvm-api",
            "--opt",
            opt,
            "--json",
            "-o",
            str(out_bin),
        ]
        rc, out, err, elapsed_ns, peak_kib = run_with_peak_rss(cmd, ROOT, env)
        if rc != 0:
            raise RuntimeError(f"{scenario} failed rc={rc}: {out}\n{err}")
        rep = json.loads(out)
        if rep.get("status") != "Success":
            raise RuntimeError(f"{scenario} non-Success: {rep}")
        exec_r = subprocess.run([str(out_bin)], capture_output=True, text=True, timeout=60)
        if exec_r.returncode != expected_rc:
            raise RuntimeError(f"{scenario} exe rc={exec_r.returncode} != {expected_rc}")
        return {
            "elapsed_ns": elapsed_ns,
            "peak_rss_kib": peak_kib,
            "status": rep["status"],
            "verified_exit": exec_r.returncode,
            "telemetry": extract_report_telemetry(rep),
        }

    if scenario == "private_edit_disk_cache":
        sem_cache = run_dir / "sem_cache"
        obj_cache = run_dir / "obj_cache"
        base_cmd = [
            str(zil_bin),
            "build",
            str(main_zil),
            "--backend",
            "llvm-api",
            "--opt",
            "O0",
            "--semantic-cache",
            str(sem_cache),
            "--object-cache",
            str(obj_cache),
            "--json",
            "-o",
            str(out_bin),
        ]
        rc0, out0, err0, _, _ = run_with_peak_rss(base_cmd, ROOT, env)
        if rc0 != 0:
            raise RuntimeError(f"prime build failed rc={rc0}: {out0}\n{err0}")
        expected_rc2 = write_cold_split_project(src_dir, modules=32, functions=16, edit=7)
        rc, out, err, elapsed_ns, peak_kib = run_with_peak_rss(base_cmd, ROOT, env)
        if rc != 0:
            raise RuntimeError(f"private_edit_disk_cache failed rc={rc}: {out}\n{err}")
        rep = json.loads(out)
        if rep.get("status") != "Success":
            raise RuntimeError(f"private_edit_disk_cache non-Success: {rep}")
        exec_r = subprocess.run([str(out_bin)], capture_output=True, text=True, timeout=60)
        if exec_r.returncode != expected_rc2:
            raise RuntimeError(f"private_edit exe rc={exec_r.returncode} != {expected_rc2}")
        return {
            "elapsed_ns": elapsed_ns,
            "peak_rss_kib": peak_kib,
            "status": rep["status"],
            "verified_exit": exec_r.returncode,
            "telemetry": extract_report_telemetry(rep),
        }

    raise ValueError(f"unknown cli scenario: {scenario}")


def compare_pair(base_ms: float, cand_ms: float) -> dict[str, float]:
    delta_pct = ((cand_ms - base_ms) / base_ms * 100.0) if base_ms > 0 else 0.0
    ratio = (cand_ms / base_ms) if base_ms > 0 else 0.0
    return {
        "ratio_cand_over_base": round(ratio, 4),
        "delta_pct": round(delta_pct, 2),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out-dir", type=Path, required=True)
    ap.add_argument("--resident-samples", type=int, default=15)
    ap.add_argument("--resident-warmup", type=int, default=3)
    ap.add_argument("--cli-pairs", type=int, default=7)
    ap.add_argument("--cli-warmup", type=int, default=1)
    ap.add_argument(
        "--targets",
        default="v0_10_0=fd29a73,baseline_b=0fa88bd,g10_11=076abb5,current_main=444e0f6",
    )
    args = ap.parse_args()

    args.out_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    target_specs: list[tuple[str, str]] = []
    for item in args.targets.split(","):
        if not item.strip():
            continue
        label, sha = item.split("=", 1)
        target_specs.append((label.strip(), sha.strip()))

    metadata = collect_machine_metadata(env)
    with tempfile.TemporaryDirectory(prefix="zil-winperf-") as td:
        tmp = Path(td)
        staging = tmp / "bins"
        wt_root = tmp / "worktrees"
        target_dir = Path(env.get("CARGO_TARGET_DIR", str(tmp / "cargo-target")))

        binaries: dict[str, dict[str, object]] = {}
        for label, sha in target_specs:
            print(f"[build] {label} @ {sha} ...", flush=True)
            binaries[label] = build_sha_binaries(label, sha, staging, wt_root, target_dir, env)
            print(
                f"[build] {label} ready: sha={binaries[label]['resolved_sha'][:10]} "
                f"zil={binaries[label]['zil_bytes']}B",
                flush=True,
            )

        zui_app = ROOT / "examples" / "mainline" / "zui-integrated" / "app.zil"
        resident_scenarios = [
            "small.check.noop",
            "small.check.edit",
            "split.check.noop",
            "split.check.edit",
            "split.check.edit10",
            "split.check.edit50",
            "split.build.edit",
            "zui.check.edit",
            "zui.check.real_edit",
        ]

        resident_raw: dict[str, dict[str, dict[str, object]]] = {
            s: {} for s in resident_scenarios
        }
        labels = [l for l, _ in target_specs]
        half_a = args.resident_samples // 2 + (args.resident_samples % 2)
        half_b = args.resident_samples - half_a

        for sc in resident_scenarios:
            per_label_ns: dict[str, list[int]] = {l: [] for l in labels}
            per_label_rss: dict[str, list[int]] = {l: [] for l in labels}
            per_label_telemetry: dict[str, dict[str, object]] = {
                l: {
                    "cache_hits": 0,
                    "verification_runs": 0,
                    "reused_typeck_fns": 0,
                    "total_typeck_fns": 0,
                    "reused_cert_fns": 0,
                    "executed_events": 0,
                    "reused_events": 0,
                    "verify_phase_events": 0,
                    "verify_executed_events": 0,
                    "verify_reused_events": 0,
                    "last_sample_report": None,
                }
                for l in labels
            }
            for pass_idx, (order, count) in enumerate(
                [(labels, half_a), (list(reversed(labels)), half_b)]
            ):
                if count <= 0:
                    continue
                for l in order:
                    wdir = tmp / f"res-{sc}-{l}-p{pass_idx}"
                    cmd = [
                        str(binaries[l]["probe_path"]),
                        sc,
                        str(count),
                        str(args.resident_warmup),
                        str(wdir),
                    ]
                    if sc in ("zui.check.edit", "zui.check.real_edit"):
                        cmd.append(str(zui_app))
                    rc, out, err, _, peak_kib = run_with_peak_rss(cmd, ROOT, env, timeout=600)
                    if rc != 0:
                        raise RuntimeError(f"resident {sc} ({l}) failed rc={rc}: {out}\n{err}")
                    payload = json.loads(out.strip().splitlines()[-1])
                    per_label_ns[l].extend(payload["samples_ns"])
                    if peak_kib is not None:
                        per_label_rss[l].append(peak_kib)
                    tel = per_label_telemetry[l]
                    for k in (
                        "cache_hits",
                        "verification_runs",
                        "reused_typeck_fns",
                        "total_typeck_fns",
                        "reused_cert_fns",
                        "executed_events",
                        "reused_events",
                        "verify_phase_events",
                        "verify_executed_events",
                        "verify_reused_events",
                    ):
                        tel[k] = int(tel[k]) + int(payload[k])
                    if isinstance(payload.get("last_report"), dict):
                        tel["last_sample_report"] = extract_report_telemetry(payload["last_report"])
            for l in labels:
                resident_raw[sc][l] = {
                    "summary": summarize_ms(per_label_ns[l]),
                    "peak_rss_kib_max": max(per_label_rss[l]) if per_label_rss[l] else None,
                    "telemetry": per_label_telemetry[l],
                    "samples_ns": per_label_ns[l],
                }
            print(
                f"[resident] {sc}: "
                + ", ".join(
                    f"{l}={resident_raw[sc][l]['summary']['median_ms']}ms" for l in labels
                ),
                flush=True,
            )

        # 130-edit stall regression probe (specifically observing edit #64 and #128)
        stall_results: dict[str, dict[str, object]] = {}
        for l in labels:
            wdir = tmp / f"stall130-{l}"
            cmd = [
                str(binaries[l]["probe_path"]),
                "stall_probe_130",
                "130",
                "0",
                str(wdir),
            ]
            rc, out, err, _, peak_kib = run_with_peak_rss(cmd, ROOT, env, timeout=600)
            if rc != 0:
                raise RuntimeError(f"stall_probe_130 ({l}) failed rc={rc}: {out}\n{err}")
            payload = json.loads(out.strip().splitlines()[-1])
            ns = payload["samples_ns"]
            summary = summarize_ms(ns)
            edit64_ms = round(ns[63] / 1_000_000.0, 3)
            edit128_ms = round(ns[127] / 1_000_000.0, 3)
            med = float(summary["median_ms"])
            stall_results[l] = {
                "summary": summary,
                "edit_64_ms": edit64_ms,
                "edit_128_ms": edit128_ms,
                "edit_64_over_median": round(edit64_ms / med, 2) if med > 0 else 0.0,
                "edit_128_over_median": round(edit128_ms / med, 2) if med > 0 else 0.0,
                "max_over_median": round(float(summary["max_ms"]) / med, 2) if med > 0 else 0.0,
                "peak_rss_kib": peak_kib,
                "telemetry": {
                    "cache_hits": int(payload["cache_hits"]),
                    "verification_runs": int(payload["verification_runs"]),
                    "reused_typeck_fns": int(payload["reused_typeck_fns"]),
                    "total_typeck_fns": int(payload["total_typeck_fns"]),
                    "reused_cert_fns": int(payload["reused_cert_fns"]),
                    "executed_events": int(payload["executed_events"]),
                    "reused_events": int(payload["reused_events"]),
                    "verify_phase_events": int(payload["verify_phase_events"]),
                    "verify_executed_events": int(payload["verify_executed_events"]),
                    "verify_reused_events": int(payload["verify_reused_events"]),
                    "last_sample_report": extract_report_telemetry(payload["last_report"])
                    if isinstance(payload.get("last_report"), dict)
                    else None,
                },
                "samples_ns": ns,
            }
            print(
                f"[stall130] {l}: median={med}ms p95={summary['p95_ms']}ms "
                f"edit64={edit64_ms}ms edit128={edit128_ms}ms max={summary['max_ms']}ms "
                f"vruns={payload['verification_runs']}",
                flush=True,
            )

        # Interleaved CLI cold-process & warm disk-cache matrix
        cli_scenarios = [
            "cold_check",
            "cold_debug_build",
            "cold_release_build",
            "private_edit_disk_cache",
        ]
        cli_raw: dict[str, dict[str, dict[str, object]]] = {s: {} for s in cli_scenarios}
        for sc in cli_scenarios:
            per_label_ns = {l: [] for l in labels}
            per_label_rss = {l: [] for l in labels}
            per_label_last_tel: dict[str, dict[str, object] | None] = {l: None for l in labels}
            for rep_idx in range(args.cli_warmup + args.cli_pairs):
                order = labels if (rep_idx % 2 == 0) else list(reversed(labels))
                for l in order:
                    rdir = tmp / f"cli-{sc}-{l}-{rep_idx}"
                    res = run_cli_scenario_once(Path(binaries[l]["zil_path"]), sc, rdir, env)
                    if rep_idx >= args.cli_warmup:
                        per_label_ns[l].append(int(res["elapsed_ns"]))
                        if res["peak_rss_kib"] is not None:
                            per_label_rss[l].append(int(res["peak_rss_kib"]))
                        per_label_last_tel[l] = res.get("telemetry")  # type: ignore[assignment]
                    shutil.rmtree(rdir, ignore_errors=True)
            for l in labels:
                cli_raw[sc][l] = {
                    "summary": summarize_ms(per_label_ns[l]),
                    "peak_rss_kib_median": round(statistics.median(per_label_rss[l]), 1)
                    if per_label_rss[l]
                    else None,
                    "peak_rss_kib_max": max(per_label_rss[l]) if per_label_rss[l] else None,
                    "last_sample_telemetry": per_label_last_tel[l],
                    "samples_ns": per_label_ns[l],
                    "samples_rss_kib": per_label_rss[l],
                }
            print(
                f"[cli] {sc}: "
                + ", ".join(
                    f"{l}={cli_raw[sc][l]['summary']['median_ms']}ms" for l in labels
                ),
                flush=True,
            )

    comparisons: dict[str, dict[str, dict[str, object]]] = {}
    pair_defs = [
        ("g10_11_vs_baseline_b", "baseline_b", "g10_11"),
        ("g10_11_vs_v0_10_0", "v0_10_0", "g10_11"),
        ("current_main_vs_baseline_b", "baseline_b", "current_main"),
        ("track_a_vs_current_main", "current_main", "track_a"),
        ("track_a_vs_baseline_b", "baseline_b", "track_a"),
    ]
    for name, b_lbl, c_lbl in pair_defs:
        if b_lbl not in binaries or c_lbl not in binaries:
            continue
        comp: dict[str, dict[str, object]] = {}
        for sc in resident_scenarios:
            b_med = float(resident_raw[sc][b_lbl]["summary"]["median_ms"])
            c_med = float(resident_raw[sc][c_lbl]["summary"]["median_ms"])
            b_p95 = float(resident_raw[sc][b_lbl]["summary"]["p95_ms"])
            c_p95 = float(resident_raw[sc][c_lbl]["summary"]["p95_ms"])
            comp[f"resident.{sc}"] = {
                "base_median_ms": b_med,
                "cand_median_ms": c_med,
                "median": compare_pair(b_med, c_med),
                "base_p95_ms": b_p95,
                "cand_p95_ms": c_p95,
                "p95": compare_pair(b_p95, c_p95),
            }
        for sc in cli_scenarios:
            b_med = float(cli_raw[sc][b_lbl]["summary"]["median_ms"])
            c_med = float(cli_raw[sc][c_lbl]["summary"]["median_ms"])
            b_p95 = float(cli_raw[sc][b_lbl]["summary"]["p95_ms"])
            c_p95 = float(cli_raw[sc][c_lbl]["summary"]["p95_ms"])
            comp[f"cli.{sc}"] = {
                "base_median_ms": b_med,
                "cand_median_ms": c_med,
                "median": compare_pair(b_med, c_med),
                "base_p95_ms": b_p95,
                "cand_p95_ms": c_p95,
                "p95": compare_pair(b_p95, c_p95),
                "base_rss_kib": cli_raw[sc][b_lbl]["peak_rss_kib_median"],
                "cand_rss_kib": cli_raw[sc][c_lbl]["peak_rss_kib_median"],
            }
        comparisons[name] = comp

    report = {
        "schema_version": 2,
        "purpose": "G10.11 + Track A Windows x64 interleaved paired performance verification with real CompileReport telemetry",
        "reconstruction_notes": (
            "Measures v0.10.0, Baseline B, G10.11, current main, and optional Track A candidate on a single "
            "Windows x64 host with real CompileReport telemetry (verification_runs, cache_hits, query_events "
            "executed/reused/verify counts, reused_typeck_fns/total_typeck_fns, reused_cert_fns, fallback_reason) "
            "and both legacy zui.check.edit (private fn append) and zui.check.real_edit (paint_and_rasterize body mutation)."
        ),
        "machine": metadata,
        "binaries": binaries,
        "resident": resident_raw,
        "stall_probe_130": stall_results,
        "cli": cli_raw,
        "comparisons": comparisons,
    }

    out_json = args.out_dir / "windows_paired_perf.json"
    out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    md_lines = [
        "# G10.11 Windows x64 Paired Performance Report (Real Telemetry v2)",
        "",
        f"- OS: `{metadata.get('os')}` | CPU: `{metadata.get('cpu_name', metadata.get('machine'))}` | Logical CPUs: `{metadata.get('cpu_count_logical')}` | RAM: `{metadata.get('ram_gb', 'n/a')} GB`",
        "",
        "## Binaries",
    ]
    for l, info in binaries.items():
        md_lines.append(
            f"- `{l}`: `{info['resolved_sha']}` (`zil` {info['zil_bytes']} B, sha256 `{str(info['zil_sha256'])[:12]}`)"
        )
    for cname, rows in comparisons.items():
        md_lines.extend(
            [
                "",
                f"## Comparison: `{cname}`",
                "| Scenario | Base Med (ms) | Cand Med (ms) | Delta (%) | Base P95 (ms) | Cand P95 (ms) |",
                "| --- | ---: | ---: | ---: | ---: | ---: |",
            ]
        )
        for sc, r in rows.items():
            md_lines.append(
                f"| `{sc}` | {r['base_median_ms']} | {r['cand_median_ms']} | {r['median']['delta_pct']:+.2f}% | {r['base_p95_ms']} | {r['cand_p95_ms']} |"
            )
    md_lines.extend(
        [
            "",
            "## Real Verification & Cache Telemetry (Resident Matrix)",
            "| Scenario | Target | Samples | Verify Runs | Cache Hits | Executed Ev | Reused Ev | Verify Ev (Exec/Reused) | Reused Typeck / Total | Reused Certs | Fallback |",
            "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |",
        ]
    )
    for sc in resident_scenarios:
        for l in labels:
            entry = resident_raw[sc][l]
            t = entry["telemetry"]
            lr = t.get("last_sample_report") or {}
            fb = lr.get("fallback_reason") if isinstance(lr, dict) else None
            md_lines.append(
                f"| `{sc}` | `{l}` | {entry['summary']['n']} | {t['verification_runs']} | {t['cache_hits']} | {t['executed_events']} | {t['reused_events']} | {t['verify_executed_events']}/{t['verify_reused_events']} | {t['reused_typeck_fns']}/{t['total_typeck_fns']} | {t['reused_cert_fns']} | `{fb or '-'}` |"
            )
    md_lines.extend(
        [
            "",
            "## 130-Edit Resident Stall Probe (Edit #64 & #128)",
            "| Target | Median (ms) | P95 (ms) | Edit #64 (ms) | Edit #128 (ms) | Max (ms) | Max/Med | Peak RSS (KiB) | Verify Runs |",
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
        ]
    )
    for l, s in stall_results.items():
        sm = s["summary"]
        st = s["telemetry"]
        md_lines.append(
            f"| `{l}` | {sm['median_ms']} | {sm['p95_ms']} | {s['edit_64_ms']} | {s['edit_128_ms']} | {sm['max_ms']} | {s['max_over_median']}x | {s['peak_rss_kib']} | {st['verification_runs']} |"
        )

    out_md = args.out_dir / "summary.md"
    out_md.write_text("\n".join(md_lines) + "\n", encoding="utf-8")
    print(f"[done] wrote {out_json} and {out_md}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
