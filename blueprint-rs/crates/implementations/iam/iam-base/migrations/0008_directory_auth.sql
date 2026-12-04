-- One set of users and organizations (plan/IAM-BASE-FIPS-AUTH.md section 10.1).
-- Once the auth service adopts a directory tenant, the directory API reads and
-- writes its users and organizations in the auth tables (tenant
-- 'iam:identity-service:v1'), the same rows /api/auth uses. Directory-only
-- fields (a user's directory organization and role ids, unknown mapper fields)
-- are kept in directory_fields. The adoption itself (moving the encrypted
-- directory records, mapping memberships) needs the field encryptor, so it runs
-- in the service (Auth::adopt_directory), not here.
ALTER TABLE fl_iam_users ADD COLUMN directory_fields JSONB
    CHECK (directory_fields IS NULL OR jsonb_typeof(directory_fields) = 'object');
ALTER TABLE fl_iam_organizations ADD COLUMN directory_fields JSONB
    CHECK (directory_fields IS NULL OR jsonb_typeof(directory_fields) = 'object');
CREATE INDEX fl_iam_users_directory_organization
    ON fl_iam_users (tenant_id, (directory_fields->>'organization'))
    WHERE directory_fields ? 'organization';

-- Directory users stop living in fl_iam_directory once adopted, so the identity
-- link can no longer reference that table. Deleting a linked directory user is
-- still refused, now by the store (directory/postgres.rs) instead of the key.
DO $$
DECLARE constraint_name TEXT;
BEGIN
    FOR constraint_name IN
        SELECT conname FROM pg_constraint
        WHERE conrelid = 'fl_iam_directory_identities'::regclass
          AND confrelid = 'fl_iam_directory'::regclass
    LOOP
        EXECUTE format('ALTER TABLE fl_iam_directory_identities DROP CONSTRAINT %I', constraint_name);
    END LOOP;
END $$;

-- Which directory tenant the auth namespace adopted, and what was moved. One
-- row per auth namespace: one directory tenant per database.
CREATE TABLE fl_iam_auth_directory (
    tenant_id TEXT NOT NULL,
    directory_tenant TEXT NOT NULL,
    adopted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    report JSONB NOT NULL CHECK (jsonb_typeof(report) = 'object'),
    PRIMARY KEY (tenant_id)
);
ALTER TABLE fl_iam_auth_directory ENABLE ROW LEVEL SECURITY;
ALTER TABLE fl_iam_auth_directory FORCE ROW LEVEL SECURITY;
CREATE POLICY forklaunch_tenant_policy ON fl_iam_auth_directory
    USING (tenant_id = current_setting('forklaunch.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('forklaunch.tenant_id', true));
