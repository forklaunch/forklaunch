//! A stale `docker login public.ecr.aws`.
//!
//! Generated apps build `FROM public.ecr.aws/e6h0t2z8/...` (ForkLaunch's
//! hardened images). Those pulls are anonymous, but once someone has run
//! `docker login public.ecr.aws`, Docker sends that credential with every pull
//! of the registry. The token lasts 12 hours; after that every pull fails with
//! 403 / `denied` / `unauthorized` while an anonymous pull of the same image
//! works. The fix is `docker logout public.ecr.aws`, which nothing in Docker's
//! own error says.
//!
//! Detection is cheap and never reads a credential: the Docker config is only
//! checked for an entry *named* public.ecr.aws, and only when one exists (with
//! no credential helper refreshing it) does a single `docker manifest inspect`
//! confirm the registry refuses it.

use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

pub(crate) const PUBLIC_ECR_HOST: &str = "public.ecr.aws";

/// The one line printed when a pull from public.ecr.aws fails on a stale login.
pub(crate) const EXPIRED_PUBLIC_ECR_LOGIN_HINT: &str = "Docker has an expired login for public.ecr.aws; our base images are public, so run: docker logout public.ecr.aws";

/// How long the confirming `docker manifest inspect` may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether a line of Docker output is a registry refusing the credential (as
/// opposed to a missing image, a network error or a local file permission).
pub(crate) fn is_registry_auth_failure(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    if text.contains("authorization token has expired")
        || text.contains("403 forbidden")
        || text.contains("401 unauthorized")
        || text.contains("unauthorized:")
        || text.contains("failed to authorize")
        || text.contains("pull access denied")
    {
        return true;
    }
    // Registry error codes print as `denied: <message>`; a local
    // `permission denied` is not a registry answer.
    text.match_indices("denied:")
        .any(|(at, _)| !text[..at].ends_with("permission "))
}

/// Whether Docker output (a build log, `compose up`, a pull) shows a pull from
/// public.ecr.aws refused for its credential.
///
/// A line must name the registry and the refusal together: BuildKit's plain
/// progress always prints `load metadata for public.ecr.aws/...`, so a 403
/// from another registry elsewhere in the same log is not this. The one
/// exception is ECR's own "authorization token has expired", which BuildKit
/// sometimes prints without the host (`error pulling image configuration:
/// ... denied: Your authorization token has expired`); it counts when the log
/// pulls from public.ecr.aws and from no private ECR registry.
pub(crate) fn is_public_ecr_auth_failure(log: &str) -> bool {
    if log
        .lines()
        .any(|line| line.contains(PUBLIC_ECR_HOST) && is_registry_auth_failure(line))
    {
        return true;
    }
    log.to_ascii_lowercase()
        .contains("authorization token has expired")
        && log.contains(PUBLIC_ECR_HOST)
        && !log.contains(".dkr.ecr.")
}

/// The registry host a Docker config `auths` / `credHelpers` key names
/// (`public.ecr.aws`, `https://public.ecr.aws`, `public.ecr.aws/v2/`).
fn registry_host(key: &str) -> &str {
    let key = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(key);
    key.split('/').next().unwrap_or(key)
}

/// Whether a Docker config (`~/.docker/config.json`) holds a login for
/// public.ecr.aws that nothing refreshes: an `auths` entry for the registry
/// and no `credHelpers` entry for it (a helper such as `ecr-login` fetches a
/// fresh token on every pull). A global `credsStore` only stores the token, so
/// it does not count as refreshing. Only key names are read.
pub(crate) fn has_unrefreshed_public_ecr_login(config: &Value) -> bool {
    let names_registry = |section: &str| {
        config
            .get(section)
            .and_then(Value::as_object)
            .is_some_and(|entries| {
                entries
                    .keys()
                    .any(|key| registry_host(key).eq_ignore_ascii_case(PUBLIC_ECR_HOST))
            })
    };
    names_registry("auths") && !names_registry("credHelpers")
}

fn docker_config_path() -> Option<PathBuf> {
    match std::env::var_os("DOCKER_CONFIG").filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir).join("config.json")),
        None => dirs::home_dir().map(|home| home.join(".docker").join("config.json")),
    }
}

/// Up-front check: a login for public.ecr.aws that nothing refreshes, which
/// the registry now refuses. Costs one file read when there is no such login,
/// and one `docker manifest inspect` of a base image when there is.
pub(crate) fn stale_public_ecr_login(docker: &str) -> bool {
    let Some(config) = docker_config_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    if !has_unrefreshed_public_ecr_login(&config) {
        return false;
    }
    probe_refused(docker, crate::constants::NODE_RUNTIME_IMAGE)
}

/// `docker manifest inspect <image>` with a time limit; true only when the
/// registry refused the credential (a network failure or timeout is not that).
fn probe_refused(docker: &str, image: &str) -> bool {
    let Ok(mut child) = Command::new(docker)
        .args(["manifest", "inspect", image])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    };
    if status.success() {
        return false;
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    // The probe names the registry itself, so its error need not.
    is_registry_auth_failure(&stderr)
}

/// After a Docker command failed: the hint if the failure is a stale
/// public.ecr.aws login. `output` is the command's captured stderr when there
/// is one; with none (output went straight to the terminal), the up-front
/// check runs instead.
pub(crate) fn hint_for_failure(docker: &str, output: Option<&str>) -> Option<&'static str> {
    let matched = match output {
        Some(output) if is_public_ecr_auth_failure(output) => true,
        _ => stale_public_ecr_login(docker),
    };
    matched.then_some(EXPIRED_PUBLIC_ECR_LOGIN_HINT)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // BuildKit, Compose and daemon errors for an expired
    // `docker login public.ecr.aws`, in the forms those tools print them.
    const BUILDKIT_HEAD_403: &str = r#"#2 [internal] load metadata for public.ecr.aws/e6h0t2z8/node:26
#2 ERROR: unexpected status from HEAD request to https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26: 403 Forbidden
------
 > [internal] load metadata for public.ecr.aws/e6h0t2z8/node:26:
------
Dockerfile:1
--------------------
   1 | >>> FROM public.ecr.aws/e6h0t2z8/node:26@sha256:69803ea193668fa35c0a175e5f380a67a2d9d5805d409f3e961fc2ca93cc6ddd AS runtime
--------------------
ERROR: failed to solve: public.ecr.aws/e6h0t2z8/node:26: failed to resolve source metadata for public.ecr.aws/e6h0t2z8/node:26: unexpected status from HEAD request to https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26: 403 Forbidden"#;

    const BUILDKIT_TOKEN_403: &str = "ERROR: failed to solve: public.ecr.aws/e6h0t2z8/rust:20261128: failed to authorize: failed to fetch oauth token: unexpected status from GET request to https://public.ecr.aws/token/?scope=repository%3Ae6h0t2z8%2Frust%3Apull&service=public.ecr.aws: 403 Forbidden";

    const BUILDKIT_EXPIRED_NO_HOST: &str = "#5 [runtime 1/4] FROM public.ecr.aws/e6h0t2z8/bun:1.4.5@sha256:c99ec3fd2c696dd00df1a875e55bf5724b06a936cbcd938222993ee3343d07ba\n#5 ERROR: error pulling image configuration: download failed after attempts=1: denied: Your authorization token has expired. Reauthenticate and try again.";

    const COMPOSE_PULL_DENIED: &str = " iam-base Error Head \"https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26-dev\": denied: Your authorization token has expired. Reauthenticate and try again.\nError response from daemon: Head \"https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26-dev\": denied: Your authorization token has expired. Reauthenticate and try again.";

    const DAEMON_PULL_ACCESS_DENIED: &str = "Error response from daemon: pull access denied for public.ecr.aws/e6h0t2z8/node, repository does not exist or may require 'docker login': denied: Your authorization token has expired. Reauthenticate and try again.";

    const MANIFEST_INSPECT_UNAUTHORIZED: &str = "unauthorized: authentication required";

    // Recorded 2026-12-03 on Docker Desktop (macOS) with an expired-token
    // `auths` entry for public.ecr.aws; the same anonymous commands succeed.
    const RECORDED_MANIFEST_INSPECT: &str =
        "denied: Your authorization token has expired. Reauthenticate and try again.\n";
    const RECORDED_DOCKER_PULL: &str = "Error response from daemon: unknown: failed to resolve reference \"public.ecr.aws/e6h0t2z8/node:26\": unexpected status from HEAD request to https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26: 403 Forbidden\n";

    // Failures that are not a stale public.ecr.aws login.
    const DOCKER_HUB_DENIED: &str = "#3 [internal] load metadata for public.ecr.aws/e6h0t2z8/node:26\n#3 DONE 0.4s\n#4 [internal] load metadata for docker.io/acme/private:1\n#4 ERROR: pull access denied, repository does not exist or may require authorization: server message: insufficient_scope: authorization failed\nERROR: failed to solve: docker.io/acme/private:1: pull access denied";
    const NOT_FOUND: &str = "ERROR: failed to solve: public.ecr.aws/e6h0t2z8/node:99: public.ecr.aws/e6h0t2z8/node:99: not found";
    const NETWORK: &str = "ERROR: failed to solve: public.ecr.aws/e6h0t2z8/node:26: failed to do request: Head \"https://public.ecr.aws/v2/e6h0t2z8/node/manifests/26\": dial tcp: lookup public.ecr.aws: no such host";
    const LOCAL_PERMISSION: &str = "#9 [build 3/6] COPY public.ecr.aws.txt .\nopen /var/lib/docker/tmp: permission denied: unable to read";
    const PRIVATE_ECR_EXPIRED: &str = "#2 [internal] load metadata for public.ecr.aws/e6h0t2z8/node:26\n#2 DONE 0.3s\n#7 ERROR: error pulling image configuration: download failed after attempts=1: denied: Your authorization token has expired. Reauthenticate and try again.\nERROR: failed to solve: 123456789012.dkr.ecr.us-east-1.amazonaws.com/app:1";

    #[test]
    fn recorded_stale_public_ecr_pulls_are_recognised() {
        for log in [
            BUILDKIT_HEAD_403,
            BUILDKIT_TOKEN_403,
            BUILDKIT_EXPIRED_NO_HOST,
            COMPOSE_PULL_DENIED,
            DAEMON_PULL_ACCESS_DENIED,
            RECORDED_DOCKER_PULL,
        ] {
            assert!(is_public_ecr_auth_failure(log), "{log}");
        }
        assert!(is_registry_auth_failure(MANIFEST_INSPECT_UNAUTHORIZED));
        assert!(is_registry_auth_failure(RECORDED_MANIFEST_INSPECT));
    }

    #[test]
    fn other_failures_are_not_blamed_on_the_login() {
        for log in [
            DOCKER_HUB_DENIED,
            NOT_FOUND,
            NETWORK,
            LOCAL_PERMISSION,
            PRIVATE_ECR_EXPIRED,
        ] {
            assert!(!is_public_ecr_auth_failure(log), "{log}");
        }
        assert!(!is_registry_auth_failure(
            "manifest unknown: manifest unknown"
        ));
        assert!(!is_registry_auth_failure(
            "dial tcp: lookup public.ecr.aws: no such host"
        ));
    }

    #[test]
    fn a_recorded_failure_gets_the_hint_without_probing() {
        assert_eq!(
            hint_for_failure("/nonexistent/docker", Some(BUILDKIT_HEAD_403)),
            Some(EXPIRED_PUBLIC_ECR_LOGIN_HINT)
        );
        assert!(EXPIRED_PUBLIC_ECR_LOGIN_HINT.ends_with("docker logout public.ecr.aws"));
    }

    #[test]
    fn the_generated_container_smoke_prints_the_same_line() {
        let smoke = include_str!("../templates/github/container-smoke.mjs");
        assert!(
            smoke.contains(&format!("'{EXPIRED_PUBLIC_ECR_LOGIN_HINT}'")),
            "container-smoke.mjs must print the same hint"
        );
    }

    #[test]
    fn only_an_unrefreshed_login_for_the_registry_counts() {
        // Docker Desktop: the token lives in the store, the entry is a marker.
        assert!(has_unrefreshed_public_ecr_login(&json!({
            "auths": {"public.ecr.aws": {}, "https://index.docker.io/v1/": {}},
            "credsStore": "desktop"
        })));
        assert!(has_unrefreshed_public_ecr_login(&json!({
            "auths": {"https://public.ecr.aws/v2/": {"auth": "redacted"}}
        })));
        // A helper fetches a fresh token on every pull.
        assert!(!has_unrefreshed_public_ecr_login(&json!({
            "auths": {"public.ecr.aws": {}},
            "credHelpers": {"public.ecr.aws": "ecr-login"}
        })));
        // No login for the registry at all, or only for a private ECR one.
        assert!(!has_unrefreshed_public_ecr_login(&json!({
            "auths": {"123456789012.dkr.ecr.us-east-1.amazonaws.com": {}}
        })));
        assert!(!has_unrefreshed_public_ecr_login(&json!({})));
    }
}
