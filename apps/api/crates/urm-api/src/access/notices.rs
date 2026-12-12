//! Immutable, explicitly configured grant notice policies and their public evidence.

use std::collections::BTreeSet;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row as _, types::Uuid};
use time::OffsetDateTime;
use utoipa::ToSchema;

use super::{AccessError, parse_uuid};
use crate::{
    AppState,
    rbac::{AccessRead, Guard},
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantNoticePolicy {
    pub(crate) stages: Vec<GrantNoticeStage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantNoticeStage {
    pub(crate) id: String,
    pub(crate) timing: GrantNoticeTiming,
    pub(crate) source_id: Uuid,
    pub(crate) recipients: GrantNoticeRecipients,
    pub(crate) subject: String,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GrantNoticeTiming {
    BeforeExpiry { offset_seconds: u32 },
    Expired {},
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GrantNoticeRecipients {
    Holder {},
    Manager {},
    Addresses { addresses: Vec<String> },
}

const PLACEHOLDERS: [&str; 4] =
    ["{person_display_name}", "{group_external_id}", "{expiry}", "{days}"];

pub(crate) fn validate_text(text: &str, subject: bool) -> Result<(), AccessError> {
    let count = text.chars().count();
    if (subject && !(1..=160).contains(&count)) || (!subject && count > 4000) {
        return Err(AccessError::InvalidInput(
            "notice subject/body length is out of bounds".to_owned(),
        ));
    }
    if text.chars().any(|c| c.is_control() && (subject || !matches!(c, '\n' | '\t'))) {
        return Err(AccessError::InvalidInput(
            "notice text contains unsafe control characters".to_owned(),
        ));
    }
    let mut literal = text.to_owned();
    for placeholder in PLACEHOLDERS {
        literal = literal.replace(placeholder, "");
    }
    if literal.contains(['{', '}']) {
        return Err(AccessError::InvalidInput(
            "notice text contains an unsupported placeholder".to_owned(),
        ));
    }
    Ok(())
}

impl GrantNoticeRecipients {
    fn validate(&self) -> Result<usize, AccessError> {
        let Self::Addresses { addresses } = self else {
            return Ok(1);
        };
        if addresses.is_empty() || addresses.len() > 100 {
            return Err(AccessError::InvalidInput(
                "notice addresses must contain 1..100 entries".to_owned(),
            ));
        }
        let mut unique = BTreeSet::new();
        for address in addresses {
            if crate::graph::email_problem(address).is_some()
                || address != address.trim()
                || !unique.insert(address.to_ascii_lowercase())
            {
                return Err(AccessError::InvalidInput(
                    "notice addresses must be valid unique plain mailboxes".to_owned(),
                ));
            }
        }
        Ok(addresses.len())
    }
}

impl GrantNoticeStage {
    fn validate(&self) -> Result<usize, AccessError> {
        if self.id.is_empty()
            || self.id.len() > 64
            || !self.id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return Err(AccessError::InvalidInput(
                "notice stage ids must be ASCII identifiers of 1..64 characters".to_owned(),
            ));
        }
        if matches!(self.timing, GrantNoticeTiming::BeforeExpiry { offset_seconds } if offset_seconds > 315_360_000)
        {
            return Err(AccessError::InvalidInput(
                "offset_seconds must be between 0 and 315360000".to_owned(),
            ));
        }
        validate_text(&self.subject, true)?;
        validate_text(&self.body, false)?;
        self.recipients.validate()
    }
}

impl GrantNoticePolicy {
    pub(crate) fn validate(&self) -> Result<(), AccessError> {
        if self.stages.len() > 20 {
            return Err(AccessError::InvalidInput(
                "notice_policy allows at most 20 stages".to_owned(),
            ));
        }
        let mut ids = BTreeSet::new();
        let mut identities = 0;
        for stage in &self.stages {
            if !ids.insert(&stage.id) {
                return Err(AccessError::InvalidInput(
                    "notice stage ids must be unique".to_owned(),
                ));
            }
            identities += stage.validate()?;
        }
        if identities > 2000 {
            return Err(AccessError::InvalidInput(
                "notice window exceeds 2000 identities".to_owned(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn validate_sources(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), AccessError> {
        for stage in &self.stages {
            let kind: Option<String> =
                sqlx::query_scalar("select kind from source where id = $1 for share")
                    .bind(stage.source_id)
                    .fetch_optional(&mut **tx)
                    .await?;
            if kind.as_deref() != Some("notify.smtp") {
                return Err(AccessError::InvalidInput(
                    "source_id must reference a notify.smtp source".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Literal single-pass substitution: values cannot introduce another placeholder.
pub(crate) fn render(text: &str, person: &str, group: &str, expiry: &str, days: &str) -> String {
    let values = [person, group, expiry, days];
    let mut output = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        output.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some((index, placeholder)) =
            PLACEHOLDERS.iter().enumerate().find(|(_, p)| rest.starts_with(**p))
        {
            output.push_str(values[index]);
            rest = &rest[placeholder.len()..];
        } else {
            output.push('{');
            rest = &rest[1..];
        }
    }
    output.push_str(rest);
    output
}

pub(crate) async fn create_window(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant_id: Uuid,
    expires_at: Option<OffsetDateTime>,
    policy: &GrantNoticePolicy,
    origin: Uuid,
) -> Result<Uuid, AccessError> {
    let window_id: Uuid = sqlx::query_scalar("insert into grant_notice_window (grant_id, expires_at, policy, delivery_semantics, process_command_id) values ($1, $2, $3, 'safe_retry', $4) returning id")
        .bind(grant_id).bind(expires_at).bind(sqlx::types::Json(policy)).bind(origin).fetch_one(&mut **tx).await?;
    for (position, stage) in policy.stages.iter().enumerate() {
        let (kind, offset) = match stage.timing {
            GrantNoticeTiming::BeforeExpiry { offset_seconds } => {
                ("before_expiry", Some(i64::from(offset_seconds)))
            }
            GrantNoticeTiming::Expired {} => ("expired", None),
        };
        sqlx::query("insert into grant_notice_stage (window_id, stage_id, position, timing_kind, offset_seconds, source_id, recipients, subject, body) values ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(window_id).bind(&stage.id).bind(i32::try_from(position).expect("at most 20 stages"))
            .bind(kind).bind(offset).bind(stage.source_id)
            .bind(sqlx::types::Json(&stage.recipients)).bind(&stage.subject).bind(&stage.body)
            .execute(&mut **tx).await?;
    }
    Ok(window_id)
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GrantNoticeDeliveryPage {
    pub(crate) items: Vec<GrantNoticeDeliveryItem>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantNoticeDeliveryQuery {
    #[serde(default)]
    after: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub(crate) enum GrantNoticeDeliveryState {
    Pending,
    Sending,
    Sent,
    Failed,
    Uncertain,
    Invalidated,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct GrantNoticeDeliveryItem {
    id: String,
    window_id: String,
    stage_id: String,
    recipient_key: String,
    #[schema(required = true)]
    mail_to: Option<String>,
    state: GrantNoticeDeliveryState,
    #[schema(required = true)]
    reason: Option<String>,
    current: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    sent_at: Option<OffsetDateTime>,
}

#[utoipa::path(get, path = "/api/people/{id}/grants/{grant_id}/notices", tag = "access", security(("session" = [])),
    params(("id" = String, Path), ("grant_id" = String, Path),
        ("after" = Option<Uuid>, Query, description = "Last identity id from the previous page; at most 2000 outcomes per page, current window first")),
    responses((status = 200, body = GrantNoticeDeliveryPage), (status = 400, body = String), (status = 401, body = String), (status = 403, body = String), (status = 404, body = String), (status = 500, body = String)))]
pub(crate) async fn list_grant_notices(
    State(state): State<AppState>,
    _guard: Guard<AccessRead>,
    Path((id, grant_id)): Path<(String, String)>,
    Query(query): Query<GrantNoticeDeliveryQuery>,
) -> Result<Json<GrantNoticeDeliveryPage>, AccessError> {
    let person_id = parse_uuid(&id, "id")?;
    let grant_id = parse_uuid(&grant_id, "grant_id")?;
    let exists: bool = sqlx::query_scalar(
        "select exists(select 1 from access_grant where id = $1 and person_id = $2)",
    )
    .bind(grant_id)
    .bind(person_id)
    .fetch_one(&state.pool)
    .await?;
    if !exists {
        return Err(AccessError::NotFound("no grant with this id"));
    }
    let rows = sqlx::query("select d.id, w.id as window_id, d.stage_id, d.recipient_key, d.mail_to, d.last_state as state, d.last_reason as reason, w.current, d.created_at, d.sent_at from notification_delivery d join grant_notice_window w on w.id = d.window_id where w.grant_id = $1 and ($2::uuid is null or (w.current,w.created_at,w.id,d.created_at,d.id) < (select cw.current,cw.created_at,cw.id,cd.created_at,cd.id from notification_delivery cd join grant_notice_window cw on cw.id=cd.window_id where cd.id=$2 and cw.grant_id=$1)) order by w.current desc, w.created_at desc, w.id desc, d.created_at desc, d.id desc limit 2000")
        .bind(grant_id).bind(query.after).fetch_all(&state.pool).await?;
    let items = rows
        .iter()
        .map(|r| {
            Ok(GrantNoticeDeliveryItem {
                id: r.get::<Uuid, _>("id").to_string(),
                window_id: r.get::<Uuid, _>("window_id").to_string(),
                stage_id: r.get("stage_id"),
                recipient_key: r.get("recipient_key"),
                mail_to: r.get("mail_to"),
                state: r.try_get("state")?,
                reason: r.get("reason"),
                current: r.get("current"),
                created_at: r.get("created_at"),
                sent_at: r.get("sent_at"),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Json(GrantNoticeDeliveryPage { items }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy() -> GrantNoticePolicy {
        serde_json::from_value(json!({"stages":[{"id":"first","timing":{"kind":"before_expiry","offset_seconds":61},"source_id":"00000000-0000-0000-0000-000000000001","recipients":{"kind":"holder"},"subject":"Hello {person_display_name}","body":"{group_external_id} {expiry} {days}"}]})).unwrap()
    }

    #[test]
    fn explicit_policy_accepts_three_stages_and_non_day_duration() {
        let mut p = policy();
        let mut second = p.stages[0].clone();
        second.id = "second".into();
        second.timing = GrantNoticeTiming::BeforeExpiry { offset_seconds: 0 };
        let mut third = second.clone();
        third.id = "third".into();
        third.timing = GrantNoticeTiming::Expired {};
        p.stages.extend([second, third]);
        assert!(p.validate().is_ok());
        assert_eq!(GrantNoticePolicy::default().stages, Vec::new());
    }

    #[test]
    fn policy_rejects_duplicate_ids_equivalent_addresses_and_unsafe_text() {
        let mut p = policy();
        p.stages.push(p.stages[0].clone());
        assert!(p.validate().is_err());
        let mut p = policy();
        p.stages[0].recipients = GrantNoticeRecipients::Addresses {
            addresses: vec!["a@example.test".into(), "A@example.test".into()],
        };
        assert!(p.validate().is_err());
        for text in ["{{person_display_name}}", "{unknown}", "{% eval %}", "x\r\nBcc: x"] {
            let mut p = policy();
            p.stages[0].subject = text.into();
            assert!(p.validate().is_err());
        }
    }

    #[test]
    fn wire_rejects_unknown_fields_null_and_malformed_duration() {
        assert!(serde_json::from_value::<GrantNoticePolicy>(json!(null)).is_err());
        assert!(
            serde_json::from_value::<GrantNoticePolicy>(json!({"stages":[],"extra":true})).is_err()
        );
        for seconds in [json!(-1), json!(1.5), json!("60")] {
            assert!(
                serde_json::from_value::<GrantNoticeTiming>(
                    json!({"kind":"before_expiry","offset_seconds":seconds})
                )
                .is_err()
            );
        }
        assert!(
            serde_json::from_value::<GrantNoticeTiming>(
                json!({"kind":"expired","offset_seconds":0})
            )
            .is_err()
        );
    }

    #[test]
    fn rendering_is_literal_and_does_not_interpret_substituted_values() {
        assert_eq!(
            render(
                "{person_display_name}: {group_external_id} {expiry} {days}",
                "{days}",
                "group",
                "date",
                "2"
            ),
            "{days}: group date 2"
        );
    }

    #[test]
    fn source_identity_is_canonical_even_when_wire_uuid_case_differs() {
        let mut value = serde_json::to_value(policy()).unwrap();
        value["stages"][0]["source_id"] = json!("12345678-ABCD-1234-ABCD-123456789ABC");
        let policy: GrantNoticePolicy = serde_json::from_value(value).unwrap();
        let value = serde_json::to_value(policy).unwrap();
        assert_eq!(value["stages"][0]["source_id"], "12345678-abcd-1234-abcd-123456789abc");
    }

    #[test]
    fn selectors_and_expired_timing_reject_unknown_fields() {
        for kind in ["holder", "manager"] {
            assert!(
                serde_json::from_value::<GrantNoticeRecipients>(
                    json!({"kind":kind,"unknown":true})
                )
                .is_err()
            );
        }
        assert!(
            serde_json::from_value::<GrantNoticeTiming>(json!({"kind":"expired","unknown":true}))
                .is_err()
        );
    }

    #[test]
    fn policy_enforces_duration_stage_and_unicode_text_bounds() {
        let mut p = policy();
        p.stages[0].timing = GrantNoticeTiming::BeforeExpiry { offset_seconds: 315_360_000 };
        p.stages[0].subject = "字".repeat(160);
        p.stages[0].body = "字".repeat(4000);
        assert!(p.validate().is_ok());
        p.stages[0].subject.push('字');
        assert!(p.validate().is_err());
        p.stages[0].subject = "valid".into();
        p.stages[0].timing = GrantNoticeTiming::BeforeExpiry { offset_seconds: 315_360_001 };
        assert!(p.validate().is_err());
        let mut p = policy();
        for i in 1..=20 {
            let mut stage = p.stages[0].clone();
            stage.id = format!("stage{i}");
            p.stages.push(stage);
        }
        assert!(p.validate().is_err());
    }
}
