use tempfile::tempdir;

use super::*;

const URL: &str = "https://studio.example.invalid/studio-orchestrator/analysis/criteria/example";
const TEST: &str = ".forklaunch/regression/controls/0123456789abcdef01234567.test.ts";

fn app() -> Value {
    json!({
        "revision": 3, "writable": true,
        "controlLibrary": [{"id":"membership", "evidence":"Role decisions"}],
        "items": [{
            "id": "app-own-123", "enabled": true, "testPath": TEST,
            "label": "Text that must stay out of generated code",
            "testEvidence": {"status":"inconclusive", "commitSha":"abc", "runId":"demo"}
        }]
    })
}

fn run(
    root: &Path,
    args: &[&str],
    current: Value,
    change: Option<(Method, &str, Value)>,
) -> Result<Value> {
    let matches = ControlsCommand
        .command()
        .version("0.0.0")
        .no_binary_name(true)
        .try_get_matches_from(args)?;
    let mut calls = vec![(Method::GET, URL, None, current)];
    if let Some((method, url, body)) = change {
        calls.push((method, url, Some(body), json!({"revision":4,"items":[]})));
    }
    let result = execute(&matches, root, URL, |method, url, body| {
        let (expected, path, payload, response) = calls.remove(0);
        assert_eq!((method, url, body), (expected, path, payload));
        Ok(response)
    });
    assert!(calls.is_empty());
    result
}

#[test]
fn library_and_evidence_are_the_saved_apps_values() {
    let root = tempdir().unwrap();
    assert_eq!(
        run(root.path(), &["library"], app(), None).unwrap(),
        app()["controlLibrary"]
    );
    let list = run(root.path(), &["list"], app(), None).unwrap();
    assert_eq!(list["items"], app()["items"]);
    assert_eq!(list["revision"], 3);
}

#[test]
fn template_custom_and_edit_use_the_loaded_revision() {
    let root = tempdir().unwrap();
    run(
        root.path(),
        &["add", "--template", "membership"],
        app(),
        Some((
            Method::POST,
            URL,
            json!({"revision":3,"templateId":"membership"}),
        )),
    )
    .unwrap();
    run(
        root.path(),
        &[
            "add",
            "--label",
            "Booking privacy",
            "--question",
            "Are visits scoped to a clinic?",
            "--evidence",
            "Two clinic records",
        ],
        app(),
        Some((
            Method::POST,
            URL,
            json!({
                "revision":3,"label":"Booking privacy","question":"Are visits scoped to a clinic?",
                "evidenceRequirement":"Two clinic records","rail":"security","severity":"medium"
            }),
        )),
    )
    .unwrap();
    run(
        root.path(),
        &[
            "edit",
            "--id",
            "app-own-123",
            "--enabled",
            "false",
            "--severity",
            "low",
        ],
        app(),
        Some((
            Method::PATCH,
            &format!("{URL}/app-own-123"),
            json!({"revision":3,"enabled":false,"severity":"low"}),
        )),
    )
    .unwrap();
}

#[test]
fn invalid_edits_and_missing_or_disabled_tests_do_not_write() {
    let root = tempdir().unwrap();
    let mut data = app();
    data["writable"] = json!(false);
    data["items"][0]["enabled"] = json!(false);
    for args in [
        &["add", "--template", "missing"][..],
        &["add", "--template", "membership"],
        &["edit", "--id", "unknown", "--enabled", "true"],
        &["edit", "--id", "app-own-123"],
        &["init-test", "--id", "app-own-123"],
        &["init-test", "--id", "../other"],
        &["add", "--template", "membership", "--label", "Mixed"],
        &["add", "--label", "Missing question"],
    ] {
        assert!(run(root.path(), args, data.clone(), None).is_err());
    }
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[test]
fn starter_fails_by_default_and_preserves_user_edits() {
    let root = tempdir().unwrap();
    let args = ["init-test", "--id", "app-own-123"];
    let result = run(root.path(), &args, app(), None).unwrap();
    assert_eq!(result["created"], TEST);
    let file = root.path().join(TEST);
    let starter = fs::read_to_string(&file).unwrap();
    assert!(starter.contains("(): void =>"));
    assert!(starter.contains("assert.fail("));
    assert!(!starter.contains("Text that must stay out"));
    fs::write(&file, "user edit").unwrap();
    assert!(run(root.path(), &args, app(), None).is_err());
    assert_eq!(fs::read_to_string(file).unwrap(), "user edit");
}

#[test]
fn refuses_legacy_test_paths_without_writing_a_starter() {
    let root = tempdir().unwrap();
    let mut data = app();
    data["items"][0]["testPath"] = json!(TEST.replace(".test.ts", ".test.mjs"));
    let err = run(
        root.path(),
        &["init-test", "--id", "app-own-123"],
        data,
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains(".test.ts"));
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[test]
fn rejects_unexpected_server_paths_before_creation() {
    let root = tempdir().unwrap();
    for path in [
        format!("/{TEST}"),
        TEST.replace("0123", "../0"),
        TEST.to_uppercase(),
        TEST.replace("0123", "abcdx"),
        TEST.replace(".test.ts", ".test.js"),
        TEST.replace(".test.ts", ".test.mts"),
        TEST.replace(".test.ts", ".ts"),
        TEST.replace(".test.ts", ".test.ts.mjs"),
        TEST.replace("0123", "a\\bc"),
    ] {
        assert!(create_starter(root.path(), &path).is_err());
    }
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn refuses_linked_test_directories() {
    let root = tempdir().unwrap();
    let other = tempdir().unwrap();
    fs::create_dir_all(root.path().join(".forklaunch/regression")).unwrap();
    std::os::unix::fs::symlink(
        other.path(),
        root.path().join(".forklaunch/regression/controls"),
    )
    .unwrap();
    assert!(create_starter(root.path(), TEST).is_err());
    assert!(other.path().read_dir().unwrap().next().is_none());
}
