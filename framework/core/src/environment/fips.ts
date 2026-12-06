import { getFips } from 'node:crypto';

/**
 * Whether this process runs with a FIPS 140 validated OpenSSL provider in
 * charge of cryptography (a ForkLaunch `-fips` image, or `node --force-fips`
 * with an OpenSSL config that activates the `fips` provider).
 *
 * In that mode OpenSSL refuses anything outside the validated module: MD5,
 * Ed25519, ChaCha20, scrypt and so on throw `ERR_OSSL_EVP_UNSUPPORTED`. Code
 * that has a non-FIPS default (Ed25519 signing keys, scrypt password hashes)
 * checks this and picks an approved algorithm instead.
 *
 * Read on every call: it is cheap, and a test can toggle FIPS in-process.
 */
export function isFipsMode(): boolean {
  try {
    return getFips() === 1;
  } catch {
    // Runtimes without node:crypto FIPS support (Bun, some edge runtimes)
    // never run in FIPS mode.
    return false;
  }
}

/** Set by the ForkLaunch platform in environments that must run FIPS crypto. */
export const FIPS_REQUIRED_ENV = 'FORKLAUNCH_FIPS';

/**
 * Refuses to start a process that is required to use FIPS cryptography
 * (`FORKLAUNCH_FIPS=1`, set by the platform in FIPS environments) but whose
 * runtime is not in FIPS mode: an image without the validated OpenSSL module,
 * Bun, or a config that never activated the `fips` provider. Such a process
 * would otherwise run quietly with unvalidated crypto.
 *
 * What the code does in FIPS mode is still decided by isFipsMode() alone;
 * the variable only asserts that FIPS mode must be on. Called when the
 * framework's telemetry collector is created, which every service and worker
 * does at startup; safe to call again.
 */
export function assertFipsRuntime(
  env: Record<string, string | undefined> = process.env
): void {
  const required = env[FIPS_REQUIRED_ENV];
  if (required !== '1' && required?.toLowerCase() !== 'true') return;
  if (isFipsMode()) return;
  throw new Error(
    `${FIPS_REQUIRED_ENV}=${required}: this environment requires FIPS 140 validated cryptography, ` +
      'but this runtime is not in FIPS mode (crypto.getFips() !== 1). Build the image on a ForkLaunch ' +
      '-fips base image (Node with the OpenSSL FIPS provider and OPENSSL_CONF/OPENSSL_MODULES set); ' +
      'Bun and non-FIPS images cannot run here.'
  );
}
