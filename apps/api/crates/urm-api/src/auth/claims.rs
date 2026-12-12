//! Client/token/ID-token type aliases mirroring `openidconnect::core`'s
//! `Core*` ones, but threading [`UrmAdditionalClaims`] through instead of
//! `EmptyAdditionalClaims`: the OIDC `groups` claim (group → role
//! resolution) is not part of the standard claim set, and `EmptyAdditionalClaims`
//! is baked into `CoreIdTokenFields`/`CoreTokenResponse`/`CoreClient`
//! themselves, not swappable after the fact.

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey,
    CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm, CoreRevocableToken,
    CoreRevocationErrorResponse, CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, Client, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet,
    IdTokenClaims, IdTokenFields, StandardErrorResponse, StandardTokenResponse,
};
use serde::{Deserialize, Serialize};

/// The provider's group membership claim, shipped as `groups` with flat
/// names — no path prefix, no hierarchy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UrmAdditionalClaims {
    #[serde(default)]
    pub groups: Vec<String>,
}

impl AdditionalClaims for UrmAdditionalClaims {}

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
