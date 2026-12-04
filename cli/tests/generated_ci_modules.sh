#!/usr/bin/env bash
# New TypeScript applications created with every blueprint module that
# `init application -m` accepts pass the GitHub CI they are generated with,
# Test step included, from a fresh clone (no git-ignored .env.test).
# See fixtures/generated_ci.py.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$SCRIPT_DIR/fixtures/generated_ci.py" modules "$@"
