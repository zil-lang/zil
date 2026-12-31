"""在临时副本中插入确定性访问计数，不用插桩代码测时。"""
from pathlib import Path
import json
import os
import sys
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
BASE = HERE.parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(BASE))
import bench
from run import run


def make_source():
    src = bench.KERNEL.read_text().split(bench.MARKER)[0]
    src += bench.DRIVER.read_text().split("        // 1. COLD MOUNT")[0]
    src += """        let panel = mount_inspector(h1, true);
        if panel.root.slot < 0 { return 160; }
"""
    src += (HERE / "work.zil.in").read_text()
    for old, new in [
        ("struct Metrics {", "struct Metrics { probes: i64, deps: i64, calcs_seen: i64, readers: i64,"),
        ("let m = Metrics {", "let m = Metrics { probes: 0, deps: 0, calcs_seen: 0, readers: 0,"),
        ("pre_reserve_host_budget(512)", "pre_reserve_host_budget(2048)"),
        ("if !keep[j] &&", "u.*.metrics.*.probes += 1; if !keep[j] &&"),
        ("if self.*.dep_edges[i].alive &&", "self.*.metrics.*.deps += 1; if self.*.dep_edges[i].alive &&"),
        ("if self.*.calcs[i].alive &&", "self.*.metrics.*.calcs_seen += 1; if self.*.calcs[i].alive &&"),
        ("if self.*.key_readers[i].alive {", "self.*.metrics.*.readers += 1; if self.*.key_readers[i].alive {"),
    ]:
        if src.count(old) != 1:
            raise ValueError(old)
        src = src.replace(old, new)
    return src


def measure(zil):
    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        src, target = work / "count.zil", work / "count"
        src.write_text(make_source())
        proc = run(zil, "build", "--json", "--backend", "llvm-api", "--opt", "O2", src, "-o", target, cwd=work)
        report = json.loads(proc.stdout)
        if (proc.returncode or not report.get("verification_runs")
                or report["native_codegen"]["backend"] != "llvm-api" or report["native_codegen"]["fallback"]):
            raise ValueError(report["diagnostics"])
        result = run(target, cwd=work)
        result.check_returncode()
    records = [line.split() for line in result.stdout.splitlines()]
    if [row[:2] for row in records] != [["M", str(i)] for i in range(1, 6)] * 4:
        raise ValueError(records)
    keys = ["window", "old_slots_tested", "edge_slots", "calc_slots", "reader_slots"]
    return [dict(zip(keys, [int(x[2]) for x in records[i:i+5]])) for i in range(0, 20, 5)]


if __name__ == "__main__":
    print(json.dumps(measure(os.environ.get("ZIL", "zil")), indent=2))
