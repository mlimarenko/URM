//! Resource-owned scope and immutable provider proof for the access owner.

use super::*;
#[cfg(test)]
use crate::resource_contract::ResourceObject;
use crate::resource_contract::{ManagedAccessOperation, ResourceRef};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScopedReferenceRole {
    ReferencedAccount,
    Destination,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopedResourceReference {
    pub(crate) role: ScopedReferenceRole,
    pub(crate) reference: ResourceRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectoryReadiness {
    Resolved,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryReadinessIdentity {
    pub(crate) source_id: Uuid,
    pub(crate) state: DirectoryReadiness,
}

/// Persist with the access obligation; it deliberately carries no configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderReceipt {
    pub(crate) provider: Value,
    pub(crate) admission: ManagedAccessOperation,
    pub(crate) admission_pin: Value,
    pub(crate) revoke_pin: Value,
    pub(crate) target: ResourceRef,
    pub(crate) references: Vec<ScopedResourceReference>,
    pub(crate) readiness: DirectoryReadinessIdentity,
}

fn validate_references(
    source: Uuid,
    target: &ResourceRef,
    references: &[ScopedResourceReference],
) -> Result<(), ApiError> {
    if target.source_id != source
        || !crate::resource_contract::valid_resource_ref(target)
        || references.len() > 128
        || references.iter().any(|item| {
            item.reference.source_id != source
                || !crate::resource_contract::valid_resource_ref(&item.reference)
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

async fn ready_provider(tx: &mut Tx<'_>, source: Uuid) -> Result<ProviderPin, ApiError> {
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    crate::internal::source_snapshot::lock(
        tx,
        source,
        crate::internal::source_snapshot::Access::Read,
    )
    .await
    .map_err(db)?;
    let provider = load_provider_pin_by_id(tx, source).await?;
    if provider.config.get("allow_writes").and_then(Value::as_bool) != Some(true) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(provider)
}

/// One managed access mutation: the target, its separately scoped references and
/// whether a live run must currently hold the authority.
pub(crate) struct ManagedAccessRequest<'a> {
    pub(crate) action: &'a str,
    pub(crate) target: &'a ResourceRef,
    pub(crate) references: &'a [ScopedResourceReference],
    pub(crate) require_run: bool,
}

/// Which authority admitted one managed access mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManagedAccessMode {
    /// Existing source manager: global `sources.manage` authority.
    SourceManager,
    /// Least-privilege `access.grant` for stored person/account/group IDs.
    DelegatedGrant,
}

/// The single managed access authority rule. The caller passes the governing
/// live snapshot: the session principal at HTTP eligibility, or the
/// request/token-scoped execution authority at execution and effect claim.
pub(crate) fn managed_access_authority(
    actor: &auth::principal::PrincipalAuthorization,
    action: &str,
    permission: &str,
    require_run: bool,
) -> Option<ManagedAccessMode> {
    if actor.holds("sources.manage")
        && actor.holds(permission)
        && (!require_run || actor.holds("runs.start"))
    {
        return Some(ManagedAccessMode::SourceManager);
    }
    if action == "access.grant"
        && actor.holds("runs.start")
        && actor.holds("access.manage")
        && actor.holds(permission)
        && actor.holds("access.read")
        && actor.holds("people.read")
    {
        return Some(ManagedAccessMode::DelegatedGrant);
    }
    None
}

/// Authorize the exact access target and each separately scoped reference.
pub(crate) async fn authorize_managed_access(
    tx: &mut Tx<'_>,
    actor: &auth::principal::PrincipalAuthorization,
    request: &ManagedAccessRequest<'_>,
) -> Result<ProviderReceipt, ApiError> {
    validate_references(request.target.source_id, request.target, request.references)?;
    let provider = ready_provider(tx, request.target.source_id).await?;
    let operation = provider
        .spec
        .managed_access_operation(&request.target.resource_type, request.action)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    provider
        .spec
        .managed_access_operation(&request.target.resource_type, "access.revoke")
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let mode =
        managed_access_authority(actor, request.action, &operation.permission, request.require_run)
            .ok_or(StatusCode::FORBIDDEN)?;
    if mode == ManagedAccessMode::DelegatedGrant
        && (request.references.len() != 1
            || !matches!(request.references[0].role, ScopedReferenceRole::ReferencedAccount))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let principal = actor.principal_id;
    require_scope_key(
        tx,
        principal,
        request.target.source_id,
        &operation.name,
        ScopeKey {
            scope: "target",
            resource_type: &request.target.resource_type,
            container_type: "",
            target: "object",
            external_id: Some(&request.target.external_id),
            attributes: Vec::new(),
        },
    )
    .await?;
    for reference in request.references {
        if !provider
            .spec
            .reference_grant_eligible(&reference.reference.resource_type, request.action)
        {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let object_scope = require_scope_key(
            tx,
            principal,
            request.target.source_id,
            request.action,
            ScopeKey {
                scope: "target",
                resource_type: &reference.reference.resource_type,
                container_type: "",
                target: "object",
                external_id: Some(&reference.reference.external_id),
                attributes: Vec::new(),
            },
        )
        .await;
        match object_scope {
            Ok(()) => {}
            Err(StatusCode::FORBIDDEN)
                if matches!(reference.role, ScopedReferenceRole::ReferencedAccount)
                    && mode == ManagedAccessMode::SourceManager =>
            {
                let allowed: Option<i32> = sqlx::query_scalar("select 1 from resource_operation_grant where principal_id=$1 and source_id=$2 and resource_type=$3 and operation=$4 and target='collection' and scope='target' and container_type='' and cardinality(external_ids)=0 and cardinality(attributes)=0 for share")
                    .bind(principal).bind(request.target.source_id).bind(&reference.reference.resource_type)
                    .bind(request.action).fetch_optional(&mut **tx).await.map_err(db)?;
                if allowed.is_none() {
                    return Err(StatusCode::FORBIDDEN);
                }
            }
            Err(error) => return Err(error),
        }
    }
    let admission_pin = action_pin(tx, request.action, None).await?;
    let revoke_pin = action_pin(tx, "access.revoke", None).await?;
    Ok(ProviderReceipt {
        provider: provider_identity(&provider)?,
        admission: operation,
        admission_pin,
        revoke_pin,
        target: request.target.clone(),
        references: request.references.to_vec(),
        readiness: DirectoryReadinessIdentity {
            source_id: request.target.source_id,
            state: DirectoryReadiness::Resolved,
        },
    })
}

/// Revalidate executable identity and directory readiness without former actor authority.
pub(crate) async fn validate_provider_receipt(
    tx: &mut Tx<'_>,
    receipt: &ProviderReceipt,
) -> Result<ProviderPin, ApiError> {
    validate_references(receipt.target.source_id, &receipt.target, &receipt.references)?;
    if receipt.readiness.source_id != receipt.target.source_id {
        return Err(StatusCode::CONFLICT);
    }
    let provider = ready_provider(tx, receipt.target.source_id).await?;
    let operation = provider
        .spec
        .managed_access_operation(&receipt.target.resource_type, &receipt.admission.action)
        .map_err(|_| StatusCode::CONFLICT)?;
    provider
        .spec
        .managed_access_operation(&receipt.target.resource_type, "access.revoke")
        .map_err(|_| StatusCode::CONFLICT)?;
    if provider_identity(&provider)? != receipt.provider
        || serde_json::to_value(&operation).map_err(db)?
            != serde_json::to_value(&receipt.admission).map_err(db)?
        || action_pin(tx, &operation.action, None).await? != receipt.admission_pin
        || action_pin(tx, "access.revoke", None).await? != receipt.revoke_pin
        || receipt.references.iter().any(|item| {
            !provider
                .spec
                .reference_grant_eligible(&item.reference.resource_type, &operation.action)
        })
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(provider)
}

/// Require a same-principal live Get ticket tied to the accepted provider revision.
#[cfg(test)]
pub(crate) async fn validate_live_observation(
    tx: &mut Tx<'_>,
    principal: Uuid,
    provider: &ProviderPin,
    ticket_id: Uuid,
    expected_ref: &ResourceRef,
) -> Result<ResourceObject, ApiError> {
    if expected_ref.source_id != provider.source_id
        || !crate::resource_contract::valid_resource_ref(expected_ref)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    provider
        .spec
        .validate_read(
            &ResourceReadRequest::Get { r#ref: expected_ref.clone() },
            provider.source_id,
        )
        .map_err(|_| StatusCode::CONFLICT)?;
    observed_get(tx, ticket_id, principal, provider, expected_ref).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_contract::ResourceGuarantee;

    /// Every admission here grants one operation on a live run's authority.
    fn admission<'a>(
        target: &'a ResourceRef,
        references: &'a [ScopedResourceReference],
    ) -> ManagedAccessRequest<'a> {
        ManagedAccessRequest { action: "access.grant", target, references, require_run: true }
    }

    async fn authorize(
        tx: &mut Tx<'_>,
        actor: Uuid,
        request: &ManagedAccessRequest<'_>,
    ) -> Result<ProviderReceipt, ApiError> {
        let auth = auth::AuthState::stub();
        let actor = auth::principal::resolve_principal_authorization(
            &mut **tx,
            auth.authorization_context(),
            actor,
        )
        .await
        .unwrap()
        .expect("fixture actor has authorized evidence");
        authorize_managed_access(tx, &actor, request).await
    }

    #[test]
    fn delegated_authority_is_limited_to_access_grant_with_all_four_permissions() {
        fn authorization(permissions: &[&str]) -> auth::principal::PrincipalAuthorization {
            auth::principal::PrincipalAuthorization {
                principal_id: Uuid::nil(),
                role: None,
                permissions: permissions.iter().map(|name| (*name).to_owned()).collect(),
                evidence_revision: 1,
                subject: String::new(),
                display_name: String::new(),
                execution_authority: auth::principal::ExecutionAuthority::Principal,
            }
        }
        let delegated = ["runs.start", "access.manage", "access.read", "people.read"];
        let actor = authorization(&delegated);
        assert_eq!(
            managed_access_authority(&actor, "access.grant", "access.manage", true),
            Some(ManagedAccessMode::DelegatedGrant)
        );
        assert_eq!(managed_access_authority(&actor, "access.adopt", "access.manage", true), None);
        assert_eq!(managed_access_authority(&actor, "access.renew", "access.manage", true), None);
        assert_eq!(managed_access_authority(&actor, "access.revoke", "access.manage", true), None);
        assert_eq!(
            managed_access_authority(&actor, "access.grant", "sources.manage", true),
            None,
            "an operation permission other than access.manage is not covered by the delegation"
        );
        for missing in delegated {
            let narrowed: Vec<&str> =
                delegated.into_iter().filter(|name| *name != missing).collect();
            assert_eq!(
                managed_access_authority(
                    &authorization(&narrowed),
                    "access.grant",
                    "access.manage",
                    true
                ),
                None,
                "missing {missing}"
            );
        }
        let manager = authorization(&["sources.manage", "access.manage", "runs.start"]);
        assert_eq!(
            managed_access_authority(&manager, "access.revoke", "access.manage", true),
            Some(ManagedAccessMode::SourceManager)
        );
        assert_eq!(
            managed_access_authority(&manager, "access.grant", "access.manage", true),
            Some(ManagedAccessMode::SourceManager),
            "existing source-manager authority keeps its broad path"
        );
        assert_eq!(
            managed_access_authority(
                &authorization(&["sources.manage", "access.manage"]),
                "access.grant",
                "access.manage",
                true
            ),
            None,
            "a source manager still needs runs.start when a run is required"
        );
    }

    fn descriptor() -> Value {
        json!({"version":1,"types":[
            {"name":"group","title":"Groups","identity_attribute":"id","read":{"list":true,"get":true},
             "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],
             "operations":[
                {"name":"grant","action":"access.grant","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"},
                {"name":"revoke","action":"access.revoke","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"}]},
            {"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},
             "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]}
        ]})
    }

    #[test]
    fn access_admission_reference_collection_is_explicit_and_attribute_free() {
        let spec: ResourceProviderSpec = serde_json::from_value(descriptor()).unwrap();
        assert!(spec.grant_eligible("user", "access.grant", "collection", &[]));
        assert!(!spec.grant_eligible("user", "access.grant", "collection", &["id".into()]));
        assert!(!spec.grant_eligible("group", "grant", "collection", &[]));
    }

    #[test]
    fn descriptor_requires_unique_correct_access_owner() {
        let spec: ResourceProviderSpec = serde_json::from_value(descriptor()).unwrap();
        let operation = spec.managed_access_operation("group", "access.grant").unwrap();
        assert_eq!(operation.name, "grant");
        assert_eq!(operation.guarantee, ResourceGuarantee::AccessOwner);
        let request: ResourceOperationRequest = serde_json::from_value(json!({
            "target":{"kind":"object","ref":{"source_id":Uuid::nil(),"resource_type":"group","external_id":"g"}},
            "operation":"grant","required_guarantee":"access_owner"
        })).unwrap();
        assert!(spec.operation_permission(&request).is_none());
        assert!(spec.managed_access_operation("user", "access.grant").is_err());
        let mut duplicate = descriptor();
        let entry = duplicate["types"][0]["operations"][0].clone();
        duplicate["types"][0]["operations"].as_array_mut().unwrap().push(entry);
        let spec: ResourceProviderSpec = serde_json::from_value(duplicate).unwrap();
        assert!(spec.managed_access_operation("group", "access.grant").is_err());
        let mut wrong = descriptor();
        wrong["types"][0]["operations"][0]["managed_by"] = json!("resource");
        let spec: ResourceProviderSpec = serde_json::from_value(wrong).unwrap();
        assert!(spec.managed_access_operation("group", "access.grant").is_err());
    }

    #[test]
    fn reference_grants_require_readable_registered_capability_without_collision() {
        let mut value = descriptor();
        let spec: ResourceProviderSpec = serde_json::from_value(value.clone()).unwrap();
        assert!(spec.grant_eligible("user", "access.grant", "object", &[]));
        assert!(spec.grant_eligible("user", "access.grant", "collection", &[]));
        assert!(!spec.grant_eligible("user", "access.grant", "object", &["id".into()]));
        assert!(spec.grant_eligible("group", "grant", "object", &[]));
        value["types"][1]["read"]["get"] = json!(false);
        let spec: ResourceProviderSpec = serde_json::from_value(value).unwrap();
        assert!(!spec.grant_eligible("user", "access.grant", "object", &[]));
        let mut collision = descriptor();
        collision["types"][1]["operations"] = json!([{ "name":"access.grant", "action":"user.edit", "permission":"sources.manage", "target":"object", "effect":"write", "idempotency":"safe", "guarantee":"backend_atomic", "managed_by":"resource" }]);
        let spec: ResourceProviderSpec = serde_json::from_value(collision).unwrap();
        assert!(!spec.grant_eligible("user", "access.grant", "object", &[]));
    }

    #[test]
    fn receipt_is_strict_and_contains_no_configuration() {
        let source = Uuid::new_v4();
        let receipt = ProviderReceipt {
            provider: json!({"source_id":source,"kind":"provider","digest":"digest","spec":{}}),
            admission: ManagedAccessOperation {
                resource_type: "group".into(),
                name: "grant".into(),
                action: "access.grant".into(),
                permission: "access.manage".into(),
                guarantee: ResourceGuarantee::AccessOwner,
            },
            admission_pin: json!({"name":"access.grant"}),
            revoke_pin: json!({"name":"access.revoke"}),
            target: ResourceRef {
                source_id: source,
                resource_type: "group".into(),
                external_id: "id".into(),
            },
            references: vec![],
            readiness: DirectoryReadinessIdentity {
                source_id: source,
                state: DirectoryReadiness::Resolved,
            },
        };
        let mut value = serde_json::to_value(&receipt).unwrap();
        assert!(value.get("config").is_none());
        value["config"] = json!({});
        assert!(serde_json::from_value::<ProviderReceipt>(value).is_err());
    }

    #[test]
    fn references_must_share_source_and_each_id_must_be_granted() {
        let source = Uuid::new_v4();
        let reference = |source_id, resource_type: &str, external_id: &str| ResourceRef {
            source_id,
            resource_type: resource_type.into(),
            external_id: external_id.into(),
        };
        let target = reference(source, "group", "g");
        let refs = vec![
            ScopedResourceReference {
                role: ScopedReferenceRole::ReferencedAccount,
                reference: reference(source, "user", "u"),
            },
            ScopedResourceReference {
                role: ScopedReferenceRole::Destination,
                reference: reference(source, "group", "g2"),
            },
        ];
        assert!(validate_references(source, &target, &refs).is_ok());
        assert!(!scope_keys_allow(Some("g"), &["other".into()], &[], std::iter::empty()));
        assert!(!scope_keys_allow(Some("u"), &["other".into()], &[], std::iter::empty()));
        assert!(!scope_keys_allow(Some("g2"), &["other".into()], &[], std::iter::empty()));
        let foreign = vec![ScopedResourceReference {
            role: ScopedReferenceRole::Destination,
            reference: reference(Uuid::new_v4(), "group", "g2"),
        }];
        assert!(validate_references(source, &target, &foreign).is_err());
    }

    #[sqlx::test]
    async fn access_admission_receipt_and_live_get_are_scoped(pool: sqlx::PgPool) {
        let mut tx = pool.begin().await.unwrap();
        let source = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let other = Uuid::new_v4();
        let kind = format!("resource.test_{}", source.simple());
        let package = format!("access-test-{source}");
        let digest = format!("sha256:{}", "a".repeat(64));
        let group = format!("access-policy-test-{actor}");
        sqlx::query("insert into principal(id,subject,display_name,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values($1,$2,'access test','http://oidc.invalid',array[$2],1,now(),1)")
            .bind(actor).bind(&group).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name='urm-admin'")
            .bind(&group).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into source(id,name,kind,config) values ($1,$2,$3,'{\"allow_writes\":true}'::jsonb)")
            .bind(source).bind(format!("access-source-{source}")).bind(&kind).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into plugin_manifest(package,kind,name,content_digest,config_schema,resource_spec) values($1,'provider',$2,$3,'{}'::jsonb,$4::jsonb)")
            .bind(&package).bind(&kind).bind(&digest).bind(descriptor().to_string()).execute(&mut *tx).await.unwrap();
        for action in ["access.grant", "access.revoke"] {
            sqlx::query("insert into plugin_manifest(package,kind,name,content_digest,inputs_schema,outputs_schema) values ($1,'action',$2,$3,'{}'::jsonb,'{}'::jsonb)")
                .bind(&package).bind(action).bind(&digest).execute(&mut *tx).await.unwrap();
        }
        let provider = load_provider_pin_by_id(&mut tx, source).await.unwrap();
        let target = ResourceRef {
            source_id: source,
            resource_type: "group".into(),
            external_id: "group-id".into(),
        };
        let references = vec![
            ScopedResourceReference {
                role: ScopedReferenceRole::ReferencedAccount,
                reference: ResourceRef {
                    source_id: source,
                    resource_type: "user".into(),
                    external_id: "account-id".into(),
                },
            },
            ScopedResourceReference {
                role: ScopedReferenceRole::Destination,
                reference: ResourceRef {
                    source_id: source,
                    resource_type: "group".into(),
                    external_id: "destination-id".into(),
                },
            },
        ];
        let grant = "insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,$3,$4,'object',array[$5]::text[],array[]::text[])";
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("group")
            .bind("grant")
            .bind("group-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2 and operation='grant'")
            .bind(actor).bind(source).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','access.grant','collection',array[]::text[],array[]::text[])")
            .bind(actor).bind(source).execute(&mut *tx).await.unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("group")
            .bind("grant")
            .bind("group-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'group','access.grant','collection',array[]::text[],array[]::text[])")
            .bind(actor).bind(source).execute(&mut *tx).await.unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("group")
            .bind("access.grant")
            .bind("destination-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(authorize(&mut tx, actor, &admission(&target, &references)).await.is_ok());
        sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2 and resource_type='user' and operation='access.grant' and target='collection'")
            .bind(actor).bind(source).execute(&mut *tx).await.unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','access.revoke','collection',array[]::text[],array[]::text[])")
            .bind(actor).bind(source).execute(&mut *tx).await.unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2")
            .bind(actor)
            .bind(source)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("user")
            .bind("access.grant")
            .bind("account-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("group")
            .bind("grant")
            .bind("group-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        sqlx::query(grant)
            .bind(actor)
            .bind(source)
            .bind("group")
            .bind("access.grant")
            .bind("destination-id")
            .execute(&mut *tx)
            .await
            .unwrap();
        let accepted = authorize(&mut tx, actor, &admission(&target, &references))
            .await
            .expect("exact target and references permit admission");
        let mut foreign = references.clone();
        foreign[1].reference.source_id = Uuid::new_v4();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &foreign)).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
        sqlx::query("delete from group_role_mapping where group_name=$1")
            .bind(&group)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            authorize(&mut tx, actor, &admission(&target, &references)).await.err(),
            Some(StatusCode::FORBIDDEN)
        );
        // Identity revalidation alone does not prove lawful ledger cleanup.
        assert!(validate_provider_receipt(&mut tx, &accepted).await.is_ok());
        let operation = provider.spec.managed_access_operation("group", "access.grant").unwrap();
        let receipt = ProviderReceipt {
            provider: provider_identity(&provider).unwrap(),
            admission: operation,
            admission_pin: action_pin(&mut tx, "access.grant", None).await.unwrap(),
            revoke_pin: action_pin(&mut tx, "access.revoke", None).await.unwrap(),
            target: target.clone(),
            references: vec![],
            readiness: DirectoryReadinessIdentity {
                source_id: source,
                state: DirectoryReadiness::Resolved,
            },
        };
        assert!(validate_provider_receipt(&mut tx, &receipt).await.is_ok());
        let mut changed = receipt.clone();
        changed.revoke_pin["content_digest"] = json!("sha256:changed");
        assert_eq!(
            validate_provider_receipt(&mut tx, &changed).await.err(),
            Some(StatusCode::CONFLICT)
        );
        let read_id = Uuid::new_v4();
        let request = json!({"kind":"get","ref":target});
        let result = json!({"ref":target,"attributes":{"id":"group-id"},"freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}});
        sqlx::query("insert into resource_read_request(id,source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result) values($1,$2,$3,$4,$5::jsonb,$6,$7,'succeeded',$8::jsonb)")
            .bind(read_id).bind(source).bind(provider.source_updated_at).bind(actor).bind(request.to_string()).bind(&kind).bind(&digest).bind(result.to_string()).execute(&mut *tx).await.unwrap();
        assert!(
            validate_live_observation(&mut tx, actor, &provider, read_id, &target).await.is_ok()
        );
        assert!(
            validate_live_observation(&mut tx, other, &provider, read_id, &target).await.is_err()
        );
        let wrong_ref = ResourceRef { external_id: "different-id".into(), ..target.clone() };
        assert!(
            validate_live_observation(&mut tx, actor, &provider, read_id, &wrong_ref)
                .await
                .is_err()
        );
        for (status, read_request, read_digest, read_result) in [
            ("succeeded", json!({"kind":"list","source_id":source,"resource_type":"group"}), digest.clone(), Some(json!({"items":[result.clone()],"freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}}).to_string())),
            ("queued", request.clone(), digest.clone(), None),
            ("succeeded", request.clone(), format!("sha256:{}", "b".repeat(64)), Some(result.to_string())),
        ] {
            let id = Uuid::new_v4();
            sqlx::query("insert into resource_read_request(id,source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result) values($1,$2,$3,$4,$5::jsonb,$6,$7,$8,$9::jsonb)")
                .bind(id).bind(source).bind(provider.source_updated_at).bind(actor).bind(read_request.to_string()).bind(&kind).bind(read_digest).bind(status).bind(read_result).execute(&mut *tx).await.unwrap();
            assert!(validate_live_observation(&mut tx, actor, &provider, id, &target).await.is_err(), "{status}");
        }
        tx.rollback().await.unwrap();
    }
}
