#!/usr/bin/env bash
# The CLI driven the way a coding agent drives it: stdin closed, CI set.
#
# 1. A fresh app goes all the way from `init` to a deploy preview with flags
#    only: init application -> init service -> app create -> release create
#    --local -> deploy create --dry-run.
# 2. Commands whose prompts were left unanswered fail fast, on one line that
#    names the flag to pass, and destructive ones never default to yes.
#
# The platform is a local mock that records every request. Every command runs
# under a timeout, so a prompt that waits on stdin fails the test instead of
# hanging the job.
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
BASE = f"http://127.0.0.1:{PORT}"
APP = "00000000-0000-0000-0000-0000000000aa"

class H(http.server.BaseHTTPRequestHandler):
    def record(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        with open(LOG, "a") as f:
            f.write(f"{self.command} {self.path} {len(body)}\n")
        return body

    def reply(self, status, payload, content_type="application/json"):
        data = (payload if isinstance(payload, str) else json.dumps(payload)).encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.record()
        path = self.path.split("?")[0]
        if path.endswith("/trial/status"):
            return self.reply(200, {"isActive": True, "hasSubscription": True})
        if path == "/user-profile/me":
            return self.reply(200, {"id": "user-1", "organizationId": "org-1"})
        if path in ("/releases", "/releases/"):
            return self.reply(200, {"releases": []})
        if path == f"/applications/{APP}":
            return self.reply(200, {"name": "flow-app"})
        if path == f"/applications/{APP}/environments":
            return self.reply(200, {"environments": [{"name": "staging"}]})
        if path == "/config/pull":
            return self.reply(200, "# application\nNODE_ENV=production\n", "text/plain")
        return self.reply(404, "Not found", "text/plain")

    def do_PUT(self):
        self.record()
        return self.reply(200, {"ok": True})

    def do_POST(self):
        self.record()
        path = self.path.split("?")[0]
        if path in ("/applications", "/applications/"):
            return self.reply(201, {"id": APP, "name": "flow-app", "organizationId": "org-1"})
        if path == f"/applications/{APP}/integrate":
            return self.reply(200, {"ok": True})
        if path == "/releases/upload-url":
            return self.reply(200, {"uploadUrl": f"{BASE}/upload", "codeSourceUrl": "s3://mock/code.tgz"})
        if path == "/releases/openapi-upload-urls":
            return self.reply(200, {"urls": {}})
        if path in ("/releases", "/releases/"):
            return self.reply(201, {"id": "rel-1"})
        if path == "/deployments/preview":
            return self.reply(200, {
                "applicationId": APP, "releaseVersion": "0.1.0",
                "environment": "staging", "region": "us-east-1",
                "variables": [],
                "summary": {"total": 0, "resolved": 0, "existing": 0, "empty": 0},
            })
        return self.reply(404, "Not found", "text/plain")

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
export CI=1
unset FORKLAUNCH_HMAC_SECRET FORKLAUNCH_HMAC_KEY_ID || true

OUTPUT=""
STATUS=0
# run <seconds> <args...>: the CLI with stdin closed, killed after <seconds>.
run() {
    local seconds=$1
    shift
    set +e
    OUTPUT=$(python3 - "$seconds" "$BIN" "$@" <<'PY' 2>&1
import subprocess, sys
seconds, binary, args = int(sys.argv[1]), sys.argv[2], sys.argv[3:]
try:
    done = subprocess.run([binary, *args], stdin=subprocess.DEVNULL, timeout=seconds)
    sys.exit(done.returncode)
except subprocess.TimeoutExpired:
    print(f"TIMEOUT after {seconds}s: forklaunch {' '.join(args)}")
    sys.exit(124)
PY
)
    STATUS=$?
    set -e
    if [ -n "${E2E_VERBOSE:-}" ]; then echo "--- forklaunch $* -> $STATUS"; echo "$OUTPUT"; fi
}

fail() {
    echo "FAIL: $1"
    echo "=== output (exit $STATUS) ==="
    echo "$OUTPUT"
    echo "=== requests ==="
    cat "$REQUESTS"
    exit 1
}

# Completed with flags only.
ok() {
    [ "$STATUS" -eq 0 ] || fail "$1"
}

# Failed at once, naming what to pass.
refused_naming() {
    local flag=$1 what=$2
    [ "$STATUS" -ne 0 ] || fail "$what: exited 0 without the flag"
    [ "$STATUS" -ne 124 ] || fail "$what: waited on a prompt"
    echo "$OUTPUT" | grep -q "no terminal to ask" || fail "$what: did not say there is no terminal"
    echo "$OUTPUT" | grep -qF -- "$flag" || fail "$what: did not name $flag"
}

cd "$WORK"

# --- 1. A fresh app, init to deploy preview, flags only ---
run 300 init application flow-app --path ./flow-app -o src/modules -d postgresql -v zod \
    -f prettier -l oxlint -F express -r node -t vitest -D "Agent flow" -A "Agent" -L MIT
ok "init application"

cd flow-app
run 300 init service records -d postgresql -D "Records" -p .
ok "init service"

run 60 app create --name flow-app --description "Agent flow" --path .
ok "app create"
grep -q 'platform_application_id = "00000000-0000-0000-0000-0000000000aa"' .forklaunch/manifest.toml ||
    fail "app create did not integrate the manifest"

if [ -z "${SKIP_RELEASE_BUILD:-}" ]; then
    run 1200 release create --version 0.1.0 --local --yes
    ok "release create --local"
    grep -q '^POST /releases ' "$REQUESTS" || grep -q '^POST /releases/ ' "$REQUESTS" ||
        fail "release create did not create the release"
fi

run 60 deploy create --release 0.1.0 -e staging --region us-east-1 --dry-run
ok "deploy create --dry-run"
grep -q '^POST /deployments/preview' "$REQUESTS" || fail "deploy create --dry-run did not ask for a preview"

# --- 2. Unanswered prompts fail fast and name the flag ---
run 60 init service
refused_naming "<name>" "init service without a name"

run 60 init worker -p .
refused_naming "<name>" "init worker without a name"

run 60 change application
refused_naming "--formatter" "change application with nothing to change"

run 60 delete service records
refused_naming "--yes" "delete service without --yes"
[ -d src/modules/records ] || fail "delete service removed the service without --yes"

cd "$WORK"
run 60 init application no-path-app -o src/modules -d postgresql -v zod -f prettier -l oxlint \
    -F express -r node -t vitest -D "x" -A "x" -L MIT
refused_naming "--path" "init application without --path"

echo "OK: agent flow without a terminal"
