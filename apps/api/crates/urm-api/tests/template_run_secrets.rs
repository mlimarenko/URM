//! Request-owned launch, preview and step-output secrets. Shared schedule
//! configuration and public credentials remain unowned.
//!
//! Session fabrication follows `tests/templates_crud.rs`; the published-graph
//! helper follows `tests/template_runs.rs`; the bearer-token `/internal/*`
//! calls follow `tests/internal_secrets.rs`. Every plaintext value here is a
//! synthetic canary (`CANARY`), never a real credential — the acceptance
//! criterion is exactly that this canary must never appear in stored
//! `variables` once `prepare_run` has run.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

mod common;

const TOKEN: &str = "test-internal-worker-token-not-a-real-secret";

/// A synthetic, obviously-fake secret value. Never a real credential.
const CANARY: &str = "canary-not-a-real-secret";

/// A fixture-only action name. It must not collide with a real action another
/// test binary registers under a different package: publication freezing
/// keys `plugin_manifest` rows by name alone, so a same-named row from another
/// package would decide `is_secret_property` for this fixture and silently
/// disable the substitution under test.
const ACTION: &str = "urm103.test_set_password";

/// The fixture action's `inputs_schema`, mirroring `mail.set_password`: `password` is secret-marked via
/// `writeOnly` (the JSON-schema convention `graph::is_secret_property`
/// checks), `address` is a plain string.
fn mail_set_password_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "address": { "type": "string" },
            "password": { "type": "string", "writeOnly": true }
        },
        "required": ["address", "password"]
    })
}

/// A one-action graph: the action node with `inputs`, then termination.
fn one_action_graph(action: &str, inputs: &Value) -> Value {
    json!({
        "schema_version": 1,
        "start": "set-password",
        "nodes": [
            { "id": "set-password", "type": "action", "action": action, "inputs": inputs },
        ],
        "edges": [{ "from": "set-password", "to": null }],
    })
}

/// Creates a template and publishes it. URM-159 requires the publication to
/// carry an explicit inline `launch_form`; the helper injects the caller's
/// form into the body's root so every fixture states its schema once.
async fn create_published_template(
    router: &Router,
    cookie: &str,
    name: &str,
    body: Value,
    launch_form: Value,
) {
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": with_launch_form(body, launch_form) })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
}

/// Adds the publication-owned inline launch form to a graph body.
fn with_launch_form(mut body: Value, launch_form: Value) -> Value {
    body.as_object_mut()
        .expect("a graph body is an object")
        .insert("launch_form".to_owned(), launch_form);
    body
}

/// The frozen form the `mail.set_password` fixture uses: `address` is ordinary,
/// `new_password` is secret and feeds the action's `password` input directly.
fn set_password_launch_form() -> Value {
    common::inline_launch_form(
        json!({
            "address": { "type": "string", "title": "Address" },
            "new_password": { "type": "string", "title": "New password", "format": "password" },
            "unused_note": { "type": "string", "title": "Unused note" }
        }),
        json!(["address", "new_password"]),
    )
}

/// Registers `mail.set_password` and publishes a one-action graph naming it,
/// with `inputs` `{"address": "{{ form.address }}", "password": "{{ form.new_password }}"}`.
async fn published_set_password_template(router: &Router, pool: &PgPool, cookie: &str) -> String {
    common::register_action(pool, "urm-103-test-fixture", ACTION, mail_set_password_schema()).await;
    let name = format!("test-run-secrets-{}", common::unique_suffix());
    let body = one_action_graph(
        ACTION,
        &json!({ "address": "{{ form.address }}", "password": "{{ form.new_password }}" }),
    );
    create_published_template(router, cookie, &name, body, set_password_launch_form()).await;
    name
}

async fn stored_run_variables_text(pool: &PgPool, request_id: &str) -> String {
    sqlx::query("select variables::text as variables from template_run_request where id = $1::uuid")
        .bind(request_id)
        .fetch_one(pool)
        .await
        .expect("the queued request exists")
        .get("variables")
}

#[tokio::test]
async fn dry_run_secret_references_are_isolated_between_requests() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let mut references = Vec::new();
    for value in [CANARY.to_owned(), format!("{CANARY}-second")] {
        let (status, detail) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{name}/dry-run"),
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "variables":{"new_password":value,"address":"user@example.com"}})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let variables: Value = sqlx::query_scalar(
            "select q.variables from template_run_request q join run r on r.template_run_request_id=q.id where r.temporal_run_id=$1",
        ).bind(detail["run"]["temporal_run_id"].as_str().expect("run identity"))
            .fetch_one(&pool).await.expect("request variables");
        let owned: bool = sqlx::query_scalar(
            "select s.payload_owner_request_id=q.id from template_run_request q join run r on r.template_run_request_id=q.id join secret s on s.name=substring(q.variables->>'new_password' from 10) where r.temporal_run_id=$1",
        ).bind(detail["run"]["temporal_run_id"].as_str().expect("run identity"))
            .fetch_one(&pool).await.expect("request ownership");
        assert!(owned, "preview has explicit request ownership");
        references.push((variables["new_password"].as_str().expect("reference").to_owned(), value));
    }
    assert!(
        references[0].0 != references[1].0,
        "dry requests must not share a mutable secret reference"
    );
    for (reference, expected) in references {
        let secret = reference.strip_prefix("secret://").expect("sealed reference");
        let (status, resolved) = common::request_with_bearer(
            &internal,
            &format!("/internal/secrets/{secret}"),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            resolved["value"].as_str() == Some(expected.as_str()),
            "each request retains its own encrypted value"
        );
    }
}

async fn scoped_output_fixture(
    pool: &PgPool,
    internal: &Router,
    owned: bool,
) -> (sqlx::types::Uuid, String, String) {
    let request = sqlx::types::Uuid::new_v4();
    let temporal = format!("owned-output-{}", common::unique_suffix());
    if owned {
        sqlx::query("with actor as (insert into principal(subject,display_name) values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id), t as (insert into template(name,body) values ($2,'{}') returning id,name) insert into template_run_request (id,template_id,template_name,template_revision,body,execution_manifest,temporal_run_id,status,requested_by_principal_id) select $1,t.id,t.name,1,$4,$3,$2,'started',actor.id from t cross join actor")
            .bind(request).bind(&temporal).bind(output_fixture_manifest()).bind(json!({"nodes":[{"id":"output","type":"set"}]})).execute(pool).await.expect("request fixture");
    }
    // Source-sync runs legitimately have no template request and cannot own output secrets.
    sqlx::query("insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values ($6,$1,$3,'running',now(),$2,$4,$5)")
        .bind(&temporal).bind(owned.then_some(request)).bind(if owned {"urm.run-template"} else {"urm.sync-source"}).bind(owned.then_some(&temporal)).bind(owned.then_some(1_i64)).bind(if owned {format!("template-run-{request}")} else {"ownership-fixture".to_owned()}).execute(pool).await.expect("run fixture");
    let (status, opened) = common::request_with_bearer_and_body(internal,"POST",
        &format!("/internal/runs/{temporal}/journal/open"),Some(TOKEN),
        json!({"node_id":"output","phase":"execution","name":"output","attempt":1,"max_attempts":2,"started_at":"2026-10-07T00:00:00Z"})).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    (request, temporal, opened["step_id"].as_str().expect("step identity").to_owned())
}

fn output_fixture_manifest() -> Value {
    common::empty_execution_manifest()
}

async fn seal_output(
    internal: &Router,
    step: &str,
    attempt: i32,
    name: &str,
    value: &str,
) -> StatusCode {
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/journal/steps/{step}/secrets"),
        Some(TOKEN),
        json!({"attempt":attempt,"name":name,"value":value}),
    )
    .await
    .0
}

#[tokio::test]
async fn mismatched_request_provenance_is_rejected_before_output_secrets_can_exist() {
    let (_, pool) = common::router_and_pool().await;
    let temporal = format!("mismatched-output-{}", common::unique_suffix());
    let error = sqlx::query("with actor as (insert into principal(subject,display_name) values ('test-requester-' || gen_random_uuid()::text,'test requester') returning id), t as (insert into template(name,body) values ($1,'{}') returning id,name), q as (insert into template_run_request (template_id,template_name,template_revision,body,execution_manifest,temporal_run_id,status,requested_by_principal_id) select t.id,t.name,1,'{}',$2,'different-recorded-run','started',actor.id from t cross join actor returning id,template_name) insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) select 'ownership-mismatch',$1,'urm.run-template','running',now(),id,template_name,1 from q")
        .bind(&temporal).bind(output_fixture_manifest()).execute(&pool).await.expect_err("mismatched provenance must never materialize");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR160")
    );
    let exists: bool =
        sqlx::query_scalar("select exists(select 1 from run where temporal_run_id=$1)")
            .bind(&temporal)
            .fetch_one(&pool)
            .await
            .expect("no execution can own an output secret");
    assert!(!exists);
}

#[tokio::test]
async fn scoped_output_requires_auth_identity_provenance_and_running_attempt() {
    let (_, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, temporal, step) = scoped_output_fixture(&pool, &internal, true).await;
    let name = format!("output-{}", common::unique_suffix());
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/journal/steps/{step}/secrets"),
        None,
        json!({"attempt":1,"name":name,"value":CANARY}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        seal_output(&internal, "not-a-uuid", 1, &name, CANARY).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        seal_output(&internal, &sqlx::types::Uuid::new_v4().to_string(), 1, &name, CANARY).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(seal_output(&internal, &step, 0, &name, CANARY).await, StatusCode::BAD_REQUEST);
    assert_eq!(seal_output(&internal, &step, 2, &name, CANARY).await, StatusCode::NOT_FOUND);
    assert_eq!(seal_output(&internal, &step, 1, "bad/name", CANARY).await, StatusCode::BAD_REQUEST);
    assert_eq!(seal_output(&internal, &step, 1, &name, "").await, StatusCode::BAD_REQUEST);
    let (_, _, historical) = scoped_output_fixture(&pool, &internal, false).await;
    assert_eq!(seal_output(&internal, &historical, 1, &name, CANARY).await, StatusCode::CONFLICT);
    sqlx::query(
        "update run_step_attempt set status='succeeded',finished_at=now() where step_id=$1::uuid",
    )
    .bind(&step)
    .execute(&pool)
    .await
    .expect("close fixture attempt");
    assert_eq!(seal_output(&internal, &step, 1, &name, CANARY).await, StatusCode::CONFLICT);
    let (_, _, terminal) = scoped_output_fixture(&pool, &internal, true).await;
    sqlx::query("update run set status='succeeded',finished_at=now() where id=(select run_id from run_step where id=$1::uuid)")
        .bind(&terminal).execute(&pool).await.expect("terminal fixture run");
    assert_eq!(seal_output(&internal, &terminal, 1, &name, CANARY).await, StatusCode::CONFLICT);
    let exists: bool = sqlx::query_scalar("select exists(select 1 from secret where name=$1)")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("secret check");
    assert!(!exists);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/secrets",
        Some(TOKEN),
        json!({"name":name,"value":CANARY}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_ne!(temporal, "");
}

#[tokio::test]
async fn scoped_output_freezes_first_value_and_never_adopts_another_owner_or_credential() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (owner, _, step) = scoped_output_fixture(&pool, &internal, true).await;
    let (_, _, other) = scoped_output_fixture(&pool, &internal, true).await;
    let name = format!("output-{}", common::unique_suffix());
    assert_eq!(seal_output(&internal, &step, 1, &name, CANARY).await, StatusCode::NO_CONTENT);
    assert_eq!(
        seal_output(&internal, &step, 1, &name, &format!("{CANARY}-retry")).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(seal_output(&internal, &other, 1, &name, CANARY).await, StatusCode::CONFLICT);
    let recorded: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select payload_owner_request_id from secret where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("owner");
    assert_eq!(recorded, Some(owner));
    let (status, resolved) =
        common::request_with_bearer(&internal, &format!("/internal/secrets/{name}"), Some(TOKEN))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert!(resolved["value"].as_str() == Some(CANARY), "retry preserves the first sealed value");
    let credential = format!("credential-{}", common::unique_suffix());
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&cookie),
            Some(json!({"name":credential,"value":CANARY}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let before: (Vec<u8>, Vec<u8>, i32, Option<sqlx::types::Uuid>) = sqlx::query_as(
        "select ciphertext,nonce,key_version,payload_owner_request_id from secret where name=$1",
    )
    .bind(&credential)
    .fetch_one(&pool)
    .await
    .expect("credential snapshot");
    assert_eq!(seal_output(&internal, &step, 1, &credential, CANARY).await, StatusCode::CONFLICT);
    let after: (Vec<u8>, Vec<u8>, i32, Option<sqlx::types::Uuid>) = sqlx::query_as(
        "select ciphertext,nonce,key_version,payload_owner_request_id from secret where name=$1",
    )
    .bind(&credential)
    .fetch_one(&pool)
    .await
    .expect("credential snapshot");
    assert!(before == after, "credential remains unchanged and unowned");
}

#[tokio::test]
async fn payload_secrets_cannot_be_listed_deleted_or_promoted_to_source_credentials() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, _, step) = scoped_output_fixture(&pool, &internal, true).await;
    let name = format!("protected-payload-{}", common::unique_suffix());
    assert_eq!(seal_output(&internal, &step, 1, &name, CANARY).await, StatusCode::NO_CONTENT);
    let (status, list) = common::request(&public, "GET", "/api/secrets", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!list.as_array().expect("list").iter().any(|row| row["name"] == name));
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&cookie),
            Some(json!({"name":name,"value":CANARY}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        common::request(&public, "DELETE", &format!("/api/secrets/{name}"), Some(&cookie), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let source_name = format!("payload-source-{}", common::unique_suffix());
    assert_eq!(common::request(&public,"POST","/api/sources",Some(&cookie),Some(json!({"name":source_name,"kind":"directory.ldap","config":{"bind_password_ref":name}}))).await.0,StatusCode::BAD_REQUEST);
    let credential = format!("unowned-source-{}", common::unique_suffix());
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&cookie),
            Some(json!({"name":credential,"value":CANARY}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (status,_) = common::request(&public,"POST","/api/sources",Some(&cookie),Some(json!({"name":source_name,"kind":"directory.ldap","config":{"bind_password_ref":credential}}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(common::request(&public,"PUT",&format!("/api/sources/{source_name}"),Some(&cookie),Some(json!({"name":source_name,"kind":"directory.ldap","config":{"bind_password_ref":name}}))).await.0,StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn failed_request_and_schedule_insert_roll_back_fresh_secrets() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let suffix = sqlx::types::Uuid::new_v4().simple().to_string();
    let name = format!("atomic-{suffix}");
    let field = format!("secret_{suffix}");
    create_published_template(
        &public,
        &cookie,
        &name,
        common::minimal_graph(),
        common::inline_launch_form(
            json!({field.clone():{"type":"string","title":"Secret","format":"password"}}),
            json!([field]),
        ),
    )
    .await;
    // UUID-derived identifiers and fixed fixture names only, never caller input.
    let function = format!("reject_payload_fixture_{suffix}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "create function {function}() returns trigger language plpgsql as $$ begin raise exception 'fixture insert rejected'; end; $$; \
         create trigger {function} before insert on template_run_request for each row when (new.template_name='{name}') execute function {function}(); \
         create trigger {function} before insert on template_schedule for each row when (new.every_seconds=31535999) execute function {function}();"
    ))).execute(&pool).await.expect("narrow failure fixtures");
    let variables = json!({field.clone():CANARY});
    let launch = common::request(
        &public,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "template":name,"variables":variables})),
    )
    .await
    .0;
    let dry = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables":variables})),
    )
    .await
    .0;
    let schedule = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "every_seconds":31_535_999,"variables":variables})),
    )
    .await
    .0;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "drop trigger {function} on template_run_request; drop trigger {function} on template_schedule; drop function {function}();"
    ))).execute(&pool).await.expect("remove narrow failure fixtures");
    assert_eq!(launch, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(dry, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(schedule, StatusCode::INTERNAL_SERVER_ERROR);
    let count: i64 = sqlx::query_scalar("select count(*) from secret where name like $1")
        .bind(format!("%-{field}"))
        .fetch_one(&pool)
        .await
        .expect("fixture secrets count");
    assert_eq!(count, 0, "no fresh owned or shared secrets escape rollback");
}

#[tokio::test]
async fn payload_secrets_cannot_be_promoted_to_process_credentials() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_, _, step) = scoped_output_fixture(&pool, &internal, true).await;
    let payload = format!("process-payload-{}", common::unique_suffix());
    assert_eq!(seal_output(&internal, &step, 1, &payload, CANARY).await, StatusCode::NO_CONTENT);
    common::register_action(&pool, "urm-103-test-fixture", ACTION, mail_set_password_schema())
        .await;
    let template = format!("payload-process-{}", common::unique_suffix());
    let body = with_launch_form(
        one_action_graph(ACTION, &json!({"address":"fixture@example.com","password":payload})),
        common::empty_launch_form(),
    );
    let (status, _) = common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":template,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "payloads are not process credentials");

    let credential = format!("process-credential-{}", common::unique_suffix());
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&cookie),
            Some(json!({"name":credential,"value":CANARY}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let valid = with_launch_form(
        one_action_graph(ACTION, &json!({"address":"fixture@example.com","password":credential})),
        common::empty_launch_form(),
    );
    let (status, _) = common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":template,"body":valid})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "shared credentials remain usable");
    assert_eq!(
        common::request(
            &public,
            "PUT",
            &format!("/api/templates/{template}"),
            Some(&cookie),
            Some(json!({"body":body,"expected_revision":1}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        common::request(
            &public,
            "POST",
            &format!("/api/templates/{template}/publish"),
            Some(&cookie),
            Some(json!({"expected_revision": 1}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        common::request(
            &public,
            "PUT",
            &format!("/api/templates/{template}"),
            Some(&cookie),
            Some(json!({"body":body,"expected_revision":2}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Out-of-band edits must pass the same gate at publication.
    sqlx::query("update template set body=$1,revision=revision+1,published=false,execution_manifest=null where name=$2")
        .bind(body).bind(&template).execute(&pool).await.expect("fixture draft");
    let (status, _) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{template}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision": 3})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "publication rechecks credential ownership"
    );
}

#[tokio::test]
async fn frozen_process_cannot_borrow_another_requests_payload_as_a_credential() {
    let (public, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let credential = format!("frozen-credential-{}", common::unique_suffix());
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&cookie),
            Some(json!({"name":credential,"value":CANARY}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    common::register_action(&pool, "urm-103-test-fixture", ACTION, mail_set_password_schema())
        .await;
    let template = format!("frozen-process-{}", common::unique_suffix());
    create_published_template(
        &public,
        &cookie,
        &template,
        one_action_graph(ACTION, &json!({"address":"fixture@example.com","password":credential})),
        common::empty_launch_form(),
    )
    .await;
    assert_eq!(
        common::request(
            &public,
            "DELETE",
            &format!("/api/secrets/{credential}"),
            Some(&cookie),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (_, _, step) = scoped_output_fixture(&pool, &internal, true).await;
    assert_eq!(seal_output(&internal, &step, 1, &credential, CANARY).await, StatusCode::NO_CONTENT);
    // The frozen body is unchanged; only the name's owner changed after deletion.
    assert_eq!(
        common::request(
            &public,
            "POST",
            "/api/runs",
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "template":template,"variables":{}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        common::request(
            &public,
            "POST",
            &format!("/api/templates/{template}/dry-run"),
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "variables":{}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        common::request(
            &public,
            "POST",
            &format!("/api/templates/{template}/schedules"),
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "every_seconds":3600,"variables":{}}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

/// Case A — the URM-103 acceptance criterion: a run variable that feeds a
/// secret-marked action input (`password`, `writeOnly: true`) is replaced
/// with a `secret://` reference before `template_run_request.variables` is
/// written; a plain variable (`address`) is stored unchanged; the reference
/// resolves through `GET /internal/secrets/{name}` to exactly the value the
/// caller supplied.
#[tokio::test]
async fn a_secret_marked_run_variable_becomes_a_reference_that_resolves_to_the_supplied_value() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": { "new_password": CANARY, "address": "user@example.com" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request_id = response["id"].as_str().expect("id is a string").to_owned();

    let variables_text = stored_run_variables_text(&pool, &request_id).await;
    assert!(
        !variables_text.contains(CANARY),
        "the canary must never appear anywhere in stored variables: {variables_text}"
    );

    let variables: Value =
        serde_json::from_str(&variables_text).expect("stored variables are JSON");
    let stored_password =
        variables["new_password"].as_str().expect("new_password is stored as a string");
    assert!(
        stored_password.starts_with("secret://"),
        "the secret-feeding variable must become a reference: {stored_password}"
    );
    assert_eq!(
        variables["address"], "user@example.com",
        "a variable that does not feed a secret input is stored unchanged: {variables}"
    );

    let secret_name =
        stored_password.strip_prefix("secret://").expect("the reference carries the scheme");
    let owner: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select payload_owner_request_id from secret where name=$1")
            .bind(secret_name)
            .fetch_one(&pool)
            .await
            .expect("launch ownership");
    assert_eq!(owner, Some(request_id.parse().expect("request UUID")));
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (status, secret_body) = common::request_with_bearer(
        &internal,
        &format!("/internal/secrets/{secret_name}"),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{secret_body}");
    assert_eq!(
        secret_body["value"], CANARY,
        "the worker must be able to resolve the reference back to exactly the canary"
    );
}

/// Case B — a run variable that no secret-marked action input references
/// (here: not referenced by any node input at all) is persisted verbatim,
/// never turned into a reference.
#[tokio::test]
async fn a_variable_no_secret_input_references_is_stored_as_a_plain_value() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": {
                "new_password": CANARY,
                "address": "user@example.com",
                "unused_note": "not referenced by any node input"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request_id = response["id"].as_str().expect("id is a string").to_owned();

    let variables_text = stored_run_variables_text(&pool, &request_id).await;
    let variables: Value =
        serde_json::from_str(&variables_text).expect("stored variables are JSON");
    assert_eq!(
        variables["unused_note"], "not referenced by any node input",
        "a variable no secret-marked input references is stored unchanged: {variables}"
    );
}

/// A top-level `format: urm-secret-ref` property marks its input secret the
/// same way `writeOnly` does. URM-159 keeps enforcement strict: a secret that
/// also feeds a *non-secret* input is refused, because a secret may only be a
/// direct `{{ form.name }}` in a secret action input.
#[tokio::test]
async fn a_secret_shared_with_a_nonsecret_input_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.classify.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm-103-test-fixture",
        &action,
        json!({
            "type": "object",
            "properties": {
                "credential": { "type": "string", "format": "urm-secret-ref" },
                "label": { "type": "string" }
            }
        }),
    )
    .await;
    let name = format!("test-run-secrets-shared-{}", common::unique_suffix());
    let body = one_action_graph(
        &action,
        &json!({ "credential": "{{ form.shared }}", "label": "{{ form.shared }}" }),
    );
    let launch_form = common::inline_launch_form(
        json!({ "shared": { "type": "string", "title": "Shared", "format": "password" } }),
        json!(["shared"]),
    );
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": name, "body": with_launch_form(body, launch_form) })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a non-secret field reading a secret form name must be refused at publication: {response}"
    );
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a secret flowing to a non-secret input fails the publication: {response}"
    );
}

/// Case D — creating a `template_schedule` with a secret-feeding variable
/// stores a `secret://` reference in `template_schedule.variables`, never
/// the canary.
#[tokio::test]
async fn scheduling_with_a_secret_feeding_variable_stores_a_reference_not_the_canary() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let (status, created) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "every_seconds": 3600,
            "variables": { "new_password": CANARY, "address": "user@example.com" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let schedule_id = created["id"].as_str().expect("id is a string").to_owned();

    let row = sqlx::query(
        "select variables::text as variables from template_schedule where id = $1::uuid",
    )
    .bind(&schedule_id)
    .fetch_one(&pool)
    .await
    .expect("the schedule row exists");
    let variables_text: String = row.get("variables");
    assert!(
        !variables_text.contains(CANARY),
        "the canary must never reach template_schedule.variables: {variables_text}"
    );

    let variables: Value =
        serde_json::from_str(&variables_text).expect("stored variables are JSON");
    let stored_password =
        variables["new_password"].as_str().expect("new_password is stored as a string");
    assert!(
        stored_password.starts_with("secret://"),
        "the secret-feeding schedule variable must become a reference: {stored_password}"
    );
    let secret = stored_password.strip_prefix("secret://").expect("reference");
    let owner: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select payload_owner_request_id from secret where name=$1")
            .bind(secret)
            .fetch_one(&pool)
            .await
            .expect("shared schedule secret");
    assert!(owner.is_none(), "schedule configuration is unowned");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let body = json!({"fire_key":format!("ownership-fire-{}",common::unique_suffix())});
    let (status, fired) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(TOKEN),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let request_variables: Value =
        sqlx::query_scalar("select variables from template_run_request where id=$1::uuid")
            .bind(fired["id"].as_str().expect("fired request identity"))
            .fetch_one(&pool)
            .await
            .expect("fired variables");
    assert!(request_variables == variables, "fire reuses configuration references unchanged");
    let owner: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select payload_owner_request_id from secret where name=$1")
            .bind(secret)
            .fetch_one(&pool)
            .await
            .expect("shared schedule secret");
    assert!(owner.is_none(), "fired request does not adopt schedule configuration");
}

/// A second, distinct canary: the value behind a secret the run-starter in
/// case E does not own or read directly, only *names*. Kept apart from
/// `CANARY` so a leak of either one is unambiguous about which path failed.
const EXISTING_SECRET_CANARY: &str = "canary-existing-store-secret";

/// The number of pending/queued requests already stored for `template_name` —
/// used to prove a rejected request was never queued at all, the strongest
/// form of "the canary never reached storage".
async fn template_run_request_count(pool: &PgPool, template_name: &str) -> i64 {
    sqlx::query_scalar("select count(*) from template_run_request where template_name = $1")
        .bind(template_name)
        .fetch_one(pool)
        .await
        .expect("template_run_request is readable")
}

/// Case E — the CRITICAL escalation this module closes. `POST /api/secrets`
/// creates a secret under a name the run-starter learns (e.g. from a shared
/// naming convention, another template's variable list, or a log line) but
/// never reads back — `POST /api/secrets` never returns a value, and this
/// principal has no other way to see `EXISTING_SECRET_CANARY`. Supplying
/// `secret://<that name>` as a run variable must be refused before
/// `reference_secret_variables` (or the worker) ever gets a chance to resolve
/// it: accepting it verbatim would let any run-starter name an arbitrary
/// stored secret and have the worker fetch and forward it to whatever action
/// consumes the variable.
#[tokio::test]
async fn a_caller_supplied_secret_reference_is_rejected_not_resolved_or_forwarded() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let secret_name = format!("test-existing-secret-{}", common::unique_suffix());
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": secret_name, "value": EXISTING_SECRET_CANARY })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": {
                "new_password": format!("secret://{secret_name}"),
                "address": "user@example.com"
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "naming an existing stored secret as a run variable value must be a client error, not accepted: {response}"
    );

    assert_eq!(
        template_run_request_count(&pool, &name).await,
        0,
        "a rejected run must never be queued — the worker must never get a chance to resolve or \
         forward the named secret"
    );
}

/// Case E2 — the same refusal through a variable that does **not** feed a
/// secret-marked input (`address`). The worker resolves `secret://` in every
/// rendered input, so a reference smuggled through a plain variable (a message
/// body, a login) would be resolved and forwarded just the same. The API must
/// therefore refuse a caller-supplied reference in every variable, not only in
/// the names `graph::secret_form_variables` returns.
#[tokio::test]
async fn a_secret_reference_in_a_plain_run_variable_is_rejected_too() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let secret_name = format!("test-existing-secret-plain-{}", common::unique_suffix());
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/secrets",
        Some(&cookie),
        Some(json!({ "name": secret_name, "value": EXISTING_SECRET_CANARY })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": {
                "new_password": CANARY,
                "address": format!("secret://{secret_name}")
            }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a reference in a plain variable must be a client error too: {response}"
    );
    assert_eq!(
        template_run_request_count(&pool, &name).await,
        0,
        "no request may be queued, so the worker never renders the smuggled reference"
    );
}

/// Case F — URM-121 supersedes the URM-103 fail-open finding this module once
/// closed by reject. A body is published while `mail.set_password_<suffix>`
/// still has a `plugin_manifest` row, freezing that action's identity into the
/// version's `execution_manifest`; the live row is then deleted by SQL to
/// simulate a worker that later stopped registering the action. Because
/// `reference_secret_variables` now classifies against the FROZEN pins, the
/// removal must NOT reclassify or refuse the run: the plaintext `password`
/// variable is still substituted with a `secret://…` reference and the request
/// is queued. This is the contract's "do not classify a pinned secret input
/// using newer or missing catalog entries".
#[tokio::test]
async fn a_published_action_removed_from_the_catalog_fails_the_run_closed() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("mail.set_password-missing-{}", common::unique_suffix());
    common::register_action(&pool, "urm-103-test-fixture", &action, mail_set_password_schema())
        .await;
    let name = format!("test-run-secrets-missing-action-{}", common::unique_suffix());
    let body = one_action_graph(
        &action,
        &json!({ "address": "{{ form.address }}", "password": "{{ form.new_password }}" }),
    );
    create_published_template(&router, &cookie, &name, body, set_password_launch_form()).await;

    let deleted = sqlx::query("delete from plugin_manifest where kind = 'action' and name = $1")
        .bind(&action)
        .execute(&pool)
        .await
        .expect("the manifest row delete runs");
    assert_eq!(deleted.rows_affected(), 1, "the fixture must have registered exactly this row");

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": { "new_password": CANARY, "address": "user@example.com" }
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "a pinned run must not be reclassified or refused because the LIVE registry row was \
         removed; the frozen P1 identity still classifies it: {response}"
    );

    assert_eq!(
        template_run_request_count(&pool, &name).await,
        1,
        "the pinned request is queued from the frozen schemas, not the live registry"
    );
}

/// Unpinned publication is rejected by storage; the current row stays a draft.
async fn reject_unpinned_publication(pool: &PgPool, name: &str, body: &Value) {
    sqlx::query("insert into template (name,body) values ($1,$2)")
        .bind(name)
        .bind(body)
        .execute(pool)
        .await
        .expect("the draft row exists");
    let error = sqlx::query("update template set published=true where name=$1")
        .bind(name)
        .execute(pool)
        .await
        .expect_err("publication requires a complete pinned manifest");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23514")
    );
}

/// Storage and launch both refuse an unpinned definition, without registry fallback.
#[tokio::test]
async fn an_unpinned_definition_cannot_be_published_or_started() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm103.literal_source.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm-103-test-fixture",
        &action,
        json!({
            "type": "object",
            "required": ["source"],
            "properties": { "source": { "type": "object" }, "login": { "type": "object" } }
        }),
    )
    .await;
    let name = format!("test-run-secrets-literal-source-{}", common::unique_suffix());
    let body = one_action_graph(&action, &json!({ "source": "corp-ldap", "login": "jdoe" }));
    reject_unpinned_publication(&pool, &name, &body).await;

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "template": name, "variables": {} })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a draft cannot start against live registry metadata: {response}"
    );
}

/// A source is named by an identifier, never carried as a config: the API
/// accepts only an object of strings for `variables`. A nested config object
/// (the shape a source's stored `config` has) is a client error, so source
/// credentials/config can never be smuggled into a run request from the browser
/// — the worker resolves the name at its own boundary (URM-109).
#[tokio::test]
async fn a_source_config_object_is_refused_as_a_run_variable() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = published_set_password_template(&router, &pool, &cookie).await;

    let (status, response) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "template": name,
            "variables": {
                "source": {
                    "hosts": ["ldap.internal.example"],
                    "bind_password_ref": CANARY
                },
                "address": "user@example.com"
            }
        })),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a source config object is not a run variable and must be refused: {response}"
    );
    assert_eq!(
        template_run_request_count(&pool, &name).await,
        0,
        "a refused run must never be queued"
    );
    assert!(
        !response.to_string().contains(CANARY),
        "the refusal must not echo the rejected value: {response}"
    );
}

/// A graph where a `set` node copies a form variable into `vars` and the
/// secret-marked action input reads it back through `{{ vars.<name> }}` — the
/// `form` → `set`/`vars` → secret-input indirection URM-128 closes.
fn set_then_action_graph(action: &str) -> Value {
    json!({
        "schema_version": 1,
        "start": "assign",
        "nodes": [
            { "id": "assign", "type": "set", "values": { "stored": "{{ form.new_password }}" } },
            {
                "id": "set-password",
                "type": "action",
                "action": action,
                "inputs": { "address": "{{ form.address }}", "password": "{{ vars.stored }}" },
            },
        ],
        "edges": [
            { "from": "assign", "to": "set-password" },
            { "from": "set-password", "to": null },
        ],
        "launch_form": set_password_launch_form(),
    })
}

/// URM-159 — a secret that reaches a secret action input through a `set`
/// node's `vars` alias is unsupported: only a direct `{{ form.name }}` in a
/// secret input is allowed, so the publication must fail closed.
#[tokio::test]
async fn a_secret_form_value_reaching_a_secret_input_through_set_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    common::register_action(&pool, "urm-103-test-fixture", ACTION, mail_set_password_schema())
        .await;
    let name = format!("test-run-secrets-set-{}", common::unique_suffix());
    let body = set_then_action_graph(ACTION);
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a secret traced through `set`/`vars` must fail the publication: {response}"
    );
    assert_eq!(
        template_run_request_count(&pool, &name).await,
        0,
        "a refused publication queues nothing"
    );
}

/// URM-128 — a secret-marked input that reads the run form through an access the
/// classifier cannot reduce to a flat name (`form['password']`) is refused at
/// both boundaries rather than persisted: the run form is `409`, the start
/// `400`, and nothing is queued.
#[tokio::test]
async fn an_unclassifiable_form_access_in_a_secret_input_fails_both_boundaries_closed() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    common::register_action(&pool, "urm-103-test-fixture", ACTION, mail_set_password_schema())
        .await;
    let name = format!("test-run-secrets-unclassifiable-{}", common::unique_suffix());
    let body = one_action_graph(
        ACTION,
        &json!({ "address": "{{ form.address }}", "password": "{{ form['password'] }}" }),
    );

    // Bypassing publication cannot install an unpinned execution identity.
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let error = sqlx::query("update template set published = true where name = $1")
        .bind(&name)
        .execute(&pool)
        .await
        .expect_err("an unpinned publication is rejected by storage");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("23514")
    );

    let (status, response) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the run form must refuse an unclassifiable body: {response}"
    );

    let canary = common::leak_canary("unclassifiable");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "password": canary, "address": "user@example.com" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "the start must refuse it too: {response}");
    assert!(
        !response.to_string().contains(&canary),
        "the refusal must not echo the rejected value: {response}"
    );
    assert_eq!(
        template_run_request_count(&pool, &name).await,
        0,
        "no run may be queued for an unclassifiable body"
    );
}

/// URM-159 — ordinary `set`/`approval` use of a form variable with no
/// secret-marked input stays ordinary: the frozen schema lists the fields and
/// the run stores their values plaintext.
#[tokio::test]
async fn ordinary_set_and_approval_variables_are_not_reclassified_as_secrets() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.plain.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm-103-test-fixture",
        &action,
        json!({ "type": "object", "properties": { "note": { "type": "string" } } }),
    )
    .await;
    let name = format!("test-run-secrets-plain-{}", common::unique_suffix());
    let body = json!({
        "schema_version": 1,
        "start": "assign",
        "nodes": [
            { "id": "assign", "type": "set", "values": { "greeting": "{{ form.name | upper }}" } },
            { "id": "approve", "type": "approval", "assignees": "{{ form.reviewer }}" },
            {
                "id": "note",
                "type": "action",
                "action": action,
                "inputs": { "note": "{{ vars.greeting }}" },
            },
        ],
        "edges": [
            { "from": "assign", "to": "approve" },
            { "from": "approve", "to": "note" },
            { "from": "note", "to": null },
        ],
    });
    let launch_form = common::inline_launch_form(
        json!({
            "name": { "type": "string", "title": "Name" },
            "reviewer": { "type": "string", "title": "Reviewer" }
        }),
        json!(["name", "reviewer"]),
    );
    create_published_template(&router, &cookie, &name, body, launch_form.clone()).await;

    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["schema"], launch_form["schema"]);
    assert!(
        form["schema"]["properties"]["name"].get("format").is_none()
            && form["schema"]["properties"]["name"].get("writeOnly").is_none(),
        "no secret-marked input consumes these, so the fields stay ordinary: {form}"
    );

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(
            json!({ "expected_revision": 2,  "variables": { "name": "jdoe", "reviewer": "boss" } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request_id = response["id"].as_str().expect("id is a string").to_owned();
    let variables_text = stored_run_variables_text(&pool, &request_id).await;
    let variables: Value =
        serde_json::from_str(&variables_text).expect("stored variables are JSON");
    assert_eq!(variables["name"], "jdoe", "{variables}");
    assert_eq!(variables["reviewer"], "boss", "{variables}");
}
