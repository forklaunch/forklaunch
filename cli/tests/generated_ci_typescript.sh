#!/usr/bin/env bash
# A new TypeScript application (pnpm and bun, a service and a worker) passes
# the GitHub CI it is generated with: every job of .github/workflows/ci.yml,
# run step by step from a fresh clone. The tenancy audit step in that CI fails
# on a cross-tenant read and passes once it is removed.
# See fixtures/generated_ci.py.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 "$SCRIPT_DIR/fixtures/generated_ci.py" typescript "$@"
