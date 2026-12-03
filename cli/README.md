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
