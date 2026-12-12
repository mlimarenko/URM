//! `/api/secrets` CRUD: AES-GCM-encrypted values behind
//! `rbac::Guard<SecretsManage>` (`secrets.manage` in
//! `migrations/0001_init.sql`'s `permission` catalog).
//!
//! A value is accepted only on `POST`; no response — `POST`, `GET`, or a
//! future read — ever carries `ciphertext` or a decrypted value. Every write
//! leaves one `audit_event` row naming the secret by `name`, never by value.
//!
//! [`store_secret`] seals payload values inside the owning transaction.
//! Payload rows are not credentials and never appear in public CRUD.

use std::{collections::BTreeSet, fmt};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    crypto::{self, CryptoError},
    rbac::{Guard, SecretsManage},
    resource_contract::{ResourceOperationRequest, ResourceTarget},
};

/// Only configuration credentials can be selected by another source or process.
pub(crate) const CREDENTIAL_NAMES_QUERY: &str = "select name from secret where payload_owner_request_id is null and person_create_owner_request_id is null";

/// The one way a request value or a source configuration names a stored
/// credential.
pub(crate) const SECRET_SCHEME: &str = "secret://";

/// The pinned provider configuration field format that names a stored
/// credential.
const SECRET_CONFIG_FORMAT: &str = "urm-secret-ref";

/// Every credential name the accepted descriptor declares as a secret channel
/// of this request and the request actually selects.
///
/// The descriptor is the authority: only `operation.secret_attributes` and the
/// `operation.attributes` whose declaration has `visibility: secret` may name a
/// credential, and only through a `<scheme><non-blank name>` value. Any other
/// text — including a public attribute that happens to contain the scheme — is
/// a literal and grants nothing.
pub(crate) fn declared_request_secrets(
    spec: &serde_json::Value,
    request: &ResourceOperationRequest,
) -> BTreeSet<String> {
    let resource_type = match &request.target {
        ResourceTarget::Object { r#ref } => r#ref.resource_type.as_str(),
        ResourceTarget::Collection { r#ref } => r#ref.resource_type.as_str(),
    };
    let channels = declared_secret_channels(spec, resource_type, &request.operation);
    request
        .values
        .iter()
        .filter(|(name, _)| channels.contains(name.as_str()))
        .filter_map(|(_, value)| value.as_str())
        .filter_map(|text| text.strip_prefix(SECRET_SCHEME))
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn declared_secret_channels(
    spec: &serde_json::Value,
    resource_type: &str,
    operation: &str,
) -> BTreeSet<String> {
    let Some(resource) =
        spec.get("types").and_then(serde_json::Value::as_array).and_then(|types| {
            types.iter().find(|item| {
                item.get("name").and_then(serde_json::Value::as_str) == Some(resource_type)
            })
        })
    else {
        return BTreeSet::new();
    };
    let Some(descriptor) =
        resource.get("operations").and_then(serde_json::Value::as_array).and_then(|operations| {
            operations.iter().find(|item| {
                item.get("name").and_then(serde_json::Value::as_str) == Some(operation)
            })
        })
    else {
        return BTreeSet::new();
    };
    let declared = |field: &str| -> Vec<&str> {
        descriptor
            .get(field)
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect()
    };
    let attributes = resource.get("attributes").and_then(serde_json::Value::as_array);
    let is_secret_attribute = |name: &str| {
        attributes.is_some_and(|attributes| {
            attributes.iter().any(|attribute| {
                attribute.get("name").and_then(serde_json::Value::as_str) == Some(name)
                    && attribute.get("visibility").and_then(serde_json::Value::as_str)
                        == Some("secret")
            })
        })
    };
    let mut channels: BTreeSet<String> =
        declared("secret_attributes").into_iter().map(str::to_owned).collect();
    channels.extend(
        declared("attributes")
            .into_iter()
            .filter(|name| is_secret_attribute(name))
            .map(str::to_owned),
    );
    channels
}

/// Every credential name the pinned provider configuration schema declares.
///
/// Only a field carrying `"format": "urm-secret-ref"` names a credential, and
/// only through the value configured at that field. Nested object properties
/// are followed the same way, so a plain note field in the same object cannot
/// name one.
pub(crate) fn declared_config_secrets(
    schema: &serde_json::Value,
    config: &serde_json::Value,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    collect_config_secrets(schema, config, &mut names);
    names
}

fn collect_config_secrets(
    schema: &serde_json::Value,
    config: &serde_json::Value,
    names: &mut BTreeSet<String>,
) {
    if schema.get("format").and_then(serde_json::Value::as_str) == Some(SECRET_CONFIG_FORMAT) {
        // The source-config contract is the raw secret name: the guarded source
        // validator accepts a value only when it names an existing credential.
        // A `secret://` string here is just a name that no secret carries.
        if let Some(name) = config.as_str().map(str::trim).filter(|name| !name.is_empty()) {
            names.insert(name.to_owned());
        }
        return;
    }
    let (Some(properties), Some(values)) =
        (schema.get("properties").and_then(serde_json::Value::as_object), config.as_object())
    else {
        return;
    };
    for (name, field) in properties {
        if let Some(value) = values.get(name) {
            collect_config_secrets(field, value, names);
        }
    }
}

/// Credential names the accepted run input snapshot binds to its
/// schema-declared secret form fields.
///
/// The proof is the frozen manifest plus the frozen variables saved with the
/// accepted run; the current schedule row is never consulted, and no name
/// prefix is trusted.
pub(crate) fn snapshot_secret_references(
    variables: &serde_json::Value,
    manifest: &serde_json::Value,
) -> BTreeSet<String> {
    let Ok(schema) = crate::execution_manifest::launch_form(manifest) else {
        return BTreeSet::new();
    };
    crate::form_schema::secret_fields(schema)
        .into_iter()
        .filter_map(|field| {
            variables
                .get(field.as_str())
                .and_then(serde_json::Value::as_str)
                .and_then(|text| text.strip_prefix(SECRET_SCHEME))
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
}

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/secrets", get(list_secrets).post(create_secret))
        .route("/api/secrets/{name}", axum::routing::delete(delete_secret))
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SecretSummary {
    name: String,
    key_version: i32,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct CreateSecretInput {
    name: String,
    value: String,
}

/// Hand-written so a stray `{:?}` (e.g. added during future troubleshooting)
/// can never print the plaintext `value` — same precaution as
/// `crypto::MasterKeyring`'s and `AuthConfig`'s redacted `Debug` impls.
impl fmt::Debug for CreateSecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateSecretInput")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

#[utoipa::path(
    get,
    path = "/api/secrets",
    tag = "secrets",
    security(("session" = [])),
    responses(
        (status = 200, body = [SecretSummary]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_secrets(
    State(state): State<AppState>,
    _guard: Guard<SecretsManage>,
) -> Result<Json<Vec<SecretSummary>>, SecretsError> {
    let rows = sqlx::query("select name, key_version, created_at from secret where payload_owner_request_id is null and person_create_owner_request_id is null order by name")
        .fetch_all(&state.pool)
        .await
        .map_err(|error| SecretsError::Database(error.to_string()))?;
    let secrets = rows
        .into_iter()
        .map(|row| SecretSummary {
            name: row.get("name"),
            key_version: row.get("key_version"),
            created_at: row.get("created_at"),
        })
        .collect();
    Ok(Json(secrets))
}

#[utoipa::path(
    post,
    path = "/api/secrets",
    tag = "secrets",
    security(("session" = [])),
    request_body = CreateSecretInput,
    responses(
        (status = 201, body = SecretSummary),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_secret(
    State(state): State<AppState>,
    guard: Guard<SecretsManage>,
    Json(input): Json<CreateSecretInput>,
) -> Result<(StatusCode, Json<SecretSummary>), SecretsError> {
    if input.name.trim().is_empty() {
        return Err(SecretsError::InvalidInput("name must not be blank".to_owned()));
    }
    if input.value.is_empty() {
        return Err(SecretsError::InvalidInput("value must not be blank".to_owned()));
    }

    let encrypted = state.keyring.encrypt(input.value.as_bytes()).map_err(SecretsError::Crypto)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| SecretsError::Database(error.to_string()))?;

    let row = sqlx::query(
        "insert into secret (name, ciphertext, nonce, key_version) values ($1, $2, $3, $4) \
         returning name, key_version, created_at",
    )
    .bind(&input.name)
    .bind(&encrypted.ciphertext)
    .bind(&encrypted.nonce)
    .bind(encrypted.key_version)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            SecretsError::AlreadyExists
        } else {
            SecretsError::Database(error.to_string())
        }
    })?;

    insert_audit_event(&mut tx, guard.principal_id, "secret.create", &input.name).await?;
    tx.commit().await.map_err(|error| SecretsError::Database(error.to_string()))?;

    Ok((
        StatusCode::CREATED,
        Json(SecretSummary {
            name: row.get("name"),
            key_version: row.get("key_version"),
            created_at: row.get("created_at"),
        }),
    ))
}

/// Seals one value in the caller's transaction. A retry preserves the first
/// value for the same explicit request owner; no name can adopt a credential
/// or another request's payload. Unowned schedule configuration is insert-only.
pub(crate) async fn store_secret(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    keyring: &crypto::MasterKeyring,
    name: &str,
    value: &str,
    owner: Option<sqlx::types::Uuid>,
) -> Result<(), SecretsError> {
    if let Some(owner) = owner {
        let removed: bool = sqlx::query_scalar("select exists(select 1 from run r join run_payload_cleanup c on c.run_id=r.id where r.template_run_request_id=$1 and c.payload_at is not null)")
            .bind(owner).fetch_one(&mut **tx).await.map_err(|error| SecretsError::Database(error.to_string()))?;
        if removed {
            return Err(SecretsError::PayloadRemoved);
        }
    }
    let encrypted = keyring.encrypt(value.as_bytes()).map_err(SecretsError::Crypto)?;
    let inserted = sqlx::query(
        "insert into secret (name, ciphertext, nonce, key_version, payload_owner_request_id) values ($1, $2, $3, $4, $5) \
         on conflict (name) do nothing",
    )
    .bind(name)
    .bind(&encrypted.ciphertext)
    .bind(&encrypted.nonce)
    .bind(encrypted.key_version)
    .bind(owner)
    .execute(&mut **tx)
    .await
    .map_err(|error| SecretsError::Database(error.to_string()))?;
    if inserted.rows_affected() == 0 {
        let existing: Option<sqlx::types::Uuid> = sqlx::query_scalar(
            "select payload_owner_request_id from secret where name=$1 for update",
        )
        .bind(name)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| SecretsError::Database(error.to_string()))?;
        if owner.is_none() || existing != owner {
            return Err(SecretsError::AlreadyExists);
        }
    }
    Ok(())
}

/// Transport name for the single encrypted password owned by a person request.
pub(crate) fn person_create_secret_name(request_id: sqlx::types::Uuid) -> String {
    format!("person-create-{request_id}")
}

/// Copy the existing encrypted triple while the caller holds the person request lock.
/// The name cannot adopt a credential, template payload, or a different ciphertext.
pub(crate) async fn store_person_create_secret(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
) -> Result<Option<String>, SecretsError> {
    let name = person_create_secret_name(request_id);
    let row = sqlx::query("select password_ciphertext,password_nonce,password_key_version from person_create_request where id=$1")
        .bind(request_id).fetch_optional(&mut **tx).await.map_err(|error| SecretsError::Database(error.to_string()))?
        .ok_or(SecretsError::NotFound)?;
    let ciphertext: Option<Vec<u8>> = row.get("password_ciphertext");
    let nonce: Option<Vec<u8>> = row.get("password_nonce");
    let version: Option<i32> = row.get("password_key_version");
    let (ciphertext, nonce, version) = match (ciphertext, nonce, version) {
        (None, None, None) => return Ok(None),
        (Some(ciphertext), Some(nonce), Some(version)) => (ciphertext, nonce, version),
        _ => return Err(SecretsError::InvalidInput("incomplete person secret".to_owned())),
    };
    let inserted = sqlx::query("insert into secret(name,ciphertext,nonce,key_version,person_create_owner_request_id) values($1,$2,$3,$4,$5) on conflict do nothing")
        .bind(&name).bind(&ciphertext).bind(&nonce).bind(version).bind(request_id)
        .execute(&mut **tx).await.map_err(|error| SecretsError::Database(error.to_string()))?;
    if inserted.rows_affected() == 0 {
        let same: bool = sqlx::query_scalar("select exists(select 1 from secret where name=$1 and person_create_owner_request_id=$2 and ciphertext=$3 and nonce=$4 and key_version=$5)")
            .bind(&name).bind(request_id).bind(&ciphertext).bind(&nonce).bind(version)
            .fetch_one(&mut **tx).await.map_err(|error| SecretsError::Database(error.to_string()))?;
        if !same {
            return Err(SecretsError::AlreadyExists);
        }
    }
    Ok(Some(name))
}

/// Clear only the encrypted payload after directory has persisted a matching terminal settlement.
pub(crate) async fn release_person_create_secret(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
) -> Result<(), SecretsError> {
    let settled: Option<sqlx::types::Uuid> = sqlx::query_scalar(
        "select p.id from person_create_request p \
         join person_create_resource_origin x on x.request_id=p.id \
         join resource_operation o on o.id=x.operation_id \
         where p.id=$1 and p.password_ciphertext is null and p.password_nonce is null \
           and p.password_key_version is null \
           and ((p.state='created' and o.status='succeeded') \
                or (p.state='failed' and o.status='failed')) for update of p",
    )
    .bind(request_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| SecretsError::Database(error.to_string()))?;
    if settled.is_none() {
        return Err(SecretsError::InvalidInput("person create secret is retained".to_owned()));
    }
    sqlx::query(
        "update secret set ciphertext=null,nonce=null,key_version=null \
         where person_create_owner_request_id=$1 and ciphertext is not null",
    )
    .bind(request_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| SecretsError::Database(error.to_string()))?;
    Ok(())
}

/// Resolve one secret for an operation the worker holds a live lease on.
///
/// The name is accepted only when the operation row is `running` with this
/// lease, its run is running and not cancel-requested, and the name belongs to
/// exactly one accepted origin:
///
/// - a declared secret channel of the frozen request whose row is global or
///   owned by this run's `template_run_request_id`;
/// - a value of a `urm-secret-ref` field of the pinned provider configuration
///   schema while the source row still matches the operation's pin.
///
/// A person-owned secret keeps its `person_create_resource_origin` binding; a
/// payload-owner secret from another request never resolves. There is no global
/// fallback, and neither the value nor the ciphertext is ever logged or echoed.
pub(crate) async fn resolve_operation_scoped_secret(
    pool: &sqlx::PgPool,
    keyring: &crypto::MasterKeyring,
    operation_id: sqlx::types::Uuid,
    lease_id: sqlx::types::Uuid,
    temporal_run_id: &str,
    name: &str,
) -> Result<String, SecretsError> {
    let row = sqlx::query(
        "select s.ciphertext,s.nonce,s.key_version,s.payload_owner_request_id,\
                s.person_create_owner_request_id,\
                o.request as request,o.resource_spec as resource_spec,\
                o.source_updated_at as operation_source_updated_at,\
                r.template_run_request_id as run_request_id,\
                src.updated_at as source_updated_at,src.config as source_config,\
                m.config_schema as config_schema,\
                p.request_id as origin_request_id,p.secret_name as origin_secret_name \
         from resource_operation o \
         join run r on r.temporal_run_id=o.temporal_run_id and r.temporal_workflow_id=o.temporal_workflow_id \
         join source src on src.id=o.source_id \
         left join plugin_manifest m on m.kind='provider' and m.name=o.provider_kind and m.content_digest=o.content_digest \
         join secret s on s.name=$4 \
         left join person_create_resource_origin p on p.operation_id=o.id \
         where o.id=$1 and o.lease_id=$2 and o.temporal_run_id=$3 and o.status='running' \
           and o.lease_expires_at>clock_timestamp() and r.status='running' \
           and r.cancel_requested_at is null",
    )
    .bind(operation_id).bind(lease_id).bind(temporal_run_id).bind(name)
    .fetch_optional(pool).await.map_err(|error| SecretsError::Database(error.to_string()))?
    .ok_or(SecretsError::NotFound)?;
    let request: ResourceOperationRequest =
        serde_json::from_value(row.get::<serde_json::Value, _>("request"))
            .map_err(|_| SecretsError::NotFound)?;
    let resource_spec: serde_json::Value = row.get("resource_spec");
    let requested = declared_request_secrets(&resource_spec, &request);
    let source_config: Option<serde_json::Value> = row.get("source_config");
    let config_schema: Option<serde_json::Value> = row.get("config_schema");
    let source_updated_at: Option<time::OffsetDateTime> = row.get("source_updated_at");
    let operation_source_updated_at: Option<time::OffsetDateTime> =
        row.get("operation_source_updated_at");
    let configured = match (config_schema.as_ref(), source_config.as_ref()) {
        (Some(schema), Some(config))
            if source_updated_at.is_some() && source_updated_at == operation_source_updated_at =>
        {
            declared_config_secrets(schema, config)
        }
        _ => BTreeSet::new(),
    };
    let payload_owner: Option<sqlx::types::Uuid> = row.get("payload_owner_request_id");
    let person_owner: Option<sqlx::types::Uuid> = row.get("person_create_owner_request_id");
    let run_request: Option<sqlx::types::Uuid> = row.get("run_request_id");
    let accepted = match person_owner {
        None => {
            let request_channel = requested.contains(name)
                && (payload_owner.is_none() || payload_owner == run_request);
            request_channel || configured.contains(name)
        }
        Some(owner) => {
            let origin_request: Option<sqlx::types::Uuid> = row.get("origin_request_id");
            let origin_name: Option<String> = row.get("origin_secret_name");
            origin_request == Some(owner)
                && origin_name.as_deref() == Some(name)
                && requested.contains(name)
        }
    };
    if !accepted {
        return Err(SecretsError::NotFound);
    }
    let ciphertext: Option<Vec<u8>> = row.get("ciphertext");
    let nonce: Option<Vec<u8>> = row.get("nonce");
    let key_version: Option<i32> = row.get("key_version");
    let (Some(ciphertext), Some(nonce), Some(key_version)) = (ciphertext, nonce, key_version)
    else {
        return Err(SecretsError::NotFound);
    };
    let plaintext =
        keyring.decrypt(&ciphertext, &nonce, key_version).map_err(SecretsError::Crypto)?;
    String::from_utf8(plaintext)
        .map_err(|_| SecretsError::InvalidInput("invalid secret encoding".to_owned()))
}

#[utoipa::path(
    delete,
    path = "/api/secrets/{name}",
    tag = "secrets",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 204, description = "Secret deleted"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn delete_secret(
    State(state): State<AppState>,
    guard: Guard<SecretsManage>,
    Path(name): Path<String>,
) -> Result<StatusCode, SecretsError> {
    let mut tx =
        state.pool.begin().await.map_err(|error| SecretsError::Database(error.to_string()))?;

    let result =
        sqlx::query("delete from secret where name = $1 and payload_owner_request_id is null and person_create_owner_request_id is null")
            .bind(&name)
            .execute(&mut *tx)
            .await
            .map_err(|error| SecretsError::Database(error.to_string()))?;
    if result.rows_affected() == 0 {
        tx.rollback().await.map_err(|error| SecretsError::Database(error.to_string()))?;
        return Err(SecretsError::NotFound);
    }

    insert_audit_event(&mut tx, guard.principal_id, "secret.delete", &name).await?;
    tx.commit().await.map_err(|error| SecretsError::Database(error.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("23505")
}

pub(crate) async fn insert_audit_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_principal_id: sqlx::types::Uuid,
    action: &str,
    target: &str,
) -> Result<(), SecretsError> {
    insert_audit_row(tx, Some(actor_principal_id), action, target).await
}

/// An audit event with no acting principal: the row is written by the system
/// itself (a worker-reported directory change), so `actor_principal_id` stays
/// null. Same single write path as `insert_audit_event`.
pub(crate) async fn insert_system_audit_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    action: &str,
    target: &str,
) -> Result<(), SecretsError> {
    insert_audit_row(tx, None, action, target).await
}

async fn insert_audit_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_principal_id: Option<sqlx::types::Uuid>,
    action: &str,
    target: &str,
) -> Result<(), SecretsError> {
    sqlx::query("insert into audit_event (actor_principal_id, action, target) values ($1, $2, $3)")
        .bind(actor_principal_id)
        .bind(action)
        .bind(target)
        .execute(&mut **tx)
        .await
        .map_err(|error| SecretsError::Database(error.to_string()))?;
    Ok(())
}

#[derive(Debug)]
pub(crate) enum SecretsError {
    PayloadRemoved,
    InvalidInput(String),
    AlreadyExists,
    NotFound,
    Crypto(CryptoError),
    Database(String),
}

/// Lets `sources.rs` fold an `insert_audit_event` failure into its own
/// `SourcesError::Database` without matching on `SecretsError`'s variants —
/// the client-facing mapping stays in `IntoResponse` below.
impl fmt::Display for SecretsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadRemoved => write!(f, "run payload was removed"),
            Self::InvalidInput(detail) => write!(f, "invalid input: {detail}"),
            Self::AlreadyExists => write!(f, "a secret with this name already exists"),
            Self::NotFound => write!(f, "no secret with this name"),
            Self::Crypto(detail) => write!(f, "encryption operation failed: {detail}"),
            Self::Database(detail) => write!(f, "database operation failed: {detail}"),
        }
    }
}

impl SecretsError {
    /// The client-facing status and message plus, for the failures worth
    /// logging, the log scope and its detail. One `warn!` in
    /// [`IntoResponse::into_response`] then covers every variant: each logging
    /// macro expands to enough `if` expressions to trip
    /// `clippy::cognitive_complexity` on its own once a match shares the
    /// function.
    fn classify(self) -> (StatusCode, String, Option<(&'static str, String)>) {
        match self {
            Self::PayloadRemoved => (StatusCode::GONE, "run payload was removed".to_owned(), None),
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail, None),
            Self::AlreadyExists => {
                (StatusCode::CONFLICT, "a secret with this name already exists".to_owned(), None)
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "no secret with this name".to_owned(), None),
            Self::Crypto(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(("secret encryption operation failed", detail.to_string())),
            ),
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(("secrets database operation failed", detail)),
            ),
        }
    }
}

impl IntoResponse for SecretsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message, failure) = self.classify();
        if let Some((scope, detail)) = failure {
            warn!(%detail, "{}", scope);
        }
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::{SecretSummary, declared_config_secrets, declared_request_secrets};

    #[test]
    fn summary_timestamp_serializes_as_rfc_3339() {
        let summary = SecretSummary {
            name: "directory.bind-password".to_owned(),
            key_version: 1,
            created_at: datetime!(2026-01-01 12:30:00 UTC),
        };

        let value = serde_json::to_value(&summary).expect("SecretSummary serializes");

        assert_eq!(value["created_at"], "2026-01-01T12:30:00Z");
    }

    #[test]
    fn declared_request_secrets_only_reads_declared_channels() {
        let spec = json!({"types":[{"name":"user","attributes":[
            {"name":"label","visibility":"public"},
            {"name":"password","visibility":"secret"},
            {"name":"note","visibility":"secret"}],
            "operations":[
                {"name":"create","attributes":["label","password"],"secret_attributes":["note"]},
                {"name":"edit","attributes":["label"],"secret_attributes":[]}]}]});
        let request = |operation: &str| {
            serde_json::from_value(json!({
                "target":{"kind":"collection","ref":{
                    "source_id":"00000000-0000-0000-0000-000000000000",
                    "resource_type":"user"}},
                "operation":operation,
                "required_guarantee":"create",
                "values":{
                    "label":"ordinary secret://public-name",
                    "password":"secret://declared-channel",
                    "note":"secret://",
                },
            }))
            .expect("a request decodes")
        };

        // The create channel is `password` (secret attribute in `attributes`)
        // plus `note` (`secret_attributes`); the blank suffix names nothing.
        assert_eq!(
            declared_request_secrets(&spec, &request("create")),
            ["declared-channel".to_owned()].into_iter().collect()
        );
        // A public attribute that merely contains the scheme is a literal.
        assert!(declared_request_secrets(&spec, &request("edit")).is_empty());
    }

    #[test]
    fn declared_config_secrets_only_reads_secret_ref_fields() {
        let schema = json!({"type":"object","properties":{
            "bind_password_ref":{"type":"string","format":"urm-secret-ref"},
            "label_note":{"type":"string"},
            "nested":{"type":"object","properties":{
                "inner_ref":{"type":"string","format":"urm-secret-ref"}}}}});
        let config = json!({
            "bind_password_ref": "bind-secret",
            "label_note": "label-note-is-not-a-credential",
            "nested": {"inner_ref": "nested-secret"}
        });

        assert_eq!(
            declared_config_secrets(&schema, &config),
            ["bind-secret".to_owned(), "nested-secret".to_owned()].into_iter().collect()
        );
        // A raw name in a field without the marker is a literal, never a credential.
        let plain = json!({"bind_password_ref": "bind-secret", "label_note": "bind-secret"});
        assert_eq!(
            declared_config_secrets(&schema, &plain),
            ["bind-secret".to_owned()].into_iter().collect()
        );
    }
}
