import {
  isNever,
  isRecord,
  safeStringify,
  toPlainString
} from '@forklaunch/common';
import { ZodSchemaValidator, ZodType } from '@forklaunch/validator/zod';
import { FastMCP } from 'fastmcp';
import http from 'http';
import {
  discriminateBody,
  discriminateResponseBodies
} from '../router/discriminateBody';
import { unpackRouters } from '../router/unpackRouters';
import {
  createRouteMcpAuthenticate,
  mcpAuthHeaderNames,
  McpAuthenticate,
  McpLogger,
  McpRouteAuth,
  routeRequiresAuth,
  setGeneratedMcpAuthenticate
} from './mcpAuth';
import { getMcpTransportHeaders } from './mcpHttpHandler';
import {
  createMcpOAuthAuthenticate,
  resolveMcpOAuth,
  setGeneratedMcpOAuth
} from './mcpOAuth';
import {
  Body,
  HeadersObject,
  Method,
  ParamsObject,
  QueryObject,
  SchemaAuthMethods,
  SessionObject,
  VersionSchema
} from '../types/contractDetails.types';
import { ExpressLikeApplicationOptions } from '../types/expressLikeOptions';
import { ForklaunchRouter } from '../types/router.types';

function generateInputSchema(
  schemaValidator: ZodSchemaValidator,
  body?: Body<ZodSchemaValidator>,
  params?: ParamsObject<ZodSchemaValidator>,
  query?: QueryObject<ZodSchemaValidator>,
  requestHeaders?: HeadersObject<ZodSchemaValidator>,
  auth?: SchemaAuthMethods<
    ZodSchemaValidator,
    ParamsObject<ZodSchemaValidator>,
    Body<ZodSchemaValidator>,
    QueryObject<ZodSchemaValidator>,
    HeadersObject<ZodSchemaValidator>,
    VersionSchema<ZodSchemaValidator, Method>,
    unknown
  >
) {
  const toolHeaders = toolInputHeaders(requestHeaders, auth);
  let discriminatedBody:
    ReturnType<typeof discriminateBody<ZodSchemaValidator>> | undefined;

  if (body) {
    discriminatedBody = discriminateBody(schemaValidator, body);
  }
  return schemaValidator.schemify({
    ...(discriminatedBody && body
      ? {
          ...('contentType' in body ? { contentType: body.contentType } : {}),
          body: schemaValidator.schemify(discriminatedBody.schema)
        }
      : {}),
    ...(params
      ? {
          params: schemaValidator.schemify(params)
        }
      : {}),
    ...(query
      ? {
          query: schemaValidator.schemify(query)
        }
      : {}),
    ...(toolHeaders
      ? {
          headers: schemaValidator.schemify(toolHeaders)
        }
      : {})
  });
}

/**
 * The request headers a model may fill in for a tool: the route's declared
 * headers minus any that carry a credential. The only credential a route sees
 * is the one forwarded from the MCP request, so a model is never asked for a
 * token and cannot call a route as someone else.
 */
function toolInputHeaders(
  requestHeaders: HeadersObject<ZodSchemaValidator> | undefined,
  auth: { headerName?: string } | undefined
): HeadersObject<ZodSchemaValidator> | undefined {
  if (!requestHeaders) {
    return undefined;
  }
  const credentialHeaders = mcpAuthHeaderNames(auth);
  const headers = Object.fromEntries(
    Object.entries(requestHeaders).filter(
      ([name]) => !credentialHeaders.has(name.toLowerCase())
    )
  ) as HeadersObject<ZodSchemaValidator>;
  return Object.keys(headers).length > 0 ? headers : undefined;
}
/**
 * Builds the headers for a tool's call to its route. Like the Rust runtime,
 * the route's credential (`Authorization`, or the route's own auth header)
 * comes only from the MCP request, so routes apply their own auth to the
 * caller; a tool argument can neither supply nor override it. Correlation and
 * trace context also always come from the MCP request.
 */
function buildRouteHeaders(
  toolHeaders: Record<string, unknown> | undefined,
  contentType: string | undefined,
  auth?: { headerName?: string }
) {
  const transportHeaders = getMcpTransportHeaders();
  const routeHeaders = new Headers();
  const credentialHeaders = mcpAuthHeaderNames(auth);

  for (const [name, value] of Object.entries(toolHeaders ?? {})) {
    if (value != null && !credentialHeaders.has(name.toLowerCase())) {
      routeHeaders.set(name, String(value));
    }
  }
  for (const name of credentialHeaders) {
    const credential = transportHeaders?.get(name);
    if (credential) {
      routeHeaders.set(name, credential);
    }
  }
  const correlationId = transportHeaders?.get('x-correlation-id');
  if (correlationId) {
    routeHeaders.set('x-correlation-id', correlationId);
  }
  const traceparent = transportHeaders?.get('traceparent');
  if (traceparent) {
    routeHeaders.set('traceparent', traceparent);
    routeHeaders.delete('tracestate');
    const tracestate = transportHeaders?.get('tracestate');
    if (tracestate) {
      routeHeaders.set('tracestate', tracestate);
    }
  }
  if (contentType !== undefined) {
    routeHeaders.set('content-type', contentType);
  }

  return routeHeaders;
}

/**
 * Generates a ModelContextProtocol server from given routers.
 *
 * @template SV - A type that extends AnySchemaValidator.
 * @param {SV} schemaValidator - The schema validator.
 * @param {string | number} port - The port on which the server is running.
 * @param {ForklaunchRouter<SV>[]} routers - The routers to include in the server.
 * @returns {McpServer} - The generated ModelContextProtocol server.
 */
export function generateMcpServer<
  T extends Record<string, unknown> | undefined =
    Record<string, unknown> | undefined
>(
  schemaValidator: ZodSchemaValidator,
  protocol: 'http' | 'https',
  host: string,
  port: number,
  version: `${number}.${number}.${number}`,
  application: ForklaunchRouter<ZodSchemaValidator>,
  appOptions?: ExpressLikeApplicationOptions<
    ZodSchemaValidator,
    SessionObject<ZodSchemaValidator>
  >['mcp'],
  options?: ConstructorParameters<typeof FastMCP<T>>[0],
  contentTypeMap?: Record<string, string>,
  authenticate?: (
    request: http.IncomingMessage
  ) => Promise<Record<string, unknown> | undefined>,
  logger?: McpLogger
) {
  if (!(schemaValidator instanceof ZodSchemaValidator)) {
    throw new Error(
      'Schema validator must be an instance of ZodSchemaValidator'
    );
  }

  const exposedRoutes = collectMcpRoutes(application, appOptions);
  const oauth = resolveMcpOAuth(appOptions ? appOptions.oauth : undefined, {
    protocol,
    host,
    port,
    path: (appOptions && appOptions.path) || '/mcp'
  });
  // With OAuth on, the endpoint accepts only tokens issued for it.
  const resolvedAuthenticate = oauth
    ? (authenticate ?? createMcpOAuthAuthenticate(oauth))
    : resolveMcpAuthenticate(exposedRoutes, authenticate, logger);
  if (oauth) {
    // A fixed message: OAuth settings, tokens and claims are never logged.
    // The resource and its authorization servers are public in the metadata.
    logger?.info(
      'MCP: OAuth on; the endpoint accepts only access tokens issued for it and publishes its Protected Resource Metadata at /.well-known/oauth-protected-resource.'
    );
  }

  const mcpServer = new FastMCP({
    ...options,
    name: options?.name ?? 'mcp-server',
    version,
    authenticate: resolvedAuthenticate,
    ...(oauth
      ? {
          oauth: {
            ...options?.oauth,
            enabled: true,
            protectedResource: {
              resource: oauth.resource,
              authorizationServers: oauth.authorizationServers,
              bearerMethodsSupported: ['header'],
              ...(oauth.scopesSupported?.length
                ? { scopesSupported: oauth.scopesSupported }
                : {}),
              ...(oauth.resourceName
                ? { resourceName: oauth.resourceName }
                : {})
            }
          }
        }
      : {})
  });
  setGeneratedMcpAuthenticate(mcpServer, resolvedAuthenticate);
  setGeneratedMcpOAuth(mcpServer, oauth);

  exposedRoutes.forEach(({ fullPath, route }) => {
    const inputSchemas: ZodType[] = [];

    if (route.contractDetails.versions) {
      Object.values(route.contractDetails.versions).forEach((version) => {
        inputSchemas.push(
          generateInputSchema(
            schemaValidator,
            version.body,
            route.contractDetails.params,
            version.query,
            version.requestHeaders,
            route.contractDetails.auth
          )
        );
      });
    } else {
      inputSchemas.push(
        generateInputSchema(
          schemaValidator,
          route.contractDetails.body,
          route.contractDetails.params,
          route.contractDetails.query,
          route.contractDetails.requestHeaders,
          route.contractDetails.auth
        )
      );
    }

    inputSchemas.forEach((inputSchema, index) => {
      mcpServer.addTool({
        name:
          route.contractDetails.name +
          (Object.keys(route.contractDetails.versions ?? {}).length > 1
            ? ` [v${Object.keys(route.contractDetails.versions ?? {})[index]}]`
            : ''),
        description: route.contractDetails.summary,
        parameters: inputSchema,
        execute: async (args) => {
          const { contentType, body, params, query, headers } = args as {
            contentType?: string;
            params?: Record<string, string | number | boolean>;
            body?: unknown;
            query?: Record<string, string | number | boolean>;
            headers?: Record<string, unknown>;
          };

          let url = `${protocol}://${host}:${port}${fullPath}${route.path}`;

          if (params) {
            for (const key in params) {
              url = url.replace(
                `:${key}`,
                encodeURIComponent(params[key] as string)
              );
            }
          }

          let bodySchema;
          let responsesSchemas;
          if (route.contractDetails.versions) {
            const version = Object.values(route.contractDetails.versions)[
              index
            ];
            responsesSchemas = version.responses;
            if (version.body && schemaValidator.parse(inputSchema, args).ok) {
              bodySchema = version.body;
            }
          } else {
            bodySchema = route.contractDetails.body;
            responsesSchemas = route.contractDetails.responses;
          }

          const discriminatedBody = bodySchema
            ? discriminateBody(schemaValidator, bodySchema)
            : undefined;

          let parsedBody;
          if (discriminatedBody) {
            switch (discriminatedBody.parserType) {
              case 'json': {
                // Tool arguments contain schema values, including JSON strings.
                // Raw signed bytes use the explicit text/file body contracts.
                parsedBody =
                  body === undefined ? undefined : JSON.stringify(body);
                break;
              }
              case 'text': {
                parsedBody = body;
                break;
              }
              case 'file': {
                // a string body is the file's contents, not JSON
                parsedBody = Buffer.from(toPlainString(body));
                break;
              }
              case 'multipart': {
                const formData = new FormData();
                if (isRecord(body)) {
                  for (const key in body) {
                    if (typeof body[key] === 'string') {
                      if (
                        schemaValidator.isInstanceOf(
                          body[key],
                          schemaValidator.file
                        )
                      ) {
                        formData.append(
                          key,
                          new Blob([new Uint8Array(Buffer.from(body[key]))])
                        );
                      } else {
                        formData.append(key, body[key]);
                      }
                    } else {
                      throw new Error('Body is not a valid multipart object');
                    }
                  }
                } else {
                  throw new Error('Body is not a valid multipart object');
                }
                parsedBody = formData;
                break;
              }
              case 'urlEncoded': {
                if (isRecord(body)) {
                  parsedBody = new URLSearchParams(
                    Object.entries(body).map(([key, value]) => [
                      key,
                      toPlainString(value)
                    ])
                  );
                } else {
                  throw new Error('Body is not a valid url encoded object');
                }
                break;
              }
              default: {
                isNever(discriminatedBody.parserType);
                parsedBody = safeStringify(body);
                break;
              }
            }
          }

          if (query) {
            const queryString = new URLSearchParams(
              Object.entries(query).map(([key, value]) => [
                key,
                toPlainString(value)
              ])
            ).toString();
            url += queryString ? `?${queryString}` : '';
          }

          const response = await fetch(url, {
            method: route.method.toUpperCase(),
            headers: buildRouteHeaders(
              headers,
              discriminatedBody?.contentType != 'multipart/form-data'
                ? (contentType ?? discriminatedBody?.contentType)
                : undefined,
              route.contractDetails.auth
            ),
            body: parsedBody as BodyInit | null | undefined
          });

          if (response.status >= 300) {
            throw new Error(
              `Error received while proxying request to ${url}: ${await response.text()}`
            );
          }

          if (!responsesSchemas) {
            throw new Error('No responses schemas found');
          }

          const contractContentType = discriminateResponseBodies(
            schemaValidator,
            responsesSchemas
          )[response.status].contentType;
          switch (
            contentTypeMap && contentTypeMap[contractContentType]
              ? contentTypeMap[contractContentType]
              : contractContentType
          ) {
            case 'application/json':
              return {
                content: [
                  {
                    type: 'text' as const,
                    text: safeStringify(await response.json())
                  }
                ]
              };
            case 'text/plain':
              return {
                content: [
                  { type: 'text' as const, text: await response.text() }
                ]
              };
            case 'application/octet-stream':
              return {
                content: [
                  {
                    type: 'resource' as const,
                    resource: {
                      uri: response.url,
                      blob: Buffer.from(
                        await (await response.blob()).arrayBuffer()
                      ).toString('base64')
                    }
                  }
                ]
              };
            case 'text/event-stream':
              return {
                content: [
                  { type: 'text' as const, text: await response.text() }
                ]
              };
            default:
              return {
                content: [
                  { type: 'text' as const, text: await response.text() }
                ]
              };
          }
        }
      });
    });
  });

  return mcpServer;
}

type McpRoute = {
  fullPath: string;
  route: ForklaunchRouter<ZodSchemaValidator>['routes'][number];
  routeAuth: McpRouteAuth | undefined;
};

/**
 * The routes exposed as MCP tools, with each route's auth merged over its
 * router's global auth options (as the auth middleware merges them).
 */
function collectMcpRoutes(
  application: ForklaunchRouter<ZodSchemaValidator>,
  appOptions:
    | ExpressLikeApplicationOptions<
        ZodSchemaValidator,
        SessionObject<ZodSchemaValidator>
      >['mcp']
    | undefined
): McpRoute[] {
  const routes: McpRoute[] = [];
  const basePath = application.basePath === '/' ? '' : application.basePath;
  [
    { fullPath: basePath, router: application },
    ...unpackRouters<ZodSchemaValidator>(application.routers, [basePath])
  ].forEach(({ fullPath, router }) => {
    router.routes.forEach((route) => {
      if (!(
        route.contractDetails.options?.mcp ??
        router.routerOptions?.mcp ??
        appOptions !== false
      )) {
        return;
      }
      const globalAuth = router.routerOptions?.auth;
      routes.push({
        fullPath,
        route,
        routeAuth: routeRequiresAuth(route.contractDetails)
          ? ({
              ...(globalAuth ? globalAuth : {}),
              ...(route.contractDetails.auth as object)
            } as McpRouteAuth)
          : undefined
      });
    });
  });
  return routes;
}

/**
 * Decides how the MCP endpoint checks credentials.
 *
 * - An `authenticate` hook from `mcp.authenticate` is used as given.
 * - Otherwise, when any exposed tool calls a route that needs a credential,
 *   the endpoint requires one and verifies it the way those routes do (see
 *   `createRouteMcpAuthenticate`). Requests without a valid credential get a
 *   401, so the endpoint is never open in front of authenticated routes.
 * - With only public routes exposed, the endpoint stays open, as the routes
 *   themselves are.
 */
function resolveMcpAuthenticate(
  routes: McpRoute[],
  authenticate: McpAuthenticate | undefined,
  logger?: McpLogger
): McpAuthenticate | undefined {
  if (authenticate) {
    return authenticate;
  }
  const routeAuths = routes
    .map(({ routeAuth }) => routeAuth)
    .filter((auth): auth is McpRouteAuth => auth != null);
  if (routeAuths.length === 0) {
    return undefined;
  }
  logger?.info(
    `MCP: ${routeAuths.length} tool(s) call routes that require a credential, so the MCP endpoint requires one too and verifies it like those routes do. Set mcp.authenticate to replace this check.`
  );
  return createRouteMcpAuthenticate(routeAuths);
}
