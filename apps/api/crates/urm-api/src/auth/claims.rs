//! Client/token/ID-token type aliases mirroring `openidconnect::core`'s
//! `Core*` ones, but threading [`UrmAdditionalClaims`] through instead of
//! `EmptyAdditionalClaims`: the OIDC `groups` claim (group → role
//! resolution) is not part of the standard claim set, and `EmptyAdditionalClaims`
//! is baked into `CoreIdTokenFields`/`CoreTokenResponse`/`CoreClient`
//! themselves, not swappable after the fact.

use std::collections::BTreeMap;

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreClaimName, CoreClaimType, CoreClientAuthMethod,
    CoreErrorResponseType, CoreGenderClaim, CoreGrantType, CoreJsonWebKey,
    CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm, CoreJwsSigningAlgorithm,
    CoreResponseMode, CoreResponseType, CoreRevocableToken, CoreRevocationErrorResponse,
    CoreSubjectIdentifierType, CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, AdditionalProviderMetadata, Client, EmptyExtraTokenFields, EndpointMaybeSet,
    EndpointNotSet, EndpointSet, IdTokenClaims, IdTokenFields, ProviderMetadata,
    StandardErrorResponse, StandardTokenResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Additional provider metadata fields read from `.well-known/openid-configuration`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OidcProviderAdditionalMetadata {
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
}

impl AdditionalProviderMetadata for OidcProviderAdditionalMetadata {}

/// OIDC discovery metadata including optional RP-initiated `end_session_endpoint`.
pub type UrmProviderMetadata = ProviderMetadata<
    OidcProviderAdditionalMetadata,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

/// Custom OIDC ID-token claims beyond the standard OIDC set (`groups` plus
/// arbitrary nested claim paths via `URM_OIDC_GROUPS_CLAIM` / `URM_OIDC_DISPLAY_NAME_CLAIM`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UrmAdditionalClaims {
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl AdditionalClaims for UrmAdditionalClaims {}

impl UrmAdditionalClaims {
    fn resolve_path(&self, claim_path: &str) -> Option<&Value> {
        let mut segments = claim_path.split('.').filter(|segment| !segment.is_empty());
        let first = segments.next()?;
        let mut current = self.extra.get(first)?;
        for segment in segments {
            current = current.as_object()?.get(segment)?;
        }
        Some(current)
    }

    /// Extracts group/role names from `groups` or an arbitrary dotted claim path.
    #[must_use]
    pub fn extract_groups(&self, claim_path: &str) -> Vec<String> {
        if claim_path == "groups" && !self.groups.is_empty() {
            return self.groups.clone();
        }
        match self.resolve_path(claim_path) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim))
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect(),
            Some(Value::String(item)) if !item.trim().is_empty() => {
                vec![item.trim().to_owned()]
            }
            _ => Vec::new(),
        }
    }

    /// Extracts a trimmed non-empty string claim from an arbitrary dotted claim path.
    #[must_use]
    pub fn extract_string_claim(&self, claim_path: &str) -> Option<String> {
        let Value::String(value) = self.resolve_path(claim_path)? else {
            return None;
        };
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

type UrmIdTokenFields = IdTokenFields<
    UrmAdditionalClaims,
    EmptyExtraTokenFields,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;

type UrmTokenResponse = StandardTokenResponse<UrmIdTokenFields, CoreTokenType>;

pub type UrmIdTokenClaims = IdTokenClaims<UrmAdditionalClaims, CoreGenderClaim>;

pub type UrmClient<
    HasAuthUrl = EndpointNotSet,
    HasDeviceAuthUrl = EndpointNotSet,
    HasIntrospectionUrl = EndpointNotSet,
    HasRevocationUrl = EndpointNotSet,
    HasTokenUrl = EndpointNotSet,
    HasUserInfoUrl = EndpointNotSet,
> = Client<
    UrmAdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    UrmTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    HasAuthUrl,
    HasDeviceAuthUrl,
    HasIntrospectionUrl,
    HasRevocationUrl,
    HasTokenUrl,
    HasUserInfoUrl,
>;

/// The concrete client shape produced by `UrmClient::from_provider_metadata`
/// (`Client::from_provider_metadata`'s impl block fixes these six type-state
/// parameters, independent of `AC`).
pub type UrmDiscoveredClient = UrmClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;
