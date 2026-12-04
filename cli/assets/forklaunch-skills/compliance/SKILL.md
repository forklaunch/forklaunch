---
name: compliance
description: "Compliance: fp property builder, defineComplianceEntity, access levels, audit CLI, compliance documents (docs CLI), encryption, tenant isolation, DPIA."
user-invokable: true
---

# ForkLaunch Compliance Framework

## When to Use This Skill

Use when the user asks about:

- Compliance field classification (PII, PHI, PCI)
- Entity property builders (`fp` vs `p`)
- `defineComplianceEntity` vs `defineEntity`
- Access levels on routes (public, authenticated, protected, internal)
- Field encryption (AES-256-GCM)
- Tenant isolation (MikroORM filters, PostgreSQL RLS)
- Audit logging
- The `forklaunch compliance audit` CLI command
- Compliance documents for audits and security reviews (`forklaunch compliance docs`)
- Compliance reports in the portal
- GDPR erasure/export endpoints
- Data residency enforcement
- Secrets management

## Rust Storage Declarations and Audit Coverage

Generated health services explicitly declare that they own no durable storage in
`persistence/compliance_schema.rs`. Durable worker hooks declare the actual sealed
event and public routing context; they do not classify every broker scheduler,
lease or dead-letter column. Both emit `.forklaunch/compliance.json` in the crate
during compilation and regenerate a deleted artifact on the next compile. It is a
git-ignored build output; edit the typed declarations, never the JSON.

Built-in modules copy canonical declared logical members from their TS blueprint
policy into the application-owned declaration hook. Those lists are partial:
inherited fields, relationships, provider control tables and unclassified
extensions are not silently marked `none`. Existing explicit TS `none` policy is
preserved even where the Rust adapter encrypts the value. Encryption settings do
not invent a privacy classification. Review the source hook when changing policy.
CAC currently uses a mock code provider and explicitly owns no durable storage.
The lightweight `forklaunch-core` build feature is `compliance-artifact`; it does
not require runtime encryption or database dependencies.


For Rust projects, use strict `ComplianceMetadata` storage declarations and the
framework's protected-member adapters. The TypeScript property-builder and
MikroORM examples below do not apply to Rust.

The Notes build hook generates `.forklaunch/compliance.json` in the service crate
from the same storage declarations used by its protected-field adapter, and
`forklaunch compliance validate-artifacts` reads it there (older crate-root
`compliance.json` files are still accepted; `forklaunch sync` moves them). Each member has
an explicit `none`, `pii`, `phi`, or `pci` classification and storage mapping.
This artifact describes declared policy; it does not certify encryption,
tenancy, source freshness, key rotation, retention, export, or erasure.

```sh
cargo check --workspace
forklaunch compliance validate-artifacts --path . --json
forklaunch compliance audit --path . --offline --json
```

`validate-artifacts` discovers Rust service/worker artifacts using manifest
`cratePath` entries, validates their bounded versioned schema and fails when an
artifact is missing or invalid. A missing exporter is unfinished integration;
do not create an empty artifact merely to make the check pass. An intentionally
empty declaration set still provides no runtime compliance evidence.

`audit` includes Rust declarations separately under `rustDeclarations`, with
explicit unknown encryption, tenancy and lifecycle coverage. `--offline` uses
cached dependency advisories and sends no platform report. Rust applications
stay in local reporting because platform scoring cannot currently represent
this declared-only coverage. Do not turn successful artifact validation into a
compliance score or an `encrypted: true` claim.

## Architecture Overview

The compliance framework is enforced at the framework level — architecturally impossible to skip:

1. **`fp` property builder** — Proxy over MikroORM's `p` that requires `.compliance()` classification on every scalar field
2. **`defineComplianceEntity`** — Validates all properties have compliance classification at **compile time** via `ValidateProperties<T>` generic
3. **Access levels** — Required on every route handler (`public`, `authenticated`, `protected`, `internal`)
4. **Field encryption** — AES-256-GCM with per-tenant HKDF key derivation for PII/PHI/PCI fields where configured
5. **Tenant isolation** — MikroORM global filter (mandatory) + optional PostgreSQL RLS
6. **Audit logging** — Automatic for every HTTP/WS request via OpenTelemetry
7. **Rate limiting** — Per-tenant, per-route, per-user Redis-backed
8. **Secrets management** — Boot-time validation with typed `getSecret()`

## Entity Compliance Classification

### The `fp` Property Builder

Every entity must use `fp` (not `p`) and call `.compliance()` on every scalar property:

```typescript
import { defineComplianceEntity, fp } from "@forklaunch/core/persistence";

export const UserEntity = defineComplianceEntity({
  name: "User",
  tableName: "users",
  properties: {
    id: fp.uuid().primary().compliance("none"),
    email: fp.string().unique().compliance("pii"),
    name: fp.string().compliance("pii"),
    ssn: fp.string().nullable().compliance("phi"),
    cardNumber: fp.string().nullable().compliance("pci"),
    loginCount: fp.integer().default(0).compliance("none"),
    riskScore: fp.double().nullable().compliance("none"),
    role: fp.enum(() => RoleEnum).compliance("none"),
    metadata: fp.json<Metadata>().nullable().compliance("none"),

    // Relations are auto-classified — do NOT call .compliance() on them
    organization: fp.manyToOne(() => OrganizationEntity),
    posts: fp.oneToMany(() => PostEntity, { mappedBy: "author" }),
  },
});
```

### Classification Levels

| Level  | Meaning                             | Encryption     | Examples             |
| ------ | ----------------------------------- | -------------- | -------------------- |
| `none` | No sensitive data                   | No             | IDs, slugs, statuses |
| `pii`  | Personally Identifiable Information | Tenant field encryption where configured | Email, name, address |
| `phi`  | Protected Health Information        | AES-256-GCM    | SSN, medical records |
| `pci`  | Payment Card Industry               | AES-256-GCM    | Card numbers, CVVs   |

### Key Rules

- **`.compliance()` must be last** in the chain: `fp.string().nullable().compliance('pii')` (not `fp.string().compliance('pii').nullable()`)
- **Relations skip `.compliance()`** — they are auto-classified as `'none'`
- **Nullable FK relations** — Use `fp.manyToOne(Entity).nullable()` for nullable foreign keys. The chaining works correctly. The standard non-nullable relation pattern is `() => fp.manyToOne(Entity)`.
- **Base properties** (`createdAt`, `updatedAt`, etc.) in `defineBaseProperties` must also use `fp` with `.compliance('none')`
- Omitting `.compliance()` on a scalar is a **compile-time error**

### Numeric Builder Rules

Do not write `fp.number()` unless the generated persistence package actually exports it. In current generated ForkLaunch entities:

- Use `fp.integer()` for whole-number fields: counts, limits, retries, priorities, CPU/memory sizes, concurrency, age-like integer values.
- Use `fp.double()` for decimal fields: currency amounts, percentages, scores, measurements, ratios.
- Validator schemas still use the `number` primitive from `@<app-name>/core`; that does not imply an `fp.number()` entity builder exists.
- If a numeric field's shape is ambiguous, copy the nearest generated entity pattern rather than inventing a builder.

### `defineComplianceEntity` vs `defineEntity`

- `defineComplianceEntity` — Validates all properties have compliance classification. **Use this for all entities.**
- `defineEntity` — No compliance validation. Only for framework internals or third-party entities. Do not import `defineEntity` from `@forklaunch/core/persistence` in Studio-generated services; recent generated persistence packages do not export it there.
- For catalog/reference data with no sensitive fields, still use `defineComplianceEntity` and classify scalar fields as `"none"`.

The return type of `defineComplianceEntity` matches `defineEntity`, except that every `pii`, `phi` and `pci` property is typed `CompliantField<T, level>` (see below).

## Compliant Fields (pii / phi / pci)

A `pii`, `phi` or `pci` property is **not its value**. It loads as a `CompliantField`, and the only ways to the value are:

| Read | Returns | Use it for |
| --- | --- | --- |
| `user.email.deanon` | the plaintext (`string`, `Date`, …) | business logic, your own API responses, BAA-covered providers. Every read is reported to `onComplianceAccess` listeners |
| `user.email.anon` | an `Anon` (`.value` is a de-identified string) | logs, analytics, non-BAA providers, anything that must not carry protected data |

There are no `toString` / `toJSON` / inspect overloads: `` `${user.email}` `` prints `[object Object]` and `JSON.stringify(user)` prints `"email":{}`. Always write `.deanon` or `.anon` explicitly.

```typescript
const User = defineComplianceEntity({
  name: 'User',
  properties: {
    id: fp.uuid().primary().compliance('none'),
    // queryable: allows where / $in / $ne / $nin via a blind index (email_idx)
    email: fp.string().unique().compliance('pii', { queryable: true, normalize: 'lowercase' }),
    name: fp.string().compliance('pii'),                  // anon: random token
    dob: fp.datetime().compliance('phi'),                 // anon: year
    zip: fp.string().compliance('pii', { anon: 'zip3' }), // anon: 3-digit ZIP (000 if sparse)
  },
});

// Writing takes plain values: em.create and em.assign wrap them.
const user = em.create(User, { id, email: 'Ada@Example.com', name: 'Ada', dob, zip: '94110' });
em.assign(user, { name: 'Ada Lovelace' });

// Reading is explicit.
const dto = { email: user.email.deanon, name: user.name.deanon };
logger.info('signed up', { user: user.name.anon.value }); // tok_...

// Querying takes plain values, for queryable fields only (equality only).
await em.findOne(User, { email: 'ada@example.com' });
await em.find(User, { email: { $in: emails } });
```

Rules:

- **Read with `.deanon` / `.anon`**, never the bare property. A bare property in a string, comparison or DTO is a type error.
- **Spreading an entity drops compliant fields** (they live on the prototype). In a `toDto` mapper write `({ ...deanon(entity), ... })` — `deanon` from `@forklaunch/core/persistence` copies the entity with every compliant field revealed (and reported).
- **Write with plain values through `em.create` / `em.assign`.** Direct assignment (`user.name = 'x'`) works at runtime but is a type error; use `em.assign`.
- **`where` needs `{ queryable: true }`** on the property. It adds a `<column>_idx` column (keyed HMAC, per tenant); only `$eq`, `$ne`, `$in`, `$nin` work. `$like`, ranges and sorting on protected fields are refused: they would need the plaintext. `.unique()` on a queryable field applies to the index.
- **`anon` strategies**: `token` (default for strings; random, stored with the value), `year` (default for dates), `zip3`, `last4`, `redact` (default for numbers, json, enums, arrays).
- **Decryption is lazy, under the loading tenant**: loading an entity never decrypts. `.deanon` decrypts on first read with the key of the tenant bound when the row was loaded (the `wrapEmWithTenantContext` entity manager's tenant), or when the value was assigned. It works after the query returns, with nothing bound, so DTO mappers need no `withEncryptionContext` wrapper. Do not bind the tenant from a request argument to read a row: with a different tenant bound, `.deanon` throws `TenantMismatchError`. A row loaded with no tenant bound (a raw `orm.em.fork()`) still needs one bound at read time.
- **No encryptor, no write**: writing a compliant field without `registerEncryptor()` throws; values are never stored in plaintext.
- **Better Auth**: `@forklaunch/better-auth-mikro-orm-fork` >= 0.5.10 hands Better Auth `.deanon` values; older adapters return `{}` for `pci` account columns and break sign-in.

### Upgrading an existing app

1. `npx -y -p typescript@5 -p @forklaunch/core forklaunch-migrate-compliant-fields` rewrites bare reads to `.deanon`, entity spreads to `...deanon(entity)`, and lists `where` clauses on fields that need `{ queryable: true }`. Hand-written types that restate an entity's field types (shape entities, DTO interfaces) must use the same classification as the real entity.
2. Add `{ queryable: true }` where listed, then generate a migration (it adds `<column>_idx` columns and moves unique constraints onto them).
3. Deploy, then run `reencryptEncryptedColumns()` once: it seals existing values into the `v4` envelope (random IV, anon token) and writes the blind indexes. Until then legacy rows still read with `.deanon`, but token `.anon` throws `LegacyCiphertextError` and `where` lookups miss them.

## Route Access Levels

Every handler requires an `access` field:

```typescript
export const getUser = handlers.get(
  schemaValidator,
  '/users/:id',
  {
    name: 'Get User',
    summary: 'Get user by ID',
    access: 'protected',     // <-- REQUIRED
    params: { id: string },
    auth: {
      sessionSchema: SHARED_SESSION_SCHEMA,
      jwt: { jwksPublicKeyUrl: JWKS_PUBLIC_KEY_URL },
      allowedRoles: PLATFORM_VIEWER_ROLES,
    },
    responses: {
      200: UserSchemas.UserResponseSchema,
      404: string,
    },
  },
  async (req, res) => { ... }
);
```

### Access Level Matrix

| Level           | Auth Required | Session                 | Use Case                            |
| --------------- | ------------- | ----------------------- | ----------------------------------- |
| `public`        | No            | None                    | Health checks, docs, public APIs    |
| `authenticated` | Yes           | Basic session           | Any logged-in user                  |
| `protected`     | Yes           | Full session with roles | Role-gated endpoints                |
| `internal`      | HMAC only     | None                    | Service-to-service, CLI-to-platform |

The `access` field is type-narrowed: setting `access: 'public'` makes `auth` optional; `access: 'protected'` requires `auth` with `allowedRoles`.

## Field Encryption

PII/PHI/PCI fields are compliant fields (above); encryption happens in their
column type on flush:

- **Algorithm**: AES-256-GCM, a fresh random IV per write
- **Key derivation**: HKDF-SHA256, per tenant, from `ENCRYPTION_KEY`
- **Format**: `v4:{keyId}:{anon}:{iv}:{tag}:{ciphertext}` (legacy `v1`–`v3` still read)
- **Lookups**: a separate blind index, `bi1:{keyId}:{hmac}`, in `<column>_idx` for queryable fields
- **Triggered automatically** on flush — no manual encryption needed; decryption happens on `.deanon`
- **Blocks `nativeInsert`** to prevent bypassing encryption

Configuration:

```typescript
// In registrations.ts
EncryptionService: {
  lifetime: Lifetime.Singleton,
  type: EncryptionService,
  factory: ({ ENCRYPTION_KEY }) => new EncryptionService(ENCRYPTION_KEY),
},
```

### Reclassifying an existing field (MUST migrate existing data)

Changing a field's classification (e.g. `.compliance("none")` →
`.compliance("pii")`) or otherwise enabling encryption on it only affects rows
written **after** the change — rows already in the database stay plaintext, and
reads through `EncryptedType` will either return them as-is or fail to decrypt.

**MUST**: ship a data migration in the same change that rewrites existing rows
through the same encryption path the entity now uses (`FieldEncryptor` /
`EncryptionService`, under the correct per-tenant context — see the symmetry
rule below). The migration must be idempotent: a `v1:`/`v2:` prefix alone is
not proof a value is already (validly) encrypted — a malformed or
wrong-tenant-key value can carry the same prefix. Under the correct tenant
context, attempt `FieldEncryptor.decrypt`/`EncryptionService` decryption first;
skip the row only if that decryption authenticates and parses successfully,
and encrypt it (even if prefixed) if decryption fails. Cover this with tests
for plaintext values, well-formed `v1:`/`v2:` values, and malformed values
carrying either prefix. A schema-only migration that alters the column but
leaves old plaintext values in place is not acceptable.

## Tenant Isolation

### Every row has exactly one tenant

An encrypted column is written under one tenant's key (HKDF of the master key
and the tenant id) and decrypts only under that key. A WHERE clause on an
encrypted column is encrypted under the *current* tenant, so a lookup under the
wrong tenant does not throw — it silently matches nothing. Two consequences:

1. **Every entity has a declared canonical tenant**, and every reader and
   writer binds it. The three shapes:

   | Row belongs to | Tenant id | Example |
   |---|---|---|
   | an organization | the row's `organizationId` (or the party it names) | `Application`, `Subscription` (`partyId`), `OrganizationPaymentStatus` |
   | a user | the user's id | per-user identity rows |
   | the platform | `PLATFORM_TENANT_ID` (`'_internal'`, from `@forklaunch-platform/core`) | `Plan`, `Trial`, `PlatformSharedSubstrate`, the Stripe event log |

   Write the table for your module down (billing's is
   `docs/billing-tenant-keys.md`) and make the migration that moves legacy
   rows to it (`runReencryptMigration` with a `canonicalTenantFor`).

2. **The empty tenant `''` is not a tenant.** It is what a forgotten binding
   looks like. Rows written under it are unreadable from anywhere a real tenant
   is bound, and a manager bound to it cannot open any tenant's rows.
   `assertTenantId(id, what)` refuses `''` and `undefined`; use it at every
   boundary where a tenant id arrives from outside. The 2026-09-22 outage
   (every organization read as the free plan) was one service reading plan rows
   under an organization's key while they lived under `''`.

**Identifiers are not secrets.** A Stripe id, an internal user id, a foreign
key: `compliance('none')`. Encrypting an identifier means no row can be found
by it until its tenant is already known, which is exactly the situation where
you do not know the tenant yet — and it is why billing's webhook handlers ran
unbound for a year. Classify what is actually personal or cardholder data.

### EntityMgr Factory Pattern

Two different things have to be bound before a tenant-scoped read is safe, and
they are easy to confuse:

| | what it does | what it does NOT do |
|---|---|---|
| `setFilterParams('tenant', …)` | filters **which rows** a query returns | anything to encryption |
| `wrapEmWithTenantContext(em, tenantId)` | filter params **plus** the encryption key context, plus a proxy that keeps it alive across the connection pool | — |

`setFilterParams` alone is the single most damaging mistake in this whole
system, because it *looks* correct. Rows come back correctly scoped, so the
service appears tenant-aware and every test that does not read an encrypted
column passes. Encrypted columns keep deriving the **no-tenant** key, and the
failure only appears once a real tenant id exists — in production. Three
endpoints (sign-up, onboarding `/me`, an invitation lookup) went down in one
week from exactly this, in services whose factories had drifted this way.

**Always use the helper. In registrations.ts:**

```typescript
import { wrapEmWithTenantContext } from '@forklaunch/core/persistence';

EntityMgr: {
  lifetime: Lifetime.Scoped,
  type: EntityManager,
  factory: (
    { Orm },
    context?: { entityManagerOptions?: ForkOptions; tenantId?: string }
  ) =>
    wrapEmWithTenantContext(
      Orm.em.fork(context?.entityManagerOptions),
      context?.tenantId
    )
},
```

**Never this:**

```typescript
// WRONG. Rows are filtered; encrypted columns still use the no-tenant key.
const em = Orm.em.fork(context?.entityManagerOptions);
if (context?.tenantId) {
  em.setFilterParams('tenant', { tenantId: context.tenantId });
}
return em;
```

`forklaunch compliance audit` flags this as `tenant-context-half-wired`.

### Locate first, bind second

When all you have is an id, you do not know the tenant yet — and you must not
hydrate the row to find out, because hydration decrypts. The pattern, from
`@forklaunch-platform/core`:

```typescript
import { locatorEm, locateThenBind, assertTenantId } from '@forklaunch-platform/core';

// 1. Locate through plaintext columns only. `fields` keeps MikroORM from
//    hydrating (and so decrypting) anything else.
const owner = await locatorEm(emFactory).findOne(
  InvitationEntity,
  { id: invitationId },
  { fields: ['id', 'organizationId'] }
);
if (!owner) return null;

// 2. Bind to what the row says, then hydrate.
const em = emFactory({ context: { tenantId: assertTenantId(owner.organizationId, 'invitation') } });
const invitation = await em.findOne(InvitationEntity, { id: invitationId });
```

`locateThenBind(emFactory, what, locate, tenantOf, load)` packages the three
steps. `locatorEm` is the **only** sanctioned way to get an unbound manager, and
every read through it passes `fields` naming no encrypted column. A bare
`emFactory()` anywhere else is a forgotten binding; the audit fails on it.

Billing's `locateSubscription` / `SUBSCRIPTION_LOCATOR_FIELDS` and its webhook
controller are the worked example: Stripe ids are plaintext, the row is found
by them, and the manager is bound to the row's party before anything encrypted
is touched.

### Two tenants need two entity managers

A service that reads an organization's subscription **and** the platform's
plan cannot do it with one manager: a manager holds exactly one key. And a
scoped `resolve('EntityMgr', { tenantId })` inside a factory hands back the
instance the scope already holds — whatever tenant it was bound to — so asking
twice gets the first one's key both times (that was #867). Give such services
a per-tenant factory forked from the ORM:

```typescript
// registrations.ts
const tenantEmFactoryFrom =
  (orm: { em: EntityManager }, forkOptions?: ForkOptions): TenantEntityManagerFactory =>
  (tenantId) =>
    wrapEmWithTenantContext(orm.em.fork(forkOptions), assertTenantId(tenantId, 'entity manager'));

FeatureFlagService: {
  lifetime: Lifetime.Scoped,
  type: FeatureFlagService,
  factory: ({ Orm, BillingCacheService }, context?: { entityManagerOptions?: ForkOptions }) =>
    new FeatureFlagService(tenantEmFactoryFrom(Orm, context?.entityManagerOptions), BillingCacheService)
}

// the service
private findPlan(productId: string) {
  return this.emFor(PLATFORM_TENANT_ID).findOne(PlanEntity, { externalId: productId });
}
private findActiveSubscription(organizationId: string) {
  return this.emFor(organizationId).findOne(SubscriptionEntity, { partyId: organizationId, active: true });
}
```

### `fork()` drops the encryption context

`wrapEmWithTenantContext` returns a **proxy**. Forking off it — directly, or via
`getSuperAdminContext(em)`, which is `em.fork()` with the tenant filter disabled
— produces a plain EntityManager that no longer carries the tenant, because the
proxy is what was carrying it. (`persist(...).flush()` and other fluent chains
stay bound since core 1.6.6; forks do not.)

```typescript
// WRONG: the fork drops the tenant, so encrypted columns decrypt with '' and throw.
const admins = await getSuperAdminContext(em).find(UserEntity, { … });
```

Decide what you actually need:

- **Cross-tenant rows, one known key** — the common case. Disable the row filter
  but re-bind the tenant you already know:

  ```typescript
  const crossTenantEm = wrapEmWithTenantContext(
    getSuperAdminContext(em),
    organizationId
  );
  ```

- **Genuinely cross-tenant encrypted data** — there is no single key that
  decrypts rows belonging to different tenants, so this is not a thing you can
  do in one query. Locate the rows through plaintext columns (`fields`), group
  them by tenant, and read each group under its own manager — billing's
  `listSubscriptions` does exactly this.

**In controllers** — create the tenant-scoped EM via DI context:

```typescript
// Authenticated handlers (have req.session)
const em = emFactory({ context: { tenantId: req.session.organizationId } });
// Platform-owned rows
const planEm = emFactory({ context: { tenantId: PLATFORM_TENANT_ID } });
```

Bind the tenant of the **row being touched**, not the caller's: the admin
"promote organization" endpoint once bound `req.session.organizationId` for a
subscription belonging to `req.params.organizationId`, and every promotion by
an operator of another organization wrote the row under the wrong key.

**In internal HMAC handlers (NO session)** — there is no JWT, so nothing binds
a tenant for you. Locate first, bind second, as above; the platform-management
helpers in `domain/utils/tenant-em.util.ts` (`getApplicationScopedEm`,
`getDeploymentScopedEm`, …) do this per entity.

**Services from another module's tables** — a module's ORM discovers its own
entities only. Billing cannot `findOne(OrganizationEntity)`; it crashes with
`Cannot read properties of undefined (reading 'filter')`. Cross-module data
goes through that module's internal (HMAC) endpoint.

### The audit gate

`forklaunch compliance audit-tenancy` checks all of this statically and runs
in CI. Rules, manifest settings and the allow comment are under
[Static Check](#static-check-forklaunch-compliance-audit-tenancy) below. The
forklaunch-platform repository runs it with `--strict` (warnings fail too),
on the CLI version it pins.

### Decrypt-Safe Lookup Pattern

When the tenant is not known yet, never hydrate an encrypted entity just to
learn who owns it. This is the failure mode that causes errors like:

- `Failed to decrypt encrypted column value`
- `ciphertext is corrupted or the wrong key was used`

Typical bad pattern:

```typescript
// Wrong: invitation.email / invitation.token may decrypt before authorization
const invitation = await em.findOne(InvitationEntity, { id: invitationId });
```

Preferred pattern:

```typescript
const owner = await locatorEm(emFactory).findOne(
  InvitationEntity,
  { id: invitationId },
  { fields: ['id', 'organizationId'] }
);
if (!owner) return null;

const scopedEm = emFactory({
  context: { tenantId: assertTenantId(owner.organizationId, 'invitation') }
});
const invitation = await scopedEm.findOne(InvitationEntity, { id: invitationId });
```

(Raw SQL through `em.getConnection().execute` works too and is what the
sweep migrations use; `fields` is the same idea without leaving the ORM.)

Apply the same rule to `UserEntity`, `OrganizationEntity`, GitHub
installation-like records, and any other entity that mixes:

- unencrypted ownership columns (`organization_id`, `application_id`)
- encrypted payload columns (`email`, `token`, `accountLogin`, etc.)

If the read is only needed for authorization or routing, prefer raw FK lookup or
lookup-hash columns over entity hydration.

If in doubt, scope it.

### Static Check: `forklaunch compliance audit-tenancy`

`forklaunch compliance audit-tenancy` reads the app's production TypeScript
(not `*.test.ts`/`*.spec.ts`, `__test__/`, `test/`, `tests/`, migrations or
seeders) and Rust ([Rust services](#rust-services) below), and reports code
that reaches rows under the wrong tenant. Errors exit 1; warnings exit 1 only
with `--strict`. Run it in CI.

Encryption-binding rules (fixed severity):

| Rule | Severity | Finds |
| --- | --- | --- |
| `empty-tenant` | error | the empty tenant `''` bound on purpose |
| `unbound-resolve` | error | an entity-manager-backed service resolved with no `tenantId` |
| `super-admin-read` | warning | `getSuperAdminContext(em)` not re-bound on the same statement |
| `unbound-fork` | warning | `em.fork()` of a bound manager, not re-wrapped |

Data-access rules (configurable). An entity is tenant-scoped when it declares
the tenant column (`organizationId`, or the relation `organization`, or what
`setupTenantFilter(orm, { column })` names), directly or through a spread of a
shared properties object:

| Rule | Finds |
| --- | --- |
| `unbound-orm-access` | a tenant-scoped entity queried or written through `orm.em` or `orm.em.fork()` with no tenant bound (no `wrapEmWithTenantContext`, no `setFilterParams('tenant', { tenantId })`) |
| `tenant-filter-off` | `filters: false`, `filters: { tenant: false }` (also via a constant or spread) or a `filters` value it cannot read, on a tenant-scoped query; `setFilterParams('tenant', {})`; `addFilter({ name: 'tenant' })`; a query builder on a tenant-scoped entity that neither calls `applyFilters()` nor names the tenant column |
| `raw-sql` | in a project that declares tenant-scoped entities: `execute`/`raw` on a manager or connection, or `getKysely()`/`getKnex()`, whose statement is not visibly tenant-bound (see below) |
| `blank-tenant-write` | `create`/`insert`/`upsert` of a tenant-scoped entity with the tenant `''`, `null`/`undefined` (unless the column is `.nullable()`), or with no tenant key at all in a literal object with no spread; `row.organizationId = ''` |
| `unbound-orm-handoff` | `orm.em` or an unbound `orm.em.fork()` passed to a function or constructor, or returned: the query happens where this check does not follow |

A raw statement is **visibly tenant-bound** when its text is a literal (string,
template, concatenation, or a constant declared in the project) and it compares
the tenant column (`organization_id` or `organizationId`) to a bound parameter
(`= ?`, `= $1`, `= :name`, `= ${…}`, `= any(?)`, `in (?`), or inserts into a
column list that names it, or touches no table (`select 1`), or names only
tables of entities that are not tenant-scoped. A builder from `getKysely()` /
`getKnex()` passes when the same statement has `where('organization_id', …)`.

Severities live in `.forklaunch/manifest.toml`; each is `"error"`, `"warn"` or
`"off"`, and a rule with no key takes the CLI default (`warn`).

**New apps fail CI on these findings.** `forklaunch init application` writes
`"error"` for all five data-access rules, and the generated
`.github/workflows/ci.yml` installs the CLI version the manifest pins
(`cli_version`, from the `cli-v<version>` GitHub release) and runs
`forklaunch compliance audit-tenancy` before anything is installed: first in
the Rust job when the app has Rust, else in the TypeScript job. Any
code that can reach another organization's rows fails the build unless it
carries an allow comment with its reason (below):

```toml
[compliance.tenancy]
block = true
unbound-orm-access = "error"
unbound-orm-handoff = "error"
tenant-filter-off = "error"
raw-sql = "error"
blank-tenant-write = "error"
```

Blocking is configurable per app, in the manifest (the CLI reads it, so local
runs and CI agree):

- **One rule:** set it to `"warn"` (printed, does not fail CI) or `"off"` (not
  reported), e.g. `raw-sql = "warn"`.
- **The whole check:** set `block = false`. Every error, from every rule
  including `empty-tenant` and `unbound-resolve`, is reported as a warning
  and the run exits 0 (unless `--strict`). Per-rule settings stay as written,
  so setting `block = true` again restores them:

  ```toml
  [compliance.tenancy]
  block = false
  ```

  A missing `block` key means `true`.

Prefer not to lower a rule to make CI pass: fix the query (bind the tenant),
or, for a deliberate crossing, add the allow comment so the reason is reviewed
with the code.

Apps created before this have no `[compliance.tenancy]` section, so every
rule stays at `warn` and their CI gets no audit step. To opt in, add the
section above; the next `forklaunch sync` adds the step to an unmodified
`ci.yml` (a customized one is kept, so add the two steps by hand).
`init application --language rust` writes the same section from this release
on.

The CI step does not pass `--strict`, so the warning-only rules
(`super-admin-read`, `unbound-fork`) report without failing. `--strict` still
turns every warning into a failure.

Not flagged: `getSuperAdminContext(em)` and helpers named for it
(`*SuperAdmin*`) — the declared cross-tenant path, reported by
`super-admin-read` instead; migrations, seeders and tests.

A deliberate crossing — a locator read by primary key, a retention sweep, a
user erasure across organizations — carries a reason on the line above the
statement:

```typescript
// forklaunch-tenancy: allow ids are global; reads only whether one is taken
const taken = await em.count(Encounter, { id }, { filters: false });
```

To adopt the check on an existing app without fixing everything first,
`--write-baseline` records today's findings in
`.forklaunch/tenancy-baseline.json`; only new findings fail from then on.

What it cannot see: a manager whose binding happens in another file (a
parameter or injected manager is taken to be the request's bound one), a
statement or `filters` value built at run time somewhere else, and anything
reached through `any`. It reads syntax, not types.

#### Rust services

A Rust service fences tenants in PostgreSQL: forced row-level security on every
table with a `tenant_id` column, and `begin_tenant_transaction(&pool, &context)`
setting `forklaunch.tenant_id` for one transaction. A crate under the modules
directory is scanned with `syn`, with its `.sql` files; tenant tables are the
ones those files create with `tenant_id`. Same rule ids, manifest keys, allow
comment (`//` in Rust, `--` in SQL) and baseline:

| Rule | Finds in Rust |
| --- | --- |
| `unbound-orm-access` | a sqlx query (`query`, `query_as`, `query_scalar`, `raw_sql`, the `query!` macros, `executor.execute("…")`) on a tenant table run on the pool, or on `pool.begin()` / `pool.acquire()` |
| `unbound-orm-handoff` | a `pool.begin()` / `pool.acquire()` transaction or connection passed to another function (sqlx's migrator excepted) |
| `tenant-filter-off` | SQL that sets `row_security = off` or sets, resets or `set_config`s `forklaunch.tenant_id`; a migration that leaves a tenant table without ENABLE + FORCE row-level security and a `forklaunch.tenant_id` policy (or opens it with another policy), and `BYPASSRLS` |
| `raw-sql` | a statement on a tenant table with no `tenant_id = $n` (or `$n = tenant_id`, `= ANY($n)`, `= current_setting('forklaunch.tenant_id', …)`); SQL it cannot read (a parameter, a value from another function) in a service that owns tenant tables |
| `blank-tenant-write` | an `INSERT` into a tenant table without `tenant_id`, or with `''`/`NULL`, or `.bind("")` / `String::new()` in its place; a struct literal with a blank `tenant_id` |

SQL is read through string constants, `let` bindings, `format!` templates,
literals in every arm of an `if`/`match`, and `AssertSqlSafe(…)`. A
transaction, connection or `Executor` received as a parameter is taken to be
bound. `#[cfg(test)]` code, `tests/`, `__test__/`, `benches/`, `examples/` and
`target/` are skipped.

### Tenant-Encrypted IAM/Auth Surface Pattern

IAM is the easiest place to accidentally hydrate encrypted PII too early:
login, invite, resend, `/me`, organization switching, and internal HMAC
endpoints all start with only a user ID, email, token, or invitation ID. In
these flows, treat encrypted entities as **two-phase loads**:

1. Resolve ownership using only unencrypted columns or lookup hashes.
2. Create an EM with the resolved tenant context.
3. Hydrate encrypted entities only inside that tenant context, or return a
   narrow raw snapshot if hydration is not needed.

Do not do this:

```typescript
// Wrong: hydration decrypts email/token/name before tenant context is known.
const user = await em.findOne(UserEntity, { id: userId }, {
  populate: ['organization', 'roles', 'roles.permissions']
});
const invitation = await em.findOne(InvitationEntity, { email });
```

Do this instead:

```typescript
// 1. Raw ownership lookup: select only unencrypted FK/status columns.
const rows = (await em.getConnection().execute(
  `
    select organization_id as "organizationId"
    from "user"
    where id = ?
    limit 1
  `,
  [userId]
)) as Array<{ organizationId: string | null }>;

const organizationId = rows[0]?.organizationId;
if (!organizationId) return null;

// 2. Scope both tenant filter and encryption context before hydration.
const scopedEm = emFactory({ context: { tenantId: organizationId } });
const user = await withEncryptionContext(organizationId, () =>
  scopedEm.findOne(UserEntity, { id: userId })
);
```

For lookup by encrypted value (`email`, `token`, account login, invite token),
do **not** query the encrypted column. Store and query a parallel
`.compliance('none')` lookup column, usually a normalized hash:

```typescript
const normalizedEmail = normalizeInvitationEmail(email);
const rows = await em.getConnection().execute(
  `
    select id, organization_id as "organizationId"
    from "invitation"
    where email_lookup_hash = ?
      and organization_id = ?
      and status in (?, ?)
  `,
  [
    invitationEmailLookupHash(normalizedEmail),
    organizationId,
    InvitationStatus.PENDING,
    InvitationStatus.ACCEPTED
  ]
);
```

When implementing `/me`, JWT payload construction, organization switching, or
other auth-surface reads, prefer helper functions that return a narrow snapshot
or authorization surface (`roles`, `permissions`, `organizationId`) without
hydrating unrelated encrypted fields. In IAM, that means using helpers like:

- `resolveUserOrganizationIdById` for raw user → organization lookup
- `findUserByIdWithTenantContext` when full user hydration is required
- `getUserAuthorizationSurfaceWithTenantContext` for roles/permissions
- `findOrganizationByIdWithTenantContext` for encrypted organization fields

Behavior flags must not depend solely on legacy encrypted or metadata state. For
example, invited-user onboarding should derive `wasInvited` from multiple
non-PII signals:

- `user.metadata.wasInvited === true`
- active `OrganizationUser.invitedBy`
- pending/accepted `Invitation` matched by `email_lookup_hash` + organization

This prevents legacy users and accepted invites from being treated as brand-new
organizations just because one metadata write was missed.

For legacy mixed-encryption data, repair in a dedicated helper or migration:
try explicit candidate tenant contexts (`organizationId`, legacy `''`) with
`FieldEncryptor`, then rewrite under the canonical tenant context. Do not
scatter "try any key and continue" logic through controllers, and never return
raw `v1:`/`v2:` ciphertext to clients as a fallback.

**Symmetry rule for encryption**: Whatever tenant ID was used at write time
must be used at read time. Asymmetric tenants → silent decryption failure →
ciphertext returned as-is → corrupted data downstream. This applies to:

- DB columns (`EncryptedType` via `getCurrentTenantId()`)
- Redis cache values (`TtlCache` `compliance` arg)
- S3 object bodies (`ObjectStore` `compliance` arg)

### Raw SQL (Kysely) bypasses `EncryptedType`

`EncryptedType.convertToJSValue` is wired up by MikroORM's entity hydration
pipeline. **It does not run when you reach past MikroORM to query via raw
SQL** — e.g. `(em as unknown as SqlEntityManager).getKysely<Database>()`.
A Kysely query that selects a `.compliance('pii' | 'phi' | 'pci')` column
returns the raw `v2:` ciphertext straight through to the caller, and the
failure is completely silent: the frontend will render `v2:<iv>:<tag>:…`
instead of the plaintext.

The same bypass applies to **WHERE clauses**: `LOWER(email) = 'alice@x.com'`
compares the plaintext to ciphertext, never matches, and silently returns
zero rows. This quietly breaks rate-limiting, duplicate checks, search, etc.
built against encrypted columns.

**Rule**: anywhere you call `.getKysely()` and touch an encrypted column,
either:

1. **Decrypt after SELECT** — apply a helper to each PII column in the
   row-mapping step:

   ```typescript
   // services/internal/kyselyEncryption.ts
   import { FieldEncryptor } from '@forklaunch/core/persistence';

   const encryptor = new FieldEncryptor(
     process.env.ENCRYPTION_KEY
   );

   export function decryptEncryptedColumn(
     value: string | null | undefined,
     tenantId: string
   ): string | null {
     if (value == null) return null;
     if (!/^v[12]:/.test(value)) return value;
     try { return encryptor.decrypt(value, tenantId); }
     catch { return value; }
   }

   // In the service: always thread the request's tenant ID through —
   // ciphertext was produced under HKDF(masterKey, info=tenantId), so reads
   // must use the same tenantId or decryption silently no-ops.
   const tenantId = req.session.organizationId;
   const rows = await db.selectFrom('policies').select([...]).execute();
   return rows.map(r => ({
     ...r,
     namedInsured: decryptEncryptedColumn(r.named_insured, tenantId),
     insuredPropertyAddress: decryptEncryptedColumn(r.insured_property_address, tenantId),
   }));
   ```

2. **Encrypt before WHERE** — for equality lookups (`FieldEncryptor` uses a
   deterministic IV, so same plaintext → same ciphertext):

   ```typescript
   const tenantId = req.session.organizationId;
   const encEmail = encryptor.encrypt(email, tenantId);
   db.selectFrom('external_analysis_requests')
     .where('email', '=', encEmail)
     .select(...)
   ```

3. **Don't filter on encrypted columns with `ILIKE` / `LIKE` / `LOWER()`** —
   ciphertext is opaque. If you need partial-match search or case-insensitive
   equality, store a parallel `.compliance('none')` token (hashed prefix,
   domain extract, canonical lowercased copy) alongside the encrypted column
   and query that instead. Backfill the token in a migration.

**Tenant ID must match writes.** The helper above takes `tenantId` as a
required parameter — never default it to `''`. Ciphertext is produced under
HKDF(masterKey, info=tenantId); reading with the wrong (or empty) tenant
silently fails the AES-GCM auth-tag check, the `catch` branch returns the
raw ciphertext, and the caller hands PII-shaped strings back to the client.
Always thread the request's `organizationId` through to every
`decryptEncryptedColumn` and `encryptor.encrypt` call in the same code path
that the EM-scoped writes used.

The framework cannot statically detect Kysely access to encrypted columns —
this is a manual-vigilance rule. When adding `.compliance('pii')` to a
field, grep for `.getKysely()` and `selectFrom('<table>')` to find call
sites that need updating.

**In service DI factories** — services receive plain `EntityManager`:

```typescript
MyService: {
  factory: ({ EntityMgr, OtelCollector }) =>
    new MyService(EntityMgr, OtelCollector)
},
```

**Services receive plain `EntityManager`** — no factories, no tenant awareness. The tenant context is set on the EM by the DI framework when `scopedResolver` is called with `{ context: { tenantId } }`. For service methods that need a tenant-scoped EM passed from the controller, take it as a method parameter.

**In server.ts** — register the tenant filter at bootstrap:

```typescript
import { setupTenantFilter } from "@forklaunch/core/persistence";
const orm = ci.resolve(tokens.Orm);
setupTenantFilter(orm);
```

**In seeders:**

In seeders, write `organizationId` directly into each entity. The tenant filter is only registered in `server.ts` and does not run during seeding. Do NOT call `em.setFilterParams('tenant', ...)` in seeder contexts.

### MikroORM Global Filter

The `setupTenantFilter(orm)` call registers a global filter that adds `WHERE organizationId = :tenantId` to all queries on entities that have an `organizationId` property. The filter is set per-request via `em.setFilterParams('tenant', { tenantId })`.

To bypass for super-admin operations:

```typescript
import { getSuperAdminContext } from "@forklaunch/core/persistence";
const em = getSuperAdminContext(baseEm);
```

### PostgreSQL RLS (optional, configurable)

```typescript
// At bootstrap after setupTenantFilter:
import { setupRls } from "@forklaunch/core/persistence";
setupRls(orm); // Sets SET LOCAL app.tenant_id per transaction
```

Opt out by passing `{ enabled: false }` to `setupRls`.

## Data Retention (Framework)

Declare a retention policy on any compliance entity:

```typescript
export const Account = defineComplianceEntity({
  name: 'Account',
  retention: {
    duration: RetentionDuration.years(7), // ISO 8601 → 'P7Y'
    action: 'anonymize'                    // or 'delete'
  },
  properties: { ... },
});
```

### Counting from another date (`from`)

By default the duration counts from `createdAt`. For data that must be kept
while it is in use (accounts, second factors, memberships), count from a
lifecycle date instead with `from`:

```typescript
export const User = defineComplianceEntity({
  name: 'User',
  // Kept while the account is open; deleted 30 days after it is closed.
  retention: {
    duration: RetentionDuration.days(30),
    action: 'delete',
    from: 'deletedAt'
  },
  properties: {
    ...sqlBaseProperties,
    email: fp.string().unique().compliance('pii'),
    deletedAt: fp.datetime().nullable().compliance('none')
  }
});
```

- A row whose `from` date is **null is never due**: open accounts are never
  deleted or anonymized, however old they are.
- `from` must name a date property of the entity (a typo is a type error),
  classified `compliance('none')` (encrypted values can't be compared with a
  cutoff), and not a relation. These are checked at boot.
- Close an account by setting `deletedAt` (or your own `closedAt` /
  `lastActiveAt`); the scheduled retention job removes it once the duration
  has passed. Deleting the row immediately still works too.
- `RetentionService` filters on `from IS NOT NULL AND from < now - duration`
  and processes oldest-`from` first. `createdAt` policies are unchanged.
- Rust (`framework-rs`): `RetentionPolicy::counting_from::<T>(cutoff, action,
  "deleted_at")`, same NULL-is-never-due rule; the Postgres adapter selects on
  that column.

### Duration Helpers

- `RetentionDuration.years(3)` → `'P3Y'`
- `RetentionDuration.months(6)` → `'P6M'`
- `RetentionDuration.days(90)` → `'P90D'`

Minimum duration is 1 day. Invalid or sub-day durations are rejected at boot.

### Actions

- `'delete'` — hard-deletes expired records
- `'anonymize'` — nulls PII/PHI/PCI fields, keeps 'none' fields, sets `retentionAnonymizedAt`

### Enforcement

`RetentionService` runs as a daily scheduled ECS RunTask via `scripts/enforce-retention.ts`:

- Batches of 1000 with fresh EM per batch
- Calendar-aware cutoff computation (handles leap years, month-ends)
- Idempotent — skips already-anonymized records
- Checks field nullability before anonymizing — skips non-nullable PII fields with warning
- Per-entity error isolation
- Dry-run mode: `pnpm retention:enforce -- --dry-run`
- Registered in DI as Singleton: `new RetentionService(Orm, OtelCollector)`

### Audit

Entities with PII but no retention policy are flagged as medium-severity findings in the CLI audit and platform risk scoring. A policy with `from` counts as a declared policy (the audit's JSON reports it as `retention: { duration, action, from }`).

## CLI Audit Command

Generate a compliance audit report:

```bash
# Local-only (pretty terminal output)
forklaunch compliance audit

# Upload to platform for risk scoring, data flow diagrams, and DPIA
forklaunch compliance audit -e production

# Save to file
forklaunch compliance audit -e production -o report.json

# Selective output
forklaunch compliance audit -e staging --risk-score
forklaunch compliance audit -e staging --data-flow
forklaunch compliance audit -e staging --dpia

# Raw JSON
forklaunch compliance audit --json
```

### Requirements for Platform Upload

1. `platform_application_id` must be set in `manifest.toml`
2. `FORKLAUNCH_HMAC_SECRET` environment variable must be set
3. `--environment` / `-e` flag must specify the target environment

### What the Audit Collects

- **Entities**: Field names, compliance classifications, encryption status (from `manifest.toml [compliance]` section)
- **Routes**: Paths, methods, access levels (from OpenAPI specs)
- **Secrets**: Declared secret names and count
- **Data residency**: Allowed deployment regions

### Platform Processing

When uploaded, the platform computes:

- **Risk score** (0-100, normalized over total items)
- **Findings** (severity: critical/high/medium/low with point values)
- **PCI Data Flow Diagram** (Mermaid format)
- **DPIA** (GDPR Data Protection Impact Assessment with data inventory, mitigations, cross-border analysis)

## Compliance Documents (`forklaunch compliance docs`)

The Document Center writes audit documents (SOC 2, HIPAA, ISO 27001, GDPR,
PCI DSS) from the platform's records of the organization's apps: data-flow and
data inventory, infrastructure controls and gaps, subprocessors, change log,
secure development policy, onboarding and offboarding, backup and disaster
recovery, encryption and key management, logging and monitoring, network
security, GDPR records of processing, and a privacy facts sheet (the facts a
privacy policy must state, not the policy itself). Anything the platform
cannot prove is left as `[Needs input: ...]` for a person to answer. People
and HR policies (code of conduct, training, acceptable use) are left to the
organization's compliance tool.

Two kinds of document:

- **Company-wide** (policies, subprocessors): one per organization. `generate`
  adds a version to it.
- **Per system** (data flow, infrastructure controls, change log): each copy
  covers its own set of applications. `generate` makes a new copy; the default
  scope is the apps that declare a compliance framework.

```bash
forklaunch compliance docs list [--app <applicationId>] [--json]
forklaunch compliance docs generate <type> [--apps id1,id2] [--title "Hospital review"] [--json]
forklaunch compliance docs regenerate <documentId>... [--json]
forklaunch compliance docs regenerate --all            # every document configuration
forklaunch compliance docs regenerate <documentId> --apps id1,id2   # change a system copy's scope
forklaunch compliance docs show <documentId>           # newest markdown to stdout
forklaunch compliance docs save <documentId> --file doc.md [--base-version N] [--note "..."]
forklaunch compliance docs download <documentId>... [--approved] [--format md|pdf|both] [-o dir]
forklaunch compliance docs download --all [--include approved|latest] [--format md|pdf|both] [--app <applicationId>] [-o file.zip]
forklaunch compliance docs push <documentId>... [--json]   # approved version to Oneleet
forklaunch compliance docs push --all                     # every approved document
forklaunch compliance docs delete <documentId>...         # only documents never approved
```

`push` sends a document's approved version (as a PDF) to the organization's
Oneleet workspace, attached to each Oneleet control that document type is
evidence for, or to the evidence library when the workspace has none of them.
Drafts are refused. Oneleet is connected once in the dashboard (Compliance,
then Documents) with a service key that has the `WRITE_EVIDENCE` scope; the key
is stored encrypted and never returned. A 409 means Oneleet is not connected
or the document has no approved version.

What the documents read from code comes with each release: `release create`
attaches the field inventory (regulated fields per entity, their service and
retention rule) and a storage scan (every `TtlCache` / `ObjectStore` write:
key prefix, TTL, and whether a tenant context encrypts it per tenant). An
entity with regulated fields and no `retention` is reported as "kept until
deleted", so declaring `retention: { duration, action }` on the entity is what
changes the Data Retention Schedule.

Diagrams are ```architecture blocks: JSON with `layout` (`boundaries` for a
system's data flow, `layers` for a simple stack, `flow` for a process),
`boundary` (the cloud network's label, boundaries only), `nodes` (`id`, `label`, `kind`: client, gateway, service,
worker with `parent`, database, cache, objectstore, queue, search, integration,
step, decision, end; optional `detail`) and `edges` (`from`, `to`, optional
`label`, and `tone`: `restricted` for health or payment data, `personal` for
personal data). Service-to-service edges are drawn as API calls. The dashboard
and the PDFs draw them with the same renderer. Edit the
JSON, never an image; regenerating rebuilds them from platform records.
```mermaid blocks also render, for diagrams people add by hand.

Agent workflow for filling in documents (answer once, every document updates):

```bash
forklaunch compliance docs inputs --json          # every open question: key, question, suggestion, documents asking it
forklaunch compliance docs answer owner-name-and-role="Ada Diaz, CTO" review-cadence-for-example-every-quarter="Every quarter"
forklaunch compliance docs answer --file answers.json   # { "key": "answer", ... }; - reads stdin
```

1. `docs inputs --json`. Each entry has a `key`, the `question`, the documents
   that ask it, and sometimes a `suggestion` (what the platform already knows,
   such as the organization's admins). A suggestion is a hint, not an answer.
2. Answer only from what the user told you or the repository proves (CI
   workflow files for required checks, branch protection settings, a
   CODEOWNERS file, IaC for backup retention). Ask the user for the rest in
   one batch; do not guess people, dates, targets or cadences.
3. `docs answer key=value ...`. Answers are saved for the organization, written
   into every document that asks that question (a new version, earlier edits
   kept), and filled in automatically whenever a document is regenerated.
   An empty value forgets a saved answer.
4. For wording changes beyond an answer: `docs show <id> > doc.md`, edit,
   `docs save <id> --file doc.md --note "what changed"` (409 = someone saved
   since you read it; show again and re-apply).
5. Tell the user what is still open. **Do not approve**: approval is a named
   person's sign-off in the dashboard (Compliance, then Documents), and the CLI
   has no approve command on purpose.

Never write that an app "is compliant" or "certified"; documents describe
controls and auditors decide. After infrastructure or integration changes,
`docs regenerate --all` refreshes every document from current records (new
versions; earlier ones stay in history).

## Portal Compliance Page

The compliance reports page is at `/dashboard/applications/:id/compliance`:

- Environment selector
- Risk score overview (score, level, findings count)
- Findings table (sorted by severity)
- Data Flow tab (Mermaid diagram for PCI fields)
- DPIA tab (data inventory, risk assessment, active mitigations, cross-border transfers)
- History tab (previous reports with scores)

Requires the `COMPLIANCE` feature flag (gated by billing plan).

## GDPR Erasure and Export

### ComplianceDataService (Framework)

Every service with a database gets a `ComplianceDataService` that walks all compliance-registered entities and erases or exports PII data for a user:

```typescript
// In registrations.ts
ComplianceDataService: {
  lifetime: Lifetime.Singleton,
  type: ComplianceDataService,
  factory: ({ Orm, OtelCollector }) =>
    new ComplianceDataService(Orm, OtelCollector, {
      // Optional: override userIdField per entity
      User: 'id',              // User entity links via primary key
      Subscription: 'partyId', // billing uses partyId
    })
},
```

### userIdField Resolution

When no override is specified for an entity, the service **optimistically searches** the entity's properties for common user-linking field names in order:

1. **Constructor override** — `{ Subscription: 'partyId' }` — exact, skips search
2. **Entity declaration** — `defineComplianceEntity({ userIdField: 'id' })` — exact
3. **Optimistic search** — tries: `userId`, `user`, `id`, `partyId`, `customerId`, `ownerId`, `createdBy`, `email` — first match wins
4. **Skip** — no candidate found, entity is skipped with a warning

If you pass overrides in the constructor, those entities use the exact field. Entities NOT in the overrides map still fall through to optimistic search.

### Per-Service Compliance Endpoints

Every service with a database gets HMAC-authenticated compliance endpoints:

```typescript
DELETE /compliance/erase/:userId  // erases PII from this service's entities
GET    /compliance/export/:userId // exports PII from this service's entities
```

These are auto-generated by the CLI template. Each service handles only its own entities — no cross-service coupling.

### Client-SDK Fan-Out

The `client-sdk` provides `createComplianceClient` that fans out to all services in parallel:

```typescript
import { createComplianceClient } from "@myapp/client-sdk";

const compliance = createComplianceClient({
  hmacSecretKey: HMAC_SECRET_KEY,
  services: {
    iam: iamSdk,
    billing: billingSdk,
    myService: myServiceSdk,
  },
});

// From frontend or CLI:
const result = await compliance.erase("user-123");
// {
//   iam: { status: 'fulfilled', result: { entitiesAffected: ['User'], recordsDeleted: 1 } },
//   billing: { status: 'fulfilled', result: { entitiesAffected: ['Subscription'], recordsDeleted: 2 } },
//   myService: { status: 'rejected', error: 'Connection refused' }
// }

const exported = await compliance.export("user-123");
```

- Uses `Promise.allSettled` — partial failures don't block other services
- Per-service status: `'fulfilled'` with result or `'rejected'` with error
- Any SDK with `compliance.eraseUserData` / `compliance.exportUserData` qualifies
- Lives in **client-sdk** (not framework) because it knows what services exist

## Rust Protected Values and Subject Lifecycle

Use `ProtectedField` for actual encrypted storage and audited plaintext reads;
`ComplianceMetadata` alone is a declaration. Keep `anonymous()` irreversibly
redacted. Opt-in `DisclosurePolicy::{RandomToken, Year, Zip3, Last4}` produces
explicit authenticated projections, not certified anonymity. Existing rows need
an audited reclassification migration; key rotation preserves random tokens.

With core `postgres` + `encryption`, `subject::export` provides stable encrypted
snapshots and authorized idempotent mailbox delivery. `prepare` requires an
explicit absolute snapshot expiry; persist it with the operation ID. Schedule
bounded `purge_expired` using a separate cleanup role, with acknowledged intent.
Expired source snapshots cannot be read or recreated after cleanup. Retain
non-plaintext operation tombstones for the full operation-ID replay lifetime.
Mailbox cleanup does not automatically remove source snapshots or backups.

`PostgresSubjectEraseStore::database_only` covers declared SQL records only.
For external copies, enqueue `PostgresErasureOutbox` targets in the same SQL
transaction as caller-owned authorized source deletion, then reconcile through
an idempotent destination adapter. A remote success followed by receipt failure
must be safely retryable. Require immutable version locators or conditional
deletes to preserve concurrent writes. Completion covers the sealed target set,
not automatically all subject data. Do not generate destructive product routes
or invent retention/ownership policy from compliance classifications.

See `framework-rs/crates/core/PERSISTENCE.md` in the framework repository for
examples and PostgreSQL regression receipts. Inspect configured dependency
versions before assuming these APIs exist in an application. A declared-only
CLI artifact report is never proof of runtime lifecycle enforcement.

## Secrets Management

```typescript
// In forklaunch.manifest.toml
[compliance];
secrets = ["DATABASE_URL", "ENCRYPTION_KEY", "STRIPE_SECRET_KEY"];

// In code — boot-time validated, typed access
import { getSecret } from "@forklaunch/core/secrets";
const dbUrl = getSecret("DATABASE_URL"); // throws at boot if missing
```

## Data Residency

```toml
# In forklaunch.manifest.toml
[compliance]
data_residency = ["us-east-1", "eu-west-1"]
```

Enforced at deploy time by the platform — deployments to unauthorized regions are rejected.

## TLS in Transit (`encryption.tls-in-transit`)

An environment-level compliance control (~$50/month per app environment-region). **Everything below happens only when it is on.** With it off, nothing is provisioned and service-to-service traffic is unchanged.

- **Encryption:** the deploy provisions an AWS Private CA (short-lived-certificate mode) and turns on ECS Service Connect TLS (TLS 1.3) for every service, worker and the app's monitoring task. Certificates rotate every 5 days.
- **Access:** each component's Service Connect port only admits the components recorded as calling it. That record is built from SDK registrations (`getEnvVar('<TARGET>_URL')` → manifest `usedBy`, or an imported `*SdkClient`). A call through anything else is blocked. See backend-patterns → "Registering the services you call".
- **App URLs stay `http://<service>:<port>`.** TLS is proxy to proxy; the app never terminates it.
- **Load balancer → task:** also TLS 1.3 for services behind an HTTPS listener. Their Service Connect proxy takes the container port, and the target group and health checks speak HTTPS. Services behind an HTTP-only listener keep plain HTTP from the load balancer.
- **Not covered:** extra public ports (`additionalPorts`) and shared-pool (bridge) apps stay inside the private network without TLS. The opt-in `encryption.tls-all-ports` feature adds load balancer → service TLS to a service's extra public ports (websocket, MCP); switching it on replaces those ports' target groups, interrupting connections on them for a few minutes during that one deploy.
- **BYOC:** the deploy role needs the acm-pca permissions from the current CloudFormation template / Terraform module. An older stack fails fast before anything changes, with instructions to update it.

## Platform API Endpoints

All under the `/compliance` router prefix:

| Method | Path                                                        | Auth | Description                          |
| ------ | ----------------------------------------------------------- | ---- | ------------------------------------ |
| GET    | `/features`                                                 | JWT  | List compliance features             |
| GET    | `/standards`                                                | JWT  | List compliance standards            |
| GET    | `/applications/:appId/environments/:envName`                | JWT  | Get environment compliance config    |
| PUT    | `/applications/:appId/environments/:envName`                | JWT  | Update environment compliance config |
| GET    | `/applications/:appId/environments/:envName/audit/internal` | JWT  | Get internal audit logs              |
| GET    | `/applications/:appId/environments/:envName/audit/aws`      | JWT  | Get AWS CloudTrail logs              |
| POST   | `/applications/:appId/environments/:envName/audit/report`   | HMAC | Submit audit report from CLI         |
| GET    | `/applications/:appId/environments/:envName/audit/reports`  | JWT  | List historical audit reports        |
| POST   | `/retention/enforce`                                        | HMAC | Trigger retention enforcement        |

### TypeScript Per-Service Compliance Endpoints

| Method | Path                         | Auth | Description                             |
| ------ | ---------------------------- | ---- | --------------------------------------- |
| DELETE | `/compliance/erase/:userId`  | HMAC | Erase PII for a user from this service  |
| GET    | `/compliance/export/:userId` | HMAC | Export PII for a user from this service |

## Supply Chain Monitoring

The CLI generates Dependabot configuration in the user's target repo:

```bash
forklaunch init myapp  # generates .github/dependabot.yml
```

This is a warning-only default. The configuration is also updated by any CLI command that touches GitHub configuration paths (sync, change).

## Change Management

The CLI generates GitHub branch protection documentation and CI workflows:

```bash
forklaunch init myapp  # generates .github/workflows/ci.yml and .github/BRANCH_PROTECTION.md
```

The CI workflow runs lint, type-check, and tests on PRs. Branch protection rules must be configured manually via the setup guide.
