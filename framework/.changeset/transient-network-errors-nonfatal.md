---
'@forklaunch/core': minor
'@forklaunch/express': patch
'@forklaunch/hyper-express': patch
---

A broken network connection no longer exits the service. The framework's `uncaughtException` / `unhandledRejection` handlers (installed with the first router, and in cluster workers) now keep the process alive for an `Error` whose own `code` is a broken-connection code (`ERR_HTTP2_SESSION_ERROR`, `ECONNRESET`, `ECONNREFUSED`, `ETIMEDOUT`, `EAI_AGAIN`, `UND_ERR_SOCKET`, ...; see `TRANSIENT_NETWORK_ERROR_CODES`), logging it at error level with its stack. More than 20 of them within a minute is fatal. Everything else still exits 1, now logged with its stack. This is the crash where Node 26's fetch (undici 8) negotiated HTTP/2 and one peer GOAWAY surfaced as `ERR_HTTP2_SESSION_ERROR` with no listener. New exports from `@forklaunch/core/http`: `createProcessErrorHandlers`, `isTransientNetworkError`, `TRANSIENT_NETWORK_ERROR_CODES`, and the opt-in `useHttp1ForOutboundFetch()`, which pins outbound global fetch to HTTP/1.1 (call once at startup; nothing calls it by default).
