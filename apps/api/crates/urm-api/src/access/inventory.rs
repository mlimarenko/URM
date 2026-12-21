//! `GET /api/access` — the one canonical access inventory, behind
//! `rbac::Guard<AccessRead>` (`access.read`).
//!
//! The projection answers one question — "who has, or is meant to have, which
//! account in which group" — by reading the two facts URM holds side by side
//! and never by persisting a third:
//!
//!   * `group_membership` is the *observed* source truth: what the directory
//!     sync last saw.
//!   * `access_grant` is the *desired* managed lifecycle: what URM was asked
//!     to write, and what it may revoke.
//!
//! A pair is one row in the current views (`observed OR unrevoked OR a revoke
//! whose membership removal has not finished`). Several historical grants for
//! the same pair collapse into that one row, with the latest relevant grant
//! nested and `active_grant_count` telling how many live authorizations exist
//! — overlapping active grants are visibly conflicted (`> 1`), never silently
//! dropped. The `history` view is the one exception: it lists historical grants
//! one row each, preserving the trail the paginated grants endpoint also
//! serves.
//!
//! `management_available` is derived server-side per entry from the owning
//! source's validated config and the provider actions registered in the
//! manifest (`sources::CapabilityCatalog`); the stale `source.capabilities`
//! column and any trial write are never consulted. `filters` is that same
//! entry-level vocabulary handed to the database before the page: the
//! `management` column filters on `CapabilityCatalog`'s decision resolved over
//! the bounded source list, never on a second interpretation of it.

use axum::{
    Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{
    Arguments as _, Postgres, QueryBuilder, Row as _,
    postgres::{PgArguments, PgRow},
};
use time::OffsetDateTime;
use utoipa::ToSchema;

use crate::{
    AppState,
    rbac::{AccessRead, Guard},
    sources::CapabilityCatalog,
    table_filters::{Field, Filters, Kind},
};

use super::{
    AccessError, AccessGrantItem, DEFAULT_PAGE_SIZE, MAX_OFFSET, MAX_PAGE_SIZE, row_to_item,
};

/// The views the inventory serves. `all` is the default current projection.
const ACCESS_VIEWS: [&str; 6] =
    ["all", "managed", "observed", "approaching", "attention", "history"];
const DEFAULT_VIEW: &str = "all";
/// Upper bound on `q`, in characters after trimming — the same boundary
/// `people.rs` applies to its search.
const MAX_QUERY_LEN: usize = 200;

#[derive(Debug, Deserialize)]
pub(crate) struct AccessInventoryQuery {
    #[serde(default)]
    person_id: Option<String>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    view: Option<String>,
    /// Column filters as one JSON object; see `ACCESS_FILTER_FIELDS` for the
    /// columns a caller may name.
    #[serde(default)]
    filters: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
}

/// One account-in-group as the SPA reads it. `id` is the stable
/// `account_id:group_id` pair key; `grant` is the latest relevant grant, or
/// `null` for an observed-only membership. `observed_at` is the source's last
/// accepted membership snapshot, whether present or absent (never a URM action time);
/// `account_absent_since` marks an account the sync no longer finds.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessEntry {
    id: String,
    person_id: String,
    person_name: String,
    account_id: String,
    account_external_id: String,
    #[schema(required = true)]
    account_locator_dn: Option<String>,
    account_name: String,
    source_id: String,
    source_name: String,
    group_id: String,
    group_external_id: String,
    #[schema(required = true)]
    group_locator_dn: Option<String>,
    group_name: String,
    observed: bool,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    observed_at: Option<OffsetDateTime>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    account_absent_since: Option<OffsetDateTime>,
    management_available: bool,
    #[schema(required = true)]
    management_unavailable_reason: Option<String>,
    active_grant_count: i64,
    #[schema(required = true)]
    grant: Option<AccessGrantItem>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessInventoryPage {
    items: Vec<AccessEntry>,
    /// Counts every row matching the filters, ignoring `limit`/`offset`, read
    /// from the same REPEATABLE READ snapshot as `items`.
    total: i64,
    limit: i64,
    offset: i64,
    /// Source choices in this person's scope (or the whole inventory), not only this page.
    sources: Vec<AccessSourceChoice>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessSourceChoice {
    id: String,
    name: String,
}

// SQL owns pair selection and filtering once; count/page add only their
// projection. Both statements read the same `filtered` CTE: the column prefix
// stops at its filter slot, so the predicates are appended once and neither
// projection carries a second copy of the filter.
const INVENTORY_CTE: &str = include_str!("inventory.sql");
/// The marker `inventory.sql` ends its predicate block with; everything after
/// it is the CTE's closing paren.
const COLUMN_FILTER_SLOT: &str = "-- column filters";
const COUNT_TAIL: &str = " select count(*) from filtered";
const PAGE_TAIL: &str = " select * from filtered \
    order by source_name, person_name, account_external_id, group_name, account_id, group_id, \
    granted_at desc nulls last, id desc nulls last limit ";

/// The status cell's own vocabulary — `EntryStatus`' branch order, with the
/// label `directoryState` (`vocabulary.ts`) or `observationLabel`
/// (`lib/access-inventory.ts`) returns for it.
const ENTRY_STATUSES: &[&str] = &[
    "write_in_flight",
    "added",
    "recorded",
    "write_failed",
    "writing",
    "unknown",
    "removed",
    "nothing_to_remove",
    "removal_failed",
    "awaiting_removal",
    "account_absent",
    "observation_unknown",
    "unverified",
    "present",
    "absent",
];

// The `EntryStatus` precedence, then the two label functions it calls, restated
// in SQL over the entry's own columns — never a coarser category:
//
//   * A claimed write with no confirmed result is `write_in_flight` first.
//   * A grant that needs attention (`failed`, a removal error, a revoked grant
//     whose membership is still present, `pending`) renders `directoryState`:
//     without `revoke_reason`, the `apply_state` label (`added`, `recorded`,
//     `write_failed`, `writing`, `unknown`); with one, `removed` for a removed
//     membership, `nothing_to_remove` for `recorded` and `failed`, then
//     `removal_failed`, otherwise `awaiting_removal`.
//   * Everything else renders `observationLabel`: `account_absent` for an
//     account the sync no longer finds, `observation_unknown` without a
//     snapshot, `unverified` for a write or a directory effect newer than that
//     snapshot, then `present` or `absent`.
//
// `unknown` stays unreachable while `access_grant_apply_state_check` admits only
// pending/applied/recorded/failed; the branch is kept because the label
// function keeps it.
const ENTRY_STATUS_EXPRESSION: &str = "case \
    when e.write_in_flight then 'write_in_flight' \
    when e.id is not null and (e.apply_state = 'failed' \
        or nullif(e.remove_error, '') is not null \
        or (e.revoked_at is not null and e.membership_removed_at is null) \
        or e.apply_state = 'pending') \
    then case \
        when e.revoke_reason is null \
        then case e.apply_state \
            when 'applied' then 'added' \
            when 'recorded' then 'recorded' \
            when 'failed' then 'write_failed' \
            when 'pending' then 'writing' \
            else 'unknown' \
            end \
        when e.membership_removed_at is not null then 'removed' \
        when e.apply_state = 'recorded' then 'nothing_to_remove' \
        when e.apply_state = 'failed' then 'nothing_to_remove' \
        when nullif(e.remove_error, '') is not null then 'removal_failed' \
        else 'awaiting_removal' \
        end \
    when e.absent_since is not null then 'account_absent' \
    when e.observed_at is null then 'observation_unknown' \
    when e.write_in_flight then 'unverified' \
    when coalesce(e.membership_removed_at, e.applied_at) > e.observed_at then 'unverified' \
    when e.observed then 'present' \
    else 'absent' \
    end";

// The same projected labels feed the response and the column predicates.
// Global q deliberately retains the raw identity/name search.
const ACCESS_FILTER_FIELDS: &[Field] = &[
    Field { name: "access", expression: "e.group_label", kind: Kind::Text },
    Field { name: "person", expression: "e.person_name", kind: Kind::Text },
    Field { name: "account", expression: "e.account_label", kind: Kind::Text },
    Field { name: "source", expression: "e.source_id", kind: Kind::Uuid },
    Field { name: "term", expression: "(e.expires_at at time zone 'UTC')::date", kind: Kind::Date },
    Field { name: "status", expression: ENTRY_STATUS_EXPRESSION, kind: Kind::Enum(ENTRY_STATUSES) },
    Field {
        name: "management",
        expression: "case when not e.manageable then 'read_only' \
            when e.id is not null then 'managed' else 'observed' end",
        kind: Kind::Enum(&["read_only", "managed", "observed"]),
    },
];

/// Builds one statement over the shared `INVENTORY_CTE`: the fixed predicate
/// arrives as pre-bound `$1`..`$5` arguments, the column filters are appended
/// by `Filters::push` (so their placeholders follow at `$6`), and `tail`
/// closes the CTE and adds the projection.
fn inventory_query(
    arguments: PgArguments,
    tail: &'static str,
    filters: &Filters,
) -> QueryBuilder<Postgres> {
    let (cte, close) = INVENTORY_CTE
        .split_once(COLUMN_FILTER_SLOT)
        .expect("inventory query has its column predicate slot");
    let mut builder = QueryBuilder::with_arguments(cte, arguments);
    filters.push(&mut builder);
    builder.push(close);
    builder.push(tail);
    builder
}

/// Source ids whose validated provider config allows managed membership writes.
/// This is the same `CapabilityCatalog` decision the page applies per entry;
/// resolving it once over the bounded source list lets the `management` column
/// filter before the page exists, without a second interpretation of it.
async fn resolve_manageable_sources(
    connection: &mut sqlx::PgConnection,
    catalog: &CapabilityCatalog,
) -> Result<Vec<sqlx::types::Uuid>, AccessError> {
    let rows = sqlx::query("select id, kind, config from source")
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            catalog
                .membership_unavailable_reason(
                    &row.get::<String, _>("kind"),
                    &row.get::<Value, _>("config"),
                )
                .is_none()
        })
        .map(|row| row.get::<sqlx::types::Uuid, _>("id"))
        .collect())
}

#[utoipa::path(
    get,
    path = "/api/access",
    tag = "access",
    security(("session" = [])),
    params(
        ("person_id" = Option<String>, Query, description = "Restrict to one person's UUID"),
        ("source_id" = Option<String>, Query, description = "Restrict to one source's UUID"),
        ("q" = Option<String>, Query, description = "Substring match on person/account/source/group"),
        ("view" = Option<String>, Query, description = "all (default) | managed | observed | approaching | attention | history"),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`access`, `person`, `account`, `source`, `term`, `status`, `management`) with optional `text`, `values`, `from` and `to` members; ANDed with `q`/`view`/`person_id`/`source_id` and applied to `total` as well as the page; at most 8192 bytes. `status` selections are the rendered pill: `write_in_flight`, `added`, `recorded`, `write_failed`, `writing`, `unknown`, `removed`, `nothing_to_remove`, `removal_failed`, `awaiting_removal`, `account_absent`, `observation_unknown`, `unverified`, `present`, `absent`"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 50; the server clamps all values to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
    ),
    responses(
        (status = 200, body = AccessInventoryPage),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_access_inventory(
    State(state): State<AppState>,
    _guard: Guard<AccessRead>,
    Query(query): Query<AccessInventoryQuery>,
) -> Result<Json<AccessInventoryPage>, AccessError> {
    let person_id = parse_optional_uuid(query.person_id.as_deref(), "person_id")?;
    let source_id = parse_optional_uuid(query.source_id.as_deref(), "source_id")?;
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(AccessError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }
    let search = query.q.as_deref().map(str::trim).filter(|text| !text.is_empty());
    if search.is_some_and(|text| text.chars().count() > MAX_QUERY_LEN) {
        return Err(AccessError::InvalidInput(format!(
            "q must be at most {MAX_QUERY_LEN} characters"
        )));
    }
    let view = query.view.as_deref().unwrap_or(DEFAULT_VIEW);
    if !ACCESS_VIEWS.contains(&view) {
        return Err(AccessError::InvalidInput(format!(
            "view must be one of {}",
            ACCESS_VIEWS.join(", ")
        )));
    }
    // Parsed and bounded before the transaction: an unsupported column, an
    // operator its kind does not take, an invalid selection or date, and an
    // oversized document all fail here with 400 and never reach SQL.
    let filters = Filters::parse(query.filters.as_deref(), ACCESS_FILTER_FIELDS)
        .map_err(AccessError::InvalidInput)?;

    // COUNT and LIST run on one REPEATABLE READ snapshot, exactly as
    // `list_access_grants` explains: two autocommit statements could disagree
    // on `total` vs. the page whenever a write committed between them.
    let mut tx =
        state.pool.begin().await.map_err(|error| AccessError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;

    // One catalog load for the whole page: the capability decision is per
    // source kind/config, not per row.
    let catalog = CapabilityCatalog::load(&mut tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;

    // The same decision the page derives per entry, resolved once over the
    // bounded source list so the `management` column can filter before the page
    // exists. `Guard<AccessRead>` still admits the request and the CTE is
    // unchanged: this narrows rows, it never widens a permission boundary.
    let manageable_sources = resolve_manageable_sources(&mut tx, &catalog).await?;

    let mut arguments = PgArguments::default();
    arguments.add(person_id).map_err(|error| AccessError::Database(error.to_string()))?;
    arguments.add(source_id).map_err(|error| AccessError::Database(error.to_string()))?;
    arguments.add(search).map_err(|error| AccessError::Database(error.to_string()))?;
    arguments.add(view).map_err(|error| AccessError::Database(error.to_string()))?;
    arguments.add(manageable_sources).map_err(|error| AccessError::Database(error.to_string()))?;

    let mut count_query = inventory_query(arguments.clone(), COUNT_TAIL, &filters);
    let total: i64 = count_query
        .build_query_scalar::<i64>()
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    let mut page_query = inventory_query(arguments, PAGE_TAIL, &filters);
    page_query.push_bind(limit).push(" offset ").push_bind(offset);
    let rows = page_query
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| AccessError::Database(error.to_string()))?;
    let items = rows.iter().map(|row| inventory_entry(row, &catalog, view == "history")).collect();
    let sources = sqlx::query("select distinct s.id, s.name from source s join account a on a.source_id = s.id \
        where a.person_id is not null and ($1::uuid is null or a.person_id = $1) \
        and (exists(select 1 from group_membership gm where gm.account_id = a.id) \
             or exists(select 1 from access_grant g where g.account_id = a.id)) order by s.name, s.id")
        .bind(person_id).fetch_all(&mut *tx).await
        .map_err(|error| AccessError::Database(error.to_string()))?
        .iter().map(|row| AccessSourceChoice { id: super::uuid_col(row, "id"), name: row.get("name") }).collect();

    tx.commit().await.map_err(|error| AccessError::Database(error.to_string()))?;

    Ok(Json(AccessInventoryPage { items, total, limit, offset, sources }))
}

fn parse_optional_uuid(
    value: Option<&str>,
    field: &str,
) -> Result<Option<sqlx::types::Uuid>, AccessError> {
    value.map(|text| super::parse_uuid(text, field)).transpose()
}

/// The stable pair key. One row per `(account_id, group_id)` in the current
/// views; history repeats it and differentiates through the nested grant id.
fn pair_key(account_id: &str, group_id: &str) -> String {
    format!("{account_id}:{group_id}")
}

struct EntryCore {
    person_id: String,
    person_name: String,
    account_id: String,
    account_external_id: String,
    account_name: String,
    source_id: String,
    source_name: String,
    source_kind: String,
    source_config: Value,
    group_id: String,
    group_external_id: String,
    group_name: String,
    /// Observed membership model of the group (`directory_group.attributes`).
    membership_support: Option<String>,
    observed: bool,
    observed_at: Option<OffsetDateTime>,
    account_absent_since: Option<OffsetDateTime>,
}

fn entry_core(row: &PgRow) -> EntryCore {
    let group_attributes = parse_group_attributes(row.get("group_attributes"));
    EntryCore {
        person_id: super::uuid_col(row, "person_id"),
        person_name: row.get("person_name"),
        account_id: super::uuid_col(row, "account_id"),
        account_external_id: row.get("account_external_id"),
        account_name: row.get("account_label"),
        source_id: super::uuid_col(row, "source_id"),
        source_name: row.get("source_name"),
        source_kind: row.get("source_kind"),
        source_config: row.get("source_config"),
        group_id: super::uuid_col(row, "group_id"),
        group_external_id: row.get("group_external_id"),
        group_name: row.get("group_label"),
        membership_support: group_attributes
            .get("membership_support")
            .and_then(Value::as_str)
            .map(str::to_owned),
        observed: row.get("observed"),
        observed_at: row.get("observed_at"),
        account_absent_since: row.get("absent_since"),
    }
}

/// The management capability and its failure reason, derived from the owning
/// source's validated config AND the group's observed model. The source is
/// necessary but not sufficient: a POSIX/mixed/unknown/absent model fails
/// closed with its own reason.
fn management(core: &EntryCore, catalog: &CapabilityCatalog) -> (bool, Option<String>) {
    crate::sources::group_management_decision(
        &core.source_kind,
        &core.source_config,
        &core.group_external_id,
        catalog.membership_unavailable_reason(&core.source_kind, &core.source_config),
        core.membership_support.as_deref(),
    )
}

/// Parse a `directory_group.attributes` JSON text into an object, or an empty
/// object when it is absent or malformed — an unreadable model fails closed to
/// "unknown", it never becomes a writable guess.
fn parse_group_attributes(text: Option<String>) -> Value {
    text.and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

fn inventory_entry(row: &PgRow, catalog: &CapabilityCatalog, history: bool) -> AccessEntry {
    let core = entry_core(row);
    let (management_available, management_unavailable_reason) =
        if core.account_absent_since.is_some()
            || row.get::<Option<OffsetDateTime>, _>("retired_at").is_some()
        {
            (false, Some("account absent or person retired".to_owned()))
        } else {
            management(&core, catalog)
        };
    let grant = row.get::<Option<sqlx::types::Uuid>, _>("id").map(|_| row_to_item(row));
    let pair = pair_key(&core.account_id, &core.group_id);
    let id = if history {
        grant.as_ref().map_or_else(|| pair.clone(), |grant| format!("{pair}:{}", grant.id))
    } else {
        pair
    };
    AccessEntry {
        id,
        person_id: core.person_id,
        person_name: core.person_name,
        account_id: core.account_id,
        account_external_id: core.account_external_id,
        account_locator_dn: row.get("account_locator_dn"),
        account_name: core.account_name,
        source_id: core.source_id,
        source_name: core.source_name,
        group_id: core.group_id,
        group_external_id: core.group_external_id,
        group_locator_dn: row.get("group_locator_dn"),
        group_name: core.group_name,
        observed: core.observed,
        observed_at: core.observed_at,
        account_absent_since: core.account_absent_since,
        management_available,
        management_unavailable_reason,
        active_grant_count: row.get("active_grant_count"),
        grant,
    }
}
