import { getEnvVar } from '@forklaunch/common';
import { setupTenantFilter } from '@forklaunch/core/persistence';
import {
  BlueprintTestHarness,
  clearTestDatabase,
  DatabaseType,
  TEST_TOKENS,
  TestSetupResult
} from '@forklaunch/testing';
import { EntityManager } from '@mikro-orm/core';
import dotenv from 'dotenv';
import { existsSync, readdirSync } from 'fs';
import * as path from 'path';

export { TEST_TOKENS, TestSetupResult };

let harness: BlueprintTestHarness;

dotenv.config({ path: path.join(__dirname, '../.env.test') });

// .env.test is git-ignored in generated applications, so a fresh checkout
// (CI) has none: these test-only values apply wherever it sets nothing. The
// CLI fills in the application's database when it copies this module.
const testEnvDefaults: Record<string, string> = {
  DATABASE_TYPE: '{{database}}',
  ENCRYPTION_KEY: 'test-encryption-key-not-a-real-secret',
  DB_SSL: 'false',
  BETTER_AUTH_SECRET: 'test-better-auth-secret-key-for-testing',
  CORS_ORIGINS: 'http://localhost:3000'
};
for (const [key, value] of Object.entries(testEnvDefaults)) {
  process.env[key] ??= value;
}

const migrationsPath = path.join(__dirname, '../migrations');
// A generated app starts with an empty migrations directory (`pnpm
// migrate:init` writes the first one for the chosen database), so build the
// schema from the entities until a migration exists.
const hasMigrations =
  existsSync(migrationsPath) &&
  readdirSync(migrationsPath).some((file) =>
    /^Migration.*\.(js|ts)$/.test(file)
  );

export const setupTestDatabase = async (): Promise<TestSetupResult> => {
  harness = new BlueprintTestHarness({
    getConfig: async () => {
      const { default: config } = await import('../mikro-orm.config');
      // MikroORM.init() mutates options.discovery.skipSyncDiscovery = true on
      // the object it receives. mikro-orm.config exports a single shared object
      // that the app's own DI container also builds a MikroORM from, so letting
      // the harness mutate it leaves the app's `new MikroORM(config)` with an
      // undefined `.em` (every route then crashes on `Orm.em.fork`). Hand the
      // harness its own discovery object so the mutation can't leak.
      return { ...config, discovery: { ...config.discovery } };
    },
    databaseType: getEnvVar('DATABASE_TYPE') as DatabaseType,
    useMigrations: hasMigrations,
    migrationsPath,
    customEnvVars: {
      CORS_ORIGINS: getEnvVar('CORS_ORIGINS')
    }
  });

  const result = await harness.setup();
  if (!result.orm) throw new Error('ORM not initialized');

  // Fixtures and the service use separate ORM instances. Match server.ts on both.
  const { ci, tokens } = await import('../bootstrapper');
  setupTenantFilter(result.orm);
  setupTenantFilter(ci.resolve(tokens.Orm));
  return result;
};

export const cleanupTestDatabase = async (): Promise<void> => {
  if (harness) {
    await harness.cleanup();
  }
};

export async function clearDatabase(options?: {
  orm?: TestSetupResult['orm'];
  redis?: TestSetupResult['redis'];
}): Promise<void> {
  await clearTestDatabase(options);
}

export const setupTestData = async (em: EntityManager) => {
  const { User } = await import('../persistence/entities/user.entity');
  const { Organization } = await import(
    '../persistence/entities/organization.entity'
  );
  const { Member } = await import('../persistence/entities/member.entity');
  const { OrganizationRole } = await import(
    '../persistence/entities/organizationRole.entity'
  );
  const { Session } = await import('../persistence/entities/session.entity');

  // Create test organization
  em.create(Organization, {
    id: '123e4567-e89b-12d3-a456-426614174001',
    name: 'Test Organization',
    slug: 'test-organization',
    metadata: null,
    domain: 'test.com',
    subscription: 'premium',
    status: 'active'
  });

  // Create test user
  em.create(User, {
    id: '123e4567-e89b-12d3-a456-426614174000',
    email: 'test@example.com',
    emailVerified: true,
    name: 'John Doe',
    firstName: 'John',
    lastName: 'Doe',
    phoneNumber: '+1234567890',
    subscription: 'enterprise',
    providerFields: null
  });

  // Create member (user belongs to org as admin)
  em.create(Member, {
    id: '123e4567-e89b-12d3-a456-426614174010',
    organizationId: '123e4567-e89b-12d3-a456-426614174001',
    userId: '123e4567-e89b-12d3-a456-426614174000',
    role: 'admin'
  });

  // Create org roles (admin has platform_read + platform_write)
  em.create(OrganizationRole, {
    id: '123e4567-e89b-12d3-a456-426614174020',
    organizationId: '123e4567-e89b-12d3-a456-426614174001',
    role: 'admin',
    permission: 'platform_read'
  });

  em.create(OrganizationRole, {
    id: '123e4567-e89b-12d3-a456-426614174021',
    organizationId: '123e4567-e89b-12d3-a456-426614174001',
    role: 'admin',
    permission: 'platform_write'
  });

  // Create active session for user with active org
  em.create(Session, {
    id: '123e4567-e89b-12d3-a456-426614174030',
    user: '123e4567-e89b-12d3-a456-426614174000',
    token: 'test-session-token',
    expiresAt: new Date(Date.now() + 1000 * 60 * 60 * 24),
    ipAddress: '127.0.0.1',
    userAgent: 'test',
    activeOrganizationId: '123e4567-e89b-12d3-a456-426614174001'
  });

  await em.flush();
};

// Expected response templates
export const mockRoleResponse = [{ name: 'admin' }];

export const mockPermissionResponse = [
  { slug: 'platform_read' },
  { slug: 'platform_write' }
];
