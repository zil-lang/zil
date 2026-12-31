"""按 docs/projects.md 检验 zil test。0 表示全部符合，1 表示有差异，2 表示实验无效。"""
import itertools
import json
import os
from pathlib import Path
import subprocess
import tempfile

ZIL = os.environ.get("ZIL", "zil")
# 每个项目单独执行，避免一个失败掩盖同批的漏跑。布尔/整数都用 test_ 前缀隔离发现问题。
CASES = [
    ("empty", "fn helper() {}", "E-TEST-EMPTY", {}),
    ("attribute", "#[test]\nfn inventory() -> i32 { return 0; }", "Pass", {"inventory": "pass"}),
    ("prefix", "fn test_helper() -> i32 { return 0; }", "E-TEST-EMPTY", {}),
    ("mixed", "#[test]\nfn missing() -> i32 { return 7; }\n"
              "#[test]\nfn test_ok() -> i32 { return 0; }",
              "Fail", {"missing": "exit:7", "test_ok": "pass"}),
    ("unit", "#[test]\nfn test_case() {}", "Pass", {"test_case": "pass"}),
    ("true", "#[test]\nfn test_case() -> bool { return true; }", "Pass", {"test_case": "pass"}),
    ("false", "#[test]\nfn test_case() -> bool { return false; }", "Fail", {"test_case": "nonzero"}),
    ("zero", "#[test]\nfn test_case() -> i32 { return 0; }", "Pass", {"test_case": "pass"}),
    ("seven", "#[test]\nfn test_case() -> i32 { return 7; }", "Fail", {"test_case": "exit:7"}),
]


def run(folder, backend, opt):
    p = subprocess.run([ZIL, "test", str(folder), "--backend", backend, "--opt", opt, "--json"],
                       capture_output=True, text=True, timeout=60)
    if p.returncode not in (0, 1):
        raise RuntimeError((p.returncode, p.stderr, p.stdout[:400]))
    report = json.loads(p.stdout)
    tests = report.get("tests", [])
    if report["status"] == "SafeReject" and [d["code"] for d in report["diagnostics"]] == ["E-TEST-EMPTY"]:
        if p.returncode == 1 and not tests:
            return "E-TEST-EMPTY", {}
    observed = {t["name"]: t["outcome"] for t in tests}
    passed = sum(t["outcome"] == "pass" for t in tests)
    if (not tests or len(observed) != len(tests) or report["total"] != len(tests)
            or report["passed"] != passed or report["status"] != ("Pass" if p.returncode == 0 else "Fail")
            or (passed == len(tests)) != (p.returncode == 0)
            or any(t["compile_status"] != "Success" or t["verification_runs"] < 1
                   or t["outcome"] not in {"pass", "exit:1", "exit:7"} for t in tests)):
        raise RuntimeError((p.stderr, p.stdout[:600]))
    return report["status"], observed


def main():
    differences = 0
    total = 0
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        (folder / "Zil.toml").write_text('[package]\nroot = "suite.zil"\n', encoding="utf-8")
        for name, source, expected, names in CASES:
            (folder / "suite.zil").write_text(source + "\n", encoding="utf-8")
            subprocess.run([ZIL, "lock", tmp], check=True, capture_output=True, timeout=30)
            for backend, opt in itertools.product(("llvm-api", "clang"), ("O0", "O2")):
                status, got = run(folder, backend, opt)
                ok = status == expected and names.keys() == got.keys() and all(
                    (got[k].startswith("exit:") if v == "nonzero" else v == got[k])
                    for k, v in names.items())
                print(backend, opt, name, status, got, "符合" if ok else "差异")
                total += 1
                differences += int(not ok)
    print(f"{total} 次命令，{differences} 次与文档约定有差异")
    return int(differences != 0)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, subprocess.SubprocessError, RuntimeError, KeyError, ValueError) as exc:
        print("实验无效", exc)
        raise SystemExit(2)
