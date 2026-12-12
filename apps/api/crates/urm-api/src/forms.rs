//! Current named form schemas, guarded by optimistic revisions.
//!
//! The catalog list filters server-side through the `filters` query parameter
//! (`crate::table_filters`) on the columns the table shows, and the same
//! predicate feeds the COUNT and the page so `total` counts the filtered set.

use crate::{
    AppState,
    form_schema::{self, FormViolation},
    rbac::{Guard, TemplatesPublish},
    secrets::insert_audit_event,
    table_filters::{Field, Filters, Kind},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder, Row as _, types::Uuid};
use tracing::warn;
use utoipa::ToSchema;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/forms", get(list_forms).post(create_form))
        .route("/api/forms/{name}", get(get_form).put(update_form).delete(delete_form))
        .route("/api/forms/{name}/publish", post(publish_form))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListFormsQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    /// Column filters as one JSON object; see [`FILTER_FIELDS`].
    filters: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct FormSummary {
    id: String,
    name: String,
    title: String,
    revision: i64,
    published: bool,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: time::OffsetDateTime,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct FormList {
    items: Vec<FormSummary>,
    total: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct FormDetail {
    id: String,
    name: String,
    title: String,
    revision: i64,
    published: bool,
    schema: Value,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: time::OffsetDateTime,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateFormInput {
    name: String,
    schema: Value,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateFormInput {
    schema: Value,
    expected_revision: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishFormInput {
    expected_revision: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct FormViolations {
    violations: Vec<FormViolation>,
    message: String,
}

fn invalid_input(message: impl Into<String>) -> FormsError {
    FormsError::InvalidInput(FormViolations { violations: Vec::new(), message: message.into() })
}
fn validated(schema: &Value) -> Result<(), FormsError> {
    form_schema::validate_form_schema(schema).map_err(|violations| {
        let message = violations
            .first()
            .map_or_else(|| "form schema is not valid".to_owned(), |item| item.message.clone());
        FormsError::SchemaRejected(FormViolations { violations, message })
    })
}
fn require_revision(revision: i64) -> Result<(), FormsError> {
    if revision > 0 { Ok(()) } else { Err(invalid_input("expected_revision must be positive")) }
}
fn check_revision(row: &sqlx::postgres::PgRow, revision: i64) -> Result<(), FormsError> {
    if row.get::<i64, _>("revision") == revision {
        Ok(())
    } else {
        Err(FormsError::RevisionConflict)
    }
}
fn detail(row: &sqlx::postgres::PgRow) -> FormDetail {
    let schema: Value = row.get("schema");
    FormDetail {
        id: row.get::<Uuid, _>("id").to_string(),
        name: row.get("name"),
        title: title(&schema),
        revision: row.get("revision"),
        published: row.get("published"),
        schema,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}
fn title(schema: &Value) -> String {
    schema["title"].as_str().unwrap_or_default().to_owned()
}
async fn lock_form(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
) -> Result<sqlx::postgres::PgRow, FormsError> {
    sqlx::query("select * from form where name=$1 for update")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(FormsError::NotFound)
}
async fn publication_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), FormsError> {
    crate::execution_manifest::lock_publication(tx)
        .await
        .map_err(|error| FormsError::Database(error.to_string()))
}

const FORM_STATES: &[&str] = &["published", "draft"];

// ECMAScript trim whitespace: a whitespace-only title displays the form name.
const TITLE_EXPRESSION: &str = r"coalesce(nullif(btrim(form.schema->>'title',
     U&'\0009\000A\000B\000C\000D\0020\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\2028\2029\202F\205F\3000\FEFF'), ''), form.name)";

/// The columns the catalog table offers, keyed by its own column ids. Any other
/// column is rejected before SQL, and every expression is a `'static` fragment
/// of this module.
///
/// `state` is the same published/draft pair the status pill shows, and
/// `changed` is the UTC calendar day of `updated_at`.
const FILTER_FIELDS: &[Field] = &[
    Field { name: "title", expression: TITLE_EXPRESSION, kind: Kind::Text },
    Field { name: "name", expression: "form.name", kind: Kind::Text },
    Field {
        name: "state",
        expression: "case when form.published then 'published' else 'draft' end",
        kind: Kind::Enum(FORM_STATES),
    },
    Field {
        name: "changed",
        expression: "(form.updated_at at time zone 'utc')::date",
        kind: Kind::Date,
    },
];

#[utoipa::path(get, path = "/api/forms", tag = "forms", security(("session" = [])),
    params(("limit" = Option<i64>, Query), ("offset" = Option<i64>, Query),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`title`, `name`, `state`, `changed`) with optional `text`, `values`, `from` and `to` members; applied to `total` as well as the page")),
    responses((status = 200, body = FormList), (status = 400, body = FormViolations)))]
pub(crate) async fn list_forms(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
    Query(query): Query<ListFormsQuery>,
) -> Result<Json<FormList>, FormsError> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > 10_000 {
        return Err(invalid_input("offset must be at most 10000"));
    }
    // Validated before the transaction opens: an unknown column, operator or
    // value never reaches Postgres.
    let filters = Filters::parse(query.filters.as_deref(), FILTER_FIELDS).map_err(invalid_input)?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await?;
    // `where true` anchors the filter's conjuncts; both statements push the
    // same predicate so `total` and the page cannot select different rows.
    let mut count = QueryBuilder::<Postgres>::new("select count(*) from form where true");
    filters.push(&mut count);
    let total: i64 = count.build_query_scalar::<i64>().fetch_one(&mut *tx).await?;
    let mut rows_query = QueryBuilder::<Postgres>::new("select * from form where true");
    filters.push(&mut rows_query);
    rows_query.push(" order by name limit ").push_bind(limit).push(" offset ").push_bind(offset);
    let rows = rows_query.build().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let items = rows
        .iter()
        .map(|row| {
            let d = detail(row);
            FormSummary {
                id: d.id,
                name: d.name,
                title: d.title,
                revision: d.revision,
                published: d.published,
                updated_at: d.updated_at,
            }
        })
        .collect();
    Ok(Json(FormList { items, total }))
}

#[utoipa::path(post, path = "/api/forms", tag = "forms", security(("session" = [])),
    request_body = CreateFormInput, responses((status = 201, body = FormDetail), (status = 422, body = FormViolations)))]
pub(crate) async fn create_form(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Json(input): Json<CreateFormInput>,
) -> Result<(StatusCode, Json<FormDetail>), FormsError> {
    if let Some(problem) = crate::slug::slug_problem(&input.name) {
        return Err(invalid_input(problem));
    }
    validated(&input.schema)?;
    let mut tx = state.pool.begin().await?;
    publication_lock(&mut tx).await?;
    let row = sqlx::query("insert into form (name,schema) values ($1,$2) returning *")
        .bind(&input.name)
        .bind(&input.schema)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| {
            if error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref()
                == Some("23505")
            {
                FormsError::AlreadyExists
            } else {
                FormsError::from(error)
            }
        })?;
    insert_audit_event(&mut tx, guard.principal_id, "form.create", &input.name)
        .await
        .map_err(|error| FormsError::Database(error.to_string()))?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(detail(&row))))
}

#[utoipa::path(get, path = "/api/forms/{name}", tag = "forms", security(("session" = [])),
    params(("name" = String, Path)), responses((status = 200, body = FormDetail), (status = 404, body = String)))]
pub(crate) async fn get_form(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
) -> Result<Json<FormDetail>, FormsError> {
    let row = sqlx::query("select * from form where name=$1")
        .bind(&name)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(FormsError::NotFound)?;
    Ok(Json(detail(&row)))
}

#[utoipa::path(put, path = "/api/forms/{name}", tag = "forms", security(("session" = [])),
    params(("name" = String, Path)), request_body = UpdateFormInput,
    responses((status = 200, body = FormDetail), (status = 409, body = String), (status = 422, body = FormViolations)))]
pub(crate) async fn update_form(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
    Json(input): Json<UpdateFormInput>,
) -> Result<Json<FormDetail>, FormsError> {
    require_revision(input.expected_revision)?;
    validated(&input.schema)?;
    let mut tx = state.pool.begin().await?;
    publication_lock(&mut tx).await?;
    let current = lock_form(&mut tx, &name).await?;
    check_revision(&current, input.expected_revision)?;
    if current.get::<Value, _>("schema") == input.schema {
        return Ok(Json(detail(&current)));
    }
    let row = sqlx::query("update form set schema=$2,revision=revision+1,published=false,updated_at=clock_timestamp() where name=$1 returning *")
        .bind(&name).bind(&input.schema).fetch_one(&mut *tx).await?;
    insert_audit_event(&mut tx, guard.principal_id, "form.update", &name)
        .await
        .map_err(|error| FormsError::Database(error.to_string()))?;
    tx.commit().await?;
    Ok(Json(detail(&row)))
}

#[utoipa::path(post, path = "/api/forms/{name}/publish", tag = "forms", security(("session" = [])),
    params(("name" = String, Path)), request_body = PublishFormInput,
    responses((status = 200, body = FormDetail), (status = 409, body = String)))]
pub(crate) async fn publish_form(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
    Json(input): Json<PublishFormInput>,
) -> Result<Json<FormDetail>, FormsError> {
    require_revision(input.expected_revision)?;
    let mut tx = state.pool.begin().await?;
    publication_lock(&mut tx).await?;
    let current = lock_form(&mut tx, &name).await?;
    check_revision(&current, input.expected_revision)?;
    if current.get::<bool, _>("published") {
        return Ok(Json(detail(&current)));
    }
    validated(&current.get::<Value, _>("schema"))?;
    let row = sqlx::query("update form set published=true,revision=revision+1,updated_at=clock_timestamp() where name=$1 returning *")
        .bind(&name).fetch_one(&mut *tx).await?;
    insert_audit_event(&mut tx, guard.principal_id, "form.publish", &name)
        .await
        .map_err(|error| FormsError::Database(error.to_string()))?;
    tx.commit().await?;
    Ok(Json(detail(&row)))
}

#[utoipa::path(delete, path = "/api/forms/{name}", tag = "forms", security(("session" = [])),
    params(("name" = String, Path)), responses((status = 204), (status = 404, body = String)))]
pub(crate) async fn delete_form(
    State(state): State<AppState>,
    guard: Guard<TemplatesPublish>,
    Path(name): Path<String>,
) -> Result<StatusCode, FormsError> {
    let mut tx = state.pool.begin().await?;
    publication_lock(&mut tx).await?;
    if sqlx::query("delete from form where name=$1")
        .bind(&name)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 0
    {
        return Err(FormsError::NotFound);
    }
    insert_audit_event(&mut tx, guard.principal_id, "form.delete", &name)
        .await
        .map_err(|error| FormsError::Database(error.to_string()))?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug)]
pub(crate) enum FormsError {
    InvalidInput(FormViolations),
    SchemaRejected(FormViolations),
    AlreadyExists,
    NotFound,
    RevisionConflict,
    Database(String),
}
impl From<sqlx::Error> for FormsError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.to_string())
    }
}
impl IntoResponse for FormsError {
    fn into_response(self) -> axum::response::Response {
        match self {
            Self::InvalidInput(body) => (StatusCode::BAD_REQUEST, Json(body)).into_response(),
            Self::SchemaRejected(body) => {
                (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
            }
            Self::AlreadyExists => {
                (StatusCode::CONFLICT, "a form with this name already exists").into_response()
            }
            Self::NotFound => (StatusCode::NOT_FOUND, "no form with this name").into_response(),
            Self::RevisionConflict => {
                (StatusCode::CONFLICT, "the form changed since it was read").into_response()
            }
            Self::Database(detail) => {
                warn!(%detail,"forms database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
            }
        }
    }
}
