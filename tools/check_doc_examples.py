#!/usr/bin/env python3
"""Extract, compile, verify, and execute runnable ZIL code blocks in Markdown docs.

Supported fenced block tags:
  - ```zil         Must build (`zil build --opt <opt>`) and execute with expected exit
                   code (default 0; override via `// expect-exit: <N>`). Optional
                   `// expect-stdout: <line>` directives verify exact stdout lines.
  - ```zil-reject  Must be safely rejected (`SafeReject`) by `zil build --json` with no
                   output binary produced. Optional `// expect-diag: <CODE>` directives
                   verify diagnostic code substrings.
  - ```zil-snippet Non-standalone conceptual snippet; skipped cleanly without desyncing
                   Markdown fence parsing.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_DOCS = [
    ROOT / "README.md",
    ROOT / "docs" / "guide" / "quickstart.md",
    ROOT / "docs" / "guide" / "cheatsheet.md",
    ROOT / "docs" / "guide" / "language-tour.md",
    ROOT / "docs" / "guide" / "scope-ownership-guide.md",
    ROOT / "docs" / "guide" / "async-guide.md",
]

FENCE_OPEN_RE = re.compile(r"^[ \t]{0,3}(`{3,})([^\n]*)$")


@dataclass
class ExampleBlock:
    doc_path: Path
    index: int
    line: int
    heading: str
    kind: str  # "zil" or "zil-reject"
    code: str
    expect_exit: int = 0
    expect_stdout: list[str] = field(default_factory=list)
    expect_diags: list[str] = field(default_factory=list)


def parse_directives(code: str) -> tuple[int, list[str], list[str]]:
    expect_exit = 0
    expect_stdout: list[str] = []
    expect_diags: list[str] = []
    for raw_line in code.splitlines():
        line = raw_line.strip()
        if line.startswith("// expect-exit:"):
            expect_exit = int(line.split(":", 1)[1].strip())
        elif line.startswith("// expect-stdout:"):
            expect_stdout.append(line.split(":", 1)[1].strip())
        elif line.startswith("// expect-diag:"):
            expect_diags.append(line.split(":", 1)[1].strip())
    return expect_exit, expect_stdout, expect_diags


def extract_zil_blocks(doc_path: Path) -> list[ExampleBlock]:
    blocks: list[ExampleBlock] = []
    heading = "(top)"
    in_block = False
    fence_len = 0
    block_tag = ""
    block_start = 0
    buf: list[str] = []

    for lineno, line in enumerate(doc_path.read_text(encoding="utf-8").splitlines(), 1):
        if not in_block:
            m_head = re.match(r"^(#{1,6})\s+(.*)$", line)
            if m_head:
                heading = m_head.group(2).strip()
            m_fence = FENCE_OPEN_RE.match(line)
            if m_fence:
                in_block = True
                fence_len = len(m_fence.group(1))
                info = m_fence.group(2).strip()
                tokens = info.split()
                block_tag = tokens[0] if tokens else ""
                # Treat `zil ignore` or `zil snippet` as non-runnable snippets.
                if block_tag == "zil" and len(tokens) > 1 and tokens[1] in {"ignore", "snippet", "no_run"}:
                    block_tag = "zil-snippet"
                block_start = lineno + 1
                buf = []
        else:
            stripped = line.strip()
            if stripped.startswith("`" * fence_len) and set(stripped) == {"`"}:
                in_block = False
                if block_tag in {"zil", "zil-reject"}:
                    code = "\n".join(buf) + "\n"
                    expect_exit, expect_stdout, expect_diags = parse_directives(code)
                    blocks.append(
                        ExampleBlock(
                            doc_path=doc_path,
                            index=len(blocks) + 1,
                            line=block_start,
                            heading=heading,
                            kind=block_tag,
                            code=code,
                            expect_exit=expect_exit,
                            expect_stdout=expect_stdout,
                            expect_diags=expect_diags,
                        )
                    )
                buf = []
            else:
                buf.append(line)

    if in_block:
        raise ValueError(f"Unclosed fenced code block starting at {doc_path}:L{block_start - 1}")

    return blocks


def resolve_zil_bin(explicit: str | None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env_bin = os.environ.get("ZIL_BIN")
    if env_bin:
        candidates.append(Path(env_bin))
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    if target_dir:
        candidates.extend(
            [
                Path(target_dir) / "release" / "zil",
                Path(target_dir) / "debug" / "zil",
            ]
        )
    candidates.extend(
        [
            ROOT / "target" / "release" / "zil",
            ROOT / "target" / "debug" / "zil",
        ]
    )
    for c in candidates:
        if c.is_file() and os.access(c, os.X_OK):
            return c.resolve()
    raise FileNotFoundError(
        "Could not locate zil binary; pass --zil-bin or set ZIL_BIN (or build with cargo build -p zil-cli)."
    )


def run_examples(
    zil_bin: Path,
    doc_paths: list[Path],
    opt: str,
    require_examples: bool = True,
) -> int:
    all_blocks: list[ExampleBlock] = []
    per_doc_counts: dict[Path, int] = {}
    for p in doc_paths:
        blocks = extract_zil_blocks(p)
        per_doc_counts[p] = len(blocks)
        all_blocks.extend(blocks)

    if require_examples:
        missing = [p for p, cnt in per_doc_counts.items() if cnt == 0]
        if missing:
            for p in missing:
                rel = p.relative_to(ROOT).as_posix() if p.is_relative_to(ROOT) else str(p)
                print(
                    f"ERROR: {rel} contains 0 checked ```zil / ```zil-reject blocks",
                    file=sys.stderr,
                )
            return 1

    if not all_blocks:
        print("ERROR: no ```zil or ```zil-reject blocks found", file=sys.stderr)
        return 1

    failures: list[str] = []
    with tempfile.TemporaryDirectory(prefix="zil-doc-examples-") as tmp:
        tmp_path = Path(tmp)
        for global_idx, blk in enumerate(all_blocks, 1):
            rel_doc = (
                blk.doc_path.relative_to(ROOT).as_posix()
                if blk.doc_path.is_relative_to(ROOT)
                else str(blk.doc_path)
            )
            src_path = tmp_path / f"ex_{global_idx:03d}.zil"
            out_bin = tmp_path / f"ex_{global_idx:03d}"
            src_path.write_text(blk.code, encoding="utf-8")

            if blk.kind == "zil-reject":
                build_cmd = [
                    str(zil_bin),
                    "build",
                    str(src_path),
                    "-o",
                    str(out_bin),
                    "--opt",
                    opt,
                    "--json",
                ]
                proc = subprocess.run(
                    build_cmd,
                    cwd=ROOT,
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                try:
                    report = json.loads(proc.stdout)
                except json.JSONDecodeError:
                    report = {}
                status = report.get("status")
                diags_text = json.dumps(report.get("diagnostics", []), ensure_ascii=False)
                if proc.returncode == 0 or status != "SafeReject" or out_bin.exists():
                    msg = (
                        f"FAIL [zil-reject expected SafeReject] #{blk.index} {rel_doc}:L{blk.line} ({blk.heading})\n"
                        f"  exit={proc.returncode} status={status!r} artifact_exists={out_bin.exists()}\n"
                        f"  stdout: {proc.stdout.strip()}\n"
                        f"  stderr: {proc.stderr.strip()}"
                    )
                    print(msg, file=sys.stderr)
                    failures.append(msg)
                    continue
                missing_diags = [d for d in blk.expect_diags if d not in diags_text]
                if missing_diags:
                    msg = (
                        f"FAIL [zil-reject missing diag {missing_diags}] #{blk.index} {rel_doc}:L{blk.line} ({blk.heading})\n"
                        f"  diagnostics: {diags_text}"
                    )
                    print(msg, file=sys.stderr)
                    failures.append(msg)
                    continue
                print(f"PASS [reject/{opt}] #{blk.index:02d} {rel_doc}:L{blk.line} — {blk.heading}")
                continue

            build_cmd = [str(zil_bin), "build", str(src_path), "-o", str(out_bin), "--opt", opt]
            build_proc = subprocess.run(
                build_cmd,
                cwd=ROOT,
                capture_output=True,
                text=True,
                timeout=60,
            )
            if build_proc.returncode != 0:
                msg = (
                    f"FAIL [build/{opt}] #{blk.index} {rel_doc}:L{blk.line} ({blk.heading})\n"
                    f"  stdout: {build_proc.stdout.strip()}\n"
                    f"  stderr: {build_proc.stderr.strip()}"
                )
                print(msg, file=sys.stderr)
                failures.append(msg)
                continue

            run_proc = subprocess.run(
                [str(out_bin)],
                cwd=ROOT,
                capture_output=True,
                text=True,
                timeout=30,
            )
            if run_proc.returncode != blk.expect_exit:
                msg = (
                    f"FAIL [run/{opt} exit={run_proc.returncode} expected={blk.expect_exit}] "
                    f"#{blk.index} {rel_doc}:L{blk.line} ({blk.heading})\n"
                    f"  stdout: {run_proc.stdout.strip()}\n"
                    f"  stderr: {run_proc.stderr.strip()}"
                )
                print(msg, file=sys.stderr)
                failures.append(msg)
                continue

            if blk.expect_stdout:
                actual_lines = [ln.strip() for ln in run_proc.stdout.splitlines()]
                if actual_lines != blk.expect_stdout:
                    msg = (
                        f"FAIL [stdout/{opt}] #{blk.index} {rel_doc}:L{blk.line} ({blk.heading})\n"
                        f"  expected: {blk.expect_stdout!r}\n"
                        f"  actual:   {actual_lines!r}"
                    )
                    print(msg, file=sys.stderr)
                    failures.append(msg)
                    continue

            print(f"PASS [run/{opt}] #{blk.index:02d} {rel_doc}:L{blk.line} — {blk.heading}")

    print(
        f"\nSummary ({opt}): {len(all_blocks) - len(failures)}/{len(all_blocks)} checked ZIL doc examples passed "
        f"across {len(doc_paths)} document(s)."
    )
    return 0 if not failures else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zil-bin", help="path to compiled zil binary")
    parser.add_argument("--opt", default="O0", choices=["O0", "O2"], help="optimization level (default: O0)")
    parser.add_argument(
        "--allow-empty",
        action="store_true",
        help="allow input markdown files with 0 checked ```zil / ```zil-reject blocks",
    )
    parser.add_argument(
        "docs",
        nargs="*",
        help="markdown files to check (default: README.md and all runnable docs/guide/*.md pages)",
    )
    args = parser.parse_args()

    zil_bin = resolve_zil_bin(args.zil_bin)
    doc_paths = [Path(d).resolve() for d in args.docs] if args.docs else DEFAULT_DOCS
    return run_examples(zil_bin, doc_paths, args.opt, require_examples=not args.allow_empty)


if __name__ == "__main__":
    sys.exit(main())
