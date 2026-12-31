"""复核当前 ZIL 基线的能力边界。预期的反例必须精确匹配。工具或结果变化均报错。"""
import itertools
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ZIL = os.environ.get("ZIL", "zil")
MATRIX = list(itertools.product(("llvm-api", "clang"), ("O0", "O2")))


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def invoke(*args, rc=0):
    result = subprocess.run([ZIL, *map(str, args), "--json"], capture_output=True, text=True, timeout=60)
    require(result.returncode == rc, (args, result.returncode, result.stderr, result.stdout[:600]))
    return json.loads(result.stdout)


def check(src, status, code=None, *flags):
    report = invoke("check", src, *flags, rc={"Success": 0, "SafeReject": 1, "Unsupported": 3}[status])
    require(report["status"] == status, report)
    if code:
        require([d["code"] for d in report["diagnostics"]] == [code], report)
    else:
        require(report["verification_runs"] > 0, report)
    print(src.name, *flags, status, code or "")


def native(src, backend, opt, *flags):
    result = invoke("run", src, "--backend", backend, "--opt", opt, *flags)
    require(result["compile"]["verification_runs"] > 0 and result["run"]["exit_code"] == 0, result)
    print(src.name, backend, opt, "exit=0")


def main(tmp):
    def source(name, text):
        path = tmp / (name + ".zil")
        path.write_text(text, encoding="utf-8")
        return path

    for backend, opt in MATRIX:
        native(HERE / "clock.zil", backend, opt, "--no-heap")

    heap = source("heap", "fn main() -> i32 { var v = Vec.<i32>.new(); v.push(1); return v.at(0).* - 1; }")
    check(heap, "Success")
    check(heap, "SafeReject", "E-ASYNC-NO-HEAP", "--no-heap")
    native(source("ct", "fn main() -> i32 { return #(6 * 7) - 42; }"), "llvm-api", "O2")
    for name, program in [
        ("emit", "#emit quote<ItemList>{ fn value() -> i32 { return 42; } };\nfn main() -> i32 { return value() - 42; }"),
        ("splice", "fn main() -> i32 { return #splice(quote<Expr>{42}) - 42; }"),
        ("ct_for", "fn main() -> i32 { var z = 0; #for (i in 0..3) { z += i; } return z - 3; }"),
    ]:
        check(source(name, program), "Unsupported", "E-UNSUPPORTED")

    derived = (HERE / "derive.zil.in").read_text(encoding="utf-8")
    check(source("unused", derived.split("fn same")[0] + "fn main() -> i32 { return 0; }"), "Success")
    check(source("derived", derived), "SafeReject", "E-GENERIC-ARGUMENT")
    manual = derived.replace("#[derive(cmp.Eq)]", "impl cmp.Eq for Pair { fn eq(self: Self^, other: Self^) -> bool { return self.n == other.n; } }")
    native(source("manual", manual), "llvm-api", "O2")

    for guarded in (True, False):
        name = "guarded" if guarded else "plain"
        body = "if x < 2147483647 { return x + 1; } return x;" if guarded else "return x + 1;"
        function = "pub fn add(x: i32) -> i32 { " + body + " }\n"
        spec = "pub #spec add { no_trap }\n"
        pure = source(name, function + spec + "fn main() -> i32 { return add(0) - 1; }\n")
        result = invoke("prove", pure, "--policy", "bounded", "--solver", "z3", rc=0 if guarded else 1)
        ledger = result["trust_ledger"]
        require(result["verdict"] == ("BoundedPass" if guarded else "Refuted")
                and ledger["obligations"] and result["external_solver_invocations"] > 0, result)
        if not guarded:
            require(any(f["kind"] == "counterexample" and "2147483647" in f["counterexample"]
                        for f in ledger["failures"]), ledger)
        print(name, result["verdict"], "Z3")
        # 单独用外部输入观察优化，防止整例被常量折叠。编译不传证明产物。
        driver = ('extern "C" fn getchar() -> i32;\n'
                  'fn main() -> i32 { var input = 0; trust { input = getchar(); } return add(input); }\n')
        for backend, opt in MATRIX:
            artifacts = []
            for mark in ("annotated", "bare"):
                src = source(name + "_dynamic", function + (spec if mark == "annotated" else "") + driver)
                exe = tmp / (name + "_dynamic")
                report = invoke("build", src, "--backend", backend, "--opt", opt, "-o", exe)
                require(report["verification_runs"] > 0 and report["prover_calls"] == 0, report)
                require(subprocess.run([exe], input=b"A", timeout=10).returncode == 66, exe)
                ir = Path(report["artifacts"]["llvm"]).read_text(encoding="utf-8")
                require("call { i32, i1 } @llvm.sadd.with.overflow.i32" in ir, src)
                asm = subprocess.check_output(["objdump", "-d", exe], text=True)
                trap = bool(re.search(r"\bcall\w*\s+.*<abort@", asm))
                require(trap == (not guarded or opt == "O0"), (exe, backend, opt, trap))
                artifacts.append(exe.read_bytes())
            require(artifacts[0] == artifacts[1], (name, backend, opt, "可执行文件有差异"))
            print(name, backend, opt, "abort =", trap, "带规格与不带规格的可执行文件相同")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder))
