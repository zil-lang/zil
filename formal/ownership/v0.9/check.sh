#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
lean_bin=${LEAN:-lean}
"$lean_bin" --version
python3 --version
python3 - <<'PY'
import hashlib, pathlib, re, sys
if sys.version_info < (3,10) or not __debug__:
    raise SystemExit("Python >= 3.10 with enabled assertions required")
assert hashlib.sha256(pathlib.Path("zil_scope.md").read_bytes()).hexdigest() == "d3cf34dbb518b8ed92d2dd5caa2fa1c13d941eea74426b64bfb285bd778ad507"
for f in pathlib.Path('.').glob('*.lean'):
    assert not re.search(r'\b(sorry|admit|axiom)\b',f.read_text()), f
PY
for src in Kernel.lean Lanes.lean Linear.lean; do
    printf '\n== %s ==\n' "$src"
    "$lean_bin" -DwarningAsError=true "$src"
done
for src in cases.py model.py protocols.py layout_test.py storage_test.py contracts_test.py boundary_test.py transfer_test.py fresh_test.py exit_test.py; do
    printf '\n== %s ==\n' "$src"
    python3 "$src"
done
