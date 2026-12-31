"""在临时目录生成并实跑 K2 的原型观察、登记失败与修订对照。"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE.parent))
from run import PROBES, build_and_run_4way, run


def fixture(src, name):
    if src.count("        // CHECK 0:") != 1:
        raise ValueError("找不到测试入口")
    head = src.split("        // CHECK 0:")[0]
    if name != "journal":
        head = head.replace("fn main() -> i32 {", "fn scenario(test: i64) -> i32 {")
    return head + (HERE / (name + ".zil.in")).read_text()


def inject(src):
    site = "if !push_i64(self.*.scopes[sslot].node_slots~, slot) {"
    if src.count(site) != 1:
        raise ValueError("节点登记点已变化")
    return src.replace(site, """if (self.*.data.*.inject_fail_row_key == -2 && text_val == 1005) ||
           !push_i64(self.*.scopes[sslot].node_slots~, slot) {""")




def drop_case(src):
    # 只增加可读的观察字段，保持提交、构建和释放路径原样。
    src = src.split("        // CHECK 0:")[0]
    src = src.replace("struct Metrics {", "struct Metrics { seen_key: i64 = -1, seen_value: i64 = -1, seen_version: i64 = -1,")
    src = src.replace("struct ResGuard<@s> { m: Metrics@s }", "struct ResGuard<@s> { m: Metrics@s, u: UiCore<@s>@s }")
    src = src.replace("ResGuard { m: m }", "ResGuard { m: m, u: u }")
    src = src.replace("self.m.*.total_drops += 1;", """self.m.*.total_drops += 1;
        if self.u.*.rows.len() > 0 {
            self.m.*.seen_key = self.u.*.rows[0].biz_key;
            self.m.*.seen_value = self.u.*.data.*.scalar_x;
            self.m.*.seen_version = self.u.*.data.*.committed_ver;
        }""")
    return src + """
        let prior = data.*.committed_ver;
        if !data.*.begin_tent() { return 201; }
        data.*.tent.scalar_x = 777;
        data.*.tent.scroll_top = 1;
        if !h1.commit_tent() || m.*.total_drops != 1 { return 202; }
        if data.*.scalar_x != 777 || data.*.committed_ver != prior + 1 || core1.*.rows[0].biz_key != 101 { return 203; }
        if m.*.seen_key != 101 || m.*.seen_value != 10 || m.*.seen_version != prior { return 204; }
        h1.shutdown();
        h2.shutdown();
    }
    return 0;
}
"""

def generate(tmp):
    orig = (PROBES / "zui_k2_reactive_proto.zil").read_bytes()
    if hashlib.sha256(orig).hexdigest() != "abe6d0a53f67a4ab9336bdb8940196590e284db3db2c07ce8a2067a6d1a7d914":
        raise ValueError("K2 基线变化，请先复核对照")
    path = tmp / "k2.zil"
    path.write_bytes(orig)
    subprocess.run(["git", "apply", str(HERE / "commit.diff")], check=True, cwd=tmp)
    guarded = path.read_text()
    cleaned = fixture(inject(guarded), "journal").replace("live_nodes != 23", "live_nodes != 22")
    cleaned = cleaned.replace("live_nodes != 1 ||", "live_nodes != 0 ||")
    return {
        "observed": fixture(orig.decode(), "observations"),
        "journal": fixture(inject(orig.decode()), "journal"),
        "guarded": guarded,
        "positive": fixture(guarded, "positive"),
        "journal_clean": cleaned,
        "observe_drop": drop_case(orig.decode()),
        "publish_drop": drop_case(guarded).replace("seen_value != 10", "seen_value != 777")
                                     .replace("seen_version != prior {", "seen_version != prior + 1 {"),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil", default=os.environ.get("ZIL", "zil"))
    parser.add_argument("--emit", type=Path, help="仅输出可独立编译的副本，需指定新目录")
    args = parser.parse_args()
    with TemporaryDirectory() as temp:
        tmp = Path(temp)
        cases = generate(tmp)
        folder = args.emit or tmp
        if args.emit:
            folder.mkdir()
        results = {}
        for name, text in cases.items():
            p = folder / (name + ".zil")
            p.write_text(text)
            if not args.emit:
                results[name] = build_and_run_4way(args.zil, p, name, tmp)
        if not args.emit:
            version = run(args.zil, "version", cwd=tmp).stdout.strip()
            print(json.dumps(dict(version=version, runs=results), indent=2))
