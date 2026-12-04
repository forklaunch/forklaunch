# MCP authorization for generated apps

Status: design, partly built (December 2026). The aim is that Claude Desktop and claude.ai connectors can sign a user in to a ForkLaunch app's MCP server, with no token ever handled by the model.

Spec: MCP **2026-07-28** (current revision), Authorization. The relevant rules:

- The MCP server is an OAuth 2.1 resource server. It MUST publish Protected Resource Metadata (RFC 9728) naming its authorization server(s).
- A 401 carries `WWW-Authenticate: Bearer resource_metadata="…"`, and SHOULD carry `scope="…"`. A valid token that lacks a scope gets 403 with `error="insufficient_scope"`.
- Clients send `resource=<canonical MCP URL>` (RFC 8707) on both the authorize and token requests. The server MUST accept only tokens issued for it (audience), and MUST NOT accept or pass on any other token.
- The authorization server MUST offer RFC 8414 or OIDC discovery. It SHOULD support Client ID Metadata Documents (CIMD). Dynamic client registration (DCR) is deprecated and is kept only for backwards compatibility. PKCE S256 is required. The server SHOULD send `iss` in authorization responses (RFC 9207).

## Built

### PR 1 (#633): credentials come only from the MCP request
- Tool schemas never include `authorization` or the route's auth header. A tool argument cannot supply or override the credential. Routes see the MCP caller's credential, so tenant and role checks still apply.
- The endpoint fails closed in front of authenticated routes. TypeScript checks the bearer the way the routes check it. Rust uses the router's authenticator, or `SessionPolicy::mcp_authenticate` for native apps. A refused request gets 401 `WWW-Authenticate: Bearer`.

### PR 2 (this PR): the resource-server side

TypeScript (`@forklaunch/core` and the express and hyper-express adapters):
- `mcp.oauth` options, or env `MCP_AUTHORIZATION_SERVERS`, `MCP_RESOURCE_URL`, `MCP_JWKS_URL`, `MCP_SCOPES_SUPPORTED` and `MCP_REQUIRED_SCOPES`.
- Protected Resource Metadata is served at `/.well-known/oauth-protected-resource` and at the path-inserted `/.well-known/oauth-protected-resource/<mcp path>`. On a separate listener, FastMCP's own `oauth.protectedResource` serves it.
- Challenges: `Bearer [error="invalid_token"|"insufficient_scope", ][scope="…", ]resource_metadata="…"`.
- Audience-bound validation. With OAuth on, the endpoint accepts only JWTs that carry the authorization server's signature (JWKS from `MCP_JWKS_URL`, or discovered from RFC 8414 or OIDC metadata), an accepted `iss`, and `aud` containing the canonical resource. Required scopes are checked, and a missing one gets 403. The route-derived check from PR 1 does not run in this mode, because any other token must be refused.

Rust (`forklaunch-core`, `forklaunch-axum`):
- `McpServerOptions::protected_resource` (`McpProtectedResource`, or `::from_env()` from the same env names). It serves the metadata and puts `resource_metadata` and `scope` in the 401 challenge. `serve_with_default_mcp` and `NativeApplication` read the env.

## Authorization server: the app's iam service (Better Auth)

The blueprint's `iam-better-auth` is on `better-auth` 1.7.29. Packages at the same version:

| Package | Role |
|---|---|
| `@better-auth/oauth-provider` | OAuth 2.1 provider: `/oauth2/authorize`, `/oauth2/token`, `/oauth2/userinfo`, introspection and revocation. PKCE S256 is required by default. RFC 8707 `resources`: a client gets tokens only for resources it is linked to. Tokens are JWTs (RFC 9068) when a resource is named and the `jwt` plugin is on. RFC 8414 and OIDC discovery come through `oauthProviderAuthServerMetadata(auth)` and `oauthProviderOpenIdConfigMetadata(auth)`. |
| `@better-auth/mcp` | `mcp({ resource, loginPage, consentPage, scopes })`, built on the provider with MCP resource binding. It replaces `oauthProvider()`, so register only one of them. It also serves Protected Resource Metadata and has the `requireMcpAuth` and `createMcpProtectedRequestHandler` helpers. |
| `@better-auth/cimd` | Client ID Metadata Documents: `cimd({ metadataProfile: "mcp-2026-07-28" })`. |

Plan for `iam-better-auth`:

1. Add `@better-auth/oauth-provider` and `@better-auth/cimd` at 1.7.29 through package.json, with no overrides. They were published with `better-auth` 1.7.29, which the lockfile already has, so no release-age exemption is needed. Configure:
   - `oauthProvider({ loginPage, consentPage, resources: <every MCP resource of the app>, scopes: ['openid','profile','email','offline_access','mcp:tools'] })`. Use the provider rather than `mcp()`, because `mcp()` binds one `resource` and an app has one MCP resource per service. Revisit if `mcp()` gains a list.
   - `cimd({ metadataProfile: 'mcp-2026-07-28' })`, so Claude needs no registration step.
   - DCR off by default. Turn on `allowDynamicClientRegistration` only behind an env flag, for clients without CIMD. Unauthenticated DCR lets anyone register a client.
   - Access-token claims: `sub`, plus `activeOrganizationId` (and `email`) from the session, the same names the existing `jwt` plugin `definePayload` uses. Then `surfaceRoles`, `surfacePermissions` and tenant filters keep working on MCP calls unchanged. **Open:** confirm the provider's claims hook name in 1.7.29.
2. The provider wants the `jwt` plugin's `/token` route disabled (`disabledPaths: ['/token']`, `jwt({ disableSettingJwtHeader: true })`). **Conflict:** `server.ts` test-callback and the frontend session-to-JWT flow call `${authBaseURL}/token` today. Options: (a) keep `/token` and accept that the provider and the plugin both mint JWTs with the same keys, if the provider allows it; (b) move those callers to the provider's flow. Needs a decision.
3. Login and consent pages. iam has no UI. Either (a) add minimal server-rendered pages under the auth base path (sign-in through the existing social, SSO or magic-link endpoints, then a consent page listing client name, scopes and organization), or (b) point at the app's frontend `/login` and `/consent` routes, which the CLI frontend template would add. (a) works for apps without a frontend.
4. Discovery at the domain root: `GET /.well-known/oauth-authorization-server/api/auth` and `/.well-known/openid-configuration/api/auth`, routed with `app.internal.get` like the existing auth mount. The issuer is `${BETTER_AUTH_BASE_URL}`.
5. Organization choice: a token carries one `activeOrganizationId`. The consent page should let the user pick the organization when they belong to several, and store consent per user, client and organization. The provider stores consent per user, client and an optional reference, which can be the organization.

## Per-service wiring (CLI templates)

For each service with MCP enabled:

- `MCP_AUTHORIZATION_SERVERS=${IAM_URL}${BETTER_AUTH_BASE_PATH}` (the issuer).
- `MCP_RESOURCE_URL=<public URL of the service>/mcp`. The platform knows the public hostname, so it should inject this. Behind the load balancer, the URL the process listens on is not the public one.
- `MCP_JWKS_URL` defaults to the same `JWKS_PUBLIC_KEY_URL` the routes use, so the platform can set it to that.
- Routes verify the forwarded token with the same JWKS. If a service pins `JWT_AUDIENCE`, it has to accept its MCP resource too. Otherwise MCP tokens pass the endpoint and then fail at the route.
- The iam service registers every service's `MCP_RESOURCE_URL` in `oauthProvider({ resources })`. That list comes from the app manifest (CLI) or platform env, as `MCP_RESOURCES` (comma separated).

Templates pin published framework versions, so this needs a core release first. Under the "no CLI release for Rust until the generated env works end to end" rule, the Rust templates wait for the crates release.

## Tenancy

- Tokens identify user and organization. The MCP endpoint returns the claims as session auth, and routes re-verify the same token and apply roles, permissions, scope and tenant filters as before (PR 1 guarantees routes see only the caller's token).
- A token is bound to one MCP resource, meaning one service of one app. It is never accepted by another app (different `aud`) or another tenant's deployment (different issuer and keys).

## Left to do

1. iam-better-auth: provider, CIMD, discovery routes, claims, and login and consent pages (above). Blocked on the `/token` decision and the login and consent page choice.
2. Rust: audience-bound validation. `McpProtectedResource` publishes metadata and challenges, but the endpoint still checks tokens with the router authenticator, which does not check `aud`. Needed: an `McpAuthenticate` built from `RemoteJwks` with `aud = resource` and `iss`, used whenever `protected_resource` is set (the TypeScript behaviour). Also add 403 `insufficient_scope` to match TypeScript.
3. CLI templates and platform env: `MCP_*` variables per service, and the iam `MCP_RESOURCES` list. Wire native Rust services with `NativeApplication::with_mcp_authenticate(state.auth.mcp_authenticate(&registry))` once the crates are released.
4. RFC 9207 `iss` in authorization responses: verify the provider emits it and advertises `authorization_response_iss_parameter_supported`.
5. End-to-end: Claude Desktop custom connector against a deployed app (discovery, then CIMD, then PKCE, then a tool call as the signed-in user, then the tenant filter applied).
