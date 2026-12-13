import { HmacMethods } from '../types/contractDetails.types';
import { hasFeatureChecks } from './hasFeatureChecks';
import { hasPermissionChecks } from './hasPermissionChecks';
import { hasRoleChecks } from './hasRoleChecks';
import { hasScopeChecks } from './hasScopeChecks';
import { hasSubscriptionChecks } from './hasSubscriptionChecks';

/**
 * Type guard to determine if the provided value is an HmacMethods object.
 *
 * @param maybeHmacMethod - The value to check.
 * @returns True if the value is an object with a non-null 'hmac' property, otherwise false.
 */
export function isHmacMethod(
  maybeHmacMethod: unknown
): maybeHmacMethod is HmacMethods {
  return (
    typeof maybeHmacMethod === 'object' &&
    maybeHmacMethod !== null &&
    'hmac' in maybeHmacMethod &&
    maybeHmacMethod.hmac != null
  );
}

/** A signed service request has no user session to supply these checks.
 * Surfacing hooks by themselves may be shared by other routes. */
export function hasUnsupportedHmacChecks(
  auth: unknown,
  access: string | undefined
): boolean {
  return (
    isHmacMethod(auth) &&
    (access === 'protected' ||
      hasScopeChecks(auth) ||
      hasRoleChecks(auth) ||
      hasPermissionChecks(auth) ||
      hasFeatureChecks(auth) ||
      hasSubscriptionChecks(auth))
  );
}
