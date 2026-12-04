//! Organization roles and permissions (contract section 8.2): Better Auth's
//! default organization statements merged with the `ForkLaunch` `platform`
//! statement, five built-in roles and per-organization custom roles.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Resource → actions of the access-control statement.
pub const STATEMENTS: &[(&str, &[&str])] = &[
    ("organization", &["update", "delete"]),
    ("member", &["create", "update", "delete"]),
    ("invitation", &["create", "cancel"]),
    ("team", &["create", "update", "delete"]),
    ("ac", &["create", "read", "update", "delete"]),
    ("platform", &["platform:read", "platform:write"]),
];

pub type Grants = BTreeMap<String, BTreeSet<String>>;

/// The grants of a built-in role; `None` for any other name.
pub fn built_in(role: &str) -> Option<Grants> {
    let mut grants = Grants::new();
    let mut add = |resource: &str, actions: &[&str]| {
        grants
            .entry(resource.to_owned())
            .or_default()
            .extend(actions.iter().map(|action| (*action).to_owned()));
    };
    match role {
        "owner" => {
            for (resource, actions) in STATEMENTS {
                add(resource, actions);
            }
        }
        "admin" => {
            for (resource, actions) in STATEMENTS {
                if *resource == "organization" {
                    add(resource, &["update"]);
                } else {
                    add(resource, actions);
                }
            }
        }
        "editor" | "system" => {
            add("ac", &["read"]);
            add("platform", &["platform:read", "platform:write"]);
        }
        "viewer" => {
            add("ac", &["read"]);
            add("platform", &["platform:read"]);
        }
        _ => return None,
    }
    Some(grants)
}

/// Whether every resource of a custom role's `permission` is in the statement.
pub fn valid_permission(permission: &Value) -> bool {
    permission.as_object().is_some_and(|map| {
        map.iter().all(|(resource, actions)| {
            STATEMENTS.iter().any(|(name, _)| name == resource)
                && actions
                    .as_array()
                    .is_some_and(|actions| actions.iter().all(Value::is_string))
        })
    })
}

/// A custom role's `permission` object as grants.
pub fn grants_of(permission: &Value) -> Grants {
    let mut grants = Grants::new();
    if let Some(map) = permission.as_object() {
        for (resource, actions) in map {
            let entry = grants.entry(resource.clone()).or_default();
            for action in actions.as_array().into_iter().flatten() {
                if let Some(action) = action.as_str() {
                    entry.insert(action.to_owned());
                }
            }
        }
    }
    grants
}

/// The role names in a member's comma-separated `role`.
pub fn role_names(role: &str) -> Vec<&str> {
    role.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether `grants` cover every requested resource → action.
pub fn covers(grants: &Grants, required: &[(&str, &str)]) -> bool {
    required.iter().all(|(resource, action)| {
        grants
            .get(*resource)
            .is_some_and(|actions| actions.contains(*action))
    })
}

/// A `permissions` request body (`{resource: [actions]}`) as pairs.
pub fn requested(permissions: &Value) -> Option<Vec<(String, String)>> {
    let map = permissions.as_object()?;
    let mut out = Vec::new();
    for (resource, actions) in map {
        for action in actions.as_array()? {
            out.push((resource.clone(), action.as_str()?.to_owned()));
        }
    }
    Some(out)
}
