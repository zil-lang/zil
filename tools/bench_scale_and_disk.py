#!/usr/bin/env python3
"""Reproducible large-project multi-point edit, disk-footprint, LRU-eviction,
and multi-process shared-cache benchmark harness: ZIL vs rustc.

Note: This harness measures synthetic multi-module call chains (aligned opt-level,
debuginfo=0, overflow-checks=yes, panic=abort, codegen-units, and incremental/object
cache). It is intended for reproducible regression & scaling comparisons rather than
claiming universal dominance across arbitrary real-world generic/trait dependency graphs.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import platform
import random
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def build_env(llvm_dir: Path | None) -> dict[str, str]:
    env = os.environ.copy()
    if llvm_dir is not None and llvm_dir.exists():
        lib_dir = str(llvm_dir / "lib")
        env["ZIL_LLVM_LIB_DIR"] = lib_dir
        prev_ld = env.get("LD_LIBRARY_PATH", "")
        env["LD_LIBRARY_PATH"] = f"{lib_dir}:{prev_ld}" if prev_ld else lib_dir
        clang = llvm_dir / "bin" / "clang"
        if clang.exists():
            env["ZIL_CLANG"] = str(clang)
    return env


def dir_stats(path: Path) -> tuple[int, int]:
    """Return (total_bytes, file_count) recursively under path."""
    if not path.exists():
        return 0, 0
    total = 0
    count = 0
    for root, _, files in os.walk(path):
        for f in files:
            p = os.path.join(root, f)
            try:
                st = os.lstat(p)
                total += st.st_size
                count += 1
            except OSError:
                pass
    return total, count


def dir_manifest(path: Path) -> list[dict[str, object]]:
    """Return sorted relative file sizes under path for reproducible inspection."""
    items: list[dict[str, object]] = []
    if not path.exists():
        return items
    for root, _, files in os.walk(path):
        for f in sorted(files):
            p = Path(root) / f
            try:
                st = p.lstat()
                items.append({"rel": str(p.relative_to(path)), "bytes": st.st_size})
            except OSError:
                pass
    items.sort(key=lambda x: str(x["rel"]))
    return items


def timed_wait_json(cmd: list[str], tmp_out: Path, env: dict[str, str]) -> tuple[float, int, dict | None]:
    err_path = Path(f"{tmp_out}.err")
    with open(tmp_out, "wb") as out_f, open(err_path, "wb") as err_f:
        t0 = time.perf_counter()
        proc = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=out_f, stderr=err_f, env=env)
        if hasattr(os, "wait4"):
            _, status, usage = os.wait4(proc.pid, 0)
            rc = os.waitstatus_to_exitcode(status)
            rss_kib = int(usage.ru_maxrss)
        else:
            rc = proc.wait()
            rss_kib = 0
        dt_ms = (time.perf_counter() - t0) * 1000.0
    if rc != 0:
        err_txt = err_path.read_text(errors="replace")
        out_txt = tmp_out.read_text(errors="replace")
        raise RuntimeError(
            f"command failed ({rc}): {' '.join(cmd)}\nstdout={out_txt[:600]}\nstderr={err_txt[:600]}"
        )
    raw = tmp_out.read_text(errors="replace").strip()
    data = None
    if raw.startswith("{"):
        try:
            data = json.loads(raw)
        except Exception:
            data = None
    return dt_ms, rss_kib, data


def zil_module_src(m: int, *, salt: int = 0, extra_helper: bool = False, extra_param: bool = False) -> str:
    group_start = (m // 10) * 10
    has_prev = m > group_start
    imp = f"import m{m - 1};\n" if has_prev else ""
    extra_fn = (
        f"fn priv_extra_{m}(v: i64) -> i64 {{\n  return (v * 3) + {salt + 7};\n}}\n"
        if extra_helper
        else ""
    )
    helper_call = f"acc = acc + priv_extra_{m}(acc % 101);" if extra_helper else ""
    prev_call = f"  acc = acc + m{m - 1}.compute(acc % 997);\n" if has_prev else ""
    if extra_param:
        sig = "pub fn compute(x: i64, bias: i64) -> i64"
        bias_add = " + bias"
    else:
        sig = "pub fn compute(x: i64) -> i64"
        bias_add = ""
    return (
        f"{imp}"
        f"{extra_fn}"
        f"fn priv_step(x: i64) -> i64 {{\n"
        f"  var acc: i64 = x + {salt + m + 1};\n"
        f"  var i: i64 = 0;\n"
        f"  while i < 6 {{\n"
        f"    acc = acc + (i * {(m % 17) + 3}) + {(salt % 13) + 1};\n"
        f"    {helper_call}\n"
        f"    i = i + 1;\n"
        f"  }}\n"
        f"  return acc;\n"
        f"}}\n"
        f"{sig} {{\n"
        f"  var acc: i64 = priv_step(x){bias_add};\n"
        f"{prev_call}"
        f"  return acc;\n"
        f"}}\n"
    )


def rust_module_src(m: int, *, salt: int = 0, extra_helper: bool = False, extra_param: bool = False) -> str:
    group_start = (m // 10) * 10
    has_prev = m > group_start
    extra_fn = (
        f"fn priv_extra_{m}(v: i64) -> i64 {{\n  (v * 3) + {salt + 7}\n}}\n"
        if extra_helper
        else ""
    )
    helper_call = f"acc = acc + priv_extra_{m}(acc % 101);" if extra_helper else ""
    prev_call = f"  acc = acc + crate::m{m - 1}::compute(acc % 997);\n" if has_prev else ""
    if extra_param:
        sig = "pub fn compute(x: i64, bias: i64) -> i64"
        bias_add = " + bias"
    else:
        sig = "pub fn compute(x: i64) -> i64"
        bias_add = ""
    return (
        f"{extra_fn}"
        f"fn priv_step(x: i64) -> i64 {{\n"
        f"  let mut acc: i64 = x + {salt + m + 1};\n"
        f"  let mut i: i64 = 0;\n"
        f"  while i < 6 {{\n"
        f"    acc = acc + (i * {(m % 17) + 3}) + {(salt % 13) + 1};\n"
        f"    {helper_call}\n"
        f"    i = i + 1;\n"
        f"  }}\n"
        f"  acc\n"
        f"}}\n"
        f"{sig} {{\n"
        f"  let mut acc: i64 = priv_step(x){bias_add};\n"
        f"{prev_call}"
        f"  acc\n"
        f"}}\n"
    )


def write_mains(
    zdir: Path,
    rdir: Path,
    n_mods: int,
    *,
    extra_mod: str | None = None,
    skip_tail: int | None = None,
    iface_tail: int | None = None,
) -> None:
    group_tails = [min(g + 9, n_mods - 1) for g in range(0, n_mods, 10) if min(g + 9, n_mods - 1) != skip_tail]
    z_imports = [f"import m{t};" for t in group_tails]
    z_calls = [
        f"  sum = sum + m{t}.compute(sum % 997, 5);" if (iface_tail == t)
        else f"  sum = sum + m{t}.compute(sum % 997);"
        for t in group_tails
    ]
    if extra_mod:
        z_imports.append(f"import {extra_mod};")
        z_calls.append(f"  sum = sum + {extra_mod}.compute(sum % 997);")
    (zdir / "main.zil").write_text(
        "\n".join(z_imports)
        + "\npub fn main() -> i32 {\n  var sum: i64 = 1;\n"
        + "\n".join(z_calls)
        + "\n  return i32(sum % 127);\n}\n"
    )

    r_mods = [f"mod m{m};" for m in range(n_mods) if m != skip_tail]
    r_calls = [
        f"  sum = sum + m{t}::compute(sum % 997, 5);" if (iface_tail == t)
        else f"  sum = sum + m{t}::compute(sum % 997);"
        for t in group_tails
    ]
    if extra_mod:
        r_mods.append(f"mod {extra_mod};")
        r_calls.append(f"  sum = sum + {extra_mod}::compute(sum % 997);")
    (rdir / "main.rs").write_text(
        "\n".join(r_mods)
        + "\nfn main() {\n  let mut sum: i64 = 1;\n"
        + "\n".join(r_calls)
        + "\n  std::process::exit((sum % 127) as i32);\n}\n"
    )


def generate_projects(root: Path, n_mods: int) -> tuple[Path, Path]:
    zdir = root / f"zil_{n_mods}"
    rdir = root / f"rs_{n_mods}"
    zdir.mkdir(parents=True, exist_ok=True)
    rdir.mkdir(parents=True, exist_ok=True)
    for m in range(n_mods):
        (zdir / f"m{m}.zil").write_text(zil_module_src(m))
        (rdir / f"m{m}.rs").write_text(rust_module_src(m))
    write_mains(zdir, rdir, n_mods)
    return zdir, rdir


def run_zil_build(
    zil_bin: Path,
    src: Path,
    out_exe: Path,
    cache_dir: Path,
    *,
    opt: str,
    cgu: int,
    jobs: int,
    tmp_json: Path,
    env: dict[str, str],
    extra_flags: list[str] | None = None,
) -> dict[str, object]:
    cmd = [
        str(zil_bin),
        "build",
        str(src),
        "--opt",
        opt,
        "--codegen-units",
        str(cgu),
        "--codegen-jobs",
        str(jobs),
        "--object-cache",
        str(cache_dir),
        "--json",
        "-o",
        str(out_exe),
    ]
    if extra_flags:
        cmd.extend(extra_flags)
    dt_ms, rss_kib, rep = timed_wait_json(cmd, tmp_json, env)
    hits, misses, total_units = 0, 0, 0
    evicted_entries, evicted_bytes, evict_ns = 0, 0, 0
    if rep and rep.get("native_codegen"):
        nc = rep["native_codegen"]
        total_units = nc.get("actual_units", 0)
        evicted_entries = int(nc.get("cache_evicted_entries", 0) or 0)
        evicted_bytes = int(nc.get("cache_evicted_bytes", 0) or 0)
        evict_ns = int(nc.get("cache_evict_ns", 0) or 0)
        for obj_s in nc.get("object_reports", []):
            is_hit = (
                obj_s.get("input_kind") == "object-cache-hit"
                if isinstance(obj_s, dict)
                else ("object-cache-hit" in str(obj_s))
            )
            if is_hit:
                hits += 1
            else:
                misses += 1
    miss_rate = (misses / total_units * 100.0) if total_units else 0.0
    return {
        "ms": round(dt_ms, 2),
        "rss_mb": round(rss_kib / 1024.0, 2),
        "units": total_units,
        "hits": hits,
        "misses": misses,
        "miss_pct": round(miss_rate, 2),
        "cache_evicted_entries": evicted_entries,
        "cache_evicted_bytes": evicted_bytes,
        "cache_evict_ns": evict_ns,
        "disk_cache": rep.get("disk_cache") if rep else None,
        "verification_runs": rep.get("verification_runs") if rep else None,
    }


def run_rust_build(
    rustc_bin: Path,
    src: Path,
    out_exe: Path,
    inc_dir: Path,
    *,
    opt: str,
    cgu: int,
    tmp_json: Path,
    env: dict[str, str],
) -> dict[str, object]:
    opt_lvl = "0" if opt == "O0" else "2"
    cmd = [
        str(rustc_bin),
        "--edition=2024",
        "-C",
        f"opt-level={opt_lvl}",
        "-C",
        "debuginfo=0",
        "-C",
        "overflow-checks=yes",
        "-C",
        "panic=abort",
        "-C",
        f"codegen-units={cgu}",
        "-C",
        f"incremental={inc_dir}",
        str(src),
        "-o",
        str(out_exe),
    ]
    dt_ms, rss_kib, _ = timed_wait_json(cmd, tmp_json, env)
    return {"ms": round(dt_ms, 2), "rss_mb": round(rss_kib / 1024.0, 2)}


def fmt_mb(n_bytes: int) -> str:
    return f"{n_bytes / (1024 * 1024):6.2f}MB"


def run_scale_suite(
    zil_bin: Path,
    rustc_bin: Path,
    scales: list[int],
    opt: str,
    jobs: int,
    samples: int,
    extra_flags: list[str],
    env: dict[str, str],
) -> dict[str, object]:
    n_samples = max(1, samples)
    print(
        f"\n================ EXPERIMENT A: MULTI-POINT CONCURRENT EDITS ({opt}, jobs={jobs}, samples={n_samples}) ================"
    )
    out_data: dict[str, object] = {}
    for n_mods in scales:
        cgu = 16 if n_mods <= 100 else (32 if n_mods <= 500 else 64)
        rows: list[dict[str, object]] = []
        with tempfile.TemporaryDirectory(prefix=f"zil_scale_{n_mods}_") as td_s:
            td = Path(td_s)
            zdir, rdir = generate_projects(td, n_mods)
            z_out_dir = td / "zil_target"
            r_out_dir = td / "rust_target"
            z_cache = z_out_dir / "objcache"
            r_inc = r_out_dir / "incremental"
            z_out_dir.mkdir()
            r_out_dir.mkdir()
            tmp_json = td / "out.json"

            print(f"\n--- {n_mods} modules (CGU={cgu}, opt={opt}, debuginfo=0, zil_jobs={jobs}, samples={n_samples}) ---")
            print(
                f"{'Scenario':<28} | {'ZIL ms':>8} {'Rust ms':>8} {'Z/R':>6} | "
                f"{'Recomp':>7} {'Miss%':>6} | {'RSS Z/R MB':>12} | {'Cache Z/R':>17} | {'Total Z/R':>17}"
            )
            print("-" * 130)

            def measure_samples(label: str, mutate_fn) -> None:
                z_runs, r_runs = [], []
                for s_idx in range(n_samples):
                    mutate_fn(s_idx)
                    zr = run_zil_build(
                        zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                        opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
                    )
                    rr = run_rust_build(
                        rustc_bin, rdir / "main.rs", r_out_dir / "app", r_inc,
                        opt=opt, cgu=cgu, tmp_json=tmp_json, env=env,
                    )
                    z_runs.append(zr)
                    r_runs.append(rr)
                z_med_ms = statistics.median(float(x["ms"]) for x in z_runs)
                r_med_ms = statistics.median(float(x["ms"]) for x in r_runs)
                z_rss_med = statistics.median(float(x["rss_mb"]) for x in z_runs)
                r_rss_med = statistics.median(float(x["rss_mb"]) for x in r_runs)
                last_z = z_runs[-1]
                zc_b, zc_f = dir_stats(z_cache)
                rc_b, rc_f = dir_stats(r_inc)
                zt_b, _ = dir_stats(z_out_dir)
                rt_b, _ = dir_stats(r_out_dir)
                ratio = z_med_ms / r_med_ms
                print(
                    f"{label:<28} | {z_med_ms:8.1f} {r_med_ms:8.1f} {ratio:5.2f}x | "
                    f"{last_z['misses']:2d}/{last_z['units']:<4d} {last_z['miss_pct']:5.1f}% | "
                    f"{z_rss_med:5.1f}/{r_rss_med:<6.1f} | "
                    f"{fmt_mb(zc_b)}/{fmt_mb(rc_b)} | {fmt_mb(zt_b)}/{fmt_mb(rt_b)}"
                )
                rows.append({
                    "scenario": label,
                    "samples": n_samples,
                    "zil_median_ms": round(z_med_ms, 2),
                    "rust_median_ms": round(r_med_ms, 2),
                    "zil_raw_ms": [x["ms"] for x in z_runs],
                    "rust_raw_ms": [x["ms"] for x in r_runs],
                    "zil_last": last_z,
                    "rust_last": r_runs[-1],
                    "ratio_z_over_r": round(ratio, 3),
                    "disk_bytes": {
                        "zil_cache": zc_b,
                        "zil_cache_files": zc_f,
                        "zil_total": zt_b,
                        "rust_incremental": rc_b,
                        "rust_incremental_files": rc_f,
                        "rust_total": rt_b,
                    },
                })

            def cold_mutate(s_idx: int) -> None:
                if s_idx > 0:
                    shutil.rmtree(z_cache, ignore_errors=True)
                    shutil.rmtree(r_inc, ignore_errors=True)

            measure_samples("1. cold_build", cold_mutate)
            measure_samples("2. warm_noop", lambda _: None)

            def priv_body(s_idx: int) -> None:
                (zdir / "m0.zil").write_text(zil_module_src(0, salt=10 + s_idx))
                (rdir / "m0.rs").write_text(rust_module_src(0, salt=10 + s_idx))

            measure_samples("3a. priv_edit_1_body", priv_body)

            def priv_add_fn(s_idx: int) -> None:
                (zdir / "m0.zil").write_text(zil_module_src(0, salt=50 + s_idx, extra_helper=True))
                (rdir / "m0.rs").write_text(rust_module_src(0, salt=50 + s_idx, extra_helper=True))

            measure_samples("3b. priv_edit_1_add_fn", priv_add_fn)

            def add_mod(s_idx: int) -> None:
                mod_name = f"m_extra_{s_idx}"
                (zdir / f"{mod_name}.zil").write_text(
                    f"pub fn compute(x: i64) -> i64 {{\n  return x + {19 + s_idx};\n}}\n"
                )
                (rdir / f"{mod_name}.rs").write_text(
                    f"pub fn compute(x: i64) -> i64 {{\n  x + {19 + s_idx}\n}}\n"
                )
                write_mains(zdir, rdir, n_mods, extra_mod=mod_name)

            measure_samples("3c. add_new_module", add_mod)

            def rem_mod(s_idx: int) -> None:
                if s_idx > 0:
                    add_mod(s_idx)
                    run_zil_build(
                        zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                        opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
                    )
                    run_rust_build(
                        rustc_bin, rdir / "main.rs", r_out_dir / "app", r_inc,
                        opt=opt, cgu=cgu, tmp_json=tmp_json, env=env,
                    )
                write_mains(zdir, rdir, n_mods)

            measure_samples("3d. remove_module", rem_mod)

            k10 = max(1, n_mods // 10)
            k30 = max(1, (n_mods * 3) // 10)

            def edit_10_clust(s_idx: int) -> None:
                for m in range(k10):
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=100 + s_idx))
                    (rdir / f"m{m}.rs").write_text(rust_module_src(m, salt=100 + s_idx))

            measure_samples("4a. priv_edit_10%_clustered", edit_10_clust)

            def edit_10_scat(s_idx: int) -> None:
                rng = random.Random(42 + s_idx)
                for m in rng.sample(range(n_mods), k10):
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=200 + s_idx))
                    (rdir / f"m{m}.rs").write_text(rust_module_src(m, salt=200 + s_idx))

            measure_samples("4b. priv_edit_10%_scattered", edit_10_scat)

            def edit_30_clust(s_idx: int) -> None:
                for m in range(k30):
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=300 + s_idx))
                    (rdir / f"m{m}.rs").write_text(rust_module_src(m, salt=300 + s_idx))

            measure_samples("5a. priv_edit_30%_clustered", edit_30_clust)

            def edit_30_scat(s_idx: int) -> None:
                rng = random.Random(142 + s_idx)
                for m in rng.sample(range(n_mods), k30):
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=400 + s_idx))
                    (rdir / f"m{m}.rs").write_text(rust_module_src(m, salt=400 + s_idx))

            measure_samples("5b. priv_edit_30%_scattered", edit_30_scat)

            def iface_edit(s_idx: int) -> None:
                extra_p = (s_idx % 2) == 0
                (zdir / "m9.zil").write_text(zil_module_src(9, salt=500 + s_idx, extra_param=extra_p))
                (rdir / "m9.rs").write_text(rust_module_src(9, salt=500 + s_idx, extra_param=extra_p))
                write_mains(zdir, rdir, n_mods, iface_tail=(9 if extra_p else None))

            measure_samples("6. public_iface_edit", iface_edit)

            out_data[str(n_mods)] = {
                "cgu": cgu,
                "samples": n_samples,
                "rows": rows,
                "end_zil_manifest_count": len(dir_manifest(z_out_dir)),
                "end_rust_manifest_count": len(dir_manifest(r_out_dir)),
            }
    return out_data


def run_multi_round_disk_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    rounds: int,
    opt: str,
    jobs: int,
    modes: list[str],
    extra_flags: list[str],
    env: dict[str, str],
) -> dict[str, object]:
    cgu = 16 if n_mods <= 100 else (32 if n_mods <= 500 else 64)
    print(f"\n================ EXPERIMENT B: {rounds}-ROUND DISK GROWTH ({n_mods} mods, {opt}, CGU={cgu}, jobs={jobs}) ================")
    summary: dict[str, object] = {}
    for mode in modes:
        with tempfile.TemporaryDirectory(prefix=f"zil_disk_{mode}_") as td_s:
            td = Path(td_s)
            zdir, rdir = generate_projects(td, n_mods)
            z_out_dir = td / "zil_target"
            r_out_dir = td / "rust_target"
            z_cache = z_out_dir / "objcache"
            r_inc = r_out_dir / "incremental"
            z_out_dir.mkdir()
            r_out_dir.mkdir()
            tmp_json = td / "out.json"

            run_zil_build(
                zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
            )
            run_rust_build(
                rustc_bin, rdir / "main.rs", r_out_dir / "app", r_inc,
                opt=opt, cgu=cgu, tmp_json=tmp_json, env=env,
            )
            zc0, zcf0 = dir_stats(z_cache)
            rc0, rcf0 = dir_stats(r_inc)

            z_ms_list, r_ms_list, z_hit_pcts = [], [], []
            k1 = max(1, n_mods // 100)
            k10 = max(1, n_mods // 10)
            k30 = max(1, (n_mods * 3) // 10)
            stride = max(1, n_mods // 10)
            for rd in range(1, rounds + 1):
                if mode == "edit_1pct_clustered":
                    start = (rd % 10) * stride
                    mods = list(range(start, min(start + k1, n_mods)))
                elif mode == "edit_10pct_clustered":
                    start = (rd % 10) * stride
                    mods = list(range(start, min(start + k10, n_mods)))
                elif mode == "edit_30pct_clustered":
                    start = (rd % 7) * stride
                    mods = list(range(start, min(start + k30, n_mods)))
                else:
                    mods = []
                for m in mods:
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=rd))
                    (rdir / f"m{m}.rs").write_text(rust_module_src(m, salt=rd))
                zr = run_zil_build(
                    zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                    opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
                )
                rr = run_rust_build(
                    rustc_bin, rdir / "main.rs", r_out_dir / "app", r_inc,
                    opt=opt, cgu=cgu, tmp_json=tmp_json, env=env,
                )
                z_ms_list.append(float(zr["ms"]))
                r_ms_list.append(float(rr["ms"]))
                z_hit_pcts.append(100.0 - float(zr["miss_pct"]))

            zc1, zcf1 = dir_stats(z_cache)
            rc1, rcf1 = dir_stats(r_inc)
            zt1, _ = dir_stats(z_out_dir)
            rt1, _ = dir_stats(r_out_dir)
            z_growth_kb = (zc1 - zc0) / 1024.0 / max(1, rounds)
            r_growth_kb = (rc1 - rc0) / 1024.0 / max(1, rounds)
            print(
                f"  {mode:<22} | "
                f"Cache Z: {fmt_mb(zc0)}({zcf0:3d}f)->{fmt_mb(zc1)}({zcf1:4d}f) [+{z_growth_kb:5.1f}KB/rd] | "
                f"Inc R: {fmt_mb(rc0)}({rcf0:3d}f)->{fmt_mb(rc1)}({rcf1:4d}f) [+{r_growth_kb:5.1f}KB/rd] | "
                f"Tot Z/R: {fmt_mb(zt1)}/{fmt_mb(rt1)} | "
                f"Z hit={statistics.mean(z_hit_pcts):5.1f}% | "
                f"med ms Z/R={statistics.median(z_ms_list):5.1f}/{statistics.median(r_ms_list):5.1f}"
            )
            summary[mode] = {
                "zil_cache_start_bytes": zc0,
                "zil_cache_end_bytes": zc1,
                "zil_total_end_bytes": zt1,
                "rust_inc_start_bytes": rc0,
                "rust_inc_end_bytes": rc1,
                "rust_total_end_bytes": rt1,
                "zil_mean_hit_pct": round(statistics.mean(z_hit_pcts), 2),
                "zil_median_ms": round(statistics.median(z_ms_list), 2),
                "rust_median_ms": round(statistics.median(r_ms_list), 2),
                "zil_raw_ms": z_ms_list,
                "rust_raw_ms": r_ms_list,
            }
    return summary


def run_eviction_suite(
    zil_bin: Path,
    n_mods: int,
    rounds: int,
    opt: str,
    jobs: int,
    budgets_mb: list[int],
    env: dict[str, str],
) -> dict[str, object]:
    cgu = 16 if n_mods <= 100 else (32 if n_mods <= 500 else 64)
    budget_desc = ",".join(f"{b}MB" if b > 0 else "uncapped" for b in budgets_mb)
    print(
        f"\n================ EXPERIMENT C: BOUNDED CACHE EVICTION ({n_mods} mods, {rounds} rds, 30% edits, {opt}, CGU={cgu}, budgets=[{budget_desc}]) ================"
    )
    out: dict[str, object] = {}
    with tempfile.TemporaryDirectory(prefix=f"zil_evict_{n_mods}_") as td_s:
        td = Path(td_s)
        zdir, _ = generate_projects(td, n_mods)
        tmp_json = td / "out.json"
        for idx_b, cap_mb in enumerate(budgets_mb):
            label = "uncapped (0MB)" if cap_mb == 0 else f"soft-LRU ({cap_mb}MB)"
            extra_flags = ["--object-cache-max-mb", str(cap_mb)]
            z_out_dir = td / f"out_b{idx_b}_{cap_mb}"
            z_cache = z_out_dir / "objcache"
            z_out_dir.mkdir(parents=True, exist_ok=True)
            for m in range(n_mods):
                (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=0))
            run_zil_build(
                zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
            )
            peak_cache_b = 0
            evict_rounds = 0
            evicted_entries_total = 0
            evicted_bytes_total = 0
            evict_ns_total = 0
            ms_all, ms_first, ms_last, hit_last = [], [], [], []
            k30 = max(1, (n_mods * 3) // 10)
            window = min(20, max(1, rounds // 3))
            for rd in range(1, rounds + 1):
                start = (rd % 7) * max(1, n_mods // 10)
                mods = list(range(start, min(start + k30, n_mods)))
                for m in mods:
                    (zdir / f"m{m}.zil").write_text(zil_module_src(m, salt=rd))
                zr = run_zil_build(
                    zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                    opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
                )
                cb, _ = dir_stats(z_cache)
                if cb > peak_cache_b:
                    peak_cache_b = cb
                ev_n = int(zr["cache_evicted_entries"])
                if ev_n > 0:
                    evict_rounds += 1
                    evicted_entries_total += ev_n
                    evicted_bytes_total += int(zr["cache_evicted_bytes"])
                evict_ns_total += int(zr["cache_evict_ns"])
                ms_val = float(zr["ms"])
                ms_all.append(ms_val)
                if rd <= window:
                    ms_first.append(ms_val)
                if rd > rounds - window:
                    ms_last.append(ms_val)
                    hit_last.append(100.0 - float(zr["miss_pct"]))
            warm = run_zil_build(
                zil_bin, zdir / "main.zil", z_out_dir / "app", z_cache,
                opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_json, env=env, extra_flags=extra_flags,
            )
            end_cb, end_cf = dir_stats(z_cache)
            end_tot, _ = dir_stats(z_out_dir)
            p95 = sorted(ms_all)[int(len(ms_all) * 0.95)]
            evict_ms_total = evict_ns_total / 1e6
            print(
                f"  {label:<18} | end={fmt_mb(end_cb)}({end_cf:5d}f) peak={fmt_mb(peak_cache_b)} "
                f"tot={fmt_mb(end_tot)} | evict={evicted_entries_total:4d} objs/{evict_rounds:2d} rds "
                f"({evicted_bytes_total/(1024*1024):5.1f}MB, {evict_ms_total:5.1f}ms) | "
                f"last={statistics.median(ms_last):5.1f}ms p95={p95:5.1f}ms | "
                f"post_warm={warm['ms']:5.1f}ms (hit={100.0 - float(warm['miss_pct']):5.1f}%)"
            )
            out[label] = {
                "budget_mb": cap_mb,
                "end_cache_bytes": end_cb,
                "end_cache_files": end_cf,
                "peak_cache_bytes": peak_cache_b,
                "end_total_bytes": end_tot,
                "evict_rounds": evict_rounds,
                "evicted_entries_total": evicted_entries_total,
                "evicted_bytes_total": evicted_bytes_total,
                "evict_ms_total": round(evict_ms_total, 2),
                "first_median_ms": round(statistics.median(ms_first), 2),
                "last_median_ms": round(statistics.median(ms_last), 2),
                "p95_ms": round(p95, 2),
                "last_hit_pct": round(statistics.mean(hit_last), 2),
                "post_warm_ms": warm["ms"],
                "post_warm_hit_pct": round(100.0 - float(warm["miss_pct"]), 2),
            }
    return out


def run_multiprocess_suite(
    zil_bin: Path,
    workers: int,
    rounds: int,
    n_mods: int,
    opt: str,
    max_mb: int,
    env: dict[str, str],
) -> dict[str, object]:
    cgu = 16
    print(
        f"\n================ EXPERIMENT D: MULTI-PROCESS SHARED CACHE ({workers} procs x {rounds} rds, {n_mods} mods, {opt}, CGU={cgu}, cap={max_mb}MB) ================"
    )
    with tempfile.TemporaryDirectory(prefix="zil_mp_bench_") as td_s:
        td = Path(td_s)
        shared_cache = td / "shared_objcache"
        shared_cache.mkdir()

        def worker_task(wid: int) -> dict[str, object]:
            wdir = td / f"worker_{wid}"
            wdir.mkdir()
            out_exe = wdir / "app"
            tmp_json = wdir / "out.json"
            # Shared deterministic base modules across all workers + worker-private module
            for m in range(n_mods):
                (wdir / f"m{m}.zil").write_text(zil_module_src(m, salt=0))
            times: list[float] = []
            hits_total = 0
            units_total = 0
            for rd in range(rounds):
                salt = wid * 1000 + rd
                (wdir / f"m{wid % n_mods}.zil").write_text(zil_module_src(wid % n_mods, salt=salt))
                group_tails = [min(g + 9, n_mods - 1) for g in range(0, n_mods, 10)]
                z_imports = "\n".join(f"import m{t};" for t in group_tails)
                z_calls = "\n".join(f"  sum = sum + m{t}.compute(sum % 997);" for t in group_tails)
                (wdir / "main.zil").write_text(
                    f"{z_imports}\npub fn main() -> i32 {{\n  var sum: i64 = 1;\n{z_calls}\n  return i32(sum % 127);\n}}\n"
                )
                zr = run_zil_build(
                    zil_bin, wdir / "main.zil", out_exe, shared_cache,
                    opt=opt, cgu=cgu, jobs=2, tmp_json=tmp_json, env=env,
                    extra_flags=["--object-cache-max-mb", str(max_mb)],
                )
                # Verify produced binary actually executes cleanly.
                run_rc = subprocess.run([str(out_exe)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode
                if run_rc < 0:
                    raise RuntimeError(f"worker {wid} rd {rd} binary crashed with signal {-run_rc}")
                times.append(float(zr["ms"]))
                hits_total += int(zr["hits"])
                units_total += int(zr["units"])
            return {
                "worker": wid,
                "builds": rounds,
                "median_ms": round(statistics.median(times), 2),
                "hit_pct": round((hits_total / units_total * 100.0) if units_total else 0.0, 2),
            }

        t0 = time.perf_counter()
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
            futs = [pool.submit(worker_task, wid) for wid in range(workers)]
            worker_results = [f.result() for f in futs]
        wall_ms = (time.perf_counter() - t0) * 1000.0
        end_cb, end_cf = dir_stats(shared_cache)
        leaked_stages = [p.name for p in shared_cache.iterdir() if p.name.startswith(".stage-")]
        total_builds = workers * rounds
        print(
            f"  {total_builds}/{total_builds} concurrent OS builds passed in {wall_ms:.1f}ms wall "
            f"| endCache={fmt_mb(end_cb)}({end_cf}f) | leaked_stages={len(leaked_stages)}"
        )
        for wr in worker_results:
            print(f"    worker {wr['worker']}: {wr['builds']} builds, med={wr['median_ms']}ms, hit={wr['hit_pct']}%")
        return {
            "workers": workers,
            "rounds_per_worker": rounds,
            "total_builds": total_builds,
            "wall_ms": round(wall_ms, 2),
            "end_cache_bytes": end_cb,
            "end_cache_files": end_cf,
            "leaked_stages": leaked_stages,
            "worker_results": worker_results,
        }


def run_generics_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment E: Generics + ADT + Trait monomorphization across N modules (cold, warm, 1-edit)."""
    cgu = 16 if n_mods <= 100 else 32
    r_opt = "0" if opt == "O0" else "2"
    print(f"\n================ EXPERIMENT E: GENERICS + ADT + TRAIT MONOMORPHIZATION ({n_mods} mods, {opt}, CGU={cgu}, jobs={jobs}, samples={samples}) ================")
    with tempfile.TemporaryDirectory(prefix="zil_gen_bench_") as td:
        root = Path(td)
        gz = root / "gen_zil"
        gr = root / "gen_rs"
        gz.mkdir()
        gr.mkdir()
        (gz / "core_gen.zil").write_text(
            "pub trait Reducer {\n"
            "    fn reduce(self: &Self, acc: i64) -> i64;\n"
            "}\n"
            "pub fn apply_pair<A: Value, B: Value>(a: A, b: B) -> (B, A) {\n"
            "    return (b, a)\n"
            "}\n"
            "pub fn identity<T: Value>(v: T) -> T {\n"
            "    return v\n"
            "}\n"
        )
        (gr / "core_gen.rs").write_text(
            "pub trait Reducer {\n"
            "    fn reduce(&self, acc: i64) -> i64;\n"
            "}\n"
            "#[inline(never)]\n"
            "pub fn apply_pair<A, B>(a: A, b: B) -> (B, A) { (b, a) }\n"
            "#[inline(never)]\n"
            "pub fn identity<T>(v: T) -> T { v }\n"
        )

        def write_mod(i: int, salt: int = 0) -> None:
            (gz / f"g{i}.zil").write_text(
                f"import core_gen;\n"
                f"pub struct Rec{i} {{ a: i64, b: i64, c: i64 }}\n"
                f"impl core_gen.Reducer for Rec{i} {{\n"
                f"    fn reduce(self: &Self, acc: i64) -> i64 {{\n"
                f"        return acc + self.a * 3 + self.b + self.c + {i + 1 + salt}\n"
                f"    }}\n"
                f"}}\n"
                f"pub fn run(x: i64) -> i64 {{\n"
                f"    let r = core_gen.identity::<Rec{i}>(Rec{i} {{ a: x + {i + salt}, b: x * 2, c: {(i % 19) + 1} }})\n"
                f"    let p = core_gen.apply_pair::<Rec{i}, i64>(r, x + {i + 7})\n"
                f"    let (k, r2) = p\n"
                f"    return r2.reduce(k)\n"
                f"}}\n"
            )
            (gr / f"g{i}.rs").write_text(
                f"use crate::core_gen::{{Reducer, apply_pair, identity}};\n"
                f"pub struct Rec{i} {{ pub a: i64, pub b: i64, pub c: i64 }}\n"
                f"impl Reducer for Rec{i} {{\n"
                f"    #[inline(never)]\n"
                f"    fn reduce(&self, acc: i64) -> i64 {{\n"
                f"        acc.wrapping_add(self.a.wrapping_mul(3)).wrapping_add(self.b).wrapping_add(self.c).wrapping_add({i + 1 + salt})\n"
                f"    }}\n"
                f"}}\n"
                f"#[inline(never)]\n"
                f"pub fn run(x: i64) -> i64 {{\n"
                f"    let r = identity::<Rec{i}>(Rec{i} {{ a: x.wrapping_add({i + salt}), b: x.wrapping_mul(2), c: {(i % 19) + 1} }});\n"
                f"    let (k, r2) = apply_pair::<Rec{i}, i64>(r, x.wrapping_add({i + 7}));\n"
                f"    r2.reduce(k)\n"
                f"}}\n"
            )

        z_imps, z_calls = ["import core_gen;"], []
        r_mods, r_calls = ["mod core_gen;"], []
        for i in range(n_mods):
            write_mod(i, salt=0)
            z_imps.append(f"import g{i};")
            z_calls.append(f"    acc = g{i}.run(acc % 997);")
            r_mods.append(f"mod g{i};")
            r_calls.append(f"    acc = g{i}::run(acc % 997);")
        (gz / "main.zil").write_text(
            "\n".join(z_imps) + "\n\nfn main() -> i64 {\n    var acc: i64 = 1;\n" + "\n".join(z_calls) + "\n    return acc % 100;\n}\n"
        )
        (gr / "main.rs").write_text(
            "\n".join(r_mods) + "\n\nfn main() {\n    let mut acc: i64 = 1;\n" + "\n".join(r_calls) + "\n    std::process::exit((acc % 100) as i32);\n}\n"
        )

        z_cache = root / "z_cache"
        z_out = root / "z_app"
        r_inc = root / "r_inc"
        r_out = root / "r_app"
        tmp_out = root / "cmd.out"

        def run_zil() -> dict[str, object]:
            return run_zil_build(
                zil_bin, gz / "main.zil", z_out, z_cache,
                opt=opt, cgu=cgu, jobs=jobs, tmp_json=tmp_out, env=env,
            )

        def run_rust() -> dict[str, object]:
            return run_rust_build(
                rustc_bin, gr / "main.rs", r_out, r_inc,
                opt=opt, cgu=cgu, tmp_json=tmp_out, env=env,
            )

        # Cold build
        cold_z_ms, cold_r_ms = [], []
        last_z, last_r = {}, {}
        for _ in range(samples):
            shutil.rmtree(z_cache, ignore_errors=True)
            shutil.rmtree(r_inc, ignore_errors=True)
            last_z = run_zil()
            last_r = run_rust()
            cold_z_ms.append(float(last_z["ms"]))
            cold_r_ms.append(float(last_r["ms"]))
        z_rc = subprocess.run([str(z_out)]).returncode
        r_rc = subprocess.run([str(r_out)]).returncode
        if z_rc != r_rc:
            raise RuntimeError(f"generics exit code mismatch: zil={z_rc} vs rust={r_rc}")

        # Warm no-op
        warm_z_ms, warm_r_ms = [], []
        for _ in range(samples):
            last_z = run_zil()
            last_r = run_rust()
            warm_z_ms.append(float(last_z["ms"]))
            warm_r_ms.append(float(last_r["ms"]))

        # Single-module private edit
        edit_z_ms, edit_r_ms = [], []
        for rep in range(samples):
            write_mod(0, salt=rep + 1)
            last_z = run_zil()
            last_r = run_rust()
            edit_z_ms.append(float(last_z["ms"]))
            edit_r_ms.append(float(last_r["ms"]))

        rows = []
        for name, zs, rs in [
            ("1. cold_build", cold_z_ms, cold_r_ms),
            ("2. warm_noop", warm_z_ms, warm_r_ms),
            ("3. priv_edit_1_mod", edit_z_ms, edit_r_ms),
        ]:
            zm = statistics.median(zs)
            rm = statistics.median(rs)
            ratio = zm / rm if rm > 0 else 0.0
            print(f"  {name:<22} | ZIL={zm:6.1f}ms  Rust={rm:6.1f}ms  ({ratio:.2f}x)")
            rows.append({
                "scenario": name,
                "zil_ms_median": round(zm, 2),
                "rust_ms_median": round(rm, 2),
                "ratio_zil_over_rust": round(ratio, 3),
                "zil_samples_ms": [round(x, 2) for x in zs],
                "rust_samples_ms": [round(x, 2) for x in rs],
            })
        return {
            "modules": n_mods,
            "opt": opt,
            "cgu": cgu,
            "jobs": jobs,
            "samples": samples,
            "verified_exit_code": z_rc,
            "rows": rows,
        }


def run_frontend_cache_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment F: large-project frontend incremental cache comparison
    (plain CLI --object-cache vs CLI --semantic-cache vs --resident vs rustc).
    """
    cgu = 16
    rs_opt = "0" if opt == "O0" else "2"
    print(f"\n=== Experiment F: {n_mods} modules ({opt}, jobs={jobs}, samples={samples}) — Semantic Cache & Resident ===")
    samples = max(1, samples)
    res: dict[str, dict[str, list[float]]] = {
        "rustc": {"cold": [], "warm": [], "priv_edit_1": []},
        "zil_plain_cli": {"cold": [], "warm": [], "priv_edit_1": []},
        "zil_semantic_cache": {"cold": [], "warm": [], "priv_edit_1": []},
        "zil_resident": {"cold": [], "warm": [], "priv_edit_1": []},
    }
    sem_cache_bytes_last = 0
    sem_cache_files_last = 0
    checks: dict[str, object] = {}

    for s in range(samples):
        work = Path(tempfile.mkdtemp(prefix=f"zil_bench_f_{n_mods}_{s}_"))
        try:
            z_src, r_src = generate_projects(work, n_mods)
            entry = z_src / "main.zil"
            z_out = work / "z_app"

            def run_zil(obj_cache: Path, sem_cache: Path | None = None) -> tuple[float, dict]:
                cmd = [
                    str(zil_bin), "build", str(entry),
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(obj_cache), "--json", "-o", str(z_out),
                ]
                if sem_cache is not None:
                    cmd += ["--semantic-cache", str(sem_cache)]
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"zil failed: {p.stderr}\n{p.stdout}")
                return dt, json.loads(p.stdout)

            # 1. Plain CLI (--object-cache)
            oc1 = work / "oc1"
            c1, _ = run_zil(oc1)
            w1, jw1 = run_zil(oc1)
            (z_src / "m500.zil").write_text(zil_module_src(500, salt=10 + s))
            e1, _ = run_zil(oc1)
            (z_src / "m500.zil").write_text(zil_module_src(500, salt=0))
            res["zil_plain_cli"]["cold"].append(c1)
            res["zil_plain_cli"]["warm"].append(w1)
            res["zil_plain_cli"]["priv_edit_1"].append(e1)

            # 2. CLI + --semantic-cache + --object-cache
            oc2 = work / "oc2"
            sc2 = work / "sc2"
            c2, _ = run_zil(oc2, sc2)
            w2, jw2 = run_zil(oc2, sc2)
            (z_src / "m500.zil").write_text(zil_module_src(500, salt=20 + s))
            e2, _ = run_zil(oc2, sc2)
            (z_src / "m500.zil").write_text(zil_module_src(500, salt=0))
            sem_cache_bytes_last, sem_cache_files_last = dir_stats(sc2)
            res["zil_semantic_cache"]["cold"].append(c2)
            res["zil_semantic_cache"]["warm"].append(w2)
            res["zil_semantic_cache"]["priv_edit_1"].append(e2)

            # 3. Resident session (--resident --resident-capacity 4096 --object-cache)
            oc3 = work / "oc3"
            proc = subprocess.Popen(
                [
                    str(zil_bin), "build", str(entry),
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc3), "-o", str(z_out),
                    "--resident", "--resident-capacity", "4096", "--json",
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc.stdin is not None and proc.stdout is not None
            ready = json.loads(proc.stdout.readline())
            if not ready.get("ready"):
                raise RuntimeError(f"resident not ready: {ready}")

            def res_compile() -> tuple[float, dict]:
                t0 = time.perf_counter()
                proc.stdin.write("compile\n")
                proc.stdin.flush()
                line = proc.stdout.readline()
                dt = (time.perf_counter() - t0) * 1000.0
                j = json.loads(line)
                rep = j.get("report", j)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"resident compile failed: {rep.get('status')} {rep.get('diagnostics')}")
                return dt, rep

            rc, _ = res_compile()
            rw, jrw = res_compile()
            (z_src / "m500.zil").write_text(zil_module_src(500, salt=30 + s))
            re1, _ = res_compile()
            proc.stdin.write("quit\n")
            proc.stdin.flush()
            proc.wait(timeout=10)
            res["zil_resident"]["cold"].append(rc)
            res["zil_resident"]["warm"].append(rw)
            res["zil_resident"]["priv_edit_1"].append(re1)

            checks = {
                "plain_warm_link_skipped": bool(jw1.get("native_codegen", {}).get("link_skipped")),
                "sem_warm_cache_hit": bool(jw2.get("cache_hit")),
                "sem_warm_verification_runs": int(jw2.get("verification_runs", 0)),
                "sem_warm_link_skipped": bool(jw2.get("native_codegen", {}).get("link_skipped")),
                "res_warm_cache_hit": bool(jrw.get("cache_hit")),
                "res_warm_verification_runs": int(jrw.get("verification_runs", 0)),
                "res_warm_link_skipped": bool(jrw.get("native_codegen", {}).get("link_skipped")),
            }

            # 4. Rust baseline
            rs_out = work / "rs_app"
            rs_inc = work / "rs_inc"

            def run_rs() -> float:
                cmd = [
                    str(rustc_bin), str(r_src / "main.rs"), "-o", str(rs_out),
                    "-C", f"opt-level={rs_opt}", "-C", "debuginfo=0",
                    "-C", "overflow-checks=yes", "-C", "panic=abort",
                    "-C", f"codegen-units={cgu}", "-C", f"incremental={rs_inc}",
                ]
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"rustc failed: {p.stderr}")
                return dt

            res["rustc"]["cold"].append(run_rs())
            res["rustc"]["warm"].append(run_rs())
            (r_src / "m500.rs").write_text(rust_module_src(500, salt=10 + s))
            res["rustc"]["priv_edit_1"].append(run_rs())
        finally:
            shutil.rmtree(work, ignore_errors=True)

    summary: dict[str, dict[str, float]] = {}
    for mode, buckets in res.items():
        summary[mode] = {k: round(statistics.median(v), 2) for k, v in buckets.items()}

    rs_m = summary["rustc"]
    for mode in ("rustc", "zil_plain_cli", "zil_semantic_cache", "zil_resident"):
        m = summary[mode]
        if mode == "rustc":
            print(f"  {mode:20s}: cold={m['cold']:6.1f}ms  warm={m['warm']:6.1f}ms  priv_edit_1={m['priv_edit_1']:6.1f}ms")
        else:
            print(
                f"  {mode:20s}: cold={m['cold']:6.1f}ms ({m['cold']/rs_m['cold']:.2f}x)  "
                f"warm={m['warm']:6.1f}ms ({m['warm']/rs_m['warm']:.2f}x)  "
                f"priv_edit_1={m['priv_edit_1']:6.1f}ms ({m['priv_edit_1']/rs_m['priv_edit_1']:.2f}x)"
            )
    print(f"  semantic_cache disk: {fmt_mb(sem_cache_bytes_last)} ({sem_cache_files_last} files) | checks={checks}")
    return {
        "n_mods": n_mods,
        "opt": opt,
        "samples": samples,
        "median_ms": summary,
        "raw_ms": res,
        "semantic_cache_bytes": sem_cache_bytes_last,
        "semantic_cache_files": sem_cache_files_last,
        "checks": checks,
    }


def _dag_layer_counts(n_mods: int) -> tuple[int, int, int, int]:
    """Splits `n_mods` (including `main`) into 4 realistic engineering layers:
    Core (~4%), Domain (~16%), Services (~30%), Features (~50%).
    """
    n_core = max(4, round(n_mods * 0.04))
    n_dom = max(8, round(n_mods * 0.16))
    n_svc = max(12, round(n_mods * 0.30))
    n_feat = max(16, n_mods - 1 - n_core - n_dom - n_svc)
    return n_core, n_dom, n_svc, n_feat


def _dag_zil_feat_src(
    i: int,
    n_svc: int,
    *,
    salt: int = 0,
    extra_helper: bool = False,
    svc1_extra_arg: bool = False,
) -> str:
    s1 = i % n_svc
    s2 = (i * 13 + 7) % n_svc
    if s2 == s1:
        s2 = (s1 + 1) % n_svc
    helper_def = ""
    priv_body = f"return x + {i + 2 + salt}"
    if extra_helper:
        helper_def = f"fn feat_extra_{i}(z: i64) -> i64 {{ return z + {i + 5 + salt} }}\n"
        priv_body = f"return feat_extra_{i}(x)"
    call_s1 = (
        f"svc_{s1}.svc_run_{s1}(feat_priv_{i}(x), 1)"
        if (svc1_extra_arg and s1 == 1)
        else f"svc_{s1}.svc_run_{s1}(feat_priv_{i}(x))"
    )
    call_s2 = (
        f"svc_{s2}.svc_run_{s2}(x, 1)"
        if (svc1_extra_arg and s2 == 1)
        else f"svc_{s2}.svc_run_{s2}(x)"
    )
    return (
        f"import svc_{s1}\nimport svc_{s2}\n"
        f"{helper_def}"
        f"fn feat_priv_{i}(x: i64) -> i64 {{ {priv_body} }}\n"
        f"pub fn feat_go_{i}(x: i64) -> i64 {{\n"
        f"  return {call_s1} + {call_s2}\n"
        f"}}\n"
    )


def _dag_rust_feat_src(
    i: int,
    n_svc: int,
    *,
    salt: int = 0,
    extra_helper: bool = False,
    svc1_extra_arg: bool = False,
) -> str:
    s1 = i % n_svc
    s2 = (i * 13 + 7) % n_svc
    if s2 == s1:
        s2 = (s1 + 1) % n_svc
    helper_def = ""
    priv_body = f"x + {i + 2 + salt}"
    if extra_helper:
        helper_def = f"fn feat_extra_{i}(z: i64) -> i64 {{ z + {i + 5 + salt} }}\n"
        priv_body = f"feat_extra_{i}(x)"
    call_s1 = (
        f"crate::svc_{s1}::svc_run_{s1}(feat_priv_{i}(x), 1)"
        if (svc1_extra_arg and s1 == 1)
        else f"crate::svc_{s1}::svc_run_{s1}(feat_priv_{i}(x))"
    )
    call_s2 = (
        f"crate::svc_{s2}::svc_run_{s2}(x, 1)"
        if (svc1_extra_arg and s2 == 1)
        else f"crate::svc_{s2}::svc_run_{s2}(x)"
    )
    return (
        f"{helper_def}"
        f"fn feat_priv_{i}(x: i64) -> i64 {{ {priv_body} }}\n"
        f"pub fn feat_go_{i}(x: i64) -> i64 {{\n"
        f"  {call_s1} + {call_s2}\n"
        f"}}\n"
    )


def _dag_zil_svc_src(i: int, n_dom: int, *, salt: int = 0, extra_param: bool = False) -> str:
    d1 = i % n_dom
    d2 = (i * 11 + 5) % n_dom
    if d2 == d1:
        d2 = (d1 + 1) % n_dom
    if extra_param:
        return (
            f"import dom_{d1}\nimport dom_{d2}\n"
            f"fn svc_priv_{i}(x: i64) -> i64 {{ return x * 3 + {i + salt} }}\n"
            f"pub fn svc_run_{i}(x: i64, bonus: i64) -> i64 {{\n"
            f"  return dom_{d1}.dom_eval_{d1}(svc_priv_{i}(x) + bonus) + dom_{d2}.dom_eval_{d2}(x)\n"
            f"}}\n"
        )
    return (
        f"import dom_{d1}\nimport dom_{d2}\n"
        f"fn svc_priv_{i}(x: i64) -> i64 {{ return x * 3 + {i + salt} }}\n"
        f"pub fn svc_run_{i}(x: i64) -> i64 {{\n"
        f"  return dom_{d1}.dom_eval_{d1}(svc_priv_{i}(x)) + dom_{d2}.dom_eval_{d2}(x)\n"
        f"}}\n"
    )


def _dag_rust_svc_src(i: int, n_dom: int, *, salt: int = 0, extra_param: bool = False) -> str:
    d1 = i % n_dom
    d2 = (i * 11 + 5) % n_dom
    if d2 == d1:
        d2 = (d1 + 1) % n_dom
    if extra_param:
        return (
            f"fn svc_priv_{i}(x: i64) -> i64 {{ x * 3 + {i + salt} }}\n"
            f"pub fn svc_run_{i}(x: i64, bonus: i64) -> i64 {{\n"
            f"  crate::dom_{d1}::dom_eval_{d1}(svc_priv_{i}(x) + bonus) + crate::dom_{d2}::dom_eval_{d2}(x)\n"
            f"}}\n"
        )
    return (
        f"fn svc_priv_{i}(x: i64) -> i64 {{ x * 3 + {i + salt} }}\n"
        f"pub fn svc_run_{i}(x: i64) -> i64 {{\n"
        f"  crate::dom_{d1}::dom_eval_{d1}(svc_priv_{i}(x)) + crate::dom_{d2}::dom_eval_{d2}(x)\n"
        f"}}\n"
    )


def _dag_zil_dom_src(i: int, n_core: int, *, salt: int = 0) -> str:
    c1 = i % n_core
    c2 = (i * 7 + 3) % n_core
    if c2 == c1:
        c2 = (c1 + 1) % n_core
    return (
        f"import core_{c1}\nimport core_{c2}\n"
        f"fn dom_priv_{i}(x: i64) -> i64 {{ return x + {i + 1 + salt} }}\n"
        f"pub fn dom_eval_{i}(x: i64) -> i64 {{\n"
        f"  let r1 = core_{c1}.make_{c1}(dom_priv_{i}(x))\n"
        f"  let r2 = core_{c2}.make_{c2}(x + 1)\n"
        f"  return core_{c1}.fold_{c1}(r1) + core_{c2}.fold_{c2}(r2)\n"
        f"}}\n"
    )


def _dag_rust_dom_src(i: int, n_core: int, *, salt: int = 0) -> str:
    c1 = i % n_core
    c2 = (i * 7 + 3) % n_core
    if c2 == c1:
        c2 = (c1 + 1) % n_core
    return (
        f"fn dom_priv_{i}(x: i64) -> i64 {{ x + {i + 1 + salt} }}\n"
        f"pub fn dom_eval_{i}(x: i64) -> i64 {{\n"
        f"  let r1 = crate::core_{c1}::make_{c1}(dom_priv_{i}(x));\n"
        f"  let r2 = crate::core_{c2}::make_{c2}(x + 1);\n"
        f"  crate::core_{c1}::fold_{c1}(r1) + crate::core_{c2}::fold_{c2}(r2)\n"
        f"}}\n"
    )


def _select_cross_layer_targets(
    n_core: int,
    n_dom: int,
    n_svc: int,
    n_feat: int,
    pct: float,
    *,
    clustered: bool = True,
) -> tuple[list[int], list[int], list[int]]:
    """Selects `round(total_mods * pct)` modules proportionally across dom/svc/feat layers."""
    total_mods = 1 + n_core + n_dom + n_svc + n_feat
    target = max(1, min(n_dom + n_svc + n_feat, round(total_mods * pct)))
    editable = n_dom + n_svc + n_feat
    k_dom = min(n_dom, round(target * (n_dom / editable)))
    k_svc = min(n_svc, round(target * (n_svc / editable)))
    k_feat = min(n_feat, max(0, target - k_dom - k_svc))
    while k_dom + k_svc + k_feat < target:
        if k_feat < n_feat:
            k_feat += 1
        elif k_svc < n_svc:
            k_svc += 1
        elif k_dom < n_dom:
            k_dom += 1
        else:
            break
    while k_dom + k_svc + k_feat > target:
        if k_feat > 0:
            k_feat -= 1
        elif k_svc > 0:
            k_svc -= 1
        else:
            k_dom -= 1

    def pick(limit: int, k: int) -> list[int]:
        if k <= 0:
            return []
        if clustered or k >= limit:
            return list(range(k))
        # Deterministic even spread across [0, limit)
        return sorted({(j * limit) // k for j in range(k)})

    return pick(n_dom, k_dom), pick(n_svc, k_svc), pick(n_feat, k_feat)


def read_proc_peak_rss_mb(pid: int) -> float | None:
    """Reads kernel-tracked peak RSS (`VmHWM`) in MiB for a live Linux process."""
    status_path = Path(f"/proc/{pid}/status")
    if not status_path.exists():
        return None
    try:
        for line in status_path.read_text().splitlines():
            if line.startswith("VmHWM:"):
                parts = line.split()
                if len(parts) >= 2:
                    return round(int(parts[1]) / 1024.0, 2)
    except OSError:
        return None
    return None


def run_binary_stdout(exe: Path) -> str:
    """Runs a compiled benchmark binary and returns its exact stripped stdout checksum."""
    p = subprocess.run([str(exe)], capture_output=True, text=True)
    if p.returncode != 0:
        raise RuntimeError(f"binary {exe} exited with {p.returncode}: {p.stderr}")
    return p.stdout.strip()


def bench_binary_runtime_ms(exe: Path, reps: int = 5) -> tuple[float, str]:
    """Runs `exe` `reps` times, checks consistent stdout, and returns `(median_ms, stdout)`."""
    times: list[float] = []
    out_ref: str | None = None
    for _ in range(reps):
        t0 = time.perf_counter()
        p = subprocess.run([str(exe)], capture_output=True, text=True)
        dt = (time.perf_counter() - t0) * 1000.0
        if p.returncode != 0:
            raise RuntimeError(f"binary {exe} exited with {p.returncode}: {p.stderr}")
        out = p.stdout.strip()
        if out_ref is None:
            out_ref = out
        elif out != out_ref:
            raise RuntimeError(f"non-deterministic binary output: {out_ref!r} vs {out!r}")
        times.append(dt)
    return round(statistics.median(times), 3), (out_ref or "")


def generate_realistic_dag_projects(work: Path, n_mods: int) -> tuple[Path, Path, tuple[int, int, int, int], list[int]]:
    """Generates semantically identical 4-layer engineering DAG projects in ZIL and Rust.

    Both ZIL (`--entry run_bench`, printing exact 64-bit `i64` via `printf`) and Rust
    (`println!("{}", acc)`) emit the exact full 64-bit checksum to stdout.
    Returns `(z_src, r_src, (n_core, n_dom, n_svc, n_feat), svc1_callers)`.
    """
    n_core, n_dom, n_svc, n_feat = _dag_layer_counts(n_mods)
    z_src = work / "zil_dag"
    r_src = work / "rs_dag"
    z_src.mkdir(parents=True, exist_ok=True)
    r_src.mkdir(parents=True, exist_ok=True)

    for i in range(n_core):
        (z_src / f"core_{i}.zil").write_text(
            f"pub struct CoreRec{i} {{ pub a: i64; pub b: i64 }}\n"
            f"pub fn make_{i}(x: i64) -> CoreRec{i} {{ return CoreRec{i} {{ a: x + {i + 1}, b: x * 2 + {i} }} }}\n"
            f"pub fn fold_{i}(r: CoreRec{i}) -> i64 {{ return r.a + r.b }}\n"
        )
        (r_src / f"core_{i}.rs").write_text(
            f"pub struct CoreRec{i} {{ pub a: i64, pub b: i64 }}\n"
            f"pub fn make_{i}(x: i64) -> CoreRec{i} {{ CoreRec{i} {{ a: x + {i + 1}, b: x * 2 + {i} }} }}\n"
            f"pub fn fold_{i}(r: CoreRec{i}) -> i64 {{ r.a + r.b }}\n"
        )

    for i in range(n_dom):
        (z_src / f"dom_{i}.zil").write_text(_dag_zil_dom_src(i, n_core))
        (r_src / f"dom_{i}.rs").write_text(_dag_rust_dom_src(i, n_core))

    for i in range(n_svc):
        (z_src / f"svc_{i}.zil").write_text(_dag_zil_svc_src(i, n_dom))
        (r_src / f"svc_{i}.rs").write_text(_dag_rust_svc_src(i, n_dom))

    svc1_callers: list[int] = []
    for i in range(n_feat):
        s1 = i % n_svc
        s2 = (i * 13 + 7) % n_svc
        if s2 == s1:
            s2 = (s1 + 1) % n_svc
        if s1 == 1 or s2 == 1:
            svc1_callers.append(i)
        (z_src / f"feat_{i}.zil").write_text(_dag_zil_feat_src(i, n_svc))
        (r_src / f"feat_{i}.rs").write_text(_dag_rust_feat_src(i, n_svc))

    z_main_lines = [f"import feat_{i}" for i in range(n_feat)]
    z_main_lines.append("pub fn run_bench() -> i64 {")
    z_main_lines.append("  var acc: i64 = 0")
    for i in range(n_feat):
        z_main_lines.append(f"  acc = acc + feat_{i}.feat_go_{i}(1)")
    z_main_lines.append("  return acc")
    z_main_lines.append("}")
    (z_src / "main.zil").write_text("\n".join(z_main_lines) + "\n")

    r_main_lines = (
        [f"mod core_{i};" for i in range(n_core)]
        + [f"mod dom_{i};" for i in range(n_dom)]
        + [f"mod svc_{i};" for i in range(n_svc)]
        + [f"mod feat_{i};" for i in range(n_feat)]
    )
    r_main_lines.append("fn main() {")
    r_main_lines.append("  let mut acc: i64 = 0;")
    for i in range(n_feat):
        r_main_lines.append(f"  acc += feat_{i}::feat_go_{i}(1);")
    r_main_lines.append('  println!("{}", acc);')
    r_main_lines.append("}")
    (r_src / "main.rs").write_text("\n".join(r_main_lines) + "\n")

    return z_src, r_src, (n_core, n_dom, n_svc, n_feat), svc1_callers


def run_with_peak_rss(cmd: list[str], env: dict[str, str]) -> tuple[float, float | None, str]:
    """Runs `cmd` and returns `(wall_ms, peak_rss_mb_or_none, stdout)` using `os.wait4`."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert proc.stdout is not None and proc.stderr is not None
    # Drain stdout/stderr before wait4 so large outputs never block the child pipe.
    stdout_chunks: list[str] = []
    stderr_chunks: list[str] = []
    import threading

    def _drain(stream, out_list: list[str]) -> None:
        out_list.append(stream.read())

    t_out = threading.Thread(target=_drain, args=(proc.stdout, stdout_chunks))
    t_err = threading.Thread(target=_drain, args=(proc.stderr, stderr_chunks))
    t_out.start()
    t_err.start()
    rss_mb: float | None = None
    if hasattr(os, "wait4"):
        _, status, rusage = os.wait4(proc.pid, 0)
        rc = os.waitstatus_to_exitcode(status)
        # Linux reports ru_maxrss in KiB; macOS reports bytes.
        divisor = (1024.0 * 1024.0) if platform.system() == "Darwin" else 1024.0
        if rusage.ru_maxrss > 0:
            rss_mb = round(rusage.ru_maxrss / divisor, 2)
        proc.returncode = rc
    else:
        rc = proc.wait()
    t_out.join()
    t_err.join()
    dt = (time.perf_counter() - t0) * 1000.0
    stdout = "".join(stdout_chunks)
    stderr = "".join(stderr_chunks)
    if rc != 0:
        raise RuntimeError(f"command failed ({rc}): {stderr}\n{stdout}")
    return dt, rss_mb, stdout


def run_realistic_dag_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment G (P11.1 hardened): Realistic 4-layer engineering DAG comparing
    rustc (-C incremental) vs ZIL (plain CLI, --semantic-cache, --resident) across
    7 edit scenarios with:
      - Identical edit salts across all 4 modes
      - Exact 64-bit stdout checksum parity verified after EVERY scenario (+ fresh no-cache ZIL check)
      - Cross-layer 10% total-module bulk edits (dom + svc + feat)
      - Uniform clean re-baseline across all 4 modes (including zil_plain_cli)
      - Honest resident startup_plus_cold_ms, VmHWM Peak RSS, and separate oc_res disk size
      - Compiled binary size comparison
    """
    cgu = 16
    rs_opt = "0" if opt == "O0" else "2"
    scenarios = (
        "cold",
        "warm",
        "leaf_priv_edit",
        "leaf_new_helper",
        "mid_dag_priv_edit",
        "mid_dag_pub_edit",
        "bulk_10pct_edit",
    )
    print(
        f"\n=== Experiment G: Realistic 4-Layer DAG ({n_mods} modules, {opt}, jobs={jobs}, samples={samples}) ==="
    )
    samples = max(1, samples)
    res: dict[str, dict[str, list[float]]] = {
        mode: {sc: [] for sc in scenarios}
        for mode in ("rustc", "zil_plain_cli", "zil_semantic_cache", "zil_resident")
    }
    resident_startup_plus_cold_ms: list[float] = []
    peak_rss_mb: dict[str, list[float]] = {
        "rustc": [],
        "zil_plain_cli": [],
        "zil_semantic_cache": [],
        "zil_resident": [],
    }
    disk_bytes: dict[str, int] = {}
    binary_size_bytes: dict[str, int] = {}
    telemetry: dict[str, object] = {}
    layers_info: dict[str, object] = {}

    for s in range(samples):
        work = Path(tempfile.mkdtemp(prefix=f"zil_bench_g_{n_mods}_{s}_"))
        try:
            z_src, r_src, (n_core, n_dom, n_svc, n_feat), svc1_callers = (
                generate_realistic_dag_projects(work, n_mods)
            )
            bulk_doms, bulk_svcs, bulk_feats = _select_cross_layer_targets(
                n_core, n_dom, n_svc, n_feat, 0.10, clustered=True
            )
            total_mods = 1 + n_core + n_dom + n_svc + n_feat
            bulk_total = len(bulk_doms) + len(bulk_svcs) + len(bulk_feats)
            layers_info = {
                "core": n_core,
                "dom": n_dom,
                "svc": n_svc,
                "feat": n_feat,
                "total_modules": total_mods,
                "svc1_direct_callers": len(svc1_callers),
                "bulk_10pct_edited_modules": bulk_total,
                "bulk_10pct_breakdown": {
                    "dom": len(bulk_doms),
                    "svc": len(bulk_svcs),
                    "feat": len(bulk_feats),
                },
                "bulk_10pct_of_total_pct": round(bulk_total / total_mods * 100.0, 2),
            }
            entry = z_src / "main.zil"
            z_out = work / "z_dag_app"
            z_fresh_out = work / "z_dag_fresh"
            rs_out = work / "rs_dag_app"
            # Identical deterministic edit salt across ALL 4 modes for sample `s`.
            shared_tag = 100 + s

            def reset_zil_edits() -> None:
                (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc))
                (z_src / "svc_0.zil").write_text(_dag_zil_svc_src(0, n_dom))
                (z_src / "svc_1.zil").write_text(_dag_zil_svc_src(1, n_dom))
                for ci in svc1_callers:
                    (z_src / f"feat_{ci}.zil").write_text(_dag_zil_feat_src(ci, n_svc))
                for di in bulk_doms:
                    (z_src / f"dom_{di}.zil").write_text(_dag_zil_dom_src(di, n_core))
                for si in bulk_svcs:
                    (z_src / f"svc_{si}.zil").write_text(_dag_zil_svc_src(si, n_dom))
                for fi in bulk_feats:
                    (z_src / f"feat_{fi}.zil").write_text(_dag_zil_feat_src(fi, n_svc))

            def apply_zil_scenario(sc: str, tag: int) -> None:
                if sc == "leaf_priv_edit":
                    (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc, salt=10 + tag))
                elif sc == "leaf_new_helper":
                    (z_src / "feat_0.zil").write_text(
                        _dag_zil_feat_src(0, n_svc, salt=20 + tag, extra_helper=True)
                    )
                elif sc == "mid_dag_priv_edit":
                    (z_src / "svc_0.zil").write_text(_dag_zil_svc_src(0, n_dom, salt=30 + tag))
                elif sc == "mid_dag_pub_edit":
                    (z_src / "svc_1.zil").write_text(
                        _dag_zil_svc_src(1, n_dom, salt=40 + tag, extra_param=True)
                    )
                    for ci in svc1_callers:
                        (z_src / f"feat_{ci}.zil").write_text(
                            _dag_zil_feat_src(ci, n_svc, svc1_extra_arg=True)
                        )
                elif sc == "bulk_10pct_edit":
                    for di in bulk_doms:
                        (z_src / f"dom_{di}.zil").write_text(
                            _dag_zil_dom_src(di, n_core, salt=50 + tag + di)
                        )
                    for si in bulk_svcs:
                        (z_src / f"svc_{si}.zil").write_text(
                            _dag_zil_svc_src(si, n_dom, salt=60 + tag + si)
                        )
                    for fi in bulk_feats:
                        (z_src / f"feat_{fi}.zil").write_text(
                            _dag_zil_feat_src(fi, n_svc, salt=70 + tag + fi)
                        )

            def reset_rs_edits() -> None:
                (r_src / "feat_0.rs").write_text(_dag_rust_feat_src(0, n_svc))
                (r_src / "svc_0.rs").write_text(_dag_rust_svc_src(0, n_dom))
                (r_src / "svc_1.rs").write_text(_dag_rust_svc_src(1, n_dom))
                for ci in svc1_callers:
                    (r_src / f"feat_{ci}.rs").write_text(_dag_rust_feat_src(ci, n_svc))
                for di in bulk_doms:
                    (r_src / f"dom_{di}.rs").write_text(_dag_rust_dom_src(di, n_core))
                for si in bulk_svcs:
                    (r_src / f"svc_{si}.rs").write_text(_dag_rust_svc_src(si, n_dom))
                for fi in bulk_feats:
                    (r_src / f"feat_{fi}.rs").write_text(_dag_rust_feat_src(fi, n_svc))

            def apply_rs_scenario(sc: str, tag: int) -> None:
                if sc == "leaf_priv_edit":
                    (r_src / "feat_0.rs").write_text(_dag_rust_feat_src(0, n_svc, salt=10 + tag))
                elif sc == "leaf_new_helper":
                    (r_src / "feat_0.rs").write_text(
                        _dag_rust_feat_src(0, n_svc, salt=20 + tag, extra_helper=True)
                    )
                elif sc == "mid_dag_priv_edit":
                    (r_src / "svc_0.rs").write_text(_dag_rust_svc_src(0, n_dom, salt=30 + tag))
                elif sc == "mid_dag_pub_edit":
                    (r_src / "svc_1.rs").write_text(
                        _dag_rust_svc_src(1, n_dom, salt=40 + tag, extra_param=True)
                    )
                    for ci in svc1_callers:
                        (r_src / f"feat_{ci}.rs").write_text(
                            _dag_rust_feat_src(ci, n_svc, svc1_extra_arg=True)
                        )
                elif sc == "bulk_10pct_edit":
                    for di in bulk_doms:
                        (r_src / f"dom_{di}.rs").write_text(
                            _dag_rust_dom_src(di, n_core, salt=50 + tag + di)
                        )
                    for si in bulk_svcs:
                        (r_src / f"svc_{si}.rs").write_text(
                            _dag_rust_svc_src(si, n_dom, salt=60 + tag + si)
                        )
                    for fi in bulk_feats:
                        (r_src / f"feat_{fi}.rs").write_text(
                            _dag_rust_feat_src(fi, n_svc, salt=70 + tag + fi)
                        )

            def run_zil_cli(
                obj_cache: Path | None,
                sem_cache: Path | None = None,
                *,
                measure_rss: bool = False,
                out_bin: Path = z_out,
            ) -> tuple[float, float | None, dict]:
                cmd = [
                    str(zil_bin), "build", str(entry),
                    "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--json", "-o", str(out_bin),
                ]
                if obj_cache is not None:
                    cmd += ["--object-cache", str(obj_cache)]
                if sem_cache is not None:
                    cmd += ["--semantic-cache", str(sem_cache)]
                if measure_rss:
                    dt, rss, stdout = run_with_peak_rss(cmd, env)
                else:
                    t0 = time.perf_counter()
                    p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                    dt = (time.perf_counter() - t0) * 1000.0
                    if p.returncode != 0:
                        raise RuntimeError(f"zil DAG failed: {p.stderr}\n{p.stdout}")
                    rss, stdout = None, p.stdout
                rep = json.loads(stdout)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"zil DAG report error: {rep.get('diagnostics')}")
                return dt, rss, rep

            outputs: dict[str, dict[str, str]] = {
                m: {} for m in ("zil_plain_cli", "zil_semantic_cache", "zil_resident", "rustc")
            }

            # 1. ZIL plain CLI (--object-cache) — uniformly re-baselined before every scenario!
            oc_plain = work / "oc_plain"
            dt_c, rss_c, _ = run_zil_cli(oc_plain, None, measure_rss=True)
            res["zil_plain_cli"]["cold"].append(dt_c)
            if rss_c is not None:
                peak_rss_mb["zil_plain_cli"].append(rss_c)
            outputs["zil_plain_cli"]["cold"] = run_binary_stdout(z_out)
            if s == 0:
                binary_size_bytes["zil"] = z_out.stat().st_size
            dt_w, _, _ = run_zil_cli(oc_plain, None)
            res["zil_plain_cli"]["warm"].append(dt_w)
            outputs["zil_plain_cli"]["warm"] = run_binary_stdout(z_out)
            for sc in scenarios[2:]:
                reset_zil_edits()
                run_zil_cli(oc_plain, None)
                apply_zil_scenario(sc, shared_tag)
                dt_e, _, _ = run_zil_cli(oc_plain, None)
                res["zil_plain_cli"][sc].append(dt_e)
                outputs["zil_plain_cli"][sc] = run_binary_stdout(z_out)
            reset_zil_edits()

            # 2. ZIL CLI + --semantic-cache + --object-cache (P8+P9)
            oc_sem = work / "oc_sem"
            sc_sem = work / "sc_sem"
            dt_c, rss_c, _ = run_zil_cli(oc_sem, sc_sem, measure_rss=True)
            res["zil_semantic_cache"]["cold"].append(dt_c)
            if rss_c is not None:
                peak_rss_mb["zil_semantic_cache"].append(rss_c)
            outputs["zil_semantic_cache"]["cold"] = run_binary_stdout(z_out)
            dt_w, _, jw = run_zil_cli(oc_sem, sc_sem)
            res["zil_semantic_cache"]["warm"].append(dt_w)
            outputs["zil_semantic_cache"]["warm"] = run_binary_stdout(z_out)
            sem_sc_telemetry: dict[str, object] = {
                "warm_verify_runs": jw.get("verification_runs"),
                "warm_link_skipped": jw.get("native_codegen", {}).get("link_skipped"),
            }
            for sc in scenarios[2:]:
                reset_zil_edits()
                run_zil_cli(oc_sem, sc_sem)
                apply_zil_scenario(sc, shared_tag)
                dt_e, _, je = run_zil_cli(oc_sem, sc_sem)
                res["zil_semantic_cache"][sc].append(dt_e)
                outputs["zil_semantic_cache"][sc] = run_binary_stdout(z_out)
                sem_sc_telemetry[sc] = {
                    "reused_typeck_fns": je.get("reused_typeck_fns"),
                    "total_typeck_fns": je.get("total_typeck_fns"),
                    "reused_cert_fns": je.get("reused_cert_fns"),
                    "obj_hits": je.get("native_codegen", {}).get("cache_hits"),
                    "actual_units": je.get("native_codegen", {}).get("actual_units"),
                    "verification_runs": je.get("verification_runs"),
                }
                # Fresh no-cache build parity check on the heaviest edit (bulk_10pct_edit)
                if s == 0 and sc == "bulk_10pct_edit":
                    run_zil_cli(None, None, out_bin=z_fresh_out)
                    fresh_out = run_binary_stdout(z_fresh_out)
                    if fresh_out != outputs["zil_semantic_cache"][sc]:
                        raise RuntimeError(
                            f"ZIL incremental vs fresh mismatch on {sc}: "
                            f"inc={outputs['zil_semantic_cache'][sc]} vs fresh={fresh_out}"
                        )
                    telemetry["fresh_vs_incremental_parity"] = {
                        "scenario": sc,
                        "checksum": fresh_out,
                        "matched": True,
                    }
            reset_zil_edits()
            disk_bytes["zil_object_cache"] = dir_stats(oc_sem)[0]
            disk_bytes["zil_semantic_cache"] = dir_stats(sc_sem)[0]
            disk_bytes["zil_total_cache"] = (
                disk_bytes["zil_object_cache"] + disk_bytes["zil_semantic_cache"]
            )
            telemetry["zil_semantic_cache"] = sem_sc_telemetry

            # 3. ZIL --resident + --object-cache (honest startup+cold, VmHWM RSS, separate oc_res disk)
            oc_res = work / "oc_res"
            t_spawn = time.perf_counter()
            proc = subprocess.Popen(
                [
                    str(zil_bin), "build", str(entry),
                    "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc_res), "-o", str(z_out),
                    "--resident", "--resident-capacity", "4096", "--json",
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc.stdin is not None and proc.stdout is not None
            ready = json.loads(proc.stdout.readline())
            if not ready.get("ready"):
                raise RuntimeError(f"resident not ready: {ready}")

            def res_compile() -> tuple[float, dict]:
                t0 = time.perf_counter()
                proc.stdin.write("compile\n")
                proc.stdin.flush()
                line = proc.stdout.readline()
                dt = (time.perf_counter() - t0) * 1000.0
                j = json.loads(line)
                rep = j.get("report", j)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"resident DAG failed: {rep.get('diagnostics')}")
                return dt, rep

            dt_rc, _ = res_compile()
            startup_plus_cold = (time.perf_counter() - t_spawn) * 1000.0
            resident_startup_plus_cold_ms.append(startup_plus_cold)
            res["zil_resident"]["cold"].append(dt_rc)
            outputs["zil_resident"]["cold"] = run_binary_stdout(z_out)
            dt_rw, _ = res_compile()
            res["zil_resident"]["warm"].append(dt_rw)
            outputs["zil_resident"]["warm"] = run_binary_stdout(z_out)
            res_sc_telemetry: dict[str, object] = {}
            for sc in scenarios[2:]:
                reset_zil_edits()
                res_compile()
                apply_zil_scenario(sc, shared_tag)
                dt_re, jre = res_compile()
                res["zil_resident"][sc].append(dt_re)
                outputs["zil_resident"][sc] = run_binary_stdout(z_out)
                res_sc_telemetry[sc] = {
                    "reused_typeck_fns": jre.get("reused_typeck_fns"),
                    "total_typeck_fns": jre.get("total_typeck_fns"),
                    "reused_cert_fns": jre.get("reused_cert_fns"),
                    "obj_hits": jre.get("native_codegen", {}).get("cache_hits"),
                    "verification_runs": jre.get("verification_runs"),
                }
            res_rss = read_proc_peak_rss_mb(proc.pid)
            if res_rss is not None:
                peak_rss_mb["zil_resident"].append(res_rss)
            proc.stdin.write("quit\n")
            proc.stdin.flush()
            proc.wait(timeout=10)
            disk_bytes["zil_resident_object_cache"] = dir_stats(oc_res)[0]
            telemetry["zil_resident"] = res_sc_telemetry

            # 4. Rust baseline (-C incremental, identical 4-layer DAG & identical salts)
            rs_inc = work / "rs_inc"

            def run_rs(measure_rss: bool = False) -> tuple[float, float | None]:
                cmd = [
                    str(rustc_bin), str(r_src / "main.rs"), "-o", str(rs_out),
                    "-C", f"opt-level={rs_opt}", "-C", "debuginfo=0",
                    "-C", "overflow-checks=yes", "-C", "panic=abort",
                    "-C", f"codegen-units={cgu}", "-C", f"incremental={rs_inc}",
                ]
                if measure_rss:
                    dt, rss, _ = run_with_peak_rss(cmd, env)
                    return dt, rss
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"rustc DAG failed: {p.stderr}")
                return dt, None

            dt_rc, rss_rc = run_rs(measure_rss=True)
            res["rustc"]["cold"].append(dt_rc)
            if rss_rc is not None:
                peak_rss_mb["rustc"].append(rss_rc)
            outputs["rustc"]["cold"] = run_binary_stdout(rs_out)
            if s == 0:
                binary_size_bytes["rustc"] = rs_out.stat().st_size
            dt_rw, _ = run_rs()
            res["rustc"]["warm"].append(dt_rw)
            outputs["rustc"]["warm"] = run_binary_stdout(rs_out)
            for sc in scenarios[2:]:
                reset_rs_edits()
                run_rs()
                apply_rs_scenario(sc, shared_tag)
                dt_re, _ = run_rs()
                res["rustc"][sc].append(dt_re)
                outputs["rustc"][sc] = run_binary_stdout(rs_out)
            disk_bytes["rustc_incremental_cache"] = dir_stats(rs_inc)[0]

            # Assert exact 64-bit stdout checksum parity across ALL 4 modes on EVERY scenario!
            checksum_parity: dict[str, str] = {}
            for sc in scenarios:
                ref = outputs["rustc"][sc]
                for mode in ("zil_plain_cli", "zil_semantic_cache", "zil_resident"):
                    got = outputs[mode][sc]
                    if got != ref:
                        raise RuntimeError(
                            f"DAG 64-bit checksum mismatch on {sc}: {mode}={got!r} vs rustc={ref!r}"
                        )
                checksum_parity[sc] = ref
            telemetry["stdout_64bit_parity"] = {
                "all_7_scenarios_matched": True,
                "checksums": checksum_parity,
            }
        finally:
            shutil.rmtree(work, ignore_errors=True)

    summary: dict[str, dict[str, float]] = {}
    for mode, buckets in res.items():
        summary[mode] = {k: round(statistics.median(v), 2) for k, v in buckets.items()}
    summary["zil_resident"]["startup_plus_cold"] = round(
        statistics.median(resident_startup_plus_cold_ms), 2
    )
    rss_summary = {
        k: round(statistics.median(v), 2) for k, v in peak_rss_mb.items() if v
    }

    rs_m = summary["rustc"]
    print(
        f"  Layers: {layers_info} | 64-bit checksum parity: 7/7 scenarios matched"
    )
    for sc in scenarios:
        print(
            f"  {sc:18s} | rustc={rs_m[sc]:6.1f}ms"
            f" | plain={summary['zil_plain_cli'][sc]:6.1f}ms ({summary['zil_plain_cli'][sc]/rs_m[sc]:.2f}x)"
            f" | sem={summary['zil_semantic_cache'][sc]:6.1f}ms ({summary['zil_semantic_cache'][sc]/rs_m[sc]:.2f}x)"
            f" | res={summary['zil_resident'][sc]:6.1f}ms ({summary['zil_resident'][sc]/rs_m[sc]:.2f}x)"
        )
    print(
        f"  Resident startup+cold: {summary['zil_resident']['startup_plus_cold']}ms "
        f"| Peak RSS: {rss_summary} MiB | Binary size: ZIL={binary_size_bytes.get('zil', 0)}B vs rustc={binary_size_bytes.get('rustc', 0)}B"
    )
    print(
        f"  Disk: ZIL_sem={fmt_mb(disk_bytes.get('zil_total_cache', 0))} "
        f"(obj={fmt_mb(disk_bytes.get('zil_object_cache', 0))}, sem={fmt_mb(disk_bytes.get('zil_semantic_cache', 0))}) "
        f"| ZIL_res_obj={fmt_mb(disk_bytes.get('zil_resident_object_cache', 0))} "
        f"| rustc={fmt_mb(disk_bytes.get('rustc_incremental_cache', 0))}"
    )
    return {
        "n_mods": n_mods,
        "layers": layers_info,
        "opt": opt,
        "samples": samples,
        "median_ms": summary,
        "raw_ms": res,
        "peak_rss_mb": rss_summary,
        "binary_size_bytes": binary_size_bytes,
        "disk_bytes": disk_bytes,
        "telemetry": telemetry,
    }


def run_llm_multi_edit_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    rounds: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment H (P11.2): LLM Agent multi-point cross-layer edits
    (1%, 10%, 30%, 50% × clustered & scattered across dom+svc+feat) + 100-round continuous stability.
    """
    cgu = 16
    rs_opt = "0" if opt == "O0" else "2"
    matrix = [
        ("edit_1pct_clustered", 0.01, True),
        ("edit_1pct_scattered", 0.01, False),
        ("edit_10pct_clustered", 0.10, True),
        ("edit_10pct_scattered", 0.10, False),
        ("edit_30pct_clustered", 0.30, True),
        ("edit_30pct_scattered", 0.30, False),
        ("edit_50pct_clustered", 0.50, True),
        ("edit_50pct_scattered", 0.50, False),
    ]
    print(
        f"\n=== Experiment H: LLM Cross-Layer Multi-Point Edits ({n_mods} mods, {opt}, jobs={jobs}, samples={samples}, rounds={rounds}) ==="
    )
    samples = max(1, samples)
    res: dict[str, dict[str, list[float]]] = {
        mode: {name: [] for name, _, _ in matrix}
        for mode in ("rustc", "zil_semantic_cache", "zil_resident")
    }
    edit_counts: dict[str, int] = {}
    continuous_summary: dict[str, object] = {}

    for s in range(samples):
        work = Path(tempfile.mkdtemp(prefix=f"zil_bench_h_{n_mods}_{s}_"))
        try:
            z_src, r_src, (n_core, n_dom, n_svc, n_feat), _ = generate_realistic_dag_projects(
                work, n_mods
            )
            entry = z_src / "main.zil"
            z_out = work / "z_llm_app"
            rs_out = work / "rs_llm_app"
            targets_map = {
                name: _select_cross_layer_targets(
                    n_core, n_dom, n_svc, n_feat, pct, clustered=clustered
                )
                for name, pct, clustered in matrix
            }
            for name, (ds, ss, fs) in targets_map.items():
                edit_counts[name] = len(ds) + len(ss) + len(fs)

            def reset_all_zil(ds: list[int], ss: list[int], fs: list[int]) -> None:
                for di in ds:
                    (z_src / f"dom_{di}.zil").write_text(_dag_zil_dom_src(di, n_core))
                for si in ss:
                    (z_src / f"svc_{si}.zil").write_text(_dag_zil_svc_src(si, n_dom))
                for fi in fs:
                    (z_src / f"feat_{fi}.zil").write_text(_dag_zil_feat_src(fi, n_svc))

            def apply_zil(ds: list[int], ss: list[int], fs: list[int], salt: int) -> None:
                for di in ds:
                    (z_src / f"dom_{di}.zil").write_text(_dag_zil_dom_src(di, n_core, salt=salt + di))
                for si in ss:
                    (z_src / f"svc_{si}.zil").write_text(_dag_zil_svc_src(si, n_dom, salt=salt + si))
                for fi in fs:
                    (z_src / f"feat_{fi}.zil").write_text(_dag_zil_feat_src(fi, n_svc, salt=salt + fi))

            def reset_all_rs(ds: list[int], ss: list[int], fs: list[int]) -> None:
                for di in ds:
                    (r_src / f"dom_{di}.rs").write_text(_dag_rust_dom_src(di, n_core))
                for si in ss:
                    (r_src / f"svc_{si}.rs").write_text(_dag_rust_svc_src(si, n_dom))
                for fi in fs:
                    (r_src / f"feat_{fi}.rs").write_text(_dag_rust_feat_src(fi, n_svc))

            def apply_rs(ds: list[int], ss: list[int], fs: list[int], salt: int) -> None:
                for di in ds:
                    (r_src / f"dom_{di}.rs").write_text(_dag_rust_dom_src(di, n_core, salt=salt + di))
                for si in ss:
                    (r_src / f"svc_{si}.rs").write_text(_dag_rust_svc_src(si, n_dom, salt=salt + si))
                for fi in fs:
                    (r_src / f"feat_{fi}.rs").write_text(_dag_rust_feat_src(fi, n_svc, salt=salt + fi))

            def run_zil_sem(oc: Path | None, sc: Path | None, out_bin: Path = z_out) -> float:
                cmd = [
                    str(zil_bin), "build", str(entry), "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--json", "-o", str(out_bin),
                ]
                if oc is not None:
                    cmd += ["--object-cache", str(oc)]
                if sc is not None:
                    cmd += ["--semantic-cache", str(sc)]
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"zil LLM bench failed: {p.stderr}\n{p.stdout}")
                return dt

            def run_rs(rs_inc: Path) -> float:
                cmd = [
                    str(rustc_bin), str(r_src / "main.rs"), "-o", str(rs_out),
                    "-C", f"opt-level={rs_opt}", "-C", "debuginfo=0",
                    "-C", "overflow-checks=yes", "-C", "panic=abort",
                    "-C", f"codegen-units={cgu}", "-C", f"incremental={rs_inc}",
                ]
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"rustc LLM bench failed: {p.stderr}")
                return dt

            # 1. ZIL semantic cache
            oc_sem = work / "oc_sem"
            sc_sem = work / "sc_sem"
            run_zil_sem(oc_sem, sc_sem)
            outs_sem: dict[str, str] = {}
            for idx, (name, _, _) in enumerate(matrix):
                ds, ss, fs = targets_map[name]
                salt = 100 + s * 50 + idx
                apply_zil(ds, ss, fs, salt)
                res["zil_semantic_cache"][name].append(run_zil_sem(oc_sem, sc_sem))
                outs_sem[name] = run_binary_stdout(z_out)
                reset_all_zil(ds, ss, fs)
                run_zil_sem(oc_sem, sc_sem)

            # 2. ZIL resident
            oc_res = work / "oc_res"
            proc = subprocess.Popen(
                [
                    str(zil_bin), "build", str(entry), "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc_res), "-o", str(z_out),
                    "--resident", "--resident-capacity", "4096", "--json",
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc.stdin is not None and proc.stdout is not None
            assert json.loads(proc.stdout.readline()).get("ready")

            def res_compile() -> float:
                t0 = time.perf_counter()
                proc.stdin.write("compile\n")
                proc.stdin.flush()
                rep = json.loads(proc.stdout.readline())
                rep = rep.get("report", rep)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"resident LLM failed: {rep.get('diagnostics')}")
                return (time.perf_counter() - t0) * 1000.0

            res_compile()
            outs_res: dict[str, str] = {}
            for idx, (name, _, _) in enumerate(matrix):
                ds, ss, fs = targets_map[name]
                salt = 100 + s * 50 + idx
                apply_zil(ds, ss, fs, salt)
                res["zil_resident"][name].append(res_compile())
                outs_res[name] = run_binary_stdout(z_out)
                reset_all_zil(ds, ss, fs)
                res_compile()
            proc.stdin.write("quit\n")
            proc.stdin.flush()
            proc.wait(timeout=10)

            # 3. Rust baseline + 64-bit checksum parity on all 8 scenarios
            rs_inc = work / "rs_inc"
            run_rs(rs_inc)
            for idx, (name, _, _) in enumerate(matrix):
                ds, ss, fs = targets_map[name]
                salt = 100 + s * 50 + idx
                apply_rs(ds, ss, fs, salt)
                res["rustc"][name].append(run_rs(rs_inc))
                r_out = run_binary_stdout(rs_out)
                if outs_sem[name] != r_out or outs_res[name] != r_out:
                    raise RuntimeError(
                        f"LLM edit checksum mismatch on {name}: sem={outs_sem[name]} res={outs_res[name]} rust={r_out}"
                    )
                reset_all_rs(ds, ss, fs)
                run_rs(rs_inc)

            # 4. Continuous N-round LLM edit stability loop (only once on sample 0)
            if s == 0 and rounds > 0:
                oc_cont = work / "oc_cont"
                sc_cont = work / "sc_cont"
                run_zil_sem(oc_cont, sc_cont)
                round_times: list[float] = []
                for rd in range(rounds):
                    # Rotate 1%–3% cross-layer edits each round across shifting module windows
                    di = rd % n_dom
                    si1 = rd % n_svc
                    si2 = (rd * 3 + 1) % n_svc
                    fi1 = rd % n_feat
                    fi2 = (rd * 7 + 2) % n_feat
                    fi3 = (rd * 11 + 5) % n_feat
                    salt = 1000 + rd
                    (z_src / f"dom_{di}.zil").write_text(_dag_zil_dom_src(di, n_core, salt=salt))
                    (z_src / f"svc_{si1}.zil").write_text(_dag_zil_svc_src(si1, n_dom, salt=salt))
                    (z_src / f"svc_{si2}.zil").write_text(_dag_zil_svc_src(si2, n_dom, salt=salt))
                    (z_src / f"feat_{fi1}.zil").write_text(_dag_zil_feat_src(fi1, n_svc, salt=salt))
                    (z_src / f"feat_{fi2}.zil").write_text(_dag_zil_feat_src(fi2, n_svc, salt=salt))
                    (z_src / f"feat_{fi3}.zil").write_text(_dag_zil_feat_src(fi3, n_svc, salt=salt))
                    round_times.append(run_zil_sem(oc_cont, sc_cont))
                final_inc_out = run_binary_stdout(z_out)
                fresh_bin = work / "z_cont_fresh"
                run_zil_sem(None, None, out_bin=fresh_bin)
                final_fresh_out = run_binary_stdout(fresh_bin)
                if final_inc_out != final_fresh_out:
                    raise RuntimeError(
                        f"100-round continuous edit checksum diverged: inc={final_inc_out} vs fresh={final_fresh_out}"
                    )
                sorted_rt = sorted(round_times)
                p95_idx = min(len(sorted_rt) - 1, int(len(sorted_rt) * 0.95))
                oc_b, oc_f = dir_stats(oc_cont)
                sc_b, sc_f = dir_stats(sc_cont)
                continuous_summary = {
                    "rounds": rounds,
                    "round_1_ms": round(round_times[0], 2),
                    "round_mid_ms": round(round_times[len(round_times) // 2], 2),
                    "round_last_ms": round(round_times[-1], 2),
                    "median_ms": round(statistics.median(round_times), 2),
                    "p95_ms": round(sorted_rt[p95_idx], 2),
                    "end_object_cache_bytes": oc_b,
                    "end_object_cache_files": oc_f,
                    "end_semantic_cache_bytes": sc_b,
                    "end_semantic_cache_files": sc_f,
                    "final_fresh_vs_incremental_matched": True,
                    "final_checksum": final_inc_out,
                }
        finally:
            shutil.rmtree(work, ignore_errors=True)

    summary = {
        mode: {k: round(statistics.median(v), 2) for k, v in buckets.items()}
        for mode, buckets in res.items()
    }
    for name, _, _ in matrix:
        rm = summary["rustc"][name]
        sm = summary["zil_semantic_cache"][name]
        resm = summary["zil_resident"][name]
        print(
            f"  {name:22s} ({edit_counts[name]:3d} mods) | rustc={rm:6.1f}ms"
            f" | sem={sm:6.1f}ms ({sm/rm:.2f}x) | res={resm:6.1f}ms ({resm/rm:.2f}x)"
        )
    if continuous_summary:
        print(
            f"  Continuous {rounds} rounds: r1={continuous_summary['round_1_ms']}ms "
            f"med={continuous_summary['median_ms']}ms p95={continuous_summary['p95_ms']}ms "
            f"r{rounds}={continuous_summary['round_last_ms']}ms | "
            f"obj={fmt_mb(int(continuous_summary['end_object_cache_bytes']))} "
            f"sem={fmt_mb(int(continuous_summary['end_semantic_cache_bytes']))} | parity=OK"
        )
    return {
        "n_mods": n_mods,
        "opt": opt,
        "samples": samples,
        "edit_counts": edit_counts,
        "median_ms": summary,
        "continuous_stability": continuous_summary,
    }


def run_mega_dag_suite(
    zil_bin: Path,
    rustc_bin: Path,
    mega_mods: int,
    opt: str,
    jobs: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment I (P11.3): Mega-scale & graph topology stress suite:
      1. Deep linear dependency chain (200 levels: c0 -> c1 -> ... -> c199)
      2. High-density fan-in/fan-out DAG (200 modules x 16 imports ~= 3,000 edges)
      3. Mega-scale 4-layer engineering DAG (default 5,000 modules)
    """
    rs_opt = "0" if opt == "O0" else "2"
    print(
        f"\n=== Experiment I: Mega-Scale ({mega_mods} mods) & Graph Topologies ({opt}, jobs={jobs}) ==="
    )
    out_report: dict[str, object] = {"opt": opt, "jobs": jobs}

    def run_zil(entry: Path, out_bin: Path, oc: Path, sc: Path, cgu: int, measure_rss: bool = False) -> tuple[float, float | None]:
        cmd = [
            str(zil_bin), "build", str(entry), "--entry", "run_bench",
            "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
            "--object-cache", str(oc), "--semantic-cache", str(sc), "--json", "-o", str(out_bin),
        ]
        if measure_rss:
            dt, rss, stdout = run_with_peak_rss(cmd, env)
        else:
            t0 = time.perf_counter()
            p = subprocess.run(cmd, env=env, capture_output=True, text=True)
            dt = (time.perf_counter() - t0) * 1000.0
            if p.returncode != 0:
                raise RuntimeError(f"zil mega failed: {p.stderr}\n{p.stdout}")
            rss, stdout = None, p.stdout
        rep = json.loads(stdout)
        if rep.get("status") != "Success":
            raise RuntimeError(f"zil mega report error: {rep.get('diagnostics')}")
        return dt, rss

    def run_rs(entry: Path, out_bin: Path, rs_inc: Path, cgu: int, measure_rss: bool = False) -> tuple[float, float | None]:
        cmd = [
            str(rustc_bin), str(entry), "-o", str(out_bin),
            "-C", f"opt-level={rs_opt}", "-C", "debuginfo=0",
            "-C", "overflow-checks=yes", "-C", "panic=abort",
            "-C", f"codegen-units={cgu}", "-C", f"incremental={rs_inc}",
        ]
        if measure_rss:
            dt, rss, _ = run_with_peak_rss(cmd, env)
            return dt, rss
        t0 = time.perf_counter()
        p = subprocess.run(cmd, env=env, capture_output=True, text=True)
        dt = (time.perf_counter() - t0) * 1000.0
        if p.returncode != 0:
            raise RuntimeError(f"rustc mega failed: {p.stderr}")
        return dt, None

    # --- Sub-test 1: Deep 200-level chain (c0 -> c1 -> ... -> c199) ---
    depth = 200
    with tempfile.TemporaryDirectory(prefix="zil_deep_chain_") as td:
        root = Path(td)
        zs, rs = root / "z", root / "r"
        zs.mkdir(); rs.mkdir()

        def write_chain_node(i: int, salt: int = 0, extra_arg: bool = False) -> None:
            if i == depth - 1:
                if extra_arg:
                    (zs / f"c{i}.zil").write_text(f"pub fn step(x: i64, b: i64) -> i64 {{ return x + {i + 1 + salt} + b }}\n")
                    (rs / f"c{i}.rs").write_text(f"pub fn step(x: i64, b: i64) -> i64 {{ x + {i + 1 + salt} + b }}\n")
                else:
                    (zs / f"c{i}.zil").write_text(f"fn priv_k(x: i64) -> i64 {{ return x + {i + 1 + salt} }}\npub fn step(x: i64) -> i64 {{ return priv_k(x) }}\n")
                    (rs / f"c{i}.rs").write_text(f"fn priv_k(x: i64) -> i64 {{ x + {i + 1 + salt} }}\npub fn step(x: i64) -> i64 {{ priv_k(x) }}\n")
            else:
                call_z = f"c{i+1}.step(x + 1, 1)" if (extra_arg and i == depth - 2) else f"c{i+1}.step(x + 1)"
                call_r = f"crate::c{i+1}::step(x + 1, 1)" if (extra_arg and i == depth - 2) else f"crate::c{i+1}::step(x + 1)"
                (zs / f"c{i}.zil").write_text(f"import c{i+1}\npub fn step(x: i64) -> i64 {{ return {call_z} + {(i % 7) + 1} }}\n")
                (rs / f"c{i}.rs").write_text(f"pub fn step(x: i64) -> i64 {{ {call_r} + {(i % 7) + 1} }}\n")

        for i in range(depth):
            write_chain_node(i)
        (zs / "main.zil").write_text("import c0\npub fn run_bench() -> i64 { return c0.step(1) }\n")
        (rs / "main.rs").write_text(
            "\n".join(f"mod c{i};" for i in range(depth)) + '\nfn main() { println!("{}", c0::step(1)); }\n'
        )
        oc, sc, rs_inc = root / "oc", root / "sc", root / "rs_inc"
        z_out, r_out = root / "z_app", root / "r_app"
        zc, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        rc, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        zw, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        rw, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        # Sink private edit (c199): must NOT cascade across 200 levels!
        write_chain_node(depth - 1, salt=17)
        z_sink_priv, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        r_sink_priv, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        # Sink public signature edit (c199 + direct caller c198)
        write_chain_node(depth - 1, salt=23, extra_arg=True)
        write_chain_node(depth - 2, extra_arg=True)
        z_sink_pub, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        r_sink_pub, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        out_report["deep_chain_200"] = {
            "depth": depth,
            "cold": {"zil_ms": round(zc, 2), "rust_ms": round(rc, 2), "ratio": round(zc / rc, 3)},
            "warm": {"zil_ms": round(zw, 2), "rust_ms": round(rw, 2), "ratio": round(zw / rw, 3)},
            "sink_priv_edit": {"zil_ms": round(z_sink_priv, 2), "rust_ms": round(r_sink_priv, 2), "ratio": round(z_sink_priv / r_sink_priv, 3)},
            "sink_pub_sig_edit": {"zil_ms": round(z_sink_pub, 2), "rust_ms": round(r_sink_pub, 2), "ratio": round(z_sink_pub / r_sink_pub, 3)},
            "parity_matched": True,
        }
        print(
            f"  deep_chain_200   | cold ZIL={zc:.1f}ms Rust={rc:.1f}ms ({zc/rc:.2f}x)"
            f" | sink_priv ZIL={z_sink_priv:.1f}ms Rust={r_sink_priv:.1f}ms ({z_sink_priv/r_sink_priv:.2f}x)"
            f" | sink_pub ZIL={z_sink_pub:.1f}ms Rust={r_sink_pub:.1f}ms ({z_sink_pub/r_sink_pub:.2f}x)"
        )

    # --- Sub-test 2: High-density fan-in/fan-out DAG (200 mods x up to 16 imports ~= 3000 edges) ---
    dense_n = 200
    fan_in = 16
    with tempfile.TemporaryDirectory(prefix="zil_dense_dag_") as td:
        root = Path(td)
        zs, rs = root / "z", root / "r"
        zs.mkdir(); rs.mkdir()
        edge_count = 0

        def write_dense_mod(i: int, salt: int = 0) -> int:
            deps = sorted({(i - 1 - k * 3) % i for k in range(min(fan_in, i))}) if i > 0 else []
            z_imps = "".join(f"import d{d}\n" for d in deps)
            z_expr = " + ".join(f"d{d}.leaf(x)" for d in deps) if deps else "x"
            r_expr = " + ".join(f"crate::d{d}::leaf(x)" for d in deps) if deps else "x"
            (zs / f"d{i}.zil").write_text(
                f"{z_imps}fn priv_d(x: i64) -> i64 {{ return (x + {i + 1 + salt}) % 997 }}\n"
                f"pub fn leaf(x: i64) -> i64 {{ return priv_d(x) }}\n"
                f"pub fn val(x: i64) -> i64 {{ return (priv_d(x) + {z_expr}) % 1000003 }}\n"
            )
            (rs / f"d{i}.rs").write_text(
                f"fn priv_d(x: i64) -> i64 {{ (x + {i + 1 + salt}) % 997 }}\n"
                f"pub fn leaf(x: i64) -> i64 {{ priv_d(x) }}\n"
                f"pub fn val(x: i64) -> i64 {{ (priv_d(x) + {r_expr}) % 1000003 }}\n"
            )
            return len(deps)

        for i in range(dense_n):
            edge_count += write_dense_mod(i)
        (zs / "main.zil").write_text(
            "".join(f"import d{i}\n" for i in range(dense_n))
            + "pub fn run_bench() -> i64 {\n  var s: i64 = 0\n"
            + "".join(f"  s = (s + d{i}.val(3)) % 1000000007\n" for i in range(dense_n))
            + "  return s\n}\n"
        )
        (rs / "main.rs").write_text(
            "".join(f"mod d{i};\n" for i in range(dense_n))
            + "fn main() {\n  let mut s: i64 = 0;\n"
            + "".join(f"  s = (s + d{i}::val(3)) % 1000000007;\n" for i in range(dense_n))
            + '  println!("{}", s);\n}\n'
        )
        oc, sc, rs_inc = root / "oc", root / "sc", root / "rs_inc"
        z_out, r_out = root / "z_app", root / "r_app"
        zc, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        rc, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        zw, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        rw, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        # Private edit on high-fan-out hub d0 (imported directly/transitively by all 199 other modules!)
        write_dense_mod(0, salt=19)
        z_hub, _ = run_zil(zs / "main.zil", z_out, oc, sc, 16)
        r_hub, _ = run_rs(rs / "main.rs", r_out, rs_inc, 16)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        out_report["high_density_200"] = {
            "modules": dense_n,
            "import_edges": edge_count,
            "cold": {"zil_ms": round(zc, 2), "rust_ms": round(rc, 2), "ratio": round(zc / rc, 3)},
            "warm": {"zil_ms": round(zw, 2), "rust_ms": round(rw, 2), "ratio": round(zw / rw, 3)},
            "hub_priv_edit": {"zil_ms": round(z_hub, 2), "rust_ms": round(r_hub, 2), "ratio": round(z_hub / r_hub, 3)},
            "parity_matched": True,
        }
        print(
            f"  high_density_200 ({edge_count} edges) | cold ZIL={zc:.1f}ms Rust={rc:.1f}ms ({zc/rc:.2f}x)"
            f" | hub_priv ZIL={z_hub:.1f}ms Rust={r_hub:.1f}ms ({z_hub/r_hub:.2f}x)"
        )

    # --- Sub-test 3: Mega-scale 4-layer DAG (default 5,000 modules) ---
    mega_cgu = 32
    with tempfile.TemporaryDirectory(prefix=f"zil_mega_{mega_mods}_") as td:
        root = Path(td)
        z_src, r_src, (n_core, n_dom, n_svc, n_feat), _ = generate_realistic_dag_projects(
            root, mega_mods
        )
        b_doms, b_svcs, b_feats = _select_cross_layer_targets(
            n_core, n_dom, n_svc, n_feat, 0.01, clustered=False
        )
        oc, sc, rs_inc = root / "oc", root / "sc", root / "rs_inc"
        z_out, r_out = root / "z_mega", root / "r_mega"
        zc, z_rss = run_zil(z_src / "main.zil", z_out, oc, sc, mega_cgu, measure_rss=True)
        rc, r_rss = run_rs(r_src / "main.rs", r_out, rs_inc, mega_cgu, measure_rss=True)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        zw, _ = run_zil(z_src / "main.zil", z_out, oc, sc, mega_cgu)
        rw, _ = run_rs(r_src / "main.rs", r_out, rs_inc, mega_cgu)
        # 1. Leaf private edit
        (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc, salt=11))
        (r_src / "feat_0.rs").write_text(_dag_rust_feat_src(0, n_svc, salt=11))
        z_leaf, _ = run_zil(z_src / "main.zil", z_out, oc, sc, mega_cgu)
        r_leaf, _ = run_rs(r_src / "main.rs", r_out, rs_inc, mega_cgu)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        # 2. Mid-DAG private edit
        (z_src / "svc_0.zil").write_text(_dag_zil_svc_src(0, n_dom, salt=22))
        (r_src / "svc_0.rs").write_text(_dag_rust_svc_src(0, n_dom, salt=22))
        z_mid, _ = run_zil(z_src / "main.zil", z_out, oc, sc, mega_cgu)
        r_mid, _ = run_rs(r_src / "main.rs", r_out, rs_inc, mega_cgu)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)
        # 3. 1% scattered cross-layer edit (50 modules on 5000-mod project)
        for di in b_doms:
            (z_src / f"dom_{di}.zil").write_text(_dag_zil_dom_src(di, n_core, salt=33 + di))
            (r_src / f"dom_{di}.rs").write_text(_dag_rust_dom_src(di, n_core, salt=33 + di))
        for si in b_svcs:
            (z_src / f"svc_{si}.zil").write_text(_dag_zil_svc_src(si, n_dom, salt=33 + si))
            (r_src / f"svc_{si}.rs").write_text(_dag_rust_svc_src(si, n_dom, salt=33 + si))
        for fi in b_feats:
            (z_src / f"feat_{fi}.zil").write_text(_dag_zil_feat_src(fi, n_svc, salt=33 + fi))
            (r_src / f"feat_{fi}.rs").write_text(_dag_rust_feat_src(fi, n_svc, salt=33 + fi))
        z_bulk, _ = run_zil(z_src / "main.zil", z_out, oc, sc, mega_cgu)
        r_bulk, _ = run_rs(r_src / "main.rs", r_out, rs_inc, mega_cgu)
        assert run_binary_stdout(z_out) == run_binary_stdout(r_out)

        # Also measure resident steady-state on mega_mods
        oc_res = root / "oc_res"
        proc = subprocess.Popen(
            [
                str(zil_bin), "build", str(z_src / "main.zil"), "--entry", "run_bench",
                "--opt", opt, "--codegen-units", str(mega_cgu), "--codegen-jobs", str(jobs),
                "--object-cache", str(oc_res), "-o", str(z_out),
                "--resident", "--resident-capacity", "8192", "--json",
            ],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, env=env, bufsize=1,
        )
        assert proc.stdin is not None and proc.stdout is not None
        assert json.loads(proc.stdout.readline()).get("ready")

        def res_c() -> float:
            t0 = time.perf_counter()
            proc.stdin.write("compile\n")
            proc.stdin.flush()
            rep = json.loads(proc.stdout.readline())
            rep = rep.get("report", rep)
            if rep.get("status") != "Success":
                raise RuntimeError(f"resident mega failed: {rep.get('diagnostics')}")
            return (time.perf_counter() - t0) * 1000.0

        res_cold = res_c()
        res_warm = res_c()
        (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc, salt=99))
        res_leaf = res_c()
        res_rss = read_proc_peak_rss_mb(proc.pid)
        proc.stdin.write("quit\n")
        proc.stdin.flush()
        proc.wait(timeout=10)

        z_disk = dir_stats(oc)[0] + dir_stats(sc)[0]
        r_disk = dir_stats(rs_inc)[0]
        out_report["mega_dag"] = {
            "modules": 1 + n_core + n_dom + n_svc + n_feat,
            "bulk_1pct_edited": len(b_doms) + len(b_svcs) + len(b_feats),
            "cold": {"zil_sem_ms": round(zc, 2), "zil_res_ms": round(res_cold, 2), "rust_ms": round(rc, 2), "ratio_sem_over_rust": round(zc / rc, 3)},
            "warm": {"zil_sem_ms": round(zw, 2), "zil_res_ms": round(res_warm, 2), "rust_ms": round(rw, 2), "ratio_sem_over_rust": round(zw / rw, 3)},
            "leaf_priv_edit": {"zil_sem_ms": round(z_leaf, 2), "zil_res_ms": round(res_leaf, 2), "rust_ms": round(r_leaf, 2), "ratio_sem_over_rust": round(z_leaf / r_leaf, 3)},
            "mid_dag_priv_edit": {"zil_sem_ms": round(z_mid, 2), "rust_ms": round(r_mid, 2), "ratio_sem_over_rust": round(z_mid / r_mid, 3)},
            "bulk_1pct_scattered": {"zil_sem_ms": round(z_bulk, 2), "rust_ms": round(r_bulk, 2), "ratio_sem_over_rust": round(z_bulk / r_bulk, 3)},
            "peak_rss_mb": {"zil_sem": z_rss, "zil_res": res_rss, "rustc": r_rss},
            "disk_bytes": {"zil_total": z_disk, "rustc_incremental": r_disk},
            "parity_matched": True,
        }
        print(
            f"  mega_{mega_mods}_dag     | cold ZIL={zc:.1f}ms Rust={rc:.1f}ms ({zc/rc:.2f}x)"
            f" | warm ZIL={zw:.1f}ms(res={res_warm:.1f}ms) Rust={rw:.1f}ms"
            f" | leaf ZIL={z_leaf:.1f}ms(res={res_leaf:.1f}ms) Rust={r_leaf:.1f}ms"
            f" | 1%({len(b_doms)+len(b_svcs)+len(b_feats)}m) ZIL={z_bulk:.1f}ms Rust={r_bulk:.1f}ms"
            f" | RSS ZIL={z_rss}MiB Rust={r_rss}MiB"
        )
    return out_report


def run_complex_semantics_suite(
    zil_bin: Path,
    rustc_bin: Path,
    n_mods: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment J (P11.4 + P11.6 runtime parity): Complex mixed-feature project combining
    generics, traits + impls, capturing FnMut closures, owning heap containers (ByteBuffer/Vec<u8>,
    Store<i64>/Vec<i64>), enums + match, const array sizing, and defer cleanup across N modules,
    plus real O2/O0 runtime execution speed and binary size comparison.
    """
    cgu = 16
    rs_opt = "0" if opt == "O0" else "2"
    runtime_iters = 25000 if opt == "O2" else 300
    scenarios = ("cold", "warm", "leaf_priv_edit", "trait_impl_body_edit", "bulk_10pct_edit")
    print(
        f"\n=== Experiment J: Complex Mixed Semantics ({n_mods} mods, {opt}, jobs={jobs}, samples={samples}) ==="
    )
    samples = max(1, samples)
    res: dict[str, dict[str, list[float]]] = {
        mode: {sc: [] for sc in scenarios}
        for mode in ("rustc", "zil_semantic_cache", "zil_resident")
    }
    peak_rss_mb: dict[str, list[float]] = {"rustc": [], "zil_semantic_cache": [], "zil_resident": []}
    runtime_perf: dict[str, object] = {}
    binary_sizes: dict[str, int] = {}

    for s in range(samples):
        work = Path(tempfile.mkdtemp(prefix=f"zil_complex_{n_mods}_{s}_"))
        try:
            zs, rs = work / "z", work / "r"
            zs.mkdir(); rs.mkdir()
            (zs / "core_sem.zil").write_text(
                "pub const LANE_W: usize = 4\n"
                "pub enum Mode { Add(i64), Mul(i64), Mix(i64, i64) }\n"
                "pub trait Scorer {\n"
                "    fn score(self: &Self, seed: i64) -> i64;\n"
                "}\n"
                "pub struct Pair<A: Value, B: Value> { pub first: A; pub second: B }\n"
                "pub fn make_pair<A: Value, B: Value>(a: A, b: B) -> Pair<A, B> {\n"
                "    return Pair { first: a, second: b }\n"
                "}\n"
                "pub fn apply_scorer<T: Scorer>(item: &T, seed: i64) -> i64 {\n"
                "    return item.score(seed)\n"
                "}\n"
                "pub fn fold_twice<F: FnMut(i64) -> i64>(f: &mut F, x: i64) -> i64 {\n"
                "    return f(x) + f(x + 1)\n"
                "}\n"
                "pub fn eval_mode(m: Mode, base: i64) -> i64 {\n"
                "    match m {\n"
                "        Mode.Add(v) => { return base + v }\n"
                "        Mode.Mul(v) => { return base * v }\n"
                "        Mode.Mix(a, b) => { return base + a * 3 + b }\n"
                "    }\n"
                "}\n"
            )
            (rs / "core_sem.rs").write_text(
                "pub const LANE_W: usize = 4;\n"
                "pub enum Mode { Add(i64), Mul(i64), Mix(i64, i64) }\n"
                "pub trait Scorer {\n"
                "    fn score(&self, seed: i64) -> i64;\n"
                "}\n"
                "pub struct Pair<A, B> { pub first: A, pub second: B }\n"
                "pub fn make_pair<A, B>(a: A, b: B) -> Pair<A, B> { Pair { first: a, second: b } }\n"
                "pub fn apply_scorer<T: Scorer>(item: &T, seed: i64) -> i64 { item.score(seed) }\n"
                "pub fn fold_twice<F: FnMut(i64) -> i64>(f: &mut F, x: i64) -> i64 { f(x) + f(x + 1) }\n"
                "pub fn eval_mode(m: Mode, base: i64) -> i64 {\n"
                "    match m {\n"
                "        Mode::Add(v) => base + v,\n"
                "        Mode::Mul(v) => base * v,\n"
                "        Mode::Mix(a, b) => base + a * 3 + b,\n"
                "    }\n"
                "}\n"
            )

            def write_mod(i: int, *, priv_salt: int = 0, impl_salt: int = 0) -> None:
                (zs / f"w{i}.zil").write_text(
                    f"import core_sem\n"
                    f"const LOCAL_BIAS: i64 = {i + 3}\n"
                    f"pub struct Worker{i} {{ pub lanes: [i64; core_sem.LANE_W]; pub tag: i64 }}\n"
                    f"impl core_sem.Scorer for Worker{i} {{\n"
                    f"    fn score(self: &Self, seed: i64) -> i64 {{\n"
                    f"        return self.lanes[0] + self.lanes[1] * 2 + self.lanes[2] + self.lanes[3] + self.tag + seed + {impl_salt}\n"
                    f"    }}\n"
                    f"}}\n"
                    f"fn helper_w{i}(x: i64) -> i64 {{\n"
                    f"    var buf = bytes_new()\n"
                    f"    bytes_reserve(buf, 4)\n"
                    f"    bytes_push(buf, u8((x + {priv_salt}) % 251))\n"
                    f"    bytes_push(buf, u8((x + {i + 7}) % 251))\n"
                    f"    var st: Store<i64> = store_new()\n"
                    f"    store_reserve(st, 2)\n"
                    f"    store_push(st, x + LOCAL_BIAS + {priv_salt})\n"
                    f"    store_push(st, x * 2 + {i})\n"
                    f"    let bonus = i64(bytes_len(buf)) + i64(store_len(st))\n"
                    f"    return bonus + x + LOCAL_BIAS + {priv_salt}\n"
                    f"}}\n"
                    f"pub fn run(x: i64) -> i64 {{\n"
                    f"    var cleanup_mark: i64 = 0\n"
                    f"    defer {{ cleanup_mark = cleanup_mark + 1 }}\n"
                    f"    let h = helper_w{i}(x)\n"
                    f"    let w = Worker{i} {{ lanes: [h, x + 1, x + 2, {i + 1}], tag: {i % 13} }}\n"
                    f"    let p = core_sem.make_pair::<Worker{i}, i64>(w, h)\n"
                    f"    let s0 = core_sem.apply_scorer::<Worker{i}>(&p.first, p.second)\n"
                    f"    var acc: i64 = s0\n"
                    f"    var cl = move (v: i64) -> i64 => {{\n"
                    f"        acc = acc + v + {i + 1}\n"
                    f"        return acc\n"
                    f"    }}\n"
                    f"    let folded = core_sem.fold_twice(&mut cl, x % 17)\n"
                    f"    let m = core_sem.eval_mode(core_sem.Mode.Mix(x % 11, {i % 7}), folded)\n"
                    f"    return m % 1000003\n"
                    f"}}\n"
                )
                (rs / f"w{i}.rs").write_text(
                    f"use crate::core_sem::{{LANE_W, Mode, Scorer, apply_scorer, eval_mode, fold_twice, make_pair}};\n"
                    f"const LOCAL_BIAS: i64 = {i + 3};\n"
                    f"pub struct Worker{i} {{ pub lanes: [i64; LANE_W], pub tag: i64 }}\n"
                    f"impl Scorer for Worker{i} {{\n"
                    f"    fn score(&self, seed: i64) -> i64 {{\n"
                    f"        self.lanes[0] + self.lanes[1] * 2 + self.lanes[2] + self.lanes[3] + self.tag + seed + {impl_salt}\n"
                    f"    }}\n"
                    f"}}\n"
                    f"fn helper_w{i}(x: i64) -> i64 {{\n"
                    f"    let mut buf: Vec<u8> = Vec::with_capacity(4);\n"
                    f"    buf.push(((x + {priv_salt}) % 251) as u8);\n"
                    f"    buf.push(((x + {i + 7}) % 251) as u8);\n"
                    f"    let mut st: Vec<i64> = Vec::with_capacity(2);\n"
                    f"    st.push(x + LOCAL_BIAS + {priv_salt});\n"
                    f"    st.push(x * 2 + {i});\n"
                    f"    let bonus = (buf.len() as i64) + (st.len() as i64);\n"
                    f"    bonus + x + LOCAL_BIAS + {priv_salt}\n"
                    f"}}\n"
                    f"pub fn run(x: i64) -> i64 {{\n"
                    f"    let h = helper_w{i}(x);\n"
                    f"    let w = Worker{i} {{ lanes: [h, x + 1, x + 2, {i + 1}], tag: {i % 13} }};\n"
                    f"    let p = make_pair::<Worker{i}, i64>(w, h);\n"
                    f"    let s0 = apply_scorer::<Worker{i}>(&p.first, p.second);\n"
                    f"    let mut acc: i64 = s0;\n"
                    f"    let mut cl = move |v: i64| -> i64 {{\n"
                    f"        acc += v + {i + 1};\n"
                    f"        acc\n"
                    f"    }};\n"
                    f"    let folded = fold_twice(&mut cl, x % 17);\n"
                    f"    let m = eval_mode(Mode::Mix(x % 11, {i % 7}), folded);\n"
                    f"    m % 1000003\n"
                    f"}}\n"
                )

            for i in range(n_mods):
                write_mod(i)

            (zs / "main.zil").write_text(
                "import core_sem\n"
                + "".join(f"import w{i}\n" for i in range(n_mods))
                + f"pub fn run_bench() -> i64 {{\n"
                + f"    var acc: i64 = 1\n"
                + f"    var it: i64 = 0\n"
                + f"    while it < {runtime_iters} {{\n"
                + "".join(f"        acc = (acc + w{i}.run((acc + it) % 97)) % 1000000007\n" for i in range(n_mods))
                + "        it = it + 1\n"
                + "    }\n"
                + "    return acc\n"
                + "}\n"
            )
            (rs / "main.rs").write_text(
                "mod core_sem;\n"
                + "".join(f"mod w{i};\n" for i in range(n_mods))
                + f"fn main() {{\n"
                + f"    let mut acc: i64 = 1;\n"
                + f"    let mut it: i64 = 0;\n"
                + f"    while it < {runtime_iters} {{\n"
                + "".join(f"        acc = (acc + w{i}::run((acc + it) % 97)) % 1000000007;\n" for i in range(n_mods))
                + "        it += 1;\n"
                + "    }\n"
                + '    println!("{}", acc);\n'
                + "}\n"
            )

            z_out, r_out = work / "z_cplx", work / "r_cplx"
            bulk_n = max(1, round(n_mods * 0.10))
            shared_tag = 10 + s

            def reset_edits() -> None:
                for i in range(max(2, bulk_n)):
                    write_mod(i)

            def apply_edit(sc: str) -> None:
                if sc == "leaf_priv_edit":
                    write_mod(0, priv_salt=shared_tag)
                elif sc == "trait_impl_body_edit":
                    write_mod(1, impl_salt=shared_tag)
                elif sc == "bulk_10pct_edit":
                    for i in range(bulk_n):
                        write_mod(i, priv_salt=shared_tag + i)

            def run_zil_sem(oc: Path, sc_dir: Path, measure_rss: bool = False) -> tuple[float, float | None]:
                cmd = [
                    str(zil_bin), "build", str(zs / "main.zil"), "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc), "--semantic-cache", str(sc_dir), "--json", "-o", str(z_out),
                ]
                if measure_rss:
                    dt, rss, stdout = run_with_peak_rss(cmd, env)
                else:
                    t0 = time.perf_counter()
                    p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                    dt = (time.perf_counter() - t0) * 1000.0
                    if p.returncode != 0:
                        raise RuntimeError(f"zil complex failed: {p.stderr}\n{p.stdout}")
                    rss, stdout = None, p.stdout
                rep = json.loads(stdout)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"zil complex report error: {rep.get('diagnostics')}")
                return dt, rss

            def run_rs(rs_inc: Path, measure_rss: bool = False) -> tuple[float, float | None]:
                cmd = [
                    str(rustc_bin), str(rs / "main.rs"), "-o", str(r_out),
                    "-C", f"opt-level={rs_opt}", "-C", "debuginfo=0",
                    "-C", "overflow-checks=yes", "-C", "panic=abort",
                    "-C", f"codegen-units={cgu}", "-C", f"incremental={rs_inc}",
                ]
                if measure_rss:
                    dt, rss, _ = run_with_peak_rss(cmd, env)
                    return dt, rss
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"rustc complex failed: {p.stderr}")
                return dt, None

            outs: dict[str, dict[str, str]] = {m: {} for m in ("zil_semantic_cache", "zil_resident", "rustc")}

            # 1. ZIL semantic cache
            oc_s, sc_s = work / "oc_s", work / "sc_s"
            dt, rss = run_zil_sem(oc_s, sc_s, measure_rss=True)
            res["zil_semantic_cache"]["cold"].append(dt)
            if rss is not None:
                peak_rss_mb["zil_semantic_cache"].append(rss)
            if s == 0:
                binary_sizes["zil"] = z_out.stat().st_size
                z_run_ms, z_chk = bench_binary_runtime_ms(z_out, reps=5)
                outs["zil_semantic_cache"]["cold"] = z_chk
                runtime_perf["zil_ms"] = z_run_ms
            else:
                outs["zil_semantic_cache"]["cold"] = run_binary_stdout(z_out)
            dt, _ = run_zil_sem(oc_s, sc_s)
            res["zil_semantic_cache"]["warm"].append(dt)
            outs["zil_semantic_cache"]["warm"] = run_binary_stdout(z_out)
            for sc in scenarios[2:]:
                reset_edits()
                run_zil_sem(oc_s, sc_s)
                apply_edit(sc)
                dt, _ = run_zil_sem(oc_s, sc_s)
                res["zil_semantic_cache"][sc].append(dt)
                outs["zil_semantic_cache"][sc] = run_binary_stdout(z_out)
            reset_edits()

            # 2. ZIL resident
            oc_r = work / "oc_r"
            proc = subprocess.Popen(
                [
                    str(zil_bin), "build", str(zs / "main.zil"), "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc_r), "-o", str(z_out),
                    "--resident", "--resident-capacity", "4096", "--json",
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc.stdin is not None and proc.stdout is not None
            assert json.loads(proc.stdout.readline()).get("ready")

            def res_c() -> float:
                t0 = time.perf_counter()
                proc.stdin.write("compile\n")
                proc.stdin.flush()
                rep = json.loads(proc.stdout.readline())
                rep = rep.get("report", rep)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"resident complex failed: {rep.get('diagnostics')}")
                return (time.perf_counter() - t0) * 1000.0

            res["zil_resident"]["cold"].append(res_c())
            outs["zil_resident"]["cold"] = run_binary_stdout(z_out)
            res["zil_resident"]["warm"].append(res_c())
            outs["zil_resident"]["warm"] = run_binary_stdout(z_out)
            for sc in scenarios[2:]:
                reset_edits()
                res_c()
                apply_edit(sc)
                res["zil_resident"][sc].append(res_c())
                outs["zil_resident"][sc] = run_binary_stdout(z_out)
            rrss = read_proc_peak_rss_mb(proc.pid)
            if rrss is not None:
                peak_rss_mb["zil_resident"].append(rrss)
            proc.stdin.write("quit\n")
            proc.stdin.flush()
            proc.wait(timeout=10)
            reset_edits()

            # 3. Rust baseline
            rs_inc = work / "rs_inc"
            dt, rss = run_rs(rs_inc, measure_rss=True)
            res["rustc"]["cold"].append(dt)
            if rss is not None:
                peak_rss_mb["rustc"].append(rss)
            if s == 0:
                binary_sizes["rustc"] = r_out.stat().st_size
                r_run_ms, r_chk = bench_binary_runtime_ms(r_out, reps=5)
                outs["rustc"]["cold"] = r_chk
                runtime_perf["rustc_ms"] = r_run_ms
                runtime_perf["iters"] = runtime_iters
                runtime_perf["speedup_rust_over_zil"] = (
                    round(r_run_ms / float(runtime_perf["zil_ms"]), 3)
                    if float(runtime_perf["zil_ms"]) > 0
                    else 0.0
                )
            else:
                outs["rustc"]["cold"] = run_binary_stdout(r_out)
            dt, _ = run_rs(rs_inc)
            res["rustc"]["warm"].append(dt)
            outs["rustc"]["warm"] = run_binary_stdout(r_out)
            for sc in scenarios[2:]:
                reset_edits()
                run_rs(rs_inc)
                apply_edit(sc)
                dt, _ = run_rs(rs_inc)
                res["rustc"][sc].append(dt)
                outs["rustc"][sc] = run_binary_stdout(r_out)

            for sc in scenarios:
                ref = outs["rustc"][sc]
                if outs["zil_semantic_cache"][sc] != ref or outs["zil_resident"][sc] != ref:
                    raise RuntimeError(
                        f"complex semantics checksum mismatch on {sc}: "
                        f"sem={outs['zil_semantic_cache'][sc]} res={outs['zil_resident'][sc]} rust={ref}"
                    )
        finally:
            shutil.rmtree(work, ignore_errors=True)

    summary = {
        mode: {k: round(statistics.median(v), 2) for k, v in buckets.items()}
        for mode, buckets in res.items()
    }
    rss_summary = {k: round(statistics.median(v), 2) for k, v in peak_rss_mb.items() if v}
    for sc in scenarios:
        rm = summary["rustc"][sc]
        sm = summary["zil_semantic_cache"][sc]
        resm = summary["zil_resident"][sc]
        print(
            f"  {sc:22s} | rustc={rm:6.1f}ms"
            f" | sem={sm:6.1f}ms ({sm/rm:.2f}x) | res={resm:6.1f}ms ({resm/rm:.2f}x)"
        )
    print(
        f"  Runtime ({runtime_iters} iters): ZIL={runtime_perf.get('zil_ms')}ms vs Rust={runtime_perf.get('rustc_ms')}ms "
        f"(T_Rust/T_ZIL={runtime_perf.get('speedup_rust_over_zil')}x) | "
        f"Binary: ZIL={binary_sizes.get('zil', 0)}B vs Rust={binary_sizes.get('rustc', 0)}B | Peak RSS: {rss_summary} MiB"
    )
    return {
        "n_mods": n_mods,
        "opt": opt,
        "samples": samples,
        "median_ms": summary,
        "peak_rss_mb": rss_summary,
        "runtime_perf": runtime_perf,
        "binary_size_bytes": binary_sizes,
        "parity_matched": True,
    }


def run_cargo_workspace_suite(
    zil_bin: Path,
    n_mods: int,
    opt: str,
    jobs: int,
    samples: int,
    env: dict[str, str],
) -> dict[str, object]:
    """Experiment K (P11.6): Real 4-crate Cargo workspace (`core_crate` -> `dom_crate` ->
    `svc_crate` -> `app_crate`) comparing `cargo check` / `cargo build` vs `zil check` / `zil build`
    (with `--semantic-cache` & `--resident`), verifying exact 64-bit stdout parity and disk usage.
    """
    cargo_bin = shutil.which("cargo")
    if not cargo_bin:
        raise RuntimeError("cargo not found in PATH")
    cgu = 16
    scenarios = ("cold", "warm", "leaf_priv_edit", "mid_crate_priv_edit", "mid_crate_pub_edit")
    print(
        f"\n=== Experiment K: Real 4-Crate Cargo Workspace vs ZIL ({n_mods} mods, {opt}, jobs={jobs}, samples={samples}) ==="
    )
    samples = max(1, samples)
    check_res: dict[str, dict[str, list[float]]] = {
        m: {sc: [] for sc in scenarios}
        for m in ("cargo_check", "zil_check_sem", "zil_check_res")
    }
    build_res: dict[str, dict[str, list[float]]] = {
        m: {sc: [] for sc in scenarios}
        for m in ("cargo_build", "zil_build_sem", "zil_build_res")
    }
    disk_bytes: dict[str, int] = {}

    for s in range(samples):
        work = Path(tempfile.mkdtemp(prefix=f"zil_cargo_ws_{n_mods}_{s}_"))
        try:
            z_src, _, (n_core, n_dom, n_svc, n_feat), svc1_callers = (
                generate_realistic_dag_projects(work, n_mods)
            )
            ws = work / "cargo_ws"
            ws.mkdir()
            profile_block = (
                "[profile.dev]\ndebug = 0\noverflow-checks = true\npanic = \"abort\"\ncodegen-units = 16\n"
                "[profile.release]\ndebug = 0\nopt-level = 2\noverflow-checks = true\npanic = \"abort\"\ncodegen-units = 16\n"
            )
            (ws / "Cargo.toml").write_text(
                '[workspace]\nresolver = "2"\nmembers = ["core_crate", "dom_crate", "svc_crate", "app_crate"]\n\n'
                + profile_block
            )

            def mk_crate(name: str, deps: list[str], is_bin: bool = False) -> Path:
                cdir = ws / name
                (cdir / "src").mkdir(parents=True)
                dep_lines = "\n".join(f'{d} = {{ path = "../{d}" }}' for d in deps)
                (cdir / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n{dep_lines}\n'
                )
                return cdir / "src"

            c_src = mk_crate("core_crate", [])
            d_src = mk_crate("dom_crate", ["core_crate"])
            s_src = mk_crate("svc_crate", ["dom_crate"])
            a_src = mk_crate("app_crate", ["svc_crate"], is_bin=True)

            # Populate 4 crates with identical math to generate_realistic_dag_projects
            for i in range(n_core):
                (c_src / f"core_{i}.rs").write_text(
                    f"pub struct CoreRec{i} {{ pub a: i64, pub b: i64 }}\n"
                    f"pub fn make_{i}(x: i64) -> CoreRec{i} {{ CoreRec{i} {{ a: x + {i + 1}, b: x * 2 + {i} }} }}\n"
                    f"pub fn fold_{i}(r: CoreRec{i}) -> i64 {{ r.a + r.b }}\n"
                )
            (c_src / "lib.rs").write_text("".join(f"pub mod core_{i};\n" for i in range(n_core)))

            for i in range(n_dom):
                c1 = i % n_core
                c2 = (i * 7 + 3) % n_core
                if c2 == c1:
                    c2 = (c1 + 1) % n_core
                (d_src / f"dom_{i}.rs").write_text(
                    f"fn dom_priv_{i}(x: i64) -> i64 {{ x + {i + 1} }}\n"
                    f"pub fn dom_eval_{i}(x: i64) -> i64 {{\n"
                    f"  let r1 = core_crate::core_{c1}::make_{c1}(dom_priv_{i}(x));\n"
                    f"  let r2 = core_crate::core_{c2}::make_{c2}(x + 1);\n"
                    f"  core_crate::core_{c1}::fold_{c1}(r1) + core_crate::core_{c2}::fold_{c2}(r2)\n"
                    f"}}\n"
                )
            (d_src / "lib.rs").write_text("".join(f"pub mod dom_{i};\n" for i in range(n_dom)))

            def write_ws_svc(i: int, *, salt: int = 0, extra_param: bool = False) -> None:
                d1 = i % n_dom
                d2 = (i * 11 + 5) % n_dom
                if d2 == d1:
                    d2 = (d1 + 1) % n_dom
                if extra_param:
                    (s_src / f"svc_{i}.rs").write_text(
                        f"fn svc_priv_{i}(x: i64) -> i64 {{ x * 3 + {i + salt} }}\n"
                        f"pub fn svc_run_{i}(x: i64, bonus: i64) -> i64 {{\n"
                        f"  dom_crate::dom_{d1}::dom_eval_{d1}(svc_priv_{i}(x) + bonus) + dom_crate::dom_{d2}::dom_eval_{d2}(x)\n"
                        f"}}\n"
                    )
                else:
                    (s_src / f"svc_{i}.rs").write_text(
                        f"fn svc_priv_{i}(x: i64) -> i64 {{ x * 3 + {i + salt} }}\n"
                        f"pub fn svc_run_{i}(x: i64) -> i64 {{\n"
                        f"  dom_crate::dom_{d1}::dom_eval_{d1}(svc_priv_{i}(x)) + dom_crate::dom_{d2}::dom_eval_{d2}(x)\n"
                        f"}}\n"
                    )

            for i in range(n_svc):
                write_ws_svc(i)
            (s_src / "lib.rs").write_text("".join(f"pub mod svc_{i};\n" for i in range(n_svc)))

            def write_ws_feat(i: int, *, salt: int = 0, svc1_extra_arg: bool = False) -> None:
                s1 = i % n_svc
                s2 = (i * 13 + 7) % n_svc
                if s2 == s1:
                    s2 = (s1 + 1) % n_svc
                c1 = f"svc_crate::svc_{s1}::svc_run_{s1}(feat_priv_{i}(x), 1)" if (svc1_extra_arg and s1 == 1) else f"svc_crate::svc_{s1}::svc_run_{s1}(feat_priv_{i}(x))"
                c2 = f"svc_crate::svc_{s2}::svc_run_{s2}(x, 1)" if (svc1_extra_arg and s2 == 1) else f"svc_crate::svc_{s2}::svc_run_{s2}(x)"
                (a_src / f"feat_{i}.rs").write_text(
                    f"fn feat_priv_{i}(x: i64) -> i64 {{ x + {i + 2 + salt} }}\n"
                    f"pub fn feat_go_{i}(x: i64) -> i64 {{ {c1} + {c2} }}\n"
                )

            for i in range(n_feat):
                write_ws_feat(i)
            (a_src / "main.rs").write_text(
                "".join(f"mod feat_{i};\n" for i in range(n_feat))
                + "fn main() {\n  let mut acc: i64 = 0;\n"
                + "".join(f"  acc += feat_{i}::feat_go_{i}(1);\n" for i in range(n_feat))
                + '  println!("{}", acc);\n}\n'
            )

            tag = 200 + s
            entry = z_src / "main.zil"
            z_out = work / "z_ws_app"
            cargo_profile_flag = ["--release"] if opt == "O2" else []
            cargo_bin_path = ws / "target" / ("release" if opt == "O2" else "debug") / "app_crate"

            def reset_zil() -> None:
                (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc))
                (z_src / "svc_0.zil").write_text(_dag_zil_svc_src(0, n_dom))
                (z_src / "svc_1.zil").write_text(_dag_zil_svc_src(1, n_dom))
                for ci in svc1_callers:
                    (z_src / f"feat_{ci}.zil").write_text(_dag_zil_feat_src(ci, n_svc))

            def apply_zil(sc: str) -> None:
                if sc == "leaf_priv_edit":
                    (z_src / "feat_0.zil").write_text(_dag_zil_feat_src(0, n_svc, salt=tag))
                elif sc == "mid_crate_priv_edit":
                    (z_src / "svc_0.zil").write_text(_dag_zil_svc_src(0, n_dom, salt=tag))
                elif sc == "mid_crate_pub_edit":
                    (z_src / "svc_1.zil").write_text(_dag_zil_svc_src(1, n_dom, salt=tag, extra_param=True))
                    for ci in svc1_callers:
                        (z_src / f"feat_{ci}.zil").write_text(_dag_zil_feat_src(ci, n_svc, svc1_extra_arg=True))

            def reset_ws() -> None:
                write_ws_feat(0)
                write_ws_svc(0)
                write_ws_svc(1)
                for ci in svc1_callers:
                    write_ws_feat(ci)

            def apply_ws(sc: str) -> None:
                if sc == "leaf_priv_edit":
                    write_ws_feat(0, salt=tag)
                elif sc == "mid_crate_priv_edit":
                    write_ws_svc(0, salt=tag)
                elif sc == "mid_crate_pub_edit":
                    write_ws_svc(1, salt=tag, extra_param=True)
                    for ci in svc1_callers:
                        write_ws_feat(ci, svc1_extra_arg=True)

            def run_cargo(subcmd: str, target_dir: Path) -> float:
                c_env = dict(env)
                c_env["CARGO_TARGET_DIR"] = str(target_dir)
                cmd = [cargo_bin, subcmd, "--offline", "--quiet", "-p", "app_crate"] + cargo_profile_flag
                t0 = time.perf_counter()
                p = subprocess.run(cmd, cwd=ws, env=c_env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"cargo {subcmd} failed: {p.stderr}")
                return dt

            def run_zil_cmd(subcmd: str, sc_dir: Path, oc_dir: Path | None = None) -> float:
                cmd = [str(zil_bin), subcmd, str(entry), "--semantic-cache", str(sc_dir), "--json"]
                if subcmd == "build":
                    assert oc_dir is not None
                    cmd += [
                        "--entry", "run_bench", "--opt", opt,
                        "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                        "--object-cache", str(oc_dir), "-o", str(z_out),
                    ]
                t0 = time.perf_counter()
                p = subprocess.run(cmd, env=env, capture_output=True, text=True)
                dt = (time.perf_counter() - t0) * 1000.0
                if p.returncode != 0:
                    raise RuntimeError(f"zil {subcmd} failed: {p.stderr}\n{p.stdout}")
                return dt

            # --- Part 1: cargo check vs zil check ---
            td_chk = work / "cargo_target_chk"
            check_res["cargo_check"]["cold"].append(run_cargo("check", td_chk))
            check_res["cargo_check"]["warm"].append(run_cargo("check", td_chk))
            for sc in scenarios[2:]:
                reset_ws()
                run_cargo("check", td_chk)
                apply_ws(sc)
                check_res["cargo_check"][sc].append(run_cargo("check", td_chk))
            reset_ws()

            sc_chk = work / "z_sc_chk"
            check_res["zil_check_sem"]["cold"].append(run_zil_cmd("check", sc_chk))
            check_res["zil_check_sem"]["warm"].append(run_zil_cmd("check", sc_chk))
            for sc in scenarios[2:]:
                reset_zil()
                run_zil_cmd("check", sc_chk)
                apply_zil(sc)
                check_res["zil_check_sem"][sc].append(run_zil_cmd("check", sc_chk))
            reset_zil()

            proc_chk = subprocess.Popen(
                [str(zil_bin), "check", str(entry), "--resident", "--resident-capacity", "4096", "--json"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc_chk.stdin is not None and proc_chk.stdout is not None
            assert json.loads(proc_chk.stdout.readline()).get("ready")

            def res_exec(p_obj: subprocess.Popen) -> float:
                t0 = time.perf_counter()
                p_obj.stdin.write("compile\n")
                p_obj.stdin.flush()
                rep = json.loads(p_obj.stdout.readline())
                rep = rep.get("report", rep)
                if rep.get("status") != "Success":
                    raise RuntimeError(f"resident ws failed: {rep.get('diagnostics')}")
                return (time.perf_counter() - t0) * 1000.0

            check_res["zil_check_res"]["cold"].append(res_exec(proc_chk))
            check_res["zil_check_res"]["warm"].append(res_exec(proc_chk))
            for sc in scenarios[2:]:
                reset_zil()
                res_exec(proc_chk)
                apply_zil(sc)
                check_res["zil_check_res"][sc].append(res_exec(proc_chk))
            proc_chk.stdin.write("quit\n")
            proc_chk.stdin.flush()
            proc_chk.wait(timeout=10)
            reset_zil()

            # --- Part 2: cargo build vs zil build (with 64-bit output parity on EVERY scenario) ---
            td_bld = work / "cargo_target_bld"
            cargo_exe = td_bld / ("release" if opt == "O2" else "debug") / "app_crate"
            c_outs: dict[str, str] = {}
            build_res["cargo_build"]["cold"].append(run_cargo("build", td_bld))
            c_outs["cold"] = run_binary_stdout(cargo_exe)
            build_res["cargo_build"]["warm"].append(run_cargo("build", td_bld))
            c_outs["warm"] = run_binary_stdout(cargo_exe)
            for sc in scenarios[2:]:
                reset_ws()
                run_cargo("build", td_bld)
                apply_ws(sc)
                build_res["cargo_build"][sc].append(run_cargo("build", td_bld))
                c_outs[sc] = run_binary_stdout(cargo_exe)
            reset_ws()

            sc_bld, oc_bld = work / "z_sc_bld", work / "z_oc_bld"
            build_res["zil_build_sem"]["cold"].append(run_zil_cmd("build", sc_bld, oc_bld))
            assert run_binary_stdout(z_out) == c_outs["cold"]
            build_res["zil_build_sem"]["warm"].append(run_zil_cmd("build", sc_bld, oc_bld))
            assert run_binary_stdout(z_out) == c_outs["warm"]
            for sc in scenarios[2:]:
                reset_zil()
                run_zil_cmd("build", sc_bld, oc_bld)
                apply_zil(sc)
                build_res["zil_build_sem"][sc].append(run_zil_cmd("build", sc_bld, oc_bld))
                z_chk_out = run_binary_stdout(z_out)
                if z_chk_out != c_outs[sc]:
                    raise RuntimeError(f"Cargo workspace vs ZIL mismatch on {sc}: zil={z_chk_out} cargo={c_outs[sc]}")
            reset_zil()

            oc_res = work / "z_oc_res"
            proc_bld = subprocess.Popen(
                [
                    str(zil_bin), "build", str(entry), "--entry", "run_bench",
                    "--opt", opt, "--codegen-units", str(cgu), "--codegen-jobs", str(jobs),
                    "--object-cache", str(oc_res), "-o", str(z_out),
                    "--resident", "--resident-capacity", "4096", "--json",
                ],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, env=env, bufsize=1,
            )
            assert proc_bld.stdin is not None and proc_bld.stdout is not None
            assert json.loads(proc_bld.stdout.readline()).get("ready")
            build_res["zil_build_res"]["cold"].append(res_exec(proc_bld))
            assert run_binary_stdout(z_out) == c_outs["cold"]
            build_res["zil_build_res"]["warm"].append(res_exec(proc_bld))
            assert run_binary_stdout(z_out) == c_outs["warm"]
            for sc in scenarios[2:]:
                reset_zil()
                res_exec(proc_bld)
                apply_zil(sc)
                build_res["zil_build_res"][sc].append(res_exec(proc_bld))
                assert run_binary_stdout(z_out) == c_outs[sc]
            proc_bld.stdin.write("quit\n")
            proc_bld.stdin.flush()
            proc_bld.wait(timeout=10)

            disk_bytes["cargo_target_build"] = dir_stats(td_bld)[0]
            disk_bytes["zil_build_total_cache"] = dir_stats(oc_bld)[0] + dir_stats(sc_bld)[0]
        finally:
            shutil.rmtree(work, ignore_errors=True)

    chk_med = {m: {k: round(statistics.median(v), 2) for k, v in b.items()} for m, b in check_res.items()}
    bld_med = {m: {k: round(statistics.median(v), 2) for k, v in b.items()} for m, b in build_res.items()}
    print("  [check] cargo check vs zil check:")
    for sc in scenarios:
        cm = chk_med["cargo_check"][sc]
        zm = chk_med["zil_check_sem"][sc]
        rm = chk_med["zil_check_res"][sc]
        print(f"    {sc:20s} | cargo={cm:6.1f}ms | zil_sem={zm:6.1f}ms ({zm/cm:.2f}x) | zil_res={rm:6.1f}ms ({rm/cm:.2f}x)")
    print("  [build] cargo build vs zil build (5/5 64-bit checksum parity OK):")
    for sc in scenarios:
        cm = bld_med["cargo_build"][sc]
        zm = bld_med["zil_build_sem"][sc]
        rm = bld_med["zil_build_res"][sc]
        print(f"    {sc:20s} | cargo={cm:6.1f}ms | zil_sem={zm:6.1f}ms ({zm/cm:.2f}x) | zil_res={rm:6.1f}ms ({rm/cm:.2f}x)")
    print(
        f"  Disk: Cargo target={fmt_mb(disk_bytes.get('cargo_target_build', 0))} vs "
        f"ZIL cache={fmt_mb(disk_bytes.get('zil_build_total_cache', 0))}"
    )
    return {
        "n_mods": n_mods,
        "opt": opt,
        "samples": samples,
        "check_median_ms": chk_med,
        "build_median_ms": bld_med,
        "disk_bytes": disk_bytes,
        "parity_matched": True,
    }


def collect_metadata(zil_bin: Path, rustc_bin: Path, env: dict[str, str]) -> dict[str, object]:
    def ver(cmd: list[str]) -> str:
        try:
            return subprocess.check_output(cmd, env=env, stderr=subprocess.STDOUT, text=True).strip()
        except Exception as exc:
            return f"unknown ({exc})"

    return {
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count(),
        "python": platform.python_version(),
        "zil_version": ver([str(zil_bin), "version"]),
        "rustc_version": ver([str(rustc_bin), "--version"]),
    }


def main() -> None:
    default_jobs = max(1, os.cpu_count() or 2)
    ap = argparse.ArgumentParser(description="ZIL vs rustc large-project edit, disk, LRU & multi-process benchmark")
    ap.add_argument("--zil", required=True, help="Path to release zil binary")
    ap.add_argument("--rustc", default=shutil.which("rustc") or "rustc", help="Path to rustc binary")
    ap.add_argument("--llvm-dir", default="/home/antigravity/.cache/zil-llvm/23.1.4", help="LLVM install prefix")
    ap.add_argument("--scales", default="100,500,1000", help="Comma-separated module counts for Experiment A")
    ap.add_argument("--opt", default="O0", choices=["O0", "O2"])
    ap.add_argument("--jobs", type=int, default=default_jobs, help=f"ZIL codegen jobs (default: CPU count = {default_jobs})")
    ap.add_argument("--samples", type=int, default=1, help="Paired repetitions per scenario (median reported)")
    ap.add_argument("--rounds", type=int, default=100)
    ap.add_argument("--disk-mods", type=int, default=100, help="Module count for Experiment B multi-round disk suite")
    ap.add_argument(
        "--disk-modes",
        default="noop,edit_1pct_clustered,edit_10pct_clustered,edit_30pct_clustered",
        help="Comma-separated modes for Experiment B",
    )
    ap.add_argument("--skip-scale", action="store_true")
    ap.add_argument("--skip-disk", action="store_true")
    ap.add_argument("--with-eviction", action="store_true")
    ap.add_argument("--evict-mods", type=int, default=100)
    ap.add_argument("--evict-max-mb", type=int, default=1)
    ap.add_argument(
        "--evict-budgets",
        help="Optional comma-separated MB budgets for Experiment C (e.g. '0,16,32,64,128'); overrides --evict-max-mb",
    )
    ap.add_argument("--with-multiprocess", action="store_true")
    ap.add_argument("--mp-workers", type=int, default=4)
    ap.add_argument("--mp-rounds", type=int, default=8)
    ap.add_argument("--mp-mods", type=int, default=40)
    ap.add_argument("--mp-max-mb", type=int, default=1)
    ap.add_argument("--with-generics", action="store_true", help="Run Experiment E generics/ADT/trait monomorphization suite")
    ap.add_argument("--gen-mods", type=int, default=80, help="Module count for Experiment E")
    ap.add_argument("--with-frontend-cache", action="store_true", help="Run Experiment F semantic-cache & resident session suite")
    ap.add_argument("--fc-mods", type=int, default=1000, help="Module count for Experiment F")
    ap.add_argument("--with-realistic-dag", action="store_true", help="Run Experiment G realistic 4-layer engineering DAG suite")
    ap.add_argument("--dag-mods", type=int, default=500, help="Module count for Experiment G realistic DAG suite")
    ap.add_argument("--with-llm-edits", action="store_true", help="Run Experiment H LLM cross-layer multi-point & 100-round suite")
    ap.add_argument("--llm-mods", type=int, default=500, help="Module count for Experiment H")
    ap.add_argument("--llm-rounds", type=int, default=100, help="Continuous edit rounds for Experiment H")
    ap.add_argument("--with-mega-dag", action="store_true", help="Run Experiment I mega-scale & topology stress suite")
    ap.add_argument("--mega-mods", type=int, default=5000, help="Module count for Experiment I mega DAG")
    ap.add_argument("--with-complex-semantics", action="store_true", help="Run Experiment J complex mixed semantics & runtime perf suite")
    ap.add_argument("--complex-mods", type=int, default=80, help="Module count for Experiment J")
    ap.add_argument("--with-cargo-workspace", action="store_true", help="Run Experiment K real 4-crate Cargo workspace & cargo check suite")
    ap.add_argument("--cargo-mods", type=int, default=400, help="Total modules across 4 crates for Experiment K")
    ap.add_argument("--extra", action="append", default=[])
    ap.add_argument("--json-out", help="Optional path to save structured JSON report")
    args = ap.parse_args()

    zil_bin = Path(args.zil).resolve()
    rustc_bin = Path(args.rustc)
    llvm_dir = Path(args.llvm_dir) if args.llvm_dir else None
    env = build_env(llvm_dir)
    meta = collect_metadata(zil_bin, rustc_bin, env)
    meta["zil_codegen_jobs"] = args.jobs
    meta["rustc_default_threads"] = os.cpu_count()
    print(
        f"Toolchain: {meta['zil_version']} | {meta['rustc_version']} | "
        f"CPUs={meta['cpu_count']} (zil_jobs={args.jobs}, rustc_default={meta['rustc_default_threads']}) | {meta['platform']}"
    )

    report: dict[str, object] = {"metadata": meta, "args": vars(args)}
    if not args.skip_scale:
        scales = [int(x) for x in args.scales.split(",") if x.strip()]
        report["experiment_a_scale"] = run_scale_suite(
            zil_bin, rustc_bin, scales, args.opt, args.jobs, args.samples, args.extra, env
        )
    if not args.skip_disk:
        modes = [m.strip() for m in args.disk_modes.split(",") if m.strip()]
        report["experiment_b_disk"] = run_multi_round_disk_suite(
            zil_bin, rustc_bin, args.disk_mods, args.rounds, args.opt, args.jobs, modes, args.extra, env
        )
    if args.with_eviction:
        if args.evict_budgets:
            budgets = [int(x) for x in args.evict_budgets.split(",") if x.strip()]
        else:
            budgets = [0, args.evict_max_mb]
        report["experiment_c_eviction"] = run_eviction_suite(
            zil_bin, args.evict_mods, args.rounds, args.opt, args.jobs, budgets, env
        )
    if args.with_multiprocess:
        report["experiment_d_multiprocess"] = run_multiprocess_suite(
            zil_bin, args.mp_workers, args.mp_rounds, args.mp_mods, args.opt, args.mp_max_mb, env
        )
    if args.with_generics:
        report["experiment_e_generics"] = run_generics_suite(
            zil_bin, rustc_bin, args.gen_mods, args.opt, args.jobs, args.samples, env
        )
    if args.with_frontend_cache:
        report["experiment_f_frontend_cache"] = run_frontend_cache_suite(
            zil_bin, rustc_bin, args.fc_mods, args.opt, args.jobs, args.samples, env
        )
    if args.with_realistic_dag:
        report["experiment_g_realistic_dag"] = run_realistic_dag_suite(
            zil_bin, rustc_bin, args.dag_mods, args.opt, args.jobs, args.samples, env
        )
    if args.with_llm_edits:
        report["experiment_h_llm_edits"] = run_llm_multi_edit_suite(
            zil_bin, rustc_bin, args.llm_mods, args.llm_rounds, args.opt, args.jobs, args.samples, env
        )
    if args.with_mega_dag:
        report["experiment_i_mega_dag"] = run_mega_dag_suite(
            zil_bin, rustc_bin, args.mega_mods, args.opt, args.jobs, env
        )
    if args.with_complex_semantics:
        report["experiment_j_complex_semantics"] = run_complex_semantics_suite(
            zil_bin, rustc_bin, args.complex_mods, args.opt, args.jobs, args.samples, env
        )
    if args.with_cargo_workspace:
        report["experiment_k_cargo_workspace"] = run_cargo_workspace_suite(
            zil_bin, args.cargo_mods, args.opt, args.jobs, args.samples, env
        )
    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2))
        print(f"Saved JSON report to {out_path}")


if __name__ == "__main__":
    main()
