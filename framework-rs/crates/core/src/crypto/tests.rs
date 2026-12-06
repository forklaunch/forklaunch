use super::*;

#[test]
fn known_answers() {
    // RFC 6234 / RFC 4231 test vectors.
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    // RFC 5869 A.1.
    let mut okm = [0_u8; 42];
    hkdf_sha256(
        &(0..=0x0c).collect::<Vec<u8>>(),
        &[0x0b; 22],
        &(0xf0..=0xf9).collect::<Vec<u8>>(),
        &mut okm,
    )
    .unwrap();
    assert_eq!(
        hex(&okm),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );
    // RFC 7914 / RFC 6070-style PBKDF2-HMAC-SHA-256 vector.
    let mut dk = [0_u8; 32];
    pbkdf2_hmac_sha256(b"password", b"salt", 1, &mut dk).unwrap();
    assert_eq!(
        hex(&dk),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert!(pbkdf2_hmac_sha256_verify(b"password", b"salt", 1, &dk));
    assert!(!pbkdf2_hmac_sha256_verify(b"passwore", b"salt", 1, &dk));
}

#[test]
fn hkdf_empty_salt_is_zero_salt() {
    let mut a = [0_u8; 32];
    let mut b = [0_u8; 32];
    hkdf_sha256(&[], b"ikm", b"info", &mut a).unwrap();
    hkdf_sha256(&[0_u8; 32], b"ikm", b"info", &mut b).unwrap();
    assert_eq!(a, b);
}

#[test]
fn aes_gcm_round_trip_and_tamper() {
    let key = [7_u8; 32];
    let nonce = [1_u8; 12];
    let sealed = aes256gcm_seal(&key, nonce, b"aad", b"hello").unwrap();
    assert_eq!(
        aes256gcm_open(&key, nonce, b"aad", &sealed).unwrap(),
        b"hello"
    );
    let mut bad = sealed.clone();
    bad[0] ^= 1;
    assert!(aes256gcm_open(&key, nonce, b"aad", &bad).is_err());
    assert!(aes256gcm_open(&key, nonce, b"other", &sealed).is_err());
    assert!(aes256gcm_open(&key, nonce, b"aad", &sealed[..10]).is_err());
}

#[test]
fn random_nonce_seal_opens_with_the_returned_nonce() {
    let key = [7_u8; 32];
    let (nonce, sealed) = aes256gcm_seal_random_nonce(&key, b"aad", b"hello").unwrap();
    assert_eq!(sealed.len(), 5 + AES_GCM_TAG_LEN);
    assert_eq!(
        aes256gcm_open(&key, nonce, b"aad", &sealed).unwrap(),
        b"hello"
    );
    let (other, _) = aes256gcm_seal_random_nonce(&key, b"aad", b"hello").unwrap();
    assert_ne!(nonce, other);
    assert!(aes256gcm_seal_random_nonce(&key[..16], b"aad", b"hello").is_err());
}

#[test]
fn hmac_verify_is_exact() {
    let tag = hmac_sha256(b"k", b"m");
    let mut mac = HmacSha256::new(b"k");
    mac.update(b"m");
    assert!(mac.clone().verify(&tag));
    assert!(!mac.verify(&tag[..31]));
}

#[cfg(feature = "fips")]
#[test]
fn fips_module_is_active() {
    assert!(fips_build());
    assert_fips().unwrap();
    assert!(fips_active());
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}
