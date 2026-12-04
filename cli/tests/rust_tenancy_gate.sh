#!/usr/bin/env bash
# A new Rust application fails CI on code that can reach another
# organization's rows, as a TypeScript one does (init_tenancy_gate.sh).
# Checks what `init application --language rust` writes (error severities in
# the manifest, the audit step first in the Rust job of ci.yml), that a
# PostgreSQL service, a database worker and the iam-base and billing-base
# modules pass the audit as generated, and that one cross-tenant read added to
# the service fails it with file, line and rule, then passes once removed.
#
# The audit is static: no build, no database, no login.

# The CLI binary. CI builds it once and exports FORKLAUNCH_CLI so the
# scripts share one compile instead of each re-checking a release build.
FL="${FORKLAUNCH_CLI:-cargo run --release}"
set -euo pipefail

rm -rf output/rust-tenancy-gate
mkdir -p output/rust-tenancy-gate
cd output/rust-tenancy-gate

$FL init application rust-gate --language rust -m iam-base -m billing-base -D "Rust tenancy gate" -A ForkLaunch -L MIT --path rust-gate
$FL init service orders --language rust -d postgresql -D Orders --path rust-gate
$FL init worker jobs --language rust -t database -D Jobs --path rust-gate
cd rust-gate

grep -q '^\[compliance.tenancy\]$' .forklaunch/manifest.toml || { echo "manifest has no [compliance.tenancy]"; exit 1; }
grep -q '^block = true$' .forklaunch/manifest.toml || { echo "manifest does not write block = true"; exit 1; }
for rule in unbound-orm-access unbound-orm-handoff tenant-filter-off raw-sql blank-tenant-write; do
    grep -q "^$rule = \"error\"$" .forklaunch/manifest.toml || { echo "manifest does not set $rule = \"error\""; exit 1; }
done

# The audit runs once, in the Rust job, before the toolchain is installed.
[ "$(grep -c 'run: forklaunch compliance audit-tenancy$' .github/workflows/ci.yml)" = 1 ] || { echo "ci.yml does not run audit-tenancy exactly once"; exit 1; }
rust_job=$(sed -n '/^  rust:$/,/^  [a-z]*:$/p' .github/workflows/ci.yml)
audit_line=$(printf '%s\n' "$rust_job" | grep -n 'name: Tenant isolation' | cut -d: -f1)
toolchain_line=$(printf '%s\n' "$rust_job" | grep -n 'name: Install Rust' | cut -d: -f1)
[ -n "$audit_line" ] && [ "$audit_line" -lt "$toolchain_line" ] || { echo "the audit is not first in the Rust job"; exit 1; }

# As generated: nothing to report.
$FL compliance audit-tenancy

# One read of every organization's rows, straight off the pool.
repository=src/orders/persistence/repository.rs
cp "$repository" repository.orig
python3 - "$repository" <<'PY'
import sys
path = sys.argv[1]
source = open(path).read()
anchor = "    pub async fn close(&self)"
assert source.count(anchor) == 1, "repository.rs changed shape"
probe = '''    pub async fn every_tenants_records(&self) -> Result<Vec<Uuid>> {
        let rows: Vec<(Uuid,)> = sqlx::query_as("SELECT id FROM records")
            .fetch_all(&self.pool)
            .await
            .map_err(|_| unavailable())?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }
'''
open(path, "w").write(source.replace(anchor, probe + anchor))
PY
line=$(grep -n 'SELECT id FROM records")' "$repository" | cut -d: -f1)

set +e
$FL compliance audit-tenancy > probe.log 2>&1
status=$?
set -e
cat probe.log
[ "$status" = 1 ] || { echo "audit-tenancy exited $status with the probe; expected 1"; exit 1; }
grep -q "orders/persistence/repository.rs:$line \[unbound-orm-access\]" probe.log || { echo "the unbound read was not reported"; exit 1; }
grep -q "orders/persistence/repository.rs:$line \[raw-sql\]" probe.log || { echo "the missing tenant predicate was not reported"; exit 1; }

# An allow comment with a reason exempts it, and the reason is printed.
sed -i.bak "${line}i\\
        // forklaunch-tenancy: allow platform-wide count for the operator dashboard
" "$repository"
$FL compliance audit-tenancy > probe.log 2>&1 || { cat probe.log; echo "the allow comment did not exempt the probe"; exit 1; }
grep -q 'allowed: platform-wide count for the operator dashboard' probe.log || { echo "the exemption reason was not printed"; exit 1; }

# block = false reports without failing.
cp repository.orig "$repository"
python3 - "$repository" <<'PY'
import sys
path = sys.argv[1]
source = open(path).read()
anchor = "    pub async fn close(&self)"
open(path, "w").write(source.replace(anchor, '''    pub async fn every_tenants_records(&self) -> usize {
        sqlx::query("SELECT id FROM records").fetch_all(&self.pool).await.map(|r| r.len()).unwrap_or(0)
    }
''' + anchor))
PY
cp .forklaunch/manifest.toml manifest.orig
sed -i.bak 's/^block = true$/block = false/' .forklaunch/manifest.toml
$FL compliance audit-tenancy > probe.log 2>&1 || { cat probe.log; echo "block = false still failed"; exit 1; }
grep -q '\[unbound-orm-access\]' probe.log || { echo "block = false hid the finding"; exit 1; }
cp manifest.orig .forklaunch/manifest.toml

# Removed: passes again.
cp repository.orig "$repository"
rm -f repository.orig manifest.orig probe.log "$repository.bak" .forklaunch/manifest.toml.bak
$FL compliance audit-tenancy
cd ../../..
rm -rf output/rust-tenancy-gate
echo "PASS rust tenancy gate"
