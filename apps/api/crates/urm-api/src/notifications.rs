//! `/api/notifications` — портал-уведомления о завершении запусков.
//!
//! Срез URM-161: правила уведомлений живут в теле версии шаблона
//! (необязательный массив `notifications`, валидируется `crate::graph`), а
//! API в одной транзакции с фиксацией терминального события запуска
//! раскладывает уведомления через [`enqueue_for_terminal_run`].
//!
//! Срез URM-163 добавляет внешний канал: правило с каналом `smtp` закрепляет
//! источник-транспорт `notify.smtp` и явные адреса, и API в той же транзакции
//! кладёт надёжные строки в `notification_delivery`. Строки не
//! откатывают принятый исход запуска: недоступный или чужого вида источник
//! получает терминальную строку `failed`/`source_unavailable`, а сама отправка
//! и её повторы — дело воркера. Портал и SMTP независимы: сбой SMTP не трогает
//! портал и не влияет на приём запуска.
//!
//! Чтение личное: `GET /api/notifications` и `POST /api/notifications/{id}/read`
//! стоят за `rbac::Guard<NotificationsRead>` и **всегда** сужают строки до
//! `principal_id` самой сессии. Другого получателя в запросе нет и не
//! принимается: право открывает маршрут, владение строкой решает SQL, поэтому
//! чужой ящик недостижим ни параметром, ни идентификатором.
//!
//! `GET /api/notifications/recipients` — отдельный справочник явных
//! получателей для редактора правил: за `rbac::Guard<TemplatesPublish>`, по
//! таблице `principal` (существующие учётные записи, не каталог людей), с
//! экранированным `LIKE`, как в `people`/`audit`. Параметр `ids` гидратирует
//! выбранные UUID точным набором независимо от поиска и страницы. Наружу
//! отдаются только `id` и `display_name`: `subject`, почта, секреты и поля
//! сессии не покидают модуль.

use std::collections::BTreeSet;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Row as _, Transaction};
use tracing::warn;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    AppState,
    principal_directory::{
        self, DEFAULT_PAGE_SIZE, ListRecipientsQuery, MAX_PAGE_SIZE, NotificationRecipientList,
    },
    rbac::{Guard, NotificationsRead, TemplatesPublish},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/notifications", get(list_notifications))
        .route("/api/notifications/recipients", get(list_notification_recipients))
        .route("/api/notifications/{id}/read", post(mark_notification_read))
}

/// The provider kind of the external transport a rule may pin. Frozen here and
/// in the worker's `notify.smtp` provider; the API never guesses a source by
/// kind, it resolves the exact pinned UUID.
const SMTP_KIND: &str = "notify.smtp";

/// The diagnostic code the publish gate emits for a rule pinning a source that
/// is absent or not `notify.smtp`. Not part of the pure graph validator's
/// `DIAGNOSTIC_CODES`: it needs the database fact the pure validator lacks.
const SMTP_SOURCE_UNAVAILABLE: &str = "notification_smtp_source_unavailable";

/// Called under the grant lock, in the same transaction as revoke/renew.
/// Authorised sending rows retain their identity and may finish; only work
/// that has not been authorised is invalidated.
pub(crate) async fn invalidate_grant_notices(
    tx: &mut Transaction<'_, Postgres>,
    grant_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update notification_delivery d set last_state = 'invalidated', \
        last_reason = case when not w.current then 'window_replaced' else 'grant_revoked' end, \
        updated_at = now() from grant_notice_window w, grant_notice_stage s, access_grant g \
        where d.window_id = w.id and s.window_id = w.id and s.stage_id = d.stage_id \
          and g.id = w.grant_id and g.id = $1 and d.last_state = 'pending' \
          and (not w.current or (s.timing_kind = 'before_expiry' \
              and (g.revoked_at is not null or w.expires_at <= now())))",
    )
    .bind(grant_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// One notification as its owner reads it. `read_at` is `null` until the
/// owner marks it read; the original value survives a repeated mark.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct NotificationItem {
    pub(crate) id: String,
    pub(crate) run_id: String,
    pub(crate) rule_id: String,
    pub(crate) event: String,
    pub(crate) subject: String,
    pub(crate) body: String,
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) created_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(value_type = Option<String>)]
    pub(crate) read_at: Option<time::OffsetDateTime>,
}

/// One page of the owner's notifications plus the two counts the portal badge
/// needs: everything matching the filter and everything unread.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct NotificationList {
    pub(crate) items: Vec<NotificationItem>,
    pub(crate) total: i64,
    pub(crate) unread_count: i64,
}

#[derive(Debug, Deserialize, IntoParams)]
pub(crate) struct ListNotificationsQuery {
    /// Return only unread notifications. Defaults to false.
    #[serde(default)]
    pub(crate) unread_only: bool,
    /// Page size (default 50, max 100).
    #[serde(default)]
    pub(crate) limit: Option<i64>,
    /// Pagination offset.
    #[serde(default)]
    pub(crate) offset: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/api/notifications",
    tag = "notifications",
    security(("session" = [])),
    params(
        ("unread_only" = Option<bool>, Query, description = "Return only unread notifications (default false)"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; clamped to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, description = "Non-negative pagination offset"),
    ),
    responses(
        (status = 200, body = NotificationList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_notifications(
    State(state): State<AppState>,
    guard: Guard<NotificationsRead>,
    Query(query): Query<ListNotificationsQuery>,
) -> Result<Json<NotificationList>, NotificationsError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0);
    if offset < 0 {
        return Err(NotificationsError::InvalidInput("offset must be non-negative".to_owned()));
    }
    let unread_only = query.unread_only;

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?;

    let total: i64 = sqlx::query_scalar(TOTAL_QUERY)
        .bind(guard.principal_id)
        .bind(unread_only)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?;
    let unread_count: i64 = sqlx::query_scalar(UNREAD_COUNT_QUERY)
        .bind(guard.principal_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?;
    let rows = sqlx::query(LIST_QUERY)
        .bind(guard.principal_id)
        .bind(unread_only)
        .bind(limit)
        .bind(offset)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| NotificationsError::Database(error.to_string()))?;

    let items = rows.iter().map(notification_item).collect();
    Ok(Json(NotificationList { items, total, unread_count }))
}

#[utoipa::path(
    post,
    path = "/api/notifications/{id}/read",
    tag = "notifications",
    security(("session" = [])),
    params(("id" = String, Path, description = "Notification id")),
    responses(
        (status = 200, body = NotificationItem),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn mark_notification_read(
    State(state): State<AppState>,
    guard: Guard<NotificationsRead>,
    Path(id): Path<String>,
) -> Result<Json<NotificationItem>, NotificationsError> {
    // A malformed or foreign id is indistinguishable from a missing one: the
    // owner learns nothing about another principal's rows.
    let Ok(notification_id) = id.parse::<Uuid>() else {
        return Err(NotificationsError::NotFound);
    };

    // `coalesce(read_at, now())` is the idempotency: a second mark returns the
    // original timestamp rather than moving it. The row is scoped to the
    // guard's principal in the `where`, so another owner's id updates nothing.
    let row = sqlx::query(MARK_READ_QUERY)
        .bind(notification_id)
        .bind(guard.principal_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| NotificationsError::Database(error.to_string()))?
        .ok_or(NotificationsError::NotFound)?;
    Ok(Json(notification_item(&row)))
}

#[utoipa::path(
    get,
    path = "/api/notifications/recipients",
    tag = "notifications",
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
pub(crate) async fn list_notification_recipients(
    State(state): State<AppState>,
    _guard: Guard<TemplatesPublish>,
    Query(query): Query<ListRecipientsQuery>,
) -> Result<Json<NotificationRecipientList>, principal_directory::PrincipalDirectoryError> {
    Ok(Json(principal_directory::lookup(&state.pool, query).await?))
}

fn notification_item(row: &sqlx::postgres::PgRow) -> NotificationItem {
    NotificationItem {
        id: crate::audit::uuid_col(row, "id"),
        run_id: crate::audit::uuid_col(row, "run_id"),
        rule_id: row.get("rule_id"),
        event: row.get("event"),
        subject: row.get("subject"),
        body: row.get("body"),
        created_at: row.get("created_at"),
        read_at: row.get("read_at"),
    }
}

/// The terminal run event a rule can match. The wire names are frozen
/// (`migrations/0001_init.sql`'s check) and are what both the
/// graph validator and the delivery function compare against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunEvent {
    Succeeded,
    Failed,
    Canceled,
}

impl RunEvent {
    /// The exact `event` string stored on the row and matched against a rule.
    #[must_use]
    fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "run.succeeded",
            Self::Failed => "run.failed",
            Self::Canceled => "run.canceled",
        }
    }
}

#[derive(sqlx::FromRow)]
struct TerminalNotificationSource {
    status: String,
    body: sqlx::types::Json<Value>,
    initiator: Uuid,
}

/// Deliver the accepted outcome using only the immutable request linked to the
/// run. Neither the worker report nor the current session supplies the policy
/// or audience. The authoritative terminal writers call this before committing
/// their existing Request -> Run transaction. Dry runs and source-sync runs do
/// not acquire a template policy or initiator.
///
/// # Errors
///
/// Returns a database error to roll back the outcome and all notification rows
/// together; a retry then reuses the same request snapshot and unique keys.
pub(crate) async fn enqueue_for_terminal_run(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<(), sqlx::Error> {
    let source = sqlx::query_as::<_, TerminalNotificationSource>(
        "select r.status, request.body, request.requested_by_principal_id as initiator \
         from run r join template_run_request request on request.id=r.template_run_request_id \
         where r.id=$1 and r.workflow_type=$2 and not r.is_dry_run and not request.dry_run \
         and r.status in ('succeeded','failed','canceled')",
    )
    .bind(run_id)
    .bind(crate::template_runs::WORKFLOW_TYPE)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(source) = source else {
        return Ok(());
    };
    let event = match source.status.as_str() {
        "succeeded" => RunEvent::Succeeded,
        "failed" => RunEvent::Failed,
        "canceled" => RunEvent::Canceled,
        _ => return Ok(()),
    };
    enqueue_process_notifications(tx, run_id, event, &source.body.0, source.initiator).await
}

/// Materialises the notifications for one terminal run event from the
/// request's immutable body.
///
/// `initiator` is the *request* principal the run was started by — never an
/// actor, email or publication author. A rule with `initiator: true` (the
/// default) adds that required principal. The caller excludes dry runs before
/// reading their policy. Explicit `principal_ids` are de-duplicated
/// against the initiator. Rows are inserted through `principal`, so a
/// recipient that no longer exists is skipped rather than fabricating an
/// identity, and the unique key makes a repeated event idempotent.
///
/// The caller owns the transaction and passes it in: the portal rows commit
/// with the terminal run state, so a rolled-back event leaves no notification
/// claiming it happened.
///
/// # Errors
///
/// Returns the underlying [`sqlx::Error`] when the insert fails; the caller's
/// transaction rolls back and no partial delivery is committed.
async fn enqueue_process_notifications(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    event: RunEvent,
    body: &Value,
    initiator: Uuid,
) -> Result<(), sqlx::Error> {
    let Some(rules) = body.get("notifications").and_then(Value::as_array) else {
        return Ok(());
    };

    for rule in rules {
        let event_name = rule.get("event").and_then(Value::as_str).unwrap_or_default();
        if event_name != event.as_str() {
            continue;
        }
        deliver_rule(tx, run_id, event.as_str(), rule, initiator).await?;
    }
    Ok(())
}

/// Resolve one rule's explicit audience. `recipients` is optional: absent means
/// the canonical default `initiator: true` with an empty `principal_ids`, never
/// "nobody". Explicit ids are de-duplicated against the required request
/// principal through the ordered set.
fn notification_recipients(rule: &Value, initiator: Uuid) -> BTreeSet<Uuid> {
    let mut recipients: BTreeSet<Uuid> = BTreeSet::new();
    let recipients_value = rule.get("recipients");
    let includes_initiator =
        recipients_value.and_then(|value| value.get("initiator")).and_then(Value::as_bool);
    if includes_initiator.unwrap_or(true) {
        recipients.insert(initiator);
    }
    if let Some(ids) =
        recipients_value.and_then(|value| value.get("principal_ids")).and_then(Value::as_array)
    {
        for id in ids.iter().filter_map(Value::as_str) {
            if let Ok(principal_id) = id.parse::<Uuid>() {
                recipients.insert(principal_id);
            }
        }
    }
    recipients
}

/// Insert one matched rule's portal row per recipient. The insert selects from
/// `principal`, so a recipient that no longer exists is skipped, and the unique
/// key makes a repeated event idempotent. A rule without a non-empty `id`
/// contributes nothing.
///
/// `channels` selects the delivery targets: absent means the portal-only default
/// the slice always had. `smtp` selected enqueues the durable delivery rows in
/// the same transaction; the two channels are independent.
struct NotificationText<'a> {
    subject: &'a str,
    body: &'a str,
}

async fn deliver_rule(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    event: &str,
    rule: &Value,
    initiator: Uuid,
) -> Result<(), sqlx::Error> {
    let Some(rule_id) = rule.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let subject = rule.get("subject").and_then(Value::as_str).unwrap_or_default();
    let text = rule.get("body").and_then(Value::as_str).unwrap_or_default();
    if selects_channel(rule, "portal") {
        for principal_id in notification_recipients(rule, initiator) {
            sqlx::query(INSERT_QUERY)
                .bind(run_id)
                .bind(rule_id)
                .bind(event)
                .bind(subject)
                .bind(text)
                .bind(principal_id)
                .execute(&mut **tx)
                .await?;
        }
    }
    if selects_channel(rule, "smtp") {
        enqueue_smtp_deliveries(
            tx,
            run_id,
            rule_id,
            event,
            &NotificationText { subject, body: text },
            rule,
        )
        .await?;
    }
    Ok(())
}

/// Whether the rule's `channels` selects `name`. An absent or malformed list is
/// the portal-only default for `portal` and selects nothing else.
fn selects_channel(rule: &Value, name: &str) -> bool {
    match rule.get("channels").and_then(Value::as_array) {
        None => name == "portal",
        Some(channels) => channels.iter().any(|channel| channel.as_str() == Some(name)),
    }
}

/// The pinned `notify.smtp` source and its canonical explicit addresses, or
/// `None` when the rule carries no usable config. Addresses are trimmed and
/// de-duplicated case-insensitively; no address is mapped to a portal identity.
fn smtp_targets(rule: &Value) -> Option<(Uuid, Vec<String>)> {
    let smtp = rule.get("smtp")?.as_object()?;
    let source_id = smtp
        .get("source_id")
        .and_then(Value::as_str)
        .and_then(|text| Uuid::parse_str(text).ok())?;
    let recipients = smtp.get("recipients")?.as_array()?;
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    for recipient in recipients {
        let address = recipient.as_str()?.trim();
        if address.is_empty() || !seen.insert(address.to_lowercase()) {
            continue;
        }
        targets.push(address.to_owned());
    }
    if targets.is_empty() {
        return None;
    }
    Some((source_id, targets))
}

/// Enqueue one durable SMTP delivery row per explicit address in the caller's
/// transaction. The pinned source is resolved here, at the runtime boundary:
/// a missing, deleted or wrong-kind source never rolls back the terminal outcome
/// or the portal rows — it produces a terminal `failed`/`source_unavailable`
/// row that preserves the intent. The unique key makes a repeated event
/// idempotent without rewriting the pinned text.
async fn enqueue_smtp_deliveries(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    rule_id: &str,
    event: &str,
    text: &NotificationText<'_>,
    rule: &Value,
) -> Result<(), sqlx::Error> {
    let Some((source_id, recipients)) = smtp_targets(rule) else {
        return Ok(());
    };
    let kind: Option<String> = sqlx::query_scalar("select kind from source where id = $1")
        .bind(source_id)
        .fetch_optional(&mut **tx)
        .await?;
    let available = kind.as_deref() == Some(SMTP_KIND);
    for mail_to in recipients {
        sqlx::query(INSERT_DELIVERY_QUERY)
            .bind(run_id)
            .bind(rule_id)
            .bind(event)
            .bind(source_id)
            .bind(&mail_to)
            .bind(text.subject)
            .bind(text.body)
            .bind(available)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Publish-boundary check: every rule that selects `smtp` must pin an existing
/// `notify.smtp` source. The pure graph validator owns shape and address syntax;
/// this owns the database fact, so a version referencing a missing or
/// repurposed source is refused at publication rather than discovered later.
pub(crate) async fn smtp_source_violations(
    tx: &mut Transaction<'_, Postgres>,
    body: &Value,
) -> Result<Vec<crate::graph::Violation>, sqlx::Error> {
    let Some(rules) = body.get("notifications").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut violations = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        let Some((source_id, _)) = smtp_targets(rule) else {
            continue;
        };
        let kind: Option<String> = sqlx::query_scalar("select kind from source where id = $1")
            .bind(source_id)
            .fetch_optional(&mut **tx)
            .await?;
        if kind.as_deref() != Some(SMTP_KIND) {
            violations.push(crate::graph::Violation {
                code: SMTP_SOURCE_UNAVAILABLE,
                path: format!("/notifications/{index}/smtp"),
                message: format!(
                    "notification rule {} source_id names no {} source",
                    index + 1,
                    SMTP_KIND
                ),
            });
        }
    }
    Ok(violations)
}

const LIST_QUERY: &str = "select id, run_id, rule_id, event, subject, body, created_at, read_at \
     from process_notification \
     where principal_id = $1 and ($2 = false or read_at is null) \
     order by created_at desc, id desc \
     limit $3 offset $4";
const TOTAL_QUERY: &str = "select count(*) from process_notification \
     where principal_id = $1 and ($2 = false or read_at is null)";
const UNREAD_COUNT_QUERY: &str =
    "select count(*) from process_notification where principal_id = $1 and read_at is null";
const MARK_READ_QUERY: &str = "update process_notification \
     set read_at = coalesce(read_at, now()) \
     where id = $1 and principal_id = $2 \
     returning id, run_id, rule_id, event, subject, body, created_at, read_at";
// The insert selects from `principal` so a recipient that no longer exists is
// skipped (no FK violation, no invented identity); `on conflict` makes a
// repeated event idempotent without rewriting an existing row.
const INSERT_QUERY: &str = "insert into process_notification \
     (run_id, rule_id, event, principal_id, subject, body) \
     select $1, $2, $3, p.id, $4, $5 from principal p where p.id = $6 \
     on conflict (run_id, rule_id, principal_id) do nothing";
// The durable SMTP delivery row. `$8` is whether the pinned source resolved to
// an existing `notify.smtp` source at enqueue time: a missing or repurposed
// source yields a terminal `failed`/`source_unavailable` row instead of a
// rolled-back outcome, preserving the intent. The unique key keeps a repeated
// terminal event idempotent and never rewrites the pinned text or address.
const INSERT_DELIVERY_QUERY: &str = "insert into notification_delivery \
     (run_id, rule_id, event, source_id, mail_to, subject, body, last_state, last_reason, failed_at) \
     values ($1, $2, $3, $4, $5, $6, $7, \
         case when $8 then 'pending' else 'failed' end, \
         case when $8 then null else 'source_unavailable' end, \
         case when $8 then null else now() end) \
     on conflict (run_id, rule_id, mail_to) do nothing";
#[derive(Debug)]
pub(crate) enum NotificationsError {
    InvalidInput(String),
    NotFound,
    Database(String),
}

impl IntoResponse for NotificationsError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound => (StatusCode::NOT_FOUND, "no notification with this id".to_owned()),
            Self::Database(detail) => {
                warn!(%detail, "notifications database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}
