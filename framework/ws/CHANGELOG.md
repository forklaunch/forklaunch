# @forklaunch/ws

## 1.3.2

### Patch Changes

- Updated dependencies [8c17154]
- Updated dependencies
  - @forklaunch/core@4.1.1
  - @forklaunch/common@2.0.0
  - @forklaunch/validator@1.3.1

## 1.3.1

### Patch Changes

- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [d612dd6]
- Updated dependencies [e9d7bdd]
  - @forklaunch/core@4.0.0

## 1.3.0

### Minor Changes

- d2319b3: `ForklaunchWebSocket` and `ForklaunchWebSocketServer` answer pings themselves: an incoming ping is validated against the ping schema and echoed as a pong validated against the pong schema. A ping or close frame that fails validation closes the connection with 1008 (`invalid payload`), emits `error`, and terminates the socket if the close handshake has not finished within 5 s. Pass `autoPong: false` to turn automatic pongs off as before. `pong` and `close` accept raw `Buffer` payloads, which are validated and sent byte for byte. A 1006 close (no close handshake) is emitted as an `error` event instead of reaching `close` listeners with a validated reason. The client constructor also accepts `ws` options as its second argument.

### Patch Changes

- Updated dependencies [d2319b3]
- Updated dependencies [d2319b3]
- Updated dependencies [d2319b3]
- Updated dependencies [cf365df]
- Updated dependencies [f868861]
- Updated dependencies [d2319b3]
  - @forklaunch/core@3.3.0
  - @forklaunch/validator@1.3.0

## 1.2.47

### Patch Changes

- Dependency refresh: every third-party dependency moved to its latest version at least a day old.
- Updated dependencies [de09443]
- Updated dependencies [ec6f0f5]
- Updated dependencies
- Updated dependencies [7c27cfb]
  - @forklaunch/core@3.2.0
  - @forklaunch/common@1.2.32
  - @forklaunch/validator@1.2.33

## 1.2.46

### Patch Changes

- Dependency refresh: MikroORM 7.2.5, OpenTelemetry 0.223 / 2.12, AWS SDK 3.1152 and other minor updates.
- Updated dependencies [e36cfd2]
- Updated dependencies
- Updated dependencies
- Updated dependencies
  - @forklaunch/core@3.1.0
  - @forklaunch/common@1.2.31
  - @forklaunch/validator@1.2.32

## 1.2.45

### Patch Changes

- Refresh dependencies to their latest versions (`pnpm up:packages`).
- Updated dependencies
- Updated dependencies
- Updated dependencies
- Updated dependencies [f2b6357]
  - @forklaunch/core@3.0.0
  - @forklaunch/common@1.2.29
  - @forklaunch/validator@1.2.30

## 1.2.44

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
  - @forklaunch/validator@1.2.29

## 1.2.42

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
  - @forklaunch/validator@1.2.28
  - @forklaunch/common@1.2.27

## 1.2.41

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
  - @forklaunch/validator@1.2.27

## 1.2.40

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

## 1.2.39

### Patch Changes

- Update internal package versions
- Updated dependencies
  - @forklaunch/common@1.2.24
  - @forklaunch/core@1.5.16
  - @forklaunch/validator@1.2.25

## 1.2.34

### Patch Changes

- update packages
- Updated dependencies
  - @forklaunch/validator@1.2.20
  - @forklaunch/common@1.2.20
  - @forklaunch/core@1.5.4

## 1.2.33

### Patch Changes

- 92c06f9: dep upgrades
- Updated dependencies [92c06f9]
  - @forklaunch/validator@1.2.19
  - @forklaunch/common@1.2.19
  - @forklaunch/core@1.5.3

## 1.2.32

### Patch Changes

- update dependency versions
- Updated dependencies
  - @forklaunch/validator@1.2.18
  - @forklaunch/common@1.2.18
  - @forklaunch/core@1.5.2

## 1.2.31

### Patch Changes

- Update internal versions and allow ZodType early release
- Updated dependencies
  - @forklaunch/validator@1.2.17
  - @forklaunch/common@1.2.17
  - @forklaunch/core@1.5.1

## 1.2.30

### Patch Changes

- Export wrapEmWithTenantContext for tenant based filtering
- Updated dependencies
  - @forklaunch/core@1.5.0
  - @forklaunch/validator@1.2.16
  - @forklaunch/common@1.2.16

## 1.2.29

### Patch Changes

- chore: update internal package versions
- Updated dependencies
  - @forklaunch/validator@1.2.15
  - @forklaunch/common@1.2.15
  - @forklaunch/core@1.4.1

## 1.2.28

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.4.0

## 1.2.27

### Patch Changes

- update enum logic
- Updated dependencies
  - @forklaunch/validator@1.2.14
  - @forklaunch/common@1.2.14
  - @forklaunch/core@1.3.17

## 1.2.26

### Patch Changes

- Update packages and enum constraint fix
- Updated dependencies
  - @forklaunch/validator@1.2.13
  - @forklaunch/common@1.2.13
  - @forklaunch/core@1.3.16

## 1.2.25

### Patch Changes

- sync changes across packages
- Updated dependencies
  - @forklaunch/validator@1.2.12
  - @forklaunch/common@1.2.12
  - @forklaunch/core@1.3.15

## 1.2.24

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.14

## 1.2.23

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.13

## 1.2.22

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.12

## 1.2.21

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.11

## 1.2.20

### Patch Changes

- Align package vers
- Updated dependencies
  - @forklaunch/validator@1.2.11
  - @forklaunch/common@1.2.11
  - @forklaunch/core@1.3.10

## 1.2.19

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.9

## 1.2.18

### Patch Changes

- fix nested app and router
- Updated dependencies
  - @forklaunch/validator@1.2.10
  - @forklaunch/common@1.2.10
  - @forklaunch/core@1.3.8

## 1.2.17

### Patch Changes

- Perf improvement
- Updated dependencies
  - @forklaunch/validator@1.2.9
  - @forklaunch/common@1.2.9
  - @forklaunch/core@1.3.7

## 1.2.16

### Patch Changes

- bump package versions
- Updated dependencies
  - @forklaunch/validator@1.2.8
  - @forklaunch/common@1.2.8
  - @forklaunch/core@1.3.6

## 1.2.15

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.5

## 1.2.14

### Patch Changes

- export consolidated retention logic
- Updated dependencies
  - @forklaunch/validator@1.2.7
  - @forklaunch/common@1.2.7
  - @forklaunch/core@1.3.4

## 1.2.13

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.3.3

## 1.2.12

### Patch Changes

- Encryptor required on redis and s3
- Updated dependencies
  - @forklaunch/validator@1.2.6
  - @forklaunch/common@1.2.6
  - @forklaunch/core@1.3.2

## 1.2.11

### Patch Changes

- Make private fields respect interfaces
- Updated dependencies
  - @forklaunch/validator@1.2.5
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
  - @forklaunch/validator@1.2.4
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
  - @forklaunch/validator@1.2.3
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
  - @forklaunch/validator@1.2.2
  - @forklaunch/common@1.2.2
  - @forklaunch/core@1.2.3

## 1.2.2

### Patch Changes

- fix compliance entity
- Updated dependencies
  - @forklaunch/validator@1.2.1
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
  - @forklaunch/validator@1.2.0
  - @forklaunch/common@1.2.0
  - @forklaunch/core@1.2.0

## 1.1.8

### Patch Changes

- Simplify property chain for easier consumption
- Updated dependencies
  - @forklaunch/validator@1.1.8
  - @forklaunch/common@1.1.8
  - @forklaunch/core@1.1.8

## 1.1.7

### Patch Changes

- More relations covered for compliance entity
- Updated dependencies
  - @forklaunch/validator@1.1.7
  - @forklaunch/common@1.1.7
  - @forklaunch/core@1.1.7

## 1.1.6

### Patch Changes

- Restore MaybeOpt
- Updated dependencies
  - @forklaunch/validator@1.1.6
  - @forklaunch/common@1.1.6
  - @forklaunch/core@1.1.6

## 1.1.5

### Patch Changes

- cross boundary inference fix compliance entities
- Updated dependencies
  - @forklaunch/validator@1.1.5
  - @forklaunch/common@1.1.5
  - @forklaunch/core@1.1.5

## 1.1.4

### Patch Changes

- improve performance of entity branding
- Updated dependencies
  - @forklaunch/validator@1.1.4
  - @forklaunch/common@1.1.4
  - @forklaunch/core@1.1.4

## 1.1.3

### Patch Changes

- Package versions and simplified compliance entity typing
- Updated dependencies
  - @forklaunch/validator@1.1.3
  - @forklaunch/common@1.1.3
  - @forklaunch/core@1.1.3

## 1.1.2

### Patch Changes

- move FieldEncryptor into persistence (previously not exported)
- Updated dependencies
  - @forklaunch/validator@1.1.2
  - @forklaunch/common@1.1.2
  - @forklaunch/core@1.1.2

## 1.1.1

### Patch Changes

- add compliance utilities
- Updated dependencies
  - @forklaunch/validator@1.1.1
  - @forklaunch/common@1.1.1
  - @forklaunch/core@1.1.1

## 1.1.0

### Minor Changes

- retention policy update

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@1.1.0
  - @forklaunch/common@1.1.0
  - @forklaunch/core@1.1.0

## 1.0.13

### Patch Changes

- patch working"
- Updated dependencies
  - @forklaunch/validator@1.0.13
  - @forklaunch/common@1.0.13
  - @forklaunch/core@1.0.13

## 1.0.12

### Patch Changes

- try removing return type to let inference take over
- Updated dependencies
  - @forklaunch/validator@1.0.12
  - @forklaunch/common@1.0.12
  - @forklaunch/core@1.0.12

## 1.0.11

### Patch Changes

- refinement
- Updated dependencies
  - @forklaunch/validator@1.0.11
  - @forklaunch/common@1.0.11
  - @forklaunch/core@1.0.11

## 1.0.10

### Patch Changes

- store property as internal property instead of branding
- Updated dependencies
  - @forklaunch/validator@1.0.10
  - @forklaunch/common@1.0.10
  - @forklaunch/core@1.0.10

## 1.0.9

### Patch Changes

- branding fixes
- Updated dependencies
  - @forklaunch/validator@1.0.9
  - @forklaunch/common@1.0.9
  - @forklaunch/core@1.0.9

## 1.0.8

### Patch Changes

- remove brand from entity
- Updated dependencies
  - @forklaunch/validator@1.0.8
  - @forklaunch/common@1.0.8
  - @forklaunch/core@1.0.8

## 1.0.7

### Patch Changes

- inconsistent state
- Updated dependencies
  - @forklaunch/validator@1.0.7
  - @forklaunch/common@1.0.7
  - @forklaunch/core@1.0.7

## 1.0.6

### Patch Changes

- string brand instead of symbol
- Updated dependencies
  - @forklaunch/validator@1.0.6
  - @forklaunch/common@1.0.6
  - @forklaunch/core@1.0.6

## 1.0.5

### Patch Changes

- entity rework
- fix compliance brands
- Updated dependencies
- Updated dependencies
  - @forklaunch/validator@1.0.5
  - @forklaunch/common@1.0.5
  - @forklaunch/core@1.0.5

## 1.0.4

### Patch Changes

- Handle functional definitions on mikroorm entities
- Updated dependencies
  - @forklaunch/validator@1.0.4
  - @forklaunch/common@1.0.4
  - @forklaunch/core@1.0.4

## 1.0.3

### Patch Changes

- Update packages and fix entity type
- Updated dependencies
  - @forklaunch/validator@1.0.3
  - @forklaunch/common@1.0.3
  - @forklaunch/core@1.0.3

## 1.0.2

### Patch Changes

- Fix type agreement
- Updated dependencies
  - @forklaunch/validator@1.0.2
  - @forklaunch/common@1.0.2
  - @forklaunch/core@1.0.2

## 1.0.1

### Patch Changes

- Version thrash
- Updated dependencies
  - @forklaunch/validator@1.0.1
  - @forklaunch/common@1.0.1
  - @forklaunch/core@1.0.1

## 1.0.0

### Major Changes

- Compliance features first party

### Patch Changes

- Updated dependencies
  - @forklaunch/core@1.0.0
  - @forklaunch/common@1.0.0
  - @forklaunch/validator@1.0.0

## 0.3.5

### Patch Changes

- Another fix
- Updated dependencies
  - @forklaunch/validator@0.11.5
  - @forklaunch/common@0.7.5
  - @forklaunch/core@0.19.5

## 0.3.4

### Patch Changes

- correct extension for mappers
- Updated dependencies
  - @forklaunch/validator@0.11.4
  - @forklaunch/common@0.7.4
  - @forklaunch/core@0.19.4

## 0.3.3

### Patch Changes

- mapper fix
- Updated dependencies
  - @forklaunch/validator@0.11.3
  - @forklaunch/common@0.7.3
  - @forklaunch/core@0.19.3

## 0.3.2

### Patch Changes

- Update packages and remove EntityMapper wrapping
- Updated dependencies
  - @forklaunch/validator@0.11.2
  - @forklaunch/common@0.7.2
  - @forklaunch/core@0.19.2

## 0.3.1

### Patch Changes

- package upgrades
- Updated dependencies
  - @forklaunch/validator@0.11.1
  - @forklaunch/common@0.7.1
  - @forklaunch/core@0.19.1

## 0.3.0

### Minor Changes

- update packages and update to mikro orm v7

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.11.0
  - @forklaunch/common@0.7.0
  - @forklaunch/core@0.19.0

## 0.2.13

### Patch Changes

- clean build
- Updated dependencies
  - @forklaunch/validator@0.10.38
  - @forklaunch/common@0.6.38
  - @forklaunch/core@0.18.15

## 0.2.12

### Patch Changes

- fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.14
  - @forklaunch/common@0.6.37
  - @forklaunch/validator@0.10.37

## 0.2.11

### Patch Changes

- actually fix mikroorm
- Updated dependencies
  - @forklaunch/core@0.18.13

## 0.2.10

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.12

## 0.2.9

### Patch Changes

- internal package bump
- Updated dependencies
  - @forklaunch/validator@0.10.36
  - @forklaunch/common@0.6.36
  - @forklaunch/core@0.18.11

## 0.2.8

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.10

## 0.2.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.9

## 0.2.6

### Patch Changes

- Downgrade mikro-orm back to normal
- Updated dependencies
  - @forklaunch/validator@0.10.35
  - @forklaunch/common@0.6.35
  - @forklaunch/core@0.18.8

## 0.2.5

### Patch Changes

- bump packages and internal proxy await resilience
- Updated dependencies
  - @forklaunch/validator@0.10.34
  - @forklaunch/common@0.6.34
  - @forklaunch/core@0.18.7

## 0.2.4

### Patch Changes

- proxy based injection for ci, and openapi path resiliency
- Updated dependencies
  - @forklaunch/validator@0.10.33
  - @forklaunch/common@0.6.33
  - @forklaunch/core@0.18.6

## 0.2.3

### Patch Changes

- Small bugs
- Updated dependencies
  - @forklaunch/validator@0.10.32
  - @forklaunch/common@0.6.32
  - @forklaunch/core@0.18.5

## 0.2.2

### Patch Changes

- Prevent 404 message hijacking and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.31
  - @forklaunch/common@0.6.31
  - @forklaunch/core@0.18.4

## 0.2.1

### Patch Changes

- Fix multiline config injection and update packages
- Updated dependencies
  - @forklaunch/validator@0.10.30
  - @forklaunch/common@0.6.30
  - @forklaunch/core@0.18.3

## 0.2.0

### Minor Changes

- WS actually working probably, and package bumps

### Patch Changes

- Updated dependencies
  - @forklaunch/validator@0.10.29
  - @forklaunch/common@0.6.29
  - @forklaunch/core@0.18.2

## 0.1.8

### Patch Changes

- 4e10567: Update dependency versions
- Updated dependencies [4e10567]
  - @forklaunch/validator@0.10.28
  - @forklaunch/common@0.6.28
  - @forklaunch/core@0.18.1

## 0.1.7

### Patch Changes

- Updated dependencies
  - @forklaunch/core@0.18.0

## 0.1.6

### Patch Changes

- Fix config propogation from app to route
- Updated dependencies
  - @forklaunch/common@0.6.27
  - @forklaunch/core@0.17.3
  - @forklaunch/validator@0.10.27

## 0.1.5

### Patch Changes

- Package deps version bump
- Updated dependencies
  - @forklaunch/validator@0.10.26
  - @forklaunch/common@0.6.26
  - @forklaunch/core@0.17.2

## 0.1.4

### Patch Changes

- package version bump
- Updated dependencies
  - @forklaunch/validator@0.10.25
  - @forklaunch/common@0.6.25
  - @forklaunch/core@0.17.1

## 0.1.3

### Patch Changes

- Mapper instantiation syntax more readable and express port added. Also removed error schema thrash in live sdk
- Updated dependencies
  - @forklaunch/core@0.17.0
  - @forklaunch/validator@0.10.24
  - @forklaunch/common@0.6.24

## 0.1.2

### Patch Changes

- update framework pages
- Updated dependencies
  - @forklaunch/validator@0.10.23
  - @forklaunch/common@0.6.23
  - @forklaunch/core@0.16.1

## 0.1.1

### Patch Changes

- enhance the underlying websocket, for validation and coercion

## 0.1.0

### Minor Changes

- Introduce fl websockets for easy, fully typed socket communication
