"""ZUI v0.5.4 K2 原型与诊断对照复验脚本（同时支持 release fd29a73 与 main d1c6f78）。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import argparse
import json
import os
import subprocess
import sys

HERE = Path(__file__).resolve().parent
PROBES = HERE / "probes"


def run(*args, cwd):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, timeout=120)


def build_and_run_4way(zil, source, name, work):
    checked = run(zil, "check", source, "--json", cwd=work)
    report = json.loads(checked.stdout)
    if checked.returncode != 0 or report.get("status") != "Success" or not report.get("verification_runs"):
        raise ValueError((name, "check failed", report.get("diagnostics")))
    runs = []
    for backend in ["llvm-api", "clang"]:
        for opt in ["O0", "O2"]:
            target = work / f"{name}-{backend}-{opt}"
            proc = run(zil, "build", source, "--json", "--backend", backend, "--opt", opt, "-o", target, cwd=work)
            info = json.loads(proc.stdout)
            native = info.get("native_codegen") or {}
            if (proc.returncode != 0 or info.get("status") != "Success" or not info.get("verification_runs")
                    or native.get("backend") != backend or native.get("fallback") or not target.is_file()):
                raise ValueError((name, backend, opt, "build failed", info.get("diagnostics")))
            exec_res = run(target, cwd=work)
            if exec_res.returncode != 0:
                raise ValueError((name, backend, opt, "exit", exec_res.returncode))
            runs.append(f"{backend}/{opt}=0")
    return runs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil", default=os.environ.get("ZIL", "zil"))
    parser.add_argument("--baseline", choices=["release", "main-d1c6f78"], default="release")
    args = parser.parse_args()

    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        ver = run(args.zil, "version", cwd=work)
        ver.check_returncode()

        empty_key_src = (PROBES / "empty_key.zil").read_text()
        empty_int = work / "empty_int.zil"
        empty_int.write_text(empty_key_src.replace("Key<@self.entries>", "i32"))

        result = {
            "baseline": args.baseline,
            "version": ver.stdout.strip(),
            "native": {},
            "diagnostics": {},
        }

        # 1. K2 full reactive editable-list + tent + atomic-commit prototype (MUST pass on BOTH release & main!)
        result["native"]["zui_k2_reactive_proto"] = build_and_run_4way(
            args.zil, PROBES / "zui_k2_reactive_proto.zil", "zui_k2_reactive_proto", work
        )

        # 2. Control: Option<i32> field alongside empty Pool (passes on BOTH)
        result["native"]["empty_int"] = build_and_run_4way(args.zil, empty_int, "empty_int", work)

        # 3. 6-line empty_key.zil: passes on release, rejected on main-d1c6f78
        if args.baseline == "main-d1c6f78":
            checked = run(args.zil, "check", PROBES / "empty_key.zil", "--json", cwd=work)
            info = json.loads(checked.stdout)
            ds = info.get("diagnostics") or []
            if (checked.returncode != 1 or info.get("status") != "SafeReject"
                    or info.get("phase") != "analyze" or not ds
                    or any(d["code"] != "E-SAFETY-SOLVE" for d in ds)
                    or not any("Pool key does not belong to this Pool instance" in d["message"] for d in ds)):
                raise ValueError(("empty_key diagnostic changed", info))
            result["diagnostics"]["empty_key"] = ["E-SAFETY-SOLVE", len(ds), "Pool key does not belong to this Pool instance"]
        else:
            result["native"]["empty_key"] = build_and_run_4way(
                args.zil, PROBES / "empty_key.zil", "empty_key", work
            )

        result["native_runs"] = sum(len(v) for v in result["native"].values())
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0


if __name__ == "__main__":
    sys.exit(main())
