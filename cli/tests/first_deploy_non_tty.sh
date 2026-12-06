#!/usr/bin/env bash
# A fresh app's first deploy, run the way an agent runs it: no terminal.
#
# Regressions from 2026-12-02 (staging, `init application` + `init service`):
#   - `deploy create` without --node-env died on a hidden NODE_ENV prompt
#     ("not a terminal");
#   - a refusal with `details: []` (MICROVM_NOT_ENABLED) was resent three times
#     as "All missing variables are Pulumi-injected" and then reported as an
#     environment-variable problem;
#   - `config set` against an environment that did not exist yet said ADDED,
#     and the deploy then reported `no environment named "staging"`;
#   - `init application` refused names with digits.
#
# The platform is a local mock that records every request.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLI_DIR="$(dirname "$SCRIPT_DIR")"

if [ -n "${FORKLAUNCH_CLI:-}" ]; then
    BIN="$FORKLAUNCH_CLI"
else
    (cd "$CLI_DIR" && cargo build --quiet 2>&1 | tail -3)
    BIN="${CARGO_TARGET_DIR:-$CLI_DIR/target}/debug/forklaunch"
fi

WORK=$(mktemp -d)
REQUESTS="$WORK/requests.log"
: >"$REQUESTS"

MOCK_PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')
python3 - "$MOCK_PORT" "$REQUESTS" >"$WORK/mock.log" 2>&1 <<'PY' &
import http.server, json, socketserver, sys
PORT, LOG = int(sys.argv[1]), sys.argv[2]
APP = "00000000-0000-0000-0000-000000000001"

class H(http.server.BaseHTTPRequestHandler):
    def record(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length).decode() if length else ""
        with open(LOG, "a") as f:
            f.write(f"{self.command} {self.path} {body}\n")
        return body

    def reply(self, status, payload, content_type="application/json"):
        data = payload if isinstance(payload, str) else json.dumps(payload)
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data.encode())))
        self.end_headers()
        self.wfile.write(data.encode())

    def do_GET(self):
        self.record()
        path = self.path.split("?")[0]
        if path.endswith("/trial/status"):
            return self.reply(200, {"isActive": True, "hasSubscription": True})
        if path == f"/applications/{APP}":
            return self.reply(200, {"name": "digits-app2"})
        if path == f"/applications/{APP}/environments":
            # A fresh app: no environment yet.
            return self.reply(200, {"environments": []})
        if path == "/config/pull":
            return self.reply(404, "Environment not found", "text/plain")
        if path.endswith("/config/status"):
            return self.reply(200, [])
        return self.reply(404, "Not found", "text/plain")

    def do_PUT(self):
        self.record()
        return self.reply(200, {"ok": True})

    def do_POST(self):
        self.record()
        if self.path.split("?")[0] == "/deployments":
            # The body staging sent on 2026-12-02.
            return self.reply(400, {
                "message": "MICROVM_NOT_ENABLED: Scale to zero is not enabled on this platform yet.",
                "details": [],
            })
        return self.reply(200, {"message": "ok", "mode": "merge", "unsetKeys": []})

    def log_message(self, *a, **k):
        pass

socketserver.ThreadingTCPServer.allow_reuse_address = True
socketserver.ThreadingTCPServer(("127.0.0.1", PORT), H).serve_forever()
PY
MOCK_PID=$!
cleanup() {
    kill "$MOCK_PID" 2>/dev/null || true
    wait "$MOCK_PID" 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

for _ in $(seq 1 25); do
    python3 -c "import socket,sys; s=socket.socket(); sys.exit(s.connect_ex(('127.0.0.1', $MOCK_PORT)))" && break
    sleep 0.2
done

export HOME="$WORK/home"
mkdir -p "$HOME/.forklaunch"
cat >"$HOME/.forklaunch/token" <<'EOF'
access_token = "mock_access_token_for_e2e_tests"
refresh_token = "mock_refresh_token_for_e2e_tests"
expires_at = 9999999999
EOF
export FORKLAUNCH_PLATFORM_MANAGEMENT_API_URL="http://127.0.0.1:$MOCK_PORT"
export FORKLAUNCH_BILLING_API_URL="http://127.0.0.1:$MOCK_PORT"
export FORKLAUNCH_IAM_API_URL="http://127.0.0.1:$MOCK_PORT"
unset FORKLAUNCH_HMAC_SECRET FORKLAUNCH_HMAC_KEY_ID FORKLAUNCH_DEBUG || true

CLI_VERSION=$("$BIN" --version | awk '{print $NF}')

APP_DIR="$WORK/app"
mkdir -p "$APP_DIR/.forklaunch" "$APP_DIR/src/modules"
cat >"$APP_DIR/.forklaunch/manifest.toml" <<TOML
id = "00000000-0000-0000-0000-000000000000"
cli_version = "$CLI_VERSION"
app_name = "digits-app2"
modules_path = "src/modules"
app_description = "First deploy without a terminal"
linter = "oxlint"
formatter = "prettier"
validator = "zod"
http_framework = "express"
runtime = "node"
test_framework = "vitest"
author = "Test"
license = "MIT"
platform_application_id = "00000000-0000-0000-0000-000000000001"
projects = []
project_peer_topology = {}
TOML

fail() {
    echo "FAIL: $1"
    echo "=== output ==="
    echo "${OUTPUT:-}"
    echo "=== requests ==="
    cat "$REQUESTS"
    exit 1
}

# --- 1. deploy create: no prompt, the refusal shown once, non-zero exit ---
set +e
OUTPUT=$(cd "$APP_DIR" && "$BIN" deploy create --release 1.0.0 -e staging --region us-east-1 \
    --create-environment --compute scale-to-zero </dev/null 2>&1)
STATUS=$?
set -e
if [ -n "${E2E_VERBOSE:-}" ]; then echo "--- exit $STATUS"; echo "$OUTPUT"; fi

[ "$STATUS" -ne 0 ] || fail "a refused deploy exited 0"
echo "$OUTPUT" | grep -qi "not a terminal" && fail "deploy create still prompts without a terminal"
echo "$OUTPUT" | grep -q "MICROVM_NOT_ENABLED: Scale to zero is not enabled" ||
    fail "the platform's refusal message was not printed"
echo "$OUTPUT" | grep -q -- "--compute always-on" || fail "the flag that avoids the refusal was not named"
echo "$OUTPUT" | grep -q "Pulumi-injected" && fail "claimed Pulumi-injected keys when none were filtered"
echo "$OUTPUT" | grep -q "retries" && fail "still reports retries"
POSTS=$(grep -c '^POST /deployments ' "$REQUESTS" || true)
[ "$POSTS" = "1" ] || fail "expected exactly one deployment request, got $POSTS"
grep '^PUT /applications/.*/environments/staging/variables' "$REQUESTS" | grep -q '"value":"production"' ||
    fail "NODE_ENV did not default to production"

# --- 2. config set against an environment that does not exist yet ---
: >"$REQUESTS"
set +e
OUTPUT=$(cd "$APP_DIR" && "$BIN" config set FOO=bar -e staging -r us-east-1 </dev/null 2>&1)
STATUS=$?
set -e
if [ -n "${E2E_VERBOSE:-}" ]; then echo "--- exit $STATUS"; echo "$OUTPUT"; fi
[ "$STATUS" -ne 0 ] || fail "config set reported success against a missing environment"
echo "$OUTPUT" | grep -q "forklaunch environment create -e staging --region us-east-1" ||
    fail "config set did not say how to create the environment"
grep -q '^POST /config/push' "$REQUESTS" && fail "config set wrote to a missing environment"

# --- 3. init application accepts digits after the first letter ---
cd "$WORK"
set +e
OUTPUT=$("$BIN" init application "app2-v3" --path "./app2" -o "src/modules" -d postgresql -v zod \
    -f prettier -l oxlint -F express -r node -t vitest -D "Digits" -A "Test" -L MIT </dev/null 2>&1)
STATUS=$?
set -e
if [ -n "${E2E_VERBOSE:-}" ]; then echo "--- exit $STATUS"; echo "$OUTPUT"; fi
[ "$STATUS" -eq 0 ] || fail "init application refused the name app2-v3"
grep -q 'app_name = "app2-v3"' app2/.forklaunch/manifest.toml || fail "manifest does not carry app2-v3"

set +e
OUTPUT=$("$BIN" init application "2app" --path "./bad" -o "src/modules" -d postgresql -v zod \
    -f prettier -l oxlint -F express -r node -t vitest -D "Digits" -A "Test" -L MIT </dev/null 2>&1)
STATUS=$?
set -e
if [ -n "${E2E_VERBOSE:-}" ]; then echo "--- exit $STATUS"; echo "$OUTPUT"; fi
[ "$STATUS" -ne 0 ] || fail "init application accepted a name starting with a digit"
echo "$OUTPUT" | grep -q "must start with a letter" || fail "the name rule was not stated"

echo "OK: first deploy without a terminal"
