import { Migration } from '@mikro-orm/migrations';

/**
 * Switches an iam-better-auth database to iam-base
 * (`forklaunch change module iam --to iam-base` writes this file, renamed,
 * into the service's migrations folder; plan/IAM-BASE-FIPS-AUTH.md sections
 * 10-12).
 *
 * - Nothing Better Auth owns is dropped, renamed or narrowed: the previous
 *   release keeps working on the same tables during a rolling deploy, and a
 *   rollback redeploys it onto them.
 * - `user` and `organization` are shared: iam-base reads the Better Auth rows
 *   in place and only gains nullable columns and defaults.
 * - Every other iam-base table is new. The Better Auth rows are copied into
 *   them when the service starts (domain/auth/betterAuthSync.ts), which also
 *   records its progress in `better_auth_import`.
 * - Every statement is guarded, so the migration also applies to a database
 *   that has no Better Auth tables (a fresh environment).
 */
export class MigrationBetterAuthToIamBase extends Migration {
  override name = 'MigrationBetterAuthToIamBase';

  private constraint(table: string, name: string, definition: string) {
    this.addSql(
      `do $$ begin if not exists (select 1 from pg_constraint where conname = '${name}' and conrelid = to_regclass('"${table}"')) then alter table "${table}" add constraint "${name}" ${definition}; end if; end $$;`
    );
  }

  private foreignKey(table: string, column: string, target: string) {
    this.constraint(
      table,
      `${table}_${column}_foreign`,
      `foreign key ("${column}") references "${target}" ("id") on update cascade on delete cascade`
    );
  }

  override up(): void | Promise<void> {
    // Shared tables. Created only when Better Auth never ran here.
    this.addSql(
      `create table if not exists "user" ("id" uuid not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, "retention_anonymized_at" timestamptz null, "email" text not null, "email_verified" boolean not null default false, "name" text not null default '', "first_name" text not null, "last_name" text not null, "image" text null, "phone_number" text null, "subscription" text null, "provider_fields" jsonb null, primary key ("id"));`
    );
    this.constraint('user', 'user_email_unique', `unique ("email")`);
    this.constraint(
      'user',
      'user_subscription_unique',
      `unique ("subscription")`
    );
    this.addSql(
      `create table if not exists "organization" ("id" uuid not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, "retention_anonymized_at" timestamptz null, "name" text not null, "slug" text null, "logo" text null, "metadata" jsonb null, "domain" text null, "subscription" text null, "status" text null, primary key ("id"));`
    );
    this.constraint(
      'organization',
      'organization_slug_unique',
      `unique ("slug")`
    );

    // user: the directory's organization link; defaults for rows iam-base writes.
    this.addSql(
      `alter table "user" add column if not exists "organization_id" uuid null;`
    );
    this.addSql(`alter table "user" alter column "name" set default '';`);
    this.addSql(
      `alter table "user" alter column "email_verified" set default false;`
    );

    // organization: iam-base's logo_url and provider_fields; Better Auth's
    // `logo` stays (and keeps the value it had at the switch).
    this.addSql(
      `alter table "organization" add column if not exists "logo_url" text null, add column if not exists "provider_fields" jsonb null;`
    );
    this.addSql(
      `update "organization" set "logo_url" = "logo" where "logo_url" is null and "logo" is not null;`
    );
    // Directory-created organizations have no slug.
    this.addSql(
      `alter table "organization" alter column "slug" drop not null;`
    );
    this.addSql(
      `update "organization" set "subscription" = 'free' where "subscription" is null;`
    );
    this.addSql(
      `alter table "organization" alter column "subscription" set default 'free';`
    );
    this.addSql(
      `update "organization" set "status" = 'active' where "status" is null;`
    );
    this.addSql(
      `alter table "organization" alter column "status" set default 'active';`
    );
    // Better Auth fills both from its field defaults, so they are never null.
    this.addSql(
      `alter table "organization" alter column "subscription" set not null, alter column "status" set not null;`
    );
    // Contract section 10: any other status stops the switch here, before a
    // row is copied (the migration runs in one transaction).
    this.constraint(
      'organization',
      'organization_status_check',
      `check ("status" in ('active', 'inactive'))`
    );
    this.constraint(
      'user',
      'user_organization_id_foreign',
      `foreign key ("organization_id") references "organization" ("id") on delete set null`
    );

    // Directory roles and permissions (iam-base Migration00000000000000-2).
    this.addSql(
      `create table if not exists "permission" ("id" uuid not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, "retention_anonymized_at" timestamptz null, "slug" text not null, constraint "permission_pkey" primary key ("id"));`
    );
    this.addSql(
      `create table if not exists "role" ("id" uuid not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, "retention_anonymized_at" timestamptz null, "name" text not null, constraint "role_pkey" primary key ("id"));`
    );
    this.addSql(
      `create table if not exists "role_permissions" ("role_id" uuid not null, "permission_id" uuid not null, constraint "role_permissions_pkey" primary key ("role_id", "permission_id"));`
    );
    this.addSql(
      `create table if not exists "user_roles" ("user_id" uuid not null, "role_id" uuid not null, constraint "user_roles_pkey" primary key ("user_id", "role_id"));`
    );
    this.foreignKey('role_permissions', 'role_id', 'role');
    this.foreignKey('role_permissions', 'permission_id', 'permission');
    this.foreignKey('user_roles', 'user_id', 'user');
    this.foreignKey('user_roles', 'role_id', 'role');
    this.addSql(
      `insert into "permission" ("id", "created_at", "updated_at", "slug") select gen_random_uuid(), now(), now(), s from unnest(array['platform:read', 'platform:write']) s where not exists (select 1 from "permission" where "slug" = s);`
    );
    this.addSql(
      `insert into "role" ("id", "created_at", "updated_at", "name") select gen_random_uuid(), now(), now(), r from unnest(array['viewer', 'editor', 'admin', 'system']) r where not exists (select 1 from "role" where "name" = r);`
    );
    this.addSql(
      `insert into "role_permissions" ("role_id", "permission_id") select r."id", p."id" from (values ('viewer', 'platform:read'), ('editor', 'platform:read'), ('editor', 'platform:write'), ('admin', 'platform:read'), ('admin', 'platform:write'), ('system', 'platform:read'), ('system', 'platform:write')) g(role, perm) join "role" r on r."name" = g.role join "permission" p on p."slug" = g.perm on conflict do nothing;`
    );

    // Auth tables (iam-base Migration00000000000003). The six whose Better
    // Auth names would collide carry an `auth_` prefix.
    this.addSql(
      `create table if not exists "credential" ("user_id" uuid not null, "password_hash" text not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "credential_pkey" primary key ("user_id"));`
    );
    this.addSql(
      `create table if not exists "external_identity" ("issuer" text not null, "subject" text not null, "user_id" uuid not null, "provider_id" text not null, "scope" text null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "external_identity_pkey" primary key ("issuer", "subject"));`
    );
    this.addSql(
      `create index if not exists "external_identity_user_id_index" on "external_identity" ("user_id");`
    );
    this.addSql(
      `create table if not exists "auth_session" ("id" uuid not null, "token_hash" text not null, "token" text not null, "user_id" uuid not null, "expires_at" timestamptz not null, "ip_address" text null, "user_agent" text null, "active_organization_id" uuid null, "active_team_id" uuid null, "dont_remember" boolean not null default false, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_session_pkey" primary key ("id"));`
    );
    this.constraint(
      'auth_session',
      'auth_session_token_hash_unique',
      `unique ("token_hash")`
    );
    this.addSql(
      `create index if not exists "auth_session_user_id_index" on "auth_session" ("user_id");`
    );
    this.addSql(
      `create table if not exists "auth_member" ("id" uuid not null, "organization_id" uuid not null, "user_id" uuid not null, "role" text not null, "created_at" timestamptz not null, constraint "auth_member_pkey" primary key ("id"));`
    );
    this.constraint(
      'auth_member',
      'auth_member_organization_id_user_id_unique',
      `unique ("organization_id", "user_id")`
    );
    this.addSql(
      `create index if not exists "auth_member_user_id_index" on "auth_member" ("user_id");`
    );
    this.addSql(
      `create table if not exists "auth_invitation" ("id" uuid not null, "organization_id" uuid not null, "email" text not null, "role" text not null, "status" text not null, "inviter_id" uuid not null, "team_id" uuid null, "expires_at" timestamptz not null, "created_at" timestamptz not null, constraint "auth_invitation_pkey" primary key ("id"));`
    );
    this.addSql(
      `create index if not exists "auth_invitation_organization_id_index" on "auth_invitation" ("organization_id");`
    );
    this.addSql(
      `create index if not exists "auth_invitation_email_index" on "auth_invitation" ("email");`
    );
    this.addSql(
      `create table if not exists "auth_team" ("id" uuid not null, "organization_id" uuid not null, "name" text not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_team_pkey" primary key ("id"));`
    );
    this.addSql(
      `create index if not exists "auth_team_organization_id_index" on "auth_team" ("organization_id");`
    );
    this.addSql(
      `create table if not exists "auth_team_member" ("id" uuid not null, "team_id" uuid not null, "user_id" uuid not null, "created_at" timestamptz not null, constraint "auth_team_member_pkey" primary key ("id"));`
    );
    this.constraint(
      'auth_team_member',
      'auth_team_member_team_id_user_id_unique',
      `unique ("team_id", "user_id")`
    );
    this.addSql(
      `create index if not exists "auth_team_member_user_id_index" on "auth_team_member" ("user_id");`
    );
    this.addSql(
      `create table if not exists "auth_organization_role" ("id" uuid not null, "organization_id" uuid not null, "role" text not null, "permission" jsonb not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_organization_role_pkey" primary key ("id"));`
    );
    this.constraint(
      'auth_organization_role',
      'auth_organization_role_organization_id_role_unique',
      `unique ("organization_id", "role")`
    );
    this.addSql(
      `create table if not exists "signing_key" ("id" uuid not null, "alg" text not null, "crv" text null, "public_jwk" jsonb not null, "private_key" text null, "created_at" timestamptz not null, "retired_at" timestamptz null, "expires_at" timestamptz null, constraint "signing_key_pkey" primary key ("id"));`
    );
    this.addSql(
      `create table if not exists "reset_token" ("token_hash" text not null, "user_id" uuid not null, "expires_at" timestamptz not null, "consumed_at" timestamptz null, constraint "reset_token_pkey" primary key ("token_hash"));`
    );
    this.addSql(
      `create index if not exists "reset_token_user_id_index" on "reset_token" ("user_id");`
    );
    this.addSql(
      `create table if not exists "oauth_state" ("state" text not null, "value" jsonb not null, "expires_at" timestamptz not null, constraint "oauth_state_pkey" primary key ("state"));`
    );
    this.foreignKey('credential', 'user_id', 'user');
    this.foreignKey('external_identity', 'user_id', 'user');
    this.foreignKey('auth_session', 'user_id', 'user');
    this.foreignKey('auth_member', 'organization_id', 'organization');
    this.foreignKey('auth_member', 'user_id', 'user');
    this.foreignKey('auth_invitation', 'organization_id', 'organization');
    this.foreignKey('auth_invitation', 'inviter_id', 'user');
    this.foreignKey('auth_team', 'organization_id', 'organization');
    this.foreignKey('auth_team_member', 'team_id', 'auth_team');
    this.foreignKey('auth_team_member', 'user_id', 'user');
    this.foreignKey(
      'auth_organization_role',
      'organization_id',
      'organization'
    );
    this.foreignKey('reset_token', 'user_id', 'user');

    // Import progress (domain/auth/betterAuthSync.ts).
    this.addSql(
      `create table if not exists "better_auth_import" ("id" text not null, "cutover_at" timestamptz not null, "completed_at" timestamptz null, "last_run_at" timestamptz null, "finalized_at" timestamptz null, "source_counts" jsonb null, constraint "better_auth_import_pkey" primary key ("id"));`
    );
    this.addSql(
      `create table if not exists "better_auth_import_session" ("id" uuid not null, constraint "better_auth_import_session_pkey" primary key ("id"));`
    );
  }

  override down(): void | Promise<void> {
    // Rolling back is redeploying the previous release, not running this.
    // Better Auth's tables were never changed in a way it notices, so there
    // is nothing to undo; iam-base's tables stay for a later retry.
  }
}
