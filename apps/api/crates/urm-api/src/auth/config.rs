//! Explicit OIDC/local authentication configuration; secrets never implement Debug.

use std::{env, error::Error, fmt};

use tower_sessions::cookie::Key;
use zeroize::Zeroizing;

const OIDC_ISSUER_ENV: &str = "URM_OIDC_ISSUER";
const OIDC_CLIENT_ID_ENV: &str = "URM_OIDC_CLIENT_ID";
const OIDC_CLIENT_SECRET_ENV: &str = "URM_OIDC_CLIENT_SECRET";
const OIDC_REDIRECT_URI_ENV: &str = "URM_OIDC_REDIRECT_URI";
const SESSION_SECRET_ENV: &str = "URM_SESSION_SECRET";

/// Minimum byte length required of `SESSION_SECRET_ENV` — `Key::derive_from`
/// runs it through HKDF, and a short input weakens the derived signing key.
const MIN_SESSION_SECRET_LEN: usize = 32;

#[derive(Clone)]
pub struct AuthConfig {
    pub oidc: Option<OidcConfig>,
    pub local_admin: Option<LocalAdminConfig>,
    pub session_key: Key,
}

#[derive(Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

/// Hand-written so `client_secret` never reaches a log line through a stray
/// `{:?}` — `Key`'s own [`fmt::Debug`] impl is already redacted.
impl fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &"[redacted]")
            .field("redirect_uri", &self.redirect_uri)
            .finish()
    }
}

#[derive(Clone)]
pub struct LocalAdminConfig {
    pub(crate) username: String,
    pub(crate) password: Zeroizing<String>,
}

impl LocalAdminConfig {
    /// Validates operator-supplied credentials without trimming the password.
    ///
    /// # Errors
    /// Returns a value-free error for noncanonical names or invalid password bounds.
    pub fn new(username: String, password: String) -> Result<Self, AuthConfigError> {
        let password = Zeroizing::new(password);
        if username.is_empty()
            || username.len() > 64
            || !username.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._@-".contains(&byte)
            })
        {
            return Err(AuthConfigError(
                "URM_LOCAL_ADMIN_USERNAME must be 1–64 lowercase ASCII name characters".into(),
            ));
        }
        if !(16..=256).contains(&password.len()) || password.trim().is_empty() {
            return Err(AuthConfigError(
                "URM_LOCAL_ADMIN_PASSWORD must be 16–256 bytes and not blank".into(),
            ));
        }
        Ok(Self { username, password })
    }
}

impl fmt::Debug for LocalAdminConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalAdminConfig").field("password", &"[redacted]").finish_non_exhaustive()
    }
}

impl fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthConfig")
            .field("oidc", &self.oidc)
            .field("local_admin", &self.local_admin)
            .field("session_key", &self.session_key)
            .finish()
    }
}

/// A required OIDC/session environment variable is unset, blank, or too short.
#[derive(Debug)]
pub struct AuthConfigError(pub(crate) String);

impl fmt::Display for AuthConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Error for AuthConfigError {}

impl AuthConfig {
    /// Resolves the OIDC/session configuration from the process environment.
    ///
    /// # Errors
    ///
    /// Returns a value-free error when no method is configured, either method is
    /// partially configured, credentials are invalid, or the session secret is short.
    pub fn from_env() -> Result<Self, AuthConfigError> {
        for name in [
            OIDC_ISSUER_ENV,
            OIDC_CLIENT_ID_ENV,
            OIDC_CLIENT_SECRET_ENV,
            OIDC_REDIRECT_URI_ENV,
            SESSION_SECRET_ENV,
            "URM_LOCAL_ADMIN_USERNAME",
            "URM_LOCAL_ADMIN_PASSWORD",
        ] {
            if matches!(env::var(name), Err(env::VarError::NotUnicode(_))) {
                return Err(AuthConfigError(format!("{name} must be valid UTF-8")));
            }
        }
        Self::from_lookup(|name| env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, AuthConfigError> {
        let required = |name| {
            lookup(name)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| AuthConfigError(format!("{name} must be set to a non-empty value")))
        };
        let oidc =
            if [OIDC_ISSUER_ENV, OIDC_CLIENT_ID_ENV, OIDC_CLIENT_SECRET_ENV, OIDC_REDIRECT_URI_ENV]
                .iter()
                .any(|name| lookup(name).is_some())
            {
                Some(OidcConfig {
                    issuer: required(OIDC_ISSUER_ENV)?.trim().into(),
                    client_id: required(OIDC_CLIENT_ID_ENV)?.trim().into(),
                    client_secret: required(OIDC_CLIENT_SECRET_ENV)?,
                    redirect_uri: required(OIDC_REDIRECT_URI_ENV)?.trim().into(),
                })
            } else {
                None
            };
        let local_admin = if lookup("URM_LOCAL_ADMIN_USERNAME").is_some()
            || lookup("URM_LOCAL_ADMIN_PASSWORD").is_some()
        {
            Some(LocalAdminConfig::new(
                required("URM_LOCAL_ADMIN_USERNAME")?,
                required("URM_LOCAL_ADMIN_PASSWORD")?,
            )?)
        } else {
            None
        };
        if oidc.is_none() && local_admin.is_none() {
            return Err(AuthConfigError(
                "configure OIDC or URM_LOCAL_ADMIN_USERNAME and URM_LOCAL_ADMIN_PASSWORD".into(),
            ));
        }
        let secret = Zeroizing::new(required(SESSION_SECRET_ENV)?);
        if secret.len() < MIN_SESSION_SECRET_LEN {
            return Err(AuthConfigError(format!(
                "{SESSION_SECRET_ENV} must be at least {MIN_SESSION_SECRET_LEN} bytes"
            )));
        }
        Ok(Self { oidc, local_admin, session_key: Key::derive_from(secret.as_bytes()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn config(values: &[(&str, &str)]) -> Result<AuthConfig, AuthConfigError> {
        let mut values: BTreeMap<&str, &str> = values.iter().copied().collect();
        values.insert(SESSION_SECRET_ENV, "synthetic-session-secret-32bytes-long");
        AuthConfig::from_lookup(|key| values.get(key).map(|value| (*value).into()))
    }

    #[test]
    fn supports_explicit_local_only_oidc_only_and_both_without_fallback() {
        let local = [
            ("URM_LOCAL_ADMIN_USERNAME", "admin"),
            ("URM_LOCAL_ADMIN_PASSWORD", "synthetic-password-with-spaces  "),
        ];
        let oidc = [
            (OIDC_ISSUER_ENV, "https://oidc.invalid"),
            (OIDC_CLIENT_ID_ENV, "test"),
            (OIDC_CLIENT_SECRET_ENV, "synthetic-oidc-secret"),
            (OIDC_REDIRECT_URI_ENV, "https://portal.invalid/callback"),
        ];
        let local_config = config(&local).expect("local-only configuration");
        assert!(local_config.oidc.is_none());
        assert!(local_config.local_admin.is_some());
        assert!(local_config.local_admin.as_ref().expect("local").password.ends_with("  "));
        let oidc_config = config(&oidc).expect("OIDC-only configuration");
        assert!(oidc_config.oidc.is_some() && oidc_config.local_admin.is_none());
        let both: Vec<_> = local.into_iter().chain(oidc).collect();
        let both_config = config(&both).expect("both methods");
        assert!(both_config.oidc.is_some() && both_config.local_admin.is_some());
        assert!(config(&[]).is_err());
        assert!(config(&[("URM_LOCAL_ADMIN_USERNAME", "admin")]).is_err());
        assert!(config(&[("URM_LOCAL_ADMIN_PASSWORD", "synthetic-long-password")]).is_err());
        let mut partial_oidc = local.to_vec();
        partial_oidc.push((OIDC_ISSUER_ENV, "https://oidc.invalid"));
        assert!(config(&partial_oidc).is_err(), "partial OIDC cannot silently become local-only");
    }

    #[test]
    fn validates_local_names_and_password_bounds_without_values_in_errors_or_debug() {
        for name in ["", " Admin", "Admin", "админ", "a/b", "a\n"] {
            assert!(LocalAdminConfig::new(name.into(), "synthetic-long-password".into()).is_err());
        }
        for password in ["x".repeat(15), "x".repeat(257), " ".repeat(16)] {
            let error = LocalAdminConfig::new("admin".into(), password.clone())
                .expect_err("invalid password");
            assert!(!error.to_string().contains(&password));
        }
        let password = "synthetic-sensitive-password";
        let local = LocalAdminConfig::new("admin".into(), password.into()).expect("valid");
        assert!(!format!("{local:?}").contains(password));
    }
}
