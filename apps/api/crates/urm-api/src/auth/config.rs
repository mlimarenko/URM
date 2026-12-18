//! Explicit OIDC/local authentication configuration; secrets never implement Debug.

use std::{env, error::Error, fmt, net::IpAddr};

use tower_sessions::cookie::Key;
use zeroize::Zeroizing;

const OIDC_ISSUER_ENV: &str = "URM_OIDC_ISSUER";
const OIDC_CLIENT_ID_ENV: &str = "URM_OIDC_CLIENT_ID";
const OIDC_CLIENT_SECRET_ENV: &str = "URM_OIDC_CLIENT_SECRET";
const OIDC_REDIRECT_URI_ENV: &str = "URM_OIDC_REDIRECT_URI";
const OIDC_SCOPES_ENV: &str = "URM_OIDC_SCOPES";
const OIDC_GROUPS_CLAIM_ENV: &str = "URM_OIDC_GROUPS_CLAIM";
const OIDC_DISPLAY_NAME_CLAIM_ENV: &str = "URM_OIDC_DISPLAY_NAME_CLAIM";
const SESSION_SECRET_ENV: &str = "URM_SESSION_SECRET";
/// Comma-separated IP addresses or CIDRs whose `X-Forwarded-For` / `X-Forwarded-Proto`
/// headers are trusted. Empty by default so unauthenticated callers cannot spoof IPs.
pub const TRUSTED_PROXY_CIDRS_ENV: &str = "URM_TRUSTED_PROXY_CIDRS";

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
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub groups_claim: String,
    pub display_name_claim: String,
}

/// Hand-written so `client_secret` never reaches a log line through a stray
/// `{:?}` — `Key`'s own [`fmt::Debug`] impl is already redacted.
impl fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map_or("none", |_| "[redacted]"))
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .field("groups_claim", &self.groups_claim)
            .field("display_name_claim", &self.display_name_claim)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IpCidr {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl IpCidr {
    fn parse(raw: &str) -> Result<Self, AuthConfigError> {
        let trimmed = raw.trim();
        let (addr_part, prefix_part) = match trimmed.split_once('/') {
            Some((addr, prefix)) => (addr.trim(), Some(prefix.trim())),
            None => (trimmed, None),
        };
        let ip: IpAddr = addr_part.parse().map_err(|_| {
            AuthConfigError(format!("invalid CIDR address in {TRUSTED_PROXY_CIDRS_ENV}"))
        })?;
        match ip {
            IpAddr::V4(v4) => {
                let prefix = match prefix_part {
                    Some(raw_prefix) => {
                        raw_prefix.parse::<u32>().ok().filter(|&prefix| prefix <= 32).ok_or_else(
                            || {
                                AuthConfigError(format!(
                                    "invalid IPv4 CIDR prefix in {TRUSTED_PROXY_CIDRS_ENV}"
                                ))
                            },
                        )?
                    }
                    None => 32,
                };
                let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
                Ok(Self::V4 { net: u32::from(v4) & mask, mask })
            }
            IpAddr::V6(v6) => {
                let prefix = match prefix_part {
                    Some(raw_prefix) => {
                        raw_prefix.parse::<u32>().ok().filter(|&prefix| prefix <= 128).ok_or_else(
                            || {
                                AuthConfigError(format!(
                                    "invalid IPv6 CIDR prefix in {TRUSTED_PROXY_CIDRS_ENV}"
                                ))
                            },
                        )?
                    }
                    None => 128,
                };
                let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
                Ok(Self::V6 { net: u128::from(v6) & mask, mask })
            }
        }
    }

    fn contains(self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::V4 { net, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == net,
            (Self::V6 { net, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == net,
            _ => false,
        }
    }
}

/// Allowlisted reverse-proxy networks parsed from `URM_TRUSTED_PROXY_CIDRS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<IpCidr>);

impl TrustedProxies {
    /// Parses a comma-separated list of IP addresses or CIDR ranges.
    ///
    /// # Errors
    /// Returns [`AuthConfigError`] if any non-empty entry is not a valid IP or CIDR.
    pub fn parse(raw: &str) -> Result<Self, AuthConfigError> {
        let cidrs = raw
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(IpCidr::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self(cidrs))
    }

    /// Reads [`TRUSTED_PROXY_CIDRS_ENV`] from the process environment.
    ///
    /// # Errors
    /// Returns [`AuthConfigError`] if the variable is non-UTF-8 or contains an invalid CIDR.
    pub fn from_env() -> Result<Self, AuthConfigError> {
        match env::var(TRUSTED_PROXY_CIDRS_ENV) {
            Ok(raw) => Self::parse(&raw),
            Err(env::VarError::NotPresent) => Ok(Self::default()),
            Err(env::VarError::NotUnicode(_)) => {
                Err(AuthConfigError(format!("{TRUSTED_PROXY_CIDRS_ENV} must be valid UTF-8")))
            }
        }
    }

    /// Returns `true` when `ip` matches any configured trusted-proxy range.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        let normalized = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            IpAddr::V4(_) => ip,
        };
        self.0.iter().any(|cidr| cidr.contains(normalized))
    }

    /// Resolves the client IP using rightmost-untrusted `X-Forwarded-For` when `peer`
    /// itself is a trusted proxy; otherwise returns `peer`.
    #[must_use]
    pub fn client_ip(&self, peer: IpAddr, x_forwarded_for: Option<&str>) -> IpAddr {
        if !self.contains(peer) {
            return peer;
        }
        let Some(forwarded) = x_forwarded_for else {
            return peer;
        };
        for raw_entry in forwarded.rsplit(',') {
            let Ok(candidate) = raw_entry.trim().parse::<IpAddr>() else {
                continue;
            };
            if !self.contains(candidate) {
                return candidate;
            }
        }
        peer
    }
}

fn parse_oidc_scopes(raw: Option<String>) -> Vec<String> {
    let Some(raw) = raw.filter(|value| !value.trim().is_empty()) else {
        return vec!["profile".to_owned(), "email".to_owned()];
    };
    let mut scopes = Vec::new();
    for token in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let trimmed = token.trim();
        if trimmed.is_empty() || trimmed == "openid" || scopes.iter().any(|item| item == trimmed) {
            continue;
        }
        scopes.push(trimmed.to_owned());
    }
    scopes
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
        let non_empty = |name| lookup(name).filter(|value| !value.trim().is_empty());
        let required = |name| {
            non_empty(name)
                .ok_or_else(|| AuthConfigError(format!("{name} must be set to a non-empty value")))
        };
        let oidc =
            if [OIDC_ISSUER_ENV, OIDC_CLIENT_ID_ENV, OIDC_CLIENT_SECRET_ENV, OIDC_REDIRECT_URI_ENV]
                .iter()
                .any(|name| non_empty(name).is_some())
            {
                Some(OidcConfig {
                    issuer: required(OIDC_ISSUER_ENV)?.trim().into(),
                    client_id: required(OIDC_CLIENT_ID_ENV)?.trim().into(),
                    client_secret: non_empty(OIDC_CLIENT_SECRET_ENV),
                    redirect_uri: required(OIDC_REDIRECT_URI_ENV)?.trim().into(),
                    scopes: parse_oidc_scopes(non_empty(OIDC_SCOPES_ENV)),
                    groups_claim: non_empty(OIDC_GROUPS_CLAIM_ENV)
                        .map_or_else(|| "groups".to_owned(), |value| value.trim().to_owned()),
                    display_name_claim: non_empty(OIDC_DISPLAY_NAME_CLAIM_ENV).map_or_else(
                        || "preferred_username".to_owned(),
                        |value| value.trim().to_owned(),
                    ),
                })
            } else {
                None
            };
        let local_admin = if non_empty("URM_LOCAL_ADMIN_USERNAME").is_some()
            || non_empty("URM_LOCAL_ADMIN_PASSWORD").is_some()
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

    #[test]
    fn supports_optional_secret_blank_compose_env_and_custom_claims() {
        let local_with_blank_oidc = config(&[
            (OIDC_ISSUER_ENV, ""),
            (OIDC_CLIENT_ID_ENV, "   "),
            (OIDC_CLIENT_SECRET_ENV, ""),
            (OIDC_REDIRECT_URI_ENV, ""),
            ("URM_LOCAL_ADMIN_USERNAME", "admin"),
            ("URM_LOCAL_ADMIN_PASSWORD", "synthetic-long-password"),
        ])
        .expect("blank OIDC pass-through vars must not block local-only");
        assert!(local_with_blank_oidc.oidc.is_none());
        assert!(local_with_blank_oidc.local_admin.is_some());

        let pkce_oidc = config(&[
            (OIDC_ISSUER_ENV, "https://oidc.invalid"),
            (OIDC_CLIENT_ID_ENV, "public-spa"),
            (OIDC_REDIRECT_URI_ENV, "https://portal.invalid/callback"),
            (OIDC_SCOPES_ENV, "openid, profile email groups"),
            (OIDC_GROUPS_CLAIM_ENV, "realm_access.roles"),
            (OIDC_DISPLAY_NAME_CLAIM_ENV, "name"),
        ])
        .expect("PKCE OIDC without client_secret")
        .oidc
        .expect("oidc");
        assert!(pkce_oidc.client_secret.is_none());
        assert_eq!(pkce_oidc.scopes, vec!["profile", "email", "groups"]);
        assert_eq!(pkce_oidc.groups_claim, "realm_access.roles");
        assert_eq!(pkce_oidc.display_name_claim, "name");
    }

    #[test]
    fn trusted_proxies_parse_cidr_and_prevent_xff_spoofing() {
        let proxies = TrustedProxies::parse("10.0.0.0/8, 127.0.0.1, ::1/128").expect("cidrs");
        assert!(proxies.contains("10.244.1.5".parse().expect("v4")));
        assert!(proxies.contains("127.0.0.1".parse().expect("loopback")));
        assert!(proxies.contains("::1".parse().expect("v6")));
        assert!(!proxies.contains("198.51.100.10".parse().expect("untrusted")));

        let trusted_peer: IpAddr = "10.1.2.3".parse().expect("peer");
        let untrusted_peer: IpAddr = "198.51.100.7".parse().expect("peer");
        assert_eq!(
            proxies.client_ip(trusted_peer, Some("203.0.113.9, 198.51.100.42, 10.0.0.1")),
            "198.51.100.42".parse::<IpAddr>().expect("rightmost untrusted")
        );
        assert_eq!(
            proxies.client_ip(untrusted_peer, Some("198.51.100.42")),
            untrusted_peer,
            "untrusted TCP peers cannot spoof X-Forwarded-For"
        );
        assert!(TrustedProxies::parse("10.0.0.0/33").is_err());
    }
}
