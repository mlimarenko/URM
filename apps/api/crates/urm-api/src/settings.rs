//! Group→role mapping administration:
//! `GET`/`PUT /api/settings/group-role-mappings`, guarded by
//! `rbac::Guard<rbac::SettingsManage>` (`settings.manage` in
//! `migrations/0001_init.sql`'s `permission` catalog — already
//! granted to `urm-admin` there).
//!
//! `PUT` replaces the full collection: every add, change or removal leaves
//! one `audit_event` row, and the whole write is refused — the transaction
//! rolled back — if applying it would leave no group mapped to a role that
//! itself carries `settings.manage`. That specific lockout is otherwise
//! permanent: the only endpoint that could undo it requires the very
//! permission the change just erased, and there is no other admin surface
//! yet (the current scope excludes the SPA and OU-scoped permissions).
//!
//! `install_vars` owns the nonsecret install configuration snapshot rules; its
//! routes (`/api/settings/install-vars`) are merged here beside the mapping and
//! branding routes.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    principal_directory::{
        self, ListRecipientsQuery, NotificationRecipientList, PrincipalDirectoryError,
    },
    rbac::{Guard, Permission as _, SettingsManage},
};

pub(crate) mod branding;
pub(crate) mod install_vars;
pub(crate) mod retention;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .merge(branding::router())
        .merge(install_vars::router())
        .merge(retention::router())
        .route(
            "/api/settings/group-role-mappings",
            get(get_group_role_mappings).put(put_group_role_mappings),
        )
        .route("/api/settings/roles", get(list_roles).post(create_role))
        .route("/api/settings/roles/{name}", put(update_role).delete(delete_role))
        .route("/api/settings/principals", get(list_principals))
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct GroupRoleMapping {
    group_name: String,
    role: String,
}

#[utoipa::path(
    get,
    path = "/api/settings/group-role-mappings",
    tag = "settings",
    security(("session" = [])),
    responses(
        (status = 200, body = [GroupRoleMapping]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn get_group_role_mappings(
    State(state): State<AppState>,
    _guard: Guard<SettingsManage>,
) -> Result<axum::Json<Vec<GroupRoleMapping>>, SettingsError> {
    let mappings = current_mappings_pool(&state.pool).await.map_err(SettingsError::Database)?;
    Ok(axum::Json(mappings))
}

/// A role from the `role` table (`migrations/0001_init.sql`) with the
/// permission names it is granted — the settings UI's source for role
/// choices, so it never hardcodes the role catalogue client-side.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct RoleSummary {
    name: String,
    permissions: Vec<String>,
    builtin: bool,
}

const BUILTIN_ROLES: [&str; 3] = ["urm-admin", "urm-operator", "urm-readonly"];
const ROLE_NAME_MAX_CHARS: usize = 64;

fn is_builtin_role(name: &str) -> bool {
    BUILTIN_ROLES.contains(&name)
}

#[utoipa::path(
    get,
    path = "/api/settings/roles",
    tag = "settings",
    security(("session" = [])),
    responses(
        (status = 200, body = [RoleSummary]),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_roles(
    State(state): State<AppState>,
    _guard: Guard<SettingsManage>,
) -> Result<axum::Json<Vec<RoleSummary>>, SettingsError> {
    // `left join` so a role with no `role_permission` row still appears (with
    // an empty `permissions` list) instead of silently vanishing from the
    // catalogue the settings UI populates its role picker from.
    let rows = sqlx::query(
        "select role.name as role_name, permission.name as permission_name \
         from role \
         left join role_permission on role_permission.role_id = role.id \
         left join permission on permission.id = role_permission.permission_id \
         order by role.name, permission.name",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;
    Ok(axum::Json(group_roles(rows)))
}

/// Settings-owned principal lookup for grant administration: the actor needs
/// only `settings.manage`, never `templates.publish`. The shared read query is
/// the same one the notification rule editor uses; this entrypoint owns its
/// own guard and route.
#[utoipa::path(
    get,
    path = "/api/settings/principals",
    tag = "settings",
    security(("session" = [])),
    params(
        ("search" = Option<String>, Query, description = "Case-insensitive filter over display name or subject"),
        ("ids" = Option<String>, Query, description = "Comma-separated principal UUIDs to hydrate exactly; mutually exclusive with search"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; clamped to 1..=100"),
    ),
    responses(
        (status = 200, body = NotificationRecipientList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_principals(
    State(state): State<AppState>,
    _guard: Guard<SettingsManage>,
    Query(query): Query<ListRecipientsQuery>,
) -> Result<axum::Json<NotificationRecipientList>, PrincipalDirectoryError> {
    Ok(axum::Json(principal_directory::lookup(&state.pool, query).await?))
}

/// Groups `role_name`/`permission_name` rows into one [`RoleSummary`] per
/// role. The query above already orders by `role.name, permission.name`, so
/// a single forward pass — appending to the last group when its name
/// matches, opening a new one otherwise — reproduces that order without a
/// second sort.
fn group_roles(rows: Vec<sqlx::postgres::PgRow>) -> Vec<RoleSummary> {
    let mut roles: Vec<RoleSummary> = Vec::new();
    for row in rows {
        let role_name: String = row.get("role_name");
        let permission_name: Option<String> = row.get("permission_name");
        let same_role = roles.last().is_some_and(|last| last.name == role_name);
        if !same_role {
            roles.push(RoleSummary {
                builtin: is_builtin_role(&role_name),
                name: role_name,
                permissions: Vec::new(),
            });
        }
        if let Some(permission_name) = permission_name {
            roles
                .last_mut()
                .expect("a group was just pushed above")
                .permissions
                .push(permission_name);
        }
    }
    roles
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRoleInput {
    /// Lowercase slug, e.g. `finance-approver`.
    name: String,
    /// Non-empty subset of the caller's live permissions.
    permissions: Vec<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateRolePermissionsInput {
    /// Non-empty subset of the caller's live permissions plus the role's
    /// current permissions.
    permissions: Vec<String>,
}

fn validate_role_name(name: &str) -> Result<(), SettingsError> {
    let valid = (2..=ROLE_NAME_MAX_CHARS).contains(&name.len())
        && name.chars().next().is_some_and(|first| first.is_ascii_lowercase())
        && !name.ends_with('-')
        && !name.contains("--")
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        });
    if !valid {
        return Err(SettingsError::InvalidInput(format!(
            "role name must be 2-{ROLE_NAME_MAX_CHARS} lowercase latin letters, digits and single hyphens"
        )));
    }
    Ok(())
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Database(database) if database.code().as_deref() == Some("23505")
    )
}

async fn role_id_by_name(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
) -> Result<sqlx::types::Uuid, SettingsError> {
    sqlx::query_scalar("select id from role where name = $1")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| SettingsError::Database(error.to_string()))?
        .ok_or_else(|| SettingsError::NotFound(format!("role `{name}` does not exist")))
}

async fn role_permissions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    role_id: sqlx::types::Uuid,
) -> Result<Vec<String>, SettingsError> {
    sqlx::query_scalar(
        "select permission.name from role_permission \
         join permission on permission.id = role_permission.permission_id \
         where role_permission.role_id = $1 order by permission.name",
    )
    .bind(role_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))
}

async fn normalize_role_permissions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    guard: &Guard<SettingsManage>,
    requested: Vec<String>,
    existing: &[String],
) -> Result<Vec<String>, SettingsError> {
    let mut permissions = Vec::new();
    for permission in requested {
        if !permissions.contains(&permission) {
            permissions.push(permission);
        }
    }
    permissions.sort_unstable();
    if permissions.is_empty() {
        return Err(SettingsError::InvalidInput("permissions must not be empty".to_owned()));
    }

    let catalog: Vec<String> =
        sqlx::query_scalar("select name from permission where name = any($1)")
            .bind(&permissions)
            .fetch_all(&mut **tx)
            .await
            .map_err(|error| SettingsError::Database(error.to_string()))?;
    for permission in &permissions {
        if !catalog.contains(permission) {
            return Err(SettingsError::InvalidInput(format!("unknown permission `{permission}`")));
        }
        if !guard.holds_name(permission) && !existing.contains(permission) {
            return Err(SettingsError::InvalidInput(format!(
                "permission `{permission}` is not held by this principal"
            )));
        }
    }
    Ok(permissions)
}

async fn insert_role_permissions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    role_id: sqlx::types::Uuid,
    permissions: &[String],
) -> Result<(), SettingsError> {
    if permissions.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select $1, id from permission where name = any($2)",
    )
    .bind(role_id)
    .bind(permissions)
    .execute(&mut **tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;
    Ok(())
}

/// `true` when no group mapping joins a role carrying `settings.manage`.
async fn would_lock_out(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<bool, SettingsError> {
    sqlx::query_scalar(
        "select not exists ( \
           select 1 from group_role_mapping \
           join role_permission on role_permission.role_id = group_role_mapping.role_id \
           join permission on permission.id = role_permission.permission_id \
           where permission.name = $1 \
         )",
    )
    .bind(SettingsManage::NAME)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))
}

/// Serialises role-permission and group-mapping changes that can affect the
/// last administrator mapping.
async fn lock_role_administration(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), SettingsError> {
    sqlx::query(
        "select pg_advisory_xact_lock(hashtextextended('urm.settings.role_administration', 0))",
    )
    .execute(&mut **tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;
    Ok(())
}

#[utoipa::path(
    post,
    path = "/api/settings/roles",
    tag = "settings",
    security(("session" = [])),
    request_body = CreateRoleInput,
    responses(
        (status = 201, body = RoleSummary),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_role(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    axum::Json(input): axum::Json<CreateRoleInput>,
) -> Result<(StatusCode, axum::Json<RoleSummary>), SettingsError> {
    let name = input.name.trim().to_owned();
    validate_role_name(&name)?;
    if is_builtin_role(&name) {
        return Err(SettingsError::Conflict(format!("role `{name}` is built in")));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    let permissions = normalize_role_permissions(&mut tx, &guard, input.permissions, &[]).await?;
    let role_id: sqlx::types::Uuid =
        match sqlx::query_scalar("insert into role (name) values ($1) returning id")
            .bind(&name)
            .fetch_one(&mut *tx)
            .await
        {
            Ok(role_id) => role_id,
            Err(error) if is_unique_violation(&error) => {
                return Err(SettingsError::Conflict(format!("role `{name}` already exists")));
            }
            Err(error) => return Err(SettingsError::Database(error.to_string())),
        };
    insert_role_permissions(&mut tx, role_id, &permissions).await?;
    insert_audit_event(&mut tx, guard.principal_id, "settings.role.create", &name).await?;
    tx.commit().await.map_err(|error| SettingsError::Database(error.to_string()))?;

    Ok((StatusCode::CREATED, axum::Json(RoleSummary { name, permissions, builtin: false })))
}

#[utoipa::path(
    put,
    path = "/api/settings/roles/{name}",
    tag = "settings",
    security(("session" = [])),
    params(("name" = String, Path, description = "Role name")),
    request_body = UpdateRolePermissionsInput,
    responses(
        (status = 200, body = RoleSummary),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn update_role(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Path(name): Path<String>,
    axum::Json(input): axum::Json<UpdateRolePermissionsInput>,
) -> Result<axum::Json<RoleSummary>, SettingsError> {
    let name = name.trim().to_owned();
    validate_role_name(&name)?;
    if is_builtin_role(&name) {
        return Err(SettingsError::InvalidInput(format!(
            "role `{name}` is built in and cannot be changed"
        )));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    lock_role_administration(&mut tx).await?;
    let role_id = role_id_by_name(&mut tx, &name).await?;
    let existing = role_permissions(&mut tx, role_id).await?;
    let permissions =
        normalize_role_permissions(&mut tx, &guard, input.permissions, &existing).await?;
    let was_mapped: bool =
        sqlx::query_scalar("select exists (select 1 from group_role_mapping where role_id = $1)")
            .bind(role_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| SettingsError::Database(error.to_string()))?;
    let lost_admin = existing.iter().any(|permission| permission == SettingsManage::NAME)
        && !permissions.iter().any(|permission| permission == SettingsManage::NAME);

    sqlx::query("delete from role_permission where role_id = $1")
        .bind(role_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| SettingsError::Database(error.to_string()))?;
    insert_role_permissions(&mut tx, role_id, &permissions).await?;
    if was_mapped && lost_admin && would_lock_out(&mut tx).await? {
        tx.rollback().await.map_err(|error| SettingsError::Database(error.to_string()))?;
        return Err(SettingsError::WouldLockOut);
    }
    insert_audit_event(&mut tx, guard.principal_id, "settings.role.update", &name).await?;
    tx.commit().await.map_err(|error| SettingsError::Database(error.to_string()))?;

    Ok(axum::Json(RoleSummary { name, permissions, builtin: false }))
}

#[utoipa::path(
    delete,
    path = "/api/settings/roles/{name}",
    tag = "settings",
    security(("session" = [])),
    params(("name" = String, Path, description = "Role name")),
    responses(
        (status = 204, description = "Role deleted"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn delete_role(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    Path(name): Path<String>,
) -> Result<StatusCode, SettingsError> {
    let name = name.trim().to_owned();
    validate_role_name(&name)?;
    if is_builtin_role(&name) {
        return Err(SettingsError::InvalidInput(format!(
            "role `{name}` is built in and cannot be deleted"
        )));
    }

    let mut tx =
        state.pool.begin().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    let role_id = role_id_by_name(&mut tx, &name).await?;
    let in_use: bool = sqlx::query_scalar(
        "select exists (select 1 from group_role_mapping where role_id = $1) \
         or exists ( \
           select 1 from run_decision_wait \
           where status = 'waiting' \
             and assignees @> jsonb_build_array(jsonb_build_object('kind', 'role', 'name', $2)) \
         ) \
         or exists ( \
           select 1 from template \
           where body::text ~ ('(^|[\\\", ])role:' || $2 || '([\\\", ]|$)') \
              or coalesce(execution_manifest::text, '') ~ ('(^|[\\\", ])role:' || $2 || '([\\\", ]|$)') \
         ) \
         or exists ( \
           select 1 from template_run_request \
           where status in ('pending', 'started') \
             and (body::text ~ ('(^|[\\\", ])role:' || $2 || '([\\\", ]|$)') \
                  or execution_manifest::text ~ ('(^|[\\\", ])role:' || $2 || '([\\\", ]|$)')) \
         )",
    )
    .bind(role_id)
    .bind(&name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;
    if in_use {
        return Err(SettingsError::Conflict(format!(
            "role `{name}` is assigned to a group, an open approval, or a template"
        )));
    }
    if let Err(error) =
        sqlx::query("delete from role where id = $1").bind(role_id).execute(&mut *tx).await
    {
        if crate::is_reference_violation(&error) {
            return Err(SettingsError::Conflict(format!("role `{name}` is assigned to a group")));
        }
        return Err(SettingsError::Database(error.to_string()));
    }
    insert_audit_event(&mut tx, guard.principal_id, "settings.role.delete", &name).await?;
    tx.commit().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Rejects a blank, `=`-bearing (see `insert_audit_event`'s target format
/// below) or duplicated `group_name` before anything touches the database.
fn validate_desired_mappings(desired: &[GroupRoleMapping]) -> Result<(), SettingsError> {
    let mut seen_groups = BTreeSet::new();
    for mapping in desired {
        if mapping.group_name.trim().is_empty() {
            return Err(SettingsError::InvalidInput("group_name must not be blank".to_owned()));
        }
        if mapping.group_name.chars().count() > 255 {
            return Err(SettingsError::InvalidInput(
                "group_name must be at most 255 characters".to_owned(),
            ));
        }
        if mapping.group_name.trim() != mapping.group_name {
            return Err(SettingsError::InvalidInput(
                "group_name must not have surrounding whitespace".to_owned(),
            ));
        }
        if mapping.role.trim().is_empty() {
            return Err(SettingsError::InvalidInput("role must not be blank".to_owned()));
        }
        if mapping.group_name.contains('=') {
            return Err(SettingsError::InvalidInput("group_name must not contain `=`".to_owned()));
        }
        if !seen_groups.insert(mapping.group_name.to_lowercase()) {
            return Err(SettingsError::DuplicateGroup(format!(
                "group_name `{}` is repeated in the request",
                mapping.group_name
            )));
        }
    }
    Ok(())
}

#[utoipa::path(
    put,
    path = "/api/settings/group-role-mappings",
    tag = "settings",
    security(("session" = [])),
    request_body = [GroupRoleMapping],
    responses(
        (status = 200, body = [GroupRoleMapping]),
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
pub(crate) async fn put_group_role_mappings(
    State(state): State<AppState>,
    guard: Guard<SettingsManage>,
    axum::Json(desired): axum::Json<Vec<GroupRoleMapping>>,
) -> Result<axum::Json<Vec<GroupRoleMapping>>, SettingsError> {
    validate_desired_mappings(&desired)?;

    let mut tx =
        state.pool.begin().await.map_err(|error| SettingsError::Database(error.to_string()))?;
    lock_role_administration(&mut tx).await?;

    let role_ids = resolve_mapping_role_ids(&mut tx, &desired).await?;

    let current = current_mappings_conn(&mut tx).await.map_err(SettingsError::Database)?;
    let current_by_group: BTreeMap<&str, &str> =
        current.iter().map(|m| (m.group_name.as_str(), m.role.as_str())).collect();
    let desired_by_group: BTreeMap<&str, &str> =
        desired.iter().map(|m| (m.group_name.as_str(), m.role.as_str())).collect();

    for mapping in &desired {
        if current_by_group.get(mapping.group_name.as_str()) == Some(&mapping.role.as_str()) {
            continue;
        }
        upsert_mapping(&mut tx, guard.principal_id, mapping, role_ids[&mapping.role]).await?;
    }

    for group_name in current_by_group.keys() {
        if desired_by_group.contains_key(group_name) {
            continue;
        }
        remove_mapping(&mut tx, guard.principal_id, group_name).await?;
    }

    // This only proves some `group_role_mapping` row still joins to a role
    // carrying `settings.manage` — it does not check that any real principal
    // is actually a member of that group. Renaming the last such row's
    // `group_name` to one nobody belongs to still passes this check and
    // still locks every admin out in practice.
    if would_lock_out(&mut tx).await? {
        tx.rollback().await.map_err(|error| SettingsError::Database(error.to_string()))?;
        return Err(SettingsError::WouldLockOut);
    }

    tx.commit().await.map_err(|error| SettingsError::Database(error.to_string()))?;

    let mappings = current_mappings_pool(&state.pool).await.map_err(SettingsError::Database)?;
    Ok(axum::Json(mappings))
}

/// Resolves the `role` rows the desired mappings name, refusing a name absent
/// from the catalogue. Split out of [`put_group_role_mappings`] so the handler
/// stays below `clippy::cognitive_complexity`.
async fn resolve_mapping_role_ids(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    desired: &[GroupRoleMapping],
) -> Result<BTreeMap<String, sqlx::types::Uuid>, SettingsError> {
    let role_names: BTreeSet<&str> = desired.iter().map(|m| m.role.as_str()).collect();
    let role_ids: BTreeMap<String, sqlx::types::Uuid> = if role_names.is_empty() {
        BTreeMap::new()
    } else {
        let names: Vec<&str> = role_names.iter().copied().collect();
        sqlx::query("select id, name from role where name = any($1)")
            .bind(&names)
            .fetch_all(&mut **tx)
            .await
            .map_err(|error| SettingsError::Database(error.to_string()))?
            .into_iter()
            .map(|row| (row.get::<String, _>("name"), row.get::<sqlx::types::Uuid, _>("id")))
            .collect()
    };
    for name in &role_names {
        if !role_ids.contains_key(*name) {
            return Err(SettingsError::InvalidInput(format!("unknown role `{name}`")));
        }
    }
    Ok(role_ids)
}

/// Writes one desired mapping whose stored role differs, with its audit row.
async fn upsert_mapping(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal_id: sqlx::types::Uuid,
    mapping: &GroupRoleMapping,
    role_id: sqlx::types::Uuid,
) -> Result<(), SettingsError> {
    sqlx::query(
        "insert into group_role_mapping (group_name, role_id) values ($1, $2) \
         on conflict (group_name) do update set role_id = excluded.role_id",
    )
    .bind(&mapping.group_name)
    .bind(role_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| SettingsError::Database(error.to_string()))?;

    insert_audit_event(
        tx,
        principal_id,
        "settings.group_role_mapping.set",
        &format!("{}={}", mapping.group_name, mapping.role),
    )
    .await
}

/// Deletes one stored mapping the request no longer names, with its audit row.
async fn remove_mapping(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal_id: sqlx::types::Uuid,
    group_name: &str,
) -> Result<(), SettingsError> {
    sqlx::query("delete from group_role_mapping where group_name = $1")
        .bind(group_name)
        .execute(&mut **tx)
        .await
        .map_err(|error| SettingsError::Database(error.to_string()))?;

    insert_audit_event(tx, principal_id, "settings.group_role_mapping.remove", group_name).await
}

async fn current_mappings_pool(pool: &sqlx::PgPool) -> Result<Vec<GroupRoleMapping>, String> {
    let rows =
        group_role_mapping_query().fetch_all(pool).await.map_err(|error| error.to_string())?;
    Ok(rows_to_mappings(rows))
}

async fn current_mappings_conn(
    conn: &mut sqlx::PgConnection,
) -> Result<Vec<GroupRoleMapping>, String> {
    let rows =
        group_role_mapping_query().fetch_all(conn).await.map_err(|error| error.to_string())?;
    Ok(rows_to_mappings(rows))
}

fn group_role_mapping_query()
-> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(
        "select group_role_mapping.group_name, role.name as role \
         from group_role_mapping join role on role.id = group_role_mapping.role_id \
         order by group_role_mapping.group_name",
    )
}

fn rows_to_mappings(rows: Vec<sqlx::postgres::PgRow>) -> Vec<GroupRoleMapping> {
    rows.into_iter()
        .map(|row| GroupRoleMapping { group_name: row.get("group_name"), role: row.get("role") })
        .collect()
}

async fn insert_audit_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_principal_id: sqlx::types::Uuid,
    action: &str,
    target: &str,
) -> Result<(), SettingsError> {
    sqlx::query("insert into audit_event (actor_principal_id, action, target) values ($1, $2, $3)")
        .bind(actor_principal_id)
        .bind(action)
        .bind(target)
        .execute(&mut **tx)
        .await
        .map_err(|error| SettingsError::Database(error.to_string()))?;
    Ok(())
}

#[derive(Debug)]
pub(crate) enum SettingsError {
    InvalidInput(String),
    DuplicateGroup(String),
    WouldLockOut,
    Conflict(String),
    NotFound(String),
    Database(String),
}

impl IntoResponse for SettingsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::DuplicateGroup(detail) | Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::WouldLockOut => (
                StatusCode::CONFLICT,
                "this change would leave no group mapped to a role with settings.manage".to_owned(),
            ),
            Self::NotFound(detail) => (StatusCode::NOT_FOUND, detail),
            Self::Database(detail) => {
                warn!(%detail, "settings database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}
