import {
  createCipheriv,
  createDecipheriv,
  createHash,
  randomBytes
} from 'node:crypto';
import type { GatewayChatMessage } from '../http/modelGatewayClient';

export interface PendingToolCall {
  id: string;
  name: string;
  arguments: string;
}

/** Everything needed to resume a run after the user decides on a tool call. */
export interface Continuation {
  /** 2 added `id`, `agent` and `tenantId`. Version 1 tokens are refused. */
  v: 2;
  /** Random and unique per approval. The approval store records it once decided. */
  id: string;
  /** The agent that issued it; agents sharing a key cannot redeem each other's. */
  agent: string;
  userId: string;
  /** The tenant (organization) it was issued in; null when the app has none. */
  tenantId: string | null;
  expiresAt: number;
  steps: number;
  messages: GatewayChatMessage[];
  /** The call awaiting approval first, then any later calls of the same model turn. */
  pending: PendingToolCall[];
  toolCalls: { id: string; name: string; ok: boolean }[];
}

/** Who may redeem a continuation. Every given field must match the token. */
export interface ContinuationBinding {
  userId: string;
  tenantId?: string | null;
  /** Checked when given. */
  agent?: string;
}

const MAX_TOKEN_BYTES = 256 * 1024;
/** Default time a user has to decide on an approval. */
export const CONTINUATION_TTL_MS = 15 * 60_000;
/** Longest configurable approval lifetime. */
export const MAX_CONTINUATION_TTL_MS = 24 * 60 * 60_000;

const key = (secret: string) =>
  createHash('sha256')
    .update(`forklaunch-agent-continuation:${secret}`)
    .digest();

export const newContinuationId = () => randomBytes(16).toString('base64url');

/**
 * Seals a continuation with AES-256-GCM: tool results inside stay confidential,
 * and any change makes it unreadable. The transcript travels in the token; the
 * server keeps only the id of each decided approval (see `ApprovalStore`).
 */
export function sealContinuation(value: Continuation, secret: string): string {
  const iv = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', key(secret), iv);
  const body = Buffer.concat([
    cipher.update(JSON.stringify(value), 'utf8'),
    cipher.final()
  ]);
  const token = Buffer.concat([iv, cipher.getAuthTag(), body]).toString(
    'base64url'
  );
  if (token.length > MAX_TOKEN_BYTES)
    throw new Error('This run is too long to pause for approval.');
  return token;
}

/**
 * Opens a token for the caller it was issued to. Tampered, foreign (another
 * user, tenant or agent), expired, older-version, oversized and malformed
 * tokens all yield `null`. Opening does NOT consume the token: single use is
 * enforced by claiming `id` in the approval store before anything runs.
 */
export function openContinuation(
  token: string,
  secret: string,
  binding: string | ContinuationBinding,
  now: number = Date.now()
): Continuation | null {
  const caller = typeof binding === 'string' ? { userId: binding } : binding;
  try {
    if (token.length > MAX_TOKEN_BYTES) return null;
    const raw = Buffer.from(token, 'base64url');
    if (raw.length < 28) return null;
    const decipher = createDecipheriv(
      'aes-256-gcm',
      key(secret),
      raw.subarray(0, 12),
      { authTagLength: 16 }
    );
    decipher.setAuthTag(raw.subarray(12, 28));
    const value = JSON.parse(
      Buffer.concat([
        decipher.update(raw.subarray(28)),
        decipher.final()
      ]).toString('utf8')
    ) as Continuation;
    if (
      value.v !== 2 ||
      typeof value.id !== 'string' ||
      !value.id ||
      value.userId !== caller.userId ||
      (value.tenantId ?? null) !== (caller.tenantId ?? null) ||
      (caller.agent !== undefined && value.agent !== caller.agent) ||
      typeof value.expiresAt !== 'number' ||
      value.expiresAt < now
    )
      return null;
    return value;
  } catch {
    return null;
  }
}
