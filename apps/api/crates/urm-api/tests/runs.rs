//! Integration tests for `GET /api/runs` — the `rbac::Guard<RunsRead>`-guarded
//! read API over the `run` table (`migrations/0001_init.sql`).
//!
//! Session fabrication follows `tests/audit_crud.rs`'s own technique
//! (`common::authenticated_cookie*`). Rows are seeded with a `workflow_type`
//! marker unique to each test — the runs table is shared by every test binary
//! running concurrently against one Postgres, and it is never cleaned.

use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use time::macros::datetime;

mod common;

/// No seeded role (`urm-admin`/`urm-operator`/`urm-readonly`) lacks `runs.read`, so an
/// unseeded role name genuinely lacking every permission is the fixture for
/// "a session without this permission" (the same value `tests/audit_crud.rs`
/// uses).
const NO_PERMISSIONS_ROLE: &str = "test-role-with-no-permissions";

const RUNS_PATH: &str = "/api/runs";

struct RunSeed<'a> {
    workflow_type: &'a str,
    status: &'a str,
    source_id: Option<sqlx::types::Uuid>,
    started_at: time::OffsetDateTime,
    finished_at: Option<time::OffsetDateTime>,
}

async fn insert_run(pool: &PgPool, seed: RunSeed<'_>) -> String {
    let temporal_run_id = common::unique_suffix();
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, source_id, status, started_at, finished_at) \
         values ('workflow', $1, $2, $3, $4, $5, $6) \
         returning id::text",
    )
    .bind(&temporal_run_id)
    .bind(seed.workflow_type)
    .bind(seed.source_id)
    .bind(seed.status)
    .bind(seed.started_at)
    .bind(seed.finished_at)
    .fetch_one(pool)
    .await
    .expect("inserting a run succeeds")
}

/// Inserts a current published template, returning its stable identity.
/// The manifest carries the
/// empty frozen launch form URM-159 requires for a launchable publication.
async fn insert_published_graph(pool: &PgPool, name: &str) -> sqlx::types::Uuid {
    let body_text = serde_json::to_string(&common::minimal_graph()).expect("the graph serializes");
    sqlx::query_scalar(
        "insert into template (name, revision, body, published, execution_manifest) \
         values ($1, 1, $2::jsonb, true, \
                  jsonb_build_object('state', 'pinned', 'actions', '[]'::jsonb, \
                                     'launch_form', $3::jsonb, \
                                     'launch_form_origin', jsonb_build_object('kind', 'inline'), \
                                     'late_forms', '{}'::jsonb, 'late_form_origins', '{}'::jsonb, \
                                     'subflows', '{}'::jsonb)) \
         returning id",
    )
    .bind(name)
    .bind(&body_text)
    .bind(common::empty_launch_form()["schema"].to_string())
    .fetch_one(pool)
    .await
    .expect("inserting a published template succeeds")
}

/// Inserts one canonical attempt with optional `jsonb` payloads to prove
/// the detail endpoint serves recorded metadata verbatim.
async fn insert_step_with_payloads(
    pool: &PgPool,
    run_id: &str,
    name: &str,
    started_at: time::OffsetDateTime,
    inputs: Option<Value>,
    outputs: Option<Value>,
) {
    let inputs_text = inputs.as_ref().map(Value::to_string);
    let outputs_text = outputs.as_ref().map(Value::to_string);
    sqlx::query(
        "with step as (insert into run_step (run_id,node_id,phase,name) \
         values ($1::uuid,$2,'execution',$2) returning id) \
         insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,finished_at,inputs,outputs,open_fingerprint) \
         select id,1,1,'succeeded',$3,$3,$4::jsonb,$5::jsonb,'fixture'::bytea from step",
    )
    .bind(run_id)
    .bind(name)
    .bind(started_at)
    .bind(inputs_text)
    .bind(outputs_text)
    .execute(pool)
    .await
    .expect("inserting a step succeeds");
}

struct TemplateRunSeed<'a> {
    template: sqlx::types::Uuid,
    template_name: &'a str,
    status: &'a str,
    is_dry_run: bool,
    started_at: time::OffsetDateTime,
    finished_at: Option<time::OffsetDateTime>,
}

/// Seeds one run of a published template: the `template_name` the
/// `template_name` parameter and the `process` column read, the accepted request
/// every template run must reference, and the `is_dry_run` flag the `mode` column
/// shows. Each run gets its own request, so one template name can appear on
/// several runs.
///
/// `workflow_type`, the temporal run id, `template_name`, `template_revision`,
/// `is_dry_run` and `schedule_id` are the provenance triple
/// `run_request_provenance_fence` compares against the request
/// (`migrations/0001_init.sql`), so they are copied from it rather than chosen.
async fn insert_template_run(pool: &PgPool, seed: TemplateRunSeed<'_>) -> String {
    let temporal = format!("scoped-{}", common::unique_suffix());
    let manifest = json!({"state":"pinned","actions":[],
        "launch_form":{"type":"object","properties":{},"additionalProperties":false},
        "launch_form_origin":{"kind":"inline"},"late_forms":{},"late_form_origins":{},"subflows":{}});
    let actor: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name) values ($1, $1) returning id",
    )
    .bind(&temporal)
    .fetch_one(pool)
    .await
    .expect("inserting the requesting principal succeeds");
    let request: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into template_run_request \
         (template_id, template_name, template_revision, dry_run, body, variables, \
          execution_manifest, status, temporal_run_id, requested_by_principal_id) \
         values ($1, $2, 1, $3, '{}', '{}', $4, 'succeeded', $5, $6) returning id",
    )
    .bind(seed.template)
    .bind(seed.template_name)
    .bind(seed.is_dry_run)
    .bind(&manifest)
    .bind(&temporal)
    .bind(actor)
    .fetch_one(pool)
    .await
    .expect("inserting the template run request succeeds");
    sqlx::query_scalar(
        "insert into run \
         (temporal_workflow_id, temporal_run_id, workflow_type, status, is_dry_run, started_at, \
          finished_at, template_run_request_id, template_name, template_revision) \
         values ('workflow', $1, 'urm.run-template', $2, $3, $4, $5, $6, $7, 1) returning id::text",
    )
    .bind(&temporal)
    .bind(seed.status)
    .bind(seed.is_dry_run)
    .bind(seed.started_at)
    .bind(seed.finished_at)
    .bind(request)
    .bind(seed.template_name)
    .fetch_one(pool)
    .await
    .expect("inserting a template run succeeds")
}

/// Seeds a run the worker has not finished: `started_at` is relative to the
/// database clock, so the duration the cell would show is known to the test.
async fn insert_running_run(pool: &PgPool, workflow_type: &str, seconds_ago: i64) -> String {
    let temporal_run_id = common::unique_suffix();
    sqlx::query_scalar(
        "insert into run (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at) \
         values ('workflow', $1, $2, 'running', now() - make_interval(secs => $3::double precision)) \
         returning id::text",
    )
    .bind(&temporal_run_id)
    .bind(workflow_type)
    .bind(seconds_ago)
    .fetch_one(pool)
    .await
    .expect("inserting a running run succeeds")
}

/// Builds one `/api/runs` path: `filters` is a single JSON document, so `{`,
/// `"` and `,` have to be percent-encoded before they can ride in a request
/// URI.
fn runs_path(filters: &Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("{RUNS_PATH}?{}", query.finish())
}

#[tokio::test]
async fn list_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(&router, "GET", RUNS_PATH, None, None).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_without_runs_read_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;

    let (status, _body) = common::request(&router, "GET", RUNS_PATH, Some(&cookie), None).await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn every_seeded_role_can_list_runs() {
    for role in ["urm-admin", "urm-operator", "urm-readonly"] {
        let (router, pool) = common::router_and_pool().await;
        let cookie = common::authenticated_cookie(&router, &pool, role).await;

        let (status, body) = common::request(&router, "GET", RUNS_PATH, Some(&cookie), None).await;

        assert_eq!(status, StatusCode::OK, "role {role}: {body}");
    }
}

#[tokio::test]
async fn a_run_serializes_ids_as_strings_and_times_as_rfc_3339() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.wire.{}", common::unique_suffix());
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "running",
            source_id: None,
            started_at: datetime!(2026-02-01 12:00:00 UTC),
            finished_at: None,
        },
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type={marker}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let item = &body["items"][0];
    assert!(item["id"].is_string(), "id must be a string: {item}");
    assert!(item["source_id"].is_null(), "a run with no source has a null source_id: {item}");
    assert!(item["source_name"].is_null(), "a run with no source has a null source_name: {item}");
    assert!(
        item["template_run_request_id"].is_null(),
        "a non-template run has no template request: {item}"
    );
    assert!(item["template_revision"].is_null(), "a non-template run has no revision: {item}");
    assert_eq!(item["status"], "running", "{item}");
    assert_eq!(item["started_at"], "2026-02-01T12:00:00Z", "{item}");
    assert!(item["finished_at"].is_null(), "a running run has no finished_at: {item}");
}

#[tokio::test]
async fn pagination_walks_all_runs_with_a_stable_total() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.pagination.{}", common::unique_suffix());
    let base = datetime!(2026-02-01 00:00:00 UTC);
    for index in 0..5 {
        insert_run(
            &pool,
            RunSeed {
                workflow_type: &marker,
                status: "succeeded",
                source_id: None,
                started_at: base + time::Duration::seconds(index),
                finished_at: Some(base + time::Duration::seconds(index)),
            },
        )
        .await;
    }

    let mut seen = Vec::new();
    for offset in [0, 2, 4] {
        let (status, body) = common::request(
            &router,
            "GET",
            &format!("{RUNS_PATH}?workflow_type={marker}&limit=2&offset={offset}"),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 5, "{body}");
        for item in body["items"].as_array().expect("items is an array") {
            seen.push(item["id"].as_str().expect("id is a string").to_owned());
        }
    }

    let expected: Vec<String> = sqlx::query_scalar(
        "select id::text from run where workflow_type = $1 order by started_at desc, id desc",
    )
    .bind(&marker)
    .fetch_all(&pool)
    .await
    .expect("run is readable");
    assert_eq!(seen, expected, "every run appears exactly once across the pages");
}

#[tokio::test]
async fn the_workflow_type_filter_matches_exactly() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.type.{}", common::unique_suffix());
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: None,
            started_at: datetime!(2026-02-02 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &format!("{marker}.sibling"),
            status: "succeeded",
            source_id: None,
            started_at: datetime!(2026-02-02 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type={marker}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
}

#[tokio::test]
async fn the_status_filter_matches_exactly() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.status.{}", common::unique_suffix());
    for status in ["running", "failed"] {
        insert_run(
            &pool,
            RunSeed {
                workflow_type: &marker,
                status,
                source_id: None,
                started_at: datetime!(2026-02-03 00:00:00 UTC),
                finished_at: None,
            },
        )
        .await;
    }

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type={marker}&status=failed"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["status"], "failed", "{body}");
}

#[tokio::test]
async fn an_unknown_status_filter_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?status=sideways"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn temporal_run_filter_finds_an_old_run_and_respects_source() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.exact.{}", common::unique_suffix());
    let source = common::insert_source(&pool, &marker).await;
    let other = common::insert_source(&pool, &format!("{marker}.other")).await;
    let id = insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: Some(source),
            started_at: datetime!(2026-01-01 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;
    let temporal: String =
        sqlx::query_scalar("select temporal_run_id from run where id = $1::uuid")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    for _ in 0..101 {
        insert_run(
            &pool,
            RunSeed {
                workflow_type: &marker,
                status: "succeeded",
                source_id: Some(source),
                started_at: datetime!(2026-02-01 00:00:00 UTC),
                finished_at: None,
            },
        )
        .await;
    }
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?source_id={source}&temporal_run_id={temporal}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["items"][0]["id"], id);
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?source_id={other}&temporal_run_id={temporal}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0);
}

#[tokio::test]
async fn the_source_id_filter_scopes_to_one_source() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.source.{}", common::unique_suffix());
    let source_id = common::insert_source(&pool, &marker).await;
    let other_source_id = common::insert_source(&pool, &format!("{marker}.other")).await;
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: Some(source_id),
            started_at: datetime!(2026-02-04 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: Some(other_source_id),
            started_at: datetime!(2026-02-04 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type={marker}&source_id={source_id}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["source_id"], source_id.to_string(), "{body}");
}

#[tokio::test]
async fn the_list_joins_the_source_name() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.join.{}", common::unique_suffix());
    let source_id = common::insert_source(&pool, &marker).await;
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: Some(source_id),
            started_at: datetime!(2026-02-05 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;

    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type={marker}"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"][0]["source_name"], marker, "{body}");
}

#[tokio::test]
async fn offset_above_the_maximum_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) =
        common::request(&router, "GET", &format!("{RUNS_PATH}?offset=10001"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _body) =
        common::request(&router, "GET", &format!("{RUNS_PATH}?offset=10000"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn limit_is_clamped_to_the_maximum_page_size() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, body) =
        common::request(&router, "GET", &format!("{RUNS_PATH}?limit=999999"), Some(&cookie), None)
            .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items is an array");
    assert!(items.len() <= 200, "a caller must never be able to request a full dump: {body}");
}

#[tokio::test]
async fn a_source_id_that_is_not_a_uuid_is_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?source_id=not-a-uuid"),
        Some(&cookie),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn process_text_matches_names_while_workflow_type_stays_a_separate_filter() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.process.{}", common::unique_suffix());
    let source_name = format!("{marker}.directory");
    let source_id = common::insert_source(&pool, &source_name).await;
    let source = source_id.to_string();
    let base = datetime!(2026-07-01 00:00:00 UTC);
    let sync_id = insert_run(
        &pool,
        RunSeed {
            workflow_type: "urm.sync-source",
            status: "succeeded",
            source_id: Some(source_id),
            started_at: base,
            finished_at: Some(base + time::Duration::seconds(5)),
        },
    )
    .await;
    let template_name = format!("{marker}.template");
    let template = insert_published_graph(&pool, &template_name).await;
    let template_run_id = insert_template_run(
        &pool,
        TemplateRunSeed {
            template,
            template_name: &template_name,
            status: "succeeded",
            is_dry_run: false,
            started_at: base,
            finished_at: Some(base + time::Duration::seconds(5)),
        },
    )
    .await;

    for (filters, globals, expected_id) in [
        (
            json!({"process": {"text": "urm.sync-source"}}),
            vec![("source_id", source.as_str())],
            None,
        ),
        (
            json!({"process": {"text": source_name}}),
            vec![("source_id", source.as_str())],
            Some(sync_id.as_str()),
        ),
        (
            json!({}),
            vec![("source_id", source.as_str()), ("workflow_type", "urm.sync-source")],
            Some(sync_id.as_str()),
        ),
        (
            json!({}),
            vec![("source_id", source.as_str()), ("workflow_type", "urm.run-template")],
            None,
        ),
        (
            json!({"process": {"text": template_name}}),
            vec![("template_name", template_name.as_str()), ("workflow_type", "urm.run-template")],
            Some(template_run_id.as_str()),
        ),
    ] {
        let (status, body) =
            common::request(&router, "GET", &runs_path(&filters, &globals), Some(&cookie), None)
                .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let items = body["items"].as_array().unwrap();
        assert_eq!(body["total"], i64::from(expected_id.is_some()), "{body}");
        if let Some(id) = expected_id {
            assert_eq!(items.len(), 1, "{body}");
            assert_eq!(items[0]["id"], id, "{body}");
            if id == sync_id {
                assert!(items[0]["template_name"].is_null(), "{body}");
                assert_eq!(items[0]["source_name"], source_name, "{body}");
            }
        } else {
            assert!(items.is_empty(), "{body}");
        }
    }
}

/// The column filters narrow the whole query, not just the page: `total` counts
/// the filtered rows and `offset` pages through them, and the template scope
/// (`template_name`), the column filter and the page are `ANDed` into one
/// predicate.
#[tokio::test]
async fn column_filters_narrow_a_template_scope_across_pages() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.columns.{}", common::unique_suffix());
    let template_name = format!("{marker}.template");
    let template = insert_published_graph(&pool, &template_name).await;
    let other_template_name = format!("{marker}.other");
    let other_template = insert_published_graph(&pool, &other_template_name).await;
    let base = datetime!(2026-07-01 00:00:00 UTC);
    let mut failed_ids = Vec::new();
    for index in 0..2 {
        failed_ids.push(
            insert_template_run(
                &pool,
                TemplateRunSeed {
                    template,
                    template_name: &template_name,
                    status: "failed",
                    is_dry_run: false,
                    started_at: base + time::Duration::seconds(index),
                    finished_at: Some(base + time::Duration::seconds(index + 1)),
                },
            )
            .await,
        );
    }
    // Same template, another status, and another template: both must stay out of
    // a `failed` selection.
    insert_template_run(
        &pool,
        TemplateRunSeed {
            template,
            template_name: &template_name,
            status: "succeeded",
            is_dry_run: false,
            started_at: base + time::Duration::seconds(10),
            finished_at: Some(base + time::Duration::seconds(11)),
        },
    )
    .await;
    insert_template_run(
        &pool,
        TemplateRunSeed {
            template: other_template,
            template_name: &other_template_name,
            status: "failed",
            is_dry_run: false,
            started_at: base + time::Duration::seconds(20),
            finished_at: Some(base + time::Duration::seconds(21)),
        },
    )
    .await;

    let filters = json!({"status": {"values": ["failed"]}});
    let mut seen = Vec::new();
    for offset in ["0", "1"] {
        let (status, body) = common::request(
            &router,
            "GET",
            &runs_path(
                &filters,
                &[("template_name", template_name.as_str()), ("limit", "1"), ("offset", offset)],
            ),
            Some(&cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 2, "total counts the filtered, templated rows only: {body}");
        let items = body["items"].as_array().expect("items is an array");
        assert_eq!(items.len(), 1, "each page holds one of the two rows: {body}");
        seen.push(items[0]["id"].as_str().expect("id is a string").to_owned());
    }
    seen.sort_unstable();
    failed_ids.sort_unstable();
    assert_eq!(seen, failed_ids, "both pages together walk exactly the failed template runs");
}

/// `template_name` is the exact scope the process card needs — no page of
/// unrelated runs filtered in the browser — and it ANDs with the other global
/// parameters instead of replacing them.
async fn seed_scoped_template_runs(pool: &PgPool, marker: &str) -> String {
    let template_name = format!("{marker}.template");
    let template = insert_published_graph(pool, &template_name).await;
    let sibling_name = format!("{marker}.sibling");
    let sibling = insert_published_graph(pool, &sibling_name).await;
    let base = datetime!(2026-07-02 00:00:00 UTC);
    for (name, id, status) in [
        (template_name.as_str(), template, "succeeded"),
        (template_name.as_str(), template, "failed"),
        (sibling_name.as_str(), sibling, "succeeded"),
    ] {
        insert_template_run(
            pool,
            TemplateRunSeed {
                template: id,
                template_name: name,
                status,
                is_dry_run: false,
                started_at: base,
                finished_at: Some(base + time::Duration::seconds(5)),
            },
        )
        .await;
    }
    template_name
}

#[tokio::test]
async fn the_template_name_scope_ands_with_the_other_globals() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.scope.{}", common::unique_suffix());
    let template_name = seed_scoped_template_runs(&pool, &marker).await;

    let (status, scoped) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?template_name={template_name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scoped}");
    assert_eq!(scoped["total"], 2, "the template scope selects its own runs: {scoped}");

    let (status, narrowed) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?template_name={template_name}&status=failed"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{narrowed}");
    assert_eq!(narrowed["total"], 1, "the status global still applies: {narrowed}");
    assert_eq!(narrowed["items"][0]["status"], "failed", "{narrowed}");

    // A template run always carries the provenance workflow type, so the two
    // globals compose instead of replacing each other.
    let (status, typed) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?workflow_type=urm.run-template&template_name={template_name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{typed}");
    assert_eq!(typed["total"], 2, "the workflow-type global composes with the scope: {typed}");

    let (status, unknown) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?template_name={marker}.absent"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unknown}");
    assert_eq!(unknown["total"], 0, "an unknown template name matches no run: {unknown}");

    // The `process` column is a text match over the labels the cell renders —
    // the template name here — while the sibling template's runs stay out.
    let (status, process) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"process": {"text": format!("{marker}.template")}}),
            &[("template_name", template_name.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{process}");
    assert_eq!(process["total"], 2, "the process column matches the template label: {process}");

    // A named template run hides its workflow type behind the template name in
    // the cell, so the hidden value must not match the column — only the global
    // `workflow_type` parameter selects by it.
    let (status, hidden) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"process": {"text": "urm.run-template"}}),
            &[("template_name", template_name.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{hidden}");
    assert_eq!(
        hidden["total"], 0,
        "a hidden workflow type must not create a process match: {hidden}"
    );

    let long_name = "x".repeat(101);
    let (status, body) = common::request(
        &router,
        "GET",
        &format!("{RUNS_PATH}?template_name={long_name}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an oversized template name is rejected: {body}");
}

/// Unknown columns, the wrong operator for a column's kind, an unknown enum
/// selection and a malformed date are all 400s raised before SQL — never a
/// statement Postgres has to reject, and never a silently empty page.
#[tokio::test]
async fn column_filters_reject_unsupported_shapes() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    for filters in [
        json!({"proces": {"text": "x"}}),
        json!({"status": {"text": "failed"}}),
        json!({"status": {"values": ["sideways"]}}),
        json!({"mode": {"values": ["maybe"]}}),
        json!({"started": {"from": "2026-02-30"}}),
        json!({"started": {"from": "2026-03-02", "to": "2026-03-01"}}),
        json!({"duration": {"from": "ten"}}),
        json!({"process": {"text": "x".repeat(201)}}),
        json!([]),
    ] {
        let (status, body) =
            common::request(&router, "GET", &runs_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{filters}: {body}");
    }

    let (status, body) =
        common::request(&router, "GET", &format!("{RUNS_PATH}?filters=%7B"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a truncated JSON document is rejected: {body}");
}

/// The column filters keep the route's `runs.read` gate: the guard answers
/// before the parameter is even parsed.
#[tokio::test]
async fn column_filters_keep_the_runs_read_gate() {
    let (router, pool) = common::router_and_pool().await;
    let path = runs_path(&json!({"status": {"values": ["failed"]}}), &[]);

    let (status, _body) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let denied = common::authenticated_cookie(&router, &pool, NO_PERMISSIONS_ROLE).await;
    let (status, _body) = common::request(&router, "GET", &path, Some(&denied), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The `started` column compares UTC calendar days, inclusive on both ends: a
/// run started late at night belongs to that UTC day, and the date after it does
/// not match.
#[tokio::test]
async fn the_started_column_compares_utc_days_inclusively() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.started.{}", common::unique_suffix());
    for started_at in [
        datetime!(2026-07-03 00:30:00 UTC),
        datetime!(2026-07-03 23:30:00 UTC),
        datetime!(2026-07-04 00:30:00 UTC),
    ] {
        insert_run(
            &pool,
            RunSeed {
                workflow_type: &marker,
                status: "succeeded",
                source_id: None,
                started_at,
                finished_at: Some(started_at),
            },
        )
        .await;
    }

    let (status, body) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"started": {"from": "2026-07-03", "to": "2026-07-03"}}),
            &[("workflow_type", marker.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "both runs of that UTC day match, and only them: {body}");

    let (status, next_day) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"started": {"from": "2026-07-04"}}),
            &[("workflow_type", marker.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{next_day}");
    assert_eq!(next_day["total"], 1, "an open upper bound keeps the later day: {next_day}");
}

/// `duration` is the elapsed seconds the cell formats — rounded, not truncated —
/// and a run the worker has not finished is measured against the query's own
/// `now()`, never excluded as if it had no duration.
#[tokio::test]
async fn the_duration_column_matches_rounded_elapsed_seconds() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.duration.{}", common::unique_suffix());
    let base = datetime!(2026-07-05 00:00:00 UTC);
    // 1.5 s rounds to 2, exactly as the cell's `Math.round` does: a truncating
    // projection would put this run at 1 s.
    let rounded = insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: None,
            started_at: base,
            finished_at: Some(base + time::Duration::milliseconds(1500)),
        },
    )
    .await;
    insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: None,
            started_at: base,
            finished_at: Some(base + time::Duration::seconds(30)),
        },
    )
    .await;
    let running = insert_running_run(&pool, &marker, 100).await;

    let (status, at_two) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"duration": {"from": "2", "to": "2"}}),
            &[("workflow_type", marker.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{at_two}");
    assert_eq!(at_two["total"], 1, "1.5 s must match the rounded second: {at_two}");
    assert_eq!(at_two["items"][0]["id"], rounded.as_str(), "{at_two}");

    let (status, at_one) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"duration": {"from": "1", "to": "1"}}),
            &[("workflow_type", marker.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{at_one}");
    assert_eq!(at_one["total"], 0, "a truncated projection would wrongly match 1 s: {at_one}");

    let (status, live) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"duration": {"from": "60", "to": "600"}}),
            &[("workflow_type", marker.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{live}");
    assert_eq!(live["total"], 1, "the running run's elapsed time is measured: {live}");
    assert_eq!(live["items"][0]["id"], running.as_str(), "{live}");
}

/// The `mode` column is the dry-run badge the process card shows: `dry_run` for
/// a planned run, `live` for a worker-executed one, `ANDed` with the
/// `template_name` scope.
#[tokio::test]
async fn the_mode_column_separates_dry_runs_within_a_template_scope() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.mode.{}", common::unique_suffix());
    let template_name = format!("{marker}.template");
    let template = insert_published_graph(&pool, &template_name).await;
    let base = datetime!(2026-07-06 00:00:00 UTC);
    let mut dry_ids = Vec::new();
    for (is_dry_run, seconds) in [(true, 0), (false, 1), (true, 2)] {
        let offset = time::Duration::seconds(seconds);
        let id = insert_template_run(
            &pool,
            TemplateRunSeed {
                template,
                template_name: &template_name,
                status: "succeeded",
                is_dry_run,
                started_at: base + offset,
                finished_at: Some(base + offset + time::Duration::seconds(1)),
            },
        )
        .await;
        if is_dry_run {
            dry_ids.push(id);
        }
    }
    dry_ids.sort_unstable();

    let (status, body) = common::request(
        &router,
        "GET",
        &runs_path(
            &json!({"mode": {"values": ["dry_run"]}}),
            &[("template_name", template_name.as_str())],
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "only the planned runs are dry: {body}");
    let mut ids: Vec<String> = body["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .map(|item| item["id"].as_str().expect("id is a string").to_owned())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, dry_ids, "{body}");
}

/// `POST /api/runs` without a session is the same `401` every guarded route
/// gives.
#[tokio::test]
async fn starting_a_run_without_a_session_is_unauthorized() {
    let (router, _pool) = common::router_and_pool().await;

    let (status, _body) = common::request(
        &router,
        "POST",
        RUNS_PATH,
        None,
        Some(json!({ "template": "whatever", "expected_revision":1 })),
    )
    .await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// `auditor` carries `runs.read` but not `runs.start` (`0019 grants it to
/// admin`), so starting a run is a permission-specific `403`.
#[tokio::test]
async fn starting_a_run_without_runs_start_is_forbidden() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;

    let (status, _body) = common::request(
        &router,
        "POST",
        RUNS_PATH,
        Some(&cookie),
        Some(json!({ "template": "whatever", "expected_revision":1 })),
    )
    .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The `202` body's `id` is the queued `template_run_request` row — the only
/// identifier that exists before the worker mints the `run` row — and that row
/// pins the exact current revision the run will execute.
#[tokio::test]
async fn starting_a_run_queues_a_request_that_pins_the_current_revision() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-runs-start-{}", common::unique_suffix());
    let template_id = insert_published_graph(&pool, &name).await;

    let (status, response) = common::request(
        &router,
        "POST",
        RUNS_PATH,
        Some(&cookie),
        Some(json!({ "template": name, "expected_revision":1, "variables": {} })),
    )
    .await;

    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    assert_eq!(response["template_name"], name, "{response}");
    assert_eq!(response["template_revision"], 1, "{response}");
    assert_eq!(response["dry_run"], false, "{response}");
    assert_eq!(response["status"], "pending", "{response}");
    let id = response["id"].as_str().expect("id is a string");
    let request_id: sqlx::types::Uuid = id.parse().expect("the returned id is a UUID");

    let row = sqlx::query(
        "select status, dry_run, body::text as body, template_id, template_revision \
         from template_run_request where id = $1",
    )
    .bind(request_id)
    .fetch_one(&pool)
    .await
    .expect("the queued request exists");
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert!(!row.get::<bool, _>("dry_run"));
    let stored_body: Value =
        serde_json::from_str(&row.get::<String, _>("body")).expect("stored body is JSON");
    assert_eq!(stored_body, common::minimal_graph(), "the graph snapshot must be stored");
    assert_eq!(
        row.get::<sqlx::types::Uuid, _>("template_id"),
        template_id,
        "the request must name the stable current template identity"
    );
    assert_eq!(row.get::<i64, _>("template_revision"), 1);
}

#[tokio::test]
async fn starting_a_run_requires_the_current_expected_revision() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-runs-stale-{}", common::unique_suffix());
    let template_id = insert_published_graph(&pool, &name).await;
    for (payload, expected_status) in [
        (json!({"template":name,"variables":{}}), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({"template":name,"expected_revision":2,"variables":{}}), StatusCode::CONFLICT),
    ] {
        let (status, response) =
            common::request(&router, "POST", RUNS_PATH, Some(&cookie), Some(payload)).await;
        assert_eq!(status, expected_status, "{response}");
    }
    let queued: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_id=$1")
            .bind(template_id)
            .fetch_one(&pool)
            .await
            .expect("rejected launch creates no request");
    assert_eq!(queued, 0);
}

/// A run detail serves the `inputs`/`outputs` a worker reported, and a step
/// that reported none serves explicit `null`s (never omitted keys).
#[tokio::test]
async fn run_detail_serves_step_payloads_and_nulls_them_when_absent() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let marker = format!("test.runs.payloads.{}", common::unique_suffix());
    let run_id = insert_run(
        &pool,
        RunSeed {
            workflow_type: &marker,
            status: "succeeded",
            source_id: None,
            started_at: datetime!(2026-02-06 00:00:00 UTC),
            finished_at: None,
        },
    )
    .await;
    let inputs = json!({ "login": "jdoe", "groups": ["a", "b"] });
    let outputs = json!({ "login": "jdoe", "changed": 1 });
    insert_step_with_payloads(
        &pool,
        &run_id,
        "with-payloads",
        datetime!(2026-02-06 00:00:01 UTC),
        Some(inputs.clone()),
        Some(outputs.clone()),
    )
    .await;
    insert_step_with_payloads(
        &pool,
        &run_id,
        "without-payloads",
        datetime!(2026-02-06 00:00:02 UTC),
        None,
        None,
    )
    .await;

    let (status, detail) =
        common::request(&router, "GET", &format!("/api/runs/{run_id}"), Some(&cookie), None).await;

    assert_eq!(status, StatusCode::OK, "{detail}");
    let steps = detail["steps"].as_array().expect("steps is an array");
    assert_eq!(steps[0]["name"], "with-payloads", "{detail}");
    assert_eq!(steps[0]["inputs"], inputs, "{detail}");
    assert_eq!(steps[0]["outputs"], outputs, "{detail}");
    assert_eq!(steps[1]["name"], "without-payloads", "{detail}");
    assert!(
        steps[1].as_object().expect("a step is an object").contains_key("inputs"),
        "inputs must be present on the wire even when null: {detail}"
    );
    assert_eq!(steps[1]["inputs"], Value::Null, "{detail}");
    assert_eq!(steps[1]["outputs"], Value::Null, "{detail}");
}
