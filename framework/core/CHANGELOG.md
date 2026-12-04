# @forklaunch/core

## 4.8.0

### Minor Changes

- f28ab4d: Post-quantum signed tokens. New in `@forklaunch/core/http`: `generateAppTokenKey`, `createAppTokenSigner` and `createAppTokenVerifier` sign and verify tokens an app issues and checks itself (service to service, internal JWTs) with **ML-DSA-65** (FIPS 204) by default, in the JOSE form of RFC 9964 (`alg: "ML-DSA-65"`, keys `kty: "AKP"` with `pub`, and the 32-byte seed as `priv`). `ES384` (P-384) is the option for tokens other software must verify. Both are interoperable with the Rust framework (`forklaunch_core::auth::jwt::MlDsa65SigningKey`); tests verify Rust-signed tokens here and Node-signed tokens there. ML-DSA needs Node 24.7+ (generated apps run Node 26); `supportsMlDsa()` reports it.

  The JWT verifier's allow-list for `kty: "AKP"` keys is now explicit: such a key verifies only `ML-DSA-44`, `ML-DSA-65` or `ML-DSA-87`, and only the one its `alg` names (`POST_QUANTUM_JWT_ALGORITHMS`). Before, an AKP key verified whatever `alg` it declared. RSA, EC, Ed25519 and HMAC verification are unchanged, so existing apps keep working.

  ML-DSA-65 signatures are 3309 bytes, so a token is about 4.5–5 KB: send it as a bearer header, never in a cookie (browsers cap cookies at 4096 bytes). The signer refuses tokens over 8 KB.

## 4.7.0

### Minor Changes

- 937089d: `chat.completions.create()` on the model gateway clients (`createModelGatewayClient`, `createPreviewModelGatewayClient`, `createLocalModelGatewayClient`) takes an optional second argument `{ signal }`, like `stream()` already did. Aborting the signal cancels the HTTP request, so a caller that gives up (for example a chat turn the user closed) no longer leaves the upstream model call running. The local client keeps its 60 s timeout alongside the caller's signal. `defineAgent` now passes the run's signal to non-streaming model calls too. The options type is exported as `ModelGatewayRequestOptions`.

## 4.6.0

### Minor Changes

- b057526: Add `migrateOrCreateSchema` (`@forklaunch/core/persistence`), the production migrate step for generated services. Under the same advisory lock as `runMigrationsWithLock`:

  - A service with no migrations whose tables do not exist yet gets its schema created from the entities (MikroORM SchemaGenerator), with a loud log line. A fresh `forklaunch init service` no longer deploys into `relation "<service>_record" does not exist`. Nothing is created when any of the service's tables already exists; missing ones are reported instead.
  - When migrations are added later and none has run yet, leading migrations that only create tables that already exist (the initial migration from `migrate:init`) are recorded as executed instead of run, as MikroORM's own `migration:create --initial` does. Later migrations then apply normally. An initial migration whose tables only partly exist fails with an explanation.
  - After migrating, a difference between the database and the entities is logged with its SQL (never applied).

  Postgres and the other SQL databases are covered; MongoDB only runs its migrations.

## 4.5.0

### Minor Changes

- b0e9b4c: A broken network connection no longer exits the service. The framework's `uncaughtException` / `unhandledRejection` handlers (installed with the first router, and in cluster workers) now keep the process alive for an `Error` whose own `code` is a broken-connection code (`ERR_HTTP2_SESSION_ERROR`, `ECONNRESET`, `ECONNREFUSED`, `ETIMEDOUT`, `EAI_AGAIN`, `UND_ERR_SOCKET`, ...; see `TRANSIENT_NETWORK_ERROR_CODES`), logging it at error level with its stack. More than 20 of them within a minute is fatal. Everything else still exits 1, now logged with its stack. This is the crash where Node 26's fetch (undici 8) negotiated HTTP/2 and one peer GOAWAY surfaced as `ERR_HTTP2_SESSION_ERROR` with no listener. New exports from `@forklaunch/core/http`: `createProcessErrorHandlers`, `isTransientNetworkError`, `TRANSIENT_NETWORK_ERROR_CODES`, and the opt-in `useHttp1ForOutboundFetch()`, which pins outbound global fetch to HTTP/1.1 (call once at startup; nothing calls it by default).

## 4.4.0

### Minor Changes

- 91206ec: Retention can count from a date other than `createdAt`. `RetentionPolicy` takes an optional `from` naming a date property of the entity (`{ duration: RetentionDuration.days(30), action: 'delete', from: 'deletedAt' }`): `RetentionService` (and so the scheduled `enforce-retention` job) processes only rows where that property is set and older than the duration, so rows with a null `from` (an account that is still open) are never due. `from` is type-checked against the entity's properties and validated at boot (it must exist, be unclassified, and not be a relation). Policies without `from` keep counting from `createdAt` exactly as before.

## 4.3.0

### Minor Changes

- e55f5f8: Security: MCP tools never take credentials from the model, and the MCP endpoint is no longer open in front of authenticated routes.

  - Tool input schemas no longer include the `authorization` header, or the route's own `auth.headerName`. A route called through a tool sees only the credential on the MCP request; a tool argument can neither supply nor override it. Other declared request headers stay tool inputs.
  - When any exposed tool calls a route that needs a credential and `mcp.authenticate` is not set, the MCP endpoint now requires a credential and verifies it the way those routes do (same header, prefix, keys, issuer and audience). Requests without a valid one get `401` with `WWW-Authenticate: Bearer`. An app whose exposed routes are all public keeps an open endpoint. A startup log line says when this check is in effect; set `mcp.authenticate` to replace it.
  - HMAC credentials cannot pass that default check (a signature covers one request, not the MCP request), so tools for HMAC routes need an `mcp.authenticate` hook to be reachable.
  - New export `createRouteMcpAuthenticate(routeAuths)` builds that default check.

- a0ac7d2: MCP authorization (MCP spec 2026-07-28), resource-server side: set `mcp.oauth` (or `MCP_AUTHORIZATION_SERVERS`, `MCP_RESOURCE_URL`, `MCP_JWKS_URL`, `MCP_SCOPES_SUPPORTED`, `MCP_REQUIRED_SCOPES`) and the MCP endpoint publishes OAuth 2.0 Protected Resource Metadata (RFC 9728) at `/.well-known/oauth-protected-resource` and its path-inserted URL, answers 401 with `WWW-Authenticate: Bearer resource_metadata="…"` (plus `scope`, and `error="invalid_token"` when a token was sent), and accepts only JWTs issued for it: signed by the authorization server, from an accepted issuer, with `aud` containing the canonical resource (RFC 8707). A token missing a required scope gets 403 `insufficient_scope`. New exports: `resolveMcpOAuth`, `createMcpOAuthAuthenticate`, `mcpProtectedResourceMetadata`, `mcpBearerChallenge`, `canonicalMcpResource`, `McpInsufficientScopeError`.
- f29ee2e: Add `runMigrationsWithLock` (`@forklaunch/core/persistence`): runs a MikroORM migrator under a Postgres advisory lock keyed on the database, so components that start together on a fresh database (service, worker, retention task, scale-to-zero image build) apply the schema once instead of failing with `23505` on `pg_type_typname_nsp_index`.

### Patch Changes

- 540f15b: `PaymentsStatus` gains an optional `testMode`: true when the platform runs the environment's payments in a Stripe sandbox. The gateway mock answers it (`MOCK_PAYMENTS_TEST_MODE=1` for true).

## 4.2.0

### Minor Changes

- db18848: Agent approvals are single-use. Posting the same approved (or denied) continuation again used to run the tool again; now each continuation can be decided once, across every copy of the service.

  - `defineAgent({ approvals: { store, ttlMs } })`. `store` is the app's Redis `TtlCache` (it needs `putRecordIfAbsent`, which the Redis cache has) or any `ApprovalStore` (`claim(id, ttlMs)`, atomic). The decision is claimed before anything runs, for approve and deny alike. A second post gets `AgentError(409, ..., 'approval_already_used')` (on the stream: an `error` event with `code: 'approval_already_used'`) and nothing runs. A store failure gets 503 `approval_store_unavailable` and nothing runs.
  - **Behaviour change for agents without a store:** tools that need approval are not offered (`available: false` in `listTools`, with the reason) and a posted continuation gets 503 `approval_store_missing`. Read-only tools are unaffected. Add `approvals: { store: () => ci.resolve(tokens.TtlCache) }` to `agent.config.ts` to keep them.
  - Continuations are format version 2 (`v: 2`: random `id`, `agent`, `tenantId`). They are bound to the user, the tenant (`AgentToolContext.tenantId`) and the agent; version 1 tokens still in flight at deploy are refused with 400 `approval_invalid` and the user asks again.
  - `approvals.ttlMs` sets how long a user has to decide (default 15 minutes, 1 second to 24 hours).
  - New exports: `InMemoryApprovalStore` (tests and single-process development only), `ttlCacheApprovalStore`, `resolveApprovalStore`, `ApprovalStore`, `ApprovalCache`, `ContinuationBinding`, `CONTINUATION_TTL_MS`, `MAX_CONTINUATION_TTL_MS`, and `AgentErrorCode` on `AgentError.code`.
  - Agent controllers should declare `409: string` on `POST /tasks` (generated ones do), or the framework's response check turns the 409 into a 500.

### Patch Changes

- a5bc1c6: Application logs reach the OpenTelemetry collector again. Since 4.0.0, `PinoLogger` emitted log records through `@opentelemetry/api-logs`, while `NodeSDK` (sdk-node 0.301) registers its logger provider on `@opentelemetry/api`'s `logs` global. The two never met, so every log record went to a no-op logger and was dropped without an error, while traces and metrics from the same service exported normally. `PinoLogger` now emits through `@opentelemetry/api`, and the unused `@opentelemetry/api-logs` dependency is removed.

## 4.1.1

### Patch Changes

- 8c17154: Retention enforcement now actually runs, and its one-shot process always exits.

  - Fix forklaunch#197: the compliance, retention and user-id registries and the encryption tenant context/encryptor now live on `globalThis` (`Symbol.for` keys). With `--no-splitting` the `persistence` and `services` bundles each inlined their own copy, so `RetentionService` (services) never saw policies registered by `defineComplianceEntity` (persistence) and every run reported "No retention policies registered". The tenant bound by `withEncryptionContext` in services was also invisible to encrypted columns in persistence.
  - `runRetentionEnforcement` exits on success (0), on enforcement errors or a thrown error (1), and after a 30-minute watchdog (2). It takes optional `{ close, timeoutMs, closeTimeoutMs }`; `close` (e.g. the ORM) is bounded at 5 seconds and never blocks the exit.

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

- Updated dependencies
  - @forklaunch/common@2.0.0
  - @forklaunch/validator@1.3.1

## 4.1.0

### Minor Changes

- 8dc54d6: The `cors` application option accepts `'environment'`, which states that the application takes its allowed origins from `CORS_ORIGINS` (the same behaviour as leaving the option out). Creating an application with no `cors` option is now marked `@deprecated`, so a linter with a no-deprecated rule (`typescript/no-deprecated` in oxlint, `@typescript-eslint/no-deprecated`) points at every application that has not said how it answers cross-origin browser requests since the 4.0 default changed. To clear it, pass `cors: 'environment'` or `cors: { origin: [...] }`. Nothing changes at runtime.

## 4.0.0

### Major Changes

- d612dd6: BREAKING: cross-origin browser access is now denied unless the application names its origins. An application created without a `cors` option used to answer every origin with `Access-Control-Allow-Origin: *`; it now allows only the origins in the comma separated `CORS_ORIGINS` environment variable, and when that is unset it allows no origin when `NODE_ENV=production` and only `localhost` / `127.0.0.1` / `[::1]` otherwise (one startup warning explains this). Who is affected: any service with a browser frontend on a different origin that passes no `cors` option and has no `CORS_ORIGINS` set. Fix: set `CORS_ORIGINS=https://your-ui` (several: `CORS_ORIGINS=https://app.example.com,https://admin.example.com`), or pass `cors: { origin: ['https://your-ui'] }` in the application options. Server-to-server, curl and same-origin callers are unaffected. An explicit `cors` option is still used exactly as given, which means an object without `origin`, including an empty `cors: {}`, still allows every origin; a startup warning now says so. `Access-Control-Allow-Credentials: true` is never sent together with a wildcard origin (browsers already rejected that pair): name the origins to use credentials.
- d612dd6: BREAKING: an HMAC-signed request (`auth: { hmac }`, internal service-to-service routes) is now accepted only once. Its timestamp must be within 5 minutes of the server clock in either direction, its signature is compared in constant time, and its nonce cannot be reused inside that window; a missing or malformed timestamp is a 401 and an unknown key id a 403. Who is affected: callers whose clock is more than 5 minutes off, and hand-written signers that reuse a nonce or cache the `authorization` header across requests (the framework signers, `generateHmacAuthHeaders` and `universalSdk({ hmac })`, already sign every request freshly). Fix: sync clocks, and sign every request, including retries, with a new timestamp and nonce; the window is configurable with `hmac: { secretKeys, maxSkewMs }`. Multi-instance apps must act: used nonces are remembered in process memory by default, which protects a single process only, so an app running several copies needs a shared store, `hmac: { secretKeys, nonceStore: redisTtlCache }`. `TtlCache` gains an optional atomic `putRecordIfAbsent`, implemented by `RedisTtlCache` with `SET NX PX`, and the nonce store uses it; a cache without it still works but falls back to a non-atomic check followed by a write. A custom store can implement `HmacNonceStore` (`claim(key, ttlMs)`). `maxSkewMs` and `nonceStore` are also accepted by `bindRuntimeAuth`. The HMAC failure debug log no longer contains the expected signature or the request body.
- d612dd6: BREAKING: JWT verification always pins the signature algorithm. `jwt: { signatureKey }` accepts `HS256` only; `jwt: { jwksPublicKey }` and `jwt: { jwksPublicKeyUrl }` accept only the asymmetric algorithms that fit each key (RS*/PS* for RSA, ES256/384/512 by curve, EdDSA for Ed25519, or the key's own `alg`), never an HMAC algorithm and never `none`. Who is affected: services whose tokens are signed with `HS384` or `HS512`, and services that passed a symmetric (`kty: 'oct'`) JWK as `jwksPublicKey`. Fix: add the algorithm to the auth config, for example `jwt: { signatureKey, algorithms: ['HS512'] }`, and move a shared secret to `signatureKey`. New optional settings on every `jwt` config, also accepted by `bindRuntimeAuth`: `algorithms` (narrows the list), `issuer` and `audience` (checked only when set; an empty value rejects tokens instead of switching the check off).

### Patch Changes

- e9d7bdd: Moves `@forklaunch/opentelemetry-instrumentation-hyper-express` to 0.0.6, which no longer depends on `@opentelemetry/core` 1.x (GHSA-8988-4f7v-96qf, unbounded memory allocation in W3C Baggage propagation).

## 3.5.0

### Minor Changes

- f047dec: Serve MCP at `/mcp` (or `mcp.path`) on the application port, the way Rust services do, instead of a second listener on `MCP_PORT` / `PORT + 2000`. A separate listener is still used when `mcp.port`, `MCP_PORT` or `MCP_LISTENER=separate` is set; set `MCP_LISTENER=separate` to keep MCP clients that point at `PORT + 2000` working. Sessions are stateless by default so any worker or task can answer; `mcp.sessions: 'stateful'` keeps in-memory sessions (single worker only) that close after `sessionIdleTimeoutMs` (default 15 minutes) idle. A failed `authenticate` returns 401 with `WWW-Authenticate: Bearer`, and hyper-express now applies `authenticate`. Tools forward the caller's `Authorization`, `x-correlation-id` and trace headers to the routes they call; a header the tool supplies wins.

### Patch Changes

- eb7c292: Pass the OpenTelemetry metric reader through `metricReaders`, which replaces the removed `metricReader` option

## 3.4.0

### Minor Changes

- ba5099d: Add `@forklaunch/core/agent`: the runtime behind `forklaunch init agent`. Tools in the MCP shape (`toolFactory`, `localTools`), app services as tools from their OpenAPI documents (`serviceTools`), external MCP servers over streamable HTTP (`mcpServer`), a tool-calling loop over the model gateway with streaming events, and stateless approvals for tools that are not read-only (AES-GCM sealed continuations).
- ee4ac9e: Add a server-side local model client that uses a desktop relay or the CLI's selected account to obtain app-scoped credentials. Explicit ForkLaunch API keys take precedence; credentials stay in memory. Add bounded text streaming to the preview client, with interruption detection and cancellation.

### Patch Changes

- d0d3049: Payments: `createPaymentsClient()` gains `payouts({ limit })` (the connected account's balance, recent payouts, bank and payout schedule; read-only, empty before onboarding) and `dashboardLink()` (Stripe's own page for changing the bank and getting tax forms; 409 before onboarding), with the `PaymentsPayouts`, `PaymentsPayout` and `PaymentsMoney` types. The gateway mock serves both routes.

## 3.3.0

### Minor Changes

- d2319b3: Contract, documentation and validation fixes:

  - New exports from `@forklaunch/core/http`: `bindRuntimeAuth` (binds JWT or HMAC credentials to a portable auth policy and rejects bindings that try to override the policy) and `registerDelegatedSurface` (registers provider-owned routes, such as Better Auth's, and keeps them out of generated endpoint SDKs).
  - OpenAPI: path parameters are marked `required`; security requirements name the scheme that is declared (the auth header name, or `basic`) with an empty scope list; `undefined`/`void` responses have no `content`; a request body is optional when its schema is optional (through the validator's new `openapiRequestBody`).
  - Response validation: in `error` mode, a status code the contract does not declare is a 500 (`Undocumented response status`) instead of being validated against a missing schema; `warning` mode still sends and logs it. Framework diagnostics are no longer re-validated against the failing route.
  - Request validation errors (400) are sent as `text/plain`, matching their body.
  - MCP tools: versioned routes pick the version by position, keep response schemas for bodyless routes, send JSON bodies with `JSON.stringify` (JSON strings included), stop double-encoding URLs, and omit `Content-Type` when there is no body.
  - AsyncAPI: plain JSON Schema payloads are normalized to object-form schemas, non-Draft-7 dialects are wrapped in a Multi Format Schema Object, channel and message `$ref`s are JSON-pointer escaped, and empty channel addresses or ones containing `?`/`#` are rejected.
  - WebSocket schema parsing treats only an `undefined` schema as "no schema".

- d2319b3: HMAC request verification now accepts signatures over the full wire path: the request URL without its query string, router mount included, e.g. `POST /payment-link`. That is the path the Rust verifiers and the new `@forklaunch/universal-sdk` signers sign. Express routers used to verify only the router-relative `req.path` (`/`). That form is still accepted, so existing callers keep working, but it is deprecated because a relative path is not bound to its mount; the first time a request uses it, the server logs a warning. Set `HMAC_ACCEPT_MOUNT_RELATIVE_PATHS=false` to reject it once every caller signs the full path.

### Patch Changes

- d2319b3: `stripeGatewayFetch` keeps Bun's `fetch.preconnect` (pointed at the gateway origin) when the runtime has it, so the Stripe SDK works on Bun. The `forklaunch-gateway-mock` binary adds the scoped payments context routes (`POST /payments/context`, `/payments/context/checkout-read`, `/payments/context/payment-link-read`, `/payments/context/paused-subscription-read`) that managed billing uses for verified checkout, payment-link and paused-subscription reads.
- cf365df: `@forklaunch/testing`:

  - `startTestJwtIssuer()` starts a local RS256 issuer that serves its JWKS over HTTP (default path `/api/auth/jwks`, as IAM serves it) and mints tokens with `sub`, `tenant_id`, `roles` and `permissions` claims, mirroring the Rust IAM's session tokens. `BlueprintTestHarness` takes `jwt: true` (or issuer options) to start one, point `JWKS_PUBLIC_KEY_URL` at it and return it as `setup.jwt`. `surfaceFromTestClaims` gives routers `surfaceRoles` / `surfacePermissions` that read those claims. Previously `JWKS_PUBLIC_KEY_URL` always pointed at `localhost:3000`, which nothing serves in a generated app, so JWT-protected routes could not be exercised in tests.
  - The harness starts the containers a test needs (database, Redis, Kafka, S3) concurrently instead of one after another.
  - Postgres and Redis containers wait for their "ready" log line rather than the default port check. The port check runs `docker exec`, which never settles under the Bun runtime, so every Redis-backed test hook in a Bun app hung until it timed out. Postgres also no longer reports ready during its init-time restart.
  - The Kafka container advertises the host port clients actually reach (a free port bound up front) and waits for the broker to start, so producers in tests can connect; the KRaft cluster id default is now a valid one.

  `@forklaunch/core`:

  - Local SDK calls with `executeMiddlewares: true` run the middleware chain the way a server does: a middleware that answers the request itself (an auth 401/403) ends it before the controller runs, async hyper-express middlewares that take no `next` continue when they resolve, and the stand-in request/response carry what the express and hyper-express adapters read (`getHeaders`, `locals`, hyper-express's status/header fields and body readers). Before, every middleware ran even after one had responded, the controller then overwrote the response, and the express and hyper-express response enrichment crashed on the stand-in response.
  - Response validation for a default error status (400/401/403/404/500) no longer crashes with TypeBox when the route declares that status: a compiled TypeBox schema cannot be a union member, so the declared schema and the string message are tried in turn. Zod output is unchanged.

- f868861: - The managed gateway clients (`createModelGatewayClient`, `createSmsClient`, `createWhatsAppClient`, `createVoiceClient`, `createStripeClient`, and the shared `instanceGatewaySettings`) no longer say they are only for managed instances. Their refusal names the managed gateway settings (`PLATFORM_GATEWAY_URL`, `INSTANCE_ID`, `INSTANCE_HMAC_KEY`), which the platform sets for a managed instance and, at deploy, for a component of a regular app that declares the capability (`forklaunch infra add <service> <capability>`). Code that matched the old message text ("managed mode", "not a managed instance") should match on the error's settings names instead.
- Updated dependencies [d2319b3]
  - @forklaunch/validator@1.3.0

## 3.2.0

### Minor Changes

- de09443: **Behaviour change:** a compliant field (pii/phi/pci) now decrypts under the tenant it was loaded under, not whatever tenant is bound when `.deanon` runs. The field records the tenant bound when the row was hydrated (with `wrapEmWithTenantContext`, the entity manager's tenant), or when a plain value was assigned to it, and uses that key for every later read and write. So `.deanon` works after `await em.find(...)` returns, with nothing bound, and you can remove `withEncryptionContext(tenantId, …)` wrappers that exist only to build DTOs from loaded entities. A read with a _different_ tenant bound now throws the new `TenantMismatchError` instead of decrypting, as does flushing a value assigned under one tenant through another tenant's entity manager. Rows loaded with no tenant bound (a raw `orm.em.fork()`) behave as before: reading them needs a tenant bound at read time. A write with no tenant anywhere still throws `UnboundTenantError`.

  Also fixed: `em.assign(entity, { week: 29 })` (and `wrap(entity).assign`) on an existing row threw MikroORM's "Trying to set X.week of type 'string' to 29 of type 'number'" for every encrypted field that is not a string (integer, number, boolean, date, json, array). Compliant properties now report their in-memory type (`CompliantField`) to MikroORM instead of `string`, so assigned values reach the property setter and are wrapped as with `em.create`.

- ec6f0f5: - **Default audit trail.** Every request handled through ForkLaunch appends one audit record (`log.type: audit`) when its response finishes: user, tenant, method, route, status, duration and a SHA-256 of the body (never the body itself). Refused requests are recorded as `auth_failure` (401), `rbac_deny` (403) or `rate_limit` (429). Every `.deanon` read of a compliant field adds a `data_access` record (field, level, tenant), and every create, update or delete of a record holding pii, phi or pci fields adds a `data_change` record (entity and id, action, sensitive field names, tenant). Entities defined with `defineComplianceEntity` get the change hooks automatically. Set `FORKLAUNCH_AUDIT=off` to turn it off.
  - `onComplianceChange(listener)` reports changes to sensitive records, for apps that want their own audit sink.
- 7c27cfb: `createEmailClient().send` takes an optional `listUnsubscribe: { url?, mailto?, oneClick? }`. The platform adds `List-Unsubscribe` (RFC 2369) and, with `oneClick`, `List-Unsubscribe-Post: List-Unsubscribe=One-Click` (RFC 8058) to the message, which Gmail and Yahoo require of bulk senders. These are targets, not header text: `url` must be https (printable ASCII, up to 512 characters, no `< > , " \`), `mailto` a plain mailbox, at least one is required, and `oneClick` needs `url` (also enforced by the `EmailListUnsubscribe` type). The client, the platform gateway and the local gateway mock apply the same rules; the mock records the option and the headers it implies on `GET /__mock/email/messages`. `validateListUnsubscribe` and `EMAIL_LIMITS.maxUnsubscribeUrlLength` are exported.

  Needs a platform whose email gateway accepts `listUnsubscribe`; an older gateway ignores the field.

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.2.32
  - @forklaunch/validator@1.2.33

## 3.1.0

### Minor Changes

- e36cfd2: Add `createPreviewModelGatewayClient` for the desktop's isolated local model relay. Its validated `GatewayPreviewModels` catalog contains model IDs and short-lived preview ceilings, without inventing managed monthly usage or BAA metadata. The existing managed `createModelGatewayClient` and `GatewayModels` contract are unchanged.

  The additive `GatewayPreviewChatCompletion` type makes a provider timestamp optional; managed completion types retain their existing required `created` field.

- `createStripeClient`: an explicit `apiKey` now wins over a managed contract detected in the environment (`PLATFORM_GATEWAY_URL`, `INSTANCE_ID`, `INSTANCE_HMAC_KEY`). Only explicit gateway options outrank it. Before, a service that held both its own Stripe key and the gateway variables (for example, a regular app that added managed email) silently sent Stripe calls to the platform gateway. Behaviour fix: a managed service that passes `apiKey` now uses that key.

### Patch Changes

- Managed email is available to regular app deployments as well as managed instances: `createEmailClient`'s error no longer says it is managed-instance only. The local gateway mock (`forklaunch-gateway-mock`) delivers each event to every address in `MOCK_EVENTS_URL_<FEATURE>` (comma-separated), so a service and a worker that both hold email each receive their events.
- Updated dependencies
  - @forklaunch/common@1.2.31
  - @forklaunch/validator@1.2.32

## 3.0.1

### Patch Changes

- Refresh dependencies to their latest versions, including @mikro-orm 7.2.3, so apps resolve a single copy of MikroORM with core.
- Updated dependencies
  - @forklaunch/common@1.2.30
  - @forklaunch/validator@1.2.31

## 3.0.0

### Major Changes

- **Breaking:** pii, phi and pci entity properties load as `CompliantField`. Read the value with `.deanon` (plaintext, audited through `onComplianceAccess`) or `.anon` (de-identified); there is no `toString`/`toJSON`/inspect overload, so a raw field cannot leak into a log, a response or a vendor call by accident.

  - Plain values still work in `em.create`/`em.assign` and, for `queryable` fields, in `where` (blind index in `<column>_idx`).
  - New `v4:` random-IV envelope; `reencryptEncryptedColumns` upgrades existing rows.
  - `deanon(entity)` for spreads.
  - Migrate with `npx -p @forklaunch/core forklaunch-migrate-compliant-fields [tsconfig.json]`, which now runs on TypeScript 7's API (`typescript/unstable/sync`); TypeScript 5 is no longer needed.

### Minor Changes

- Managed-instance integrations through the ForkLaunch instance gateway. No vendor key lives in the app: calls are signed with the instance's HMAC key and vendor events come back signed.

  - `createInstanceGatewayTransport`, `verifyPlatformEvent` / `signPlatformEvent`, `isManagedInstance`.
  - Clients: `createModelGatewayClient`, `createEmailClient`, `createSmsClient`, `createWhatsAppClient`, `createVoiceClient`, `createPaymentsClient`, and `createStripeClient` (the real Stripe SDK routed through the gateway; `stripe` is an optional peer dependency).
  - `forklaunch-gateway-mock`: a local gateway and vendor mock with one route file per feature, signed event delivery and test control endpoints. `forklaunch-model-gateway-mock` remains as an alias.

- f2b6357: Object store: real files, browser uploads and download links, keyless on ForkLaunch.

  - `ObjectStore` gains `putFile(key, body, { contentType, filename?, metadata? })`,
    `presignUpload(key, { contentType, maxBytes, expiresIn? })` (a presigned POST that
    enforces size and content type) and `presignDownload(key, { expiresIn?, filename? })`.
    Custom `ObjectStore` implementations must add them.
  - `S3ObjectStore` takes `prefix` (confines every key), `presignLimits` (lifetime caps,
    from `S3_PRESIGN_MAX_UPLOAD_SECONDS` / `S3_PRESIGN_MAX_DOWNLOAD_SECONDS`) and
    `createBucketIfMissing`, which now defaults to true only when a custom endpoint
    (MinIO) is configured: deployed buckets are provisioned by the platform.
  - `s3ClientConfig({ url, region, accessKeyId, secretAccessKey })` passes keys only when
    both are set, so deployed services use their task role.

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.2.29
  - @forklaunch/validator@1.2.30

## 2.1.1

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
  - @forklaunch/validator@1.2.29

## 2.1.0

### Minor Changes

- **Compliance walks can be tenant-scoped, and failures are reported rather
  than swallowed.**

  `ComplianceDataService.erase/export` and `RetentionService.enforce` walked
  every PII-bearing entity through `orm.em.fork()` — unbound. Every one of
  those columns is encrypted under its row's tenant, and a WHERE value on an
  encrypted column is encrypted under the CURRENT tenant before it is
  compared, so an unbound walk searched with a key nothing was written with.
  It matched nothing, everywhere.

  For this service that is the worst possible failure: an erase that finds
  nothing is indistinguishable from an erase with nothing to do, and it
  reported success. A subject could be told their data was deleted while all
  of it remained.

  - `erase(userId, { tenantIds })` and `export(userId, { tenantIds })` run the
    walk once per tenant and merge the results. An export appends per tenant
    rather than overwriting, so a subject with rows under two organizations
    gets both.
  - `EnforcementOptions.tenantIds` does the same for retention.
  - `EraseResult.failures` and `ExportResult.failures` are new. An entity the
    walk could not read used to be logged and forgotten, leaving a clean
    result; it is now reported. **A non-empty `failures` means the request is
    incomplete** — the rows that could be processed still were, but the caller
    must not treat it as done.

  Omitting `tenantIds` keeps the previous single unbound pass, which is
  correct only for a schema whose PII-bearing entities carry no encrypted
  column. Since 2.0.0 that pass fails loudly instead of silently.

## 2.0.0

### Major Changes

- **The empty tenant is not a tenant.** `''` is rejected wherever a tenant is
  bound, and an encrypted column touched with no tenant bound throws instead of
  falling back to the empty key.

  `''` used to mean "the global tenant", so a deliberate global row and a tenant
  nobody resolved shared ONE KEY. A path that simply forgot to bind wrote rows
  that looked fine; the mistake surfaced later and elsewhere, as the owning
  tenant's "Failed to decrypt encrypted column value", blaming the reader for the
  writer's bug. The query path was quieter still: a WHERE value on an encrypted
  column is encrypted before it is compared, so an unbound lookup produced
  ciphertext under `''` that matched nothing — an empty result set, no error.

  - `wrapEmWithTenantContext(em, '')`, `withEncryptionContext('')` and
    `setEncryptionTenantId('')` throw `EmptyTenantError`, which names an explicit
    constant as the replacement.
  - Reading or writing an encrypted column with nothing bound throws
    `UnboundTenantError`, naming the operation and how to bind one.
  - `getBoundTenantId()` returns `string | undefined` — the distinction
    `getCurrentTenantId()` cannot make. The latter is deprecated: the `''` it
    answers when nothing is bound IS the bug.

  `undefined` still means "do not wrap", so a lookup that has not resolved a
  tenant and reads no encrypted column is unaffected.

  **Upgrading.** An application holding rows encrypted under `''` must re-tenant
  them before taking this, or those rows stop being readable. Pick a constant no
  organization can collide with (`'_internal'` is what forklaunch-platform uses)
  and migrate: snapshot each encrypted column's raw bytes first, decrypt under
  `''`, rewrite under the row's canonical tenant.

## 1.6.7

### Patch Changes

- A tenant-bound entity manager leaves `fork()` unbound again. 1.6.6 returned a proxy on
  the parent's tenant from `fork()`, which made `getSuperAdminContext(em).fork()` inside an
  explicit `withEncryptionContext(other, …)` lose to the parent's tenant; that idiom is how
  a service steps out of the tenant on purpose. The fluent-return fix stays: `persist()` and
  friends return the proxy, so `em.persist(row).flush()` runs inside the tenant.

## 1.6.6

### Patch Changes

- **A tenant-bound entity manager stays bound through chained calls and forks.**

  `wrapEmWithTenantContext` runs each method inside `withEncryptionContext(tenantId, …)`,
  but a method that returns the entity manager itself (`persist`, `remove`, the other fluent
  methods) handed back the _raw_ manager, so `em.persist(row).flush()` ran `flush` outside the
  context and encrypted the row under whatever tenant the caller happened to be in. An
  operator promote wrote an organization's subscription under the empty key this way; the
  row then refused to decrypt under the organization's key.

  A method that returns the manager now returns the proxy, and `fork()` returns a new proxy
  on the same tenant. Tests cover the chained `persist().flush()` and the fork.

## 1.6.5

### Patch Changes

- `ResolvedRelation` no longer special-cases `any`. A conditional type on `any` takes every
  branch, so an `any` field resolves to a union no concrete value satisfies; the 1.6.4 guard
  hid that instead of surfacing it. Shape entities that stand in for an app-defined enum
  should declare the column as `fp.enum<string[]>()` (a string column with unknown members)
  rather than `fp.enum()`, which infers `any`. The type test now uses that form and fails on
  the untyped one.

## 1.6.4

### Patch Changes

- `ResolvedRelation` passes `any` through instead of treating it as an entity. A shape
  entity that declares `fp.enum()` without naming the enum infers the field as `any`, and
  `keyof any` contains every symbol, so the previous check saw an entity there and produced
  an index-signature type the app's real enum could not satisfy.

## 1.6.3

### Patch Changes

- **`ResolvedEntity` now resolves relation targets, so module entity constraints keep working on mikro-orm 7.2.**

  mikro-orm 7.2 declares its `defineEntity` property builders invariant (`in out`). The
  builder record an inferred entity carries in its `IndexHints` slot therefore no longer
  unifies between two definitions of "the same" entity: a module's minimal `Permission`
  (`id`, `slug`) and an application's real one (`id` generated `onCreate`, timestamps,
  `.unique()` on `slug`). `ResolvedEntity` already dropped that slot on the entity being
  compared, but not on the entities behind its relations, so any constraint that crossed a
  `Collection<Permission>` or a `manyToOne(Organization)` failed to compile
  (`Type 'RoleMapperTypes' does not satisfy the constraint 'RoleEntities'` in the IAM
  module).

  `ResolvedEntity<T>` now maps `Collection<E>` to `Collection<ResolvedEntity<E>>`,
  `Reference<E>` to `Reference<ResolvedEntity<E>>`, and a bare related entity to
  `ResolvedEntity<E>`; scalars, dates, enums and `null`/`undefined` pass through. The new
  `ResolvedRelation<V>` helper is exported for the per-field case. Type tests cover a
  to-many, a nullable to-one, and the negative case.

## 1.6.2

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
  - @forklaunch/validator@1.2.28
  - @forklaunch/common@1.2.27

## 1.6.1

### Patch Changes

- **`wrapEmWithTenantContext(em, '')` now binds the empty tenant, and never leaks a tenant into the caller.**

  Global rows (a billing plan, a trial, a template) are encrypted under the
  empty tenant. Two defects together made reading or writing them depend on
  what had run earlier on the same worker:

  - `''` was treated like `undefined` ("do not wrap"), so a caller asking for
    the no-tenant key got an entity manager bound to nothing.
  - The wrapper called `setEncryptionTenantId`, whose `enterWith` mutates the
    calling async resource. After one org-scoped EM was created on a request,
    a later "no-tenant" EM silently read and wrote under that org's key.

  The visible symptom was intermittent `Failed to decrypt encrypted column
value` on rows that were encrypted correctly. Now `''` returns a Proxy that
  runs every EM call inside `withEncryptionContext('', …)`, only `undefined`
  skips wrapping, the tenant filter is set only for a real tenant id, and the
  wrapper no longer touches the caller's context. Tests cover all four cases.

## 1.6.0

### Minor Changes

- **Encryption key ring and rotation sweep.**

  `FieldEncryptor` now holds a ring: the current key plus any number of
  previous keys (`new FieldEncryptor(key, { previousKeys })`, or
  `FieldEncryptor.fromEnv()` reading `ENCRYPTION_KEY` and
  `LEGACY_ENCRYPTION_KEYS`). Writes use the current key; reads try the current
  key and then each previous key, so `ENCRYPTION_KEY` can change without a
  downtime window. Single-key behaviour and the on-disk `v2:` format are
  unchanged.

  - `open()` reports which key opened a value (by fingerprint) and whether a
    rewrite would change it; `needsRotation()`, `rotate()`, `keyIds`,
    `withPreviousKeys()`, `withFormat()`.
  - New `v3:{keyId}:{iv}:{tag}:{data}` envelope, opt-in via
    `ENCRYPTION_FORMAT=v3`: reads resolve the key directly, a missing key fails
    by name, and `countValuesByKeyId()` answers "can this key be dropped?"
    without decrypting. Every reader (`EncryptedType`, the redis cache, the S3
    store) accepts all three envelopes.
  - `reencryptEncryptedColumns()` is the rotation sweep for migrations: walks
    every entity with `pii`/`phi`/`pci` fields, rewrites what is still under a
    previous key with the same tenant it was written with, tries every known
    organization as a fallback tenant, and reports per table.

  See `docs/compliance/key-rotation.md` for the three-step rotation.

## 1.5.20

### Patch Changes

- **Security:** authorization failures no longer log the credential.

  `parseRequestAuth` wrote the raw `Authorization` header value into the
  "JWT Verification Failed" and "Authorization Failed" log lines. For bearer
  auth that is a token that stays valid until it expires; for basic auth it is
  a password. Affected: every release up to and including 1.5.19. If your
  application logs are shipped outside your own infrastructure, rotate any
  token that failed authorization while on an affected version.

  The log line now carries what the credential was for, not the credential:

  - `reason`: `jwt_expired`, `jwt_bad_signature`, `jwt_malformed`,
    `jwks_no_key`, `jwks_unavailable`, `jwt_claim_<name>`. Previously an
    expired token and a forged one produced identical lines.
  - `claimed`: the decoded, **unverified** `sub`, `organizationId`, `iss`,
    `exp` and `kid`. Labelled `claimed` because on a failed verification they
    are whatever the caller wrote. `email` is deliberately omitted.
  - `tokenFingerprint`: the first 8 hex characters of SHA-256 of the header
    value, to correlate retries and match a token you hold against a line.
    Not reversible.
  - `hasToken`.

  Both lines move from `error` to `warn`: an expired token is normal traffic.

  The JWKS verification path now surfaces the last `jose` error instead of
  swallowing it, so `reason` is populated for `jwksPublicKeyUrl` consumers.
  Status codes and response bodies are unchanged.

## 1.5.19

### Patch Changes

- Re-emit the intra-framework dependency ranges so `core` and `internal` track
  the rest of the set.

  Both declare `@forklaunch/common` and `@forklaunch/validator` as `workspace:^`,
  which is frozen into a concrete range at publish time. They were published one
  wave ahead of `common` and `validator`, so they went out pinned to the previous
  pair. A consumer then resolved two copies of each — and duplicated packages are
  the whole class of bug this release exists to remove.

  No source changes; this republishes them against the current set.

## 1.5.18

### Patch Changes

- Pin `@mikro-orm/*` to an exact version instead of a caret range.

  These three packages ranged on `^7.1.14` while `@forklaunch/interfaces-*` and
  `@forklaunch/implementation-*-base` pinned `7.1.14` exactly. When MikroORM
  published 7.1.15 the carets took it and the exact pins did not, so every
  consumer resolved **two copies of `@mikro-orm/core`**.

  That is not a harmless duplication. `EntityManager` and `EntitySchema` carry a
  `#private` field, which TypeScript treats as a per-class brand, so the same
  class coming from two copies is structurally incompatible and every generated
  app stops compiling:

      error TS2741: Property '#private' is missing in type
        'PostgreSqlEntityManager<PostgreSqlDriver>' but required in 'EntityManager'
      error TS2883: The inferred type of 'ci' cannot be named without a reference
        to 'Connection' from '.bun/@mikro-orm+core@7.1.14/node_modules/@mikro-orm/core'

  7.1.15 itself is not a breaking change — `EntityName` and `EntitySchema` are
  byte-identical to 7.1.14. Only the duplication broke.

  An exact pin here matches what the rest of the family already does, so a future
  MikroORM patch cannot split the tree again by moving one half of it.

## 1.5.17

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
  - @forklaunch/validator@1.2.26

## 1.5.16

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.24
  - @forklaunch/validator@1.2.25

## 1.5.9

### Patch Changes

- restrict wildcard subpath exports to the types condition (no runtime targets are emitted for deep files)

## 1.5.8

### Patch Changes

- add wildcard subpath exports so per-file declaration output is addressable by consumers

## 1.5.7

### Patch Changes

- publish internal @forklaunch dependencies as caret ranges (workspace:^) instead of exact pins

## 1.5.6

### Patch Changes

- accept structural ORM types in setupRls, ComplianceDataService, and RetentionService (MikroORM v7 init returns a readonly entities array that a bare MikroORM parameter rejects)

## 1.5.5

### Patch Changes

- TypeScript 7 build pipeline: tsgo declaration emit replaces tsup --dts
- BatchLogRecordProcessor options-object API (@opentelemetry/sdk-logs 0.221)

## 1.5.4

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/validator@1.2.20
  - @forklaunch/common@1.2.20

## 1.5.3

### Patch Changes

- 92c06f9: dep upgrades
- Updated dependencies [92c06f9]
  - @forklaunch/validator@1.2.19
  - @forklaunch/common@1.2.19

## 1.5.2

### Patch Changes

- update dependency versions
- Updated dependencies
  - @forklaunch/validator@1.2.18
  - @forklaunch/common@1.2.18

## 1.5.1

### Patch Changes

- Update internal versions and allow ZodType early release
- Updated dependencies
  - @forklaunch/validator@1.2.17
  - @forklaunch/common@1.2.17

## 1.5.0

### Minor Changes

- Export wrapEmWithTenantContext for tenant based filtering

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.2.16
  - @forklaunch/common@1.2.16

## 1.4.1

### Patch Changes

- chore: update internal package versions
- Updated dependencies
  - @forklaunch/validator@1.2.15
  - @forklaunch/common@1.2.15

## 1.4.0

### Minor Changes

- Encryption and decryption now take tenant id as a first party compliance input

## 1.3.17

### Patch Changes

- update enum logic
- Updated dependencies
  - @forklaunch/validator@1.2.14
  - @forklaunch/common@1.2.14

## 1.3.16

### Patch Changes

- Update packages and enum constraint fix
- Updated dependencies
  - @forklaunch/validator@1.2.13
  - @forklaunch/common@1.2.13

## 1.3.15

### Patch Changes

- sync changes across packages
- Updated dependencies
  - @forklaunch/validator@1.2.12
  - @forklaunch/common@1.2.12

## 1.3.14

### Patch Changes

- Handle enums more robustly for ORM

## 1.3.13

### Patch Changes

- no more private fields

## 1.3.12

### Patch Changes

- Turn private into public members

## 1.3.11

### Patch Changes

- exhaustively cover serde

## 1.3.10

### Patch Changes

- Align package vers
- Updated dependencies
  - @forklaunch/validator@1.2.11
  - @forklaunch/common@1.2.11

## 1.3.9

### Patch Changes

- Only validate on real path, not openapi path

## 1.3.8

### Patch Changes

- fix nested app and router
- Updated dependencies
  - @forklaunch/validator@1.2.10
  - @forklaunch/common@1.2.10

## 1.3.7

### Patch Changes

- Perf improvement
- Updated dependencies
  - @forklaunch/validator@1.2.9
  - @forklaunch/common@1.2.9

## 1.3.6

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/validator@1.2.8
  - @forklaunch/common@1.2.8

## 1.3.5

### Patch Changes

- Access auth respected now

## 1.3.4

### Patch Changes

- export consolidated retention logic
- Updated dependencies
  - @forklaunch/validator@1.2.7
  - @forklaunch/common@1.2.7

## 1.3.3

### Patch Changes

- accept custom relation and relation in tenant filtering

## 1.3.2

### Patch Changes

- Encryptor required on redis and s3
- Updated dependencies
  - @forklaunch/validator@1.2.6
  - @forklaunch/common@1.2.6

## 1.3.1

### Patch Changes

- Make private fields respect interfaces
- Updated dependencies
  - @forklaunch/validator@1.2.5
  - @forklaunch/common@1.2.5

## 1.3.0

### Minor Changes

- Custom Entity type for encrypted fields

## 1.2.9

### Patch Changes

- up packages
- Updated dependencies
  - @forklaunch/validator@1.2.4
  - @forklaunch/common@1.2.4

## 1.2.8

### Patch Changes

- encrypted level for pii too

## 1.2.7

### Patch Changes

- decryption with tenant id = null

## 1.2.6

### Patch Changes

- tenant id detail

## 1.2.5

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/validator@1.2.3
  - @forklaunch/common@1.2.3

## 1.2.4

### Patch Changes

- update tenant filter

## 1.2.3

### Patch Changes

- tenant and rls configuration
- Updated dependencies
  - @forklaunch/validator@1.2.2
  - @forklaunch/common@1.2.2

## 1.2.2

### Patch Changes

- fix compliance entity
- Updated dependencies
  - @forklaunch/validator@1.2.1
  - @forklaunch/common@1.2.1

## 1.2.1

### Patch Changes

- ConfigInjector undefined vs defined

## 1.2.0

### Minor Changes

- Validator 25% performance uptick and cleaner Config Injector syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.2.0
  - @forklaunch/common@1.2.0

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption
- Updated dependencies
  - @forklaunch/validator@1.1.8
  - @forklaunch/common@1.1.8

## 1.1.7

### Patch Changes

- More relations covered for compliance entity
- Updated dependencies
  - @forklaunch/validator@1.1.7
  - @forklaunch/common@1.1.7

## 1.1.6

### Patch Changes

- Restore MaybeOpt
- Updated dependencies
  - @forklaunch/validator@1.1.6
  - @forklaunch/common@1.1.6

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities
- Updated dependencies
  - @forklaunch/validator@1.1.5
  - @forklaunch/common@1.1.5

## 1.1.4

### Patch Changes

- improve performance of entity branding
- Updated dependencies
  - @forklaunch/validator@1.1.4
  - @forklaunch/common@1.1.4

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing
- Updated dependencies
  - @forklaunch/validator@1.1.3
  - @forklaunch/common@1.1.3

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)
- Updated dependencies
  - @forklaunch/validator@1.1.2
  - @forklaunch/common@1.1.2

## 1.1.1

### Patch Changes

- add compliance utilities
- Updated dependencies
  - @forklaunch/validator@1.1.1
  - @forklaunch/common@1.1.1

## 1.1.0

### Minor Changes

- retention policy update

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.1.0
  - @forklaunch/common@1.1.0

## 1.0.13

### Patch Changes

- patch working"
- Updated dependencies
  - @forklaunch/validator@1.0.13
  - @forklaunch/common@1.0.13

## 1.0.12

### Patch Changes

- try removing return type to let inference take over
- Updated dependencies
  - @forklaunch/validator@1.0.12
  - @forklaunch/common@1.0.12

## 1.0.11

### Patch Changes

- refinement
- Updated dependencies
  - @forklaunch/validator@1.0.11
  - @forklaunch/common@1.0.11

## 1.0.10

### Patch Changes

- store property as internal property instead of branding
- Updated dependencies
  - @forklaunch/validator@1.0.10
  - @forklaunch/common@1.0.10

## 1.0.9

### Patch Changes

- branding fixes
- Updated dependencies
  - @forklaunch/validator@1.0.9
  - @forklaunch/common@1.0.9

## 1.0.8

### Patch Changes

- remove brand from entity
- Updated dependencies
  - @forklaunch/validator@1.0.8
  - @forklaunch/common@1.0.8

## 1.0.7

### Patch Changes

- inconsistent state
- Updated dependencies
  - @forklaunch/validator@1.0.7
  - @forklaunch/common@1.0.7

## 1.0.6

### Patch Changes

- string brand instead of symbol
- Updated dependencies
  - @forklaunch/validator@1.0.6
  - @forklaunch/common@1.0.6

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands
- Updated dependencies
- Updated dependencies
  - @forklaunch/validator@1.0.5
  - @forklaunch/common@1.0.5

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities
- Updated dependencies
  - @forklaunch/validator@1.0.4
  - @forklaunch/common@1.0.4

## 1.0.3

### Patch Changes

- Update packages and fix entity type
- Updated dependencies
  - @forklaunch/validator@1.0.3
  - @forklaunch/common@1.0.3

## 1.0.2

### Patch Changes

- Fix type agreement
- Updated dependencies
  - @forklaunch/validator@1.0.2
  - @forklaunch/common@1.0.2

## 1.0.1

### Patch Changes

- Version thrash
- Updated dependencies
  - @forklaunch/validator@1.0.1
  - @forklaunch/common@1.0.1

## 1.0.0

### Major Changes

- Compliance features first party

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.0.0
  - @forklaunch/validator@1.0.0

## 0.19.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/validator@0.11.5
  - @forklaunch/common@0.7.5

## 0.19.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/validator@0.11.4
  - @forklaunch/common@0.7.4

## 0.19.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/validator@0.11.3
  - @forklaunch/common@0.7.3

## 0.19.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/validator@0.11.2
  - @forklaunch/common@0.7.2

## 0.19.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/validator@0.11.1
  - @forklaunch/common@0.7.1

## 0.19.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.11.0
  - @forklaunch/common@0.7.0

## 0.18.15

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/validator@0.10.38
  - @forklaunch/common@0.6.38

## 0.18.14

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/common@0.6.37
  - @forklaunch/validator@0.10.37

## 0.18.13

### Patch Changes

- actually fix mikroorm

## 0.18.12

### Patch Changes

- fix mikroorm package versions

## 0.18.11

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/validator@0.10.36
  - @forklaunch/common@0.6.36

## 0.18.10

### Patch Changes

- better trap on openapi ci proxy

## 0.18.9

### Patch Changes

- Make thenable fast resolve

## 0.18.8

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/validator@0.10.35
  - @forklaunch/common@0.6.35

## 0.18.7

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/validator@0.10.34
  - @forklaunch/common@0.6.34

## 0.18.6

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/validator@0.10.33
  - @forklaunch/common@0.6.33

## 0.18.5

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/validator@0.10.32
  - @forklaunch/common@0.6.32

## 0.18.4

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.31
  - @forklaunch/common@0.6.31

## 0.18.3

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.30
  - @forklaunch/common@0.6.30

## 0.18.2

### Patch Changes

- WS actually working probably, and package bumps
- Updated dependencies
  - @forklaunch/validator@0.10.29
  - @forklaunch/common@0.6.29

## 0.18.1

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/validator@0.10.28
  - @forklaunch/common@0.6.28

## 0.18.0

### Minor Changes

- added logic in auth middleware to support billing based authorization

## 0.17.3

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27
  - @forklaunch/validator@0.10.27

## 0.17.2

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/validator@0.10.26
  - @forklaunch/common@0.6.26

## 0.17.1

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/validator@0.10.25
  - @forklaunch/common@0.6.25

## 0.17.0

### Minor Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.24
  - @forklaunch/common@0.6.24

## 0.16.1

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/validator@0.10.23
  - @forklaunch/common@0.6.23

## 0.16.0

### Minor Changes

- Introduce fl websockets for easy, fully typed socket communication

## 0.15.12

### Patch Changes

- fix hyper express header, fix tests
- Updated dependencies
  - @forklaunch/validator@0.10.22
  - @forklaunch/common@0.6.22

## 0.15.11

### Patch Changes

- Update package versions, and add x-powered-by forklaunch
- Updated dependencies
  - @forklaunch/validator@0.10.21
  - @forklaunch/common@0.6.21

## 0.15.10

### Patch Changes

- update internal package versions
- Updated dependencies
  - @forklaunch/validator@0.10.20
  - @forklaunch/common@0.6.20

## 0.15.9

### Patch Changes

- Updates for openapi publishing mode

## 0.15.8

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.10.19
  - @forklaunch/common@0.6.19

## 0.15.7

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings
- Updated dependencies
  - @forklaunch/validator@0.10.18
  - @forklaunch/common@0.6.18

## 0.15.6

### Patch Changes

- Update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.17
  - @forklaunch/common@0.6.17

## 0.15.5

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.16
  - @forklaunch/common@0.6.16

## 0.15.4

### Patch Changes

- Minor bugfixes and package version bumps
- Updated dependencies
  - @forklaunch/validator@0.10.15
  - @forklaunch/common@0.6.15

## 0.15.3

### Patch Changes

- package upgrade
- Updated dependencies
  - @forklaunch/validator@0.10.14
  - @forklaunch/common@0.6.14

## 0.15.2

### Patch Changes

- upgrade package dependencies and add global options to nested routers
- Updated dependencies
  - @forklaunch/validator@0.10.13
  - @forklaunch/common@0.6.13

## 0.15.1

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk
- Updated dependencies
  - @forklaunch/validator@0.10.12
  - @forklaunch/common@0.6.12

## 0.15.0

### Minor Changes

- Set the stage for improved universal sdk performance, and update internal packages

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.11
  - @forklaunch/common@0.6.11

## 0.14.16

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/validator@0.10.10
  - @forklaunch/common@0.6.10

## 0.14.15

### Patch Changes

- expose cached jwks method

## 0.14.14

### Patch Changes

- better debugging for auth errors and fix hmac check

## 0.14.13

### Patch Changes

- missed surfaceRoles constraint loosening

## 0.14.12

### Patch Changes

- package version bump

## 0.14.11

### Patch Changes

- update internal packages and loosen global auth constraint
- Updated dependencies
  - @forklaunch/validator@0.10.9
  - @forklaunch/common@0.6.9

## 0.14.11

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.8
  - @forklaunch/common@0.6.8

## 0.14.10

### Patch Changes

- Allow for session schema typings

## 0.14.9

### Patch Changes

- slight hmac token creation signature change
- Updated dependencies
  - @forklaunch/validator@0.10.7
  - @forklaunch/common@0.6.7

## 0.14.8

### Patch Changes

- Update packages and expose hmac key creation function
- Updated dependencies
  - @forklaunch/validator@0.10.6
  - @forklaunch/common@0.6.6

## 0.14.7

### Patch Changes

- Remove correlation id from metrics to reduce cardinality. Metrics are no longer filterable by correlation id

## 0.14.6

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/validator@0.10.5
  - @forklaunch/common@0.6.5

## 0.14.5

### Patch Changes

- extend mapServiceSchemas to accept more arguments

## 0.14.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules
- Updated dependencies
  - @forklaunch/validator@0.10.4
  - @forklaunch/common@0.6.4

## 0.14.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions
- Updated dependencies
  - @forklaunch/validator@0.10.3
  - @forklaunch/common@0.6.3

## 0.14.2

### Patch Changes

- toDto -> toDomain
- Updated dependencies
  - @forklaunch/validator@0.10.2
  - @forklaunch/common@0.6.2

## 0.14.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types
- Updated dependencies
  - @forklaunch/validator@0.10.1
  - @forklaunch/common@0.6.1

## 0.14.0

### Minor Changes

- remove class based mappers

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.0
  - @forklaunch/common@0.6.0

## 0.13.9

### Patch Changes

- add mappers as functions
- Updated dependencies
  - @forklaunch/validator@0.9.9
  - @forklaunch/common@0.5.8

## 0.13.8

### Patch Changes

- One more attempt at performance bump
- Updated dependencies
  - @forklaunch/validator@0.9.8
  - @forklaunch/common@0.5.7

## 0.13.7

### Patch Changes

- prettify req init for slightly faster sdk access
- Updated dependencies
  - @forklaunch/validator@0.9.7
  - @forklaunch/common@0.5.6

## 0.13.6

### Patch Changes

- attempt to make sdk pathing more efficient
- Updated dependencies
  - @forklaunch/validator@0.9.6
  - @forklaunch/common@0.5.5

## 0.13.5

### Patch Changes

- zod validator regex relaxation for email
- Updated dependencies
  - @forklaunch/validator@0.9.5
  - @forklaunch/common@0.5.4

## 0.13.4

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel
- Updated dependencies
  - @forklaunch/validator@0.9.4
  - @forklaunch/common@0.5.3

## 0.13.3

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.9.3
  - @forklaunch/common@0.5.2

## 0.13.2

### Patch Changes

- Auth fixes and add HMAC auth
- Updated dependencies
  - @forklaunch/validator@0.9.2

## 0.13.1

### Patch Changes

- bump internal packages
- Updated dependencies
  - @forklaunch/validator@0.9.1
  - @forklaunch/common@0.5.1

## 0.13.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.9.0
  - @forklaunch/common@0.5.0

## 0.12.3

### Patch Changes

- "bump fastmcp internal version"

## 0.12.2

### Patch Changes

- Allow for host specifier in mcp implementation

## 0.12.1

### Patch Changes

- Allows for server urls to be passed in as env vars for use with openapi

## 0.12.0

### Minor Changes

- Add more permissive body types and update schema validator types

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.8.0

## 0.11.7

### Patch Changes

- Add versions to contract details, migrate sdk and fetch to functions for much better ergonomics
- Updated dependencies
  - @forklaunch/validator@0.7.8
  - @forklaunch/common@0.4.6

## 0.11.6

### Patch Changes

- Fix universal sdk bugs and address fetch thrashing internally

## 0.11.5

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version
- Updated dependencies
  - @forklaunch/validator@0.7.7
  - @forklaunch/common@0.4.5

## 0.11.4

### Patch Changes

- Upgrade internal dependencies
- Updated dependencies
  - @forklaunch/validator@0.7.6
  - @forklaunch/common@0.4.4

## 0.11.3

### Patch Changes

- SDK client types simplified for better performance

## 0.11.2

### Patch Changes

- Lessen depth instation on Auth for better performance

## 0.11.1

### Patch Changes

- Fix auth header bugs

## 0.11.0

### Minor Changes

- Auth types are now propogated to live sdk types

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.5
  - @forklaunch/common@0.4.3

## 0.10.4

### Patch Changes

- remove enum from all packages for erasable syntax
- Updated dependencies
  - @forklaunch/validator@0.7.4
  - @forklaunch/common@0.4.2

## 0.10.3

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.3

## 0.10.2

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.2

## 0.10.1

### Patch Changes

- node types version upgrade
- Updated dependencies
  - @forklaunch/validator@0.7.1
  - @forklaunch/common@0.4.1

## 0.10.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.7.0
  - @forklaunch/common@0.4.0

## 0.9.22

### Patch Changes

- "move enrichment middleware to router level instead of application level"

## 0.9.21

### Patch Changes

- change dtoMapper to Mapper
- Updated dependencies
  - @forklaunch/validator@0.6.16
  - @forklaunch/common@0.3.14

## 0.9.20

### Patch Changes

- move internal utilities out of core and into internal

## 0.9.19

### Patch Changes

- remove internal type from core

## 0.9.18

### Patch Changes

- create internal package for internal utilities
- Updated dependencies
  - @forklaunch/validator@0.6.15
  - @forklaunch/common@0.3.13

## 0.9.17

### Patch Changes

- bump package subdependencies
- Updated dependencies
  - @forklaunch/validator@0.6.14
  - @forklaunch/common@0.3.12

## 0.9.16

### Patch Changes

- Slight test utility change

## 0.9.15

### Patch Changes

- update package deps
- Updated dependencies
  - @forklaunch/validator@0.6.13

## 0.9.14

### Patch Changes

- Surface error as string in OpenTelemetry Logs

## 0.9.13

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.6.12

## 0.9.12

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/validator@0.6.11
  - @forklaunch/common@0.3.11

## 0.9.11

### Patch Changes

- Export pino types for type safety

## 0.9.10

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type
- Updated dependencies
  - @forklaunch/validator@0.6.10
  - @forklaunch/common@0.3.10

## 0.9.9

### Patch Changes

- update package dependencies
- Updated dependencies
  - @forklaunch/validator@0.6.9
  - @forklaunch/common@0.3.9

## 0.9.8

### Patch Changes

- patch return types for create and update static methods

## 0.9.7

### Patch Changes

- Add back sensible entity utilities

## 0.9.6

### Patch Changes

- fix internal type

## 0.9.5

### Patch Changes

- Update internaldtomapper type

## 0.9.4

### Patch Changes

- Update request mapper signature types

## 0.9.3

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/common@0.3.8
  - @forklaunch/validator@0.6.8

## 0.9.2

### Patch Changes

- Internal type adjustment

## 0.9.1

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.6.7
  - @forklaunch/common@0.3.7

## 0.9.0

### Minor Changes

- Mapper now only accepts async mapping methods, due to nature of entity retrieval

## 0.8.8

### Patch Changes

- Move getEnvVar into common package and allow for cors options during application instantiation
- Updated dependencies
  - @forklaunch/common@0.3.6
  - @forklaunch/validator@0.6.6

## 0.8.7

### Patch Changes

- increase package dependency versions
- Updated dependencies
  - @forklaunch/validator@0.6.5
  - @forklaunch/common@0.3.5

## 0.8.6

### Patch Changes

- simplify controller types

## 0.8.5

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo
- Updated dependencies
  - @forklaunch/validator@0.6.4
  - @forklaunch/common@0.3.4

## 0.8.4

### Patch Changes

- increase package versions
- Updated dependencies
  - @forklaunch/validator@0.6.3
  - @forklaunch/common@0.3.3

## 0.8.3

### Patch Changes

- split out infrastructure into separate packages

## 0.8.2

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.2
  - @forklaunch/validator@0.6.2

## 0.8.1

### Patch Changes

- Add additional options to framework to instantiate applications and routers
- Updated dependencies
  - @forklaunch/validator@0.6.1
  - @forklaunch/common@0.3.1

## 0.8.0

### Minor Changes

- Added support for content types in request/response and fixed edge cases in validator

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.0
  - @forklaunch/validator@0.6.0

## 0.7.4

### Patch Changes

- Increase package versions
- Updated dependencies
  - @forklaunch/validator@0.5.4
  - @forklaunch/common@0.2.11

## 0.7.3

### Patch Changes

- stringify logger arguments
- Updated dependencies
  - @forklaunch/validator@0.5.3
  - @forklaunch/common@0.2.10

## 0.7.2

### Patch Changes

- Various bugfixes, including deduplicated http metrics, multiple constructed singleton loading and leaking empty enqueued redis records"
- Updated dependencies
  - @forklaunch/validator@0.5.2
  - @forklaunch/common@0.2.9

## 0.7.1

### Patch Changes

- Upgrade package versions
- Updated dependencies
  - @forklaunch/validator@0.5.1
  - @forklaunch/common@0.2.8

## 0.7.0

### Minor Changes

- Added persistence into core package, better documentation and more validator utilities

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.5.0
  - @forklaunch/common@0.2.7

## 0.6.6

### Patch Changes

- Change name from dto mapper => mapper

## 0.6.5

### Patch Changes

- Service schema validators now accept keyword argument options for passing down to schemas

## 0.6.4

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.12

## 0.6.3

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.11

## 0.6.2

### Patch Changes

- Update package versions
- Updated dependencies
  - @forklaunch/validator@0.4.10
  - @forklaunch/common@0.2.6

## 0.6.1

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.9

## 0.6.0

### Minor Changes

- Syntactic QOL improvements (validator zod args, config injector, core utilities, test utilities, etc.)

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.8
  - @forklaunch/common@0.2.5

## 0.5.6

### Patch Changes

- Increase package dependency versions
- Updated dependencies
  - @forklaunch/validator@0.4.7
  - @forklaunch/common@0.2.4

## 0.5.5

### Patch Changes

- Enables docs configuration to be set by caller and sends parsing error information to client if api parsing fails

## 0.5.4

### Patch Changes

- Allow for constructed singletons in config validation and add latency metric for OpenTelemetryCollector (+small tweaks)

## 0.5.3

### Patch Changes

- Reintroduce request to auth and fix typing issues

## 0.5.2

### Patch Changes

- Constrain the auth request to only include discovered parameters for simplicity. Bump package versions.
- Updated dependencies
  - @forklaunch/validator@0.4.6
  - @forklaunch/common@0.2.3

## 0.5.1

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/validator@0.4.5
  - @forklaunch/common@0.2.2

## 0.5.0

### Minor Changes

- Add support for built in monitoring

## 0.4.0

### Minor Changes

- Adds nascent support for OpenTelemetry (logs, metrics, traces)

## 0.3.6

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.4

## 0.3.5

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.2.1
  - @forklaunch/validator@0.4.3

## 0.3.4

### Patch Changes

- fix config injector ergonomics to be much nicer
- Updated dependencies
  - @forklaunch/validator@0.4.2

## 0.3.3

### Patch Changes

- Create an actual type from valid config injector since splay dropped methods

## 0.3.2

### Patch Changes

- Change return type of validateConfigSingletons to ValidConfigInjector to ensure validity

## 0.3.1

### Patch Changes

- Validator parse methods now return errors, and config injector now validates class based or schematic singletons, returning a ValidConfigInjector object
- Updated dependencies
  - @forklaunch/validator@0.4.1

## 0.3.0

### Minor Changes

- Changed build from tsc to tsup to accommodate cjs and esm consumers

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.4.0
  - @forklaunch/common@0.2.0

## 0.2.37

### Patch Changes

- Remove uuid constraint for primarykey

## 0.2.36

### Patch Changes

- Include a mongo base entity for use with mongodb backends

## 0.2.35

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.14
  - @forklaunch/validator@0.3.13

## 0.2.34

### Patch Changes

- multiple improvements for config injector class

## 0.2.33

### Patch Changes

- Add schema check to validator interface, and for validating configurations, check if value is a schema and return any errors with pathing
- Updated dependencies
  - @forklaunch/validator@0.3.12

## 0.2.32

### Patch Changes

- append subrouters to router to enable openapi spec

## 0.2.31

### Patch Changes

- jose export for bun compatibility

## 0.2.30

### Patch Changes

- 59d4bfd: Upgrade core package to be more compatible with bun

## 0.2.29

### Patch Changes

- Move enum into validator, and bump package versions
- Updated dependencies
  - @forklaunch/common@0.1.13
  - @forklaunch/validator@0.3.11

## 0.2.28

### Patch Changes

- bump package versions to latest
- Updated dependencies
  - @forklaunch/validator@0.3.10
  - @forklaunch/common@0.1.12

## 0.2.27

### Patch Changes

- Adds utilities for removing trailing slashes and checking if a top level property should be optional if all children are optional. Additionally allows Application classes to use all Router methods as an extension.
- Updated dependencies
  - @forklaunch/common@0.1.11
  - @forklaunch/validator@0.3.9

## 0.2.26

### Patch Changes

- Adds utility type for controllers, utilities for constructing cache keys, and ensures that router registrations match the path of the typed handler

## 0.2.25

### Patch Changes

- includes wrapper functions for better ergonomics for typedHandler functions (get, delete\_, options, head, trace, post, patch, put, middleware)

## 0.2.24

### Patch Changes

- Improve typing on dto mapper methods

## 0.2.23

### Patch Changes

- Made TtlCacheRecord generic and improved ergonomics for mappers (inline and more appropriate names)

## 0.2.22

### Patch Changes

- scopedResolver in ConfigInjector should create a new scope if not supplied with one

## 0.2.21

### Patch Changes

- updates config injector with scopedResolver for nicer handling when used with routers

## 0.2.20

### Patch Changes

- last version not built

## 0.2.19

### Patch Changes

- loosen constraint on isExpressLikeSchemaHandler

## 0.2.18

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.10
  - @forklaunch/validator@0.3.8

## 0.2.17

### Patch Changes

- Remove unnecessary flatten

## 0.2.16

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.9
  - @forklaunch/validator@0.3.7

## 0.2.15

### Patch Changes

- Add ApiClient top level type for use with exporting live type routers

## 0.2.14

### Patch Changes

- Improve error messages

## 0.2.13

### Patch Changes

- Improve controller handler error message

## 0.2.12

### Patch Changes

- Removing es-module type, due to incompatibility with downstream dependencies.
- Updated dependencies
  - @forklaunch/validator@0.3.6
  - @forklaunch/common@0.1.8
