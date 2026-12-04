//! The framework's cryptographic primitives, in one place, over AWS-LC.
//!
//! Every hash, MAC, key derivation, cipher and random byte the framework and
//! the blueprints produce goes through this module. It is backed by aws-lc-rs.
//! Without the `fips` feature that is AWS-LC; with it, the FIPS 140-3
//! validated AWS-LC module (aws-lc-fips-sys), and [`assert_fips`] proves at
//! startup that the module is the one in use.
//!
//! The algorithms are the ones the framework always used (SHA-256,
//! HMAC-SHA-256, HKDF-SHA-256, AES-256-GCM with 96-bit nonces), so values
//! written before this module existed, or by the TypeScript framework, read
//! the same either way.

use aws_lc_rs::{aead, constant_time, digest, hkdf, hmac, pbkdf2, rand};
use std::num::NonZeroU32;

/// A cryptographic operation failed. Carries no detail on purpose: callers map
/// it to their own safe error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CryptoError;

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cryptographic operation failed")
    }
}

impl std::error::Error for CryptoError {}

impl From<aws_lc_rs::error::Unspecified> for CryptoError {
    fn from(_: aws_lc_rs::error::Unspecified) -> Self {
        Self
    }
}

/// SHA-256 of `data`.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0_u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, data).as_ref());
    out
}

/// Incremental SHA-256.
#[derive(Clone)]
pub struct Sha256(digest::Context);

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    #[must_use]
    pub fn new() -> Self {
        Self(digest::Context::new(&digest::SHA256))
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.0.update(data.as_ref());
    }

    /// One-shot SHA-256, as `sha2::Digest::digest`.
    #[must_use]
    pub fn digest(data: impl AsRef<[u8]>) -> [u8; 32] {
        sha256(data.as_ref())
    }

    #[must_use]
    pub fn chain_update(mut self, data: impl AsRef<[u8]>) -> Self {
        self.update(data);
        self
    }

    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        out.copy_from_slice(self.0.finish().as_ref());
        out
    }
}

/// HMAC-SHA-256 of `data` under `key`.
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    mac.update(data);
    mac.finalize()
}

/// Incremental HMAC-SHA-256.
#[derive(Clone)]
pub struct HmacSha256 {
    context: hmac::Context,
}

impl HmacSha256 {
    #[must_use]
    pub fn new(key: &[u8]) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        Self {
            context: hmac::Context::with_key(&key),
        }
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        self.context.update(data.as_ref());
    }

    #[must_use]
    pub fn finalize(self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        out.copy_from_slice(self.context.sign().as_ref());
        out
    }

    /// Whether `tag` is this MAC, compared in constant time. A truncated or
    /// over-long tag never matches.
    #[must_use]
    pub fn verify(self, tag: &[u8]) -> bool {
        ct_eq(&self.finalize(), tag)
    }
}

/// Whether two byte strings are equal, in time that depends only on their
/// lengths.
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    constant_time::verify_slices_are_equal(a, b).is_ok()
}

struct OutputLen(usize);

impl hkdf::KeyType for OutputLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// HKDF-SHA-256 (RFC 5869) into `out`. An empty `salt` is the RFC's default
/// salt (a hash-length string of zeros).
///
/// # Errors
/// Fails when `out` is longer than HKDF-SHA-256 can produce (8160 bytes).
pub fn hkdf_sha256(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), CryptoError> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    let info = [info];
    let okm = prk.expand(&info, OutputLen(out.len()))?;
    okm.fill(out)?;
    Ok(())
}

/// Length of an AES-256-GCM tag.
pub const AES_GCM_TAG_LEN: usize = 16;

fn aes256gcm_key(key: &[u8]) -> Result<aead::LessSafeKey, CryptoError> {
    Ok(aead::LessSafeKey::new(aead::UnboundKey::new(
        &aead::AES_256_GCM,
        key,
    )?))
}

/// AES-256-GCM: encrypts `data` in place and returns the 16-byte tag.
///
/// # Errors
/// Fails on a key that is not 32 bytes.
pub fn aes256gcm_seal_detached(
    key: &[u8],
    nonce: [u8; 12],
    aad: &[u8],
    data: &mut [u8],
) -> Result<[u8; AES_GCM_TAG_LEN], CryptoError> {
    let tag = aes256gcm_key(key)?.seal_in_place_separate_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(aad),
        data,
    )?;
    let mut out = [0_u8; AES_GCM_TAG_LEN];
    out.copy_from_slice(tag.as_ref());
    Ok(out)
}

/// AES-256-GCM: decrypts `data` in place after checking `tag`.
///
/// # Errors
/// Fails when the tag does not authenticate the data (or on a bad key length);
/// `data` is then left unspecified.
pub fn aes256gcm_open_detached(
    key: &[u8],
    nonce: [u8; 12],
    aad: &[u8],
    data: &mut Vec<u8>,
    tag: &[u8; AES_GCM_TAG_LEN],
) -> Result<(), CryptoError> {
    let len = data.len();
    data.extend_from_slice(tag);
    let opened = aes256gcm_key(key)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            data,
        )
        .map(|plain| plain.len());
    match opened {
        Ok(plain) if plain == len => {
            data.truncate(len);
            Ok(())
        }
        _ => {
            data.truncate(len);
            Err(CryptoError)
        }
    }
}

/// AES-256-GCM: `ciphertext || tag`.
///
/// # Errors
/// Fails on a key that is not 32 bytes.
pub fn aes256gcm_seal(
    key: &[u8],
    nonce: [u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut data = plaintext.to_vec();
    let tag = aes256gcm_seal_detached(key, nonce, aad, &mut data)?;
    data.extend_from_slice(&tag);
    Ok(data)
}

/// AES-256-GCM: opens `ciphertext || tag`.
///
/// # Errors
/// Fails when the input is shorter than a tag or does not authenticate.
pub fn aes256gcm_open(
    key: &[u8],
    nonce: [u8; 12],
    aad: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let split = sealed
        .len()
        .checked_sub(AES_GCM_TAG_LEN)
        .ok_or(CryptoError)?;
    let mut tag = [0_u8; AES_GCM_TAG_LEN];
    tag.copy_from_slice(&sealed[split..]);
    let mut data = sealed[..split].to_vec();
    aes256gcm_open_detached(key, nonce, aad, &mut data, &tag)?;
    Ok(data)
}

/// Fills `dest` from the module's random bit generator.
///
/// # Errors
/// Fails only if the generator does.
pub fn random_fill(dest: &mut [u8]) -> Result<(), CryptoError> {
    rand::fill(dest)?;
    Ok(())
}

/// `N` random bytes.
///
/// # Errors
/// Fails only if the generator does.
pub fn random_array<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut out = [0_u8; N];
    random_fill(&mut out)?;
    Ok(out)
}

/// PBKDF2-HMAC-SHA-256 (NIST SP 800-132) into `out`.
///
/// # Errors
/// Fails when `iterations` is zero.
pub fn pbkdf2_hmac_sha256(
    secret: &[u8],
    salt: &[u8],
    iterations: u32,
    out: &mut [u8],
) -> Result<(), CryptoError> {
    let iterations = NonZeroU32::new(iterations).ok_or(CryptoError)?;
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, iterations, salt, secret, out);
    Ok(())
}

/// Whether `expected` is PBKDF2-HMAC-SHA-256 of `secret`, in constant time.
#[must_use]
pub fn pbkdf2_hmac_sha256_verify(
    secret: &[u8],
    salt: &[u8],
    iterations: u32,
    expected: &[u8],
) -> bool {
    NonZeroU32::new(iterations).is_some_and(|iterations| {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            iterations,
            salt,
            secret,
            expected,
        )
        .is_ok()
    })
}

/// Whether the build uses the FIPS 140-3 validated AWS-LC module.
#[must_use]
pub const fn fips_build() -> bool {
    cfg!(feature = "fips")
}

/// Whether the FIPS module is in use and has passed its power-on self tests.
#[must_use]
pub fn fips_active() -> bool {
    aws_lc_rs::try_fips_mode().is_ok()
}

/// Proves the FIPS module is in use when the build asked for it.
///
/// With the `fips` feature: checks AWS-LC reports FIPS mode (its power-on self
/// tests passed), installs the FIPS-only rustls provider as the process default
/// so TLS clients built without an explicit provider use it too, and checks
/// that provider is FIPS. Without the feature: does nothing.
///
/// # Errors
/// With `fips`: when the module is not in FIPS mode, or the TLS provider is not
/// FIPS. The caller should not start serving.
pub fn assert_fips() -> Result<(), String> {
    #[cfg(feature = "fips")]
    {
        aws_lc_rs::try_fips_mode()
            .map_err(|error| format!("FIPS build, but AWS-LC is not in FIPS mode: {error}"))?;
        let provider = rustls::crypto::default_fips_provider();
        if !provider.fips() {
            return Err("FIPS build, but the rustls provider is not FIPS".to_owned());
        }
        // Another crate may have installed the same provider first; only a
        // different, non-FIPS default is a problem.
        let _ = provider.install_default();
        match rustls::crypto::CryptoProvider::get_default() {
            Some(installed) if installed.fips() => Ok(()),
            _ => Err("FIPS build, but the process TLS provider is not FIPS".to_owned()),
        }
    }
    #[cfg(not(feature = "fips"))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}
