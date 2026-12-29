import { describe, expect, it } from 'vitest';
import { parse } from '../src/http/middleware/request/parse.middleware';

// A NUL character in a search box or form field reached PostgreSQL, which
// cannot store or compare it, and the request failed with a 500. The request
// parser now refuses it as a client error before any handler runs.
function send(input: { query?: object; body?: unknown; params?: object }) {
  const sent: { status?: number; body?: unknown } = {};
  const req = {
    params: input.params ?? {},
    query: input.query ?? {},
    headers: {},
    body: input.body,
    contractDetails: {},
    context: { correlationId: 'test' },
    schemaValidator: {
      parse: (_schema: unknown, value: unknown) => ({ ok: true, value })
    },
    requestSchema: {}
  };
  const res = {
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

describe('null characters in request text', () => {
  it('are refused in a query value', () => {
    const { sent, nextCalled } = send({ query: { title: 'fl\u0000probe' } });
    expect(sent.status).toBe(400);
    expect(String(sent.body)).toContain('null character');
    expect(nextCalled).toBe(false);
  });

  it('are refused deep in a JSON body and in keys', () => {
    expect(
      send({ body: { items: [{ variantId: 'a\u0000b' }] } }).sent.status
    ).toBe(400);
    expect(send({ body: { ['k\u0000']: 1 } }).sent.status).toBe(400);
  });

  it('let ordinary text through', () => {
    const { sent, nextCalled } = send({
      query: { title: "O'Brien <b>" },
      body: { note: 'line\nbreak', n: 1 }
    });
    expect(sent.status).toBeUndefined();
    expect(nextCalled).toBe(true);
  });
});
