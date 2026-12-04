# A new application fails CI on code that can reach another organization's
# rows. Checks what `init application` writes (error severities in the
# manifest, the audit step in ci.yml), that the blueprint modules with
# deliberate cross-tenant sites (cac-base, mlse-base) pass the audit as
# generated, and that one unbound query added to the app fails it.
#
# The audit is static: no install, no database, no login.

# The CLI binary. CI builds it once and exports FORKLAUNCH_CLI so the
# scripts share one compile instead of each re-checking a release build.
FL="${FORKLAUNCH_CLI:-cargo run --release}"
set -euo pipefail

if [ -d "output/init-tenancy-gate" ]; then
    rm -rf output/init-tenancy-gate
fi

mkdir -p output/init-tenancy-gate
cd output/init-tenancy-gate

RUST_BACKTRACE=1 $FL init application tenancy-gate -p tenancy-gate -o src/modules -d postgresql -f prettier -l oxlint -v zod -F express -r node -t vitest -m cac-base -m mlse-base -m billing-base -m iam-base -D "Tenancy gate" -A "ForkLaunch" -L 'AGPL-3.0'

cd tenancy-gate

for rule in unbound-orm-access unbound-orm-handoff tenant-filter-off raw-sql blank-tenant-write; do
    grep -q "^$rule = \"error\"$" .forklaunch/manifest.toml || { echo "manifest does not set $rule = \"error\""; exit 1; }
done
grep -q '^\[compliance.tenancy\]$' .forklaunch/manifest.toml || { echo "manifest has no [compliance.tenancy]"; exit 1; }
grep -q '^block = true$' .forklaunch/manifest.toml || { echo "manifest does not write block = true"; exit 1; }

grep -q 'run: forklaunch compliance audit-tenancy$' .github/workflows/ci.yml || { echo "ci.yml does not run audit-tenancy"; exit 1; }
grep -q 'releases/download/cli-v${CLI_VERSION}/forklaunch-linux-x86_64' .github/workflows/ci.yml || { echo "ci.yml does not install the pinned CLI"; exit 1; }

# As generated: every deliberate crossing in the modules carries an allow
# comment with its reason, so nothing fails.
$FL compliance audit-tenancy

# One query through the ORM's own (unbound) manager on a tenant-scoped entity.
cat > src/modules/cac/services/tenancyProbe.service.ts <<'EOF'
import { MikroORM } from '@mikro-orm/core';
import { Patient } from '../persistence/entities';

export async function everyOrganizationsPatients(orm: MikroORM) {
  return orm.em.fork().find(Patient, {});
}
EOF

set +e
$FL compliance audit-tenancy > probe.log 2>&1
status=$?
set -e
cat probe.log
[ "$status" = 1 ] || { echo "audit-tenancy exited $status with the probe; expected 1"; exit 1; }
grep -q 'tenancyProbe.service.ts:5 \[unbound-orm-access\]' probe.log || { echo "the probe was not reported"; exit 1; }

# Per rule: the probe's rule at warn passes and is still printed; at off it
# is not reported.
cp .forklaunch/manifest.toml manifest.orig
sed -i.bak 's/^unbound-orm-access = "error"$/unbound-orm-access = "warn"/' .forklaunch/manifest.toml
$FL compliance audit-tenancy > probe.log 2>&1 || { cat probe.log; echo "unbound-orm-access = warn still failed"; exit 1; }
grep -q 'tenancyProbe.service.ts:5 \[unbound-orm-access\]' probe.log || { echo "a warn finding was not printed"; exit 1; }
sed -i.bak 's/^unbound-orm-access = "warn"$/unbound-orm-access = "off"/' .forklaunch/manifest.toml
$FL compliance audit-tenancy > probe.log 2>&1 || { cat probe.log; echo "unbound-orm-access = off still failed"; exit 1; }
! grep -q 'tenancyProbe' probe.log || { echo "an off rule was reported"; exit 1; }

# The one switch: every rule back at error, block = false.
cp manifest.orig .forklaunch/manifest.toml
sed -i.bak 's/^block = true$/block = false/' .forklaunch/manifest.toml
$FL compliance audit-tenancy > probe.log 2>&1 || { cat probe.log; echo "block = false still failed"; exit 1; }
grep -q 'tenancyProbe.service.ts:5 \[unbound-orm-access\]' probe.log || { echo "block = false hid the finding"; exit 1; }
grep -q 'block = false' probe.log || { echo "block = false was not announced"; exit 1; }
cp manifest.orig .forklaunch/manifest.toml
rm -f manifest.orig .forklaunch/manifest.toml.bak

rm src/modules/cac/services/tenancyProbe.service.ts probe.log
$FL compliance audit-tenancy
