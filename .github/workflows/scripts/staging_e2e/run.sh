#!/usr/bin/env bash
# Full-path end-to-end test against the STAGING platform, one phase per call:
#
#   run.sh preflight   credentials present? staging awake? key in the test org?
#   run.sh scaffold    fresh TypeScript app + Postgres service, platform app (org-shared)
#   run.sh deploy      release create --local, deploy create (org-shared, always-on)
#   run.sh probe       health, a write and a read that both hit the database
#   run.sh destroy     destroy the environment and delete the app (always runs)
#
# Driven by .github/workflows/staging_e2e_nightly.yml. State between phases
# goes through $GITHUB_ENV and $GITHUB_OUTPUT.
#
# Guardrails:
#   - Nothing here may target platform-shared: on staging it shares the
#     fl-platform-shared-<region>-pool name with production in one AWS account.
#     Every CLI call goes through fl(), which refuses that word, and the app's
#     placement is checked before and after the deploy.
#   - The API key must belong to FL_STAGING_E2E_ORG_ID, so a key for a real
#     organization cannot be used by mistake.
#   - Apps are named fl-e2e-<run id>-<attempt>.
set -euo pipefail

: "${FORKLAUNCH_CLI:?FORKLAUNCH_CLI must point at the CLI built from main}"
STAGING_HOST="${FL_STAGING_HOST:-forklaunch-pl-staging-us-west-2-f7b7ae35.app.forklaunch.com}"
REGION="${FL_STAGING_E2E_REGION:-us-west-2}"
ENVIRONMENT=e2e
WORK="${RUNNER_TEMP:-/tmp}/staging-e2e"
APP_NAME="${APP_NAME:-fl-e2e-${GITHUB_RUN_ID:-local}-${GITHUB_RUN_ATTEMPT:-1}}"
APP_ROOT="$WORK/$APP_NAME"
SERVICE=records

# A binary run from target/ defaults every URL to localhost, so set them all.
export FORKLAUNCH_ACCOUNT=staging-e2e
export FORKLAUNCH_PLATFORM_UI_URL=https://staging.forklaunch.com
export FORKLAUNCH_IAM_API_URL="https://iam.$STAGING_HOST"
export FORKLAUNCH_PLATFORM_MANAGEMENT_API_URL="https://platform-management.$STAGING_HOST"
export FORKLAUNCH_BILLING_API_URL="https://billing.$STAGING_HOST"
export FORKLAUNCH_OBSERVABILITY_API_URL="https://observability-api.$STAGING_HOST"
export FORKLAUNCH_RESOURCE_MANAGEMENT_API_URL="https://resource-management.$STAGING_HOST"
export FORKLAUNCH_DEVELOPER_TOOLS_API_URL="https://developer-tools.$STAGING_HOST"
export FORKLAUNCH_STUDIO_ORCHESTRATOR_API_URL="https://studio-orchestrator.$STAGING_HOST"
export FORKLAUNCH_SKIP_FORMAT=1
PM="$FORKLAUNCH_PLATFORM_MANAGEMENT_API_URL"

log() { echo "[staging-e2e] $*"; }
summary() { [ -n "${GITHUB_STEP_SUMMARY:-}" ] && echo "$*" >>"$GITHUB_STEP_SUMMARY"; log "$*"; }
output() { [ -n "${GITHUB_OUTPUT:-}" ] && echo "$1=$2" >>"$GITHUB_OUTPUT"; true; }
remember() { [ -n "${GITHUB_ENV:-}" ] && echo "$1=$2" >>"$GITHUB_ENV"; export "$1=$2"; }
fail() { echo "::error::$*" >&2; exit 1; }

fl() {
    local arg
    for arg in "$@"; do
        case "$arg" in
            *platform-shared*) fail "refusing to pass platform-shared to the CLI against staging" ;;
        esac
    done
    "$FORKLAUNCH_CLI" "$@"
}

# A short-lived JWT for the platform API, from the API key.
jwt() {
    curl -fsS -H "x-api-key: $FL_STAGING_E2E_API_KEY" -H 'accept: application/json' \
        "$FORKLAUNCH_IAM_API_URL/api/auth/token" | jq -r .token
}

# Fail when the app (or anything about it) mentions the platform pool.
assert_not_platform_shared() {
    local body
    body="$(curl -fsS -H "authorization: Bearer $(jwt)" "$PM/applications/$APP_ID")"
    if grep -Eq 'platform-shared|shared-platform-ec2|fl-platform-shared-' <<<"$body"; then
        fail "application $APP_ID is placed on platform-shared; stopping (destroy still runs)"
    fi
    grep -Eq 'org-shared|shared-org-ec2' <<<"$body" ||
        fail "application $APP_ID does not report org-shared placement: $(jq -c '{metadata}' <<<"$body" 2>/dev/null || true)"
}

preflight() {
    output ready false
    if [ -z "${FL_STAGING_E2E_API_KEY:-}" ] || [ -z "${FL_STAGING_E2E_ORG_ID:-}" ]; then
        summary "### Staging e2e skipped: not set up yet"
        summary "Missing secret \`FL_STAGING_E2E_API_KEY\` and/or variable \`FL_STAGING_E2E_ORG_ID\`. See the header of .github/workflows/staging_e2e_nightly.yml for what a human must create."
        echo "::notice::staging e2e skipped: FL_STAGING_E2E_API_KEY / FL_STAGING_E2E_ORG_ID are not configured"
        return 0
    fi

    # Staging sleeps outside weekdays 09:00-18:00 America/Los_Angeles and
    # answers 503 meanwhile. Wait up to STAGING_WAKE_WAIT_MINUTES, then skip.
    local deadline=$(( $(date +%s) + ${STAGING_WAKE_WAIT_MINUTES:-15} * 60 )) code
    while :; do
        code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 "$PM/health" || echo 000)"
        [ "$code" = 200 ] && break
        if [ "$code" != 503 ] && [ "$code" != 000 ] && [ "$code" != 502 ] && [ "$code" != 504 ]; then
            fail "staging platform-management /health answered $code"
        fi
        if [ "$(date +%s)" -ge "$deadline" ]; then
            summary "### Staging e2e skipped: staging is asleep"
            summary "platform-management answered $code for ${STAGING_WAKE_WAIT_MINUTES:-15} minutes. Staging is off outside weekdays 09:00-18:00 PT; run this inside those hours."
            echo "::warning::staging e2e skipped: staging answered $code (asleep?)"
            return 0
        fi
        log "staging answered $code; waiting for it to wake"
        sleep 30
    done

    fl login --token "$FL_STAGING_E2E_API_KEY" </dev/null
    local org
    org="$(curl -fsS -H "authorization: Bearer $(jwt)" "$PM/user-profile/me" | jq -r '.organizationId // .organization_id // empty')"
    [ "$org" = "$FL_STAGING_E2E_ORG_ID" ] ||
        fail "the API key belongs to organization '$org', not the staging test organization FL_STAGING_E2E_ORG_ID"
    output ready true
}

scaffold() {
    rm -rf "$WORK" && mkdir -p "$WORK" && cd "$WORK"
    fl init application "$APP_NAME" -p "$APP_NAME" -o src/modules -d postgresql -f prettier -l oxlint -v zod \
        -F express -r node -t vitest -D 'Staging e2e' -A ForkLaunch -L MIT </dev/null
    fl init service "$SERVICE" -d postgresql -p "$APP_NAME/src/modules" -D 'Staging e2e records' </dev/null
    # The template GET answers a constant; make it read the newest row, so the
    # probe proves a database read as well as a write.
    node "$(dirname "$0")/read_endpoint.mjs" "$APP_ROOT/src/modules/$SERVICE"
    (cd "$APP_ROOT/src/modules" && pnpm install && pnpm run build)
    (cd "$APP_ROOT" && git init -q && git add -A &&
        git -c user.name=staging-e2e -c user.email=staging-e2e@users.noreply.github.com commit -qm scaffold)

    fl app create --path "$APP_ROOT" --name "$APP_NAME" --cluster-type org-shared </dev/null
    APP_ID="$(sed -n 's/^platform_application_id *= *"\(.*\)"/\1/p' "$APP_ROOT/.forklaunch/manifest.toml" | head -1)"
    [ -n "$APP_ID" ] || fail "app create did not link the application"
    remember APP_ID "$APP_ID"
    output app_id "$APP_ID"
    summary "Application \`$APP_NAME\` ($APP_ID), environment \`$ENVIRONMENT\`, region \`$REGION\`, org-shared."
    assert_not_platform_shared
}

deploy() {
    local version="1.0.${GITHUB_RUN_NUMBER:-0}-a${GITHUB_RUN_ATTEMPT:-1}"
    cd "$APP_ROOT"
    fl release create --version "$version" --local --yes </dev/null
    # Exit codes: 0 done, 1 failed/rolled back, 2 waiting for approval, 3 timed out.
    fl deploy create -r "$version" -e "$ENVIRONMENT" --region "$REGION" \
        --cluster-type org-shared --compute always-on --node-env production \
        --create-environment --timeout "${DEPLOY_TIMEOUT_MINUTES:-40}" </dev/null
    assert_not_platform_shared
}

probe() {
    cd "$APP_ROOT"
    local info url
    info="$(fl deploy info -e "$ENVIRONMENT" -r "$REGION" </dev/null)"
    echo "$info"
    url="$(awk -v s="$SERVICE" '$1 == s && $2 ~ /^https?:\/\// { print $2; exit }' <<<"$info")"
    [ -n "$url" ] || fail "deploy info lists no URL for $SERVICE"
    url="${url%/}"
    log "service URL: $url"

    local code
    for _ in $(seq 1 30); do
        code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 "$url/health" || echo 000)"
        [ "$code" = 200 ] && break
        sleep 10
    done
    [ "$code" = 200 ] || fail "$url/health answered $code"

    local marker
    marker="staging-e2e-${GITHUB_RUN_ID:-local}-$(date +%s)"
    curl -fsS --max-time 30 -X POST -H 'content-type: application/json' \
        -d "{\"message\":\"$marker\"}" "$url/$SERVICE" ||
        fail "POST $url/$SERVICE (database write) failed"
    echo
    local body
    body="$(curl -fsS --max-time 30 "$url/$SERVICE")" || fail "GET $url/$SERVICE (database read) failed"
    jq -e --arg m "$marker" '.message == $m' <<<"$body" >/dev/null ||
        fail "GET $url/$SERVICE returned $body, not the record just written"
    summary "Probe passed: health, write and read-back of \`$marker\` through $url."
}

destroy() {
    if [ -z "${APP_ID:-}" ]; then
        log "no application was created; nothing to destroy"
        return 0
    fi
    local status=0
    if [ -d "$APP_ROOT" ]; then
        (cd "$APP_ROOT" && fl deploy destroy -e "$ENVIRONMENT" --region "$REGION" --mode all </dev/null) || status=$?
    else
        status=1
    fi
    if [ "$status" != 0 ]; then
        echo "::error::deploy destroy exited $status for $APP_ID; deleting the application anyway"
    fi
    # Deleting the application tears down whatever stacks remain.
    local code
    code="$(curl -s -o /dev/null -w '%{http_code}' -X DELETE -H "authorization: Bearer $(jwt)" "$PM/applications/$APP_ID")"
    case "$code" in
        2??|404) log "application $APP_ID deleted ($code)" ;;
        *) fail "DELETE application $APP_ID answered $code; clean it up by hand in the staging test org" ;;
    esac
    [ "$status" = 0 ] || fail "deploy destroy failed for $APP_ID (application deleted)"
    summary "Destroyed \`$ENVIRONMENT\`/\`$REGION\` and deleted $APP_ID."
}

case "${1:-}" in
    preflight|scaffold|deploy|probe|destroy) "$1" ;;
    *) echo "usage: run.sh preflight|scaffold|deploy|probe|destroy" >&2; exit 2 ;;
esac
