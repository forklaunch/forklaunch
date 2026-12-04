# iam-base FIPS auth contract

Status: draft contract, December 2026. Normative for the TypeScript (`blueprint/iam-base`) and Rust (`blueprint-rs/crates/implementations/iam/iam-base` plus generated app code) implementations. Neither exists yet. The black-box conformance suite is `framework-rs/parity/iam-auth-conformance/`.

## In plain English

Every ForkLaunch app has an identity service (IAM). It lets people sign up, sign in and stay signed in. It also lets them create organizations, invite colleagues, group them into teams and give them roles. Today TypeScript apps get this from Better Auth, an open-source auth library, through the `iam-better-auth` blueprint.

Some customers, such as US federal agencies and some hospitals, require FIPS 140-3. Under FIPS, every cryptographic operation must run inside a validated crypto module: OpenSSL's FIPS provider for Node, AWS-LC for Rust. Better Auth cannot meet this. It hashes passwords with scrypt, signs tokens with Ed25519 by default, and encrypts some data with a pure-JavaScript cipher (XChaCha20). None of these run inside the validated module.

So `iam-base` will speak the same HTTP API as Better Auth, at the same URLs, with the same cookies and JSON. Frontends and the generated SDKs keep working when an app switches from `iam-better-auth` to `iam-base`. Behind that API, iam-base uses only FIPS-approved algorithms:

- PBKDF2 for passwords.
- ES384 for tokens.
- HMAC-SHA256 for cookies.
- AES-256-GCM for anything it encrypts.

Existing users keep their passwords. Their old hash is checked once and replaced with a FIPS hash at their next sign-in.

iam-base also adds two things the current service cannot do, both sent through ForkLaunch's managed email gateway when the app has one: email verification and password reset. They use Better Auth's own endpoints and message links, so the Better Auth client works with them unchanged.

The document has four parts:

1. **The rules** both implementations must follow: cookies, sessions, tokens, crypto and every endpoint.
2. **The data** iam-base stores.
3. **The import**: how an existing Better Auth database is copied in.
4. **Proof that the rules describe real Better Auth**: a test suite that passes against the current service.

### Glossary

| Term | Meaning |
|---|---|
| **Base path** | The URL prefix all auth endpoints live under, `/api/auth` by default. |
| **Session** | A row that says "this browser is signed in as this user until this time". The browser holds a random 32-character token for it in a cookie. |
| **Signed cookie** | A cookie whose value carries an HMAC. The HMAC proves the server issued the value and nobody altered it. |
| **JWT** | A signed token that other services verify without calling IAM. **JWKS** is the list of public keys they verify against. |
| **wire** (test tag) | Behavior must match Better Auth exactly as observed on the wire. |
| **fips** (test tag) | Behavior deliberately differs from Better Auth, for FIPS. |
| **Owner, admin, editor, viewer, system** | Organization roles. The last three are ForkLaunch roles. |

## 1. Decisions and scope

1. **Reference behavior.** The reference is Better Auth **1.7.29** (pinned in `blueprint/pnpm-lock.yaml`), configured as in `blueprint/iam-better-auth/auth.ts`:
   - Plugins: `jwt` (custom `definePayload`), `openAPI`, and `organization`, with teams, dynamic access control, five roles and FL `additionalFields`.
   - Email and password sign-in.
   - Google sign-in.
   - Sessions last 24 h, with `updateAge` of 1 h.
   - Plus the two changes in items 2 and 3, which this contract treats as part of the reference.
2. **One deliberate fix to the reference, the access-control merge.** As configured today, `iam-better-auth` builds its access-control object from the `platform` statement only. As a result, **an organization owner cannot invite members, update or delete the organization, change member roles, create teams or create roles**. All of these return 403, and the suite proves it (section 16). That is a configuration bug, not intended behavior.
   - This contract specifies the intended behavior: Better Auth's default organization statements merged with the platform statement (section 8.2).
   - The fix to `iam-better-auth` ships in its own pull request, separate from this one.
   - Until that PR lands, `framework-rs/parity/iam-auth-conformance/baseline/iam-better-auth-default-org-statements.patch` is the same fix, kept here so the baseline can be reproduced. The baseline was proven against Better Auth with that patch applied. Once the fix is on main, the baseline needs no patch, and the patch file can be deleted.
3. **Email verification and password reset through the ForkLaunch email gateway** (section 9.9). When the app's IAM service has the email gateway, iam-base offers Better Auth's verification and reset endpoints and sends their emails through the gateway. Without a gateway, both stay disabled, exactly as `iam-better-auth` is today.
   - Invitations still require a verified email.
   - `baseline/iam-better-auth-email-gateway.patch` gives `iam-better-auth` the same behavior. It is the reference the email checks were proven against. It can go into the same `iam-better-auth` PR, or stay a baseline-only patch; iam-base does not depend on it.
4. **Google account linking is normative for both languages.** A Google sign-in links to an existing account with the same email, as Better Auth does (section 9.3). This overrides the earlier Rust iam-base policy that email claims never link accounts (`blueprint-rs/crates/implementations/iam/iam-base/migrations/0004_provider_identities.sql`).
5. **ES384 in both modes.** iam-base signs JWTs with ES384 (ECDSA P-384, SHA-384) whether or not FIPS mode is on (section 5). ES384 rather than ES256: the 2026 NSA advisory keeps P-384 and P-521 for classical signatures and flags Ed25519 and P-256 for replacement, and `iam-better-auth` already signs session JWTs with ES384 (PR #707). ES384 rather than ES512 because the Rust framework's verifier (`jsonwebtoken`) has no ES512.
6. **Wire compatibility.** Wire compatibility means status codes, JSON field names and types, error `code` values, cookie names, cookie attributes, the cookie value format and JWT claims. JSON key order, error `message` text and header order are not part of the contract.
7. **Storage.** Storage is iam-base's own (section 10), with a one-time importer from Better Auth tables (section 11).
8. **Endpoints in scope.** 59 of the 70 Better Auth routes are in scope, across 56 paths. That count includes the five email verification and password reset routes. In addition, the two ForkLaunch routes that `iam-better-auth` mounts under the base path are in scope. Eleven routes are left out (section 9.10).

## 2. Conventions

- **Base URL and base path.**
  - The service base URL is `BETTER_AUTH_URL`. If unset, it is `${PROTOCOL}://${HOST}:${PORT}`, with host `0.0.0.0` shown as `localhost`.
  - The auth base path is `BETTER_AUTH_BASE_PATH`, default `/api/auth`.
  - A path inside `BETTER_AUTH_URL` overrides the base path, which is Better Auth's rule.
  - All paths below are relative to the base path. The frontend template hard-codes `/api/auth` (`cli/src/templates/project/frontend/src/auth.ts`). The mobile template relies on the client's `/api/auth` default.
- **Issuer.** "Issuer" means the origin of the base URL, for example `http://localhost:8000`, with no path. This is what Better Auth puts in `iss` and `aud`.
- **Trusted origins.**
  - Trusted origins are `CORS_ORIGINS` plus the base URL's origin.
  - Every **POST** to an auth route needs an `Origin` header from a trusted origin, or a `Referer` from one when `Origin` is absent.
    - If the header is missing, or the value is the literal `null`, the response is 403 `MISSING_OR_NULL_ORIGIN`.
    - If it is untrusted, the response is 403 `INVALID_ORIGIN`.
  - GET requests are not origin-checked.
  - `callbackURL`, `errorCallbackURL` and `newUserCallbackURL` in request bodies must be relative paths or URLs on a trusted origin. Otherwise the response is 403 `INVALID_CALLBACK_URL` (or the matching `INVALID_ERROR_CALLBACK_URL` / `INVALID_NEW_USER_CALLBACK_URL`).
  - The generated client SDK sets `Origin` to the IAM host itself, which is trusted.
- **CORS.**
  - Credentialed CORS applies to the trusted origins.
  - Preflight returns `Access-Control-Allow-Origin: <origin>` and `Access-Control-Allow-Credentials: true`. Methods are GET, POST, PUT, DELETE and OPTIONS.
  - Responses that carry `set-auth-jwt` add `Access-Control-Expose-Headers: set-auth-jwt`.
- **Errors.**
  - The body is `{"code": "<UPPER_SNAKE>", "message": "<text>"}` with `content-type: application/json`.
  - The status codes and codes listed per endpoint are normative.
  - Request-schema failures are 400 `VALIDATION_ERROR`. The message names the field, for example `[body.email] Invalid email address`.
  - A missing required additional user field (`firstName` or `lastName` on sign-up) is 400 `MISSING_FIELD`.
  - Unknown paths under the base path are 404 with an empty body.
- **Common error statuses.** The status for each error code is fixed:

  | Status | Codes |
  |---|---|
  | 401 | `UNAUTHORIZED`, `INVALID_EMAIL_OR_PASSWORD`, `INVALID_TOKEN` |
  | 403 | `INVALID_ORIGIN`, `MISSING_OR_NULL_ORIGIN`, `INVALID_CALLBACK_URL`, `SESSION_NOT_FRESH`, and the organization permission codes |
  | 404 | `PROVIDER_NOT_FOUND` |
  | 405 | `METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED` |
  | 422 | `USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL` |
  | 400 | everything else |

- **Values.**
  - Timestamps are ISO-8601 UTC strings with milliseconds (`2026-12-04T07:35:32.932Z`).
  - IDs are UUID strings, because the reference sets `generateId: false` and the database generates UUIDs. Clients must treat IDs as opaque strings.
  - Emails are trimmed and lowercased on write and on lookup.
  - Absent optional user fields are returned as `null` (`image`, `phoneNumber`) on sign-in, get-session and later reads. Sign-up's response omits fields that are unset.
- **"session"** in an endpoint's Auth column means a valid session cookie is required. Without one the response is 401 `UNAUTHORIZED`. The service also accepts the cookie value from a `Cookie` header sent by non-browser clients (the Expo client and the CLI).
- **Rate limiting** (production only, matching Better Auth defaults):
  - 100 requests per 10 s per client IP and path.
  - 3 per 10 s for `/sign-in/*` and `/sign-up/*`.
  - Over the limit, the response is 429 with an `X-Retry-After` header in seconds.
  - Limits are kept in process memory.
  - The client IP is the first `X-Forwarded-For` entry, else the socket address.
  - The suite does not test rate limits; they need a production-mode service.

## 3. Cookies

| Name (http) | Name (https base URL) | Set by | Value | Attributes |
|---|---|---|---|---|
| `better-auth.session_token` | `__Secure-better-auth.session_token` | sign-up, sign-in, change-password, session refresh, OAuth callback | signed session token | `Max-Age=86400; Path=/; HttpOnly; SameSite=Lax` (+ `Secure` on https). With `rememberMe: false`: no `Max-Age` (a browser-session cookie). |
| `better-auth.dont_remember` | `__Secure-better-auth.dont_remember` | sign-in/sign-up with `rememberMe: false` | signed literal `true` | `Path=/; HttpOnly; SameSite=Lax` (+ `Secure`), no `Max-Age` |
| `better-auth.state` | `__Secure-better-auth.state` | `POST /sign-in/social` | signed OAuth state (32 chars) | `Max-Age=300; Path=/; HttpOnly; SameSite=Lax` (+ `Secure`) |
| `better-auth.session_data` | `__Secure-better-auth.session_data` | never set (the cookie cache is off) | n/a | cleared on sign-out |

**Signed value format** (byte-compatible with Better Auth and better-call):
- The value is `encodeURIComponent(value + "." + base64(HMAC-SHA256(key = UTF-8(secret), msg = UTF-8(value))))`.
- `base64` is standard base64 with padding: 44 characters ending in `=`.
- `encodeURIComponent` is JavaScript's. It escapes `+`, `/` and `=`, and leaves `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as they are.
- On read, the value is URL-decoded, split at the **last** `.`, and the HMAC is compared in constant time.
- A missing, malformed or wrong signature means "no cookie". For the session cookie, that means no session. A bare token without a signature is rejected.
- If a `Cookie` header carries the name twice, the first occurrence wins.
- A quoted value has its surrounding quotes removed.

**Clearing.**
- Sign-out sends `name=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax` (+ `Secure`) for `session_token`, `session_data` and `dont_remember`.
- Each is sent as a separate `Set-Cookie` header.
- A request whose session cookie names an expired or missing session gets the same clearing header for `session_token`.

**Secret.**
- The HMAC key is the service secret: `BETTER_AUTH_SECRET`, else `AUTH_SECRET`.
- iam-base reads the same variable so cookies issued by Better Auth stay valid after cutover (section 12).
- In production the secret is required and must be at least 32 characters. Startup fails otherwise.
- Test vectors are in `framework-rs/parity/iam-auth-conformance/vectors/better-auth-cookies.json`, generated from Better Auth 1.7.29. They cover 7 values, secure and non-secure, and parse cases.

## 4. Sessions

- **Token.** 32 characters from `[A-Za-z0-9]`, drawn from the platform CSPRNG with rejection sampling (bytes 248 and above are discarded, then index = byte mod 62). The token is the session's bearer secret.
- **Lifetime.** `expiresAt` = creation time + 24 h.
  - **Refresh:** a GET `/get-session` refreshes the session when `expiresAt - 24h + 1h <= now`, that is, once an hour of use has passed. The refresh sets `expiresAt = now + 24 h`, updates `updatedAt`, and re-sends the session cookie with `Max-Age=86400`.
  - **No refresh:** sessions with the `dont_remember` cookie are never refreshed, and neither is any request with `?disableRefresh=true`.
  - **Expiry:** a session is valid while `now <= expiresAt`. An expired session is deleted when read, and its cookie is cleared.
- **Freshness.** `GET /list-sessions` requires the session to be "fresh", created less than 24 h ago. Otherwise the response is 403 `SESSION_NOT_FRESH`. Refreshing does not reset freshness.
- **Stored fields** (what get-session returns):
  - `id`, `token`, `userId`, `expiresAt`, `createdAt`, `updatedAt`.
  - `ipAddress` and `userAgent`, both recorded at creation.
  - `activeOrganizationId` and `activeTeamId`, both nullable.
- **Revocation.** These end sessions immediately: sign-out, `revoke-session(s)`, `revoke-other-sessions`, and change-password with `revokeOtherSessions: true`. A revoked or expired token never revives.
- **No bearer sessions.** The bearer plugin is not configured, so `Authorization: Bearer <session token>` is not a session credential. JWTs are not session credentials on auth routes either.

## 5. JWT and JWKS

**Tokens are issued two ways:**
- `GET /token` returns `{"token": "<jwt>"}`. The frontend `jwtClient` and `iam-better-auth/server.ts`'s `/test-callback` both use this route.
- Every successful `GET /get-session` that returns a session also returns the header `set-auth-jwt: <jwt>`.

**Header.** `{"alg": <alg>, "kid": <key id>}`. Nothing else is in it; no `typ`.

**Claims.** Exactly these eight, as `iam-better-auth`'s `definePayload` plus Better Auth's jwt plugin defaults produce them:

| Claim | Value |
|---|---|
| `sub` | user id |
| `sessionId` | session id (not the token) |
| `email` | user email |
| `activeOrganizationId` | the session's active org id, or `null` |
| `iat` | issue time, in seconds |
| `exp` | `iat + 900` (15 minutes) |
| `iss` | issuer (base URL origin) |
| `aud` | issuer (a string, not an array) |

**Algorithms.**
- In FIPS mode, signing is **ES384 only**, with P-384 keys generated and used through the validated module.
- Outside FIPS mode, iam-base also signs ES384 (decided), matching `iam-better-auth` since PR #707. Better Auth's EdDSA default is not carried over. Why ES384 and not ES256 or ES512: section 1, item 5. Verifiers already accept ES384: framework/core pins asymmetric algorithms per key (P-384 → ES384), and framework-rs (`jsonwebtoken`) accepts ES256/ES384, RS/PS and EdDSA.
- Verification accepts ES384 and, outside FIPS mode only, EdDSA (imported Better Auth keys, section 11). ES256 keys are not minted by any released version, so there is nothing to stay compatible with.

**JWKS.**
- `GET /jwks` returns `{"keys": [<public JWK>...]}`. Each key has `kty` (`EC`), `crv` (`P-384`), `x`, `y`, `alg` (`ES384`) and `kid`. It must have no private members.
- The current key is listed first. The previous key stays published until every token it signed has expired, at least 15 minutes after rotation.
- In a FIPS deployment, the JWKS may also list imported non-ES384 public keys for 15 minutes after cutover (section 11).
- Cache: Better Auth sends no `Cache-Control` on `/jwks`, and framework/core then uses its default TTL. iam-base may send `Cache-Control: public, max-age=<seconds>` with at most 300 seconds, so a rotated key reaches verifiers within 5 minutes.
- `kid` is a UUID and stays stable across restarts, because keys are persisted.

**Key storage and rotation.**
- Private keys are stored encrypted at rest with AES-256-GCM (section 6), never in plaintext.
- Rotation is manual, through an admin operation or the test hook. Automatic rotation is not required.

**Verification by other services** (unchanged):
- framework/core fetches `JWKS_PUBLIC_KEY_URL` (`http://iam:8000/api/auth/jwks` and similar) and verifies the signature.
- It checks `iss` and `aud` only when configured.
- The tenant comes from `activeOrganizationId`.

Better Auth JWT vectors (EdDSA, Better Auth's default before PR #707 and what apps generated earlier still sign with; for the import and non-FIPS comparisons) are in `vectors/better-auth-jwt.json`.

## 6. FIPS crypto requirements

These rules are normative for both implementations.

**Startup gate.** With `FORKLAUNCH_FIPS=1`, the service refuses to start unless crypto runs in FIPS mode. The framework already enforces this: TS `assertFipsRuntime` in `framework/core/src/environment/fips.ts` (PR #690), and Rust `forklaunch_core::fips::enforce` in `framework-rs/crates/core/src/fips.rs` (PR #692). iam-base must call the framework gate and add no second gate.

| Purpose | Algorithm | Module | Wire-compatible with Better Auth? |
|---|---|---|---|
| New password hashes | PBKDF2-HMAC-SHA256, 600,000 iterations, 16-byte salt, 32-byte key, canonical format below | node:crypto (OpenSSL FIPS provider), aws-lc-rs | Not on the wire. Hashes never leave the service. |
| Legacy password verify | Better Auth scrypt (`salthex:keyhex`), Argon2id PHC, older PBKDF2 formats | scrypt and Argon2 run **outside** the module. Verification only, once per user, then rehash (section 7). | n/a |
| Session token, state, PKCE verifier, ids, salts, IVs | Platform CSPRNG | `crypto.randomBytes` / `aws_lc_rs::rand` only. Never `Math.random`, never a userspace PRNG. | Same alphabet and lengths |
| Signed cookies | HMAC-SHA256, key = UTF-8 secret | validated module | **Yes, byte-compatible** |
| JWT signing | ES384 (ECDSA P-384 + SHA-384) | validated module | Same claims, JWKS shape and `alg` as `iam-better-auth` since PR #707. Apps generated earlier sign EdDSA (Better Auth's default). |
| At-rest encryption (JWKS private keys, session tokens, credentials) | AES-256-GCM via the framework field encryptor (`ENCRYPTION_KEY`, compliance `pci`) | validated module | n/a (storage) |
| Anything else iam-base encrypts (an encrypted cookie or state, if ever added) | AES-256-GCM, 96-bit random IV, 128-bit tag. Key = HKDF-SHA256(ikm = UTF-8 secret, salt = empty, info = `forklaunch/iam-base/<purpose>/v1`, L = 32). Encoding `v1.<base64url iv>.<base64url ciphertext‖tag>`. | validated module | **No.** Better Auth uses XChaCha20-Poly1305 with a SHA-256-derived key. The current configuration encrypts nothing on the wire (OAuth state is server-side and the cookie cache is off), so no live cookie is affected. |
| Google ID token verification | RS256 (and ES256 if Google ever switches), Google JWKS at `https://www.googleapis.com/oauth2/v3/certs`, `iss` ∈ {`accounts.google.com`, `https://accounts.google.com`}, `aud` = client id, `exp` | validated module (node:crypto `verify` / aws-lc-rs `signature`) | Same outcome |
| PKCE challenge | SHA-256, base64url | validated module | Same |
| Session token lookup key | SHA-256(token), hex | validated module | n/a (storage) |
| TOTP (not in scope today) | HMAC-SHA1 per RFC 6238 is acceptable | validated module | n/a |

Every comparison of a MAC, hash or token is constant-time.

## 7. Passwords

**Canonical format.** Both languages write this format.

```
$pbkdf2-sha256$i=600000$<salt>$<key>
```

- `<salt>` is 16 random bytes. `<key>` is the 32-byte PBKDF2-HMAC-SHA256 output.
- Both are standard base64 **without padding**: 22 and 43 characters.
- The PBKDF2 input is the UTF-8 bytes of the password after Unicode **NFKC** normalization.
- Regex: `^\$pbkdf2-sha256\$i=600000\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$`.

**Why this format.**
- It is the format already shipped on `feat/fips-rust` (`credentials.rs`), and it is a PHC string, the same family as `$argon2id$...`.
- NFKC is what Better Auth applies before scrypt and what `feat/fips-typescript` applies. Without it, a user who typed a decomposed "é" could not sign in after a rehash.
- The Rust branch must add NFKC to hashing. That is the one change to shipped code.

**Formats every verifier must accept.**

| Format | Example prefix | Rule |
|---|---|---|
| Canonical | `$pbkdf2-sha256$i=600000$` | NFKC input. Also accept an optional `,l=32` after the iteration count (PHC parameter form). |
| Rust branch, before NFKC | `$pbkdf2-sha256$i=N$` | Same format. If the NFKC check fails and the password is not already NFKC-normal, retry once with the raw UTF-8 bytes. |
| TS branch (`feat/fips-typescript`) | `pbkdf2-sha256$N$<b64>$<b64>` (no leading `$`, padded base64) | NFKC input, iterations from the string |
| Better Auth scrypt | `<32 hex>:<128 hex>` | scrypt N=16384, r=16, p=1, dkLen=64, NFKC input. The salt input is the 32-character **hex text itself**, not the decoded bytes. Compare the hex text in constant time. |
| Argon2id | `$argon2id$v=19$m=...,t=...,p=...$...` | standard PHC verification |

**Limits.**
- Iterations outside 1..10,000,000 are rejected without running.
- A malformed hash fails closed, with no crash and no 500.
- Password length is 8 to 128 characters, counted in UTF-16 code units, which is Better Auth's rule. Violations are 400 `PASSWORD_TOO_SHORT` or `PASSWORD_TOO_LONG`.

**Rehash on sign-in.**
- After a successful `POST /sign-in/email`, if the stored hash is not canonical at 600,000 or more iterations, replace it with a fresh canonical hash. Do this in the same request, before responding.
- A failed sign-in never touches the stored hash.
- `change-password` always writes canonical.
- The rehash happens in FIPS and non-FIPS mode alike, so both implementations converge on one format.

**Vectors.**
- `vectors/fips-passwords.json`: one password, hashed as canonical, the TS-branch format, Better Auth scrypt and Argon2id. The canonical and TS-branch entries share salt and key.
- `vectors/better-auth-passwords.json`: five real Better Auth 1.7.29 hashes, including NFKC cases, plus malformed hashes that must fail.

## 8. Organizations, roles and permissions

### 8.1 Organization plugin settings (normative)

- Any signed-in user may create an organization. The creator gets role `owner`.
- Membership limit: 100 members per organization. Accepting an invitation into a full organization is 403 `ORGANIZATION_MEMBERSHIP_LIMIT_REACHED`.
- Invitation limit: 100 pending invitations per organization. Beyond it, `invite-member` is 403 `INVITATION_LIMIT_REACHED`.
- Invitations expire 48 h after creation. Re-inviting a pending address is refused unless `resend: true`.
- Invitation recipients must have a verified email to read, list, accept or reject. This is Better Auth 1.7.29's default, and it is kept.
  - With the email gateway, a password user verifies through the verification email (section 9.9).
  - Without it, only Google sign-ins (which carry `email_verified`) can accept invitations, as in `iam-better-auth` today.
  - Invitation emails are not sent in either case. The reference configures no `sendInvitationEmail`; adding one is a separate change.
- Teams are enabled.
  - Creating an organization also creates a team with the organization's name.
  - The creator is added to that team.
  - Unless `keepCurrentActiveOrganization` is true, the new organization becomes the session's active organization and the new team its active team.
- Organization additional fields: `domain` (string, nullable), `subscription` (string, default `"free"`), `status` (string, default `"active"`).
- Dynamic access control is enabled. Custom roles live per organization.

### 8.2 Roles and statements

The access-control statement is Better Auth's `defaultStatements` plus `platform`:

| Resource | Actions |
|---|---|
| `organization` | `update`, `delete` |
| `member` | `create`, `update`, `delete` |
| `invitation` | `create`, `cancel` |
| `team` | `create`, `update`, `delete` |
| `ac` | `create`, `read`, `update`, `delete` |
| `platform` | `platform:read`, `platform:write` |

| Role | Grants |
|---|---|
| `owner` | everything above |
| `admin` | everything except `organization:delete`, plus `platform:read`, `platform:write` |
| `editor` | `ac:read`, `platform:read`, `platform:write` |
| `viewer` | `ac:read`, `platform:read` |
| `system` | `ac:read`, `platform:read`, `platform:write` |

**Built-in versus custom roles.**
- Built-in role names cannot be used for custom roles. Trying returns 400 `ROLE_NAME_IS_ALREADY_TAKEN`.
- A custom role's `permission` is an object of resource → action list. It may only name resources in the statement; anything else is 400 `INVALID_RESOURCE`.
- A member may hold several roles. They are stored as one comma-separated string, as Better Auth stores them, and their grants are unioned.

**Other rules.**
- `has-permission` evaluates the caller's active-organization membership against these grants.
- The surfacing routes keep reporting the platform permissions (`blueprint/iam-better-auth/domain/utils/organizationRoleStatements.util.ts`).

## 9. Endpoints

Columns: **Auth** is `none` or `session`. **Body** and **Query** list fields; `?` marks optional fields.

### 9.1 Core

**`GET /ok`**
- Auth: none.
- 200 `{"ok": true}`.

**`POST /sign-up/email`**
- Auth: none (origin-checked).
- Body: `name`, `email`, `password`, `firstName`, `lastName`, `image?`, `phoneNumber?`, `callbackURL?`, `rememberMe?` (default true).
- 200 `{"token": "<session token>", "user": User}`. The user is created, a credential is stored (canonical hash) and a session is created.
- Sets `session_token`, persistent unless `rememberMe: false`. With `rememberMe: false` it also sets `dont_remember`.
- `emailVerified` is false.
- Errors:
  - 422 `USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL` (case-insensitive match).
  - 400 `PASSWORD_TOO_SHORT`, `PASSWORD_TOO_LONG`, `VALIDATION_ERROR`, `MISSING_FIELD`.
  - 403 origin errors.
- No cookies on error.

**User object.** `id`, `name`, `email`, `emailVerified`, `image`, `createdAt`, `updatedAt`, `firstName`, `lastName`, `phoneNumber`. It never carries a password or hash.

**`POST /sign-in/email`**
- Auth: none (origin-checked).
- Body: `email`, `password`, `callbackURL?`, `rememberMe?`.
- 200 `{"redirect": false, "token": "<session token>", "user": User}`.
  - With `callbackURL`: `redirect: true` plus `url`.
- Creates a new session every time and sets cookies as sign-up does.
- Rehashes legacy password hashes (section 7).
- Errors:
  - 401 `INVALID_EMAIL_OR_PASSWORD` for an unknown email, a wrong password, or a user with no credential. All three look the same.
  - 400 `VALIDATION_ERROR`.
  - 403 origin errors.
- To blunt timing-based email discovery, an unknown email still runs one PBKDF2 at 600,000 iterations.

**`GET /get-session`**
- Auth: optional.
- Query: `disableRefresh?`, `disableCookieCache?` (accepted, ignored).
- 200 `{"session": Session, "user": User}`, or 200 `null` with no valid session.
- Headers: `Cache-Control: no-store`, `Pragma: no-cache`. With a session, also `set-auth-jwt` plus `Access-Control-Expose-Headers: set-auth-jwt`.
- Refresh and clearing as in section 4.

**`POST /get-session`**
- 405 `METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED`.

**`POST /sign-out`**
- Auth: optional (origin-checked).
- Body: `{}` (`callbackURL?` and `disableRedirect?` are accepted).
- 200 `{"success": true}`. Deletes the session if one was presented.
- Clears `session_token`, `session_data` and `dont_remember` (section 3) even without a session.

**`POST /update-user`**
- Auth: session.
- Body: any of `name`, `image`, `firstName`, `lastName`, `phoneNumber`.
- 200 `{"status": true}`.
- Errors: 400 `EMAIL_CAN_NOT_BE_UPDATED` if `email` is present; 400 `VALIDATION_ERROR`.

**`POST /change-password`**
- Auth: session.
- Body: `currentPassword`, `newPassword`, `revokeOtherSessions?`.
- 200 `{"token": <new session token> | null, "user": User}`.
- Writes a canonical hash.
- With `revokeOtherSessions: true`:
  - Deletes every session of the user, including the current one.
  - Creates a new session.
  - Sets its `session_token` cookie, persistent.
  - Returns its token.
  - Without it, `token` is `null` and the cookie is unchanged.
- Errors: 400 `INVALID_PASSWORD` (wrong current password), `PASSWORD_TOO_SHORT`, `PASSWORD_TOO_LONG`, `CREDENTIAL_ACCOUNT_NOT_FOUND` (Google-only user).

**`GET /list-sessions`**
- Auth: fresh session.
- 200 `[Session...]`: the caller's unexpired sessions, tokens included (see section 10 on why tokens are stored encrypted, not only hashed).

**`POST /revoke-session`**
- Auth: session.
- Body: `token`.
- 200 `{"status": true}`. Deletes the session only if it belongs to the caller. An unknown token or another user's token returns the same 200 and changes nothing.

**`POST /revoke-sessions`**
- Auth: session.
- 200 `{"status": true}`. Deletes all the caller's sessions, including the current one.

**`POST /revoke-other-sessions`**
- Auth: session.
- 200 `{"status": true}`. Deletes every other session of the caller.

**`GET /error`**
- Auth: none.
- Query: `error`, `error_description?`.
- 200 HTML error page. The page content is not normative. It is the default OAuth error redirect target.

### 9.2 JWT

**`GET /token`**
- Auth: session.
- 200 `{"token": "<jwt>"}` (section 5).
- 401 `UNAUTHORIZED` without a session.

**`GET /jwks`**
- Auth: none.
- 200 `{"keys": [...]}` (section 5).

### 9.3 Google sign-in

Google is enabled when `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` are set. The redirect URI is `{baseURL}{basePath}/callback/google`.

**`POST /sign-in/social`**
- Auth: none (origin-checked).
- Body: `provider` (`"google"`), `callbackURL?`, `errorCallbackURL?`, `newUserCallbackURL?`, `disableRedirect?`, `scopes?`, `loginHint?`, `requestSignUp?`.
- 200 `{"url": "<authorize url>", "redirect": true}` plus `Location: <same url>`.
- The URL is `https://accounts.google.com/o/oauth2/v2/auth` with these parameters:
  - `response_type=code`
  - `client_id`
  - `state` (32 characters of `[A-Za-z0-9_-]`, from the CSPRNG)
  - `scope` (space-separated: `email profile openid` plus requested scopes)
  - `redirect_uri`
  - `code_challenge_method=S256`
  - `code_challenge` (base64url SHA-256 of a 128-character verifier)
  - `include_granted_scopes=true`
  - `login_hint` if given.
- Side effects:
  - Stores a server-side state record for 10 minutes: callbackURL, error and new-user URLs, the PKCE verifier and `requestSignUp`.
  - Sets the signed `state` cookie (`Max-Age=300`).
- Errors:
  - 404 `PROVIDER_NOT_FOUND` for an unconfigured provider.
  - 403 `INVALID_CALLBACK_URL` (and the error and new-user variants).
  - 400 `VALIDATION_ERROR`.
- **The `idToken` body variant is out of scope.** Better Auth verifies a client-supplied Google ID token here. No ForkLaunch client uses it. iam-base returns 401 `INVALID_TOKEN` for any `idToken` body, which is the status and code Better Auth returns for a bad token.

**`GET /callback/google`, `POST /callback/google`**
- Auth: none.
- Query or body: `code`, `state`, `error?`, `error_description?`.
- Checks:
  1. The state record exists and is unexpired.
  2. The `state` cookie verifies and equals the query `state`.
  3. Then the service exchanges `code` with the PKCE verifier at `https://oauth2.googleapis.com/token`.
  4. It verifies the returned `id_token` (section 6).
  5. It reads `sub`, `email`, `email_verified`, `given_name`, `family_name`, `name`, `picture`.
- The service then signs the user in by the first matching rule:
  1. An existing Google identity (provider `google`, subject `sub`) signs in that user.
  2. Otherwise, if a user with the same email exists, the Google identity is linked to that user, but only if both of these hold (Better Auth 1.7.29's implicit linking with its defaults):
     - Google says `email_verified: true`.
     - The existing user's own `emailVerified` is true. This is Better Auth's `requireLocalEmailVerified` default. It stops someone who pre-registered a victim's address with a password from taking over the account at the victim's first Google sign-in.

     If either condition fails, nothing is linked and the callback redirects to `{errorCallbackURL or base}/error?error=account_not_linked`. This rule is **normative for TypeScript and Rust**. It replaces the earlier Rust iam-base policy that email claims never link accounts (`0004_provider_identities.sql`).
  3. Otherwise a new user is created with:
     - `firstName = given_name ?? ""`
     - `lastName = family_name ?? ""`
     - `name`
     - `image = picture`
     - `emailVerified = email_verified`
- Response: create a session, set `session_token`, clear `state`, and respond 302 to `newUserCallbackURL` (new user), else `callbackURL`, else the base URL.
- On any state failure, 302 to `{errorCallbackURL or base}/error?error=<code>`. The code is `state_mismatch` for an unknown, expired or mismatched state or a bad state cookie (the suite checks this one), `state_not_found` when no state was sent, or the provider's own `error` value. Better Auth's other callback codes for token-exchange and user-creation failures keep their Better Auth names.
- The state record is single-use.

### 9.4 Organizations

All routes below need a session. `organizationId` defaults to the session's active organization. With neither, the response is 400 `NO_ACTIVE_ORGANIZATION`, or `null` for the get-* reads, as Better Auth does.

**Organization object.** `id`, `name`, `slug`, `logo`, `metadata`, `createdAt`, `domain`, `subscription`, `status`.

**`POST /organization/create`**
- Body: `name`, `slug`, `logo?`, `metadata?`, `domain?`, `subscription?`, `status?`, `keepCurrentActiveOrganization?`.
- 200 Organization, with `members: [Member]` holding the owner. Null optional fields are omitted in this one response.
- Side effects: creates the default team, adds the creator to it, and sets the active org and team (section 8.1).
- Errors: 400 `ORGANIZATION_ALREADY_EXISTS` (slug taken); 401 without a session.

**`POST /organization/check-slug`**
- Body: `slug`.
- 200 `{"status": true}` if free.
- 400 `ORGANIZATION_SLUG_ALREADY_TAKEN` if taken.

**`GET /organization/list`**
- 200 `[Organization...]` for the organizations the caller is a member of.

**`POST /organization/set-active`**
- Body: `organizationId?` (null clears), `organizationSlug?`.
- 200 Organization, without members, or `null` when cleared.
- Updates `session.activeOrganizationId`. Later JWTs carry it.
- 403 `USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION`.

**`GET /organization/get-organization`**
- Query: `organizationId?`, `organizationSlug?`.
- 200 Organization.
- 403 for non-members.

**`GET /organization/get-full-organization`**
- Query: `organizationId?`, `organizationSlug?`, `membersLimit?`.
- 200 Organization plus `members` (each with `user: {id, name, email, image}`), `invitations` (all statuses) and `teams`.
- 200 `null` with no active organization.

**`POST /organization/update`**
- Needs `organization:update`.
- Body: `data` (any of `name`, `slug`, `logo`, `metadata`, `domain`, `subscription`, `status`), `organizationId?`.
- 200 Organization.
- 403 `YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_ORGANIZATION`.

**`POST /organization/delete`**
- Needs `organization:delete`.
- Body: `organizationId`.
- 200 the deleted Organization.
- Deletes members, invitations, teams, team members and custom roles. The caller's session gets `activeOrganizationId = null`. Its `activeTeamId` and other sessions are left as they are (observed reference behavior).
- 403 `YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_ORGANIZATION`.

**`POST /organization/leave`**
- Body: `organizationId`.
- 200 the removed Member, with `user`.
- 400 `YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER`.

**`GET /organization/get-active-member`**
- 200 Member with `user`.
- 400 `NO_ACTIVE_ORGANIZATION`.

**`GET /organization/get-active-member-role`**
- Query: `userId?`, `organizationId?`.
- 200 `{"role": "<role>"}`.
- 400 `NO_ACTIVE_ORGANIZATION`.

**`GET /organization/list-members`**
- Query: `limit?`, `offset?`, `sortBy?`, `sortDirection?`, `filterField?`, `filterValue?`, `filterOperator?`, `organizationId?`, `organizationSlug?`.
- 200 `{"members": [Member with user], "total": n}`.

**`POST /organization/remove-member`**
- Needs `member:delete`.
- Body: `memberIdOrEmail`, `organizationId?`.
- 200 `{"member": Member}`.
- Errors: 400 `MEMBER_NOT_FOUND`, `YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER`; 403 when not allowed.

**`POST /organization/update-member-role`**
- Needs `member:update`.
- Body: `memberId`, `role` (string or array), `organizationId?`.
- 200 Member, flat, without `user`.
- Errors:
  - 403 `YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER`.
  - 400 `ROLE_NOT_FOUND`. Better Auth sends this with no `code` and the message `ROLE_NOT_FOUND: <role>`. iam-base sends `code: "ROLE_NOT_FOUND"`. The suite accepts both.
- A non-owner changing an owner's role, or granting `owner`, is 403 `YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER`.

**`POST /organization/has-permission`**
- Body: `permissions` (resource → actions), `organizationId?`.
- 200 `{"error": null, "success": <bool>}`.

**Member object.** `id`, `organizationId`, `userId`, `role`, `createdAt`.

### 9.5 Invitations

**Invitation object.** `id`, `organizationId`, `email`, `role`, `teamId`, `status` (one of `pending`, `accepted`, `rejected`, `canceled`), `inviterId`, `expiresAt`, `createdAt`.

**`POST /organization/invite-member`**
- Needs `invitation:create`.
- Body: `email`, `role` (string or array), `organizationId?`, `resend?`, `teamId?`.
- 200 Invitation, with `status: "pending"` and `expiresAt = now + 48h`. The email is lowercased.
- Errors:
  - 400 `USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION`.
  - 400 `USER_IS_ALREADY_A_MEMBER_OF_THIS_ORGANIZATION`.
  - 400 `ROLE_NOT_FOUND` (see update-member-role).
  - 400 `ORGANIZATION_NOT_FOUND`.
  - 403 `YOU_ARE_NOT_ALLOWED_TO_INVITE_USERS_TO_THIS_ORGANIZATION`, `INVITATION_LIMIT_REACHED`.
- With `resend: true`, re-inviting a pending address returns 200 with the invitation.
- No email is sent. This matches the reference, which configures no `sendInvitationEmail`.

**`GET /organization/list-invitations`**
- Query: `organizationId?`.
- 200 `[Invitation...]`.

**`GET /organization/list-user-invitations`**
- 200 `[Invitation + organizationName]` for the caller's email.
- 403 `EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION` if unverified.

**`GET /organization/get-invitation`**
- Query: `id`.
- 200 Invitation plus `organizationName`, `organizationSlug`, `inviterEmail`.
- Errors: 403 `YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION`, `EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION`; 400 `INVITATION_NOT_FOUND`.

**`POST /organization/accept-invitation`**
- Body: `invitationId`.
- 200 `{"invitation": Invitation(accepted), "member": Member}`.
- Side effects: adds the member (and the team member if `teamId` is set) and sets the recipient's active organization. `activeTeamId` stays `null`.
- Errors:
  - 403 `YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION`.
  - 403 `EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION`.
  - 400 `INVITATION_NOT_FOUND` (also when already accepted, or expired).

**`POST /organization/reject-invitation`**
- Body: `invitationId`.
- 200 `{"invitation": Invitation(rejected), "member": null}`.
- Same errors as accept.

**`POST /organization/cancel-invitation`**
- Needs `invitation:cancel`.
- Body: `invitationId`.
- 200 Invitation with `status: "canceled"`.

### 9.6 Teams

**Team object.** `id`, `name`, `organizationId`, `createdAt`, `updatedAt`.

**`POST /organization/create-team`**
- Needs `team:create`.
- Body: `name`, `organizationId?`.
- 200 Team.
- 403 `YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION`.

**`GET /organization/list-teams`**
- Query: `organizationId?`.
- 200 `[Team...]`.

**`POST /organization/update-team`**
- Needs `team:update`.
- Body: `teamId`, `data` (`name`).
- 200 Team.

**`POST /organization/remove-team`**
- Needs `team:delete`.
- Body: `teamId`, `organizationId?`.
- 200 `{"message": "Team removed successfully."}`.
- Sessions are not touched: an `activeTeamId` may keep pointing at the removed team (observed reference behavior).

**`POST /organization/set-active-team`**
- Body: `teamId` (null clears).
- 200 Team, or `null`.
- Sets `session.activeTeamId`.
- 403 `USER_IS_NOT_A_MEMBER_OF_THE_TEAM`.

**`GET /organization/list-user-teams`**
- 200 `[Team...]` for the teams the caller belongs to.

**`GET /organization/list-team-members`**
- Query: `teamId?` (default: the active team).
- 200 `[{id, teamId, userId, createdAt}]`.
- 400 `USER_IS_NOT_A_MEMBER_OF_THE_TEAM` when the caller is not in that team.

**`POST /organization/add-team-member`**
- Needs `team:update`.
- Body: `teamId`, `userId`, `organizationId?`.
- 200 `{id, teamId, userId, createdAt}`.
- 400 `USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION`.

**`POST /organization/remove-team-member`**
- Needs `team:update`.
- Body: `teamId`, `userId`, `organizationId?`.
- 200 `{"message": "Team member removed successfully."}`.

### 9.7 Dynamic roles

**Role object.** `id`, `organizationId`, `role`, `permission` (an object), `createdAt`, `updatedAt`.

**`POST /organization/create-role`**
- Needs `ac:create`.
- Body: `role`, `permission`, `organizationId?`.
- 200 `{"success": true, "roleData": Role, "statements": <permission>}`.
- Errors:
  - 400 `ROLE_NAME_IS_ALREADY_TAKEN` (including built-in names).
  - 400 `INVALID_RESOURCE`.
  - 403 `YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE`.

**`GET /organization/list-roles`**
- Needs `ac:read`.
- Query: `organizationId?`.
- 200 `[Role...]`. Custom roles only.

**`GET /organization/get-role`**
- Needs `ac:read`.
- Query: `roleName` or `roleId`, `organizationId?`.
- 200 Role.
- 400 `ROLE_NOT_FOUND`.

**`POST /organization/update-role`**
- Needs `ac:update`.
- Body: `roleName` or `roleId`, `data` (`permission?`, `roleName?`), `organizationId?`.
- 200 `{"success": true, "roleData": Role}`.

**`POST /organization/delete-role`**
- Needs `ac:delete`.
- Body: `roleName` or `roleId`, `organizationId?`.
- 200 `{"success": true}`.
- 400 `ROLE_IS_ASSIGNED_TO_MEMBERS`.

### 9.8 ForkLaunch routes under the base path

These are not Better Auth routes. `iam-better-auth/server.ts` serves them, and the TS and Rust browser popup flows use them. iam-base keeps them unchanged.

**`GET /test-callback?callbackUrl=`**
1. Validates `callbackUrl` against trusted origins. If invalid, responds 400 with a text body.
2. Reads the JWT (as `/token`) and the session (as `/get-session`) from the request cookie.
3. Clears `session_token` with its configured path, domain and secure flag.
4. Responds 302 to `callbackUrl#token=<jwt>&sessionToken=<session token>&email=<email>`.

**`GET /oauth-redirect?provider=&callbackURL=&organizationId=&endpoint=`**
- Responds 200 with an HTML page that POSTs to `{base}/sign-in/social` with `callbackURL = {base}/test-callback?callbackUrl=<callbackURL>`, then follows `url`.
- `endpoint=sso` targets `/sign-in/sso`, which is out of scope, so that path is 404 today.

### 9.9 Email verification and password reset

These five routes are in scope. What they do depends on whether the IAM service has the **ForkLaunch email gateway**.

**When the gateway counts as configured.**
- The gateway is configured when all three managed variables are set on the IAM service: `PLATFORM_GATEWAY_URL`, `INSTANCE_ID` and `INSTANCE_HMAC_KEY`.
- The platform sets them on a deployed component only when the release binds the email capability to it (`forklaunch infra add <iam service> email`; platform #1259, forklaunch #453). Locally, the same command points them at the gateway mock in docker-compose.
- The sending clients:
  - TypeScript: `createEmailClient()` from `@forklaunch/core/http` (`framework/core/src/http/emailClient.ts`).
  - Rust: `forklaunch_core::http::email_client::EmailClient` over `InstanceGatewayClient::from_env()` (`framework-rs/crates/core/src/http/email_client.rs`).
- iam-base never holds a mail credential and never sends mail any other way.

**Without the gateway.** Behavior is today's `iam-better-auth`:
- `POST /send-verification-email` is 400 `VERIFICATION_EMAIL_NOT_ENABLED`.
- `POST /request-password-reset` is 400 `RESET_PASSWORD_DISABLED`.
- The three routes that consume tokens still answer, but no token can be issued, so they fail as described below (`INVALID_TOKEN`).
- Environments without email can still mark an address verified through the test hook (section 14).

**Messages** (with the gateway):

| Purpose | Subject | Body | Tag |
|---|---|---|---|
| Verification | `Verify your email address` | Plain text containing the link | `kind: email-verification` |
| Reset | `Reset your password` | Plain text containing the link | `kind: password-reset` |

- The subject never contains protected data.
- The sender is the gateway's `no-reply@...` identity.
- The body wording is not normative. The link inside it is: it must appear verbatim and start with `{baseURL}{basePath}/`.

**Gateway failures.**
- If the gateway refuses a send (400, 401, 422 suppressed recipient, 429, 503), the route answers 500, as Better Auth 1.7.29 does when its send callback throws. The unauthenticated `send-verification-email` still waits out its 500 ms floor before failing.
- During sign-up, a failed verification send fails the sign-up with 500 too, again as Better Auth does. The user row stays, so the user can sign in and ask again.
- Nothing is retried in the request.

**Verification token.**
- A compact JWT, HS256, key = UTF-8 bytes of the service secret (section 3).
- Header exactly `{"alg":"HS256"}`.
- Claims: `email` (lowercased), `userId`, `iat`, `exp = iat + 3600`.
- It is byte-compatible with Better Auth and stateless, so links mailed before cutover keep working after it.
- HMAC-SHA256 runs in the validated module.

**`POST /send-verification-email`**
- Auth: optional (origin-checked). `callbackURL` must be trusted or relative.
- Body: `email`, `callbackURL?`.
- **Without a session**, the response is always 200 `{"status": true}` after at least 500 ms:
  - an unverified user with that email gets a verification email;
  - an unknown or already-verified address gets nothing.
- **With a session**:
  - 400 `EMAIL_MISMATCH` if `email` is not the session user's.
  - 400 `EMAIL_ALREADY_VERIFIED`.
  - Otherwise it sends and answers 200 `{"status": true}`.
- The link is `{baseURL}{basePath}/verify-email?token=<jwt>&callbackURL=<encodeURIComponent(callbackURL or "/")>`.
- Without the gateway: 400 `VERIFICATION_EMAIL_NOT_ENABLED`.

**Sign-up sends a verification email.** With the gateway, `POST /sign-up/email` sends one to the new user, the same message with `callbackURL` from the sign-up body or `/`. This is Better Auth's `sendOnSignUp: true`. The sign-up response is unchanged.

**`GET /verify-email`**
- Auth: none.
- Query: `token`, `callbackURL?`. `callbackURL` must be trusted or relative, else 403 `INVALID_CALLBACK_URL`.
- Success:
  - Sets `emailVerified = true`. Existing sessions see it on their next read.
  - With `callbackURL`: 302 to it. Without: 200 `{"status": true, "user": null}`.
  - An already-verified user gets the same success response.
- Failure: a bad signature or malformed token gives `INVALID_TOKEN`, an expired token gives `TOKEN_EXPIRED`, and an unknown email gives `USER_NOT_FOUND`.
  - With `callbackURL`: 302 to `callbackURL?error=<CODE>`.
  - Without: 401 with that code.
- It does not sign the user in (Better Auth's `autoSignInAfterVerification` stays off).

**`POST /request-password-reset`**
- Auth: none (origin-checked).
- Body: `email`, `redirectTo?`. `redirectTo` must be trusted or relative, else 403 `INVALID_REDIRECT_URL`.
- Always 200 `{"status": true, "message": "If this email exists in our system, check your email for the reset link"}`, for known and unknown addresses alike.
- For a known user:
  - Stores a reset token for 1 hour: 24 characters of `[A-Za-z0-9]` from the CSPRNG, stored only as its SHA-256, mapped to the user id.
  - Sends the reset email with the link `{baseURL}{basePath}/reset-password/<token>?callbackURL=<encodeURIComponent(redirectTo or "")>`.
- Without the gateway: 400 `RESET_PASSWORD_DISABLED`.

**`GET /reset-password/:token`**
- Auth: none.
- Query: `callbackURL` (required, else 400 `VALIDATION_ERROR`).
- A live token gives 302 to `callbackURL?token=<token>`. Otherwise 302 to `callbackURL?error=INVALID_TOKEN`.
- It does not consume the token.

**`POST /reset-password`**
- Auth: none.
- Body: `newPassword`, `token` (or query `token`).
- Order of checks:
  1. Missing token: 400 `INVALID_TOKEN`.
  2. Password length: 400 `PASSWORD_TOO_SHORT` / `PASSWORD_TOO_LONG`. This check runs before the token is looked up.
  3. Unknown, expired or used token: 400 `INVALID_TOKEN`. A token whose user is gone: 400 `USER_NOT_FOUND`.
- Success, 200 `{"status": true}`:
  - The token is consumed: single use, and a concurrent second use loses.
  - The credential is set to a canonical PBKDF2 hash. A credential is created if the user had none, for example a Google-only user.
  - Existing sessions are **not** revoked (Better Auth's `revokeSessionsOnPasswordReset` default).

### 9.10 Left out (11 Better Auth routes)

| Route | Why it is out |
|---|---|
| `POST /change-email` | Disabled in the reference (`changeEmail` not enabled). No caller. |
| `POST /delete-user`, `GET /delete-user/callback` | Disabled in the reference (empty 404). No caller. User deletion goes through the compliance/retention routes. |
| `POST /verify-password` | No caller. It is a password oracle for an already signed-in session. Add it later if a UI needs it. |
| `POST /update-session` | No caller. It lets a client write arbitrary session fields. |
| `POST /link-social`, `POST /unlink-account`, `GET /list-accounts`, `GET /account-info` | Account-linking UI. No caller in templates or SDKs. Implicit Google linking (section 9.3) covers the sign-in case. |
| `POST /get-access-token`, `POST /refresh-token` | They return the user's Google access and refresh tokens. No caller. iam-base does not store provider tokens. |
| `GET /open-api/generate-schema` (not one of the 70; the openAPI plugin leaves it out of its own document) | The openAPI plugin's own document. iam-base publishes OpenAPI through the framework's docs route. |

Also out: plugins the platform uses but generated apps do not configure: bearer, apiKey, device authorization, sso, two-factor, and **expo**.
- The mobile template uses `expoClient`, but neither `iam-better-auth` nor iam-base has the server `expo()` plugin.
- `expoClient` sends cookies in a `Cookie` header and adds an `expo-origin` header.
- This is a known gap in both services. It stays out of scope by decision.

**In-scope count.** 59 routes on 56 paths (`get-session` and `callback/google` take GET and POST), plus the 2 ForkLaunch routes.

## 10. Data model

The model is logical. Each language chooses physical names.

**TypeScript physical names.** `user` and `organization` keep their names. The six tables whose names Better Auth also uses carry an `auth_` prefix: `auth_session`, `auth_member`, `auth_invitation`, `auth_team`, `auth_team_member`, `auth_organization_role`. The others (`credential`, `external_identity`, `signing_key`, `reset_token`, `oauth_state`) keep their logical names. The prefix exists because a service that switches from `iam-better-auth` keeps Better Auth's tables in the same database, next to iam-base's, for rollback (section 11). Rust tables carry `tenant_id` (the auth service policy tenant, `iam:identity-service:v1`, the same namespace `iam-better-auth` uses) and forced RLS, like the existing `fl_iam_*` tables. Field encryption uses the framework encryptor with that policy.

| Table | Fields | Maps onto |
|---|---|---|
| `user` | `id` uuid PK, `email` unique (lowercased), `name`, `firstName`, `lastName`, `phoneNumber?`, `image?`, `emailVerified` bool, `subscription?`, `providerFields?` json, `createdAt`, `updatedAt` | **iam-base `User`**. Add `name`, `image`, `emailVerified`. The existing `organization` (many-to-one) and `roles` (many-to-many) stay for the directory API and are **not** used by auth. Membership is the `member` table. |
| `credential` | `userId` PK/FK, `passwordHash` (field-encrypted, `pci`), `createdAt`, `updatedAt` | new (Better Auth `account` rows with `providerId = "credential"`). Rust's `fl_iam_users.password_hash` moves here. |
| `external_identity` | `issuer` (`https://accounts.google.com`), `subject`, `userId` FK, `providerId` (`google`), `scope?`, `createdAt`, `updatedAt`. Primary key (`issuer`, `subject`). | Rust `fl_iam_provider_identities` (`issuer`, `subject`, `user_id`). TS: new. Provider tokens are not stored. |
| `session` | `id` uuid PK, `tokenHash` = hex SHA-256(token) unique, `token` (field-encrypted), `userId` FK, `expiresAt`, `ipAddress?`, `userAgent?`, `activeOrganizationId?`, `activeTeamId?`, `dontRemember` bool, `createdAt`, `updatedAt` | Rust `fl_iam_sessions` (already keyed by `token_hash`). Add the encrypted `token`, because `list-sessions` and `get-session` must return the token. |
| `organization` | `id` uuid PK, `name`, `slug` unique, `logo?`, `metadata?` json, `domain?`, `subscription` (default `free`), `status` (default `active`), `providerFields?`, `createdAt`, `updatedAt` | **iam-base `Organization`**. Add `slug` and `metadata`. Rename `logoUrl` → `logo` (or map it; TS keeps the `logo_url` column). `domain` becomes nullable. **`subscription` stops being unique**: every Better Auth organization has `free`. `status` keeps the directory's `active`/`inactive` values; other values are a 400 `VALIDATION_ERROR` on create/update and stop the import. |
| `member` | `id` uuid PK, `organizationId` FK, `userId` FK, `role` (comma-separated role names), `createdAt`. Unique (`organizationId`, `userId`). | new |
| `invitation` | `id` uuid PK, `organizationId` FK, `email`, `role`, `status`, `inviterId` FK, `teamId?`, `expiresAt`, `createdAt` | new |
| `team` | `id` uuid PK, `organizationId` FK, `name`, `createdAt`, `updatedAt` | new |
| `team_member` | `id` uuid PK, `teamId` FK, `userId` FK, `createdAt`. Unique (`teamId`, `userId`). | new |
| `organization_role` | `id` uuid PK, `organizationId` FK, `role`, `permission` json, `createdAt`, `updatedAt`. Unique (`organizationId`, `role`). | iam-base `Role` covers built-in roles only. Its `permissions` are seeded `Permission` slugs `platform:read` and `platform:write`. Custom per-organization roles live here, because `Role` has no organization scope. |
| `signing_key` | `id` (= `kid`, uuid), `alg`, `crv`, `publicJwk` json, `privateKey?` (PKCS#8, field-encrypted, `pci`; null for public-only keys imported from Better Auth, section 11), `createdAt`, `retiredAt?`, `expiresAt?` | new (Better Auth `jwks`) |
| `reset_token` | `tokenHash` PK (SHA-256 of the 24-char token), `userId`, `expiresAt`, `consumedAt?` | Better Auth `verification` rows with identifier `reset-password:<token>`. Consumed atomically; expired rows are swept on write. Verification tokens need no table: they are stateless JWTs. |
| `oauth_state` | `state` PK, `value` json (callbackURL, codeVerifier, URLs, requestSignUp), `expiresAt` | Rust `fl_iam_oidc_pending` / Better Auth `verification`. Rows are short-lived; expired rows are swept on write. |

### 10.1 One set of users and organizations (directory unification)

Before this work, iam-base kept two sets: the directory API's users, organizations and roles (`fl_iam_directory`, under the app's `TENANT_ID`) and the auth users and organizations above (tenant `iam:identity-service:v1`). From now on there is **one set**: the auth tables.

**Adoption (once per database).**
- Migration `0008_directory_auth` adds `directory_fields` (JSON object) to the auth `user` and `organization` tables and a marker table `fl_iam_auth_directory` (one row per auth namespace: which directory tenant it adopted, when, and the counts).
- The service adopts the directory the first time it starts on the new version (`Auth::adopt_directory`, called from the generated `registrations.rs`). It needs the field encryptor to open directory records, so it runs in the service, not in SQL. It runs in one transaction under an advisory lock and prints what it moved.
- Each directory user becomes an auth user with the **same id**. The email is trimmed and lowercased. Two directory users whose emails differ only in case: the first is kept, the second is skipped and reported. A directory user whose email already belongs to an auth user is merged into that user (the auth user's id wins).
- Each legacy login user (`/auth/login`, `fl_iam_users` under `TENANT_ID`) brings its password: the hash is copied to the auth `credential`, matched by id and then by email, and rehashed at the first sign-in (section 7). A login user with no directory record also becomes an auth user. Disabled login users are not given a credential.
- Each directory organization becomes an auth organization with the same id. Its `slug` is derived from the name (lowercase, hyphens, at most 48 characters). If it is taken: `<slug>-<first 8 characters of the id>`, then the id. Empty `domain` and `logo` become null.
- **Memberships.** A directory user's `organization` plus `roles` becomes one `member` row. Built-in role names (section 8.2) are matched case-insensitively and kept. Any other directory role name is kept as a custom role of that organization (`organization_role`; its `permission` is `{"platform": [...]}` for the platform permission slugs it had, others are reported and dropped). A user in an organization with no roles becomes `viewer`. Several roles are stored comma-separated, as section 8.2 says. No `owner` is invented; no teams are created.
- Adopted user and organization rows are removed from `fl_iam_directory` and an audit row is written. Directory roles and permissions stay where they are.
- Only one directory tenant can be adopted per database. Starting the service with a different `TENANT_ID` after an adoption that moved users or organizations is an error. An adoption that moved nothing (for example, one start with the wrong `TENANT_ID`) is replaced by the next tenant's, and the report says so.

**After adoption.**
- The directory API reads and writes the auth rows. A user or organization created through either API is visible through the other. The directory-only parts (a user's directory `organization` and role ids, extra mapper fields) live in `directory_fields`. They do **not** change `member` rows after adoption: `/api/auth/organization/*` is the source for memberships from then on.
- Emails created or changed through the directory API are lowercased, and a directory email change clears `emailVerified`.
- Deleting a user or an organization through either API removes everything that hangs off it (memberships, credentials, sessions, teams, invitations, custom roles). Deleting an organization also clears it from sessions (`activeOrganizationId`) and from users' `directory_fields`.
- Deleting a directory user that is linked to a sign-in identity (`fl_iam_directory_identities`) is still refused, now by the store instead of a foreign key.
- User and organization fields are stored like the other auth columns: plain text, with the compliance levels already declared. Passwords stay field-encrypted.
- The legacy `/auth/login` rows (under `TENANT_ID`) are left in place and are no longer kept in step: a password set through `/api/auth` does not change them, and re-running the seed does not change auth passwords.

**Fix to `0007_auth`.** `fl_iam_users` has forced row-level security, so a migration owner that is not a superuser saw no rows, and `0007` dropped `password_hash` without copying any. `0007` now lifts forced RLS on that table for the copy and restores it before the column is dropped.

**Grants.** Runtime roles need `SELECT, INSERT, UPDATE, DELETE` on the new tables, including `fl_iam_auth_directory` and `fl_iam_directory_identities`. The generated docker compose provisioner grants this through default privileges; other deployments must grant it.

**Upgraded apps and FIPS.**
- An app upgraded from iam-base 0.5 that keeps `SESSION_JWT_*` configured publishes that Ed25519 key in `/api/auth/jwks` next to the ES384 keys, so legacy `/auth/login` tokens keep verifying. That is not FIPS-only: with `IAM_EXPECT_FIPS=1` the `fips.jwks.rotation` check fails on it. Remove `SESSION_JWT_*` once nothing uses `/auth/login`.
- The crate's `fips` feature must name `forklaunch-iam-base/fips` only, not `forklaunch-core/fips`. A `forklaunch-core/fips` entry also turns FIPS on for the `forklaunch-core` build-dependency, and the build fails because rustc cannot load sqlx's proc macros linked to the shared aws-lc FIPS library. `forklaunch-iam-base/fips` turns on `forklaunch-core/fips` for the runtime crates only.

## 11. Better Auth → iam-base import

**When and how.**
- **In place (TypeScript, the usual case).** `forklaunch change module iam --to iam-base` switches a service's module without changing its database. Its migration creates iam-base's tables next to Better Auth's. `user` and `organization` are shared: Better Auth's rows are read in place and only gain nullable columns and defaults (`organization.logo_url` copied from `logo`, `provider_fields`, `user.organization_id`; `slug` becomes nullable; `subscription` and `status` get their defaults). Nothing Better Auth owns is dropped, renamed or narrowed.
- The service runs the import at every start, before it listens (`domain/auth/betterAuthSync.ts`), and then once a minute until Better Auth's tables (other than `user` and `organization`) have been quiet for 15 minutes:
  - The first run upserts every table by primary key; its time is the cutover.
  - Later runs only insert rows iam-base does not have. They never overwrite: a password rehashed or changed, a session refreshed or an organization renamed in iam-base after cutover stays as it is. They also delete imported sessions that Better Auth no longer has (signed out or revoked on a previous-release task during a rolling deploy).
  - Progress is recorded in `better_auth_import` (`cutover_at`, `completed_at`, `last_run_at`, `finalized_at`, `source_counts`); imported session ids in `better_auth_import_session`. Runs hold the state row's lock, one at a time.
  - A failed first run stops the service from starting, so a deploy that cannot import rolls back instead of serving users without credentials.
- **Separate database.** The importer can also run as a one-shot command with the service stopped.
- It reads Better Auth tables through the framework ORM's connection and opens field-encrypted columns with the framework `FieldEncryptor`. That way field-encrypted columns (`account.password`, `account.*_token`, `jwks.private_key`) are decrypted with the app's `ENCRYPTION_KEY` (or `BETTER_AUTH_ENCRYPTION_KEY` when the two services used different keys) and the `iam-service-v1` policy that `iam-better-auth` uses. Only `account.password` is actually decrypted; the other encrypted columns are dropped. TS: `pnpm import:better-auth` (`blueprint/iam-base/scripts/import-better-auth.ts`) with `BETTER_AUTH_DATABASE_URL` set.
- Rows whose `encryption_policy` marker is missing or unknown stop the import with a clear error. The importer never guesses a key (`AUTH_ENCRYPTION_POLICY.md`).

**Properties.**
- **Idempotent:** an upsert by primary key.
- **Transactional:** one transaction per table batch.
- **Counted:** it prints counts per table and refuses to finish if any count differs.

| Better Auth table | iam-base | Rule |
|---|---|---|
| `user` | `user` | Copy `id`, `email` (lowercased), `name`, `first_name`, `last_name`, `phone_number`, `image`, `email_verified`, `subscription`, `provider_fields`, `created_at`, `updated_at`. |
| `account` with `provider_id = 'credential'` | `credential` | `password` is decrypted, then stored **unchanged** (Better Auth scrypt `salthex:keyhex`) and re-encrypted by iam-base's encryptor. It is rehashed to canonical PBKDF2 at the user's next sign-in. Nobody is locked out. |
| `account` with `provider_id = 'google'` | `external_identity` | `issuer = https://accounts.google.com`, `subject = account_id`, `user_id`, `scope`. `access_token`, `refresh_token` and `id_token` are **dropped** (no in-scope route returns them). |
| `account`, other providers | none | Reported and skipped. None are configured. |
| `session` (unexpired) | `session` | Keep `id`, `token` (stored as `tokenHash` + encrypted `token`), `expires_at`, `ip_address`, `user_agent`, `active_organization_id`, `active_team_id`, `created_at`, `updated_at`. Expired rows are skipped. |
| `organization` | `organization` | Copy all fields. `logo` → `logo`, `metadata` as JSON. |
| `member` | `member` | Copy as is. |
| `invitation` | `invitation` | Copy as is, every status. Pending invitations stay acceptable until their own `expires_at`. |
| `team` | `team` | Copy `id`, `name`, `organization_id`, dates. `member_count` is dropped (derived). |
| `team_member` | `team_member` | Copy `id`, `team_id`, `user_id`, `created_at`. `membership_key` is dropped. |
| `organization_role` | `organization_role` | `permission` is parsed from its JSON string. Rows naming resources outside section 8.2 are imported but reported. |
| `jwks` | `signing_key` (public only, retired) | Better Auth keys are EdDSA by default and wrapped in XChaCha20 under the secret. Their private keys are **not** imported. Their public JWKs are imported as retired keys with `expiresAt = cutover + 15 min`, so outstanding tokens keep verifying where Ed25519 is available (ES384 keys from `iam-better-auth` after PR #707 verify everywhere). iam-base mints a fresh ES384 key on first start. In FIPS mode the conformance check `fips.jwks.rotation` (all published keys ES384) therefore fails until imported EdDSA keys expire, 15 minutes after cutover; run it after that window. |
| `verification` | none | OAuth state and pending password-reset tokens are not imported. A reset link mailed before cutover stops working and the user asks again. Verification links keep working because they are stateless JWTs signed with the same secret. |

## 12. Cutover: what users notice

**What carries over.**
- **Sessions survive.** Keep `BETTER_AUTH_SECRET` and import unexpired sessions, and existing `better-auth.session_token` cookies keep working. Cookie names and the HMAC format are identical.
- **Passwords survive.** Each user's first sign-in after cutover rehashes them.

**What breaks once.**
- **In-flight Google sign-ins fail once.** A user who clicked "Sign in with Google" in the minutes before cutover returns to a state iam-base does not have, because state records are not imported. They land on `/error?error=state_mismatch` and must click again. The window is at most 10 minutes.
- **Pending password-reset links stop working.** Reset tokens are not imported (section 11). The user asks for a new link. Verification links keep working.
- **Cached JWTs can fail for up to 15 minutes.** Tokens signed by Better Auth's EdDSA key are still valid for at most 15 minutes. Non-FIPS verifiers accept them through the retired public key. FIPS verifiers may reject Ed25519. The frontend templates call `/token` before each API call, so they recover on the next request. Long-lived callers that cache a JWT see 401/403 until they refetch.

**Unchanged.**
- Frontends, SDKs, the CLI's cookie handling, and other services' JWKS URLs and claim reads.
- Other services' role and permission checks. iam-base serves iam-better-auth's organization-scoped surfacing routes (`GET /user/:id/organizations/:organizationId/sessions/:sessionId/surface-roles` and `.../surface-permissions`, HMAC), backed by `auth_member` and the session. The generated `createSurfaceRoles`/`createSurfacePermissions` use them, uncached, when the JWT carries `activeOrganizationId` and `sessionId`, and fall back to directory roles otherwise. Built-in roles map to platform permissions as in section 8.2; a custom role contributes its `platform` statement.

**Rollback.** Redeploying the previous release works on the unchanged Better Auth tables. Everything from before cutover is there. Lost: sessions created in iam-base after cutover (those users sign in again), password changes and resets made after cutover (the pre-cutover password works again), accounts created after cutover (they have no Better Auth credential), and organization, member, invitation, team and role changes made after cutover. Profile changes survive because `user` is shared. Switching back later resumes a finalized import when Better Auth's tables changed after `finalized_at`: rows created during the rollback are inserted and sessions signed out are removed; rows iam-base already has are not overwritten (a password changed on Better Auth during the rollback does not carry over).

## 13. What cannot stay wire-compatible under FIPS

| Area | Better Auth | iam-base | Effect |
|---|---|---|---|
| JWT `alg` and JWKS key type | EdDSA / OKP Ed25519 (Better Auth's default; `iam-better-auth` signs ES384 since PR #707) | ES384 / EC P-384 | Verifiers must accept ES384. framework/core and framework-rs already do. Anything pinned to EdDSA breaks. None found in the repo. Against the current `iam-better-auth` this row is no longer a difference. |
| Encrypted cookies or state (cookie cache, `storeStateStrategy: "cookie"`) | XChaCha20-Poly1305 | AES-256-GCM with HKDF keys | Not used by the current configuration, so there is no live effect. If enabled later, Better Auth-issued values do not decrypt; they fail once and are re-issued. |
| JWKS private key at rest | XChaCha20-wrapped JWK | AES-256-GCM-encrypted PKCS#8 | Private keys are not portable. A new key is minted at cutover (section 11). |
| Password hash at rest | scrypt | PBKDF2 | Invisible on the wire. Hashes are converted at sign-in. |
| Google `idToken` sign-in body | supported | 401 `INVALID_TOKEN` | No caller. Listed as an intentional gap. |
| `ROLE_NOT_FOUND` error | message only, no `code` | adds `code` | A superset; clients reading `message` are unaffected. |

Everything else in section 9 is tagged `wire` in the suite and must match.

## 14. Test-only hooks

Some checks need state that has no public endpoint. The service exposes hooks under `{base}/__conformance/` **only** when both of these hold:
- `IAM_CONFORMANCE_HOOKS_TOKEN` is set and non-empty.
- `NODE_ENV`/`ENV` is not `production`. With the token set in production, the service refuses to start.

Every hook call must carry `x-conformance-token: <token>`. Without it the response is 401. With hooks disabled, the routes are 404.

| Hook | Request | Response | Effect |
|---|---|---|---|
| verify email | `POST /__conformance/verify-email` `{email}` | `{"status": true}` | Sets `emailVerified = true`. Sessions created afterwards see it; the suite signs in again after calling it. |
| seed user | `POST /__conformance/seed-user` `{email, name, firstName, lastName, emailVerified?, passwordHash}` | `{"userId": "<id>"}` | Creates a user with a credential holding `passwordHash` **verbatim**, in any format from section 7. |
| read hash | `GET /__conformance/password-hash?email=` | `{"hash": "<stored hash>"}` | Returns the decrypted stored hash. |
| rotate key | `POST /__conformance/rotate-signing-key` | `{"kid": "<new kid>"}` | Mints a new signing key and retires the current one, which stays published. |

- The verify-email hook stays for environments without the email gateway. With the gateway, the suite verifies through the real flow instead (`IAM_CONFORMANCE_EMAIL_MOCK_URL`, section 16) and does not need the hook for it.
- The reference Better Auth has no hooks. For the baseline run only, the suite can flip `email_verified` in the reference database through `IAM_CONFORMANCE_REFERENCE_PSQL`.

## 15. Decisions and remaining questions

Decided (2026-12-04):
1. **Owner permissions.** Better Auth's default organization statements are merged with the platform statement (section 8.2). The fix to `iam-better-auth` ships in its own PR. The baseline patch stays until that PR lands (section 1).
2. **Google account linking** is normative for both languages, on Better Auth's terms (section 9.3). It overrides the earlier Rust "email claims never link accounts" policy.
3. **Email verification and password reset** are in scope, over the ForkLaunch email gateway when the service has one, and disabled otherwise (section 9.9). Invitations still require a verified email.
4. **ES384** in both FIPS and non-FIPS modes (section 1, item 5). This replaces the earlier ES256 decision: the 2026 NSA advisory flags P-256, and `iam-better-auth` moved to ES384 in PR #707.
5. **Mobile (`expoClient`)** stays out of scope and is listed in section 9.10.

Still open:
1. **Invitation emails.** Neither service sends one (`sendInvitationEmail` is not configured). With the gateway in place it would be a small addition. It is not part of this contract.
2. **Reset links across cutover.** Pending password-reset tokens are not imported (section 11). If that matters, the importer can copy unexpired `reset-password:*` rows, hashing their tokens.

## 16. Conformance suite

**Location.** `framework-rs/parity/iam-auth-conformance/`.

| File | Contents |
|---|---|
| `conformance.mjs` | The suite. Node 20 or later; its only dependency is `jose` 6.2.19, pinned in the local `package.json` and `package-lock.json`. |
| `vectors/` | Better Auth 1.7.29 password, cookie, JWT and symmetric-encryption vectors, plus `fips-passwords.json`. `generate-better-auth-vectors.mjs` regenerates them from an installed Better Auth. |
| `baseline/iam-better-auth-default-org-statements.patch` | The access-control fix from section 1. Not needed once the separate `iam-better-auth` fix PR is on main. |
| `baseline/iam-better-auth-email-gateway.patch` | Gives `iam-better-auth` verification and reset over the email gateway (section 1, item 3), for the email baseline. |

**Coverage.** 70 wire checks and 8 fips checks, run in one flow:
- service basics, CORS and origin checks;
- sign-up, including errors, cookie attributes and cookie HMAC bytes;
- sign-in, including wrong password, unknown email, case-insensitivity and `rememberMe: false`;
- session reads, tampered and unsigned cookies, list and revoke;
- user update;
- JWT issue and JWKS verification with JOSE, and tamper rejection;
- organization create, list, set-active (with the JWT claim), update, full read and permissions;
- invitations: create, duplicate, unknown role, unverified, wrong recipient, read, accept, reject, cancel;
- members and role changes;
- the full team lifecycle and the full dynamic-role lifecycle;
- Google sign-in start (URL, PKCE, state cookie, HMAC), untrusted callback, unknown provider, bad-state callback;
- password change with session revocation;
- email, without a gateway: `VERIFICATION_EMAIL_NOT_ENABLED`, `RESET_PASSWORD_DISABLED`, and token routes refusing;
- email, with a gateway: verification email on sign-up (HS256 token and its claims, verified with the secret), send-verification-email rules, verify-email success, redirect and errors, and the full password reset (24-char token, redirect, length check, single use, sign-in with the new password, sessions kept);
- sign-out cookie clearing and replay;
- FIPS: the ES384 JWT, canonical hash format after sign-up and change, rehash of four legacy formats, and key rotation with the previous key still published.

### How to run

```sh
npm ci --prefix framework-rs/parity/iam-auth-conformance
IAM_BASE_URL=http://localhost:8000 \
IAM_TRUSTED_ORIGIN=http://localhost:3001 \
IAM_CONFORMANCE_SECRET="$BETTER_AUTH_SECRET" \
IAM_GOOGLE_CLIENT_ID="$GOOGLE_CLIENT_ID" \
IAM_CONFORMANCE_TAGS=wire,fips IAM_EXPECT_FIPS=1 \
IAM_CONFORMANCE_HOOKS_TOKEN=<token configured on the service> \
  node framework-rs/parity/iam-auth-conformance/conformance.mjs
```

- The exit code is non-zero if any check fails. A check whose prerequisite or optional input is missing is reported as SKIP with the reason.
- `IAM_CONFORMANCE_REPORT=<file>` writes a JSON report.
- `IAM_CONFORMANCE_VERBOSE=1` prints the failing exchange.
- `IAM_CONFORMANCE_EMAIL_MOCK_URL=<gateway mock base URL>` says the service has the email gateway and that it points at this mock (`npx -p @forklaunch/core forklaunch-gateway-mock`, or the `forklaunch infra add` docker-compose service). The suite reads mail from `GET /__mock/email/messages?to=`. Leave it unset for a service with no gateway; `email.disabled` then runs and the four gateway checks skip.

**Acceptance bar** for each iam-base implementation:
- Run 1, with FIPS on (`IAM_EXPECT_FIPS=1`, hooks on), with the email gateway (`IAM_CONFORMANCE_EMAIL_MOCK_URL` set): 0 failures and exactly one skip, `email.disabled`.
- Run 2, non-FIPS, with **no** email gateway: 0 failures; the four gateway email checks skip, `email.disabled` passes. The ES384 and canonical-hash checks run in both modes because iam-base always uses them; set `IAM_EXPECT_FIPS=1` for run 2 as well.

### Baseline: wire checks against real Better Auth (2026-12-04)

**Setup.**
- `iam-better-auth` was run from this branch's `blueprint/` on Node 24.2.0 against Postgres 17 in Docker (OrbStack).
- Commands:
  - `pnpm install --frozen-lockfile`
  - `pnpm --filter "@forklaunch/blueprint-iam-better-auth^..." run build`
  - `pnpm run migrate:up`, then `pnpm tsx server.ts`.
- Each run used its own database and port.
- Env:
  - `BETTER_AUTH_URL=http://localhost:<port>`
  - `CORS_ORIGINS=http://localhost:3001`
  - `BETTER_AUTH_SECRET=conformance-secret-not-a-real-secret-0123456789`
  - `GOOGLE_CLIENT_ID=conformance-google-client-id.apps.googleusercontent.com`
  - `GOOGLE_CLIENT_SECRET=<any>`
  - plus the DB, OTEL, `ENCRYPTION_KEY`, `HMAC_SECRET_KEY` and `JWKS_PUBLIC_KEY_URL` variables from `.env.local`.
- The email run (port 8493, database `forklaunch-email`) applied both baseline patches and added `PLATFORM_GATEWAY_URL=http://localhost:18491`, `INSTANCE_ID=iamc-conformance` and `INSTANCE_HMAC_KEY=<test key>`. The gateway mock ran from the installed `@forklaunch/core` 4.6.0 with `PORT=18491` and `MOCK_INSTANCE_HMAC_KEY` set to the same key, so it checked the service's request signatures.

**Command**, with the access-control patch applied (port 8492, database `forklaunch-patched`):

```sh
IAM_BASE_URL=http://localhost:8492 \
IAM_CONFORMANCE_SECRET=conformance-secret-not-a-real-secret-0123456789 \
IAM_GOOGLE_CLIENT_ID=conformance-google-client-id.apps.googleusercontent.com \
IAM_CONFORMANCE_REFERENCE_PSQL="docker exec -i iamc-pg psql -U postgresql -d forklaunch-patched" \
  node framework-rs/parity/iam-auth-conformance/conformance.mjs
```

**Results.**

| Run | Result |
|---|---|
| **Both patches, email gateway + mock** (8493, `IAM_CONFORMANCE_EMAIL_MOCK_URL=http://localhost:18491`, no psql, no hooks) | **wire: 69 pass, 0 fail, 1 skip** (`email.disabled`, by design). Invitees were verified through real verification emails. fips: 8 skip (tag not selected). |
| Access-control patch only, no gateway, with the psql adapter (8492) | **wire: 66 pass, 0 fail, 4 skip** (the four gateway email checks). `email.disabled` passes: both disabled 400s match. |
| Access-control patch only, no gateway, without the psql adapter | wire: 55 pass, 0 fail, 15 skip. The extra skips need a verified invitee. |
| **Unpatched** `iam-better-auth` (8491, psql adapter against `forklaunch-dev`) | wire: 46 pass, 6 fail, 18 skip. The 6 failures are the access-control bug: `org.update`, `org.has-permission`, `invite.create`, `invite.unknown-role`, `invite.reject` and `invite.cancel` return 403 `YOU_ARE_NOT_ALLOWED_...` or `success: false` for the owner. The skips depend on `invite.create`, plus the four gateway checks. Once the separate `iam-better-auth` fix PR is on main, this row becomes the 8492 row without any patch. |
| Email run with `IAM_CONFORMANCE_TAGS=wire,fips IAM_EXPECT_FIPS=1`, no hooks | wire: 69 pass, 1 skip. fips: 1 fail (the JWT check, then `fips.jwt.es256`: Better Auth signed EdDSA, as expected), 7 skip (need hooks). This run predates PR #707 and the move to ES384; `iam-better-auth` on main now signs ES384, so `fips.jwt.es384` would pass against it, and the hash and rotation checks are what tell Better Auth and a FIPS service apart. |

**Two wire checks were corrected against the reference while the suite was built.**
- A missing `firstName` is `MISSING_FIELD`, not `VALIDATION_ERROR`.
- The OAuth `state` alphabet includes `-` and `_`.

**The psql adapter mirrors a contract hook.** It flips `email_verified` only, which is what the `verify-email` hook does.

**Probed while adding the email checks** (all against the email run): the unauthenticated `send-verification-email` takes 500 ms whether or not the address exists; an untrusted `callbackURL` on `verify-email` is 403 `INVALID_CALLBACK_URL` and an untrusted `redirectTo` on `request-password-reset` is 403 `INVALID_REDIRECT_URL`; `GET /reset-password/:token` without `callbackURL` is 400 `VALIDATION_ERROR`; a reset does not end existing sessions.
