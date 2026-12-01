---
'@forklaunch/core': minor
'@forklaunch/express': patch
'@forklaunch/hyper-express': patch
---

Security: MCP tools never take credentials from the model, and the MCP endpoint is no longer open in front of authenticated routes.

- Tool input schemas no longer include the `authorization` header, or the route's own `auth.headerName`. A route called through a tool sees only the credential on the MCP request; a tool argument can neither supply nor override it. Other declared request headers stay tool inputs.
- When any exposed tool calls a route that needs a credential and `mcp.authenticate` is not set, the MCP endpoint now requires a credential and verifies it the way those routes do (same header, prefix, keys, issuer and audience). Requests without a valid one get `401` with `WWW-Authenticate: Bearer`. An app whose exposed routes are all public keeps an open endpoint. A startup log line says when this check is in effect; set `mcp.authenticate` to replace it.
- HMAC credentials cannot pass that default check (a signature covers one request, not the MCP request), so tools for HMAC routes need an `mcp.authenticate` hook to be reachable.
- New export `createRouteMcpAuthenticate(routeAuths)` builds that default check.
