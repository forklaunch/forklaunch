import { AnySchemaValidator } from '@forklaunch/validator';
import { decodeProtectedHeader, JWK, JWTPayload, jwtVerify } from 'jose';
import { ParsedQs } from 'qs';
import { createHmacToken } from './createHmacToken';
import {
  hmacNonceKey,
  hmacNonceTtlMs,
  isHmacTimestampFresh,
  resolveHmacMaxSkewMs,
  resolveHmacNonceStore,
  timingSafeEqualStrings
} from './hmacReplayProtection';
import {
  jwtAlgorithmsForPublicKey,
  jwtAlgorithmsForSharedSecret,
  jwtClaimChecks,
  publicKeyUsable
} from './jwtAlgorithms';
import { isBasicAuthMethod } from './guards/isBasicAuthMethod';
import { isHmacMethod } from './guards/isHmacMethod';
import { isJwtAuthMethod } from './guards/isJwtAuthMethod';
import { OpenTelemetryCollector } from './telemetry/openTelemetryCollector';
import { VersionedRequests } from './types/apiDefinition.types';
import {
  AuthMethods,
  BasicAuthMethods,
  DecodeResource,
  ParamsDictionary
} from './types/contractDetails.types';
import { MetricsDefinition } from './types/openTelemetryCollector.types';

const DEFAULT_TTL = process.env.JWKS_TTL
  ? parseInt(process.env.JWKS_TTL)
  : 60 * 1000 * 5;

/**
 * Shortest time between two fetches of one JWKS URL while keys are cached. It
 * bounds how often anyone can make a service call its identity provider by
 * sending tokens signed with unknown keys.
 */
const JWKS_REFRESH_COOLDOWN_MS = 30 * 1000;

/** A fetch every request waits for must not hang. */
const JWKS_FETCH_TIMEOUT_MS = 5 * 1000;

/**
 * How long cached keys stay usable while the endpoint keeps failing. Without a
 * limit, a key the provider withdrew would be trusted for as long as the
 * endpoint is down.
 */
const JWKS_MAX_STALE_MS = 24 * 60 * 60 * 1000;

type JwksCacheEntry = {
  keys: JWK[] | null;
  /** When `keys` was last fetched successfully. */
  fetchedAt: number;
  /** When a fetch was last started, successful or not. */
  attemptedAt: number;
  ttl: number;
  /** The fetch in progress, shared by every caller that needs one. */
  inFlight: Promise<JWK[]> | null;
};

/** One entry per URL, so two identity providers never share keys. */
const jwksCache = new Map<string, JwksCacheEntry>();

function jwksCacheEntry(jwksPublicKeyUrl: string): JwksCacheEntry {
  let entry = jwksCache.get(jwksPublicKeyUrl);
  if (!entry) {
    entry = {
      keys: null,
      fetchedAt: 0,
      attemptedAt: 0,
      ttl: DEFAULT_TTL,
      inFlight: null
    };
    jwksCache.set(jwksPublicKeyUrl, entry);
  }
  return entry;
}

async function fetchJwks(
  jwksPublicKeyUrl: string
): Promise<{ keys: JWK[]; ttl: number }> {
  const response = await fetch(jwksPublicKeyUrl, {
    signal: AbortSignal.timeout(JWKS_FETCH_TIMEOUT_MS)
  });
  if (!response.ok) {
    throw new Error(`JWKS endpoint answered with status ${response.status}`);
  }
  const body = (await response.json()) as { keys?: unknown } | null;
  if (!Array.isArray(body?.keys) || body.keys.length === 0) {
    throw new Error('JWKS endpoint returned no keys');
  }
  const maxAge = /max-age=(\d+)/i.exec(
    response.headers.get('cache-control') ?? ''
  )?.[1];
  return {
    keys: body.keys as JWK[],
    ttl: maxAge === undefined ? DEFAULT_TTL : parseInt(maxAge) * 1000
  };
}

/** Fetches the keys, replacing the cached ones only on success. */
function refreshJwks(
  jwksPublicKeyUrl: string,
  entry: JwksCacheEntry
): Promise<JWK[]> {
  entry.inFlight ??= (async () => {
    entry.attemptedAt = Date.now();
    try {
      const { keys, ttl } = await fetchJwks(jwksPublicKeyUrl);
      entry.keys = keys;
      entry.ttl = ttl;
      entry.fetchedAt = Date.now();
      return keys;
    } catch (error) {
      if (entry.keys && Date.now() - entry.fetchedAt < JWKS_MAX_STALE_MS) {
        return entry.keys;
      }
      entry.keys = null;
      throw error;
    } finally {
      entry.inFlight = null;
    }
  })();
  return entry.inFlight;
}

function jwksCoolingDown(entry: JwksCacheEntry): boolean {
  return Date.now() - entry.attemptedAt < JWKS_REFRESH_COOLDOWN_MS;
}

/**
 * Retrieves and caches the JSON Web Key Set (JWKS) from a given public key URL.
 *
 * Keys are cached per URL for the `max-age` of the response's `cache-control`
 * header, or a default TTL without one, and never refetched more than once per
 * cooldown. Concurrent callers share one fetch. A failed fetch (error status,
 * timeout, or a body without keys) never replaces cached keys: they stay in use
 * for up to a day while the endpoint recovers.
 *
 * @param {string} jwksPublicKeyUrl - The URL to fetch the JWKS from.
 * @returns {Promise<JWK[]>} A promise that resolves to an array of JWK objects.
 *
 * @example
 * const jwks = await getCachedJwks('https://example.com/.well-known/jwks.json');
 * // Use jwks for JWT verification, etc.
 */
export async function getCachedJwks(jwksPublicKeyUrl: string): Promise<JWK[]> {
  const entry = jwksCacheEntry(jwksPublicKeyUrl);
  if (
    entry.keys &&
    (Date.now() - entry.fetchedAt < entry.ttl || jwksCoolingDown(entry))
  ) {
    return entry.keys;
  }
  return refreshJwks(jwksPublicKeyUrl, entry);
}

/**
 * The keys to retry a refused token with, or null when a retry cannot help.
 *
 * Only a token whose `kid` names none of the keys it was checked against can
 * have been signed with a newer key. An expired or altered token names a known
 * key and never causes a fetch.
 */
async function getRotatedJwks(
  jwksPublicKeyUrl: string,
  token: string,
  checkedKeys: JWK[]
): Promise<JWK[] | null> {
  let kid: string | undefined;
  try {
    kid = decodeProtectedHeader(token).kid;
  } catch {
    return null;
  }
  if (kid !== undefined && checkedKeys.some((key) => key.kid === kid)) {
    return null;
  }
  const entry = jwksCacheEntry(jwksPublicKeyUrl);
  if (entry.inFlight || !jwksCoolingDown(entry)) {
    await refreshJwks(jwksPublicKeyUrl, entry);
  }
  return entry.keys && entry.keys !== checkedKeys ? entry.keys : null;
}

/**
 * Discriminates between different authentication methods and returns a typed result.
 *
 * This function analyzes the provided authentication configuration and determines
 * whether it uses basic authentication or JWT authentication. It returns a
 * discriminated union type that includes the authentication type and the
 * corresponding authentication configuration.
 *
 * @template SV - A type that extends AnySchemaValidator
 * @template P - A type that extends ParamsDictionary
 * @template ReqBody - A type that extends Record<string, unknown>
 * @template ReqQuery - A type that extends ParsedQs
 * @template ReqHeaders - A type that extends Record<string, unknown>
 * @template BaseRequest - The base request type
 *
 * @param auth - The authentication methods configuration object
 * @returns A discriminated union object with either:
 *   - `{ type: 'basic', auth: BasicAuthMethods['basic'] }` for basic authentication
 *   - `{ type: 'jwt', auth?: JwtAuthMethods['jwt'] }` for JWT authentication (auth is optional)
 *
 * @example
 * ```typescript
 * const authConfig = {
 *   basic: {
 *     login: (username: string, password: string) => boolean
 *   }
 * };
 * const result = discriminateAuthMethod(authConfig);
 * // result.type === 'basic'
 * // result.auth === authConfig.basic
 * ```
 */
export async function discriminateAuthMethod<
  SV extends AnySchemaValidator,
  P extends ParamsDictionary,
  ReqBody extends Record<string, unknown>,
  ReqQuery extends ParsedQs,
  ReqHeaders extends Record<string, string>,
  VersionedReqs extends VersionedRequests,
  BaseRequest
>(
  auth: AuthMethods<
    SV,
    P,
    ReqBody,
    ReqQuery,
    ReqHeaders,
    VersionedReqs,
    BaseRequest
  >,
  openTelemetryCollector?: OpenTelemetryCollector<MetricsDefinition>
): Promise<
  | {
      type: 'basic';
      auth: {
        decodeResource?: DecodeResource;
        login: BasicAuthMethods['basic']['login'];
      };
    }
  | {
      type: 'jwt';
      auth:
        | {
            decodeResource?: DecodeResource;
          }
        | {
            verificationFunction: (
              token: string
            ) => Promise<JWTPayload | undefined>;
          };
    }
  | {
      type: 'hmac';
      auth: {
        secretKeys: Record<string, string>;
        verificationFunction: ({
          body,
          path,
          method,
          timestamp,
          nonce,
          signature,
          secretKey,
          keyId
        }: {
          method: string;
          path: string;
          body?: unknown;
          timestamp: Date;
          nonce: string;
          signature: string;
          secretKey: string;
          keyId?: string;
        }) => Promise<boolean | undefined>;
      };
    }
> {
  let authMethod;
  if (isBasicAuthMethod(auth)) {
    authMethod = {
      type: 'basic' as const,
      auth: {
        decodeResource: auth.decodeResource,
        login: auth.basic.login
      }
    };
  } else if (isJwtAuthMethod(auth)) {
    const jwt = auth.jwt;
    let verificationFunction: (
      token: string
    ) => Promise<JWTPayload | undefined>;
    // Issuer and audience are checked only when the app configured them.
    // Resolved per verification so a bad setting rejects the token (and is
    // logged with the failure) instead of crashing the request.
    const claimChecks = () => jwtClaimChecks(jwt);
    if ('signatureKey' in jwt) {
      verificationFunction = async (token) => {
        // The algorithm list is always pinned: HS256 unless configured.
        const { payload } = await jwtVerify(
          token,
          new Uint8Array(Buffer.from(jwt.signatureKey)),
          {
            ...claimChecks(),
            algorithms: jwtAlgorithmsForSharedSecret(jwt.algorithms)
          }
        );
        return payload;
      };
    } else {
      let jwks: JWK[];
      if ('jwksPublicKeyUrl' in jwt) {
        jwks = await getCachedJwks(jwt.jwksPublicKeyUrl);
      } else if ('jwksPublicKey' in jwt) {
        jwks = [jwt.jwksPublicKey];
      }
      const verifyWith = async (token: string, keys: JWK[]) => {
        // Keep the last failure so the middleware can log WHY (expired vs
        // bad signature) instead of a bare "invalid token". The caller's
        // catch maps any throw to the same 403 as an undefined return.
        let lastError: unknown;
        // In FIPS mode an Ed25519 key cannot be loaded at all; skip it
        // rather than fail on it (see publicKeyUsable).
        for (const key of keys.filter((jwk) => publicKeyUsable(jwk))) {
          try {
            // Pinned per key to asymmetric algorithms only, so a token
            // cannot pick `none` or an HMAC algorithm keyed on public
            // material (algorithm confusion).
            const { payload } = await jwtVerify(token, key, {
              ...claimChecks(),
              algorithms: jwtAlgorithmsForPublicKey(key, jwt.algorithms)
            });
            return payload;
          } catch (error) {
            lastError = error;
          }
        }
        if (lastError !== undefined) throw lastError;
      };
      verificationFunction = async (token) => {
        try {
          return await verifyWith(token, jwks);
        } catch (error) {
          // A refused token never discards the cached keys: anyone can send
          // one, and real tokens still need those keys.
          const rotated =
            'jwksPublicKeyUrl' in jwt
              ? await getRotatedJwks(jwt.jwksPublicKeyUrl, token, jwks)
              : null;
          if (!rotated) throw error;
          return verifyWith(token, rotated);
        }
      };
    }
    authMethod = {
      type: 'jwt' as const,
      auth: {
        decodeResource: auth.decodeResource,
        verificationFunction
      }
    };
  } else if (isHmacMethod(auth)) {
    const maxSkewMs = resolveHmacMaxSkewMs(auth.hmac.maxSkewMs);
    const configuredNonceStore = auth.hmac.nonceStore;
    authMethod = {
      type: 'hmac' as const,
      auth: {
        secretKeys: auth.hmac.secretKeys,
        /**
         * Accepts a signed request only when its timestamp is inside the
         * skew window, its signature matches (constant-time compare) and
         * its nonce has not been used before. The nonce is claimed last, and
         * only for a valid signature, so a `false` for one candidate path
         * never burns the nonce for the next.
         */
        verificationFunction: async ({
          method,
          path,
          body,
          timestamp,
          nonce,
          signature,
          secretKey,
          keyId
        }: {
          method: string;
          path: string;
          body?: unknown;
          timestamp: Date;
          nonce: string;
          signature: string;
          secretKey: string;
          /** Scopes the nonce to the signing key. */
          keyId?: string;
        }) => {
          const reject = (reason: string) => {
            // Never log the expected signature or the body: the first is a
            // valid credential for this exact request, the second may hold
            // protected data.
            openTelemetryCollector?.debug('[HMAC Verification Failed]', {
              reason,
              method,
              path,
              keyId,
              timestamp:
                timestamp instanceof Date && !Number.isNaN(timestamp.getTime())
                  ? timestamp.toISOString()
                  : 'invalid',
              bodyType: body ? typeof body : 'undefined'
            });
            return false;
          };

          if (typeof secretKey !== 'string' || secretKey.length === 0) {
            return reject('unknown key');
          }
          if (
            typeof nonce !== 'string' ||
            nonce.length === 0 ||
            typeof signature !== 'string'
          ) {
            return reject('missing nonce or signature');
          }

          const now = Date.now();
          if (!isHmacTimestampFresh(timestamp, now, maxSkewMs)) {
            return reject('stale or invalid timestamp');
          }

          const computedSignature = createHmacToken({
            method,
            path,
            body,
            timestamp,
            nonce,
            secretKey
          });
          if (!timingSafeEqualStrings(computedSignature, signature)) {
            return reject('signature mismatch');
          }

          let firstUse: boolean;
          try {
            firstUse = await resolveHmacNonceStore(configuredNonceStore).claim(
              hmacNonceKey(keyId, nonce),
              hmacNonceTtlMs(timestamp, now, maxSkewMs)
            );
          } catch (error) {
            // A nonce store that cannot answer fails closed.
            openTelemetryCollector?.error(
              '[HMAC Nonce Store Failed]',
              error instanceof Error ? error.message : String(error)
            );
            return reject('nonce store unavailable');
          }
          if (firstUse !== true) {
            return reject('replayed nonce');
          }

          return true;
        }
      }
    };
  }
  if (authMethod == null) {
    throw new Error('Invalid auth method');
  }

  return authMethod;
}
