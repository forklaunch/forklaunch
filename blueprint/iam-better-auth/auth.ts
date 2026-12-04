import { resolveBetterAuthBaseUrl } from './domain/utils/betterAuthBaseUrl.util';
import { betterAuthMikroOrmAdapter } from './domain/utils/betterAuthAdapter.util';
import { organizationRoleStatements } from './domain/utils/organizationRoleStatements.util';
import { withAuthEncryptionPolicy } from './domain/utils/authEncryptionPolicy.util';
import { logBetterAuthApiError } from './domain/utils/betterAuthErrorLogging.util';
import {
  hashPassword,
  jwksOptions,
  verifyPassword
} from './domain/utils/fipsCrypto.util';
import { PERMISSIONS, ROLES } from '@forklaunch/blueprint-core';
import { Metrics } from '@forklaunch/blueprint-monitoring';
import { getEnvVar } from '@forklaunch/common';
import { OpenTelemetryCollector } from '@forklaunch/core/http';
import type { AnyMikroORM } from '@forklaunch/core/persistence';
import { betterAuth, BetterAuthOptions } from 'better-auth';
import { createAccessControl } from 'better-auth/plugins/access';
import { jwt, openAPI, organization } from 'better-auth/plugins';

const statement = {
  platform: [PERMISSIONS.PLATFORM_READ, PERMISSIONS.PLATFORM_WRITE]
} as const;

const ac = createAccessControl(statement);

const ownerRole = ac.newRole(organizationRoleStatements.owner);
const adminRole = ac.newRole(organizationRoleStatements[ROLES.ADMIN]);
const editorRole = ac.newRole(organizationRoleStatements[ROLES.EDITOR]);
const viewerRole = ac.newRole(organizationRoleStatements[ROLES.VIEWER]);
const systemRole = ac.newRole(organizationRoleStatements[ROLES.SYSTEM]);

const plugins = [
  jwt({
    // ES256 in a FIPS process (the validated module has no Ed25519);
    // Better Auth's EdDSA default otherwise.
    jwks: jwksOptions(),
    jwt: {
      definePayload: async ({
        user,
        session
      }: {
        user: Record<string, unknown>;
        session: Record<string, unknown>;
      }) => ({
        sub: user.id,
        sessionId: session.id,
        email: user.email,
        activeOrganizationId: (session.activeOrganizationId as string) ?? null
      })
    }
  }),
  openAPI({
    disableDefaultReference: true
  }),
  organization({
    allowUserToCreateOrganization: true,
    creatorRole: 'owner',
    membershipLimit: 100,
    invitationExpiresIn: 48 * 60 * 60, // Better Auth expects seconds.
    teams: { enabled: true },
    dynamicAccessControl: { enabled: true },
    ac,
    roles: {
      owner: ownerRole,
      [ROLES.ADMIN]: adminRole,
      [ROLES.EDITOR]: editorRole,
      [ROLES.VIEWER]: viewerRole,
      [ROLES.SYSTEM]: systemRole
    },
    schema: {
      organization: {
        additionalFields: {
          domain: {
            type: 'string',
            required: false
          },
          subscription: {
            type: 'string',
            required: false,
            defaultValue: 'free'
          },
          status: {
            type: 'string',
            required: false,
            defaultValue: 'active'
          }
        }
      }
    }
  })
];

const userAdditionalFields = {
  firstName: {
    type: 'string',
    required: true
  },
  lastName: {
    type: 'string',
    required: true
  },
  phoneNumber: {
    type: 'string',
    required: false
  }
} as const;

export const betterAuthConfig = ({
  BETTER_AUTH_BASE_PATH,
  CORS_ORIGINS,
  orm,
  openTelemetryCollector
}: {
  BETTER_AUTH_BASE_PATH: string;
  CORS_ORIGINS: string[];
  // AnyMikroORM is derived from MikroORM.init's own return type, which is what
  // makes it accept the readonly entities array a bare `MikroORM` annotation
  // rejects — without the three `any`s that used to stand in for it.
  orm: AnyMikroORM;
  openTelemetryCollector: OpenTelemetryCollector<Metrics>;
}) => {
  const baseURL =
    getEnvVar('BETTER_AUTH_URL') ??
    (() => {
      const protocol = getEnvVar('PROTOCOL') ?? 'http';
      const host = getEnvVar('HOST') ?? 'localhost';
      const port = getEnvVar('PORT') ?? '8000';
      const publicHost = host === '0.0.0.0' ? 'localhost' : host;
      return `${protocol}://${publicHost}:${port}`;
    })();

  return {
    baseURL,
    basePath: BETTER_AUTH_BASE_PATH,
    trustedOrigins: CORS_ORIGINS,
    socialProviders: {
      google: {
        clientId: getEnvVar('GOOGLE_CLIENT_ID') ?? '',
        clientSecret: getEnvVar('GOOGLE_CLIENT_SECRET') ?? '',
        redirectURI: `${resolveBetterAuthBaseUrl(baseURL, BETTER_AUTH_BASE_PATH)}/callback/google`,
        mapProfileToUser: (profile) => ({
          firstName:
            typeof profile.given_name === 'string' ? profile.given_name : '',
          lastName:
            typeof profile.family_name === 'string' ? profile.family_name : ''
        }),
        enabled: !!(
          getEnvVar('GOOGLE_CLIENT_ID') && getEnvVar('GOOGLE_CLIENT_SECRET')
        )
      }
    },
    database: betterAuthMikroOrmAdapter(orm, {
      operationContext: withAuthEncryptionPolicy,
      options: {
        advanced: {
          database: {
            generateId: false
          }
        },
        user: {
          additionalFields: userAdditionalFields
        }
      }
    }),
    emailAndPassword: {
      enabled: true,
      // PBKDF2-HMAC-SHA256 in a FIPS process, Better Auth's scrypt otherwise;
      // either kind of stored hash verifies in either mode.
      password: { hash: hashPassword, verify: verifyPassword }
    },
    session: {
      expiresIn: 60 * 60 * 24, // 24 hours
      updateAge: 60 * 60 // refresh session if older than 1 hour
    },
    plugins,
    user: {
      additionalFields: userAdditionalFields
    },
    advanced: {
      database: {
        generateId: false
      }
    },
    // Better Auth owns /api/auth/* and handles its own failures, so nothing it
    // throws passes through the middleware that logs everything else. Without
    // this hook a 500 from sign-up, sign-in or callback reaches the caller and
    // leaves NO trace — `logger` below is for Better Auth's own diagnostics,
    // not for API errors. That combination cost a full day of production
    // debugging before the hook existed.
    onAPIError: {
      onError: (error, ctx) => {
        logBetterAuthApiError(openTelemetryCollector, error, ctx);
      }
    },
    logger: openTelemetryCollector
  } satisfies BetterAuthOptions;
};

export type BetterAuthConfig = ReturnType<typeof betterAuthConfig>;
export type BetterAuth = ReturnType<typeof betterAuth<BetterAuthConfig>>;
