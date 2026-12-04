use std::{collections::HashMap, io::Write};

use anyhow::{Result, bail};
use clap::ArgMatches;
use dialoguer::{FuzzySelect, Input, MultiSelect, theme::ColorfulTheme};
use rustyline::{
    Editor,
    completion::{Completer, Pair},
    history::DefaultHistory,
};
use rustyline_derive::{Helper, Highlighter, Hinter, Validator};
use termcolor::{StandardStream, WriteColor};

#[derive(Helper, Hinter, Validator, Highlighter)]
pub(crate) struct ArrayCompleter {
    options: Vec<String>,
}

impl Completer for ArrayCompleter {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let current_line = line.split(',').last().unwrap_or(line).trim();
        let matches: Vec<Pair> = self
            .options
            .iter()
            .filter(|option| option.starts_with(current_line))
            .map(|option| Pair {
                display: option.clone(),
                replacement: option.clone(),
            })
            .collect();
        Ok((pos - current_line.len(), matches))
    }
}

/// How a user passes `matches_key` on the command line. Positional
/// arguments are named `name` across the CLI; everything else is a long flag
/// spelled like its id with `-` for `_`.
pub(crate) fn flag_for_key(matches_key: &str, valid_options: Option<&[&str]>) -> String {
    let flag = match matches_key {
        "name" => "<name> (positional argument)".to_string(),
        "new-name" => "-N <name>".to_string(),
        "base_path" => "--path <dir>".to_string(),
        other => format!("--{}", other.replace('_', "-")),
    };
    match valid_options {
        Some(options) if !options.is_empty() && options.len() <= 8 => {
            format!("{flag} <{}>", options.join("|"))
        }
        _ => flag,
    }
}

pub(crate) fn prompt_without_validation(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches_key: &str,
    matches: &ArgMatches,
    prompt: &str,
    valid_options: Option<&[&str]>,
) -> Result<String> {
    prompt_with_validation(
        line_editor,
        stdout,
        matches_key,
        matches,
        prompt,
        valid_options,
        |_| true,
        |_| "".to_string(),
    )
}

/// A yes/no question answered with a line of text; "yes" is what `flag`
/// says up front. Without a person it fails naming `flag`, so it never
/// answers yes on anyone's behalf.
pub(crate) fn prompt_for_confirmation(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    prompt: &str,
    flag: &str,
) -> Result<bool> {
    if !crate::core::interactive::is_interactive() {
        return Err(crate::core::interactive::missing_flag(flag, prompt.trim()));
    }
    let confirmation = line_editor.readline(prompt)?;
    Ok(confirmation.trim().to_lowercase().starts_with("y"))
}

pub(crate) fn prompt_with_validation<ErrorFunction, ValidatorFunction>(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches_key: &str,
    matches: &ArgMatches,
    prompt: &str,
    valid_options: Option<&[&str]>,
    validator: ValidatorFunction,
    error_message: ErrorFunction,
) -> Result<String>
where
    ErrorFunction: Fn(&str) -> String,
    ValidatorFunction: Fn(&str) -> bool,
{
    loop {
        let mut continue_loop = true;
        let input = match matches.try_get_one::<String>(matches_key).ok().flatten() {
            Some(val) => {
                continue_loop = false;
                val.to_string()
            }
            None => {
                // Refuse to enter an interactive prompt when stdin is not a TTY (CI, a
                // spawned process with a closed/ignored stdin, etc). dialoguer's
                // `interact()/interact_text()` read EOF instantly on a dead stdin and the
                // validation-retry loop then spins at 100% CPU forever — a single
                // `forklaunch init router` was observed pegging a core for tens of minutes.
                // A required value can't be defaulted, so bail with an actionable message.
                if !crate::core::interactive::is_interactive() {
                    return Err(crate::core::interactive::missing_flag(
                        &flag_for_key(matches_key, valid_options),
                        prompt,
                    ));
                }
                if let Some(options) = valid_options {
                    let completer = ArrayCompleter {
                        options: options.iter().map(|&s| s.to_string()).collect(),
                    };
                    line_editor.set_helper(Some(completer));
                    let prompt = if options.is_empty() {
                        format!("Enter {}: ", prompt)
                    } else {
                        format!("Enter {} [{}]: ", prompt, options.join(", "))
                    };
                    options[FuzzySelect::with_theme(&ColorfulTheme::default())
                        .with_prompt(prompt)
                        .items(options)
                        .default(0)
                        .interact()
                        .unwrap()]
                    .to_string()
                } else {
                    Input::with_theme(&ColorfulTheme::default())
                        .with_prompt(format!("Enter {}: ", prompt))
                        .validate_with({
                            |input: &String| -> Result<(), String> {
                                if validator(input) {
                                    Ok(())
                                } else {
                                    Err(error_message(input))
                                }
                            }
                        })
                        .interact_text()
                        .unwrap()
                }
            }
        };

        if validator(&input) {
            line_editor.set_helper(None);
            break Ok(input);
        }

        log_error!(stdout, "{}", error_message(&input));

        if !continue_loop {
            bail!(error_message(&input));
        }
    }
}

pub(crate) fn prompt_comma_separated_list(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    matches_key: &str,
    matches: &ArgMatches,
    valid_options: &[&str],
    active_options: Option<&[&str]>,
    prompt_text: &str,
    is_optional: bool,
) -> Result<Vec<String>> {
    match matches.try_get_many::<String>(matches_key).ok().flatten() {
        Some(values) => Ok(values.cloned().collect()),
        None => {
            // Non-interactive (no TTY): a MultiSelect here would spin at 100% CPU on a dead
            // stdin. An optional list (e.g. a router's infrastructure) simply has no
            // selection in that case — return empty so the command completes headlessly
            // instead of wedging; a required list cannot be defaulted, so bail.
            if !crate::core::interactive::is_interactive() {
                if is_optional {
                    return Ok(vec![]);
                }
                return Err(crate::core::interactive::missing_flag(
                    &flag_for_key(matches_key, Some(valid_options)),
                    prompt_text,
                ));
            }
            let completer = ArrayCompleter {
                options: valid_options.iter().map(|&s| s.to_string()).collect(),
            };
            line_editor.set_helper(Some(completer));
            let optional_text = if is_optional { " (optional)" } else { "" };
            let prompt = format!(
                "Enter {} (comma-separated, use space to select) [{}]{}: ",
                prompt_text,
                valid_options.join(", "),
                optional_text
            );

            let multi_select_theme = &ColorfulTheme::default();
            let mut multi_select = MultiSelect::with_theme(multi_select_theme).with_prompt(prompt);

            if let Some(active_options) = active_options {
                multi_select = multi_select.items(
                    valid_options
                        .iter()
                        .filter(|s| !active_options.contains(s))
                        .collect::<Vec<&&str>>()
                        .as_slice(),
                );
                // dialoguer 0.12 takes the item iterator by value; passing a
                // reference yields `&(T, bool)` where `(T, bool)` is required.
                multi_select = multi_select.items_checked(
                    active_options
                        .iter()
                        .map(|v| (*v, true))
                        .collect::<Vec<_>>(),
                );
            } else {
                multi_select = multi_select.items(valid_options);
            }

            let input = multi_select
                .interact()
                .unwrap()
                .into_iter()
                .map(|index| valid_options[index].to_string())
                .collect();

            Ok(input)
        }
    }
}

pub(crate) fn prompt_field_from_selections_with_validation(
    field_name: &str,
    current_value: Option<&String>,
    selected_options: &[&str],
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches: &clap::ArgMatches,
    prompt: &str,
    valid_values: Option<&[&str]>,
    validator: impl Fn(&str) -> bool,
    error_msg: impl Fn(&str) -> String,
) -> Result<Option<String>> {
    if selected_options.contains(&field_name) {
        if current_value.is_none() {
            Ok(Some(prompt_with_validation(
                line_editor,
                stdout,
                field_name,
                matches,
                prompt,
                valid_values,
                validator,
                error_msg,
            )?))
        } else {
            Ok(current_value.map(|v| v.to_string()))
        }
    } else {
        Ok(current_value.map(|v| v.to_string()))
    }
}

pub(crate) fn prompt_comma_separated_list_from_selections(
    field_name: &str,
    current_value: Option<Vec<String>>,
    selected_options: &[&str],
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    matches: &clap::ArgMatches,
    prompt: &str,
    valid_values: &[&str],
    active_values: Option<&[&str]>,
) -> Result<Option<Vec<String>>> {
    if selected_options.contains(&field_name) {
        if current_value.is_none() {
            Ok(Some(prompt_comma_separated_list(
                line_editor,
                field_name,
                matches,
                valid_values,
                active_values,
                prompt,
                false,
            )?))
        } else {
            Ok(current_value.map(|v| v.clone()))
        }
    } else {
        Ok(current_value)
    }
}

// New prompt functions that support pre-provided answers
pub(crate) fn prompt_with_validation_with_answers<ErrorFunction, ValidatorFunction>(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches_key: &str,
    matches: &ArgMatches,
    prompt: &str,
    valid_options: Option<&[&str]>,
    validator: ValidatorFunction,
    error_message: ErrorFunction,
    project_name: &str,
    prompts_map: &HashMap<String, HashMap<String, String>>,
) -> Result<String>
where
    ErrorFunction: Fn(&str) -> String,
    ValidatorFunction: Fn(&str) -> bool,
{
    if let Some(project_prompts) = prompts_map.get(project_name) {
        if let Some(pre_answer) = project_prompts.get(matches_key) {
            if validator(pre_answer) {
                log_ok!(
                    stdout,
                    "Using pre-provided answer for {}: {}",
                    matches_key,
                    pre_answer
                );
                return Ok(pre_answer.clone());
            } else {
                log_warn!(
                    stdout,
                    "Pre-provided answer '{}' for {} is invalid, prompting for input",
                    pre_answer,
                    matches_key
                );
            }
        }
    }

    require_answer(matches_key, matches, prompt, project_name)?;
    prompt_with_validation(
        line_editor,
        stdout,
        matches_key,
        matches,
        prompt,
        valid_options,
        validator,
        error_message,
    )
}

/// The `--prompts` JSON that answers `matches_key` for `project_name`.
fn prompts_flag(project_name: &str, matches_key: &str) -> String {
    format!("--prompts '{{\"{project_name}\":{{\"{matches_key}\":\"<value>\"}}}}'")
}

/// Sync-style prompts are answered by `--prompts` JSON, not by a flag of
/// their own. Without a person, fail naming that JSON.
fn require_answer(
    matches_key: &str,
    matches: &ArgMatches,
    prompt: &str,
    project_name: &str,
) -> Result<()> {
    let given = matches
        .try_get_one::<String>(matches_key)
        .ok()
        .flatten()
        .is_some();
    if given || crate::core::interactive::is_interactive() {
        return Ok(());
    }
    Err(crate::core::interactive::missing_flag(
        &prompts_flag(project_name, matches_key),
        prompt,
    ))
}

pub(crate) fn prompt_without_validation_with_answers(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    stdout: &mut StandardStream,
    matches_key: &str,
    matches: &ArgMatches,
    prompt: &str,
    valid_options: Option<&[&str]>,
    project_name: &str,
    prompts_map: &HashMap<String, HashMap<String, String>>,
) -> Result<String> {
    // Check if we have a pre-provided answer for this project and field
    if let Some(project_prompts) = prompts_map.get(project_name) {
        if let Some(pre_answer) = project_prompts.get(matches_key) {
            log_ok!(
                stdout,
                "Using pre-provided answer for {}: {}",
                matches_key,
                pre_answer
            );
            return Ok(pre_answer.clone());
        }
    }

    require_answer(matches_key, matches, prompt, project_name)?;
    prompt_without_validation(
        line_editor,
        stdout,
        matches_key,
        matches,
        prompt,
        valid_options,
    )
}

pub(crate) fn prompt_comma_separated_list_with_answers(
    line_editor: &mut Editor<ArrayCompleter, DefaultHistory>,
    matches_key: &str,
    matches: &ArgMatches,
    valid_options: &[&str],
    active_options: Option<&[&str]>,
    prompt_text: &str,
    is_optional: bool,
    project_name: &str,
    prompts_map: &HashMap<String, HashMap<String, String>>,
) -> Result<Vec<String>> {
    // Check if we have a pre-provided answer for this project and field
    if let Some(project_prompts) = prompts_map.get(project_name) {
        if let Some(pre_answer) = project_prompts.get(matches_key) {
            let values: Vec<String> = pre_answer
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            let invalid_values: Vec<&String> = values
                .iter()
                .filter(|v| !valid_options.contains(&v.as_str()))
                .collect();

            if invalid_values.is_empty() {
                return Ok(values);
            }
        }
    }

    if !is_optional
        && matches
            .try_get_many::<String>(matches_key)
            .ok()
            .flatten()
            .is_none()
    {
        require_answer(matches_key, matches, prompt_text, project_name)?;
    }
    prompt_comma_separated_list(
        line_editor,
        matches_key,
        matches,
        valid_options,
        active_options,
        prompt_text,
        is_optional,
    )
}

/// Whether the command was told yes up front (`--confirm`/`--yes`). Safe on
/// matches from a command that does not define the flag.
pub(crate) fn confirmed_by_flag(matches: &ArgMatches) -> bool {
    matches
        .try_get_one::<bool>("confirm")
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

/// What a `change` command with no change flags fails with when nobody can
/// pick from its menu: every option as the flag that sets it (`name` is
/// `-N` everywhere; the rest are long flags).
pub(crate) fn change_flags(options: &[&str]) -> String {
    let flags: Vec<String> = options
        .iter()
        .map(|option| match *option {
            "name" => "-N <name>".to_string(),
            other => format!("--{other}"),
        })
        .collect();
    format!("a change to make (one or more of {})", flags.join(", "))
}

#[cfg(test)]
mod non_interactive_tests {
    use super::*;

    #[test]
    fn prompt_keys_become_the_flags_that_answer_them() {
        assert_eq!(
            flag_for_key("database", Some(&["postgresql", "mongodb"])),
            "--database <postgresql|mongodb>"
        );
        assert_eq!(flag_for_key("name", None), "<name> (positional argument)");
        assert_eq!(flag_for_key("base_path", None), "--path <dir>");
        assert_eq!(flag_for_key("http-framework", None), "--http-framework");
    }

    #[test]
    fn sync_prompts_name_the_prompts_json() {
        assert_eq!(
            prompts_flag("records", "database"),
            r#"--prompts '{"records":{"database":"<value>"}}'"#
        );
    }

    #[test]
    fn change_menus_name_every_change_flag() {
        let message = change_flags(&["name", "database", "description"]);
        assert!(
            message.contains("-N <name>, --database, --description"),
            "{message}"
        );
    }
}
