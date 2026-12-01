---
'@forklaunch/core': minor
---

Agent approvals are single-use. Posting the same approved (or denied) continuation again used to run the tool again; now each continuation can be decided once, across every copy of the service.

- `defineAgent({ approvals: { store, ttlMs } })`. `store` is the app's Redis `TtlCache` (it needs `putRecordIfAbsent`, which the Redis cache has) or any `ApprovalStore` (`claim(id, ttlMs)`, atomic). The decision is claimed before anything runs, for approve and deny alike. A second post gets `AgentError(409, ..., 'approval_already_used')` (on the stream: an `error` event with `code: 'approval_already_used'`) and nothing runs. A store failure gets 503 `approval_store_unavailable` and nothing runs.
- **Behaviour change for agents without a store:** tools that need approval are not offered (`available: false` in `listTools`, with the reason) and a posted continuation gets 503 `approval_store_missing`. Read-only tools are unaffected. Add `approvals: { store: () => ci.resolve(tokens.TtlCache) }` to `agent.config.ts` to keep them.
- Continuations are format version 2 (`v: 2`: random `id`, `agent`, `tenantId`). They are bound to the user, the tenant (`AgentToolContext.tenantId`) and the agent; version 1 tokens still in flight at deploy are refused with 400 `approval_invalid` and the user asks again.
- `approvals.ttlMs` sets how long a user has to decide (default 15 minutes, 1 second to 24 hours).
- New exports: `InMemoryApprovalStore` (tests and single-process development only), `ttlCacheApprovalStore`, `resolveApprovalStore`, `ApprovalStore`, `ApprovalCache`, `ContinuationBinding`, `CONTINUATION_TTL_MS`, `MAX_CONTINUATION_TTL_MS`, and `AgentErrorCode` on `AgentError.code`.
- Agent controllers should declare `409: string` on `POST /tasks` (generated ones do), or the framework's response check turns the 409 into a 500.
