---
'@forklaunch/core': minor
---

Post-quantum signed tokens. New in `@forklaunch/core/http`: `generateAppTokenKey`, `createAppTokenSigner` and `createAppTokenVerifier` sign and verify tokens an app issues and checks itself (service to service, internal JWTs) with **ML-DSA-65** (FIPS 204) by default, in the JOSE form of RFC 9964 (`alg: "ML-DSA-65"`, keys `kty: "AKP"` with `pub`, and the 32-byte seed as `priv`). `ES384` (P-384) is the option for tokens other software must verify. Both are interoperable with the Rust framework (`forklaunch_core::auth::jwt::MlDsa65SigningKey`); tests verify Rust-signed tokens here and Node-signed tokens there. ML-DSA needs Node 24.7+ (generated apps run Node 26); `supportsMlDsa()` reports it.

The JWT verifier's allow-list for `kty: "AKP"` keys is now explicit: such a key verifies only `ML-DSA-44`, `ML-DSA-65` or `ML-DSA-87`, and only the one its `alg` names (`POST_QUANTUM_JWT_ALGORITHMS`). Before, an AKP key verified whatever `alg` it declared. RSA, EC, Ed25519 and HMAC verification are unchanged, so existing apps keep working.

ML-DSA-65 signatures are 3309 bytes, so a token is about 4.5–5 KB: send it as a bearer header, never in a cookie (browsers cap cookies at 4096 bytes). The signer refuses tokens over 8 KB.
