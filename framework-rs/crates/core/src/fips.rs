//! The startup check that keeps FIPS builds and FIPS environments together.
//!
//! The platform sets `FORKLAUNCH_FIPS=1` in a FIPS environment and builds the
//! application with `--features fips`. Two mistakes are refused here, before
//! the process serves anything:
//!
//! - a binary built with `fips` whose AWS-LC module is not in FIPS mode (or
//!   whose TLS provider is not FIPS-only), and
//! - a binary built without `fips` started where `FORKLAUNCH_FIPS=1`, so a
//!   non-FIPS image can never run quietly in a FIPS environment.
//!
//! Called by the framework's server, telemetry and worker entry points; it
//! runs once per process.

use std::sync::OnceLock;

/// Exit status when the check fails (`EX_CONFIG`).
pub const FIPS_EXIT_CODE: i32 = 78;

/// Whether the environment asks for FIPS (`FORKLAUNCH_FIPS` set to `1`/`true`).
#[must_use]
pub fn fips_required_by_environment() -> bool {
    std::env::var("FORKLAUNCH_FIPS").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}

/// Whether this binary was built with the `fips` feature.
#[must_use]
pub const fn fips_build() -> bool {
    cfg!(feature = "fips")
}

/// The check, without exiting.
///
/// # Errors
/// Describes why this process must not start.
pub fn check() -> Result<(), String> {
    check_with(fips_required_by_environment())
}

fn check_with(required: bool) -> Result<(), String> {
    #[cfg(feature = "fips")]
    {
        // A FIPS build always proves its module, whatever the environment says.
        let _ = required;
        crate::crypto::assert_fips()
    }
    #[cfg(not(feature = "fips"))]
    {
        if required {
            Err(
                "FORKLAUNCH_FIPS=1 is set, but this binary was built without the `fips` \
                 feature, so its cryptography is not the FIPS 140-3 validated module. Rebuild \
                 with `cargo build --features fips` (the FIPS Rust build image does this)"
                    .to_owned(),
            )
        } else {
            Ok(())
        }
    }
}

/// [`check`], once per process; ends the process with a clear message when it
/// fails.
pub fn enforce() {
    static RESULT: OnceLock<Result<(), String>> = OnceLock::new();
    if let Err(message) = RESULT.get_or_init(check) {
        eprintln!("forklaunch: {message}. Refusing to start.");
        std::process::exit(FIPS_EXIT_CODE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_flag_matches_feature() {
        assert_eq!(fips_build(), cfg!(feature = "fips"));
    }

    #[cfg(not(feature = "fips"))]
    #[test]
    fn non_fips_build_refuses_only_when_the_environment_asks() {
        assert!(check_with(false).is_ok());
        let refusal = check_with(true).unwrap_err();
        assert!(refusal.contains("built without the `fips` feature"));
    }

    #[cfg(feature = "fips")]
    #[test]
    fn fips_build_passes_in_either_environment() {
        assert!(check_with(true).is_ok());
        assert!(check_with(false).is_ok());
    }
}
