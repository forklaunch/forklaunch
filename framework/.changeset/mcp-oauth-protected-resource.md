---
'@forklaunch/core': minor
'@forklaunch/express': patch
'@forklaunch/hyper-express': patch
---

MCP authorization (MCP spec 2026-07-28), resource-server side: set `mcp.oauth` (or `MCP_AUTHORIZATION_SERVERS`, `MCP_RESOURCE_URL`, `MCP_JWKS_URL`, `MCP_SCOPES_SUPPORTED`, `MCP_REQUIRED_SCOPES`) and the MCP endpoint publishes OAuth 2.0 Protected Resource Metadata (RFC 9728) at `/.well-known/oauth-protected-resource` and its path-inserted URL, answers 401 with `WWW-Authenticate: Bearer resource_metadata="…"` (plus `scope`, and `error="invalid_token"` when a token was sent), and accepts only JWTs issued for it: signed by the authorization server, from an accepted issuer, with `aud` containing the canonical resource (RFC 8707). A token missing a required scope gets 403 `insufficient_scope`. New exports: `resolveMcpOAuth`, `createMcpOAuthAuthenticate`, `mcpProtectedResourceMetadata`, `mcpBearerChallenge`, `canonicalMcpResource`, `McpInsufficientScopeError`.
