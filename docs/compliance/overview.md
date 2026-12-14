---
title: "Compliance Overview"
description: "Overview of ForkLaunch's compliance capabilities for SOC 2, HIPAA, and PCI DSS."
category: "Compliance"
---

## Overview

ForkLaunch is designed with compliance-ready infrastructure from the ground up. The platform's architecture: multi-tenancy isolation, encrypted communications, audit logging, and role-based access control, provides a strong foundation for meeting regulatory requirements.

This section covers how ForkLaunch helps you achieve and maintain compliance with common frameworks.

## Supported Frameworks

| Framework | Scope | Documentation |
|-----------|-------|---------------|
| **SOC 2** | Security, availability, confidentiality | [SOC 2 Guide](/docs/compliance/soc2.md) |
| **HIPAA** | Healthcare data protection | [HIPAA Guide](/docs/compliance/hipaa.md) |
| **PCI DSS** | Payment card data security | [PCI DSS Guide](/docs/compliance/pci.md) |

## Built-In Security Controls

ForkLaunch provides several security controls that map to compliance requirements across frameworks:

### Authentication and Authorization

- **JWT-based authentication** with JWKS public key validation for user-facing APIs
- **HMAC authentication** for service-to-service communication with signed requests
- **Role-based access control** with configurable `allowedRoles` on every endpoint
- **Session management** with organization-scoped multi-tenancy

### Data Protection

- **Encryption in transit**: all services communicate over TLS
- **Encryption at rest**: AWS RDS and S3 encryption enabled by default in generated infrastructure
- **Environment variable management**: secrets never hardcoded, loaded from environment configuration
- **Organization isolation**: all queries scoped by `req.session.organizationId`

### Audit and Observability

- **OpenTelemetry integration**: distributed tracing, metrics, and structured logging
- **Request tracing**: every API request gets a trace ID for end-to-end tracking
- **CloudWatch logging**: centralized log aggregation in production
- **Deployment audit trail**: full history of who deployed what and when

### Infrastructure Security

- **VPC isolation**: services run in private subnets
- **IAM least privilege**: generated Pulumi code follows minimum permission principles
- **Container security**: ECS Fargate with no SSH access to containers
- **Network segmentation**: load balancers in public subnets, services in private subnets

## Audit readiness

Sign in with `forklaunch login` and set `platform_application_id` in your manifest. Run `forklaunch compliance audit --environment staging --risk-score` to upload a report and see audit readiness, the risk level and findings. Replace `staging` with your environment name. The platform requires `--environment` to score an audit. The GDPR assessment (`--dpia`) uses the same scale. Offline audits show local checks only.

**Higher readiness is better.** Readiness equals 100 minus the platform risk score rounded to the nearest whole number. For example, a risk score of 37 gives 63/100 readiness and a High risk level. The score reflects the checks performed and does not certify compliance.

The platform response in `--json` and `--output` keeps the original `riskScore` and `riskLevel` fields. Lower risk scores are better.

## Tenant Isolation Check

`forklaunch compliance audit-tenancy` reads your TypeScript and Rust code and reports places that could read or write another organization's rows. For example: a query with no tenant bound, the tenant filter switched off, raw SQL without a tenant condition, or a new row with a blank tenant. It runs offline and needs no login.

Apps created with CLI 1.41.0 or later turn this check on by default. Their `.forklaunch/manifest.toml` has:

```toml
[compliance.tenancy]
block = true
unbound-orm-access = "error"
unbound-orm-handoff = "error"
tenant-filter-off = "error"
raw-sql = "error"
blank-tenant-write = "error"
```

and their CI runs the check, so a finding fails the build.

- Set one rule to `"warn"` to report it without failing, or `"off"` to stop reporting it.
- Set `block = false` to report every finding as a warning.
- If code crosses tenants on purpose, put `// forklaunch-tenancy: allow <reason>` on it. The comment counts when it is on any line of the flagged statement, or on the comment lines directly above it (blank lines and other comments in between are skipped, so a formatter that moves it does not lose it). An allow above the declaration of the entity manager that is deliberately unbound (`const em = orm.em.fork()`) covers every use of that manager, and an allow above a helper function covers every call to it. The reason is shown with the code in review. The command lists any allow that no longer exempts anything, so it can be deleted.
- List your own tenant-checking or cross-tenant helpers (the functions that are the way to run raw SQL or reach a super admin manager) under `[compliance.tenancy]`: `sanctioned-helpers = ["tenantSql", "crossTenantSql", "crossTenantEm"]`. Handing one an entity manager is not reported, calls to one are not read as raw SQL, and its body is not scanned.
- A function that returns `wrapEmWithTenantContext(<parameter>, <tenant>)` binds the manager like the wrapper does, and a function that runs the SQL it is handed (`(em, sql) => em.getConnection().execute(sql)`) is checked where it is called, with the statement written there.
- Each rule records the CLI version that introduced it. A rule newer than the `cli_version` in your manifest is reported as a warning that `--strict` does not fail on, with the version that makes it strict. Upgrade the CLI, read the new warnings, then bump `cli_version` when you are ready for them to fail.
- To adopt the check on an existing app, add the section above and run `forklaunch compliance audit-tenancy --write-baseline` once. Only new findings fail after that.

Apps created before 1.41.0 have no `[compliance.tenancy]` section. Every rule reports as a warning, and their CI does not run the check until you add the section and run `forklaunch sync` (sync adds the CI step only to a `ci.yml` you have not edited).

In a Rust service the same five rules read sqlx code and the service's SQL migrations. A query on a table with a `tenant_id` column must run on the transaction from `begin_tenant_transaction(&pool, &context)`, not on the pool or on `pool.begin()`, and its SQL must compare `tenant_id` to a bound parameter. Every such table needs forced row-level security with a `forklaunch.tenant_id` policy. Rust apps created with `init application --language rust` get the same `[compliance.tenancy]` section, and their CI runs the check first in the Rust job.

## Shared Responsibility

ForkLaunch provides the infrastructure and application framework. You are responsible for:

- **Application-level logic**: input validation, business rule enforcement
- **Data classification**: identifying what data requires special handling
- **Access reviews**: periodic review of who has access to what
- **Incident response**: procedures for handling security events
- **Vendor management**: managing third-party integrations and their compliance

## Getting Started

1. Review the framework-specific guides for your compliance requirements
2. Enable OpenTelemetry observability in your deployment configuration
3. Implement application-level controls specific to your data types
4. Document your compliance posture using the controls ForkLaunch provides

## Related Documentation

- [SOC 2](/docs/compliance/soc2.md): Trust service criteria mapping
- [HIPAA](/docs/compliance/hipaa.md): Healthcare data safeguards
- [PCI DSS](/docs/compliance/pci.md): Payment card data requirements
- [Report Card Default Criteria](/docs/compliance/report-card-criteria.md): The requirements every report card checks on every analysis
