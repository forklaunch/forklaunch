//! One set of users and organizations (contract section 10.1), end to end on
//! PostgreSQL: a directory and login users written by the pre-auth service are
//! adopted, then the directory API and `/api/auth` read and write the same rows.
use super::{Auth, AuthConfig};
use crate::directory::postgres::PostgresDirectoryStore;
use crate::directory::service::BaseIamDirectory;
use crate::postgres::PostgresIamService;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use forklaunch_core::domain::AuditContext;
use forklaunch_core::persistence::{TenantContext, encryption::FieldEncryptor};
use forklaunch_iam_interface::User;
use forklaunch_iam_interface::services::{OrganizationService, RoleService, UserService};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8000";

fn dto<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

async fn call(
    router: &axum::Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Option<String>, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, ORIGIN);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("better-auth.session_token="))
        .map(|value| value.split(';').next().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cookie, body)
}

#[tokio::test]
#[ignore = "requires FORKLAUNCH_TEST_POSTGRES_URL"]
#[allow(clippy::too_many_lines)]
async fn directory_adoption_makes_one_set_of_users_and_organizations() {
    let url = std::env::var("FORKLAUNCH_TEST_POSTGRES_URL").unwrap();
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let database = format!("fl_adopt_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .unwrap();
    let mut database_url = url::Url::parse(&url).unwrap();
    database_url.set_path(&database);
    let owner = PgPoolOptions::new()
        .max_connections(2)
        .connect(database_url.as_str())
        .await
        .unwrap();
    PostgresIamService::migrate(&owner).await.unwrap();
    let role = format!("fl_adopt_{}", uuid::Uuid::new_v4().simple());
    for statement in [
        format!("CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS"),
        format!("GRANT USAGE ON SCHEMA public TO {role}"),
        format!("GRANT SELECT,INSERT,UPDATE,DELETE ON ALL TABLES IN SCHEMA public TO {role}"),
        format!("GRANT USAGE,SELECT ON ALL SEQUENCES IN SCHEMA public TO {role}"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&owner)
            .await
            .unwrap();
    }
    let set_role = format!("SET ROLE {role}");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |connection, _| {
            let set_role = set_role.clone();
            Box::pin(async move {
                sqlx::query(sqlx::AssertSqlSafe(set_role))
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(database_url.as_str())
        .await
        .unwrap();
    let tenant = TenantContext::new("app-dev-1").unwrap();
    let encryptor = Arc::new(FieldEncryptor::new("adoption-fixture-key").unwrap());

    // ---- before auth: a login user (iam --seed) and an encrypted directory.
    PostgresIamService::new(pool.clone(), tenant.clone())
        .await
        .unwrap()
        .with_encryptor(encryptor.clone())
        .create_user(
            User::new("login-admin", "Admin@Example.com").with_display_name("Admin"),
            "correct horse battery".to_owned(),
        )
        .await
        .unwrap();
    let store = PostgresDirectoryStore::new(
        pool.clone(),
        tenant.clone(),
        encryptor.clone(),
        AuditContext::actor("operator", "adoption-fixture"),
    )
    .await
    .unwrap();
    let directory = BaseIamDirectory::new(Arc::new(store.clone()));
    let admin_role = directory
        .create_role(dto(json!({"name": "admin", "permissionIds": []})))
        .await
        .unwrap();
    let organization = directory
        .create_organization(dto(json!({"name": "Default organization", "domain": "example.com", "subscription": "seed-subscription"})))
        .await
        .unwrap();
    let directory_admin = directory
        .create_user(dto(json!({"email": "admin@example.com", "password": "ignored", "firstName": "Admin", "lastName": "User", "organization": organization.id, "roles": [admin_role.id]})))
        .await
        .unwrap();
    let member = directory
        .create_user(dto(json!({"email": "member@example.com", "password": "ignored", "firstName": "Mem", "lastName": "Ber", "organization": organization.id, "roles": []})))
        .await
        .unwrap();
    let legacy_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fl_iam_directory WHERE tenant_id=$1 AND kind IN ('user','organization')",
    )
    .bind(tenant.id())
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(legacy_rows, 3);

    // ---- adoption.
    let auth = Auth::new(
        pool.clone(),
        encryptor.clone(),
        AuthConfig {
            issuer: ORIGIN.to_owned(),
            base_path: "/api/auth".to_owned(),
            secret: "adoption-fixture-secret-0123456789abcdef".to_owned(),
            trusted_origins: vec![ORIGIN.to_owned()],
            production: false,
            google: None,
            email: None,
            hooks_token: None,
            extra_jwks: Vec::new(),
        },
    )
    .await
    .unwrap();
    // A start with the wrong TENANT_ID adopts an empty directory; it gives way
    // to the real tenant's adoption below.
    let wrong = TenantContext::new("wrong-tenant").unwrap();
    let empty = auth.adopt_directory(&wrong).await.unwrap().unwrap();
    assert!(empty.moved_nothing(), "{empty:?}");
    let report = auth.adopt_directory(&tenant).await.unwrap().unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("wrong-tenant")),
        "{report:?}"
    );
    assert_eq!(
        (
            report.users,
            report.organizations,
            report.members,
            report.credentials
        ),
        (2, 1, 2, 1),
        "{report:?}"
    );
    assert!(auth.adopt_directory(&tenant).await.unwrap().is_none());
    let other = TenantContext::new("another-tenant").unwrap();
    assert!(auth.adopt_directory(&other).await.is_err());

    let legacy_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fl_iam_directory WHERE tenant_id=$1 AND kind IN ('user','organization')",
    )
    .bind(tenant.id())
    .fetch_one(&owner)
    .await
    .unwrap();
    assert_eq!(legacy_rows, 0, "adopted records leave fl_iam_directory");

    // ---- the directory reads the adopted rows; ids and relationships kept.
    let directory = BaseIamDirectory::new(Arc::new(store.clone()));
    let admin_dto = directory.get_user(&directory_admin.id).await.unwrap();
    assert_eq!(
        admin_dto.organization.as_deref(),
        Some(organization.id.as_str())
    );
    assert_eq!(admin_dto.roles[0].name, "admin");
    let organization_dto = directory.get_organization(&organization.id).await.unwrap();
    assert_eq!(organization_dto.users.len(), 2);
    assert_eq!(organization_dto.subscription, "seed-subscription");

    // ---- the login password signs in through /api/auth; memberships mapped.
    let router = auth.router();
    let (status, cookie, body) = call(
        &router,
        "POST",
        "/sign-in/email",
        None,
        Some(json!({"email": "admin@example.com", "password": "correct horse battery"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["id"], directory_admin.id.as_str());
    let cookie = cookie.unwrap();
    let (status, _, orgs) = call(&router, "GET", "/organization/list", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(orgs[0]["id"], organization.id.as_str());
    assert_eq!(orgs[0]["slug"], "default-organization");
    let (_, _, members) = call(
        &router,
        "GET",
        &format!(
            "/organization/list-members?organizationId={}",
            organization.id
        ),
        Some(&cookie),
        None,
    )
    .await;
    let roles: std::collections::BTreeMap<String, String> = members["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| {
            (
                member["userId"].as_str().unwrap().to_owned(),
                member["role"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(roles[&directory_admin.id], "admin");
    assert_eq!(roles[&member.id], "viewer");

    // ---- an organization created through /api/auth is a directory organization.
    let (status, _, created) = call(
        &router,
        "POST",
        "/organization/create",
        Some(&cookie),
        Some(json!({"name": "Made in auth", "slug": "made-in-auth"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created_id = created["id"].as_str().unwrap().to_owned();
    let seen = directory.get_organization(&created_id).await.unwrap();
    assert_eq!(seen.name, "Made in auth");
    assert_eq!(seen.domain, "");

    // ---- and the other way round: directory organizations and users are auth's.
    let from_directory = directory
        .create_organization(dto(
            json!({"name": "Made in directory", "domain": "dir.test", "subscription": "free"}),
        ))
        .await
        .unwrap();
    let (status, _, taken) = call(
        &router,
        "POST",
        "/organization/check-slug",
        Some(&cookie),
        Some(json!({"slug": "made-in-directory"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{taken}");
    let new_user = directory
        .create_user(dto(json!({"email": "New@Example.com", "password": "ignored", "firstName": "New", "lastName": "User", "roles": []})))
        .await
        .unwrap();
    assert_eq!(new_user.email, "new@example.com");
    let (status, _, duplicate) = call(
        &router,
        "POST",
        "/sign-up/email",
        None,
        Some(json!({"email": "new@example.com", "password": "another password 1", "name": "Dup", "firstName": "D", "lastName": "U"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{duplicate}");
    let (status, _, signed_up) = call(
        &router,
        "POST",
        "/sign-up/email",
        None,
        Some(json!({"email": "fresh@example.com", "password": "another password 1", "name": "Fresh", "firstName": "F", "lastName": "R"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{signed_up}");
    let fresh = directory
        .get_user(signed_up["user"]["id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(fresh.roles.is_empty() && fresh.organization.is_none());

    // ---- deleting through the directory removes the auth organization.
    directory.delete_organization(&created_id).await.unwrap();
    let (_, _, orgs) = call(&router, "GET", "/organization/list", Some(&cookie), None).await;
    assert!(
        orgs.as_array()
            .unwrap()
            .iter()
            .all(|org| org["id"] != created_id.as_str())
    );
    directory
        .delete_organization(&from_directory.id)
        .await
        .unwrap();

    pool.close().await;
    owner.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE {role}")))
        .execute(&admin)
        .await
        .unwrap();
}
