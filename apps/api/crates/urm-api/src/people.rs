//! `/api/people` — read-only directory of `person`/`account`/`directory_group`,
//! behind `rbac::Guard<PeopleRead>` (`people.read` in
//! `migrations/0001_init.sql`'s `permission` catalog). `person`/
//! `account` rows are written only by `internal::sync_people` — this module
//! never writes them.
//!
//! `POST /api/people` is the one write this module accepts, and deliberately
//! not a synchronous create: `apps/api` never reaches an external system
//! (`AGENTS.md`'s boundary rule), so the endpoint records an admin's intent as
//! a `person_create_request` row (`migrations/0001_init.sql`)
//! and answers `202 Accepted`. The worker requests admission of the persisted
//! intent and the shared resource-operation owner executes it. Only a confirmed
//! completion binds `person`/`account`; unknown outcomes remain pending.
//!
//! The person card also carries the person's mailboxes (`mailbox`, written by
//! `internal::sync_mailboxes`), linked by
//! `lower(mailbox.address) = lower(account.attributes->>'mail')`
//! for any non-absent account of that person. That sub-resource additionally
//! requires `mail.read` (`rbac::MailRead`): a session without it gets the card
//! with an empty `mailboxes` list rather than a `403`, so it never reads a
//! mailbox address/state/quota it lacks the permission for.
//!
//! `person_manager` is written from exactly one place: `internal::sync_people`,
//! derived from the catalogue's `manager` attribute. This module only reads the
//! directory; every manager link is a directory fact, and a person with no
//! resolvable manager has no `person_manager` row at all.
//!
//! Lists are server-paginated: [`MAX_PAGE_SIZE`] caps `limit` regardless
//! of what a caller asks for. Capabilities are passed through exactly as
//! `source.capabilities` stores them, `null` included: inventing a shape for
//! a source that has never reported one would advertise unobserved capabilities.
//!
//! Both list endpoints also filter by column server-side: one `filters` query
//! parameter ([`crate::table_filters`]) keyed by the table's own column ids,
//! validated before any statement runs and `ANDed` with the global parameters, so
//! `total` and the page are narrowed by one predicate. A column's expression is
//! the projection its cell renders — see [`PEOPLE_FILTER_FIELDS`].
//!
//! Every id is serialized as `String`, not `sqlx::types::Uuid` directly —
//! the workspace's `uuid` dependency has no `serde` feature enabled
//! (`rbac.rs`'s own convention: accept/return ids as strings, `.parse()` on
//! the way in).
//!
//! `created_at` is serialized with `#[serde(with = "time::serde::rfc3339")]`
//! rather than `time::OffsetDateTime`'s own derive: without the workspace's
//! opt-in `serde-human-readable` feature (not enabled — see `Cargo.toml`),
//! that derive emits its internal numeric-component array, not text — see
//! `tests::created_at_serializes_as_rfc_3339` below.

use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, QueryBuilder, Row as _, postgres::PgRow};
use tracing::warn;
use utoipa::ToSchema;

use crate::{
    AppState,
    crypto::EncryptedSecret,
    rbac::{
        AnyOf, Guard, GuardError, MailRead, PeopleApprove, PeopleCreate, PeopleManage, PeopleRead,
    },
    secrets::insert_audit_event,
    table_filters::{Field, Filters, Kind},
};

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/people", get(list_people).post(create_person_request))
        .route("/api/people/requests", get(list_person_requests))
        .route("/api/people/requests/{id}", get(get_person_request))
        .route("/api/people/requests/{id}/approve", post(approve_person_request))
        .route("/api/people/requests/{id}/reject", post(reject_person_request))
        .route("/api/people/{id}", get(get_person))
        .route("/api/people/{id}/retire", post(retire_person))
}

pub(crate) enum RegistryInputError {
    Forbidden,
    Invalid,
    ManagedGroupUnavailable { field: String, detail: String },
    Database(sqlx::Error),
}

impl From<RegistryInputError> for crate::template_runs::TemplateRunsError {
    fn from(error: RegistryInputError) -> Self {
        match error {
            RegistryInputError::Forbidden => Self::Forbidden,
            RegistryInputError::Invalid => Self::InvalidInput("invalid registry input".to_owned()),
            RegistryInputError::ManagedGroupUnavailable { field, detail } => {
                Self::ManagedGroupUnavailable { field, detail }
            }
            RegistryInputError::Database(error) => Self::Database(error.to_string()),
        }
    }
}

impl From<RegistryInputError> for crate::internal::InternalError {
    fn from(error: RegistryInputError) -> Self {
        match error {
            RegistryInputError::Forbidden => {
                Self::Unprocessable("required registry permissions are unavailable".to_owned())
            }
            RegistryInputError::Invalid => Self::InvalidInput("invalid registry input".to_owned()),
            RegistryInputError::ManagedGroupUnavailable { field, detail } => {
                Self::InvalidInput(format!("field '{field}' {detail}"))
            }
            RegistryInputError::Database(error) => Self::Database(error.to_string()),
        }
    }
}

pub(crate) fn require_registry_input_permissions(
    actor: &crate::auth::principal::PrincipalAuthorization,
    schema: &Value,
    values: &serde_json::Map<String, Value>,
) -> Result<(), RegistryInputError> {
    let ids = crate::form_schema::registry_input_ids(schema, values)
        .map_err(|_| RegistryInputError::Invalid)?;
    if ((!ids.people.is_empty() || !ids.accounts.is_empty()) && !actor.holds("people.read"))
        || (!ids.groups.is_empty() && !actor.holds("access.manage"))
    {
        return Err(RegistryInputError::Forbidden);
    }
    Ok(())
}

pub(crate) async fn admit_registry_inputs(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    context: crate::auth::principal::AuthorizationContext<'_>,
    actor_id: sqlx::types::Uuid,
    schema: &Value,
    values: &serde_json::Map<String, Value>,
) -> Result<(), RegistryInputError> {
    let ids = crate::form_schema::registry_input_ids(schema, values)
        .map_err(|_| RegistryInputError::Invalid)?;
    if ids.people.is_empty() && ids.accounts.is_empty() && ids.groups.is_empty() {
        return Ok(());
    }
    let actor =
        crate::auth::principal::resolve_principal_authorization(&mut **tx, context, actor_id)
            .await
            .map_err(RegistryInputError::Database)?
            .ok_or(RegistryInputError::Forbidden)?;
    require_registry_input_permissions(&actor, schema, values)?;
    crate::sources::admit_managed_group_selections(tx, &actor, schema, values).await?;
    crate::sources::admit_group_ids(tx, &actor, &ids.groups).await?;
    if !ids.people.is_empty() {
        let count: i64 = sqlx::query_scalar("select count(*) from person where id = any($1)")
            .bind(&ids.people)
            .fetch_one(&mut **tx)
            .await
            .map_err(RegistryInputError::Database)?;
        if usize::try_from(count).ok() != Some(ids.people.len()) {
            return Err(RegistryInputError::Invalid);
        }
    }
    if !ids.accounts.is_empty() {
        let count: i64 = sqlx::query_scalar("select count(*) from account where id = any($1)")
            .bind(&ids.accounts)
            .fetch_one(&mut **tx)
            .await
            .map_err(RegistryInputError::Database)?;
        if usize::try_from(count).ok() != Some(ids.accounts.len()) {
            return Err(RegistryInputError::Invalid);
        }
    }
    Ok(())
}

/// Hard upper bound on `limit`, applied regardless of what the caller
/// requests — the enforcement side of "никаких полных выгрузок в SPA".
const MAX_PAGE_SIZE: i64 = 100;
const DEFAULT_PAGE_SIZE: i64 = 20;
/// Upper bound on `offset`. Rejected with 400 rather than clamped (the choice
/// `limit` gets): a caller asking for a window past 10 000 rows has likely
/// computed its page wrong, and a 400 tells it so instead of quietly
/// returning the tail of the directory as if it were the requested window.
const MAX_OFFSET: i64 = 10_000;
/// Upper bound on `q`, in characters after trimming — a longer search string
/// is not a search, it is a payload.
const MAX_SEARCH_LEN: usize = 100;
/// Lower bound on `q`, in characters after trimming: a one-character `%q%`
/// pattern would match nearly every row and is a scan, not a search.
const MIN_SEARCH_LEN: usize = 2;

// The count and the page share one FROM basis and one set of column
// projections, so a `filters` predicate selects exactly the value its cell
// shows and `total` counts exactly the people the page can walk.
// `join` here, not `left join`: a person is listed only through an account that
// still exists in its source, so a person whose every account carries
// `absent_since` — that account disappeared from the directory — drops out of
// both queries the same way a person with no accounts at all always has.
// `get_person` (below) is the honest one about absent accounts — it lists every
// account a person ever had, absent or not, so the card can say which is which;
// only this list view hides a wholly-absent person.
//
// The columns read the projections below — the values the cells render. They are
// correlated subqueries rather than the `primary_account`/`any_account` joins
// this list used to carry: those joins multiplied a person by their accounts and
// left the pick to `distinct on`, so a person with a second account could
// display one account's mail while a column filter matched another. The account
// in the person's own source wins; otherwise the first of its other accounts (by
// `external_id`, then `id`) that carries the attribute.
const PEOPLE_FROM: &str = " from person \
     join source primary_source on primary_source.id = person.primary_source_id \
     join account on account.person_id = person.id and account.absent_since is null";
const PERSON_MAIL: &str = "coalesce(\
     (select a.attributes->>'mail' from account a \
      where a.person_id = person.id and a.source_id = person.primary_source_id \
        and a.absent_since is null order by a.external_id, a.id limit 1), \
     (select a.attributes->>'mail' from account a \
      where a.person_id = person.id and a.absent_since is null \
        and coalesce(a.attributes->>'mail', '') <> '' \
      order by a.external_id, a.id limit 1))";
const PERSON_LOGIN: &str = "coalesce(\
     (select a.attributes->>'login' from account a \
      where a.person_id = person.id and a.source_id = person.primary_source_id \
        and a.absent_since is null order by a.external_id, a.id limit 1), \
     (select a.attributes->>'login' from account a \
      where a.person_id = person.id and a.absent_since is null \
        and coalesce(a.attributes->>'login', '') <> '' \
      order by a.external_id, a.id limit 1))";
/// The person's source-disabled flag as the cell shows it: the account in the
/// person's own source wins, else the first other account (by `external_id`,
/// then `id`) that reports the attribute. One literal, because the `disabled`
/// projection and [`PERSON_STATUS`] must not drift.
macro_rules! person_disabled {
    () => {
        "coalesce(\
         (select (a.attributes->>'disabled')::boolean from account a \
          where a.person_id = person.id and a.source_id = person.primary_source_id \
            and a.absent_since is null order by a.external_id, a.id limit 1), \
         (select (a.attributes->>'disabled')::boolean from account a \
          where a.person_id = person.id and a.absent_since is null \
            and a.attributes ? 'disabled' \
          order by a.external_id, a.id limit 1), \
         false)"
    };
}
const PERSON_DISABLED: &str = person_disabled!();

/// The three statuses the list cell shows — the only selections the `status`
/// column accepts.
const PEOPLE_STATUSES: [&str; 3] = ["active", "disabled", "retired"];

/// The status cell's value: retired wins, then a source-disabled account, else
/// active — the pill's own order, so the `status` column and the pill agree.
const PERSON_STATUS: &str = concat!(
    "case when person.retired_at is not null then 'retired' when ",
    person_disabled!(),
    " then 'disabled' else 'active' end",
);

/// The columns the SPA people table offers, keyed by its own column ids; any
/// other column is rejected before SQL. `source` is the source *name* the cell
/// shows, not its id: the header's options come from `GET /api/sources`, which a
/// reader without `sources.manage` cannot use. The global `source_id` parameter
/// stays the id it always was and is `ANDed` with it.
const PEOPLE_FILTER_FIELDS: &[Field] = &[
    Field { name: "name", expression: "person.display_name", kind: Kind::Text },
    Field { name: "login", expression: PERSON_LOGIN, kind: Kind::Text },
    Field { name: "email", expression: PERSON_MAIL, kind: Kind::Text },
    Field { name: "source", expression: "primary_source.name", kind: Kind::Text },
    Field { name: "status", expression: PERSON_STATUS, kind: Kind::Enum(&PEOPLE_STATUSES) },
];

/// One validated `GET /api/people` page: the window, the global scope and the
/// column filters, checked before a statement runs.
struct PeoplePagePlan {
    limit: i64,
    offset: i64,
    source_id: Option<sqlx::types::Uuid>,
    search: Option<String>,
    status: Option<String>,
    filters: Filters,
}

fn validate_people_page(query: &ListPeopleQuery) -> Result<PeoplePagePlan, PeopleError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(PeopleError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }
    let source_id = query
        .source_id
        .as_deref()
        .map(str::parse::<sqlx::types::Uuid>)
        .transpose()
        .map_err(|_| PeopleError::InvalidInput("source_id must be a UUID".to_owned()))?;
    let search = match query.q.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => {
            let chars = text.chars().count();
            if chars < MIN_SEARCH_LEN {
                return Err(PeopleError::InvalidInput(format!(
                    "q must be at least {MIN_SEARCH_LEN} characters"
                )));
            }
            if chars > MAX_SEARCH_LEN {
                return Err(PeopleError::InvalidInput(format!(
                    "q must be at most {MAX_SEARCH_LEN} characters"
                )));
            }
            Some(format!("%{}%", escape_like_pattern(text)))
        }
    };
    // An unknown column, an unsupported operator or a non-date value is a 400
    // here, not a statement Postgres has to reject.
    let filters = Filters::parse(query.filters.as_deref(), PEOPLE_FILTER_FIELDS)
        .map_err(PeopleError::InvalidInput)?;
    let status = match query.status.as_deref().map(str::trim) {
        Some(value @ ("active" | "disabled" | "retired")) => Some(value.to_owned()),
        _ => None,
    };
    Ok(PeoplePagePlan { limit, offset, source_id, search, status, filters })
}

/// Appends the global predicate and then `filters`, so count and page select the
/// same rows.
fn push_people_scope(
    builder: &mut QueryBuilder<Postgres>,
    source_id: Option<sqlx::types::Uuid>,
    search: Option<&str>,
    status: Option<&str>,
    filters: &Filters,
) {
    // The value is bound twice (`$n is null or <expr> = $m`): `QueryBuilder`
    // numbers its own placeholders, and an absent filter must stay a no-op.
    builder.push(" where (");
    builder.push_bind(source_id);
    builder.push("::uuid is null or account.source_id = ");
    builder.push_bind(source_id);
    builder.push(")");
    if let Some(search) = search {
        builder.push(" and (person.display_name ilike ");
        builder.push_bind(search);
        builder.push(" escape '\\' or coalesce(account.attributes->>'mail', '') ilike ");
        builder.push_bind(search);
        builder.push(" escape '\\' or coalesce(account.attributes->>'login', '') ilike ");
        builder.push_bind(search);
        builder.push(" escape '\\')");
    }
    if let Some(status) = status {
        // The pre-existing per-account branches, verbatim: a person who is both
        // retired and disabled in the source still matches `disabled` here, while
        // the `status` column reads the pill, where retired wins.
        builder.push(" and ((");
        builder.push_bind(status);
        builder.push(
            " = 'active' and person.retired_at is null \
             and not coalesce((account.attributes->>'disabled')::boolean, false)) or (",
        );
        builder.push_bind(status);
        builder.push(
            " = 'disabled' \
             and coalesce((account.attributes->>'disabled')::boolean, false)) or (",
        );
        builder.push_bind(status);
        builder.push(" = 'retired' and person.retired_at is not null))");
    }
    filters.push(builder);
}

// The person card's mailboxes, joined across domains (URM-93): a mailbox matches
// when its address equals one of the person's non-absent accounts' `mail`
// attribute, or when its local-part matches the local-part of `mail` or the
// account's `login`, case-insensitively. `distinct` keeps one mailbox found
// through several accounts to one row; `order by address, id` is deterministic.
// Both sides are filtered on absence: an account no longer in its source must
// not keep linking a mailbox to the card, and a mailbox the source stopped
// reporting (`internal::sync_mailboxes`'s sweep) is history, not current state.
const PERSON_MAILBOXES_QUERY: &str = "select distinct mailbox.id, mailbox.address, \
            mailbox.enabled, mailbox.quota_bytes, mailbox.used_bytes \
     from mailbox \
     join account on ( \
         lower(mailbox.address) = lower(account.attributes->>'mail') \
         or ( \
             position('@' in mailbox.address) > 1 \
             and ( \
                 ( \
                     position('@' in coalesce(account.attributes->>'mail', '')) > 1 \
                     and lower(split_part(mailbox.address, '@', 1)) = \
                         lower(split_part(account.attributes->>'mail', '@', 1)) \
                 ) \
                 or ( \
                     coalesce(account.attributes->>'login', '') <> '' \
                     and lower(split_part(mailbox.address, '@', 1)) = \
                         lower(account.attributes->>'login') \
                 ) \
             ) \
         ) \
     ) \
     where account.person_id = $1 and account.absent_since is null \
       and mailbox.absent_since is null \
     order by mailbox.address, mailbox.id";

// The person's latest offboarding request, joined to the worker's `run` row on
// `temporal_run_id` so the card can link the run without the request having to
// store a foreign key into `run` (a run is history, not owned by the person).
// `left join run`, never `join`: a request that has not started yet has no
// run, and must still render with `run_id: null`. `order by created_at desc,
// id desc` picks the current attempt with a stable tiebreak, the same
// "newest first" rule the grant list uses.
const PERSON_OFFBOARDING_QUERY: &str = "select r.id, r.state, r.created_at, run.id as run_id \
     from person_offboarding_request r \
     left join run on run.temporal_run_id = r.temporal_run_id \
     where r.person_id = $1 \
     order by r.created_at desc, r.id desc \
     limit 1";

/// Upper bound on the free-text retire reason, in characters after trimming: a
/// longer string is a payload, not a note.
const MAX_RETIRE_REASON_LEN: usize = 500;

/// Escapes the `ILIKE` wildcards `%` and `_` plus the escape character `\`
/// itself, so a search for `100%` matches only the literal string rather
/// than "100" followed by anything — the measured defect this closes.
/// The `\` must be escaped too, or a `q` of `\` would itself
/// escape the closing wildcard the handler appends.
pub(crate) fn escape_like_pattern(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Reads column `name` of `row` as a `uuid` and renders it as a `String` —
/// see the module doc for why `Uuid` itself cannot derive `Serialize` here.
fn uuid_col(row: &PgRow, name: &str) -> String {
    row.get::<sqlx::types::Uuid, _>(name).to_string()
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListPeopleQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    /// Column filters as one JSON object; see [`PEOPLE_FILTER_FIELDS`] for the
    /// columns a caller may name.
    #[serde(default)]
    filters: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonSummary {
    id: String,
    display_name: String,
    primary_source_id: String,
    primary_source_name: String,
    #[schema(required = false)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[schema(required = false)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    login: Option<String>,
    #[schema(required = false)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disabled: Option<bool>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
    /// When the person was retired, `null` while they are active. Always
    /// present on the wire (`null`, not omitted) so the list can mark a
    /// retired person without a second request.
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    retired_at: Option<time::OffsetDateTime>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PeopleList {
    items: Vec<PersonSummary>,
    total: i64,
    limit: i64,
    offset: i64,
}

#[utoipa::path(
    get,
    path = "/api/people",
    tag = "people",
    security(("session" = [])),
    params(
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 20; the server clamps all values to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
        ("source_id" = Option<String>, Query),
        ("q" = Option<String>, Query, minimum = 2, maximum = 100, description = "Trimmed; must be 2..=100 characters; `%` and `_` are matched literally"),
        ("status" = Option<String>, Query, description = "Filter by status: 'active', 'disabled', or 'retired'"),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`name`, `login`, `email`, `source`, `status`) with optional `text`, `values`, `from` and `to` members; `source` matches the source name the cell shows, `status` the status pill; ANDed with the global parameters and applied to `total` as well as the page"),
    ),
    responses(
        (status = 200, body = PeopleList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn list_people(
    State(state): State<AppState>,
    _guard: Guard<PeopleRead>,
    Query(query): Query<ListPeopleQuery>,
) -> Result<Json<PeopleList>, PeopleError> {
    let plan = validate_people_page(&query)?;

    // COUNT and LIST run on one REPEATABLE READ snapshot: as two
    // independent autocommit statements they disagreed whenever a sync
    // committed between them — `total` came from one moment, the page from
    // another. REPEATABLE READ pins the snapshot at the first statement of
    // the transaction (the count), so the page below it is the same moment's
    // directory. `read only` keeps this a pure read even if a future edit
    // slips a write into the transaction.
    let mut tx =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    let mut count = QueryBuilder::<Postgres>::new("select count(distinct person.id)");
    count.push(PEOPLE_FROM);
    push_people_scope(
        &mut count,
        plan.source_id,
        plan.search.as_deref(),
        plan.status.as_deref(),
        &plan.filters,
    );
    let total: i64 = count
        .build_query_scalar::<i64>()
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    let mut page = QueryBuilder::<Postgres>::new(
        "select distinct on (person.display_name, person.id) \
             person.id, person.display_name, person.primary_source_id, \
             primary_source.name as primary_source_name, person.created_at, person.retired_at, ",
    );
    page.push(PERSON_MAIL).push(" as email, ").push(PERSON_LOGIN).push(" as login, ");
    page.push(PERSON_DISABLED).push(" as disabled");
    page.push(PEOPLE_FROM);
    push_people_scope(
        &mut page,
        plan.source_id,
        plan.search.as_deref(),
        plan.status.as_deref(),
        &plan.filters,
    );
    page.push(" order by person.display_name, person.id limit ");
    page.push_bind(plan.limit);
    page.push(" offset ");
    page.push_bind(plan.offset);
    let rows = page
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;

    let items = rows
        .iter()
        .map(|row| PersonSummary {
            id: uuid_col(row, "id"),
            display_name: row.get("display_name"),
            primary_source_id: uuid_col(row, "primary_source_id"),
            primary_source_name: row.get("primary_source_name"),
            email: row.get("email"),
            login: row.get("login"),
            disabled: row.get("disabled"),
            created_at: row.get("created_at"),
            retired_at: row.get("retired_at"),
        })
        .collect();

    Ok(Json(PeopleList { items, total, limit: plan.limit, offset: plan.offset }))
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct GroupSummary {
    id: String,
    external_id: String,
    #[schema(required = true)]
    locator_dn: Option<String>,
}

/// One of a person's accounts, plus its own source's `capabilities` — passed
/// through as `source.capabilities` stores it (`null` when the source has
/// never reported any), never defaulted to `{}` or otherwise invented.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccountDetail {
    id: String,
    source_id: String,
    source_name: String,
    external_id: String,
    #[schema(required = true)]
    locator_dn: Option<String>,
    attributes: Value,
    /// Always present on the wire (never omitted), `null` when the source
    /// has never reported capabilities — nullable, not optional.
    #[schema(required = true)]
    capabilities: Option<Value>,
    management_available: bool,
    #[schema(required = true)]
    management_unavailable_reason: Option<String>,
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    observed_at: Option<time::OffsetDateTime>,
    groups: Vec<GroupSummary>,
    /// When `internal::sync_people` last found this account
    /// missing from its source's batch, `null` while it is still present.
    /// Always present on the wire, same "required but nullable" shape as
    /// `capabilities` above — a card that omitted this key on a live
    /// account could not be told apart from one that forgot to ask.
    #[schema(required = true)]
    #[serde(with = "time::serde::rfc3339::option")]
    absent_since: Option<time::OffsetDateTime>,
}

/// One of a person's mailboxes, linked to the person through an account whose
/// address, local-part, or login matches the mailbox case-insensitively.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct MailboxOnPerson {
    id: String,
    address: String,
    enabled: bool,
    quota_bytes: Option<i64>,
    used_bytes: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonDetail {
    id: String,
    display_name: String,
    primary_source_id: String,
    primary_source_name: String,
    #[schema(required = false)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    disabled: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
    accounts: Vec<AccountDetail>,
    mailboxes: Vec<MailboxOnPerson>,
    /// How and when the person was retired, `null` while they are active.
    /// Always present on the wire, same "required but nullable" shape as
    /// `AccountDetail::capabilities`.
    #[schema(required = true)]
    retirement: Option<PersonRetirement>,
}

/// The person's current offboarding request, as the card reads it. `run_id` is
/// the internal `run` id (resolved by joining on `temporal_run_id`), `null`
/// until the worker starts the request — always present on the wire, same
/// "required but nullable" shape as `AccountDetail::capabilities`.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct OffboardingSummary {
    id: String,
    state: String,
    #[schema(required = true)]
    run_id: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
}

/// The retirement of a person: who ended it, when and why, plus the latest
/// offboarding attempt. `retired_at` is the only mandatory field; the rest are
/// present and nullable so a card can tell "no reason recorded" from a field
/// the API forgot to send.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonRetirement {
    #[serde(with = "time::serde::rfc3339")]
    retired_at: time::OffsetDateTime,
    #[schema(required = true)]
    retired_by_principal_id: Option<String>,
    #[schema(required = true)]
    reason: Option<String>,
    #[schema(required = true)]
    offboarding: Option<OffboardingSummary>,
}

/// The body of `POST /api/people/{id}/retire`. The reason is optional free
/// text, trimmed and length-bounded at the boundary.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct RetirePersonInput {
    #[serde(default)]
    reason: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/people/{id}",
    tag = "people",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = 200, body = PersonDetail),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
#[allow(clippy::too_many_lines)]
pub(crate) async fn get_person(
    State(state): State<AppState>,
    guard: Guard<PeopleRead>,
    Path(id): Path<String>,
) -> Result<Json<PersonDetail>, PeopleError> {
    let person_id: sqlx::types::Uuid =
        id.parse().map_err(|_| PeopleError::InvalidInput("id must be a UUID".to_owned()))?;

    let mut snapshot =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *snapshot)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    let person_row = sqlx::query(
        "select person.id, person.display_name, person.primary_source_id, \
                source.name as primary_source_name, person.created_at, person.retired_at, \
                 retired_by_principal_id, retire_reason \
          from person join source on source.id = person.primary_source_id where person.id = $1",
    )
    .bind(person_id)
    .fetch_optional(&mut *snapshot)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?
    .ok_or(PeopleError::NotFound)?;

    let account_rows = sqlx::query(
        "select account.id, account.source_id, source.name as source_name, \
                account.external_id, account.locator_dn, account.attributes::text as attributes, \
                source.capabilities::text as capabilities, account.absent_since, \
                source.kind as source_kind, source.config as source_config, \
                source.memberships_observed_at as observed_at \
         from account \
         join source on source.id = account.source_id \
         where account.person_id = $1 \
         order by source.name, account.external_id",
    )
    .bind(person_id)
    .fetch_all(&mut *snapshot)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;

    // Every account's groups in one query, keyed by `account_id` —
    // the previous per-account group query turned a person with N accounts
    // into N+1 round-trips to Postgres.
    let account_ids: Vec<sqlx::types::Uuid> =
        account_rows.iter().map(|row| row.get("id")).collect();
    let mut groups_by_account: HashMap<sqlx::types::Uuid, Vec<GroupSummary>> = HashMap::new();
    if !account_ids.is_empty() {
        let group_rows = sqlx::query(
            "select group_membership.account_id, directory_group.id, directory_group.external_id, directory_group.locator_dn \
             from group_membership \
             join directory_group on directory_group.id = group_membership.group_id \
             where group_membership.account_id = any($1) \
             order by directory_group.external_id",
        )
        .bind(&account_ids)
        .fetch_all(&mut *snapshot)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
        for group_row in &group_rows {
            groups_by_account.entry(group_row.get("account_id")).or_default().push(GroupSummary {
                id: uuid_col(group_row, "id"),
                external_id: group_row.get("external_id"),
                locator_dn: group_row.get("locator_dn"),
            });
        }
    }

    let catalog = crate::sources::CapabilityCatalog::load(&mut snapshot)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    let retired = person_row.get::<Option<time::OffsetDateTime>, _>("retired_at").is_some();
    let accounts = account_rows
        .iter()
        .map(|row| load_account_detail(row, &groups_by_account, &catalog, retired))
        .collect::<Result<Vec<_>, _>>()?;

    // `mail.read` is a stricter permission than `people.read` and is granted
    // to urm-admin/urm-operator only, so a role such as urm-readonly reads the directory
    // without reading mailboxes. Gating the sub-resource here — rather than
    // taking a second `Guard<MailRead>` argument, which would `403` the whole
    // card — keeps the card readable and only its mailbox rows empty.
    let mailboxes: Vec<MailboxOnPerson> = if guard.holds::<MailRead>() {
        let mailbox_rows = sqlx::query(PERSON_MAILBOXES_QUERY)
            .bind(person_id)
            .fetch_all(&mut *snapshot)
            .await
            .map_err(|error| PeopleError::Database(error.to_string()))?;
        mailbox_rows
            .iter()
            .map(|row| MailboxOnPerson {
                id: uuid_col(row, "id"),
                address: row.get("address"),
                enabled: row.get("enabled"),
                quota_bytes: row.get("quota_bytes"),
                used_bytes: row.get("used_bytes"),
            })
            .collect()
    } else {
        Vec::new()
    };

    let offboarding = load_offboarding(&mut *snapshot, person_id).await?;
    let retirement = person_retirement_from_row(&person_row, offboarding);
    snapshot.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;

    let disabled = accounts
        .iter()
        .any(|a| a.attributes.get("disabled").and_then(Value::as_bool).unwrap_or(false));

    Ok(Json(PersonDetail {
        id: uuid_col(&person_row, "id"),
        display_name: person_row.get("display_name"),
        primary_source_id: uuid_col(&person_row, "primary_source_id"),
        primary_source_name: person_row.get("primary_source_name"),
        disabled,
        created_at: person_row.get("created_at"),
        accounts,
        mailboxes,
        retirement,
    }))
}

/// Loads a person's latest offboarding request (if any) with its `run` id
/// resolved, `None` when the person has never been queued for offboarding —
/// which a freshly retired person only avoids if the request insert and the
/// retirement did not commit together.
async fn load_offboarding<'e>(
    connection: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    person_id: sqlx::types::Uuid,
) -> Result<Option<OffboardingSummary>, PeopleError> {
    let row = sqlx::query(PERSON_OFFBOARDING_QUERY)
        .bind(person_id)
        .fetch_optional(connection)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    Ok(row.as_ref().map(|row| OffboardingSummary {
        id: uuid_col(row, "id"),
        state: row.get("state"),
        run_id: row.get::<Option<sqlx::types::Uuid>, _>("run_id").map(|id| id.to_string()),
        created_at: row.get("created_at"),
    }))
}

/// Builds the card's `retirement` from a `person` row and the latest
/// offboarding request. `None` when `retired_at` is null — the one field that
/// decides whether a person is retired, so the whole object follows it rather
/// than being assembled from the nullable pieces.
fn person_retirement_from_row(
    row: &PgRow,
    offboarding: Option<OffboardingSummary>,
) -> Option<PersonRetirement> {
    let retired_at: Option<time::OffsetDateTime> = row.get("retired_at");
    retired_at.map(|retired_at| PersonRetirement {
        retired_at,
        retired_by_principal_id: row
            .get::<Option<sqlx::types::Uuid>, _>("retired_by_principal_id")
            .map(|id| id.to_string()),
        reason: row.get("retire_reason"),
        offboarding,
    })
}

/// Re-reads a person's retirement after a write, so the action's response and
/// the card render through exactly one decoder.
async fn load_person_retirement(
    pool: &sqlx::PgPool,
    person_id: sqlx::types::Uuid,
) -> Result<Option<PersonRetirement>, PeopleError> {
    let row = sqlx::query(
        "select retired_at, retired_by_principal_id, retire_reason from person where id = $1",
    )
    .bind(person_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?
    .ok_or(PeopleError::NotFound)?;
    let offboarding = load_offboarding(pool, person_id).await?;
    Ok(person_retirement_from_row(&row, offboarding))
}

/// Trims the retirement reason and bounds its length. A blank reason is
/// `None` — the column is nullable and "no note" is not "an empty note".
fn validated_retire_reason(reason: Option<&str>) -> Result<Option<String>, PeopleError> {
    let Some(reason) = reason.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if reason.chars().count() > MAX_RETIRE_REASON_LEN {
        return Err(PeopleError::InvalidInput(format!(
            "reason must be at most {MAX_RETIRE_REASON_LEN} characters"
        )));
    }
    Ok(Some(reason.to_owned()))
}

/// `true` when the `person_manager` graph reaches `target` by following
/// manager links from `start` — the check both write paths use before storing
/// a new edge, so no caller can commit a cycle. The recursive term is
/// `union`, not `union all`: a cycle already present in the data would make
/// `union all` expand forever, while `union` deduplicates the reached set and
/// terminates.
///
/// # Errors
///
/// Returns the `sqlx` error when the graph cannot be read.
pub(crate) async fn manager_cycle_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    start: sqlx::types::Uuid,
    target: sqlx::types::Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "with recursive chain as ( \
             select manager_person_id from person_manager where person_id = $1 \
             union \
             select pm.manager_person_id from person_manager pm \
             join chain on chain.manager_person_id = pm.person_id \
         ) \
         select exists (select 1 from chain where manager_person_id = $2)",
    )
    .bind(start)
    .bind(target)
    .fetch_one(&mut **tx)
    .await
}

/// Advisory-lock namespace every writer of the `person_manager` graph hashes
/// to the same key. One literal here rather than a key spelled out at each
/// call site: a drifted key would silently stop serializing the writers while
/// still compiling and passing the single-writer tests.
///
/// The graph has no database-level acyclicity constraint — the decision is a
/// read (`manager_cycle_exists` walks the current edges) followed by a write
/// (the `insert ... on conflict`), so two writers that both read "no cycle"
/// can both store an edge and leave a cycle behind under READ COMMITTED. The
/// rows they touch have different `person_id` primary keys, so no row lock
/// orders them either. The only way to make the check reliable is to make the
/// checkers mutually exclusive: every writer takes this transaction-scoped
/// lock before its read, so the read and the write of one writer happen as one
/// critical section.
const PERSON_MANAGER_LOCK_NAMESPACE: &str = "urm:person_manager";

/// Takes [`PERSON_MANAGER_LOCK_NAMESPACE`] as a transaction-scoped advisory
/// lock: every writer calls it before the read [`manager_cycle_exists`] makes
/// the cycle decision on, so that read and the write after it are one critical
/// section. In `sync_people` it is taken after `begin_sync`'s per-source lock,
/// never before it, so the two lock classes cannot invert. Transaction-scoped
/// (`xact`) so it releases on commit or rollback no matter how the writer
/// ends.
///
/// `hashtextextended($1, 0)` is written without the `$1::text` cast
/// `internal::begin_sync` uses: that path binds a `Uuid`, while this one binds
/// the `&str` namespace, and the explicit cast makes the server reject the
/// text bind with "incorrect binary data format". The no-cast form is the one
/// `internal::resolve_person_id` already uses for its own string-keyed lock.
///
/// # Errors
///
/// Returns the `sqlx` error when the lock cannot be taken.
pub(crate) async fn lock_person_manager_graph(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(PERSON_MANAGER_LOCK_NAMESPACE)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Decodes one row of `get_person`'s account query and attaches the groups
/// [`get_person`] batch-loaded for all of the person's accounts at once —
/// the per-account group query this replaces is what the N+1 defect
/// counted. `groups_by_account` is keyed by `account_id`; an account with no
/// memberships simply has no entry and renders `groups: []`.
fn load_account_detail(
    row: &PgRow,
    groups_by_account: &HashMap<sqlx::types::Uuid, Vec<GroupSummary>>,
    catalog: &crate::sources::CapabilityCatalog,
    retired: bool,
) -> Result<AccountDetail, PeopleError> {
    let account_id: sqlx::types::Uuid = row.get("id");

    let attributes_text: String = row.get("attributes");
    let attributes: Value = serde_json::from_str(&attributes_text).map_err(|error| {
        PeopleError::Database(format!("stored attributes is not valid JSON: {error}"))
    })?;
    let capabilities_text: Option<String> = row.get("capabilities");
    let capabilities =
        capabilities_text.map(|text| serde_json::from_str(&text)).transpose().map_err(|error| {
            PeopleError::Database(format!("stored capabilities is not valid JSON: {error}"))
        })?;

    let groups = groups_by_account.get(&account_id).cloned().unwrap_or_default();
    let absent_since: Option<time::OffsetDateTime> = row.get("absent_since");
    let unavailable = if retired || absent_since.is_some() {
        Some("account absent or person retired")
    } else {
        catalog.membership_unavailable_reason(
            &row.get::<String, _>("source_kind"),
            &row.get::<Value, _>("source_config"),
        )
    };

    Ok(AccountDetail {
        id: account_id.to_string(),
        source_id: uuid_col(row, "source_id"),
        source_name: row.get("source_name"),
        external_id: row.get("external_id"),
        locator_dn: row.get("locator_dn"),
        attributes,
        capabilities,
        management_available: unavailable.is_none(),
        management_unavailable_reason: unavailable.map(str::to_owned),
        observed_at: row.get("observed_at"),
        groups,
        absent_since,
    })
}

/// Upper bound on `login`, in characters after trimming: a directory login is
/// a short identifier, and a longer value is a payload rather than a name.
const MAX_LOGIN_LEN: usize = 64;
const MAX_PERSON_NAME_LEN: usize = 100;
const MAX_SOURCE_NAME_LEN: usize = 255;
const MAX_MAIL_LEN: usize = 254;

/// The trimmed, validated body of `POST /api/people`, ready to insert. The
/// source is addressed by its public `name` (the only handle the browser has —
/// `sources.rs` exposes `SourceSummary::name`, never an id); the id is
/// resolved from it at insert time.
struct ValidatedCreateInput {
    source_name: String,
    login: String,
    given_name: String,
    surname: String,
    mail: String,
    password: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub(crate) struct CreatePersonRequestInput {
    source_name: String,
    login: String,
    given_name: String,
    surname: String,
    mail: String,
    #[serde(default)]
    password: Option<String>,
}

/// The tracked outcome of a create request. `person_id`/`error` are always
/// present on the wire (`null` while the request is `pending`) — same
/// "required but nullable" shape as `AccountDetail::capabilities`, so the SPA
/// can tell "not created yet" from "field forgotten". `source_name` is the
/// public identifier: the row keeps the resolved UUID internally, but the wire
/// never leaks one the caller cannot map back to a source.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonCreateRequest {
    id: String,
    source_name: String,
    login: String,
    state: String,
    #[schema(required = true)]
    person_id: Option<String>,
    #[schema(required = true)]
    error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: time::OffsetDateTime,
}

/// DN metacharacters (RFC 4514) the directory plugin refuses in a name field —
/// a name lands in the new entry's RDN, so they are rejected at the boundary
/// rather than escaped later. Mirrors `_DN_FORBIDDEN_CHARACTERS` in
/// `urm_directory_ldap.plugin`.
const DN_FORBIDDEN_CHARACTERS: [char; 8] = [',', '+', '"', '\\', '<', '>', ';', '='];

/// The plugin's `_validated_text`: strip the edges, reject ASCII control
/// characters (U+0000–U+001F, U+007F) and an empty result. Shared by every
/// text field so the API and the worker agree on what is valid, and a `202`
/// cannot be issued for input the worker will always refuse.
fn validated_text(value: &str, field: &str) -> Result<String, PeopleError> {
    if value.chars().any(|ch| ch.is_ascii_control()) {
        return Err(PeopleError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(PeopleError::InvalidInput(format!("{field} must not be empty")));
    }
    Ok(trimmed.to_owned())
}

/// The plugin's `_dn_safe_text`: [`validated_text`] plus a rejection of the
/// characters that would change a DN's syntax.
fn validated_dn_safe_text(value: &str, field: &str) -> Result<String, PeopleError> {
    let trimmed = validated_text(value, field)?;
    if trimmed.chars().count() > MAX_PERSON_NAME_LEN {
        return Err(PeopleError::InvalidInput(format!(
            "{field} must be at most {MAX_PERSON_NAME_LEN} characters"
        )));
    }
    if trimmed.chars().any(|ch| DN_FORBIDDEN_CHARACTERS.contains(&ch)) {
        return Err(PeopleError::InvalidInput(format!(
            "{field} must not contain DN metacharacters (one of , + \" \\ < > ; =)"
        )));
    }
    Ok(trimmed)
}

/// The plugin's `_LOGIN_PATTERN`: ASCII letters/digits and `.`/`_`/`-`, at
/// most [`MAX_LOGIN_LEN`] characters.
fn validated_login(value: &str) -> Result<String, PeopleError> {
    let login = validated_text(value, "login")?;
    if login.chars().count() > MAX_LOGIN_LEN {
        return Err(PeopleError::InvalidInput(format!(
            "login must be at most {MAX_LOGIN_LEN} characters"
        )));
    }
    if !login.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) {
        return Err(PeopleError::InvalidInput(
            "login may contain only letters, digits and '.', '_', '-'".to_owned(),
        ));
    }
    Ok(login)
}

/// The plugin's `_MAIL_PATTERN`, as an exact check: `local@domain` where
/// `local` is `[A-Za-z0-9._%+-]+` and `domain` ends in a `.`-separated TLD of
/// at least two ASCII letters. Deliberately not RFC 5322 — the worker refuses
/// anything this rejects, and a `202` must mean it can proceed.
fn validated_mail(value: &str) -> Result<String, PeopleError> {
    let invalid = || PeopleError::InvalidInput("mail must look like local@domain".to_owned());
    let mail = validated_text(value, "mail")?;
    if mail.chars().count() > MAX_MAIL_LEN {
        return Err(PeopleError::InvalidInput(format!(
            "mail must be at most {MAX_MAIL_LEN} characters"
        )));
    }
    let Some((local, domain)) = mail.split_once('@') else {
        return Err(invalid());
    };
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '%' | '+' | '-'));
    let domain_ok = match domain.rsplit_once('.') {
        Some((prefix, tld)) => {
            !prefix.is_empty()
                && prefix.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'))
                && tld.len() >= 2
                && tld.chars().all(|ch| ch.is_ascii_alphabetic())
        }
        None => false,
    };
    if local_ok && domain_ok { Ok(mail) } else { Err(invalid()) }
}

fn validate_create_input(
    input: &CreatePersonRequestInput,
) -> Result<ValidatedCreateInput, PeopleError> {
    let source_name = validated_text(&input.source_name, "source_name")?;
    if source_name.chars().count() > MAX_SOURCE_NAME_LEN {
        return Err(PeopleError::InvalidInput(format!(
            "source_name must be at most {MAX_SOURCE_NAME_LEN} characters"
        )));
    }
    let login = validated_login(&input.login)?;
    let given_name = validated_dn_safe_text(&input.given_name, "given_name")?;
    let surname = validated_dn_safe_text(&input.surname, "surname")?;
    let mail = validated_mail(&input.mail)?;
    // A blank password means "no password to set", the same as an absent one:
    // a directory create with an empty secret is not a meaningful request.
    let password = input
        .password
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(ValidatedCreateInput { source_name, login, given_name, surname, mail, password })
}

/// `true` when `error` is a `unique_violation` — how the partial unique index
/// `person_create_request_open_login_idx` reports a losing race between two
/// concurrent POSTs for the same login.
fn is_unique_violation(error: &sqlx::Error) -> bool {
    error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref() == Some("23505")
}

#[utoipa::path(
    post,
    path = "/api/people",
    tag = "people",
    security(("session" = [])),
    request_body = CreatePersonRequestInput,
    responses(
        (status = 202, body = PersonCreateRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
pub(crate) async fn create_person_request(
    State(state): State<AppState>,
    guard: Guard<PeopleCreate>,
    Json(input): Json<CreatePersonRequestInput>,
) -> Result<(StatusCode, Json<PersonCreateRequest>), PeopleError> {
    let input = validate_create_input(&input)?;
    let encrypted = input
        .password
        .as_deref()
        .map(|value| state.keyring.encrypt(value.as_bytes()))
        .transpose()
        .map_err(|error| PeopleError::Database(format!("password encryption failed: {error}")))?;

    let mut tx =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;

    // The public API addresses a source by name, never by UUID
    // (`sources.rs`: `GET /api/sources/{name}`; `SourceSummary` has no `id`),
    // so the name is resolved to the row here. Existence and the write
    // capability is checked in the same transaction: a name that matches nothing is a 409
    // naming it, before the duplicate-login check below. That order matters —
    // the duplicate check needs the resolved id, and an unknown source has no
    // id to key it by.
    //
    let source =
        sqlx::query("select id, requires_person_approval from source where name = $1 for update")
            .bind(&input.source_name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| PeopleError::Database(error.to_string()))?;
    let Some(source) = source else {
        return Err(PeopleError::Conflict(format!("no such source: {}", input.source_name)));
    };
    let source_id: sqlx::types::Uuid = source.get("id");
    if !crate::sources::can_create_person(&mut tx, source_id)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?
    {
        return Err(PeopleError::Conflict("source cannot create a person".to_owned()));
    }

    // `requires_person_approval` is the one branch this handler carries: with
    // it on, the intent goes to `person_request` and the source sees nothing
    // until a `people.approve` holder decides; off, the path below is exactly
    // the pre-approval one (`migrations/0001_init.sql`).
    if source.get::<bool, _>("requires_person_approval") {
        return create_pending_approval(tx, guard.principal_id, input, encrypted).await;
    }

    insert_immediate_person_request(
        tx,
        &state.wakeups,
        source_id,
        guard.principal_id,
        input,
        encrypted,
    )
    .await
}

async fn insert_immediate_person_request(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    wakeups: &crate::wakeups::WakeupHub,
    source_id: sqlx::types::Uuid,
    principal_id: sqlx::types::Uuid,
    input: ValidatedCreateInput,
    encrypted: Option<crate::crypto::EncryptedSecret>,
) -> Result<(StatusCode, Json<PersonCreateRequest>), PeopleError> {
    let pending: bool = sqlx::query_scalar(
        "select exists(select 1 from person_create_request \
         where source_id = $1 and lower(login) = lower($2) and state = 'pending')",
    )
    .bind(source_id)
    .bind(&input.login)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;
    if pending {
        return Err(PeopleError::Conflict(
            "a pending request already exists for this login".to_owned(),
        ));
    }

    let (ciphertext, nonce, key_version) = match &encrypted {
        Some(secret) => (
            Some(secret.ciphertext.as_slice()),
            Some(secret.nonce.as_slice()),
            Some(secret.key_version),
        ),
        None => (None, None, None),
    };
    let row = sqlx::query(
        "insert into person_create_request \
           (source_id, login, given_name, surname, mail, \
            password_ciphertext, password_nonce, password_key_version, requested_by_principal_id) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         returning id, created_at",
    )
    .bind(source_id)
    .bind(&input.login)
    .bind(&input.given_name)
    .bind(&input.surname)
    .bind(&input.mail)
    .bind(ciphertext)
    .bind(nonce)
    .bind(key_version)
    .bind(principal_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            PeopleError::Conflict("a pending request already exists for this login".to_owned())
        } else {
            PeopleError::Database(error.to_string())
        }
    })?;

    let request_id: sqlx::types::Uuid = row.get("id");
    insert_audit_event(&mut tx, principal_id, "person.create.requested", &request_id.to_string())
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_PEOPLE_CREATE)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    wakeups.publish_dispatch(crate::wakeups::TOPIC_PEOPLE_CREATE);

    Ok((
        StatusCode::ACCEPTED,
        Json(PersonCreateRequest {
            id: request_id.to_string(),
            source_name: input.source_name,
            login: input.login,
            state: "pending".to_owned(),
            person_id: None,
            error: None,
            created_at: row.get("created_at"),
        }),
    ))
}

/// The trimmed, validated body of a decision (`approve`/`reject`). `reason` is
/// optional for an approval and required for a rejection; a blank value is
/// "absent" either way.
#[derive(Debug, Deserialize, ToSchema)]
pub(crate) struct PersonRequestDecisionInput {
    #[serde(default)]
    reason: Option<String>,
}

/// Upper bound on a decision reason, in characters after trimming — the same
/// bound `people.rs` uses for a retirement reason: a longer string is a
/// payload, not a reason.
const MAX_DECISION_REASON_LEN: usize = 500;

/// The admin's intent, stored in `person_request.payload` between the request
/// and the decision. The password rides along as the same encrypted triple the
/// create request stores (base64 in JSON), never in clear text: the approval
/// writes the request the source receives from this payload, so the admin's
/// secret is not re-entered.
#[derive(Debug, Serialize, Deserialize)]
struct PersonRequestPayload {
    login: String,
    given_name: String,
    surname: String,
    mail: String,
    #[serde(default)]
    password_ciphertext: Option<String>,
    #[serde(default)]
    password_nonce: Option<String>,
    #[serde(default)]
    password_key_version: Option<i32>,
}

/// The encrypted triple decoded from a stored payload — one shape so
/// `decode_password` and its caller agree on the "all three or none" rule.
struct StoredPassword {
    ciphertext: Option<Vec<u8>>,
    nonce: Option<Vec<u8>>,
    key_version: Option<i32>,
}

impl PersonRequestPayload {
    fn from_input(input: &ValidatedCreateInput, encrypted: Option<&EncryptedSecret>) -> Self {
        Self {
            login: input.login.clone(),
            given_name: input.given_name.clone(),
            surname: input.surname.clone(),
            mail: input.mail.clone(),
            password_ciphertext: encrypted.map(|secret| BASE64.encode(&secret.ciphertext)),
            password_nonce: encrypted.map(|secret| BASE64.encode(&secret.nonce)),
            password_key_version: encrypted.map(|secret| secret.key_version),
        }
    }

    /// Decodes the encrypted triple. All three columns are written together and
    /// cleared together; a half-written triple is a database fault, not a
    /// `null` password.
    fn decode_password(&self) -> Result<StoredPassword, PeopleError> {
        match (&self.password_ciphertext, &self.password_nonce, &self.password_key_version) {
            (None, None, None) => {
                Ok(StoredPassword { ciphertext: None, nonce: None, key_version: None })
            }
            (Some(ciphertext), Some(nonce), Some(key_version)) => {
                let decode = |field: &str, value: &str| {
                    BASE64.decode(value).map_err(|_| {
                        PeopleError::Database(format!(
                            "person_request password {field} is not valid base64"
                        ))
                    })
                };
                Ok(StoredPassword {
                    ciphertext: Some(decode("ciphertext", ciphertext)?),
                    nonce: Some(decode("nonce", nonce)?),
                    key_version: Some(*key_version),
                })
            }
            _ => Err(PeopleError::Database(
                "person_request has a partially stored password".to_owned(),
            )),
        }
    }
}

/// With `requires_person_approval` on, `POST /api/people` records the intent as
/// a `person_request` in `pending_approval` and answers `202`; the source sees
/// nothing until a `people.approve` holder decides. The duplicate check mirrors
/// the `person_create_request` one, but is best-effort: the schema's indices do
/// not make it unique, and the real conflict is settled when an approval writes
/// the source request (`person_create_request_open_login_idx`).
async fn create_pending_approval(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    principal_id: sqlx::types::Uuid,
    input: ValidatedCreateInput,
    encrypted: Option<EncryptedSecret>,
) -> Result<(StatusCode, Json<PersonCreateRequest>), PeopleError> {
    let duplicate: bool = sqlx::query_scalar(
        "select exists(select 1 from person_request \
         where source_name = $1 and state = 'pending_approval' \
           and lower(payload->>'login') = lower($2))",
    )
    .bind(&input.source_name)
    .bind(&input.login)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;
    if duplicate {
        return Err(PeopleError::Conflict(
            "a pending approval already exists for this login".to_owned(),
        ));
    }

    let payload_text =
        serde_json::to_string(&PersonRequestPayload::from_input(&input, encrypted.as_ref()))
            .map_err(|error| PeopleError::Database(error.to_string()))?;
    let row = sqlx::query(
        "insert into person_request (source_name, payload, requested_by_principal_id) \
         values ($1, $2::jsonb, $3) returning id, requested_at",
    )
    .bind(&input.source_name)
    .bind(&payload_text)
    .bind(principal_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;

    let request_id: sqlx::types::Uuid = row.get("id");
    insert_audit_event(&mut tx, principal_id, "person.create.requested", &request_id.to_string())
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;

    Ok((
        StatusCode::ACCEPTED,
        Json(PersonCreateRequest {
            id: request_id.to_string(),
            source_name: input.source_name,
            login: input.login,
            state: "pending_approval".to_owned(),
            person_id: None,
            error: None,
            created_at: row.get("requested_at"),
        }),
    ))
}

/// The acting principal on a request, joined for the card — the same
/// subject/display-name shape `audit::AuditActor` uses.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct RequestActor {
    subject: String,
    display_name: String,
}

/// A request to create a person, either awaiting approval (`person_request`)
/// or sent to a source (`person_create_request`). The approval list and the
/// status endpoint return the same fields.
/// `payload` never appears: the encrypted password stays server-side.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonRequest {
    id: String,
    source_name: String,
    login: String,
    given_name: String,
    surname: String,
    mail: String,
    state: String,
    #[schema(required = true)]
    person_id: Option<String>,
    #[schema(required = true)]
    error: Option<String>,
    #[schema(required = true)]
    requested_by: Option<RequestActor>,
    #[serde(with = "time::serde::rfc3339")]
    requested_at: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    #[schema(required = true)]
    decided_at: Option<time::OffsetDateTime>,
    #[schema(required = true)]
    decided_by: Option<RequestActor>,
    #[schema(required = true)]
    reason: Option<String>,
    #[schema(required = true)]
    source_request_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct PersonRequestList {
    items: Vec<PersonRequest>,
    total: i64,
    limit: i64,
    offset: i64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ListPersonRequestsQuery {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    /// Column filters as one JSON object; see
    /// [`PERSON_REQUEST_FILTER_FIELDS`] for the columns a caller may name.
    #[serde(default)]
    filters: Option<String>,
}

/// The five states `person_request.state` allows — the same vocabulary the
/// database check enforces, so an unknown `state` filter is a `400` instead of
/// an empty page.
const PERSON_REQUEST_STATES: [&str; 5] =
    ["pending_approval", "approved", "created", "rejected", "failed"];

// The count and the page share this FROM basis and one predicate. The author
// scope is a nullable parameter: a `people.approve` holder passes `null` to see
// every row, an author passes their principal id for their own. `left join
// person_create_request` and `left join principal`, never `join`: a pending row
// has no source request yet, and `requested_by`/`decided_by` are `on delete set
// null`. Every join is a primary-key lookup, so the count stays one row per
// request.
const PERSON_REQUEST_FROM: &str = " from person_request r \
     left join person_create_request cr on cr.id = r.source_request_id \
     left join principal req on req.id = r.requested_by_principal_id \
     left join principal dec on dec.id = r.decided_by_principal_id";

/// The request's subject as the queue shows it — `surname given_name`, falling
/// back to the login: the cell's own construction.
const PERSON_REQUEST_PERSON: &str = "coalesce(nullif(btrim(concat_ws(' ', \
     r.payload->>'surname', r.payload->>'given_name')), ''), r.payload->>'login')";

/// The requester as the queue shows it: the principal's display name, else its
/// subject.
const PERSON_REQUEST_REQUESTER: &str = "coalesce(req.display_name, req.subject)";

/// The columns the SPA approval queue offers, keyed by its own column ids. Any
/// other column is rejected before SQL. `source` is the source *name* the cell
/// shows, not its id — the header's options come from `GET /api/sources`, which a
/// creator without `sources.manage` cannot use — and `date` is the UTC calendar
/// day of `requested_at`.
const PERSON_REQUEST_FILTER_FIELDS: &[Field] = &[
    Field { name: "person", expression: PERSON_REQUEST_PERSON, kind: Kind::Text },
    Field { name: "login", expression: "r.payload->>'login'", kind: Kind::Text },
    Field { name: "source", expression: "r.source_name", kind: Kind::Text },
    Field { name: "requester", expression: PERSON_REQUEST_REQUESTER, kind: Kind::Text },
    Field {
        name: "date",
        expression: "(r.requested_at at time zone 'utc')::date",
        kind: Kind::Date,
    },
    Field { name: "status", expression: "r.state", kind: Kind::Enum(&PERSON_REQUEST_STATES) },
];

/// Appends the author scope and the global `state`, then `filters`.
fn push_person_request_scope(
    builder: &mut QueryBuilder<Postgres>,
    author_scope: Option<sqlx::types::Uuid>,
    state_filter: Option<&str>,
    filters: &Filters,
) {
    builder.push(" where (");
    builder.push_bind(author_scope);
    builder.push("::uuid is null or r.requested_by_principal_id = ");
    builder.push_bind(author_scope);
    builder.push(") and (");
    builder.push_bind(state_filter);
    builder.push("::text is null or r.state = ");
    builder.push_bind(state_filter);
    builder.push(")");
    filters.push(builder);
}

/// One approval request by id — the card the browser polls and the approver
/// reads. The same column aliases as [`PERSON_CREATE_REQUEST_CARD_QUERY`], so
/// [`person_request_from_row`] maps either source.
const PERSON_REQUEST_CARD_QUERY: &str = "select r.id, r.source_name, \
         r.payload->>'login' as login, r.payload->>'given_name' as given_name, \
         r.payload->>'surname' as surname, r.payload->>'mail' as mail, r.state, \
         r.requested_at, r.decided_at, r.reason, r.source_request_id, r.error, \
         cr.person_id as person_id, \
         req.subject as requested_by_subject, req.display_name as requested_by_display_name, \
         dec.subject as decided_by_subject, dec.display_name as decided_by_display_name \
     from person_request r \
     left join person_create_request cr on cr.id = r.source_request_id \
     left join principal req on req.id = r.requested_by_principal_id \
     left join principal dec on dec.id = r.decided_by_principal_id \
     where r.id = $1";

/// A pre-approval request, straight from `person_create_request`, shaped like
/// an approval card: no decision fields, and `requested_at` is `created_at`.
const PERSON_CREATE_REQUEST_CARD_QUERY: &str = "select r.id, s.name as source_name, \
         r.login, r.given_name, r.surname, r.mail, r.state, \
         r.created_at as requested_at, null::timestamptz as decided_at, null::text as reason, \
         null::uuid as source_request_id, r.error, r.person_id, \
         req.subject as requested_by_subject, req.display_name as requested_by_display_name, \
         null::text as decided_by_subject, null::text as decided_by_display_name \
     from person_create_request r \
     join source s on s.id = r.source_id \
     left join principal req on req.id = r.requested_by_principal_id \
     where r.id = $1";

fn actor_from_row(row: &PgRow, subject: &str, display_name: &str) -> Option<RequestActor> {
    let subject: Option<String> = row.get(subject);
    let display_name: Option<String> = row.get(display_name);
    match (subject, display_name) {
        (Some(subject), Some(display_name)) => Some(RequestActor { subject, display_name }),
        _ => None,
    }
}

fn person_request_from_row(row: &PgRow) -> PersonRequest {
    PersonRequest {
        id: uuid_col(row, "id"),
        source_name: row.get("source_name"),
        login: row.get("login"),
        given_name: row.get("given_name"),
        surname: row.get("surname"),
        mail: row.get("mail"),
        state: row.get("state"),
        person_id: row.get::<Option<sqlx::types::Uuid>, _>("person_id").map(|id| id.to_string()),
        error: row.get("error"),
        requested_by: actor_from_row(row, "requested_by_subject", "requested_by_display_name"),
        requested_at: row.get("requested_at"),
        decided_at: row.get("decided_at"),
        decided_by: actor_from_row(row, "decided_by_subject", "decided_by_display_name"),
        reason: row.get("reason"),
        source_request_id: row
            .get::<Option<sqlx::types::Uuid>, _>("source_request_id")
            .map(|id| id.to_string()),
    }
}

/// The card for `id`, from `person_request` first and `person_create_request`
/// second: an approval id and a create id share the route, so the polling
/// follow-up and the approval card cannot drift into two shapes.
async fn load_person_request_card(
    pool: &sqlx::PgPool,
    id: sqlx::types::Uuid,
) -> Result<Option<PersonRequest>, PeopleError> {
    let approval = sqlx::query(PERSON_REQUEST_CARD_QUERY)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    if let Some(row) = approval {
        return Ok(Some(person_request_from_row(&row)));
    }
    let create = sqlx::query(PERSON_CREATE_REQUEST_CARD_QUERY)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    Ok(create.as_ref().map(person_request_from_row))
}

/// A trimmed decision reason: `None` when the caller sent none or a blank
/// value, a `400` for a rejection without one or an over-long value.
fn decision_reason(reason: Option<&str>, required: bool) -> Result<Option<String>, PeopleError> {
    let trimmed = reason.map(str::trim).filter(|value| !value.is_empty());
    if trimmed.is_some_and(|value| value.chars().count() > MAX_DECISION_REASON_LEN) {
        return Err(PeopleError::InvalidInput(format!(
            "reason must be at most {MAX_DECISION_REASON_LEN} characters"
        )));
    }
    if required && trimmed.is_none() {
        return Err(PeopleError::InvalidInput("reason is required".to_owned()));
    }
    Ok(trimmed.map(str::to_owned))
}

#[derive(Clone, Copy)]
enum PersonDecision {
    Approve,
    Reject,
}

impl PersonDecision {
    fn audit_action(self) -> &'static str {
        match self {
            Self::Approve => "person.create.approved",
            Self::Reject => "person.create.rejected",
        }
    }
}

/// The one decision path: `for update` on the pending row decides the outcome,
/// a row not in `pending_approval` is a `409` (a repeated decision is a no-op
/// conflict, never a second source write), and an approval writes the
/// `person_create_request` the worker already drains. The source flag is not
/// re-read: the decision is about the request, so turning the source's
/// approval policy off between the request and the decision changes nothing.
/// The source must still exist, or the approved request has nowhere to go.
async fn decide_person_request(
    state: &AppState,
    principal_id: sqlx::types::Uuid,
    id: &str,
    decision: PersonDecision,
    reason: Option<String>,
) -> Result<Json<PersonRequest>, PeopleError> {
    let request_id: sqlx::types::Uuid =
        id.parse().map_err(|_| PeopleError::InvalidInput("id must be a UUID".to_owned()))?;
    let mut tx =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    let row = sqlx::query(
        "select id, state, source_name, payload::text as payload, requested_by_principal_id \
         from person_request where id = $1 for update",
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?
    .ok_or(PeopleError::RequestNotFound)?;

    let current_state: String = row.get("state");
    if current_state != "pending_approval" {
        return Err(PeopleError::Conflict("the request has already been decided".to_owned()));
    }

    match decision {
        PersonDecision::Approve => {
            approve_into_source_request(&mut tx, request_id, &row, principal_id, reason.as_deref())
                .await?;
        }
        PersonDecision::Reject => {
            sqlx::query(
                "update person_request set state = 'rejected', decided_by_principal_id = $2, \
                     decided_at = now(), reason = $3, updated_at = now() where id = $1",
            )
            .bind(request_id)
            .bind(principal_id)
            .bind(reason.as_deref())
            .execute(&mut *tx)
            .await
            .map_err(|error| PeopleError::Database(error.to_string()))?;
        }
    }

    insert_audit_event(&mut tx, principal_id, decision.audit_action(), &request_id.to_string())
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    if matches!(decision, PersonDecision::Approve) {
        crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_PEOPLE_CREATE)
            .await
            .map_err(|error| PeopleError::Database(error.to_string()))?;
    }
    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    if matches!(decision, PersonDecision::Approve) {
        state.wakeups.publish_dispatch(crate::wakeups::TOPIC_PEOPLE_CREATE);
    }

    load_person_request_card(&state.pool, request_id)
        .await?
        .map(Json)
        .ok_or_else(|| PeopleError::Database("the decided request disappeared".to_owned()))
}

/// The approval half of [`decide_person_request`]: materialise the source-facing
/// request from the stored payload and settle the approval row as `approved`.
/// The outcome after that follows the saved resource-operation completion.
async fn approve_into_source_request(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request_id: sqlx::types::Uuid,
    row: &PgRow,
    decided_by: sqlx::types::Uuid,
    reason: Option<&str>,
) -> Result<(), PeopleError> {
    let source_name: String = row.get("source_name");
    let requested_by: Option<sqlx::types::Uuid> = row.get("requested_by_principal_id");
    let payload_text: String = row.get("payload");
    let payload: PersonRequestPayload = serde_json::from_str(&payload_text).map_err(|error| {
        PeopleError::Database(format!("stored request payload is not valid JSON: {error}"))
    })?;
    let password = payload.decode_password()?;

    let source_id: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select id from source where name = $1")
            .bind(&source_name)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| PeopleError::Database(error.to_string()))?;
    let source_id =
        source_id.ok_or_else(|| PeopleError::Conflict(format!("no such source: {source_name}")))?;

    let created = sqlx::query(
        "insert into person_create_request \
           (source_id, login, given_name, surname, mail, password_ciphertext, \
            password_nonce, password_key_version, requested_by_principal_id) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9) returning id",
    )
    .bind(source_id)
    .bind(&payload.login)
    .bind(&payload.given_name)
    .bind(&payload.surname)
    .bind(&payload.mail)
    .bind(password.ciphertext.as_deref())
    .bind(password.nonce.as_deref())
    .bind(password.key_version)
    .bind(requested_by)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            PeopleError::Conflict("a pending request already exists for this login".to_owned())
        } else {
            PeopleError::Database(error.to_string())
        }
    })?;
    let source_request_id: sqlx::types::Uuid = created.get("id");

    sqlx::query(
        "update person_request set state = 'approved', decided_by_principal_id = $2, \
             decided_at = now(), reason = $3, source_request_id = $4, updated_at = now() \
         where id = $1",
    )
    .bind(request_id)
    .bind(decided_by)
    .bind(reason)
    .bind(source_request_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;
    Ok(())
}

#[utoipa::path(
    get,
    path = "/api/people/requests",
    tag = "people",
    security(("session" = [])),
    params(
        ("state" = Option<String>, Query, description = "One of `pending_approval`, `approved`, `created`, `rejected`, `failed`"),
        ("limit" = Option<i64>, Query, minimum = 1, maximum = 100, description = "Defaults to 20; the server clamps all values to 1..=100"),
        ("offset" = Option<i64>, Query, minimum = 0, maximum = 10000, description = "Defaults to 0; negative values become 0; values above 10000 are rejected with 400"),
        ("filters" = Option<String>, Query, description = "Column filters as a JSON object keyed by the table's column ids (`person`, `login`, `source`, `requester`, `date`, `status`) with optional `text`, `values`, `from` and `to` members; `source` matches the source name the cell shows; ANDed with the author scope and `state`, and applied to `total` as well as the page"),
    ),
    responses(
        (status = 200, body = PersonRequestList),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `GET /api/people/requests` — the approval queue. An author
/// (`people.create`) sees their own requests, a `people.approve` holder sees
/// every request and may filter by state; the any-of guard admits both, and the
/// author scope is a `null` parameter for the approver.
pub(crate) async fn list_person_requests(
    State(state): State<AppState>,
    guard: AnyOf<PeopleCreate, PeopleApprove>,
    Query(query): Query<ListPersonRequestsQuery>,
) -> Result<Json<PersonRequestList>, PeopleError> {
    let limit = query.limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let offset = query.offset.unwrap_or(0).max(0);
    if offset > MAX_OFFSET {
        return Err(PeopleError::InvalidInput(format!("offset must be at most {MAX_OFFSET}")));
    }
    let state_filter = query.state.as_deref().map(str::trim).filter(|value| !value.is_empty());
    if state_filter.is_some_and(|value| !PERSON_REQUEST_STATES.contains(&value)) {
        return Err(PeopleError::InvalidInput(
            "state must be one of pending_approval, approved, created, rejected, failed".to_owned(),
        ));
    }
    let holds_approve = guard.holds::<PeopleApprove>();
    let author_scope = (!holds_approve).then_some(guard.principal_id);

    // Validated before any statement runs: an unknown column, an unsupported
    // operator or a non-date value is a 400, not a rejected statement.
    let filters = Filters::parse(query.filters.as_deref(), PERSON_REQUEST_FILTER_FIELDS)
        .map_err(PeopleError::InvalidInput)?;

    // COUNT and LIST run on one REPEATABLE READ snapshot, as `list_people`
    // does: an approval that commits between two autocommit statements would
    // leave `total` describing a queue the page no longer matches.
    let mut tx =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    sqlx::query("set transaction isolation level repeatable read read only")
        .execute(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    let mut count = QueryBuilder::<Postgres>::new("select count(*)");
    count.push(PERSON_REQUEST_FROM);
    push_person_request_scope(&mut count, author_scope, state_filter, &filters);
    let total: i64 = count
        .build_query_scalar::<i64>()
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    let mut page = QueryBuilder::<Postgres>::new(
        "select r.id, r.source_name, \
             r.payload->>'login' as login, r.payload->>'given_name' as given_name, \
             r.payload->>'surname' as surname, r.payload->>'mail' as mail, r.state, \
             r.requested_at, r.decided_at, r.reason, r.source_request_id, r.error, \
             cr.person_id as person_id, \
             req.subject as requested_by_subject, req.display_name as requested_by_display_name, \
             dec.subject as decided_by_subject, dec.display_name as decided_by_display_name",
    );
    page.push(PERSON_REQUEST_FROM);
    push_person_request_scope(&mut page, author_scope, state_filter, &filters);
    page.push(" order by r.requested_at desc, r.id desc limit ");
    page.push_bind(limit);
    page.push(" offset ");
    page.push_bind(offset);
    let rows = page
        .build()
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;

    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;

    Ok(Json(PersonRequestList {
        items: rows.iter().map(person_request_from_row).collect(),
        total,
        limit,
        offset,
    }))
}

#[utoipa::path(
    get,
    path = "/api/people/requests/{id}",
    tag = "people",
    security(("session" = [])),
    params(("id" = String, Path)),
    responses(
        (status = 200, body = PersonRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `GET /api/people/requests/{id}` — the request card, and the polling
/// follow-up `POST /api/people` has always offered. It resolves a
/// `person_request` id and a `person_create_request` id, so the approval card
/// and the pre-approval follow-up share one shape.
pub(crate) async fn get_person_request(
    State(state): State<AppState>,
    _guard: AnyOf<PeopleCreate, PeopleApprove>,
    Path(id): Path<String>,
) -> Result<Json<PersonRequest>, PeopleError> {
    let request_id: sqlx::types::Uuid =
        id.parse().map_err(|_| PeopleError::InvalidInput("id must be a UUID".to_owned()))?;
    load_person_request_card(&state.pool, request_id)
        .await?
        .map(Json)
        .ok_or(PeopleError::RequestNotFound)
}

#[utoipa::path(
    post,
    path = "/api/people/requests/{id}/approve",
    tag = "people",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = PersonRequestDecisionInput,
    responses(
        (status = 200, body = PersonRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `POST /api/people/requests/{id}/approve` — only `people.approve`; sends the
/// request to the source and moves the row to `approved`, `created`/`failed`
/// after the worker reports. `reason` is optional.
pub(crate) async fn approve_person_request(
    State(state): State<AppState>,
    guard: Guard<PeopleApprove>,
    Path(id): Path<String>,
    Json(input): Json<PersonRequestDecisionInput>,
) -> Result<Json<PersonRequest>, PeopleError> {
    let reason = decision_reason(input.reason.as_deref(), false)?;
    decide_person_request(&state, guard.principal_id, &id, PersonDecision::Approve, reason).await
}

#[utoipa::path(
    post,
    path = "/api/people/requests/{id}/reject",
    tag = "people",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = PersonRequestDecisionInput,
    responses(
        (status = 200, body = PersonRequest),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `POST /api/people/requests/{id}/reject` — only `people.approve`; closes the
/// request with a required `reason` and sends nothing to the source.
pub(crate) async fn reject_person_request(
    State(state): State<AppState>,
    guard: Guard<PeopleApprove>,
    Path(id): Path<String>,
    Json(input): Json<PersonRequestDecisionInput>,
) -> Result<Json<PersonRequest>, PeopleError> {
    let reason = decision_reason(input.reason.as_deref(), true)?;
    decide_person_request(&state, guard.principal_id, &id, PersonDecision::Reject, reason).await
}

#[utoipa::path(
    post,
    path = "/api/people/{id}/retire",
    tag = "people",
    security(("session" = [])),
    params(("id" = String, Path)),
    request_body = RetirePersonInput,
    responses(
        (status = 200, body = PersonRetirement),
        (status = 400, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 401, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 403, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 404, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 409, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 413, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 415, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 422, body = String, content_type = "text/plain; charset=utf-8"),
        (status = 500, body = String, content_type = "text/plain; charset=utf-8"),
    )
)]
/// `POST /api/people/{id}/retire` records archival after a configured process
/// has closed access. The retained offboarding workflow handles mailboxes, not
/// access mutations; no retirement route can bypass process authorization.
///
/// Retiring an already-retired person is a retry only after a failure: a
/// `failed` attempt (or no request at all) gets a fresh `pending` request and
/// a `person.offboarding.retry` audit, while a `completed` one is a `409`
/// stating there is nothing left to do and a `pending`/`running` one is a
/// `409` stating the work is already in progress — a second click must not
/// start the same revocation twice. The person's own `retired_at`,
/// `retired_by_principal_id` and `retire_reason` are written only on the
/// first retirement, so a retry cannot re-date or re-attribute the decision.
pub(crate) async fn retire_person(
    State(state): State<AppState>,
    guard: Guard<PeopleManage>,
    Path(id): Path<String>,
    Json(input): Json<RetirePersonInput>,
) -> Result<Json<PersonRetirement>, PeopleError> {
    let person_id: sqlx::types::Uuid =
        id.parse().map_err(|_| PeopleError::InvalidInput("id must be a UUID".to_owned()))?;
    let reason = validated_retire_reason(input.reason.as_deref())?;

    let mut tx =
        state.pool.begin().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    // `for update` serializes two concurrent retirements of one person: the
    // retirement read below decides the whole outcome, so it must run one
    // writer at a time.
    let row = sqlx::query("select retired_at from person where id = $1 for update")
        .bind(person_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?
        .ok_or(PeopleError::NotFound)?;
    let already_retired = row.get::<Option<time::OffsetDateTime>, _>("retired_at").is_some();

    if !crate::access::retirement::access_closed(&mut *tx, person_id)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?
    {
        return Err(PeopleError::Conflict(
            "access must be closed by a process before person archival".to_owned(),
        ));
    }

    let audit_action = if already_retired {
        ensure_offboarding_is_retryable(&mut tx, person_id).await?;
        "person.offboarding.retry"
    } else {
        sqlx::query(
            "update person set retired_at = now(), retired_by_principal_id = $2, \
                 retire_reason = $3 \
             where id = $1",
        )
        .bind(person_id)
        .bind(guard.principal_id)
        .bind(reason.as_deref())
        .execute(&mut *tx)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
        "person.retire"
    };

    sqlx::query(
        "insert into person_offboarding_request (person_id, requested_by_principal_id, reason) \
         values ($1, $2, $3)",
    )
    .bind(person_id)
    .bind(guard.principal_id)
    .bind(reason.as_deref())
    .execute(&mut *tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;

    insert_audit_event(&mut tx, guard.principal_id, audit_action, &person_id.to_string())
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    crate::wakeups::notify_dispatch(&mut tx, crate::wakeups::TOPIC_OFFBOARDING)
        .await
        .map_err(|error| PeopleError::Database(error.to_string()))?;
    tx.commit().await.map_err(|error| PeopleError::Database(error.to_string()))?;
    state.wakeups.publish_dispatch(crate::wakeups::TOPIC_OFFBOARDING);

    let retirement = load_person_retirement(&state.pool, person_id)
        .await?
        .ok_or_else(|| PeopleError::Database("retirement was not recorded".to_owned()))?;
    Ok(Json(retirement))
}

/// Refuses a queued action unless the person's latest offboarding request is
/// `failed` or absent: `completed` has nothing left to do and
/// `pending`/`running` is already doing it, so both are a `409`. Split out so
/// the handler stays a readable sequence.
async fn ensure_offboarding_is_retryable(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    person_id: sqlx::types::Uuid,
) -> Result<(), PeopleError> {
    let latest_state: Option<String> = sqlx::query_scalar(
        "select state from person_offboarding_request where person_id = $1 \
         order by created_at desc, id desc limit 1",
    )
    .bind(person_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| PeopleError::Database(error.to_string()))?;
    if latest_state.as_deref() == Some("completed") {
        return Err(PeopleError::Conflict(
            "person is already retired and offboarding is complete".to_owned(),
        ));
    }
    // A queued or running attempt already owns the work: queueing a second one
    // would start the same revocation twice. Only a failure is retryable.
    if matches!(latest_state.as_deref(), Some("pending" | "running")) {
        return Err(PeopleError::Conflict(
            "person is already retired and offboarding is in progress".to_owned(),
        ));
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum PeopleError {
    InvalidInput(String),
    NotFound,
    RequestNotFound,
    Conflict(String),
    Database(String),
}

impl From<GuardError> for PeopleError {
    /// [`Guard::holds`] can fail only while reading the permission catalog
    /// (`GuardError::Database`); the other variants belong to the extractor
    /// and are unreachable after `Guard<PeopleRead>` has already succeeded.
    /// Mapping them keeps the conversion total without inventing a status.
    fn from(error: GuardError) -> Self {
        match error {
            GuardError::Database(detail) | GuardError::Session(detail) => Self::Database(detail),
            GuardError::Unauthenticated | GuardError::Forbidden => {
                Self::Database("mailbox permission check failed".to_owned())
            }
        }
    }
}

impl IntoResponse for PeopleError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match self {
            Self::InvalidInput(detail) => (StatusCode::BAD_REQUEST, detail),
            Self::NotFound => (StatusCode::NOT_FOUND, "no person with this id".to_owned()),
            Self::RequestNotFound => (StatusCode::NOT_FOUND, "no request with this id".to_owned()),
            Self::Conflict(detail) => (StatusCode::CONFLICT, detail),
            Self::Database(detail) => {
                warn!(%detail, "people database operation failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, message).into_response()
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::{CreatePersonRequestInput, PersonSummary, validate_create_input};

    #[test]
    fn creation_rejects_overlong_names_source_and_mail_before_queueing() {
        let baseline = CreatePersonRequestInput {
            source_name: "directory".to_owned(),
            login: "jane.doe".to_owned(),
            given_name: "Jane".to_owned(),
            surname: "Doe".to_owned(),
            mail: "jane@example.test".to_owned(),
            password: None,
        };
        for input in [
            CreatePersonRequestInput { source_name: "s".repeat(256), ..baseline.clone() },
            CreatePersonRequestInput { given_name: "A".repeat(101), ..baseline.clone() },
            CreatePersonRequestInput { surname: "B".repeat(101), ..baseline.clone() },
            CreatePersonRequestInput {
                mail: format!("{}@example.test", "a".repeat(250)),
                ..baseline.clone()
            },
        ] {
            assert!(
                validate_create_input(&input).is_err(),
                "overlong input must not queue a request"
            );
        }
    }

    /// `time::OffsetDateTime` has no fixed wire format on its own — it is
    /// human-readable only under the crate's `serde-human-readable` feature,
    /// which this workspace does not enable. Pin the actual shape the SPA (the
    /// only consumer) will parse, so a `time`/feature upgrade that
    /// silently changed it away from RFC 3339 would fail here first.
    #[test]
    fn created_at_serializes_as_rfc_3339() {
        let summary = PersonSummary {
            id: "id".to_owned(),
            display_name: "name".to_owned(),
            primary_source_id: "source".to_owned(),
            primary_source_name: "directory".to_owned(),
            email: None,
            login: None,
            disabled: None,
            created_at: datetime!(2026-01-01 12:30:00 UTC),
            retired_at: None,
        };

        let value = serde_json::to_value(&summary).expect("PersonSummary serializes");

        assert_eq!(
            value["created_at"], "2026-01-01T12:30:00Z",
            "created_at must be RFC 3339 text, not time's internal component encoding: {value}"
        );
        assert_eq!(
            value["retired_at"],
            serde_json::Value::Null,
            "a retired_at of None must still be present on the wire: {value}"
        );
    }
}
