---
'@forklaunch/core': minor
---

`chat.completions.create()` on the model gateway clients (`createModelGatewayClient`, `createPreviewModelGatewayClient`, `createLocalModelGatewayClient`) takes an optional second argument `{ signal }`, like `stream()` already did. Aborting the signal cancels the HTTP request, so a caller that gives up (for example a chat turn the user closed) no longer leaves the upstream model call running. The local client keeps its 60 s timeout alongside the caller's signal. `defineAgent` now passes the run's signal to non-streaming model calls too. The options type is exported as `ModelGatewayRequestOptions`.
