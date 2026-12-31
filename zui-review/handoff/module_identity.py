"""Independent ZIL module-identity cases. Run with Python 3 and a configured ZIL toolchain."""
import os
from pathlib import Path
import subprocess
import tempfile


def make_case(root, case):
    def write(name, text):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text + "\n", encoding="utf-8")

    def package(name, *deps):
        entry = "main" if name == "app" else "lib"
        lines = ["[package]", f'root = "{entry}.zil"']
        if deps:
            lines += ["[dependencies]"] + [f'{d} = "../{d}"' for d in deps]
        write(f"{name}/Zil.toml", "\n".join(lines))

    if case in ("diamond", "normalized"):
        package("app", "base", "ui")
        package("ui", "base")
        package("base")
        write("base/lib.zil", "pub struct RootId { pub id: i32 }")
        target = "base.lib" if case == "diamond" else "base"
        write("ui/lib.zil", f"import {target} as abi;\n"
              "pub fn take(x: abi.RootId) -> i32 { x.id }")
        write("app/main.zil", "import base;\nimport ui;\n"
              "fn main() -> i32 { ui.take(base.RootId { id: 0 }) }")
        return

    package("app", "a", "b")
    for name, result in (("a", 1), ("b", 2)):
        package(name)
        rename = case == "distinct" and name == "b"
        module = "other" if rename else "detail"
        write(f"{name}/{module}.zil", f"pub fn value() -> i32 {{ {result} }}")
        use = "other as detail" if rename else "detail"
        write(f"{name}/lib.zil", f"import {use};\n"
              "pub fn get() -> i32 { detail.value() }")
    order = ("b", "a") if case == "reversed" else ("a", "b")
    write("app/main.zil", "".join(f"import {n};\n" for n in order) +
          "fn main() -> i32 { if a.get() == 1 && b.get() == 2 { 0 } "
          "else { a.get() * 10 + b.get() } }")


def main():
    zil = os.environ.get("ZIL", "zil")
    if Path(zil).is_file():
        zil = str(Path(zil).resolve())
    failed = 0
    with tempfile.TemporaryDirectory(prefix="zil-modules-") as tmp:
        subprocess.run([zil, "--version"], cwd=tmp, check=True, timeout=30)
        for case in ("names", "reversed", "distinct", "diamond", "normalized"):
            root = Path(tmp).resolve() / case
            make_case(root, case)
            exe = root / ("probe.exe" if os.name == "nt" else "probe")
            for stage, cmd in (
                ("lock", [zil, "lock", "app"]),
                ("check", [zil, "check", "app"]),
                ("build", [zil, "build", "app", "--backend", "llvm-api",
                           "--opt", "O0", "-o", str(exe)]),
                ("run", [str(exe)]),
            ):
                p = subprocess.run(cmd, cwd=root, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, text=True, timeout=120)
                if p.returncode or stage == "run":
                    print(f"{case}: {stage}={p.returncode}")
                if p.returncode:
                    print(p.stdout.rstrip())
                    failed += 1
                    break
    return int(failed != 0)


if __name__ == "__main__":
    raise SystemExit(main())
