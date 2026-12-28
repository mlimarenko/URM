//! Process access policy and immutable execution proof. A worker bearer does
//! not supply an actor or authorise an arbitrary domain mutation.

use std::collections::HashSet;

use serde_json::Value;
use sqlx::{Row as _, types::Uuid};

use crate::{
    auth::{self, principal::PrincipalAuthorization},
    directory_identity::MembershipSelection,
    internal::InternalError,
    run_journal,
};

use super::notices::GrantNoticePolicy;
use crate::resource_operations::access_policy::{
    ManagedAccessRequest, ProviderReceipt, ScopedReferenceRole, ScopedResourceReference,
    authorize_managed_access, managed_access_authority, validate_provider_receipt,
};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// Provisional IDs are re-resolved after the shared admission acquires its locks.
pub(crate) async fn preflight_membership(
    tx: &mut Transaction<'_>,
    auth: &auth::AuthState,
    proof: &ExecutionProof,
    inputs: Option<&Value>,
    selection: MembershipSelection,
    original: Option<&Value>,
) -> Result<ProviderReceipt, InternalError> {
    let principal_actor = auth::principal::resolve_principal_authorization(
        &mut **tx,
        auth.authorization_context(),
        proof.actor_id,
    )
    .await?
    .ok_or(InternalError::AccessAdmissionRefused)?;
    let request_authority =
        require_request_authority(tx, auth.authorization_context(), proof.request_id).await;
    let acting = match &request_authority {
        Ok(actor) if actor.principal_id == proof.actor_id => actor,
        _ => &principal_actor,
    };
    let receipt = authorize_membership_for(tx, acting, &proof.action, selection, original).await?;
    let actor = request_authority?;
    if actor.principal_id != proof.actor_id
        || managed_access_authority(&actor, &proof.action, &receipt.admission.permission, true)
            .is_none()
    {
        return Err(denied("managed access requires current execution authority"));
    }
    if let Some(inputs) = inputs {
        validate_command_inputs(proof, &receipt.admission_pin, inputs)?;
    } else {
        validate_command_pin(proof, &receipt.admission_pin)?;
    }
    Ok(receipt)
}

/// Shared actor-bound admission for process execution and HTTP eligibility.
pub(crate) async fn authorize_membership(
    tx: &mut Transaction<'_>,
    auth: &auth::AuthState,
    principal: Uuid,
    action: &str,
    selection: MembershipSelection,
    original: Option<&Value>,
) -> Result<ProviderReceipt, InternalError> {
    let actor = auth::principal::resolve_principal_authorization(
        &mut **tx,
        auth.authorization_context(),
        principal,
    )
    .await?
    .ok_or(InternalError::AccessAdmissionRefused)?;
    authorize_membership_for(tx, &actor, action, selection, original).await
}

async fn authorize_membership_for(
    tx: &mut Transaction<'_>,
    actor: &PrincipalAuthorization,
    action: &str,
    selection: MembershipSelection,
    original: Option<&Value>,
) -> Result<ProviderReceipt, InternalError> {
    let provisional = crate::directory_identity::membership_targets(tx, selection)
        .await?
        .ok_or_else(|| conflict("access target identity unavailable"))?;
    let references = [ScopedResourceReference {
        role: ScopedReferenceRole::ReferencedAccount,
        reference: provisional.member_ref.clone(),
    }];
    let receipt = authorize_managed_access(
        tx,
        actor,
        &ManagedAccessRequest {
            action,
            target: &provisional.group_ref,
            references: &references,
            require_run: true,
        },
    )
    .await
    .map_err(|status| {
        if status.is_server_error() {
            InternalError::Database("managed access admission failed".to_owned())
        } else {
            InternalError::AccessAdmissionRefused
        }
    })?;
    if let Some(original) = original {
        validate_membership_receipt(tx, original, &provisional).await?;
    }
    let current = crate::directory_identity::membership_targets(tx, selection)
        .await?
        .ok_or_else(|| conflict("access target identity unavailable"))?;
    if current.member_ref.external_id != provisional.member_ref.external_id
        || current.group_ref.external_id != provisional.group_ref.external_id
        || !crate::sources::group_management_available(tx, selection.group).await?
    {
        return Err(conflict("access target is not currently manageable"));
    }
    Ok(receipt)
}

/// Validate the original obligation without the former actor's current rights.
pub(crate) async fn validate_membership_receipt(
    tx: &mut Transaction<'_>,
    original: &Value,
    targets: &crate::directory_identity::MembershipTargets,
) -> Result<crate::resource_operations::ProviderPin, InternalError> {
    let accepted: ProviderReceipt = serde_json::from_value(original.clone())
        .map_err(|_| conflict("accepted provider receipt is invalid"))?;
    let provider = validate_provider_receipt(tx, &accepted)
        .await
        .map_err(|_| conflict("accepted provider receipt is no longer valid"))?;
    if accepted.target.source_id != targets.group_ref.source_id
        || accepted.target.resource_type != "group"
        || accepted.target.external_id != targets.group_ref.external_id
        || accepted.references.len() != 1
        || !matches!(&accepted.references[0].role, ScopedReferenceRole::ReferencedAccount)
        || accepted.references[0].reference.source_id != targets.member_ref.source_id
        || accepted.references[0].reference.resource_type != "user"
        || accepted.references[0].reference.external_id != targets.member_ref.external_id
    {
        return Err(conflict("accepted provider receipt target changed"));
    }
    Ok(provider)
}

pub(crate) fn is_access_action(name: &str) -> bool {
    requires_notice_policy(name) || name == "access.revoke"
}

fn is_process_access_action(name: &str) -> bool {
    is_access_action(name) || name == "access.resolve_account"
}

pub(crate) fn requires_notice_policy(action: &str) -> bool {
    matches!(action, "access.grant" | "access.adopt" | "access.renew")
}

pub(crate) fn contains_access_actions(body: &Value) -> bool {
    body.get("nodes").and_then(Value::as_array).into_iter().flatten().any(|node| {
        node.get("action")
            .and_then(Value::as_str)
            .is_some_and(|name| is_process_access_action(name) || name.starts_with("keycloak."))
    })
}

/// Direct Keycloak actions are outside the registry's object-scoped grants.
pub(crate) fn contains_direct_keycloak_actions(body: &Value) -> bool {
    body.get("nodes").and_then(Value::as_array).into_iter().flatten().any(|node| {
        node.get("action").and_then(Value::as_str).is_some_and(|name| name.starts_with("keycloak."))
    })
}

/// A late confirmation must not retain privileges the initiator has lost.
/// Keycloak's service account can change authentication factors and roles;
/// `runs.start` alone is not authority to use that account. Direct
/// `keycloak.*` actions additionally require `sources.manage`, while exact
/// delegated `access.grant` remains sufficient for managed grants.
pub(crate) fn actor_can_continue(actor: &PrincipalAuthorization, body: &Value) -> bool {
    actor.holds("runs.start")
        && (!contains_access_actions(body)
            || (actor.holds("access.manage")
                && (!contains_direct_keycloak_actions(body) || actor.holds("sources.manage"))))
        && resolve_nodes_are_permitted(actor, body)
}

/// Admission covers the frozen descendants, not just the parent's nodes:
/// children execute under the initiator identity, after the credential is gone.
pub(crate) fn actor_can_start_pinned_tree(
    actor: &PrincipalAuthorization,
    body: &Value,
    manifest: &Value,
) -> bool {
    let mut pending = vec![(body, manifest)];
    while let Some((body, manifest)) = pending.pop() {
        if !actor_can_continue(actor, body) {
            return false;
        }
        for pin in manifest.get("actions").and_then(Value::as_array).into_iter().flatten() {
            if let Some(undo) = pin.get("undo").filter(|undo| !undo.is_null()) {
                let Some(action) = undo.get("name").and_then(Value::as_str) else {
                    return false;
                };
                if !actor_can_continue(actor, &serde_json::json!({"nodes": [{"action": action}]})) {
                    return false;
                }
            }
        }
        let Some(children) = manifest.get("subflows").and_then(Value::as_object) else {
            return false;
        };
        for child in children.values() {
            let Some(body) = child.get("body").filter(|value| value.is_object()) else {
                return false;
            };
            let Some(manifest) = child.get("execution_manifest").filter(|value| value.is_object())
            else {
                return false;
            };
            pending.push((body, manifest));
        }
    }
    true
}

/// An account resolution selector decides which permission its branch needs.
/// Only a literal tag is proof; an expression, an absent selector or an unknown
/// kind requires both permissions, so a body cannot be admitted optimistically.
fn resolve_nodes_are_permitted(actor: &PrincipalAuthorization, body: &Value) -> bool {
    body.get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|node| node.get("action").and_then(Value::as_str) == Some("access.resolve_account"))
        .all(|node| match declared_selector_kind(node) {
            Some("external") => actor.holds("sources.manage"),
            Some("registry") => actor.holds("people.read"),
            _ => actor.holds("people.read") && actor.holds("sources.manage"),
        })
}

fn declared_selector_kind(node: &Value) -> Option<&str> {
    node.get("inputs")?.get("selector")?.get("kind")?.as_str()
}

/// The policy is an authored snapshot, not a late form override. Targets and
/// expiry may be bound expressions; the notice policy may not.
pub(crate) fn validate_policy(body: &Value) -> Result<(), String> {
    for node in body.get("nodes").and_then(Value::as_array).into_iter().flatten() {
        let Some(action) = node.get("action").and_then(Value::as_str) else { continue };
        if !requires_notice_policy(action) {
            continue;
        }
        let inputs = node
            .get("inputs")
            .and_then(Value::as_object)
            .ok_or_else(|| "access action requires inputs".to_owned())?;
        let policy = inputs
            .get("notice_policy")
            .ok_or_else(|| "access action requires a complete literal notice_policy".to_owned())?;
        if action == "access.renew" && policy == "retain" {
            continue;
        }
        let policy: GrantNoticePolicy = serde_json::from_value(policy.clone())
            .map_err(|_| "access action requires a complete literal notice_policy".to_owned())?;
        policy.validate().map_err(|_| "access action notice_policy is invalid".to_owned())?;
        if inputs.get("expires_at").is_some_and(Value::is_null) && !policy.stages.is_empty() {
            return Err("indefinite access requires an empty notice_policy".to_owned());
        }
    }
    Ok(())
}

pub(crate) async fn require_authority(
    tx: &mut Transaction<'_>,
    context: auth::principal::AuthorizationContext<'_>,
    actor: Uuid,
) -> Result<PrincipalAuthorization, InternalError> {
    let actor = auth::principal::resolve_principal_authorization(&mut **tx, context, actor)
        .await?
        .ok_or_else(|| denied("access action requires current principal evidence"))?;
    if !actor.holds("runs.start") || !actor.holds("access.manage") {
        return Err(denied("access action requires runs.start and access.manage"));
    }
    Ok(actor)
}

pub(crate) async fn require_request_authority(
    tx: &mut Transaction<'_>,
    context: auth::principal::AuthorizationContext<'_>,
    request_id: Uuid,
) -> Result<PrincipalAuthorization, InternalError> {
    let actor = auth::principal::resolve_request_authorization(tx, context, request_id)
        .await?
        .ok_or_else(|| denied("access action requires current execution authority"))?;
    if !actor.holds("runs.start") || !actor.holds("access.manage") {
        return Err(denied("access action requires runs.start and access.manage"));
    }
    Ok(actor)
}

pub(crate) async fn require_process_authority(
    tx: &mut Transaction<'_>,
    context: auth::principal::AuthorizationContext<'_>,
    actor: Uuid,
    body: &Value,
) -> Result<(), InternalError> {
    if contains_access_actions(body) {
        let actor = require_authority(tx, context, actor).await?;
        if !actor_can_continue(&actor, body) {
            return Err(denied(
                "access actions require current runs.start and access.manage; \
                 an account resolution selector requires sources.manage for external \
                 or people.read for registry",
            ));
        }
    }
    Ok(())
}

fn denied(message: &str) -> InternalError {
    InternalError::Unprocessable(message.to_owned())
}

fn conflict(message: &str) -> InternalError {
    InternalError::Conflict(message.to_owned())
}

pub(crate) struct ExecutionProof {
    pub(crate) request_id: Uuid,
    pub(crate) run_id: Uuid,
    pub(crate) step_id: Uuid,
    pub(crate) attempt: i32,
    pub(crate) actor_id: Uuid,
    pub(crate) action: String,
    pub(crate) node_inputs: Value,
    pub(crate) pin: Value,
}

/// Locks Request → Run → Step → Attempt before a command or a new apply claim.
/// Reads may reconcile terminal attempts, but never acquire effect authority.
pub(crate) async fn lock_execution(
    tx: &mut Transaction<'_>,
    temporal: &str,
    step: Uuid,
    attempt: i32,
    mutation: bool,
) -> Result<ExecutionProof, InternalError> {
    if attempt < 1 {
        return Err(InternalError::InvalidInput("attempt must be positive".to_owned()));
    }
    let request_id: Uuid = sqlx::query_scalar(
        "select q.id from template_run_request q join run r on r.template_run_request_id=q.id \
         join run_step s on s.run_id=r.id where s.id=$1 for update of q",
    )
    .bind(step)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| conflict("access action requires immutable request provenance"))?;
    let run_id = run_journal::lock_step(tx, step).await?;
    let attempted = run_journal::lock_attempt(tx, step, attempt).await?;
    crate::run_payloads::ensure_retained(tx, run_id).await?;
    let identity = sqlx::query(
        "select r.status, r.cancel_requested_at, r.workflow_type, r.is_dry_run, \
         r.temporal_run_id, r.temporal_workflow_id, r.template_run_request_id, \
         q.requested_by_principal_id, q.execution_manifest, q.body, q.dry_run, \
         q.status as request_status, q.temporal_run_id as request_temporal, s.node_id, s.phase \
         from run r join run_step s on s.run_id=r.id \
         join template_run_request q on q.id=r.template_run_request_id where r.id=$1 and s.id=$2",
    )
    .bind(run_id)
    .bind(step)
    .fetch_one(&mut **tx)
    .await?;
    if identity.get::<String, _>("temporal_run_id") != temporal
        || identity.get::<Option<String>, _>("request_temporal").as_deref() != Some(temporal)
        || identity.get::<Uuid, _>("template_run_request_id") != request_id
        || identity.get::<String, _>("temporal_workflow_id") != format!("template-run-{request_id}")
        || identity.get::<bool, _>("is_dry_run")
        || identity.get::<bool, _>("dry_run")
        || identity.get::<String, _>("workflow_type") != crate::template_runs::WORKFLOW_TYPE
        || identity.get::<Option<String>, _>("phase").as_deref() != Some("execution")
    {
        return Err(conflict("access action does not belong to this execution"));
    }
    if mutation
        && (identity.get::<String, _>("status") != "running"
            // Run reporting binds Temporal identity before the drain worker's
            // start acknowledgement; a bound pending request is already live.
            || !matches!(identity.get::<String, _>("request_status").as_str(), "pending" | "started")
            || identity.get::<Option<time::OffsetDateTime>, _>("cancel_requested_at").is_some()
            || attempted.get::<String, _>("status") != "running")
    {
        return Err(conflict("access action requires a live uncanceled running attempt"));
    }
    let actor_id: Uuid = identity.get("requested_by_principal_id");
    let body: Value = identity.get("body");
    let node_id: Option<String> = identity.get("node_id");
    let node = body
        .get("nodes")
        .and_then(Value::as_array)
        .and_then(|nodes| {
            nodes.iter().find(|node| node.get("id").and_then(Value::as_str) == node_id.as_deref())
        })
        .filter(|node| node.get("type").and_then(Value::as_str) == Some("action"))
        .ok_or_else(|| conflict("access step has no immutable action node"))?;
    let action = node
        .get("action")
        .and_then(Value::as_str)
        .filter(|name| is_process_access_action(name))
        .ok_or_else(|| conflict("step is not a process access action"))?
        .to_owned();
    let manifest: Value = identity.get("execution_manifest");
    let pin = pinned_action(&manifest, &action)?;
    Ok(ExecutionProof {
        request_id,
        run_id,
        step_id: step,
        attempt,
        actor_id,
        action,
        node_inputs: node.get("inputs").cloned().unwrap_or(Value::Null),
        pin,
    })
}

fn pinned_action(manifest: &Value, name: &str) -> Result<Value, InternalError> {
    if !crate::execution_manifest::is_pinned(manifest) {
        return Err(conflict("access action requires a pinned execution manifest"));
    }
    let entries: Vec<&Value> = manifest
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|pin| pin.get("name").and_then(Value::as_str) == Some(name))
        .collect();
    let [pin] = entries.as_slice() else {
        return Err(conflict("access action must have exactly one executable pin"));
    };
    if pin.get("undo") != Some(&Value::Null) {
        return Err(conflict("access actions cannot acquire automatic undo"));
    }
    Ok((*pin).clone())
}

pub(crate) fn validate_command_inputs(
    proof: &ExecutionProof,
    pin: &Value,
    inputs: &Value,
) -> Result<(), InternalError> {
    validate_command_pin(proof, pin)?;
    let schema = pin
        .get("inputs_schema")
        .ok_or_else(|| conflict("access executable pin has no input schema"))?;
    let validator = crate::sources::providers::build_validator(schema, HashSet::new())
        .map_err(|()| conflict("access executable input schema is invalid"))?;
    crate::sources::providers::validate_instance(&validator, inputs).map_err(|_| {
        InternalError::InvalidInput("access inputs do not match the pinned schema".to_owned())
    })?;
    if requires_notice_policy(&proof.action)
        && !(proof.action == "access.renew"
            && proof.node_inputs["notice_policy"] == "retain"
            && inputs["notice_policy"] == "retain")
    {
        let authored: GrantNoticePolicy = serde_json::from_value(
            proof.node_inputs.get("notice_policy").cloned().unwrap_or(Value::Null),
        )
        .map_err(|_| conflict("process notice_policy is not a complete literal setting"))?;
        let supplied: GrantNoticePolicy =
            serde_json::from_value(inputs.get("notice_policy").cloned().unwrap_or(Value::Null))
                .map_err(|_| conflict("access action requires a complete notice_policy"))?;
        if supplied != authored {
            return Err(conflict("notice_policy differs from the authored process setting"));
        }
    }
    // Literal values cannot be substituted by a bearer caller. Expressions are
    // resolved by the trusted worker; the API still applies current domain guards.
    for (name, authored) in proof.node_inputs.as_object().into_iter().flatten() {
        if name != "notice_policy"
            && !has_expression(authored)
            && inputs.get(name).map(|value| normalized_literal(name, value))
                != Some(normalized_literal(name, authored))
        {
            return Err(conflict("access inputs differ from literal process settings"));
        }
    }
    Ok(())
}

fn validate_command_pin(proof: &ExecutionProof, pin: &Value) -> Result<(), InternalError> {
    if pin != &proof.pin {
        return Err(conflict("access executable pin differs from immutable publication"));
    }
    Ok(())
}

fn normalized_literal(name: &str, value: &Value) -> Value {
    let Some(text) = value.as_str() else { return value.clone() };
    if matches!(name, "person_id" | "account_id" | "group_id" | "grant_id") {
        return text
            .parse::<Uuid>()
            .map_or_else(|_| value.clone(), |id| Value::String(id.to_string()));
    }
    if name == "expires_at" {
        return time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
            .ok()
            .and_then(|at| {
                run_journal::micros(at)
                    .to_offset(time::UtcOffset::UTC)
                    .format(&time::format_description::well_known::Rfc3339)
                    .ok()
            })
            .map_or_else(|| value.clone(), Value::String);
    }
    value.clone()
}

pub(crate) fn has_expression(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("{{") || text.contains("{%"),
        Value::Array(items) => items.iter().any(has_expression),
        Value::Object(fields) => fields.values().any(has_expression),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keycloak_actions_require_access_authority_without_becoming_grant_commands() {
        for action in ["keycloak.find_user", "keycloak.reset_otp", "keycloak.grant_realm_role"] {
            let body = json!({"nodes":[{"type":"action","action":action}]});
            assert!(contains_access_actions(&body));
            assert!(contains_direct_keycloak_actions(&body));
            assert!(!is_access_action(action));
            assert!(!requires_notice_policy(action));
        }
        assert!(!contains_access_actions(&json!({"nodes":[{"action":"fixture.read"}]})));
        assert!(!contains_direct_keycloak_actions(&json!({"nodes":[{"action":"access.grant"}]})));
    }

    #[test]
    fn direct_keycloak_actions_require_sources_manage_in_addition_to_access_manage() {
        fn authorization(permissions: &[&str]) -> PrincipalAuthorization {
            PrincipalAuthorization {
                principal_id: Uuid::nil(),
                role: None,
                permissions: permissions.iter().map(|name| (*name).to_owned()).collect(),
                evidence_revision: 1,
                subject: String::new(),
                display_name: String::new(),
                execution_authority: crate::auth::principal::ExecutionAuthority::Principal,
            }
        }
        let keycloak = json!({"nodes":[{"type":"action","action":"keycloak.reset_otp"}]});
        assert!(actor_can_continue(
            &authorization(&["runs.start", "access.manage", "sources.manage"]),
            &keycloak
        ));
        assert!(!actor_can_continue(&authorization(&["runs.start", "access.manage"]), &keycloak));
        assert!(!actor_can_continue(&authorization(&["runs.start", "sources.manage"]), &keycloak));
        let nested = json!({"subflows":{"child":{
            "body":{"nodes":[{"type":"action","action":"keycloak.reset_otp"}]},
            "execution_manifest":{"subflows":{}}
        }}});
        let parent = json!({"nodes":[{"type":"subflow","id":"child"}]});
        assert!(!actor_can_start_pinned_tree(
            &authorization(&["runs.start", "access.manage"]),
            &parent,
            &nested
        ));
        assert!(actor_can_start_pinned_tree(
            &authorization(&["runs.start", "access.manage", "sources.manage"]),
            &parent,
            &nested
        ));
        let delegated = json!({"nodes":[{"type":"action","action":"access.grant"}]});
        assert!(actor_can_continue(
            &authorization(&["runs.start", "access.manage", "access.read", "people.read"]),
            &delegated
        ));
    }

    #[test]
    fn resolve_account_admission_follows_the_selector_kind() {
        fn authorization(permissions: &[&str]) -> PrincipalAuthorization {
            PrincipalAuthorization {
                principal_id: Uuid::nil(),
                role: None,
                permissions: permissions.iter().map(|name| (*name).to_owned()).collect(),
                evidence_revision: 1,
                subject: String::new(),
                display_name: String::new(),
                execution_authority: crate::auth::principal::ExecutionAuthority::Principal,
            }
        }
        fn resolve(selector: &Value) -> Value {
            json!({"nodes":[{"type":"action","action":"access.resolve_account",
                "inputs":{"selector":selector}}]})
        }
        let registry =
            resolve(&json!({"kind":"registry","account_id":"a","person_id":"b","source_id":"c"}));
        let external = resolve(&json!({"kind":"external","source_id":"c","external_id":"d"}));
        let unproven = resolve(&json!({"kind":"{{ form.kind }}"}));

        let registry_only = authorization(&["runs.start", "access.manage", "people.read"]);
        assert!(actor_can_continue(&registry_only, &registry));
        assert!(!actor_can_continue(&registry_only, &external));
        assert!(!actor_can_continue(&registry_only, &unproven));

        let external_only = authorization(&["runs.start", "access.manage", "sources.manage"]);
        assert!(actor_can_continue(&external_only, &external));
        assert!(!actor_can_continue(&external_only, &registry));
        assert!(!actor_can_continue(&external_only, &unproven));

        let both = authorization(&["runs.start", "access.manage", "people.read", "sources.manage"]);
        assert!(actor_can_continue(&both, &unproven));

        // A body without resolve nodes keeps today's admission rule.
        let unrelated = json!({"nodes":[{"type":"action","action":"access.grant"}]});
        assert!(actor_can_continue(&registry_only, &unrelated));
        assert!(!actor_can_continue(&authorization(&["runs.start"]), &unrelated));
    }

    #[test]
    fn policy_is_literal_complete_and_bound_independently_of_targets() {
        let body = json!({"nodes":[{"action":"access.grant","inputs":{
            "person_id":"{{ form.person_id }}","expires_at":"{{ form.expiry }}",
            "notice_policy":{"stages":[]}}}]});
        assert!(contains_access_actions(&body));
        assert!(validate_policy(&body).is_ok());
        let mut expression = body.clone();
        expression["nodes"][0]["inputs"]["notice_policy"] = json!("{{ form.policy }}");
        assert!(validate_policy(&expression).is_err());
        let mut retain = body.clone();
        retain["nodes"][0]["inputs"]["notice_policy"] = json!("retain");
        assert!(validate_policy(&retain).is_err());
        retain["nodes"][0]["action"] = json!("access.renew");
        assert!(validate_policy(&retain).is_ok());
        let mut absent = body;
        absent["nodes"][0]["inputs"].as_object_mut().unwrap().remove("notice_policy");
        assert!(validate_policy(&absent).is_err());
    }

    #[test]
    fn duplicate_pin_and_undo_cannot_supply_access_authority() {
        let pin = json!({"name":"access.revoke","undo":null});
        let mut manifest = json!({"state":"pinned","actions":[pin.clone()]});
        assert!(pinned_action(&manifest, "access.revoke").is_ok());
        manifest["actions"].as_array_mut().unwrap().push(pin);
        assert!(pinned_action(&manifest, "access.revoke").is_err());
        manifest["actions"] = json!([{"name":"access.revoke","undo":{"name":"access.grant"}}]);
        assert!(pinned_action(&manifest, "access.revoke").is_err());
    }

    #[test]
    fn literal_identity_and_expiry_comparison_is_semantic() {
        assert_eq!(
            normalized_literal("person_id", &json!("A1234567-89AB-4CDE-8FAB-0123456789AB")),
            normalized_literal("person_id", &json!("a1234567-89ab-4cde-8fab-0123456789ab"))
        );
        assert_eq!(
            normalized_literal("expires_at", &json!("2026-10-09T12:00:00Z")),
            normalized_literal("expires_at", &json!("2026-10-09T15:00:00+03:00"))
        );
        assert_ne!(
            normalized_literal("group_id", &json!("a1234567-89ab-4cde-8fab-0123456789ab")),
            normalized_literal("group_id", &json!("a1234567-89ab-4cde-8fab-0123456789ac"))
        );
    }
}
