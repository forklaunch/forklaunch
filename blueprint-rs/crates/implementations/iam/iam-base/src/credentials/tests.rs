use super::*;
#[test]
fn salted_hashes_are_distinct_and_reject_wrong_passwords_and_bad_encodings() {
    let first = hash_password("correct-password").unwrap();
    let second = hash_password("correct-password").unwrap();
    if crypto::fips_build() {
        assert!(first.starts_with("$pbkdf2-sha256$i=600000$"));
    } else {
        assert!(first.starts_with("$argon2id$"));
    }
    assert_ne!(first, second);
    assert!(!first.contains("correct-password"));
    assert!(verify_password("correct-password", &first));
    assert!(!verify_password("wrong", &first));
    assert!(!verify_password("correct-password", "correct-password"));
    assert!(!verify_password("correct-password", "$argon2id$malformed"));
    assert!(!needs_rehash(&first));
}

#[test]
fn both_encodings_verify_in_every_build() {
    let argon = hash_password_argon2("pw").unwrap();
    let pbkdf2 = hash_password_pbkdf2("pw").unwrap();
    assert!(verify_password("pw", &argon));
    assert!(verify_password("pw", &pbkdf2));
    assert!(!verify_password("px", &argon));
    assert!(!verify_password("px", &pbkdf2));
    // An existing Argon2 hash is upgraded only by a FIPS build.
    assert_eq!(needs_rehash(&argon), crypto::fips_build());
    assert!(!needs_rehash(&pbkdf2));
}

#[test]
fn pbkdf2_matches_the_reference_vector_and_refuses_tampering() {
    // PBKDF2-HMAC-SHA-256("password", "saltsaltsaltsalt", 1) computed with
    // Python's hashlib, encoded in this module's format.
    let salt = STANDARD_NO_PAD.encode(b"saltsaltsaltsalt");
    let mut expected = [0_u8; 32];
    crypto::pbkdf2_hmac_sha256(b"password", b"saltsaltsaltsalt", 1, &mut expected).unwrap();
    let encoded = format!(
        "$pbkdf2-sha256$i=1${salt}${}",
        STANDARD_NO_PAD.encode(expected)
    );
    assert!(verify_password("password", &encoded));
    // A FIPS build upgrades a hash below the current work factor.
    assert_eq!(needs_rehash(&encoded), crypto::fips_build());
    for bad in [
        "$pbkdf2-sha256$i=0$c2FsdHNhbHRzYWx0c2FsdA$AAAA",
        "$pbkdf2-sha256$i=99999999$c2FsdHNhbHRzYWx0c2FsdA$AAAA",
        "$pbkdf2-sha256$i=1$c2FsdA$AAAA",
        "$pbkdf2-sha256$i=1",
    ] {
        assert!(!verify_password("password", bad));
    }
    let hex: String = expected.iter().fold(String::new(), |mut hex, b| {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
        hex
    });
    assert_eq!(
        hex,
        "b13d6697e99cd6d1745da097ee03e4be501341e76fe9161a788de3d4cd0be219"
    );
}

const VECTORS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../framework-rs/parity/iam-auth-conformance/vectors/"
);

fn vector_file(name: &str) -> serde_json::Value {
    let text = std::fs::read_to_string(format!("{VECTORS}{name}")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn canonical_hash_matches_the_contract_format_and_nfkc() {
    let hash = hash_password_canonical("café-Å").unwrap();
    let pattern =
        regex::Regex::new(r"^\$pbkdf2-sha256\$i=600000\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}$")
            .unwrap();
    assert!(pattern.is_match(&hash), "{hash}");
    assert!(is_canonical(&hash));
    // Decomposed input normalizes to the same bytes.
    assert!(verify_password("cafe\u{301}-A\u{30a}", &hash));
    assert!(!verify_password("cafe-A", &hash));
}

#[test]
fn fips_password_vectors_verify_and_report_rehash() {
    let file = vector_file("fips-passwords.json");
    let password = file["password"].as_str().unwrap();
    let wrong = file["wrongPassword"].as_str().unwrap();
    for vector in file["vectors"].as_array().unwrap() {
        let hash = vector["hash"].as_str().unwrap();
        let format = vector["format"].as_str().unwrap();
        assert!(verify_password(password, hash), "{format} verifies");
        assert!(
            !verify_password(wrong, hash),
            "{format} rejects the wrong password"
        );
        assert_eq!(
            !is_canonical(hash),
            vector["rehashOnSignIn"].as_bool().unwrap(),
            "{format} rehash"
        );
    }
}

#[test]
fn better_auth_scrypt_vectors_verify_with_nfkc() {
    let file = vector_file("better-auth-passwords.json");
    for vector in file["vectors"].as_array().unwrap() {
        let hash = vector["hash"].as_str().unwrap();
        for (candidate, expected) in vector["verify"].as_object().unwrap() {
            assert_eq!(
                verify_password(candidate, hash),
                expected.as_bool().unwrap(),
                "{}: {candidate:?}",
                vector["note"]
            );
        }
        assert!(!is_canonical(hash));
    }
    for malformed in file["malformedHashesMustFail"].as_array().unwrap() {
        let malformed = malformed.as_str().unwrap();
        assert!(
            !verify_password("test-only-password", malformed),
            "{malformed:?}"
        );
        assert!(!verify_password("", malformed), "{malformed:?}");
    }
}

#[test]
fn pre_nfkc_rust_hashes_still_verify_with_raw_bytes() {
    // A hash written by the Rust branch before NFKC over decomposed input.
    let decomposed = "cafe\u{301}";
    let salt = *b"0123456789abcdef";
    let mut key = [0_u8; 32];
    crypto::pbkdf2_hmac_sha256(decomposed.as_bytes(), &salt, 1000, &mut key).unwrap();
    let hash = format!(
        "$pbkdf2-sha256$i=1000${}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(key)
    );
    assert!(verify_password(decomposed, &hash));
    assert!(!is_canonical(&hash));
    // The PHC `,l=32` parameter form is accepted.
    assert!(verify_password(
        decomposed,
        &hash.replace("i=1000$", "i=1000,l=32$")
    ));
}
