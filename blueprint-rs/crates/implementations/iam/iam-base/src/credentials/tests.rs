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
    let hex = expected.iter().fold(String::new(), |mut out, b| {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
        out
    });
    assert_eq!(
        hex,
        "b13d6697e99cd6d1745da097ee03e4be501341e76fe9161a788de3d4cd0be219"
    );
}
