//! Resource descriptor carried by a provider's plugin manifest.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceRef {
    pub(crate) source_id: Uuid,
    pub(crate) resource_type: String,
    pub(crate) external_id: String,
}

/// Destination container of a move: an immutable parent identity plus the new local name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceDestination {
    pub(crate) parent: ResourceRef,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceCollectionRef {
    pub(crate) source_id: Uuid,
    pub(crate) resource_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResourceTarget {
    Object { r#ref: ResourceRef },
    Collection { r#ref: ResourceCollectionRef },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourcePreconditions {
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) expectations: BTreeMap<String, ResourceAttributeExpectation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResourceAttributeExpectation {
    Present { value: serde_json::Value },
    Absent,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceOperationRequest {
    pub(crate) target: ResourceTarget,
    pub(crate) operation: String,
    pub(crate) required_guarantee: ResourceGuarantee,
    #[serde(default)]
    pub(crate) values: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub(crate) preconditions: ResourcePreconditions,
    #[serde(default)]
    #[schema(required = true)]
    pub(crate) destination: Option<ResourceDestination>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceOperationResult {
    pub(crate) status: ResourceOperationStatus,
    #[serde(default)]
    #[schema(required = true)]
    pub(crate) resource: Option<ResourceObject>,
    #[serde(default)]
    #[schema(required = true)]
    pub(crate) changed_attributes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceOperationStatus {
    Applied,
    Unchanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceInitialAccountState {
    pub(crate) enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourcePlan {
    pub(crate) guarantee: ResourceGuarantee,
    pub(crate) allowed_attributes: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    pub(crate) destination: Option<ResourceDestination>,
    /// Frozen source policy, not a caller-controlled security attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) initial_account_state: Option<ResourceInitialAccountState>,
    pub(crate) preconditions: ResourcePreconditions,
    pub(crate) serialization: ResourceSerialization,
    pub(crate) limitations: Vec<ResourcePlanLimitation>,
    pub(crate) changes: Vec<ResourcePlanChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceSerialization {
    UrmObject,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourcePlanLimitation {
    ExternalWriterRace,
    DestinationParentMetadata,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourcePlanReceipt {
    pub(crate) operation_id: Uuid,
    pub(crate) plan: ResourcePlan,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResourceIntentValue {
    String(String),
    Integer(i64),
    Number(f64),
    Boolean(bool),
    Datetime(String),
    StringList(Vec<String>),
    Reference(ResourceRef),
    ReferenceList(Vec<ResourceRef>),
    Null(()),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResourceVersionSelection {
    Observe,
    Exact { version: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceOperationIntent {
    pub(crate) target: ResourceTarget,
    pub(crate) operation: String,
    pub(crate) required_guarantee: ResourceGuarantee,
    #[serde(default)]
    pub(crate) values: BTreeMap<String, ResourceIntentValue>,
    #[serde(default)]
    pub(crate) secret_refs: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) version: Option<ResourceVersionSelection>,
    #[serde(default)]
    #[schema(required = true)]
    pub(crate) destination: Option<ResourceDestination>,
}

impl ResourceOperationIntent {
    pub(crate) fn to_request_without_observation(
        &self,
    ) -> Result<ResourceOperationRequest, ResourceErrorCode> {
        let mut values = BTreeMap::new();
        for (name, value) in &self.values {
            let encoded =
                serde_json::to_value(value).map_err(|_| ResourceErrorCode::InvalidRequest)?;
            values.insert(
                name.clone(),
                encoded.get("value").cloned().ok_or(ResourceErrorCode::InvalidRequest)?,
            );
        }
        for (name, reference) in &self.secret_refs {
            if values.insert(name.clone(), serde_json::Value::String(reference.clone())).is_some() {
                return Err(ResourceErrorCode::InvalidRequest);
            }
        }
        Ok(ResourceOperationRequest {
            target: self.target.clone(),
            operation: self.operation.clone(),
            required_guarantee: self.required_guarantee,
            values,
            preconditions: ResourcePreconditions {
                version: match &self.version {
                    Some(ResourceVersionSelection::Exact { version }) => Some(version.clone()),
                    _ => None,
                },
                expectations: BTreeMap::new(),
            },
            destination: self.destination.clone(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourcePlanChange {
    pub(crate) attribute: String,
    #[schema(required = true)]
    pub(crate) before: Option<serde_json::Value>,
    #[schema(required = true)]
    pub(crate) after: Option<serde_json::Value>,
    pub(crate) redacted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ResourceReadRequest {
    List {
        source_id: Uuid,
        resource_type: String,
        #[serde(default)]
        query: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default = "default_read_limit")]
        limit: u16,
    },
    Get {
        r#ref: ResourceRef,
    },
    Probe {
        source_id: Uuid,
    },
}

fn default_read_limit() -> u16 {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceFreshness {
    origin: ResourceOrigin,
    #[serde(with = "time::serde::rfc3339")]
    observed_at: time::OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schema(required = true)]
    expires_at: Option<time::OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceOrigin {
    Live,
    Snapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceObject {
    r#ref: ResourceRef,
    #[serde(default)]
    #[schema(required = true)]
    attributes: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    #[schema(required = true)]
    redacted_fields: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    unavailable_fields: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    version: Option<String>,
    freshness: ResourceFreshness,
    #[serde(default)]
    #[schema(required = true)]
    supported_operations: Vec<String>,
}

impl ResourceObject {
    pub(crate) fn reference(&self) -> &ResourceRef {
        &self.r#ref
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourcePage {
    items: Vec<ResourceObject>,
    #[serde(default)]
    #[schema(required = true)]
    next_cursor: Option<String>,
    freshness: ResourceFreshness,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceProbeResult {
    status: ResourceProbeStatus,
    freshness: ResourceFreshness,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceProbeStatus {
    Ok,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub(crate) enum ResourceReadResult {
    Page(ResourcePage),
    Object(ResourceObject),
    Probe(ResourceProbeResult),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceErrorCode {
    Unsupported,
    InvalidRequest,
    InvalidCursor,
    NotFound,
    PermissionDenied,
    Conflict,
    InvalidSecret,
    Unavailable,
    Timeout,
    InvalidProviderResponse,
    IdentityMismatch,
    EffectUnknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceReadError {
    pub(crate) code: ResourceErrorCode,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceProviderSpec {
    version: u32,
    #[serde(default)]
    #[schema(required = true)]
    probe: bool,
    #[serde(default)]
    #[schema(required = true)]
    types: Vec<ResourceTypeSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ResourceTypeSpec {
    name: String,
    title: String,
    identity_attribute: String,
    #[serde(default)]
    #[schema(required = true)]
    read: ResourceReadCapabilities,
    #[serde(default)]
    #[schema(required = true)]
    attributes: Vec<ResourceAttributeSpec>,
    #[serde(default)]
    #[schema(required = true)]
    operations: Vec<ResourceOperationSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ResourceReadCapabilities {
    #[serde(default)]
    #[schema(required = true)]
    list: bool,
    #[serde(default)]
    #[schema(required = true)]
    get: bool,
    #[serde(default)]
    #[schema(required = true)]
    search: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ResourceAttributeSpec {
    name: String,
    title: String,
    value_type: ResourceValueType,
    mutation_class: ResourceMutationClass,
    #[serde(default)]
    #[schema(required = true)]
    mutable: bool,
    #[serde(default)]
    #[schema(required = true)]
    nullable: bool,
    #[serde(default)]
    #[schema(required = true)]
    visibility: ResourceVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceMutationClass {
    Ordinary,
    Protected,
    Security,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceValueType {
    String,
    Integer,
    Number,
    Boolean,
    Datetime,
    StringList,
    Reference,
    ReferenceList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceVisibility {
    #[default]
    Public,
    Redacted,
    Secret,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct ResourceOperationSpec {
    name: String,
    action: String,
    permission: String,
    target: ResourceTargetKind,
    effect: ResourceEffect,
    idempotency: ResourceIdempotency,
    guarantee: ResourceGuarantee,
    #[serde(default)]
    #[schema(required = true)]
    managed_by: ResourceManagedBy,
    #[serde(default)]
    #[schema(required = true)]
    attributes: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    expectation_attributes: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    secret_attributes: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    security_attributes: Vec<String>,
    #[serde(default)]
    #[schema(required = true)]
    destination: ResourceDestinationMode,
    /// A provider assertion, serialized like every other capability default.
    #[serde(default)]
    #[schema(required = true)]
    destination_effect: ResourceDestinationEffect,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceDestinationEffect {
    #[default]
    None,
    OperationalMetadata,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceDestinationMode {
    #[default]
    None,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceEffect {
    Read,
    Write,
    Create,
    Access,
    Destructive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceTargetKind {
    Object,
    Collection,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceIdempotency {
    Safe,
    ProviderKey,
    Unsafe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceGuarantee {
    BackendAtomic,
    ObservedWrite,
    ObservedPrecondition,
    Create,
    ReadOnly,
    AccessOwner,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ResourceManagedBy {
    #[default]
    Resource,
    Access,
}

fn valid_destructive_contract(operation: &ResourceOperationSpec) -> bool {
    operation.effect != ResourceEffect::Destructive
        || (operation.target == ResourceTargetKind::Object
            && operation.managed_by == ResourceManagedBy::Resource
            && matches!(
                operation.guarantee,
                ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite
            )
            && operation.attributes.is_empty()
            && operation.expectation_attributes.is_empty()
            && operation.secret_attributes.is_empty()
            && operation.security_attributes.is_empty()
            && !operation.action.starts_with("access.")
            && !matches!(
                operation.action.as_str(),
                "directory.add_to_groups" | "directory.remove_from_groups"
            ))
}

fn valid_identity_attribute(attribute: &ResourceAttributeSpec) -> bool {
    !attribute.mutable
        && !attribute.nullable
        && attribute.visibility == ResourceVisibility::Public
        && attribute.value_type == ResourceValueType::String
        && attribute.mutation_class == ResourceMutationClass::Protected
}

impl ResourceOperationSpec {
    /// A write name may come from the ordinary, secret or security list, never elsewhere.
    fn allows_attribute(&self, name: &str) -> bool {
        self.attributes
            .iter()
            .chain(&self.secret_attributes)
            .chain(&self.security_attributes)
            .any(|item| item.as_str() == name)
    }

    /// Plan projection order: ordinary, then secret, then security attributes.
    fn writable_attributes(&self) -> Vec<String> {
        let mut names = self.attributes.clone();
        names.extend(self.secret_attributes.iter().cloned());
        names.extend(self.security_attributes.iter().cloned());
        names
    }

    /// A versioned write the backend commits as one unit. Credentials, security
    /// state and a destination travel only here.
    fn atomic_write(&self) -> bool {
        self.effect == ResourceEffect::Write
            && matches!(
                self.guarantee,
                ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite
            )
    }

    /// A write that declares writable names takes at least one supplied field; an
    /// operation with no writable names (a destination-only move) does not.
    fn requires_supplied_field(&self) -> bool {
        self.effect == ResourceEffect::Write && !self.writable_attributes().is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedAccessOperation {
    pub(crate) resource_type: String,
    pub(crate) name: String,
    pub(crate) action: String,
    pub(crate) permission: String,
    pub(crate) guarantee: ResourceGuarantee,
}

/// One provider operation the resource owner manages, as an MCP tool sees it.
pub(crate) struct McpOperation<'a> {
    pub(crate) destination_required: bool,
    pub(crate) resource_type: &'a str,
    pub(crate) title: &'a str,
    pub(crate) name: &'a str,
    pub(crate) permission: &'a str,
    pub(crate) collection: bool,
    pub(crate) guarantee: ResourceGuarantee,
}

impl ResourceProviderSpec {
    /// Provider operations the resource owner manages: `managed_by` resource,
    /// never the access owner's effect, and no `access.*` action. Which
    /// credential may see one is the caller's decision.
    /// Provider types whose live read the MCP surface may expose.
    pub(crate) fn readable_resource_types(&self) -> impl Iterator<Item = (&str, &str)> {
        self.types
            .iter()
            .filter(|resource| resource.read.get)
            .map(|resource| (resource.name.as_str(), resource.title.as_str()))
    }

    pub(crate) fn resource_managed_operations(&self) -> impl Iterator<Item = McpOperation<'_>> {
        self.types.iter().flat_map(|resource| {
            resource
                .operations
                .iter()
                .filter(|operation| {
                    operation.managed_by == ResourceManagedBy::Resource
                        && operation.effect != ResourceEffect::Access
                        && !operation.action.starts_with("access.")
                })
                .map(|operation| McpOperation {
                    destination_required: operation.destination
                        == ResourceDestinationMode::Required,
                    resource_type: &resource.name,
                    title: &resource.title,
                    name: &operation.name,
                    permission: &operation.permission,
                    collection: operation.target == ResourceTargetKind::Collection,
                    guarantee: operation.guarantee,
                })
        })
    }
}

impl ResourceProviderSpec {
    /// Classify one pinned capability; authorization and invocation are separate.
    pub(crate) fn operation_effect(
        &self,
        target: &ResourceTarget,
        operation: &str,
    ) -> Result<ResourceEffect, ResourceErrorCode> {
        if self.version != 1 {
            return Err(ResourceErrorCode::Unsupported);
        }
        let (resource_type, target_kind) = match target {
            ResourceTarget::Object { r#ref } => {
                if !valid_resource_ref(r#ref) {
                    return Err(ResourceErrorCode::InvalidRequest);
                }
                (r#ref.resource_type.as_str(), ResourceTargetKind::Object)
            }
            ResourceTarget::Collection { r#ref } => {
                if !valid_name(&r#ref.resource_type) {
                    return Err(ResourceErrorCode::InvalidRequest);
                }
                (r#ref.resource_type.as_str(), ResourceTargetKind::Collection)
            }
        };
        let mut types = self.types.iter().filter(|item| item.name == resource_type);
        let resource = types.next().ok_or(ResourceErrorCode::Unsupported)?;
        if types.next().is_some() {
            return Err(ResourceErrorCode::Unsupported);
        }
        let mut identities = resource
            .attributes
            .iter()
            .filter(|attribute| attribute.name == resource.identity_attribute);
        let identity = identities.next().ok_or(ResourceErrorCode::Unsupported)?;
        if identities.next().is_some() || !valid_identity_attribute(identity) {
            return Err(ResourceErrorCode::Unsupported);
        }
        let mut operations = resource.operations.iter().filter(|item| item.name == operation);
        let descriptor = operations.next().ok_or(ResourceErrorCode::Unsupported)?;
        if operations.next().is_some() {
            return Err(ResourceErrorCode::Unsupported);
        }
        if descriptor.target != target_kind {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        if !valid_destructive_contract(descriptor) {
            return Err(ResourceErrorCode::Unsupported);
        }
        Ok(descriptor.effect.clone())
    }

    pub(crate) fn managed_access_operation(
        &self,
        resource_type: &str,
        action: &str,
    ) -> Result<ManagedAccessOperation, ResourceErrorCode> {
        if !matches!(action, "access.grant" | "access.adopt" | "access.renew" | "access.revoke") {
            return Err(ResourceErrorCode::Unsupported);
        }
        let types: Vec<_> = self.types.iter().filter(|item| item.name == resource_type).collect();
        let [resource] = types.as_slice() else {
            return Err(ResourceErrorCode::Unsupported);
        };
        let matches: Vec<_> =
            resource.operations.iter().filter(|item| item.action == action).collect();
        let [operation] = matches.as_slice() else {
            return Err(ResourceErrorCode::Unsupported);
        };
        if operation.target != ResourceTargetKind::Object
            || operation.effect != ResourceEffect::Access
            || operation.guarantee != ResourceGuarantee::AccessOwner
            || operation.managed_by != ResourceManagedBy::Access
            || !operation.attributes.is_empty()
            || !operation.expectation_attributes.is_empty()
            || !operation.secret_attributes.is_empty()
            || !operation.security_attributes.is_empty()
            || resource.operations.iter().filter(|item| item.name == operation.name).count() != 1
        {
            return Err(ResourceErrorCode::Unsupported);
        }
        Ok(ManagedAccessOperation {
            resource_type: resource_type.to_owned(),
            name: operation.name.clone(),
            action: operation.action.clone(),
            permission: operation.permission.clone(),
            guarantee: operation.guarantee,
        })
    }

    /// A grant key must identify one operation or one reference-only access role, never both.
    pub(crate) fn grant_eligible(
        &self,
        resource_type: &str,
        operation: &str,
        target: &str,
        attributes: &[String],
    ) -> bool {
        let types: Vec<_> = self.types.iter().filter(|item| item.name == resource_type).collect();
        let [resource] = types.as_slice() else {
            return false;
        };
        let named: Vec<_> =
            resource.operations.iter().filter(|item| item.name == operation).collect();
        let reference = matches!(target, "object" | "collection")
            && attributes.is_empty()
            && resource.read.get
            && self
                .types
                .iter()
                .any(|owner| self.managed_access_operation(&owner.name, operation).is_ok());
        if reference && !named.is_empty() {
            return false;
        }
        if reference {
            return true;
        }
        let [entry] = named.as_slice() else {
            return false;
        };
        if match entry.target {
            ResourceTargetKind::Object => target != "object",
            ResourceTargetKind::Collection => target != "collection",
        } {
            return false;
        }
        if entry.managed_by == ResourceManagedBy::Access {
            return attributes.is_empty()
                && self.managed_access_operation(resource_type, &entry.action).is_ok();
        }
        entry.effect != ResourceEffect::Access
            && !entry.action.starts_with("access.")
            && attributes.iter().all(|name| {
                (entry.attributes.contains(name)
                    || entry.secret_attributes.contains(name)
                    || entry.security_attributes.contains(name))
                    && resource
                        .attributes
                        .iter()
                        .any(|attribute| attribute.name == *name && attribute.mutable)
            })
    }

    pub(crate) fn reference_grant_eligible(&self, resource_type: &str, action: &str) -> bool {
        self.grant_eligible(resource_type, action, "object", &[])
            && self
                .types
                .iter()
                .find(|item| item.name == resource_type)
                .is_some_and(|item| !item.operations.iter().any(|entry| entry.name == action))
    }

    /// A destination grant names one object type, one operation and one
    /// container type: the operation must be the atomic resource-owned object
    /// write that owns a destination, and the container must be readable in the
    /// same spec. The container declares no operation of its own.
    pub(crate) fn destination_grant_eligible(
        &self,
        resource_type: &str,
        operation: &str,
        container_type: &str,
    ) -> bool {
        let types: Vec<_> = self.types.iter().filter(|item| item.name == resource_type).collect();
        let [resource] = types.as_slice() else {
            return false;
        };
        let named: Vec<_> =
            resource.operations.iter().filter(|item| item.name == operation).collect();
        let [entry] = named.as_slice() else {
            return false;
        };
        entry.target == ResourceTargetKind::Object
            && entry.effect == ResourceEffect::Write
            && matches!(
                entry.guarantee,
                ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite
            )
            && entry.managed_by == ResourceManagedBy::Resource
            && entry.destination == ResourceDestinationMode::Required
            && self.types.iter().any(|item| item.name == container_type && item.read.get)
    }

    /// D1-D6 and D8: a destination exists only when declared. The provider guards
    /// the destination parent by immutable identity and refuses `unsupported`
    /// before any effect when it cannot. D6 refuses the parent being the object
    /// itself; a same-type nonself parent is a legitimate container.
    fn validate_destination(
        &self,
        target: &ResourceTarget,
        destination: Option<&ResourceDestination>,
        operation: &ResourceOperationSpec,
    ) -> Result<(), ResourceErrorCode> {
        let destination = match (operation.destination, destination) {
            (ResourceDestinationMode::None, None) => return Ok(()),
            (ResourceDestinationMode::Required, Some(destination)) => destination,
            _ => return Err(ResourceErrorCode::InvalidRequest),
        };
        let ResourceTarget::Object { r#ref } = target else {
            return Err(ResourceErrorCode::InvalidRequest);
        };
        let parent = &destination.parent;
        if !valid_resource_ref(parent)
            || !valid_destination_name(&destination.name)
            || parent.source_id != r#ref.source_id
            || parent == r#ref
        {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        if !self.types.iter().any(|item| item.name == parent.resource_type && item.read.get) {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        Ok(())
    }

    pub(crate) fn validate_intent(
        &self,
        intent: &ResourceOperationIntent,
    ) -> Result<(), ResourceErrorCode> {
        let (name, target) = match &intent.target {
            ResourceTarget::Object { r#ref } if valid_resource_ref(r#ref) => {
                (r#ref.resource_type.as_str(), ResourceTargetKind::Object)
            }
            ResourceTarget::Collection { r#ref } if valid_name(&r#ref.resource_type) => {
                (r#ref.resource_type.as_str(), ResourceTargetKind::Collection)
            }
            _ => return Err(ResourceErrorCode::InvalidRequest),
        };
        let spec = self
            .types
            .iter()
            .find(|item| item.name == name)
            .ok_or(ResourceErrorCode::Unsupported)?;
        let operation = spec
            .operations
            .iter()
            .find(|item| item.name == intent.operation)
            .ok_or(ResourceErrorCode::Unsupported)?;
        if operation.managed_by == ResourceManagedBy::Access {
            return Err(ResourceErrorCode::Unsupported);
        }
        if operation.target != target || operation.guarantee != intent.required_guarantee {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        self.validate_destination(&intent.target, intent.destination.as_ref(), operation)?;
        // Same supplied-value rule as the request path; a secret reference counts as
        // the supplied field for its declared credential.
        if operation.requires_supplied_field()
            && intent.values.is_empty()
            && intent.secret_refs.is_empty()
        {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        if let Some(ResourceVersionSelection::Exact { version }) = &intent.version
            && !valid_optional_text(Some(version), 2048)
        {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        for (name, value) in &intent.values {
            let attribute = spec
                .attributes
                .iter()
                .find(|item| item.name == *name)
                .ok_or(ResourceErrorCode::InvalidRequest)?;
            let kind = match value {
                ResourceIntentValue::String(_) => Some(ResourceValueType::String),
                ResourceIntentValue::Integer(_) => Some(ResourceValueType::Integer),
                ResourceIntentValue::Number(_) => Some(ResourceValueType::Number),
                ResourceIntentValue::Boolean(_) => Some(ResourceValueType::Boolean),
                ResourceIntentValue::Datetime(_) => Some(ResourceValueType::Datetime),
                ResourceIntentValue::StringList(_) => Some(ResourceValueType::StringList),
                ResourceIntentValue::Reference(_) => Some(ResourceValueType::Reference),
                ResourceIntentValue::ReferenceList(_) => Some(ResourceValueType::ReferenceList),
                ResourceIntentValue::Null(()) => None,
            };
            let encoded =
                serde_json::to_value(value).map_err(|_| ResourceErrorCode::InvalidRequest)?;
            let raw = encoded.get("value").ok_or(ResourceErrorCode::InvalidRequest)?;
            let security = operation.security_attributes.contains(name);
            if intent.secret_refs.contains_key(name)
                || !(security || operation.attributes.contains(name))
                || attribute.visibility != ResourceVisibility::Public
                || (kind.is_some() && raw.is_null())
                || kind.as_ref().is_some_and(|kind| *kind != attribute.value_type)
                || !valid_attribute_value(attribute, raw)
                || (security && is_secret_reference(raw))
            {
                return Err(ResourceErrorCode::InvalidRequest);
            }
        }
        for (name, reference) in &intent.secret_refs {
            // A credential is addressable when the operation declares it either in
            // `secret_attributes` or, for create, as a secret attribute inside
            // `attributes`; the descriptor forbids the latter for atomic writes.
            if (!operation.secret_attributes.contains(name) && !operation.attributes.contains(name))
                || !spec
                    .attributes
                    .iter()
                    .any(|attr| attr.name == *name && attr.visibility == ResourceVisibility::Secret)
                || reference.strip_prefix("secret://").is_none_or(|name| name.trim().is_empty())
            {
                return Err(ResourceErrorCode::InvalidSecret);
            }
        }
        Ok(())
    }

    pub(crate) fn materialize_intent(
        &self,
        intent: &ResourceOperationIntent,
        source_id: Uuid,
        observation: Option<&ResourceObject>,
    ) -> Result<ResourceOperationRequest, ResourceErrorCode> {
        self.validate_intent(intent)?;
        let mut request = intent.to_request_without_observation()?;
        if matches!(&intent.version, Some(ResourceVersionSelection::Observe)) {
            let observed = observation.ok_or(ResourceErrorCode::Conflict)?;
            request.preconditions.version.clone_from(&observed.version);
            if matches!(
                intent.required_guarantee,
                ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite
            ) && request.preconditions.version.is_none()
            {
                return Err(ResourceErrorCode::Conflict);
            }
        }
        if intent.required_guarantee == ResourceGuarantee::ObservedPrecondition {
            let object = observation.ok_or(ResourceErrorCode::InvalidRequest)?;
            let resource_type = match &intent.target {
                ResourceTarget::Object { r#ref } => r#ref.resource_type.as_str(),
                ResourceTarget::Collection { .. } => return Err(ResourceErrorCode::InvalidRequest),
            };
            let spec = self
                .types
                .iter()
                .find(|item| item.name == resource_type)
                .ok_or(ResourceErrorCode::Unsupported)?;
            let operation = spec
                .operations
                .iter()
                .find(|item| item.name == intent.operation)
                .ok_or(ResourceErrorCode::Unsupported)?;
            for name in request.values.keys().chain(operation.expectation_attributes.iter()) {
                if object.redacted_fields.contains(name) || object.unavailable_fields.contains(name)
                {
                    return Err(ResourceErrorCode::Conflict);
                }
                let expectation = match object.attributes.get(name) {
                    Some(value) => ResourceAttributeExpectation::Present { value: value.clone() },
                    None => ResourceAttributeExpectation::Absent,
                };
                request.preconditions.expectations.insert(name.clone(), expectation);
            }
        }
        self.plan_operation(&request, source_id, observation)?;
        Ok(request)
    }

    pub(crate) fn project_operation_request(
        &self,
        request: &ResourceOperationRequest,
    ) -> Result<ResourceOperationRequest, ResourceErrorCode> {
        let kind = match &request.target {
            ResourceTarget::Object { r#ref } => &r#ref.resource_type,
            ResourceTarget::Collection { r#ref } => &r#ref.resource_type,
        };
        let spec = self
            .types
            .iter()
            .find(|item| item.name == *kind)
            .ok_or(ResourceErrorCode::InvalidProviderResponse)?;
        let mut projected = request.clone();
        // Ordinary, secret and security names all resolve against the declared attributes;
        // only public ones survive projection.
        for (name, value) in &mut projected.values {
            let attribute = spec
                .attributes
                .iter()
                .find(|item| item.name == *name)
                .ok_or(ResourceErrorCode::InvalidProviderResponse)?;
            if attribute.visibility != ResourceVisibility::Public {
                *value = serde_json::Value::Null;
            }
        }
        Ok(projected)
    }
    pub(crate) fn sanitize_operation_result(
        &self,
        request: &ResourceOperationRequest,
        result: &mut ResourceOperationResult,
    ) -> Result<(), ResourceErrorCode> {
        let (source_id, resource_type, expected_id) = match &request.target {
            ResourceTarget::Object { r#ref } => {
                (r#ref.source_id, r#ref.resource_type.as_str(), Some(r#ref.external_id.as_str()))
            }
            ResourceTarget::Collection { r#ref } => {
                (r#ref.source_id, r#ref.resource_type.as_str(), None)
            }
        };
        let resource = self
            .types
            .iter()
            .find(|item| item.name == resource_type)
            .ok_or(ResourceErrorCode::EffectUnknown)?;
        let operation = resource
            .operations
            .iter()
            .find(|item| item.name == request.operation)
            .ok_or(ResourceErrorCode::EffectUnknown)?;
        let mut names = HashSet::new();
        if result.changed_attributes.iter().any(|name| {
            !names.insert(name)
                || !operation.allows_attribute(name)
                || !request.values.contains_key(name)
        }) {
            return Err(ResourceErrorCode::EffectUnknown);
        }
        if let Some(object) = &mut result.resource {
            if object.r#ref.source_id != source_id
                || object.r#ref.resource_type != resource_type
                || expected_id.is_some_and(|id| id != object.r#ref.external_id)
            {
                return Err(ResourceErrorCode::EffectUnknown);
            }
            sanitize_object(resource, object).map_err(|_| ResourceErrorCode::EffectUnknown)?;
        } else if expected_id.is_none() {
            return Err(ResourceErrorCode::EffectUnknown);
        }
        Ok(())
    }
    pub(crate) fn operation_permission(&self, request: &ResourceOperationRequest) -> Option<&str> {
        let (name, target) = match &request.target {
            ResourceTarget::Object { r#ref } => {
                (r#ref.resource_type.as_str(), ResourceTargetKind::Object)
            }
            ResourceTarget::Collection { r#ref } => {
                (r#ref.resource_type.as_str(), ResourceTargetKind::Collection)
            }
        };
        let operation = self
            .types
            .iter()
            .find(|item| item.name == name)?
            .operations
            .iter()
            .find(|item| item.name == request.operation)?;
        (operation.target == target
            && operation.managed_by == ResourceManagedBy::Resource
            && operation.effect != ResourceEffect::Access)
            .then_some(operation.permission.as_str())
    }
    pub(crate) fn plan_operation(
        &self,
        request: &ResourceOperationRequest,
        source_id: Uuid,
        observation: Option<&ResourceObject>,
    ) -> Result<(String, String, ResourcePlan), ResourceErrorCode> {
        let (spec, operation) = self.plan_contract(request, source_id)?;
        validate_plan_guarantee(spec, operation, request)?;
        validate_plan_observation(spec, operation, request, observation)?;
        if !valid_optional_text(request.preconditions.version.as_deref(), 2048) {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        let changes = plan_changes(spec, operation, request, observation)?;
        let plan = plan_record(operation, request, changes);
        Ok((operation.action.clone(), operation.permission.clone(), plan))
    }

    /// Resolves the request against the declared contract: the pinned target, the
    /// resource-owned operation of that kind, its guarantee, destination and the
    /// supplied-value rule. Observation and planning own their own phases.
    fn plan_contract(
        &self,
        request: &ResourceOperationRequest,
        source_id: Uuid,
    ) -> Result<(&ResourceTypeSpec, &ResourceOperationSpec), ResourceErrorCode> {
        let (resource_type, target) = resolve_target(&request.target, source_id)?;
        let spec = self
            .types
            .iter()
            .find(|item| item.name == resource_type)
            .ok_or(ResourceErrorCode::Unsupported)?;
        let operation = spec
            .operations
            .iter()
            .find(|item| item.name == request.operation)
            .ok_or(ResourceErrorCode::Unsupported)?;
        validate_plan_operation(operation, &target, request.required_guarantee)?;
        self.validate_destination(&request.target, request.destination.as_ref(), operation)?;
        validate_supplied_values(request, operation)?;
        Ok((spec, operation))
    }

    pub(crate) fn supports_context_operation(
        &self,
        object: &ResourceObject,
        operation: &str,
        guarantee: ResourceGuarantee,
    ) -> bool {
        object.supported_operations.iter().any(|name| name == operation)
            && self.types.iter().any(|kind| {
                kind.name == object.r#ref.resource_type
                    && kind.operations.iter().any(|spec| {
                        spec.name == operation
                            && spec.target == ResourceTargetKind::Object
                            && spec.managed_by == ResourceManagedBy::Resource
                            && spec.effect != ResourceEffect::Access
                            && spec.guarantee == guarantee
                    })
            })
    }

    pub(crate) fn validate_read(
        &self,
        request: &ResourceReadRequest,
        source_id: Uuid,
    ) -> Result<(), ResourceErrorCode> {
        let (requested_source, resource_type, supported) = match request {
            ResourceReadRequest::Probe { source_id } => (*source_id, None, self.probe),
            ResourceReadRequest::Get { r#ref } => {
                if !valid_resource_ref(r#ref) {
                    return Err(ResourceErrorCode::InvalidRequest);
                }
                (r#ref.source_id, Some(r#ref.resource_type.as_str()), true)
            }
            ResourceReadRequest::List { source_id, resource_type, query, cursor, limit } => {
                if !valid_name(resource_type)
                    || !(1..=200).contains(limit)
                    || !valid_optional_text(query.as_deref(), 512)
                    || !valid_optional_text(cursor.as_deref(), 4096)
                {
                    return Err(ResourceErrorCode::InvalidRequest);
                }
                (*source_id, Some(resource_type.as_str()), true)
            }
        };
        if requested_source != source_id {
            return Err(ResourceErrorCode::InvalidRequest);
        }
        if !supported {
            return Err(ResourceErrorCode::Unsupported);
        }
        if let Some(name) = resource_type {
            let resource = self
                .types
                .iter()
                .find(|item| item.name == name)
                .ok_or(ResourceErrorCode::Unsupported)?;
            let allowed = match request {
                ResourceReadRequest::Get { .. } => resource.read.get,
                ResourceReadRequest::List { query, .. } => {
                    resource.read.list && (query.is_none() || resource.read.search)
                }
                ResourceReadRequest::Probe { .. } => false,
            };
            if !allowed {
                return Err(ResourceErrorCode::Unsupported);
            }
        }
        Ok(())
    }

    pub(crate) fn sanitize_read_result(
        &self,
        request: &ResourceReadRequest,
        result: &mut ResourceReadResult,
    ) -> Result<(), ResourceErrorCode> {
        let invalid = || ResourceErrorCode::InvalidProviderResponse;
        match (request, result) {
            (ResourceReadRequest::Probe { .. }, ResourceReadResult::Probe(probe)) => {
                valid_live(&probe.freshness)
            }
            (ResourceReadRequest::Get { r#ref }, ResourceReadResult::Object(object)) => {
                if object.r#ref.source_id != r#ref.source_id
                    || object.r#ref.resource_type != r#ref.resource_type
                    || object.r#ref.external_id != r#ref.external_id
                {
                    return Err(invalid());
                }
                let resource = self
                    .types
                    .iter()
                    .find(|item| item.name == r#ref.resource_type)
                    .ok_or_else(invalid)?;
                sanitize_object(resource, object)
            }
            (
                ResourceReadRequest::List { source_id, resource_type, limit, cursor, .. },
                ResourceReadResult::Page(page),
            ) => {
                valid_live(&page.freshness)?;
                if page.items.len() > usize::from(*limit)
                    || !valid_optional_text(page.next_cursor.as_deref(), 4096)
                    || (page.next_cursor.is_some() && page.next_cursor == *cursor)
                {
                    return Err(invalid());
                }
                let resource = self
                    .types
                    .iter()
                    .find(|item| item.name == *resource_type)
                    .ok_or_else(invalid)?;
                let mut ids = HashSet::new();
                for object in &mut page.items {
                    if object.r#ref.source_id != *source_id
                        || object.r#ref.resource_type != *resource_type
                        || !ids.insert(object.r#ref.external_id.clone())
                    {
                        return Err(invalid());
                    }
                    sanitize_object(resource, object)?;
                }
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    pub(crate) fn validate(
        &self,
        own_actions: &HashSet<&str>,
        all_actions: &HashSet<&str>,
    ) -> Result<(), &'static str> {
        if self.version != 1 || self.types.len() > 128 {
            return Err("unsupported resource version");
        }
        let mut types = HashSet::new();
        for resource in &self.types {
            if !valid_name(&resource.name)
                || !valid_title(&resource.title)
                || !valid_name(&resource.identity_attribute)
                || resource.attributes.len() > 128
                || resource.operations.len() > 128
                || !types.insert(&resource.name)
            {
                return Err("invalid or duplicate resource type");
            }
            if resource.read.search && !resource.read.list {
                return Err("resource search requires list");
            }
            let attributes = validate_resource_attributes(resource)?;
            validate_resource_operations(resource, &attributes, own_actions, all_actions)?;
        }
        Ok(())
    }
}

/// The caller's target must be a well-formed identity of the pinned source.
fn resolve_target(
    target: &ResourceTarget,
    source_id: Uuid,
) -> Result<(&str, ResourceTargetKind), ResourceErrorCode> {
    match target {
        ResourceTarget::Object { r#ref } => {
            if !valid_resource_ref(r#ref) || r#ref.source_id != source_id {
                return Err(ResourceErrorCode::InvalidRequest);
            }
            Ok((r#ref.resource_type.as_str(), ResourceTargetKind::Object))
        }
        ResourceTarget::Collection { r#ref } => {
            if !valid_name(&r#ref.resource_type) || r#ref.source_id != source_id {
                return Err(ResourceErrorCode::InvalidRequest);
            }
            Ok((r#ref.resource_type.as_str(), ResourceTargetKind::Collection))
        }
    }
}

/// Only a resource-owned operation of the declared target kind and guarantee plans;
/// the access owner's operations and the membership actions never do.
fn validate_plan_operation(
    operation: &ResourceOperationSpec,
    target: &ResourceTargetKind,
    guarantee: ResourceGuarantee,
) -> Result<(), ResourceErrorCode> {
    if operation.target != *target {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    if operation.managed_by != ResourceManagedBy::Resource
        || operation.effect == ResourceEffect::Access
        || operation.action.starts_with("access.")
        || matches!(
            operation.action.as_str(),
            "directory.add_to_groups" | "directory.remove_from_groups"
        )
    {
        return Err(ResourceErrorCode::Unsupported);
    }
    if guarantee != operation.guarantee {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    Ok(())
}

/// A write that declares writable names must be supplied with at least one of them;
/// a supplied value equal to the observation is still a supplied field. An operation
/// with no writable names (a destination-only move) stays valid.
fn validate_supplied_values(
    request: &ResourceOperationRequest,
    operation: &ResourceOperationSpec,
) -> Result<(), ResourceErrorCode> {
    if operation.requires_supplied_field() && request.values.is_empty() {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    Ok(())
}

/// The guarantee decides which preconditions the request may carry: a version for an
/// atomic write, exactly the observed fields for an observed precondition, neither
/// otherwise.
fn validate_plan_guarantee(
    spec: &ResourceTypeSpec,
    operation: &ResourceOperationSpec,
    request: &ResourceOperationRequest,
) -> Result<(), ResourceErrorCode> {
    match operation.guarantee {
        ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite => {
            if request.preconditions.version.is_none() {
                return Err(ResourceErrorCode::Conflict);
            }
            if !request.preconditions.expectations.is_empty() {
                return Err(ResourceErrorCode::InvalidRequest);
            }
        }
        ResourceGuarantee::ObservedPrecondition => validate_expectations(spec, operation, request)?,
        _ => {
            if request.preconditions.version.is_some()
                || !request.preconditions.expectations.is_empty()
            {
                return Err(ResourceErrorCode::InvalidRequest);
            }
        }
    }
    Ok(())
}

/// An observed precondition covers the supplied values and the declared expectation
/// attributes, each typed against its declared attribute.
fn validate_expectations(
    spec: &ResourceTypeSpec,
    operation: &ResourceOperationSpec,
    request: &ResourceOperationRequest,
) -> Result<(), ResourceErrorCode> {
    let required: HashSet<&str> = request
        .values
        .keys()
        .map(String::as_str)
        .chain(operation.expectation_attributes.iter().map(String::as_str))
        .collect();
    if request.values.is_empty()
        || required.len() != request.preconditions.expectations.len()
        || request.preconditions.expectations.keys().any(|name| !required.contains(name.as_str()))
    {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    for (name, expected) in &request.preconditions.expectations {
        let attribute = spec
            .attributes
            .iter()
            .find(|attribute| attribute.name == *name)
            .ok_or(ResourceErrorCode::InvalidRequest)?;
        if let ResourceAttributeExpectation::Present { value } = expected
            && !valid_attribute_value(attribute, value)
        {
            return Err(ResourceErrorCode::InvalidRequest);
        }
    }
    Ok(())
}

/// The observation must be the live, identified object the request names, carry the
/// matching version and satisfy every declared expectation. A collection operation
/// plans without one.
fn validate_plan_observation(
    spec: &ResourceTypeSpec,
    operation: &ResourceOperationSpec,
    request: &ResourceOperationRequest,
    observation: Option<&ResourceObject>,
) -> Result<(), ResourceErrorCode> {
    match (&request.target, observation) {
        (ResourceTarget::Object { r#ref }, Some(object)) => {
            if object.r#ref.source_id != r#ref.source_id
                || object.r#ref.resource_type != r#ref.resource_type
                || object.r#ref.external_id != r#ref.external_id
            {
                return Err(ResourceErrorCode::InvalidRequest);
            }
            if !object.supported_operations.contains(&operation.name) {
                return Err(ResourceErrorCode::Unsupported);
            }
            valid_live(&object.freshness)?;
            if object.attributes.get(&spec.identity_attribute).and_then(serde_json::Value::as_str)
                != Some(r#ref.external_id.as_str())
                || object.redacted_fields.contains(&spec.identity_attribute)
                || object.unavailable_fields.contains(&spec.identity_attribute)
            {
                return Err(ResourceErrorCode::InvalidProviderResponse);
            }
            if request.preconditions.version.is_some()
                && request.preconditions.version != object.version
            {
                return Err(ResourceErrorCode::Conflict);
            }
            validate_observed_expectations(object, request)
        }
        (ResourceTarget::Collection { .. }, None) => Ok(()),
        _ => Err(ResourceErrorCode::InvalidRequest),
    }
}

/// An expectation the observation cannot answer is a conflict, never a silent pass.
fn validate_observed_expectations(
    object: &ResourceObject,
    request: &ResourceOperationRequest,
) -> Result<(), ResourceErrorCode> {
    for (name, expected) in &request.preconditions.expectations {
        if object.redacted_fields.contains(name) || object.unavailable_fields.contains(name) {
            return Err(ResourceErrorCode::Conflict);
        }
        match expected {
            ResourceAttributeExpectation::Absent if object.attributes.contains_key(name) => {
                return Err(ResourceErrorCode::Conflict);
            }
            ResourceAttributeExpectation::Present { value }
                if object.attributes.get(name) != Some(value) =>
            {
                return Err(ResourceErrorCode::Conflict);
            }
            _ => {}
        }
    }
    Ok(())
}

/// One planned change per supplied value, in the request's own order.
fn plan_changes(
    spec: &ResourceTypeSpec,
    operation: &ResourceOperationSpec,
    request: &ResourceOperationRequest,
    observation: Option<&ResourceObject>,
) -> Result<Vec<ResourcePlanChange>, ResourceErrorCode> {
    let mut changes = Vec::new();
    for (name, value) in &request.values {
        if let Some(change) = plan_change(spec, operation, name, value, observation)? {
            changes.push(change);
        }
    }
    Ok(changes)
}

/// A supplied value must be a declared mutable field of the operation. A public field
/// already at the observed value is not a change; a redacted one never reveals it.
fn plan_change(
    spec: &ResourceTypeSpec,
    operation: &ResourceOperationSpec,
    name: &str,
    value: &serde_json::Value,
    observation: Option<&ResourceObject>,
) -> Result<Option<ResourcePlanChange>, ResourceErrorCode> {
    let security = operation.security_attributes.iter().any(|field| field == name);
    if !operation.allows_attribute(name) {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    let attr = spec
        .attributes
        .iter()
        .find(|item| item.name == name && item.mutable)
        .ok_or(ResourceErrorCode::InvalidRequest)?;
    validate_supplied_value(attr, value, security)?;
    let redacted = attr.visibility != ResourceVisibility::Public;
    if !redacted && let Some(object) = observation {
        if object.unavailable_fields.iter().any(|field| field == name)
            || object.redacted_fields.iter().any(|field| field == name)
        {
            return Err(ResourceErrorCode::Conflict);
        }
        if object.attributes.get(name) == Some(value) {
            return Ok(None);
        }
    }
    Ok(Some(ResourcePlanChange {
        attribute: name.to_owned(),
        before: if redacted {
            None
        } else {
            observation.and_then(|object| object.attributes.get(name)).cloned()
        },
        after: if redacted { None } else { Some(value.clone()) },
        redacted,
    }))
}

/// Ordinary, security and secret names each admit their own value shape: a security
/// value is never a secret reference, a secret is always a `secret://` URI, and
/// everything else must match the declared type.
fn validate_supplied_value(
    attr: &ResourceAttributeSpec,
    value: &serde_json::Value,
    security: bool,
) -> Result<(), ResourceErrorCode> {
    if security {
        if is_secret_reference(value) || !valid_attribute_value(attr, value) {
            return Err(ResourceErrorCode::InvalidRequest);
        }
    } else if attr.visibility == ResourceVisibility::Secret {
        if value
            .as_str()
            .and_then(|reference| reference.strip_prefix("secret://"))
            .is_none_or(|reference| reference.trim().is_empty())
        {
            return Err(ResourceErrorCode::InvalidSecret);
        }
    } else if !valid_attribute_value(attr, value) {
        return Err(ResourceErrorCode::InvalidRequest);
    }
    Ok(())
}

/// The frozen plan record: the names, destination and preconditions the request
/// carried, plus the changes this phase approved.
fn plan_record(
    operation: &ResourceOperationSpec,
    request: &ResourceOperationRequest,
    changes: Vec<ResourcePlanChange>,
) -> ResourcePlan {
    ResourcePlan {
        guarantee: operation.guarantee,
        allowed_attributes: operation.writable_attributes(),
        destination: request.destination.clone(),
        initial_account_state: None,
        preconditions: request.preconditions.clone(),
        serialization: if matches!(
            operation.guarantee,
            ResourceGuarantee::BackendAtomic
                | ResourceGuarantee::ObservedWrite
                | ResourceGuarantee::ObservedPrecondition
        ) {
            ResourceSerialization::UrmObject
        } else {
            ResourceSerialization::None
        },
        limitations: plan_limitations(operation),
        changes,
    }
}

/// What the plan cannot guarantee: an observed write races an external writer, and an
/// operational destination leaves the parent's metadata with the provider.
fn plan_limitations(operation: &ResourceOperationSpec) -> Vec<ResourcePlanLimitation> {
    let mut limitations = Vec::new();
    if matches!(
        operation.guarantee,
        ResourceGuarantee::ObservedWrite | ResourceGuarantee::ObservedPrecondition
    ) {
        limitations.push(ResourcePlanLimitation::ExternalWriterRace);
    }
    if operation.destination_effect == ResourceDestinationEffect::OperationalMetadata {
        limitations.push(ResourcePlanLimitation::DestinationParentMetadata);
    }
    limitations
}

/// Declared attributes keyed by name: a credential is always a protected secret and a
/// security-class attribute is always writable and public.
fn validate_resource_attributes(
    resource: &ResourceTypeSpec,
) -> Result<HashMap<&str, &ResourceAttributeSpec>, &'static str> {
    let mut attributes = HashMap::new();
    for attribute in &resource.attributes {
        if !valid_name(&attribute.name)
            || !valid_title(&attribute.title)
            || (attribute.visibility == ResourceVisibility::Secret
                && attribute.mutation_class != ResourceMutationClass::Protected)
            || attributes.insert(attribute.name.as_str(), attribute).is_some()
        {
            return Err("invalid or duplicate resource attribute");
        }
        if attribute.mutation_class == ResourceMutationClass::Security
            && (!attribute.mutable || attribute.visibility != ResourceVisibility::Public)
        {
            return Err("security class attribute must be mutable and public");
        }
    }
    if !attributes
        .get(resource.identity_attribute.as_str())
        .is_some_and(|attribute| valid_identity_attribute(attribute))
    {
        return Err("identity attribute must be declared, public and immutable");
    }
    Ok(attributes)
}

/// One entry per declared operation name, each bound to the resource's attributes and
/// to the shared action catalog.
fn validate_resource_operations(
    resource: &ResourceTypeSpec,
    attributes: &HashMap<&str, &ResourceAttributeSpec>,
    own_actions: &HashSet<&str>,
    all_actions: &HashSet<&str>,
) -> Result<(), &'static str> {
    let mut operations = HashSet::new();
    for operation in &resource.operations {
        if !valid_name(&operation.name)
            || !valid_name(&operation.action)
            || !valid_name(&operation.permission)
            || operation.attributes.len() > 128
            || operation.expectation_attributes.len() > 128
            || operation.secret_attributes.len() > 128
            || operation.security_attributes.len() > 128
            || !operations.insert(&operation.name)
        {
            return Err("invalid or duplicate resource operation");
        }
        validate_operation(operation, resource, attributes, own_actions, all_actions)?;
    }
    Ok(())
}

fn validate_operation(
    operation: &ResourceOperationSpec,
    resource: &ResourceTypeSpec,
    attributes: &HashMap<&str, &ResourceAttributeSpec>,
    own_actions: &HashSet<&str>,
    all_actions: &HashSet<&str>,
) -> Result<(), &'static str> {
    validate_operation_shape(operation, own_actions, all_actions)?;
    validate_operation_attribute_lists(operation)?;
    validate_declared_credentials(operation, attributes)?;
    validate_declared_security(operation, attributes)?;
    validate_operation_destination(operation)?;
    validate_operation_fields(operation, resource, attributes)
}

/// Operation-to-type coherence: a collection target creates, the action is owned by
/// exactly one manager, and the guarantee matches the effect.
fn validate_operation_shape(
    operation: &ResourceOperationSpec,
    own_actions: &HashSet<&str>,
    all_actions: &HashSet<&str>,
) -> Result<(), &'static str> {
    if (operation.target == ResourceTargetKind::Collection)
        != (operation.effect == ResourceEffect::Create)
    {
        return Err("collection target requires create effect and vice versa");
    }
    let allowed = match operation.managed_by {
        ResourceManagedBy::Resource => {
            operation.effect != ResourceEffect::Access
                && operation.guarantee != ResourceGuarantee::AccessOwner
                && !operation.action.starts_with("access.")
                && own_actions.contains(operation.action.as_str())
        }
        ResourceManagedBy::Access => {
            operation.effect == ResourceEffect::Access
                && operation.target == ResourceTargetKind::Object
                && operation.attributes.is_empty()
                && operation.expectation_attributes.is_empty()
                && operation.secret_attributes.is_empty()
                && operation.security_attributes.is_empty()
                && operation.guarantee == ResourceGuarantee::AccessOwner
                && matches!(
                    operation.action.as_str(),
                    "access.grant" | "access.adopt" | "access.renew" | "access.revoke"
                )
                && all_actions.contains(operation.action.as_str())
        }
    };
    if !allowed {
        return Err("invalid resource action reference");
    }
    if matches!(
        operation.action.as_str(),
        "directory.add_to_groups" | "directory.remove_from_groups"
    ) {
        return Err("membership operations require the access owner");
    }
    if (operation.guarantee == ResourceGuarantee::Create)
        != (operation.effect == ResourceEffect::Create)
        || (operation.guarantee == ResourceGuarantee::ReadOnly)
            != (operation.effect == ResourceEffect::Read)
        || (operation.guarantee == ResourceGuarantee::ObservedPrecondition
            && operation.effect != ResourceEffect::Write)
        || (matches!(
            operation.guarantee,
            ResourceGuarantee::BackendAtomic | ResourceGuarantee::ObservedWrite
        ) && !matches!(operation.effect, ResourceEffect::Write | ResourceEffect::Destructive))
        || !valid_destructive_contract(operation)
        || (operation.effect == ResourceEffect::Read && !operation.attributes.is_empty())
        || (operation.guarantee != ResourceGuarantee::ObservedPrecondition
            && !operation.expectation_attributes.is_empty())
    {
        return Err("invalid resource guarantee");
    }
    Ok(())
}

/// S1: both credential lists are unique and mutually disjoint from every other list,
/// checked before any attribute lookup.
fn validate_operation_attribute_lists(
    operation: &ResourceOperationSpec,
) -> Result<(), &'static str> {
    let secret: HashSet<&str> = operation.secret_attributes.iter().map(String::as_str).collect();
    let security: HashSet<&str> =
        operation.security_attributes.iter().map(String::as_str).collect();
    let ordinary: HashSet<&str> = operation.attributes.iter().map(String::as_str).collect();
    let expected: HashSet<&str> =
        operation.expectation_attributes.iter().map(String::as_str).collect();
    if secret.len() != operation.secret_attributes.len()
        || security.len() != operation.security_attributes.len()
        || !secret.is_disjoint(&ordinary)
        || !secret.is_disjoint(&expected)
        || !security.is_disjoint(&ordinary)
        || !security.is_disjoint(&expected)
        || !secret.is_disjoint(&security)
    {
        return Err("operation attribute lists must be unique and disjoint");
    }
    Ok(())
}

/// S2-S3: a credential is a declared protected secret written atomically or at create,
/// never under expectations.
fn validate_declared_credentials(
    operation: &ResourceOperationSpec,
    attributes: &HashMap<&str, &ResourceAttributeSpec>,
) -> Result<(), &'static str> {
    if operation.secret_attributes.iter().any(|field| {
        !valid_name(field)
            || !attributes.get(field.as_str()).is_some_and(|attribute| {
                attribute.mutable
                    && attribute.visibility == ResourceVisibility::Secret
                    && attribute.mutation_class == ResourceMutationClass::Protected
            })
    }) {
        return Err("secret attribute must be declared mutable, secret and protected");
    }
    let accepts_secrets = operation.atomic_write()
        || (operation.effect == ResourceEffect::Create
            && operation.guarantee == ResourceGuarantee::Create);
    if !accepts_secrets && !operation.secret_attributes.is_empty() {
        return Err("secret attributes require atomic write or create");
    }
    Ok(())
}

/// S4-S5: a security attribute is a declared mutable public security attribute written
/// atomically by the resource owner.
fn validate_declared_security(
    operation: &ResourceOperationSpec,
    attributes: &HashMap<&str, &ResourceAttributeSpec>,
) -> Result<(), &'static str> {
    if operation.security_attributes.iter().any(|field| {
        !valid_name(field)
            || !attributes.get(field.as_str()).is_some_and(|attribute| {
                attribute.mutable
                    && attribute.visibility == ResourceVisibility::Public
                    && attribute.mutation_class == ResourceMutationClass::Security
            })
    }) {
        return Err("security attribute must be declared mutable and public");
    }
    if !operation.security_attributes.is_empty()
        && (!operation.atomic_write() || operation.managed_by != ResourceManagedBy::Resource)
    {
        return Err("security attributes require atomic resource write");
    }
    Ok(())
}

/// S6: a destination is an atomic resource-owned object write, and a parent metadata
/// side effect exists only on a declared destination.
fn validate_operation_destination(operation: &ResourceOperationSpec) -> Result<(), &'static str> {
    if operation.destination != ResourceDestinationMode::None
        && (operation.target != ResourceTargetKind::Object
            || !operation.atomic_write()
            || operation.managed_by != ResourceManagedBy::Resource)
    {
        return Err("destination requires atomic resource object write");
    }
    if operation.destination_effect != ResourceDestinationEffect::None
        && operation.destination != ResourceDestinationMode::Required
    {
        return Err("operational destination metadata requires a declared destination");
    }
    Ok(())
}

/// Field contracts: a written name is declared and mutable (ordinary and public, never
/// the identity, under an atomic guarantee), an expectation name is declared and public.
fn validate_operation_fields(
    operation: &ResourceOperationSpec,
    resource: &ResourceTypeSpec,
    attributes: &HashMap<&str, &ResourceAttributeSpec>,
) -> Result<(), &'static str> {
    let mut fields = HashSet::new();
    for field in &operation.attributes {
        if !valid_name(field)
            || !fields.insert(field)
            || !attributes.get(field.as_str()).is_some_and(|attribute| {
                attribute.mutable
                    && attribute.mutation_class != ResourceMutationClass::Security
                    && (!matches!(
                        operation.guarantee,
                        ResourceGuarantee::BackendAtomic
                            | ResourceGuarantee::ObservedWrite
                            | ResourceGuarantee::ObservedPrecondition
                    ) || (attribute.mutation_class == ResourceMutationClass::Ordinary
                        && attribute.visibility == ResourceVisibility::Public
                        && field != &resource.identity_attribute))
            })
        {
            return Err("operation attribute must be unique, declared and mutable");
        }
    }
    let mut expectations = HashSet::new();
    for field in &operation.expectation_attributes {
        if !valid_name(field)
            || !expectations.insert(field)
            || !attributes
                .get(field.as_str())
                .is_some_and(|attribute| attribute.visibility == ResourceVisibility::Public)
        {
            return Err("expectation attribute must be unique, declared and public");
        }
    }
    Ok(())
}

fn valid_optional_text(value: Option<&str>, max: usize) -> bool {
    value.is_none_or(|text| (1..=max).contains(&text.chars().count()))
}

fn valid_destination_name(value: &str) -> bool {
    (1..=2048).contains(&value.chars().count()) && !value.trim().is_empty()
}

fn is_secret_reference(value: &serde_json::Value) -> bool {
    value.as_str().is_some_and(|text| text.starts_with("secret://"))
}

pub(crate) fn valid_resource_ref(value: &ResourceRef) -> bool {
    valid_name(&value.resource_type) && (1..=2048).contains(&value.external_id.chars().count())
}

fn valid_live(value: &ResourceFreshness) -> Result<(), ResourceErrorCode> {
    if value.origin != ResourceOrigin::Live
        || value.expires_at.is_some_and(|expires| expires < value.observed_at)
    {
        return Err(ResourceErrorCode::InvalidProviderResponse);
    }
    Ok(())
}

fn valid_attribute_value(attribute: &ResourceAttributeSpec, value: &serde_json::Value) -> bool {
    if value.is_null() {
        return attribute.nullable;
    }
    match attribute.value_type {
        ResourceValueType::String => value.is_string(),
        ResourceValueType::Integer => value.is_i64() || value.is_u64(),
        ResourceValueType::Number => value.is_number(),
        ResourceValueType::Boolean => value.is_boolean(),
        ResourceValueType::Datetime => value.as_str().is_some_and(|s| {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).is_ok()
        }),
        ResourceValueType::StringList => {
            value.as_array().is_some_and(|items| items.iter().all(serde_json::Value::is_string))
        }
        ResourceValueType::Reference => serde_json::from_value::<ResourceRef>(value.clone())
            .is_ok_and(|r| valid_resource_ref(&r)),
        ResourceValueType::ReferenceList => value.as_array().is_some_and(|items| {
            items.iter().all(|item| {
                serde_json::from_value::<ResourceRef>(item.clone())
                    .is_ok_and(|r| valid_resource_ref(&r))
            })
        }),
    }
}

fn sanitize_object(
    spec: &ResourceTypeSpec,
    object: &mut ResourceObject,
) -> Result<(), ResourceErrorCode> {
    let invalid = || ResourceErrorCode::InvalidProviderResponse;
    valid_live(&object.freshness)?;
    if !valid_resource_ref(&object.r#ref)
        || object.r#ref.resource_type != spec.name
        || !valid_optional_text(object.version.as_deref(), 2048)
        || object.attributes.get(&spec.identity_attribute).and_then(serde_json::Value::as_str)
            != Some(object.r#ref.external_id.as_str())
    {
        return Err(invalid());
    }
    let known: HashMap<&str, &ResourceAttributeSpec> =
        spec.attributes.iter().map(|item| (item.name.as_str(), item)).collect();
    if object
        .attributes
        .keys()
        .chain(&object.redacted_fields)
        .chain(&object.unavailable_fields)
        .any(|name| !known.contains_key(name.as_str()))
        || object
            .supported_operations
            .iter()
            .any(|name| !spec.operations.iter().any(|op| op.name == *name))
    {
        return Err(invalid());
    }
    let mut public = BTreeMap::new();
    let mut redacted = Vec::new();
    let mut unavailable = Vec::new();
    for attribute in &spec.attributes {
        let name = &attribute.name;
        if attribute.visibility != ResourceVisibility::Public
            || object.redacted_fields.contains(name)
        {
            redacted.push(name.clone());
        } else if object.unavailable_fields.contains(name) || !object.attributes.contains_key(name)
        {
            unavailable.push(name.clone());
        } else {
            let value = &object.attributes[name];
            if !valid_attribute_value(attribute, value) {
                return Err(invalid());
            }
            public.insert(name.clone(), value.clone());
        }
    }
    if !public.contains_key(&spec.identity_attribute) {
        return Err(invalid());
    }
    object.attributes = public;
    object.redacted_fields = redacted;
    object.unavailable_fields = unavailable;
    Ok(())
}

pub(crate) fn valid_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    (1..=128).contains(&value.len())
        && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

fn valid_title(value: &str) -> bool {
    (1..=256).contains(&value.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn ad_initial_state_historical_plan_never_invents_enabled_or_disabled() {
        let old = json!({
            "guarantee":"create","allowed_attributes":[],"destination":null,
            "preconditions":{"version":null,"expectations":{}},
            "serialization":"none","limitations":[],"changes":[]
        });
        let plan: ResourcePlan = serde_json::from_value(old).unwrap();
        assert!(plan.initial_account_state.is_none());
        let encoded = serde_json::to_value(plan).unwrap();
        assert!(encoded.get("initial_account_state").is_none());
    }

    #[test]
    fn ad_initial_state_metadata_is_closed_and_boolean() {
        let value = json!({
            "guarantee":"create","allowed_attributes":[],"destination":null,
            "preconditions":{"version":null,"expectations":{}},
            "serialization":"none","limitations":[],"changes":[]
        });
        for enabled in [true, false] {
            let mut input = value.clone();
            input["initial_account_state"] = json!({"enabled":enabled});
            let plan: ResourcePlan = serde_json::from_value(input).unwrap();
            assert_eq!(
                serde_json::to_value(plan).unwrap()["initial_account_state"],
                json!({"enabled":enabled})
            );
        }
        for state in [
            json!({"enabled":"true"}),
            json!({"enabled":null}),
            json!({"enabled":true,"extra":false}),
        ] {
            let mut input = value.clone();
            input["initial_account_state"] = state;
            assert!(serde_json::from_value::<ResourcePlan>(input).is_err());
        }
    }

    #[test]
    fn target_deserialization_requires_the_matching_kind() {
        let reference = json!({"source_id":"e8153ce5-a769-469a-b377-428eb2a62905","resource_type":"user","external_id":"user-1"});
        assert!(
            serde_json::from_value::<ResourceTarget>(json!({"kind":"object","ref":reference}))
                .is_ok()
        );
        assert!(serde_json::from_value::<ResourceTarget>(json!({"ref":reference})).is_err());
        let collection =
            json!({"source_id":"e8153ce5-a769-469a-b377-428eb2a62905","resource_type":"user"});
        assert!(
            serde_json::from_value::<ResourceTarget>(json!({"kind":"collection","ref":collection}))
                .is_ok()
        );
        assert!(serde_json::from_value::<ResourceTarget>(json!({"ref":collection})).is_err());
        assert!(
            serde_json::from_value::<ResourceTarget>(json!({"kind":"object","ref":collection}))
                .is_err()
        );
    }

    fn descriptor() -> Value {
        json!({"version": 1, "types": [{
            "name": "user", "title": "Users", "identity_attribute": "id",
            "attributes": [
                {"name": "id", "title": "ID", "value_type": "string", "mutation_class": "protected"},
                {"name": "label", "title": "Label", "value_type": "string", "mutation_class": "ordinary", "mutable": true}
            ],
            "operations": [{"name": "edit", "action": "user.edit", "permission": "users.edit",
                "target": "object", "effect": "write", "idempotency": "safe", "guarantee": "backend_atomic", "attributes": ["label"]}]
        }]})
    }

    fn valid(value: Value, own: &[&str], all: &[&str]) -> bool {
        serde_json::from_value::<ResourceProviderSpec>(value).is_ok_and(|spec| {
            spec.validate(&own.iter().copied().collect(), &all.iter().copied().collect()).is_ok()
        })
    }

    fn add_attribute(value: &mut Value, attribute: Value) {
        value["types"][0]["attributes"].as_array_mut().unwrap().push(attribute);
    }

    fn add_secret(value: &mut Value) {
        add_attribute(
            value,
            json!({"name":"password","title":"Password","value_type":"string","mutable":true,
                "visibility":"secret","mutation_class":"protected"}),
        );
    }

    fn add_security(value: &mut Value) {
        add_attribute(
            value,
            json!({"name":"locked","title":"Locked","value_type":"string","mutable":true,
                "mutation_class":"security"}),
        );
    }

    fn add_parent_type(value: &mut Value, read: &Value) {
        value["types"].as_array_mut().unwrap().push(json!({
            "name":"group","title":"Groups","identity_attribute":"id","read":read,
            "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]
        }));
    }

    fn move_operation(destination: Option<&str>) -> Value {
        let mut operation = json!({
            "name":"move","action":"user.move","permission":"users.edit","target":"object",
            "effect":"write","idempotency":"safe","guarantee":"backend_atomic","attributes":["label"]
        });
        if let Some(mode) = destination {
            operation["destination"] = json!(mode);
        }
        operation
    }

    /// The user descriptor plus one operation of every effect and target kind.
    fn classified_descriptor() -> Value {
        let mut value = descriptor();
        let extra = [
            json!({
                "name":"delete", "action":"user.delete", "permission":"users.delete",
                "target":"object", "effect":"destructive", "idempotency":"unsafe",
                "guarantee":"backend_atomic", "attributes":[]
            }),
            json!({
                "name":"create", "action":"user.create", "permission":"users.create",
                "target":"collection", "effect":"create", "idempotency":"unsafe",
                "guarantee":"create", "attributes":["label"]
            }),
            json!({
                "name":"inspect", "action":"user.inspect", "permission":"users.read",
                "target":"object", "effect":"read", "idempotency":"safe",
                "guarantee":"read_only", "attributes":[]
            }),
            json!({
                "name":"grant", "action":"access.grant", "permission":"users.access",
                "target":"object", "effect":"access", "idempotency":"safe",
                "guarantee":"access_owner", "managed_by":"access", "attributes":[]
            }),
        ];
        value["types"][0]["operations"].as_array_mut().unwrap().extend(extra);
        value
    }

    fn object_target(source: Uuid, resource_type: &str, external_id: &str) -> ResourceTarget {
        serde_json::from_value(json!({"kind":"object","ref":{
            "source_id":source,"resource_type":resource_type,"external_id":external_id}}))
        .unwrap()
    }

    fn collection_target(source: Uuid, resource_type: &str) -> ResourceTarget {
        serde_json::from_value(json!({"kind":"collection","ref":{
            "source_id":source,"resource_type":resource_type}}))
        .unwrap()
    }

    #[test]
    fn operation_effect_classifies_only_the_exact_unambiguous_target() {
        let own = ["user.edit", "user.delete", "user.create", "user.inspect"];
        let all = ["user.edit", "user.delete", "user.create", "user.inspect", "access.grant"];
        assert!(valid(classified_descriptor(), &own, &all));
        let spec: ResourceProviderSpec = serde_json::from_value(classified_descriptor()).unwrap();
        let object = object_target(Uuid::from_u128(1), "user", "id-1");
        let collection = collection_target(Uuid::from_u128(1), "user");
        assert!(matches!(
            spec.operation_effect(&object, "delete"),
            Ok(ResourceEffect::Destructive)
        ));
        assert!(matches!(spec.operation_effect(&object, "edit"), Ok(ResourceEffect::Write)));
        assert!(matches!(spec.operation_effect(&object, "inspect"), Ok(ResourceEffect::Read)));
        assert!(matches!(spec.operation_effect(&object, "grant"), Ok(ResourceEffect::Access)));
        assert!(matches!(spec.operation_effect(&collection, "create"), Ok(ResourceEffect::Create)));
    }

    #[test]
    fn operation_effect_rejects_a_cross_kind_or_unknown_capability() {
        let spec: ResourceProviderSpec = serde_json::from_value(classified_descriptor()).unwrap();
        let object = object_target(Uuid::from_u128(1), "user", "id-1");
        let collection = collection_target(Uuid::from_u128(1), "user");
        assert!(matches!(
            spec.operation_effect(&collection, "delete"),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            spec.operation_effect(&object, "missing"),
            Err(ResourceErrorCode::Unsupported)
        ));
        let unknown = object_target(Uuid::from_u128(1), "missing", "id-1");
        assert!(matches!(
            spec.operation_effect(&unknown, "delete"),
            Err(ResourceErrorCode::Unsupported)
        ));
    }

    #[test]
    fn operation_effect_rejects_an_ambiguous_descriptor() {
        let object = object_target(Uuid::from_u128(1), "user", "id-1");
        let value = classified_descriptor();
        let mut duplicate_type = value.clone();
        duplicate_type["types"].as_array_mut().unwrap().push(value["types"][0].clone());
        let spec: ResourceProviderSpec = serde_json::from_value(duplicate_type).unwrap();
        assert!(matches!(
            spec.operation_effect(&object, "delete"),
            Err(ResourceErrorCode::Unsupported)
        ));
        let mut duplicate_identity = value.clone();
        let identity = duplicate_identity["types"][0]["attributes"][0].clone();
        duplicate_identity["types"][0]["attributes"].as_array_mut().unwrap().push(identity);
        let spec: ResourceProviderSpec = serde_json::from_value(duplicate_identity).unwrap();
        assert!(matches!(
            spec.operation_effect(&object, "delete"),
            Err(ResourceErrorCode::Unsupported)
        ));
        let mut duplicate_operation = value;
        let operation = duplicate_operation["types"][0]["operations"][1].clone();
        duplicate_operation["types"][0]["operations"].as_array_mut().unwrap().push(operation);
        let spec: ResourceProviderSpec = serde_json::from_value(duplicate_operation).unwrap();
        assert!(matches!(
            spec.operation_effect(&object, "delete"),
            Err(ResourceErrorCode::Unsupported)
        ));
    }

    #[test]
    fn destructive_effect_requires_the_native_atomic_delete_contract() {
        let mut value = descriptor();
        value["types"][0]["operations"][0]["effect"] = json!("destructive");
        value["types"][0]["operations"][0]["attributes"] = json!([]);
        let actions = ["user.edit"];
        assert!(valid(value.clone(), &actions, &actions));
        let object: ResourceTarget = serde_json::from_value(json!({"kind":"object","ref":{
            "source_id":Uuid::from_u128(1),"resource_type":"user","external_id":"id-1"}}))
        .unwrap();
        for (field, invalid) in [
            ("guarantee", json!("observed_precondition")),
            ("managed_by", json!("access")),
            ("attributes", json!(["label"])),
            ("expectation_attributes", json!(["label"])),
        ] {
            let mut malformed = value.clone();
            malformed["types"][0]["operations"][0][field] = invalid;
            assert!(!valid(malformed.clone(), &actions, &actions));
            let spec: ResourceProviderSpec = serde_json::from_value(malformed).unwrap();
            assert!(matches!(
                spec.operation_effect(&object, "edit"),
                Err(ResourceErrorCode::Unsupported)
            ));
        }
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":Uuid::from_u128(1),"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]}))
        .unwrap();
        let mut request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":object,"operation":"edit","required_guarantee":"backend_atomic",
            "preconditions":{"version":"v1"}}))
        .unwrap();
        let (_, _, plan) =
            spec.plan_operation(&request, Uuid::from_u128(1), Some(&observation)).unwrap();
        assert!(plan.changes.is_empty());
        request.preconditions.version = None;
        assert!(matches!(
            spec.plan_operation(&request, Uuid::from_u128(1), Some(&observation)),
            Err(ResourceErrorCode::Conflict)
        ));
    }

    #[test]
    fn descriptor_validation_rejects_invalid_graphs() {
        let own = ["user.edit"];
        assert!(valid(descriptor(), &own, &own));
        let mut cases = Vec::new();
        let mut v = descriptor();
        v["version"] = json!(2);
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["read"] = json!({"search": true});
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["attributes"][0]["mutable"] = json!(true);
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["attributes"][0]["visibility"] = json!("secret");
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["identity_attribute"] = json!("missing");
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["operations"][0]["attributes"] = json!(["id"]);
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["operations"][0]["attributes"] = json!(["missing"]);
        cases.push(v);
        let mut v = descriptor();
        v["types"][0]["operations"][0]["action"] = json!("unknown");
        cases.push(v);
        let mut v = descriptor();
        let item = v["types"][0].clone();
        v["types"].as_array_mut().unwrap().push(item);
        cases.push(v);
        let mut v = descriptor();
        let item = v["types"][0]["attributes"][0].clone();
        v["types"][0]["attributes"].as_array_mut().unwrap().push(item);
        cases.push(v);
        let mut v = descriptor();
        let item = v["types"][0]["operations"][0].clone();
        v["types"][0]["operations"].as_array_mut().unwrap().push(item);
        cases.push(v);
        for value in cases {
            assert!(!valid(value, &own, &own));
        }
        assert!(!valid(descriptor(), &[], &own));
    }

    #[test]
    fn access_actions_require_access_owner_effect_and_declaration() {
        let mut value = descriptor();
        let operation = &mut value["types"][0]["operations"][0];
        operation["action"] = json!("access.grant");
        assert!(!valid(value.clone(), &["access.grant"], &["access.grant"]));
        value["types"][0]["operations"][0]["managed_by"] = json!("access");
        value["types"][0]["operations"][0]["effect"] = json!("access");
        value["types"][0]["operations"][0]["guarantee"] = json!("access_owner");
        assert!(!valid(value.clone(), &[], &["access.grant"]));
        value["types"][0]["operations"][0]["attributes"] = json!([]);
        assert!(valid(value.clone(), &[], &["access.grant"]));
        value["types"][0]["operations"][0]["target"] = json!("collection");
        assert!(!valid(value.clone(), &[], &["access.grant"]));
        value["types"][0]["operations"][0]["target"] = json!("object");
        assert!(!valid(value, &[], &[]));
    }

    #[test]
    fn collection_and_create_must_match() {
        let actions = ["user.edit"];
        let mut value = descriptor();
        value["types"][0]["operations"][0]["target"] = json!("collection");
        assert!(!valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0]["effect"] = json!("create");
        value["types"][0]["operations"][0]["guarantee"] = json!("create");
        assert!(valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0]["target"] = json!("object");
        assert!(!valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0].as_object_mut().unwrap().remove("target");
        assert!(!valid(value, &actions, &actions));
    }

    #[test]
    fn operation_request_has_strict_discriminated_target() {
        let collection = json!({"target": {"kind": "collection", "ref": {
            "source_id": "00000000-0000-0000-0000-000000000001", "resource_type": "user"
        }}, "operation": "create", "required_guarantee": "create"});
        let request: ResourceOperationRequest = serde_json::from_value(collection.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap()["target"], collection["target"]);
        let mut object = collection.clone();
        object["target"]["kind"] = json!("object");
        assert!(serde_json::from_value::<ResourceOperationRequest>(object.clone()).is_err());
        object["target"]["ref"]["external_id"] = json!("immutable-id");
        assert!(serde_json::from_value::<ResourceOperationRequest>(object).is_ok());
        let mut extra = collection.clone();
        extra["target"]["ref"]["external_id"] = json!("placeholder");
        assert!(serde_json::from_value::<ResourceOperationRequest>(extra).is_err());
        let mut legacy = collection;
        legacy["ref"] = legacy["target"]["ref"].clone();
        assert!(serde_json::from_value::<ResourceOperationRequest>(legacy).is_err());
    }

    #[test]
    fn read_checks_scope_and_capabilities() {
        let mut value = descriptor();
        value["types"][0]["read"] = json!({"list": true, "get": true});
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let source = Uuid::from_u128(1);
        let mut request = json!({"kind": "list", "source_id": source, "resource_type": "user"});
        let parse = |v| serde_json::from_value::<ResourceReadRequest>(v).unwrap();
        assert!(spec.validate_read(&parse(request.clone()), source).is_ok());
        assert!(spec.validate_read(&parse(request.clone()), Uuid::from_u128(2)).is_err());
        request["query"] = json!("x");
        assert!(spec.validate_read(&parse(request.clone()), source).is_err());
        request["query"] = json!(null);
        request["limit"] = json!(201);
        assert!(spec.validate_read(&parse(request), source).is_err());
    }

    #[test]
    fn read_result_projects_secrets_and_rejects_foreign_scope() {
        let mut value = descriptor();
        value["types"][0]["attributes"].as_array_mut().unwrap().push(json!({
            "name": "password", "title": "Password", "value_type": "string", "visibility": "secret", "mutation_class": "protected"
        }));
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let source = Uuid::from_u128(1);
        let request: ResourceReadRequest = serde_json::from_value(json!({"kind": "get", "ref": {
            "source_id": source, "resource_type": "user", "external_id": "id-1"
        }}))
        .unwrap();
        let mut result: ResourceReadResult = serde_json::from_value(json!({
            "ref": {"source_id": source, "resource_type": "user", "external_id": "id-1"},
            "attributes": {"id": "id-1", "password": "secret-value"},
            "freshness": {"origin": "live", "observed_at": "2026-01-01T00:00:00Z"}
        }))
        .unwrap();
        assert!(spec.sanitize_read_result(&request, &mut result).is_ok());
        let result_json = serde_json::to_value(&result).unwrap();
        assert!(result_json["attributes"].get("password").is_none());
        assert_eq!(result_json["redacted_fields"], json!(["password"]));
        let mut foreign = result_json;
        foreign["ref"]["source_id"] = json!(Uuid::from_u128(2));
        let mut foreign: ResourceReadResult = serde_json::from_value(foreign).unwrap();
        assert!(spec.sanitize_read_result(&request, &mut foreign).is_err());
    }

    #[test]
    fn list_rejects_duplicate_ids_and_wrong_freshness() {
        let spec: ResourceProviderSpec = serde_json::from_value(descriptor()).unwrap();
        let source = Uuid::from_u128(1);
        let request: ResourceReadRequest = serde_json::from_value(json!({
            "kind": "list", "source_id": source, "resource_type": "user", "limit": 2
        }))
        .unwrap();
        let freshness = json!({"origin": "live", "observed_at": "2026-01-01T00:00:00Z"});
        let object = json!({"ref": {"source_id": source, "resource_type": "user", "external_id": "one"},
            "attributes": {"id": "one"}, "freshness": freshness});
        let mut result: ResourceReadResult = serde_json::from_value(json!({
            "items": [object.clone(), object.clone()], "freshness": freshness
        }))
        .unwrap();
        assert!(spec.sanitize_read_result(&request, &mut result).is_err());
        let mut bad_time = freshness;
        bad_time["origin"] = json!("snapshot");
        let mut result: ResourceReadResult = serde_json::from_value(json!({
            "items": [object], "freshness": bad_time
        }))
        .unwrap();
        assert!(spec.sanitize_read_result(&request, &mut result).is_err());
    }

    #[test]
    fn operation_plan_requires_version_and_checks_observed_expectations() {
        let source = Uuid::from_u128(1);
        let mut value = descriptor();
        value["types"][0]["attributes"][1]["nullable"] = json!(true);
        value["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let mut object: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":null}, "version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap();
        let mut request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit", "required_guarantee":"observed_precondition", "values":{"label":"after"},
            "preconditions":{"expectations":{"label":{"kind":"present","value":null}}}
        })).unwrap();
        let intent: ResourceOperationIntent = serde_json::from_value(json!({
            "target": {"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit", "required_guarantee":"observed_precondition",
            "values":{"label":{"kind":"string","value":"after"}}
        })).unwrap();
        let materialized = spec.materialize_intent(&intent, source, Some(&object)).unwrap();
        assert_eq!(
            serde_json::to_value(&materialized).unwrap(),
            serde_json::to_value(&request).unwrap()
        );
        assert!(spec.plan_operation(&request, source, Some(&object)).is_ok());
        let mut observe_intent = intent.clone();
        observe_intent.version = Some(ResourceVersionSelection::Observe);
        let mut unversioned = object.clone();
        unversioned.version = None;
        let observed =
            spec.materialize_intent(&observe_intent, source, Some(&unversioned)).unwrap();
        assert!(observed.preconditions.version.is_none());
        assert_eq!(
            serde_json::to_value(observed).unwrap(),
            serde_json::to_value(&request).unwrap()
        );
        object.attributes.remove("label");
        assert!(spec.plan_operation(&request, source, Some(&object)).is_err());
        request
            .preconditions
            .expectations
            .insert("label".into(), ResourceAttributeExpectation::Absent);
        assert!(spec.plan_operation(&request, source, Some(&object)).is_ok());
        object.unavailable_fields.push("label".into());
        assert!(spec.plan_operation(&request, source, Some(&object)).is_err());
        assert!(spec.materialize_intent(&intent, source, Some(&object)).is_err());
        request.preconditions.expectations.clear();
        assert!(spec.plan_operation(&request, source, Some(&object)).is_err());
        request.required_guarantee = ResourceGuarantee::BackendAtomic;
        assert!(spec.plan_operation(&request, source, Some(&object)).is_err());
    }

    #[test]
    fn create_result_requires_real_scoped_object_and_masks_secret() {
        let source = Uuid::from_u128(7);
        let mut value = descriptor();
        value["types"][0]["operations"][0]["target"] = json!("collection");
        value["types"][0]["operations"][0]["effect"] = json!("create");
        value["types"][0]["operations"][0]["guarantee"] = json!("create");
        value["types"][0]["attributes"].as_array_mut().unwrap().push(json!({"name":"secret", "title":"Secret", "value_type":"string", "visibility":"secret", "mutation_class":"protected"}));
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}}, "operation":"edit", "required_guarantee":"create", "values":{"label":"x"}})).unwrap();
        let mut missing: ResourceOperationResult =
            serde_json::from_value(json!({"status":"applied"})).unwrap();
        assert!(spec.sanitize_operation_result(&request, &mut missing).is_err());
        let mut duplicate: ResourceOperationResult = serde_json::from_value(
            json!({"status":"applied","changed_attributes":["label","label"]}),
        )
        .unwrap();
        assert!(spec.sanitize_operation_result(&request, &mut duplicate).is_err());
        let mut good: ResourceOperationResult = serde_json::from_value(json!({"status":"applied","resource":{"ref":{"source_id":source,"resource_type":"user","external_id":"real-id"},"attributes":{"id":"real-id","secret":"hidden"},"freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}},"changed_attributes":["label"]})).unwrap();
        assert!(spec.sanitize_operation_result(&request, &mut good).is_ok());
        let serialized = serde_json::to_value(good).unwrap();
        assert!(serialized["resource"]["attributes"].get("secret").is_none());
    }

    #[test]
    fn ticket_projection_masks_private_intent_without_mutating_it() {
        let mut value = descriptor();
        for (name, visibility) in [("private", "redacted"), ("password", "secret")] {
            value["types"][0]["attributes"].as_array_mut().unwrap().push(json!({"name":name,"title":"Hidden","value_type":"string","mutable":true,"visibility":visibility,"mutation_class":"protected"}));
        }
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({"target":{"kind":"object","ref":{"source_id":Uuid::nil(),"resource_type":"user","external_id":"id"}},"operation":"edit","required_guarantee":"backend_atomic","values":{"private":"private-marker","password":"secret://reference-marker","label":"visible"}})).unwrap();
        let original = serde_json::to_value(&request).unwrap();
        let projection =
            serde_json::to_value(spec.project_operation_request(&request).unwrap()).unwrap();
        assert_eq!(projection["values"]["private"], json!(null));
        assert_eq!(projection["values"]["password"], json!(null));
        assert_eq!(projection["values"]["label"], json!("visible"));
        let ticket = json!({"request":projection,"plan":{"changes":[]},"result":null,"error":null});
        let serialized = ticket.to_string();
        assert!(!serialized.contains("private-marker"));
        assert!(!serialized.contains("reference-marker"));
        assert_eq!(serde_json::to_value(&request).unwrap(), original);
    }

    #[test]
    fn secret_attributes_are_the_only_credential_channel() {
        let actions = ["user.edit"];
        let mut value = descriptor();
        add_secret(&mut value);
        value["types"][0]["operations"][0]["attributes"] = json!(["label", "password"]);
        assert!(!valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0]["attributes"] = json!(["label"]);
        value["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
        assert!(valid(value.clone(), &actions, &actions));
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let mut intent: ResourceOperationIntent = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":Uuid::from_u128(1),"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "values":{"password":{"kind":"string","value":"plain"}}
        }))
        .unwrap();
        assert!(matches!(spec.validate_intent(&intent), Err(ResourceErrorCode::InvalidRequest)));
        intent.values.clear();
        intent.secret_refs.insert("password".into(), "secret://vault/password".into());
        assert!(spec.validate_intent(&intent).is_ok());
        intent.secret_refs.insert("label".into(), "secret://vault/label".into());
        assert!(matches!(spec.validate_intent(&intent), Err(ResourceErrorCode::InvalidSecret)));
    }

    #[test]
    fn secret_attributes_must_be_declared_secret_protected_and_mutable() {
        let actions = ["user.edit"];
        for (visibility, class, mutable) in [
            ("public", "protected", true),
            ("secret", "ordinary", true),
            ("secret", "protected", false),
        ] {
            let mut value = descriptor();
            add_attribute(
                &mut value,
                json!({"name":"password","title":"Password","value_type":"string","mutable":mutable,
                    "visibility":visibility,"mutation_class":class}),
            );
            value["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
            assert!(!valid(value, &actions, &actions));
        }
    }

    #[test]
    fn operation_attribute_lists_must_be_unique_and_disjoint() {
        let actions = ["user.edit"];
        let mut value = descriptor();
        add_secret(&mut value);
        add_security(&mut value);
        value["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
        value["types"][0]["operations"][0]["security_attributes"] = json!(["locked"]);
        assert!(valid(value.clone(), &actions, &actions));
        for (field, list) in [
            ("secret_attributes", json!(["password", "password"])),
            ("security_attributes", json!(["locked", "locked"])),
            ("secret_attributes", json!(["password", "label"])),
            ("secret_attributes", json!(["password", "locked"])),
            ("security_attributes", json!(["locked", "label"])),
            ("attributes", json!(["label", "password"])),
        ] {
            let mut malformed = value.clone();
            malformed["types"][0]["operations"][0][field] = list;
            assert!(!valid(malformed, &actions, &actions));
        }
    }

    #[test]
    fn observed_precondition_cannot_declare_secret_attributes() {
        let actions = ["user.edit"];
        let mut value = descriptor();
        add_secret(&mut value);
        value["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        value["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
        assert!(!valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0]["expectation_attributes"] = json!(["password"]);
        assert!(!valid(value, &actions, &actions));
        let mut create = descriptor();
        add_secret(&mut create);
        create["types"][0]["operations"][0]["target"] = json!("collection");
        create["types"][0]["operations"][0]["effect"] = json!("create");
        create["types"][0]["operations"][0]["guarantee"] = json!("create");
        create["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
        assert!(valid(create, &actions, &actions));
    }

    #[test]
    fn security_attributes_require_the_atomic_write_path() {
        let actions = ["user.edit"];
        let mut value = descriptor();
        add_security(&mut value);
        value["types"][0]["operations"][0]["security_attributes"] = json!(["locked"]);
        assert!(valid(value.clone(), &actions, &actions));
        let mut ordinary = value.clone();
        ordinary["types"][0]["operations"][0]["attributes"] = json!(["label", "locked"]);
        ordinary["types"][0]["operations"][0]["security_attributes"] = json!([]);
        assert!(!valid(ordinary, &actions, &actions));
        let mut observed = value.clone();
        observed["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        assert!(!valid(observed, &actions, &actions));
        let mut create = value;
        create["types"][0]["operations"][0]["target"] = json!("collection");
        create["types"][0]["operations"][0]["effect"] = json!("create");
        create["types"][0]["operations"][0]["guarantee"] = json!("create");
        assert!(!valid(create, &actions, &actions));
    }

    #[test]
    fn security_class_attributes_must_be_mutable_and_public() {
        let actions = ["user.edit"];
        for (mutable, visibility) in [(false, "public"), (true, "redacted"), (true, "secret")] {
            let mut value = descriptor();
            add_attribute(
                &mut value,
                json!({"name":"enabled","title":"Enabled","value_type":"boolean","mutable":mutable,
                    "visibility":visibility,"mutation_class":"security"}),
            );
            assert!(!valid(value, &actions, &actions));
        }
        let mut value = descriptor();
        add_security(&mut value);
        value["types"][0]["operations"][0]["security_attributes"] = json!(["locked"]);
        assert!(valid(value, &actions, &actions));
    }

    #[test]
    fn declared_writable_names_require_a_supplied_value() {
        let source = Uuid::from_u128(1);
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap();
        let spec: ResourceProviderSpec = serde_json::from_value(descriptor()).unwrap();
        let empty = || -> ResourceOperationRequest {
            serde_json::from_value(json!({
                "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
                "operation":"edit","required_guarantee":"backend_atomic","preconditions":{"version":"v1"}
            }))
            .unwrap()
        };
        assert!(matches!(
            spec.plan_operation(&empty(), source, Some(&observation)),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        // A supplied value equal to the observation is still a supplied field.
        let noop: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic","values":{"label":"before"},
            "preconditions":{"version":"v1"}
        }))
        .unwrap();
        let (_, _, plan) = spec.plan_operation(&noop, source, Some(&observation)).unwrap();
        assert!(plan.changes.is_empty());

        // A credential-only write needs its declared reference.
        let mut value = descriptor();
        add_secret(&mut value);
        value["types"][0]["operations"][0]["secret_attributes"] = json!(["password"]);
        let secret_spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        assert!(matches!(
            secret_spec.plan_operation(&empty(), source, Some(&observation)),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        let mut supplied = empty();
        supplied.values.insert("password".into(), json!("secret://p"));
        assert!(secret_spec.plan_operation(&supplied, source, Some(&observation)).is_ok());

        // The intent mirror refuses the same empty write.
        let intent: ResourceOperationIntent = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "version":{"kind":"exact","version":"v1"}
        }))
        .unwrap();
        assert!(matches!(spec.validate_intent(&intent), Err(ResourceErrorCode::InvalidRequest)));
    }

    #[test]
    fn create_cannot_spoof_the_security_channel_through_attributes() {
        let actions = ["user.create"];
        let mut value = descriptor();
        add_security(&mut value);
        value["types"][0]["operations"][0] = json!({
            "name":"create","action":"user.create","permission":"users.create",
            "target":"collection","effect":"create","idempotency":"unsafe",
            "guarantee":"create","attributes":["locked"]
        });
        assert!(!valid(value.clone(), &actions, &actions));
        value["types"][0]["operations"][0]["attributes"] = json!(["label"]);
        assert!(valid(value.clone(), &actions, &actions));
        // A protected secret attribute stays a legitimate create-channel attribute.
        add_secret(&mut value);
        value["types"][0]["operations"][0]["attributes"] = json!(["label", "password"]);
        assert!(valid(value, &actions, &actions));
    }

    #[test]
    fn destination_grant_eligibility_is_narrow() {
        let mut value = descriptor();
        add_parent_type(&mut value, &json!({"get": true}));
        value["types"][0]["operations"][0] = move_operation(Some("required"));
        let spec: ResourceProviderSpec = serde_json::from_value(value.clone()).unwrap();
        assert!(spec.destination_grant_eligible("user", "move", "group"));
        assert!(!spec.destination_grant_eligible("user", "move", "user"));
        assert!(!spec.destination_grant_eligible("user", "move", "missing"));
        assert!(!spec.destination_grant_eligible("user", "edit", "group"));
        assert!(!spec.destination_grant_eligible("missing", "move", "group"));
        let mut same_type = value.clone();
        same_type["types"][0]["read"] = json!({"get": true});
        let same_type: ResourceProviderSpec = serde_json::from_value(same_type).unwrap();
        assert!(same_type.destination_grant_eligible("user", "move", "user"));
        let mut unreadable = value.clone();
        unreadable["types"][1]["read"] = json!({});
        let unreadable: ResourceProviderSpec = serde_json::from_value(unreadable).unwrap();
        assert!(!unreadable.destination_grant_eligible("user", "move", "group"));
        let mut undeclared = value.clone();
        undeclared["types"][0]["operations"][0] = move_operation(None);
        let undeclared: ResourceProviderSpec = serde_json::from_value(undeclared).unwrap();
        assert!(!undeclared.destination_grant_eligible("user", "move", "group"));
        let mut duplicate = value.clone();
        duplicate["types"][0]["operations"]
            .as_array_mut()
            .unwrap()
            .push(move_operation(Some("required")));
        let duplicate: ResourceProviderSpec = serde_json::from_value(duplicate).unwrap();
        assert!(!duplicate.destination_grant_eligible("user", "move", "group"));
        let mut observed = value;
        observed["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        let observed: ResourceProviderSpec = serde_json::from_value(observed).unwrap();
        assert!(!observed.destination_grant_eligible("user", "move", "group"));
    }

    /// The user descriptor with `move` declared at the given destination mode and a
    /// group parent type whose read capability is `parent_read`.
    fn move_descriptor(destination: Option<&str>, parent_read: &Value) -> Value {
        let mut value = descriptor();
        add_parent_type(&mut value, parent_read);
        value["types"][0]["operations"][0] = move_operation(destination);
        value
    }

    fn move_spec(destination: Option<&str>, parent_read: &Value) -> ResourceProviderSpec {
        serde_json::from_value(move_descriptor(destination, parent_read)).unwrap()
    }

    fn move_observation(source: Uuid) -> ResourceObject {
        serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["move"]
        }))
        .unwrap()
    }

    fn move_request(source: Uuid, destination: Option<Value>) -> ResourceOperationRequest {
        let mut body = json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic",
            "values":{"label":"after"},"preconditions":{"version":"v1"}
        });
        if let Some(destination) = destination {
            body["destination"] = destination;
        }
        serde_json::from_value(body).unwrap()
    }

    fn destination_value(
        source: Uuid,
        resource_type: &str,
        external_id: &str,
        name: &str,
    ) -> Value {
        json!({"parent":{
            "source_id":source,"resource_type":resource_type,"external_id":external_id
        },"name":name})
    }

    #[test]
    fn destination_contract_requires_an_atomic_resource_write() {
        let own = ["user.move"];
        let readable = json!({"get": true});
        assert!(valid(move_descriptor(Some("required"), &readable), &own, &own));
        assert!(valid(move_descriptor(None, &readable), &own, &own));
        // a destination declaration is only meaningful for an atomic resource-owned write
        let mut observed = move_descriptor(Some("required"), &readable);
        observed["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        assert!(!valid(observed, &own, &own));
        let mut destructive = move_descriptor(Some("required"), &readable);
        destructive["types"][0]["operations"][0]["effect"] = json!("destructive");
        destructive["types"][0]["operations"][0]["attributes"] = json!([]);
        assert!(!valid(destructive, &own, &own));
    }

    #[test]
    fn destination_plan_requires_the_declared_mode() {
        let source = Uuid::from_u128(1);
        let readable = json!({"get": true});
        let declared = move_spec(Some("required"), &readable);
        let undeclared = move_spec(None, &readable);
        let unreadable = move_spec(Some("required"), &json!({}));
        let observation = move_observation(source);
        let parent = destination_value(source, "group", "group-1", "new");
        assert!(
            declared
                .plan_operation(
                    &move_request(source, Some(parent.clone())),
                    source,
                    Some(&observation)
                )
                .is_ok()
        );
        assert!(matches!(
            undeclared.plan_operation(
                &move_request(source, Some(parent.clone())),
                source,
                Some(&observation)
            ),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            declared.plan_operation(&move_request(source, None), source, Some(&observation)),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            unreadable.plan_operation(
                &move_request(source, Some(parent)),
                source,
                Some(&observation)
            ),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        // A same-type nonself parent is a legitimate container; only the object
        // itself is refused as its own parent.
        let own = ["user.move"];
        let mut same_type = descriptor();
        same_type["types"][0]["read"] = json!({"get": true});
        same_type["types"][0]["operations"][0] = move_operation(Some("required"));
        assert!(valid(same_type.clone(), &own, &own));
        let same_type: ResourceProviderSpec = serde_json::from_value(same_type).unwrap();
        assert!(
            same_type
                .plan_operation(
                    &move_request(source, Some(destination_value(source, "user", "id-2", "new"))),
                    source,
                    Some(&observation)
                )
                .is_ok()
        );
        assert!(matches!(
            same_type.plan_operation(
                &move_request(source, Some(destination_value(source, "user", "id-1", "new"))),
                source,
                Some(&observation)
            ),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            declared.plan_operation(
                &move_request(source, Some(destination_value(source, "user", "id-2", "new"))),
                source,
                Some(&observation)
            ),
            Err(ResourceErrorCode::InvalidRequest)
        ));
    }

    #[test]
    fn destination_rejects_a_malformed_parent_or_name() {
        let source = Uuid::from_u128(1);
        let declared = move_spec(Some("required"), &json!({"get": true}));
        let observation = move_observation(source);
        for invalid in [
            destination_value(Uuid::from_u128(2), "group", "group-1", "new"),
            destination_value(source, "user", "id-1", "new"),
            destination_value(source, "missing", "group-1", "new"),
            destination_value(source, "group", "", "new"),
            destination_value(source, "group", "group-1", " "),
            destination_value(source, "group", "group-1", &"x".repeat(2049)),
        ] {
            assert!(matches!(
                declared.plan_operation(
                    &move_request(source, Some(invalid)),
                    source,
                    Some(&observation)
                ),
                Err(ResourceErrorCode::InvalidRequest)
            ));
        }
    }

    #[test]
    fn destination_intent_matches_the_plan_contract() {
        let source = Uuid::from_u128(1);
        let readable = json!({"get": true});
        let declared = move_spec(Some("required"), &readable);
        let undeclared = move_spec(None, &readable);
        let intent: ResourceOperationIntent = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic",
            "values":{"label":{"kind":"string","value":"after"}}
        }))
        .unwrap();
        assert!(matches!(
            declared.validate_intent(&intent),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        let mut with_destination = intent;
        with_destination.destination = Some(
            serde_json::from_value(destination_value(source, "group", "group-1", "new")).unwrap(),
        );
        assert!(declared.validate_intent(&with_destination).is_ok());
        assert!(matches!(
            undeclared.validate_intent(&with_destination),
            Err(ResourceErrorCode::InvalidRequest)
        ));
    }

    #[test]
    fn destination_plan_freezes_the_value() {
        let source = Uuid::from_u128(1);
        let mut value = descriptor();
        add_parent_type(&mut value, &json!({"get": true}));
        value["types"][0]["operations"][0] = json!({
            "name":"move","action":"user.move","permission":"users.edit","target":"object",
            "effect":"write","idempotency":"safe","guarantee":"backend_atomic",
            "destination":"required"
        });
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["move"]
        }))
        .unwrap();
        let destination = json!({"parent":{"source_id":source,"resource_type":"group","external_id":"group-1"},"name":"new"});
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic",
            "preconditions":{"version":"v1"},"destination":destination
        }))
        .unwrap();
        let (action, permission, plan) =
            spec.plan_operation(&request, source, Some(&observation)).unwrap();
        assert_eq!((action.as_str(), permission.as_str()), ("user.move", "users.edit"));
        assert_eq!(plan.destination, request.destination);
        assert!(plan.changes.is_empty());
        assert_eq!(plan.allowed_attributes, [] as [String; 0]);
        assert_eq!(serde_json::to_value(&plan.limitations).unwrap(), json!([]));
        let mut value = descriptor();
        value["types"][0]["operations"][0]["attributes"] = json!([]);
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic","preconditions":{"version":"v1"}
        }))
        .unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap();
        let (_, _, plan) = spec.plan_operation(&request, source, Some(&observation)).unwrap();
        assert_eq!(serde_json::to_value(&plan.limitations).unwrap(), json!([]));
        assert!(plan.destination.is_none());
        let mut value = descriptor();
        value["types"][0]["operations"][0]["guarantee"] = json!("observed_precondition");
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"observed_precondition",
            "values":{"label":"after"},
            "preconditions":{"expectations":{"label":{"kind":"present","value":"before"}}}
        }))
        .unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap();
        let (_, _, plan) = spec.plan_operation(&request, source, Some(&observation)).unwrap();
        assert_eq!(
            serde_json::to_value(&plan.limitations).unwrap(),
            json!(["external_writer_race"])
        );
        assert!(plan.destination.is_none());
    }

    #[test]
    fn operational_destination_metadata_is_declared_and_planned_typed() {
        let source = Uuid::from_u128(1);
        let actions = ["user.move"];
        let mut value = descriptor();
        add_parent_type(&mut value, &json!({"get": true}));
        value["types"][0]["operations"][0] = move_operation(Some("required"));
        value["types"][0]["operations"][0]["attributes"] = json!([]);
        value["types"][0]["operations"][0]["destination_effect"] = json!("operational_metadata");
        assert!(valid(value.clone(), &actions, &actions));

        let mut undeclared = value.clone();
        undeclared["types"][0]["operations"][0]["destination"] = json!("none");
        assert!(!valid(undeclared, &actions, &actions));

        let mut invalid = value.clone();
        invalid["types"][0]["operations"][0]["destination_effect"] = json!("unknown_effect");
        assert!(serde_json::from_value::<ResourceProviderSpec>(invalid).is_err());

        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["move"]
        }))
        .unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"move","required_guarantee":"backend_atomic",
            "preconditions":{"version":"v1"},
            "destination":{"parent":{"source_id":source,"resource_type":"group","external_id":"group-1"},"name":"new"}
        }))
        .unwrap();
        let (_, _, plan) = spec.plan_operation(&request, source, Some(&observation)).unwrap();
        assert_eq!(
            serde_json::to_value(&plan.limitations).unwrap(),
            json!(["destination_parent_metadata"])
        );
    }

    /// The user descriptor whose edit writes one ordinary, one credential and one
    /// security attribute.
    fn typed_channel_spec() -> ResourceProviderSpec {
        let mut value = descriptor();
        add_secret(&mut value);
        add_security(&mut value);
        let operation = &mut value["types"][0]["operations"][0];
        operation["secret_attributes"] = json!(["password"]);
        operation["security_attributes"] = json!(["locked"]);
        serde_json::from_value(value).unwrap()
    }

    /// The user object the value-channel tests plan against.
    fn edit_observation(source: Uuid) -> ResourceObject {
        serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap()
    }

    /// Plans one edit through the declared value channel.
    fn plan_edit(
        spec: &ResourceProviderSpec,
        source: Uuid,
        observation: &ResourceObject,
        values: &Value,
    ) -> Result<(String, String, ResourcePlan), ResourceErrorCode> {
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "values":values,"preconditions":{"version":"v1"}
        }))
        .unwrap();
        spec.plan_operation(&request, source, Some(observation))
    }

    #[test]
    fn plan_accepts_secret_uri_and_typed_security_values_only() {
        let source = Uuid::from_u128(1);
        let spec = typed_channel_spec();
        let observation = edit_observation(source);
        let plan = |values: Value| plan_edit(&spec, source, &observation, &values);
        let (_, _, planned) = plan(json!({
            "label":"after","password":"secret://vault/password","locked":"active"
        }))
        .unwrap();
        assert_eq!(planned.allowed_attributes, ["label", "password", "locked"]);
        assert_eq!(planned.changes.len(), 3);
        assert!(
            planned.changes.iter().any(|change| change.attribute == "password" && change.redacted)
        );
    }

    #[test]
    fn plan_refuses_a_value_outside_its_declared_channel() {
        let source = Uuid::from_u128(1);
        let spec = typed_channel_spec();
        let observation = edit_observation(source);
        let plan = |values: Value| plan_edit(&spec, source, &observation, &values);
        assert!(matches!(
            plan(json!({"label":"after","password":"plain"})),
            Err(ResourceErrorCode::InvalidSecret)
        ));
        assert!(matches!(
            plan(json!({"label":"after","locked":"secret://vault/x"})),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            plan(json!({"label":"after","locked":true})),
            Err(ResourceErrorCode::InvalidRequest)
        ));
        assert!(matches!(
            plan(json!({"label":"after","id":"id-2"})),
            Err(ResourceErrorCode::InvalidRequest)
        ));
    }

    #[test]
    fn operation_result_and_intent_enforce_the_declared_value_contract() {
        let source = Uuid::from_u128(1);
        let spec = typed_channel_spec();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "values":{"label":"after","password":"secret://vault/password","locked":"active"},
            "preconditions":{"version":"v1"}
        }))
        .unwrap();
        let mut result: ResourceOperationResult = serde_json::from_value(json!({
            "status":"applied","changed_attributes":["label","password","locked"],
            "resource":{"ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
                "attributes":{"id":"id-1","label":"after"},
                "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}}
        }))
        .unwrap();
        assert!(spec.sanitize_operation_result(&request, &mut result).is_ok());
        assert_eq!(
            serde_json::to_value(&result).unwrap()["changed_attributes"],
            json!(["label", "password", "locked"])
        );
        let mut undeclared: ResourceOperationResult =
            serde_json::from_value(json!({"status":"applied","changed_attributes":["id"]}))
                .unwrap();
        assert!(spec.sanitize_operation_result(&request, &mut undeclared).is_err());
        let intent: ResourceOperationIntent = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "values":{"locked":{"kind":"string","value":"active"}}
        }))
        .unwrap();
        assert!(spec.validate_intent(&intent).is_ok());
        let mut forged = intent.clone();
        forged
            .values
            .insert("locked".into(), ResourceIntentValue::String("secret://vault/x".into()));
        assert!(matches!(spec.validate_intent(&forged), Err(ResourceErrorCode::InvalidRequest)));
        let mut mistyped = intent.clone();
        mistyped.values.insert("locked".into(), ResourceIntentValue::Boolean(true));
        assert!(matches!(spec.validate_intent(&mistyped), Err(ResourceErrorCode::InvalidRequest)));
        let mut credential = intent;
        credential.values.clear();
        credential.values.insert(
            "password".into(),
            ResourceIntentValue::String("secret://vault/password".into()),
        );
        assert!(matches!(
            spec.validate_intent(&credential),
            Err(ResourceErrorCode::InvalidRequest)
        ));
    }

    #[test]
    fn unadvertised_operation_is_unsupported_not_invalid() {
        let source = Uuid::from_u128(1);
        let spec: ResourceProviderSpec = serde_json::from_value(descriptor()).unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":[]
        }))
        .unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"backend_atomic",
            "values":{"label":"after"},"preconditions":{"version":"v1"}
        }))
        .unwrap();
        assert!(matches!(
            spec.plan_operation(&request, source, Some(&observation)),
            Err(ResourceErrorCode::Unsupported)
        ));
    }
    #[test]
    fn observed_write_plan_declares_external_writer_race() {
        let source = Uuid::from_u128(1);
        let mut value = descriptor();
        value["types"][0]["operations"][0]["guarantee"] = json!("observed_write");
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        let observation: ResourceObject = serde_json::from_value(json!({
            "ref":{"source_id":source,"resource_type":"user","external_id":"id-1"},
            "attributes":{"id":"id-1","label":"before"},"version":"v1",
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"},
            "supported_operations":["edit"]
        }))
        .unwrap();
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},
            "operation":"edit","required_guarantee":"observed_write",
            "values":{"label":"after"},"preconditions":{"version":"v1"}
        }))
        .unwrap();
        let (_, _, plan) = spec.plan_operation(&request, source, Some(&observation)).unwrap();
        assert_eq!(plan.guarantee, ResourceGuarantee::ObservedWrite);
        assert_eq!(plan.limitations, vec![ResourcePlanLimitation::ExternalWriterRace]);

        let mut stale = request;
        stale.preconditions.version = None;
        assert!(matches!(
            spec.plan_operation(&stale, source, Some(&observation)),
            Err(ResourceErrorCode::Conflict)
        ));
    }

    #[test]
    fn observed_write_accepts_destructive_and_destination_contracts() {
        let mut destructive = descriptor();
        destructive["types"][0]["operations"][0]["effect"] = json!("destructive");
        destructive["types"][0]["operations"][0]["guarantee"] = json!("observed_write");
        destructive["types"][0]["operations"][0]["attributes"] = json!([]);
        assert!(valid(destructive, &["user.edit"], &["user.edit"]));

        let mut destination = descriptor();
        destination["types"][0]["operations"][0]["guarantee"] = json!("observed_write");
        destination["types"][0]["operations"][0]["destination"] = json!("required");
        assert!(valid(destination, &["user.edit"], &["user.edit"]));
    }
}
