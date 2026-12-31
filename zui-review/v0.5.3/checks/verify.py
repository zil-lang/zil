"""复核 GM 提交 22875c4 的原型、诊断、兼容存储与五行窗口实验。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import argparse
import hashlib
import json
import re
import subprocess
import sys
import textwrap

HERE = Path(__file__).resolve().parent
BASE = HERE.parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(BASE))
import run as gm


def observe(source, fixture):
    head = "        // Warmup 1 toggle"
    body = "        m.*.row_builds += 1;"
    if source.count(head) != 1 or source.count(body) != 1:
        raise ValueError("原型插入位置改变")
    # 只在测试构造器里注入业务失败，保留被测调度、构建、发布和释放路径。
    injected = body + """
        if model.*.inject_fail && row_key == 8 {
            u.*.build_err = AttachErr.InjectedFail;
            return u.none();
        }"""
    return source.split(head)[0].replace(body, injected) + (HERE / fixture).read_text()


def prepare(work):
    source = (BASE / "probes/zui_k1_bounded_proto.zil").read_bytes()
    if hashlib.sha256(source).hexdigest() != "8257099fd57510cf3da4ea9a6da3c8a76d70f93385079bec4320605d0ff4b2dd":
        raise ValueError("GM 基线发生变化，请先复核补丁")
    f = work / "k1.zil"
    f.write_bytes(source)
    samples = {"original": f.read_text()}
    for name, patch in [("store", "01-store.diff"), ("window", "02-window.diff")]:
        subprocess.run(["git", "apply", str(HERE / patch)], cwd=work, check=True)
        samples[name] = f.read_text()
    samples["observed"] = observe(samples["original"], "observations.zil.in")
    samples["observed_store"] = observe(samples["store"], "observations.zil.in")
    samples["positive"] = observe(samples["window"], "positive.zil.in")
    doc = (BASE / "zil-zui-collaboration.md").read_text()
    snippets = re.findall(r"```zil\n(.*?)  ```", doc, re.S)
    if len(snippets) != 5:
        raise ValueError("候选清单改变")
    for name, src in zip(["c1", "c2", "c3", "vec", "l1"], snippets):
        samples[name] = textwrap.dedent(src)
    samples["layout"] = (HERE / "layout.zil").read_text()
    samples["empty_key"] = (HERE / "empty_key.zil").read_text()
    samples["empty_int"] = samples["empty_key"].replace("Key<@self.entries>", "i32")
    samples["plain_union"] = samples["c1"].replace("bool | S@u", "bool | i64")
    samples["named_read"] = samples["c2"].replace(
        "fn main()", "fn read<@a>(p: View<@a>) -> i64 { p.a.*.x }\nfn main()"
    ).replace("    let f = (p: View<@a>) => p.a.*.x;\n", "").replace("if f(v)", "if read(v)")
    samples["runtime_text"] = samples["l1"].replace("#(", "(")
    for name in ["c3_pass", "g1_ptr_index", "g1_plain_get"]:
        samples[name] = (BASE.parent / "v0.5.2/probes" / (name + ".zil")).read_text()
    for name, src in samples.items():
        (work / (name + ".zil")).write_text(src)
    return samples


def verify(work, baseline):
    samples = prepare(work)
    gm.ROOT = work
    solver = "E-SAFETY-SOLVE"
    main = baseline == "main-d1c6f78"
    rejected = {
        "c1": (solver, "TypeMismatch"),
        "c2": (solver, "EscapingLocalBorrow"),
        "c3": (solver, "UnknownBlock", "RegionEscape"),
        "vec": (solver, "EscapingLocalBorrow"),
        "l1": ("E-CT-UNSUPPORTED" if main else "E-CT-EVAL", "static UTF-8 data"),
        "layout": ("E-NAME-UNRESOLVED", "std.meta"),
    }
    if main:
        for name in ["empty_key", "original", "observed"]:
            rejected[name] = (solver, "Pool key does not belong to this Pool instance")
    result = {"baseline": baseline, "version": gm.run(gm.ZIL, "version", cwd=work).stdout.strip(),
              "diagnostics": {}, "native": {}}
    for name in samples:
        if name not in rejected:
            result["native"][name] = gm.probe(name, work)["runs"]
            continue
        code, *details = rejected[name]
        proc = gm.run(gm.ZIL, "check", work / (name + ".zil"), "--json", cwd=work)
        info = json.loads(proc.stdout)
        ds = info["diagnostics"]
        unsupported = (main and name == "l1")
        phase = "analyze" if code == solver else "types"
        if (proc.returncode != (3 if unsupported else 1)
                or info["status"] != ("Unsupported" if unsupported else "SafeReject")
                or info["phase"] != phase or not ds or any(d["code"] != code for d in ds)
                or not all(any(marker in d["message"] for d in ds) for marker in details)):
            raise ValueError((name, info["status"], ds))
        result["diagnostics"][name] = [code, len(ds), *details]
    result["native_runs"] = sum(map(len, result["native"].values()))
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", choices=["release", "main-d1c6f78"], default="release")
    parser.add_argument("--emit", type=Path, help="仅生成用例到新目录，不运行")
    args = parser.parse_args()
    if args.emit:
        args.emit.mkdir()
        with TemporaryDirectory() as tmp:
            for case, source in prepare(Path(tmp)).items():
                (args.emit / (case + ".zil")).write_text(source)
    else:
        with TemporaryDirectory() as tmp:
            print(json.dumps(verify(Path(tmp), args.baseline), ensure_ascii=False, indent=2))
