//! Bounded preparation of immutable per-recipient grant notice intents.
//! Grant locks serialize preparation/authorization with renewal and revocation.

use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, types::Uuid};
use time::OffsetDateTime;

use super::{InternalError, InternalState};

const MAX_IDENTITIES: i64 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrepareInput {}

#[derive(Serialize)]
pub(super) struct PreparationResult {
    queued: u64,
    skipped: u64,
}

pub(super) async fn prepare(
    State(state): State<InternalState>,
    Json(_input): Json<PrepareInput>,
) -> Result<Json<PreparationResult>, InternalError> {
    let mut tx = state.pool.begin().await?;
    let rows = sqlx::query(DUE_QUERY).bind(MAX_IDENTITIES).fetch_all(&mut *tx).await?;
    let mut result = PreparationResult { queued: 0, skipped: 0 };
    for row in rows {
        let grant_id: Uuid = row.get("grant_id");
        crate::notifications::invalidate_grant_notices(&mut tx, grant_id).await?;
        let mail: Option<String> = row.get("mail_to");
        let mut mail = mail.filter(|address| {
            address == address.trim() && crate::graph::email_problem(address).is_none()
        });
        let expiry: OffsetDateTime = row.get("expires_at");
        let expiry_text = expiry.date().to_string();
        // Stages use the configured lead, not a fresh countdown;
        // fractional days retain seconds.
        let offset: Option<i64> = row.get("offset_seconds");
        let seconds =
            offset.map_or(0, |seconds| u32::try_from(seconds).expect("bounded stage offset"));
        let days = (f64::from(seconds) / 86_400.0).to_string();
        let person: String = row.get("person_display_name");
        let Some(group) = row.get::<Option<String>, _>("group_external_id") else {
            result.skipped += 1;
            continue;
        };
        let subject_template: String = row.get("subject");
        let body_template: String = row.get("body");
        let mut subject =
            crate::access::notices::render(&subject_template, &person, &group, &expiry_text, &days);
        let mut body =
            crate::access::notices::render(&body_template, &person, &group, &expiry_text, &days);
        let source: Option<Uuid> = row.get("source_id");
        let source_kind: Option<String> = row.get("source_kind");
        let rendered_safe = rendered_text_safe(&subject, &body);
        let reason = preparation_reason(source_kind.as_deref(), rendered_safe, mail.as_deref());
        if !rendered_safe {
            // Retain the validated template on the failed intent, not unsafe
            // substituted headers or expansion beyond the storage boundary.
            subject = subject_template;
            body = body_template;
        }
        if reason.is_some() {
            mail = None;
        }
        // Missing dynamic recipients remain unresolved, not address-pinned. A
        // later tick retries resolution; the queue cannot claim a null address.
        let semantics: String = row.get("delivery_semantics");
        let unresolved = reason == Some("recipient_unavailable");
        let inserted = sqlx::query(PREPARE_QUERY)
            .bind(row.get::<Uuid, _>("window_id"))
            .bind(row.get::<String, _>("stage_id"))
            .bind(row.get::<String, _>("recipient_key"))
            .bind(source)
            .bind(mail)
            .bind(subject)
            .bind(body)
            .bind(semantics)
            .bind(reason)
            .bind(unresolved)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if reason.is_none() && inserted > 0 {
            result.queued += 1;
        } else {
            result.skipped += 1;
        }
    }
    tx.commit().await?;
    Ok(Json(result))
}

fn rendered_text_safe(subject: &str, body: &str) -> bool {
    (1..=160).contains(&subject.chars().count())
        && body.chars().count() <= 4000
        && !subject.chars().any(char::is_control)
        && !body.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
}

fn preparation_reason(
    source_kind: Option<&str>,
    rendered_safe: bool,
    mail: Option<&str>,
) -> Option<&'static str> {
    if source_kind != Some("notify.smtp") {
        return Some("source_unavailable");
    }
    if !rendered_safe {
        return Some("unsafe_rendered_text");
    }
    if mail.is_none() {
        return Some("recipient_unavailable");
    }
    None
}

const DUE_QUERY: &str = "select g.id as grant_id, w.id as window_id, w.expires_at, \
    w.delivery_semantics, s.stage_id, s.offset_seconds, s.source_id, transport.kind as source_kind, \
    s.subject, s.body, p.display_name as person_display_name, dg.external_id as group_external_id, \
    recipient.recipient_key, recipient.mail_to \
    from access_grant g join grant_notice_window w on w.grant_id = g.id and w.current \
    join grant_notice_stage s on s.window_id = w.id \
    join person p on p.id = g.person_id join account a on a.id = g.account_id \
    join directory_group dg on dg.id = g.group_id \
    left join source transport on transport.id = s.current_source_id \
    left join lateral (select ma.attributes->>'mail' as mail \
        from person_manager pm join account ma on ma.person_id = pm.manager_person_id \
        where pm.person_id = g.person_id and ma.absent_since is null \
          and coalesce(ma.attributes->>'mail', '') <> '' \
        order by (ma.source_id = a.source_id) desc, ma.id limit 1) manager on true \
    cross join lateral ( \
        select 'holder'::text as recipient_key, \
            case when a.absent_since is null then a.attributes->>'mail' end as mail_to \
            where s.recipients->>'kind' = 'holder' \
        union all select 'manager', manager.mail where s.recipients->>'kind' = 'manager' \
        union all select 'address:' || lower(address), address \
            from jsonb_array_elements_text(case when s.recipients->>'kind' = 'addresses' \
                then s.recipients->'addresses' else '[]'::jsonb end) address \
    ) recipient \
    left join notification_delivery d on d.window_id = w.id and d.stage_id = s.stage_id \
        and d.recipient_key = recipient.recipient_key \
     where w.expires_at is not null \
      and ((s.timing_kind = 'before_expiry' and s.offset_seconds > 0 and g.revoked_at is null \
            and w.expires_at > now() \
            and w.expires_at - make_interval(secs => s.offset_seconds::double precision) <= now()) \
           or (s.timing_kind = 'expired' and w.expires_at <= now())) \
      and (d.id is null or (d.last_state = 'pending' and d.mail_to is null and d.next_attempt_at <= now())) \
    order by (d.id is not null), d.updated_at nulls first, \
        w.expires_at - make_interval(secs => coalesce(s.offset_seconds, 0)::double precision), \
        g.id, s.position, recipient.recipient_key \
    limit $1 for update of g skip locked";

const PREPARE_QUERY: &str = "insert into notification_delivery \
    (window_id, stage_id, recipient_key, source_id, mail_to, subject, body, delivery_semantics, \
     last_state, last_reason, failed_at, next_attempt_at) \
    values ($1, $2, $3, $4, $5, $6, $7, $8, \
        case when $9::text is null or $10 then 'pending' else 'failed' end, $9, \
        case when $9::text is not null and not $10 then now() else null end, \
        now()) \
    on conflict (window_id, stage_id, recipient_key) do update \
    set source_id = excluded.source_id, mail_to = excluded.mail_to, subject = excluded.subject, \
        body = excluded.body, last_state = excluded.last_state, last_reason = excluded.last_reason, \
        failed_at = excluded.failed_at, next_attempt_at = excluded.next_attempt_at, updated_at = now() \
    where notification_delivery.last_state = 'pending' and notification_delivery.mail_to is null";

#[cfg(test)]
mod tests {
    use super::{preparation_reason, rendered_text_safe};

    #[test]
    fn preparation_failure_priority_matches_the_transport_text_and_recipient_boundaries() {
        for (source, safe, mail, expected) in [
            (None, false, None, Some("source_unavailable")),
            (Some("mail.stalwart"), true, Some("holder@urm.lab"), Some("source_unavailable")),
            (Some("notify.smtp"), false, None, Some("unsafe_rendered_text")),
            (Some("notify.smtp"), true, None, Some("recipient_unavailable")),
            (Some("notify.smtp"), true, Some("holder@urm.lab"), None),
        ] {
            assert_eq!(preparation_reason(source, safe, mail), expected);
        }
    }

    #[test]
    fn rendered_header_injection_and_expansion_are_rejected() {
        assert!(!rendered_text_safe("Name\r\nBcc: hidden", "body"));
        assert!(!rendered_text_safe(&"x".repeat(161), "body"));
        assert!(!rendered_text_safe("subject", &"x".repeat(4001)));
        assert!(rendered_text_safe("subject", "plain\ntext\tallowed"));
    }
}
