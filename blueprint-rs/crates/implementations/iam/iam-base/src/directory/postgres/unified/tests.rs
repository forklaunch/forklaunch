use super::*;

#[test]
fn directory_users_round_trip_through_auth_columns() {
    let row = json!({
        "id": "u1",
        "email": " Ada@Example.COM ",
        "firstName": "Ada",
        "lastName": "Lovelace",
        "phoneNumber": "+15550100",
        "organization": "o1",
        "roles": ["r1", "r2"],
        "providerFields": {"crm": 7},
        "custom": "kept",
        "createdAt": "2026-01-02T03:04:05+00:00",
        "updatedAt": "2026-01-02T03:04:05+00:00",
    });
    let columns = user_columns(&row).unwrap();
    assert_eq!(columns.email, "ada@example.com");
    assert_eq!(columns.subscription, None);
    assert_eq!(
        columns.directory_fields.as_ref().unwrap().0,
        json!({"organization": "o1", "roles": ["r1", "r2"], "custom": "kept"})
    );
    assert_eq!(
        display_name(&columns.first_name, &columns.last_name),
        "Ada Lovelace"
    );
    let back = user_record(columns);
    assert_eq!(back["email"], "ada@example.com");
    assert_eq!(back["organization"], "o1");
    assert_eq!(back["roles"], json!(["r1", "r2"]));
    assert_eq!(back["providerFields"], json!({"crm": 7}));
    assert_eq!(back["custom"], "kept");
    assert_eq!(back["createdAt"], "2026-01-02T03:04:05+00:00");
    // A user that signed up through /api/auth reads as a directory user with
    // no organization and no roles.
    let signed_up = user_record(UserColumns {
        id: "u2".into(),
        email: "b@example.com".into(),
        first_name: String::new(),
        last_name: String::new(),
        phone_number: None,
        subscription: None,
        provider_fields: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        directory_fields: None,
    });
    assert_eq!(signed_up["roles"], json!([]));
    assert!(signed_up.get("organization").is_none());
    let dto: forklaunch_iam_interface::services::UserDto =
        serde_json::from_value(signed_up).unwrap();
    assert_eq!(dto.email, "b@example.com");
}

#[test]
fn directory_users_need_an_email_and_well_typed_fields() {
    assert!(user_columns(&json!({"id": "u"})).is_err());
    assert!(user_columns(&json!({"id": "u", "email": "a@b.co", "firstName": 3})).is_err());
    assert!(user_columns(&json!({"email": "a@b.co"})).is_err());
}

#[test]
fn organizations_round_trip_and_auth_organizations_read_as_directory_ones() {
    let row = json!({
        "id": "o1", "name": "Acme", "domain": "acme.test", "subscription": "pro",
        "status": "inactive", "logoUrl": "", "providerFields": null, "extra": 1,
    });
    let columns = organization_columns(&row).unwrap();
    assert_eq!(columns.logo_url, None);
    assert_eq!(columns.domain.as_deref(), Some("acme.test"));
    let back = organization_record(columns);
    assert_eq!(back["status"], "inactive");
    assert_eq!(back["extra"], 1);
    assert!(back.get("logoUrl").is_none());
    assert!(organization_columns(&json!({"id": "o", "name": "x", "status": "banned"})).is_err());
    // Created with /api/auth/organization/create: no domain, subscription free.
    let created = organization_record(OrganizationColumns {
        id: "o2".into(),
        name: "Made in auth".into(),
        domain: None,
        subscription: "free".into(),
        status: "active".into(),
        logo_url: Some("https://x.test/l.png".into()),
        provider_fields: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        directory_fields: None,
    });
    let mut hydrated = created.clone();
    hydrated["users"] = json!([]);
    let dto: forklaunch_iam_interface::services::OrganizationDto =
        serde_json::from_value(hydrated).unwrap();
    assert_eq!(dto.domain, "");
    assert_eq!(dto.subscription, "free");
}

#[test]
fn slugs_are_lowercase_hyphenated_and_fall_back_to_the_id() {
    assert_eq!(slugify("  Default  Organization! "), "default-organization");
    assert_eq!(slugify("Ünïcode Ünion"), "n-code-nion");
    assert_eq!(slugify("***"), "organization");
    assert_eq!(slugify(&"a".repeat(80)).len(), 48);
    assert_eq!(
        slug_candidates("Acme Co", "6F1C2A90-1111"),
        vec!["acme-co", "acme-co-6f1c2a90", "6F1C2A90-1111"]
    );
}
