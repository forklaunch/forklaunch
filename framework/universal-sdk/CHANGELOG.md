# @forklaunch/universal-sdk

## 1.4.2

### Patch Changes

- `safeStringify` now JSON-encodes strings (`safeStringify('123')` is `'"123"'`)
  instead of returning them as-is, so `safeParse(safeStringify(s))` gives back the
  same string. Before, a string that looked like a number, boolean or JSON came
  back as that type; Redis cache values were affected.

  New `toPlainString` for headers, form fields and query values, where a string
  should stay unquoted. The express and hyper-express `setHeader` wrappers, the
  universal SDK and the MCP generator use it, so header, form and query values
  are unchanged on the wire. Mixed-type enum columns keep storing strings
  unquoted, so existing rows still match queries.

  Two outputs do change for strings:
  - A string passed as `body.json` to the universal SDK is now sent as a JSON
    string (quoted). If you were passing pre-serialized JSON text, pass the
    object instead, or it is encoded twice.
  - An MCP tool whose JSON response is a top-level string now shows it quoted,
    as the Rust MCP server already did.

  Cached string values written before this change were stored unquoted. They
  still read back, but one that looks like JSON (`'123'`) reads as that type
  until it is written again. The Rust `JsonRecordCodec` in TypeScript-compatible
  mode now also writes strings as JSON, so both sides agree.

  hyper-express `setHeader` changes for arrays and newlines, to match express:
  - An array value is now sent as one header line per item instead of one value
    joined with `\n`.
  - A header value containing CR, LF or NUL now throws a `TypeError` instead of
    being written to the response, where it could add headers of its own.

  If you call `safeStringify` on a string and expect the raw string back, switch
  to `toPlainString`.

  This is a major version of `@forklaunch/common` so that already published
  packages, which depend on `@forklaunch/common` `^1`, keep the old
  `safeStringify`. Their code still passes header, query and enum values through
  it and would send them quoted. Every package that depends on common is released
  with this change and depends on `^2`.

- Updated dependencies
  - @forklaunch/common@2.0.0

## 1.4.1

### Patch Changes

- 78d65e2: Typed SDK calls accept a `content-type` header on bodyless responses (HEAD, 204, 205, 304) when the operation declares an empty response. Real servers commonly label these; the client previously rejected them as an undeclared content type.
- 48a22be: `hmacSignedFetch` stays assignable to Bun's `typeof fetch`: the signed wrapper now carries `preconnect` and forwards it to the underlying fetch when that fetch has one.
- 303eb29: The portable runtime type-checks its `qs` import with or without `esModuleInterop`, and SSE events whose data is not JSON are delivered as text again.
- 1d79034: `universalSdk({ registryOptions: { raw } })` rejects an invalid in-process registry document at creation again. 1.4.0 deferred every registry error to the first call so an unreachable registry would not fail creation; a supplied document is always reachable.

## 1.4.0

### Minor Changes

- d2319b3: Per-request HMAC signing for internal (`access: 'internal'`) routes. Pass `hmac: { secretKey, keyId? }` to `universalSdk` (or the portable runtime config) and every API request is signed with a fresh timestamp and random nonce over the final method, full URL path (no query) and body bytes. Registry discovery stays unsigned. `createHmacAuthorization` and `hmacSignedFetch` (with the `HmacSigningOptions` type) expose the same signer for hand-written calls; they use Web Crypto, so they run in browsers, Node and Bun. The signed path is the full wire path that `@forklaunch/core` now verifies by default.

  Also: response validation accepts the native integer formats Rust services emit (`int8` to `uint128`, `uint`, `int`) as bounds checks instead of warning about unknown formats, and versioned multipart bodies iterate `FormData` with `forEach` so they work in runtimes without `FormData` iterators.

  Two 1.3.0 regressions are fixed. Creating an SDK no longer fails when the registry is not reachable yet; it loads on the first call, as it did before 1.3.0. Two routes sharing an `operationId` resolve to the last one again, instead of throwing "Duplicate SDK operation path".

## 1.3.0

### Minor Changes

- Shared Rust and TypeScript SDK runtime: portable operations (`x-forklaunch-operation`), response dialects, SSE and multipart transports, registry refresh and query/mutation helpers, used by SDKs generated for Rust services.
- Dependency refresh (from 1.2.30): `@types/node`, `prettier`, `tsup` 9.

## 1.2.31

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.
- Updated dependencies
  - @forklaunch/common@1.2.32

## 1.2.30

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.
- Updated dependencies
  - @forklaunch/common@1.2.31

## 1.2.29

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

## 1.2.28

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
  - @forklaunch/common@1.2.27

## 1.2.27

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

## 1.2.26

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

## 1.2.25

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.24

## 1.2.20

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/common@1.2.20

## 1.2.19

### Patch Changes

- 92c06f9: dep upgrades
- Updated dependencies [92c06f9]
  - @forklaunch/common@1.2.19

## 1.2.18

### Patch Changes

- update dependency versions
- Updated dependencies
  - @forklaunch/common@1.2.18

## 1.2.17

### Patch Changes

- Update internal versions and allow ZodType early release
- Updated dependencies
  - @forklaunch/common@1.2.17

## 1.2.16

### Patch Changes

- Export wrapEmWithTenantContext for tenant based filtering
- Updated dependencies
  - @forklaunch/common@1.2.16

## 1.2.15

### Patch Changes

- chore: update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.15

## 1.2.14

### Patch Changes

- update enum logic
- Updated dependencies
  - @forklaunch/common@1.2.14

## 1.2.13

### Patch Changes

- Update packages and enum constraint fix
- Updated dependencies
  - @forklaunch/common@1.2.13

## 1.2.12

### Patch Changes

- sync changes across packages
- Updated dependencies
  - @forklaunch/common@1.2.12

## 1.2.11

### Patch Changes

- Align package vers
- Updated dependencies
  - @forklaunch/common@1.2.11

## 1.2.10

### Patch Changes

- fix nested app and router
- Updated dependencies
  - @forklaunch/common@1.2.10

## 1.2.9

### Patch Changes

- Perf improvement
- Updated dependencies
  - @forklaunch/common@1.2.9

## 1.2.8

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/common@1.2.8

## 1.2.7

### Patch Changes

- export consolidated retention logic
- Updated dependencies
  - @forklaunch/common@1.2.7

## 1.2.6

### Patch Changes

- Encryptor required on redis and s3
- Updated dependencies
  - @forklaunch/common@1.2.6

## 1.2.5

### Patch Changes

- Make private fields respect interfaces
- Updated dependencies
  - @forklaunch/common@1.2.5

## 1.2.4

### Patch Changes

- up packages
- Updated dependencies
  - @forklaunch/common@1.2.4

## 1.2.3

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/common@1.2.3

## 1.2.2

### Patch Changes

- tenant and rls configuration
- Updated dependencies
  - @forklaunch/common@1.2.2

## 1.2.1

### Patch Changes

- fix compliance entity
- Updated dependencies
  - @forklaunch/common@1.2.1

## 1.2.0

### Minor Changes

- Validator 25% performance uptick and cleaner Config Injector syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.2.0

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption
- Updated dependencies
  - @forklaunch/common@1.1.8

## 1.1.7

### Patch Changes

- More relations covered for compliance entity
- Updated dependencies
  - @forklaunch/common@1.1.7

## 1.1.6

### Patch Changes

- Restore MaybeOpt
- Updated dependencies
  - @forklaunch/common@1.1.6

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities
- Updated dependencies
  - @forklaunch/common@1.1.5

## 1.1.4

### Patch Changes

- improve performance of entity branding
- Updated dependencies
  - @forklaunch/common@1.1.4

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing
- Updated dependencies
  - @forklaunch/common@1.1.3

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)
- Updated dependencies
  - @forklaunch/common@1.1.2

## 1.1.1

### Patch Changes

- add compliance utilities
- Updated dependencies
  - @forklaunch/common@1.1.1

## 1.1.0

### Minor Changes

- retention policy update

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.1.0

## 1.0.13

### Patch Changes

- patch working"
- Updated dependencies
  - @forklaunch/common@1.0.13

## 1.0.12

### Patch Changes

- try removing return type to let inference take over
- Updated dependencies
  - @forklaunch/common@1.0.12

## 1.0.11

### Patch Changes

- refinement
- Updated dependencies
  - @forklaunch/common@1.0.11

## 1.0.10

### Patch Changes

- store property as internal property instead of branding
- Updated dependencies
  - @forklaunch/common@1.0.10

## 1.0.9

### Patch Changes

- branding fixes
- Updated dependencies
  - @forklaunch/common@1.0.9

## 1.0.8

### Patch Changes

- remove brand from entity
- Updated dependencies
  - @forklaunch/common@1.0.8

## 1.0.7

### Patch Changes

- inconsistent state
- Updated dependencies
  - @forklaunch/common@1.0.7

## 1.0.6

### Patch Changes

- string brand instead of symbol
- Updated dependencies
  - @forklaunch/common@1.0.6

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands
- Updated dependencies
- Updated dependencies
  - @forklaunch/common@1.0.5

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities
- Updated dependencies
  - @forklaunch/common@1.0.4

## 1.0.3

### Patch Changes

- Update packages and fix entity type
- Updated dependencies
  - @forklaunch/common@1.0.3

## 1.0.2

### Patch Changes

- Fix type agreement
- Updated dependencies
  - @forklaunch/common@1.0.2

## 1.0.1

### Patch Changes

- Version thrash
- Updated dependencies
  - @forklaunch/common@1.0.1

## 1.0.0

### Major Changes

- Compliance features first party

### Patch Changes

- Updated dependencies
  - @forklaunch/common@1.0.0

## 0.8.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/common@0.7.5

## 0.8.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/common@0.7.4

## 0.8.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/common@0.7.3

## 0.8.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/common@0.7.2

## 0.8.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/common@0.7.1

## 0.8.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.7.0

## 0.7.38

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/common@0.6.38

## 0.7.37

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/common@0.6.37

## 0.7.36

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/common@0.6.36

## 0.7.35

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/common@0.6.35

## 0.7.34

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/common@0.6.34

## 0.7.33

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/common@0.6.33

## 0.7.32

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/common@0.6.32

## 0.7.31

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/common@0.6.31

## 0.7.30

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/common@0.6.30

## 0.7.29

### Patch Changes

- WS actually working probably, and package bumps
- Updated dependencies
  - @forklaunch/common@0.6.29

## 0.7.28

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/common@0.6.28

## 0.7.27

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27

## 0.7.26

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/common@0.6.26

## 0.7.25

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/common@0.6.25

## 0.7.24

### Patch Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk
- Updated dependencies
  - @forklaunch/common@0.6.24

## 0.7.23

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/common@0.6.23

## 0.7.22

### Patch Changes

- fix hyper express header, fix tests
- Updated dependencies
  - @forklaunch/common@0.6.22

## 0.7.21

### Patch Changes

- Update package versions, and add x-powered-by forklaunch
- Updated dependencies
  - @forklaunch/common@0.6.21

## 0.7.20

### Patch Changes

- update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.20

## 0.7.19

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.6.19

## 0.7.18

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings
- Updated dependencies
  - @forklaunch/common@0.6.18

## 0.7.17

### Patch Changes

- Update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.17

## 0.7.16

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.6.16

## 0.7.15

### Patch Changes

- Minor bugfixes and package version bumps
- Updated dependencies
  - @forklaunch/common@0.6.15

## 0.7.14

### Patch Changes

- package upgrade
- Updated dependencies
  - @forklaunch/common@0.6.14

## 0.7.13

### Patch Changes

- upgrade package dependencies and add global options to nested routers
- Updated dependencies
  - @forklaunch/common@0.6.13

## 0.7.12

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk
- Updated dependencies
  - @forklaunch/common@0.6.12

## 0.7.11

### Patch Changes

- Set the stage for improved universal sdk performance, and update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.11

## 0.7.10

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.10

## 0.7.9

### Patch Changes

- update internal packages and loosen global auth constraint
- Updated dependencies
  - @forklaunch/common@0.6.9

## 0.7.8

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.8

## 0.7.7

### Patch Changes

- slight hmac token creation signature change
- Updated dependencies
  - @forklaunch/common@0.6.7

## 0.7.6

### Patch Changes

- Update packages and expose hmac key creation function
- Updated dependencies
  - @forklaunch/common@0.6.6

## 0.7.5

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.5

## 0.7.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules
- Updated dependencies
  - @forklaunch/common@0.6.4

## 0.7.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions
- Updated dependencies
  - @forklaunch/common@0.6.3

## 0.7.2

### Patch Changes

- toDto -> toDomain
- Updated dependencies
  - @forklaunch/common@0.6.2

## 0.7.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types
- Updated dependencies
  - @forklaunch/common@0.6.1

## 0.7.0

### Minor Changes

- remove class based mappers

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.6.0

## 0.6.8

### Patch Changes

- add mappers as functions
- Updated dependencies
  - @forklaunch/common@0.5.8

## 0.6.7

### Patch Changes

- One more attempt at performance bump
- Updated dependencies
  - @forklaunch/common@0.5.7

## 0.6.6

### Patch Changes

- prettify req init for slightly faster sdk access
- Updated dependencies
  - @forklaunch/common@0.5.6

## 0.6.5

### Patch Changes

- attempt to make sdk pathing more efficient
- Updated dependencies
  - @forklaunch/common@0.5.5

## 0.6.4

### Patch Changes

- zod validator regex relaxation for email
- Updated dependencies
  - @forklaunch/common@0.5.4

## 0.6.3

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel
- Updated dependencies
  - @forklaunch/common@0.5.3

## 0.6.2

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.5.2

## 0.6.1

### Patch Changes

- bump internal packages
- Updated dependencies
  - @forklaunch/common@0.5.1

## 0.6.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.5.0

## 0.5.4

### Patch Changes

- Add versions to contract details, migrate sdk and fetch to functions for much better ergonomics
- Updated dependencies
  - @forklaunch/common@0.4.6

## 0.5.3

### Patch Changes

- Fix universal sdk bugs and address fetch thrashing internally

## 0.5.2

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version
- Updated dependencies
  - @forklaunch/common@0.4.5

## 0.5.1

### Patch Changes

- Upgrade internal dependencies
- Updated dependencies
  - @forklaunch/common@0.4.4

## 0.5.0

### Minor Changes

- Auth types are now propogated to live sdk types

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.4.3

## 0.4.2

### Patch Changes

- remove enum from all packages for erasable syntax
- Updated dependencies
  - @forklaunch/common@0.4.2

## 0.4.1

### Patch Changes

- node types version upgrade
- Updated dependencies
  - @forklaunch/common@0.4.1

## 0.4.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.4.0

## 0.3.16

### Patch Changes

- change dtoMapper to Mapper
- Updated dependencies
  - @forklaunch/common@0.3.14

## 0.3.15

### Patch Changes

- create internal package for internal utilities
- Updated dependencies
  - @forklaunch/common@0.3.13

## 0.3.14

### Patch Changes

- bump package subdependencies
- Updated dependencies
  - @forklaunch/common@0.3.12

## 0.3.13

### Patch Changes

- update package deps

## 0.3.12

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.3.11

## 0.3.11

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type
- Updated dependencies
  - @forklaunch/common@0.3.10

## 0.3.10

### Patch Changes

- update package dependencies
- Updated dependencies
  - @forklaunch/common@0.3.9

## 0.3.9

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/common@0.3.8

## 0.3.8

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.3.7

## 0.3.7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.6

## 0.3.6

### Patch Changes

- increase package dependency versions
- Updated dependencies
  - @forklaunch/common@0.3.5

## 0.3.5

### Patch Changes

- simplify controller types

## 0.3.4

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo
- Updated dependencies
  - @forklaunch/common@0.3.4

## 0.3.3

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.3

## 0.3.2

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.2

## 0.3.1

### Patch Changes

- Add additional options to framework to instantiate applications and routers
- Updated dependencies
  - @forklaunch/common@0.3.1

## 0.3.0

### Minor Changes

- Added support for content types in request/response and fixed edge cases in validator

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.0

## 0.2.8

### Patch Changes

- Increase package versions

## 0.2.7

### Patch Changes

- stringify logger arguments

## 0.2.6

### Patch Changes

- Various bugfixes, including deduplicated http metrics, multiple constructed singleton loading and leaking empty enqueued redis records"

## 0.2.5

### Patch Changes

- Upgrade package versions

## 0.2.4

### Patch Changes

- Update package versions

## 0.2.3

### Patch Changes

- Syntactic QOL improvements (validator zod args, config injector, core utilities, test utilities, etc.)

## 0.2.2

### Patch Changes

- Constrain the auth request to only include discovered parameters for simplicity. Bump package versions.

## 0.2.1

### Patch Changes

- bump package versions

## 0.2.0

### Minor Changes

- Changed build from tsc to tsup to accommodate cjs and esm consumers

## 0.1.2

### Patch Changes

- Move enum into validator, and bump package versions

## 0.1.1

### Patch Changes

- bump package versions to latest
