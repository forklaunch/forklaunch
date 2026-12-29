import { ZodSchemaValidator } from '@forklaunch/validator/zod';
import {
  literal,
  mockSchemaValidator,
  optional,
  union
} from '@forklaunch/validator/tests/mockSchemaValidator';
import {
  generateOpenApiSpecs,
  OPENAPI_DEFAULT_VERSION
} from '../src/http/openApiV3Generator/openApiV3Generator';

describe('openApiV3Generator tests', () => {
  const testSchema = {
    test: union(['a', optional(literal('test'))] as const)
  };

  test('generate openApiV3', async () => {
    const generatedOpenApiSpec = generateOpenApiSpecs(
      mockSchemaValidator,
      ['http://localhost:8000'],
      ['Main Server'],
      {
        basePath: '/api',
        routes: [
          {
            basePath: '/test',
            path: '/',
            method: 'get',
            contractDetails: {
              name: 'Test Contract',
              access: 'public',
              summary: 'Test Contract Summary',
              body: testSchema,
              params: testSchema,
              requestHeaders: testSchema,
              query: testSchema,
              responses: {
                200: testSchema
              }
            }
          }
        ],
        routers: [],
        _fetchMap: {},
        sdk: {},
        sdkPaths: {}
      }
    );

    expect(generatedOpenApiSpec[OPENAPI_DEFAULT_VERSION]).toEqual({
      openapi: '3.1.0',
      info: { title: 'API Definition', version: 'latest' },
      components: {
        securitySchemes: {}
      },
      tags: [{ name: 'api', description: 'Api Operations' }],
      servers: [{ url: 'http://localhost:8000', description: 'Main Server' }],
      paths: {
        '/api': {
          get: {
            operationId: undefined,
            'x-forklaunch-access': 'public',
            tags: ['api'],
            summary: 'Test Contract: Test Contract Summary',
            parameters: [
              {
                name: 'test',
                in: 'path',
                required: true,
                schema: { type: 'string' }
              },
              // The mock schema rejects a missing value, so both are required.
              {
                name: 'test',
                in: 'header',
                required: true,
                schema: { type: 'string' }
              },
              {
                name: 'test',
                in: 'query',
                required: true,
                schema: { type: 'string' }
              }
            ],
            responses: {
              '200': {
                description: 'OK',
                content: { 'application/json': { schema: { type: 'string' } } },
                headers: undefined
              },
              '400': {
                description: 'Bad Request',
                content: { 'text/plain': { schema: { type: 'string' } } }
              },
              '404': {
                description: 'Not Found',
                content: { 'text/plain': { schema: { type: 'string' } } }
              },
              '500': {
                description: 'Internal Server Error',
                content: { 'text/plain': { schema: { type: 'string' } } }
              }
            },
            requestBody: {
              required: true,
              content: { 'application/json': { schema: { type: 'string' } } }
            }
          }
        }
      }
    });
  });

  test('generate openApiV3 with nested routers', async () => {
    const generatedOpenApiSpec = generateOpenApiSpecs(
      mockSchemaValidator,
      ['https://api.example.com:443'],
      ['Main Server'],
      {
        basePath: '/api',
        routes: [],
        routers: [
          {
            basePath: '/v1',
            routes: [
              {
                basePath: '/users',
                path: '/:id',
                method: 'get',
                contractDetails: {
                  name: 'Get User',
                  access: 'public',
                  summary: 'Get user by ID',
                  params: { id: literal('123') },
                  responses: {
                    200: testSchema
                  }
                }
              }
            ],
            routers: [],
            _fetchMap: {},
            sdk: {},
            sdkPaths: {}
          }
        ],
        _fetchMap: {},
        sdk: {},
        sdkPaths: {}
      }
    );

    expect(generatedOpenApiSpec[OPENAPI_DEFAULT_VERSION]).toMatchObject({
      openapi: '3.1.0',
      info: { title: 'API Definition', version: 'latest' },
      servers: [
        { url: 'https://api.example.com:443', description: 'Main Server' }
      ],
      paths: expect.objectContaining({
        '/api/v1/{id}': expect.objectContaining({
          get: expect.objectContaining({
            tags: ['api/v1'],
            summary: 'Get User: Get user by ID',
            parameters: expect.arrayContaining([
              expect.objectContaining({ name: 'id', in: 'path' })
            ])
          })
        })
      })
    });
  });

  test('marks access level and roles with x-forklaunch extensions', () => {
    const route = (path: string, contractDetails: Record<string, unknown>) => ({
      basePath: '/guard',
      path,
      method: 'get',
      contractDetails: {
        name: path,
        summary: path,
        responses: { 200: testSchema },
        ...contractDetails
      }
    });
    const jwt = { jwt: { signatureKey: 'k' } };
    const spec = generateOpenApiSpecs(
      mockSchemaValidator,
      ['http://x'],
      ['x'],
      {
        basePath: '/api',
        routes: [
          route('/public', { access: 'public' }),
          route('/me', { access: 'authenticated', auth: jwt }),
          route('/admin', {
            access: 'protected',
            auth: {
              ...jwt,
              allowedRoles: new Set(['owner', 'admin']),
              allowedPermissions: new Set(['billing:write'])
            }
          }),
          route('/svc', {
            access: 'internal',
            auth: { hmac: { secretKeys: { default: 'k' } } }
          }),
          // Undeclared access is derived from the auth, never public.
          route('/legacy', {
            auth: { ...jwt, forbiddenRoles: new Set(['x']) }
          }),
          route('/legacy-hmac', { auth: { hmac: { secretKeys: { a: 'k' } } } })
        ],
        routers: [],
        _fetchMap: {},
        sdk: {},
        sdkPaths: {}
      } as never
    )[OPENAPI_DEFAULT_VERSION];

    const op = (path: string) =>
      (spec.paths as Record<string, Record<string, Record<string, unknown>>>)[
        `/api${path}`
      ].get;

    expect(op('/public')['x-forklaunch-access']).toBe('public');
    expect(op('/public')['x-forklaunch-roles']).toBeUndefined();
    expect(op('/me')['x-forklaunch-access']).toBe('authenticated');
    expect(op('/admin')['x-forklaunch-access']).toBe('protected');
    expect(op('/admin')['x-forklaunch-roles']).toEqual(['admin', 'owner']);
    expect(op('/admin')['x-forklaunch-permissions']).toEqual(['billing:write']);
    expect(op('/svc')['x-forklaunch-access']).toBe('internal');
    expect(op('/legacy')['x-forklaunch-access']).toBe('protected');
    expect(op('/legacy-hmac')['x-forklaunch-access']).toBe('internal');
  });
  test('marks required query values and headers', () => {
    const zod = new ZodSchemaValidator();
    const spec = generateOpenApiSpecs(zod, ['http://x'], ['x'], {
      basePath: '/api',
      routes: [
        {
          basePath: '/jobs',
          path: '/failed',
          method: 'get',
          contractDetails: {
            name: 'failed',
            summary: 'failed',
            access: 'public',
            query: {
              organizationId: zod.string,
              limit: zod.optional(zod.number)
            },
            requestHeaders: {
              'idempotency-key': zod.string,
              'x-trace': zod.optional(zod.string)
            },
            responses: { 200: zod.string }
          }
        }
      ],
      routers: [],
      _fetchMap: {},
      sdk: {},
      sdkPaths: {}
    } as never)[OPENAPI_DEFAULT_VERSION];

    const parameters = (
      spec.paths as Record<
        string,
        Record<string, { parameters: { name: string; required?: boolean }[] }>
      >
    )[Object.keys(spec.paths as object)[0]].get.parameters;
    const required = Object.fromEntries(
      parameters.map((p) => [p.name, p.required === true])
    );
    expect(required).toEqual({
      organizationId: true,
      limit: false,
      'idempotency-key': true,
      'x-trace': false
    });
  });
});
