//! PostgreSQL storage for the auth data model (contract section 10). Every
//! query is bound to [`super::AUTH_TENANT`] by predicate and by the
//! transaction-local RLS setting; secrets (password hashes, session tokens,
//! signing keys) are field-encrypted with the framework encryptor.
use super::{keys, tokens};
use chrono::{DateTime, Duration, Utc};
use forklaunch_core::{
    domain::{BlueprintError, BlueprintResult},
    persistence::{
        TenantContext, begin_tenant_transaction,
        encryption::{FieldEncryptor, is_encrypted_ciphertext},
    },
};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use std::sync::Arc;

pub type Tx<'a> = Transaction<'a, Postgres>;

pub fn db_error(_: impl std::fmt::Display) -> BlueprintError {
    BlueprintError::new("iam_storage_error", "IAM storage operation failed")
}

#[derive(Clone)]
pub struct Store {
    pool: PgPool,
    tenant: TenantContext,
    encryptor: Arc<FieldEncryptor>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct UserRow {
    pub id: String,
    pub email: String,
    pub name: String,
    pub first_name: String,
    pub last_name: String,
    pub phone_number: Option<String>,
    pub image: Option<String>,
    pub email_verified: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct SessionRow {
    pub id: String,
    #[sqlx(rename = "token")]
    pub sealed_token: Option<String>,
    #[sqlx(skip)]
    pub token: String,
    pub user_id: String,
    pub expires_at: DateTime<Utc>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub active_organization_id: Option<String>,
    pub active_team_id: Option<String>,
    pub dont_remember: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct OrgRow {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub logo: Option<String>,
    pub metadata: Option<Json<Value>>,
    pub domain: Option<String>,
    pub subscription: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct MemberRow {
    pub id: String,
    pub organization_id: String,
    pub user_id: String,
    pub role: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct InvitationRow {
    pub id: String,
    pub organization_id: String,
    pub email: String,
    pub role: String,
    pub status: String,
    pub inviter_id: String,
    pub team_id: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct TeamRow {
    pub id: String,
    pub organization_id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct TeamMemberRow {
    pub id: String,
    pub team_id: String,
    pub user_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, sqlx::FromRow)]
pub struct RoleRow {
    pub id: String,
    pub organization_id: String,
    pub role: String,
    pub permission: Json<Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Profile fields of a new user.
pub struct NewUser<'a> {
    pub email: &'a str,
    pub name: &'a str,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub phone_number: Option<&'a str>,
    pub image: Option<&'a str>,
    pub email_verified: bool,
}

const USER_COLUMNS: &str =
    "id,email,name,first_name,last_name,phone_number,image,email_verified,created_at,updated_at";
const SESSION_COLUMNS: &str = "id,token,user_id,expires_at,ip_address,user_agent,active_organization_id,active_team_id,dont_remember,created_at,updated_at";
const ORG_COLUMNS: &str =
    "id,name,slug,logo_url AS logo,metadata,domain,subscription,status,created_at";
const MEMBER_COLUMNS: &str = "id,organization_id,user_id,role,created_at";
const INVITATION_COLUMNS: &str =
    "id,organization_id,email,role,status,inviter_id,team_id,expires_at,created_at";
const TEAM_COLUMNS: &str = "id,organization_id,name,created_at,updated_at";
const TEAM_MEMBER_COLUMNS: &str = "id,team_id,user_id,created_at";
const ROLE_COLUMNS: &str = "id,organization_id,role,permission,created_at,updated_at";

fn q(template: &str, columns: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(template.replace("{cols}", columns))
}

impl Store {
    pub fn new(pool: PgPool, tenant: TenantContext, encryptor: Arc<FieldEncryptor>) -> Self {
        Self {
            pool,
            tenant,
            encryptor,
        }
    }

    pub fn tenant(&self) -> &str {
        self.tenant.id()
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn encryptor(&self) -> Arc<FieldEncryptor> {
        Arc::clone(&self.encryptor)
    }

    pub async fn tx(&self) -> BlueprintResult<Tx<'_>> {
        begin_tenant_transaction(&self.pool, &self.tenant)
            .await
            .map_err(db_error)
    }

    fn seal(&self, value: &str) -> BlueprintResult<String> {
        self.encryptor
            .encrypt(value, self.tenant.id())
            .map_err(db_error)
    }

    /// Opens a field-encrypted value; values written before encryption (an
    /// existing plaintext hash moved by migration 0007) are read as they are.
    fn open(&self, value: &str) -> BlueprintResult<String> {
        if is_encrypted_ciphertext(value) {
            self.encryptor
                .decrypt(value, self.tenant.id())
                .map_err(db_error)
        } else {
            Ok(value.to_owned())
        }
    }

    // ------------------------------------------------------------ users

    pub async fn user_by_email(
        &self,
        tx: &mut Tx<'_>,
        email: &str,
    ) -> BlueprintResult<Option<UserRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_users WHERE tenant_id=$1 AND email=$2",
            USER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(email.trim().to_lowercase())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn user_by_id(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<Option<UserRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_users WHERE tenant_id=$1 AND id=$2",
            USER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    /// Inserts a user; `None` when the email is taken.
    pub async fn insert_user(
        &self,
        tx: &mut Tx<'_>,
        user: &NewUser<'_>,
    ) -> BlueprintResult<Option<UserRow>> {
        let id = tokens::uuid();
        let email = user.email.trim().to_lowercase();
        let login = forklaunch_iam_interface::User::new(&id, &email).with_display_name(user.name);
        let now = tokens::now();
        sqlx::query_as(q(
            "INSERT INTO fl_iam_users (tenant_id,id,email,user_json,name,first_name,last_name,phone_number,image,email_verified,created_at,updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11) ON CONFLICT (tenant_id,email) DO NOTHING RETURNING {cols}",
            USER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(&id)
        .bind(&email)
        .bind(Json(&login))
        .bind(user.name)
        .bind(user.first_name)
        .bind(user.last_name)
        .bind(user.phone_number)
        .bind(user.image)
        .bind(user.email_verified)
        .bind(now)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn update_user(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        fields: &[(&'static str, Option<String>)],
    ) -> BlueprintResult<()> {
        for (column, value) in fields {
            // Column names come from a fixed list in the handler.
            let sql = format!(
                "UPDATE fl_iam_users SET {column}=$3,updated_at=$4 WHERE tenant_id=$1 AND id=$2"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(self.tenant())
                .bind(id)
                .bind(value.as_deref())
                .bind(tokens::now())
                .execute(&mut **tx)
                .await
                .map_err(db_error)?;
        }
        if let Some((_, Some(name))) = fields.iter().find(|(column, _)| *column == "name") {
            sqlx::query("UPDATE fl_iam_users SET user_json=jsonb_set(user_json,'{display_name}',to_jsonb($3::text)) WHERE tenant_id=$1 AND id=$2")
                .bind(self.tenant())
                .bind(id)
                .bind(name)
                .execute(&mut **tx)
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }

    pub async fn set_email_verified(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<()> {
        sqlx::query("UPDATE fl_iam_users SET email_verified=true,updated_at=$3 WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(id)
            .bind(tokens::now())
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ credentials

    /// The stored password hash, decrypted, locking the row for a rehash.
    pub async fn credential(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
    ) -> BlueprintResult<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT password_hash FROM fl_iam_credentials WHERE tenant_id=$1 AND user_id=$2 FOR UPDATE",
        )
        .bind(self.tenant())
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        row.map(|(stored,)| self.open(&stored)).transpose()
    }

    pub async fn set_credential(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
        hash: &str,
    ) -> BlueprintResult<()> {
        sqlx::query(
            "INSERT INTO fl_iam_credentials (tenant_id,user_id,password_hash,created_at,updated_at) VALUES ($1,$2,$3,$4,$4) \
             ON CONFLICT (tenant_id,user_id) DO UPDATE SET password_hash=EXCLUDED.password_hash,updated_at=EXCLUDED.updated_at",
        )
        .bind(self.tenant())
        .bind(user_id)
        .bind(self.seal(hash)?)
        .bind(tokens::now())
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ sessions

    fn open_session(
        &self,
        mut row: SessionRow,
        token: Option<&str>,
    ) -> BlueprintResult<SessionRow> {
        row.token = match (token, row.sealed_token.as_deref()) {
            (Some(token), _) => token.to_owned(),
            (None, Some(sealed)) => self.open(sealed)?,
            (None, None) => String::new(),
        };
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_session(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
        dont_remember: bool,
        ip_address: Option<&str>,
        user_agent: Option<&str>,
        active_organization_id: Option<&str>,
    ) -> BlueprintResult<SessionRow> {
        let token = tokens::session_token();
        let now = tokens::now();
        let row: SessionRow = sqlx::query_as(q(
            "INSERT INTO fl_iam_sessions (tenant_id,token_hash,user_id,expires_at,id,token,ip_address,user_agent,active_organization_id,dont_remember,created_at,updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$11) RETURNING {cols}",
            SESSION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::sha256_hex(&token))
        .bind(user_id)
        .bind(now + Duration::days(1))
        .bind(tokens::uuid())
        .bind(self.seal(&token)?)
        .bind(ip_address)
        .bind(user_agent)
        .bind(active_organization_id)
        .bind(dont_remember)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
        self.open_session(row, Some(&token))
    }

    /// The session for a token, expired or not, with its user.
    pub async fn session_by_token(
        &self,
        tx: &mut Tx<'_>,
        token: &str,
    ) -> BlueprintResult<Option<SessionRow>> {
        let row: Option<SessionRow> = sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_sessions WHERE tenant_id=$1 AND token_hash=$2 AND token IS NOT NULL",
            SESSION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::sha256_hex(token))
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        row.map(|row| self.open_session(row, Some(token)))
            .transpose()
    }

    pub async fn delete_session_by_token(
        &self,
        tx: &mut Tx<'_>,
        token: &str,
    ) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_sessions WHERE tenant_id=$1 AND token_hash=$2")
            .bind(self.tenant())
            .bind(tokens::sha256_hex(token))
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn delete_user_session(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
        token: &str,
    ) -> BlueprintResult<()> {
        sqlx::query(
            "DELETE FROM fl_iam_sessions WHERE tenant_id=$1 AND token_hash=$2 AND user_id=$3",
        )
        .bind(self.tenant())
        .bind(tokens::sha256_hex(token))
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Deletes the user's sessions, except the one with `keep_token`.
    pub async fn delete_user_sessions(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
        keep_token: Option<&str>,
    ) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_sessions WHERE tenant_id=$1 AND user_id=$2 AND ($3::text IS NULL OR token_hash<>$3)")
            .bind(self.tenant())
            .bind(user_id)
            .bind(keep_token.map(tokens::sha256_hex))
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn list_sessions(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
    ) -> BlueprintResult<Vec<SessionRow>> {
        let rows: Vec<SessionRow> = sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_sessions WHERE tenant_id=$1 AND user_id=$2 AND token IS NOT NULL AND expires_at>now() ORDER BY created_at",
            SESSION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
        rows.into_iter()
            .map(|row| self.open_session(row, None))
            .collect()
    }

    pub async fn refresh_session(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        expires_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> BlueprintResult<()> {
        sqlx::query(
            "UPDATE fl_iam_sessions SET expires_at=$3,updated_at=$4 WHERE tenant_id=$1 AND id=$2",
        )
        .bind(self.tenant())
        .bind(id)
        .bind(expires_at)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Sets the session's active organization and team.
    pub async fn set_active(
        &self,
        tx: &mut Tx<'_>,
        session_id: &str,
        organization_id: Option<&str>,
        team_id: Option<&str>,
    ) -> BlueprintResult<()> {
        sqlx::query("UPDATE fl_iam_sessions SET active_organization_id=$3,active_team_id=$4,updated_at=$5 WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(session_id)
            .bind(organization_id)
            .bind(team_id)
            .bind(tokens::now())
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ organizations

    pub async fn org_by_id(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<Option<OrgRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_organizations WHERE tenant_id=$1 AND id=$2",
            ORG_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn org_by_slug(
        &self,
        tx: &mut Tx<'_>,
        slug: &str,
    ) -> BlueprintResult<Option<OrgRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_organizations WHERE tenant_id=$1 AND slug=$2",
            ORG_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_org(
        &self,
        tx: &mut Tx<'_>,
        name: &str,
        slug: &str,
        logo: Option<&str>,
        metadata: Option<&Value>,
        domain: Option<&str>,
        subscription: &str,
        status: &str,
    ) -> BlueprintResult<Option<OrgRow>> {
        let now = tokens::now();
        sqlx::query_as(q(
            "INSERT INTO fl_iam_organizations (tenant_id,id,slug,name,logo_url,metadata,domain,subscription,status,created_at,updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$10) ON CONFLICT (tenant_id,slug) DO NOTHING RETURNING {cols}",
            ORG_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(slug)
        .bind(name)
        .bind(logo)
        .bind(metadata.map(Json))
        .bind(domain)
        .bind(subscription)
        .bind(status)
        .bind(now)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn update_org(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        column: &'static str,
        value: Value,
    ) -> BlueprintResult<()> {
        let cast = if column == "metadata" {
            "$3::jsonb"
        } else {
            "($3::jsonb #>> '{}')"
        };
        let sql = format!(
            "UPDATE fl_iam_organizations SET {column}={cast},updated_at=now() WHERE tenant_id=$1 AND id=$2"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.tenant())
            .bind(id)
            .bind(Json(value))
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn delete_org(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_organizations WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        // Directory users name their directory organization (section 10.1).
        sqlx::query("UPDATE fl_iam_users SET directory_fields=directory_fields-'organization' WHERE tenant_id=$1 AND directory_fields->>'organization'=$2")
            .bind(self.tenant())
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn orgs_for_user(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
    ) -> BlueprintResult<Vec<OrgRow>> {
        sqlx::query_as(q(
            "SELECT o.{cols} FROM fl_iam_organizations o JOIN fl_iam_members m ON m.tenant_id=o.tenant_id AND m.organization_id=o.id \
             WHERE o.tenant_id=$1 AND m.user_id=$2 ORDER BY o.created_at",
            &ORG_COLUMNS.replace(',', ",o."),
        ))
        .bind(self.tenant())
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)
    }

    // ------------------------------------------------------------ members

    pub async fn member(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        user_id: &str,
    ) -> BlueprintResult<Option<MemberRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_members WHERE tenant_id=$1 AND organization_id=$2 AND user_id=$3", MEMBER_COLUMNS))
            .bind(self.tenant())
            .bind(organization_id)
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn member_by_id(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
    ) -> BlueprintResult<Option<MemberRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_members WHERE tenant_id=$1 AND id=$2",
            MEMBER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn insert_member(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        user_id: &str,
        role: &str,
    ) -> BlueprintResult<MemberRow> {
        sqlx::query_as(q(
            "INSERT INTO fl_iam_members (tenant_id,id,organization_id,user_id,role,created_at) VALUES ($1,$2,$3,$4,$5,$6) RETURNING {cols}",
            MEMBER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(organization_id)
        .bind(user_id)
        .bind(role)
        .bind(tokens::now())
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn members(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
    ) -> BlueprintResult<Vec<MemberRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_members WHERE tenant_id=$1 AND organization_id=$2 ORDER BY created_at,id", MEMBER_COLUMNS))
            .bind(self.tenant())
            .bind(organization_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn set_member_role(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        role: &str,
    ) -> BlueprintResult<Option<MemberRow>> {
        sqlx::query_as(q(
            "UPDATE fl_iam_members SET role=$3 WHERE tenant_id=$1 AND id=$2 RETURNING {cols}",
            MEMBER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .bind(role)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    /// Deletes a member and their team memberships in that organization.
    pub async fn delete_member(&self, tx: &mut Tx<'_>, member: &MemberRow) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_team_members tm USING fl_iam_teams t WHERE tm.tenant_id=$1 AND t.tenant_id=$1 AND tm.team_id=t.id AND t.organization_id=$2 AND tm.user_id=$3")
            .bind(self.tenant())
            .bind(&member.organization_id)
            .bind(&member.user_id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        sqlx::query("DELETE FROM fl_iam_members WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(&member.id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Clears the active organization (and team) on the user's sessions that
    /// point at `organization_id`.
    pub async fn clear_active_org_for_user(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
        organization_id: &str,
    ) -> BlueprintResult<()> {
        sqlx::query("UPDATE fl_iam_sessions SET active_organization_id=NULL,active_team_id=NULL WHERE tenant_id=$1 AND user_id=$2 AND active_organization_id=$3")
            .bind(self.tenant())
            .bind(user_id)
            .bind(organization_id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ invitations

    pub async fn invitation(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
    ) -> BlueprintResult<Option<InvitationRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_invitations WHERE tenant_id=$1 AND id=$2",
            INVITATION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn invitations(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
    ) -> BlueprintResult<Vec<InvitationRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_invitations WHERE tenant_id=$1 AND organization_id=$2 ORDER BY created_at,id", INVITATION_COLUMNS))
            .bind(self.tenant())
            .bind(organization_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn pending_invitations_for_email(
        &self,
        tx: &mut Tx<'_>,
        email: &str,
    ) -> BlueprintResult<Vec<InvitationRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_invitations WHERE tenant_id=$1 AND email=$2 AND status='pending' AND expires_at>now() ORDER BY created_at,id", INVITATION_COLUMNS))
            .bind(self.tenant())
            .bind(email)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_invitation(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        email: &str,
        role: &str,
        inviter_id: &str,
        team_id: Option<&str>,
        expires_at: DateTime<Utc>,
    ) -> BlueprintResult<InvitationRow> {
        sqlx::query_as(q(
            "INSERT INTO fl_iam_invitations (tenant_id,id,organization_id,email,role,status,inviter_id,team_id,expires_at,created_at) \
             VALUES ($1,$2,$3,$4,$5,'pending',$6,$7,$8,$9) RETURNING {cols}",
            INVITATION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(organization_id)
        .bind(email)
        .bind(role)
        .bind(inviter_id)
        .bind(team_id)
        .bind(expires_at)
        .bind(tokens::now())
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn set_invitation_status(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        status: &str,
    ) -> BlueprintResult<Option<InvitationRow>> {
        sqlx::query_as(q(
            "UPDATE fl_iam_invitations SET status=$3 WHERE tenant_id=$1 AND id=$2 RETURNING {cols}",
            INVITATION_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .bind(status)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn extend_invitation(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        expires_at: DateTime<Utc>,
    ) -> BlueprintResult<Option<InvitationRow>> {
        sqlx::query_as(q("UPDATE fl_iam_invitations SET expires_at=$3 WHERE tenant_id=$1 AND id=$2 RETURNING {cols}", INVITATION_COLUMNS))
            .bind(self.tenant())
            .bind(id)
            .bind(expires_at)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)
    }

    // ------------------------------------------------------------ teams

    pub async fn insert_team(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        name: &str,
    ) -> BlueprintResult<TeamRow> {
        let now = tokens::now();
        sqlx::query_as(q(
            "INSERT INTO fl_iam_teams (tenant_id,id,organization_id,name,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$5) RETURNING {cols}",
            TEAM_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(organization_id)
        .bind(name)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn team(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<Option<TeamRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_teams WHERE tenant_id=$1 AND id=$2",
            TEAM_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn teams(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
    ) -> BlueprintResult<Vec<TeamRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_teams WHERE tenant_id=$1 AND organization_id=$2 ORDER BY created_at,id", TEAM_COLUMNS))
            .bind(self.tenant())
            .bind(organization_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn teams_for_user(
        &self,
        tx: &mut Tx<'_>,
        user_id: &str,
    ) -> BlueprintResult<Vec<TeamRow>> {
        sqlx::query_as(q(
            "SELECT t.{cols} FROM fl_iam_teams t JOIN fl_iam_team_members tm ON tm.tenant_id=t.tenant_id AND tm.team_id=t.id WHERE t.tenant_id=$1 AND tm.user_id=$2 ORDER BY t.created_at,t.id",
            &TEAM_COLUMNS.replace(',', ",t."),
        ))
        .bind(self.tenant())
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn rename_team(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        name: &str,
    ) -> BlueprintResult<Option<TeamRow>> {
        sqlx::query_as(q("UPDATE fl_iam_teams SET name=$3,updated_at=$4 WHERE tenant_id=$1 AND id=$2 RETURNING {cols}", TEAM_COLUMNS))
            .bind(self.tenant())
            .bind(id)
            .bind(name)
            .bind(tokens::now())
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn delete_team(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_teams WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn team_member(
        &self,
        tx: &mut Tx<'_>,
        team_id: &str,
        user_id: &str,
    ) -> BlueprintResult<Option<TeamMemberRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_team_members WHERE tenant_id=$1 AND team_id=$2 AND user_id=$3", TEAM_MEMBER_COLUMNS))
            .bind(self.tenant())
            .bind(team_id)
            .bind(user_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn team_members(
        &self,
        tx: &mut Tx<'_>,
        team_id: &str,
    ) -> BlueprintResult<Vec<TeamMemberRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_team_members WHERE tenant_id=$1 AND team_id=$2 ORDER BY created_at,id", TEAM_MEMBER_COLUMNS))
            .bind(self.tenant())
            .bind(team_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn add_team_member(
        &self,
        tx: &mut Tx<'_>,
        team_id: &str,
        user_id: &str,
    ) -> BlueprintResult<TeamMemberRow> {
        if let Some(existing) = self.team_member(tx, team_id, user_id).await? {
            return Ok(existing);
        }
        sqlx::query_as(q(
            "INSERT INTO fl_iam_team_members (tenant_id,id,team_id,user_id,created_at) VALUES ($1,$2,$3,$4,$5) RETURNING {cols}",
            TEAM_MEMBER_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(team_id)
        .bind(user_id)
        .bind(tokens::now())
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn remove_team_member(
        &self,
        tx: &mut Tx<'_>,
        team_id: &str,
        user_id: &str,
    ) -> BlueprintResult<()> {
        sqlx::query(
            "DELETE FROM fl_iam_team_members WHERE tenant_id=$1 AND team_id=$2 AND user_id=$3",
        )
        .bind(self.tenant())
        .bind(team_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ custom roles

    pub async fn roles(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
    ) -> BlueprintResult<Vec<RoleRow>> {
        sqlx::query_as(q("SELECT {cols} FROM fl_iam_organization_roles WHERE tenant_id=$1 AND organization_id=$2 ORDER BY created_at,id", ROLE_COLUMNS))
            .bind(self.tenant())
            .bind(organization_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_error)
    }

    pub async fn role(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        name: Option<&str>,
        id: Option<&str>,
    ) -> BlueprintResult<Option<RoleRow>> {
        sqlx::query_as(q(
            "SELECT {cols} FROM fl_iam_organization_roles WHERE tenant_id=$1 AND organization_id=$2 AND (($3::text IS NOT NULL AND role=$3) OR ($4::text IS NOT NULL AND id=$4))",
            ROLE_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(organization_id)
        .bind(name)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn insert_role(
        &self,
        tx: &mut Tx<'_>,
        organization_id: &str,
        role: &str,
        permission: &Value,
    ) -> BlueprintResult<Option<RoleRow>> {
        let now = tokens::now();
        sqlx::query_as(q(
            "INSERT INTO fl_iam_organization_roles (tenant_id,id,organization_id,role,permission,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$6) \
             ON CONFLICT (tenant_id,organization_id,role) DO NOTHING RETURNING {cols}",
            ROLE_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(tokens::uuid())
        .bind(organization_id)
        .bind(role)
        .bind(Json(permission))
        .bind(now)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn update_role(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        role: &str,
        permission: &Value,
    ) -> BlueprintResult<Option<RoleRow>> {
        sqlx::query_as(q(
            "UPDATE fl_iam_organization_roles SET role=$3,permission=$4,updated_at=$5 WHERE tenant_id=$1 AND id=$2 RETURNING {cols}",
            ROLE_COLUMNS,
        ))
        .bind(self.tenant())
        .bind(id)
        .bind(role)
        .bind(Json(permission))
        .bind(tokens::now())
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)
    }

    pub async fn delete_role(&self, tx: &mut Tx<'_>, id: &str) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_organization_roles WHERE tenant_id=$1 AND id=$2")
            .bind(self.tenant())
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ external identities

    pub async fn identity_user(
        &self,
        tx: &mut Tx<'_>,
        issuer: &str,
        subject: &str,
    ) -> BlueprintResult<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as("SELECT user_id FROM fl_iam_provider_identities WHERE tenant_id=$1 AND issuer=$2 AND subject=$3")
            .bind(self.tenant())
            .bind(issuer)
            .bind(subject)
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(row.map(|(id,)| id))
    }

    pub async fn link_identity(
        &self,
        tx: &mut Tx<'_>,
        issuer: &str,
        subject: &str,
        user_id: &str,
        provider_id: &str,
        scope: Option<&str>,
    ) -> BlueprintResult<()> {
        sqlx::query(
            "INSERT INTO fl_iam_provider_identities (tenant_id,issuer,subject,user_id,provider_id,scope) VALUES ($1,$2,$3,$4,$5,$6) \
             ON CONFLICT (tenant_id,issuer,subject) DO UPDATE SET scope=EXCLUDED.scope,updated_at=now()",
        )
        .bind(self.tenant())
        .bind(issuer)
        .bind(subject)
        .bind(user_id)
        .bind(provider_id)
        .bind(scope)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(())
    }

    // ------------------------------------------------------------ oauth state

    pub async fn put_oauth_state(
        &self,
        tx: &mut Tx<'_>,
        state: &str,
        value: &Value,
    ) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_oauth_states WHERE tenant_id=$1 AND expires_at<=now()")
            .bind(self.tenant())
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        sqlx::query("INSERT INTO fl_iam_oauth_states (tenant_id,state,value,expires_at) VALUES ($1,$2,$3,now()+interval '10 minutes')")
            .bind(self.tenant())
            .bind(state)
            .bind(Json(value))
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Consumes a state record (single use); `None` when unknown or expired.
    pub async fn take_oauth_state(
        &self,
        tx: &mut Tx<'_>,
        state: &str,
    ) -> BlueprintResult<Option<Value>> {
        let row: Option<(Json<Value>, bool)> = sqlx::query_as(
            "DELETE FROM fl_iam_oauth_states WHERE tenant_id=$1 AND state=$2 RETURNING value, expires_at>now()",
        )
        .bind(self.tenant())
        .bind(state)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(row.and_then(|(Json(value), live)| live.then_some(value)))
    }

    // ------------------------------------------------------------ reset tokens

    pub async fn put_reset_token(
        &self,
        tx: &mut Tx<'_>,
        token: &str,
        user_id: &str,
    ) -> BlueprintResult<()> {
        sqlx::query("DELETE FROM fl_iam_reset_tokens WHERE tenant_id=$1 AND expires_at<=now()")
            .bind(self.tenant())
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        sqlx::query("INSERT INTO fl_iam_reset_tokens (tenant_id,token_hash,user_id,expires_at) VALUES ($1,$2,$3,now()+interval '1 hour')")
            .bind(self.tenant())
            .bind(tokens::sha256_hex(token))
            .bind(user_id)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn reset_token_live(&self, tx: &mut Tx<'_>, token: &str) -> BlueprintResult<bool> {
        let row: Option<(i32,)> = sqlx::query_as("SELECT 1 FROM fl_iam_reset_tokens WHERE tenant_id=$1 AND token_hash=$2 AND consumed_at IS NULL AND expires_at>now()")
            .bind(self.tenant())
            .bind(tokens::sha256_hex(token))
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(row.is_some())
    }

    /// Consumes a live reset token atomically and returns its user id.
    pub async fn consume_reset_token(
        &self,
        tx: &mut Tx<'_>,
        token: &str,
    ) -> BlueprintResult<Option<String>> {
        let row: Option<(String,)> = sqlx::query_as(
            "UPDATE fl_iam_reset_tokens SET consumed_at=now() WHERE tenant_id=$1 AND token_hash=$2 AND consumed_at IS NULL AND expires_at>now() RETURNING user_id",
        )
        .bind(self.tenant())
        .bind(tokens::sha256_hex(token))
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
        Ok(row.map(|(id,)| id))
    }

    // ------------------------------------------------------------ signing keys

    async fn insert_signing_key(&self, tx: &mut Tx<'_>) -> BlueprintResult<String> {
        let (kid, pkcs8, jwk) = keys::generate()?;
        sqlx::query("INSERT INTO fl_iam_signing_keys (tenant_id,id,alg,crv,public_jwk,private_key) VALUES ($1,$2,'ES384','P-384',$3,$4)")
            .bind(self.tenant())
            .bind(&kid)
            .bind(Json(&jwk))
            .bind(self.seal(&tokens::b64url(&pkcs8))?)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(kid)
    }

    async fn lock_signing_keys(&self, tx: &mut Tx<'_>) -> BlueprintResult<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('fl_iam_signing_keys'))")
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// The current key (minted on first use) and every published public key,
    /// current first.
    pub async fn signing_keys(&self) -> BlueprintResult<(String, Vec<u8>, Vec<Value>)> {
        let mut tx = self.tx().await?;
        self.lock_signing_keys(&mut tx).await?;
        let current = || {
            sqlx::query_as::<_, (String, String)>(
                "SELECT id,private_key FROM fl_iam_signing_keys WHERE tenant_id=$1 AND retired_at IS NULL AND private_key IS NOT NULL AND alg='ES384' ORDER BY created_at DESC LIMIT 1",
            )
            .bind(self.tenant())
        };
        let mut row = current().fetch_optional(&mut *tx).await.map_err(db_error)?;
        if row.is_none() {
            self.insert_signing_key(&mut tx).await?;
            row = current().fetch_optional(&mut *tx).await.map_err(db_error)?;
        }
        let (kid, sealed) = row.ok_or_else(|| db_error("no signing key"))?;
        let published: Vec<(Json<Value>,)> = sqlx::query_as(
            "SELECT public_jwk FROM fl_iam_signing_keys WHERE tenant_id=$1 AND (retired_at IS NULL OR expires_at>now()) \
             ORDER BY (id=$2) DESC, created_at DESC",
        )
        .bind(self.tenant())
        .bind(&kid)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        let pkcs8 = base64::Engine::decode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            self.open(&sealed)?,
        )
        .map_err(db_error)?;
        Ok((
            kid,
            pkcs8,
            published.into_iter().map(|(Json(jwk),)| jwk).collect(),
        ))
    }

    /// Retires the current key(s), published until every token they signed
    /// has expired, and mints a new current key.
    pub async fn rotate_signing_key(&self) -> BlueprintResult<String> {
        let mut tx = self.tx().await?;
        self.lock_signing_keys(&mut tx).await?;
        sqlx::query(
            "UPDATE fl_iam_signing_keys SET retired_at=now(),expires_at=now()+make_interval(secs => $2) WHERE tenant_id=$1 AND retired_at IS NULL",
        )
        .bind(self.tenant())
        .bind(f64::from(u32::try_from(keys::RETIRED_KEY_GRACE_SECONDS).unwrap_or(900)))
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        let kid = self.insert_signing_key(&mut tx).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(kid)
    }
}
