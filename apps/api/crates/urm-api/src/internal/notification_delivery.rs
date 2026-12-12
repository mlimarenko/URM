//! Надёжная очередь SMTP-доставки: захват должных строк и подтверждение исхода.
//!
//! API ставит process- и grant-намерения в одну очередь. Семантика строки
//! неизменна: process сохраняет at-least-once,
//! safe-retry не повторяет неопределённый внешний исход.
//! Токен ограждает попытку; позднее доказательство SMTP acceptance для той же
//! safe-retry попытки может уточнить uncertain до sent, но не разрешает повтор.
//!
//! Логи не несут ни адресов, ни текстов: только идентификаторы, счётчики и
//! санитизированный код причины.

use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, types::Uuid};

use super::{InternalError, InternalState};

/// Предел пачки одного захвата — щадящая граница для воркера и БД.
const MAX_BATCH: i64 = 100;
/// Сколько попыток доставки допускается до терминального `failed`.
const MAX_ATTEMPTS: i32 = 5;
/// Аренда захвата должна пережить activity отправки (у воркера она до 5 минут).
const DEFAULT_LEASE_SECONDS: i32 = 600;
const MIN_LEASE_SECONDS: i32 = 30;
const MAX_LEASE_SECONDS: i32 = 3600;
/// Экспоненциальная выдержка повтора: база и потолок в секундах.
const BACKOFF_BASE_SECONDS: f64 = 60.0;
const BACKOFF_MAX_SECONDS: f64 = 3600.0;
/// Предел длины санитизированного кода причины.
const MAX_REASON_CHARS: usize = 64;

#[derive(Debug, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
enum DeliverySemantics {
    AtLeastOnce,
    SafeRetry,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClaimInput {
    #[serde(default)]
    batch: Option<i64>,
    #[serde(default)]
    lease_seconds: Option<i32>,
}

impl ClaimInput {
    fn parameters(&self) -> Result<(i64, i32), InternalError> {
        let batch = self.batch.unwrap_or(50);
        if !(1..=MAX_BATCH).contains(&batch) {
            return Err(InternalError::InvalidInput(format!(
                "batch must be between 1 and {MAX_BATCH}"
            )));
        }
        let lease = self.lease_seconds.unwrap_or(DEFAULT_LEASE_SECONDS);
        if !(MIN_LEASE_SECONDS..=MAX_LEASE_SECONDS).contains(&lease) {
            return Err(InternalError::InvalidInput(format!(
                "lease_seconds must be between {MIN_LEASE_SECONDS} and {MAX_LEASE_SECONDS}"
            )));
        }
        Ok((batch, lease))
    }
}

#[derive(Debug, Serialize)]
pub(super) struct ClaimedDelivery {
    id: String,
    source_id: String,
    mail_to: String,
    subject: String,
    body: String,
    claim_token: String,
    attempt: i32,
    delivery_semantics: DeliverySemantics,
}

#[derive(Debug, Serialize)]
pub(super) struct ClaimResponse {
    deliveries: Vec<ClaimedDelivery>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AckOutcome {
    Sent,
    Failed,
    Uncertain,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AckInput {
    token: Uuid,
    outcome: AckOutcome,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    accepted_recipients: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct AckResponse {
    recorded: bool,
    terminal: bool,
}

/// `POST /internal/notification-deliveries/claim` — захватить должные строки
/// пачкой. Сначала переводятся в `failed` строки, исчерпавшие попытки, чтобы
/// недоступный источник/плагин не оставался в `pending` навсегда; затем
/// атомарно захватывается должная пачка.
pub(super) async fn claim(
    State(state): State<InternalState>,
    Json(input): Json<ClaimInput>,
) -> Result<Json<ClaimResponse>, InternalError> {
    let (batch, lease) = input.parameters()?;

    let mut tx = state.pool.begin().await?;
    let grants = lock_due_grants(&mut tx, batch).await?;
    sqlx::query(LOST_LEASE_QUERY).execute(&mut *tx).await?;
    sqlx::query(EXHAUST_QUERY).bind(MAX_ATTEMPTS).bind(&grants).execute(&mut *tx).await?;
    let rows = sqlx::query(CLAIM_QUERY)
        .bind(batch)
        .bind(f64::from(lease))
        .bind(MAX_ATTEMPTS)
        .bind(&grants)
        .fetch_all(&mut *tx)
        .await?;
    let deliveries = rows.iter().map(claimed_delivery).collect();
    tx.commit().await?;

    tracing::info!(count = rows.len(), "internal: claimed notification deliveries");
    Ok(Json(ClaimResponse { deliveries }))
}

/// Serialize authorization with preparation, renewal and revocation before queue locks.
async fn lock_due_grants(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    batch: i64,
) -> Result<Vec<Uuid>, InternalError> {
    let grants: Vec<Uuid> = sqlx::query_scalar(
        "select g.id from access_grant g join lateral \
        (select min(d.next_attempt_at) as due from grant_notice_window w join notification_delivery d \
             on d.window_id = w.id where w.grant_id = g.id and d.last_state = 'pending' \
             and d.mail_to is not null and d.source_id is not null \
             and d.next_attempt_at <= now()) queued on queued.due is not null \
        order by queued.due, g.id limit $1 for update of g skip locked",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await?;
    for grant in &grants {
        crate::notifications::invalidate_grant_notices(tx, *grant).await?;
    }
    Ok(grants)
}

/// `POST /internal/notification-deliveries/{id}/ack` — подтвердить исход
/// захваченной строки. Токен обязателен и должен совпасть с текущим захватом;
/// иначе — терминальный `409`. `failed` считает попытку: до потолка строка
/// возвращается в `pending` с экспоненциальной выдержкой, на потолке —
/// терминальный `failed`.
pub(super) async fn ack(
    State(state): State<InternalState>,
    Path(id): Path<String>,
    Json(input): Json<AckInput>,
) -> Result<Json<AckResponse>, InternalError> {
    let delivery_id: Uuid =
        id.parse().map_err(|_| InternalError::InvalidInput("id must be a UUID".to_owned()))?;
    let sent = matches!(input.outcome, AckOutcome::Sent);
    let uncertain = matches!(input.outcome, AckOutcome::Uncertain);
    if !sent && !input.accepted_recipients.is_empty() {
        return Err(InternalError::InvalidInput(
            "non-sent outcomes must not contain positive acceptance evidence".to_owned(),
        ));
    }
    let reason = sanitize_reason(input.reason.as_deref())?;

    let mut tx = state.pool.begin().await?;
    let owned = sqlx::query(
        "select mail_to from notification_delivery where id = $1 and \
        ((claim_token = $2 and last_state = 'sending' and \
            (lease_expires_at > now() \
                or ($3 and delivery_semantics = 'safe_retry'))) \
         or ($3 and delivery_semantics = 'safe_retry' and last_state = 'uncertain' \
             and last_attempt_token = $2)) for update",
    )
    .bind(delivery_id)
    .bind(input.token)
    .bind(sent)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        InternalError::Conflict("claim token does not own a sending delivery".to_owned())
    })?;
    let mail_to: String = owned.get("mail_to");
    if sent && input.accepted_recipients != [mail_to] {
        return Err(InternalError::InvalidInput(
            "sent requires positive acceptance of the claimed recipient".to_owned(),
        ));
    }
    let row = sqlx::query(ACK_QUERY)
        .bind(delivery_id)
        .bind(input.token)
        .bind(sent)
        .bind(reason.as_deref())
        .bind(MAX_ATTEMPTS)
        .bind(BACKOFF_BASE_SECONDS)
        .bind(BACKOFF_MAX_SECONDS)
        .bind(uncertain)
        .fetch_optional(&mut *tx)
        .await
        .map_err(InternalError::from)?;
    let Some(row) = row else {
        // No row matched id + token + `sending`: a stale or foreign claim. It is
        // terminal, never a retryable 500 — the worker must not re-ack it.
        tx.rollback().await.map_err(InternalError::from)?;
        return Err(InternalError::Conflict(
            "claim token does not own a sending delivery".to_owned(),
        ));
    };
    let terminal: bool = row.get("terminal");
    tx.commit().await.map_err(InternalError::from)?;

    tracing::info!(%delivery_id, sent, terminal, "internal: acknowledged a notification delivery");
    Ok(Json(AckResponse { recorded: true, terminal }))
}

fn claimed_delivery(row: &sqlx::postgres::PgRow) -> ClaimedDelivery {
    ClaimedDelivery {
        id: crate::audit::uuid_col(row, "id"),
        source_id: crate::audit::uuid_col(row, "source_id"),
        mail_to: row.get("mail_to"),
        subject: row.get("subject"),
        body: row.get("body"),
        claim_token: crate::audit::uuid_col(row, "claim_token"),
        attempt: row.get("attempt_count"),
        delivery_semantics: row.get("delivery_semantics"),
    }
}

/// A reason is a bounded machine code, never raw text: lowercase ASCII letters,
/// digits, `_` and `-`, at most [`MAX_REASON_CHARS`]. A raw transport error
/// could quote an address or a server, so it never travels as a reason.
fn sanitize_reason(reason: Option<&str>) -> Result<Option<String>, InternalError> {
    let Some(reason) = reason else {
        return Ok(None);
    };
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let shaped = trimmed.chars().count() <= MAX_REASON_CHARS
        && trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !shaped {
        return Err(InternalError::InvalidInput(
            "reason must be a short sanitized code".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Lease loss is uncertainty, not proof of pre-send failure. Retained attempt
/// identity permits late positive evidence without authorising another send.
const LOST_LEASE_QUERY: &str = "update notification_delivery \
     set last_state = 'uncertain', last_reason = 'lease_lost', updated_at = now(), \
         claim_token = null, lease_expires_at = null \
     where delivery_semantics = 'safe_retry' and last_state = 'sending' \
       and lease_expires_at <= now()";

const EXHAUST_QUERY: &str = "update notification_delivery \
     set last_state = 'failed', last_reason = 'attempts_exhausted', failed_at = now(), \
         updated_at = now(), claim_token = null, lease_expires_at = null \
      where attempt_count >= $1 \
       and (window_id is null or window_id in (select id from grant_notice_window \
            where grant_id = any($2))) \
       and ((last_state = 'pending' and next_attempt_at <= now()) \
            or (last_state = 'sending' and lease_expires_at <= now()))";

/// Явный отказ переносит `next_attempt_at` вперёд: повтор остаётся допустимым,
/// но не вытесняет ещё не заявленную работу. При равном приоритете окна
/// сохраняется порядок времени и позиции этапов.
/// Атомарный захват должной пачки. `for update skip locked` разводит реплики
/// воркера без ожидания; `attempt_count` растёт на захвате, поэтому исчерпание
/// попыток считается и для упавшего после захвата воркера.
const CLAIM_QUERY: &str = "with claimed as ( \
        select id, gen_random_uuid() as token from notification_delivery \
         where attempt_count < $3 \
          and source_id is not null and mail_to is not null \
          and (window_id is null or window_id in (select id from grant_notice_window \
               where grant_id = any($4) and current)) \
          and ((last_state = 'pending' and next_attempt_at <= now()) \
               or (last_state = 'sending' and delivery_semantics = 'at_least_once' and lease_expires_at <= now())) \
         order by next_attempt_at asc, coalesce((select w.expires_at - \
                make_interval(secs => coalesce(s.offset_seconds, 0)::double precision) \
                from grant_notice_window w join grant_notice_stage s on s.window_id = w.id \
                where w.id = notification_delivery.window_id \
                    and s.stage_id = notification_delivery.stage_id), next_attempt_at) asc, \
            coalesce((select position from grant_notice_stage s \
                where s.window_id = notification_delivery.window_id \
                and s.stage_id = notification_delivery.stage_id), 0) asc, id asc \
        limit $1 \
        for update skip locked \
     ), updated as ( \
     update notification_delivery d \
     set last_state = 'sending', claim_token = claimed.token, last_attempt_token = claimed.token, \
         lease_expires_at = now() + make_interval(secs => $2), \
         attempt_count = d.attempt_count + 1, updated_at = now() \
     from claimed \
     where d.id = claimed.id \
     returning d.id, d.source_id, d.mail_to, d.subject, d.body, d.claim_token, d.attempt_count, \
         d.delivery_semantics, d.next_attempt_at, d.window_id, d.stage_id) \
     select u.* from updated u left join grant_notice_stage s \
         on s.window_id = u.window_id and s.stage_id = u.stage_id \
     left join grant_notice_window w on w.id = u.window_id \
      order by u.next_attempt_at, coalesce(w.expires_at - make_interval(secs => \
         coalesce(s.offset_seconds, 0)::double precision), u.next_attempt_at), \
         coalesce(s.position, 0), u.id";

/// Подтверждение исхода под токеном. `failed` до потолка возвращает строку в
/// `pending` с экспоненциальной выдержкой (`base * 2^(attempt-1)`, потолок
/// `BACKOFF_MAX_SECONDS`), на потолке — терминальный `failed`. `sent` —
/// терминально. Аренда и токен снимаются в любом исходе.
const ACK_QUERY: &str = "update notification_delivery d \
     set last_state = case \
              when $3 then 'sent' \
              when $8 and delivery_semantics = 'safe_retry' then 'uncertain' \
              when exists (select 1 from grant_notice_window w \
                  join grant_notice_stage s on s.window_id = w.id \
                  join access_grant g on g.id = w.grant_id \
                  where w.id = d.window_id and s.stage_id = d.stage_id \
                    and (not w.current or (s.timing_kind = 'before_expiry' \
                        and (g.revoked_at is not null or w.expires_at <= now())))) \
                  then 'invalidated' \
             when attempt_count >= $5 then 'failed' \
             else 'pending' end, \
         last_reason = case when $3 then null \
             when $8 and delivery_semantics = 'safe_retry' then coalesce($4, 'delivery_uncertain') \
             else coalesce($4, 'delivery_failed') end, \
         sent_at = case when $3 then now() else sent_at end, \
         failed_at = case when not $3 and not ($8 and delivery_semantics = 'safe_retry') \
              and attempt_count >= $5 then now() else failed_at end, \
         next_attempt_at = case \
             when not $3 and attempt_count < $5 \
             then now() + make_interval(secs => least($6 * power(2, greatest(attempt_count - 1, 0)), $7)) \
             else next_attempt_at end, \
         claim_token = null, lease_expires_at = null, updated_at = now() \
      where id = $1 and \
        ((claim_token = $2 and last_state = 'sending' and \
            (lease_expires_at > now() \
                or ($3 and delivery_semantics = 'safe_retry'))) \
         or ($3 and delivery_semantics = 'safe_retry' and last_state = 'uncertain' \
             and last_attempt_token = $2)) \
     returning (last_state in ('sent', 'failed', 'uncertain', 'invalidated')) as terminal";
