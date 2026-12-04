// No private keys are committed: signing keys are generated per run, and the
// cross-language fixtures are public keys plus flattened JWS vectors whose
// signing keys were discarded.
use super::*;
use crate::auth::jwt::{Algorithm, verify_key_set};
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::json;

const NODE_PUBLIC_JWKS: &[u8] = include_bytes!("ml_dsa_fixtures/node-public.jwk.json");
const NODE_SIGNED_VECTOR: &[u8] = include_bytes!("ml_dsa_fixtures/node-signed.vector.json");

/// The compact JWS for an RFC 7515 flattened vector.
fn compact(vector: &[u8]) -> String {
    let vector: Value = serde_json::from_slice(vector).unwrap();
    format!(
        "{}.{}.{}",
        vector["protected"].as_str().unwrap(),
        vector["payload"].as_str().unwrap(),
        vector["signature"].as_str().unwrap()
    )
}

/// A seed-only ML-DSA-65 PKCS#8 PEM, byte for byte the form Node 26
/// `crypto` (OpenSSL 3.5) exports: version 0, id-ml-dsa-65
/// (2.16.840.1.101.3.4.3.18), then the 32-byte seed as `[0] IMPLICIT`.
fn node_style_pkcs8_pem(seed: &[u8; 32]) -> Vec<u8> {
    let mut der = vec![
        0x30, 0x34, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03,
        0x04, 0x03, 0x12, 0x04, 0x22, 0x80, 0x20,
    ];
    der.extend_from_slice(seed);
    format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    )
    .into_bytes()
}

fn validation() -> Validation {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.algorithms = vec![Algorithm::RS256, Algorithm::ES384, Algorithm::EdDSA];
    validation.set_issuer(&["https://issuer.fixture"]);
    validation.set_audience(&["fixture-api"]);
    validation.validate_nbf = true;
    validation.leeway = 0;
    validation
}

fn claims(changes: &Value) -> Value {
    let mut claims = json!({
        "sub": "user-1",
        "tenant_id": "tenant-a",
        "roles": ["member"],
        "permissions": ["users:read"],
        "iss": "https://issuer.fixture",
        "aud": "fixture-api",
        "iat": 1_764_806_400_u64,
        "exp": 4_102_444_800_u64,
        "jti": "6f1c1f4e-8c7e-4c55-a1a4-3bd3c8f8a001",
    });
    claims
        .as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    claims
}

fn set_for(key: &MlDsa65SigningKey) -> SplitKeySet {
    SplitKeySet::parse(&serde_json::to_vec(&json!({"keys": [key.public_jwk()]})).unwrap()).unwrap()
}

const PQ: &[PqAlgorithm] = &[PqAlgorithm::MlDsa65];

#[test]
fn sign_verify_round_trip_and_published_jwk_shape() {
    let key = MlDsa65SigningKey::generate("pq-key").unwrap();
    let jwk = key.public_jwk();
    assert_eq!(jwk["kty"], "AKP");
    assert_eq!(jwk["alg"], "ML-DSA-65");
    assert_eq!(jwk["kid"], "pq-key");
    assert_eq!(jwk["use"], "sig");
    assert!(jwk.get("priv").is_none());
    let public = URL_SAFE_NO_PAD
        .decode(jwk["pub"].as_str().unwrap())
        .unwrap();
    assert_eq!(public.len(), ML_DSA_65_PUBLIC_KEY_LEN);

    let token = key.sign(&claims(&json!({}))).unwrap();
    let (alg, kid) = peek_header(&token).unwrap();
    assert_eq!(
        (alg.as_str(), kid.as_deref()),
        ("ML-DSA-65", Some("pq-key"))
    );
    let verified: Value = verify_key_set(&token, &set_for(&key), &validation(), PQ).unwrap();
    assert_eq!(verified["sub"], "user-1");
    assert_eq!(verified["tenant_id"], "tenant-a");
}

#[test]
fn token_size_fits_a_bearer_header_but_not_a_cookie() {
    let key = MlDsa65SigningKey::generate("pq-key").unwrap();
    let token = key.sign(&claims(&json!({}))).unwrap();
    let signature = token.rsplit('.').next().unwrap();
    assert_eq!(
        URL_SAFE_NO_PAD.decode(signature).unwrap().len(),
        ML_DSA_65_SIGNATURE_LEN
    );
    // ~4.4 KB of signature alone: over a browser's 4096-byte cookie limit,
    // under the framework's 8192-byte bearer limit.
    assert!(token.len() > 4096, "{}", token.len());
    assert!(token.len() < 6 * 1024, "{}", token.len());
}

#[test]
fn ml_dsa_is_refused_unless_explicitly_allowed() {
    let key = MlDsa65SigningKey::generate("pq-key").unwrap();
    let token = key.sign(&claims(&json!({}))).unwrap();
    // The classical list never admits ML-DSA, and an empty PQ list refuses it.
    assert!(verify_key_set::<Value>(&token, &set_for(&key), &validation(), &[]).is_err());
}

#[test]
fn tampering_wrong_key_and_claim_failures_are_rejected() {
    let key = MlDsa65SigningKey::generate("pq-key").unwrap();
    let other = MlDsa65SigningKey::generate("pq-key").unwrap();
    let token = key.sign(&claims(&json!({}))).unwrap();
    assert!(verify_key_set::<Value>(&token, &set_for(&other), &validation(), PQ).is_err());

    let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
    parts[1] =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims(&json!({"sub": "admin"}))).unwrap());
    let forged = parts.join(".");
    assert!(verify_key_set::<Value>(&forged, &set_for(&key), &validation(), PQ).is_err());

    for changes in [
        json!({"exp": 1_000}),
        json!({"nbf": 4_102_444_000_u64}),
        json!({"iss": "https://other"}),
        json!({"aud": "other-api"}),
        json!({"exp": "4102444800"}),
    ] {
        let token = key.sign(&claims(&changes)).unwrap();
        assert!(
            verify_key_set::<Value>(&token, &set_for(&key), &validation(), PQ).is_err(),
            "{changes}"
        );
    }
    let mut without_iss = claims(&json!({}));
    without_iss.as_object_mut().unwrap().remove("iss");
    let token = key.sign(&without_iss).unwrap();
    assert!(verify_key_set::<Value>(&token, &set_for(&key), &validation(), PQ).is_err());
}

#[test]
fn algorithm_confusion_is_rejected_both_ways() {
    let key = MlDsa65SigningKey::generate("shared-kid").unwrap();
    let token = key.sign(&claims(&json!({}))).unwrap();

    // The ML-DSA signature relabelled as a classical algorithm fails.
    for alg in ["EdDSA", "RS256", "HS256", "none", "ML-DSA-44", "ML-DSA-87"] {
        let header = URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&json!({"alg": alg, "kid": "shared-kid"})).unwrap());
        let mut parts: Vec<&str> = token.split('.').collect();
        parts[0] = &header;
        let relabelled = parts.join(".");
        assert!(
            verify_key_set::<Value>(&relabelled, &set_for(&key), &validation(), PQ).is_err(),
            "{alg}"
        );
    }

    // An RSA token whose kid names the AKP key finds no classical key.
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("shared-kid".into());
    let rsa = encode(
        &header,
        &claims(&json!({})),
        &EncodingKey::from_rsa_pem(crate::auth::jwt::tests::RSA_PRIVATE).unwrap(),
    )
    .unwrap();
    assert!(verify_key_set::<Value>(&rsa, &set_for(&key), &validation(), PQ).is_err());

    // An AKP key bound to another algorithm, missing `alg`, carrying `priv` or
    // restricted to encryption is refused when the set is parsed.
    let mut jwk = key.public_jwk();
    for (member, value) in [
        ("alg", json!("ML-DSA-44")),
        ("alg", Value::Null),
        ("priv", json!("AAAA")),
        ("use", json!("enc")),
        ("key_ops", json!(["sign"])),
    ] {
        let mut changed = jwk.clone();
        if value.is_null() {
            changed.as_object_mut().unwrap().remove(member);
        } else {
            changed[member] = value;
        }
        assert!(MlDsaPublicJwk::parse(&changed).is_err(), "{member}");
    }
    jwk["pub"] = json!(URL_SAFE_NO_PAD.encode([0_u8; 32]));
    assert!(MlDsaPublicJwk::parse(&jwk).is_err());
}

#[test]
fn mixed_key_sets_keep_classical_keys_usable() {
    let key = MlDsa65SigningKey::generate("pq").unwrap();
    let rsa = serde_json::to_value(crate::auth::jwt::tests::rsa_jwk("rsa")).unwrap();
    let set = SplitKeySet::parse(
        &serde_json::to_vec(&json!({"keys": [key.public_jwk(), rsa, {"kty": "unknown"}]})).unwrap(),
    )
    .unwrap();
    assert_eq!(set.ml_dsa.len(), 1);
    // jsonwebtoken keeps the unknown key; it can verify nothing.
    assert_eq!(set.classical.keys.len(), 2);
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("rsa".into());
    let rsa_token = encode(
        &header,
        &claims(&json!({})),
        &EncodingKey::from_rsa_pem(crate::auth::jwt::tests::RSA_PRIVATE).unwrap(),
    )
    .unwrap();
    let verified: Value = verify_key_set(&rsa_token, &set, &validation(), PQ).unwrap();
    assert_eq!(verified["sub"], "user-1");
    let pq_token = key.sign(&claims(&json!({}))).unwrap();
    let verified: Value = verify_key_set(&pq_token, &set, &validation(), PQ).unwrap();
    assert_eq!(verified["sub"], "user-1");
}

#[test]
fn typescript_signed_tokens_and_node_keys_interoperate() {
    // Signed by @forklaunch/core (jose on Node 26) with the fixture key.
    let set = SplitKeySet::parse(NODE_PUBLIC_JWKS).unwrap();
    let verified: Value =
        verify_key_set(&compact(NODE_SIGNED_VECTOR), &set, &validation(), PQ).unwrap();
    assert_eq!(verified["sub"], "user-1");
    assert_eq!(verified["tenant_id"], "tenant-a");

    // Node's seed-only PKCS#8 form loads here and yields the key the seed
    // defines (a fresh random seed per run).
    let mut seed = [0_u8; 32];
    aws_lc_rs::rand::fill(&mut seed).unwrap();
    let key =
        MlDsa65SigningKey::from_pkcs8_pem(&node_style_pkcs8_pem(&seed), "node-style").unwrap();
    let expected = MlDsa65SigningKey::from_seed(&seed, "node-style").unwrap();
    assert_eq!(key.public_key_bytes(), expected.public_key_bytes());
    let token = key.sign(&claims(&json!({}))).unwrap();
    let _: Value = verify_key_set(&token, &set_for(&expected), &validation(), PQ).unwrap();
}

#[test]
fn private_jwk_seed_round_trip() {
    let key = MlDsa65SigningKey::from_seed(&[7_u8; 32], "seeded").unwrap();
    let mut private = key.public_jwk();
    private["priv"] = json!(URL_SAFE_NO_PAD.encode([7_u8; 32]));
    let loaded = MlDsa65SigningKey::from_private_jwk(&private).unwrap();
    assert_eq!(loaded.public_key_bytes(), key.public_key_bytes());
    private["pub"] = json!(URL_SAFE_NO_PAD.encode([1_u8; ML_DSA_65_PUBLIC_KEY_LEN]));
    assert!(MlDsa65SigningKey::from_private_jwk(&private).is_err());
    assert!(MlDsa65SigningKey::from_seed(&[7_u8; 31], "short").is_err());
    assert!(MlDsa65SigningKey::from_seed(&[7_u8; 32], "").is_err());
}

/// Writes the Rust-signed fixture the TypeScript suite verifies. Run with
/// `FORKLAUNCH_WRITE_ML_DSA_FIXTURE=<dir> cargo test -p forklaunch-core
/// --features auth write_rust_signed_fixture -- --ignored`.
#[test]
#[ignore = "fixture generator"]
fn write_rust_signed_fixture() {
    let dir = std::env::var("FORKLAUNCH_WRITE_ML_DSA_FIXTURE").unwrap();
    let key = MlDsa65SigningKey::generate("rust-fixture").unwrap();
    let token = key.sign(&claims(&json!({}))).unwrap();
    std::fs::write(
        format!("{dir}/rust-public.jwk.json"),
        serde_json::to_string_pretty(&json!({"keys": [key.public_jwk()]})).unwrap() + "\n",
    )
    .unwrap();
    let mut parts = token.split('.');
    let vector = json!({
        "description": "RFC 7515 flattened JWS signed by a throwaway Rust (aws-lc-rs) ML-DSA-65 key; the private key was discarded. Verify with rust-public.jwk.json.",
        "protected": parts.next().unwrap(),
        "payload": parts.next().unwrap(),
        "signature": parts.next().unwrap(),
    });
    std::fs::write(
        format!("{dir}/rust-signed.vector.json"),
        serde_json::to_string_pretty(&vector).unwrap() + "\n",
    )
    .unwrap();
}
