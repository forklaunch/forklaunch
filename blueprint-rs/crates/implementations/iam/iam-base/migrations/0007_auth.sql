-- Better Auth wire-compatible auth (plan/IAM-BASE-FIPS-AUTH.md section 10).
-- Auth rows carry tenant_id 'iam:identity-service:v1', the auth service policy
-- namespace; field-encrypted columns use the framework encryptor with that
-- namespace. Every table has forced row-level security.

-- user: the existing login users gain Better Auth's profile fields.
ALTER TABLE fl_iam_users
    ADD COLUMN name TEXT NOT NULL DEFAULT '',
    ADD COLUMN first_name TEXT NOT NULL DEFAULT '',
    ADD COLUMN last_name TEXT NOT NULL DEFAULT '',
    ADD COLUMN phone_number TEXT,
    ADD COLUMN image TEXT,
    ADD COLUMN email_verified BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN subscription TEXT,
    ADD COLUMN provider_fields JSONB,
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

-- credential: password hashes move out of the user row (field-encrypted, pci).
-- Hashes copied from fl_iam_users are plaintext until their next write.
-- fl_iam_users has FORCE ROW LEVEL SECURITY, so a migration owner that is not
-- a superuser sees no rows: without lifting it for the copy, every existing
-- password would be dropped with the column below. The ALTERs are
-- transactional and only the table owner can run this migration at all.
ALTER TABLE fl_iam_users NO FORCE ROW LEVEL SECURITY;
CREATE TABLE fl_iam_credentials (
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, user_id),
    FOREIGN KEY (tenant_id, user_id) REFERENCES fl_iam_users(tenant_id, id) ON DELETE CASCADE
);
INSERT INTO fl_iam_credentials (tenant_id, user_id, password_hash)
    SELECT tenant_id, id, password_hash FROM fl_iam_users;
ALTER TABLE fl_iam_users FORCE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_users DROP COLUMN password_hash;

-- external_identity: provider identities record the provider and scope. Google
-- sign-in links an existing account only when Google says email_verified and
-- the local account is verified (contract section 9.3); that rule replaces the
-- "email claims never link accounts" policy of 0004.
ALTER TABLE fl_iam_provider_identities
    ADD COLUMN provider_id TEXT NOT NULL DEFAULT 'oidc',
    ADD COLUMN scope TEXT,
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

-- session: Better Auth sessions on the existing digest-keyed ledger. The token
-- itself is stored field-encrypted because list-sessions returns it.
ALTER TABLE fl_iam_sessions
    ADD COLUMN id TEXT NOT NULL DEFAULT gen_random_uuid()::text,
    ADD COLUMN token TEXT,
    ADD COLUMN ip_address TEXT,
    ADD COLUMN user_agent TEXT,
    ADD COLUMN active_organization_id TEXT,
    ADD COLUMN active_team_id TEXT,
    ADD COLUMN dont_remember BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();
CREATE UNIQUE INDEX fl_iam_sessions_id ON fl_iam_sessions (tenant_id, id);
CREATE INDEX fl_iam_sessions_user ON fl_iam_sessions (tenant_id, user_id);

-- organization: Better Auth organization fields. Subscription is not unique.
-- `logo` is stored as logo_url (the column name the TypeScript iam-base keeps);
-- status keeps the directory's active/inactive values.
ALTER TABLE fl_iam_organizations
    ALTER COLUMN organization_json DROP NOT NULL,
    ADD COLUMN name TEXT NOT NULL DEFAULT '',
    ADD COLUMN logo_url TEXT,
    ADD COLUMN metadata JSONB,
    ADD COLUMN domain TEXT,
    ADD COLUMN subscription TEXT NOT NULL DEFAULT 'free',
    ADD COLUMN status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'inactive')),
    ADD COLUMN provider_fields JSONB,
    ADD COLUMN created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ADD COLUMN updated_at TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE fl_iam_members (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    organization_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    role TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, organization_id, user_id),
    FOREIGN KEY (tenant_id, organization_id) REFERENCES fl_iam_organizations(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, user_id) REFERENCES fl_iam_users(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX fl_iam_members_user ON fl_iam_members (tenant_id, user_id);

CREATE TABLE fl_iam_teams (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    organization_id TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, organization_id) REFERENCES fl_iam_organizations(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX fl_iam_teams_organization ON fl_iam_teams (tenant_id, organization_id);

CREATE TABLE fl_iam_team_members (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, team_id, user_id),
    FOREIGN KEY (tenant_id, team_id) REFERENCES fl_iam_teams(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, user_id) REFERENCES fl_iam_users(tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE fl_iam_invitations (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    organization_id TEXT NOT NULL,
    email TEXT NOT NULL,
    role TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'accepted', 'rejected', 'canceled')),
    inviter_id TEXT NOT NULL,
    team_id TEXT,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, organization_id) REFERENCES fl_iam_organizations(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, inviter_id) REFERENCES fl_iam_users(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX fl_iam_invitations_organization ON fl_iam_invitations (tenant_id, organization_id);
CREATE INDEX fl_iam_invitations_email ON fl_iam_invitations (tenant_id, email);

CREATE TABLE fl_iam_organization_roles (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    organization_id TEXT NOT NULL,
    role TEXT NOT NULL,
    permission JSONB NOT NULL CHECK (jsonb_typeof(permission) = 'object'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, organization_id, role),
    FOREIGN KEY (tenant_id, organization_id) REFERENCES fl_iam_organizations(tenant_id, id) ON DELETE CASCADE
);

-- signing_key: ES256 JWT keys; the PKCS#8 private key is field-encrypted (pci).
-- Imported public-only keys have no private key.
CREATE TABLE fl_iam_signing_keys (
    tenant_id TEXT NOT NULL,
    id TEXT NOT NULL,
    alg TEXT NOT NULL,
    crv TEXT,
    public_jwk JSONB NOT NULL CHECK (jsonb_typeof(public_jwk) = 'object'),
    private_key TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    retired_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, id)
);

-- reset_token: SHA-256 of the 24-character reset token, consumed atomically.
CREATE TABLE fl_iam_reset_tokens (
    tenant_id TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    user_id TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    consumed_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, token_hash),
    FOREIGN KEY (tenant_id, user_id) REFERENCES fl_iam_users(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX fl_iam_reset_tokens_expiry ON fl_iam_reset_tokens (tenant_id, expires_at);

-- oauth_state: server-side OAuth state records, single use, 10 minutes.
CREATE TABLE fl_iam_oauth_states (
    tenant_id TEXT NOT NULL,
    state TEXT NOT NULL,
    value JSONB NOT NULL CHECK (jsonb_typeof(value) = 'object'),
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, state)
);
CREATE INDEX fl_iam_oauth_states_expiry ON fl_iam_oauth_states (tenant_id, expires_at);

ALTER TABLE fl_iam_credentials ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_credentials FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_credentials
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_members ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_members FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_members
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_teams ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_teams FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_teams
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_team_members ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_team_members FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_team_members
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_invitations ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_invitations FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_invitations
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_organization_roles ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_organization_roles FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_organization_roles
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_signing_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_signing_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_signing_keys
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_reset_tokens ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_reset_tokens FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_reset_tokens
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
ALTER TABLE fl_iam_oauth_states ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_oauth_states FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_oauth_states
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
