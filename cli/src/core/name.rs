/// Whether `name` can name an application or one of its projects.
///
/// It must start with a letter and use only letters, digits, `-` and `_`.
/// Digits used to be refused outright; nothing downstream needs that. Each
/// name becomes a package name, a directory, a Docker Compose service, a
/// Rust crate and module, a TypeScript identifier (camel- or Pascal-cased) and
/// an environment variable prefix; the platform lowercases it to
/// `[a-z0-9_]` for shared-resource names (sanitizeToken in
/// shared-resource-partition.service). All of those accept digits anywhere
/// but first, which the leading letter rules out.
pub(crate) fn validate_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_alphabetic())
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::validate_name;

    #[test]
    fn digits_are_allowed_after_the_first_letter() {
        for name in ["app2", "records-v2", "my_app_3", "s3-sync", "a1"] {
            assert!(validate_name(name), "{name}");
        }
    }

    #[test]
    fn the_first_character_must_be_a_letter() {
        for name in ["2app", "-app", "_app", "9"] {
            assert!(!validate_name(name), "{name}");
        }
    }

    #[test]
    fn spaces_and_punctuation_are_refused() {
        for name in [
            "", "my app", "my\tapp", "my.app", "my/app", "my@app", "app!",
        ] {
            assert!(!validate_name(name), "{name:?}");
        }
    }

    #[test]
    fn what_was_allowed_before_still_is() {
        for name in ["my-app", "my_app", "MyApp", "records"] {
            assert!(validate_name(name), "{name}");
        }
    }
}
