# @forklaunch/validator

## 1.3.1

### Patch Changes

- Updated dependencies
  - @forklaunch/common@2.0.0

## 1.3.0

### Minor Changes

- d2319b3: Schema export additions and fixes, used by the OpenAPI generator and by Rust and SDK consumers:

  - New optional `SchemaValidator` members: `openapiRequestBody(schema)` (root projection that says whether a request body is required, without running defaults or refinements), `openapi2020(schema, options)` (explicit JSON Schema 2020-12 input export with opt-in `pureInput`, `zodChecks`, `zodRegex` and `zodDiagnostics` profiles), and `undefined`/`void` markers. Zod and TypeBox implement `openapiRequestBody`; Zod implements `openapi2020`, also exported as a static helper from `@forklaunch/validator/zod`.
  - The Zod OpenAPI exporter keeps more of what the schema enforces: length, numeric and array bounds, finite record keys, tuples, overlapping unions and enums, string formats (email, UUID, URI, date, time, datetime, duration, IP/CIDR, JWT, emoji, base64) and literal patterns.
  - The `email` and `uri` factory schemas export the grammar Zod actually accepts (WHATWG URLs for `uri`) instead of a hand-written `pattern`/`format`.
  - `any` and `unknown` no longer export `type: 'object'` (Zod and TypeBox), so documented schemas accept the same values as runtime parsing.

## 1.2.33

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.
- Updated dependencies
  - @forklaunch/common@1.2.32

## 1.2.32

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.
- Updated dependencies
  - @forklaunch/common@1.2.31

## 1.2.31

### Patch Changes

- Refresh dependencies to their latest versions, including @mikro-orm 7.2.3, so apps resolve a single copy of MikroORM with core.
- Updated dependencies
  - @forklaunch/common@1.2.30

## 1.2.30

### Patch Changes

- Refresh dependencies to their latest versions (`pnpm up:packages`).
- Updated dependencies
  - @forklaunch/common@1.2.29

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

- Refresh dependencies to their latest published versions.

  Runtime dependency changes, which is why these five packages release rather
  than the whole workspace: `zod` 4.4.3 → 4.5.4 (core, validator), `fastmcp`
  4.16.10 → 4.17.1 (core, express), `qs` 6.15.3 → 6.16.0 and
  `@scalar/express-api-reference` 0.10.16 → 0.10.17 (express, hyper-express),
  `multer` 2.2.0 → 2.3.0 (express), and `@aws-sdk/client-s3` 3.1120.0 → 3.1121.0
  (infrastructure-s3). All are patch or minor upstream releases with no API
  change on our side; the build and test suites pass unmodified.

  The remaining packages only saw devDependency movement (`jest` 30.4.2 → 30.5.0,
  `tsx` 4.23.12 → 4.23.13), which no consumer installs, so they are not released.

  `jest` 30.5.0 pulls in `@parcel/watcher` as a new transitive dependency, and
  pnpm requires an explicit build decision for it. It is set to `false` in
  `pnpm-workspace.yaml`: it arrives only through `jest-haste-map`, so it is
  dev-only and never reaches a published package, and the platform prebuilt
  binary is already resolved, so the native build script has nothing to add.
  Without that entry `pnpm install` fails outright — pnpm writes a literal
  `set this to true or false` placeholder into the file, which is not valid
  configuration.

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

## 0.11.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/common@0.7.5

## 0.11.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/common@0.7.4

## 0.11.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/common@0.7.3

## 0.11.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/common@0.7.2

## 0.11.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/common@0.7.1

## 0.11.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.7.0

## 0.10.38

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/common@0.6.38

## 0.10.37

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/common@0.6.37

## 0.10.36

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/common@0.6.36

## 0.10.35

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/common@0.6.35

## 0.10.34

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/common@0.6.34

## 0.10.33

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/common@0.6.33

## 0.10.32

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/common@0.6.32

## 0.10.31

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/common@0.6.31

## 0.10.30

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/common@0.6.30

## 0.10.29

### Patch Changes

- WS actually working probably, and package bumps
- Updated dependencies
  - @forklaunch/common@0.6.29

## 0.10.28

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/common@0.6.28

## 0.10.27

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27

## 0.10.26

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/common@0.6.26

## 0.10.25

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/common@0.6.25

## 0.10.24

### Patch Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk
- Updated dependencies
  - @forklaunch/common@0.6.24

## 0.10.23

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/common@0.6.23

## 0.10.22

### Patch Changes

- fix hyper express header, fix tests
- Updated dependencies
  - @forklaunch/common@0.6.22

## 0.10.21

### Patch Changes

- Update package versions, and add x-powered-by forklaunch
- Updated dependencies
  - @forklaunch/common@0.6.21

## 0.10.20

### Patch Changes

- update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.20

## 0.10.19

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.6.19

## 0.10.18

### Patch Changes

- update packages, make OpenTelemetryCollector type more transparent, attempt to fix error loggings
- Updated dependencies
  - @forklaunch/common@0.6.18

## 0.10.17

### Patch Changes

- Update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.17

## 0.10.16

### Patch Changes

- Introduce testing package and deepclone openapi objects
- Updated dependencies
  - @forklaunch/common@0.6.16

## 0.10.15

### Patch Changes

- Minor bugfixes and package version bumps
- Updated dependencies
  - @forklaunch/common@0.6.15

## 0.10.14

### Patch Changes

- package upgrade
- Updated dependencies
  - @forklaunch/common@0.6.14

## 0.10.13

### Patch Changes

- upgrade package dependencies and add global options to nested routers
- Updated dependencies
  - @forklaunch/common@0.6.13

## 0.10.12

### Patch Changes

- Update internal packages and expose RegistryOptions from universal sdk
- Updated dependencies
  - @forklaunch/common@0.6.12

## 0.10.11

### Patch Changes

- Set the stage for improved universal sdk performance, and update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.11

## 0.10.10

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@0.6.10

## 0.10.9

### Patch Changes

- update internal packages and loosen global auth constraint
- Updated dependencies
  - @forklaunch/common@0.6.9

## 0.10.8

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.8

## 0.10.7

### Patch Changes

- slight hmac token creation signature change
- Updated dependencies
  - @forklaunch/common@0.6.7

## 0.10.6

### Patch Changes

- Update packages and expose hmac key creation function
- Updated dependencies
  - @forklaunch/common@0.6.6

## 0.10.5

### Patch Changes

- update internal packages
- Updated dependencies
  - @forklaunch/common@0.6.5

## 0.10.4

### Patch Changes

- Update internal package versions and add mapServiceSchemas method for clean DX in implemented modules
- Updated dependencies
  - @forklaunch/common@0.6.4

## 0.10.3

### Patch Changes

- toDomain -> toDto for more accurate naming conventions
- Updated dependencies
  - @forklaunch/common@0.6.3

## 0.10.2

### Patch Changes

- toDto -> toDomain
- Updated dependencies
  - @forklaunch/common@0.6.2

## 0.10.1

### Patch Changes

- request and response mapper discrimination and clean up of internal types
- Updated dependencies
  - @forklaunch/common@0.6.1

## 0.10.0

### Minor Changes

- remove class based mappers

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.6.0

## 0.9.9

### Patch Changes

- add mappers as functions
- Updated dependencies
  - @forklaunch/common@0.5.8

## 0.9.8

### Patch Changes

- One more attempt at performance bump
- Updated dependencies
  - @forklaunch/common@0.5.7

## 0.9.7

### Patch Changes

- prettify req init for slightly faster sdk access
- Updated dependencies
  - @forklaunch/common@0.5.6

## 0.9.6

### Patch Changes

- attempt to make sdk pathing more efficient
- Updated dependencies
  - @forklaunch/common@0.5.5

## 0.9.5

### Patch Changes

- zod validator regex relaxation for email
- Updated dependencies
  - @forklaunch/common@0.5.4

## 0.9.4

### Patch Changes

- Update validator types for files to use raw streams, lazy load openapi for universal sdk, and remove private members from otel
- Updated dependencies
  - @forklaunch/common@0.5.3

## 0.9.3

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.5.2

## 0.9.2

### Patch Changes

- Auth fixes and add HMAC auth

## 0.9.1

### Patch Changes

- bump internal packages
- Updated dependencies
  - @forklaunch/common@0.5.1

## 0.9.0

### Minor Changes

- Adds more configuration options for application and routers. Additionally adds optional cluster support built-in (experimental)

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.5.0

## 0.8.0

### Minor Changes

- Add more permissive body types and update schema validator types

## 0.7.8

### Patch Changes

- Add versions to contract details, migrate sdk and fetch to functions for much better ergonomics
- Updated dependencies
  - @forklaunch/common@0.4.6

## 0.7.7

### Patch Changes

- Update to zod v4, keeping zod v3 as active zod version
- Updated dependencies
  - @forklaunch/common@0.4.5

## 0.7.6

### Patch Changes

- Upgrade internal dependencies
- Updated dependencies
  - @forklaunch/common@0.4.4

## 0.7.5

### Patch Changes

- Auth types are now propogated to live sdk types
- Updated dependencies
  - @forklaunch/common@0.4.3

## 0.7.4

### Patch Changes

- remove enum from all packages for erasable syntax
- Updated dependencies
  - @forklaunch/common@0.4.2

## 0.7.3

### Patch Changes

- Reduce zod depth inference a little bit further

## 0.7.2

### Patch Changes

- Lower zod depth checking threshold to help with type inference

## 0.7.1

### Patch Changes

- node types version upgrade
- Updated dependencies
  - @forklaunch/common@0.4.1

## 0.7.0

### Minor Changes

- package version upgrade, mcp generation and nicer universal sdk syntax

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.4.0

## 0.6.16

### Patch Changes

- change dtoMapper to Mapper
- Updated dependencies
  - @forklaunch/common@0.3.14

## 0.6.15

### Patch Changes

- create internal package for internal utilities
- Updated dependencies
  - @forklaunch/common@0.3.13

## 0.6.14

### Patch Changes

- bump package subdependencies
- Updated dependencies
  - @forklaunch/common@0.3.12

## 0.6.13

### Patch Changes

- update package deps

## 0.6.12

### Patch Changes

- use tsgo and export zod types

## 0.6.11

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.3.11

## 0.6.10

### Patch Changes

- bump package versions, allow for validator custom types that resolve as any, export http framework options type
- Updated dependencies
  - @forklaunch/common@0.3.10

## 0.6.9

### Patch Changes

- update package dependencies
- Updated dependencies
  - @forklaunch/common@0.3.9

## 0.6.8

### Patch Changes

- package conflict resolution
- fix minor buffer bugs and update subdependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/common@0.3.8

## 0.6.7

### Patch Changes

- update package versions
- Updated dependencies
  - @forklaunch/common@0.3.7

## 0.6.6

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.6

## 0.6.5

### Patch Changes

- increase package dependency versions
- Updated dependencies
  - @forklaunch/common@0.3.5

## 0.6.4

### Patch Changes

- Better file based ergonomics in validator, simplification of types and all but validator is checked by tsgo
- Updated dependencies
  - @forklaunch/common@0.3.4

## 0.6.3

### Patch Changes

- increase package versions
- Updated dependencies
  - @forklaunch/common@0.3.3

## 0.6.2

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.2

## 0.6.1

### Patch Changes

- Add additional options to framework to instantiate applications and routers
- Updated dependencies
  - @forklaunch/common@0.3.1

## 0.6.0

### Minor Changes

- Added support for content types in request/response and fixed edge cases in validator

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.3.0

## 0.5.4

### Patch Changes

- Increase package versions
- Updated dependencies
  - @forklaunch/common@0.2.11

## 0.5.3

### Patch Changes

- stringify logger arguments
- Updated dependencies
  - @forklaunch/common@0.2.10

## 0.5.2

### Patch Changes

- Various bugfixes, including deduplicated http metrics, multiple constructed singleton loading and leaking empty enqueued redis records"
- Updated dependencies
  - @forklaunch/common@0.2.9

## 0.5.1

### Patch Changes

- Upgrade package versions
- Updated dependencies
  - @forklaunch/common@0.2.8

## 0.5.0

### Minor Changes

- Added persistence into core package, better documentation and more validator utilities

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.2.7

## 0.4.12

### Patch Changes

- Change Typebox catchall from TSchema => TKind for more permissive type matching

## 0.4.11

### Patch Changes

- Fix minor issue where typebox resolution was breaking

## 0.4.10

### Patch Changes

- Update package versions
- Updated dependencies
  - @forklaunch/common@0.2.6

## 0.4.9

### Patch Changes

- Schema Validator types now have runtime typechecking as well

## 0.4.8

### Patch Changes

- Syntactic QOL improvements (validator zod args, config injector, core utilities, test utilities, etc.)
- Updated dependencies
  - @forklaunch/common@0.2.5

## 0.4.7

### Patch Changes

- Increase package dependency versions
- Updated dependencies
  - @forklaunch/common@0.2.4

## 0.4.6

### Patch Changes

- Constrain the auth request to only include discovered parameters for simplicity. Bump package versions.
- Updated dependencies
  - @forklaunch/common@0.2.3

## 0.4.5

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/common@0.2.2

## 0.4.4

### Patch Changes

- Update dependencies under the hood

## 0.4.3

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.2.1

## 0.4.2

### Patch Changes

- fix config injector ergonomics to be much nicer

## 0.4.1

### Patch Changes

- Validator parse methods now return errors, and config injector now validates class based or schematic singletons, returning a ValidConfigInjector object

## 0.4.0

### Minor Changes

- Changed build from tsc to tsup to accommodate cjs and esm consumers

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.2.0

## 0.3.13

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.14

## 0.3.12

### Patch Changes

- Add schema check to validator interface, and for validating configurations, check if value is a schema and return any errors with pathing

## 0.3.11

### Patch Changes

- Move enum into validator, and bump package versions
- Updated dependencies
  - @forklaunch/common@0.1.13

## 0.3.10

### Patch Changes

- bump package versions to latest
- Updated dependencies
  - @forklaunch/common@0.1.12

## 0.3.9

### Patch Changes

- Adds utilities for removing trailing slashes and checking if a top level property should be optional if all children are optional. Additionally allows Application classes to use all Router methods as an extension.
- Updated dependencies
  - @forklaunch/common@0.1.11

## 0.3.8

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.10

## 0.3.7

### Patch Changes

- Updated dependencies
  - @forklaunch/common@0.1.9

## 0.3.6

### Patch Changes

- Removing es-module type, due to incompatibility with downstream dependencies.
- Updated dependencies
  - @forklaunch/common@0.1.8
