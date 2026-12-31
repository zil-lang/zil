"""ZUI 0.5.3 原型与对照样例复验脚本。只在临时目录内生成构建产物。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import os
import subprocess
import sys

ROOT = Path(__file__).resolve().parent / "probes"
ZIL = os.environ.get("ZIL", "zil")
NATIVE = (
    "dyn_fn_explicit_region "
    "generic_impl_loop_pass "
    "vec_index_nested_pass "
    "zui_k1_bounded_proto"
).split()
REJECTED = {
    "generic_impl_slice_fail": ("analyze", ["E-SAFETY-SOLVE"], "EscapingLocalBorrow"),
    "vec_get_mut_nested_fail": ("analyze", ["E-SAFETY-SOLVE"], "LoanConflict"),
}


def run(*args, cwd):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, timeout=60)


def probe(name, folder):
    source = ROOT / (name + ".zil")
    checked = run(ZIL, "check", source, "--json", cwd=folder)
    report = json.loads(checked.stdout)
    if name in REJECTED:
        phase, codes, marker = REJECTED[name]
        ds = report["diagnostics"]
        if (checked.returncode != 1 or report["status"] != "SafeReject"
                or report["phase"] != phase or [d["code"] for d in ds] != codes
                or not any(marker in d["message"] for d in ds)):
            raise ValueError(("diagnostic changed, inspect this case", report.get("status"), ds))
        return {"status": "reproduced", "phase": phase, "codes": codes, "detail": marker}

    if checked.returncode or report.get("status") != "Success" or not report.get("verification_runs"):
        raise ValueError(("check failed", report.get("diagnostics")))
    result = {"status": "native", "runs": []}
    for backend in ["llvm-api", "clang"]:
        for opt in ["O0", "O2"]:
            target = folder / f"{name}-{backend}-{opt}"
            proc = run(ZIL, "build", source, "--json", "--backend", backend,
                       "--opt", opt, "-o", target, cwd=folder)
            info = json.loads(proc.stdout)
            native = info.get("native_codegen") or {}
            if (proc.returncode or info.get("status") != "Success" or not info.get("verification_runs")
                    or native.get("backend") != backend or native.get("fallback") or not target.is_file()):
                raise ValueError(("build failed", backend, opt, info.get("diagnostics")))
            test = run(target, cwd=folder)
            if test.returncode != 0:
                raise ValueError(("execution failed", backend, opt, test.returncode))
            result["runs"].append(f"{backend}/{opt}=0")
    return result


def main():
    names = sorted(NATIVE + list(REJECTED))
    if not names or names != sorted(p.stem for p in ROOT.glob("*.zil")):
        raise ValueError("用例清单与文件不符")
    with TemporaryDirectory() as work:
        cwd = Path(work)
        version = run(ZIL, "version", cwd=cwd)
        version.check_returncode()
        result = {"version": version.stdout.strip(), "cases": {}}
        for name in names:
            try:
                result["cases"][name] = probe(name, cwd)
            except Exception as exc:
                result["cases"][name] = {"status": "error", "error": str(exc)}
        rows = result["cases"].values()
        result["counts"] = {kind: sum(row["status"] == kind for row in rows)
                            for kind in ["native", "reproduced", "error"]}
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return int(result["counts"]["error"] != 0)


if __name__ == "__main__":
    sys.exit(main())
