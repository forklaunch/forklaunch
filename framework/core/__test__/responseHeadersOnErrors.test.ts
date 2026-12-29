import { ZodSchemaValidator } from '@forklaunch/validator/zod';
import { describe, expect, it } from 'vitest';
import { parse } from '../src/http/middleware/response/parse.middleware';

// A streaming route declares the headers of its successful reply. A refusal
// (401 from the auth check, 429 from a limit) never carries them, and used to be
// rewritten into a 500 "Invalid response" because of it.
const validator = new ZodSchemaValidator();

function exchange(statusCode: number, headers: Record<string, string>) {
  const sent: { status?: number; body?: unknown } = {};
  const req = {
    schemaValidator: validator,
    contractDetails: {},
    context: { correlationId: 'test' }
  };
  const res = {
    statusCode,
    bodyData: 'Unauthorized',
    responseSchemas: {
      headers: validator.schemify({
        'Content-Type': validator.string,
        'Cache-Control': validator.string
      }),
      // Routes with auth declare their 401, as the router adds it.
      responses: { 200: validator.string, 401: validator.string }
    },
    getHeaders: () => headers,
    type: () => res,
    status: (code: number) => {
      sent.status = code;
      return res;
    },
    send: (body: unknown) => {
      sent.body = body;
      return res;
    }
  };
  let nextCalled = false;
  parse(req as never, res as never, () => {
    nextCalled = true;
  });
  return { sent, nextCalled };
}

describe('declared response headers', () => {
  it('are not required on a refusal', () => {
    const { sent, nextCalled } = exchange(401, {});
    expect(sent.status).toBeUndefined();
    expect(nextCalled).toBe(true);
  });

  it('are still required on a successful reply', () => {
    const { sent } = exchange(200, {});
    expect(sent.status).toBe(500);
    expect(String(sent.body)).toContain('Header');
  });

  it('pass when a successful reply carries them', () => {
    const { sent, nextCalled } = exchange(200, {
      'Content-Type': 'text/event-stream',
      'Cache-Control': 'no-cache'
    });
    expect(sent.status).toBeUndefined();
    expect(nextCalled).toBe(true);
  });
});
