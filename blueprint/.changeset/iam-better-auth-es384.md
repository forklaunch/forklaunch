---
"@forklaunch/blueprint-iam-better-auth": patch
---

New apps sign Better Auth session JWTs with ES384 (ECDSA P-384) instead of Better Auth's default Ed25519. The 2026 NSA advisory keeps P-384/P-521 for classical signatures and flags Ed25519 and P-256 for replacement. These tokens stay classical rather than ML-DSA because third-party OAuth/OIDC clients read the same JWKS and Better Auth can carry the JWT in a cookie, where a ~5 KB ML-DSA token does not fit. ES384, not ES512, because the Rust verifier (`jsonwebtoken`) has no ES512. Better Auth's types do not list ES384, but it signs through jose, which does; verified end to end (sign, JWKS, verify). Shipped to new apps through the CLI templates; apps generated earlier keep their own copy and their EdDSA keys, which every verifier still accepts.
