//! A dental practice's booking app keeps its reminder call in
//! `.forklaunch/voice/appointment_reminder.yaml` and declares it on `api`
//! and on its `reminders` worker.

use std::fs;

use super::*;
use crate::core::manifest::ProjectEntry;

const REMINDER: &str = r#"name: appointment_reminder
inputs:
  patient_first_name: { type: string, maxLength: 40 }
  appointment_time: { type: string, maxLength: 40 }
limits: { maxConcurrentCalls: 2, monthlyMinutes: 300 }
steps:
  - say: "Hi {{patient_first_name}}, this is a reminder of your appointment at {{appointment_time}}."
  - ask: { prompt: "Press 1 to confirm, or 2 to cancel.", options: ["1", "2"], timeoutSeconds: 5 }
  - branch:
      on: keypress
      cases:
        "1": [ { set: { confirmed: "yes" } }, { say: "Thank you, see you then." } ]
        "2": [ { set: { confirmed: "no" } } ]
      default: [ { set: { confirmed: "no_answer" } } ]
  - hangup: true
"#;

fn app_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join(FLOWS_DIR)).unwrap();
    for (file, text) in files {
        fs::write(root.path().join(FLOWS_DIR).join(file), text).unwrap();
    }
    root
}

fn project(name: &str, project_type: &str, flows: &[&str]) -> ProjectEntry {
    let flows: Vec<String> = flows.iter().map(|f| format!("{f:?}")).collect();
    toml::from_str(&format!(
        "type = {project_type:?}\nname = {name:?}\ndescription = \"\"\n[resources]\ncapabilities = [\"voice\"]\nvoice_flows = [{}]\n",
        flows.join(", ")
    ))
    .unwrap()
}

#[test]
fn reads_a_yaml_flow_as_json() {
    let root = app_with(&[("appointment_reminder.yaml", REMINDER)]);
    let flow = load_flow(root.path(), "appointment_reminder").unwrap();
    assert_eq!(flow["name"], "appointment_reminder");
    assert_eq!(flow["steps"][1]["ask"]["options"][0], "1");
    assert_eq!(
        spec::input_names(&flow),
        vec![
            "appointment_time".to_string(),
            "patient_first_name".to_string()
        ]
    );
    assert_eq!(
        flow_names(root.path()).unwrap(),
        vec!["appointment_reminder"]
    );
}

#[test]
fn reads_a_json_flow_too() {
    let root = app_with(&[("say_hi.json", r#"{"name":"say_hi","steps":[{"say":"Hi"}]}"#)]);
    assert!(load_flow(root.path(), "say_hi").is_ok());
}

#[test]
fn refuses_a_file_whose_name_is_not_its_own() {
    let root = app_with(&[("reminder.yaml", REMINDER)]);
    let error = format!("{:#}", load_flow(root.path(), "reminder").unwrap_err());
    assert!(
        error.contains("name: must be 'reminder', the file's own name"),
        "{error}"
    );
}

#[test]
fn lists_every_problem_of_an_invalid_flow() {
    let root = app_with(&[(
        "bad.yaml",
        "name: bad\nsteps:\n  - transfer: \"+15551230000\"\n  - say: \"Hi {{who}}\"\n",
    )]);
    let error = format!("{:#}", load_flow(root.path(), "bad").unwrap_err());
    assert!(error.contains("steps[0]: a step is one of say, ask, branch, set, hangup"));
    assert!(error.contains("steps[1].say: unknown input 'who' in {{who}}"));
}

#[test]
fn says_which_file_to_write_when_one_is_missing() {
    let root = app_with(&[]);
    let error = format!("{:#}", load_flow(root.path(), "survey").unwrap_err());
    assert!(error.contains(".forklaunch/voice/survey.yaml"), "{error}");
    assert!(load_flow(root.path(), "Not A Name").is_err());
}

#[test]
fn the_release_carries_each_declared_flow_for_every_component_that_runs_it() {
    let root = app_with(&[("appointment_reminder.yaml", REMINDER)]);
    let projects = vec![
        project("api", "Service", &["appointment_reminder"]),
        project("reminders", "Worker", &["appointment_reminder"]),
        project("billing", "Service", &[]),
    ];
    let flows = release_flows(root.path(), &projects).unwrap();
    assert_eq!(flows.len(), 2);
    assert_eq!(flows[0].0, vec!["api".to_string()]);
    assert_eq!(
        flows[1].0,
        vec![
            "reminders-service".to_string(),
            "reminders-worker".to_string()
        ]
    );
    assert_eq!(flows[0].1[0]["name"], "appointment_reminder");
}

#[test]
fn a_release_with_a_broken_flow_stops_and_says_who_declared_it() {
    let root = app_with(&[(
        "appointment_reminder.yaml",
        "name: appointment_reminder\nsteps: []\n",
    )]);
    let error = format!(
        "{:#}",
        release_flows(
            root.path(),
            &[project("api", "Service", &["appointment_reminder"])]
        )
        .unwrap_err()
    );
    assert!(
        error.contains("voice flow 'appointment_reminder' declared by 'api'"),
        "{error}"
    );
    assert!(
        error.contains("steps: must be a non-empty list of steps"),
        "{error}"
    );
}

#[test]
fn renders_the_published_flows_with_the_last_error() {
    let flows: Vec<PublishedFlow> = serde_json::from_value(serde_json::json!([
        {
            "environment": "production",
            "name": "appointment_reminder",
            "status": "published",
            "published": true,
            "components": ["api"],
            "inputs": ["patient_first_name"],
            "releaseVersion": "1.4.0",
            "lastPublishedAt": "2026-12-01T10:00:00.000Z"
        },
        {
            "environment": "staging",
            "name": "survey",
            "status": "failed",
            "published": false,
            "lastError": "Amazon Connect CreateContactFlow: throttled"
        }
    ]))
    .unwrap();
    let table = render_published(&flows);
    assert!(table.contains("production"));
    assert!(table.contains("1.4.0"));
    assert!(table.contains("failed (not live)"));
    assert!(table.contains("last publish: Amazon Connect CreateContactFlow: throttled"));
    assert!(render_published(&[]).contains("none yet"));
}

#[test]
fn the_manifest_records_flows_beside_the_capability_and_drops_them_cleanly() {
    let manifest = "app_name = \"chen\"\n\n[[projects]]\nname = \"api\"\ntype = \"service\"\n\n[projects.resources]\ncapabilities = [\"voice\"]\n";
    let added = crate::infra::set_manifest_voice_flows_for_tests(
        manifest,
        "api",
        &["appointment_reminder".to_string()],
    )
    .unwrap();
    assert!(
        added.contains("voice_flows = [\"appointment_reminder\"]"),
        "{added}"
    );
    assert!(added.contains("capabilities = [\"voice\"]"));
    let removed = crate::infra::set_manifest_voice_flows_for_tests(&added, "api", &[]).unwrap();
    assert_eq!(removed, manifest);
}

#[test]
fn the_schema_and_the_fixtures_are_the_platform_s() {
    // Both files are copied byte for byte from forklaunch-platform
    // (src/modules/managed-apps): a change here without the same change
    // there breaks the shared contract.
    let cases: Value = serde_json::from_str(include_str!("fixtures/cases.json")).unwrap();
    assert!(cases["about"].as_str().unwrap().contains("byte-identical"));
    let schema: Value = serde_json::from_str(include_str!("flow.schema.json")).unwrap();
    assert_eq!(schema["title"], "ForkLaunch voice flow");
}
