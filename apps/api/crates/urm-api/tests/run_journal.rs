//! Phase identity, durable attempts and exact retry semantics on the real API.
use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;
const TOKEN: &str = "journal-test-token-0123456789abcdef";

fn opening(node: &str, phase: &str, attempt: i32) -> Value {
    json!({"node_id":node,"phase":phase,"name":"same display label","attempt":attempt,"max_attempts":3,
        "started_at":"2026-10-01T09:00:00.123456789Z","detail":null,"inputs":null})
}

async fn post(app: &axum::Router, path: &str, body: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(app, "POST", path, Some(TOKEN), body).await
}

async fn setup() -> (axum::Router, axum::Router, sqlx::PgPool, String, String) {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let temporal = format!("journal-{}", common::unique_suffix());
    let (status,run)=post(&internal,"/internal/runs",json!({
        "temporal_workflow_id":"fixture","temporal_run_id":temporal,"workflow_type":"urm.sync-source",
        "source_id":null,"status":"running","started_at":"2026-10-01T09:00:00Z",
        "finished_at":null,"error":null})).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let id: sqlx::types::Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1")
        .bind(&temporal)
        .fetch_one(&pool)
        .await
        .expect("run exists");
    (public, internal, pool, temporal, id.to_string())
}

async fn template_authority_fixture(
    token_origin: bool,
    ceiling: &[&str],
    dry_run: bool,
    action: &str,
    undo: Option<&str>,
) -> (axum::Router, sqlx::PgPool, String, sqlx::types::Uuid, sqlx::types::Uuid) {
    let (public, pool) = common::router_and_pool().await;
    let (_, actor) = common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let name = format!("journal-authority-{}", common::unique_suffix());
    let temporal = format!("{name}-run");
    let body = json!({"nodes":[{"id":"effect","type":"action","action":action},{"id":"set","type":"set"}]});
    let mut manifest = common::empty_execution_manifest();
    if let Some(undo) = undo {
        manifest["actions"] = json!([{
            "name": action, "package": "journal-fixture", "content_digest": common::TEST_CONTENT_DIGEST,
            "inputs_schema": {"type": "object"}, "outputs_schema": {"type": "object"}, "form_check": false,
            "undo": {"name": undo, "package": "journal-fixture", "content_digest": common::TEST_CONTENT_DIGEST,
                "inputs_schema": {"type": "object"}, "outputs_schema": {"type": "object"}, "form_check": false}
        }]);
    }
    let template: sqlx::types::Uuid = sqlx::query_scalar("insert into template(name,body,published,execution_manifest) values($1,$2,true,$3) returning id")
        .bind(&name).bind(&body).bind(&manifest).fetch_one(&pool).await.unwrap();
    let token: sqlx::types::Uuid = sqlx::query_scalar("insert into api_token(principal_id,name,token_hash,permissions) values($1,'journal',$2,array['runs.start','access.manage','sources.manage']) returning id")
        .bind(actor).bind(uuid::Uuid::new_v4().as_bytes().as_slice()).fetch_one(&pool).await.unwrap();
    let request: sqlx::types::Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,dry_run,authority_token_id,authority_permission_ceiling) values($1,$2,1,$3,$4,$5,'started',$6,$7,$8,$9) returning id")
        .bind(template).bind(&name).bind(actor).bind(&body).bind(&manifest).bind(&temporal).bind(dry_run)
        .bind(token_origin.then_some(token)).bind(token_origin.then(|| ceiling.iter().map(ToString::to_string).collect::<Vec<_>>()))
        .fetch_one(&pool).await.unwrap();
    let workflow =
        if dry_run { format!("dry-run/{temporal}") } else { format!("template-run-{request}") };
    sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,is_dry_run,template_name,template_revision) values($1,$2,'urm.run-template','running',now(),$3,$4,$5,1)")
        .bind(workflow).bind(&temporal).bind(request).bind(dry_run).bind(&name).execute(&pool).await.unwrap();
    (internal, pool, temporal, token, request)
}

#[tokio::test]
async fn template_action_and_compensation_recheck_token_on_each_open() {
    let (internal, pool, temporal, token, _) = template_authority_fixture(
        true,
        &["runs.start", "access.manage", "sources.manage"],
        false,
        "keycloak.test",
        None,
    )
    .await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    let first = opening("effect", "execution", 1);
    assert_eq!(post(&internal, &path, first.clone()).await.0, StatusCode::OK);
    sqlx::query("update api_token set permissions=array['runs.start'] where id=$1")
        .bind(token)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(post(&internal, &path, first.clone()).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        post(&internal, &path, opening("effect", "compensation", 1)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    sqlx::query("update api_token set permissions=array['runs.start','access.manage','sources.manage'],expires_at=now()-interval '1 second' where id=$1").bind(token).execute(&pool).await.unwrap();
    assert_eq!(post(&internal, &path, first.clone()).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    sqlx::query("update api_token set expires_at=null,revoked_at=now() where id=$1")
        .bind(token)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(post(&internal, &path, first).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(post(&internal, &path, opening("set", "execution", 1)).await.0, StatusCode::OK);
}

#[tokio::test]
async fn accepted_tree_includes_the_permissions_of_pinned_compensation() {
    let (internal, _, temporal, _, _) = template_authority_fixture(
        true,
        &["runs.start"],
        false,
        "fixture.read",
        Some("keycloak.reset_otp"),
    )
    .await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    for phase in ["execution", "compensation"] {
        assert_eq!(
            post(&internal, &path, opening("effect", phase, 1)).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let (internal, _, temporal, _, _) = template_authority_fixture(
        true,
        &["runs.start", "access.manage", "sources.manage"],
        false,
        "fixture.read",
        Some("keycloak.reset_otp"),
    )
    .await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    assert_eq!(
        post(&internal, &path, opening("effect", "compensation", 1)).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn template_authority_ceiling_principal_and_dry_run_boundaries() {
    let (internal, _, temporal, _, _) =
        template_authority_fixture(true, &["runs.start"], false, "keycloak.test", None).await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    assert_eq!(
        post(&internal, &path, opening("effect", "execution", 1)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (internal, pool, temporal, _, _) =
        template_authority_fixture(false, &[], false, "keycloak.test", None).await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    assert_eq!(post(&internal, &path, opening("effect", "execution", 1)).await.0, StatusCode::OK);
    sqlx::query("update run set cancel_requested_at=now() where temporal_run_id=$1")
        .bind(&temporal)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        post(&internal, &path, opening("effect", "compensation", 1)).await.0,
        StatusCode::OK
    );
    let (internal, pool, temporal, token, _) =
        template_authority_fixture(true, &["runs.start"], true, "keycloak.test", None).await;
    sqlx::query("update api_token set revoked_at=now() where id=$1")
        .bind(token)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        post(
            &internal,
            &format!("/internal/runs/{temporal}/journal/open"),
            opening("effect", "execution", 1)
        )
        .await
        .0,
        StatusCode::OK
    );
}

async fn open(app: &axum::Router, temporal: &str, node: &str, phase: &str, attempt: i32) -> Value {
    let (status, opened) = post(
        app,
        &format!("/internal/runs/{temporal}/journal/open"),
        opening(node, phase, attempt),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    opened
}

fn captured_line(seq: i32, message: &str) -> Value {
    json!({"seq":seq,"at":"2026-10-01T09:00:00.123456789Z","level":"info",
        "message":message,"stream":"stdout","tool":"fixture.tool","provider":"fixture.provider"})
}

async fn stored_log_messages(pool: &sqlx::PgPool, step: &str) -> Vec<String> {
    sqlx::query_scalar("select message from run_step_log where step_id=$1 order by seq")
        .bind(step.parse::<sqlx::types::Uuid>().expect("UUID"))
        .fetch_all(pool)
        .await
        .expect("stored messages")
}

#[tokio::test]
async fn action_attempts_reject_null_missing_nonpositive_and_unbounded_limits() {
    let (_, internal, pool, temporal, _) = setup().await;
    for limit in [Value::Null, json!(0), json!(-1), json!(true), json!("3")] {
        let mut input = opening("bounded-action", "execution", 1);
        input["max_attempts"] = limit;
        assert_eq!(
            post(&internal, &format!("/internal/runs/{temporal}/journal/open"), input).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut missing = opening("bounded-action", "execution", 1);
    missing.as_object_mut().expect("opening object").remove("max_attempts");
    assert_eq!(
        post(&internal, &format!("/internal/runs/{temporal}/journal/open"), missing).await.0,
        StatusCode::BAD_REQUEST
    );
    let opened = open(&internal, &temporal, "bounded-action", "execution", 1).await;
    let step =
        opened["step_id"].as_str().expect("UUID").parse::<sqlx::types::Uuid>().expect("UUID");
    let rejected = sqlx::query("update run_step_attempt set max_attempts=null where step_id=$1")
        .bind(step)
        .execute(&pool)
        .await;
    assert_eq!(
        rejected
            .expect_err("database also fences non-human null limits")
            .as_database_error()
            .expect("database error")
            .code()
            .as_deref(),
        Some("UR120")
    );
}

#[tokio::test]
async fn log_suppression_is_monotonic_and_keeps_execution_metadata_and_tail() {
    let (public, internal, pool, temporal, id) = setup().await;
    let opened = open(&internal, &temporal, "suppression", "execution", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    let original = json!({"attempt":1,"lines":[captured_line(1,"fixture-sensitive-content")]});
    assert_eq!(post(&internal, &path, original.clone()).await.0, StatusCode::OK);
    let mut removed = captured_line(1, "[redacted]");
    removed["suppress_sensitive"] = json!(true);
    // Equal database precision, despite differing wire representations.
    removed["at"] = json!("2026-10-01T12:00:00.123456+03:00");
    let retry = json!({"attempt":1,"lines":[removed.clone(),captured_line(2,"tail")]});
    let (status, summary) = post(&internal, &path, retry.clone()).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["accepted"], 1);
    assert_eq!(summary["last_seq"], 2);
    assert_eq!(post(&internal, &path, retry).await.1["accepted"], 0);
    assert_eq!(post(&internal, &path, original).await.0, StatusCode::CONFLICT);
    assert_eq!(stored_log_messages(&pool, step).await, ["[redacted]", "tail"]);
    let auditor = common::authenticated_cookie(&public, &pool, "urm-readonly").await;
    let (status, page) = common::request(
        &public,
        "GET",
        &format!("/api/runs/{id}/steps/{step}/logs"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let first = &page["items"][0];
    assert_eq!(first["seq"], 1);
    assert_eq!(first["message"], "[redacted]");
    assert_eq!(first["level"], "info");
    assert_eq!(first["stream"], "stdout");
    assert_eq!(first["tool"], "fixture.tool");
    assert_eq!(first["provider"], "fixture.provider");
    assert!(first.get("suppress_sensitive").is_none());
    let fresh = open(&internal, &temporal, "not-committed", "execution", 1).await;
    let fresh_step = fresh["step_id"].as_str().expect("UUID");
    let fresh_path = format!("/internal/journal/steps/{fresh_step}/logs");
    let (status, saved) =
        post(&internal, &fresh_path, json!({"attempt":1,"lines":[removed]})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["accepted"], 1);
    assert_eq!(stored_log_messages(&pool, fresh_step).await, ["[redacted]"]);
}

#[tokio::test]
async fn log_suppression_rejects_metadata_changes_and_non_redacted_content() {
    let (_, internal, pool, temporal, _) = setup().await;
    let opened = open(&internal, &temporal, "metadata", "compensation", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    let original = captured_line(1, "original");
    assert_eq!(
        post(&internal, &path, json!({"attempt":1,"lines":[original]})).await.0,
        StatusCode::OK
    );
    let mut removed = captured_line(1, "[redacted]");
    removed["suppress_sensitive"] = json!(true);
    for (field, value) in [
        ("at", json!("2026-10-01T09:00:01Z")),
        ("level", json!("warning")),
        ("stream", json!("stderr")),
        ("tool", json!("other")),
        ("provider", Value::Null),
    ] {
        let mut altered = removed.clone();
        altered[field] = value;
        assert_eq!(
            post(&internal, &path, json!({"attempt":1,"lines":[altered]})).await.0,
            StatusCode::CONFLICT,
            "{field}"
        );
        assert_eq!(stored_log_messages(&pool, step).await, ["original"]);
    }
    removed["message"] = json!("replacement text");
    assert_eq!(
        post(&internal, &path, json!({"attempt":1,"lines":[removed]})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(stored_log_messages(&pool, step).await, ["original"]);
}

#[tokio::test]
async fn conflicting_log_batch_rolls_back_suppression_and_new_tail() {
    let (_, internal, pool, temporal, _) = setup().await;
    let opened = open(&internal, &temporal, "atomic-suppression", "execution", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    assert_eq!(
        post(
            &internal,
            &path,
            json!({"attempt":1,"lines":[captured_line(1,"original"),captured_line(2,"second")]})
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut removed = captured_line(1, "[redacted]");
    removed["suppress_sensitive"] = json!(true);
    let conflict =
        json!({"attempt":1,"lines":[removed,captured_line(3,"tail"),captured_line(2,"changed")]});
    assert_eq!(post(&internal, &path, conflict).await.0, StatusCode::CONFLICT);
    assert_eq!(stored_log_messages(&pool, step).await, ["original", "second"]);
}

#[tokio::test]
async fn concurrent_log_suppression_and_stale_replay_never_resurrect_content() {
    let (_, internal, pool, temporal, _) = setup().await;
    let opened = open(&internal, &temporal, "concurrent-suppression", "execution", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    let original = json!({"attempt":1,"lines":[captured_line(1,"original")]});
    assert_eq!(post(&internal, &path, original.clone()).await.0, StatusCode::OK);
    let mut removed = captured_line(1, "[redacted]");
    removed["suppress_sensitive"] = json!(true);
    let (suppression, stale) = tokio::join!(
        post(&internal, &path, json!({"attempt":1,"lines":[removed]})),
        post(&internal, &path, original),
    );
    assert_eq!(suppression.0, StatusCode::OK, "{}", suppression.1);
    assert!([StatusCode::OK, StatusCode::CONFLICT].contains(&stale.0));
    assert_eq!(stored_log_messages(&pool, step).await, ["[redacted]"]);
}

#[tokio::test]
async fn phases_are_distinct_and_stale_attempt_never_overwrites_latest_metadata() {
    let (public, internal, pool, temporal, id) = setup().await;
    let first = open(&internal, &temporal, "x:undo", "execution", 1).await;
    let second = open(&internal, &temporal, "x:undo", "execution", 2).await;
    let undo = open(&internal, &temporal, "x:undo", "compensation", 1).await;
    let other = open(&internal, &temporal, "x", "compensation", 1).await;
    assert_eq!(first["step_id"], second["step_id"]);
    assert_ne!(first["attempt_id"], second["attempt_id"]);
    assert_ne!(first["step_id"], undo["step_id"]);
    assert_ne!(first["step_id"], other["step_id"]);
    let step = first["step_id"].as_str().expect("UUID");
    let terminal = json!({"status":"failed","finished_at":"2026-10-01T09:01:00Z","detail":"first failed",
        "inputs":{"attempt":1},"outputs":{"failed":true}});
    let path = format!("/internal/journal/steps/{step}/attempts/1/close");
    assert_eq!(post(&internal, &path, terminal.clone()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(post(&internal, &path, terminal).await.0, StatusCode::NO_CONTENT);
    assert_eq!(
        open(&internal, &temporal, "x:undo", "execution", 1).await["attempt_id"],
        first["attempt_id"]
    );
    let auditor = common::authenticated_cookie(&public, &pool, "urm-readonly").await;
    let (status, detail) =
        common::request(&public, "GET", &format!("/api/runs/{id}"), Some(&auditor), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let recorded =
        detail["steps"].as_array().expect("steps").iter().find(|s| s["id"] == step).expect("step");
    assert_eq!(recorded["attempt"], 2);
    assert_eq!(recorded["status"], "running");
    assert_eq!(recorded["inputs"], Value::Null);
    assert_eq!(recorded["attempts"][0]["detail"], "first failed");
    for attempt in recorded["attempts"].as_array().expect("attempts") {
        assert!(attempt.get("open_fingerprint").is_none());
        assert!(attempt.get("step_id").is_none());
        assert!(attempt.get("created_at").is_none());
    }
    assert!(recorded.get("journal_attempts").is_none());
}

#[tokio::test]
async fn logs_preserve_repeated_text_and_conflicting_batches_are_atomic() {
    let (public, internal, pool, temporal, id) = setup().await;
    let opened = open(&internal, &temporal, "node", "execution", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    let line = |seq, message| json!({"seq":seq,"at":"2026-10-01T09:00:00.123456789Z","level":"info","message":message});
    let original = json!({"attempt":1,"lines":[line(1,"same"),line(2,"same")]});
    let (status, saved) = post(&internal, &path, original.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["accepted"], 2);
    assert_eq!(post(&internal, &path, original).await.1["accepted"], 0);
    let conflict = json!({"attempt":1,"lines":[line(3,"new"),line(1,"different")]});
    assert_eq!(post(&internal, &path, conflict).await.0, StatusCode::CONFLICT);
    let resumed = open(&internal, &temporal, "node", "execution", 1).await;
    assert_eq!(resumed["next_seq"], 3);
    let auditor = common::authenticated_cookie(&public, &pool, "urm-readonly").await;
    let (status, page) = common::request(
        &public,
        "GET",
        &format!("/api/runs/{id}/steps/{step}/logs"),
        Some(&auditor),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["items"].as_array().expect("items").len(), 2);
    assert_eq!(page["next_after"], 2);
    let mut altered = opening("node", "execution", 1);
    altered["max_attempts"] = json!(4);
    assert_eq!(
        post(&internal, &format!("/internal/runs/{temporal}/journal/open"), altered).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn fingerprints_compare_database_precision_and_canonical_json_not_wire_format() {
    let (_, internal, _, temporal, _) = setup().await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    let mut input = opening("opaque", "execution", 1);
    input["inputs"] = json!({"z": 3, "a": {"z": "я", "a": 2}});
    let (status, first) = post(&internal, &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK);
    input["started_at"] = json!("2026-10-01T12:00:00.123456+03:00");
    let (status, retry) = post(&internal, &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(first, retry);
    input["started_at"] = json!("2026-10-01T09:00:00.123457Z");
    assert_eq!(post(&internal, &path, input).await.0, StatusCode::CONFLICT);
    let step = first["step_id"].as_str().expect("UUID");
    let close = format!("/internal/journal/steps/{step}/attempts/1/close");
    let mut terminal = json!({"status":"succeeded","finished_at":"2026-10-01T09:01:00.987654999Z",
        "inputs":{"b":2,"a":1},"outputs":{"nested":{"z":"я","a":false}}});
    assert_eq!(post(&internal, &close, terminal.clone()).await.0, StatusCode::NO_CONTENT);
    terminal["finished_at"] = json!("2026-10-01T12:01:00.987654+03:00");
    assert_eq!(post(&internal, &close, terminal.clone()).await.0, StatusCode::NO_CONTENT);
    terminal["outputs"] = json!({"nested":{"z":"я","a":true}});
    assert_eq!(post(&internal, &close, terminal).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn concurrent_open_log_and_close_writers_serialize_without_overwriting() {
    let (_, internal, _, temporal, _) = setup().await;
    let (first, second) = tokio::join!(
        open(&internal, &temporal, "concurrent", "execution", 1),
        open(&internal, &temporal, "concurrent", "execution", 1)
    );
    assert_eq!(first, second);
    let step = first["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/logs");
    let original = json!({"attempt":1,"lines":[{"seq":1,"at":"2026-10-01T09:00:01Z","level":"info","message":"durable"}]});
    let (one, two) =
        tokio::join!(post(&internal, &path, original.clone()), post(&internal, &path, original));
    assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK));
    assert_eq!(
        one.1["accepted"].as_u64().expect("count") + two.1["accepted"].as_u64().expect("count"),
        1
    );
    let close = format!("/internal/journal/steps/{step}/attempts/1/close");
    let succeeded = json!({"status":"succeeded","finished_at":"2026-10-01T09:01:00Z"});
    let failed = json!({"status":"failed","finished_at":"2026-10-01T09:01:00Z"});
    let (one, two) = tokio::join!(
        post(&internal, &close, succeeded.clone()),
        post(&internal, &close, failed.clone())
    );
    let mut statuses = [one.0.as_u16(), two.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [204, 409]);
    let winner = if one.0 == StatusCode::NO_CONTENT { succeeded } else { failed };
    assert_eq!(post(&internal, &close, winner).await.0, StatusCode::NO_CONTENT);
    let reopened = open(&internal, &temporal, "concurrent", "execution", 1).await;
    assert_eq!(reopened["next_seq"], 2);
    assert_eq!(reopened["attempt_id"], first["attempt_id"]);
}

#[tokio::test]
async fn closing_rejects_unknown_fields_and_time_before_open_without_mutating_attempt() {
    let (public, internal, pool, temporal, id) = setup().await;
    let opened = open(&internal, &temporal, "boundary", "execution", 1).await;
    let step = opened["step_id"].as_str().expect("UUID");
    let path = format!("/internal/journal/steps/{step}/attempts/1/close");
    for input in [
        json!({"status":"succeeded","finished_at":"2026-10-01T09:01:00Z","bogus":true}),
        json!({"status":"succeeded","finished_at":"2026-10-01T08:59:59Z"}),
    ] {
        assert_eq!(post(&internal, &path, input).await.0, StatusCode::BAD_REQUEST);
    }
    let auditor = common::authenticated_cookie(&public, &pool, "urm-readonly").await;
    let (_, detail) =
        common::request(&public, "GET", &format!("/api/runs/{id}"), Some(&auditor), None).await;
    assert_eq!(detail["steps"][0]["attempts"][0]["status"], "running");
    assert_eq!(detail["steps"][0]["attempts"][0]["finished_at"], Value::Null);
}

#[tokio::test]
async fn canonical_attempt_children_respect_read_permissions_and_run_membership() {
    let (public, internal, pool, _, id) = setup().await;
    let run: sqlx::types::Uuid = id.parse().expect("UUID");
    let step: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into run_step (run_id,node_id,phase,name) \
         values ($1,'undo','compensation','opaque:undo') returning id",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .expect("canonical identity");
    sqlx::query("insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,finished_at,detail,open_fingerprint) values ($1,3,7,'succeeded',now(),now(),'saved','fixture'::bytea)")
        .bind(step).execute(&pool).await.expect("recorded attempt");
    sqlx::query("insert into run_step_log (step_id,attempt,seq,at,level,message) values ($1,3,1,now(),'info','saved')")
        .bind(step).execute(&pool).await.expect("recorded log");
    let auditor = common::authenticated_cookie(&public, &pool, "urm-readonly").await;
    let (_, detail) =
        common::request(&public, "GET", &format!("/api/runs/{id}"), Some(&auditor), None).await;
    let recorded = &detail["steps"][0];
    assert_eq!(recorded["id"], step.to_string());
    assert_eq!(recorded["node_id"], "undo");
    assert_eq!(recorded["phase"], "compensation");
    assert_eq!(recorded["attempt"], 3);
    assert_eq!(recorded["attempts"].as_array().unwrap().len(), 1);
    let logs = format!("/api/runs/{id}/steps/{step}/logs");
    assert_eq!(common::request(&public, "GET", &logs, Some(&auditor), None).await.1["attempt"], 3);
    assert_eq!(
        post(
            &internal,
            &format!("/internal/journal/steps/{step}/logs"),
            json!({"attempt":4,"lines":[]})
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let no_read = common::authenticated_cookie(&public, &pool, "journal-no-permissions").await;
    assert_eq!(
        common::request(&public, "GET", &logs, Some(&no_read), None).await.0,
        StatusCode::FORBIDDEN
    );
    let foreign = sqlx::types::Uuid::new_v4();
    assert_eq!(
        common::request(
            &public,
            "GET",
            &format!("/api/runs/{foreign}/steps/{step}/logs"),
            Some(&auditor),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn journal_requires_real_identity_and_internal_authentication() {
    let (_, internal, _, temporal, _) = setup().await;
    let path = format!("/internal/runs/{temporal}/journal/open");
    assert_eq!(
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            None,
            opening("x", "execution", 1)
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    for input in [
        opening(" ", "execution", 1),
        opening("x", "undo", 1),
        opening("x", "execution", 0),
        opening("x", "execution", 4),
    ] {
        assert_eq!(post(&internal, &path, input).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        post(&internal, &format!("/internal/runs/{temporal}/steps"), json!({"steps":[]})).await.0,
        StatusCode::NOT_FOUND
    );
}
