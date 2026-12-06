import { forklaunchExpress, schemaValidator } from '@forklaunch/blueprint-core';
import { setupRls, setupTenantFilter } from '@forklaunch/core/persistence';
import { createAuthDeps, mountAuthRoutes } from './api/routes/auth.routes';
import {
  betterAuthOpener,
  startBetterAuthSync
} from './domain/auth/betterAuthSync';
import { discoveryRouter } from './api/routes/discovery.routes';
import { organizationRouter } from './api/routes/organization.routes';
import { permissionRouter } from './api/routes/permission.routes';
import { roleRouter } from './api/routes/role.routes';
import { userRouter } from './api/routes/user.routes';
import { complianceRouter } from './api/routes/compliance.routes';
import { ci, tokens } from './bootstrapper';
import { iamSdkClient } from './sdk';

//! resolves the openTelemetryCollector from the configuration
const openTelemetryCollector = ci.resolve(tokens.OtelCollector);
const orm = ci.resolve(tokens.Orm);
setupTenantFilter(orm, { logger: openTelemetryCollector });
setupRls(orm, { logger: openTelemetryCollector });
const userService = ci.resolve(tokens.UserService);
//! Better Auth wire-compatible auth (plan/IAM-BASE-FIPS-AUTH.md). Resolving
//! the dependencies enforces FORKLAUNCH_FIPS and the production secret rules.
const authDeps = createAuthDeps(orm, openTelemetryCollector);
//! Switched from iam-better-auth? Imports its users, credentials, sessions and
//! organizations before serving (and keeps picking up rows the previous
//! release writes during a rolling deploy). A no-op for any other database.
await startBetterAuthSync(orm, {
  open: await betterAuthOpener(),
  info: (message) => openTelemetryCollector.info(message),
  error: (message, error) =>
    openTelemetryCollector.error(
      `${message}: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`
    )
});

//! creates an instance of forklaunchExpress
const app = forklaunchExpress(schemaValidator, openTelemetryCollector, {
  // Credentialed CORS for the trusted origins (CORS_ORIGINS plus the base URL).
  cors: {
    origin: authDeps.config.trustedOrigins,
    methods: ['GET', 'POST', 'PUT', 'DELETE', 'OPTIONS'],
    credentials: true
  },
  auth: {
    surfacePermissions: async (payload: { sub?: string }) => {
      if (!payload.sub) {
        return new Set();
      }
      return new Set(
        (
          await userService.surfacePermissions({
            id: payload.sub
          })
        ).map((permission) => permission.slug)
      );
    },
    surfaceRoles: async (payload: { sub?: string }) => {
      if (!payload.sub) {
        return new Set();
      }
      return new Set(
        (
          await userService.surfaceRoles({
            id: payload.sub
          })
        ).map((role) => role.name)
      );
    }
  }
});

//! Sign-up, sign-in, sessions, JWT/JWKS, organizations, teams and roles under
//! BETTER_AUTH_BASE_PATH (/api/auth), mounted before the directory routes.
mountAuthRoutes(app.internal, authDeps);

//! resolves the host, port, and version from the configuration
const host = ci.resolve(tokens.HOST);
const port = ci.resolve(tokens.PORT);
const version = ci.resolve(tokens.VERSION);
const docsPath = ci.resolve(tokens.DOCS_PATH);

//! mounts the routes to the app
app.use(discoveryRouter);
app.use(organizationRouter);
app.use(permissionRouter);
app.use(roleRouter);
app.use(userRouter);
app.use(complianceRouter);

//! register the sdk client
app.registerSdks(iamSdkClient);

//! starts the server
// hyper-express returns a Promise from listen; nothing awaits startup here.
void app.listen(port, host, () => {
  openTelemetryCollector.info(
    `🎉 IAM Server is running at http://${host}:${port} 🎉.
    // An API reference can be accessed at http://${host}:${port}/api/${version}${docsPath}`
  );
});
