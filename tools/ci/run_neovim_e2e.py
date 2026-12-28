#!/usr/bin/env python3
"""Run the real Neovim (`nvim --headless`) daily-workflow E2E test against `zil-lsp`."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lsp_bin", help="Path to compiled zil-lsp executable")
    parser.add_argument("--nvim", default="nvim", help="Path to Neovim binary")
    args = parser.parse_args()

    repo = Path(__file__).resolve().parents[2]
    lsp_bin = Path(args.lsp_bin).resolve()
    if not lsp_bin.is_file():
        print(f"error: zil-lsp binary not found: {lsp_bin}", file=sys.stderr)
        return 2

    nvim_bin = shutil.which(args.nvim)
    if not nvim_bin:
        print(f"error: Neovim executable `{args.nvim}` not found on PATH", file=sys.stderr)
        return 2

    lua_script = repo / "editors" / "neovim" / "verify_e2e.lua"
    with tempfile.TemporaryDirectory(prefix="zil-neovim-e2e-") as tmp:
        proj = Path(tmp)
        (proj / "Zil.toml").write_text(
            '[package]\nroot = "main.zil"\n',
            encoding="utf-8",
        )
        (proj / "main.zil").write_text(
            "import math;\n\n"
            "pub fn main() -> i32 {\n"
            "    let v = math.inc_pos(5);\n"
            "    if v == 6 {\n"
            "        return 0;\n"
            "    }\n"
            "    return 1;\n"
            "}\n",
            encoding="utf-8",
        )
        (proj / "math.zil").write_text(
            "pub fn inc_pos(x: i64) -> i64 {\n"
            "    return x + 1;\n"
            "}\n",
            encoding="utf-8",
        )
        (proj / "helper.zil").write_text(
            "pub fn extra() -> i64 {\n"
            "    return 10;\n"
            "}\n",
            encoding="utf-8",
        )
        (proj / "math.zilp").write_text(
            "#spec inc_pos {\n"
            "    requires 0 <= x && x < 100\n"
            "    no_trap\n"
            "    ensures result == x + 1\n"
            "}\n",
            encoding="utf-8",
        )

        env = os.environ.copy()
        env["ZIL_LSP_BIN"] = str(lsp_bin)
        env["ZIL_E2E_PROJECT"] = str(proj)

        proc = subprocess.run(
            [nvim_bin, "--headless", "-u", "NONE", "-c", f"luafile {lua_script}"],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=60,
        )
        if proc.returncode != 0:
            print(proc.stdout)
            print(proc.stderr, file=sys.stderr)
            return proc.returncode

        line = proc.stdout.strip().splitlines()[-1] if proc.stdout.strip() else ""
        payload = json.loads(line)
        if payload.get("ok") is not True:
            print(f"error: unexpected Neovim E2E payload: {payload}", file=sys.stderr)
            return 1
        print(json.dumps(payload, indent=2))
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
