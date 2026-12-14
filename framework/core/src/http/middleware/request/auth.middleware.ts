import { isNever } from '@forklaunch/common';
import {
  AnySchemaValidator,
  prettyPrintParseErrors,
  SchemaValidator
} from '@forklaunch/validator';
import { JWTPayload } from 'jose';
import { ParsedQs } from 'qs';
import { discriminateAuthMethod } from '../../discriminateAuthMethod';
import { hasFeatureChecks } from '../../guards/hasFeatureChecks';
import { hasPermissionChecks } from '../../guards/hasPermissionChecks';
import { hasRoleChecks } from '../../guards/hasRoleChecks';
import { hasScopeChecks } from '../../guards/hasScopeChecks';
import { hasSubscriptionChecks } from '../../guards/hasSubscriptionChecks';
import {
  hasUnsupportedHmacChecks,
  isHmacMethod
} from '../../guards/isHmacMethod';
import { meta } from '../../telemetry/pinoLogger';
import { authLogContext, jwtFailureReason } from './authLogContext';
import {
  ForklaunchNextFunction,
  ForklaunchRequest,
  ForklaunchResponse,
  MapParamsSchema,
  MapReqBodySchema,
  MapReqHeadersSchema,
  MapReqQuerySchema,
  MapResBodyMapSchema,
  MapResHeadersSchema,
  MapSessionSchema,
  MapVersionedReqsSchema,
  ResolvedForklaunchRequest,
  VersionedRequests
} from '../../types/apiDefinition.types';
import {
  AuthMethods,
  Body,
  HeadersObject,
  Method,
  ParamsDictionary,
  ParamsObject,
  QueryObject,
  ResponsesObject,
  SessionObject,
  VersionSchema
} from '../../types/contractDetails.types';
import { ExpressLikeGlobalAuthOptions } from '../../types/expressLikeOptions';

const invalidAuthorizationTokenFormat = [
  401,
  'Invalid Authorization token format.'
] as const;
const invalidAuthorizationSignature = [
  403,
  'Invalid Authorization signature.'
] as const;
const invalidAuthorizationTokenPermissions = [
  403,
  'Invalid Authorization permissions.'
] as const;
const invalidAuthorizationTokenRoles = [
  403,
  'Invalid Authorization roles.'
] as const;
const invalidAuthorizationTokenFeatures = [
  403,
  'Required features not available.'
] as const;
const invalidAuthorizationSubscription = [
  403,
  'Active subscription required.'
] as const;
const invalidAuthorizationToken = [
  403,
  'Invalid Authorization token.'
] as const;
const invalidAuthorizationLogin = [
  403,
  'Invalid Authorization login.'
] as const;
const invalidScope = [403, 'Invalid scope for operation.'] as const;
const invalidAuthorizationMethod = [
  401,
  'Invalid Authorization method.'
] as const;
const authorizationTokenRequired = [
  401,
  'Authorization token required.'
] as const;
const invalidInstantiation = [
  500,
  'Invalid instantiation of authorization method.'
] as const;
const authorizationNotConfigured = [
  500,
  'No authorization method configured for this route.'
] as const;

/**
 * Parses a HMAC token part.
 *
 * @param {string} part - The part of the token.
 * @param {string} expectedKey - The expected key.
 * @returns {string | undefined} - The parsed part.
 */
function parseHmacTokenPart(
  part: string,
  expectedKey: string
): string | undefined {
  if (!part) return undefined;
  const [key, ...rest] = part.split('=');
  if (key !== expectedKey || rest.length === 0) return undefined;
  return rest.join('=');
}

/**
 * Checks the authorization token for validity.
 *
 * @param {AuthMethod} [authorizationMethod] - The method of authorization.
 * @param {string} [authorizationToken] - The authorization string.
 * @returns {Promise<[401 | 403, string] | string | undefined>} - The result of the authorization check.
 */
async function checkAuthorizationToken<
  SV extends AnySchemaValidator,
  P extends ParamsDictionary,
  ReqBody extends Record<string, unknown>,
  ReqQuery extends ParsedQs,
  ReqHeaders extends Record<string, string>,
  VersionedReqs extends VersionedRequests,
  SessionSchema extends SessionObject<SV>,
  BaseRequest
>(
  req: ForklaunchRequest<
    SV,
    P,
    ReqBody,
    ReqQuery,
    ReqHeaders,
    Extract<keyof VersionedReqs, string>,
    SessionSchema
  >,
  authorizationMethod?: AuthMethods<
    SV,
    P,
    ReqBody,
    ReqQuery,
    ReqHeaders,
    VersionedReqs,
    BaseRequest
  >,
  authorizationToken?: string,
  globalOptions?: ExpressLikeGlobalAuthOptions<SV, SessionSchema>,
  access?: 'public' | 'authenticated' | 'protected' | 'internal'
): Promise<readonly [400 | 401 | 403 | 500, string] | undefined> {
  // Fail closed: only `access: 'public'` routes skip authentication, and they
  // return before this is called. A non-public route that reaches here with
  // no auth method is a misconfiguration; registration rejects it, and this
  // rejects it again at request time in case the contract was changed later.
  if (authorizationMethod == null) {
    return authorizationNotConfigured;
  }

  const collapsedAuthorizationMethod = {
    ...globalOptions,
    ...authorizationMethod
  } as AuthMethods<
    SV,
    P,
    ReqBody,
    ReqQuery,
    ReqHeaders,
    VersionedReqs,
    BaseRequest
  > &
    Exclude<ExpressLikeGlobalAuthOptions<SV, SessionSchema>, false | undefined>;

  // Recheck the effective configuration in case it changed after registration.
  if (hasUnsupportedHmacChecks(collapsedAuthorizationMethod, access)) {
    return invalidInstantiation;
  }

  if (authorizationToken == null) {
    return authorizationTokenRequired;
  }

  const [tokenPrefix, ...tokenParts] = authorizationToken.split(' ');

  if (!tokenParts.length || !tokenPrefix) {
    return invalidAuthorizationTokenFormat;
  }

  let sessionPayload: (JWTPayload & SessionSchema) | null;

  const { type, auth } = await discriminateAuthMethod(
    collapsedAuthorizationMethod as AuthMethods<
      SV,
      P,
      ReqBody,
      ReqQuery,
      ReqHeaders,
      VersionedReqs,
      BaseRequest
    >,
    req.openTelemetryCollector
  );

  switch (type) {
    case 'hmac': {
      const [keyId, timestamp, nonce, signature] = tokenParts;
      if (
        keyId == null ||
        timestamp == null ||
        nonce == null ||
        signature == null ||
        tokenPrefix !== (collapsedAuthorizationMethod.tokenPrefix ?? 'HMAC')
      ) {
        return invalidAuthorizationToken;
      }

      if (!collapsedAuthorizationMethod.hmac?.secretKeys) {
        return invalidInstantiation;
      }

      const parsedKeyId = parseHmacTokenPart(keyId, 'keyId');
      const parsedTimestamp = parseHmacTokenPart(timestamp, 'ts');
      const parsedNonce = parseHmacTokenPart(nonce, 'nonce');
      const parsedSignature = parseHmacTokenPart(signature, 'signature');

      if (
        !parsedKeyId ||
        !parsedTimestamp ||
        !parsedNonce ||
        !parsedSignature
      ) {
        return invalidAuthorizationTokenFormat;
      }

      // A missing or malformed timestamp is rejected before anything is
      // computed; the freshness window itself is enforced by the verifier.
      const requestTimestamp = new Date(parsedTimestamp);
      if (Number.isNaN(requestTimestamp.getTime())) {
        return invalidAuthorizationTokenFormat;
      }

      // Only keys the app configured: an unknown key id (or an inherited
      // property name such as `constructor`) is a rejection, not a crash.
      const secretKeys = collapsedAuthorizationMethod.hmac.secretKeys;
      const secretKey = Object.prototype.hasOwnProperty.call(
        secretKeys,
        parsedKeyId
      )
        ? secretKeys[parsedKeyId]
        : undefined;
      if (typeof secretKey !== 'string' || secretKey.length === 0) {
        return invalidAuthorizationSignature;
      }

      // The signed path is the full wire path without the query string, as the
      // Rust verifiers and the universal-sdk signers use. The router-relative
      // `req.path` that older callers signed is deprecated but still accepted
      // unless HMAC_ACCEPT_MOUNT_RELATIVE_PATHS=false (it is not bound to a mount).
      // The verifier also enforces the timestamp window and claims the nonce
      // (once, for the path whose signature matched) to reject replays.
      let verificationResult = false;
      const signedPaths = hmacSignedPaths(req);
      for (const path of signedPaths) {
        verificationResult = Boolean(
          await auth.verificationFunction({
            method: req?.method ?? '',
            path,
            body: req?._rawBody ?? req?.body,
            timestamp: requestTimestamp,
            nonce: parsedNonce,
            signature: parsedSignature,
            secretKey,
            keyId: parsedKeyId
          })
        );
        if (verificationResult) {
          if (path !== signedPaths[0]) warnMountRelativeHmacPath();
          break;
        }
      }

      if (!verificationResult) {
        return invalidAuthorizationSignature;
      }

      sessionPayload = null;
      break;
    }
    case 'jwt': {
      const [token] = tokenParts;
      if (
        tokenPrefix !== (collapsedAuthorizationMethod.tokenPrefix ?? 'Bearer')
      ) {
        return invalidAuthorizationTokenFormat;
      }

      try {
        const decodedJwt =
          'decodeResource' in auth && auth.decodeResource
            ? await auth.decodeResource(token)
            : 'verificationFunction' in auth && auth.verificationFunction
              ? await auth.verificationFunction(token)
              : undefined;

        if (!decodedJwt) {
          return invalidAuthorizationToken;
        }

        sessionPayload = decodedJwt as JWTPayload & SessionSchema;
      } catch (error) {
        (
          req as ForklaunchRequest<
            SV,
            P,
            ReqBody,
            ReqQuery,
            ReqHeaders,
            Extract<keyof VersionedReqs, string>,
            SessionSchema
          >
        )?.openTelemetryCollector?.warn(
          'JWT Verification Failed',
          meta({
            reason: jwtFailureReason(error),
            error: error instanceof Error ? error.message : String(error),
            method: req.method,
            path: req.path,
            ...authLogContext(token)
          })
        );
        return invalidAuthorizationToken;
      }

      break;
    }
    case 'basic': {
      const [token] = tokenParts;

      if (
        tokenPrefix !== (collapsedAuthorizationMethod.tokenPrefix ?? 'Basic')
      ) {
        return invalidAuthorizationTokenFormat;
      }

      if (auth.decodeResource) {
        sessionPayload = (await auth.decodeResource(token)) as JWTPayload &
          SessionSchema;
      } else {
        const [username, password] = Buffer.from(token, 'base64')
          .toString('utf-8')
          .split(':');

        if (!username || !password) {
          return invalidAuthorizationTokenFormat;
        }

        if (!auth.login(username, password)) {
          return invalidAuthorizationLogin;
        }

        sessionPayload = {
          sub: username
        } as JWTPayload & SessionSchema;
      }
      break;
    }
    default:
      isNever(type);
      return [401, 'Invalid Authorization method.'];
  }

  if (isHmacMethod(collapsedAuthorizationMethod) && sessionPayload == null) {
    return;
  }

  if (sessionPayload == null) {
    return invalidAuthorizationToken;
  }

  req.session = sessionPayload;
  if (collapsedAuthorizationMethod.sessionSchema) {
    const parsedSession = (req.schemaValidator as SchemaValidator).parse(
      collapsedAuthorizationMethod.sessionSchema,
      sessionPayload
    );
    if (!parsedSession.ok) {
      return [
        400,
        `Invalid session: ${prettyPrintParseErrors(parsedSession.errors, 'Session')}`
      ];
    }
  }

  const resolvedRequest = req as ResolvedForklaunchRequest<
    SV,
    P,
    ReqBody,
    ReqQuery,
    ReqHeaders,
    VersionedReqs,
    SessionSchema,
    BaseRequest
  >;

  // `requiredScope` is enforced on its own. It used to be checked only when
  // `surfaceScopes` and `scopeHeirarchy` were both set, so a route declaring
  // just `requiredScope` let every caller through.
  const scopeChecked = hasScopeChecks(collapsedAuthorizationMethod);
  if (scopeChecked) {
    if (!collapsedAuthorizationMethod.surfaceScopes) {
      return [500, 'No scope surfacing function provided.'];
    }

    const resourceScopes = await collapsedAuthorizationMethod.surfaceScopes(
      sessionPayload,
      resolvedRequest
    );

    const requiredScope = collapsedAuthorizationMethod.requiredScope as string;
    if (!resourceScopes.has(requiredScope)) {
      return invalidScope;
    }

    // A declared hierarchy also rejects surfaced scopes outside it.
    const scopeHeirarchy = collapsedAuthorizationMethod.scopeHeirarchy;
    if (
      scopeHeirarchy &&
      !Array.from(resourceScopes).every(
        (scope) => scopeHeirarchy.indexOf(scope) > -1
      )
    ) {
      return invalidScope;
    }
  }

  // 'authenticated' routes only need a valid token (already verified above).
  // 'internal' routes use HMAC (already verified above, no RBAC).
  // Every other route enforces each RBAC declaration it makes: permissions
  // AND roles when both are declared (roles used to be ignored whenever
  // permissions were present).
  if (access !== 'authenticated' && access !== 'internal') {
    const permissionChecked = hasPermissionChecks(collapsedAuthorizationMethod);
    const roleChecked = hasRoleChecks(collapsedAuthorizationMethod);

    // Once a role or permission check is active, an explicit empty allow
    // set grants nothing. Omit it for a deny-only rule. The Rust adapter
    // preserves the same distinction in TypeScriptRbacPolicy.
    if (permissionChecked) {
      if (!collapsedAuthorizationMethod.surfacePermissions) {
        return [500, 'No permission surfacing function provided.'];
      }

      const resourcePermissions =
        await collapsedAuthorizationMethod.surfacePermissions(
          sessionPayload,
          resolvedRequest
        );

      if (
        'allowedPermissions' in collapsedAuthorizationMethod &&
        collapsedAuthorizationMethod.allowedPermissions
      ) {
        if (
          resourcePermissions.intersection(
            collapsedAuthorizationMethod.allowedPermissions
          ).size === 0
        ) {
          return invalidAuthorizationTokenPermissions;
        }
      }

      if (
        'forbiddenPermissions' in collapsedAuthorizationMethod &&
        collapsedAuthorizationMethod.forbiddenPermissions
      ) {
        if (
          resourcePermissions.intersection(
            collapsedAuthorizationMethod.forbiddenPermissions
          ).size !== 0
        ) {
          return invalidAuthorizationTokenPermissions;
        }
      }
    }

    if (roleChecked) {
      if (!collapsedAuthorizationMethod.surfaceRoles) {
        return [500, 'No role surfacing function provided.'];
      }

      const resourceRoles = await collapsedAuthorizationMethod.surfaceRoles(
        sessionPayload,
        resolvedRequest
      );

      if (
        'allowedRoles' in collapsedAuthorizationMethod &&
        collapsedAuthorizationMethod.allowedRoles
      ) {
        if (
          resourceRoles.intersection(collapsedAuthorizationMethod.allowedRoles)
            .size === 0
        ) {
          return invalidAuthorizationTokenRoles;
        }
      }

      if (
        'forbiddenRoles' in collapsedAuthorizationMethod &&
        collapsedAuthorizationMethod.forbiddenRoles
      ) {
        if (
          resourceRoles.intersection(
            collapsedAuthorizationMethod.forbiddenRoles
          ).size !== 0
        ) {
          return invalidAuthorizationTokenRoles;
        }
      }
    }

    // A protected route must have declared something to check. A scope-only
    // route is valid (it was checked above).
    if (
      access === 'protected' &&
      !permissionChecked &&
      !roleChecked &&
      !scopeChecked
    ) {
      return invalidAuthorizationMethod;
    }
  }

  if (hasSubscriptionChecks(collapsedAuthorizationMethod)) {
    if (!collapsedAuthorizationMethod.surfaceSubscription) {
      return [500, 'No subscription surfacing function provided.'];
    }

    const subscription = await collapsedAuthorizationMethod.surfaceSubscription(
      sessionPayload,
      resolvedRequest
    );

    if (!subscription) {
      return invalidAuthorizationSubscription;
    }
  }

  if (hasFeatureChecks(collapsedAuthorizationMethod)) {
    if (!collapsedAuthorizationMethod.surfaceFeatures) {
      return [500, 'No features surfacing function provided.'];
    }

    const availableFeatures =
      await collapsedAuthorizationMethod.surfaceFeatures(
        sessionPayload,
        resolvedRequest
      );

    const requiredFeatures =
      collapsedAuthorizationMethod.requiredFeatures ?? [];
    const missingFeatures = requiredFeatures.filter(
      (feature) => !availableFeatures.has(feature)
    );

    if (missingFeatures.length > 0) {
      return invalidAuthorizationTokenFeatures;
    }
  }
}

/**
 * Middleware to parse request authorization.
 *
 * @template SV - A type that extends AnySchemaValidator.
 * @template Request - A type that extends ForklaunchRequest.
 * @template Response - A type that extends ForklaunchResponse.
 * @template NextFunction - A type that extends ForklaunchNextFunction.
 * @param {Request} req - The request object.
 * @param {Response} res - The response object.
 * @param {NextFunction} [next] - The next middleware function.
 */
/** Deprecated router-relative HMAC paths stay accepted unless `HMAC_ACCEPT_MOUNT_RELATIVE_PATHS=false`. */
function acceptMountRelativeHmacPaths(): boolean {
  const value =
    typeof process === 'undefined'
      ? undefined
      : process.env?.HMAC_ACCEPT_MOUNT_RELATIVE_PATHS;
  return value == null || !['false', '0'].includes(value.trim().toLowerCase());
}

let warnedMountRelativeHmacPath = false;
function warnMountRelativeHmacPath() {
  if (warnedMountRelativeHmacPath) return;
  warnedMountRelativeHmacPath = true;
  console.warn(
    'Accepted an HMAC signature over the router-relative path. Sign the full request path instead; set HMAC_ACCEPT_MOUNT_RELATIVE_PATHS=false to reject the deprecated form.'
  );
}

/** Candidate signed paths: the full wire path first, then the deprecated relative form. */
function hmacSignedPaths(req: {
  path?: string;
  originalUrl?: string;
  url?: string;
}): string[] {
  const relative = req?.path ?? '';
  const wire =
    (req?.originalUrl ?? req?.url ?? relative).split('?')[0] || relative;
  const paths = [wire];
  if (relative !== wire && acceptMountRelativeHmacPaths()) paths.push(relative);
  return paths;
}

export async function parseRequestAuth<
  SV extends AnySchemaValidator,
  ContractMethod extends Method,
  P extends ParamsObject<SV>,
  ResBodyMap extends ResponsesObject<SV>,
  ReqBody extends Body<SV>,
  ReqQuery extends QueryObject<SV>,
  ReqHeaders extends HeadersObject<SV>,
  ResHeaders extends HeadersObject<SV>,
  LocalsObj extends Record<string, unknown>,
  VersionedApi extends VersionSchema<SV, ContractMethod>,
  SessionSchema extends SessionObject<SV>
>(
  req: ForklaunchRequest<
    SV,
    MapParamsSchema<SV, P>,
    MapReqBodySchema<SV, ReqBody>,
    MapReqQuerySchema<SV, ReqQuery>,
    MapReqHeadersSchema<SV, ReqHeaders>,
    Extract<keyof MapVersionedReqsSchema<SV, VersionedApi>, string>,
    MapSessionSchema<SV, SessionSchema>
  >,
  res: ForklaunchResponse<
    unknown,
    MapResBodyMapSchema<SV, ResBodyMap>,
    MapResHeadersSchema<SV, ResHeaders>,
    LocalsObj,
    Extract<keyof MapVersionedReqsSchema<SV, VersionedApi>, string>
  >,
  next?: ForklaunchNextFunction
) {
  const access = req.contractDetails.access as
    'public' | 'authenticated' | 'protected' | 'internal' | undefined;

  // Public routes skip auth entirely
  if (access === 'public') {
    next?.();
    return;
  }

  const auth = req.contractDetails.auth as
    | AuthMethods<
        SV,
        MapParamsSchema<SV, P>,
        MapReqBodySchema<SV, ReqBody>,
        MapReqQuerySchema<SV, ReqQuery>,
        MapReqHeadersSchema<SV, ReqHeaders>,
        MapVersionedReqsSchema<SV, VersionedApi>,
        unknown
      >
    | undefined;

  const token =
    (req.headers[auth?.headerName ?? 'Authorization'] as string) ||
    (req.headers[auth?.headerName ?? 'authorization'] as string);

  const [error, message] =
    (await checkAuthorizationToken<
      SV,
      MapParamsSchema<SV, P>,
      MapReqBodySchema<SV, ReqBody>,
      MapReqQuerySchema<SV, ReqQuery>,
      MapReqHeadersSchema<SV, ReqHeaders>,
      MapVersionedReqsSchema<SV, VersionedApi>,
      MapSessionSchema<SV, SessionSchema>,
      unknown
    >(req, auth, token, req._globalOptions?.()?.auth, access)) ?? [];
  if (error != null) {
    // Warn, not error: an expired or missing token is normal traffic. The
    // credential itself is never logged; see authLogContext.
    req.openTelemetryCollector?.warn(
      message || 'Authorization Failed',
      meta({
        statusCode: error,
        method: req.method,
        path: req.path,
        ...authLogContext(token)
      })
    );
    res.type('text/plain');
    res.status(error).send(message as never);
    return;
  }

  next?.();
}
