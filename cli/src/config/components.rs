//! The application's services and workers, as the platform knows them.
//!
//! `config set -s` and `config unset -s` used to resolve a scope from two
//! local sources only: the section headers of `config pull` and the local
//! manifest. A region with no configuration yet has no section for a
//! component, and a checkout whose manifest predates a component does not
//! list it, so both refused a component the platform deploys. The platform
//! answers this itself (`GET /applications/:id/services`), so it is asked
//! when the local sources cannot answer.

use serde::Deserialize;

use super::unset::ScopeTarget;
use crate::{
    constants::get_platform_management_api_url,
    core::{http_client, validate::resolve_auth},
};

#[derive(Debug, Deserialize)]
struct ServicesResponse {
    #[serde(default)]
    services: Vec<ServiceRow>,
}

#[derive(Debug, Deserialize)]
struct ServiceRow {
    id: String,
    name: String,
    #[serde(default)]
    worker: Option<WorkerRow>,
}

#[derive(Debug, Deserialize)]
struct WorkerRow {
    id: String,
    name: String,
}

/// Every service and worker of one application: `(name, id)` pairs.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PlatformComponents {
    services: Vec<(String, String)>,
    workers: Vec<(String, String)>,
}

/// What a scope name is on the platform.
#[derive(Debug, PartialEq)]
pub(crate) enum PlatformScope {
    Found(ScopeTarget),
    /// A service and a worker (or two of either) share the name.
    Ambiguous,
    Unknown,
}

impl PlatformComponents {
    pub(crate) fn parse(body: &str) -> Option<Self> {
        let response: ServicesResponse = serde_json::from_str(body).ok()?;
        let mut components = Self::default();
        for service in response.services {
            push_unique(&mut components.services, service.name, service.id);
            if let Some(worker) = service.worker {
                push_unique(&mut components.workers, worker.name, worker.id);
            }
        }
        Some(components)
    }

    pub(crate) fn resolve(&self, scope: &str) -> PlatformScope {
        let services: Vec<&String> = matching(&self.services, scope);
        let workers: Vec<&String> = matching(&self.workers, scope);
        match (services.as_slice(), workers.as_slice()) {
            ([id], []) => PlatformScope::Found(ScopeTarget::Service((*id).clone())),
            ([], [id]) => PlatformScope::Found(ScopeTarget::Worker((*id).clone())),
            ([], []) => PlatformScope::Unknown,
            _ => PlatformScope::Ambiguous,
        }
    }

    /// Every component name, sorted, for an error message.
    pub(crate) fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .services
            .iter()
            .chain(self.workers.iter())
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

fn push_unique(list: &mut Vec<(String, String)>, name: String, id: String) {
    if !list.iter().any(|(n, i)| *n == name && *i == id) {
        list.push((name, id));
    }
}

fn matching<'a>(list: &'a [(String, String)], scope: &str) -> Vec<&'a String> {
    list.iter()
        .filter(|(name, _)| name == scope)
        .map(|(_, id)| id)
        .collect()
}

/// Ask the platform for the application's components. `None` when it cannot
/// be asked or does not answer.
pub(crate) fn fetch(application_id: &str) -> Option<PlatformComponents> {
    let auth_mode = resolve_auth().ok()?;
    let url = format!(
        "{}/applications/{}/services",
        get_platform_management_api_url(),
        application_id
    );
    let response = http_client::get_with_auth(&auth_mode, &url).ok()?;
    if !response.status().is_success() {
        if std::env::var("FORKLAUNCH_DEBUG").is_ok() {
            eprintln!(
                "debug: application services unavailable ({}); scope not resolved on the platform",
                response.status()
            );
        }
        return None;
    }
    PlatformComponents::parse(&response.text().ok()?)
}

/// Resolve a named scope on the platform, or say exactly why it cannot be.
pub(crate) fn resolve_on_platform(
    components: Option<&PlatformComponents>,
    scope: &str,
) -> anyhow::Result<ScopeTarget> {
    let Some(components) = components else {
        anyhow::bail!(
            "Scope '{}' is not in this checkout's manifest or in the region's current configuration, and the platform could not be asked which component it is. Check the name with `forklaunch config pull` for a region that has configuration, or update the checkout.",
            scope
        );
    };
    match components.resolve(scope) {
        PlatformScope::Found(target) => Ok(target),
        PlatformScope::Ambiguous => anyhow::bail!(
            "Scope '{}' names more than one component of this application on the platform, so there is no way to tell which one to change.",
            scope
        ),
        PlatformScope::Unknown => {
            let names = components.names();
            anyhow::bail!(
                "Scope '{}' is not a service or worker of this application on the platform.{}",
                scope,
                if names.is_empty() {
                    String::new()
                } else {
                    format!(" Its components: {}.", names.join(", "))
                }
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICES: &str = r#"{"services":[
        {"id":"s-iam","name":"iam","status":"active","type":"service","version":"1.0.0"},
        {"id":"s-jobs","name":"jobs-service","status":"active","type":"service","version":"1.0.0",
         "worker":{"id":"w-jobs","name":"jobs-worker","type":"bullmq","status":"active","eventsProcessed":0}},
        {"id":"s-iam","name":"iam","status":"active","type":"service","version":"1.0.0"}
    ]}"#;

    #[test]
    fn services_and_workers_resolve_to_their_endpoints() {
        let components = PlatformComponents::parse(SERVICES).unwrap();
        assert_eq!(
            components.resolve("iam"),
            PlatformScope::Found(ScopeTarget::Service("s-iam".into()))
        );
        assert_eq!(
            components.resolve("jobs-worker"),
            PlatformScope::Found(ScopeTarget::Worker("w-jobs".into()))
        );
        assert_eq!(
            components.resolve("jobs-service"),
            PlatformScope::Found(ScopeTarget::Service("s-jobs".into()))
        );
        assert_eq!(components.resolve("billing"), PlatformScope::Unknown);
        assert_eq!(components.names(), ["iam", "jobs-service", "jobs-worker"]);
    }

    #[test]
    fn a_name_on_two_components_is_ambiguous() {
        let components = PlatformComponents::parse(
            r#"{"services":[{"id":"a","name":"x","worker":{"id":"b","name":"x"}}]}"#,
        )
        .unwrap();
        assert_eq!(components.resolve("x"), PlatformScope::Ambiguous);
    }

    #[test]
    fn the_errors_say_what_is_known() {
        let components = PlatformComponents::parse(SERVICES).unwrap();
        let unknown = resolve_on_platform(Some(&components), "billing")
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("not a service or worker of this application on the platform"));
        assert!(unknown.contains("iam, jobs-service, jobs-worker"), "{unknown}");
        let unreachable = resolve_on_platform(None, "billing").unwrap_err().to_string();
        assert!(unreachable.contains("could not be asked"), "{unreachable}");
    }

    #[test]
    fn a_body_that_is_not_the_listing_parses_to_nothing() {
        assert!(PlatformComponents::parse("Application not found").is_none());
    }
}
