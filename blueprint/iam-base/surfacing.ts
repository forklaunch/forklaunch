import type { AuthCacheService } from '@forklaunch/blueprint-core';
import { generateHmacAuthHeaders } from '@forklaunch/core/http';
import { universalSdk } from '@forklaunch/universal-sdk';
import {
  getAuthorizationScope,
  scopedSurfacingPath,
  type AuthorizationScope
} from './domain/auth/scopedSurfacing';
import { surfacingPath } from './domain/utils/surfacingPath.util';
import { IamSdkClient } from './sdk';

export { generateHmacAuthHeaders } from '@forklaunch/core/http';

/** What a verified iam JWT carries (contract section 5). */
type SurfacingPayload = {
  sub?: string;
  activeOrganizationId?: unknown;
  sessionId?: unknown;
};

/**
 * Organization-scoped surfacing: when the JWT names an active organization
 * and session, roles and permissions come from that membership, checked
 * against that session, and are never cached (iam-better-auth's behavior, so
 * removing a member takes effect at once). Otherwise the directory roles.
 */
async function surfaceScoped(
  iamSdk: IamSdkClient,
  hmacSecretKey: string,
  scope: AuthorizationScope,
  resource: 'roles' | 'permissions'
): Promise<Set<string>> {
  try {
    const params = {
      id: scope.userId,
      organizationId: scope.organizationId,
      sessionId: scope.sessionId
    };
    const headers = generateHmacAuthHeaders({
      secretKey: hmacSecretKey,
      method: 'GET',
      path: scopedSurfacingPath(scope, resource)
    });
    if (resource === 'roles') {
      const response = await iamSdk.user.surfaceScopedRoles({
        params,
        headers
      });
      return response.code === 200 && response.response
        ? new Set(response.response.map((role: { name: string }) => role.name))
        : new Set();
    }
    const response = await iamSdk.user.surfaceScopedPermissions({
      params,
      headers
    });
    return response.code === 200 && response.response
      ? new Set(response.response.map((p: { slug: string }) => p.slug))
      : new Set();
  } catch (error) {
    console.error(
      `[surface ${resource}] Error surfacing scoped ${resource}:`,
      error
    );
    return new Set();
  }
}

const sdkCache = new Map<string, IamSdkClient>();

async function getIamSdk(iamUrl: string): Promise<IamSdkClient> {
  let sdk = sdkCache.get(iamUrl);
  if (!sdk) {
    sdk = await universalSdk<IamSdkClient>({
      host: iamUrl,
      registryOptions: { path: 'api/v1/openapi' }
    });
    sdkCache.set(iamUrl, sdk);
  }
  return sdk;
}

/**
 * Create a surfaceRoles function that fetches user roles from IAM service
 * using HMAC authentication and caches results.
 */
export async function createSurfaceRoles(params: {
  authCacheService: AuthCacheService;
  iamUrl: string;
  hmacSecretKey: string;
}): Promise<(payload: SurfacingPayload) => Promise<Set<string>>> {
  const { authCacheService, iamUrl, hmacSecretKey } = params;
  const iamSdk = await getIamSdk(iamUrl);

  return async (payload: SurfacingPayload) => {
    if (!payload.sub) {
      return new Set<string>();
    }
    const scope = getAuthorizationScope(payload);
    if (scope) return surfaceScoped(iamSdk, hmacSecretKey, scope, 'roles');

    const cached = await authCacheService.getCachedRoles(payload.sub);
    if (cached) {
      return cached;
    }

    try {
      // HMAC covers the full request path, including the /user mount.
      const headers = generateHmacAuthHeaders({
        secretKey: hmacSecretKey,
        method: 'GET',
        path: surfacingPath(payload.sub, 'roles')
      });

      const response = await iamSdk.user.surfaceRoles({
        params: { id: payload.sub },
        headers
      });

      if (response.code !== 200 || !response.response) {
        return new Set<string>();
      }

      const roles = new Set<string>(
        response.response.map((role: { name: string }) => role.name)
      );

      await authCacheService.setCachedRoles(payload.sub, roles);
      return roles;
    } catch (error) {
      console.error('[surfaceRoles] Error surfacing roles:', error);
      return new Set<string>();
    }
  };
}

/**
 * Create a surfacePermissions function that fetches user permissions from IAM service
 * using HMAC authentication and caches results.
 */
export async function createSurfacePermissions(params: {
  authCacheService: AuthCacheService;
  iamUrl: string;
  hmacSecretKey: string;
}): Promise<(payload: SurfacingPayload) => Promise<Set<string>>> {
  const { authCacheService, iamUrl, hmacSecretKey } = params;
  const iamSdk = await getIamSdk(iamUrl);

  return async (payload: SurfacingPayload) => {
    if (!payload.sub) {
      return new Set<string>();
    }
    const scope = getAuthorizationScope(payload);
    if (scope)
      return surfaceScoped(iamSdk, hmacSecretKey, scope, 'permissions');

    const cached = await authCacheService.getCachedPermissions(payload.sub);
    if (cached) {
      return cached;
    }

    try {
      const headers = generateHmacAuthHeaders({
        secretKey: hmacSecretKey,
        method: 'GET',
        path: surfacingPath(payload.sub, 'permissions')
      });

      const response = await iamSdk.user.surfacePermissions({
        params: { id: payload.sub },
        headers
      });

      if (response.code !== 200 || !response.response) {
        return new Set<string>();
      }

      const permissions = new Set<string>(
        response.response.map((permission: { slug: string }) => permission.slug)
      );

      await authCacheService.setCachedPermissions(payload.sub, permissions);
      return permissions;
    } catch (error) {
      console.error('[surfacePermissions] Error surfacing permissions:', error);
      return new Set<string>();
    }
  };
}

/**
 * Create a surfaceRoles function that fetches user roles from local database
 * via user service and caches results.
 */
export function createSurfaceRolesLocally(params: {
  authCacheService: AuthCacheService;
  userService: {
    surfaceRoles: (params: { id: string }) => Promise<Array<{ name: string }>>;
  };
}): (payload: { sub?: string }) => Promise<Set<string>> {
  const { authCacheService, userService } = params;

  return async (payload: { sub?: string }) => {
    if (!payload.sub) {
      return new Set<string>();
    }

    const cached = await authCacheService.getCachedRoles(payload.sub);
    if (cached) {
      return cached;
    }

    try {
      const rolesArray = await userService.surfaceRoles({ id: payload.sub });
      const roles = new Set<string>(rolesArray.map((role) => role.name));
      await authCacheService.setCachedRoles(payload.sub, roles);
      return roles;
    } catch (error) {
      console.error('Failed to surface roles locally:', error);
      return new Set<string>();
    }
  };
}

/**
 * Create a surfacePermissions function that fetches user permissions from local database
 * via user service and caches results.
 */
export function createSurfacePermissionsLocally(params: {
  authCacheService: AuthCacheService;
  userService: {
    surfacePermissions: (params: {
      id: string;
    }) => Promise<Array<{ slug: string }>>;
  };
}): (payload: { sub?: string }) => Promise<Set<string>> {
  const { authCacheService, userService } = params;

  return async (payload: { sub?: string }) => {
    if (!payload.sub) {
      return new Set<string>();
    }

    const cached = await authCacheService.getCachedPermissions(payload.sub);
    if (cached) {
      return cached;
    }

    try {
      const permissionsArray = await userService.surfacePermissions({
        id: payload.sub
      });
      const permissions = new Set<string>(
        permissionsArray.map((permission) => permission.slug)
      );
      await authCacheService.setCachedPermissions(payload.sub, permissions);
      return permissions;
    } catch (error) {
      console.error('Failed to surface permissions locally:', error);
      return new Set<string>();
    }
  };
}
