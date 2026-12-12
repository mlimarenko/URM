//! Результаты выполнения внешних инструментов шага (URM-121, срез API).
//!
//! Воркер сдаёт захваченный, уже замаскированный stdout/stderr внутренним
//! маршрутом `POST /internal/journal/steps/{step_id}/tools`
//! (`migrations/0001_init.sql`); браузер читает их тремя публичными
//! маршрутами за тем же `runs.read`, что и журнал шага, а `DELETE` — за
//! отдельным `runs.tools.cleanup`. Модуль владеет и приёмом, и чтением, и
//! Очисткой владеет `run_payloads`: результаты и дочерние файлы используют
//! один забор попытки и учитывают забор всего запуска.
//!
//! Инварианты, которые держит именно эта граница:
//! - `invocation` — глобальный порядковый номер 1..=64 внутри
//!   `(run, step, attempt)`; тот же первичный ключ обслуживает порядок чтения.
//! - каждый поток не длиннее 65536 байт UTF-8 и без NUL; маскировка может
//!   удлинить текст, поэтому предел проверяется здесь, а не у воркера.
//! - приём идемпотентен по идентичности: точный повтор не создаёт строку
//!   (`accepted` его не считает), а та же идентичность с другим содержимым —
//!   `409`. Весь батч атомарен, включая валидацию и конфликты.
//! - очистка ставит прочный забор: любой поздний повтор после очистки получает
//!   `410` и не воскрешает данные; оба писателя берут блокировку той же строки
//!   `run_step` до проверки забора.

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, postgres::PgRow};
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    internal::InternalState,
    rbac::{Guard, RunsRead, RunsToolsCleanup},
};

pub(crate) mod artifacts;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/runs/{id}/steps/{step_id}/tools",
            get(list_run_tool_results).delete(delete_run_tool_results),
        )
        .route(
            "/api/runs/{id}/steps/{step_id}/tools/{invocation}/output",
            get(download_run_tool_output),
        )
        .route(
            "/api/runs/{id}/steps/{step_id}/tools/{invocation}/artifacts/{ordinal}",
            get(artifacts::download_run_tool_artifact),
        )
}

/// Глобальный предел порядкового номера вызова в пределах
/// `(run, step, attempt)` — тот же, что в check-ограничении миграции.
const MAX_INVOCATION: i32 = 64;
/// Предел числа результатов в одном POST (батч 1..=4).
const MAX_BATCH: usize = 4;
/// Предел захваченного потока в байтах UTF-8 — гарантия границы API.
const MAX_STREAM_BYTES: usize = 64 * 1024;
/// Предел длины идентификатора инструмента.
const MAX_TOOL_CHARS: usize = 64;
/// Предел длины необязательного идентификатора провайдера.
const MAX_PROVIDER_CHARS: usize = 128;
/// Предел числа нормированных категорий ошибок захвата в одном результате.
const MAX_CAPTURE_ERRORS: usize = 16;

/// Конечный список нормированных категорий ошибок захвата — тот же, что у
/// воркера (`CAPTURE_ERROR_CATEGORIES`). Произвольный текст исключения сюда не
/// проходит: воркер нормализует неизвестное в `capture_failed`, а API отвергает
/// любое имя вне списка.
const CAPTURE_ERROR_CATEGORIES: [&str; 5] =
    ["capture_failed", "drain_timeout", "emit_failed", "reader_failed", "redact_failed"];

/// Допустимые исходы запуска инструмента. Неизвестное значение — 400 на
/// границе, а не молчаливая запись.
const OUTCOMES: [&str; 4] = ["completed", "timed_out", "canceled", "launch_failed"];

/// Исход запуска инструмента как публичное перечисление: SDK выводит
/// типизированный дискриминатор, а не произвольную строку. Значения провода —
/// те же, что в `OUTCOMES` и в check-ограничении миграции.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolOutcome {
    Completed,
    TimedOut,
    Canceled,
    LaunchFailed,
}

impl ToolOutcome {
    /// Разбирает сохранённое значение. Незнакомое — порча данных, а не вход:
    /// check-ограничение таблицы пропускает только эти четыре.
    fn from_stored(value: &str) -> Result<Self, RunToolsError> {
        match value {
            "completed" => Ok(Self::Completed),
            "timed_out" => Ok(Self::TimedOut),
            "canceled" => Ok(Self::Canceled),
            "launch_failed" => Ok(Self::LaunchFailed),
            other => Err(RunToolsError::Database(format!("stored outcome {other:?} is unknown"))),
        }
    }
}

/// `audit_event.action` скачивания захваченного потока.
const AUDIT_DOWNLOAD: &str = "run.tools.download";
/// Тело запроса воркерa: попытка, к которой относятся результаты, и сами
/// результаты. Батч длиной 1..=4.
#[derive(Debug, Deserialize)]
pub(crate) struct ToolResultsInput {
    attempt: i32,
    results: Vec<ToolResultInput>,
}

/// Один захваченный результат инструмента. Ни argv, ни env, ни имени команды,
/// ни cwd, ни учётных данных здесь нет и быть не может: у воркера их нет в
/// этом контракте, а поле `tool` — уже идентификатор из SDK.
//
// Пять булевых флагов — это и есть замороженный контракт провода (усечение,
// разрыв строки и отказ маскировки по каждому потоку); сворачивать их в
// перечисления значило бы переписать контракт, который сдаёт воркер.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Deserialize)]
struct ToolResultInput {
    invocation: i32,
    tool: String,
    #[serde(default)]
    provider: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    finished_at: time::OffsetDateTime,
    outcome: String,
    #[serde(default)]
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    #[serde(default)]
    stdout_truncated: bool,
    #[serde(default)]
    stderr_truncated: bool,
    #[serde(default)]
    stdout_line_split: bool,
    #[serde(default)]
    stderr_line_split: bool,
    #[serde(default)]
    redaction_gap: bool,
    /// Retry control: only irreversible removal of sensitive output is permitted.
    #[serde(default)]
    suppress_sensitive: bool,
    #[serde(default)]
    capture_errors: Vec<String>,
    #[serde(default)]
    artifacts: Vec<artifacts::ArtifactInput>,
}

/// Ответ на приём: сколько результатов реально вставлено. Точный повтор не
/// считается.
#[derive(Debug, Serialize)]
pub(crate) struct ToolResultsSummary {
    accepted: u64,
}

/// Query публичного чтения и `DELETE`: попытка обязательна и положительна.
#[derive(Debug, Deserialize)]
pub(crate) struct RunToolsAttemptQuery {
    #[serde(default)]
    attempt: Option<i32>,
}

/// Query скачивания: попытка и поток.
#[derive(Debug, Deserialize)]
pub(crate) struct RunToolOutputQuery {
    #[serde(default)]
    attempt: Option<i32>,
    #[serde(default)]
    stream: Option<String>,
}

/// Тело `DELETE`: подтверждение точным UUID запуска. Несовпадение — 400.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct DeleteRunToolResultsInput {
    confirm_run_id: String,
}

/// Сводка одного результата: все поля входа, кроме самих потоков, вместо них —
/// число сохранённых байт UTF-8. Файлы представлены только метаданными.
//
// Флаги те же, что в `ToolResultInput`: это зеркало замороженного контракта.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunToolResultSummary {
    invocation: i32,
    tool: String,
    provider: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    finished_at: time::OffsetDateTime,
    outcome: ToolOutcome,
    exit_code: Option<i32>,
    stdout_bytes: i32,
    stderr_bytes: i32,
    stdout_truncated: bool,
    stderr_truncated: bool,
    stdout_line_split: bool,
    stderr_line_split: bool,
    redaction_gap: bool,
    capture_errors: Vec<String>,
    artifacts: Vec<artifacts::RunToolArtifact>,
}

/// Страница результатов одной попытки одного шага. `cleaned_at` — метка очистки
/// попытки (`null`, если её не очищали): сама метка, без содержимого.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RunToolResultPage {
    run_id: String,
    step_id: String,
    attempt: i32,
    #[serde(with = "time::serde::rfc3339::option")]
    cleaned_at: Option<time::OffsetDateTime>,
    items: Vec<RunToolResultSummary>,
}

/// Ошибка приёма/чтения результатов. Одна словарная статья для внутренних и
/// публичных маршрутов — статус-коды у них общие (400/404/409/410/500).
#[derive(Debug)]
pub(crate) enum RunToolsError {
    InvalidInput(String),
    BodyTooLarge,
    RunNotFound,
    StepNotFound,
    ResultNotFound,
    Cleaned,
    Conflict(String),
    Database(String),
}

impl IntoResponse for RunToolsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::BodyTooLarge => {
                (StatusCode::PAYLOAD_TOO_LARGE, "tool result batch exceeds body limit".to_owned())
            }
            Self::RunNotFound => (StatusCode::NOT_FOUND, "no run with this id".to_owned()),
            Self::StepNotFound => {
                (StatusCode::NOT_FOUND, "no step with this id for this run".to_owned())
            }
            Self::ResultNotFound => {
                (StatusCode::NOT_FOUND, "no tool result at this invocation".to_owned())
            }
            Self::Cleaned => {
                (StatusCode::GONE, "tool results for this attempt were cleaned".to_owned())
            }
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::Database(detail) => {
                warn!(%detail, "run tools database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

/// Сводит `sqlx::Error` к внутренней ошибке 500, не утекая текстом наружу.
/// Один путь для каждого запроса модуля.
trait IntoRunTools<T> {
    fn db(self) -> Result<T, RunToolsError>;
}

impl<T> IntoRunTools<T> for Result<T, sqlx::Error> {
    fn db(self) -> Result<T, RunToolsError> {
        self.map_err(|error| RunToolsError::Database(error.to_string()))
    }
}

impl ToolResultInput {
    /// Проверяет одно поле результата. Неизвестное значение — 400, а не запись.
    fn validate(&self) -> Result<(), RunToolsError> {
        validate_invocation(self.invocation)?;
        if !bounded_name(&self.tool, MAX_TOOL_CHARS, false) {
            return Err(RunToolsError::InvalidInput(
                "tool must be a nonblank identifier without whitespace or control characters"
                    .to_owned(),
            ));
        }
        validate_provider(self.provider.as_deref())?;
        if self.finished_at < self.started_at {
            return Err(RunToolsError::InvalidInput(
                "finished_at must not precede started_at".to_owned(),
            ));
        }
        if !OUTCOMES.contains(&self.outcome.as_str()) {
            return Err(RunToolsError::InvalidInput(format!(
                "outcome must be one of {}",
                OUTCOMES.join(", ")
            )));
        }
        validate_exit_code(&self.outcome, self.exit_code)?;
        validate_stream("stdout", &self.stdout)?;
        validate_stream("stderr", &self.stderr)?;
        validate_capture_errors(&self.capture_errors)?;
        if self.suppress_sensitive
            && (!self.stdout.is_empty() || !self.stderr.is_empty() || !self.redaction_gap)
        {
            return Err(RunToolsError::InvalidInput(
                "sensitive suppression requires empty streams and redaction_gap".to_owned(),
            ));
        }
        Ok(())
    }
}

/// `invocation` в пределах `1..=MAX_INVOCATION`.
fn validate_invocation(invocation: i32) -> Result<(), RunToolsError> {
    if !(1..=MAX_INVOCATION).contains(&invocation) {
        return Err(RunToolsError::InvalidInput(format!(
            "invocation must be between 1 and {MAX_INVOCATION}"
        )));
    }
    Ok(())
}

/// Имя — непустое после trim, не длиннее `max_chars`, без управляющих
/// символов; пробелы запрещены, когда `allow_space` ложно.
fn bounded_name(value: &str, max_chars: usize, allow_space: bool) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= max_chars
        && !trimmed.chars().any(char::is_control)
        && (allow_space || !trimmed.chars().any(char::is_whitespace))
}

/// `provider` необязателен; когда задан — непустой без управляющих символов.
fn validate_provider(provider: Option<&str>) -> Result<(), RunToolsError> {
    if let Some(provider) = provider
        && !bounded_name(provider, MAX_PROVIDER_CHARS, true)
    {
        return Err(RunToolsError::InvalidInput(
            "provider must be a nonblank identifier of at most 128 characters".to_owned(),
        ));
    }
    Ok(())
}

/// Код выхода обязателен для `completed`/`timed_out` и отсутствует для
/// `canceled`/`launch_failed`.
fn validate_exit_code(outcome: &str, exit_code: Option<i32>) -> Result<(), RunToolsError> {
    let requires_code = matches!(outcome, "completed" | "timed_out");
    match (requires_code, exit_code) {
        (true, None) => Err(RunToolsError::InvalidInput(
            "exit_code is required for completed and timed_out".to_owned(),
        )),
        (false, Some(_)) => Err(RunToolsError::InvalidInput(
            "exit_code must be null for canceled and launch_failed".to_owned(),
        )),
        _ => Ok(()),
    }
}

/// Захваченный поток не длиннее `MAX_STREAM_BYTES` байт UTF-8 и без NUL.
fn validate_stream(label: &str, text: &str) -> Result<(), RunToolsError> {
    if text.len() > MAX_STREAM_BYTES {
        return Err(RunToolsError::InvalidInput(format!(
            "{label} must be at most {MAX_STREAM_BYTES} bytes of UTF-8"
        )));
    }
    if text.contains('\0') {
        return Err(RunToolsError::InvalidInput(format!("{label} must not contain a NUL byte")));
    }
    Ok(())
}

/// Категории ошибок захвата — конечный список нормированных имён, не текст
/// исключения. Незнакомое имя — 400 (весь батч отвергается атомарно).
fn validate_capture_errors(errors: &[String]) -> Result<(), RunToolsError> {
    if errors.len() > MAX_CAPTURE_ERRORS {
        return Err(RunToolsError::InvalidInput(format!(
            "at most {MAX_CAPTURE_ERRORS} capture_errors per result"
        )));
    }
    for category in errors {
        if !CAPTURE_ERROR_CATEGORIES.contains(&category.as_str()) {
            return Err(RunToolsError::InvalidInput(format!(
                "capture_errors must be one of {}",
                CAPTURE_ERROR_CATEGORIES.join(", ")
            )));
        }
    }
    Ok(())
}

/// Приводит момент к микросекундной точности — той, с которой Postgres хранит
/// `timestamptz`, чтобы точный повтор сравнивался как равный, а не как конфликт.
fn to_micros(instant: time::OffsetDateTime) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(
        instant.unix_timestamp_nanos().div_euclid(1000) * 1000,
    )
    .expect("a microsecond-truncated instant is representable")
}

fn normalized_provider(provider: Option<&str>) -> Option<String> {
    provider.map(str::trim).map(str::to_owned)
}

/// Atomic UUID-addressed ingestion with a durable cleanup fence.
pub(crate) async fn report_run_tool_results(
    State(state): State<InternalState>,
    Path(step): Path<String>,
    payload: Result<Json<ToolResultsInput>, JsonRejection>,
) -> Result<Json<ToolResultsSummary>, RunToolsError> {
    let Json(input) = payload.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            RunToolsError::BodyTooLarge
        } else {
            RunToolsError::InvalidInput("invalid tool result batch".to_owned())
        }
    })?;
    let step_id = parse_uuid(&step)?;
    if input.attempt < 1 || input.results.is_empty() || input.results.len() > MAX_BATCH {
        return Err(RunToolsError::InvalidInput("invalid attempt or tool batch size".to_owned()));
    }
    let attachments = input
        .results
        .iter()
        .map(|result| {
            result.validate()?;
            if result.suppress_sensitive {
                artifacts::validate_suppression(&result.artifacts)?;
            }
            artifacts::validate(&result.artifacts)
        })
        .collect::<Result<Vec<_>, RunToolsError>>()?;
    let mut tx = state.pool.begin().await.db()?;
    let run = crate::run_journal::lock_step(&mut tx, step_id).await.map_err(journal_error)?;
    crate::run_payloads::ensure_retained(&mut tx, run).await.map_err(journal_error)?;
    if fence_exists(&mut tx, step_id, input.attempt).await? {
        return Err(RunToolsError::Cleaned);
    }
    crate::run_journal::lock_attempt(&mut tx, step_id, input.attempt)
        .await
        .map_err(journal_error)?;
    let mut accepted = 0_u64;
    for (result, artifacts) in input.results.iter().zip(&attachments) {
        if store_result(&mut tx, step_id, input.attempt, result, artifacts).await? {
            accepted += 1;
        }
    }
    tx.commit().await.db()?;
    Ok(Json(ToolResultsSummary { accepted }))
}

fn journal_error(error: crate::internal::InternalError) -> RunToolsError {
    match error {
        crate::internal::InternalError::PayloadRemoved => RunToolsError::Cleaned,
        crate::internal::InternalError::UnknownRun
        | crate::internal::InternalError::RunNotFound => RunToolsError::RunNotFound,
        crate::internal::InternalError::UnknownStep => RunToolsError::StepNotFound,
        crate::internal::InternalError::Conflict(detail) => RunToolsError::Conflict(detail),
        crate::internal::InternalError::InvalidInput(detail) => RunToolsError::InvalidInput(detail),
        other => RunToolsError::Database(other.to_string()),
    }
}

async fn fence_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: sqlx::types::Uuid,
    attempt: i32,
) -> Result<bool, RunToolsError> {
    sqlx::query_scalar(
        "select exists(select 1 from run_step_tool_cleanup where step_id=$1 and attempt=$2)",
    )
    .bind(step_id)
    .bind(attempt)
    .fetch_one(&mut **tx)
    .await
    .db()
}

async fn store_result(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    result: &ToolResultInput,
    artifacts: &[artifacts::Artifact],
) -> Result<bool, RunToolsError> {
    let stored = sqlx::query(STORED_RESULT_QUERY)
        .bind(step_id)
        .bind(attempt)
        .bind(result.invocation)
        .fetch_optional(&mut **tx)
        .await
        .db()?;
    if let Some(row) = stored {
        if result.suppress_sensitive && result_metadata_matches(&row, result) {
            artifacts::suppress(tx, step_id, attempt, result.invocation, artifacts.len()).await?;
            sqlx::query(
                "update run_tool_result set stdout='',stderr='',redaction_gap=true \
                 where step_id=$1 and attempt=$2 and invocation=$3",
            )
            .bind(step_id)
            .bind(attempt)
            .bind(result.invocation)
            .execute(&mut **tx)
            .await
            .db()?;
            return Ok(false);
        }
        if result_matches(&row, result)
            && artifacts::matches(tx, step_id, attempt, result.invocation, artifacts).await?
        {
            return Ok(false);
        }
        return Err(RunToolsError::Conflict(format!(
            "invocation {} is already stored with different content",
            result.invocation
        )));
    }
    insert_result(tx, step_id, attempt, result).await?;
    artifacts::store(tx, step_id, attempt, result.invocation, artifacts).await?;
    Ok(true)
}

/// Сравнивает сохранённую строку с входом по всем полям, кроме идентичности.
fn result_matches(row: &PgRow, result: &ToolResultInput) -> bool {
    result_metadata_matches(row, result)
        && row.get::<String, _>("stdout") == result.stdout
        && row.get::<String, _>("stderr") == result.stderr
        && row.get::<bool, _>("redaction_gap") == result.redaction_gap
}

/// Safety suppression may remove content, but never rewrite execution metadata.
fn result_metadata_matches(row: &PgRow, result: &ToolResultInput) -> bool {
    row.get::<String, _>("tool") == result.tool.trim()
        && row.get::<Option<String>, _>("provider")
            == normalized_provider(result.provider.as_deref())
        && row.get::<time::OffsetDateTime, _>("started_at") == to_micros(result.started_at)
        && row.get::<time::OffsetDateTime, _>("finished_at") == to_micros(result.finished_at)
        && row.get::<String, _>("outcome") == result.outcome
        && row.get::<Option<i32>, _>("exit_code") == result.exit_code
        && row.get::<bool, _>("stdout_truncated") == result.stdout_truncated
        && row.get::<bool, _>("stderr_truncated") == result.stderr_truncated
        && row.get::<bool, _>("stdout_line_split") == result.stdout_line_split
        && row.get::<bool, _>("stderr_line_split") == result.stderr_line_split
        && row.get::<Vec<String>, _>("capture_errors") == result.capture_errors
}

async fn insert_result(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step_id: sqlx::types::Uuid,
    attempt: i32,
    result: &ToolResultInput,
) -> Result<(), RunToolsError> {
    sqlx::query(INSERT_RESULT_QUERY)
        .bind(step_id)
        .bind(attempt)
        .bind(result.invocation)
        .bind(result.tool.trim())
        .bind(normalized_provider(result.provider.as_deref()))
        .bind(to_micros(result.started_at))
        .bind(to_micros(result.finished_at))
        .bind(&result.outcome)
        .bind(result.exit_code)
        .bind(&result.stdout)
        .bind(&result.stderr)
        .bind(result.stdout_truncated)
        .bind(result.stderr_truncated)
        .bind(result.stdout_line_split)
        .bind(result.stderr_line_split)
        .bind(result.redaction_gap)
        .bind(result.capture_errors.clone())
        .execute(&mut **tx)
        .await
        .db()?;
    Ok(())
}

/// `GET /api/runs/{id}/steps/{step_id}/tools?attempt=N` — одна страница результатов
/// одной попытки, за [`RunsRead`]. Порядок — `invocation` по возрастанию,
/// максимум 64 строки. `cleaned_at` показывает очищенную попытку.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/steps/{step_id}/tools",
    tag = "runs",
    security(("session" = [])),
    params(
        ("id" = String, Path, description = "UUID of the run"),
        ("step_id" = String, Path, description = "UUID of the step within the run"),
        ("attempt" = i32, Query, minimum = 1, description = "Retry of the step to read; required and positive"),
    ),
    responses(
        (status = 200, body = RunToolResultPage),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_run_tool_results(
    State(state): State<AppState>,
    _guard: Guard<RunsRead>,
    Path((id, step)): Path<(String, String)>,
    Query(query): Query<RunToolsAttemptQuery>,
) -> Result<Json<RunToolResultPage>, RunToolsError> {
    let run_id = parse_uuid(&id)?;
    let step_id = parse_uuid(&step)?;
    let attempt = required_attempt(query.attempt)?;

    let mut tx = state.pool.begin().await.db()?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .db()?;
    if !step_exists(&mut tx, run_id, step_id).await? {
        return Err(RunToolsError::StepNotFound);
    }
    let cleaned_at = load_fence(&mut tx, step_id, attempt).await?;

    let rows = sqlx::query(LIST_RESULTS_QUERY)
        .bind(step_id)
        .bind(attempt)
        .bind(MAX_INVOCATION)
        .fetch_all(&mut *tx)
        .await
        .db()?;
    let mut items = rows.iter().map(result_summary).collect::<Result<Vec<_>, RunToolsError>>()?;
    let mut attachments = artifacts::summaries(&mut tx, step_id, attempt).await?;
    for item in &mut items {
        item.artifacts = attachments.remove(&item.invocation).unwrap_or_default();
    }
    tx.commit().await.db()?;

    Ok(Json(RunToolResultPage {
        run_id: run_id.to_string(),
        step_id: step_id.to_string(),
        attempt,
        cleaned_at,
        items,
    }))
}

/// `GET /api/runs/{id}/steps/{step_id}/tools/{invocation}/output?attempt=N&stream=...`
/// — скачивание одного захваченного потока, за [`RunsRead`]. Очищенная попытка
/// — 410, отсутствующий результат — 404. Имя файла выводится из UUID запуска,
/// попытки, номера и потока и никогда не берётся из имени шага или инструмента.
#[utoipa::path(
    get,
    path = "/api/runs/{id}/steps/{step_id}/tools/{invocation}/output",
    tag = "runs",
    security(("session" = [])),
    params(
        ("id" = String, Path, description = "UUID of the run"),
        ("step_id" = String, Path, description = "UUID of the step within the run"),
        ("invocation" = i32, Path, minimum = 1, maximum = 64, description = "Ordinal of the tool invocation"),
        ("attempt" = i32, Query, minimum = 1, description = "Retry of the step to read; required and positive"),
        ("stream" = String, Query, description = "Which captured stream: stdout or stderr"),
    ),
    responses(
        (status = 200, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 410, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn download_run_tool_output(
    State(state): State<AppState>,
    guard: Guard<RunsRead>,
    Path((id, step, invocation)): Path<(String, String, i32)>,
    Query(query): Query<RunToolOutputQuery>,
) -> Result<Response, RunToolsError> {
    let run_id = parse_uuid(&id)?;
    let step_id = parse_uuid(&step)?;
    validate_invocation(invocation)?;
    let attempt = required_attempt(query.attempt)?;
    let stream = parse_stream(query.stream.as_deref())?;

    let mut tx = state.pool.begin().await.db()?;
    let parent = crate::run_journal::lock_step(&mut tx, step_id).await.map_err(journal_error)?;
    if parent != run_id {
        return Err(RunToolsError::StepNotFound);
    }
    if load_fence(&mut tx, step_id, attempt).await?.is_some() {
        return Err(RunToolsError::Cleaned);
    }

    let row = sqlx::query(OUTPUT_QUERY)
        .bind(step_id)
        .bind(attempt)
        .bind(invocation)
        .fetch_optional(&mut *tx)
        .await
        .db()?
        .ok_or(RunToolsError::ResultNotFound)?;
    let temporal_run_id: String = row.get("temporal_run_id");
    let text: String = match stream {
        Stream::Stdout => row.get("stdout"),
        Stream::Stderr => row.get("stderr"),
    };

    let target = format!(
        "run {temporal_run_id} step {step_id} attempt {attempt} invocation {invocation} {}",
        stream.as_str()
    );
    insert_tool_audit(&mut tx, guard.principal_id, AUDIT_DOWNLOAD, &target, run_id).await?;
    tx.commit().await.db()?;

    let filename = format!("tool-output-{run_id}-a{attempt}-i{invocation}-{}.txt", stream.as_str());
    Ok(stream_response(text, &filename))
}

/// `DELETE /api/runs/{id}/steps/{step_id}/tools?attempt=N` — удаляет **все**
/// результаты одной попытки одного шага, за отдельным `runs.tools.cleanup`.
/// Требует завершённого запуска (`succeeded`/`failed`/`canceled`) — иначе 409;
/// подтверждение именем запуска обязательно — иначе 400. Ответ 204, повтор 204.
#[utoipa::path(
    delete,
    path = "/api/runs/{id}/steps/{step_id}/tools",
    tag = "runs",
    security(("session" = [])),
    params(
        ("id" = String, Path, description = "UUID of the run"),
        ("step_id" = String, Path, description = "UUID of the step within the run"),
        ("attempt" = i32, Query, minimum = 1, description = "Retry of the step to clean; required and positive"),
    ),
    request_body = DeleteRunToolResultsInput,
    responses(
        (status = 204, description = "The attempt's tool results are cleaned"),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn delete_run_tool_results(
    State(state): State<AppState>,
    guard: Guard<RunsToolsCleanup>,
    Path((id, step)): Path<(String, String)>,
    Query(query): Query<RunToolsAttemptQuery>,
    Json(input): Json<DeleteRunToolResultsInput>,
) -> Result<StatusCode, RunToolsError> {
    let run_id = parse_uuid(&id)?;
    let step_id = parse_uuid(&step)?;
    let attempt = required_attempt(query.attempt)?;
    if parse_uuid(&input.confirm_run_id)? != run_id {
        return Err(RunToolsError::InvalidInput("confirm_run_id must equal the run id".to_owned()));
    }

    crate::run_payloads::cleanup_tools(&state.pool, run_id, step_id, attempt, guard.principal_id)
        .await
        .map_err(journal_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Поток, который скачивают.
#[derive(Clone, Copy)]
enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

fn parse_stream(raw: Option<&str>) -> Result<Stream, RunToolsError> {
    match raw {
        Some("stdout") => Ok(Stream::Stdout),
        Some("stderr") => Ok(Stream::Stderr),
        _ => Err(RunToolsError::InvalidInput("stream must be stdout or stderr".to_owned())),
    }
}

fn parse_uuid(raw: &str) -> Result<sqlx::types::Uuid, RunToolsError> {
    raw.parse().map_err(|_| RunToolsError::InvalidInput("id must be a UUID".to_owned()))
}

/// `attempt` обязателен и положителен.
fn required_attempt(attempt: Option<i32>) -> Result<i32, RunToolsError> {
    match attempt {
        Some(attempt) if attempt >= 1 => Ok(attempt),
        _ => Err(RunToolsError::InvalidInput(
            "attempt is required and must be at least 1".to_owned(),
        )),
    }
}

async fn step_exists(
    connection: &mut sqlx::PgConnection,
    run_id: sqlx::types::Uuid,
    step_id: sqlx::types::Uuid,
) -> Result<bool, RunToolsError> {
    sqlx::query_scalar("select exists(select 1 from run_step where run_id = $1 and id = $2)")
        .bind(run_id)
        .bind(step_id)
        .fetch_one(connection)
        .await
        .db()
}

async fn load_fence(
    connection: &mut sqlx::PgConnection,
    step_id: sqlx::types::Uuid,
    attempt: i32,
) -> Result<Option<time::OffsetDateTime>, RunToolsError> {
    sqlx::query_scalar(
        "select coalesce((select output_at from run_payload_cleanup where run_id=s.run_id), \
            (select cleaned_at from run_step_tool_cleanup where step_id=s.id and attempt=$2)) \
         from run_step s where s.id=$1",
    )
    .bind(step_id)
    .bind(attempt)
    .fetch_one(connection)
    .await
    .db()
}

fn result_summary(row: &PgRow) -> Result<RunToolResultSummary, RunToolsError> {
    Ok(RunToolResultSummary {
        invocation: row.get("invocation"),
        tool: row.get("tool"),
        provider: row.get("provider"),
        started_at: row.get("started_at"),
        finished_at: row.get("finished_at"),
        outcome: ToolOutcome::from_stored(&row.get::<String, _>("outcome"))?,
        exit_code: row.get("exit_code"),
        stdout_bytes: row.get("stdout_bytes"),
        stderr_bytes: row.get("stderr_bytes"),
        stdout_truncated: row.get("stdout_truncated"),
        stderr_truncated: row.get("stderr_truncated"),
        stdout_line_split: row.get("stdout_line_split"),
        stderr_line_split: row.get("stderr_line_split"),
        redaction_gap: row.get("redaction_gap"),
        capture_errors: row.get("capture_errors"),
        artifacts: Vec::new(),
    })
}

/// Записывает событие аудита скачивания/очистки. `run_id` идёт в отдельную
/// колонку, цель несёт самодостаточную строку без содержимого потоков.
async fn insert_tool_audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_principal_id: sqlx::types::Uuid,
    action: &str,
    target: &str,
    run_id: sqlx::types::Uuid,
) -> Result<(), RunToolsError> {
    sqlx::query(
        "insert into audit_event (actor_principal_id, action, target, run_id) \
         values ($1, $2, $3, $4)",
    )
    .bind(actor_principal_id)
    .bind(action)
    .bind(target)
    .bind(run_id)
    .execute(&mut **tx)
    .await
    .db()?;
    Ok(())
}

/// Ответ скачивания: текст без интерпретации, `nosniff` и безопасное имя файла,
/// выведенное из констант и идентификаторов, никогда — из имени шага/инструмента.
fn stream_response(text: String, filename: &str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let disposition = format!("attachment; filename=\"{filename}\"");
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("the tool output filename is ASCII"),
    );
    (headers, text).into_response()
}

const LIST_RESULTS_QUERY: &str = "select invocation, tool, provider, started_at, finished_at, \
         outcome, exit_code, stdout_truncated, stderr_truncated, stdout_line_split, \
         stderr_line_split, redaction_gap, capture_errors, \
         octet_length(stdout) as stdout_bytes, octet_length(stderr) as stderr_bytes \
     from run_tool_result \
     where step_id = $1 and attempt = $2 \
     order by invocation asc limit $3";

const STORED_RESULT_QUERY: &str = "select tool, provider, started_at, finished_at, outcome, \
         exit_code, stdout, stderr, stdout_truncated, stderr_truncated, stdout_line_split, \
         stderr_line_split, redaction_gap, capture_errors \
     from run_tool_result \
     where step_id = $1 and attempt = $2 and invocation = $3";

const INSERT_RESULT_QUERY: &str = "insert into run_tool_result \
     (step_id, attempt, invocation, tool, provider, started_at, finished_at, outcome, \
      exit_code, stdout, stderr, stdout_truncated, stderr_truncated, stdout_line_split, \
      stderr_line_split, redaction_gap, capture_errors) \
     values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)";

const OUTPUT_QUERY: &str = "select run.temporal_run_id, run_tool_result.stdout, \
         run_tool_result.stderr \
     from run_tool_result \
     join run_step on run_step.id = run_tool_result.step_id \
     join run on run.id = run_step.run_id \
     where run_tool_result.step_id = $1 \
       and run_tool_result.attempt = $2 and run_tool_result.invocation = $3";
