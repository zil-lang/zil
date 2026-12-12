#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
lean_bin=${LEAN:-lean}
"$lean_bin" --version
python3 --version
python3 - "$lean_bin" <<'PY'
import hashlib, pathlib, re, sys, tempfile, os, subprocess
if sys.version_info < (3,10) or not __debug__:
    raise SystemExit("Python >= 3.10 with enabled assertions required")
assert hashlib.sha256(pathlib.Path("zil_scope.md").read_bytes()).hexdigest() == "d3cf34dbb518b8ed92d2dd5caa2fa1c13d941eea74426b64bfb285bd778ad507"
for f in pathlib.Path('.').glob('*.lean'):
    assert not re.search(r'\b(sorry|admit|axiom)\b',f.read_text()), f
order = 'Kernel Lanes Linear Source Names Examples Joined Boundary Witness'.split()
assert set(order) == {f.stem for f in pathlib.Path('.').glob('*.lean')}
with tempfile.TemporaryDirectory(prefix="zil09-") as out:
    for stem in order:
        print(f"\n== {stem}.lean ==", flush=True)
        run = subprocess.run([sys.argv[1], "-DwarningAsError=true", "-o",
                              f"{out}/{stem}.olean", f"{stem}.lean"],
                             env=dict(os.environ, LEAN_PATH=out), stdout=subprocess.PIPE,
                             text=True, stderr=subprocess.STDOUT)
        print(run.stdout, end="")
        run.check_returncode()
        assert 'sorryAx' not in run.stdout
        for names in re.findall(r'depends on axioms: \[(.*?)\]',run.stdout):
            assert set(names.split(', ')) <= {'propext','Classical.choice','Quot.sound'}, names
PY
for src in cases.py model.py protocols.py layout_test.py storage_test.py contracts_test.py boundary_test.py transfer_test.py fresh_test.py exit_test.py; do
    printf '\n== %s ==\n' "$src"
    python3 "$src"
done
