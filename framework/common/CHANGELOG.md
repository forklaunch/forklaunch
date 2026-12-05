# @forklaunch/common

## 2.0.0

### Major Changes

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

## 1.2.32

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.

## 1.2.31

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.

## 1.2.30

### Patch Changes

- Refresh dependencies to their latest versions, including @mikro-orm 7.2.3, so apps resolve a single copy of MikroORM with core.

## 1.2.29

### Patch Changes

- Refresh dependencies to their latest versions (`pnpm up:packages`).

## 1.2.28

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

## 1.2.27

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

## 1.2.26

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

## 1.2.25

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

## 1.2.24

### Patch Changes

- Update internal package versions

## 1.2.20

### Patch Changes

- update packages

## 1.2.19

### Patch Changes

- 92c06f9: dep upgrades

## 1.2.18

### Patch Changes

- update dependency versions

## 1.2.17

### Patch Changes

- Update internal versions and allow ZodType early release

## 1.2.16

### Patch Changes

- Export wrapEmWithTenantContext for tenant based filtering

## 1.2.15

### Patch Changes

- chore: update internal package versions

## 1.2.14

### Patch Changes

- update enum logic

## 1.2.13

### Patch Changes

- Update packages and enum constraint fix

## 1.2.12

### Patch Changes

- sync changes across packages

## 1.2.11

### Patch Changes

- Align package vers

## 1.2.10

### Patch Changes

- fix nested app and router

## 1.2.9

### Patch Changes

- Perf improvement

## 1.2.8

### Patch Changes

- bump package versions

## 1.2.7

### Patch Changes

- export consolidated retention logic

## 1.2.6

### Patch Changes

- Encryptor required on redis and s3

## 1.2.5

### Patch Changes

- Make private fields respect interfaces

## 1.2.4

### Patch Changes

- up packages

## 1.2.3

### Patch Changes

- update packages

## 1.2.2

### Patch Changes

- tenant and rls configuration

## 1.2.1

### Patch Changes

- fix compliance entity

## 1.2.0

### Minor Changes

- Validator 25% performance uptick and cleaner Config Injector syntax

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption

## 1.1.7

### Patch Changes

- More relations covered for compliance entity

## 1.1.6

### Patch Changes

- Restore MaybeOpt

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities

## 1.1.4

### Patch Changes

- improve performance of entity branding

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)

## 1.1.1

### Patch Changes

- add compliance utilities

## 1.1.0

### Minor Changes

- retention policy update

## 1.0.13

### Patch Changes

- patch working"

## 1.0.12

### Patch Changes

- try removing return type to let inference take over

## 1.0.11

### Patch Changes

- refinement

## 1.0.10

### Patch Changes

- store property as internal property instead of branding

## 1.0.9

### Patch Changes

- branding fixes

## 1.0.8

### Patch Changes

- remove brand from entity

## 1.0.7

### Patch Changes

- inconsistent state

## 1.0.6

### Patch Changes

- string brand instead of symbol

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities

## 1.0.3

### Patch Changes

- Update packages and fix entity type

## 1.0.2

### Patch Changes

- Fix type agreement

## 1.0.1

### Patch Changes

- Version thrash

## 1.0.0

### Major Changes

- Compliance features first party

## 0.7.5

### Patch Changes

- Another fix

## 0.7.4

### Patch Changes

- correct extension for mappers

## 0.7.3

### Patch Changes

- mapper fix

## 0.7.2

### Patch Changes

- Update packages and remove EntityMapper wrapping

## 0.7.1

### Patch Changes

- package upgrades

## 0.7.0

### Minor Changes

- update packages and update to mikro orm v7

## 0.6.38

### Patch Changes

- clean build

## 0.6.37

### Patch Changes

- fix mikroorm

## 0.6.36

### Patch Changes

- internal package bump

## 0.6.35

### Patch Changes

- Downgrade mikro-orm back to normal

## 0.6.34

### Patch Changes

- bump packages and internal proxy await resilience

## 0.6.33

### Patch Changes

- proxy based injection for ci, and openapi path resiliency

## 0.6.32

### Patch Changes

- Small bugs

## 0.6.31

### Patch Changes

- Prevent 404 message hijacking and update packages

## 0.6.30

### Patch Changes

- Fix multiline config injection and update packages

## 0.6.29

### Patch Changes

- WS actually working probably, and package bumps

## 0.6.28

### Patch Changes

- 4e10567: Update dependency versions

## 0.6.27

### Patch Changes

- Fix config propogation from app to route

## 0.6.26

### Patch Changes

- Package deps version bump

## 0.6.25

### Patch Changes

- package version bump

## 0.6.24

### Patch Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk

## 0.6.23

### Patch Changes

- update framework pages

## 0.6.22

### Patch Changes

- fix hyper express header, fix tests

## 0.6.21

### Patch Changes

- Update package versions, and add x-powered-by forklaunch

## 0.6.20

### Patch Changes

- update internal package versions

## 0.6.19

### Patch Changes

- update package versions

## 0.6.18

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings

## 0.6.17

### Patch Changes

- Update internal packages

## 0.6.16

### Patch Changes

- Introduce testing package and deepclone openapi objects

## 0.6.15

### Patch Changes

- Minor bugfixes and package version bumps

## 0.6.14

### Patch Changes

- package upgrade

## 0.6.13

### Patch Changes

- upgrade package dependencies and add global options to nested routers

## 0.6.12

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk

## 0.6.11

### Patch Changes

- Set the stage for improved universal sdk performance, and update internal packages

## 0.6.10

### Patch Changes

- Update internal package versions

## 0.6.9

### Patch Changes

- update internal packages and loosen global auth constraint

## 0.6.8

### Patch Changes

- update internal packages

## 0.6.7

### Patch Changes

- slight hmac token creation signature change

## 0.6.6

### Patch Changes

- Update packages and expose hmac key creation function

## 0.6.5

### Patch Changes

- update internal packages

## 0.6.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules

## 0.6.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions

## 0.6.2

### Patch Changes

- toDto -> toDomain

## 0.6.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types

## 0.6.0

### Minor Changes

- remove class based mappers

## 0.5.8

### Patch Changes

- add mappers as functions

## 0.5.7

### Patch Changes

- One more attempt at performance bump

## 0.5.6

### Patch Changes

- prettify req init for slightly faster sdk access

## 0.5.5

### Patch Changes

- attempt to make sdk pathing more efficient

## 0.5.4

### Patch Changes

- zod validator regex relaxation for email

## 0.5.3

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel

## 0.5.2

### Patch Changes

- update package versions

## 0.5.1

### Patch Changes

- bump internal packages

## 0.5.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

## 0.4.6

### Patch Changes

- Add versions to contract details, migrate sdk and fetch to functions for much better ergonomics

## 0.4.5

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version

## 0.4.4

### Patch Changes

- Upgrade internal dependencies

## 0.4.3

### Patch Changes

- Auth types are now propogated to live sdk types

## 0.4.2

### Patch Changes

- remove enum from all packages for erasable syntax

## 0.4.1

### Patch Changes

- node types version upgrade

## 0.4.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

## 0.3.14

### Patch Changes

- change dtoMapper to Mapper

## 0.3.13

### Patch Changes

- create internal package for internal utilities

## 0.3.12

### Patch Changes

- bump package subdependencies

## 0.3.11

### Patch Changes

- update package versions

## 0.3.10

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type

## 0.3.9

### Patch Changes

- update package dependencies

## 0.3.8

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies

## 0.3.7

### Patch Changes

- update package versions

## 0.3.6

### Patch Changes

- Move getEnvVar into common package and allow for cors options during application instantiation

## 0.3.5

### Patch Changes

- increase package dependency versions

## 0.3.4

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo

## 0.3.3

### Patch Changes

- increase package versions

## 0.3.2

### Patch Changes

- update package versions

## 0.3.1

### Patch Changes

- Add additional options to framework to instantiate applications and routers

## 0.3.0

### Minor Changes

- Added support for content types in request/response and fixed edge cases in validator

## 0.2.11

### Patch Changes

- Increase package versions

## 0.2.10

### Patch Changes

- stringify logger arguments

## 0.2.9

### Patch Changes

- Various bugfixes, including deduplicated http metrics, multiple constructed singleton loading and leaking empty enqueued redis records"

## 0.2.8

### Patch Changes

- Upgrade package versions

## 0.2.7

### Patch Changes

- Added persistence into core package, better documentation and more validator utilities

## 0.2.6

### Patch Changes

- Update package versions

## 0.2.5

### Patch Changes

- Syntactic QOL improvements (validator zod args, config injector, core utilities, test utilities, etc.)

## 0.2.4

### Patch Changes

- Increase package dependency versions

## 0.2.3

### Patch Changes

- Constrain the auth request to only include discovered parameters for simplicity. Bump package versions.

## 0.2.2

### Patch Changes

- bump package versions

## 0.2.1

### Patch Changes

- Add utility to strip undefined properties from an object

## 0.2.0

### Minor Changes

- Changed build from tsc to tsup to accommodate cjs and esm consumers

## 0.1.14

### Patch Changes

- changes to extractArgumentNames to accomodate exploded params

## 0.1.13

### Patch Changes

- Move enum into validator, and bump package versions

## 0.1.12

### Patch Changes

- bump package versions to latest

## 0.1.11

### Patch Changes

- Adds utilities for removing trailing slashes and checking if a top level property should be optional if all children are optional. Additionally allows Application classes to use all Router methods as an extension.

## 0.1.10

### Patch Changes

- adds proper exports to packages

## 0.1.9

### Patch Changes

- Add flatten type to flatten deeply nested objects

## 0.1.8

### Patch Changes

- Removing es-module type, due to incompatibility with downstream dependencies.
