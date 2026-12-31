"""ZUI 0.5.2 评审样例对照。只在临时目录内生成构建产物。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import os
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent / "probes"
ZIL = os.environ.get("ZIL", "zil")
NATIVE = ("b_owner b_tree c3_local c3_pass drop_pool_min drop_scope g1_index "
          "g1_mount g1_plain_get g1_ptr_index g1_vec l8_slice l9_record pool_key").split()
REJECTED = {
    **{name: ("analyze", ["E-SAFETY-SOLVE"], "RegionEscape")
       for name in ["c3_capture", "c3_explicit", "c3_move"]},
    **{name: ("analyze", ["E-SAFETY-SOLVE"], "EscapingLocalBorrow")
       for name in ["g1_paren", "g1_ptr_get"]},
    "g1_attachment": ("types", ["E-TYPE-MISMATCH", "E-UNSUPPORTED"], "calls of values"),
    "g1_later": ("types", ["E-TYPE-MISMATCH"], "expected type"),
    "l8_implicit": ("types", ["E-TYPE-MISMATCH"], "expected type"),
    "l9_parameter": ("parse", ["E-PARSE-EXPECTED"], "RParen"),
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
        expected = (3, "Unsupported") if "E-UNSUPPORTED" in codes else (1, "SafeReject")
        if ((checked.returncode, report["status"]) != expected or report["phase"] != phase
                or [d["code"] for d in ds] != codes or not any(marker in d["message"] for d in ds)):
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
            if name == "b_tree" and backend == "llvm-api" and opt == "O0":
                ll = target.with_suffix(".ll")
                if ll.exists():
                    result["ir_names"] = re.findall(
                        r"^define [^@]*@(__zil_fn_Ui__col[^ (]*)", ll.read_text(), re.M)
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
