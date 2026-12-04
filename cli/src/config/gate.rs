//! Make `config set` / `config unset` land where the deploy reads.
//!
//! Two ways a write used to report success and change nothing the deploy
//! sees:
//!
//! - The environment did not exist yet. The write created it with no regions;
//!   the environment list (what `deploy create` checks) is one row per
//!   environment *and region*, so it still listed none, and the deploy refused
//!   with `no environment named "staging" (existing: none)`.
//! - The key was written at the wrong scope. `config pull` (which `set` reads
//!   to find the scope) takes its required variables from the application's
//!   *deployed* release, while the deploy gate and `environment status` read
//!   the *latest* release. After a new release moved a key to application
//!   scope, `set -s <service>` still found it in the service's section,
//!   wrote it there and said UPDATED; the gate kept reading the application
//!   scope and kept reporting it missing.
//!
//! So: refuse before writing when the environment is not one the deploy can
//! see, check the scope against the latest release before writing, and after
//! writing ask the platform whether the deploy now sees the value.

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::{
    constants::get_platform_management_api_url,
    core::{hmac::AuthMode, http_client, validate::resolve_auth},
    deploy::target::resolve_target,
};

/// One requirement as `environment status` reports it: what the latest
/// release declares, and what the deploy gate currently resolves for it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Requirement {
    pub key: String,
    #[serde(default = "application_scope")]
    pub scope: String,
    #[serde(default)]
    pub scope_id: Option<String>,
    pub state: String,
    #[serde(default)]
    pub needs_value: bool,
}

fn application_scope() -> String {
    "application".to_string()
}

impl Requirement {
    fn component(&self) -> Option<&str> {
        match self.scope.as_str() {
            "service" | "worker" => self.scope_id.as_deref(),
            _ => None,
        }
    }

    fn place(&self) -> String {
        match self.component() {
            Some(component) => format!("{} '{}'", self.scope, component),
            None => "the application".to_string(),
        }
    }
}

/// Refuse a write to an environment `deploy create` cannot see.
pub(crate) fn require_deployable_environment(
    application_id: &str,
    environment: &str,
    region: &str,
    command: &str,
) -> Result<()> {
    let auth_mode = resolve_auth()?;
    let target = resolve_target(&auth_mode, application_id, environment, None);
    if let Some(message) = missing_environment_message(
        target.environment_exists,
        &target.existing_environments,
        environment,
        region,
        command,
    ) {
        bail!("{}", message);
    }
    Ok(())
}

/// Pure half of [`require_deployable_environment`]. `exists` is `None` when
/// the platform could not be asked, which never refuses.
pub(crate) fn missing_environment_message(
    exists: Option<bool>,
    existing: &[String],
    environment: &str,
    region: &str,
    command: &str,
) -> Option<String> {
    if exists != Some(false) {
        return None;
    }
    let existing = if existing.is_empty() {
        "none".to_string()
    } else {
        existing.join(", ")
    };
    Some(format!(
        "No environment named \"{environment}\" exists yet (existing: {existing}). \
         A `config {command}` now would store the value somewhere `deploy create` does not look. \
         Create the environment first:\n  \
         forklaunch environment create -e {environment} --region {region}\n\
         then run this command again."
    ))
}

/// What the latest release requires in this environment and region, as the
/// deploy gate resolves it. `None` when the platform could not answer (an
/// older platform, an area instead of a region, a network error): the checks
/// that use it are then skipped rather than guessed.
pub(crate) fn fetch_requirements(
    application_id: &str,
    environment: &str,
    region: &str,
) -> Option<Vec<Requirement>> {
    let auth_mode: AuthMode = resolve_auth().ok()?;
    let url = format!(
        "{}/applications/{}/environments/{}/regions/{}/config/status",
        get_platform_management_api_url(),
        application_id,
        environment,
        region
    );
    let response = http_client::get_with_auth(&auth_mode, &url).ok()?;
    if !response.status().is_success() {
        if std::env::var("FORKLAUNCH_DEBUG").is_ok() {
            eprintln!(
                "debug: config status unavailable ({}); scope checks skipped",
                response.status()
            );
        }
        return None;
    }
    response.json::<Vec<Requirement>>().ok()
}

/// The status endpoint answers for one region. A write for every region
/// (`*`) or an area has no single answer, so its checks are skipped.
pub(crate) fn checkable_region(region: &str) -> bool {
    let region = region.trim();
    !region.is_empty() && region != "*" && region.contains('-')
}

fn for_key<'a>(key: &str, requirements: &'a [Requirement]) -> Vec<&'a Requirement> {
    requirements.iter().filter(|r| r.key == key).collect()
}

/// The requirements a write at `scope` answers: an application-scope value
/// answers every requirement for the key (a component falls back to it); a
/// component value answers only that component's.
fn answered_by<'a>(scope: &str, requirements: &[&'a Requirement]) -> Vec<&'a Requirement> {
    requirements
        .iter()
        .copied()
        .filter(|r| {
            scope == "application"
                || r.component()
                    .is_some_and(|component| component.eq_ignore_ascii_case(scope))
        })
        .collect()
}

/// Before writing: refuse a component-scoped write the deploy will not read,
/// unless the requirement is already satisfied (then it is a deliberate
/// override, which is allowed). `None` means go ahead.
pub(crate) fn scope_mismatch(
    key: &str,
    scope: &str,
    requirements: &[Requirement],
    command: &str,
) -> Option<String> {
    let required = for_key(key, requirements);
    if required.is_empty() || !answered_by(scope, &required).is_empty() {
        return None;
    }
    let unsatisfied: Vec<&&Requirement> = required
        .iter()
        .filter(|r| r.needs_value && (r.state == "absent" || r.state == "blank"))
        .collect();
    if unsatisfied.is_empty() {
        return None;
    }
    let places: Vec<String> = unsatisfied.iter().map(|r| r.place()).collect();
    let suggestion = match unsatisfied[0].component() {
        Some(component) => format!("pass -s {component}"),
        None => "drop -s to write it at application scope".to_string(),
    };
    let escape = if command == "set" {
        format!(" Pass --force to write to '{scope}' anyway.")
    } else {
        String::new()
    };
    Some(format!(
        "The latest release reads {key} from {places}, not from '{scope}', so writing it to '{scope}' would not change what the deploy sees. \
         To `config {command}` it where the deploy reads it, {suggestion}.{escape}",
        places = places.join(" and "),
    ))
}

/// After writing: the requirements for `key` that the write should have
/// answered but the deploy gate still reports in a state outside `accepted`.
/// Empty when the write landed.
pub(crate) fn still_unanswered(
    key: &str,
    scope: &str,
    requirements: &[Requirement],
    accepted: &[&str],
) -> Vec<String> {
    let required = for_key(key, requirements);
    answered_by(scope, &required)
        .into_iter()
        .filter(|r| r.needs_value && !accepted.contains(&r.state.as_str()))
        .map(|r| format!("{} ({})", r.place(), r.state))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(key: &str, scope: &str, scope_id: Option<&str>, state: &str) -> Requirement {
        Requirement {
            key: key.into(),
            scope: scope.into(),
            scope_id: scope_id.map(str::to_string),
            state: state.into(),
            needs_value: true,
        }
    }

    /// The shape `GET .../config/status` returns (platform VariableStatus).
    const STATUS: &str = r#"[
        {"key":"STRIPE_API_KEY","scope":"application","state":"absent","inherited":false,
         "classification":"user-required","needsValue":true},
        {"key":"RECORDS_TOKEN","scope":"service","scopeId":"records","state":"absent",
         "inherited":false,"classification":"user-required","needsValue":true}
    ]"#;

    #[test]
    fn reads_the_platform_status_shape() {
        let reqs: Vec<Requirement> = serde_json::from_str(STATUS).unwrap();
        assert_eq!(reqs[0].component(), None);
        assert_eq!(reqs[1].component(), Some("records"));
        assert!(reqs.iter().all(|r| r.needs_value));
    }

    #[test]
    fn a_missing_environment_is_refused_with_the_command_that_creates_it() {
        let message =
            missing_environment_message(Some(false), &[], "staging", "us-east-1", "set").unwrap();
        assert!(message.contains("No environment named \"staging\""));
        assert!(message.contains("(existing: none)"));
        assert!(message.contains("forklaunch environment create -e staging --region us-east-1"));
    }

    #[test]
    fn an_existing_or_unknown_environment_is_not_refused() {
        assert!(missing_environment_message(Some(true), &[], "staging", "r", "set").is_none());
        assert!(missing_environment_message(None, &[], "staging", "r", "set").is_none());
    }

    /// The 2026-12-02 case: after a new release the key is application-scoped,
    /// and `set -s records` wrote it to the service where nothing reads it.
    #[test]
    fn a_service_write_for_an_application_requirement_is_refused() {
        let reqs: Vec<Requirement> = serde_json::from_str(STATUS).unwrap();
        let message = scope_mismatch("STRIPE_API_KEY", "records", &reqs, "set").unwrap();
        assert!(message.contains("from the application"), "{message}");
        assert!(message.contains("drop -s"), "{message}");
    }

    #[test]
    fn a_write_to_the_wrong_component_names_the_right_one() {
        let reqs = vec![req("TOKEN", "service", Some("records"), "absent")];
        let message = scope_mismatch("TOKEN", "billing", &reqs, "set").unwrap();
        assert!(message.contains("service 'records'"), "{message}");
        assert!(message.contains("pass -s records"), "{message}");
    }

    #[test]
    fn writes_the_deploy_reads_go_ahead() {
        let reqs: Vec<Requirement> = serde_json::from_str(STATUS).unwrap();
        // Application scope answers every requirement for the key.
        assert!(scope_mismatch("RECORDS_TOKEN", "application", &reqs, "set").is_none());
        assert!(scope_mismatch("RECORDS_TOKEN", "RECORDS", &reqs, "set").is_none());
        // Nothing requires it: the undeclared-key check owns that case.
        assert!(scope_mismatch("OTHER", "records", &reqs, "set").is_none());
    }

    #[test]
    fn an_override_of_a_satisfied_requirement_is_allowed() {
        let reqs = vec![req("LOG_LEVEL", "application", None, "set")];
        assert!(scope_mismatch("LOG_LEVEL", "records", &reqs, "set").is_none());
    }

    #[test]
    fn a_write_that_did_not_land_is_reported() {
        let reqs = vec![
            req("TOKEN", "service", Some("records"), "absent"),
            req("TOKEN", "service", Some("billing"), "set"),
        ];
        assert_eq!(
            still_unanswered("TOKEN", "application", &reqs, &["set"]),
            vec!["service 'records' (absent)".to_string()]
        );
        assert!(still_unanswered("TOKEN", "billing", &reqs, &["set"]).is_empty());
        let unset = vec![req("ECS_AGENT_URI", "application", None, "tombstoned")];
        assert!(
            still_unanswered("ECS_AGENT_URI", "application", &unset, &["tombstoned"]).is_empty()
        );
    }
}
