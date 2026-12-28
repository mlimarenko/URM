//! `/api/audit/events` — read-only listing of the append-only `audit_event`
//! trail, behind `rbac::Guard<AuditRead>` (`audit.read` in
//! `migrations/0001_init.sql`'s `permission` catalog).
//!
//! The module never writes `audit_event` (a trigger already forbids
//! `update`/`delete`; inserts belong to the modules that perform the
//! recorded actions — `auth`, `sources`, `secrets`, `settings`,
//! `bootstrap`). `actor` joins `principal` for the login/display name and is
//! `null` when `actor_principal_id` is `null` (a bootstrap write) or the
//! principal is gone (`on delete set null`).
//!
//! Listing is server-paginated the same way `people.rs` paginates — the
//! `limit`/`offset` caps and the 400-on-overflow choice mirror that module's
//! bounded SPA reads (docs/en/architecture.md).
//! `order by occurred_at desc, id desc` is a stable order for pagination: a
//! caller walking pages never sees a row twice or miss one when two events
//! share a timestamp.
//!
//! The table's own columns filter server-side through the `filters` query
//! parameter (`crate::table_filters`), `ANDed` with the global `action`/`actor`
//! parameters. The predicate is built once and used by both the COUNT and the
//! page, so `total` counts exactly the rows the page walks and `offset` pages
//! through the filtered set rather than the whole trail.
//!
//! `person_id` narrows the same COUNT/page predicate to one person's audited
//! changes: exact `person.*` targets, grant audit actions whose exact target is
//! an `access_grant` UUID owned by that person, and run-level events whose
//! `run_id` is proven through `access_process_command.grant_ids` without any
//! other person's grant in the run. A proven grant or run link is exposed as
//! optional `grant_id`/`run_id` fields; the unfiltered listing and export keep
//! their existing shape.
//!
//! Every id is serialized as `String` and `occurred_at` as RFC 3339 text —
//! the same wire conventions `people.rs` documents (the workspace's `uuid`
//! and `time` deps have no `serde-human-readable` feature).

use std::fmt::Write as _;

use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder, Row as _};
use tracing::warn;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    AppState,
    people::escape_like_pattern,
    rbac::{
        AccessRead, AuditRead, Guard, PeopleApprove, PeopleCreate, PeopleRead, RunsRead, RunsStart,
        TemplatesPublish,
    },
    table_filters::{Field, Filters, Kind},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/audit/events", get(list_audit_events))
        .route("/api/audit/export", get(export_audit_events))
}

/// Hard upper bound on `limit`, applied regardless of what the caller
/// requests. Larger than `people.rs`'s 100 by design: the audit trail is the
/// section a reader most often wants a wide window of at once, and 200 rows
/// is still far short of a full dump.
const MAX_PAGE_SIZE: i64 = 200;
const DEFAULT_PAGE_SIZE: i64 = 50;
/// Upper bound on `offset`. Rejected with 400 rather than clamped (the choice
/// `limit` gets) — the same honesty `people.rs` documents for its own cap.
const MAX_OFFSET: i64 = 10_000;
/// Upper bound on the `action`/`actor` filter values, in characters after
/// trimming — a longer string is not a filter, it is a payload.
const MAX_FILTER_LEN: usize = 100;

/// The columns the SPA table offers, keyed by its own column ids. Any other
/// column is rejected before SQL, and every expression is a `'static` fragment
/// of this module — a caller names a column, never a query.
///
/// `time` is the UTC calendar day of `occurred_at`: the table shows the
/// timestamp, while a date filter compares days. `event` is the action code
/// the cell localises through the SPA's `auditActionOptions`, so a selection
/// is a canonical code — matched exactly, and open to actions this build has
/// no label for. `actor` is the principal's display name — what the actor cell
/// renders — while the global `actor` parameter keeps matching the login
/// subject too.
const FILTER_FIELDS: &[Field] = &[
    Field {
        name: "time",
        expression: "(audit_event.occurred_at at time zone 'utc')::date",
        kind: Kind::Date,
    },
    Field { name: "event", expression: "audit_event.action", kind: Kind::Values },
    Field { name: "object", expression: "audit_event.target", kind: Kind::Text },
    Field { name: "actor", expression: "principal.display_name", kind: Kind::Text },
];

// `left join principal` — never `join` — so an event whose principal is null
// (bootstrap writes) or deleted (`on delete set null`) still lists with
// `actor: null` instead of vanishing from the trail.
const COUNT_BASE: &str = "select count(*) from audit_event \
     left join principal on principal.id = audit_event.actor_principal_id";
const LIST_COLUMNS: &str = "select audit_event.id, audit_event.action, audit_event.target, \
            audit_event.occurred_at, principal.subject, principal.display_name";
const LIST_FROM: &str = " from audit_event \
     left join principal on principal.id = audit_event.actor_principal_id";
const LIST_BASE: &str = "select audit_event.id, audit_event.action, audit_event.target, \
            audit_event.occurred_at, principal.subject, principal.display_name \
     from audit_event \
     left join principal on principal.id = audit_event.actor_principal_id";

/// The count, page and export share the global and column predicates.
fn push_predicate(
    builder: &mut QueryBuilder<Postgres>,
    action: Option<&str>,
    actor: Option<&str>,
    filters: &Filters,
) {
    // `action` stays an exact match; `actor` keeps matching the subject OR the
    // display name, with `escape '\'` so the pattern's escaping is not a no-op.
    builder.push(" where (");
    builder.push_bind(action);
    builder.push("::text is null or audit_event.action = ");
    builder.push_bind(action);
    builder.push(") and (");
    builder.push_bind(actor);
    builder.push("::text is null or principal.subject ilike ");
    builder.push_bind(actor);
    builder.push(" escape '\\' or principal.display_name ilike ");
    builder.push_bind(actor);
    builder.push(" escape '\\')");
    filters.push(builder);
}

/// Appends the exact person filter to the shared COUNT/page predicate. Every
/// branch is grounded in a canonical identifier: `person.*` needs the exact
/// target, grant actions need the exact `access_grant.id` target owned by the
/// person, and run events need `run_id` proven through process command grants.
/// A run that references another person's grant (or an unattributable grant) is
/// excluded so a shared run never mixes two people's events.
fn push_person_predicate(
    builder: &mut QueryBuilder<Postgres>,
    person_id: sqlx::types::Uuid,
    person_text: &str,
    include_runs: bool,
) {
    builder.push(" and ((audit_event.action like 'person.%' and audit_event.target = ");
    builder.push_bind(person_text);
    builder.push(
        ") or (audit_event.action like 'access.grant.%' and exists ( \
         select 1 from access_grant person_grant \
         where person_grant.person_id = ",
    );
    builder.push_bind(person_id);
    builder.push(" and person_grant.id::text = audit_event.target))");
    if include_runs {
        builder.push(
            " or (audit_event.action like 'run.%' and audit_event.run_id is not null \
             and exists (select 1 from access_process_command proven_command \
                 join access_grant proven_grant \
                   on proven_grant.id = any(proven_command.grant_ids) \
                 where proven_command.run_id = audit_event.run_id \
                   and proven_grant.person_id = ",
        );
        builder.push_bind(person_id);
        builder.push(
            ") and not exists (select 1 from access_process_command shared_command \
                 cross join lateral unnest(shared_command.grant_ids) as shared_ref(grant_id) \
                 left join access_grant shared_grant on shared_grant.id = shared_ref.grant_id \
                 where shared_command.run_id = audit_event.run_id \
                   and (shared_grant.person_id is null or shared_grant.person_id <> ",
        );
        builder.push_bind(person_id);
        builder.push(")))");
    }
    builder.push(")");
}

/// Appends the optional enrichment columns used only by the person-filtered
/// page. `resolved_grant_id` is the exact grant target proven to belong to the
/// person. `resolved_run_id` is a run event's stored `run_id`, or — for grant
/// create/revoke events only and only when the runs permission is held — the
/// single run whose matching process command action references that grant.
fn push_person_projection(
    builder: &mut QueryBuilder<Postgres>,
    person_id: sqlx::types::Uuid,
    include_runs: bool,
) {
    builder.push(
        ", case when audit_event.action like 'access.grant.%' then ( \
         select grant_target.id::text from access_grant grant_target \
         where grant_target.person_id = ",
    );
    builder.push_bind(person_id);
    builder.push(
        " and grant_target.id::text = audit_event.target limit 1) \
         else null end as resolved_grant_id, \
         case when audit_event.action like 'run.%' then audit_event.run_id::text",
    );
    if include_runs {
        builder.push(
            " when audit_event.action in ('access.grant.create','access.grant.revoke') then \
             (select case when count(distinct linked_command.run_id) = 1 \
                  then min(linked_command.run_id::text) end \
              from access_process_command linked_command \
              where linked_command.action = case audit_event.action \
                    when 'access.grant.create' then 'access.grant' else 'access.revoke' end \
                and exists (select 1 from access_grant linked_grant \
                    where linked_grant.person_id = ",
        );
        builder.push_bind(person_id);
        builder.push(
            " and linked_grant.id::text = audit_event.target \
                      and linked_grant.id = any(linked_command.grant_ids)))",
        );
    } else {
        builder.push(" when false then null::text");
    }
    builder.push(" else null end as resolved_run_id");
}

/// Reads column `name` of `row` as a `uuid` and renders it as a `String` —
/// the module-doc convention (the workspace's `uuid` dep has no serde
/// feature).
pub(crate) fn uuid_col(row: &sqlx::postgres::PgRow, name: &str) -> String {
    row.get::<sqlx::types::Uuid, _>(name).to_string()
}

/// Trimmed filter value, or `None` when blank — the same normalization
/// `people.rs` applies to its `q` filter, so an empty filter field sends no
/// constraint rather than a `%%` match-everything pattern.
fn optional_filter(value: Option<&str>) -> Option<String> {
    match value.map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(text.to_owned()),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListAuditEventsQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    /// Column filters as one JSON object; see [`FILTER_FIELDS`] for the columns
    /// a caller may name.
    #[serde(default)]
    filters: Option<String>,
    /// Exact person selector: union of that person's directly targeted person
    /// actions, grant audit events proven by `access_grant.person_id`, and
    /// safe run events proven through process command grant links.
    #[serde(default)]
    person_id: Option<String>,
}

/// The acting principal, joined from `audit_event.actor_principal_id`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AuditActor {
    subject: String,
    display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AuditEventSummary {
    id: String,
    action: String,
    target: String,
    /// Readable target when the caller can read the referenced object.
    #[serde(skip_serializing_if = "Option::is_none")]
    target_label: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    occurred_at: time::OffsetDateTime,
    /// Always present on the wire, `null` when the event has no principal —
    /// the "required but nullable" shape `people::AccountDetail` uses.
    #[schema(required = true)]
    actor: Option<AuditActor>,
    /// Exact grant UUID when a grant audit event targets a grant owned by the
    /// filtered person; omitted otherwise and always omitted without `person_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    grant_id: Option<String>,
    /// Internal run UUID when proven for the person: a run event's stored
    /// `run_id`, or a grant create/revoke event's unambiguous matching process
    /// command run. Omitted otherwise and always omitted without `person_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AuditEventList {
    items: Vec<AuditEventSummary>,
    /// Counts every event matching the filters, ignoring `limit`/`offset` —
    /// the pagination denominator the SPA renders.
    total: i64,
}

#[utoipa::path(
    get,
    path = "/api/audit/events",
    tag = "audit",
    security(("session" = [])),
    params(
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 200, description = "Defaults to 50; the server clamps all values to 1..=200"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
        ("action" = Option<String>, Query, maximum = 100, description = "Exact match on the event action"),
        ("actor" = Option<String>, Query, maximum = 100, description = "Matches the actor's subject or display name by substring; `%` and `_` are matched literally"),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`time`, `event`, `object`, `actor`) with optional `text`, `values`, `from` and `to` members; ANDed with `action`/`actor` and applied to `total` as well as the page"),
        ("person_id" = Option<Uuid>, Query, description = "Exact person UUID: returns that person's `person.*` events by exact target, grant audit events whose exact target is an `access_grant` owned by the person, and run events whose `run_id` is proven through `access_process_command.grant_ids` without another person's grant in the run. Requires `people.read` and `access.read`; `runs.read` gates run events and run links. Proven links are returned as optional `grant_id` and `run_id` fields"),
    ),
    responses(
        (status = 200, body = AuditEventList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_audit_events(
    State(state): State<AppState>,
    guard: Guard<AuditRead>,
    Query(query): Query<ListAuditEventsQuery>,
) -> Result<Json<AuditEventList>, AuditError> {
    let include_runs = if query.person_id.is_some() {
        if !guard.holds::<PeopleRead>() || !guard.holds::<AccessRead>() {
            return Err(AuditError::Forbidden);
        }
        guard.holds::<RunsRead>()
    } else {
        false
    };
    let global = query.person_id.is_none();
    let mut result = audit_page_with_runs(&state.pool, query, include_runs).await?;
    if global {
        enrich_targets(&state.pool, &guard, &mut result.items).await?;
    }
    Ok(Json(result))
}

async fn enrich_targets(
    pool: &sqlx::PgPool,
    guard: &Guard<AuditRead>,
    items: &mut [AuditEventSummary],
) -> Result<(), AuditError> {
    let actions: Vec<&str> = items.iter().map(|item| item.action.as_str()).collect();
    let targets: Vec<&str> = items.iter().map(|item| item.target.as_str()).collect();
    let ids: Vec<Option<Uuid>> = items.iter().map(|item| item.id.parse().ok()).collect();
    let target_ids: Vec<Option<Uuid>> = items.iter().map(|item| item.target.parse().ok()).collect();
    let template_names: Vec<Option<&str>> = items
        .iter()
        .map(|item| match item.action.as_str() {
            "template.create"
            | "template.update"
            | "template.publish"
            | "template.delete"
            | "template.catalog.publish" => Some(item.target.as_str()),
            "template.schedule.create"
            | "template.schedule.update"
            | "template.schedule.delete" => item.target.rsplit_once('/').and_then(|(name, id)| {
                id.parse::<Uuid>().ok().map(|_| name).filter(|name| !name.is_empty())
            }),
            _ => None,
        })
        .collect();
    let rows = sqlx::query(
        "select input.ordinality, case
          when input.action = 'person.create' or input.action like 'person.create.%' then
            coalesce(nullif(concat_ws(' ', r.payload->>'given_name', r.payload->>'surname'), ''),
                     nullif(concat_ws(' ', cr.given_name, cr.surname), ''))
          when input.action like 'person.%' then p.display_name
          when input.action like 'access.grant.%' then
            coalesce(nullif(dg.attributes->>'name', ''), nullif(dg.attributes->>'cn', ''),
                     nullif(dg.attributes->>'display_name', ''))
          when input.action like 'run.%' then coalesce(ru.template_name, ru.workflow_type)
        end as label, t.name as template_name, t.body as template_body
        from unnest($1::text[], $2::text[], $10::uuid[], $11::uuid[], $12::text[]) with ordinality as input(action, target, id, target_id, template_name, ordinality)
        left join audit_event ae on ae.id = input.id and $5 and input.action like 'run.%'
        left join person p on $3 and input.action like 'person.%'
          and p.id = input.target_id
        left join access_grant g on $4 and input.action like 'access.grant.%'
          and g.id = input.target_id
        left join directory_group dg on dg.id = g.group_id
        left join run_form_wait fw on $5 and input.action = 'run.form.submit' and fw.id = input.target_id
        left join run ru on $5 and input.action like 'run.%'
          and (ru.id = coalesce(ae.run_id, fw.run_id) or (ae.run_id is null and input.action = 'run.cancel_requested'
               and ru.temporal_run_id = input.target))
        left join person_request r on ($6 or ($7 and r.requested_by_principal_id = $8))
          and (input.action = 'person.create' or input.action like 'person.create.%') and r.id = input.target_id
        left join person_create_request cr on ($6 or ($7 and cr.requested_by_principal_id = $8))
          and (input.action = 'person.create' or input.action like 'person.create.%') and cr.id = input.target_id
        left join template t on ($9 or ($13 and t.published)) and t.name = input.template_name",
    )
    .bind(actions)
    .bind(targets)
    .bind(guard.holds::<PeopleRead>())
    .bind(guard.holds::<AccessRead>())
    .bind(guard.holds::<RunsRead>())
    .bind(guard.holds::<PeopleApprove>())
    .bind(guard.holds::<PeopleCreate>())
    .bind(guard.principal_id)
    .bind(guard.holds::<TemplatesPublish>())
    .bind(ids)
    .bind(target_ids)
    .bind(template_names)
    .bind(guard.holds::<RunsStart>())
    .fetch_all(pool)
    .await
    .map_err(|error| AuditError::Database(error.to_string()))?;
    for row in rows {
        let ordinal: i64 = row.get("ordinality");
        if let Ok(index) = usize::try_from(ordinal - 1) {
            if let Some(item) = items.get_mut(index) {
                let template_name: Option<String> = row.get("template_name");
                item.target_label = if let Some(name) = template_name {
                    let body: serde_json::Value = row.get("template_body");
                    Some(crate::templates::template_display_title(&name, &body))
                } else {
                    row.get::<Option<String>, _>("label").filter(|label| {
                        !label.trim().is_empty()
                            && (!item.action.starts_with("access.grant.")
                                || (label.parse::<Uuid>().is_err() && !label.contains('=')))
                    })
                };
            }
        }
    }
    Ok(())
}

/// The shared `GET /api/audit/events` read: the same filter validation and the
/// same one-snapshot COUNT/LIST pair for the session route and the MCP surface.
pub(crate) async fn audit_page(
    pool: &sqlx::PgPool,
    query: ListAuditEventsQuery,
) -> Result<AuditEventList, AuditError> {
    audit_page_with_runs(pool, query, false).await
}

/// Like [`audit_page`], with the caller's `runs.read` decision for the
/// person-filtered run events and run links. Without it the person filter
/// still returns the person/grant events it is allowed to expose.
pub(crate) async fn audit_page_with_runs(
    pool: &sqlx::PgPool,
    query: ListAuditEventsQuery,
    include_runs: bool,
) -> Result<AuditEventList, AuditError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(AuditError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }

    // Validated before the transaction opens: an unknown column, operator or
    // non-date value is a 400, not a statement Postgres has to reject.
    let filters = Filters::parse(query.filters.as_deref(), FILTER_FIELDS)
        .map_err(AuditError::InvalidInput)?;

    let action = match optional_filter(query.action.as_deref()) {
        None => None,
        Some(text) => {
            if text.chars().count() > MAX_FILTER_LEN {
                return Err(AuditError::InvalidInput(format!(
                    "action must be at most {MAX_FILTER_LEN} characters"
                )));
            }
            Some(text)
        }
    };
    let actor = match optional_filter(query.actor.as_deref()) {
        None => None,
        Some(text) => {
            if text.chars().count() > MAX_FILTER_LEN {
                return Err(AuditError::InvalidInput(format!(
                    "actor must be at most {MAX_FILTER_LEN} characters"
                )));
            }
            Some(format!("%{}%", escape_like_pattern(&text)))
        }
    };
    let person = match query.person_id.as_deref() {
        None => None,
        Some(raw) => {
            let parsed = raw
                .parse::<sqlx::types::Uuid>()
                .map_err(|_| AuditError::InvalidInput("person_id must be a UUID".to_owned()))?;
            Some((parsed, parsed.to_string()))
        }
    };

    // COUNT and LIST run on one REPEATABLE READ snapshot, exactly as
    // `people.rs` explains: two independent statements could disagree on
    // `total` vs. the page whenever a write committed between them.
    let mut tx = pool.begin().await.map_err(|error| AuditError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| AuditError::Database(error.to_string()))?;

    let total: i64 = {
        let mut count = QueryBuilder::<Postgres>::new(COUNT_BASE);
        push_predicate(&mut count, action.as_deref(), actor.as_deref(), &filters);
        if let Some((person_id, person_text)) = &person {
            push_person_predicate(&mut count, *person_id, person_text, include_runs);
        }
        count
            .build_query_scalar::<i64>()
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| AuditError::Database(error.to_string()))?
    };

    let filtered = person.is_some();
    let mut page = QueryBuilder::<Postgres>::new(LIST_COLUMNS);
    if let Some((person_id, _)) = &person {
        push_person_projection(&mut page, *person_id, include_runs);
    }
    page.push(LIST_FROM);
    push_predicate(&mut page, action.as_deref(), actor.as_deref(), &filters);
    if let Some((person_id, person_text)) = &person {
        push_person_predicate(&mut page, *person_id, person_text, include_runs);
    }
    page.push(" order by audit_event.occurred_at desc, audit_event.id desc limit ");
    page.push_bind(limit);
    page.push(" offset ");
    page.push_bind(offset);
    let rows = page
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AuditError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| AuditError::Database(error.to_string()))?;

    let items = rows.iter().map(|row| event_from_row(row, filtered)).collect();

    Ok(AuditEventList { items, total })
}

fn event_from_row(row: &sqlx::postgres::PgRow, filtered: bool) -> AuditEventSummary {
    let subject: Option<String> = row.get("subject");
    let display_name: Option<String> = row.get("display_name");
    let actor = match (subject, display_name) {
        (Some(subject), Some(display_name)) => Some(AuditActor { subject, display_name }),
        _ => None,
    };
    let (grant_id, run_id) = if filtered {
        (
            row.get::<Option<String>, _>("resolved_grant_id"),
            row.get::<Option<String>, _>("resolved_run_id"),
        )
    } else {
        (None, None)
    };
    AuditEventSummary {
        id: uuid_col(row, "id"),
        action: row.get("action"),
        target: row.get("target"),
        target_label: None,
        occurred_at: row.get("occurred_at"),
        actor,
        grant_id,
        run_id,
    }
}

const MAX_EXPORT_LIMIT: i64 = 10_000;

#[derive(Debug, Deserialize)]
pub(crate) struct ExportAuditEventsQuery {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    filters: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

fn escape_csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

#[utoipa::path(
    get,
    path = "/api/audit/export",
    tag = "audit",
    security(("session" = [])),
    params(
        ("action" = Option<String>, Query, description = "Exact match on the event action"),
        ("actor" = Option<String>, Query, description = "Matches the actor's subject or display name by substring"),
        ("filters" = Option<String>, Query, description = "The same column-filter JSON as /api/audit/events; ANDed with action/actor before the export limit"),
        ("format" = Option<String>, Query, description = "Export format: 'json' (default) or 'csv'"),
        ("limit" = Option<i64>, Query, description = "Maximum events to export (up to 10000, default 10000)"),
    ),
    responses(
        (status = 200, description = "Exported audit events", body = AuditEventList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn export_audit_events(
    State(state): State<AppState>,
    _guard: Guard<AuditRead>,
    Query(query): Query<ExportAuditEventsQuery>,
) -> Result<Response, AuditError> {
    let limit = query.limit.unwrap_or(MAX_EXPORT_LIMIT).clamp(1, MAX_EXPORT_LIMIT);
    let filters = Filters::parse(query.filters.as_deref(), FILTER_FIELDS)
        .map_err(AuditError::InvalidInput)?;
    let action = match optional_filter(query.action.as_deref()) {
        None => None,
        Some(text) => {
            if text.chars().count() > MAX_FILTER_LEN {
                return Err(AuditError::InvalidInput(format!(
                    "action must be at most {MAX_FILTER_LEN} characters"
                )));
            }
            Some(text)
        }
    };
    let actor = match optional_filter(query.actor.as_deref()) {
        None => None,
        Some(text) => {
            if text.chars().count() > MAX_FILTER_LEN {
                return Err(AuditError::InvalidInput(format!(
                    "actor must be at most {MAX_FILTER_LEN} characters"
                )));
            }
            Some(format!("%{}%", escape_like_pattern(&text)))
        }
    };

    let mut export = QueryBuilder::<Postgres>::new(LIST_BASE);
    push_predicate(&mut export, action.as_deref(), actor.as_deref(), &filters);
    export.push(" order by audit_event.occurred_at desc, audit_event.id desc limit ");
    export.push_bind(limit);
    let rows = export
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(|error| AuditError::Database(error.to_string()))?;

    let items: Vec<AuditEventSummary> = rows.iter().map(|row| event_from_row(row, false)).collect();

    let format = query.format.as_deref().unwrap_or("json").to_ascii_lowercase();
    if format == "csv" {
        let mut csv =
            String::from("id,occurred_at,action,target,actor_subject,actor_display_name\n");
        for item in &items {
            let occurred_at = item
                .occurred_at
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            let subject = item.actor.as_ref().map_or("", |a| a.subject.as_str());
            let display_name = item.actor.as_ref().map_or("", |a| a.display_name.as_str());
            let _ = writeln!(
                csv,
                "{},{},{},{},{},{}",
                escape_csv_field(&item.id),
                occurred_at,
                escape_csv_field(&item.action),
                escape_csv_field(&item.target),
                escape_csv_field(subject),
                escape_csv_field(display_name),
            );
        }
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
            .header(header::CONTENT_DISPOSITION, "attachment; filename=\"audit-export.csv\"")
            .body(Body::from(csv))
            .map_err(|error| AuditError::Database(error.to_string()))?;
        Ok(response)
    } else if format == "json" {
        let total = i64::try_from(items.len()).unwrap_or(0);
        let list = AuditEventList { items, total };
        let json_bytes =
            serde_json::to_vec(&list).map_err(|error| AuditError::Database(error.to_string()))?;
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_DISPOSITION, "attachment; filename=\"audit-export.json\"")
            .body(Body::from(json_bytes))
            .map_err(|error| AuditError::Database(error.to_string()))?;
        Ok(response)
    } else {
        Err(AuditError::InvalidInput("format must be 'json' or 'csv'".to_owned()))
    }
}

#[derive(Debug)]
pub(crate) enum AuditError {
    InvalidInput(String),
    Forbidden,
    Database(String),
}

impl IntoResponse for AuditError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden".to_owned()),
            Self::Database(detail) => {
                warn!(%detail, "audit database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::{AuditActor, AuditEventSummary};

    /// `time::OffsetDateTime` has no fixed wire format on its own — pin the
    /// actual shape the SPA (the only consumer) will parse, the same guard
    /// `people.rs`'s `created_at_serializes_as_rfc_3339` provides.
    #[test]
    fn occurred_at_serializes_as_rfc_3339() {
        let event = AuditEventSummary {
            id: "id".to_owned(),
            action: "action".to_owned(),
            target: "target".to_owned(),
            target_label: None,
            occurred_at: datetime!(2026-04-01 09:15:00 UTC),
            actor: Some(AuditActor {
                subject: "subject".to_owned(),
                display_name: "display".to_owned(),
            }),
            grant_id: None,
            run_id: None,
        };

        let value = serde_json::to_value(&event).expect("AuditEventSummary serializes");

        assert_eq!(
            value["occurred_at"], "2026-04-01T09:15:00Z",
            "occurred_at must be RFC 3339 text, not time's internal component encoding: {value}"
        );
        assert_eq!(
            value["actor"]["subject"], "subject",
            "actor must be an object carrying the principal's subject: {value}"
        );
    }

    /// An event with no principal serializes `actor` as `null`, not as an
    /// omitted key — a reader must be able to tell "no actor" apart from a
    /// forgotten join.
    #[test]
    fn actor_is_null_when_there_is_no_principal() {
        let event = AuditEventSummary {
            id: "id".to_owned(),
            action: "action".to_owned(),
            target: "target".to_owned(),
            target_label: None,
            occurred_at: datetime!(2026-04-01 09:15:00 UTC),
            actor: None,
            grant_id: None,
            run_id: None,
        };

        let value = serde_json::to_value(&event).expect("AuditEventSummary serializes");

        assert_eq!(value["actor"], serde_json::Value::Null, "{value}");
    }
}
