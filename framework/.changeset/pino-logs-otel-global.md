---
'@forklaunch/core': patch
---

Application logs reach the OpenTelemetry collector again. Since 4.0.0, `PinoLogger` emitted log records through `@opentelemetry/api-logs`, while `NodeSDK` (sdk-node 0.301) registers its logger provider on `@opentelemetry/api`'s `logs` global. The two never met, so every log record went to a no-op logger and was dropped without an error, while traces and metrics from the same service exported normally. `PinoLogger` now emits through `@opentelemetry/api`, and the unused `@opentelemetry/api-logs` dependency is removed.
