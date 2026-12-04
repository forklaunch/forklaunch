/**
 * The shape the Better Auth client infers its user fields from
 * (`inferAdditionalFields<BetterAuthConfig>()` in the generated client SDK).
 * iam-base speaks Better Auth's wire protocol without depending on Better
 * Auth, so it states the same user fields iam-better-auth configures as a
 * plain type. Apps that switched from iam-better-auth keep their client SDK
 * unchanged.
 */
export type BetterAuthConfig = {
  emailAndPassword: { enabled: true };
  user: {
    additionalFields: {
      firstName: { type: 'string'; required: true };
      lastName: { type: 'string'; required: true };
      phoneNumber: { type: 'string'; required: false };
    };
  };
};
