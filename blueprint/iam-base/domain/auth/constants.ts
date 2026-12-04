/** Better Auth's development fallback secret (better-auth/src/utils/constants.ts). */
export const DEFAULT_SECRET = 'better-auth-secret-12345678901234567890';

export const SESSION_EXPIRES_IN_SECONDS = 60 * 60 * 24;
export const SESSION_UPDATE_AGE_SECONDS = 60 * 60;
/** list-sessions needs a session created less than this long ago. */
export const SESSION_FRESH_AGE_SECONDS = 60 * 60 * 24;
export const JWT_EXPIRES_IN_SECONDS = 15 * 60;
export const STATE_COOKIE_MAX_AGE_SECONDS = 5 * 60;
export const OAUTH_STATE_TTL_SECONDS = 10 * 60;
export const INVITATION_EXPIRES_IN_SECONDS = 48 * 60 * 60;
export const MEMBERSHIP_LIMIT = 100;
export const INVITATION_LIMIT = 100;
export const VERIFICATION_TOKEN_EXPIRES_IN_SECONDS = 60 * 60;
export const RESET_TOKEN_EXPIRES_IN_SECONDS = 60 * 60;
export const SEND_VERIFICATION_FLOOR_MS = 500;
export const RESET_REQUEST_MESSAGE =
  'If this email exists in our system, check your email for the reset link';
export const GOOGLE_ISSUER = 'https://accounts.google.com';
export const GOOGLE_AUTHORIZE_URL =
  'https://accounts.google.com/o/oauth2/v2/auth';
export const GOOGLE_TOKEN_URL = 'https://oauth2.googleapis.com/token';
export const GOOGLE_JWKS_URL = 'https://www.googleapis.com/oauth2/v3/certs';
