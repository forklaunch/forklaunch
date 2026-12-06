/**
 * Verification and reset emails through the ForkLaunch managed email gateway
 * (plan/IAM-BASE-FIPS-AUTH.md section 9.9). iam-base never holds a mail
 * credential: createEmailClient() signs each request with INSTANCE_HMAC_KEY.
 */
import { createEmailClient } from '@forklaunch/core/http';

export interface EmailSender {
  sendVerification(to: string, url: string): Promise<void>;
  sendPasswordReset(to: string, url: string): Promise<void>;
}

/** Null unless PLATFORM_GATEWAY_URL, INSTANCE_ID and INSTANCE_HMAC_KEY are all set. */
export function createGatewayEmailSender(
  configured: boolean
): EmailSender | null {
  if (!configured) return null;
  const client = createEmailClient();
  return {
    async sendVerification(to, url) {
      await client.send({
        to,
        subject: 'Verify your email address',
        text: `Confirm your email address by opening this link:\n\n${url}\n\nIf you did not create an account, you can ignore this email.`,
        tags: { kind: 'email-verification' }
      });
    },
    async sendPasswordReset(to, url) {
      await client.send({
        to,
        subject: 'Reset your password',
        text: `Reset your password by opening this link within one hour:\n\n${url}\n\nIf you did not ask to reset your password, you can ignore this email.`,
        tags: { kind: 'password-reset' }
      });
    }
  };
}
