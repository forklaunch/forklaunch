# @forklaunch/hyper-express

## 2.2.3

### Patch Changes

- b0e9b4c: A broken network connection no longer exits the service. The framework's `uncaughtException` / `unhandledRejection` handlers (installed with the first router, and in cluster workers) now keep the process alive for an `Error` whose own `code` is a broken-connection code (`ERR_HTTP2_SESSION_ERROR`, `ECONNRESET`, `ECONNREFUSED`, `ETIMEDOUT`, `EAI_AGAIN`, `UND_ERR_SOCKET`, ...; see `TRANSIENT_NETWORK_ERROR_CODES`), logging it at error level with its stack. More than 20 of them within a minute is fatal. Everything else still exits 1, now logged with its stack. This is the crash where Node 26's fetch (undici 8) negotiated HTTP/2 and one peer GOAWAY surfaced as `ERR_HTTP2_SESSION_ERROR` with no listener. New exports from `@forklaunch/core/http`: `createProcessErrorHandlers`, `isTransientNetworkError`, `TRANSIENT_NETWORK_ERROR_CODES`, and the opt-in `useHttp1ForOutboundFetch()`, which pins outbound global fetch to HTTP/1.1 (call once at startup; nothing calls it by default).
- Updated dependencies [b0e9b4c]
  - @forklaunch/core@4.5.0

## 2.2.2

### Patch Changes

- e55f5f8: Security: MCP tools never take credentials from the model, and the MCP endpoint is no longer open in front of authenticated routes.

  - Tool input schemas no longer include the `authorization` header, or the route's own `auth.headerName`. A route called through a tool sees only the credential on the MCP request; a tool argument can neither supply nor override it. Other declared request headers stay tool inputs.
  - When any exposed tool calls a route that needs a credential and `mcp.authenticate` is not set, the MCP endpoint now requires a credential and verifies it the way those routes do (same header, prefix, keys, issuer and audience). Requests without a valid one get `401` with `WWW-Authenticate: Bearer`. An app whose exposed routes are all public keeps an open endpoint. A startup log line says when this check is in effect; set `mcp.authenticate` to replace it.
  - HMAC credentials cannot pass that default check (a signature covers one request, not the MCP request), so tools for HMAC routes need an `mcp.authenticate` hook to be reachable.
  - New export `createRouteMcpAuthenticate(routeAuths)` builds that default check.

- a0ac7d2: MCP authorization (MCP spec 2026-07-28), resource-server side: set `mcp.oauth` (or `MCP_AUTHORIZATION_SERVERS`, `MCP_RESOURCE_URL`, `MCP_JWKS_URL`, `MCP_SCOPES_SUPPORTED`, `MCP_REQUIRED_SCOPES`) and the MCP endpoint publishes OAuth 2.0 Protected Resource Metadata (RFC 9728) at `/.well-known/oauth-protected-resource` and its path-inserted URL, answers 401 with `WWW-Authenticate: Bearer resource_metadata="…"` (plus `scope`, and `error="invalid_token"` when a token was sent), and accepts only JWTs issued for it: signed by the authorization server, from an accepted issuer, with `aud` containing the canonical resource (RFC 8707). A token missing a required scope gets 403 `insufficient_scope`. New exports: `resolveMcpOAuth`, `createMcpOAuthAuthenticate`, `mcpProtectedResourceMetadata`, `mcpBearerChallenge`, `canonicalMcpResource`, `McpInsufficientScopeError`.
- Updated dependencies [e55f5f8]
- Updated dependencies [a0ac7d2]
- Updated dependencies [f29ee2e]
- Updated dependencies [540f15b]
  - @forklaunch/core@4.3.0

## 2.2.1

### Patch Changes

- `safeStringify` now JSON-encodes strings (`safeStringify('123')` is `'"123"'`)
  instead of returning them as-is, so `safeParse(safeStringify(s))` gives back the
  same string. Before, a string that looked like a number, boolean or JSON came
  back as that type; Redis cache values were affected.

  New `toPlainString` for headers, form fields and query values, where a string
  should stay unquoted. The express and hyper-express `setHeader` wrappers, the
  universal SDK and the MCP generator use it, so header, form and query values
  are unchanged on the wire. Mixed-type enum columns keep storing strings
  unquoted, so existing rows still match queries.

  Two outputs do change for strings:
  - A string passed as `body.json` to the universal SDK is now sent as a JSON
    string (quoted). If you were passing pre-serialized JSON text, pass the
    object instead, or it is encoded twice.
  - An MCP tool whose JSON response is a top-level string now shows it quoted,
    as the Rust MCP server already did.

  Cached string values written before this change were stored unquoted. They
  still read back, but one that looks like JSON (`'123'`) reads as that type
  until it is written again. The Rust `JsonRecordCodec` in TypeScript-compatible
  mode now also writes strings as JSON, so both sides agree.

  hyper-express `setHeader` changes for arrays and newlines, to match express:
  - An array value is now sent as one header line per item instead of one value
    joined with `\n`.
  - A header value containing CR, LF or NUL now throws a `TypeError` instead of
    being written to the response, where it could add headers of its own.

  If you call `safeStringify` on a string and expect the raw string back, switch
  to `toPlainString`.

  This is a major version of `@forklaunch/common` so that already published
  packages, which depend on `@forklaunch/common` `^1`, keep the old
  `safeStringify`. Their code still passes header, query and enum values through
  it and would send them quoted. Every package that depends on common is released
  with this change and depends on `^2`.

- Updated dependencies [8c17154]
- Updated dependencies
  - @forklaunch/core@4.1.1
  - @forklaunch/common@2.0.0
  - @forklaunch/validator@1.3.1
  - @forklaunch/ws@1.3.2

## 2.2.0

### Minor Changes

- 5fd1341: `forklaunchExpress` is now a constant typed by the exported `ForklaunchExpressFactory` interface, and the deprecation for calls without a `cors` option sits on that interface's call signature. A no-deprecated lint rule now reports only those calls. Before, it also reported every import, re-export and `typeof forklaunchExpress`, so an application's `core/registrations.ts` re-export failed lint. Calling the factory is unchanged.

## 2.1.0

### Minor Changes

- 8dc54d6: The `cors` application option accepts `'environment'`, which states that the application takes its allowed origins from `CORS_ORIGINS` (the same behaviour as leaving the option out). Creating an application with no `cors` option is now marked `@deprecated`, so a linter with a no-deprecated rule (`typescript/no-deprecated` in oxlint, `@typescript-eslint/no-deprecated`) points at every application that has not said how it answers cross-origin browser requests since the 4.0 default changed. To clear it, pass `cors: 'environment'` or `cors: { origin: [...] }`. Nothing changes at runtime.

### Patch Changes

- Updated dependencies [8dc54d6]
  - @forklaunch/core@4.1.0

## 2.0.0

### Major Changes

- d612dd6: BREAKING: cross-origin browser access is now denied unless the application names its origins. An application created without a `cors` option used to answer every origin with `Access-Control-Allow-Origin: *`; it now allows only the origins in the comma separated `CORS_ORIGINS` environment variable, and when that is unset it allows no origin when `NODE_ENV=production` and only `localhost` / `127.0.0.1` / `[::1]` otherwise (one startup warning explains this). Who is affected: any service with a browser frontend on a different origin that passes no `cors` option and has no `CORS_ORIGINS` set. Fix: set `CORS_ORIGINS=https://your-ui` (several: `CORS_ORIGINS=https://app.example.com,https://admin.example.com`), or pass `cors: { origin: ['https://your-ui'] }` in the application options. Server-to-server, curl and same-origin callers are unaffected. An explicit `cors` option is still used exactly as given, which means an object without `origin`, including an empty `cors: {}`, still allows every origin; a startup warning now says so. `Access-Control-Allow-Credentials: true` is never sent together with a wildcard origin (browsers already rejected that pair): name the origins to use credentials.

### Patch Changes

- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [e9d7bdd]
  - @forklaunch/core@4.0.0
  - @forklaunch/ws@1.3.1

## 1.3.0

### Minor Changes

- f047dec: Serve MCP at `/mcp` (or `mcp.path`) on the application port, the way Rust services do, instead of a second listener on `MCP_PORT` / `PORT + 2000`. A separate listener is still used when `mcp.port`, `MCP_PORT` or `MCP_LISTENER=separate` is set; set `MCP_LISTENER=separate` to keep MCP clients that point at `PORT + 2000` working. Sessions are stateless by default so any worker or task can answer; `mcp.sessions: 'stateful'` keeps in-memory sessions (single worker only) that close after `sessionIdleTimeoutMs` (default 15 minutes) idle. A failed `authenticate` returns 401 with `WWW-Authenticate: Bearer`, and hyper-express now applies `authenticate`. Tools forward the caller's `Authorization`, `x-correlation-id` and trace headers to the routes they call; a header the tool supplies wins.

### Patch Changes

- Updated dependencies [f047dec]
- Updated dependencies [eb7c292]
  - @forklaunch/core@3.5.0

## 1.2.51

### Patch Changes

- d2319b3: Import `swagger-ui-dist/absolute-path.js` with its file extension, so the Swagger middleware loads under strict ESM resolution.
- Updated dependencies [d2319b3]
- Updated dependencies [d2319b3]
- Updated dependencies [d2319b3]
- Updated dependencies [cf365df]
- Updated dependencies [f868861]
- Updated dependencies [d2319b3]
- Updated dependencies [d2319b3]
  - @forklaunch/core@3.3.0
  - @forklaunch/validator@1.3.0
  - @forklaunch/ws@1.3.0

## 1.2.50

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.
- Updated dependencies [de09443]
- Updated dependencies [ec6f0f5]
- Updated dependencies
- Updated dependencies [7c27cfb]
  - @forklaunch/core@3.2.0
  - @forklaunch/common@1.2.32
  - @forklaunch/validator@1.2.33
  - @forklaunch/ws@1.2.47

## 1.2.49

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.
- Updated dependencies [e36cfd2]
- Updated dependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/core@3.1.0
  - @forklaunch/common@1.2.31
  - @forklaunch/validator@1.2.32
  - @forklaunch/ws@1.2.46

## 1.2.48

### Patch Changes

- Refresh dependencies to their latest versions, including @mikro-orm 7.2.3, so apps resolve a single copy of MikroORM with core.
- Updated dependencies
  - @forklaunch/common@1.2.30
  - @forklaunch/core@3.0.1
  - @forklaunch/validator@1.2.31

## 1.2.47

### Patch Changes

- Refresh dependencies to their latest versions (`pnpm up:packages`).
- Updated dependencies
- Updated dependencies
- Updated dependencies
- Updated dependencies [f2b6357]
  - @forklaunch/core@3.0.0
  - @forklaunch/common@1.2.29
  - @forklaunch/validator@1.2.30
  - @forklaunch/ws@1.2.45

## 1.2.46

### Patch Changes

- Refresh every framework dependency to its current release.

  A routine sweep (`pnpm run up:packages`), taken as one wave rather than a
  package at a time. `workspace:^` is frozen into a concrete range at publish,
  so a package published ahead of its siblings pins the PREVIOUS version of
  them and consumers resolve two copies — which is the whole class of bug
  #311 and #331 existed to clear. Releasing the set together is what keeps
  that from coming back.

  `@mikro-orm/*` is deliberately NOT moved: framework and blueprint are both
  on 7.2.1 exactly, and they only stay that way if they move together.

- Updated dependencies
  - @forklaunch/common@1.2.28
  - @forklaunch/core@2.1.1
  - @forklaunch/validator@1.2.29
  - @forklaunch/ws@1.2.44

## 1.2.44

### Patch Changes

- Refresh dependencies to their latest published versions.

  `@mikro-orm/*` moves from 7.1.15 to 7.2.1 in every package that pins it,
  as one step: the framework, the blueprint and the CLI's scaffold constants
  all agree on a single MikroORM version, so a freshly generated app resolves
  exactly one copy (the duplicate-package type errors from mixed pins are the
  reason it is pinned exactly). `@aws-sdk/client-s3` 3.1131 → 3.1136 in
  infrastructure-s3. The rest is devDependency movement; `@types/node` 26.6
  added `Socket.server`, which the Bun socket shim in express now declares.

  Packages with only devDependency changes release too, so the whole
  framework carries one MikroORM version on npm.

- Updated dependencies
  - @forklaunch/core@1.6.2
  - @forklaunch/validator@1.2.28
  - @forklaunch/ws@1.2.42
  - @forklaunch/common@1.2.27

## 1.2.43

### Patch Changes

- Release the framework set together so every package depends on the same
  `@forklaunch/core`.

  `core` was bumped to pin `@mikro-orm/*` exactly, but `express`, `hyper-express`,
  `ws` and the `infrastructure-*` packages were still published against the
  previous `core`. A consumer therefore resolved two copies of
  `@forklaunch/core`, and through them two copies of `@mikro-orm/core` — which is
  the duplication the `core` bump exists to remove. `EntityManager` and
  `EntitySchema` carry a `#private` brand, so two copies are structurally
  incompatible and the consumer stops compiling.

  No source changes here; these packages move so the set stays internally
  consistent.

- Updated dependencies
  - @forklaunch/common@1.2.26
  - @forklaunch/validator@1.2.27
  - @forklaunch/ws@1.2.41

## 1.2.42

### Patch Changes

- Refresh dependencies to their latest published versions.

  Runtime dependency changes, which is why these five packages release rather
  than the whole workspace: `zod` 4.4.3 → 4.5.4 (core, validator), `fastmcp`
  4.16.10 → 4.17.1 (core, express), `qs` 6.15.3 → 6.16.0 and
  `@scalar/express-api-reference` 0.10.16 → 0.10.17 (express, hyper-express),
  `multer` 2.2.0 → 2.3.0 (express), and `@aws-sdk/client-s3` 3.1120.0 → 3.1121.0
  (infrastructure-s3). All are patch or minor upstream releases with no API
  change on our side; the build and test suites pass unmodified.

  The remaining packages only saw devDependency movement (`jest` 30.4.2 → 30.5.0,
  `tsx` 4.23.12 → 4.23.13), which no consumer installs, so they are not released.

  `jest` 30.5.0 pulls in `@parcel/watcher` as a new transitive dependency, and
  pnpm requires an explicit build decision for it. It is set to `false` in
  `pnpm-workspace.yaml`: it arrives only through `jest-haste-map`, so it is
  dev-only and never reaches a published package, and the platform prebuilt
  binary is already resolved, so the native build script has nothing to add.
  Without that entry `pnpm install` fails outright — pnpm writes a literal
  `set this to true or false` placeholder into the file, which is not valid
  configuration.

- Updated dependencies
  - @forklaunch/core@1.5.17
  - @forklaunch/validator@1.2.26

## 1.2.41

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.24
  - @forklaunch/core@1.5.16
  - @forklaunch/validator@1.2.25
  - @forklaunch/ws@1.2.39

## 1.2.40

### Patch Changes

- Declare uWebSockets.js as a peer dependency so projects install on pnpm 11.

  pnpm 11 blocks git-resolved subdependencies (ERR_PNPM_EXOTIC_SUBDEP), and
  uWebSockets.js ships only from GitHub. While this package declared it as a
  dependency, every consumer inherited a blocked edge and could not install at
  all on pnpm 11.

  Declaring it as a peer removes that edge; the consuming project depends on
  uWebSockets.js directly, which pnpm permits. The ForkLaunch CLI now emits it
  alongside @forklaunch/hyper-express in generated projects. It is also a
  devDependency here so this package still builds and typechecks against it.

  Adding the direct dependency without moving this one does NOT work — the
  subdependency edge is what pnpm rejects, so it has to stop being a dependency.

## 1.2.34

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/validator@1.2.20
  - @forklaunch/common@1.2.20
  - @forklaunch/core@1.5.4
  - @forklaunch/ws@1.2.34

## 1.2.33

### Patch Changes

- 92c06f9: dep upgrades
- Updated dependencies [92c06f9]
  - @forklaunch/validator@1.2.19
  - @forklaunch/common@1.2.19
  - @forklaunch/core@1.5.3
  - @forklaunch/ws@1.2.33

## 1.2.32

### Patch Changes

- update dependency versions
- Updated dependencies
  - @forklaunch/validator@1.2.18
  - @forklaunch/common@1.2.18
  - @forklaunch/core@1.5.2
  - @forklaunch/ws@1.2.32

## 1.2.31

### Patch Changes

- Update internal versions and allow ZodType early release
- Updated dependencies
  - @forklaunch/validator@1.2.17
  - @forklaunch/common@1.2.17
  - @forklaunch/core@1.5.1
  - @forklaunch/ws@1.2.31

## 1.2.30

### Patch Changes

- Export wrapEmWithTenantContext for tenant based filtering
- Updated dependencies
  - @forklaunch/core@1.5.0
  - @forklaunch/validator@1.2.16
  - @forklaunch/common@1.2.16
  - @forklaunch/ws@1.2.30

## 1.2.29

### Patch Changes

- chore: update internal package versions
- Updated dependencies
  - @forklaunch/validator@1.2.15
  - @forklaunch/common@1.2.15
  - @forklaunch/core@1.4.1
  - @forklaunch/ws@1.2.29

## 1.2.28

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.4.0
  - @forklaunch/ws@1.2.28

## 1.2.27

### Patch Changes

- update enum logic
- Updated dependencies
  - @forklaunch/validator@1.2.14
  - @forklaunch/common@1.2.14
  - @forklaunch/core@1.3.17
  - @forklaunch/ws@1.2.27

## 1.2.26

### Patch Changes

- Update packages and enum constraint fix
- Updated dependencies
  - @forklaunch/validator@1.2.13
  - @forklaunch/common@1.2.13
  - @forklaunch/core@1.3.16
  - @forklaunch/ws@1.2.26

## 1.2.25

### Patch Changes

- sync changes across packages
- Updated dependencies
  - @forklaunch/validator@1.2.12
  - @forklaunch/common@1.2.12
  - @forklaunch/core@1.3.15
  - @forklaunch/ws@1.2.25

## 1.2.24

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.14
  - @forklaunch/ws@1.2.24

## 1.2.23

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.13
  - @forklaunch/ws@1.2.23

## 1.2.22

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.12
  - @forklaunch/ws@1.2.22

## 1.2.21

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.11
  - @forklaunch/ws@1.2.21

## 1.2.20

### Patch Changes

- Align package vers
- Updated dependencies
  - @forklaunch/validator@1.2.11
  - @forklaunch/common@1.2.11
  - @forklaunch/core@1.3.10
  - @forklaunch/ws@1.2.20

## 1.2.19

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.9
  - @forklaunch/ws@1.2.19

## 1.2.18

### Patch Changes

- fix nested app and router
- Updated dependencies
  - @forklaunch/validator@1.2.10
  - @forklaunch/common@1.2.10
  - @forklaunch/core@1.3.8
  - @forklaunch/ws@1.2.18

## 1.2.17

### Patch Changes

- Perf improvement
- Updated dependencies
  - @forklaunch/validator@1.2.9
  - @forklaunch/common@1.2.9
  - @forklaunch/core@1.3.7
  - @forklaunch/ws@1.2.17

## 1.2.16

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/validator@1.2.8
  - @forklaunch/common@1.2.8
  - @forklaunch/core@1.3.6
  - @forklaunch/ws@1.2.16

## 1.2.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.5
  - @forklaunch/ws@1.2.15

## 1.2.14

### Patch Changes

- export consolidated retention logic
- Updated dependencies
  - @forklaunch/validator@1.2.7
  - @forklaunch/common@1.2.7
  - @forklaunch/core@1.3.4
  - @forklaunch/ws@1.2.14

## 1.2.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.3
  - @forklaunch/ws@1.2.13

## 1.2.12

### Patch Changes

- Encryptor required on redis and s3
- Updated dependencies
  - @forklaunch/validator@1.2.6
  - @forklaunch/common@1.2.6
  - @forklaunch/core@1.3.2
  - @forklaunch/ws@1.2.12

## 1.2.11

### Patch Changes

- Make private fields respect interfaces
- Updated dependencies
  - @forklaunch/validator@1.2.5
  - @forklaunch/common@1.2.5
  - @forklaunch/core@1.3.1
  - @forklaunch/ws@1.2.11

## 1.2.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.0
  - @forklaunch/ws@1.2.10

## 1.2.9

### Patch Changes

- up packages
- Updated dependencies
  - @forklaunch/validator@1.2.4
  - @forklaunch/common@1.2.4
  - @forklaunch/core@1.2.9
  - @forklaunch/ws@1.2.9

## 1.2.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.8
  - @forklaunch/ws@1.2.8

## 1.2.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.7
  - @forklaunch/ws@1.2.7

## 1.2.6

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.6
  - @forklaunch/ws@1.2.6

## 1.2.5

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/validator@1.2.3
  - @forklaunch/common@1.2.3
  - @forklaunch/core@1.2.5
  - @forklaunch/ws@1.2.5

## 1.2.4

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.4
  - @forklaunch/ws@1.2.4

## 1.2.3

### Patch Changes

- tenant and rls configuration
- Updated dependencies
  - @forklaunch/validator@1.2.2
  - @forklaunch/common@1.2.2
  - @forklaunch/core@1.2.3
  - @forklaunch/ws@1.2.3

## 1.2.2

### Patch Changes

- fix compliance entity
- Updated dependencies
  - @forklaunch/validator@1.2.1
  - @forklaunch/common@1.2.1
  - @forklaunch/core@1.2.2
  - @forklaunch/ws@1.2.2

## 1.2.1

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.1
  - @forklaunch/ws@1.2.1

## 1.2.0

### Minor Changes

- Validator 25% performance uptick and cleaner Config Injector syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.2.0
  - @forklaunch/common@1.2.0
  - @forklaunch/core@1.2.0
  - @forklaunch/ws@1.2.0

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption
- Updated dependencies
  - @forklaunch/validator@1.1.8
  - @forklaunch/common@1.1.8
  - @forklaunch/core@1.1.8
  - @forklaunch/ws@1.1.8

## 1.1.7

### Patch Changes

- More relations covered for compliance entity
- Updated dependencies
  - @forklaunch/validator@1.1.7
  - @forklaunch/common@1.1.7
  - @forklaunch/core@1.1.7
  - @forklaunch/ws@1.1.7

## 1.1.6

### Patch Changes

- Restore MaybeOpt
- Updated dependencies
  - @forklaunch/validator@1.1.6
  - @forklaunch/common@1.1.6
  - @forklaunch/core@1.1.6
  - @forklaunch/ws@1.1.6

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities
- Updated dependencies
  - @forklaunch/validator@1.1.5
  - @forklaunch/common@1.1.5
  - @forklaunch/core@1.1.5
  - @forklaunch/ws@1.1.5

## 1.1.4

### Patch Changes

- improve performance of entity branding
- Updated dependencies
  - @forklaunch/validator@1.1.4
  - @forklaunch/common@1.1.4
  - @forklaunch/core@1.1.4
  - @forklaunch/ws@1.1.4

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing
- Updated dependencies
  - @forklaunch/validator@1.1.3
  - @forklaunch/common@1.1.3
  - @forklaunch/core@1.1.3
  - @forklaunch/ws@1.1.3

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)
- Updated dependencies
  - @forklaunch/validator@1.1.2
  - @forklaunch/common@1.1.2
  - @forklaunch/core@1.1.2
  - @forklaunch/ws@1.1.2

## 1.1.1

### Patch Changes

- add compliance utilities
- Updated dependencies
  - @forklaunch/validator@1.1.1
  - @forklaunch/common@1.1.1
  - @forklaunch/core@1.1.1
  - @forklaunch/ws@1.1.1

## 1.1.0

### Minor Changes

- retention policy update

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.1.0
  - @forklaunch/common@1.1.0
  - @forklaunch/core@1.1.0
  - @forklaunch/ws@1.1.0

## 1.0.13

### Patch Changes

- patch working"
- Updated dependencies
  - @forklaunch/validator@1.0.13
  - @forklaunch/common@1.0.13
  - @forklaunch/core@1.0.13
  - @forklaunch/ws@1.0.13

## 1.0.12

### Patch Changes

- try removing return type to let inference take over
- Updated dependencies
  - @forklaunch/validator@1.0.12
  - @forklaunch/common@1.0.12
  - @forklaunch/core@1.0.12
  - @forklaunch/ws@1.0.12

## 1.0.11

### Patch Changes

- refinement
- Updated dependencies
  - @forklaunch/validator@1.0.11
  - @forklaunch/common@1.0.11
  - @forklaunch/core@1.0.11
  - @forklaunch/ws@1.0.11

## 1.0.10

### Patch Changes

- store property as internal property instead of branding
- Updated dependencies
  - @forklaunch/validator@1.0.10
  - @forklaunch/common@1.0.10
  - @forklaunch/core@1.0.10
  - @forklaunch/ws@1.0.10

## 1.0.9

### Patch Changes

- branding fixes
- Updated dependencies
  - @forklaunch/validator@1.0.9
  - @forklaunch/common@1.0.9
  - @forklaunch/core@1.0.9
  - @forklaunch/ws@1.0.9

## 1.0.8

### Patch Changes

- remove brand from entity
- Updated dependencies
  - @forklaunch/validator@1.0.8
  - @forklaunch/common@1.0.8
  - @forklaunch/core@1.0.8
  - @forklaunch/ws@1.0.8

## 1.0.7

### Patch Changes

- inconsistent state
- Updated dependencies
  - @forklaunch/validator@1.0.7
  - @forklaunch/common@1.0.7
  - @forklaunch/core@1.0.7
  - @forklaunch/ws@1.0.7

## 1.0.6

### Patch Changes

- string brand instead of symbol
- Updated dependencies
  - @forklaunch/validator@1.0.6
  - @forklaunch/common@1.0.6
  - @forklaunch/core@1.0.6
  - @forklaunch/ws@1.0.6

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands
- Updated dependencies
- Updated dependencies
  - @forklaunch/validator@1.0.5
  - @forklaunch/common@1.0.5
  - @forklaunch/core@1.0.5
  - @forklaunch/ws@1.0.5

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities
- Updated dependencies
  - @forklaunch/validator@1.0.4
  - @forklaunch/common@1.0.4
  - @forklaunch/core@1.0.4
  - @forklaunch/ws@1.0.4

## 1.0.3

### Patch Changes

- Update packages and fix entity type
- Updated dependencies
  - @forklaunch/validator@1.0.3
  - @forklaunch/common@1.0.3
  - @forklaunch/core@1.0.3
  - @forklaunch/ws@1.0.3

## 1.0.2

### Patch Changes

- Fix type agreement
- Updated dependencies
  - @forklaunch/validator@1.0.2
  - @forklaunch/common@1.0.2
  - @forklaunch/core@1.0.2
  - @forklaunch/ws@1.0.2

## 1.0.1

### Patch Changes

- Version thrash
- Updated dependencies
  - @forklaunch/validator@1.0.1
  - @forklaunch/common@1.0.1
  - @forklaunch/core@1.0.1
  - @forklaunch/ws@1.0.1

## 1.0.0

### Major Changes

- Compliance features first party

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.0.0
  - @forklaunch/ws@1.0.0
  - @forklaunch/common@1.0.0
  - @forklaunch/validator@1.0.0

## 0.12.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/validator@0.11.5
  - @forklaunch/common@0.7.5
  - @forklaunch/core@0.19.5
  - @forklaunch/ws@0.3.5

## 0.12.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/validator@0.11.4
  - @forklaunch/common@0.7.4
  - @forklaunch/core@0.19.4
  - @forklaunch/ws@0.3.4

## 0.12.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/validator@0.11.3
  - @forklaunch/common@0.7.3
  - @forklaunch/core@0.19.3
  - @forklaunch/ws@0.3.3

## 0.12.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/validator@0.11.2
  - @forklaunch/common@0.7.2
  - @forklaunch/core@0.19.2
  - @forklaunch/ws@0.3.2

## 0.12.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/validator@0.11.1
  - @forklaunch/common@0.7.1
  - @forklaunch/core@0.19.1
  - @forklaunch/ws@0.3.1

## 0.12.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.11.0
  - @forklaunch/common@0.7.0
  - @forklaunch/core@0.19.0
  - @forklaunch/ws@0.3.0

## 0.11.19

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/validator@0.10.38
  - @forklaunch/common@0.6.38
  - @forklaunch/core@0.18.15
  - @forklaunch/ws@0.2.13

## 0.11.18

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.14
  - @forklaunch/ws@0.2.12
  - @forklaunch/common@0.6.37
  - @forklaunch/validator@0.10.37

## 0.11.17

### Patch Changes

- actually fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.13
  - @forklaunch/ws@0.2.11

## 0.11.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.12
  - @forklaunch/ws@0.2.10

## 0.11.15

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/validator@0.10.36
  - @forklaunch/common@0.6.36
  - @forklaunch/core@0.18.11
  - @forklaunch/ws@0.2.9

## 0.11.14

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.10
  - @forklaunch/ws@0.2.8

## 0.11.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.9
  - @forklaunch/ws@0.2.7

## 0.11.12

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/validator@0.10.35
  - @forklaunch/common@0.6.35
  - @forklaunch/core@0.18.8
  - @forklaunch/ws@0.2.6

## 0.11.11

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/validator@0.10.34
  - @forklaunch/common@0.6.34
  - @forklaunch/core@0.18.7
  - @forklaunch/ws@0.2.5

## 0.11.10

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/validator@0.10.33
  - @forklaunch/common@0.6.33
  - @forklaunch/core@0.18.6
  - @forklaunch/ws@0.2.4

## 0.11.9

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/validator@0.10.32
  - @forklaunch/common@0.6.32
  - @forklaunch/core@0.18.5
  - @forklaunch/ws@0.2.3

## 0.11.8

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.31
  - @forklaunch/common@0.6.31
  - @forklaunch/core@0.18.4
  - @forklaunch/ws@0.2.2

## 0.11.7

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.30
  - @forklaunch/common@0.6.30
  - @forklaunch/core@0.18.3
  - @forklaunch/ws@0.2.1

## 0.11.6

### Patch Changes

- WS actually working probably, and package bumps
- Updated dependencies
  - @forklaunch/ws@0.2.0
  - @forklaunch/validator@0.10.29
  - @forklaunch/common@0.6.29
  - @forklaunch/core@0.18.2

## 0.11.5

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/validator@0.10.28
  - @forklaunch/common@0.6.28
  - @forklaunch/core@0.18.1
  - @forklaunch/ws@0.1.8

## 0.11.4

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.0
  - @forklaunch/ws@0.1.7

## 0.11.3

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27
  - @forklaunch/core@0.17.3
  - @forklaunch/validator@0.10.27
  - @forklaunch/ws@0.1.6

## 0.11.2

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/validator@0.10.26
  - @forklaunch/common@0.6.26
  - @forklaunch/core@0.17.2
  - @forklaunch/ws@0.1.5

## 0.11.1

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/validator@0.10.25
  - @forklaunch/common@0.6.25
  - @forklaunch/core@0.17.1
  - @forklaunch/ws@0.1.4

## 0.11.0

### Minor Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.17.0
  - @forklaunch/validator@0.10.24
  - @forklaunch/common@0.6.24
  - @forklaunch/ws@0.1.3

## 0.10.2

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/validator@0.10.23
  - @forklaunch/common@0.6.23
  - @forklaunch/core@0.16.1
  - @forklaunch/ws@0.1.2

## 0.10.1

### Patch Changes

- Updated dependencies
  - @forklaunch/ws@0.1.1

## 0.10.0

### Minor Changes

- Introduce fl websockets for easy, fully typed socket communication

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.16.0
  - @forklaunch/ws@0.1.0

## 0.9.31

### Patch Changes

- fix hyper express header, fix tests
- Updated dependencies
  - @forklaunch/validator@0.10.22
  - @forklaunch/common@0.6.22
  - @forklaunch/core@0.15.12

## 0.9.30

### Patch Changes

- Update package versions, and add x-powered-by forklaunch
- Updated dependencies
  - @forklaunch/validator@0.10.21
  - @forklaunch/common@0.6.21
  - @forklaunch/core@0.15.11

## 0.9.29

### Patch Changes

- update internal package versions
- Updated dependencies
  - @forklaunch/validator@0.10.20
  - @forklaunch/common@0.6.20
  - @forklaunch/core@0.15.10

## 0.9.28

### Patch Changes

- Updates for openapi publishing mode
- Updated dependencies
  - @forklaunch/core@0.15.9

## 0.9.27

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.10.19
  - @forklaunch/common@0.6.19
  - @forklaunch/core@0.15.8

## 0.9.26

### Patch Changes

- Allow for OpenAPI writer mode for listen, for seamless printing of openapi

## 0.9.25

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings
- Updated dependencies
  - @forklaunch/validator@0.10.18
  - @forklaunch/common@0.6.18
  - @forklaunch/core@0.15.7

## 0.9.24

### Patch Changes

- Update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.17
  - @forklaunch/common@0.6.17
  - @forklaunch/core@0.15.6

## 0.9.23

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.16
  - @forklaunch/common@0.6.16
  - @forklaunch/core@0.15.5

## 0.9.22

### Patch Changes

- Minor bugfixes and package version bumps
- Updated dependencies
  - @forklaunch/validator@0.10.15
  - @forklaunch/common@0.6.15
  - @forklaunch/core@0.15.4

## 0.9.21

### Patch Changes

- package upgrade
- Updated dependencies
  - @forklaunch/validator@0.10.14
  - @forklaunch/common@0.6.14
  - @forklaunch/core@0.15.3

## 0.9.20

### Patch Changes

- upgrade package dependencies and add global options to nested routers
- Updated dependencies
  - @forklaunch/validator@0.10.13
  - @forklaunch/common@0.6.13
  - @forklaunch/core@0.15.2

## 0.9.19

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk
- Updated dependencies
  - @forklaunch/validator@0.10.12
  - @forklaunch/common@0.6.12
  - @forklaunch/core@0.15.1

## 0.9.18

### Patch Changes

- Set the stage for improved universal sdk performance, and update internal packages
- Updated dependencies
  - @forklaunch/core@0.15.0
  - @forklaunch/validator@0.10.11
  - @forklaunch/common@0.6.11

## 0.9.17

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/validator@0.10.10
  - @forklaunch/common@0.6.10
  - @forklaunch/core@0.14.16

## 0.9.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.15

## 0.9.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.14

## 0.9.14

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.13

## 0.9.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.12

## 0.9.12

### Patch Changes

- update internal packages and loosen global auth constraint
- Updated dependencies
  - @forklaunch/validator@0.10.9
  - @forklaunch/common@0.6.9
  - @forklaunch/core@0.14.11

## 0.9.11

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.8
  - @forklaunch/common@0.6.8
  - @forklaunch/core@0.14.11

## 0.9.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.10

## 0.9.9

### Patch Changes

- slight hmac token creation signature change
- Updated dependencies
  - @forklaunch/validator@0.10.7
  - @forklaunch/common@0.6.7
  - @forklaunch/core@0.14.9

## 0.9.8

### Patch Changes

- Update packages and expose hmac key creation function
- Updated dependencies
  - @forklaunch/validator@0.10.6
  - @forklaunch/common@0.6.6
  - @forklaunch/core@0.14.8

## 0.9.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.7

## 0.9.6

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.5
  - @forklaunch/common@0.6.5
  - @forklaunch/core@0.14.6

## 0.9.5

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.5

## 0.9.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules
- Updated dependencies
  - @forklaunch/validator@0.10.4
  - @forklaunch/common@0.6.4
  - @forklaunch/core@0.14.4

## 0.9.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions
- Updated dependencies
  - @forklaunch/validator@0.10.3
  - @forklaunch/common@0.6.3
  - @forklaunch/core@0.14.3

## 0.9.2

### Patch Changes

- toDto -> toDomain
- Updated dependencies
  - @forklaunch/validator@0.10.2
  - @forklaunch/common@0.6.2
  - @forklaunch/core@0.14.2

## 0.9.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types
- Updated dependencies
  - @forklaunch/validator@0.10.1
  - @forklaunch/common@0.6.1
  - @forklaunch/core@0.14.1

## 0.9.0

### Minor Changes

- remove class based mappers

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.0
  - @forklaunch/common@0.6.0
  - @forklaunch/core@0.14.0

## 0.8.9

### Patch Changes

- add mappers as functions
- Updated dependencies
  - @forklaunch/validator@0.9.9
  - @forklaunch/common@0.5.8
  - @forklaunch/core@0.13.9

## 0.8.8

### Patch Changes

- One more attempt at performance bump
- Updated dependencies
  - @forklaunch/validator@0.9.8
  - @forklaunch/common@0.5.7
  - @forklaunch/core@0.13.8

## 0.8.7

### Patch Changes

- prettify req init for slightly faster sdk access
- Updated dependencies
  - @forklaunch/validator@0.9.7
  - @forklaunch/common@0.5.6
  - @forklaunch/core@0.13.7

## 0.8.6

### Patch Changes

- attempt to make sdk pathing more efficient
- Updated dependencies
  - @forklaunch/validator@0.9.6
  - @forklaunch/common@0.5.5
  - @forklaunch/core@0.13.6

## 0.8.5

### Patch Changes

- zod validator regex relaxation for email
- Updated dependencies
  - @forklaunch/validator@0.9.5
  - @forklaunch/common@0.5.4
  - @forklaunch/core@0.13.5

## 0.8.4

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel
- Updated dependencies
  - @forklaunch/validator@0.9.4
  - @forklaunch/common@0.5.3
  - @forklaunch/core@0.13.4

## 0.8.3

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.9.3
  - @forklaunch/common@0.5.2
  - @forklaunch/core@0.13.3

## 0.8.2

### Patch Changes

- Auth fixes and add HMAC auth
- Updated dependencies
  - @forklaunch/validator@0.9.2
  - @forklaunch/core@0.13.2

## 0.8.1

### Patch Changes

- bump internal packages
- Updated dependencies
  - @forklaunch/validator@0.9.1
  - @forklaunch/common@0.5.1
  - @forklaunch/core@0.13.1

## 0.8.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.9.0
  - @forklaunch/common@0.5.0
  - @forklaunch/core@0.13.0

## 0.7.11

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.3

## 0.7.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.2

## 0.7.9

### Patch Changes

- Allows for server urls to be passed in as env vars for use with openapi
- Updated dependencies
  - @forklaunch/core@0.12.1

## 0.7.8

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.8.0
  - @forklaunch/core@0.12.0

## 0.7.7

### Patch Changes

- Add versions to contract details, migrate sdk and fetch to functions for much better ergonomics
- Updated dependencies
  - @forklaunch/validator@0.7.8
  - @forklaunch/common@0.4.6
  - @forklaunch/core@0.11.7

## 0.7.6

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.6

## 0.7.5

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version
- Updated dependencies
  - @forklaunch/validator@0.7.7
  - @forklaunch/common@0.4.5
  - @forklaunch/core@0.11.5

## 0.7.4

### Patch Changes

- Upgrade internal dependencies
- Updated dependencies
  - @forklaunch/validator@0.7.6
  - @forklaunch/common@0.4.4
  - @forklaunch/core@0.11.4

## 0.7.3

### Patch Changes

- SDK client types simplified for better performance
- Updated dependencies
  - @forklaunch/core@0.11.3

## 0.7.2

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.2

## 0.7.1

### Patch Changes

- Fix auth header bugs
- Updated dependencies
  - @forklaunch/core@0.11.1

## 0.7.0

### Minor Changes

- Auth types are now propogated to live sdk types

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.0
  - @forklaunch/validator@0.7.5
  - @forklaunch/common@0.4.3

## 0.6.4

### Patch Changes

- remove enum from all packages for erasable syntax
- Updated dependencies
  - @forklaunch/validator@0.7.4
  - @forklaunch/common@0.4.2
  - @forklaunch/core@0.10.4

## 0.6.3

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.3
  - @forklaunch/core@0.10.3

## 0.6.2

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.2
  - @forklaunch/core@0.10.2

## 0.6.1

### Patch Changes

- node types version upgrade
- Updated dependencies
  - @forklaunch/validator@0.7.1
  - @forklaunch/common@0.4.1
  - @forklaunch/core@0.10.1

## 0.6.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.0
  - @forklaunch/common@0.4.0
  - @forklaunch/core@0.10.0

## 0.5.33

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.22

## 0.5.32

### Patch Changes

- change dtoMapper to Mapper
- Updated dependencies
  - @forklaunch/validator@0.6.16
  - @forklaunch/common@0.3.14
  - @forklaunch/core@0.9.21

## 0.5.31

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.20

## 0.5.30

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.19

## 0.5.29

### Patch Changes

- create internal package for internal utilities
- Updated dependencies
  - @forklaunch/validator@0.6.15
  - @forklaunch/common@0.3.13
  - @forklaunch/core@0.9.18

## 0.5.28

### Patch Changes

- bump package subdependencies
- Updated dependencies
  - @forklaunch/validator@0.6.14
  - @forklaunch/common@0.3.12
  - @forklaunch/core@0.9.17

## 0.5.27

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.16

## 0.5.26

### Patch Changes

- update package deps
- Updated dependencies
  - @forklaunch/validator@0.6.13
  - @forklaunch/core@0.9.15

## 0.5.25

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.14

## 0.5.24

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.6.12
  - @forklaunch/core@0.9.13

## 0.5.23

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.6.11
  - @forklaunch/common@0.3.11
  - @forklaunch/core@0.9.12

## 0.5.22

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.11

## 0.5.21

### Patch Changes

- export internal types for inference

## 0.5.20

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type
- Updated dependencies
  - @forklaunch/validator@0.6.10
  - @forklaunch/common@0.3.10
  - @forklaunch/core@0.9.10

## 0.5.19

### Patch Changes

- update package dependencies
- Updated dependencies
  - @forklaunch/validator@0.6.9
  - @forklaunch/common@0.3.9
  - @forklaunch/core@0.9.9

## 0.5.18

### Patch Changes

- export internal request, response and next types

## 0.5.17

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.8

## 0.5.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.7

## 0.5.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.6

## 0.5.14

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.5

## 0.5.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.4

## 0.5.12

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/core@0.9.3
  - @forklaunch/common@0.3.8
  - @forklaunch/validator@0.6.8

## 0.5.11

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.2

## 0.5.10

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.6.7
  - @forklaunch/common@0.3.7
  - @forklaunch/core@0.9.1

## 0.5.9

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.0

## 0.5.8

### Patch Changes

- Move getEnvVar into common package and allow for cors options during application instantiation
- Updated dependencies
  - @forklaunch/common@0.3.6
  - @forklaunch/core@0.8.8
  - @forklaunch/validator@0.6.6

## 0.5.7

### Patch Changes

- increase package dependency versions
- Updated dependencies
  - @forklaunch/validator@0.6.5
  - @forklaunch/common@0.3.5
  - @forklaunch/core@0.8.7

## 0.5.6

### Patch Changes

- simplify controller types
- Updated dependencies
  - @forklaunch/core@0.8.6

## 0.5.5

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo
- Updated dependencies
  - @forklaunch/validator@0.6.4
  - @forklaunch/common@0.3.4
  - @forklaunch/core@0.8.5

## 0.5.4

### Patch Changes

- increase package versions
- Updated dependencies
  - @forklaunch/validator@0.6.3
  - @forklaunch/common@0.3.3
  - @forklaunch/core@0.8.4

## 0.5.3

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.8.3

## 0.5.2

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.2
  - @forklaunch/core@0.8.2
  - @forklaunch/validator@0.6.2

## 0.5.1

### Patch Changes

- Add additional options to framework to instantiate applications and routers
- Updated dependencies
  - @forklaunch/validator@0.6.1
  - @forklaunch/common@0.3.1
  - @forklaunch/core@0.8.1

## 0.5.0

### Minor Changes

- Added support for content types in request/response and fixed edge cases in validator

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.0
  - @forklaunch/core@0.8.0
  - @forklaunch/validator@0.6.0

## 0.4.11

### Patch Changes

- Increase package versions
- Updated dependencies
  - @forklaunch/validator@0.5.4
  - @forklaunch/common@0.2.11
  - @forklaunch/core@0.7.4

## 0.4.10

### Patch Changes

- stringify logger arguments
- Updated dependencies
  - @forklaunch/validator@0.5.3
  - @forklaunch/common@0.2.10
  - @forklaunch/core@0.7.3

## 0.4.9

### Patch Changes

- Various bugfixes, including deduplicated http metrics, multiple constructed singleton loading and leaking empty enqueued redis records"
- Updated dependencies
  - @forklaunch/validator@0.5.2
  - @forklaunch/common@0.2.9
  - @forklaunch/core@0.7.2

## 0.4.8

### Patch Changes

- Upgrade package versions
- Updated dependencies
  - @forklaunch/validator@0.5.1
  - @forklaunch/common@0.2.8
  - @forklaunch/core@0.7.1

## 0.4.7

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.5.0
  - @forklaunch/core@0.7.0
  - @forklaunch/common@0.2.7

## 0.4.6

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.6.6

## 0.4.5

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.6.5

## 0.4.4

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.12
  - @forklaunch/core@0.6.4

## 0.4.3

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.11
  - @forklaunch/core@0.6.3

## 0.4.2

### Patch Changes

- Update package versions
- Updated dependencies
  - @forklaunch/validator@0.4.10
  - @forklaunch/common@0.2.6
  - @forklaunch/core@0.6.2

## 0.4.1

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.9
  - @forklaunch/core@0.6.1

## 0.4.0

### Minor Changes

- Syntactic QOL improvements (validator zod args, config injector, core utilities, test utilities, etc.)

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.6.0
  - @forklaunch/validator@0.4.8
  - @forklaunch/common@0.2.5

## 0.3.7

### Patch Changes

- Increase package dependency versions
- Updated dependencies
  - @forklaunch/validator@0.4.7
  - @forklaunch/common@0.2.4
  - @forklaunch/core@0.5.6

## 0.3.6

### Patch Changes

- Enables docs configuration to be set by caller and sends parsing error information to client if api parsing fails
- Updated dependencies
  - @forklaunch/core@0.5.5

## 0.3.5

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.5.4

## 0.3.4

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.5.3

## 0.3.3

### Patch Changes

- Constrain the auth request to only include discovered parameters for simplicity. Bump package versions.
- Updated dependencies
  - @forklaunch/validator@0.4.6
  - @forklaunch/common@0.2.3
  - @forklaunch/core@0.5.2

## 0.3.2

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/validator@0.4.5
  - @forklaunch/common@0.2.2
  - @forklaunch/core@0.5.1

## 0.3.1

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.5.0

## 0.3.0

### Minor Changes

- Adds nascent support for OpenTelemetry (logs, metrics, traces)

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.4.0

## 0.2.9

### Patch Changes

- bump http frameworks to support docs path

## 0.2.8

### Patch Changes

- Fixes issue with pathing for docs path

## 0.2.7

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.4
  - @forklaunch/core@0.3.6

## 0.2.6

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.2.1
  - @forklaunch/core@0.3.5
  - @forklaunch/validator@0.4.3

## 0.2.5

### Patch Changes

- fix config injector ergonomics to be much nicer
- Updated dependencies
  - @forklaunch/validator@0.4.2
  - @forklaunch/core@0.3.4

## 0.2.4

### Patch Changes

- Create an actual type from valid config injector since splay dropped methods
- Updated dependencies
  - @forklaunch/core@0.3.3

## 0.2.3

### Patch Changes

- Change return type of validateConfigSingletons to ValidConfigInjector to ensure validity
- Updated dependencies
  - @forklaunch/core@0.3.2

## 0.2.2

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.1
  - @forklaunch/core@0.3.1

## 0.2.1

### Patch Changes

- Uses fork, due to custom setters necessary for parsing

## 0.2.0

### Minor Changes

- Changed build from tsc to tsup to accommodate cjs and esm consumers

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.0
  - @forklaunch/common@0.2.0
  - @forklaunch/core@0.3.0

## 0.1.33

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.37

## 0.1.32

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.36

## 0.1.31

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.14
  - @forklaunch/core@0.2.35
  - @forklaunch/validator@0.3.13

## 0.1.30

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.34

## 0.1.29

### Patch Changes

- Add schema check to validator interface, and for validating configurations, check if value is a schema and return any errors with pathing
- Updated dependencies
  - @forklaunch/validator@0.3.12
  - @forklaunch/core@0.2.33

## 0.1.28

### Patch Changes

- append subrouters to router to enable openapi spec
- Updated dependencies
  - @forklaunch/core@0.2.32

## 0.1.27

### Patch Changes

- jose export for bun compatibility
- Updated dependencies
  - @forklaunch/core@0.2.31

## 0.1.26

### Patch Changes

- Updated dependencies [59d4bfd]
  - @forklaunch/core@0.2.30

## 0.1.25

### Patch Changes

- Move enum into validator, and bump package versions
- Updated dependencies
  - @forklaunch/common@0.1.13
  - @forklaunch/core@0.2.29
  - @forklaunch/validator@0.3.11

## 0.1.24

### Patch Changes

- bump package versions to latest
- Updated dependencies
  - @forklaunch/validator@0.3.10
  - @forklaunch/common@0.1.12
  - @forklaunch/core@0.2.28

## 0.1.23

### Patch Changes

- Adds utilities for removing trailing slashes and checking if a top level property should be optional if all children are optional. Additionally allows Application classes to use all Router methods as an extension.
- Updated dependencies
  - @forklaunch/common@0.1.11
  - @forklaunch/core@0.2.27
  - @forklaunch/validator@0.3.9

## 0.1.22

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.26

## 0.1.21

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.25

## 0.1.20

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.24

## 0.1.19

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.23

## 0.1.18

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.22

## 0.1.17

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.21

## 0.1.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.20

## 0.1.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.19

## 0.1.14

### Patch Changes

- export types from packages

## 0.1.13

### Patch Changes

- adds proper exports to packages
- Updated dependencies
  - @forklaunch/common@0.1.10
  - @forklaunch/core@0.2.18
  - @forklaunch/validator@0.3.8

## 0.1.12

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.17

## 0.1.11

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.9
  - @forklaunch/core@0.2.16
  - @forklaunch/validator@0.3.7

## 0.1.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.15

## 0.1.9

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.14

## 0.1.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.2.13

## 0.1.7

### Patch Changes

- Removing es-module type, due to incompatibility with downstream dependencies.
- Updated dependencies
  - @forklaunch/validator@0.3.6
  - @forklaunch/common@0.1.8
  - @forklaunch/core@0.2.12
