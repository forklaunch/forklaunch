import {
  exportJWK,
  generateKeyPair,
  importJWK,
  JWK,
  JWTPayload,
  jwtVerify,
  SignJWT
} from 'jose';
import { randomUUID } from 'node:crypto';
import { jwtAlgorithmsForPublicKey, jwtClaimChecks } from './jwtAlgorithms';

/**
 * Signed tokens a ForkLaunch app issues and verifies itself (service to
 * service, agent hand-offs, internal JWTs).
 *
 * - **ML-DSA-65** (FIPS 204; JOSE per RFC 9964: `alg: "ML-DSA-65"`, keys are
 *   `kty: "AKP"` with `pub` and the 32-byte seed as `priv`) is the default:
 *   post-quantum, and verified by the framework in both TypeScript and Rust.
 * - **ES384** (ECDSA P-384) is for tokens that other software must verify
 *   and that software cannot do ML-DSA. P-384 is what the 2026 NSA advisory
 *   keeps for classical signatures (with P-521); it flags P-256, Ed25519 and
 *   other curves for replacement.
 *
 * Size: an ML-DSA-65 signature is 3309 bytes, so a token is about 4.5–5 KB.
 * Send it in the `Authorization` header (the framework accepts bearer tokens
 * up to 8 KB; Node's default header limit is 16 KB, AWS ALB allows 16 KB per
 * header). Never put one in a cookie: browsers cap a cookie at 4096 bytes and
 * drop larger ones silently.
 *
 * ML-DSA needs a runtime with ML-DSA in Web Crypto: Node 24.7+ or Node 26
 * (what generated apps run on). {@link supportsMlDsa} says whether this one
 * does.
 */

/** Algorithms an app-token signer can use. */
export type AppTokenAlgorithm = 'ML-DSA-65' | 'ES384';

/** The default for tokens the app both issues and verifies. */
export const DEFAULT_APP_TOKEN_ALGORITHM: AppTokenAlgorithm = 'ML-DSA-65';

/** For tokens external software verifies when it cannot do ML-DSA. */
export const EXTERNALLY_VERIFIED_TOKEN_ALGORITHM: AppTokenAlgorithm = 'ES384';

/** Largest token a signer will hand out: the framework's bearer limit. */
export const MAX_APP_TOKEN_BYTES = 8192;

/** Browsers' per-cookie limit; ML-DSA tokens are always above it. */
export const COOKIE_LIMIT_BYTES = 4096;

const SIGNABLE: readonly AppTokenAlgorithm[] = ['ML-DSA-65', 'ES384'];

let mlDsaSupport: Promise<boolean> | undefined;

/** Whether this runtime can sign and verify ML-DSA-65 (Node 24.7+ / 26). */
export function supportsMlDsa(): Promise<boolean> {
  mlDsaSupport ??= generateKeyPair('ML-DSA-65').then(
    () => true,
    () => false
  );
  return mlDsaSupport;
}

/** A new signing key as a private JWK (keep secret) and its public JWK. */
export async function generateAppTokenKey(
  options: { algorithm?: AppTokenAlgorithm; keyId?: string } = {}
): Promise<{ privateJwk: JWK; publicJwk: JWK }> {
  const algorithm = options.algorithm ?? DEFAULT_APP_TOKEN_ALGORITHM;
  if (!SIGNABLE.includes(algorithm)) {
    throw new Error(`Unsupported app token algorithm: ${String(algorithm)}`);
  }
  const keyId = options.keyId ?? randomUUID();
  const { publicKey, privateKey } = await generateKeyPair(algorithm, {
    extractable: true
  });
  const common = { alg: algorithm, kid: keyId, use: 'sig' };
  return {
    privateJwk: { ...(await exportJWK(privateKey)), ...common },
    publicJwk: { ...(await exportJWK(publicKey)), ...common }
  };
}

function algorithmOfPrivateJwk(jwk: JWK): AppTokenAlgorithm {
  if (jwk.kty === 'AKP' && jwk.alg === 'ML-DSA-65' && jwk.priv) {
    return 'ML-DSA-65';
  }
  if (
    jwk.kty === 'EC' &&
    jwk.crv === 'P-384' &&
    (jwk.alg === undefined || jwk.alg === 'ES384') &&
    jwk.d
  ) {
    return 'ES384';
  }
  throw new Error(
    'An app token signing key must be a private ML-DSA-65 (kty AKP) or ES384 (EC P-384) JWK'
  );
}

function publicHalf(jwk: JWK, algorithm: AppTokenAlgorithm): JWK {
  const { kty, crv, x, y, kid } = jwk;
  const pub = (jwk as JWK & { pub?: string }).pub;
  return algorithm === 'ML-DSA-65'
    ? { kty, alg: algorithm, pub, kid, use: 'sig' }
    : { kty, crv, x, y, alg: algorithm, kid, use: 'sig' };
}

export interface AppTokenSigner {
  readonly algorithm: AppTokenAlgorithm;
  readonly keyId: string;
  /** Signs `claims` with `iss`, `aud`, `iat`, `exp` and a fresh `jti`. */
  sign(
    claims: JWTPayload,
    options?: { expiresIn?: string | number; audience?: string | string[] }
  ): Promise<string>;
  /** The public key set to serve (for example at `/.well-known/jwks.json`). */
  jwks(): { keys: JWK[] };
}

/**
 * A signer for app tokens from a private JWK (from
 * {@link generateAppTokenKey}, kept in a secret). The algorithm follows the
 * key: ML-DSA-65 for an AKP key, ES384 for a P-384 key.
 */
export async function createAppTokenSigner(options: {
  privateJwk: JWK;
  issuer: string;
  audience: string | string[];
  /** Default lifetime, a jose time span (`'5m'`) or seconds. Default `'5m'`. */
  expiresIn?: string | number;
}): Promise<AppTokenSigner> {
  const { privateJwk, issuer, audience } = options;
  const algorithm = algorithmOfPrivateJwk(privateJwk);
  if (typeof privateJwk.kid !== 'string' || privateJwk.kid.length === 0) {
    throw new Error('An app token signing key needs a `kid`');
  }
  jwtClaimChecks({ issuer, audience });
  const keyId = privateJwk.kid;
  const key = await importJWK({ ...privateJwk, alg: algorithm }, algorithm);
  const publicJwk = publicHalf(privateJwk, algorithm);
  return {
    algorithm,
    keyId,
    async sign(claims, signOptions = {}) {
      const expiresIn = signOptions.expiresIn ?? options.expiresIn ?? '5m';
      const token = await new SignJWT(claims)
        .setProtectedHeader({ alg: algorithm, typ: 'JWT', kid: keyId })
        .setIssuer(issuer)
        .setAudience(signOptions.audience ?? audience)
        .setIssuedAt()
        .setJti(randomUUID())
        .setExpirationTime(
          typeof expiresIn === 'number'
            ? Math.floor(Date.now() / 1000) + expiresIn
            : expiresIn
        )
        .sign(key);
      if (token.length > MAX_APP_TOKEN_BYTES) {
        throw new Error(
          `Signed token is ${token.length} bytes, over the ${MAX_APP_TOKEN_BYTES}-byte bearer limit; carry fewer claims`
        );
      }
      return token;
    },
    jwks: () => ({ keys: [publicJwk] })
  };
}

/**
 * A verifier for app tokens against trusted public keys. Each key verifies
 * only the algorithms that fit it (an AKP key only its ML-DSA `alg`, a P-384
 * key only ES384, and so on), narrowed by `algorithms` when given; `none` and
 * HMAC are never accepted. The token's `kid` picks the key when present.
 */
export function createAppTokenVerifier(options: {
  jwks: JWK[] | { keys: JWK[] };
  issuer: string | string[];
  audience: string | string[];
  /** Allow-list; default: whatever fits each key. */
  algorithms?: string[];
}): (token: string) => Promise<JWTPayload> {
  const keys = Array.isArray(options.jwks) ? options.jwks : options.jwks.keys;
  if (!Array.isArray(keys) || keys.length === 0) {
    throw new Error('An app token verifier needs at least one public key');
  }
  if (keys.some((key) => 'priv' in key || 'd' in key)) {
    throw new Error('An app token verifier takes public keys only');
  }
  const claimChecks = jwtClaimChecks({
    issuer: options.issuer,
    audience: options.audience
  });
  // Fail at construction on a key no permitted algorithm fits.
  const allowed = new Map(
    keys.map((key) => [key, jwtAlgorithmsForPublicKey(key, options.algorithms)])
  );
  return async (token) => {
    if (token.length > MAX_APP_TOKEN_BYTES) {
      throw new Error('Token is over the bearer size limit');
    }
    let lastError: unknown = new Error('No key matches the token');
    for (const [key, algorithms] of allowed) {
      try {
        const { payload } = await jwtVerify(
          token,
          async (header) => {
            if (header.kid !== undefined && header.kid !== key.kid) {
              throw new Error('kid mismatch');
            }
            return key;
          },
          { ...claimChecks, algorithms, requiredClaims: ['exp'] }
        );
        return payload;
      } catch (error) {
        lastError = error;
      }
    }
    throw lastError;
  };
}
