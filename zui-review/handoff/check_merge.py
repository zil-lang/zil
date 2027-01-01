#!/usr/bin/env python3
"""只读核对高风险 PR。不能鉴别共用账号背后的操作者，也不会合并。"""
import argparse
import base64
import json
import re
import subprocess
import sys

OWNER = "zil-lang/zil"
PAGE = "zui-review/handoff/acceptance.md"
START = "<!-- merge-gate:start -->"
END = "<!-- merge-gate:end -->"


def require(ok, why):
    if not ok:
        raise ValueError(why)


def read(path):
    proc = subprocess.run(["gh", "api", "repos/" + path], check=True,
                          stdout=subprocess.PIPE, timeout=30)
    return json.loads(proc.stdout)


def decision(text, repo, number, base, head):
    require(text.count(START) == text.count(END) == 1 and
            text.index(START) < text.index(END), "验收区缺失或重复")
    rows = []
    for line in text.split(START)[1].split(END)[0].strip().splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if cells[0] == "仓库" or set(cells[0]) == {"-"}:
            continue
        require(len(cells) == 6 and cells[1].isdigit(), "验收行格式错误")
        if cells[0] == repo and int(cells[1]) == number:
            rows.append(cells)
    require(len(rows) == 1, "必须有且仅有一条当前决定")
    row = rows[0]
    require(row[2:4] == [base, head], "基线或候选发生变化，须补签")
    require(row[4] == "允许合并" and row[5], "未明确允许合并或没有依据")


def candidate(repo, number):
    pr = read(f"{repo}/pulls/{number}")
    require(pr["state"] == "open" and not pr["draft"] and not pr["merged"],
            "PR 未开放、仍为草稿或已合入")
    require(pr["base"]["ref"] == "main" and pr["base"]["repo"]["full_name"] == repo,
            "目标仓库或分支不符")
    require(pr.get("mergeable") is True and not pr.get("auto_merge"),
            "PR 合并状态未就绪或已开启自动合并")
    base = read(f"{repo}/branches/main")["commit"]["sha"]
    head = pr["head"]["sha"]
    require(pr["base"]["sha"] == base and all(re.fullmatch("[0-9a-f]{40}", s)
            for s in (base, head)), "基线不一致或版本无效")
    return base, head


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", choices=[OWNER, "zil-lang/zui"])
    parser.add_argument("number", type=int)
    args = parser.parse_args()
    repo, n = args.repo, args.number
    require(n > 0, "PR 编号无效")
    base, head = candidate(repo, n)
    review = OWNER + "/branches/review-zui"
    ref = read(review)["commit"]["sha"]
    page = read(f"{OWNER}/contents/{PAGE}?ref={ref}")
    decision(base64.b64decode(page["content"]).decode(), repo, n, base, head)
    checks = read(f"{repo}/commits/{head}/check-runs?per_page=100")
    runs = checks["check_runs"]
    require(0 < len(runs) == checks["total_count"], "无检查或检查列表不完整")
    require(all(r["head_sha"] == head and r["status"] == "completed" and
                r["conclusion"] == "success" for r in runs), "候选检查未全部通过")
    require(candidate(repo, n) == (base, head) and read(review)["commit"]["sha"] == ref,
            "核对期间状态改变，请重新读取")
    print(f"已核对 {repo}#{n} base={base} head={head} review={ref} checks={len(runs)}")
    print("仍须核实应有检查无漏跑、无阻断复核意见，按该 head 合入。")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as exc:
        sys.exit(f"停止合并，核对未通过。{exc}")
