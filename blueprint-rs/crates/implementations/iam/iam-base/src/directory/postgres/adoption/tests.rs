use super::*;

fn snapshot() -> Snapshot {
    Snapshot {
        organizations: vec![
            json!({"id": "org-a", "name": "Acme", "domain": "acme.test", "subscription": "s1", "status": "active", "providerFields": null}),
            json!({"id": "org-b", "name": "Acme", "domain": "b.test", "subscription": "s2", "status": "active", "providerFields": null}),
        ],
        users: vec![
            json!({"id": "seed-admin", "email": "admin@example.com", "firstName": "Admin", "lastName": "User", "organization": "org-a", "roles": ["r-admin"]}),
            json!({"id": "u-ed", "email": "Ed@Example.com", "firstName": "Ed", "lastName": "E", "organization": "org-a", "roles": ["r-editor", "r-billing", "r-viewer"]}),
            json!({"id": "u-none", "email": "none@example.com", "firstName": "N", "lastName": "O", "organization": "org-b", "roles": []}),
            json!({"id": "u-loose", "email": "loose@example.com", "firstName": "L", "lastName": "L", "roles": ["r-admin"]}),
            json!({"id": "u-ghost", "email": "ghost@example.com", "firstName": "G", "lastName": "G", "organization": "org-gone", "roles": []}),
        ],
        roles: vec![
            json!({"id": "r-admin", "name": "admin", "permissions": ["p-read", "p-write"]}),
            json!({"id": "r-editor", "name": "Editor", "permissions": ["p-read", "p-write"]}),
            json!({"id": "r-viewer", "name": "viewer", "permissions": ["p-read"]}),
            json!({"id": "r-billing", "name": "billing", "permissions": ["p-read", "p-invoices"]}),
        ],
        permissions: vec![
            json!({"id": "p-read", "slug": "platform:read"}),
            json!({"id": "p-write", "slug": "platform:write"}),
            json!({"id": "p-invoices", "slug": "invoices:read"}),
        ],
        logins: vec![
            LoginUser {
                id: "seed-admin".into(),
                email: "admin@example.com".into(),
                display_name: Some("Administrator".into()),
                disabled: false,
                password_hash: Some("$argon2id$v=19$hash".into()),
            },
            LoginUser {
                id: "login-only".into(),
                email: "Login@Example.com".into(),
                display_name: Some("Login Only".into()),
                disabled: false,
                password_hash: Some("$argon2id$v=19$other".into()),
            },
            LoginUser {
                id: "disabled".into(),
                email: "off@example.com".into(),
                display_name: None,
                disabled: true,
                password_hash: Some("$argon2id$v=19$off".into()),
            },
        ],
        login_organizations: vec![LoginOrganization {
            id: "legacy-org".into(),
            name: "Legacy".into(),
            slug: "legacy".into(),
        }],
        ..Snapshot::default()
    }
}

#[test]
fn member_roles_keep_built_ins_first_and_default_to_viewer() {
    let names = |values: &[&str]| {
        values
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(member_role(&names(&[])), "viewer");
    assert_eq!(member_role(&names(&["viewer", "ADMIN"])), "admin,viewer");
    assert_eq!(member_role(&names(&["Owner", "owner"])), "owner");
    assert_eq!(
        member_role(&names(&["zeta", "editor", "a,b"])),
        "editor,a-b,zeta"
    );
    let (permission, dropped) =
        custom_role_permission(&names(&["platform:write", "platform:read", "x:y"]));
    assert_eq!(
        permission,
        json!({"platform": ["platform:read", "platform:write"]})
    );
    assert_eq!(dropped, names(&["x:y"]));
    assert_eq!(custom_role_permission(&[]).0, json!({}));
}

#[test]
fn adoption_plan_moves_everyone_and_maps_memberships() {
    let plan = plan("tenant-1", &snapshot()).unwrap();
    let ids: Vec<&str> = plan
        .users
        .iter()
        .map(|user| user.columns.id.as_str())
        .collect();
    // Every directory user and every enabled login user; nobody twice.
    assert_eq!(
        ids,
        vec![
            "seed-admin",
            "u-none",
            "u-loose",
            "u-ghost",
            "u-ed",
            "login-only"
        ]
    );
    let admin = &plan.users[0];
    assert_eq!(admin.credential.as_deref(), Some("$argon2id$v=19$hash"));
    assert_eq!(admin.columns.first_name, "Admin");
    let login_only = plan
        .users
        .iter()
        .find(|user| user.columns.id == "login-only")
        .unwrap();
    assert_eq!(login_only.columns.email, "login@example.com");
    assert_eq!(login_only.columns.first_name, "Login Only");
    assert!(login_only.credential.is_some());
    assert!(plan.users.iter().all(|user| user.columns.id != "disabled"));
    assert_eq!(plan.report.credentials, 2);

    // Two organizations named Acme get distinct slugs; the login one keeps its own.
    let slugs: Vec<(&str, &str)> = plan
        .organizations
        .iter()
        .map(|org| (org.columns.id.as_str(), org.slug.as_str()))
        .collect();
    assert_eq!(
        slugs,
        vec![
            ("org-a", "acme"),
            ("org-b", "acme-orgb"),
            ("legacy-org", "legacy")
        ]
    );

    let member = |user: &str| {
        plan.members
            .iter()
            .find(|member| member.user_id == user)
            .map(|member| (member.organization_id.as_str(), member.role.as_str()))
    };
    assert_eq!(member("seed-admin"), Some(("org-a", "admin")));
    assert_eq!(member("u-ed"), Some(("org-a", "editor,viewer,billing")));
    assert_eq!(member("u-none"), Some(("org-b", "viewer")));
    assert_eq!(member("u-loose"), None);
    assert_eq!(member("u-ghost"), None);
    assert_eq!(
        plan.roles,
        vec![PlannedRole {
            organization_id: "org-a".into(),
            role: "billing".into(),
            permission: json!({"platform": ["platform:read"]}),
        }]
    );
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("invoices:read"))
    );
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("org-gone"))
    );
    assert!(
        plan.report
            .notes
            .iter()
            .any(|note| note.contains("disabled"))
    );
    assert_eq!(plan.report.users, 6);
    assert_eq!(plan.report.members, 3);
}

#[test]
fn existing_auth_users_absorb_directory_users_with_their_email() {
    let mut snapshot = snapshot();
    snapshot
        .auth_emails
        .insert("none@example.com".into(), "auth-1".into());
    snapshot.auth_user_ids.insert("auth-1".into());
    snapshot.auth_slugs.insert("acme".into());
    let plan = plan("tenant-1", &snapshot).unwrap();
    assert!(plan.users.iter().all(|user| user.columns.id != "u-none"));
    assert_eq!(plan.merges[0].0, "u-none");
    assert_eq!(plan.merges[0].1, "auth-1");
    assert!(plan.members.iter().any(|member| member.user_id == "auth-1"));
    assert_eq!(plan.organizations[0].slug, "acme-orga");
}

#[test]
fn case_only_duplicates_keep_their_spelling() {
    let snapshot = Snapshot {
        users: vec![
            json!({"id": "upper", "email": "Same@Example.com", "firstName": "U", "lastName": "U", "roles": []}),
            json!({"id": "lower", "email": "same@example.com", "firstName": "L", "lastName": "L", "roles": []}),
        ],
        ..Snapshot::default()
    };
    let plan = plan("t", &snapshot).unwrap();
    let emails: Vec<(&str, &str)> = plan
        .users
        .iter()
        .map(|user| (user.columns.id.as_str(), user.columns.email.as_str()))
        .collect();
    assert_eq!(
        emails,
        vec![("lower", "same@example.com"), ("upper", "Same@Example.com")]
    );
}
