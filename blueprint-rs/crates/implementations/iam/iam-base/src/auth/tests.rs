//! Unit tests against the conformance suite's Better Auth vectors.
use super::{access, cookies, handlers, keys, tokens};
use aws_lc_rs::signature::{ECDSA_P384_SHA384_FIXED_SIGNING, EcdsaKeyPair};
use serde_json::{Value, json};

const VECTORS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../framework-rs/parity/iam-auth-conformance/vectors/"
);

fn vector_file(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("{VECTORS}{name}")).unwrap()).unwrap()
}

#[test]
fn better_auth_cookie_vectors_are_byte_compatible() {
    let file = vector_file("better-auth-cookies.json");
    let secret = file["secret"].as_str().unwrap().as_bytes();
    for vector in file["vectors"].as_array().unwrap() {
        let value = vector["value"].as_str().unwrap();
        let secure = vector["secure"].as_bool().unwrap();
        let jar = cookies::CookieJar { secure };
        assert_eq!(jar.name("session_token"), vector["name"].as_str().unwrap());
        assert_eq!(
            cookies::sign_cookie_value(value, secret),
            vector["signedValue"].as_str().unwrap(),
            "{value}"
        );
        assert_eq!(
            jar.signed("session_token", value, secret, Some(86_400)),
            vector["persistentSetCookie"].as_str().unwrap()
        );
        assert_eq!(
            jar.signed("session_token", value, secret, None),
            vector["transientSetCookie"].as_str().unwrap()
        );
        assert_eq!(
            jar.clear("session_token"),
            vector["clearSetCookie"].as_str().unwrap()
        );
        for case in vector["parse"].as_array().unwrap() {
            let header = case["cookieHeader"].as_str().unwrap();
            let raw = cookies::cookie_value(header, vector["name"].as_str().unwrap());
            assert_eq!(raw.as_deref(), case["rawValue"].as_str(), "{header}");
            let verified = raw
                .as_deref()
                .and_then(|raw| cookies::verify_cookie_value(raw, secret));
            assert_eq!(verified, case["verifiedToken"].as_str(), "{header}");
        }
    }
}

#[test]
fn random_tokens_have_the_contract_shapes() {
    let session = tokens::session_token();
    assert_eq!(session.len(), 32);
    assert!(session.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_ne!(session, tokens::session_token());
    let reset = tokens::reset_token();
    assert_eq!(reset.len(), 24);
    assert!(reset.chars().all(|c| c.is_ascii_alphanumeric()));
    let state = tokens::oauth_state();
    assert_eq!(state.len(), 32);
    assert!(
        state
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    assert_eq!(tokens::code_verifier().len(), 128);
    assert_eq!(tokens::pkce_challenge("x").len(), 43);
    assert_eq!(
        uuid::Uuid::parse_str(&tokens::uuid())
            .unwrap()
            .get_version_num(),
        4
    );
}

#[test]
fn hs256_verification_tokens_round_trip_and_fail_closed() {
    let secret = b"conformance-secret-not-a-real-secret-0123456789";
    let now = chrono::Utc::now().timestamp();
    let token = tokens::hs256_sign(
        &json!({"email": "a@b.co", "userId": "u", "iat": now, "exp": now + 3600}),
        secret,
    );
    assert!(
        token.starts_with("eyJhbGciOiJIUzI1NiJ9."),
        "header is exactly {{\"alg\":\"HS256\"}}"
    );
    let claims = tokens::hs256_verify(&token, secret).unwrap();
    assert_eq!(claims["userId"], "u");
    assert_eq!(
        tokens::hs256_verify(&token, b"other"),
        Err(tokens::TokenError::Invalid)
    );
    assert_eq!(
        tokens::hs256_verify("not-a-token", secret),
        Err(tokens::TokenError::Invalid)
    );
    let expired = tokens::hs256_sign(
        &json!({"email": "a@b.co", "iat": now - 7200, "exp": now - 3600}),
        secret,
    );
    assert_eq!(
        tokens::hs256_verify(&expired, secret),
        Err(tokens::TokenError::Expired)
    );
}

#[test]
fn es384_keys_publish_public_p384_jwks() {
    let (kid, pkcs8, jwk) = keys::generate().unwrap();
    assert_eq!(jwk["kid"], kid);
    assert_eq!(
        (
            jwk["kty"].as_str(),
            jwk["crv"].as_str(),
            jwk["alg"].as_str()
        ),
        (Some("EC"), Some("P-384"), Some("ES384"))
    );
    assert!(jwk.get("d").is_none());
    // Sign with the key and verify with the published JWK through the
    // Google verifier path, all in AWS-LC.
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &pkcs8).unwrap();
    let signature = pair
        .sign(&aws_lc_rs::rand::SystemRandom::new(), b"message")
        .unwrap();
    assert!(super::google::verify_with_jwk(
        "ES384",
        &jwk,
        b"message",
        signature.as_ref()
    ));
    assert!(!super::google::verify_with_jwk(
        "ES384",
        &jwk,
        b"other",
        signature.as_ref()
    ));
    // The algorithm has to match the key's curve.
    assert!(!super::google::verify_with_jwk(
        "ES256",
        &jwk,
        b"message",
        signature.as_ref()
    ));
}

#[test]
fn built_in_roles_match_section_8_2() {
    let owner = access::built_in("owner").unwrap();
    assert!(access::covers(
        &owner,
        &[
            ("organization", "delete"),
            ("member", "update"),
            ("platform", "platform:write")
        ]
    ));
    let admin = access::built_in("admin").unwrap();
    assert!(!access::covers(&admin, &[("organization", "delete")]));
    assert!(access::covers(
        &admin,
        &[("organization", "update"), ("invitation", "create")]
    ));
    let editor = access::built_in("editor").unwrap();
    assert!(access::covers(
        &editor,
        &[("ac", "read"), ("platform", "platform:write")]
    ));
    assert!(!access::covers(&editor, &[("member", "update")]));
    let viewer = access::built_in("viewer").unwrap();
    assert!(!access::covers(&viewer, &[("platform", "platform:write")]));
    assert!(access::built_in("auditor").is_none());
    assert!(access::valid_permission(
        &json!({"platform": ["platform:read"]})
    ));
    assert!(!access::valid_permission(&json!({"nothing": ["x"]})));
}

#[test]
fn trusted_relative_paths_and_emails() {
    assert!(handlers::safe_relative_path("/dashboard?x=1"));
    assert!(!handlers::safe_relative_path("//evil.example"));
    assert!(!handlers::safe_relative_path("/%2fevil.example"));
    assert!(!handlers::safe_relative_path("/\\evil"));
    assert!(handlers::valid_email("iamc-owner-abc@example.com"));
    assert!(!handlers::valid_email("not-an-email"));
    assert!(!handlers::valid_email(".a@example.com"));
    assert!(!handlers::valid_email("a@example"));
    assert_eq!(
        cookies::encode_uri_component("http://x/y?z=1&a=b c"),
        "http%3A%2F%2Fx%2Fy%3Fz%3D1%26a%3Db%20c"
    );
}
