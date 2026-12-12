//! AES-GCM secret encryption and installation key rotation.
//!
//! [`MasterKeyring`] loads every configured key version once at startup
//! (`URM_MASTER_KEY_V<N>`, base64, 32 bytes each) plus which version is
//! current (`URM_MASTER_KEY_CURRENT_VERSION`, [`CURRENT_VERSION_ENV`]).
//! `encrypt` always uses the current version; `decrypt` is told which version
//! encrypted the value (`secret.key_version`) and looks it up explicitly, so
//! an operator who rotates the current key and drops an old
//! `URM_MASTER_KEY_V<N>` gets [`CryptoError::UnknownKeyVersion`] — a named
//! error from this module's own lookup, never `aead::Error`'s opaque
//! "decryption failed" — for every row still encrypted under the dropped
//! version. [`MasterKeyring::verify_covers`] lets the caller catch that
//! situation at startup, against `secret.key_version`, rather than at the
//! first read of a stranded row.

use std::{collections::BTreeMap, env, error::Error, fmt};

use aes_gcm::{
    Aes256Gcm, Key,
    aead::{Aead as _, Generate as _, KeyInit as _, Nonce},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};

/// Prefix of the per-version key environment variables, e.g. `URM_MASTER_KEY_V1`.
pub const KEY_VERSION_ENV_PREFIX: &str = "URM_MASTER_KEY_V";

/// Environment variable naming which configured version encrypts new values.
pub const CURRENT_VERSION_ENV: &str = "URM_MASTER_KEY_CURRENT_VERSION";

/// Byte length required of a decoded `URM_MASTER_KEY_V<N>` value (AES-256).
const KEY_LEN: usize = 32;

/// A ciphertext produced by [`MasterKeyring::encrypt`], ready to persist.
pub struct EncryptedSecret {
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
    pub key_version: i32,
}

/// Every configured installation key, by version, plus which version is
/// current. Constructed once at startup ([`MasterKeyring::from_env`]) and
/// shared for the process lifetime.
pub struct MasterKeyring {
    keys: BTreeMap<i32, [u8; KEY_LEN]>,
    current_version: i32,
}

/// Hand-written so key material never reaches a log line through a stray
/// `{:?}` — only which versions are configured, never their bytes.
impl fmt::Debug for MasterKeyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKeyring")
            .field("configured_versions", &self.keys.keys().collect::<Vec<_>>())
            .field("current_version", &self.current_version)
            .finish()
    }
}

impl MasterKeyring {
    /// Builds a keyring directly from already-decoded key bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoConfigError`] when `keys` is empty or does not contain
    /// `current_version`.
    pub fn from_keys(
        keys: BTreeMap<i32, [u8; KEY_LEN]>,
        current_version: i32,
    ) -> Result<Self, CryptoConfigError> {
        if keys.is_empty() {
            return Err(CryptoConfigError(format!(
                "no {KEY_VERSION_ENV_PREFIX}<N> variables are configured"
            )));
        }
        if !keys.contains_key(&current_version) {
            return Err(CryptoConfigError(format!(
                "{CURRENT_VERSION_ENV}={current_version} names a version with no matching \
                 {KEY_VERSION_ENV_PREFIX}{current_version}"
            )));
        }
        Ok(Self { keys, current_version })
    }

    /// Resolves the keyring from the process environment: every
    /// `URM_MASTER_KEY_V<N>` variable plus `URM_MASTER_KEY_CURRENT_VERSION`.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoConfigError`] when a `URM_MASTER_KEY_V<N>` value is
    /// not valid base64 or does not decode to exactly 32 bytes, when
    /// `URM_MASTER_KEY_CURRENT_VERSION` is unset or not an integer, or when
    /// no key or an unconfigured current version results (see
    /// [`Self::from_keys`]).
    pub fn from_env() -> Result<Self, CryptoConfigError> {
        let mut keys = BTreeMap::new();
        for (name, value) in env::vars() {
            let Some(suffix) = name.strip_prefix(KEY_VERSION_ENV_PREFIX) else { continue };
            let version: i32 = suffix.parse().map_err(|_| {
                CryptoConfigError(format!("{name} suffix `{suffix}` is not an integer key version"))
            })?;
            let decoded = BASE64
                .decode(value.trim())
                .map_err(|_| CryptoConfigError(format!("{name} is not valid base64")))?;
            let key: [u8; KEY_LEN] = decoded.try_into().map_err(|decoded: Vec<u8>| {
                CryptoConfigError(format!(
                    "{name} must decode to {KEY_LEN} bytes, got {}",
                    decoded.len()
                ))
            })?;
            keys.insert(version, key);
        }

        let current_raw = env::var(CURRENT_VERSION_ENV).map_err(|_| {
            CryptoConfigError(format!(
                "{CURRENT_VERSION_ENV} must be set to an integer key version"
            ))
        })?;
        let current_version: i32 = current_raw.trim().parse().map_err(|_| {
            CryptoConfigError(format!(
                "{CURRENT_VERSION_ENV} must be an integer key version, got `{current_raw}`"
            ))
        })?;

        Self::from_keys(keys, current_version)
    }

    /// Confirms every `key_version` present in `secret` has a configured key,
    /// so a version an operator dropped during rotation is caught here
    /// rather than at the first read of a row still encrypted under it.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoConfigError`] when the query fails or `secret` holds a
    /// `key_version` this keyring has no key for.
    pub async fn verify_covers(&self, pool: &sqlx::PgPool) -> Result<(), CryptoConfigError> {
        let versions: Vec<i32> = sqlx::query_scalar(
            "select distinct key_version from secret where key_version is not null",
        )
        .fetch_all(pool)
        .await
        .map_err(|error| {
            CryptoConfigError(format!("could not read secret.key_version at startup: {error}"))
        })?;
        let missing: Vec<i32> =
            versions.into_iter().filter(|version| !self.keys.contains_key(version)).collect();
        if !missing.is_empty() {
            return Err(CryptoConfigError(format!(
                "secret holds row(s) encrypted under key_version {missing:?}, which no \
                 {KEY_VERSION_ENV_PREFIX}<N> is configured for"
            )));
        }
        Ok(())
    }

    /// Encrypts `plaintext` under the current key version with a freshly
    /// generated nonce.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::Cipher`] on AEAD failure (message too long).
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<EncryptedSecret, CryptoError> {
        // `current_version` is always a key of `keys` — enforced in
        // `from_keys`, the only constructor.
        let key_bytes = self.keys[&self.current_version];
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(key_bytes));
        let nonce = Nonce::<Aes256Gcm>::generate();
        let ciphertext = cipher.encrypt(&nonce, plaintext).map_err(|_| CryptoError::Cipher)?;
        Ok(EncryptedSecret { ciphertext, nonce: nonce.to_vec(), key_version: self.current_version })
    }

    /// Decrypts a value previously produced by [`Self::encrypt`], looking up
    /// `key_version` explicitly rather than assuming the current key.
    ///
    /// # Errors
    ///
    /// Returns [`CryptoError::UnknownKeyVersion`] when `key_version` has no
    /// configured key, [`CryptoError::InvalidNonceLength`] when `nonce` is
    /// not 12 bytes, or [`CryptoError::Cipher`] on AEAD failure (wrong key,
    /// tampered ciphertext).
    pub fn decrypt(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
        key_version: i32,
    ) -> Result<Vec<u8>, CryptoError> {
        let key_bytes =
            self.keys.get(&key_version).ok_or(CryptoError::UnknownKeyVersion(key_version))?;
        let cipher = Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key_bytes));
        let nonce_len = nonce.len();
        let nonce = Nonce::<Aes256Gcm>::try_from(nonce)
            .map_err(|_| CryptoError::InvalidNonceLength { got: nonce_len })?;
        cipher.decrypt(&nonce, ciphertext).map_err(|_| CryptoError::Cipher)
    }
}

/// `URM_MASTER_KEY_V<N>`/`URM_MASTER_KEY_CURRENT_VERSION` are missing,
/// malformed, or leave the current version unconfigured.
#[derive(Debug)]
pub struct CryptoConfigError(String);

impl fmt::Display for CryptoConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Error for CryptoConfigError {}

/// Failure of an individual encrypt/decrypt call.
#[derive(Debug)]
pub enum CryptoError {
    /// `key_version` names a version this keyring has no key for — the
    /// signal that a rotation dropped a version still in use by `secret`.
    UnknownKeyVersion(i32),
    /// A stored `nonce` column was not exactly 12 bytes.
    InvalidNonceLength { got: usize },
    /// AEAD encryption or decryption failed (bad key, tampered ciphertext,
    /// message too long). `aead::Error` carries no further detail by design.
    Cipher,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKeyVersion(version) => {
                write!(f, "no key configured for key_version {version}")
            }
            Self::InvalidNonceLength { got } => {
                write!(f, "nonce must be 12 bytes, got {got}")
            }
            Self::Cipher => write!(f, "AEAD operation failed"),
        }
    }
}

impl Error for CryptoError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{CryptoError, MasterKeyring};

    fn keyring(versions: &[(i32, u8)], current: i32) -> MasterKeyring {
        let keys: BTreeMap<i32, [u8; 32]> =
            versions.iter().map(|&(version, fill)| (version, [fill; 32])).collect();
        MasterKeyring::from_keys(keys, current).expect("test keyring is well formed")
    }

    #[test]
    fn encrypt_then_decrypt_recovers_the_plaintext() {
        let keyring = keyring(&[(1, 0xAA)], 1);
        let plaintext = b"correct horse battery staple";

        let encrypted = keyring.encrypt(plaintext).expect("encryption succeeds");
        assert_ne!(encrypted.ciphertext, plaintext, "ciphertext must not equal the plaintext");
        assert_eq!(encrypted.key_version, 1);

        let decrypted = keyring
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, encrypted.key_version)
            .expect("decryption with the matching key/nonce/version succeeds");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn encrypting_twice_uses_different_nonces() {
        let keyring = keyring(&[(1, 0xAA)], 1);
        let first = keyring.encrypt(b"same plaintext").expect("first encryption succeeds");
        let second = keyring.encrypt(b"same plaintext").expect("second encryption succeeds");

        assert_ne!(first.nonce, second.nonce, "each encryption must draw a fresh nonce");
        assert_ne!(
            first.ciphertext, second.ciphertext,
            "a fresh nonce must change the ciphertext even for identical plaintext"
        );
    }

    #[test]
    fn decrypt_with_an_unconfigured_key_version_names_the_version() {
        let keyring = keyring(&[(1, 0xAA)], 1);
        let encrypted = keyring.encrypt(b"value").expect("encryption succeeds");

        let error = keyring
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, 99)
            .expect_err("version 99 was never configured");

        assert!(matches!(error, CryptoError::UnknownKeyVersion(99)), "{error}");
    }

    #[test]
    fn rotating_the_current_version_still_decrypts_values_written_under_the_old_one() {
        let old_keyring = keyring(&[(1, 0xAA)], 1);
        let encrypted = old_keyring.encrypt(b"pre-rotation value").expect("encryption succeeds");

        let rotated_keyring = keyring(&[(1, 0xAA), (2, 0xBB)], 2);
        let decrypted = rotated_keyring
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, encrypted.key_version)
            .expect("the old version's key is still configured after rotation");
        assert_eq!(decrypted, b"pre-rotation value");

        let next = rotated_keyring.encrypt(b"post-rotation value").expect("encryption succeeds");
        assert_eq!(next.key_version, 2, "new values must be written under the new current version");
    }

    #[test]
    fn dropping_the_old_version_after_rotation_fails_loudly_not_silently() {
        let old_keyring = keyring(&[(1, 0xAA)], 1);
        let encrypted = old_keyring.encrypt(b"pre-rotation value").expect("encryption succeeds");

        // The operator rotated to V2 and, this time, did not keep V1 configured.
        let keyring_missing_v1 = keyring(&[(2, 0xBB)], 2);
        let error = keyring_missing_v1
            .decrypt(&encrypted.ciphertext, &encrypted.nonce, encrypted.key_version)
            .expect_err("key_version 1 has no configured key in this keyring");

        assert!(matches!(error, CryptoError::UnknownKeyVersion(1)), "{error}");
    }

    #[test]
    fn from_keys_rejects_an_unconfigured_current_version() {
        let keys = BTreeMap::from([(1, [0xAA; 32])]);
        let error =
            MasterKeyring::from_keys(keys, 2).expect_err("current_version 2 has no matching key");
        assert!(error.to_string().contains('2'), "{error}");
    }

    #[test]
    fn from_keys_rejects_an_empty_keyring() {
        let error = MasterKeyring::from_keys(BTreeMap::new(), 1)
            .expect_err("an empty keyring has no key for any version, including current");
        assert_ne!(error.to_string(), "");
    }
}
