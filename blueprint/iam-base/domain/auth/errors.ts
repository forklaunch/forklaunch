// Error codes and messages ported from Better Auth (MIT),
// @better-auth/core/src/error/codes.ts and
// better-auth/src/plugins/organization/error-codes.ts (1.7.29).

export const ERROR_MESSAGES = {
  // core
  USER_NOT_FOUND: 'User not found',
  FAILED_TO_CREATE_USER: 'Failed to create user',
  INVALID_PASSWORD: 'Invalid password',
  INVALID_EMAIL: 'Invalid email',
  INVALID_EMAIL_OR_PASSWORD: 'Invalid email or password',
  PROVIDER_NOT_FOUND: 'Provider not found',
  INVALID_TOKEN: 'Invalid token',
  TOKEN_EXPIRED: 'Token expired',
  PASSWORD_TOO_SHORT: 'Password too short',
  PASSWORD_TOO_LONG: 'Password too long',
  USER_ALREADY_EXISTS_USE_ANOTHER_EMAIL:
    'User already exists. Use another email.',
  EMAIL_CAN_NOT_BE_UPDATED: 'Email can not be updated',
  CREDENTIAL_ACCOUNT_NOT_FOUND: 'Credential account not found',
  VERIFICATION_EMAIL_NOT_ENABLED: "Verification email isn't enabled",
  EMAIL_ALREADY_VERIFIED: 'Email is already verified',
  EMAIL_MISMATCH: 'Email mismatch',
  SESSION_NOT_FRESH: 'Session is not fresh',
  INVALID_ORIGIN: 'Invalid origin',
  INVALID_CALLBACK_URL: 'Invalid callbackURL',
  INVALID_REDIRECT_URL: 'Invalid redirectURL',
  INVALID_ERROR_CALLBACK_URL: 'Invalid errorCallbackURL',
  INVALID_NEW_USER_CALLBACK_URL: 'Invalid newUserCallbackURL',
  MISSING_OR_NULL_ORIGIN: 'Missing or null Origin',
  VALIDATION_ERROR: 'Validation Error',
  MISSING_FIELD: 'Field is required',
  METHOD_NOT_ALLOWED_DEFER_SESSION_REQUIRED:
    'POST method requires deferSessionRefresh to be enabled in session config',
  UNAUTHORIZED: 'Unauthorized',
  RESET_PASSWORD_DISABLED: "Reset password isn't enabled",
  // organization plugin
  ORGANIZATION_ALREADY_EXISTS: 'Organization already exists',
  ORGANIZATION_SLUG_ALREADY_TAKEN: 'Organization slug already taken',
  ORGANIZATION_NOT_FOUND: 'Organization not found',
  USER_IS_NOT_A_MEMBER_OF_THE_ORGANIZATION:
    'User is not a member of the organization',
  YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_ORGANIZATION:
    'You are not allowed to update this organization',
  YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_ORGANIZATION:
    'You are not allowed to delete this organization',
  NO_ACTIVE_ORGANIZATION: 'No active organization',
  USER_IS_ALREADY_A_MEMBER_OF_THIS_ORGANIZATION:
    'User is already a member of this organization',
  MEMBER_NOT_FOUND: 'Member not found',
  ROLE_NOT_FOUND: 'Role not found',
  TEAM_NOT_FOUND: 'Team not found',
  YOU_CANNOT_LEAVE_THE_ORGANIZATION_AS_THE_ONLY_OWNER:
    'You cannot leave the organization as the only owner',
  YOU_ARE_NOT_ALLOWED_TO_DELETE_THIS_MEMBER:
    'You are not allowed to delete this member',
  YOU_ARE_NOT_ALLOWED_TO_INVITE_USERS_TO_THIS_ORGANIZATION:
    'You are not allowed to invite users to this organization',
  USER_IS_ALREADY_INVITED_TO_THIS_ORGANIZATION:
    'User is already invited to this organization',
  INVITATION_NOT_FOUND: 'Invitation not found',
  YOU_ARE_NOT_THE_RECIPIENT_OF_THE_INVITATION:
    'You are not the recipient of the invitation',
  EMAIL_VERIFICATION_REQUIRED_BEFORE_ACCEPTING_OR_REJECTING_INVITATION:
    'Email verification required before accepting or rejecting invitation',
  EMAIL_VERIFICATION_REQUIRED_FOR_INVITATION:
    'Email verification required to view or list invitations for the session email',
  YOU_ARE_NOT_ALLOWED_TO_CANCEL_THIS_INVITATION:
    'You are not allowed to cancel this invitation',
  YOU_ARE_NOT_ALLOWED_TO_LIST_INVITATIONS:
    'You are not allowed to list invitations for this organization',
  YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_MEMBER:
    'You are not allowed to update this member',
  ORGANIZATION_MEMBERSHIP_LIMIT_REACHED:
    'Organization membership limit reached',
  YOU_ARE_NOT_ALLOWED_TO_CREATE_TEAMS_IN_THIS_ORGANIZATION:
    'You are not allowed to create teams in this organization',
  YOU_ARE_NOT_ALLOWED_TO_DELETE_TEAMS_IN_THIS_ORGANIZATION:
    'You are not allowed to delete teams in this organization',
  YOU_ARE_NOT_ALLOWED_TO_UPDATE_THIS_TEAM:
    'You are not allowed to update this team',
  INVITATION_LIMIT_REACHED: 'Invitation limit reached',
  USER_IS_NOT_A_MEMBER_OF_THE_TEAM: 'User is not a member of the team',
  YOU_ARE_NOT_ALLOWED_TO_CREATE_A_NEW_TEAM_MEMBER:
    'You are not allowed to create a new member',
  YOU_ARE_NOT_ALLOWED_TO_REMOVE_A_TEAM_MEMBER:
    'You are not allowed to remove a team member',
  YOU_ARE_NOT_ALLOWED_TO_CREATE_A_ROLE: 'You are not allowed to create a role',
  YOU_ARE_NOT_ALLOWED_TO_UPDATE_A_ROLE: 'You are not allowed to update a role',
  YOU_ARE_NOT_ALLOWED_TO_DELETE_A_ROLE: 'You are not allowed to delete a role',
  YOU_ARE_NOT_ALLOWED_TO_LIST_A_ROLE: 'You are not allowed to list a role',
  YOU_ARE_NOT_ALLOWED_TO_GET_A_ROLE: 'You are not allowed to get a role',
  INVALID_RESOURCE: 'The provided permission includes an invalid resource',
  ROLE_NAME_IS_ALREADY_TAKEN: 'That role name is already taken',
  ROLE_IS_ASSIGNED_TO_MEMBERS:
    'Cannot delete a role that is assigned to members. Please reassign the members to a different role first'
} as const;

export type ErrorCode = keyof typeof ERROR_MESSAGES;

/** A Better Auth style API error: `{code, message}` with a fixed status. */
export class AuthError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message?: string
  ) {
    super(
      message ??
        (ERROR_MESSAGES as Record<string, string>)[code] ??
        code.replace(/_/g, ' ').toLowerCase()
    );
  }
}

export const err = (status: number, code: ErrorCode, message?: string) =>
  new AuthError(status, code, message);
export const badRequest = (code: ErrorCode, message?: string) =>
  err(400, code, message);
export const forbidden = (code: ErrorCode, message?: string) =>
  err(403, code, message);
export const unauthorized = (code: ErrorCode = 'UNAUTHORIZED') =>
  err(401, code);
export const validationError = (field: string, message: string) =>
  new AuthError(400, 'VALIDATION_ERROR', `[body.${field}] ${message}`);
