//! Whether anybody is there to answer a prompt, and what to do when nobody is.
//!
//! People drive the CLI through coding agents, CI and spawned processes as
//! often as from a terminal. A prompt in those runs either reads EOF and
//! crashes ("Error: EOF", "IO error: not a terminal") or, in a validation
//! loop, spins forever. So every prompt goes through here:
//!
//! - [`is_interactive`] is false when stdin is not a terminal, when `CI` or
//!   `FORKLAUNCH_NONINTERACTIVE` is set (to anything but `0`/`false`). There
//!   is deliberately no global `--non-interactive` flag: a global boolean
//!   shows up in every subcommand's `ArgMatches::ids()`, which several
//!   commands use to tell "no flags given" from "some flags given".
//! - Without a person, a prompt with a safe, documented default uses it; any
//!   other prompt fails at once with one line naming the flag that answers it
//!   ([`missing_flag`]).
//! - A destructive prompt never defaults to yes ([`confirm_destructive`]).

use std::{
    io::IsTerminal,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, anyhow, bail};
use dialoguer::{Confirm, Select, theme::ColorfulTheme};

static FORCED_NON_INTERACTIVE: AtomicBool = AtomicBool::new(false);

/// Turn every prompt off for the rest of the process (tests).
#[cfg(test)]
pub(crate) fn force_non_interactive() {
    FORCED_NON_INTERACTIVE.store(true, Ordering::SeqCst);
}

fn env_says_non_interactive(value: Option<String>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        !v.is_empty() && v != "0" && v != "false"
    })
}

/// Whether the environment, without looking at stdin, rules prompts out.
fn non_interactive_requested() -> bool {
    FORCED_NON_INTERACTIVE.load(Ordering::SeqCst)
        || env_says_non_interactive(std::env::var("FORKLAUNCH_NONINTERACTIVE").ok())
        || env_says_non_interactive(std::env::var("CI").ok())
}

/// True only when a person can answer a prompt.
pub(crate) fn is_interactive() -> bool {
    !non_interactive_requested() && std::io::stdin().is_terminal()
}

/// The one line a prompt fails with when nobody can answer it.
///
/// `flag` is what answers the prompt, as the user would type it
/// (`--node-env <production|development>`, `--yes`, `<name>`).
pub(crate) fn missing_flag(flag: &str, question: &str) -> anyhow::Error {
    anyhow!("missing {flag}; no terminal to ask ({question})")
}

/// Fail with [`missing_flag`] unless a person is present.
pub(crate) fn require_interactive(flag: &str, question: &str) -> Result<()> {
    if is_interactive() {
        Ok(())
    } else {
        Err(missing_flag(flag, question))
    }
}

/// A yes/no question with a safe answer. Without a person, `default` is the
/// answer, so callers must only use this where `default` is harmless.
pub(crate) fn confirm(prompt: &str, default: bool) -> Result<bool> {
    if !is_interactive() {
        return Ok(default);
    }
    Ok(Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt(prompt)
        .default(default)
        .interact()?)
}

/// A yes/no question whose "yes" destroys something or cannot be undone.
///
/// `assume_yes` is the command's `--yes`/`--confirm` flag. Without it and
/// without a person, this fails naming `flag`; it never answers yes by itself.
pub(crate) fn confirm_destructive(prompt: &str, assume_yes: bool, flag: &str) -> Result<bool> {
    if assume_yes {
        return Ok(true);
    }
    if !is_interactive() {
        return Err(missing_flag(flag, prompt));
    }
    Ok(Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt(prompt)
        .default(false)
        .interact()?)
}

/// Pick one of `items`. Without a person, fails naming `flag`.
pub(crate) fn select<T: std::fmt::Display>(
    prompt: &str,
    items: &[T],
    default: usize,
    flag: &str,
) -> Result<usize> {
    if !is_interactive() {
        return Err(missing_flag(flag, prompt));
    }
    if items.is_empty() {
        bail!("nothing to choose from ({prompt})");
    }
    Ok(Select::with_theme(&ColorfulTheme::default())
        .with_prompt(prompt)
        .items(items)
        .default(default)
        .interact()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_style_values_turn_prompts_off() {
        for value in ["1", "true", "TRUE", "yes"] {
            assert!(env_says_non_interactive(Some(value.into())), "{value}");
        }
        for value in ["", "0", "false", "False"] {
            assert!(!env_says_non_interactive(Some(value.into())), "{value:?}");
        }
        assert!(!env_says_non_interactive(None));
    }

    #[test]
    fn the_failure_names_the_flag_on_one_line() {
        let message = missing_flag(
            "--node-env <production|development>",
            "Is this a production or development deployment?",
        )
        .to_string();
        assert!(
            message.starts_with("missing --node-env <production|development>; no terminal to ask")
        );
        assert!(!message.contains('\n'));
    }

    // `cargo test` runs without a terminal on stdin in CI; under
    // FORKLAUNCH_NONINTERACTIVE these hold everywhere.
    #[test]
    fn without_a_person_destructive_prompts_refuse_and_safe_ones_default() {
        force_non_interactive();
        assert!(!is_interactive());
        let error = confirm_destructive("Delete service 'records'?", false, "--yes").unwrap_err();
        assert!(error.to_string().starts_with("missing --yes;"));
        assert!(confirm_destructive("Delete?", true, "--yes").unwrap());
        assert!(confirm("Continue?", true).unwrap());
        assert!(!confirm("Overwrite?", false).unwrap());
        let error = select("Pick", &["a", "b"], 0, "--pick <a|b>").unwrap_err();
        assert!(error.to_string().contains("--pick <a|b>"));
    }
}
