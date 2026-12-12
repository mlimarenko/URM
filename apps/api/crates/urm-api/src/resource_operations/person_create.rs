//! Resource admission for a persisted person-create request. Directory owns projection and settlement.

use super::*;
use crate::{
    resource_contract::{ResourceOperationIntent, ResourceTarget},
    secrets,
};

/// Obtained only from the persisted request under publication, source and request locks.
pub(crate) struct VerifiedPersonCreateOrigin {
    request_id: Uuid,
    source_id: Uuid,
    source_name: String,
    requester_id: Uuid,
    pub(crate) login: String,
    pub(crate) given_name: String,
    pub(crate) surname: String,
    pub(crate) mail: String,
    has_password: bool,
}

impl VerifiedPersonCreateOrigin {
    pub(crate) fn source_id(&self) -> Uuid {
        self.source_id
    }
    pub(crate) fn secret_ref(&self) -> Option<String> {
        self.has_password
            .then(|| format!("secret://{}", secrets::person_create_secret_name(self.request_id)))
    }
}

/// Call within the admission transaction. No caller-provided actor or source is accepted.
pub(crate) async fn lock_person_create_origin(
    tx: &mut Tx<'_>,
    request_id: Uuid,
) -> Result<VerifiedPersonCreateOrigin, ResourceOperationError> {
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|_| ResourceErrorCode::Unavailable)?;
    let source: Option<(Uuid, String)> = sqlx::query_as("select p.source_id,s.name from person_create_request p join source s on s.id=p.source_id where p.id=$1")
        .bind(request_id).fetch_optional(&mut **tx).await.map_err(db)?;
    let (source_id, source_name) = source.ok_or(ResourceErrorCode::NotFound)?;
    let provider = load_provider(tx, &source_name).await?;
    let row = sqlx::query("select source_id,requested_by_principal_id,state,login,given_name,surname,mail,password_ciphertext is not null as has_password from person_create_request where id=$1 for update")
        .bind(request_id).fetch_optional(&mut **tx).await.map_err(db)?
        .ok_or(ResourceErrorCode::NotFound)?;
    let requester_id: Option<Uuid> = row.get("requested_by_principal_id");
    if row.get::<Uuid, _>("source_id") != source_id
        || provider.source_id != source_id
        || row.get::<String, _>("state") != "pending"
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    Ok(VerifiedPersonCreateOrigin {
        request_id,
        source_id,
        source_name,
        requester_id: requester_id.ok_or(ResourceErrorCode::PermissionDenied)?,
        login: row.get("login"),
        given_name: row.get("given_name"),
        surname: row.get("surname"),
        mail: row.get("mail"),
        has_password: row.get("has_password"),
    })
}

/// Admit only the directory-owned typed projection of the verified request.
/// The caller must roll back the transaction on any error.
pub(crate) async fn admit_person_create(
    tx: &mut Tx<'_>,
    auth: &auth::AuthState,
    verified: VerifiedPersonCreateOrigin,
    intent: &ResourceOperationIntent,
) -> Result<OperationTicket, ResourceOperationError> {
    // Re-lock even if a caller accidentally carries the proof across transactions.
    let origin = lock_person_create_origin(tx, verified.request_id).await?;
    if origin.source_id != verified.source_id
        || origin.requester_id != verified.requester_id
        || origin.login != verified.login
        || origin.given_name != verified.given_name
        || origin.surname != verified.surname
        || origin.mail != verified.mail
        || origin.has_password != verified.has_password
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let ResourceTarget::Collection { r#ref } = &intent.target else {
        return Err(ResourceErrorCode::InvalidRequest.into());
    };
    if r#ref.source_id != origin.source_id
        || intent.required_guarantee != ResourceGuarantee::Create
        || intent.version.is_some()
    {
        return Err(ResourceErrorCode::InvalidRequest.into());
    }
    let expected_secret = origin.secret_ref();
    if match &expected_secret {
        Some(expected) => {
            intent.secret_refs.len() != 1
                || intent.secret_refs.values().any(|value| value != expected)
        }
        None => !intent.secret_refs.is_empty(),
    } {
        return Err(ResourceErrorCode::InvalidSecret.into());
    }
    let provider = load_provider(tx, &origin.source_name).await?;
    provider.spec.validate_intent(intent)?;
    let request = provider.spec.materialize_intent(intent, origin.source_id, None)?;
    current_authority(tx, auth, origin.requester_id, "people.create", true).await?;
    require_scope(tx, origin.requester_id, &request).await?;
    let serialized = serde_json::to_value(intent).map_err(db)?;
    let fingerprint: Vec<u8> =
        sqlx::query_scalar("select sha256(convert_to($1::jsonb::text,'UTF8'))")
            .bind(serialized)
            .fetch_one(&mut **tx)
            .await
            .map_err(db)?;
    if let Some(ticket) =
        resume_person_create(tx, auth, &origin, expected_secret.as_deref(), &fingerprint).await?
    {
        return Ok(ticket);
    }
    let secret = secrets::store_person_create_secret(tx, origin.request_id)
        .await
        .map_err(|_| ResourceErrorCode::InvalidSecret)?;
    if secret.as_ref().map(|name| format!("secret://{name}")) != expected_secret {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let caller = OperationCaller {
        principal_id: origin.requester_id,
        source_name: origin.source_name.clone(),
        idempotency_key: Some(format!("person-create:{}", origin.request_id)),
    };
    let command = ResourcePlanningCommand {
        source_name: origin.source_name.clone(),
        request,
        observation: ResourceObservation::ExistingTicket(None),
        operation_id: Some(Uuid::new_v4()),
        secret_origin: SecretReferenceOrigin::PersonCreateOrigin,
    };
    let planned = plan_operation(tx, auth, &caller, &command).await?.ticket;
    sqlx::query("insert into person_create_resource_origin(request_id,operation_id,source_id,requester_id,intent_fingerprint,secret_name) values($1,$2,$3,$4,$5,$6)")
        .bind(origin.request_id).bind(planned.id).bind(origin.source_id).bind(origin.requester_id)
        .bind(fingerprint).bind(secret).execute(&mut **tx).await.map_err(db)?;
    enqueue_with_person_origin(
        tx,
        auth,
        origin.requester_id,
        &origin.source_name,
        planned.id,
        Some(&origin),
    )
    .await?;
    let saved = owned_ticket_row(tx, origin.requester_id, &origin.source_name, planned.id).await?;
    Ok(ticket(&saved)?)
}

/// Continue the operation a previous attempt already recorded for this request.
/// `None` means this call records the first one.
async fn resume_person_create(
    tx: &mut Tx<'_>,
    auth: &auth::AuthState,
    origin: &VerifiedPersonCreateOrigin,
    expected_secret: Option<&str>,
    fingerprint: &[u8],
) -> Result<Option<OperationTicket>, ResourceOperationError> {
    let previous = sqlx::query("select operation_id,source_id,requester_id,intent_fingerprint,secret_name from person_create_resource_origin where request_id=$1 for update")
        .bind(origin.request_id).fetch_optional(&mut **tx).await.map_err(db)?;
    let Some(row) = previous else { return Ok(None) };
    if row.get::<Uuid, _>("source_id") != origin.source_id
        || row.get::<Uuid, _>("requester_id") != origin.requester_id
        || row.get::<Vec<u8>, _>("intent_fingerprint").as_slice() != fingerprint
        || row.get::<Option<String>, _>("secret_name")
            != expected_secret.map(|s| s.trim_start_matches("secret://").to_owned())
    {
        return Err(ResourceErrorCode::Conflict.into());
    }
    let query = format!(
        "select {TICKET_COLUMNS},requested_by_principal_id,source_updated_at,provider_package,provider_kind,content_digest,temporal_workflow_id,action_pin::text as action_pin,wrapper_pin::text as wrapper_pin from resource_operation where id=$1 for update"
    );
    let saved = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(row.get::<Uuid, _>("operation_id"))
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
    authorize_operation(tx, auth, &saved).await?;
    let operation_id: Uuid = row.get("operation_id");
    if matches!(saved.get::<String, _>("status").as_str(), "running" | "failed" | "unknown") {
        return Ok(Some(ticket(&saved)?));
    }
    if saved.get::<String, _>("status") == "succeeded" {
        return Ok(Some(person_create_receipt(tx, origin.request_id).await?.ticket));
    }
    enqueue_with_person_origin(
        tx,
        auth,
        origin.requester_id,
        &origin.source_name,
        operation_id,
        Some(origin),
    )
    .await?;
    let saved =
        owned_ticket_row(tx, origin.requester_id, &origin.source_name, operation_id).await?;
    Ok(Some(ticket(&saved)?))
}

/// Lock a person origin before locking its operation, if one exists.
pub(super) async fn lock_operation_origin(
    tx: &mut Tx<'_>,
    operation_id: Uuid,
) -> Result<Option<VerifiedPersonCreateOrigin>, ResourceOperationError> {
    let request: Option<Uuid> = sqlx::query_scalar("select p.request_id from person_create_resource_origin p join resource_operation o on o.id=p.operation_id where p.operation_id=$1 and o.status <> 'succeeded'")
        .bind(operation_id).fetch_optional(&mut **tx).await.map_err(db)?;
    match request {
        Some(id) => Ok(Some(lock_person_create_origin(tx, id).await?)),
        None => Ok(None),
    }
}

/// Business settlement consumes the canonical completion, never an inferred resource identity.
#[derive(Debug, Serialize)]
pub(crate) struct PersonCreateOperationReceipt {
    pub(crate) ticket: OperationTicket,
    pub(crate) completion: Option<internal::ResourceOperationCompletion>,
}

/// Read persisted progress or completion without reauthorizing an already completed effect.
pub(crate) async fn person_create_receipt(
    tx: &mut Tx<'_>,
    request_id: Uuid,
) -> Result<PersonCreateOperationReceipt, ResourceOperationError> {
    let query = format!(
        "select {TICKET_COLUMNS},lease_id,resource_spec::text as spec from resource_operation where id=(select operation_id from person_create_resource_origin where request_id=$1)"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(query))
        .bind(request_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?
        .ok_or(ResourceErrorCode::NotFound)?;
    let ticket = ticket(&row)?;
    let completion = match (ticket.status.clone(), row.get::<Option<Uuid>, _>("lease_id")) {
        (
            OperationStatus::Succeeded | OperationStatus::Failed | OperationStatus::Unknown,
            Some(lease),
        ) => Some(internal::completion_from_row(ticket.id, lease, &row)?),
        (OperationStatus::Succeeded | OperationStatus::Unknown, None) => {
            return Err(ResourceErrorCode::Conflict.into());
        }
        (OperationStatus::Planned | OperationStatus::Queued | OperationStatus::Running, _)
        | (OperationStatus::Failed, None) => None,
    };
    Ok(PersonCreateOperationReceipt { ticket, completion })
}

/// A person-origin operation may only be enqueued through its request-owned adapter.
/// Call after the request lock and before taking the operation lock.
pub(crate) async fn check_person_execution_origin(
    tx: &mut Tx<'_>,
    operation_id: Uuid,
    origin: Option<&VerifiedPersonCreateOrigin>,
) -> Result<(), ResourceOperationError> {
    let owner: Option<Uuid> = sqlx::query_scalar(
        "select request_id from person_create_resource_origin where operation_id=$1",
    )
    .bind(operation_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    if owner.is_some() && owner != origin.map(|proof| proof.request_id) {
        return Err(ResourceErrorCode::Conflict.into());
    }
    Ok(())
}

/// Recheck the requester's current authority before an effect or provider claim.
/// The caller already holds the request lock, before the operation lock.
pub(crate) async fn authorize_person_effect(
    tx: &mut Tx<'_>,
    auth: &auth::AuthState,
    operation_id: Uuid,
) -> Result<(), ResourceOperationError> {
    let row = sqlx::query("select p.requested_by_principal_id,p.state from person_create_resource_origin x join person_create_request p on p.id=x.request_id where x.operation_id=$1")
        .bind(operation_id).fetch_optional(&mut **tx).await.map_err(db)?;
    if let Some(row) = row {
        let actor: Option<Uuid> = row.get("requested_by_principal_id");
        if row.get::<String, _>("state") != "pending" {
            return Err(ResourceErrorCode::Conflict.into());
        }
        current_authority(
            tx,
            auth,
            actor.ok_or(ResourceErrorCode::PermissionDenied)?,
            "people.create",
            true,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_contract::ResourceOperationIntent;
    use serde_json::json;
    use sqlx::PgPool;

    struct Fixture {
        pool: PgPool,
        source: Uuid,
        source_name: String,
        actor: Uuid,
        request: Uuid,
    }

    async fn fixture(password: bool) -> Fixture {
        let url = std::env::var("URM_API_DATABASE_URL").expect("test database required");
        let pool = crate::connect(&url).await.expect("migrations apply");
        let unique = Uuid::new_v4().simple().to_string();
        let actor = Uuid::new_v4();
        let source = Uuid::new_v4();
        let request = Uuid::new_v4();
        let group = format!("person-origin-{unique}");
        let source_name = format!("person-source-{unique}");
        let kind = format!("fixture.person_{unique}");
        let package = format!("fixture-person-{unique}");
        let action = format!("fixture.create_{unique}");
        let digest = format!("sha256:{}", "a".repeat(64));
        sqlx::query("insert into principal(id,subject,display_name,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values($1,$2,'fixture','http://oidc.invalid',array[$2],1,now(),1)")
            .bind(actor).bind(&group).execute(&pool).await.unwrap();
        sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name='urm-admin'")
            .bind(&group).execute(&pool).await.unwrap();
        let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id",
            "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
                {"name":"name","title":"Name","value_type":"string","mutable":true,"mutation_class":"ordinary"},
                {"name":"password","title":"Password","value_type":"string","mutable":true,"mutation_class":"protected","visibility":"secret"}],
            "operations":[{"name":"create","action":action,"permission":"sources.manage","target":"collection","effect":"create","idempotency":"safe","guarantee":"create","attributes":["name","password"]}]}]});
        sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}',$3,$4)")
            .bind(&package).bind(&kind).bind(&digest).bind(spec).execute(&pool).await.unwrap();
        sqlx::query("insert into plugin_manifest(package,kind,name,inputs_schema,outputs_schema,content_digest) values($1,'action',$2,$3,'{}',$4)")
            .bind(&package).bind(&action).bind(json!({"x-urm-resource-action":true})).bind(&digest).execute(&pool).await.unwrap();
        let wrappers: i64 = sqlx::query_scalar(
            "select count(*) from plugin_manifest where kind='action' and name='resource.execute'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if wrappers == 0 {
            sqlx::query("insert into plugin_manifest(package,kind,name,inputs_schema,outputs_schema,content_digest) values('person-origin-wrapper','action','resource.execute','{}','{}',$1)")
                .bind(&digest).execute(&pool).await.unwrap();
        } else {
            assert_eq!(wrappers, 1);
        }
        sqlx::query(
            "insert into source(id,name,kind,config) values($1,$2,$3,'{\"allow_writes\":true}')",
        )
        .bind(source)
        .bind(&source_name)
        .bind(&kind)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','create','collection','{}',array['name','password'])")
            .bind(actor).bind(source).execute(&pool).await.unwrap();
        let ciphertext = password.then(|| vec![1_u8; 32]);
        let nonce = password.then(|| vec![2_u8; 12]);
        let version = password.then_some(1_i32);
        sqlx::query("insert into person_create_request(id,source_id,login,given_name,surname,mail,requested_by_principal_id,password_ciphertext,password_nonce,password_key_version) values($1,$2,$3,'Given','Surname','fixture@example.invalid',$4,$5,$6,$7)")
            .bind(request).bind(source).bind(format!("login-{unique}")).bind(actor)
            .bind(ciphertext).bind(nonce).bind(version).execute(&pool).await.unwrap();
        Fixture { pool, source, source_name, actor, request }
    }

    fn intent(fixture: &Fixture, secret: Option<String>, name: &str) -> ResourceOperationIntent {
        let refs = secret.map_or_else(|| json!({}), |value| json!({"password":value}));
        serde_json::from_value(json!({"target":{"kind":"collection","ref":{"source_id":fixture.source,"resource_type":"user"}},
            "operation":"create","required_guarantee":"create","values":{"name":{"kind":"string","value":name}},"secret_refs":refs})).unwrap()
    }

    async fn admit(
        fixture: &Fixture,
        name: &str,
    ) -> Result<OperationTicket, ResourceOperationError> {
        let mut tx = fixture.pool.begin().await.map_err(db)?;
        let origin = lock_person_create_origin(&mut tx, fixture.request).await?;
        let input = intent(fixture, origin.secret_ref(), name);
        let ticket = admit_person_create(&mut tx, &auth::AuthState::stub(), origin, &input).await?;
        tx.commit().await.map_err(db)?;
        Ok(ticket)
    }

    #[tokio::test]
    async fn trusted_admission_replays_same_operation_and_secret_and_rejects_changed_intent() {
        let f = fixture(true).await;
        let first = admit(&f, "first").await.unwrap();
        let second = admit(&f, "first").await.unwrap();
        assert_eq!(first.id, second.id);
        let mut tx = f.pool.begin().await.unwrap();
        let direct =
            enqueue_owned(&mut tx, &auth::AuthState::stub(), f.actor, &f.source_name, first.id)
                .await;
        assert!(matches!(direct.unwrap_err().code, ResourceErrorCode::Conflict));
        tx.rollback().await.unwrap();
        assert!(matches!(
            admit(&f, "changed").await.unwrap_err().code,
            ResourceErrorCode::Conflict
        ));
        let counts: (i64, i64, i64) = sqlx::query_as("select (select count(*) from person_create_resource_origin where request_id=$1),(select count(*) from secret where person_create_owner_request_id=$1),(select count(*) from resource_operation o join person_create_resource_origin p on p.operation_id=o.id where p.request_id=$1 and o.status='queued' and o.lease_id is null)")
            .bind(f.request).fetch_one(&f.pool).await.unwrap();
        assert_eq!(counts, (1, 1, 1));
        let stable: bool = sqlx::query_scalar("select exists(select 1 from person_create_resource_origin p join resource_operation o on o.id=p.operation_id join secret s on s.name=p.secret_name where p.request_id=$1 and s.person_create_owner_request_id=p.request_id and o.request->'values'->>'password'='secret://' || s.name)")
            .bind(f.request).fetch_one(&f.pool).await.unwrap();
        assert!(stable);
    }

    #[tokio::test]
    async fn completion_survives_revocation_and_secret_release_requires_settlement() {
        let f = fixture(true).await;
        let operation = admit(&f, "Created").await.unwrap();
        let lease = Uuid::new_v4();
        let created_id = Uuid::new_v4().to_string();
        sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes' where id=$1")
            .bind(operation.id).bind(lease).execute(&f.pool).await.unwrap();
        let result = json!({"status":"applied","resource":{
            "ref":{"source_id":f.source,"resource_type":"user","external_id":created_id},
            "attributes":{"id":created_id,"name":"Created"},
            "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}
        },"changed_attributes":["name"]});
        sqlx::query("update resource_operation set status='succeeded',result=$2,completed_at=clock_timestamp() where id=$1")
            .bind(operation.id).bind(result).execute(&f.pool).await.unwrap();
        sqlx::query("delete from group_role_mapping where group_name=(select subject from principal where id=$1)")
            .bind(f.actor).execute(&f.pool).await.unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        assert!(
            current_authority(&mut tx, &auth::AuthState::stub(), f.actor, "people.create", true)
                .await
                .is_err()
        );
        let receipt = person_create_receipt(&mut tx, f.request).await.unwrap();
        assert_eq!(receipt.ticket.id, operation.id);
        let completion = receipt.completion.expect("saved completion");
        assert!(matches!(completion.status, internal::CompletionStatus::Succeeded));
        assert_eq!(completion.operation_id, operation.id);
        assert_eq!(completion.lease_id, lease);
        let reference = completion.r#ref.expect("canonical successful creation ref");
        assert_eq!(reference.source_id, f.source);
        assert_eq!(reference.resource_type, "user");
        assert_eq!(reference.external_id, created_id);
        assert!(secrets::release_person_create_secret(&mut tx, f.request).await.is_err());
        tx.rollback().await.unwrap();

        // Directory owns this business transition; the resource owner only releases its payload.
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::query("update person_create_request set state='created',password_ciphertext=null,password_nonce=null,password_key_version=null where id=$1")
            .bind(f.request).execute(&mut *tx).await.unwrap();
        secrets::release_person_create_secret(&mut tx, f.request).await.unwrap();
        secrets::release_person_create_secret(&mut tx, f.request).await.unwrap();
        let retained: (i64, bool) = sqlx::query_as("select count(*),bool_and(ciphertext is null and nonce is null and key_version is null) from secret where person_create_owner_request_id=$1")
            .bind(f.request).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(retained, (1, true));
        let receipt = person_create_receipt(&mut tx, f.request).await.unwrap();
        assert_eq!(receipt.completion.unwrap().r#ref.unwrap().external_id, created_id);
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn unknown_person_completion_keeps_identity_and_never_becomes_a_creation_receipt() {
        let f = fixture(false).await;
        let operation = admit(&f, "Uncertain").await.unwrap();
        let lease = Uuid::new_v4();
        sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes' where id=$1")
            .bind(operation.id).bind(lease).execute(&f.pool).await.unwrap();
        sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}',completed_at=clock_timestamp() where id=$1")
            .bind(operation.id).execute(&f.pool).await.unwrap();
        let repeated = admit(&f, "Uncertain").await.unwrap();
        assert_eq!(repeated.id, operation.id);
        assert_eq!(repeated.status, OperationStatus::Unknown);
        let mut tx = f.pool.begin().await.unwrap();
        let receipt = person_create_receipt(&mut tx, f.request).await.unwrap();
        let completion = receipt.completion.expect("persisted unknown receipt");
        assert!(matches!(completion.status, internal::CompletionStatus::Unknown));
        assert_eq!(completion.lease_id, lease);
        assert!(completion.r#ref.is_none());
        assert!(completion.result.is_none());
        assert!(secrets::release_person_create_secret(&mut tx, f.request).await.is_err());
        let count: i64 = sqlx::query_scalar(
            "select count(*) from resource_operation where requested_by_principal_id=$1",
        )
        .bind(f.actor)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(count, 1);
        tx.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn revoked_or_missing_requester_cannot_admit_an_effect() {
        let revoked = fixture(false).await;
        sqlx::query("update principal set oidc_groups='{}' where id=$1")
            .bind(revoked.actor)
            .execute(&revoked.pool)
            .await
            .unwrap();
        assert!(matches!(
            admit(&revoked, "first").await.unwrap_err().code,
            ResourceErrorCode::PermissionDenied
        ));
        let missing = fixture(false).await;
        sqlx::query("update person_create_request set requested_by_principal_id=null where id=$1")
            .bind(missing.request)
            .execute(&missing.pool)
            .await
            .unwrap();
        assert!(matches!(
            admit(&missing, "first").await.unwrap_err().code,
            ResourceErrorCode::PermissionDenied
        ));
        for f in [&revoked, &missing] {
            let count: i64 = sqlx::query_scalar(
                "select count(*) from person_create_resource_origin where request_id=$1",
            )
            .bind(f.request)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert_eq!(count, 0);
        }
    }

    #[tokio::test]
    async fn ordinary_execute_replay_returns_terminal_state_without_requeue() {
        let f = fixture(false).await;
        let mut tx = f.pool.begin().await.unwrap();
        let provider = load_provider(&mut tx, &f.source_name).await.unwrap();
        let request =
            provider.spec.materialize_intent(&intent(&f, None, "first"), f.source, None).unwrap();
        let caller = OperationCaller {
            principal_id: f.actor,
            source_name: f.source_name.clone(),
            idempotency_key: Some(format!("ordinary-{}", f.request)),
        };
        let command = ResourcePlanningCommand {
            operation_id: None,
            source_name: f.source_name.clone(),
            request,
            observation: ResourceObservation::ExistingTicket(None),
            secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
        };
        let id = plan_operation(&mut tx, &auth::AuthState::stub(), &caller, &command)
            .await
            .unwrap()
            .ticket
            .id;
        enqueue_owned(&mut tx, &auth::AuthState::stub(), f.actor, &f.source_name, id)
            .await
            .unwrap();
        enqueue_owned(&mut tx, &auth::AuthState::stub(), f.actor, &f.source_name, id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        sqlx::query("update resource_operation set status='failed',error='{\"code\":\"conflict\"}',completed_at=clock_timestamp() where id=$1")
            .bind(id).execute(&f.pool).await.unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        let replay = enqueue_owned(&mut tx, &auth::AuthState::stub(), f.actor, &f.source_name, id)
            .await
            .unwrap();
        assert!(matches!(replay.status, OperationStatus::Failed));
        tx.commit().await.unwrap();
        let (status, lease): (String, Option<Uuid>) =
            sqlx::query_as("select status,lease_id from resource_operation where id=$1")
                .bind(id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(status, "failed");
        assert!(lease.is_none());
    }

    #[tokio::test]
    async fn batch_retry_cannot_replace_a_failed_person_origin_with_a_generic_plan() {
        let f = fixture(false).await;
        let person = admit(&f, "first").await.unwrap();
        sqlx::query("update resource_operation set status='failed',error='{\"code\":\"conflict\"}',completed_at=clock_timestamp() where id=$1")
            .bind(person.id).execute(&f.pool).await.unwrap();
        let replay = admit(&f, "first").await.unwrap();
        assert_eq!(replay.id, person.id);
        assert!(matches!(replay.status, OperationStatus::Failed));
        let mut tx = f.pool.begin().await.unwrap();
        let provider = load_provider(&mut tx, &f.source_name).await.unwrap();
        let request =
            provider.spec.materialize_intent(&intent(&f, None, "first"), f.source, None).unwrap();
        let caller = OperationCaller {
            principal_id: f.actor,
            source_name: f.source_name.clone(),
            idempotency_key: Some(format!("replacement-{}", f.request)),
        };
        let command = ResourcePlanningCommand {
            operation_id: None,
            source_name: f.source_name.clone(),
            request,
            observation: ResourceObservation::ExistingTicket(None),
            secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
        };
        let replacement = plan_operation(&mut tx, &auth::AuthState::stub(), &caller, &command)
            .await
            .unwrap()
            .ticket
            .id;
        tx.commit().await.unwrap();
        let mut tx = f.pool.begin().await.unwrap();
        let result = validate_retry_replacement(
            &mut tx,
            &auth::AuthState::stub(),
            f.actor,
            &f.source_name,
            person.id,
            replacement,
        )
        .await;
        assert!(matches!(result.unwrap_err().code, ResourceErrorCode::Conflict));
        tx.rollback().await.unwrap();
        let (state, leases): (String, i64) = sqlx::query_as("select status,(select count(*) from resource_operation where id=$1 and lease_id is not null) from resource_operation where id=$1")
            .bind(person.id).fetch_one(&f.pool).await.unwrap();
        assert_eq!((state.as_str(), leases), ("failed", 0));
    }

    #[tokio::test]
    async fn batch_retry_rejects_person_origin_on_either_side_before_admission() {
        // Stage the atomic plan/origin boundary before enqueue: this is the only
        // point at which a valid person-origin operation is still planned.
        let f = fixture(false).await;
        let mut tx = f.pool.begin().await.unwrap();
        let _origin = lock_person_create_origin(&mut tx, f.request).await.unwrap();
        let provider = load_provider(&mut tx, &f.source_name).await.unwrap();
        let request =
            provider.spec.materialize_intent(&intent(&f, None, "first"), f.source, None).unwrap();
        let first_caller = OperationCaller {
            principal_id: f.actor,
            source_name: f.source_name.clone(),
            idempotency_key: Some(format!("staged-person-{}", f.request)),
        };
        let command = ResourcePlanningCommand {
            operation_id: None,
            source_name: f.source_name.clone(),
            request: request.clone(),
            observation: ResourceObservation::ExistingTicket(None),
            secret_origin: SecretReferenceOrigin::Caller { run_form_request_id: None },
        };
        let person = plan_operation(&mut tx, &auth::AuthState::stub(), &first_caller, &command)
            .await
            .unwrap()
            .ticket
            .id;
        let second_caller = OperationCaller {
            principal_id: f.actor,
            source_name: f.source_name.clone(),
            idempotency_key: Some(format!("staged-generic-{}", f.request)),
        };
        let other = plan_operation(&mut tx, &auth::AuthState::stub(), &second_caller, &command)
            .await
            .unwrap()
            .ticket
            .id;
        // The same authorized plans are retry-compatible before origin binding.
        for (previous, replacement) in [(person, other), (other, person)] {
            validate_retry_replacement(
                &mut tx,
                &auth::AuthState::stub(),
                f.actor,
                &f.source_name,
                previous,
                replacement,
            )
            .await
            .expect("fixture must reach the origin guard rather than fail authorization");
        }
        sqlx::query("insert into person_create_resource_origin(request_id,operation_id,source_id,requester_id,intent_fingerprint) values($1,$2,$3,$4,$5)")
            .bind(f.request).bind(person).bind(f.source).bind(f.actor).bind(vec![3_u8; 32]).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        for (previous, replacement) in [(person, other), (other, person)] {
            let mut tx = f.pool.begin().await.unwrap();
            let result = validate_retry_replacement(
                &mut tx,
                &auth::AuthState::stub(),
                f.actor,
                &f.source_name,
                previous,
                replacement,
            )
            .await;
            assert!(matches!(result.unwrap_err().code, ResourceErrorCode::Conflict));
            tx.rollback().await.unwrap();
        }
        let (batch, item, attempt, round) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = f.pool.begin().await.unwrap();
        crate::execution_manifest::lock_publication(&mut tx).await.unwrap();
        lock_source_provider_by_name(&mut tx, &f.source_name).await.unwrap();
        sqlx::query("insert into resource_batch(id,principal_id,source_id,idempotency_key,input_fingerprint,concurrency) values($1,$2,$3,$4,$5,1)")
            .bind(batch).bind(f.actor).bind(f.source).bind(format!("batch-{}", f.request)).bind(vec![7_u8; 32]).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into resource_batch_item(id,batch_id,ordinal,selection_fingerprint,target_kind,resource_type,operation) values($1,$2,0,$3,'collection','user','create')")
            .bind(item).bind(batch).bind(vec![8_u8; 32]).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into resource_batch_attempt(id,batch_id,item_id,ordinal,operation_id) values($1,$2,$3,0,$4)")
            .bind(attempt).bind(batch).bind(item).bind(person).execute(&mut *tx).await.unwrap();
        sqlx::query("insert into resource_batch_round(id,batch_id,ordinal) values($1,$2,0)")
            .bind(round)
            .bind(batch)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("insert into resource_batch_round_member(batch_id,round_id,item_id,attempt_id) values($1,$2,$3,$4)")
            .bind(batch).bind(round).bind(item).bind(attempt).execute(&mut *tx).await.unwrap();
        sqlx::query("update resource_batch_round set state='confirmed',confirmed_at=clock_timestamp() where id=$1")
            .bind(round).execute(&mut *tx).await.unwrap();
        crate::resource_batches::runtime::admit_locked(&mut tx, &auth::AuthState::stub(), batch)
            .await
            .unwrap();
        let denial: (String, Option<String>) = sqlx::query_as("select admission,denial_code from resource_batch_round_member where round_id=$1 and attempt_id=$2")
            .bind(round).bind(attempt).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(denial, ("denied".to_owned(), Some("conflict".to_owned())));
        tx.commit().await.unwrap();
        let states: Vec<(String, Option<Uuid>)> = sqlx::query_as(
            "select status,lease_id from resource_operation where id=any($1) order by id",
        )
        .bind(vec![person, other])
        .fetch_all(&f.pool)
        .await
        .unwrap();
        assert_eq!(states.len(), 2);
        assert!(states.iter().all(|(status, lease)| status == "planned" && lease.is_none()));
    }
}
