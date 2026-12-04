//! The auth service adopts a directory tenant (plan/IAM-BASE-FIPS-AUTH.md
//! section 10.1): directory organizations become auth organizations, directory
//! users and login users become auth users, and each directory user's
//! organization and roles become one `member` row. It runs once, in one
//! transaction, under the directory's write lock; afterwards the directory
//! reads and writes users and organizations in the auth tables (`unified.rs`).
//!
//! Nothing is lost: every adopted record is inserted before its directory row
//! is removed, and the transaction rolls back if any insert is refused.
use super::unified::{
    AUTH_NAMESPACE, OrganizationColumns, UserColumns, display_name, organization_columns,
    slug_candidates, user_columns,
};
use super::{PostgresDirectoryStore, db_error};
use crate::directory::{DirectoryKind, record_id, storage_error};
use forklaunch_core::domain::{AuditContext, BlueprintError, BlueprintResult};
use forklaunch_core::persistence::{
    TenantContext,
    encryption::{FieldEncryptor, is_encrypted_ciphertext},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Better Auth built-in roles (contract section 8.2), strongest first.
pub(crate) const BUILT_IN_ROLES: [&str; 5] = ["owner", "admin", "editor", "system", "viewer"];
/// The role of a directory user that belongs to an organization but holds no
/// directory role: read access, as the seeded `viewer` role.
pub(crate) const DEFAULT_MEMBER_ROLE: &str = "viewer";

/// What an adoption moved, stored with the adoption record and printed by the
/// service on the start that performed it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AdoptionReport {
    pub directory_tenant: String,
    /// Directory and login organizations now in `fl_iam_organizations`.
    pub organizations: usize,
    /// Directory and login users now in `fl_iam_users` (merged users count once).
    pub users: usize,
    /// Login passwords carried over (they sign in unchanged; section 7 rehash).
    pub credentials: usize,
    /// `member` rows made from directory organizations and roles.
    pub members: usize,
    /// Per-organization roles made from custom directory roles.
    pub custom_roles: usize,
    /// Anything a person may want to look at: merges, kept mixed-case emails,
    /// skipped disabled logins, dropped non-platform permissions.
    pub notes: Vec<String>,
}

impl AdoptionReport {
    /// No user or organization was moved, so nothing depends on this adoption.
    #[must_use]
    pub const fn moved_nothing(&self) -> bool {
        self.users == 0 && self.organizations == 0
    }
}

/// A login user of the directory tenant (`PostgresIamService`, `iam --seed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoginUser {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub disabled: bool,
    /// The decrypted password hash, if any.
    pub password_hash: Option<String>,
}

/// A login organization of the directory tenant (`PostgresIamService`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoginOrganization {
    pub id: String,
    pub name: String,
    pub slug: String,
}

/// Everything adoption reads, decrypted.
#[derive(Debug, Clone, Default)]
pub(crate) struct Snapshot {
    pub organizations: Vec<Value>,
    pub users: Vec<Value>,
    pub roles: Vec<Value>,
    pub permissions: Vec<Value>,
    pub logins: Vec<LoginUser>,
    pub login_organizations: Vec<LoginOrganization>,
    /// Existing auth users: lowercase email → id.
    pub auth_emails: BTreeMap<String, String>,
    pub auth_user_ids: BTreeSet<String>,
    pub auth_organization_ids: BTreeSet<String>,
    pub auth_slugs: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlannedUser {
    pub columns: UserColumns,
    pub credential: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlannedOrganization {
    pub columns: OrganizationColumns,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedMember {
    pub organization_id: String,
    pub user_id: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlannedRole {
    pub organization_id: String,
    pub role: String,
    pub permission: Value,
}

/// (directory or login id, existing auth user id, directory fields, password).
pub(crate) type Merge = (String, String, Option<Json<Value>>, Option<String>);

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Plan {
    pub users: Vec<PlannedUser>,
    /// Directory users whose email already belongs to an auth user: their
    /// directory fields (and the login password, when the auth user has none)
    /// go onto that auth user. (directory id, auth user id, directory fields).
    pub merges: Vec<Merge>,
    pub organizations: Vec<PlannedOrganization>,
    pub members: Vec<PlannedMember>,
    pub roles: Vec<PlannedRole>,
    pub report: AdoptionReport,
}

/// The `member.role` for a directory user holding roles named `names`:
/// built-in names (any case) as Better Auth spells them, other names as they
/// are (commas, the separator, become hyphens), without duplicates, built-in
/// roles first from strongest; `viewer` when there are none.
#[must_use]
pub(crate) fn member_role(names: &[String]) -> String {
    let mut built_in = Vec::new();
    let mut custom = BTreeSet::new();
    for name in names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(role) = BUILT_IN_ROLES
            .iter()
            .find(|role| role.eq_ignore_ascii_case(trimmed))
        {
            if !built_in.contains(role) {
                built_in.push(*role);
            }
        } else {
            custom.insert(custom_role_name(trimmed));
        }
    }
    built_in.sort_by_key(|role| BUILT_IN_ROLES.iter().position(|known| known == role));
    let mut roles: Vec<String> = built_in.into_iter().map(str::to_owned).collect();
    roles.extend(custom);
    if roles.is_empty() {
        DEFAULT_MEMBER_ROLE.to_owned()
    } else {
        roles.join(",")
    }
}

fn custom_role_name(name: &str) -> String {
    name.trim().replace(',', "-")
}

/// A custom role's Better Auth permission object: the `platform` actions its
/// directory permission slugs grant. Other slugs have no resource in the
/// statement (section 8.2) and are reported.
pub(crate) fn custom_role_permission(slugs: &[String]) -> (Value, Vec<String>) {
    let mut actions = Vec::new();
    let mut dropped = Vec::new();
    for slug in slugs {
        if matches!(slug.as_str(), "platform:read" | "platform:write") {
            if !actions.contains(slug) {
                actions.push(slug.clone());
            }
        } else {
            dropped.push(slug.clone());
        }
    }
    actions.sort();
    let permission = if actions.is_empty() {
        json!({})
    } else {
        json!({ "platform": actions })
    };
    (permission, dropped)
}

fn string_ids(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Decides what to write. Pure, so the rules are unit tested.
#[allow(clippy::too_many_lines)]
pub(crate) fn plan(directory_tenant: &str, snapshot: &Snapshot) -> BlueprintResult<Plan> {
    let mut plan = Plan {
        report: AdoptionReport {
            directory_tenant: directory_tenant.to_owned(),
            ..AdoptionReport::default()
        },
        ..Plan::default()
    };
    let notes = &mut plan.report.notes;

    // ---- users: directory users first, already-lowercase emails first, so a
    // mixed-case duplicate is the one that keeps its spelling.
    let mut directory_users: Vec<&Value> = snapshot.users.iter().collect();
    directory_users.sort_by_key(|row| {
        let email = row.get("email").and_then(Value::as_str).unwrap_or_default();
        email.trim() != email.trim().to_lowercase()
    });
    let mut emails = snapshot.auth_emails.clone();
    // directory user id → auth user id (itself, or the auth user it merged into)
    let mut user_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut users: Vec<PlannedUser> = Vec::new();
    for row in directory_users {
        let mut columns = user_columns(row)?;
        if snapshot.auth_user_ids.contains(&columns.id) {
            notes.push(format!(
                "directory user {} already exists in auth; its auth row was kept",
                columns.id
            ));
            user_ids.insert(columns.id.clone(), columns.id.clone());
            continue;
        }
        if let Some(existing) = emails.get(&columns.email).cloned() {
            if snapshot.auth_emails.get(&columns.email) == Some(&existing) {
                // Someone already signed up through /api/auth with this email.
                notes.push(format!(
                    "directory user {} merged into auth user {existing} (same email)",
                    columns.id
                ));
                plan.merges.push((
                    columns.id.clone(),
                    existing.clone(),
                    columns.directory_fields.clone(),
                    None,
                ));
                user_ids.insert(columns.id.clone(), existing);
                continue;
            }
            // Two directory users differ only in case: keep this one's spelling.
            let original = row
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            notes.push(format!(
                "directory user {} keeps its mixed-case email; auth sign-in for that address finds user {existing}",
                columns.id
            ));
            columns.email = original;
        }
        emails.insert(columns.email.clone(), columns.id.clone());
        user_ids.insert(columns.id.clone(), columns.id.clone());
        users.push(PlannedUser {
            columns,
            credential: None,
        });
    }

    // ---- login users: same id, else same email, else a new auth user.
    for login in &snapshot.logins {
        let email = login.email.trim().to_lowercase();
        let credential = if login.disabled {
            None
        } else {
            login.password_hash.clone()
        };
        if login.disabled && login.password_hash.is_some() {
            notes.push(format!(
                "login user {} is disabled; its password was not carried over",
                login.id
            ));
        }
        let target = users
            .iter()
            .position(|user| user.columns.id == login.id)
            .or_else(|| users.iter().position(|user| user.columns.email == email));
        if let Some(index) = target {
            let user = &mut users[index];
            if user.columns.id != login.id {
                notes.push(format!(
                    "login user {} merged into directory user {} (same email)",
                    login.id, user.columns.id
                ));
            }
            if user.credential.is_none() {
                user.credential = credential;
            }
            continue;
        }
        if let Some(existing) = snapshot
            .auth_emails
            .get(&email)
            .cloned()
            .or_else(|| snapshot.auth_user_ids.get(&login.id).cloned())
        {
            notes.push(format!(
                "login user {} matches existing auth user {existing}; an existing auth password is kept",
                login.id
            ));
            if let Some(merge) = plan
                .merges
                .iter_mut()
                .find(|(_, auth_id, _, _)| auth_id == &existing)
            {
                merge.3 = merge.3.take().or(credential);
            } else {
                plan.merges
                    .push((login.id.clone(), existing, None, credential));
            }
            continue;
        }
        if login.disabled {
            notes.push(format!(
                "login user {} is disabled and has no directory user; it was not adopted",
                login.id
            ));
            continue;
        }
        let name = login
            .display_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_default();
        let now = chrono::Utc::now();
        emails.insert(email.clone(), login.id.clone());
        users.push(PlannedUser {
            columns: UserColumns {
                id: login.id.clone(),
                email,
                first_name: name.trim().to_owned(),
                last_name: String::new(),
                phone_number: None,
                subscription: None,
                provider_fields: None,
                created_at: now,
                updated_at: now,
                directory_fields: Some(Json(json!({ "roles": [] }))),
            },
            credential,
        });
    }

    // ---- organizations: directory organizations, then login organizations
    // (whose slug is kept when it is free).
    let login_slugs: BTreeMap<&str, &LoginOrganization> = snapshot
        .login_organizations
        .iter()
        .map(|organization| (organization.id.as_str(), organization))
        .collect();
    let mut slugs = snapshot.auth_slugs.clone();
    let mut organizations: Vec<PlannedOrganization> = Vec::new();
    let mut pick_slug = |preferred: Option<&str>, name: &str, id: &str| -> String {
        let mut candidates: Vec<String> = preferred.map(str::to_owned).into_iter().collect();
        candidates.extend(slug_candidates(name, id));
        let slug = candidates
            .into_iter()
            .find(|candidate| !slugs.contains(candidate))
            .unwrap_or_else(|| {
                format!(
                    "{}-{}",
                    slug_candidates(name, id)[0],
                    uuid::Uuid::new_v4().simple()
                )
            });
        slugs.insert(slug.clone());
        slug
    };
    for row in &snapshot.organizations {
        let columns = organization_columns(row)?;
        if snapshot.auth_organization_ids.contains(&columns.id) {
            notes.push(format!(
                "directory organization {} already exists in auth; its auth row was kept",
                columns.id
            ));
            continue;
        }
        let preferred = login_slugs
            .get(columns.id.as_str())
            .map(|login| login.slug.as_str());
        let slug = pick_slug(preferred, &columns.name, &columns.id);
        organizations.push(PlannedOrganization { columns, slug });
    }
    for login in &snapshot.login_organizations {
        if organizations
            .iter()
            .any(|organization| organization.columns.id == login.id)
            || snapshot.auth_organization_ids.contains(&login.id)
        {
            continue;
        }
        let now = chrono::Utc::now();
        let slug = pick_slug(Some(&login.slug), &login.name, &login.id);
        organizations.push(PlannedOrganization {
            columns: OrganizationColumns {
                id: login.id.clone(),
                name: login.name.clone(),
                domain: None,
                subscription: "free".to_owned(),
                status: "active".to_owned(),
                logo_url: None,
                provider_fields: None,
                created_at: now,
                updated_at: now,
                directory_fields: None,
            },
            slug,
        });
    }

    // ---- memberships: a directory user's organization and roles.
    let role_names: BTreeMap<String, String> = snapshot
        .roles
        .iter()
        .filter_map(|role| {
            Some((
                record_id(role).ok()?.to_owned(),
                role.get("name")?.as_str()?.to_owned(),
            ))
        })
        .collect();
    let permission_slugs: BTreeMap<String, String> = snapshot
        .permissions
        .iter()
        .filter_map(|permission| {
            Some((
                record_id(permission).ok()?.to_owned(),
                permission.get("slug")?.as_str()?.to_owned(),
            ))
        })
        .collect();
    let role_permissions: BTreeMap<String, Vec<String>> = snapshot
        .roles
        .iter()
        .filter_map(|role| {
            let name = role.get("name")?.as_str()?.to_owned();
            let slugs = string_ids(role.get("permissions"))
                .iter()
                .filter_map(|id| permission_slugs.get(id).cloned())
                .collect();
            Some((name, slugs))
        })
        .collect();
    let known_organizations: BTreeSet<&str> = organizations
        .iter()
        .map(|organization| organization.columns.id.as_str())
        .chain(snapshot.auth_organization_ids.iter().map(String::as_str))
        .collect();
    let mut members = Vec::new();
    let mut roles: Vec<PlannedRole> = Vec::new();
    let mut dropped_reported = BTreeSet::new();
    for row in &snapshot.users {
        let Some(organization) = row.get("organization").and_then(Value::as_str) else {
            continue;
        };
        let directory_id = record_id(row)?;
        if !known_organizations.contains(organization) {
            notes.push(format!(
                "directory user {directory_id} names organization {organization}, which does not exist; no membership"
            ));
            continue;
        }
        let Some(user_id) = user_ids.get(directory_id) else {
            continue;
        };
        let names: Vec<String> = string_ids(row.get("roles"))
            .iter()
            .filter_map(|id| role_names.get(id).cloned())
            .collect();
        let role = member_role(&names);
        for name in &names {
            let custom = custom_role_name(name);
            if BUILT_IN_ROLES
                .iter()
                .any(|role| role.eq_ignore_ascii_case(name.trim()))
                || name.trim().is_empty()
                || roles.iter().any(|planned| {
                    planned.organization_id == organization && planned.role == custom
                })
            {
                continue;
            }
            let (permission, dropped) =
                custom_role_permission(role_permissions.get(name).map_or(&[][..], Vec::as_slice));
            if !dropped.is_empty() && dropped_reported.insert(name.clone()) {
                notes.push(format!(
                    "directory role {name} became a per-organization role; permissions without a platform action were dropped: {}",
                    dropped.join(", ")
                ));
            }
            roles.push(PlannedRole {
                organization_id: organization.to_owned(),
                role: custom,
                permission,
            });
        }
        members.push(PlannedMember {
            organization_id: organization.to_owned(),
            user_id: user_id.clone(),
            role,
        });
    }

    plan.report.users = users.len() + plan.merges.len();
    plan.report.credentials = users
        .iter()
        .filter(|user| user.credential.is_some())
        .count()
        + plan.merges.iter().filter(|merge| merge.3.is_some()).count();
    plan.report.organizations = organizations.len();
    plan.report.members = members.len();
    plan.report.custom_roles = roles.len();
    plan.users = users;
    plan.organizations = organizations;
    plan.members = members;
    plan.roles = roles;
    Ok(plan)
}

fn adoption_error(message: &str) -> BlueprintError {
    BlueprintError::new("iam_auth_adoption_failed", message)
}

async fn set_tenant(tx: &mut Transaction<'_, Postgres>, tenant: &str) -> BlueprintResult<()> {
    sqlx::query("SELECT set_config('forklaunch.tenant_id', $1, true)")
        .bind(tenant)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(())
}

impl PostgresDirectoryStore {
    /// Makes this directory tenant's users and organizations the auth
    /// service's (contract section 10.1). Idempotent: returns `None` when this
    /// tenant was adopted before. Call it with the runtime role before the
    /// directory serves requests; [`crate::auth::Auth::adopt_directory`] does.
    ///
    /// # Errors
    /// Refuses when the auth namespace already adopted another directory tenant
    /// (one directory tenant per database), when a directory record cannot be
    /// decrypted, and on storage failures. Nothing is written on error.
    #[allow(clippy::too_many_lines)]
    pub async fn adopt_into_auth(
        pool: &PgPool,
        tenant: &TenantContext,
        encryptor: Arc<FieldEncryptor>,
    ) -> BlueprintResult<Option<AdoptionReport>> {
        let store = Self {
            pool: pool.clone(),
            tenant: tenant.clone(),
            encryptor,
            audit: AuditContext::system("iam-auth-adoption"),
        };
        let directory_tenant = tenant.id();
        let mut tx = pool.begin().await.map_err(db_error)?;
        // One lock per database: there is one auth namespace to adopt into.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind("forklaunch:iam-auth-directory-adoption")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;

        // ---- already adopted?
        set_tenant(&mut tx, AUTH_NAMESPACE).await?;
        let adopted: Option<(String, Json<AdoptionReport>)> = sqlx::query_as(
            "SELECT directory_tenant,report FROM fl_iam_auth_directory WHERE tenant_id=$1",
        )
        .bind(AUTH_NAMESPACE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        // An earlier adoption that moved nothing (a start with the wrong
        // TENANT_ID, or before anything existed) gives way to this tenant's;
        // one that moved users or organizations is final.
        let replaced = match adopted {
            Some((existing, _)) if existing == directory_tenant => return Ok(None),
            Some((existing, Json(report))) if report.moved_nothing() => Some(existing),
            Some(_) => {
                return Err(adoption_error(
                    "The auth service already adopted another directory tenant; one directory tenant per database",
                ));
            }
            None => None,
        };
        let mut snapshot = Snapshot::default();
        let auth_users: Vec<(String, String)> =
            sqlx::query_as("SELECT id,email FROM fl_iam_users WHERE tenant_id=$1")
                .bind(AUTH_NAMESPACE)
                .fetch_all(&mut *tx)
                .await
                .map_err(db_error)?;
        for (id, email) in auth_users {
            snapshot.auth_emails.insert(email, id.clone());
            snapshot.auth_user_ids.insert(id);
        }
        let auth_organizations: Vec<(String, String)> =
            sqlx::query_as("SELECT id,slug FROM fl_iam_organizations WHERE tenant_id=$1")
                .bind(AUTH_NAMESPACE)
                .fetch_all(&mut *tx)
                .await
                .map_err(db_error)?;
        for (id, slug) in auth_organizations {
            snapshot.auth_organization_ids.insert(id);
            snapshot.auth_slugs.insert(slug);
        }

        // ---- the directory tenant: directory records and login users.
        set_tenant(&mut tx, directory_tenant).await?;
        let rows: Vec<(String, String, Value)> = sqlx::query_as(
            "SELECT kind,id,data FROM fl_iam_directory WHERE tenant_id=$1 ORDER BY sequence",
        )
        .bind(directory_tenant)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        for (kind, id, data) in rows {
            let (kind, bucket) = match kind.as_str() {
                "organization" => (DirectoryKind::Organization, &mut snapshot.organizations),
                "user" => (DirectoryKind::User, &mut snapshot.users),
                "role" => (DirectoryKind::Role, &mut snapshot.roles),
                "permission" => (DirectoryKind::Permission, &mut snapshot.permissions),
                _ => return Err(storage_error()),
            };
            bucket.push(store.decode(kind, &id, data).map_err(|_| {
                adoption_error(
                    "A directory record could not be decrypted; check ENCRYPTION_KEY and TENANT_ID",
                )
            })?);
        }
        let logins: Vec<(
            String,
            String,
            Json<forklaunch_iam_interface::User>,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT u.id,u.email,u.user_json,c.password_hash FROM fl_iam_users u \
                 LEFT JOIN fl_iam_credentials c ON c.tenant_id=u.tenant_id AND c.user_id=u.id \
                 WHERE u.tenant_id=$1 ORDER BY u.id",
        )
        .bind(directory_tenant)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        for (id, email, Json(user), hash) in logins {
            let password_hash = match hash {
                Some(stored) if is_encrypted_ciphertext(&stored) => Some(
                    store
                        .encryptor
                        .decrypt(&stored, directory_tenant)
                        .map_err(|_| {
                            adoption_error(
                                "A login password could not be decrypted; check ENCRYPTION_KEY and TENANT_ID",
                            )
                        })?,
                ),
                other => other,
            };
            snapshot.logins.push(LoginUser {
                id,
                email,
                display_name: user.display_name,
                disabled: user.disabled,
                password_hash,
            });
        }
        let login_organizations: Vec<(String, String, String, Option<Json<Value>>)> =
            sqlx::query_as(
                "SELECT id,slug,name,organization_json FROM fl_iam_organizations WHERE tenant_id=$1 ORDER BY id",
            )
            .bind(directory_tenant)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
        for (id, slug, name, json) in login_organizations {
            let name = Some(name)
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    json.and_then(|Json(value)| {
                        value.get("name").and_then(Value::as_str).map(str::to_owned)
                    })
                })
                .unwrap_or_else(|| slug.clone());
            snapshot
                .login_organizations
                .push(LoginOrganization { id, name, slug });
        }

        let mut plan = plan(directory_tenant, &snapshot)?;

        // ---- write the auth rows.
        set_tenant(&mut tx, AUTH_NAMESPACE).await?;
        for organization in &plan.organizations {
            let columns = &organization.columns;
            let inserted = sqlx::query(
                "INSERT INTO fl_iam_organizations (tenant_id,id,slug,name,logo_url,domain,subscription,status,provider_fields,created_at,updated_at,directory_fields) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&columns.id)
            .bind(&organization.slug)
            .bind(&columns.name)
            .bind(&columns.logo_url)
            .bind(&columns.domain)
            .bind(&columns.subscription)
            .bind(&columns.status)
            .bind(&columns.provider_fields)
            .bind(columns.created_at)
            .bind(columns.updated_at)
            .bind(&columns.directory_fields)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?
            .rows_affected();
            if inserted != 1 {
                return Err(adoption_error(
                    "An organization could not be adopted (id or slug taken); nothing was changed",
                ));
            }
        }
        for user in &plan.users {
            let columns = &user.columns;
            let name = display_name(&columns.first_name, &columns.last_name);
            let login = forklaunch_iam_interface::User::new(&columns.id, &columns.email)
                .with_display_name(&name);
            let inserted = sqlx::query(
                "INSERT INTO fl_iam_users (tenant_id,id,email,user_json,name,first_name,last_name,phone_number,subscription,provider_fields,created_at,updated_at,directory_fields) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) ON CONFLICT DO NOTHING",
            )
            .bind(AUTH_NAMESPACE)
            .bind(&columns.id)
            .bind(&columns.email)
            .bind(Json(&login))
            .bind(&name)
            .bind(&columns.first_name)
            .bind(&columns.last_name)
            .bind(&columns.phone_number)
            .bind(&columns.subscription)
            .bind(&columns.provider_fields)
            .bind(columns.created_at)
            .bind(columns.updated_at)
            .bind(&columns.directory_fields)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?
            .rows_affected();
            if inserted != 1 {
                return Err(adoption_error(
                    "A user could not be adopted (id or email taken); nothing was changed",
                ));
            }
            if let Some(hash) = &user.credential {
                insert_credential(&mut tx, &store, &columns.id, hash).await?;
            }
        }
        for (_, auth_id, fields, credential) in &plan.merges {
            if let Some(fields) = fields {
                sqlx::query("UPDATE fl_iam_users SET directory_fields=$3 WHERE tenant_id=$1 AND id=$2 AND directory_fields IS NULL")
                    .bind(AUTH_NAMESPACE)
                    .bind(auth_id)
                    .bind(fields)
                    .execute(&mut *tx)
                    .await
                    .map_err(db_error)?;
            }
            if let Some(hash) = credential {
                insert_credential(&mut tx, &store, auth_id, hash).await?;
            }
        }
        for role in &plan.roles {
            sqlx::query(
                "INSERT INTO fl_iam_organization_roles (tenant_id,id,organization_id,role,permission) VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            )
            .bind(AUTH_NAMESPACE)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&role.organization_id)
            .bind(&role.role)
            .bind(Json(&role.permission))
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        for member in &plan.members {
            sqlx::query(
                "INSERT INTO fl_iam_members (tenant_id,id,organization_id,user_id,role) VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
            )
            .bind(AUTH_NAMESPACE)
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&member.organization_id)
            .bind(&member.user_id)
            .bind(&member.role)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        if let Some(existing) = replaced {
            plan.report.notes.push(format!(
                "replaced the earlier adoption of directory tenant {existing}, which moved nothing"
            ));
        }
        sqlx::query(
            "INSERT INTO fl_iam_auth_directory (tenant_id,directory_tenant,report) VALUES ($1,$2,$3) \
             ON CONFLICT (tenant_id) DO UPDATE SET directory_tenant=EXCLUDED.directory_tenant, \
             adopted_at=now(), report=EXCLUDED.report",
        )
        .bind(AUTH_NAMESPACE)
        .bind(directory_tenant)
        .bind(Json(&plan.report))
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;

        // ---- the directory records now live in the auth tables.
        set_tenant(&mut tx, directory_tenant).await?;
        let moved: Vec<(String, String)> = sqlx::query_as(
            "DELETE FROM fl_iam_directory WHERE tenant_id=$1 AND kind IN ('user','organization') RETURNING kind,id",
        )
        .bind(directory_tenant)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        for (kind, id) in moved {
            sqlx::query("INSERT INTO fl_iam_directory_audit(id,tenant_id,kind,record_id,actor_id,correlation_id,operation) VALUES($1::uuid,$2,$3,$4,$5,$6,'adopt_into_auth')")
                .bind(uuid::Uuid::new_v4().to_string())
                .bind(directory_tenant)
                .bind(kind)
                .bind(id)
                .bind(&store.audit.actor_id)
                .bind(&store.audit.correlation_id)
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(Some(plan.report))
    }
}

async fn insert_credential(
    tx: &mut Transaction<'_, Postgres>,
    store: &PostgresDirectoryStore,
    user_id: &str,
    hash: &str,
) -> BlueprintResult<()> {
    let sealed = store
        .encryptor
        .encrypt(hash, AUTH_NAMESPACE)
        .map_err(|_| storage_error())?;
    sqlx::query(
        "INSERT INTO fl_iam_credentials (tenant_id,user_id,password_hash) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(AUTH_NAMESPACE)
    .bind(user_id)
    .bind(sealed)
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests;
