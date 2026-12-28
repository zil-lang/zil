#!/usr/bin/env python3
"""Fail-closed real-process product gate for the `zil-lsp` stdio server.

Builds or locates the compiled `zil-lsp` binary (`zil-ide --features lsp`),
runs the real stdio protocol suites in `crates/zil-ide/tests/*.mjs` via Node.js,
validates nonzero execution and semantic invariants fail-closed (never trusting
a bare exit code), and emits a structured JSON receipt.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
import platform
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import Any


TAP_COUNT_PATTERNS = {
    "tests": re.compile(r"^# tests (\d+)\s*$", re.MULTILINE),
    "pass": re.compile(r"^# pass (\d+)\s*$", re.MULTILINE),
    "fail": re.compile(r"^# fail (\d+)\s*$", re.MULTILINE),
    "cancelled": re.compile(r"^# cancelled (\d+)\s*$", re.MULTILINE),
    "skipped": re.compile(r"^# skipped (\d+)\s*$", re.MULTILINE),
    "todo": re.compile(r"^# todo (\d+)\s*$", re.MULTILINE),
}


@dataclasses.dataclass(frozen=True)
class SuiteSpec:
    name: str
    script: str
    kind: str  # "tap" | "multifile_json" | "navigation_json" | "interrupt_json"
    min_executed: int
    min_passed_linux_nonroot: int
    min_passed_other: int
    allow_skip_on_non_linux: bool = False


PRODUCT_SUITES: tuple[SuiteSpec, ...] = (
    SuiteSpec(
        name="multifile",
        script="crates/zil-ide/tests/multifile.mjs",
        kind="multifile_json",
        min_executed=20,
        min_passed_linux_nonroot=20,
        min_passed_other=20,
    ),
    SuiteSpec(
        name="safety",
        script="crates/zil-ide/tests/safety.mjs",
        kind="tap",
        min_executed=2,
        min_passed_linux_nonroot=2,
        min_passed_other=2,
    ),
    SuiteSpec(
        name="navigation",
        script="crates/zil-ide/tests/navigation.mjs",
        kind="navigation_json",
        min_executed=4,
        min_passed_linux_nonroot=4,
        min_passed_other=4,
    ),
    SuiteSpec(
        name="navigation-project",
        script="crates/zil-ide/tests/navigation-project.mjs",
        kind="tap",
        min_executed=10,
        min_passed_linux_nonroot=10,
        min_passed_other=8,
        allow_skip_on_non_linux=True,
    ),
    SuiteSpec(
        name="navigation-signature",
        script="crates/zil-ide/tests/navigation-signature.mjs",
        kind="tap",
        min_executed=6,
        min_passed_linux_nonroot=6,
        min_passed_other=6,
    ),
    SuiteSpec(
        name="completion",
        script="crates/zil-ide/tests/completion.mjs",
        kind="tap",
        min_executed=6,
        min_passed_linux_nonroot=6,
        min_passed_other=6,
    ),
    SuiteSpec(
        name="completion-project",
        script="crates/zil-ide/tests/completion-project.mjs",
        kind="tap",
        min_executed=9,
        min_passed_linux_nonroot=9,
        min_passed_other=9,
    ),
    SuiteSpec(
        name="refactor",
        script="crates/zil-ide/tests/refactor.mjs",
        kind="tap",
        min_executed=4,
        min_passed_linux_nonroot=4,
        min_passed_other=4,
    ),
    SuiteSpec(
        name="formal-prove",
        script="crates/zil-ide/tests/formal-prove.mjs",
        kind="tap",
        min_executed=5,
        min_passed_linux_nonroot=5,
        min_passed_other=3,
        allow_skip_on_non_linux=True,
    ),
    SuiteSpec(
        name="interrupt",
        script="crates/zil-ide/tests/interrupt.mjs",
        kind="interrupt_json",
        min_executed=20,
        min_passed_linux_nonroot=1,
        min_passed_other=1,
    ),
)


def is_linux_nonroot() -> bool:
    if sys.platform != "linux":
        return False
    geteuid = getattr(os, "geteuid", None)
    return callable(geteuid) and geteuid() != 0


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def git_rev(repo: Path, rev: str) -> str | None:
    try:
        proc = subprocess.run(
            ["git", "rev-parse", rev],
            cwd=repo,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=True,
        )
        return proc.stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def parse_tap_summary(stdout: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for key, pattern in TAP_COUNT_PATTERNS.items():
        matches = pattern.findall(stdout)
        if not matches:
            raise ValueError(f"missing TAP summary line for `{key}`")
        counts[key] = int(matches[-1])
    return counts


def parse_json_payload(stdout: str) -> Any:
    text = stdout.strip()
    if not text:
        raise ValueError("empty JSON stdout")
    return json.loads(text)


def validate_suite_output(
    spec: SuiteSpec,
    returncode: int,
    stdout: str,
    stderr: str,
    linux_nonroot: bool,
) -> tuple[bool, dict[str, Any], list[str]]:
    errors: list[str] = []
    details: dict[str, Any] = {"kind": spec.kind, "returncode": returncode}
    if returncode != 0:
        errors.append(f"nonzero exit code {returncode}")
        if stderr.strip():
            details["stderr_tail"] = stderr.strip().splitlines()[-10:]
        return False, details, errors

    min_passed = (
        spec.min_passed_linux_nonroot if linux_nonroot else spec.min_passed_other
    )

    try:
        if spec.kind == "tap":
            counts = parse_tap_summary(stdout)
            details["tap"] = counts
            if counts["tests"] < spec.min_executed:
                errors.append(
                    f"expected at least {spec.min_executed} TAP tests, got {counts['tests']}"
                )
            if counts["fail"] != 0:
                errors.append(f"TAP reported {counts['fail']} failed test(s)")
            if counts["cancelled"] != 0:
                errors.append(f"TAP reported {counts['cancelled']} cancelled test(s)")
            if counts["todo"] != 0:
                errors.append(f"TAP reported {counts['todo']} todo test(s)")
            if counts["pass"] < min_passed:
                errors.append(
                    f"expected at least {min_passed} passed TAP tests, got {counts['pass']}"
                )
            if counts["pass"] + counts["skipped"] != counts["tests"]:
                errors.append(
                    f"TAP count mismatch: pass({counts['pass']}) + skipped({counts['skipped']}) != tests({counts['tests']})"
                )
            if counts["skipped"] > 0 and (
                linux_nonroot or not spec.allow_skip_on_non_linux
            ):
                errors.append(
                    f"unexpected skipped TAP test(s): {counts['skipped']}"
                )
        elif spec.kind == "multifile_json":
            payload = parse_json_payload(stdout)
            if not isinstance(payload, dict):
                raise ValueError("multifile payload must be a JSON object")
            scope = payload.get("scope")
            ok_flag = payload.get("ok")
            cases = payload.get("cases")
            case_count = len(cases) if isinstance(cases, list) else -1
            details.update({"scope": scope, "ok_flag": ok_flag, "cases": case_count})
            if scope != "joint semantics":
                errors.append(f"unexpected multifile scope: {scope!r}")
            if ok_flag is not True:
                errors.append(f"multifile ok flag is not true: {ok_flag!r}")
            if case_count < spec.min_executed:
                errors.append(
                    f"expected at least {spec.min_executed} multifile cases, got {case_count}"
                )
        elif spec.kind == "navigation_json":
            payload = parse_json_payload(stdout)
            if not isinstance(payload, dict):
                raise ValueError("navigation payload must be a JSON object")
            scope = payload.get("scope")
            observations = payload.get("observations")
            obs_count = len(observations) if isinstance(observations, list) else -1
            details.update({"scope": scope, "observations": obs_count})
            if scope != "compiler queries":
                errors.append(f"unexpected navigation scope: {scope!r}")
            if obs_count < spec.min_executed:
                errors.append(
                    f"expected at least {spec.min_executed} navigation observations, got {obs_count}"
                )
        elif spec.kind == "interrupt_json":
            payload = parse_json_payload(stdout)
            if not isinstance(payload, dict) or not isinstance(
                payload.get("summary"), dict
            ):
                raise ValueError("interrupt payload must contain a `summary` object")
            summary = payload["summary"]
            details["summary"] = summary
            sample_count = summary.get("n")
            cancelled = summary.get("cancelled")
            cancelled_attempts = summary.get("cancelledAttempts")
            cancelled_runs = summary.get("cancelledRuns")
            if not isinstance(sample_count, int) or sample_count < spec.min_executed:
                errors.append(
                    f"expected at least {spec.min_executed} interrupt samples, got {sample_count!r}"
                )
            if not isinstance(cancelled, int) or cancelled < min_passed:
                errors.append(
                    f"expected at least {min_passed} cancelled verify sample(s), got {cancelled!r}"
                )
            if cancelled_attempts != 0:
                errors.append(
                    f"cancelled requests must never attempt Verify, got cancelledAttempts={cancelled_attempts!r}"
                )
            if cancelled_runs != 0:
                errors.append(
                    f"cancelled requests must never execute Verify, got cancelledRuns={cancelled_runs!r}"
                )
        else:
            errors.append(f"unsupported suite kind: {spec.kind}")
    except (ValueError, json.JSONDecodeError) as exc:
        errors.append(f"malformed output: {exc}")

    return len(errors) == 0, details, errors


def build_lsp_binary(repo: Path, release: bool) -> Path:
    cmd = ["cargo", "build", "--locked", "-p", "zil-ide", "--features", "lsp", "--bin", "zil-lsp"]
    if release:
        cmd.append("--release")
    subprocess.run(cmd, cwd=repo, check=True)
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(repo / "target")))
    profile = "release" if release else "debug"
    exe_name = "zil-lsp.exe" if os.name == "nt" else "zil-lsp"
    return target_dir / profile / exe_name


def run_gate(
    repo: Path,
    lsp_bin: Path,
    node_bin: str,
    suites: tuple[SuiteSpec, ...],
    timeout_sec: int,
    linux_nonroot: bool | None = None,
) -> dict[str, Any]:
    if linux_nonroot is None:
        linux_nonroot = is_linux_nonroot()
    if not lsp_bin.is_file() or lsp_bin.stat().st_size == 0:
        raise FileNotFoundError(f"zil-lsp binary missing or empty: {lsp_bin}")

    node_ver = subprocess.run(
        [node_bin, "--version"],
        cwd=repo,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout.strip()

    results: list[dict[str, Any]] = []
    all_ok = True
    for spec in suites:
        script_path = repo / spec.script
        if not script_path.is_file():
            all_ok = False
            results.append(
                {
                    "name": spec.name,
                    "script": spec.script,
                    "ok": False,
                    "duration_sec": 0.0,
                    "errors": [f"suite script missing: {spec.script}"],
                }
            )
            continue

        started = time.monotonic()
        try:
            reporter = ["--test-reporter=tap"] if spec.kind == "tap" else []
            proc = subprocess.run(
                [node_bin, *reporter, str(script_path), str(lsp_bin)],
                cwd=repo,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout_sec,
            )
            elapsed = round(time.monotonic() - started, 3)
            ok, details, errors = validate_suite_output(
                spec, proc.returncode, proc.stdout, proc.stderr, linux_nonroot
            )
        except subprocess.TimeoutExpired:
            elapsed = round(time.monotonic() - started, 3)
            ok = False
            details = {"kind": spec.kind, "timeout_sec": timeout_sec}
            errors = [f"suite timed out after {timeout_sec}s"]

        if not ok:
            all_ok = False
        results.append(
            {
                "name": spec.name,
                "script": spec.script,
                "ok": ok,
                "duration_sec": elapsed,
                "details": details,
                "errors": errors,
            }
        )
        status_label = "PASS" if ok else "FAIL"
        print(f"[lsp-gate] {status_label} {spec.name} ({elapsed:.2f}s)", flush=True)
        if errors:
            for err in errors:
                print(f"[lsp-gate]   error: {err}", file=sys.stderr, flush=True)

    return {
        "schema_version": 1,
        "commit": git_rev(repo, "HEAD"),
        "source_tree": git_rev(repo, "HEAD^{tree}"),
        "platform": platform.platform(),
        "sys_platform": sys.platform,
        "linux_nonroot": linux_nonroot,
        "node_version": node_ver,
        "lsp_bin": str(lsp_bin),
        "lsp_bin_sha256": sha256_file(lsp_bin),
        "ok": all_ok,
        "suites_total": len(results),
        "suites_passed": sum(1 for r in results if r["ok"]),
        "suites": results,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path("."))
    parser.add_argument("--lsp-bin", type=Path, default=None)
    parser.add_argument("--build", action="store_true")
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--node", default="node")
    parser.add_argument("--timeout-sec", type=int, default=120)
    parser.add_argument("--skip-interrupt", action="store_true")
    parser.add_argument("--out", type=Path, default=None)
    args = parser.parse_args(argv)

    repo = args.repo.resolve()
    if args.lsp_bin is not None:
        lsp_bin = args.lsp_bin.resolve()
    elif args.build:
        lsp_bin = build_lsp_binary(repo, args.release).resolve()
    else:
        parser.error("provide either --lsp-bin PATH or --build")

    suites = tuple(
        s for s in PRODUCT_SUITES if not (args.skip_interrupt and s.name == "interrupt")
    )
    receipt = run_gate(
        repo=repo,
        lsp_bin=lsp_bin,
        node_bin=args.node,
        suites=suites,
        timeout_sec=args.timeout_sec,
    )
    rendered = json.dumps(receipt, indent=2, sort_keys=False) + "\n"
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(rendered, encoding="utf-8")
    print(
        f"[lsp-gate] summary: {receipt['suites_passed']}/{receipt['suites_total']} suites passed "
        f"(sha256={receipt['lsp_bin_sha256'][:12]})",
        flush=True,
    )
    return 0 if receipt["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
