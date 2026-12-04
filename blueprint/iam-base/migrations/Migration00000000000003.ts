import { Migration } from '@mikro-orm/migrations';

/**
 * Better Auth wire-compatible auth storage for iam-base
 * (plan/IAM-BASE-FIPS-AUTH.md section 10).
 */
export class Migration00000000000003 extends Migration {
  override name = 'Migration00000000000003';

  override up(): void | Promise<void> {
    // user: Better Auth fields.
    this.addSql(
      `alter table "user" add "name" text not null default '', add "image" text null, add "email_verified" boolean not null default false;`
    );
    this.addSql(
      `update "user" set "name" = trim("first_name" || ' ' || "last_name") where "name" = '';`
    );

    // organization: slug and metadata; domain optional; subscription shared.
    this.addSql(
      `alter table "organization" add "slug" text null, add "metadata" jsonb null;`
    );
    this.addSql(
      `alter table "organization" add constraint "organization_slug_unique" unique ("slug");`
    );
    this.addSql(
      `alter table "organization" alter column "domain" drop not null;`
    );
    this.addSql(
      `alter table "organization" drop constraint "organization_subscription_unique";`
    );
    this.addSql(
      `alter table "organization" alter column "subscription" set default 'free';`
    );

    this.addSql(
      `create table "credential" ("user_id" uuid not null, "password_hash" text not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "credential_pkey" primary key ("user_id"));`
    );

    this.addSql(
      `create table "external_identity" ("issuer" text not null, "subject" text not null, "user_id" uuid not null, "provider_id" text not null, "scope" text null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "external_identity_pkey" primary key ("issuer", "subject"));`
    );
    this.addSql(
      `create index "external_identity_user_id_index" on "external_identity" ("user_id");`
    );

    this.addSql(
      `create table "auth_session" ("id" uuid not null, "token_hash" text not null, "token" text not null, "user_id" uuid not null, "expires_at" timestamptz not null, "ip_address" text null, "user_agent" text null, "active_organization_id" uuid null, "active_team_id" uuid null, "dont_remember" boolean not null default false, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_session_pkey" primary key ("id"));`
    );
    this.addSql(
      `alter table "auth_session" add constraint "auth_session_token_hash_unique" unique ("token_hash");`
    );
    this.addSql(
      `create index "auth_session_user_id_index" on "auth_session" ("user_id");`
    );

    this.addSql(
      `create table "auth_member" ("id" uuid not null, "organization_id" uuid not null, "user_id" uuid not null, "role" text not null, "created_at" timestamptz not null, constraint "auth_member_pkey" primary key ("id"));`
    );
    this.addSql(
      `alter table "auth_member" add constraint "auth_member_organization_id_user_id_unique" unique ("organization_id", "user_id");`
    );
    this.addSql(
      `create index "auth_member_user_id_index" on "auth_member" ("user_id");`
    );

    this.addSql(
      `create table "auth_invitation" ("id" uuid not null, "organization_id" uuid not null, "email" text not null, "role" text not null, "status" text not null, "inviter_id" uuid not null, "team_id" uuid null, "expires_at" timestamptz not null, "created_at" timestamptz not null, constraint "auth_invitation_pkey" primary key ("id"));`
    );
    this.addSql(
      `create index "auth_invitation_organization_id_index" on "auth_invitation" ("organization_id");`
    );
    this.addSql(
      `create index "auth_invitation_email_index" on "auth_invitation" ("email");`
    );

    this.addSql(
      `create table "auth_team" ("id" uuid not null, "organization_id" uuid not null, "name" text not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_team_pkey" primary key ("id"));`
    );
    this.addSql(
      `create index "auth_team_organization_id_index" on "auth_team" ("organization_id");`
    );

    this.addSql(
      `create table "auth_team_member" ("id" uuid not null, "team_id" uuid not null, "user_id" uuid not null, "created_at" timestamptz not null, constraint "auth_team_member_pkey" primary key ("id"));`
    );
    this.addSql(
      `alter table "auth_team_member" add constraint "auth_team_member_team_id_user_id_unique" unique ("team_id", "user_id");`
    );
    this.addSql(
      `create index "auth_team_member_user_id_index" on "auth_team_member" ("user_id");`
    );

    this.addSql(
      `create table "auth_organization_role" ("id" uuid not null, "organization_id" uuid not null, "role" text not null, "permission" jsonb not null, "created_at" timestamptz not null, "updated_at" timestamptz not null, constraint "auth_organization_role_pkey" primary key ("id"));`
    );
    this.addSql(
      `alter table "auth_organization_role" add constraint "auth_organization_role_organization_id_role_unique" unique ("organization_id", "role");`
    );

    this.addSql(
      `create table "signing_key" ("id" uuid not null, "alg" text not null, "crv" text null, "public_jwk" jsonb not null, "private_key" text null, "created_at" timestamptz not null, "retired_at" timestamptz null, "expires_at" timestamptz null, constraint "signing_key_pkey" primary key ("id"));`
    );

    this.addSql(
      `create table "reset_token" ("token_hash" text not null, "user_id" uuid not null, "expires_at" timestamptz not null, "consumed_at" timestamptz null, constraint "reset_token_pkey" primary key ("token_hash"));`
    );
    this.addSql(
      `create index "reset_token_user_id_index" on "reset_token" ("user_id");`
    );

    this.addSql(
      `create table "oauth_state" ("state" text not null, "value" jsonb not null, "expires_at" timestamptz not null, constraint "oauth_state_pkey" primary key ("state"));`
    );

    // Foreign keys (logical model, section 10).
    const fk = (table: string, column: string, target: string) =>
      this.addSql(
        `alter table "${table}" add constraint "${table}_${column}_foreign" foreign key ("${column}") references "${target}" ("id") on update cascade on delete cascade;`
      );
    fk('credential', 'user_id', 'user');
    fk('external_identity', 'user_id', 'user');
    fk('auth_session', 'user_id', 'user');
    fk('auth_member', 'organization_id', 'organization');
    fk('auth_member', 'user_id', 'user');
    fk('auth_invitation', 'organization_id', 'organization');
    fk('auth_invitation', 'inviter_id', 'user');
    fk('auth_team', 'organization_id', 'organization');
    fk('auth_team_member', 'team_id', 'auth_team');
    fk('auth_team_member', 'user_id', 'user');
    fk('auth_organization_role', 'organization_id', 'organization');
    fk('reset_token', 'user_id', 'user');
  }

  override down(): void | Promise<void> {
    for (const table of [
      'oauth_state',
      'reset_token',
      'signing_key',
      'auth_organization_role',
      'auth_team_member',
      'auth_team',
      'auth_invitation',
      'auth_member',
      'auth_session',
      'external_identity',
      'credential'
    ])
      this.addSql(`drop table if exists "${table}" cascade;`);
    this.addSql(
      `alter table "organization" alter column "subscription" drop default;`
    );
    this.addSql(
      `alter table "organization" add constraint "organization_subscription_unique" unique ("subscription");`
    );
    this.addSql(
      `alter table "organization" alter column "domain" set not null;`
    );
    this.addSql(
      `alter table "organization" drop constraint "organization_slug_unique";`
    );
    this.addSql(
      `alter table "organization" drop column "slug", drop column "metadata";`
    );
    this.addSql(
      `alter table "user" drop column "name", drop column "image", drop column "email_verified";`
    );
  }
}
