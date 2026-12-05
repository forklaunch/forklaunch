---
name: observability
description: "Observability: OTel wiring, metrics definitions, security events, alert rules, notifiers, issues, retention of telemetry."
user-invokable: true
---

# ForkLaunch Platform Observability

## When to Use This Skill

Use when the user asks about:

- Adding or emitting metrics (OpenTelemetry counters/gauges/histograms)
- The monitoring module (`metricsDefinitions.ts`, collector configs)
- Alert rules, alert evaluation, notifier configs (Slack/email)
- Issues (auto-created incidents) and issue ranking
- Security-event alerting
- Logs/traces/metrics querying (Prometheus, Loki, Tempo)

## Architecture

```
service code ──otel.getMetric(...)──▶ OTLP ──▶ otel-collector ──▶ Prometheus (:8889)
        │                                            ├──▶ Loki (logs)
        │ PinoLogger (auto log mirror)               └──▶ Tempo (traces)
        ▼
observability-api worker (BullMQ) schedules two evaluators on separate cadences;
both feed one shared Issue → Notifier pipeline:
  - every ALERT_EVALUATION_INTERVAL_MS ─ AlertEvaluationService.evaluateAll()
    (PromQL via MonitoringService)
  - every MONITORING_CAPACITY_INTERVAL_MS ─ MonitoringCapacityService.evaluateAll()
    (per-container memory via CloudWatch Logs Insights + ECS DescribeTaskDefinition)
  ─▶ Issue dedup/escalate/resolve ──▶ NotifierService (Slack webhook + SES email)
```

- **Automatic per-request telemetry** comes from `@forklaunch/core`'s
  `forklaunchExpress` (HTTP/Express instrumentation, `http_requests_total`,
  `http_request_duration_ms`, `http_errors_total`, log mirroring with
  trace/span/correlation IDs). Every module gets this by constructing
  `forklaunchExpress(SchemaValidator(), otelCollector, …)` — it is a
  framework default, not per-endpoint work.
- Collector/backends config lives in `src/modules/monitoring/`
  (`otel-collector-config.yaml`, `prometheus.yaml`, `loki.yaml`,
  `tempo.yaml`, `grafana-provisioning/`).

## Adding a Metric

1. Declare it in `src/modules/monitoring/metricsDefinitions.ts`
   (`metricsDefinitions({ myThing: 'counter' | 'gauge' | 'histogram' | ... })`).
2. Every module already registers
   `OtelCollector: new OpenTelemetryCollector(OTEL_SERVICE_NAME, OTEL_LEVEL, metrics)`
   as a Singleton in `registrations.ts` — inject it and emit:

```typescript
otel.getMetric('myThing').add(1, { organization_id: orgId });
```

3. For best-effort emission in failure-prone paths, wrap in try/catch or use
   a tolerant helper (see `recordSecurityEvent` in
   `monitoring/securityEvents.ts`, or the counter helpers in
   `deployment-agent-worker/domain/services/substrate-bootstrap.service.ts`).
4. To alert on it, extend `buildPromQL` in
   `observability-api/domain/services/alert-evaluation.service.ts` — the
   evaluator **skips unknown `metricName` values**, so a metric is not
   alertable until it has a PromQL mapping.

## Alert Rules & Evaluation

- Entity: `observability-api/persistence/entities/alert-rule.entity.ts` —
  `organizationId`, `appId`, `serviceId?`, `env`, `metricName`, `operator`
  (GT/LT/GTE/LTE), `value`, `windowSize` (5m/15m/1h/6h/24h), `severity`
  (ERROR/ALERT/INCIDENT), `notifierConfigId?`, `enabled`.
- `AlertEvaluationService.evaluateAll()` runs from the BullMQ worker on an
  interval; rules evaluate ascending by severity so escalation works; only
  `enabled` rules evaluate; `notifierConfigId` (when set) selects the
  notifier config, else service-specific falls back to org-wide.
- Built-in metric names: `error_rate`, `latency_p95`, `request_rate`
  (HTTP-duration-derived), plus `security_events` /
  `security_events:<event_type>` for the security counter.
- Breaches dedupe into an `Issue` per `{org, app, service, env}`, append
  `IssueEvidence`, escalate severity, auto-resolve on clear, publish over WS,
  and notify (cooldown via `issue.lastNotifiedAt` +
  `NOTIFIER_ESCALATION_COOLDOWN_MS`).
- Failed evaluation jobs land in the DB-backed DLQ
  (`alert-evaluation-dlq`).

## Notifiers

`NotifierConfig` (per-service or org-wide fallback): Slack incoming webhook
URL and/or email (SES). Delivery is `Promise.allSettled` — transport
failures are logged, never thrown. Tests:
`observability-api/__test__/notifier.service.test.ts` (mock fetch/SES) —
follow that pattern for delivery assertions.

## App Alarms and GuardDuty Findings (alert delivery)

CloudWatch alarms in an app's generated stack, and its GuardDuty findings, are
delivered by platform-management (since 2026-11-30, #1814). Before that the
alarm topic emailed admins through SNS email subscriptions that nobody
confirmed, so alarms reached no one.

- **Generated stack** (`pulumi-generator.service.ts`,
  `templates/guard-duty-findings.pulumi.ts`): the alarm topic has no email
  subscriptions; it has an HTTPS subscription to the platform receiver
  (`endpointAutoConfirms: false`, so a platform outage cannot fail an app
  deploy) and keeps its SQS archive queue. With GuardDuty on, an EventBridge
  rule (severity >= 4, or any RDS finding) publishes to a
  `<stack>-guardduty-findings` topic subscribed to the same receiver. The
  endpoint comes from the compliance pulumi-config (`alertDelivery.endpoint`).
- **Receiver**: public `POST /alert-delivery/sns/:applicationId/:environment/:region/:token`.
  Checks, in order: the address token (HMAC of app/env/region), the SNS
  signature (`core/http/sns-signature.ts`), the topic region. It confirms a
  subscription only from `https://sns.<topic region>.amazonaws.com`.
- **Fan-out**: an email to the org's admins, the org's Slack webhook if one
  is saved, and ForkLaunch's own Slack webhook. Messages carry names, states
  and a link only, never request or user data. Limits: one message per alarm
  state per 30 minutes, each GuardDuty finding once per 6 hours, 60 per
  address per hour. If nothing accepts an alert it answers 502 so SNS retries.
- **GuardDuty attribution**: the resource's `ApplicationId` tag, then the
  reserved stack-name prefix. A finding no app owns goes only to ForkLaunch's
  channel.
- **Settings**: org admins `GET/PUT /alert-delivery/organization-settings`
  (`{ slackWebhookUrl }`, must be `https://hooks.slack.com/...`, `null`
  clears, only a masked hint is returned) and
  `POST /alert-delivery/organization-settings/test`. Dashboard:
  `/dashboard/organization/settings/alerts`. Platform operators set
  `publicBaseUrl` and ForkLaunch's webhook with
  `GET/PUT /alert-delivery/platform-settings`; until `publicBaseUrl` is saved,
  deploys keep only the SQS archive.
- **An app subscribes on its next deploy.** Apps deployed before #1814 still
  have the old, unconfirmed email subscriptions until they are redeployed.
- **Not covered yet**: alarms of shared pool stacks (`Pool ALB Alarms`) are
  created without the delivery endpoint, so they reach only the archive.

This is separate from the alert rules below, which evaluate PromQL in
observability-api.

## Security-Event Alerting

Taxonomy + emission: see the `security` skill and
`docs/security-events.md`. Default high-risk rules (device-code replay,
tenant-isolation violation, HMAC failure bursts, rate-limit bursts,
deploy-without-approval) are seeded idempotently via the
security-alert-defaults service in observability-api.

## Telemetry Data Retention

Issue/IssueEvidence carry `retention` declarations (90d, delete,
`RETENTION_DAYS_ISSUES` override); DLQ and event records have short delete
policies. Full inventory: `docs/data-retention.md`. Enforcement runs daily
per module via `retention:enforce` (ECS scheduled task).

## Querying

- `MonitoringService.queryPromQL` (Prometheus), `LogsService` (Loki),
  `TracesService` (Tempo), CloudWatch bridge in
  `cloudwatch-logs.service.ts`.
- CLI: `forklaunch observe` for logs/metrics/traces/live health.

## Logs from Apps (known issues)

- `@forklaunch/core` 4.0.0 to 4.1.1 dropped every `PinoLogger` record before
  the collector: the logger emitted on `@opentelemetry/api-logs`' global while
  `NodeSDK` registers its logger provider on `@opentelemetry/api`'s. Traces and
  metrics still arrived and nothing errored. Fixed in 4.2.0 (#612). An app
  with traces in Tempo but no TypeScript lines in Loki is on an affected core:
  move to `^4.2.0` (CLI 1.41.1 generates `~4.2.0`) and redeploy.
- Scale-to-zero (MicroVM) services cannot reach `otel-collector` (that name
  exists only through ECS Service Connect). On an app with its own monitoring
  stack they send OTLP to the app's monitoring listener on port 4318, with
  `OTEL_EXPORTER_OTLP_HEADERS=X-Monitoring-Secret=...` from SSM. TypeScript
  services and workers get `OTEL_LOG_LEVEL=error` by default, so a failed
  export prints to stderr; a value the user sets wins.

## Gotchas

- OTel metric names pass through the Prometheus exporter's naming transform —
  when writing PromQL, verify the exported series name (check existing
  `buildPromQL` cases) rather than assuming the camelCase definition name.
- The alert evaluator loads **all** rules globally per run — keep per-rule
  work O(1 PromQL query) and avoid unbounded label cardinality
  (never label metrics with unbounded values like raw IPs or tokens).
- `monitoring` is a library module (no server) — it must stay
  dependency-light; only type-level imports from `@forklaunch/core`.
