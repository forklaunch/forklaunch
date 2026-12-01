#!/usr/bin/env bash
# A new Rust application (a service and a worker) passes the GitHub CI it is
# generated with: every job of .github/workflows/ci.yml, run step by step from
# a fresh clone. See fixtures/generated_ci.py.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$SCRIPT_DIR/fixtures/generated_ci.py" rust "$@"
