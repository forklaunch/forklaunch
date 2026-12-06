import { resolveBetterAuthBaseUrl } from './domain/utils/betterAuthBaseUrl.util';
import { betterAuthMikroOrmAdapter } from './domain/utils/betterAuthAdapter.util';
import {
  ac,
  adminRole,
  editorRole,
  ownerRole,
  systemRole,
  viewerRole
} from './domain/utils/organizationAccessControl.util';
import { withAuthEncryptionPolicy } from './domain/utils/authEncryptionPolicy.util';
import { logBetterAuthApiError } from './domain/utils/betterAuthErrorLogging.util';
import {
  hashPassword,
  jwksOptions,
  verifyPassword
} from './domain/utils/fipsCrypto.util';
import { ROLES } from '@forklaunch/blueprint-core';
import { Metrics } from '@forklaunch/blueprint-monitoring';
import { getEnvVar } from '@forklaunch/common';
import { OpenTelemetryCollector } from '@forklaunch/core/http';
import type { AnyMikroORM } from '@forklaunch/core/persistence';
import { betterAuth, BetterAuthOptions } from 'better-auth';
import { jwt, openAPI, organization } from 'better-auth/plugins';
import type { JWKOptions } from 'better-auth/plugins/jwt';

/**
 * Session JWTs are signed ES384 (ECDSA P-384). The 2026 NSA advisory keeps
 * P-384/P-521 for classical signatures and flags Ed25519 (Better Auth's
 * default) and P-256 for replacement. These tokens are published at the JWKS
 * endpoint for any verifier, including third-party OAuth/OIDC clients that
 * cannot verify ML-DSA, and Better Auth may carry them in a cookie (JWT cookie
 * cache), where a ~5 KB ML-DSA-65 token does not fit. So: ES384 here, and
 * ML-DSA-65 (`createAppTokenSigner` from `@forklaunch/core/http`) for tokens
 * the app signs and verifies itself.
 *
 * Better Auth's types list EdDSA/ES256/ES512/PS256/RS256, but it generates
 * and signs keys through jose, which supports ES384; the cast only widens the
 * type. ES384 rather than ES512 because the Rust framework's verifier
 * (`jsonwebtoken`) has no ES512. Apps generated earlier keep their own copy
 * of this module (EdDSA); every ForkLaunch verifier still accepts EdDSA. An
 * app that switches keeps signing with its newest stored key (its `alg` is
 * recorded) until that key is rotated.
 */
const SESSION_JWT_KEY_PAIR = { alg: 'ES384' } as unknown as JWKOptions;

const plugins = [
  jwt({
    // ES384 in every mode; a FIPS process also replaces a stored EdDSA key
    // (the validated module has no Ed25519) and skips Better Auth's
    // non-validated private-key wrapping.
    jwks: jwksOptions(SESSION_JWT_KEY_PAIR),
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
        activeOrganizationId:
          typeof session.activeOrganizationId === 'string'
            ? session.activeOrganizationId
            : null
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
