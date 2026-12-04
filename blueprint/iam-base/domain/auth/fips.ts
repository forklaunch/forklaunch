import { getFips } from 'node:crypto';

/**
 * Whether node:crypto runs with the OpenSSL FIPS provider in charge.
 * Mirrors @forklaunch/core's isFipsMode (framework PR #690), read from
 * node:crypto directly so iam-base does not need that core release.
 */
export function isFipsMode(): boolean {
  try {
    return getFips() === 1;
  } catch {
    return false;
  }
}

export const FIPS_REQUIRED_ENV = 'FORKLAUNCH_FIPS';

/**
 * With FORKLAUNCH_FIPS=1 (or true) the service refuses to start unless
 * crypto.getFips() is 1. Same rule and message as the framework gate
 * (assertFipsRuntime, framework/core/src/environment/fips.ts); once a core
 * release with that gate is in use, the framework call replaces this one.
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
