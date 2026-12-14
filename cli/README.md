# forklaunch

Launch faster with forklaunch - a CLI for scaffolding TypeScript, Rust, and mixed service workspaces.

## Usage

```bash
forklaunch init application my-app
```

```bash
forklaunch init service my-service
```

```bash
forklaunch init library my-library
```

## Application controls and private test evidence

Sign in and work from a connected application, or pass `--path ./my-app`.
The CLI reads the same library and saved controls as the dashboard's
**Readiness → Criteria** tab. Each command prints JSON. An application
administrator can add or edit controls.

```bash
forklaunch app controls library
forklaunch app controls add --template membership-assignment
forklaunch app controls add --label "Reservations stay with their owner" \
  --question "Can only the owning team change a reservation?" \
  --evidence "Verify a permitted edit and an unchanged reservation after a refused edit" \
  --severity high --rail security --fix "Check team membership before saving"
forklaunch app controls list
```

Use the saved control's `id` from `items` for the commands below. Replace
`app-own-12345678` with that ID. A template ID only selects a starting point.

```bash
forklaunch app controls edit --id app-own-12345678 --enabled true
forklaunch app controls init-test --id app-own-12345678
```

`init-test` creates a deliberately failing TypeScript test for Node 26 at
`.forklaunch/regression/controls/<key>.test.ts`. It never replaces a file.
Use the exact `testPath` returned by Studio. Replace the failing assertion
with a test of your application's behavior using synthetic records. For
example, a booking test can check both the saved time after the owner's
edit and the unchanged time after another team's refused edit.

List required application files under `src/` or `dist/` in the JSON array at
`.forklaunch/regression/files.json`. Keep existing entries. For example, a
control that imports `../../../src/booking.ts` needs this source file.

```json
["src/booking.ts"]
```

Use `.forklaunch/regression/suite.test.ts` for an optional shared suite.
Private checks reject `.mjs` test and source inputs. Migrate old tests and
their imports to TypeScript, update the JSON paths and check the result locally
with Node 26. Substitute the key from your own control in this example.

```bash
node --test .forklaunch/regression/controls/0123456789abcdef01234567.test.ts
```

Keep customer data and secrets out of the test and its inputs.

Commit the files and save a report for the full commit. A paid editor can
select **Start private tests** in the dashboard or use the CLI when private
testing is available. Replace `demo-card` with the saved report's card ID.

```bash
forklaunch app readiness reports
forklaunch app controls run --card demo-card
forklaunch app controls status --card demo-card
```

`run` requests private tests once. `status` reads the latest run for the
card without starting tests. If a request times out, check status before
starting another run. The platform selects the repository and tests for the
saved commit. Neither command accepts a target, command or test URL.

For continuous integration, require `state` to equal `passed`, check the
commit and run ID, and verify that every required control appears in
`controls` with status `passed`. An exit code of zero can also mean
`preparing`, `queued` or `running`. Those states require another status
check. Idle, unavailable, failed, incomplete and preparation failures
return nonzero. A completed run can pass its selected tests and still
leave a control `unverified` if the saved commit lacks that control's test
file. Both commands print that result and exit nonzero. Check the current
`testPath`, commit the missing test, and run the new revision's report.

Run `forklaunch app controls list` again. Compare the commit in
`testEvidence` to the revision you intend to release. `testHistory` shows
recent results. The `--evidence` description is
the expected outcome. Writing it or creating a test provides no passing result.
After editing the rule, check its current `testPath` and update the test if
the path changed. Use `edit --id <id> --enabled false` to switch a rule off.

## Rust workspaces

```bash
forklaunch init application my-app --language rust --path ./my-app
forklaunch init service notes --language rust --path ./my-app
forklaunch init worker insights --language rust --path ./my-app
```

New Rust workspaces use `src/<service>`, `src/<worker>`, `src/core/<library>`,
and `src/client-sdk/{typescript,rust}`. Each Rust project has its own Cargo
manifest and Make targets. Services separate routes, controllers, schemas,
domain services, persistence, and startup; `main.rs` and `lib.rs` are entry/export
surfaces. Native Axum routers use ForkLaunch transport security and telemetry
wrappers. Service-owned contract crates generate TypeScript SDKs during Cargo
builds. Registered legacy projects retain their existing paths.

Framework and blueprint crates come from crates.io at the versions recorded in
the `[framework]` table of `.forklaunch/manifest.toml`; `--framework-path`
points an application at a local framework-rs checkout instead. Modules copy
their HTTP layer into `api/http`, as TypeScript modules copy their controllers.

## Deploying without a terminal

No command waits on a prompt without a terminal: a run is non-interactive when
stdin is not a terminal or `CI` / `FORKLAUNCH_NONINTERACTIVE` is set. A prompt
then takes its documented default or fails with one line naming the flag to
pass; destructive prompts need `--yes`/`--confirm`. See "Using the CLI from an
agent" in `docs/cli.md`.

`forklaunch deploy create` asks on a first deploy only when someone is at a
terminal. From a script or an agent (no TTY):

- `NODE_ENV` defaults to `production`; pass `--node-env development` to change it.
- The cluster for a first deploy has no safe default, so the command stops and
  names the flag: `--cluster-type <platform-shared|org-shared|dedicated>`.
  `--compute` defaults to `auto`.
- Variables the deploy still needs are listed with the `forklaunch config set`
  command for each one, and the command exits non-zero.

A deploy the platform refuses for any other reason prints the platform's
message and exits non-zero; it is not retried.

## Troubleshooting

**`pnpm install` fails with `Cannot find module …/pnpm/12.x/bin/pnpm.cjs`.**
Generated TypeScript workspaces pin pnpm 12 in `packageManager`. The corepack
bundled with older Node releases (0.33, Node 24.2) cannot start it. Update
corepack:

```bash
npm i -g corepack@latest
```

`forklaunch release create --local` detects this and runs the pinned pnpm
through `npx -y pnpm@<version>` instead.
