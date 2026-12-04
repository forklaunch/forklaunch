# @forklaunch/infrastructure-redis

## 1.6.0

### Minor Changes

- dd2a1ad: `RedisTtlCache` keeps every key and queue name under the app's key prefix on a shared Redis. The prefix defaults to the platform's `REDIS_KEY_PREFIX` (or `FORKLAUNCH_REDIS_KEY_PREFIX`); pass `{ keyPrefix }` as a new optional sixth constructor argument to override it, or `''` to turn it off. Keys come back un-prefixed, so callers are unchanged. Before this, every cache write on a shared-pool Redis was refused with NOPERM: the pool's ACL only admits `<prefix>:*`. Prefix listings (`listKeys`, and `readBatchRecords`/`peekBatchRecords` given a prefix) now use `SCAN` instead of `KEYS`, which shared-pool ACLs deny as `@dangerous`. New: `redisKeyPrefix()` and `getKeyPrefix()`. `getClient()` still returns the raw client, which does not prefix.

## 1.5.1

### Patch Changes

- Updated dependencies [8c17154]
- Updated dependencies
  - @forklaunch/core@4.1.1
  - @forklaunch/common@2.0.0

## 1.5.0

### Minor Changes

- d612dd6: BREAKING: an HMAC-signed request (`auth: { hmac }`, internal service-to-service routes) is now accepted only once. Its timestamp must be within 5 minutes of the server clock in either direction, its signature is compared in constant time, and its nonce cannot be reused inside that window; a missing or malformed timestamp is a 401 and an unknown key id a 403. Who is affected: callers whose clock is more than 5 minutes off, and hand-written signers that reuse a nonce or cache the `authorization` header across requests (the framework signers, `generateHmacAuthHeaders` and `universalSdk({ hmac })`, already sign every request freshly). Fix: sync clocks, and sign every request, including retries, with a new timestamp and nonce; the window is configurable with `hmac: { secretKeys, maxSkewMs }`. Multi-instance apps must act: used nonces are remembered in process memory by default, which protects a single process only, so an app running several copies needs a shared store, `hmac: { secretKeys, nonceStore: redisTtlCache }`. `TtlCache` gains an optional atomic `putRecordIfAbsent`, implemented by `RedisTtlCache` with `SET NX PX`, and the nonce store uses it; a cache without it still works but falls back to a non-atomic check followed by a write. A custom store can implement `HmacNonceStore` (`claim(key, ttlMs)`). `maxSkewMs` and `nonceStore` are also accepted by `bindRuntimeAuth`. The HMAC failure debug log no longer contains the expected signature or the request body.

### Patch Changes

- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [e9d7bdd]
  - @forklaunch/core@4.0.0

## 1.4.22

### Patch Changes

- 49e1bb2: Read `v4` field envelopes. Native (Rust) cache and object-store writers seal records as randomized, stamped `v4` envelopes; the TypeScript readers only recognized `v1`–`v3` and returned the ciphertext as the value.

## 1.4.21

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.
- Updated dependencies [de09443]
- Updated dependencies [ec6f0f5]
- Updated dependencies
- Updated dependencies [7c27cfb]
  - @forklaunch/core@3.2.0
  - @forklaunch/common@1.2.32

## 1.4.20

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.
- Updated dependencies [e36cfd2]
- Updated dependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/core@3.1.0
  - @forklaunch/common@1.2.31

## 1.4.19

### Patch Changes

- Refresh dependencies to their latest versions, including @mikro-orm 7.2.3, so apps resolve a single copy of MikroORM with core.
- Updated dependencies
  - @forklaunch/common@1.2.30
  - @forklaunch/core@3.0.1

## 1.4.18

### Patch Changes

- Refresh dependencies to their latest versions (`pnpm up:packages`).
- Updated dependencies
- Updated dependencies
- Updated dependencies
- Updated dependencies [f2b6357]
  - @forklaunch/core@3.0.0
  - @forklaunch/common@1.2.29

## 1.4.17

### Patch Changes

- Refresh every framework dependency to its current release.

  A routine sweep (`pnpm run up:packages`), taken as one wave rather than a
  package at a time. `workspace:^` is frozen into a concrete range at publish,
  so a package published ahead of its siblings pins the PREVIOUS version of
  them and consumers resolve two copies — which is the whole class of bug
  #311 and #331 existed to clear. Releasing the set together is what keeps
  that from coming back.

  `@mikro-orm/*` is deliberately NOT moved: framework and blueprint are both
  on 7.2.1 exactly, and they only stay that way if they move together.

- Updated dependencies
  - @forklaunch/common@1.2.28
  - @forklaunch/core@2.1.1

## 1.4.15

### Patch Changes

- Refresh dependencies to their latest published versions.

  `@mikro-orm/*` moves from 7.1.15 to 7.2.1 in every package that pins it,
  as one step: the framework, the blueprint and the CLI's scaffold constants
  all agree on a single MikroORM version, so a freshly generated app resolves
  exactly one copy (the duplicate-package type errors from mixed pins are the
  reason it is pinned exactly). `@aws-sdk/client-s3` 3.1131 → 3.1136 in
  infrastructure-s3. The rest is devDependency movement; `@types/node` 26.6
  added `Socket.server`, which the Bun socket shim in express now declares.

  Packages with only devDependency changes release too, so the whole
  framework carries one MikroORM version on npm.

- Updated dependencies
  - @forklaunch/core@1.6.2
  - @forklaunch/common@1.2.27

## 1.4.14

### Patch Changes

- **Encryption key ring and rotation sweep.**

  `FieldEncryptor` now holds a ring: the current key plus any number of
  previous keys (`new FieldEncryptor(key, { previousKeys })`, or
  `FieldEncryptor.fromEnv()` reading `ENCRYPTION_KEY` and
  `LEGACY_ENCRYPTION_KEYS`). Writes use the current key; reads try the current
  key and then each previous key, so `ENCRYPTION_KEY` can change without a
  downtime window. Single-key behaviour and the on-disk `v2:` format are
  unchanged.

  - `open()` reports which key opened a value (by fingerprint) and whether a
    rewrite would change it; `needsRotation()`, `rotate()`, `keyIds`,
    `withPreviousKeys()`, `withFormat()`.
  - New `v3:{keyId}:{iv}:{tag}:{data}` envelope, opt-in via
    `ENCRYPTION_FORMAT=v3`: reads resolve the key directly, a missing key fails
    by name, and `countValuesByKeyId()` answers "can this key be dropped?"
    without decrypting. Every reader (`EncryptedType`, the redis cache, the S3
    store) accepts all three envelopes.
  - `reencryptEncryptedColumns()` is the rotation sweep for migrations: walks
    every entity with `pii`/`phi`/`pci` fields, rewrites what is still under a
    previous key with the same tenant it was written with, tries every known
    organization as a fallback tenant, and reports per table.

  See `docs/compliance/key-rotation.md` for the three-step rotation.

- Updated dependencies
  - @forklaunch/core@1.6.0

## 1.4.13

### Patch Changes

- Release the framework set together so every package depends on the same
  `@forklaunch/core`.

  `core` was bumped to pin `@mikro-orm/*` exactly, but `express`, `hyper-express`,
  `ws` and the `infrastructure-*` packages were still published against the
  previous `core`. A consumer therefore resolved two copies of
  `@forklaunch/core`, and through them two copies of `@mikro-orm/core` — which is
  the duplication the `core` bump exists to remove. `EntityManager` and
  `EntitySchema` carry a `#private` brand, so two copies are structurally
  incompatible and the consumer stops compiling.

  No source changes here; these packages move so the set stays internally
  consistent.

- Updated dependencies
  - @forklaunch/common@1.2.26

## 1.4.12

### Patch Changes

- Release the rest of the workspace alongside the dependency refresh, so every
  published package moves together on this pass.

  `up:packages` reached these differently than the five that changed runtime
  dependencies: `universal-sdk`, `ws` and `infrastructure-redis` picked up
  devDependency movement only (`jest` 30.4.2 → 30.5.0), and `bunrun`, `common`,
  `internal` and `testing` saw no manifest change at all. Their emitted output is
  therefore unchanged.

  They are released regardless to keep the whole set on one refresh, rather than
  leaving consumers to work out which packages a given update did and did not
  touch.

- Updated dependencies
  - @forklaunch/common@1.2.25

## 1.4.11

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.24
  - @forklaunch/core@1.5.16

## 1.4.6

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/common@1.2.20
  - @forklaunch/core@1.5.4

## 1.4.5

### Patch Changes

- 92c06f9: dep upgrades
- Updated dependencies [92c06f9]
  - @forklaunch/common@1.2.19
  - @forklaunch/core@1.5.3

## 1.4.4

### Patch Changes

- update dependency versions
- Updated dependencies
  - @forklaunch/common@1.2.18
  - @forklaunch/core@1.5.2

## 1.4.3

### Patch Changes

- Update internal versions and allow ZodType early release
- Updated dependencies
  - @forklaunch/common@1.2.17
  - @forklaunch/core@1.5.1

## 1.4.2

### Patch Changes

- Export wrapEmWithTenantContext for tenant based filtering
- Updated dependencies
  - @forklaunch/core@1.5.0
  - @forklaunch/common@1.2.16

## 1.4.1

### Patch Changes

- chore: update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.15
  - @forklaunch/core@1.4.1

## 1.4.0

### Minor Changes

- Encryption and decryption now take tenant id as a first party compliance input

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.4.0

## 1.3.15

### Patch Changes

- update enum logic
- Updated dependencies
  - @forklaunch/common@1.2.14
  - @forklaunch/core@1.3.17

## 1.3.14

### Patch Changes

- Update packages and enum constraint fix
- Updated dependencies
  - @forklaunch/common@1.2.13
  - @forklaunch/core@1.3.16

## 1.3.13

### Patch Changes

- sync changes across packages
- Updated dependencies
  - @forklaunch/common@1.2.12
  - @forklaunch/core@1.3.15

## 1.3.12

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.14

## 1.3.11

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.13

## 1.3.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.12

## 1.3.9

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.11

## 1.3.8

### Patch Changes

- Align package vers
- Updated dependencies
  - @forklaunch/common@1.2.11
  - @forklaunch/core@1.3.10

## 1.3.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.9

## 1.3.6

### Patch Changes

- fix nested app and router
- Updated dependencies
  - @forklaunch/common@1.2.10
  - @forklaunch/core@1.3.8

## 1.3.5

### Patch Changes

- Perf improvement
- Updated dependencies
  - @forklaunch/common@1.2.9
  - @forklaunch/core@1.3.7

## 1.3.4

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/common@1.2.8
  - @forklaunch/core@1.3.6

## 1.3.3

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.5

## 1.3.2

### Patch Changes

- export consolidated retention logic
- Updated dependencies
  - @forklaunch/common@1.2.7
  - @forklaunch/core@1.3.4

## 1.3.1

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.3

## 1.3.0

### Minor Changes

- Encryptor required on redis and s3

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.2.6
  - @forklaunch/core@1.3.2

## 1.2.11

### Patch Changes

- Make private fields respect interfaces
- Updated dependencies
  - @forklaunch/common@1.2.5
  - @forklaunch/core@1.3.1

## 1.2.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.0

## 1.2.9

### Patch Changes

- up packages
- Updated dependencies
  - @forklaunch/common@1.2.4
  - @forklaunch/core@1.2.9

## 1.2.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.8

## 1.2.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.7

## 1.2.6

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.6

## 1.2.5

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/common@1.2.3
  - @forklaunch/core@1.2.5

## 1.2.4

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.4

## 1.2.3

### Patch Changes

- tenant and rls configuration
- Updated dependencies
  - @forklaunch/common@1.2.2
  - @forklaunch/core@1.2.3

## 1.2.2

### Patch Changes

- fix compliance entity
- Updated dependencies
  - @forklaunch/common@1.2.1
  - @forklaunch/core@1.2.2

## 1.2.1

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.2.1

## 1.2.0

### Minor Changes

- Validator 25% performance uptick and cleaner Config Injector syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.2.0
  - @forklaunch/core@1.2.0

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption
- Updated dependencies
  - @forklaunch/common@1.1.8
  - @forklaunch/core@1.1.8

## 1.1.7

### Patch Changes

- More relations covered for compliance entity
- Updated dependencies
  - @forklaunch/common@1.1.7
  - @forklaunch/core@1.1.7

## 1.1.6

### Patch Changes

- Restore MaybeOpt
- Updated dependencies
  - @forklaunch/common@1.1.6
  - @forklaunch/core@1.1.6

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities
- Updated dependencies
  - @forklaunch/common@1.1.5
  - @forklaunch/core@1.1.5

## 1.1.4

### Patch Changes

- improve performance of entity branding
- Updated dependencies
  - @forklaunch/common@1.1.4
  - @forklaunch/core@1.1.4

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing
- Updated dependencies
  - @forklaunch/common@1.1.3
  - @forklaunch/core@1.1.3

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)
- Updated dependencies
  - @forklaunch/common@1.1.2
  - @forklaunch/core@1.1.2

## 1.1.1

### Patch Changes

- add compliance utilities
- Updated dependencies
  - @forklaunch/common@1.1.1
  - @forklaunch/core@1.1.1

## 1.1.0

### Minor Changes

- retention policy update

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.1.0
  - @forklaunch/core@1.1.0

## 1.0.13

### Patch Changes

- patch working"
- Updated dependencies
  - @forklaunch/common@1.0.13
  - @forklaunch/core@1.0.13

## 1.0.12

### Patch Changes

- try removing return type to let inference take over
- Updated dependencies
  - @forklaunch/common@1.0.12
  - @forklaunch/core@1.0.12

## 1.0.11

### Patch Changes

- refinement
- Updated dependencies
  - @forklaunch/common@1.0.11
  - @forklaunch/core@1.0.11

## 1.0.10

### Patch Changes

- store property as internal property instead of branding
- Updated dependencies
  - @forklaunch/common@1.0.10
  - @forklaunch/core@1.0.10

## 1.0.9

### Patch Changes

- branding fixes
- Updated dependencies
  - @forklaunch/common@1.0.9
  - @forklaunch/core@1.0.9

## 1.0.8

### Patch Changes

- remove brand from entity
- Updated dependencies
  - @forklaunch/common@1.0.8
  - @forklaunch/core@1.0.8

## 1.0.7

### Patch Changes

- inconsistent state
- Updated dependencies
  - @forklaunch/common@1.0.7
  - @forklaunch/core@1.0.7

## 1.0.6

### Patch Changes

- string brand instead of symbol
- Updated dependencies
  - @forklaunch/common@1.0.6
  - @forklaunch/core@1.0.6

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands
- Updated dependencies
- Updated dependencies
  - @forklaunch/common@1.0.5
  - @forklaunch/core@1.0.5

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities
- Updated dependencies
  - @forklaunch/common@1.0.4
  - @forklaunch/core@1.0.4

## 1.0.3

### Patch Changes

- Update packages and fix entity type
- Updated dependencies
  - @forklaunch/common@1.0.3
  - @forklaunch/core@1.0.3

## 1.0.2

### Patch Changes

- Fix type agreement
- Updated dependencies
  - @forklaunch/common@1.0.2
  - @forklaunch/core@1.0.2

## 1.0.1

### Patch Changes

- Version thrash
- Updated dependencies
  - @forklaunch/common@1.0.1
  - @forklaunch/core@1.0.1

## 1.0.0

### Major Changes

- Compliance features first party

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.0.0
  - @forklaunch/common@1.0.0

## 0.5.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/common@0.7.5
  - @forklaunch/core@0.19.5

## 0.5.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/common@0.7.4
  - @forklaunch/core@0.19.4

## 0.5.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/common@0.7.3
  - @forklaunch/core@0.19.3

## 0.5.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/common@0.7.2
  - @forklaunch/core@0.19.2

## 0.5.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/common@0.7.1
  - @forklaunch/core@0.19.1

## 0.5.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.7.0
  - @forklaunch/core@0.19.0

## 0.4.52

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/common@0.6.38
  - @forklaunch/core@0.18.15

## 0.4.51

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.14
  - @forklaunch/common@0.6.37

## 0.4.50

### Patch Changes

- actually fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.13

## 0.4.49

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.12

## 0.4.48

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/common@0.6.36
  - @forklaunch/core@0.18.11

## 0.4.47

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.10

## 0.4.46

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.9

## 0.4.45

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/common@0.6.35
  - @forklaunch/core@0.18.8

## 0.4.44

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/common@0.6.34
  - @forklaunch/core@0.18.7

## 0.4.43

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/common@0.6.33
  - @forklaunch/core@0.18.6

## 0.4.42

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/common@0.6.32
  - @forklaunch/core@0.18.5

## 0.4.41

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/common@0.6.31
  - @forklaunch/core@0.18.4

## 0.4.40

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/common@0.6.30
  - @forklaunch/core@0.18.3

## 0.4.39

### Patch Changes

- WS actually working probably, and package bumps
- Updated dependencies
  - @forklaunch/common@0.6.29
  - @forklaunch/core@0.18.2

## 0.4.38

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/common@0.6.28
  - @forklaunch/core@0.18.1

## 0.4.37

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.0

## 0.4.36

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27
  - @forklaunch/core@0.17.3

## 0.4.35

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/common@0.6.26
  - @forklaunch/core@0.17.2

## 0.4.34

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/common@0.6.25
  - @forklaunch/core@0.17.1

## 0.4.33

### Patch Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk
- Updated dependencies
  - @forklaunch/core@0.17.0
  - @forklaunch/common@0.6.24

## 0.4.32

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/common@0.6.23
  - @forklaunch/core@0.16.1

## 0.4.31

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.16.0

## 0.4.30

### Patch Changes

- fix hyper express header, fix tests
- Updated dependencies
  - @forklaunch/common@0.6.22
  - @forklaunch/core@0.15.12

## 0.4.29

### Patch Changes

- Update package versions, and add x-powered-by forklaunch
- Updated dependencies
  - @forklaunch/common@0.6.21
  - @forklaunch/core@0.15.11

## 0.4.28

### Patch Changes

- update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.20
  - @forklaunch/core@0.15.10

## 0.4.27

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.15.9

## 0.4.26

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.6.19
  - @forklaunch/core@0.15.8

## 0.4.25

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings
- Updated dependencies
  - @forklaunch/common@0.6.18
  - @forklaunch/core@0.15.7

## 0.4.24

### Patch Changes

- Update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.17
  - @forklaunch/core@0.15.6

## 0.4.23

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.6.16
  - @forklaunch/core@0.15.5

## 0.4.22

### Patch Changes

- Minor bugfixes and package version bumps
- Updated dependencies
  - @forklaunch/common@0.6.15
  - @forklaunch/core@0.15.4

## 0.4.21

### Patch Changes

- package upgrade
- Updated dependencies
  - @forklaunch/common@0.6.14
  - @forklaunch/core@0.15.3

## 0.4.20

### Patch Changes

- upgrade package dependencies and add global options to nested routers
- Updated dependencies
  - @forklaunch/common@0.6.13
  - @forklaunch/core@0.15.2

## 0.4.19

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk
- Updated dependencies
  - @forklaunch/common@0.6.12
  - @forklaunch/core@0.15.1

## 0.4.18

### Patch Changes

- Set the stage for improved universal sdk performance, and update internal packages
- Updated dependencies
  - @forklaunch/core@0.15.0
  - @forklaunch/common@0.6.11

## 0.4.17

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.10
  - @forklaunch/core@0.14.16

## 0.4.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.15

## 0.4.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.14

## 0.4.14

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.13

## 0.4.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.12

## 0.4.12

### Patch Changes

- update internal packages and loosen global auth constraint
- Updated dependencies
  - @forklaunch/common@0.6.9
  - @forklaunch/core@0.14.11

## 0.4.11

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.8
  - @forklaunch/core@0.14.11

## 0.4.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.10

## 0.4.9

### Patch Changes

- slight hmac token creation signature change
- Updated dependencies
  - @forklaunch/common@0.6.7
  - @forklaunch/core@0.14.9

## 0.4.8

### Patch Changes

- Update packages and expose hmac key creation function
- Updated dependencies
  - @forklaunch/common@0.6.6
  - @forklaunch/core@0.14.8

## 0.4.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.7

## 0.4.6

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.5
  - @forklaunch/core@0.14.6

## 0.4.5

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.14.5

## 0.4.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules
- Updated dependencies
  - @forklaunch/common@0.6.4
  - @forklaunch/core@0.14.4

## 0.4.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions
- Updated dependencies
  - @forklaunch/common@0.6.3
  - @forklaunch/core@0.14.3

## 0.4.2

### Patch Changes

- toDto -> toDomain
- Updated dependencies
  - @forklaunch/common@0.6.2
  - @forklaunch/core@0.14.2

## 0.4.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types
- Updated dependencies
  - @forklaunch/common@0.6.1
  - @forklaunch/core@0.14.1

## 0.4.0

### Minor Changes

- remove class based mappers

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.6.0
  - @forklaunch/core@0.14.0

## 0.3.9

### Patch Changes

- add mappers as functions
- Updated dependencies
  - @forklaunch/common@0.5.8
  - @forklaunch/core@0.13.9

## 0.3.8

### Patch Changes

- One more attempt at performance bump
- Updated dependencies
  - @forklaunch/common@0.5.7
  - @forklaunch/core@0.13.8

## 0.3.7

### Patch Changes

- prettify req init for slightly faster sdk access
- Updated dependencies
  - @forklaunch/common@0.5.6
  - @forklaunch/core@0.13.7

## 0.3.6

### Patch Changes

- attempt to make sdk pathing more efficient
- Updated dependencies
  - @forklaunch/common@0.5.5
  - @forklaunch/core@0.13.6

## 0.3.5

### Patch Changes

- zod validator regex relaxation for email
- Updated dependencies
  - @forklaunch/common@0.5.4
  - @forklaunch/core@0.13.5

## 0.3.4

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel
- Updated dependencies
  - @forklaunch/common@0.5.3
  - @forklaunch/core@0.13.4

## 0.3.3

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.5.2
  - @forklaunch/core@0.13.3

## 0.3.2

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.13.2

## 0.3.1

### Patch Changes

- bump internal packages
- Updated dependencies
  - @forklaunch/common@0.5.1
  - @forklaunch/core@0.13.1

## 0.3.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.5.0
  - @forklaunch/core@0.13.0

## 0.2.11

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.3

## 0.2.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.2

## 0.2.9

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.1

## 0.2.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.12.0

## 0.2.7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.4.6
  - @forklaunch/core@0.11.7

## 0.2.6

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.6

## 0.2.5

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version
- Updated dependencies
  - @forklaunch/common@0.4.5
  - @forklaunch/core@0.11.5

## 0.2.4

### Patch Changes

- Upgrade internal dependencies
- Updated dependencies
  - @forklaunch/common@0.4.4
  - @forklaunch/core@0.11.4

## 0.2.3

### Patch Changes

- SDK client types simplified for better performance
- Updated dependencies
  - @forklaunch/core@0.11.3

## 0.2.2

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.2

## 0.2.1

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.1

## 0.2.0

### Minor Changes

- Auth types are now propogated to live sdk types

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.11.0
  - @forklaunch/common@0.4.3

## 0.1.4

### Patch Changes

- remove enum from all packages for erasable syntax
- Updated dependencies
  - @forklaunch/common@0.4.2
  - @forklaunch/core@0.10.4

## 0.1.3

### Patch Changes

- @forklaunch/core@0.10.3

## 0.1.2

### Patch Changes

- @forklaunch/core@0.10.2

## 0.1.1

### Patch Changes

- node types version upgrade
- Updated dependencies
  - @forklaunch/common@0.4.1
  - @forklaunch/core@0.10.1

## 0.1.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.4.0
  - @forklaunch/core@0.10.0

## 0.0.30

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.22

## 0.0.29

### Patch Changes

- change dtoMapper to Mapper
- Updated dependencies
  - @forklaunch/common@0.3.14
  - @forklaunch/core@0.9.21

## 0.0.28

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.20

## 0.0.27

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.19

## 0.0.26

### Patch Changes

- create internal package for internal utilities
- Updated dependencies
  - @forklaunch/common@0.3.13
  - @forklaunch/core@0.9.18

## 0.0.25

### Patch Changes

- bump package subdependencies
- Updated dependencies
  - @forklaunch/common@0.3.12
  - @forklaunch/core@0.9.17

## 0.0.24

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.16

## 0.0.23

### Patch Changes

- update package deps
- Updated dependencies
  - @forklaunch/core@0.9.15

## 0.0.22

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.14

## 0.0.21

### Patch Changes

- @forklaunch/core@0.9.13

## 0.0.20

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.3.11
  - @forklaunch/core@0.9.12

## 0.0.19

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.11

## 0.0.18

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type
- Updated dependencies
  - @forklaunch/common@0.3.10
  - @forklaunch/core@0.9.10

## 0.0.17

### Patch Changes

- update package dependencies
- Updated dependencies
  - @forklaunch/common@0.3.9
  - @forklaunch/core@0.9.9

## 0.0.16

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.8

## 0.0.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.7

## 0.0.14

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.6

## 0.0.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.5

## 0.0.12

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.4

## 0.0.11

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/core@0.9.3
  - @forklaunch/common@0.3.8

## 0.0.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.2

## 0.0.9

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.7
  - @forklaunch/core@0.9.1

## 0.0.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.9.0

## 0.0.7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.6
  - @forklaunch/core@0.8.8

## 0.0.6

### Patch Changes

- increase package dependency versions
- Updated dependencies
  - @forklaunch/common@0.3.5
  - @forklaunch/core@0.8.7

## 0.0.5

### Patch Changes

- simplify controller types
- Updated dependencies
  - @forklaunch/core@0.8.6

## 0.0.4

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo
- Updated dependencies
  - @forklaunch/common@0.3.4
  - @forklaunch/core@0.8.5

## 0.0.3

### Patch Changes

- update package exports

## 0.0.2

### Patch Changes

- increase package versions
- Updated dependencies
  - @forklaunch/common@0.3.3
  - @forklaunch/core@0.8.4

## 0.0.1

### Patch Changes

- split out infrastructure into separate packages
- Updated dependencies
  - @forklaunch/core@0.8.3
