//! One set of users and organizations (plan/IAM-BASE-FIPS-AUTH.md section
//! 10.1). Once the auth service has adopted this directory tenant
//! ([`super::PostgresDirectoryStore::adopt_into_auth`]), directory users and
//! organizations are the auth service's rows in `fl_iam_users` and
//! `fl_iam_organizations` under [`AUTH_NAMESPACE`]: an organization created
//! with `/api/auth/organization/create` is a directory organization and the
//! other way round. Directory-only fields (a user's directory `organization`
//! and `roles`, unknown mapper fields) are kept in `directory_fields`.
//!
//! The directory transaction stays bound to its own tenant for permissions,
//! roles, audit and identity links; these helpers switch the transaction-local
//! RLS setting to the auth namespace for each statement on the shared rows and
//! back before returning.
use super::{PostgresDirectoryTransaction, db_error};
use crate::directory::{DirectoryKind, conflict, invalid, not_found, record_id};
use chrono::{DateTime, Utc};
use forklaunch_core::domain::BlueprintResult;
use serde_json::{Map, Value, json};
use sqlx::types::Json;

/// The auth service's policy namespace: the `tenant_id` of every auth row
/// (re-exported as `auth::AUTH_TENANT`).
pub const AUTH_NAMESPACE: &str = "iam:identity-service:v1";

/// Directory user fields stored in `fl_iam_users` columns; the rest of a
/// directory user record goes to `directory_fields`.
const USER_COLUMNS: &[&str] = &[
    "id",
    "email",
    "firstName",
    "lastName",
    "phoneNumber",
    "subscription",
    "providerFields",
    "createdAt",
    "updatedAt",
];
/// Directory organization fields stored in `fl_iam_organizations` columns.
const ORGANIZATION_COLUMNS: &[&str] = &[
    "id",
    "name",
    "domain",
    "subscription",
    "status",
    "logoUrl",
    "providerFields",
    "createdAt",
    "updatedAt",
];

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub(crate) struct UserColumns {
    pub id: String,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub phone_number: Option<String>,
    pub subscription: Option<String>,
    pub provider_fields: Option<Json<Value>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub directory_fields: Option<Json<Value>>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub(crate) struct OrganizationColumns {
    pub id: String,
    pub name: String,
    pub domain: Option<String>,
    pub subscription: String,
    pub status: String,
    pub logo_url: Option<String>,
    pub provider_fields: Option<Json<Value>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub directory_fields: Option<Json<Value>>,
}

const USER_SELECT: &str = "id,email,first_name,last_name,phone_number,subscription,provider_fields,created_at,updated_at,directory_fields";
const ORGANIZATION_SELECT: &str = "id,name,domain,subscription,status,logo_url,provider_fields,created_at,updated_at,directory_fields";

fn optional_string(row: &Map<String, Value>, field: &str) -> BlueprintResult<Option<String>> {
    match row.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid()),
    }
}

fn timestamp(row: &Map<String, Value>, field: &str) -> BlueprintResult<DateTime<Utc>> {
    match row.get(field) {
        None | Some(Value::Null) => Ok(Utc::now()),
        Some(Value::String(value)) => DateTime::parse_from_rfc3339(value)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|_| invalid()),
        Some(_) => Err(invalid()),
    }
}

fn extras(row: &Map<String, Value>, columns: &[&str]) -> Json<Value> {
    let rest: Map<String, Value> = row
        .iter()
        .filter(|(key, _)| !columns.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Json(Value::Object(rest))
}

fn provider_fields(row: &Map<String, Value>) -> Option<Json<Value>> {
    row.get("providerFields")
        .filter(|value| !value.is_null())
        .cloned()
        .map(Json)
}

/// A directory user record as `fl_iam_users` columns. The email is stored
/// trimmed and lowercased, as auth stores it.
pub(crate) fn user_columns(row: &Value) -> BlueprintResult<UserColumns> {
    let id = record_id(row)?.to_owned();
    let object = row.as_object().ok_or_else(invalid)?;
    let email = optional_string(object, "email")?
        .map(|email| email.trim().to_lowercase())
        .filter(|email| !email.is_empty())
        .ok_or_else(invalid)?;
    Ok(UserColumns {
        id,
        email,
        first_name: optional_string(object, "firstName")?.unwrap_or_default(),
        last_name: optional_string(object, "lastName")?.unwrap_or_default(),
        phone_number: optional_string(object, "phoneNumber")?,
        subscription: optional_string(object, "subscription")?,
        provider_fields: provider_fields(object),
        created_at: timestamp(object, "createdAt")?,
        updated_at: timestamp(object, "updatedAt")?,
        directory_fields: Some(extras(object, USER_COLUMNS)),
    })
}

/// The directory record of an auth user row (users that signed up through
/// `/api/auth` have no directory fields: no directory organization or roles).
pub(crate) fn user_record(columns: UserColumns) -> Value {
    let mut row = match columns.directory_fields.map(|Json(value)| value) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    row.insert("id".into(), json!(columns.id));
    row.insert("email".into(), json!(columns.email));
    row.insert("firstName".into(), json!(columns.first_name));
    row.insert("lastName".into(), json!(columns.last_name));
    if let Some(phone) = columns.phone_number {
        row.insert("phoneNumber".into(), json!(phone));
    }
    if let Some(subscription) = columns.subscription {
        row.insert("subscription".into(), json!(subscription));
    }
    row.insert(
        "providerFields".into(),
        columns
            .provider_fields
            .map_or(Value::Null, |Json(value)| value),
    );
    row.entry("roles").or_insert_with(|| json!([]));
    row.insert("createdAt".into(), json!(columns.created_at.to_rfc3339()));
    row.insert("updatedAt".into(), json!(columns.updated_at.to_rfc3339()));
    Value::Object(row)
}

/// A directory organization record as `fl_iam_organizations` columns. An empty
/// domain is stored as NULL, which auth organizations use for "no domain".
pub(crate) fn organization_columns(row: &Value) -> BlueprintResult<OrganizationColumns> {
    let id = record_id(row)?.to_owned();
    let object = row.as_object().ok_or_else(invalid)?;
    let status = optional_string(object, "status")?.unwrap_or_else(|| "active".to_owned());
    if !matches!(status.as_str(), "active" | "inactive") {
        return Err(invalid());
    }
    Ok(OrganizationColumns {
        id,
        name: optional_string(object, "name")?.ok_or_else(invalid)?,
        domain: optional_string(object, "domain")?.filter(|domain| !domain.is_empty()),
        subscription: optional_string(object, "subscription")?.unwrap_or_else(|| "free".to_owned()),
        status,
        logo_url: optional_string(object, "logoUrl")?.filter(|logo| !logo.is_empty()),
        provider_fields: provider_fields(object),
        created_at: timestamp(object, "createdAt")?,
        updated_at: timestamp(object, "updatedAt")?,
        directory_fields: Some(extras(object, ORGANIZATION_COLUMNS)),
    })
}

/// The directory record of an auth organization row. Organizations created
/// through `/api/auth` may have no domain; the directory reads it as "".
pub(crate) fn organization_record(columns: OrganizationColumns) -> Value {
    let mut row = match columns.directory_fields.map(|Json(value)| value) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    row.insert("id".into(), json!(columns.id));
    row.insert("name".into(), json!(columns.name));
    row.insert("domain".into(), json!(columns.domain.unwrap_or_default()));
    row.insert("subscription".into(), json!(columns.subscription));
    row.insert("status".into(), json!(columns.status));
    if let Some(logo) = columns.logo_url {
        row.insert("logoUrl".into(), json!(logo));
    }
    row.insert(
        "providerFields".into(),
        columns
            .provider_fields
            .map_or(Value::Null, |Json(value)| value),
    );
    row.insert("createdAt".into(), json!(columns.created_at.to_rfc3339()));
    row.insert("updatedAt".into(), json!(columns.updated_at.to_rfc3339()));
    Value::Object(row)
}

/// Better Auth organizations need a unique slug; directory organizations have
/// none. Lowercase ASCII letters and digits joined by single hyphens, at most
/// 48 characters, `organization` when nothing is left.
pub(crate) fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for character in name.trim().chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-').to_owned();
    if slug.is_empty() {
        "organization".to_owned()
    } else {
        slug
    }
}

/// Slug candidates for a new organization, in order: the name's slug, then
/// with the first eight characters of the id, then the id itself.
pub(crate) fn slug_candidates(name: &str, id: &str) -> Vec<String> {
    let base = slugify(name);
    let short: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<String>()
        .to_lowercase();
    let mut candidates = vec![base.clone()];
    if !short.is_empty() {
        candidates.push(format!("{base}-{short}"));
    }
    candidates.push(id.to_owned());
    candidates
}

impl PostgresDirectoryTransaction<'_> {
    async fn set_tenant(&mut self, tenant: &str) -> BlueprintResult<()> {
        sqlx::query("SELECT set_config('forklaunch.tenant_id', $1, true)")
            .bind(tenant)
            .execute(&mut *self.tx)
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn enter_auth(&mut self) -> BlueprintResult<()> {
        self.set_tenant(AUTH_NAMESPACE).await
    }
    pub(super) async fn leave_auth(&mut self) -> BlueprintResult<()> {
        let tenant = self.store.tenant.id().to_owned();
        self.set_tenant(&tenant).await
    }

    /// Whether the auth service adopted this directory tenant. Roles that may
    /// not read the adoption record cannot use the shared rows either.
    pub(super) async fn adopted(&mut self) -> BlueprintResult<bool> {
        let readable: bool = sqlx::query_scalar(
            "SELECT COALESCE(has_table_privilege(to_regclass('fl_iam_auth_directory'),'SELECT'),false)",
        )
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db_error)?;
        if !readable {
            return Ok(false);
        }
        self.enter_auth().await?;
        let adopted: Option<String> = sqlx::query_scalar(
            "SELECT directory_tenant FROM fl_iam_auth_directory WHERE tenant_id=$1",
        )
        .bind(AUTH_NAMESPACE)
        .fetch_optional(&mut *self.tx)
        .await
        .map_err(db_error)?;
        self.leave_auth().await?;
        Ok(adopted.as_deref() == Some(self.store.tenant.id()))
    }

    pub(super) async fn unified_get(
        &mut self,
        kind: DirectoryKind,
        id: &str,
    ) -> BlueprintResult<Option<Value>> {
        self.enter_auth().await?;
        let row = match kind {
            DirectoryKind::User => sqlx::query_as::<_, UserColumns>(sqlx::AssertSqlSafe(format!(
                "SELECT {USER_SELECT} FROM fl_iam_users WHERE tenant_id=$1 AND id=$2"
            )))
            .bind(AUTH_NAMESPACE)
            .bind(id)
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(db_error)?
            .map(user_record),
            _ => sqlx::query_as::<_, OrganizationColumns>(sqlx::AssertSqlSafe(format!(
                "SELECT {ORGANIZATION_SELECT} FROM fl_iam_organizations WHERE tenant_id=$1 AND id=$2"
            )))
            .bind(AUTH_NAMESPACE)
            .bind(id)
            .fetch_optional(&mut *self.tx)
            .await
            .map_err(db_error)?
            .map(organization_record),
        };
        self.leave_auth().await?;
        Ok(row)
    }

    pub(super) async fn unified_list(
        &mut self,
        kind: DirectoryKind,
        ids: Option<&[String]>,
        organization: Option<&str>,
    ) -> BlueprintResult<Vec<Value>> {
        self.enter_auth().await?;
        let rows: Vec<Value> = match kind {
            DirectoryKind::User => sqlx::query_as::<_, UserColumns>(sqlx::AssertSqlSafe(format!(
                "SELECT {USER_SELECT} FROM fl_iam_users WHERE tenant_id=$1 AND ($2::text[] IS NULL OR id=ANY($2)) \
                 AND ($3::text IS NULL OR directory_fields->>'organization'=$3) ORDER BY created_at,id LIMIT 4097"
            )))
            .bind(AUTH_NAMESPACE)
            .bind(ids)
            .bind(organization)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db_error)?
            .into_iter()
            .map(user_record)
            .collect(),
            _ => sqlx::query_as::<_, OrganizationColumns>(sqlx::AssertSqlSafe(format!(
                "SELECT {ORGANIZATION_SELECT} FROM fl_iam_organizations WHERE tenant_id=$1 AND ($2::text[] IS NULL OR id=ANY($2)) \
                 ORDER BY created_at,id LIMIT 4097"
            )))
            .bind(AUTH_NAMESPACE)
            .bind(ids)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db_error)?
            .into_iter()
            .map(organization_record)
            .collect(),
        };
        self.leave_auth().await?;
        Ok(rows)
    }

    pub(super) async fn unified_insert(
        &mut self,
        kind: DirectoryKind,
        row: &Value,
    ) -> BlueprintResult<()> {
        self.enter_auth().await?;
        if kind == DirectoryKind::User {
            let user = user_columns(row)?;
            let login = forklaunch_iam_interface::User::new(&user.id, &user.email)
                .with_display_name(display_name(&user.first_name, &user.last_name));
            sqlx::query(
                "INSERT INTO fl_iam_users (tenant_id,id,email,user_json,name,first_name,last_name,phone_number,subscription,provider_fields,created_at,updated_at,directory_fields) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&user.id)
            .bind(&user.email)
            .bind(Json(&login))
            .bind(display_name(&user.first_name, &user.last_name))
            .bind(&user.first_name)
            .bind(&user.last_name)
            .bind(&user.phone_number)
            .bind(&user.subscription)
            .bind(&user.provider_fields)
            .bind(user.created_at)
            .bind(user.updated_at)
            .bind(&user.directory_fields)
            .execute(&mut *self.tx)
            .await
            .map_err(db_error)?;
        } else {
            let organization = organization_columns(row)?;
            let candidates = slug_candidates(&organization.name, &organization.id);
            let taken: Vec<String> = sqlx::query_scalar(
                "SELECT slug FROM fl_iam_organizations WHERE tenant_id=$1 AND slug=ANY($2)",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&candidates)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db_error)?;
            let slug = candidates
                .into_iter()
                .find(|candidate| !taken.contains(candidate))
                .ok_or_else(conflict)?;
            sqlx::query(
                "INSERT INTO fl_iam_organizations (tenant_id,id,slug,name,logo_url,domain,subscription,status,provider_fields,created_at,updated_at,directory_fields) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&organization.id)
            .bind(slug)
            .bind(&organization.name)
            .bind(&organization.logo_url)
            .bind(&organization.domain)
            .bind(&organization.subscription)
            .bind(&organization.status)
            .bind(&organization.provider_fields)
            .bind(organization.created_at)
            .bind(organization.updated_at)
            .bind(&organization.directory_fields)
            .execute(&mut *self.tx)
            .await
            .map_err(db_error)?;
        }
        self.leave_auth().await
    }

    pub(super) async fn unified_replace(
        &mut self,
        kind: DirectoryKind,
        row: &Value,
    ) -> BlueprintResult<()> {
        self.enter_auth().await?;
        let affected = if kind == DirectoryKind::User {
            let user = user_columns(row)?;
            // A changed address is no longer verified (Better Auth's rule for
            // change-email); the sign-in name follows the directory name.
            sqlx::query(
                "UPDATE fl_iam_users SET email_verified=(email_verified AND email=$3),email=$3,\
                 user_json=jsonb_set(jsonb_set(user_json,'{email}',to_jsonb($3::text)),'{display_name}',to_jsonb($4::text)),\
                 name=$4,first_name=$5,last_name=$6,phone_number=$7,subscription=$8,provider_fields=$9,updated_at=$10,directory_fields=$11 \
                 WHERE tenant_id=$1 AND id=$2",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&user.id)
            .bind(&user.email)
            .bind(display_name(&user.first_name, &user.last_name))
            .bind(&user.first_name)
            .bind(&user.last_name)
            .bind(&user.phone_number)
            .bind(&user.subscription)
            .bind(&user.provider_fields)
            .bind(user.updated_at)
            .bind(&user.directory_fields)
            .execute(&mut *self.tx)
            .await
            .map_err(db_error)?
            .rows_affected()
        } else {
            let organization = organization_columns(row)?;
            sqlx::query(
                "UPDATE fl_iam_organizations SET name=$3,logo_url=$4,domain=$5,subscription=$6,status=$7,provider_fields=$8,updated_at=$9,directory_fields=$10 \
                 WHERE tenant_id=$1 AND id=$2",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&organization.id)
            .bind(&organization.name)
            .bind(&organization.logo_url)
            .bind(&organization.domain)
            .bind(&organization.subscription)
            .bind(&organization.status)
            .bind(&organization.provider_fields)
            .bind(organization.updated_at)
            .bind(&organization.directory_fields)
            .execute(&mut *self.tx)
            .await
            .map_err(db_error)?
            .rows_affected()
        };
        self.leave_auth().await?;
        if affected == 0 {
            return Err(not_found());
        }
        Ok(())
    }

    /// Deletes a shared user or organization. Deleting a user removes its
    /// credential, sessions, memberships and identities (foreign keys);
    /// deleting an organization removes its members, teams, invitations and
    /// custom roles, clears it as any session's active organization, and drops
    /// it from directory users. Returns the users whose directory organization
    /// was cleared, for the relationship audit.
    pub(super) async fn unified_delete(
        &mut self,
        kind: DirectoryKind,
        id: &str,
    ) -> BlueprintResult<(bool, Vec<String>)> {
        self.enter_auth().await?;
        let result = if kind == DirectoryKind::User {
            let affected = sqlx::query("DELETE FROM fl_iam_users WHERE tenant_id=$1 AND id=$2")
                .bind(AUTH_NAMESPACE)
                .bind(id)
                .execute(&mut *self.tx)
                .await
                .map_err(db_error)?
                .rows_affected();
            (affected != 0, Vec::new())
        } else {
            let affected =
                sqlx::query("DELETE FROM fl_iam_organizations WHERE tenant_id=$1 AND id=$2")
                    .bind(AUTH_NAMESPACE)
                    .bind(id)
                    .execute(&mut *self.tx)
                    .await
                    .map_err(db_error)?
                    .rows_affected();
            sqlx::query("UPDATE fl_iam_sessions SET active_organization_id=NULL,active_team_id=NULL WHERE tenant_id=$1 AND active_organization_id=$2")
                .bind(AUTH_NAMESPACE)
                .bind(id)
                .execute(&mut *self.tx)
                .await
                .map_err(db_error)?;
            let changed: Vec<String> = sqlx::query_scalar(
                "UPDATE fl_iam_users SET directory_fields=directory_fields-'organization' \
                 WHERE tenant_id=$1 AND directory_fields->>'organization'=$2 RETURNING id",
            )
            .bind(AUTH_NAMESPACE)
            .bind(id)
            .fetch_all(&mut *self.tx)
            .await
            .map_err(db_error)?;
            (affected != 0, changed)
        };
        self.leave_auth().await?;
        Ok(result)
    }

    /// Drops a deleted directory role from the shared users' role ids.
    pub(super) async fn unified_remove_role(&mut self, role: &str) -> BlueprintResult<Vec<String>> {
        self.enter_auth().await?;
        let changed: Vec<String> = sqlx::query_scalar(
            "UPDATE fl_iam_users SET directory_fields=jsonb_set(directory_fields,'{roles}',(directory_fields->'roles')-$2::text) \
             WHERE tenant_id=$1 AND directory_fields @> jsonb_build_object('roles',jsonb_build_array($2::text)) RETURNING id",
        )
        .bind(AUTH_NAMESPACE)
        .bind(role)
        .fetch_all(&mut *self.tx)
        .await
        .map_err(db_error)?;
        self.leave_auth().await?;
        Ok(changed)
    }

    /// Whether `id` exists as a directory user, wherever it is stored.
    pub(super) async fn user_exists(&mut self, id: &str) -> BlueprintResult<bool> {
        if self.unified {
            self.enter_auth().await?;
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM fl_iam_users WHERE tenant_id=$1 AND id=$2)",
            )
            .bind(AUTH_NAMESPACE)
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db_error)?;
            self.leave_auth().await?;
            return Ok(exists);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM fl_iam_directory WHERE tenant_id=$1 AND kind='user' AND id=$2)")
            .bind(self.store.tenant.id())
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map_err(db_error)
    }

    /// Identity links pin their directory user (formerly a foreign key). A
    /// role that may not read the links (granted only the directory tables)
    /// cannot have made any.
    pub(super) async fn refuse_linked_user(&mut self, id: &str) -> BlueprintResult<()> {
        // Privileges are checked for every table a statement names, so the
        // check and the lookup are separate statements.
        let readable: bool = sqlx::query_scalar(
            "SELECT has_table_privilege('fl_iam_directory_identities','SELECT')",
        )
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db_error)?;
        if !readable {
            return Ok(());
        }
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM fl_iam_directory_identities WHERE tenant_id=$1 AND directory_user_id=$2)",
        )
        .bind(self.store.tenant.id())
        .bind(id)
        .fetch_one(&mut *self.tx)
        .await
        .map_err(db_error)?;
        if linked { Err(conflict()) } else { Ok(()) }
    }
}

/// Better Auth's `name` for a directory user: first and last name.
pub(crate) fn display_name(first: &str, last: &str) -> String {
    format!("{} {}", first.trim(), last.trim())
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests;
