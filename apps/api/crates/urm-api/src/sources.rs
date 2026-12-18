//! `/api/sources` CRUD, behind `rbac::Guard<SourcesManage>`
//! (`sources.manage` in `migrations/0001_init.sql`'s `permission`
//! catalog). `config` is stored and returned exactly as submitted — the
//! secrets it names are never resolved here, only referenced by name.
//!
//! Each write selects exactly one provider from the worker-owned manifest
//! catalogue and validates `config` with its JSON Schema. Secret references
//! are schema-guided: only fields declaring `format: "urm-secret-ref"` name
//! secrets.

pub(crate) mod providers;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock, RwLock},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Row as _};
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    rbac::{AccessManage, Guard, SourcesManage},
    secrets::insert_audit_event,
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/providers", get(providers::list_providers))
        .route("/api/sources", get(list_sources).post(create_source))
        .route("/api/sources/groups/choices", get(list_group_sources))
        .route("/api/sources/{name}", get(get_source).put(update_source).delete(delete_source))
        .route("/api/sources/{name}/groups", get(list_source_groups))
        .route("/api/sources/{name}/sync", post(request_source_sync))
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SourceSummary {
    /// Stable source identifier used by person and run filters.
    id: String,
    name: String,
    kind: String,
    config: Value,
    /// Server-confirmed capability, not a UI guess from `kind` or `config`.
    can_create_person: bool,
    /// When true, a create for this source waits for a `people.approve`
    /// holder's decision instead of going straight to the source
    /// (`migrations/0001_init.sql`).
    requires_person_approval: bool,
    /// The pending on-demand sync request, or `null` when none is pending —
    /// always present on the wire so a reader can tell "no request" from a
    /// forgotten field.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(required = true)]
    sync_requested_at: Option<time::OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: time::OffsetDateTime,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SourceGroupSummary {
    id: String,
    source_id: String,
    source_name: String,
    external_id: String,
    #[schema(required = true)]
    locator_dn: Option<String>,
    display_name: String,
    members_count: i64,
    /// Whether URM may manage this group's membership. Server-confirmed, not a
    /// UI guess: the source must allow membership writes AND the group's
    /// observed model must be the writable DN form. A POSIX/mixed/unknown group
    /// is `false` even on a source that allows writes.
    management_available: bool,
    /// Why membership management is unavailable, or `null` when it is. Always
    /// present on the wire so a reader can tell "no reason" from a forgotten
    /// field.
    #[schema(required = true)]
    management_unavailable_reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SourceGroupList {
    items: Vec<SourceGroupSummary>,
    total: i64,
    limit: i64,
    offset: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GroupSourceChoice {
    id: String,
    name: String,
}

#[utoipa::path(
    get, path = "/api/sources/groups/choices", tag = "sources",
    security(("session" = [])),
    responses((status = 200, body = [GroupSourceChoice]), (status = 401), (status = 403), (status = 500))
)]
pub(crate) async fn list_group_sources(
    State(state): State<AppState>,
    _guard: Guard<AccessManage>,
) -> Result<Json<Vec<GroupSourceChoice>>, SourcesError> {
    let rows = sqlx::query("select s.id,s.name from source s where exists (select 1 from directory_group g where g.source_id=s.id) order by s.name,s.id")
        .fetch_all(&state.pool)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    Ok(Json(
        rows.into_iter()
            .map(|row| GroupSourceChoice {
                id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
                name: row.get("name"),
            })
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
pub(crate) struct SourceGroupsQuery {
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

pub(crate) async fn admit_group_ids(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: &crate::auth::principal::PrincipalAuthorization,
    ids: &[sqlx::types::Uuid],
) -> Result<(), crate::people::RegistryInputError> {
    use crate::people::RegistryInputError;
    if ids.is_empty() {
        return Ok(());
    }
    if !actor.holds("access.manage") {
        return Err(RegistryInputError::Forbidden);
    }
    let count: i64 = sqlx::query_scalar("select count(*) from directory_group where id = any($1)")
        .bind(ids)
        .fetch_one(&mut **tx)
        .await
        .map_err(RegistryInputError::Database)?;
    if usize::try_from(count).ok() != Some(ids.len()) {
        return Err(RegistryInputError::Invalid);
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/sources/{name}/groups",
    tag = "sources",
    security(("session" = [])),
    params(("name" = String, Path), ("q" = Option<String>, Query),
           ("limit" = Option<i64>, Query, minimum = 1, maximum = 100),
           ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000)),
    responses(
        (status = 200, body = SourceGroupList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_source_groups(
    State(state): State<AppState>,
    _guard: Guard<AccessManage>,
    Path(name): Path<String>,
    Query(query): Query<SourceGroupsQuery>,
) -> Result<Json<SourceGroupList>, SourcesError> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > 10_000 {
        return Err(SourcesError::InvalidInput("offset must be at most 10000".to_owned()));
    }
    let search = query.q.as_deref().map(str::trim).filter(|text| !text.is_empty());
    if search.is_some_and(|text| text.chars().count() > 100) {
        return Err(SourcesError::InvalidInput("q must be at most 100 characters".to_owned()));
    }
    let mut tx =
        state.pool.begin().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let source_row =
        sqlx::query("select id, kind, config::text as config from source where name = $1")
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| SourcesError::Database(error.to_string()))?;
    let Some(source_row) = source_row else {
        return Err(SourcesError::NotFound);
    };
    let source_id: sqlx::types::Uuid = source_row.get("id");
    let source_kind: String = source_row.get("kind");
    let source_config: Value = serde_json::from_str(&source_row.get::<String, _>("config"))
        .map_err(|error| {
            SourcesError::Database(format!("stored config is not valid JSON: {error}"))
        })?;
    let catalog = CapabilityCatalog::load(&mut tx)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let source_management_reason =
        catalog.membership_unavailable_reason(&source_kind, &source_config);
    let total: i64 = sqlx::query_scalar(
        "select count(*) from directory_group g where g.source_id = $1 and \
          ($2::text is null or position(lower($2) in lower(g.external_id)) > 0 or \
          position(lower($2) in lower(coalesce(g.locator_dn, ''))) > 0 or \
          position(lower($2) in lower(coalesce(g.attributes->>'name', ''))) > 0)",
    )
    .bind(source_id)
    .bind(search)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    let rows = sqlx::query(
        "select g.id, g.external_id, g.locator_dn, \
         coalesce(nullif(g.attributes->>'name', ''), nullif(g.attributes->>'display_name', ''), g.locator_dn, g.external_id) as display_name, \
         g.attributes->>'membership_support' as membership_support, \
         (select count(*) from group_membership m where m.group_id = g.id) as members_count \
         from directory_group g where g.source_id = $1 and \
          ($2::text is null or position(lower($2) in lower(g.external_id)) > 0 or \
          position(lower($2) in lower(coalesce(g.locator_dn, ''))) > 0 or \
          position(lower($2) in lower(coalesce(g.attributes->>'name', ''))) > 0) \
         order by g.external_id, g.id limit $3 offset $4"
    )
    .bind(source_id).bind(search).bind(limit).bind(offset).fetch_all(&mut *tx).await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    Ok(Json(SourceGroupList {
        items: rows
            .into_iter()
            .map(|row| {
                let (management_available, management_unavailable_reason) =
                    group_management_decision(
                        source_management_reason,
                        row.get::<Option<String>, _>("membership_support").as_deref(),
                    );
                SourceGroupSummary {
                    id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
                    source_id: source_id.to_string(),
                    source_name: name.clone(),
                    external_id: row.get("external_id"),
                    locator_dn: row.get("locator_dn"),
                    display_name: row.get("display_name"),
                    members_count: row.get("members_count"),
                    management_available,
                    management_unavailable_reason,
                }
            })
            .collect(),
        total,
        limit,
        offset,
    }))
}

/// Per-group membership-management decision: the source capability is
/// necessary but not sufficient. A group whose observed model is not the
/// writable DN form (`member_dn`) is unmanaged even when the source allows
/// writes. A row without an observed model (legacy sync, unknown/malformed
/// value) fails closed as `unknown`.
pub(crate) fn group_management_decision(
    source_reason: Option<&'static str>,
    observed_support: Option<&str>,
) -> (bool, Option<String>) {
    if let Some(reason) = source_reason {
        return (false, Some(reason.to_owned()));
    }
    match observed_support {
        Some("member_dn") => (true, None),
        Some("posix_member_uid") =>
            (false, Some("the group is a POSIX group; URM reads its membership read-only".to_owned())),
        Some("mixed") => (
            false,
            Some("the group's observed model is mixed (POSIX and DN); URM does not guess a writable form".to_owned()),
        ),
        Some("unsupported") => (
            false,
            Some("the group's observed model is unsupported".to_owned()),
        ),
        _ => (
            false,
            Some("the group's membership model is unknown; a resync must observe it".to_owned()),
        ),
    }
}

/// `POST /api/sources/{name}/sync` response: when the request was recorded.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct SourceSyncRequest {
    #[serde(with = "time::serde::rfc3339")]
    sync_requested_at: time::OffsetDateTime,
}

#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct SourceInput {
    name: String,
    kind: String,
    /// Absent in the request body defaults to `{}` ([`default_config`]) —
    /// not a required field on the wire.
    #[serde(default = "default_config")]
    #[schema(required = false)]
    config: Value,
    /// Absent in the request body defaults to `false` — approval is opt-in.
    #[serde(default)]
    requires_person_approval: bool,
}

fn default_config() -> Value {
    Value::Object(serde_json::Map::new())
}

// Order sources by name, then id, so pagination and choice lists are stable.
const LIST_SOURCES_QUERY: &str = "select id, name, kind, config::text as config, requires_person_approval, sync_requested_at, created_at, updated_at \
     from source order by name, id";
const GET_SOURCE_QUERY: &str = "select id, name, kind, config::text as config, requires_person_approval, sync_requested_at, created_at, updated_at \
     from source where name = $1";

/// A JSON string containing `"true"` is not the boolean `true`, even when
/// extracted as text by Postgres. Share this decision with grant creation and
/// grant summaries as well as the person-create capability.
pub(crate) fn source_allows_writes(config: &Value) -> bool {
    config.get("allow_writes").and_then(Value::as_bool) == Some(true)
}

pub(crate) struct CapabilityCatalog {
    validators: HashMap<String, Arc<Validator>>,
    /// Config validators for providers with managed group grant and revoke descriptors.
    membership_validators: HashMap<String, Arc<Validator>>,
}

const VALIDATOR_CACHE_LIMIT: usize = 256;

#[derive(Hash, PartialEq, Eq)]
struct ValidatorCacheKey {
    schema: String,
    secrets: Vec<String>,
}

fn cached_validator(schema: &Value, secret_names: &HashSet<String>) -> Result<Arc<Validator>, ()> {
    static CACHE: OnceLock<RwLock<HashMap<ValidatorCacheKey, Arc<Validator>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let mut secrets: Vec<String> = secret_names.iter().cloned().collect();
    secrets.sort_unstable();
    let key = ValidatorCacheKey { schema: schema.to_string(), secrets };
    if let Ok(guard) = cache.read()
        && let Some(found) = guard.get(&key)
    {
        return Ok(Arc::clone(found));
    }
    let compiled = Arc::new(providers::build_validator(schema, secret_names.clone())?);
    if let Ok(mut guard) = cache.write() {
        if guard.len() >= VALIDATOR_CACHE_LIMIT {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&compiled));
    }
    Ok(compiled)
}

#[cfg_attr(test, derive(Clone))]
struct RegisteredProvider {
    package: String,
    schema: Value,
    resource_spec: Option<Value>,
}

impl CapabilityCatalog {
    // Exactly two catalog reads per request, independent of source count.
    // Managed membership is advertised by the provider's typed resource spec.
    pub(crate) async fn load(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query(
            "select package, kind, name, config_schema, resource_spec from plugin_manifest \
             where kind = 'provider' or (kind = 'action' and name in ( \
                 'directory.create_user'))",
        )
        .fetch_all(&mut *connection)
        .await?;
        let mut providers: HashMap<String, Vec<RegisteredProvider>> = HashMap::new();
        let mut create_action_packages = HashSet::new();
        for row in rows {
            let package: String = row.get("package");
            let kind: String = row.get("kind");
            if kind == "provider" {
                // The migration permits a null schema; an unvalidated provider
                // must deny capabilities rather than panic during row decoding.
                let schema: Option<Value> = row.get("config_schema");
                let schema = schema.unwrap_or(Value::Null);
                providers.entry(row.get("name")).or_default().push(RegisteredProvider {
                    package,
                    schema,
                    resource_spec: row.get("resource_spec"),
                });
            } else {
                create_action_packages.insert(package);
            }
        }
        let secret_names: HashSet<String> =
            sqlx::query_scalar(crate::secrets::CREDENTIAL_NAMES_QUERY)
                .fetch_all(connection)
                .await?
                .into_iter()
                .collect();
        let validators =
            validators_for_packages(&providers, &create_action_packages, &secret_names);
        let membership_validators = membership_validators(&providers, &secret_names);
        Ok(Self { validators, membership_validators })
    }

    /// One decision for list, detail, write summaries and POST /api/people.
    /// Ambiguous/absent providers, absent actions and invalid config deny.
    fn can_create_person(&self, kind: &str, config: &Value) -> bool {
        if !source_allows_writes(config) {
            return false;
        }
        self.validators
            .get(kind)
            .is_some_and(|validator| providers::validate_instance(validator, config).is_ok())
    }

    /// Whether URM may write and remove memberships for `kind`. The source must
    /// allow writes, its config must validate against the provider schema, and
    /// the provider must advertise managed group grant and revoke operations.
    /// Absent or ambiguous providers deny — a trial write never grants this.
    fn can_manage_membership(&self, kind: &str, config: &Value) -> bool {
        self.membership_unavailable_reason(kind, config).is_none()
    }

    /// Why URM cannot manage memberships for `kind`, or `None` when it can.
    /// The reason names the failing layer — writes disabled, provider without
    /// managed descriptors, or an invalid config — never the stored
    /// `source.capabilities`, which is not consulted.
    pub(crate) fn membership_unavailable_reason(
        &self,
        kind: &str,
        config: &Value,
    ) -> Option<&'static str> {
        if !source_allows_writes(config) {
            return Some("the source does not allow writes");
        }
        if kind == "directory.ldap"
            && config.get("dialect").and_then(Value::as_str) == Some("openldap")
        {
            return Some(
                "OpenLDAP membership writes are unavailable because member DNs can be reused",
            );
        }
        let Some(validator) = self.membership_validators.get(kind) else {
            return Some("the provider does not advertise managed group access");
        };
        if providers::validate_instance(validator, config).is_err() {
            return Some("the source config is not valid for membership management");
        }
        None
    }
}

fn membership_validators(
    providers: &HashMap<String, Vec<RegisteredProvider>>,
    secret_names: &HashSet<String>,
) -> HashMap<String, Arc<Validator>> {
    providers
        .iter()
        .filter_map(|(kind, manifests)| {
            let [RegisteredProvider { schema, resource_spec: Some(raw), .. }] =
                manifests.as_slice()
            else {
                return None;
            };
            let spec: crate::resource_contract::ResourceProviderSpec =
                serde_json::from_value(raw.clone()).ok()?;
            if spec.managed_access_operation("group", "access.grant").is_err()
                || spec.managed_access_operation("group", "access.revoke").is_err()
            {
                return None;
            }
            cached_validator(schema, secret_names).ok().map(|validator| (kind.clone(), validator))
        })
        .collect()
}

fn validators_for_packages(
    providers: &HashMap<String, Vec<RegisteredProvider>>,
    packages: &HashSet<String>,
    secret_names: &HashSet<String>,
) -> HashMap<String, Arc<Validator>> {
    providers
        .iter()
        .filter_map(|(kind, manifests)| {
            let [RegisteredProvider { package, schema, .. }] = manifests.as_slice() else {
                return None;
            };
            if !packages.contains(package) {
                return None;
            }
            cached_validator(schema, secret_names).ok().map(|validator| (kind.clone(), validator))
        })
        .collect()
}

/// The person-create path uses the same catalog decision as source summaries.
pub(crate) async fn can_create_person(
    connection: &mut PgConnection,
    source_id: sqlx::types::Uuid,
) -> Result<bool, sqlx::Error> {
    let row = sqlx::query("select kind, config from source where id = $1")
        .bind(source_id)
        .fetch_optional(&mut *connection)
        .await?;
    let Some(row) = row else { return Ok(false) };
    let catalog = CapabilityCatalog::load(connection).await?;
    Ok(catalog.can_create_person(&row.get::<String, _>("kind"), &row.get::<Value, _>("config")))
}

/// Server-derived membership-management capability for one source, used by the
/// access inventory and the adopter. The decision follows the owning source's
/// validated config plus the provider's registered write actions, never the
/// stale `source.capabilities` column and never a trial write.
pub(crate) async fn management_available(
    connection: &mut PgConnection,
    source_id: sqlx::types::Uuid,
) -> Result<bool, sqlx::Error> {
    let row = sqlx::query("select kind, config from source where id = $1")
        .bind(source_id)
        .fetch_optional(&mut *connection)
        .await?;
    let Some(row) = row else { return Ok(false) };
    let catalog = CapabilityCatalog::load(connection).await?;
    Ok(catalog.can_manage_membership(&row.get::<String, _>("kind"), &row.get::<Value, _>("config")))
}

/// Whether URM may write this specific group's membership: the owning source
/// must be management-capable AND the group's observed model must be the
/// writable DN form. A POSIX/mixed/unknown group is unmanaged even on a source
/// that allows writes. Absence of an observed model fails closed.
pub(crate) async fn group_management_available(
    connection: &mut PgConnection,
    group_id: sqlx::types::Uuid,
) -> Result<bool, sqlx::Error> {
    let row = sqlx::query(
        "select g.source_id, g.attributes->>'membership_support' as membership_support \
         from directory_group g where g.id = $1",
    )
    .bind(group_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(row) = row else { return Ok(false) };
    if row.get::<Option<String>, _>("membership_support").as_deref() != Some("member_dn") {
        return Ok(false);
    }
    let source_id: sqlx::types::Uuid = row.get("source_id");
    management_available(connection, source_id).await
}

#[utoipa::path(
    get,
    path = "/api/sources",
    tag = "sources",
    security(("session" = [])),
    responses(
        (status = 200, body = [SourceSummary]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_sources(
    State(state): State<AppState>,
    _guard: Guard<SourcesManage>,
) -> Result<Json<Vec<SourceSummary>>, SourcesError> {
    sources_page(&state.pool).await.map(Json)
}

/// The shared `GET /api/sources` read: one statement and one capability
/// catalog load behind the session route and the MCP surface.
pub(crate) async fn sources_page(pool: &sqlx::PgPool) -> Result<Vec<SourceSummary>, SourcesError> {
    let rows = sqlx::query(LIST_SOURCES_QUERY)
        .fetch_all(pool)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let mut connection =
        pool.acquire().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    let catalog = CapabilityCatalog::load(&mut connection)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    rows.iter().map(|row| row_to_summary(row, &catalog)).collect::<Result<Vec<_>, _>>()
}

#[utoipa::path(
    get,
    path = "/api/sources/{name}",
    tag = "sources",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 200, body = SourceSummary),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_source(
    State(state): State<AppState>,
    _guard: Guard<SourcesManage>,
    Path(name): Path<String>,
) -> Result<Json<SourceSummary>, SourcesError> {
    source_by_name(&state.pool, &name).await.map(Json)
}

/// The shared single-source read: `GET /api/sources/{name}` and the MCP
/// surface answer from the same statement and the same 404.
pub(crate) async fn source_by_name(
    pool: &sqlx::PgPool,
    name: &str,
) -> Result<SourceSummary, SourcesError> {
    let row = sqlx::query(GET_SOURCE_QUERY)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?
        .ok_or(SourcesError::NotFound)?;
    let mut connection =
        pool.acquire().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    let catalog = CapabilityCatalog::load(&mut connection)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    row_to_summary(&row, &catalog)
}

#[utoipa::path(
    post,
    path = "/api/sources",
    tag = "sources",
    security(("session" = [])),
    request_body = SourceInput,
    responses(
        (status = 201, body = SourceSummary),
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
pub(crate) async fn create_source(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Json(input): Json<SourceInput>,
) -> Result<(StatusCode, Json<SourceSummary>), SourcesError> {
    validate_source_input(&input)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    providers::validate_config(&mut tx, &input.kind, &input.config).await?;

    let config_text = serde_json::to_string(&input.config)
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let row = sqlx::query(
        "insert into source (name, kind, config, requires_person_approval) \
         values ($1, $2, $3::jsonb, $4) \
         returning id, name, kind, config::text as config, requires_person_approval, sync_requested_at, created_at, updated_at",
    )
    .bind(&input.name)
    .bind(&input.kind)
    .bind(&config_text)
    .bind(input.requires_person_approval)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            SourcesError::AlreadyExists
        } else {
            SourcesError::Database(error.to_string())
        }
    })?;

    insert_audit_event(&mut tx, guard.principal_id, "source.create", &input.name)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let catalog = CapabilityCatalog::load(&mut tx)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let summary = row_to_summary(&row, &catalog)?;
    tx.commit().await.map_err(|error| SourcesError::Database(error.to_string()))?;

    Ok((StatusCode::CREATED, Json(summary)))
}

#[utoipa::path(
    put,
    path = "/api/sources/{name}",
    tag = "sources",
    security(("session" = [])),
    params(("name" = String, Path)),
    request_body = SourceInput,
    responses(
        (status = 200, body = SourceSummary),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn update_source(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
    Json(input): Json<SourceInput>,
) -> Result<Json<SourceSummary>, SourcesError> {
    validate_source_input(&input)?;
    if input.name != name {
        return Err(SourcesError::InvalidInput("body name must match the path name".to_owned()));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    providers::validate_config(&mut tx, &input.kind, &input.config).await?;

    let config_text = serde_json::to_string(&input.config)
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let row = sqlx::query(
        "update source set kind = $2, config = $3::jsonb, requires_person_approval = $4, \
             updated_at = now() where name = $1 \
          returning id, name, kind, config::text as config, requires_person_approval, sync_requested_at, created_at, updated_at",
    )
    .bind(&name)
    .bind(&input.kind)
    .bind(&config_text)
    .bind(input.requires_person_approval)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?
    .ok_or(SourcesError::NotFound)?;

    insert_audit_event(&mut tx, guard.principal_id, "source.update", &name)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let catalog = CapabilityCatalog::load(&mut tx)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    let summary = row_to_summary(&row, &catalog)?;
    tx.commit().await.map_err(|error| SourcesError::Database(error.to_string()))?;

    Ok(Json(summary))
}

#[utoipa::path(
    delete,
    path = "/api/sources/{name}",
    tag = "sources",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 204, description = "Source deleted"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, description = "Source is referenced by a person, grant notice policy, or payload-cleaned run", body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn delete_source(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
) -> Result<StatusCode, SourcesError> {
    let mut tx =
        state.pool.begin().await.map_err(|error| SourcesError::Database(error.to_string()))?;

    let is_primary_source: bool = sqlx::query_scalar(
        "select exists(select 1 from person join source on source.id = person.primary_source_id where source.name = $1)",
    )
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    if is_primary_source {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::ReferencedByPerson);
    }

    // A pinned notice transport blocks the delete the same way a primary source
    // does — and says so: the operator must clear the grant policies first, not
    // wonder why a person-source message appeared.
    let is_grant_notice_source: bool = sqlx::query_scalar(
        "select exists(select 1 from grant_notice_stage join source on source.id = grant_notice_stage.current_source_id where source.name = $1)",
    )
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    if is_grant_notice_source {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::ReferencedByGrantNotice);
    }

    // A person created through a resource operation keeps an immutable origin
    // row naming this source (`migrations/0001_init.sql`,
    // `person_create_resource_origin.source_id`). The source delete would cascade
    // into that person's request, where the retention fence refuses the delete
    // with a raw state error; name the reference the operator actually hit.
    let is_person_create_origin: bool = sqlx::query_scalar(
        "select exists(select 1 from person_create_resource_origin join source on source.id = person_create_resource_origin.source_id where source.name = $1)",
    )
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;
    if is_person_create_origin {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::ReferencedByPersonCreateOrigin);
    }

    let result = sqlx::query("delete from source where name = $1")
        .bind(&name)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if is_grant_notice_source_violation(&error) {
                SourcesError::ReferencedByGrantNotice
            } else if crate::is_reference_violation(&error) {
                SourcesError::ReferencedByPerson
            } else {
                // ON DELETE SET NULL cannot rewrite a cleaned run's source
                // identity. Let the database fence serialize with cleanup,
                // then use its canonical classifier, including racing deletes.
                match crate::internal::InternalError::from(error) {
                    crate::internal::InternalError::PayloadRemoved => {
                        SourcesError::ReferencedByCleanedRun
                    }
                    error => SourcesError::Database(format!("{error:?}")),
                }
            }
        })?;
    if result.rows_affected() == 0 {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::NotFound);
    }

    insert_audit_event(&mut tx, guard.principal_id, "source.delete", &name)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| SourcesError::Database(error.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/sources/{name}/sync",
    tag = "sources",
    security(("session" = [])),
    params(("name" = String, Path)),
    responses(
        (status = 202, body = SourceSyncRequest),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `POST /api/sources/{name}/sync` — request an out-of-band sync of one source.
///
/// Stamps `sync_requested_at = now()` and returns `202` with that time; the
/// worker drains pending sources on its own short tick and triggers the
/// source's schedule immediately. A source with a request already pending is
/// **not** stamped again: a second request is a `409`, because the pending one
/// is already going to be picked up and re-stamping would only move the
/// "when did the operator ask" evidence forward.
///
/// The row is locked (`for update`) before the pending check, so two
/// concurrent requests cannot both read "no pending request" and both stamp;
/// the second one blocks, observes the first stamp, and gets the `409`.
pub(crate) async fn request_source_sync(
    State(state): State<AppState>,
    guard: Guard<SourcesManage>,
    Path(name): Path<String>,
) -> Result<(StatusCode, Json<SourceSyncRequest>), SourcesError> {
    let mut tx =
        state.pool.begin().await.map_err(|error| SourcesError::Database(error.to_string()))?;

    let pending: Option<Option<time::OffsetDateTime>> =
        sqlx::query_scalar("select sync_requested_at from source where name = $1 for update")
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| SourcesError::Database(error.to_string()))?;
    let Some(pending) = pending else {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::NotFound);
    };
    if pending.is_some() {
        tx.rollback().await.map_err(|error| SourcesError::Database(error.to_string()))?;
        return Err(SourcesError::SyncAlreadyPending);
    }

    let sync_requested_at: time::OffsetDateTime = sqlx::query_scalar(
        "update source set sync_requested_at = now() where name = $1 returning sync_requested_at",
    )
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SourcesError::Database(error.to_string()))?;

    insert_audit_event(&mut tx, guard.principal_id, "source.sync_requested", &name)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_SYNC_REQUESTS)
        .await
        .map_err(|error| SourcesError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| SourcesError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_SYNC_REQUESTS);

    Ok((StatusCode::ACCEPTED, Json(SourceSyncRequest { sync_requested_at })))
}

fn validate_source_input(input: &SourceInput) -> Result<(), SourcesError> {
    if input.name.trim().is_empty() {
        return Err(SourcesError::InvalidInput("name must not be blank".to_owned()));
    }
    if input.name.chars().count() > 255 {
        return Err(SourcesError::InvalidInput("name must be at most 255 characters".to_owned()));
    }
    if input.name.trim() != input.name {
        return Err(SourcesError::InvalidInput(
            "name must not have surrounding whitespace".to_owned(),
        ));
    }
    if input.kind.trim().is_empty() {
        return Err(SourcesError::InvalidInput("kind must not be blank".to_owned()));
    }
    if !input.config.is_object() {
        return Err(SourcesError::InvalidInput("config must be a JSON object".to_owned()));
    }
    Ok(())
}

fn row_to_summary(
    row: &sqlx::postgres::PgRow,
    catalog: &CapabilityCatalog,
) -> Result<SourceSummary, SourcesError> {
    let config_text: String = row.get("config");
    let config = serde_json::from_str(&config_text).map_err(|error| {
        SourcesError::Database(format!("stored config is not valid JSON: {error}"))
    })?;
    let kind: String = row.get("kind");
    let can_create_person = catalog.can_create_person(&kind, &config);
    Ok(SourceSummary {
        id: row.get::<sqlx::types::Uuid, _>("id").to_string(),
        name: row.get("name"),
        kind,
        config,
        can_create_person,
        requires_person_approval: row.get("requires_person_approval"),
        sync_requested_at: row.get("sync_requested_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("23505")
}

/// The name of the FK constraint that pins a source as a grant's notice
/// transport (`migrations/0001_init.sql`). Two different foreign
/// keys can block a source delete, and SQLSTATE alone cannot tell them
/// apart, so the branch reads the constraint Postgres names in the error.
const GRANT_NOTICE_SOURCE_FK: &str = "grant_notice_stage_current_source_id_fkey";

fn is_grant_notice_source_violation(error: &sqlx::Error) -> bool {
    crate::is_reference_violation(error)
        && error.as_database_error().and_then(sqlx::error::DatabaseError::constraint)
            == Some(GRANT_NOTICE_SOURCE_FK)
}

#[derive(Debug)]
pub(crate) enum SourcesError {
    InvalidInput(String),
    AlreadyExists,
    NotFound,
    UnknownProvider,
    AmbiguousProvider,
    InvalidProviderSchema(String),
    InvalidConfig(Vec<String>),
    ReferencedByPerson,
    /// A person was created through a resource operation against this source,
    /// and the origin row that records it is immutable.
    ReferencedByPersonCreateOrigin,
    /// A grant pinned this source as its notice transport. Deleting it would
    /// either strand the pin or silently turn an explicit policy inert.
    ReferencedByGrantNotice,
    ReferencedByCleanedRun,
    SyncAlreadyPending,
    Database(String),
}

impl IntoResponse for SourcesError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::AlreadyExists => {
                (StatusCode::CONFLICT, "a source with this name already exists".to_owned())
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "no source with this name".to_owned()),
            Self::UnknownProvider => (StatusCode::BAD_REQUEST, "unknown provider kind".to_owned()),
            Self::AmbiguousProvider => {
                (StatusCode::BAD_REQUEST, "provider kind is ambiguous".to_owned())
            }
            Self::InvalidProviderSchema(path) => {
                (StatusCode::BAD_REQUEST, format!("provider config schema is invalid at {path}"))
            }
            Self::InvalidConfig(paths) => (
                StatusCode::BAD_REQUEST,
                format!("config does not match provider schema at {}", paths.join(", ")),
            ),
            Self::ReferencedByPerson => (
                StatusCode::CONFLICT,
                "source is a primary source for one or more people".to_owned(),
            ),
            Self::ReferencedByPersonCreateOrigin => {
                (StatusCode::CONFLICT, "source is retained by a person-create origin".to_owned())
            }
            Self::ReferencedByGrantNotice => (
                StatusCode::CONFLICT,
                "source is pinned as the notice transport for one or more grants".to_owned(),
            ),
            Self::ReferencedByCleanedRun => (
                StatusCode::CONFLICT,
                "source is referenced by a payload-cleaned run; its identity must be retained"
                    .to_owned(),
            ),
            Self::SyncAlreadyPending => (
                StatusCode::CONFLICT,
                "a sync request is already pending; the worker will pick it up".to_owned(),
            ),
            Self::Database(detail) => {
                warn!(%detail, "sources database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use serde_json::{Value, json};
    use time::macros::datetime;

    use super::{
        CapabilityCatalog, RegisteredProvider, SourceSummary, membership_validators,
        validators_for_packages,
    };

    fn provider(package: &str, schema: Value, resource_spec: Option<Value>) -> RegisteredProvider {
        RegisteredProvider { package: package.to_owned(), schema, resource_spec }
    }

    fn managed_descriptor() -> Value {
        json!({"version":1,"types":[{
            "name":"group","title":"Groups","identity_attribute":"id",
            "read":{"get":true},
            "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],
            "operations":[
                {"name":"grant","action":"access.grant","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"},
                {"name":"revoke","action":"access.revoke","permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"}
            ]
        }]})
    }

    #[test]
    fn openldap_membership_is_read_only_without_disabling_person_creation() {
        let providers = HashMap::from([(
            "directory.ldap".to_owned(),
            vec![provider("provider", json!({"type":"object"}), Some(managed_descriptor()))],
        )]);
        let packages = HashSet::from(["provider".to_owned()]);
        let catalog = CapabilityCatalog {
            validators: validators_for_packages(&providers, &packages, &HashSet::new()),
            membership_validators: membership_validators(&providers, &HashSet::new()),
        };
        let openldap = json!({"allow_writes":true,"dialect":"openldap"});
        let ad = json!({"allow_writes":true,"dialect":"active_directory"});
        assert!(catalog.can_create_person("directory.ldap", &openldap));
        assert!(!catalog.can_manage_membership("directory.ldap", &openldap));
        assert_eq!(
            catalog.membership_unavailable_reason("directory.ldap", &openldap),
            Some("OpenLDAP membership writes are unavailable because member DNs can be reused")
        );
        assert!(catalog.can_manage_membership("directory.ldap", &ad));
    }

    #[test]
    fn managed_membership_catalog_requires_unique_valid_typed_descriptor_and_config() {
        let schema = json!({"type":"object","required":["dialect"]});
        let descriptor = managed_descriptor();
        let mut duplicate = descriptor.clone();
        let grant = duplicate["types"][0]["operations"][0].clone();
        duplicate["types"][0]["operations"].as_array_mut().unwrap().push(grant);
        let mut wrong_owner = descriptor.clone();
        wrong_owner["types"][0]["operations"][0]["managed_by"] = json!("resource");
        let mut missing_revoke = descriptor.clone();
        missing_revoke["types"][0]["operations"].as_array_mut().unwrap().pop();
        let with_spec = |spec| provider("provider", schema.clone(), spec);
        let providers = HashMap::from([
            ("valid".to_owned(), vec![with_spec(Some(descriptor.clone()))]),
            ("absent".to_owned(), vec![with_spec(None)]),
            ("malformed".to_owned(), vec![with_spec(Some(json!({"version":"invalid"})))]),
            (
                "ambiguous".to_owned(),
                vec![with_spec(Some(descriptor.clone())), with_spec(Some(descriptor))],
            ),
            ("duplicate".to_owned(), vec![with_spec(Some(duplicate))]),
            ("wrong_owner".to_owned(), vec![with_spec(Some(wrong_owner))]),
            ("missing_revoke".to_owned(), vec![with_spec(Some(missing_revoke))]),
            (
                "invalid_schema".to_owned(),
                vec![provider("provider", json!({"type":1}), Some(managed_descriptor()))],
            ),
        ]);
        let catalog = CapabilityCatalog {
            validators: HashMap::new(),
            membership_validators: membership_validators(&providers, &HashSet::new()),
        };
        let valid_config = json!({"allow_writes":true,"dialect":"active_directory"});
        assert!(catalog.can_manage_membership("valid", &valid_config));
        for kind in [
            "absent",
            "malformed",
            "ambiguous",
            "duplicate",
            "wrong_owner",
            "missing_revoke",
            "invalid_schema",
            "missing",
        ] {
            assert!(!catalog.can_manage_membership(kind, &valid_config), "{kind}");
        }
        assert!(!catalog.can_manage_membership("valid", &json!({"allow_writes":true})));
    }

    #[test]
    fn capability_validators_require_one_provider_from_an_eligible_package() {
        let schema = json!({ "type": "object" });
        let eligible = provider("eligible", schema.clone(), None);
        let foreign = provider("foreign", schema, None);
        let providers = HashMap::from([
            ("valid".to_owned(), vec![eligible.clone()]),
            ("missing".to_owned(), vec![]),
            ("foreign".to_owned(), vec![foreign.clone()]),
            ("ambiguous".to_owned(), vec![eligible, foreign]),
            ("null".to_owned(), vec![provider("eligible", Value::Null, None)]),
            ("malformed".to_owned(), vec![provider("eligible", json!({ "type": 1 }), None)]),
        ]);
        let validators = validators_for_packages(
            &providers,
            &HashSet::from(["eligible".to_owned()]),
            &HashSet::new(),
        );

        assert_eq!(validators.len(), 1);
        let validator = validators.get("valid").expect("eligible singleton provider");
        assert!(validator.is_valid(&json!({})));
        assert!(!validator.is_valid(&json!("not an object")));
    }

    #[test]
    fn capability_validators_enforce_the_loaded_secret_snapshot() {
        let providers = HashMap::from([(
            "directory".to_owned(),
            vec![provider(
                "eligible",
                json!({
                    "type": "object",
                    "properties": {
                        "bind_password_ref": { "type": "string", "format": "urm-secret-ref" }
                    },
                    "required": ["bind_password_ref"]
                }),
                None,
            )],
        )]);
        let validators = validators_for_packages(
            &providers,
            &HashSet::from(["eligible".to_owned()]),
            &HashSet::from(["directory-bind".to_owned()]),
        );
        let validator = validators.get("directory").expect("valid provider schema");

        assert!(validator.is_valid(&json!({ "bind_password_ref": "directory-bind" })));
        assert!(!validator.is_valid(&json!({ "bind_password_ref": "missing-bind" })));
        assert!(!validator.is_valid(&json!({})));
    }

    #[test]
    fn summary_timestamps_serialize_as_rfc_3339() {
        let summary = SourceSummary {
            id: "00000000-0000-4000-8000-000000000001".to_owned(),
            name: "directory".to_owned(),
            kind: "ldap".to_owned(),
            config: json!({}),
            can_create_person: false,
            requires_person_approval: false,
            sync_requested_at: Some(datetime!(2026-01-03 04:05:06 UTC)),
            created_at: datetime!(2026-01-01 12:30:00 UTC),
            updated_at: datetime!(2026-01-02 01:02:03 UTC),
        };

        let value = serde_json::to_value(&summary).expect("SourceSummary serializes");

        assert_eq!(value["sync_requested_at"], "2026-01-03T04:05:06Z");
        assert_eq!(value["created_at"], "2026-01-01T12:30:00Z");
        assert_eq!(value["updated_at"], "2026-01-02T01:02:03Z");
    }

    /// A source with no pending request serializes `sync_requested_at` as
    /// `null`, not as an omitted key — the same "required but nullable" shape
    /// `audit::AuditEventSummary.actor` uses, so the SPA can tell "no request"
    /// from a field it forgot to read.
    #[test]
    fn sync_requested_at_is_null_when_no_request_is_pending() {
        let summary = SourceSummary {
            id: "00000000-0000-4000-8000-000000000001".to_owned(),
            name: "directory".to_owned(),
            kind: "ldap".to_owned(),
            config: json!({}),
            can_create_person: false,
            requires_person_approval: false,
            sync_requested_at: None,
            created_at: datetime!(2026-01-01 12:30:00 UTC),
            updated_at: datetime!(2026-01-02 01:02:03 UTC),
        };

        let value = serde_json::to_value(&summary).expect("SourceSummary serializes");

        assert_eq!(value["sync_requested_at"], serde_json::Value::Null, "{value}");
    }
}
