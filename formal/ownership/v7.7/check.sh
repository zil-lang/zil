#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
"${LEAN:-lean}" --version
"${LEAN:-lean}" Kernel.lean
python3 --version
python3 cases.py
python3 model.py
python3 protocols.py
python3 layout_test.py
