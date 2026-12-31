"""对照 d1c6f78 的测试入口行为和 v0.2 提案。仅在临时目录生成 ZIL 小项目。"""
import argparse
import itertools
import json
import os
from pathlib import Path
import subprocess
import tempfile

ZIL = os.environ.get("ZIL", "zil")
EMPTY = "E-TEST-EMPTY"
BAD = "E-TEST-SIGNATURE"  # 提案诊断，尚未定案
ROOT = 'import std.env;\n#[test]\nfn test_same() { env.exit(23); }'
DEPENDENCY = 'import std.env;\npub fn test_same() { env.exit(37); }'
MARKED = '#[test]\nfn test_same() {}'
ERROR = 'enum E { No, }\n#[test]\nfn test_same() -> ()!E '
EXTERN = 'extern "C" fn test_mode() -> i32;'


# 名称、根源码、额外文件、当前基线、建议合同。元组用来源文件区分同名函数。
def results(*outcomes):
    return tuple(sorted(zip(("main.zil", "extra.zil"), outcomes)))


PASS = results("pass")
FAIL23 = results("exit:23")
CASES = [
    ("local", ROOT, {}, FAIL23, FAIL23),
    ("import", "import helper;\n" + ROOT, {"helper.zil": DEPENDENCY}, results("exit:37"), FAIL23),
    ("silent", "import helper;\n" + ROOT, {"helper.zil": "pub fn test_same() {}"}, PASS, FAIL23),
    ("reverse", "import helper;\n" + MARKED, {"helper.zil": DEPENDENCY}, results("exit:37"), PASS),
    ("listed", ROOT, {"extra.zil": DEPENDENCY.replace("pub fn", "#[test]\nfn")},
     results("exit:23", "exit:37"), results("exit:23", "exit:37")),
    ("extern", EXTERN, {}, EMPTY, EMPTY),
    ("marked-extern", "#[test]\n" + EXTERN, {}, EMPTY, BAD),
    ("parameter", "#[test]\nfn test_same(x: i32) {}", {}, EMPTY, BAD),
    ("generic", "#[test]\nfn test_same<T>() {}", {}, results("compile:E-CODEGEN"), BAD),
    ("error", ERROR + "{ return .err(E.No); }", {}, results("exit:1"), BAD),
    ("ok", ERROR + "{ return .ok(()); }", {}, PASS, BAD),
    ("ok-seven", ERROR.replace("()!E", "i32!E") + "{ return 7; }", {}, PASS, BAD),
    ("byte", "#[test]\nfn test_same() -> u8 { return 7u8; }", {}, PASS, BAD),
    ("record", "struct S { n: i32, }\n#[test]\nfn test_same() -> S { return S { n: 7 }; }", {}, PASS, BAD),
    ("wide-positive", "#[test]\nfn test_same() -> i32 { return 256; }", {}, PASS, results("exit:1")),
    ("wide-negative", "#[test]\nfn test_same() -> i32 { return -256; }", {}, PASS, results("exit:1")),
]


def observe(folder, backend, opt, expected_name):
    cmd = [ZIL, "test", str(folder), "--backend", backend, "--opt", opt, "--json"]
    process = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    report = json.loads(process.stdout)

    def require(ok):
        if not ok:
            raise ValueError((cmd, process.returncode, process.stdout[:600], process.stderr[:300]))

    tests = report.get("tests", [])
    if report["status"] == "SafeReject":
        require(process.returncode == 1 and not tests and len(report["diagnostics"]) == 1)
        return report["diagnostics"][0]["code"]
    require(tests and report["total"] == len(tests))
    passed = sum(t["outcome"] == "pass" for t in tests)
    success = passed == len(tests)
    require(report["passed"] == passed and report["status"] == ("Pass" if success else "Fail"))
    require(process.returncode == (0 if success else 1))
    observed = []
    for t in tests:
        path = Path(t["source"])
        require(path.parent.resolve() == folder.resolve() and t["name"] == expected_name)
        outcome = t["outcome"]
        if outcome == "compile-failed":
            require(t["compile_status"] == "SafeReject" and len(t["diagnostics"]) == 1)
            code = t["diagnostics"][0]["code"]
            if code == BAD and len(tests) == 1:
                return BAD
            if code == "E-CODEGEN":
                require("undefined symbol: main" in t["diagnostics"][0]["message"])
            outcome = "compile:" + code
        else:
            require(t["compile_status"] == "Success" and t["verification_runs"] > 0)
            require(outcome in ("pass", "exit:1", "exit:23", "exit:37"))
        observed.append((path.name, outcome))
    return tuple(sorted(observed))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", action="store_true", help="仅核实旧行为可复现，不表示合同通过")
    args = parser.parse_args()
    differences = 0
    runs = 0
    for case, source, others, baseline, proposal in CASES:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            manifest = '[package]\nroot = "main.zil"\n'
            if "extra.zil" in others:
                manifest += 'tests = ["extra.zil"]\n'
            for file, data in {"Zil.toml": manifest, "main.zil": source, **others}.items():
                (folder / file).write_text(data + "\n", encoding="utf-8")
            subprocess.run([ZIL, "lock", tmp], check=True, capture_output=True, timeout=30)
            expected_name = "test_mode" if case in ("extern", "marked-extern") else "test_same"
            for backend, opt in itertools.product(("llvm-api", "clang"), ("O0", "O2")):
                got = observe(folder, backend, opt, expected_name)
                expected = baseline if args.baseline else proposal
                matches = got == expected
                print(case, backend, opt, got, "符合" if matches else f"预期 {expected}")
                runs += 1
                differences += int(not matches)
    print("历史行为" if args.baseline else "建议合同", runs, "次，差异", differences)
    return int(differences != 0)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
        print("实验无效", error)
        raise SystemExit(2)
