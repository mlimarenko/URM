//! Синхронизация канонического каталога шаблонов.
//!
//! Единственный источник правды — каталог `templates/*.json` в корне
//! репозитория. Образ API кладёт его в `URM_API_CATALOG_DIR` (по умолчанию
//! `/app/catalog`) из того же контекста сборки, а не копией, сделанной
//! руками; второго JSON, поддерживаемого в коде, в БД или в `GitOps`, нет.
//! Каждое системное имя владеет одной текущей строкой. Изменение тела или
//! executable pins заменяет её; совпадение не меняет ревизию.
//!
//! `PostgreSQL` принадлежит только API: воркер не пишет в базу, он лишь
//! запускает синхронизацию через `POST /internal/catalog/sync`. Поэтому
//! границей записи остаётся API, и каждый документ коммитится отдельно —
//! отклонённый документ не откатывает соседние.
//!
//! До любой записи документ проходит ворота `graph::validate_with_catalog` в
//! той же транзакции: отсутствующее действие или схема отклоняют шаблон
//! fail-closed раньше публикации.

use std::{ffi::OsStr, fmt, fs, path::Path};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Row as _};
use tracing::warn;

use crate::{graph, secrets::insert_system_audit_event};

/// The audit action every catalog write is recorded under.
const AUDIT_ACTION: &str = "template.catalog.publish";

/// What happened to one catalog document during a sync.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CatalogOutcome {
    /// A current published definition was created.
    Created,
    /// Current content, publication state or executable pins changed.
    Updated,
    /// Current body and pins match; nothing written.
    Unchanged,
    /// The document was refused; nothing was written.
    Rejected,
}

/// One document outcome with its current optimistic revision.
#[derive(Debug, Serialize)]
pub(crate) struct CatalogItem {
    pub(crate) name: String,
    pub(crate) status: CatalogOutcome,
    pub(crate) revision: Option<i64>,
    pub(crate) error: Option<String>,
}

/// The whole sync result, one item per catalog document in filename order.
#[derive(Debug, Serialize)]
pub(crate) struct CatalogReport {
    pub(crate) items: Vec<CatalogItem>,
}

/// A failure that aborts the whole sync: an unreadable catalog directory or a
/// database fault. A single malformed document is a [`CatalogOutcome::Rejected`]
/// item instead, never this error.
#[derive(Debug)]
pub(crate) enum CatalogError {
    Directory(String),
    Database(String),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(detail) | Self::Database(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for CatalogError {}

impl IntoResponse for CatalogError {
    fn into_response(self) -> Response {
        let detail = match self {
            Self::Directory(detail) | Self::Database(detail) => detail,
        };
        warn!(%detail, "internal: catalog sync failed");
        (StatusCode::INTERNAL_SERVER_ERROR, format!("catalog sync failed: {detail}"))
            .into_response()
    }
}

/// Synchronises every `*.json` document in `dir` into the templates tables.
///
/// Files are processed in filename order; each document commits (or is
/// rejected) on its own transaction. An unreadable directory fails the whole
/// call before anything is written.
pub(crate) async fn sync(pool: &PgPool, dir: &Path) -> Result<CatalogReport, CatalogError> {
    let paths = catalog_paths(dir)?;
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        items.push(sync_document(pool, &path).await?);
    }
    Ok(CatalogReport { items })
}

/// Every `*.json` file directly under `dir`, sorted by path (equivalent to
/// filename order within one directory). The directory itself must be
/// readable; an unreadable entry is an unreadable directory.
pub(crate) fn catalog_paths(dir: &Path) -> Result<Vec<std::path::PathBuf>, CatalogError> {
    let entries = fs::read_dir(dir).map_err(|error| {
        CatalogError::Directory(format!(
            "reading catalog directory {} failed: {error}",
            dir.display()
        ))
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            CatalogError::Directory(format!(
                "reading an entry of catalog directory {} failed: {error}",
                dir.display()
            ))
        })?;
        let path = entry.path();
        if path.extension().and_then(OsStr::to_str) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Reads, parses and syncs one document. A malformed or unreadable file
/// becomes a rejected item; the rest of the catalog still runs.
async fn sync_document(pool: &PgPool, path: &Path) -> Result<CatalogItem, CatalogError> {
    let Some(name) = path.file_stem().and_then(OsStr::to_str).map(str::to_owned) else {
        return Ok(rejected(String::new(), format!("{} has no usable file name", path.display())));
    };
    if let Some(problem) = crate::slug::slug_problem(&name) {
        return Ok(rejected(name, problem));
    }
    let source = match read_source(path) {
        Ok(source) => source,
        Err(message) => return Ok(rejected(name, message)),
    };
    sync_source(pool, &name, &source).await
}

/// Reads the file bytes and parses them as a JSON document on every call — the
/// directory is the source, so no content is cached between syncs.
fn read_source(path: &Path) -> Result<Value, String> {
    let bytes =
        fs::read(path).map_err(|error| format!("reading {} failed: {error}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("parsing {} as JSON failed: {error}", path.display()))
}

/// The per-document transaction: gate, resolve the template, write, audit,
/// commit. A rejected document rolls back and returns without writing.
async fn sync_source(
    pool: &PgPool,
    name: &str,
    source: &Value,
) -> Result<CatalogItem, CatalogError> {
    let mut tx = pool.begin().await.map_err(|error| database(&error))?;

    // One publication decision: `freeze_for_publication` locks the manifest
    // snapshot, validates the graph against it and returns the immutable
    // manifest. The document is rejected as a whole on any failure, writing
    // nothing.
    let manifest =
        match crate::execution_manifest::freeze_for_publication(&mut tx, name, source).await {
            Ok(manifest) => manifest,
            Err(crate::execution_manifest::FreezeError::Validation(violations)) => {
                tx.rollback().await.map_err(|error| database(&error))?;
                return Ok(rejected(name.to_owned(), graph::violations_message(&violations)));
            }
            Err(crate::execution_manifest::FreezeError::Rejected(message)) => {
                tx.rollback().await.map_err(|error| database(&error))?;
                return Ok(rejected(name.to_owned(), message));
            }
            Err(crate::execution_manifest::FreezeError::Database(message)) => {
                tx.rollback().await.map_err(|error| database(&error))?;
                return Err(CatalogError::Database(message));
            }
        };

    let template_id: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select id from template where name = $1 for update")
            .bind(name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| database(&error))?;

    let step = match template_id {
        None => create_template(&mut tx, name, source, &manifest).await?,
        Some(template_id) => {
            resolve_existing(&mut tx, template_id, name, source, &manifest).await?
        }
    };

    if step.wrote {
        insert_system_audit_event(&mut tx, AUDIT_ACTION, name)
            .await
            .map_err(|error| CatalogError::Database(error.to_string()))?;
        tx.commit().await.map_err(|error| database(&error))?;
    } else {
        tx.rollback().await.map_err(|error| database(&error))?;
    }

    Ok(CatalogItem {
        name: name.to_owned(),
        status: step.status,
        revision: step.revision,
        error: step.error,
    })
}

async fn create_template(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    source: &Value,
    manifest: &Value,
) -> Result<SyncStep, CatalogError> {
    sqlx::query(
        "insert into template (name,body,published,execution_manifest) values ($1,$2,true,$3)",
    )
    .bind(name)
    .bind(source)
    .bind(manifest)
    .execute(&mut **tx)
    .await
    .map_err(|error| database(&error))?;
    Ok(SyncStep { status: CatalogOutcome::Created, revision: Some(1), error: None, wrote: true })
}

async fn resolve_existing(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    template_id: sqlx::types::Uuid,
    _name: &str,
    source: &Value,
    manifest: &Value,
) -> Result<SyncStep, CatalogError> {
    let row =
        sqlx::query("select revision,published,body,execution_manifest from template where id=$1")
            .bind(template_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| database(&error))?;
    let revision: i64 = row.get("revision");
    if row.get::<Value, _>("body") == *source
        && row.get::<bool, _>("published")
        && row.get::<Option<Value>, _>("execution_manifest").as_ref() == Some(manifest)
    {
        return Ok(SyncStep {
            status: CatalogOutcome::Unchanged,
            revision: Some(revision),
            error: None,
            wrote: false,
        });
    }
    let next = sqlx::query_scalar(
        "update template set body=$2,published=true,execution_manifest=$3, \
        revision=revision+1,updated_at=clock_timestamp() where id=$1 returning revision",
    )
    .bind(template_id)
    .bind(source)
    .bind(manifest)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| database(&error))?;
    Ok(SyncStep { status: CatalogOutcome::Updated, revision: Some(next), error: None, wrote: true })
}

fn rejected(name: String, error: String) -> CatalogItem {
    CatalogItem { name, status: CatalogOutcome::Rejected, revision: None, error: Some(error) }
}

fn database(error: &sqlx::Error) -> CatalogError {
    CatalogError::Database(error.to_string())
}

/// The outcome of one document's transaction, before it is mapped to a
/// [`CatalogItem`]: `wrote` decides between commit+audit and rollback.
struct SyncStep {
    status: CatalogOutcome,
    revision: Option<i64>,
    error: Option<String>,
    wrote: bool,
}
