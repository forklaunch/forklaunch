import { optional, string, SchemaValidator } from '@forklaunch/validator/zod';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  AgentError,
  defineAgent,
  InMemoryApprovalStore,
  localTools,
  mcpServer,
  openContinuation,
  sealContinuation,
  serviceTools,
  toolFactory,
  type AgentDefinition,
  type AgentEvent,
  type AgentTool,
  type ApprovalStore,
  type Continuation
} from '../src/agent';
import type {
  GatewayChatChunk,
  GatewayChatCompletion,
  GatewayChatRequest,
  ModelGatewayClient
} from '../src/http/modelGatewayClient';

const defineTool = toolFactory(SchemaValidator());
const context = (userId = 'user-1', tenantId?: string) => ({
  userId,
  tenantId,
  authorization: 'Bearer user-token',
  signal: new AbortController().signal
});
const SECRET = 'test-hmac-secret';

type Turn =
  | { content: string }
  | { calls: { name: string; arguments: Record<string, unknown> }[] };

/** Plays scripted model turns and records each request. */
function scripted(turns: Turn[]) {
  const requests: GatewayChatRequest[] = [];
  const signals: (AbortSignal | undefined)[] = [];
  let index = 0;
  const next = (request: GatewayChatRequest) => {
    requests.push(structuredClone(request));
    const turn = turns[index++];
    if (!turn) throw new Error('No scripted turn left');
    return turn;
  };
  const client: ModelGatewayClient = {
    models: async () => ({
      models: [],
      monthlyTokenBudget: 0,
      tokensUsedThisMonth: 0,
      requestsPerMinute: 0
    }),
    chat: {
      completions: {
        async create(request, options) {
          signals.push(options?.signal);
          const turn = next(request);
          return {
            id: 'c',
            object: 'chat.completion',
            created: 0,
            model: request.model,
            choices: [
              {
                index: 0,
                finish_reason: 'calls' in turn ? 'tool_calls' : 'stop',
                message:
                  'calls' in turn
                    ? {
                        role: 'assistant',
                        content: null,
                        tool_calls: turn.calls.map((call, i) => ({
                          id: `call_${index}_${i}`,
                          type: 'function',
                          function: {
                            name: call.name,
                            arguments: JSON.stringify(call.arguments)
                          }
                        }))
                      }
                    : { role: 'assistant', content: turn.content }
              }
            ]
          } satisfies GatewayChatCompletion;
        },
        async *stream(request) {
          const turn = next(request);
          const chunk = (
            delta: GatewayChatChunk['choices'][0]['delta'],
            finish?: string
          ) =>
            ({
              id: 'c',
              object: 'chat.completion.chunk',
              model: request.model,
              choices: [{ index: 0, delta, finish_reason: finish ?? null }]
            }) satisfies GatewayChatChunk;
          if ('content' in turn) {
            for (const part of turn.content.match(/.{1,4}/g) ?? [])
              yield chunk({ content: part });
            yield chunk({}, 'stop');
            return;
          }
          for (const [i, call] of turn.calls.entries()) {
            const args = JSON.stringify(call.arguments);
            yield chunk({
              tool_calls: [
                {
                  index: i,
                  id: `call_${i}`,
                  function: { name: call.name, arguments: args.slice(0, 3) }
                }
              ]
            });
            yield chunk({
              tool_calls: [{ index: i, function: { arguments: args.slice(3) } }]
            });
          }
          yield chunk({}, 'tool_calls');
        }
      }
    }
  };
  return { client: () => client, requests, signals };
}

const ran: string[] = [];
const lookup = defineTool({
  name: 'lookup_order',
  description: 'Look up an order by id.',
  inputSchema: { orderId: string, note: optional(string) },
  annotations: { readOnlyHint: true },
  handler: async (input: { orderId: string }) => {
    ran.push(`lookup:${input.orderId}`);
    return { orderId: input.orderId, status: 'shipped' };
  }
});
const cancel = defineTool({
  name: 'cancel_order',
  description: 'Cancel an order.',
  inputSchema: { orderId: string },
  annotations: { destructiveHint: true },
  handler: async (input: { orderId: string }) => {
    ran.push(`cancel:${input.orderId}`);
    return { cancelled: true };
  }
});

const agent = (
  turns: Turn[],
  streaming = false,
  overrides: Partial<AgentDefinition> = {}
) => {
  const model = scripted(turns);
  return {
    model,
    agent: defineAgent({
      name: 'assistant',
      instructions: 'Help with orders.',
      model: 'luna',
      sources: [localTools('assistant', [lookup, cancel])],
      continuationSecret: SECRET,
      // One process, one test: the in-memory store is enough here.
      approvals: { store: new InMemoryApprovalStore() },
      streaming,
      client: model.client,
      ...overrides
    })
  };
};

async function events(stream: AsyncGenerator<AgentEvent>) {
  const out: AgentEvent[] = [];
  for await (const event of stream) out.push(event);
  return out;
}

describe('agent', () => {
  it('lists tools in the MCP shape with approval flags', async () => {
    const listing = await agent([]).agent.listTools(context());
    expect(listing.agent).toBe('assistant');
    expect(listing.model).toBe('luna');
    // Sorted by name, like the Rust runtime.
    expect(listing.tools.map((t) => [t.name, t.requiresApproval])).toEqual([
      ['cancel_order', true],
      ['lookup_order', false]
    ]);
    expect(listing.tools[1]!.inputSchema).toMatchObject({
      type: 'object',
      properties: { orderId: { type: 'string' } }
    });
    expect(listing.tools[1]!.source).toEqual({
      kind: 'local',
      name: 'assistant'
    });
  });

  it('runs read-only tools without asking and offers them to the model', async () => {
    ran.length = 0;
    const { agent: a, model } = agent([
      { calls: [{ name: 'lookup_order', arguments: { orderId: 'A1' } }] },
      { content: 'Order A1 has shipped.' }
    ]);
    const result = await a.run({ task: 'Where is A1?' }, context());
    expect(result.answer).toBe('Order A1 has shipped.');
    expect(ran).toEqual(['lookup:A1']);
    expect(model.requests[0]!.tools).toHaveLength(2);
    const toolMessage = model.requests[1]!.messages.find(
      (m) => m.role === 'tool'
    );
    expect(JSON.parse(String(toolMessage!.content))).toEqual({
      orderId: 'A1',
      status: 'shipped'
    });
  });

  it('hands the run signal to a non-streaming model call', async () => {
    const { agent: a, model } = agent([{ content: 'Done.' }]);
    const ctx = context();
    await a.run({ task: 'Anything?' }, ctx);
    expect(model.signals).toEqual([ctx.signal]);
  });

  it('pauses before a tool that changes data and resumes after approval', async () => {
    ran.length = 0;
    const { agent: a } = agent([
      { calls: [{ name: 'cancel_order', arguments: { orderId: 'B2' } }] },
      { content: 'Cancelled B2.' }
    ]);
    const first = await a.run({ task: 'Cancel B2' }, context());
    expect(first.answer).toBeNull();
    expect(first.approval).toMatchObject({
      name: 'cancel_order',
      arguments: { orderId: 'B2' }
    });
    expect(ran).toEqual([]);
    const second = await a.run(
      { continuation: first.approval!.continuation, decision: 'approve' },
      context()
    );
    expect(ran).toEqual(['cancel:B2']);
    expect(second.answer).toBe('Cancelled B2.');
    expect(second.toolCalls).toEqual([
      { id: first.approval!.id, name: 'cancel_order', ok: true }
    ]);
  });

  it('tells the model when the user declines, without running the tool', async () => {
    ran.length = 0;
    const { agent: a, model } = agent([
      { calls: [{ name: 'cancel_order', arguments: { orderId: 'C3' } }] },
      { content: 'I did not cancel C3.' }
    ]);
    const first = await a.run({ task: 'Cancel C3' }, context());
    const second = await a.run(
      { continuation: first.approval!.continuation, decision: 'deny' },
      context()
    );
    expect(ran).toEqual([]);
    expect(second.answer).toBe('I did not cancel C3.');
    expect(JSON.stringify(model.requests[1]!.messages)).toContain('declined');
  });

  it('rejects continuations from another user or that were changed', async () => {
    const { agent: a } = agent([
      { calls: [{ name: 'cancel_order', arguments: { orderId: 'D4' } }] }
    ]);
    const first = await a.run({ task: 'Cancel D4' }, context());
    const token = first.approval!.continuation;
    expect(openContinuation(token, SECRET, 'user-2')).toBeNull();
    expect(
      openContinuation(`${token.slice(0, -2)}xx`, SECRET, 'user-1')
    ).toBeNull();
    expect(openContinuation(token, 'other-secret', 'user-1')).toBeNull();
    await expect(
      a.run({ continuation: token, decision: 'approve' }, context('user-2'))
    ).rejects.toThrow(/expired or belongs to another session/);
  });

  it('streams deltas, joins streamed tool-call fragments and reports each step', async () => {
    ran.length = 0;
    const { agent: a } = agent(
      [
        { calls: [{ name: 'lookup_order', arguments: { orderId: 'E5' } }] },
        { content: 'E5 has shipped.' }
      ],
      true
    );
    const out = await events(a.stream({ task: 'E5?' }, context()));
    expect(out.map((e) => e.type)).toEqual([
      'status',
      'tool_call',
      'tool_result',
      ...Array(4).fill('delta'),
      'done'
    ]);
    expect(out[1]).toMatchObject({
      name: 'lookup_order',
      arguments: { orderId: 'E5' }
    });
    expect(ran).toEqual(['lookup:E5']);
  });

  it('reports invalid tool input to the model instead of running the tool', async () => {
    ran.length = 0;
    const { agent: a, model } = agent([
      { calls: [{ name: 'lookup_order', arguments: { orderId: 7 } }] },
      { content: 'I need a valid order id.' }
    ]);
    const out = await events(a.stream({ task: 'x' }, context()));
    expect(out.find((e) => e.type === 'tool_result')).toMatchObject({
      ok: false
    });
    expect(ran).toEqual([]);
    expect(JSON.stringify(model.requests[1]!.messages)).toContain('orderId');
  });

  it('forces a final answer without tools after the step limit', async () => {
    const turns: Turn[] = Array(8).fill({
      calls: [{ name: 'lookup_order', arguments: { orderId: 'F' } }]
    });
    const { agent: a, model } = agent([...turns, { content: 'Done.' }]);
    const result = await a.run({ task: 'loop' }, context());
    expect(result.answer).toBe('Done.');
    expect(model.requests.at(-1)!.tools).toBeUndefined();
  });

  it('refuses empty and oversized tasks', async () => {
    const { agent: a } = agent([]);
    await expect(a.run({ task: '  ' }, context())).rejects.toMatchObject({
      status: 400
    });
    await expect(
      a.run({ task: 'x'.repeat(8001) }, context())
    ).rejects.toMatchObject({ status: 400 });
  });

  it('turns an app service OpenAPI document into tools called with the caller’s auth', async () => {
    const calls: {
      url: string;
      method: string;
      auth: string | null;
      body?: string;
    }[] = [];
    const fetchStub = (async (input: string | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith('/api/v1/openapi'))
        return Response.json({
          latest: {
            paths: {
              '/records/{id}': {
                get: {
                  operationId: 'GetRecord',
                  summary: 'Get a record',
                  parameters: [
                    { name: 'id', in: 'path', schema: { type: 'string' } }
                  ]
                },
                delete: {
                  operationId: 'DeleteRecord',
                  parameters: [{ name: 'id', in: 'path' }]
                }
              },
              '/records': {
                post: {
                  operationId: 'CreateRecord',
                  requestBody: {
                    content: {
                      'application/json': {
                        schema: { $ref: '#/components/schemas/New' }
                      }
                    }
                  }
                }
              },
              '/api/v1/openapi': { get: { operationId: 'Spec' } },
              '/health': { get: { operationId: 'Health' } }
            },
            components: {
              schemas: {
                New: {
                  type: 'object',
                  properties: { title: { type: 'string' } }
                }
              }
            }
          }
        });
      const headers = new Headers(init?.headers);
      calls.push({
        url,
        method: init?.method ?? 'GET',
        auth: headers.get('authorization'),
        body: init?.body as string
      });
      return Response.json({ id: 'r1' });
    }) as typeof fetch;
    const source = serviceTools('records', {
      url: 'http://records:8000/',
      fetch: fetchStub
    });
    const tools = await source.list(context());
    expect(tools.map((t) => [t.name, t.annotations])).toEqual([
      ['records__get_record', { readOnlyHint: true }],
      [
        'records__delete_record',
        { readOnlyHint: false, destructiveHint: true }
      ],
      ['records__create_record', { readOnlyHint: false }]
    ]);
    expect(tools[2]!.inputSchema).toMatchObject({
      properties: {
        body: { type: 'object', properties: { title: { type: 'string' } } }
      },
      required: ['body']
    });
    await tools[0]!.handler({ params: { id: 'a b' } }, context());
    await tools[2]!.handler({ body: { title: 'x' } }, context());
    expect(calls).toEqual([
      {
        url: 'http://records:8000/records/a%20b',
        method: 'GET',
        auth: 'Bearer user-token',
        body: undefined
      },
      {
        url: 'http://records:8000/records',
        method: 'POST',
        auth: 'Bearer user-token',
        body: '{"title":"x"}'
      }
    ]);
  });

  it('lists an unreachable source as unavailable instead of failing', async () => {
    const a = defineAgent({
      name: 'assistant',
      instructions: 'x',
      model: 'luna',
      sources: [
        localTools('assistant', [lookup]),
        serviceTools('billing', {
          url: 'http://billing:8000',
          fetch: (async () => new Response('', { status: 500 })) as typeof fetch
        })
      ],
      continuationSecret: SECRET
    });
    const listing = await a.listTools(context());
    expect(listing.tools.map((t) => [t.name, t.available])).toEqual([
      ['billing__unavailable', false],
      ['lookup_order', true]
    ]);
    expect(listing.tools[0]!.unavailableReason).toMatch(/billing/);
  });
});

describe('external MCP servers', () => {
  it('lists and calls tools on a real streamable-HTTP MCP server', async () => {
    const { FastMCP } = await import('fastmcp');
    const { z } = await import('zod');
    const server = new FastMCP({ name: 'notes', version: '1.0.0' });
    const seen: string[] = [];
    server.addTool({
      name: 'searchNotes',
      description: 'Search notes by text.',
      parameters: z.object({ text: z.string() }),
      annotations: { readOnlyHint: true },
      execute: async ({ text }, context) => {
        seen.push(`${text}:${String(context.session === undefined)}`);
        return JSON.stringify({ hits: [`note about ${text}`] });
      }
    });
    const port = 20000 + Math.floor(Math.random() * 20000);
    await server.start({
      transportType: 'httpStream',
      // Explicit IPv4 on both ends: `localhost` can bind ::1 and dial 127.0.0.1.
      httpStream: { host: '127.0.0.1', port, endpoint: '/mcp' }
    });
    try {
      const source = mcpServer({
        name: 'notes',
        url: `http://127.0.0.1:${port}/mcp`,
        headers: { authorization: 'Bearer token', 'x-empty': undefined }
      });
      const tools = await source.list(context());
      expect(
        tools.map((t) => [
          t.name,
          t.annotations.readOnlyHint,
          t.annotations.openWorldHint
        ])
      ).toEqual([['notes__search_notes', true, true]]);
      expect(tools[0]!.inputSchema).toMatchObject({
        properties: { text: { type: 'string' } }
      });
      const result = await tools[0]!.handler({ text: 'tax' }, context());
      expect(JSON.stringify(result)).toContain('note about tax');
      expect(seen).toHaveLength(1);
    } finally {
      await server.stop();
    }
  }, 20000);
});

/**
 * A cache shared by every copy of the app, with the one method the approval
 * store uses. Like Redis `SET NX PX`, the claim itself is a single step; the
 * awaits around it let simultaneous callers interleave.
 */
function sharedCache() {
  const keys = new Map<string, number>();
  const claims: { key: string; ttlMilliseconds: number }[] = [];
  return {
    keys,
    claims,
    async putRecordIfAbsent<T>(record: {
      key: string;
      value: T;
      ttlMilliseconds: number;
    }) {
      await new Promise((resolve) => setTimeout(resolve, 2));
      claims.push({ key: record.key, ttlMilliseconds: record.ttlMilliseconds });
      const until = keys.get(record.key);
      const first = until === undefined || until <= Date.now();
      if (first) keys.set(record.key, Date.now() + record.ttlMilliseconds);
      await new Promise((resolve) => setTimeout(resolve, 2));
      return first;
    }
  };
}

const cancelTurns = (orderId: string): Turn[] => [
  { calls: [{ name: 'cancel_order', arguments: { orderId } }] },
  { content: `Cancelled ${orderId}.` },
  // Left over on purpose: a replay that got as far as the model would use it.
  { content: 'A second run answered.' }
];

describe('approvals are single-use', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('refuses the same approval posted a second time, without running the tool again', async () => {
    ran.length = 0;
    const { agent: a, model } = agent(cancelTurns('R1'));
    const first = await a.run({ task: 'Cancel R1' }, context());
    const decision = {
      continuation: first.approval!.continuation,
      decision: 'approve' as const
    };
    const approved = await a.run(decision, context());
    expect(approved.answer).toBe('Cancelled R1.');
    expect(ran).toEqual(['cancel:R1']);

    const replay = await a.run(decision, context()).catch((error) => error);
    expect(replay).toBeInstanceOf(AgentError);
    expect(replay).toMatchObject({
      status: 409,
      code: 'approval_already_used',
      message: 'This approval was already used. Ask again if you still want it.'
    });
    // The stream route reports the same thing as a typed error event.
    expect(await events(a.stream(decision, context()))).toEqual([
      {
        type: 'error',
        code: 'approval_already_used',
        message:
          'This approval was already used. Ask again if you still want it.'
      }
    ]);
    expect(ran).toEqual(['cancel:R1']);
    expect(model.requests).toHaveLength(2);
  });

  it('treats a re-encoded copy of the token as the same approval', async () => {
    ran.length = 0;
    const { agent: a } = agent(cancelTurns('R2'));
    const first = await a.run({ task: 'Cancel R2' }, context());
    const token = first.approval!.continuation;
    await a.run({ continuation: token, decision: 'approve' }, context());
    // base64 decoding is lenient, so these strings open to the same bytes.
    for (const variant of [
      `${token}=`,
      ` ${token}`,
      token.replace(/-/g, '+').replace(/_/g, '/')
    ])
      await expect(
        a.run({ continuation: variant, decision: 'approve' }, context())
      ).rejects.toMatchObject({ code: 'approval_already_used' });
    expect(ran).toEqual(['cancel:R2']);
  });

  it('runs the tool exactly once when the same approval is posted at the same time to several copies', async () => {
    ran.length = 0;
    const cache = sharedCache();
    // Two copies of the app behind a load balancer: separate agents, one cache.
    const copy = () =>
      agent(cancelTurns('C1'), false, { approvals: { store: cache } }).agent;
    const copies = [copy(), copy()];
    const first = await copies[0]!.run({ task: 'Cancel C1' }, context());
    const decision = {
      continuation: first.approval!.continuation,
      decision: 'approve' as const
    };
    const results = await Promise.allSettled(
      Array.from({ length: 12 }, (_, i) =>
        copies[i % 2]!.run(decision, context())
      )
    );
    expect(results.filter((r) => r.status === 'fulfilled')).toHaveLength(1);
    for (const result of results)
      if (result.status === 'rejected')
        expect(result.reason).toMatchObject({
          status: 409,
          code: 'approval_already_used'
        });
    expect(ran).toEqual(['cancel:C1']);
    // One key, namespaced by agent, kept until the token can no longer open.
    expect(new Set(cache.claims.map((c) => c.key)).size).toBe(1);
    expect(cache.claims[0]!.key).toMatch(/^agent-approval:assistant:.{22}$/);
    expect(cache.claims[0]!.ttlMilliseconds).toBeGreaterThan(15 * 60_000);
  });

  it('consumes the approval on deny: it cannot be approved afterwards', async () => {
    ran.length = 0;
    const { agent: a } = agent([
      { calls: [{ name: 'cancel_order', arguments: { orderId: 'D1' } }] },
      { content: 'I did not cancel D1.' }
    ]);
    const first = await a.run({ task: 'Cancel D1' }, context());
    const token = first.approval!.continuation;
    const denied = await a.run(
      { continuation: token, decision: 'deny' },
      context()
    );
    expect(denied.answer).toBe('I did not cancel D1.');
    await expect(
      a.run({ continuation: token, decision: 'approve' }, context())
    ).rejects.toMatchObject({ status: 409, code: 'approval_already_used' });
    expect(ran).toEqual([]);
  });

  it('consumes the approval on approve: it cannot be denied or approved afterwards', async () => {
    ran.length = 0;
    const { agent: a } = agent(cancelTurns('D2'));
    const first = await a.run({ task: 'Cancel D2' }, context());
    const token = first.approval!.continuation;
    await a.run({ continuation: token, decision: 'approve' }, context());
    await expect(
      a.run({ continuation: token, decision: 'deny' }, context())
    ).rejects.toMatchObject({ code: 'approval_already_used' });
    expect(ran).toEqual(['cancel:D2']);
  });

  it('expires approvals after 15 minutes by default, and after approvals.ttlMs when set', async () => {
    ran.length = 0;
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-11-30T12:00:00Z'));
    const issue = async (ttlMs?: number) => {
      const { agent: a } = agent(cancelTurns('E1'), false, {
        approvals: { store: new InMemoryApprovalStore(), ttlMs }
      });
      const first = await a.run({ task: 'Cancel E1' }, context());
      return { a, token: first.approval!.continuation };
    };
    const byDefault = await issue();
    const short = await issue(60_000);
    expect(openContinuation(byDefault.token, SECRET, 'user-1')!.expiresAt).toBe(
      Date.now() + 15 * 60_000
    );

    vi.setSystemTime(Date.now() + 60_001);
    await expect(
      short.a.run({ continuation: short.token, decision: 'approve' }, context())
    ).rejects.toMatchObject({ status: 400, code: 'approval_invalid' });

    vi.setSystemTime(Date.now() + 14 * 60_000 + 1);
    await expect(
      byDefault.a.run(
        { continuation: byDefault.token, decision: 'approve' },
        context()
      )
    ).rejects.toMatchObject({ status: 400, code: 'approval_invalid' });
    expect(ran).toEqual([]);

    for (const ttlMs of [0, 999, 24 * 60 * 60_000 + 1, Number.NaN])
      expect(() => agent([], false, { approvals: { ttlMs } })).toThrow(
        /approvals.ttlMs/
      );
  });

  it('only lets the user, tenant and agent it was issued to redeem an approval', async () => {
    ran.length = 0;
    const store = new InMemoryApprovalStore();
    const { agent: a } = agent(cancelTurns('X1'), false, {
      approvals: { store }
    });
    // Same sealing key and store, different agent name.
    const { agent: other } = agent(cancelTurns('X1'), false, {
      name: 'billing',
      approvals: { store }
    });
    const first = await a.run(
      { task: 'Cancel X1' },
      context('user-1', 'org-a')
    );
    const decision = {
      continuation: first.approval!.continuation,
      decision: 'approve' as const
    };
    const invalid = { status: 400, code: 'approval_invalid' };
    // Another signed-in user of the same tenant.
    await expect(
      a.run(decision, context('user-2', 'org-a'))
    ).rejects.toMatchObject(invalid);
    // The same user signed in to another tenant, or to none.
    await expect(
      a.run(decision, context('user-1', 'org-b'))
    ).rejects.toMatchObject(invalid);
    await expect(a.run(decision, context('user-1'))).rejects.toMatchObject(
      invalid
    );
    // Another agent that shares HMAC_SECRET_KEY.
    await expect(
      other.run(decision, context('user-1', 'org-a'))
    ).rejects.toMatchObject(invalid);
    expect(ran).toEqual([]);
    expect(store.size).toBe(0);
    // Refused attempts do not use the approval up for its owner.
    const approved = await a.run(decision, context('user-1', 'org-a'));
    expect(approved.answer).toBe('Cancelled X1.');
    expect(ran).toEqual(['cancel:X1']);
  });

  it('refuses tokens in the version 1 format, which had no id to claim', async () => {
    ran.length = 0;
    const { agent: a } = agent(cancelTurns('V1'));
    const v1 = sealContinuation(
      {
        v: 1,
        userId: 'user-1',
        expiresAt: Date.now() + 60_000,
        steps: 1,
        messages: [],
        pending: [
          { id: 'call_1', name: 'cancel_order', arguments: '{"orderId":"V1"}' }
        ],
        toolCalls: []
      } as unknown as Continuation,
      SECRET
    );
    await expect(
      a.run({ continuation: v1, decision: 'approve' }, context())
    ).rejects.toMatchObject({ status: 400, code: 'approval_invalid' });
    expect(ran).toEqual([]);
  });

  it('runs nothing when the approval store fails', async () => {
    ran.length = 0;
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let down = false;
    const memory = new InMemoryApprovalStore();
    const store: ApprovalStore = {
      claim: async (id, ttlMs) => {
        if (down) throw new Error('ECONNREFUSED');
        return memory.claim(id, ttlMs);
      }
    };
    const { agent: a } = agent(cancelTurns('S1'), false, {
      approvals: { store: () => store }
    });
    const first = await a.run({ task: 'Cancel S1' }, context());
    const decision = {
      continuation: first.approval!.continuation,
      decision: 'approve' as const
    };
    down = true;
    await expect(a.run(decision, context())).rejects.toMatchObject({
      status: 503,
      code: 'approval_store_unavailable'
    });
    expect(ran).toEqual([]);
    down = false;
    await a.run(decision, context());
    expect(ran).toEqual(['cancel:S1']);
  });

  it('rejects a cache that cannot claim atomically when the agent is defined', () => {
    const checkThenWrite = {
      peekRecord: async () => false,
      putRecord: async () => undefined
    };
    expect(() =>
      agent([], false, { approvals: { store: checkThenWrite as never } })
    ).toThrow(/putRecordIfAbsent/);
  });

  it('honours a deny even if the tool was re-annotated read-only in the meantime', async () => {
    ran.length = 0;
    let annotations: AgentTool['annotations'] = { destructiveHint: true };
    const { agent: a } = agent(
      [
        { calls: [{ name: 'cancel_order', arguments: { orderId: 'N1' } }] },
        { content: 'I did not cancel N1.' }
      ],
      false,
      {
        sources: [
          {
            kind: 'local',
            name: 'assistant',
            list: async () => [{ ...(cancel as AgentTool), annotations }]
          }
        ]
      }
    );
    const first = await a.run({ task: 'Cancel N1' }, context());
    annotations = { readOnlyHint: true };
    await a.run(
      { continuation: first.approval!.continuation, decision: 'deny' },
      context()
    );
    expect(ran).toEqual([]);
  });
});

describe('an agent without an approval store', () => {
  afterEach(() => vi.restoreAllMocks());

  it('still runs read-only tools, never touching a store', async () => {
    ran.length = 0;
    const claim = vi.fn(() => true);
    for (const approvals of [undefined, { store: { claim } }]) {
      const { agent: a } = agent(
        [
          { calls: [{ name: 'lookup_order', arguments: { orderId: 'A1' } }] },
          { content: 'Order A1 has shipped.' }
        ],
        false,
        { approvals, sources: [localTools('assistant', [lookup])] }
      );
      const result = await a.run({ task: 'Where is A1?' }, context());
      expect(result.answer).toBe('Order A1 has shipped.');
      expect(result.approval).toBeUndefined();
    }
    expect(ran).toEqual(['lookup:A1', 'lookup:A1']);
    expect(claim).not.toHaveBeenCalled();
  });

  it('switches off tools that need approval, says why, and accepts no decision', async () => {
    ran.length = 0;
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const { agent: a, model } = agent(
      [
        // A model that names the tool anyway gets "Unknown tool", not a run.
        { calls: [{ name: 'cancel_order', arguments: { orderId: 'Z9' } }] },
        { content: 'I cannot cancel orders.' }
      ],
      false,
      { approvals: undefined }
    );
    const listing = await a.listTools(context());
    expect(
      listing.tools.map((t) => [t.name, t.requiresApproval, t.available])
    ).toEqual([
      ['cancel_order', true, false],
      ['lookup_order', false, true]
    ]);
    expect(listing.tools[0]!.unavailableReason).toMatch(/approvals\.store/);

    const result = await a.run({ task: 'Cancel Z9' }, context());
    expect(result.approval).toBeUndefined();
    expect(result.answer).toBe('I cannot cancel orders.');
    expect(result.toolCalls).toEqual([
      { id: expect.any(String), name: 'cancel_order', ok: false }
    ]);
    expect(
      (model.requests[0]!.tools as { function: { name: string } }[]).map(
        (t) => t.function.name
      )
    ).toEqual(['lookup_order']);
    expect(ran).toEqual([]);
    expect(warn).toHaveBeenCalledTimes(1);
    expect(warn.mock.calls[0]![0]).toMatch(/cancel_order.*approvals\.store/s);

    // A validly sealed approval (from a copy that has a store) is refused too.
    const { agent: withStore } = agent(cancelTurns('Z9'));
    const issued = await withStore.run({ task: 'Cancel Z9' }, context());
    await expect(
      a.run(
        { continuation: issued.approval!.continuation, decision: 'approve' },
        context()
      )
    ).rejects.toMatchObject({ status: 503, code: 'approval_store_missing' });
    expect(ran).toEqual([]);
  });
});

describe('InMemoryApprovalStore', () => {
  it('claims each id once until it expires, and refuses new claims when full', () => {
    const store = new InMemoryApprovalStore({ maxEntries: 2 });
    expect(store.claim('a', 1000, 0)).toBe(true);
    expect(store.claim('a', 1000, 999)).toBe(false);
    expect(store.claim('b', 5000, 0)).toBe(true);
    // Full of unexpired approvals: fail closed rather than forget one.
    expect(() => store.claim('c', 1000, 500)).toThrow(/full/);
    expect(store.claim('a', 1000, 500)).toBe(false);
    // Expired entries make room.
    expect(store.claim('c', 1000, 1000)).toBe(true);
    expect(store.claim('a', 1000, 6000)).toBe(true);
  });
});
