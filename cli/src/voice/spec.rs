//! The checks a call flow file must pass (`.forklaunch/voice/<name>.yaml`).
//!
//! THE SAME RULES ARE IN THE PLATFORM (forklaunch-platform
//! `src/modules/managed-apps/domain/services/voice-flow-spec.ts`), which
//! refuses at deploy what this refuses locally. Both are checked against the
//! same fixture file (`fixtures/cases.json` here,
//! `__test__/__fixtures__/voice-flows/cases.json` there, byte-identical):
//! change a rule in both, and the fixtures with it. The messages are part of
//! the contract; the fixtures compare the first one exactly.
//!
//! v1 steps, on purpose few: say, ask (one keypress), branch, set (a value
//! returned to the app when the call ends), hangup. No transfer, no
//! forwarding, no Lambda, no queues, no recording switches.

use std::collections::BTreeSet;

use regex::Regex;
use serde_json::{Map, Value};

const MAX_DESCRIPTION_LENGTH: usize = 200;
const MAX_INPUTS: usize = 20;
const MAX_INPUT_LENGTH: i64 = 256;
const MAX_ENUM_VALUES: usize = 50;
const MAX_TEXT_LENGTH: usize = 1000;
const MAX_ASK_OPTIONS: usize = 12;
const MAX_TIMEOUT_SECONDS: i64 = 30;
const MAX_CASES: usize = 12;
const MAX_SET_ENTRIES: usize = 10;
const MAX_RESULT_LENGTH: usize = 256;
const MAX_STEPS: usize = 100;
const MAX_BRANCH_DEPTH: usize = 4;
const MAX_CONCURRENT_CALLS: i64 = 100;
const MAX_MONTHLY_MINUTES: i64 = 1_000_000;

pub(crate) const STEP_KINDS: &[&str] = &["say", "ask", "branch", "set", "hangup"];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// Flow names: what `infra add <component> voice --flow <name>` takes and the
/// file is named after.
pub(crate) fn is_flow_name(name: &str) -> bool {
    re(r"^[a-z][a-z0-9_-]{0,63}$").is_match(name)
}

/// Length as the platform (JavaScript) counts it: UTF-16 code units.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A whole number, as JavaScript's `Number.isInteger` sees it.
fn integer(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    value
        .as_f64()
        .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15)
        .map(|f| f as i64)
}

fn sorted_keys(map: &Map<String, Value>) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys
}

/// The input names a text refers to with `{{name}}`, in order.
pub(crate) fn placeholders(text: &str) -> Vec<String> {
    re(r"\{\{([^{}]*)\}\}")
        .captures_iter(text)
        .map(|c| c[1].trim().to_string())
        .collect()
}

struct Walk<'a> {
    problems: Vec<String>,
    inputs: &'a Map<String, Value>,
    steps: usize,
}

/// `None`: no ask before this point; `Some(None)`: an ask whose options are
/// invalid (already reported); `Some(Some(keys))`: the last ask's keys.
type AskScope = Option<Option<Vec<String>>>;

/// Every problem with a flow file, in a fixed order (the platform reports
/// the same ones, in the same order). Empty: the flow is valid.
pub(crate) fn voice_flow_problems(input: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(flow) = input.as_object() else {
        return vec!["flow: must be an object".to_string()];
    };
    for key in sorted_keys(flow) {
        if !["name", "description", "inputs", "limits", "steps"].contains(&key.as_str()) {
            problems.push(format!("flow: unknown field '{key}'"));
        }
    }
    if !flow
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(is_flow_name)
    {
        problems.push(
            "name: must be lowercase letters, digits, _ or - (starting with a letter, max 64)"
                .to_string(),
        );
    }
    if let Some(description) = flow.get("description") {
        if !description
            .as_str()
            .is_some_and(|d| js_len(d) <= MAX_DESCRIPTION_LENGTH)
        {
            problems.push("description: must be a string of at most 200 characters".to_string());
        }
    }

    let empty = Map::new();
    let inputs = match flow.get("inputs") {
        None => Some(&empty),
        Some(Value::Object(map)) => Some(map),
        Some(_) => None,
    };
    match inputs {
        None => problems.push("inputs: must be an object of input name -> {type, ...}".to_string()),
        Some(map) => {
            if map.len() > MAX_INPUTS {
                problems.push("inputs: at most 20 inputs".to_string());
            }
            for name in sorted_keys(map) {
                input_problems(name, &map[name], &mut problems);
            }
        }
    }

    if let Some(limits) = flow.get("limits") {
        limits_problems(limits, &mut problems);
    }

    let mut walk = Walk {
        problems,
        inputs: inputs.unwrap_or(&empty),
        steps: 0,
    };
    match flow.get("steps").and_then(Value::as_array) {
        Some(steps) if !steps.is_empty() => {
            steps_problems(steps, "steps", None, 0, &mut walk);
            if walk.steps > MAX_STEPS {
                walk.problems
                    .push("steps: at most 100 steps in all".to_string());
            }
        }
        _ => walk
            .problems
            .push("steps: must be a non-empty list of steps".to_string()),
    }
    walk.problems
}

fn input_problems(name: &str, value: &Value, problems: &mut Vec<String>) {
    let path = format!("inputs.{name}");
    if !re(r"^[A-Za-z][A-Za-z0-9_]{0,63}$").is_match(name) {
        problems.push(format!(
            "{path}: input names are letters, digits or _ (starting with a letter, max 64)"
        ));
        return;
    }
    if name.to_lowercase().starts_with("fl_") {
        problems.push(format!(
            "{path}: names starting with 'fl_' are reserved for the platform"
        ));
        return;
    }
    let Some(input) = value.as_object() else {
        problems.push(format!("{path}: must be an object with a type"));
        return;
    };
    for key in sorted_keys(input) {
        if !["type", "maxLength", "values"].contains(&key.as_str()) {
            problems.push(format!("{path}: unknown field '{key}'"));
        }
    }
    let kind = input.get("type").and_then(Value::as_str);
    let Some(kind) = kind.filter(|k| ["string", "number", "enum"].contains(k)) else {
        problems.push(format!("{path}.type: must be string, number or enum"));
        return;
    };
    if let Some(max) = input.get("maxLength") {
        if kind != "string" {
            problems.push(format!(
                "{path}.maxLength: only string inputs take maxLength"
            ));
        } else if !integer(max).is_some_and(|n| (1..=MAX_INPUT_LENGTH).contains(&n)) {
            problems.push(format!(
                "{path}.maxLength: must be an integer from 1 to 256"
            ));
        }
    }
    if kind == "enum" {
        let enum_value = re(r"^[A-Za-z0-9_-]{1,64}$");
        let ok = input
            .get("values")
            .and_then(Value::as_array)
            .is_some_and(|values| {
                let strings: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
                !values.is_empty()
                    && values.len() <= MAX_ENUM_VALUES
                    && strings.len() == values.len()
                    && strings.iter().all(|v| enum_value.is_match(v))
                    && strings.iter().collect::<BTreeSet<_>>().len() == strings.len()
            });
        if !ok {
            problems.push(format!(
                "{path}.values: an enum needs 1 to 50 distinct values of letters, digits, _ or - (max 64 each)"
            ));
        }
    } else if input.contains_key("values") {
        problems.push(format!("{path}.values: only enum inputs take values"));
    }
}

fn limits_problems(limits: &Value, problems: &mut Vec<String>) {
    let Some(limits) = limits.as_object() else {
        problems.push("limits: must be an object".to_string());
        return;
    };
    for key in sorted_keys(limits) {
        if !["maxConcurrentCalls", "monthlyMinutes"].contains(&key.as_str()) {
            problems.push(format!("limits: unknown field '{key}'"));
        }
    }
    for (key, max) in [
        ("maxConcurrentCalls", MAX_CONCURRENT_CALLS),
        ("monthlyMinutes", MAX_MONTHLY_MINUTES),
    ] {
        if let Some(value) = limits.get(key) {
            if !integer(value).is_some_and(|n| (1..=max).contains(&n)) {
                problems.push(format!("limits.{key}: must be an integer from 1 to {max}"));
            }
        }
    }
}

fn text_problems(path: &str, value: &Value, max: usize, walk: &mut Walk) {
    let Some(text) = value
        .as_str()
        .filter(|t| !t.trim().is_empty() && js_len(t) <= max)
    else {
        walk.problems
            .push(format!("{path}: must be text of 1 to {max} characters"));
        return;
    };
    if text.contains("$.") {
        walk.problems.push(format!(
            "{path}: '$.' is reserved; use {{{{input}}}} to read an input"
        ));
        return;
    }
    for name in placeholders(text) {
        if !walk.inputs.contains_key(&name) {
            walk.problems
                .push(format!("{path}: unknown input '{name}' in {{{{{name}}}}}"));
        }
    }
}

fn steps_problems(
    steps: &[Value],
    path: &str,
    inherited_ask: AskScope,
    depth: usize,
    walk: &mut Walk,
) {
    let mut ask = inherited_ask;
    for (index, step) in steps.iter().enumerate() {
        let at = format!("{path}[{index}]");
        walk.steps += 1;
        let kind = step
            .as_object()
            .filter(|s| s.len() == 1)
            .and_then(|s| s.keys().next())
            .filter(|k| STEP_KINDS.contains(&k.as_str()));
        let Some(kind) = kind else {
            walk.problems.push(format!(
                "{at}: a step is one of say, ask, branch, set, hangup"
            ));
            continue;
        };
        let body = &step[kind.as_str()];
        match kind.as_str() {
            "say" => text_problems(&format!("{at}.say"), body, MAX_TEXT_LENGTH, walk),
            "ask" => ask = Some(ask_problems(&format!("{at}.ask"), body, walk)),
            "branch" => branch_problems(&format!("{at}.branch"), body, &ask, depth + 1, walk),
            "set" => set_problems(&format!("{at}.set"), body, walk),
            _ => {
                if body != &Value::Bool(true) {
                    walk.problems.push(format!("{at}.hangup: must be true"));
                } else if index != steps.len() - 1 {
                    walk.problems.push(format!(
                        "{at}: nothing runs after hangup; it must be the last step of its list"
                    ));
                }
            }
        }
    }
}

fn ask_problems(path: &str, body: &Value, walk: &mut Walk) -> Option<Vec<String>> {
    let Some(ask) = body.as_object() else {
        walk.problems
            .push(format!("{path}: must be an object with prompt and options"));
        return None;
    };
    for key in sorted_keys(ask) {
        if !["prompt", "options", "timeoutSeconds"].contains(&key.as_str()) {
            walk.problems.push(format!("{path}: unknown field '{key}'"));
        }
    }
    text_problems(
        &format!("{path}.prompt"),
        ask.get("prompt").unwrap_or(&Value::Null),
        MAX_TEXT_LENGTH,
        walk,
    );
    let key = re(r"^[0-9*#]$");
    let options: Option<Vec<String>> =
        ask.get("options")
            .and_then(Value::as_array)
            .and_then(|values| {
                let strings: Vec<String> = values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
                let valid = !values.is_empty()
                    && values.len() <= MAX_ASK_OPTIONS
                    && strings.len() == values.len()
                    && strings.iter().all(|o| key.is_match(o))
                    && strings.iter().collect::<BTreeSet<_>>().len() == strings.len();
                valid.then_some(strings)
            });
    if options.is_none() {
        walk.problems.push(format!(
            "{path}.options: must be 1 to 12 distinct keys, each one of 0-9, * or #"
        ));
    }
    if let Some(timeout) = ask.get("timeoutSeconds") {
        if !integer(timeout).is_some_and(|n| (1..=MAX_TIMEOUT_SECONDS).contains(&n)) {
            walk.problems.push(format!(
                "{path}.timeoutSeconds: must be an integer from 1 to 30"
            ));
        }
    }
    options
}

fn branch_problems(path: &str, body: &Value, ask: &AskScope, depth: usize, walk: &mut Walk) {
    if depth > MAX_BRANCH_DEPTH {
        walk.problems
            .push(format!("{path}: branches nest at most 4 deep"));
        return;
    }
    let Some(branch) = body.as_object() else {
        walk.problems
            .push(format!("{path}: must be an object with on and cases"));
        return;
    };
    for key in sorted_keys(branch) {
        if !["on", "cases", "default"].contains(&key.as_str()) {
            walk.problems.push(format!("{path}: unknown field '{key}'"));
        }
    }
    // The values a case may match, or None when anything goes.
    let mut allowed: Option<Vec<String>> = None;
    let mut what = "";
    let on = branch.get("on").and_then(Value::as_str);
    match on {
        Some("keypress") => match ask {
            None => walk
                .problems
                .push(format!("{path}.on: keypress needs an ask step before it")),
            Some(Some(options)) => {
                allowed = Some(options.clone());
                what = "the ask's options";
            }
            Some(None) => {}
        },
        Some(name) if walk.inputs.contains_key(name) => {
            let input = &walk.inputs[name];
            if input.get("type").and_then(Value::as_str) == Some("enum") {
                if let Some(values) = input.get("values").and_then(Value::as_array) {
                    allowed = Some(
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect(),
                    );
                    what = "the input's values";
                }
            }
        }
        _ => walk
            .problems
            .push(format!("{path}.on: must be keypress or a declared input")),
    }
    match branch.get("cases").and_then(Value::as_object) {
        Some(cases) if (1..=MAX_CASES).contains(&cases.len()) => {
            for value in sorted_keys(cases) {
                let at = format!("{path}.cases.{value}");
                if let Some(allowed) = &allowed {
                    if !allowed.contains(value) {
                        walk.problems
                            .push(format!("{at}: '{value}' is not one of {what}"));
                    }
                }
                match cases[value].as_array() {
                    Some(arm) if !arm.is_empty() => {
                        steps_problems(arm, &at, ask.clone(), depth, walk)
                    }
                    _ => walk
                        .problems
                        .push(format!("{at}: must be a non-empty list of steps")),
                }
            }
        }
        _ => walk
            .problems
            .push(format!("{path}.cases: must map 1 to 12 values to steps")),
    }
    if let Some(default) = branch.get("default") {
        match default.as_array() {
            Some(arm) if !arm.is_empty() => {
                steps_problems(arm, &format!("{path}.default"), ask.clone(), depth, walk)
            }
            _ => walk
                .problems
                .push(format!("{path}.default: must be a non-empty list of steps")),
        }
    }
}

fn set_problems(path: &str, body: &Value, walk: &mut Walk) {
    let Some(set) = body
        .as_object()
        .filter(|s| (1..=MAX_SET_ENTRIES).contains(&s.len()))
    else {
        walk.problems
            .push(format!("{path}: must set 1 to 10 results"));
        return;
    };
    let result_name = re(r"^[a-z][a-z0-9_]{0,39}$");
    for key in sorted_keys(set) {
        if !result_name.is_match(key) {
            walk.problems.push(format!(
                "{path}: result names are lowercase letters, digits or _ (starting with a letter, max 40)"
            ));
            continue;
        }
        text_problems(&format!("{path}.{key}"), &set[key], MAX_RESULT_LENGTH, walk);
    }
}

/// The names of a valid flow's inputs, sorted (for `voice flows list`).
pub(crate) fn input_names(flow: &Value) -> Vec<String> {
    let mut names: Vec<String> = flow
        .get("inputs")
        .and_then(Value::as_object)
        .map(|inputs| inputs.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Fixtures {
        cases: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        flow: Value,
        #[serde(rename = "firstError")]
        first_error: Option<String>,
    }

    /// The fixtures the platform checks too (byte-identical copy).
    #[test]
    fn matches_the_shared_fixtures() {
        let fixtures: Fixtures = serde_json::from_str(include_str!("fixtures/cases.json")).unwrap();
        assert!(fixtures.cases.len() > 30);
        for case in fixtures.cases {
            let problems = voice_flow_problems(&case.flow);
            assert_eq!(
                problems.first().cloned(),
                case.first_error,
                "case '{}': all problems {problems:?}",
                case.name
            );
        }
    }

    #[test]
    fn reads_placeholders() {
        assert_eq!(
            placeholders("Hi {{ a }} and {{b}}, not {c}"),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn integers_as_javascript_sees_them() {
        assert_eq!(integer(&serde_json::json!(5)), Some(5));
        assert_eq!(integer(&serde_json::json!(5.0)), Some(5));
        assert_eq!(integer(&serde_json::json!(5.5)), None);
        assert_eq!(integer(&serde_json::json!("5")), None);
    }

    #[test]
    fn the_schema_lists_the_same_step_kinds() {
        let schema: Value = serde_json::from_str(include_str!("flow.schema.json")).unwrap();
        let mut kinds: Vec<String> = schema["$defs"]["step"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["required"][0].as_str().unwrap().to_string())
            .collect();
        kinds.sort();
        let mut expected: Vec<String> = STEP_KINDS.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(kinds, expected);
    }
}
