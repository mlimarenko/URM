//! Real-Postgres late-form boundary: identity, CAS, encryption and terminal fences.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::COOKIE},
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::{ConnectOptions as _, PgPool, Row, postgres::PgConnectOptions, types::Uuid};
use tower::ServiceExt as _;

mod common;
const TOKEN: &str = "late-form-contract-synthetic-worker-token";

#[tokio::test]
async fn frozen_descendant_scope_denies_caller_without_changing_owned_form() {
    let (public, pool) = common::router_and_pool().await;
    let f =
        Fixture::with_authority(None, public, pool, false, None, None, (None, None, true)).await;
    let wait = f.open().await;
    let (status, issued) = common::request(
        &f.public,
        "POST",
        "/api/tokens",
        Some(&f.cookie),
        Some(json!({"name":common::unique_suffix(),"permissions":["runs.start"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let token = issued["token"].as_str().unwrap();
    for (name, arguments) in [
        ("runs_form_get", json!({"run_id":f.run,"wait_id":wait["wait_id"]})),
        (
            "runs_form_submit",
            json!({"run_id":f.run,"wait_id":wait["wait_id"],
            "revision":1,"submission_id":Uuid::new_v4(),"values":{"token":"private"}}),
        ),
    ] {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call", "params":{"name":name,"arguments":arguments}});
        let (_, _, denied) =
            common::request_bearer(&f.public, "POST", "/api/v1/mcp", Some(token), Some(request))
                .await;
        assert_eq!(denied["error"]["data"]["status"], 403, "{denied}");
    }
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call", "params":{"name":"runs_forms_list","arguments":{}}});
    let (_, _, listed) =
        common::request_bearer(&f.public, "POST", "/api/v1/mcp", Some(token), Some(request)).await;
    assert!(!listed.to_string().contains(wait["wait_id"].as_str().unwrap()));
    let row = sqlx::query("select w.status as wait_status,r.status as run_status from run_form_wait w join run r on r.id=w.run_id where w.id=$1")
        .bind(wait["wait_id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(row.get::<String, _>("wait_status"), "waiting");
    assert_eq!(row.get::<String, _>("run_status"), "running");
    let (status, _) = f.submit(&wait, Uuid::new_v4(), json!({"token":"private"})).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn worker_form_fetch_stops_after_frozen_descendant_authority_changes() {
    for revoke in [false, true] {
        let (public, pool) = common::router_and_pool().await;
        let f = Fixture::with_authority(
            None,
            public,
            pool,
            true,
            None,
            None,
            (None, Some(&["runs.start", "access.manage", "sources.manage"]), true),
        )
        .await;
        let wait = f.open().await;
        let (status, _) = f.submit(&wait, Uuid::new_v4(), json!({"token":"private"})).await;
        assert_eq!(status, StatusCode::OK);
        let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().unwrap());
        let (status, first) = f.worker("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["status"], "submitted");
        let token_id = f.origin_token.as_ref().unwrap().1;
        if revoke {
            sqlx::query("update api_token set revoked_at=now() where id=$1")
                .bind(token_id)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            sqlx::query("update api_token set permissions=array['runs.start'] where id=$1")
                .bind(token_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        let (status, next) = f.worker("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{next}");
        assert_eq!(next["status"], "cleared");
        assert_eq!(next["outcome"], "authorization_denied");
        assert!(next["values"].is_null());
        let status: String = sqlx::query_scalar("select status from run where id=$1")
            .bind(f.run)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(status, "failed");
    }
}

#[tokio::test]
async fn mcp_pending_form_pages_advance_past_unauthorized_owned_waits() {
    let first = Fixture::new(None).await;
    let restricted = Fixture::with_authority(
        None,
        first.public.clone(),
        first.pool.clone(),
        false,
        None,
        Some("keycloak.reset_otp"),
        (Some((first.cookie.clone(), first.owner)), None, false),
    )
    .await;
    let hidden = restricted.open().await;
    let visible = first.open().await;
    let foreign = Fixture::new(None).await;
    let foreign_wait = foreign.open().await;
    let (_, issued) = common::request(
        &first.public,
        "POST",
        "/api/tokens",
        Some(&first.cookie),
        Some(json!({"name":common::unique_suffix(),"permissions":["runs.start"]})),
    )
    .await;
    let token = issued["token"].as_str().unwrap();
    let page = |offset| {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"runs_forms_list","arguments":{"limit":1,"offset":offset}}})
    };
    let (_, _, one) =
        common::request_bearer(&first.public, "POST", "/api/v1/mcp", Some(token), Some(page(0)))
            .await;
    assert_eq!(one["result"]["structuredContent"]["items"], json!([]));
    assert_eq!(one["result"]["structuredContent"]["next_offset"], 1);
    assert!(!one.to_string().contains(hidden["wait_id"].as_str().unwrap()));
    let (_, _, two) =
        common::request_bearer(&first.public, "POST", "/api/v1/mcp", Some(token), Some(page(1)))
            .await;
    assert_eq!(two["result"]["structuredContent"]["items"][0]["wait_id"], visible["wait_id"]);
    assert!(two["result"]["structuredContent"]["next_offset"].is_null());
    assert!(!two.to_string().contains(foreign_wait["wait_id"].as_str().unwrap()));
}

#[tokio::test]
async fn form_submission_respects_narrowed_origin_token() {
    let (public, pool) = common::router_and_pool().await;
    let f = Fixture::with_authority(
        None,
        public,
        pool,
        false,
        None,
        Some("keycloak.reset_otp"),
        (None, Some(&["runs.start", "access.manage", "sources.manage"]), false),
    )
    .await;
    let wait = f.open().await;
    let token_id = f.origin_token.as_ref().unwrap().1;
    sqlx::query("update api_token set permissions=array['runs.start'] where id=$1")
        .bind(token_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) = f.submit(&wait, Uuid::new_v4(), json!({"token":"private"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mcp_pending_forms_submit_replay_and_origin_revocation() {
    let (public, pool) = common::router_and_pool().await;
    let f = Fixture::with_authority(
        None,
        public,
        pool,
        false,
        None,
        None,
        (None, Some(&["runs.start"]), false),
    )
    .await;
    let wait = f.open().await;
    let (token, token_id) = f.origin_token.as_ref().unwrap();
    let call = |name: &str, arguments: Value| {
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
    };
    let (_, _, listed) = common::request_bearer(
        &f.public,
        "POST",
        "/api/v1/mcp",
        Some(token.as_str()),
        Some(call("runs_forms_list", json!({}))),
    )
    .await;
    assert!(
        listed["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["wait_id"] == wait["wait_id"])
    );
    let id = Uuid::new_v4();
    let args = json!({"run_id":f.run,"wait_id":wait["wait_id"],"revision":1,
        "submission_id":id,"values":{"token":"form-private-canary"}});
    let (_, _, submitted) = common::request_bearer(
        &f.public,
        "POST",
        "/api/v1/mcp",
        Some(token.as_str()),
        Some(call("runs_form_submit", args.clone())),
    )
    .await;
    assert_eq!(submitted["result"]["structuredContent"]["status"], "submitted", "{submitted}");
    assert!(!submitted.to_string().contains("form-private-canary"));
    assert!(!submitted.to_string().contains("secret://"));
    let (_, _, replay) = common::request_bearer(
        &f.public,
        "POST",
        "/api/v1/mcp",
        Some(token.as_str()),
        Some(call("runs_form_submit", args.clone())),
    )
    .await;
    assert_eq!(replay["result"]["structuredContent"]["status"], "submitted");
    sqlx::query("update api_token set revoked_at=now() where id=$1")
        .bind(token_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) = f.submit(&wait, id, json!({"token":"form-private-canary"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mcp_form_rejects_wrong_run_and_invalid_payload_without_echoing_values() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let (_, issued) = common::request(
        &f.public,
        "POST",
        "/api/tokens",
        Some(&f.cookie),
        Some(json!({"name":common::unique_suffix(),"permissions":["runs.start"]})),
    )
    .await;
    let token = issued["token"].as_str().unwrap();
    for arguments in [
        json!({"run_id":Uuid::new_v4(),"wait_id":wait["wait_id"],"revision":1,
            "submission_id":Uuid::new_v4(),"values":{"token":"wrong-owner-canary"}}),
        json!({"run_id":f.run,"wait_id":wait["wait_id"],"revision":"invalid-secret-canary",
            "submission_id":Uuid::new_v4(),"values":{}}),
    ] {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"runs_form_submit","arguments":arguments}});
        let (_, _, response) =
            common::request_bearer(&f.public, "POST", "/api/v1/mcp", Some(token), Some(request))
                .await;
        assert!(response.get("error").is_some(), "{response}");
        assert!(!response.to_string().contains("canary"));
    }
    let other_cookie = common::authenticated_cookie(&f.public, &f.pool, "urm-admin").await;
    let (_, other) = common::request(
        &f.public,
        "POST",
        "/api/tokens",
        Some(&other_cookie),
        Some(json!({"name":common::unique_suffix(),"permissions":["runs.start"]})),
    )
    .await;
    let other_token = other["token"].as_str().unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call", "params":{
        "name":"runs_form_submit","arguments":{"run_id":f.run,"wait_id":wait["wait_id"],
        "revision":1,"submission_id":Uuid::new_v4(),"values":{"token":"private"}}}});
    let (_, _, denied) =
        common::request_bearer(&f.public, "POST", "/api/v1/mcp", Some(other_token), Some(request))
            .await;
    assert_eq!(denied["error"]["data"]["status"], 403);
}

#[tokio::test]
async fn scoped_mcp_form_read_does_not_fail_the_owners_process() {
    let (public, pool) = common::router_and_pool().await;
    let f =
        Fixture::with_definition(None, public, pool, false, None, Some("keycloak.reset_otp")).await;
    let wait = f.open().await;
    let (status, issued) = common::request(
        &f.public,
        "POST",
        "/api/tokens",
        Some(&f.cookie),
        Some(json!({"name": common::unique_suffix(), "permissions": ["runs.start"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let token = issued["token"].as_str().expect("issued credential");
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "runs_form_get", "arguments": {"run_id": f.run, "wait_id": wait["wait_id"]}
    }});
    let (_, _, denied) =
        common::request_bearer(&f.public, "POST", "/api/v1/mcp", Some(token), Some(call)).await;
    assert_eq!(denied["error"]["data"]["status"], 403, "{denied}");
    let row = sqlx::query("select w.status as wait_status, r.status as run_status from run_form_wait w join run r on r.id=w.run_id where w.id=$1::uuid")
        .bind(wait["wait_id"].as_str().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(row.get::<String, _>("wait_status"), "waiting");
    assert_eq!(row.get::<String, _>("run_status"), "running");
    let (status, body) =
        common::request(&f.public, "GET", &f.path(&wait), Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn late_person_submission_checks_current_registry_and_permission_before_writing() {
    check_late_registry_submission(&["person"]).await;
}

#[tokio::test]
async fn late_account_group_submission_checks_registry_and_permission() {
    check_late_registry_submission(&["account", "group"]).await;
}

async fn check_late_registry_submission(kinds: &[&str]) {
    for &kind in kinds {
        let (public, pool) = common::router_and_pool().await;
        let schema = json!({"type":"object","title":"Person form","additionalProperties":false,
        "properties":{"person":{"type":"string","title":"Person","format":format!("urm-{kind}-id")}},
        "required":["person"]});
        let f =
            Fixture::with_definition(None, public, pool, false, Some((schema, json!([]))), None)
                .await;
        let source = common::insert_source_with_config(
            &f.pool,
            &format!("late-person-{}", common::unique_suffix()),
            json!({}),
        )
        .await;
        let query = match kind {
            "person" => {
                "insert into person (primary_source_id,display_name) values ($1,'Person') returning id"
            }
            "account" => {
                "insert into account (source_id,external_id) values ($1,'account') returning id"
            }
            _ => {
                "insert into directory_group (source_id,external_id) values ($1,'group') returning id"
            }
        };
        let person: Uuid = sqlx::query_scalar(query).bind(source).fetch_one(&f.pool).await.unwrap();
        let wait = f.open().await;
        let missing = Uuid::new_v4();
        let (status, _) =
            f.submit(&wait, Uuid::new_v4(), json!({"person":missing.to_string()})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let role = format!("late-person-no-read-{}", common::unique_suffix());
        sqlx::query("insert into role(name) values($1)")
            .bind(&role)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.start'")
        .bind(&role).execute(&f.pool).await.unwrap();
        sqlx::query("update group_role_mapping set role_id=(select id from role where name=$2) where group_name=$1")
        .bind(format!("test-live-{}", f.owner)).bind(&role).execute(&f.pool).await.unwrap();
        let (status, _) =
            f.submit(&wait, Uuid::new_v4(), json!({"person":person.to_string()})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let row =
            sqlx::query("select status,values,submission_id from run_form_wait where id=$1::uuid")
                .bind(wait["wait_id"].as_str().unwrap())
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(row.get::<String, _>("status"), "waiting");
        assert!(row.get::<Option<Value>, _>("values").is_none());
        assert!(row.get::<Option<Uuid>, _>("submission_id").is_none());
    }
}

#[tokio::test]
async fn keycloak_confirmation_stops_when_only_access_manage_is_revoked() {
    for public_submission in [true, false] {
        let (public, pool) = common::router_and_pool().await;
        let f =
            Fixture::with_definition(None, public, pool, false, None, Some("keycloak.reset_otp"))
                .await;
        let wait = f.open().await;
        let role = format!("keycloak-confirm-{}", common::unique_suffix());
        sqlx::query("insert into role(name) values($1)")
            .bind(&role)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.start'")
            .bind(&role).execute(&f.pool).await.unwrap();
        sqlx::query("update group_role_mapping set role_id=(select id from role where name=$2) where group_name=$1")
            .bind(format!("test-live-{}",f.owner)).bind(&role).execute(&f.pool).await.unwrap();
        if public_submission {
            assert_eq!(
                f.submit(&wait, Uuid::new_v4(), json!({"token":"confirmation"})).await.0,
                StatusCode::FORBIDDEN,
            );
        } else {
            let (status, denied) = f
                .worker(
                    "GET",
                    &format!("/internal/run-forms/{}", wait["wait_id"].as_str().unwrap()),
                    Value::Null,
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(denied["outcome"], "authorization_denied");
        }
        let status: String = sqlx::query_scalar("select status from run where id=$1")
            .bind(f.run)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(status, "failed");
    }
}

#[tokio::test]
async fn initial_proposal_is_nonsecret_immutable_and_retries_read_back_owner_state() {
    let f = Fixture::new(None).await;
    let path = format!("/internal/runs/{}/forms/open", f.temporal);
    for values in [
        json!({"token":"must-not-store"}),
        json!({"enabled":"false"}),
        json!({"email":"secret://00000000-0000-0000-0000-000000000000"}),
    ] {
        assert_eq!(
            f.worker("POST", &path, json!({"step_id":f.step,"attempt":1,"initial_values":values}))
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
    let (status,first)=f.worker("POST",&path,json!({"step_id":f.step,"attempt":1,"initial_values":{"count":0,"enabled":false,"groups":[]}})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["initial_values"], json!({"count":0,"enabled":false,"groups":[]}));
    let (status, retry) = f
        .worker("POST", &path, json!({"step_id":f.step,"attempt":1,"initial_values":{"count":9}}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retry["initial_values"], first["initial_values"]);
    assert!(
        sqlx::query("update run_form_wait set initial_values='{}' where id=$1")
            .bind(first["wait_id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .execute(&f.pool)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rejection_is_atomic_retry_stable_and_advances_to_a_fresh_wait() {
    let f = Fixture::configured(Some("1h"), true).await;
    let wait = f.open().await;
    assert_eq!(wait["journal"], json!({"next_seq":1,"next_invocation":1,"artifact_bytes":0}));
    let (status,_) = f.worker("POST",&format!("/internal/journal/steps/{}/logs",wait["step_id"].as_str().unwrap()),
        json!({"attempt":1,"lines":[{"seq":1,"level":"info","message":"form check availability","at":"2026-10-11T00:00:00Z"}]})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, readback) = f
        .worker(
            "GET",
            &format!("/internal/run-forms/{}", wait["wait_id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(readback["journal"]["next_seq"], 2);
    let (status, submitted) = f
        .submit(
            &wait,
            Uuid::new_v4(),
            json!({"email":"occupied@example.test","token":"synthetic-secret"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let path = format!("/internal/run-forms/{}/complete", wait["wait_id"].as_str().unwrap());
    let decision = json!({"revision":submitted["revision"],"checks":[{"check_id":"availability","valid":false,"issues":[{"field":"email","reason_code":"occupied"}]}]});
    let (first, second) = tokio::join!(
        f.worker("POST", &path, decision.clone()),
        f.worker("POST", &path, decision.clone())
    );
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(second.0, StatusCode::OK, "{}", second.1);
    assert_eq!(first.1["successor_id"], second.1["successor_id"]);
    let successor = first.1["successor_id"].as_str().expect("recorded successor");
    assert_ne!(json!(successor), wait["wait_id"]);
    let (status, fresh) =
        f.worker("GET", &format!("/internal/run-forms/{successor}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["attempt"], 2);
    assert_eq!(fresh["journal"], json!({"next_seq":1,"next_invocation":1,"artifact_bytes":0}));
    assert_eq!(fresh["deadline_at"], wait["deadline_at"]);
    assert_eq!(fresh["initial_values"], json!({"email":"occupied@example.test","count":7}));
    let mut contradictory = decision;
    contradictory["checks"][0]["valid"] = json!(true);
    contradictory["checks"][0]["issues"] = json!([]);
    assert_eq!(f.worker("POST", &path, contradictory.clone()).await.0, StatusCode::CONFLICT);
    let (status, next) = f
        .submit(
            &fresh,
            Uuid::new_v4(),
            json!({"email":"corrected@example.test","token":"replacement-secret"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    contradictory["revision"] = next["revision"].clone();
    let (status, completed) =
        f.worker("POST", &format!("/internal/run-forms/{successor}/complete"), contradictory).await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["outcome"], "completed");
    let outputs: Option<Value> =
        sqlx::query_scalar("select outputs from run_step_attempt where step_id=$1 and attempt=1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(outputs.is_none());
}

#[tokio::test]
async fn multiple_checks_keep_full_decision_but_bound_public_correction_diagnostics() {
    let mut schema = json!({"type":"object","title":"Aggregate","additionalProperties":false,"properties":{"token":{"type":"string","title":"Token","writeOnly":true}},"required":["token"]});
    let mut answers = json!({"token":"aggregate-canary"});
    for index in 0..34 {
        let name = format!("field{index}");
        schema["properties"][&name] = json!({"type":"string","title":name});
        answers[&name] = json!("candidate");
    }
    let checks = json!([
        {"id":"first","action":"fixture.available","inputs":{"email":"{{ answer.field0 }}"}},
        {"id":"second","action":"fixture.available","inputs":{"email":"{{ answer.field17 }}"}}
    ]);
    let (public, pool) = common::router_and_pool().await;
    let f = Fixture::with_definition(None, public, pool, true, Some((schema, checks)), None).await;
    let wait = f.open().await;
    let (status, submitted) = f.submit(&wait, Uuid::new_v4(), answers).await;
    assert_eq!(status, StatusCode::OK);
    let decisions: Vec<Value> = ["first", "second"]
        .iter()
        .enumerate()
        .map(|(check, id)| {
            let issues: Vec<Value> = (check * 17..(check + 1) * 17)
                .map(|index| json!({"field":format!("field{index}"),"reason_code":"occupied"}))
                .collect();
            json!({"check_id":id,"valid":false,"issues":issues})
        })
        .collect();
    let decision = json!({"revision":submitted["revision"],"checks":decisions});
    let path = format!("/internal/run-forms/{}/complete", wait["wait_id"].as_str().unwrap());
    let (status, rejected) = f.worker("POST", &path, decision.clone()).await;
    assert_eq!(status, StatusCode::OK, "aggregate must produce a usable correction");
    assert_eq!(rejected["outcome"], "rejected");
    let successor = rejected["successor_id"].as_str().unwrap();
    let (status, fresh) =
        f.worker("GET", &format!("/internal/run-forms/{successor}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["diagnostics"].as_array().unwrap().len(), 32);
    assert_eq!(fresh["diagnostics"][31]["field"], "field31");
    let stored: Value = sqlx::query_scalar("select decision from run_form_wait where id=$1")
        .bind(wait["wait_id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(stored, decision);
    let (status, retried) = f.worker("POST", &path, stored).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retried["successor_id"], rejected["successor_id"]);
    // Once the displayed fields are corrected, all checks still run. The two
    // previously hidden fields must remain invalid rather than be accepted.
    let mut corrected = fresh["initial_values"].clone();
    corrected["token"] = json!("aggregate-canary");
    let (status, submitted) = f.submit(&fresh, Uuid::new_v4(), corrected).await;
    assert_eq!(status, StatusCode::OK);
    let residual = json!({"revision":submitted["revision"],"checks":[{"check_id":"first","valid":true,"issues":[]},{"check_id":"second","valid":false,"issues":[{"field":"field32","reason_code":"occupied"},{"field":"field33","reason_code":"occupied"}]}]});
    let (status, rejected) =
        f.worker("POST", &format!("/internal/run-forms/{successor}/complete"), residual).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rejected["outcome"], "rejected");
}

#[tokio::test]
async fn pinned_form_attempt_limits_are_explicit_nullable_and_retry_stable() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let (status, detail) =
        common::request(&f.public, "GET", &format!("/api/runs/{}", f.run), Some(&f.cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert!(detail["steps"][0]["max_attempts"].is_null());
    assert!(detail["steps"][0]["attempts"][0]["max_attempts"].is_null());
    let input = json!({"node_id":"answer","phase":"execution","name":"Answer","attempt":1,
        "max_attempts":null,"started_at":"2026-01-01T00:00:00Z"});
    let path = format!("/internal/runs/{}/journal/open", f.temporal);
    let (status, replay) = f.worker("POST", &path, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["step_id"], wait["step_id"]);
    let mut changed = input.clone();
    changed["max_attempts"] = json!(1);
    assert_eq!(f.worker("POST", &path, changed).await.0, StatusCode::CONFLICT);
    let mut compensation = input.clone();
    compensation["phase"] = json!("compensation");
    assert_eq!(f.worker("POST", &path, compensation).await.0, StatusCode::BAD_REQUEST);
    let mut unknown = input;
    unknown["node_id"] = json!("not-the-form");
    assert_eq!(f.worker("POST", &path, unknown.clone()).await.0, StatusCode::BAD_REQUEST);
    unknown["max_attempts"] = json!(1);
    assert_eq!(f.worker("POST", &path, unknown).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let forged_successor = json!({"node_id":"answer","phase":"execution","name":"Answer",
        "attempt":2,"max_attempts":null,"started_at":"2026-01-01T00:00:01Z"});
    assert_eq!(f.worker("POST", &path, forged_successor).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn run_detail_discovers_only_the_actual_latest_attempt_wait() {
    let f = Fixture::new(None).await;
    let path = format!("/api/runs/{}", f.run);
    let (status, before) = common::request(&f.public, "GET", &path, Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(before["steps"][0]["form_wait_id"].is_null());
    let wait = f.open().await;
    let (_, after) = common::request(&f.public, "GET", &path, Some(&f.cookie), None).await;
    assert_eq!(after["steps"][0]["id"], json!(f.step));
    assert_eq!(after["steps"][0]["form_wait_id"], wait["wait_id"]);
    assert!(after["steps"][0].get("schema").is_none());
    assert!(after["steps"][0].get("values").is_none());
    // Discovery requires runs.read, not the separate initiator answer capability.
    let reader = common::authenticated_cookie(&f.public, &f.pool, "urm-readonly").await;
    let (status, visible) = common::request(&f.public, "GET", &path, Some(&reader), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(visible["steps"][0]["form_wait_id"], wait["wait_id"]);
    common::assert_forbidden(&f.public, &reader, "GET", &f.path(&wait)).await;
    // The UUID is not attached by display name or node id to another run.
    let other = Fixture::new(None).await;
    let (_, other_detail) = common::request(
        &other.public,
        "GET",
        &format!("/api/runs/{}", other.run),
        Some(&other.cookie),
        None,
    )
    .await;
    assert!(other_detail["steps"][0]["form_wait_id"].is_null());
    sqlx::query("insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,open_fingerprint) select step_id,2,2,'running',now(),open_fingerprint from run_step_attempt where step_id=$1 and attempt=1")
        .bind(f.step).execute(&f.pool).await.expect("later recorded attempt");
    let (_, latest) = common::request(&f.public, "GET", &path, Some(&f.cookie), None).await;
    assert_eq!(latest["steps"][0]["attempt"], 2);
    assert!(latest["steps"][0]["form_wait_id"].is_null());
}

#[tokio::test]
async fn run_events_emit_wait_discovery_without_a_step_status_change() {
    let f = Fixture::new(None).await;
    let response = f
        .public
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/runs/{}/events", f.run))
                .header(COOKIE, &f.cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let initial = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let frame = body.frame().await.expect("initial frame").expect("body");
            if let Some(data) = frame.data_ref() {
                let text = String::from_utf8_lossy(data);
                if text.contains("event: step") {
                    break text.into_owned();
                }
            }
        }
    })
    .await
    .expect("initial step deadline");
    assert!(initial.contains("\"form_wait_id\":null"));
    let wait = f.open().await;
    let updated = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let frame = body.frame().await.expect("update frame").expect("body");
            if let Some(data) = frame.data_ref() {
                let text = String::from_utf8_lossy(data);
                if text.contains("event: step") {
                    break text.into_owned();
                }
            }
        }
    })
    .await
    .expect("discovery update deadline");
    assert!(updated.contains(wait["wait_id"].as_str().expect("UUID")));
    assert!(!updated.contains("\"schema\""));
    assert!(!updated.contains("\"values\""));
}

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    cookie: String,
    owner: Uuid,
    run: Uuid,
    temporal: String,
    workflow: String,
    step: Uuid,
    origin_token: Option<(String, Uuid)>,
}

#[tokio::test]
async fn cleaned_run_keeps_wait_identity_but_not_answer_access() {
    let f = Fixture::configured(None, true).await;
    let wait = f.open().await;
    assert_eq!(
        f.submit(
            &wait,
            Uuid::new_v4(),
            json!({"email":"pending@example.test","token":"cleanup-canary"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let role = format!("form-cleaner-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values ($1)")
        .bind(&role)
        .execute(&f.pool)
        .await
        .expect("cleanup role");
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.data.cleanup'")
        .bind(&role).execute(&f.pool).await.expect("explicit cleanup permission");
    let cleaner = common::authenticated_cookie(&f.public, &f.pool, &role).await;
    sqlx::query("update run set status='canceled',finished_at=now() where id=$1")
        .bind(f.run)
        .execute(&f.pool)
        .await
        .expect("terminal run");
    sqlx::query("update template_run_request q set status='canceled' from run r where r.id=$1 and q.id=r.template_run_request_id")
        .bind(f.run).execute(&f.pool).await.expect("secret-free terminal request");
    let (status, cleared) =
        common::request(&f.public, "GET", &f.path(&wait), Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["status"], "cleared");
    let (status, _) = common::request(
        &f.public,
        "DELETE",
        &format!("/api/runs/{}/data", f.run),
        Some(&cleaner),
        Some(json!({"confirm_run_id":f.run})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let ack = format!("/internal/run-forms/{}/ack", wait["wait_id"].as_str().unwrap());
    let (status, _) = f.worker("POST", &ack, json!({"revision":cleared["revision"]})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = common::request(
        &f.public,
        "DELETE",
        &format!("/api/runs/{}/data", f.run),
        Some(&cleaner),
        Some(json!({"confirm_run_id":f.run})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, detail) =
        common::request(&f.public, "GET", &format!("/api/runs/{}", f.run), Some(&f.cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["steps"][0]["form_wait_id"], wait["wait_id"]);
    assert!(detail["run"]["payload_cleaned_at"].is_string());
    let (status, _) =
        common::request(&f.public, "GET", &f.path(&wait), Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::GONE);
    let path = format!("/internal/run-forms/{}/complete", wait["wait_id"].as_str().unwrap());
    let decision = json!({"revision":2,"checks":[{"check_id":"availability","valid":false,"issues":[{"field":"email","reason_code":"occupied"}]}]});
    assert_eq!(f.worker("POST", &path, decision).await.0, StatusCode::GONE);
    let waits: i64 = sqlx::query_scalar("select count(*) from run_form_wait where step_id=$1")
        .bind(f.step)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(waits, 1);
}

impl Fixture {
    async fn new(timeout: Option<&str>) -> Self {
        Self::configured(timeout, false).await
    }
    async fn configured(timeout: Option<&str>, checks: bool) -> Self {
        let (public, pool) = common::router_and_pool().await;
        Self::with_checks(timeout, public, pool, checks).await
    }
    async fn isolated(timeout: Option<&str>) -> Self {
        let url = common::database_url();
        let admin = PgPool::connect(&url).await.expect("private test database connection");
        let database = format!("form_delivery_{}", Uuid::new_v4().simple());
        // Identifier consists only of a fixed prefix and API-generated UUID hex.
        sqlx::query(sqlx::AssertSqlSafe(format!("create database {database}")))
            .execute(&admin)
            .await
            .expect("isolated database");
        admin.close().await;
        let options: PgConnectOptions = url.parse().expect("database options");
        let isolated_url = options.database(&database).to_url_lossy();
        let pool = urm_api::connect(isolated_url.as_str()).await.expect("isolated migrations");
        let public = common::router_with_keyring(pool.clone(), common::test_keyring());
        Self::with_router(timeout, public, pool).await
    }
    async fn with_router(timeout: Option<&str>, public: Router, pool: PgPool) -> Self {
        Self::with_checks(timeout, public, pool, false).await
    }
    async fn with_checks(
        timeout: Option<&str>,
        public: Router,
        pool: PgPool,
        checks: bool,
    ) -> Self {
        Self::with_definition(timeout, public, pool, checks, None, None).await
    }
    async fn with_definition(
        timeout: Option<&str>,
        public: Router,
        pool: PgPool,
        checks: bool,
        definition: Option<(Value, Value)>,
        following_action: Option<&str>,
    ) -> Self {
        Self::with_authority(
            timeout,
            public,
            pool,
            checks,
            definition,
            following_action,
            (None, None, false),
        )
        .await
    }
    async fn with_authority(
        timeout: Option<&str>,
        public: Router,
        pool: PgPool,
        checks: bool,
        definition: Option<(Value, Value)>,
        following_action: Option<&str>,
        authority: (Option<(String, Uuid)>, Option<&[&str]>, bool),
    ) -> Self {
        let (identity, token_permissions, frozen_descendant) = authority;
        let (cookie, owner) = match identity {
            Some(identity) => identity,
            None => common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await,
        };
        let origin_token = if let Some(permissions) = token_permissions {
            let (status, issued) = common::request(
                &public,
                "POST",
                "/api/tokens",
                Some(&cookie),
                Some(json!({"name":common::unique_suffix(),"permissions":permissions})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            Some((
                issued["token"].as_str().unwrap().to_owned(),
                issued["id"].as_str().unwrap().parse().unwrap(),
            ))
        } else {
            None
        };
        let temporal = format!("form-{}", common::unique_suffix());
        let mut schema = json!({"type":"object","title":"Late form","additionalProperties":false,
            "properties":{"email":{"type":"string","title":"Email"},"count":{"type":"integer","title":"Count","default":7},
                "enabled":{"type":"boolean","title":"Enabled"},
                "groups":{"type":"array","title":"Groups","uniqueItems":true,"maxItems":2,
                    "items":{"type":"string","enum":["a","b"],"x-urm-enum-labels":["Alpha","Beta"]}},
                "token":{"type":"string","title":"Token","writeOnly":true}},"required":["token"]});
        let check_declarations = if let Some((custom_schema, custom_checks)) = definition {
            schema = custom_schema;
            custom_checks
        } else {
            json!([{"id":"availability","action":"fixture.available","inputs":{"email":"{{ answer.email }}"}}])
        };
        let mut node =
            json!({"id":"answer","type":"form","form":{"kind":"inline","schema":schema}});
        if let Some(timeout) = timeout {
            node["timeout"] = json!(timeout);
        }
        if checks {
            node["checks"] = check_declarations;
        }
        let mut nodes = vec![node];
        if let Some(action) = following_action {
            nodes.push(
                json!({"id":"after-confirmation","type":"action","action":action,"inputs":{}}),
            );
        }
        if frozen_descendant {
            nodes.push(json!({"id":"child","type":"subflow","template":"child","inputs":{}}));
        }
        let name = format!("late-form-test-{}", common::unique_suffix());
        let body = json!({"nodes":nodes});
        let mut manifest = json!({"state":"pinned","actions":[],
            "launch_form":common::empty_launch_form()["schema"],"launch_form_origin":{"kind":"inline"},
            "late_forms":{"answer":schema},"late_form_origins":{"answer":{"kind":"inline"}},"subflows":{}});
        if frozen_descendant {
            manifest["subflows"]["child"] = json!({"body":{"nodes":[{"id":"grandchild","type":"subflow"}]},
            "execution_manifest":{"subflows":{"grandchild":{
                "body":{"nodes":[{"type":"action","action":"keycloak.reset_otp"}]},
                "execution_manifest":{"subflows":{}}
            }}}});
        }
        let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,$2,1,true,$3) returning id")
            .bind(&name).bind(&body).bind(&manifest).fetch_one(&pool).await.expect("template fixture");
        let request:Uuid=sqlx::query_scalar("insert into template_run_request \
            (template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,authority_token_id,authority_permission_ceiling) \
            values ($1,$2,1,$3,$4,$5,'started',$6,$7,$8) returning id")
            .bind(template).bind(&name).bind(owner).bind(body).bind(manifest)
            .bind(&temporal).bind(origin_token.as_ref().map(|(_, id)| *id))
            .bind(token_permissions.map(|permissions| permissions.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>()))
            .fetch_one(&pool).await.expect("request fixture");
        let workflow = format!("template-run-{request}");
        let run:Uuid=sqlx::query_scalar("insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) \
            values ($1,$2,'urm.run-template','running',now(),$3,$4,1) returning id")
            .bind(&workflow).bind(&temporal).bind(request).bind(&name).fetch_one(&pool).await.expect("run fixture");
        let internal = common::internal_router(pool.clone(), TOKEN);
        let (status,opened)=common::request_with_bearer_and_body(&internal,"POST",
            &format!("/internal/runs/{temporal}/journal/open"),Some(TOKEN),
            json!({"node_id":"answer","phase":"execution","name":"Answer","attempt":1,"max_attempts":null,"started_at":"2026-01-01T00:00:00Z"})).await;
        assert_eq!(status, StatusCode::OK);
        let step = opened["step_id"].as_str().expect("step UUID").parse().expect("UUID");
        Self { pool, public, internal, cookie, owner, run, temporal, workflow, step, origin_token }
    }
    async fn open(&self) -> Value {
        let (status, body) = self
            .worker(
                "POST",
                &format!("/internal/runs/{}/forms/open", self.temporal),
                json!({"step_id":self.step,"attempt":1}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "opening status");
        body
    }
    async fn worker(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, method, path, Some(TOKEN), body).await
    }
    fn path(&self, wait: &Value) -> String {
        format!("/api/runs/{}/forms/{}", self.run, wait["wait_id"].as_str().expect("wait UUID"))
    }
    fn hint(&self, wait: &Value, status: &str, revision: i64, delivery_revision: i64) -> Value {
        json!({"wait_id":wait["wait_id"],"status":status,"revision":revision,
            "delivery_revision":delivery_revision,"temporal_workflow_id":self.workflow,
            "temporal_run_id":self.temporal})
    }
    async fn submit(&self, wait: &Value, id: Uuid, values: Value) -> (StatusCode, Value) {
        common::request(
            &self.public,
            "POST",
            &self.path(wait),
            Some(&self.cookie),
            Some(json!({"revision":1,"submission_id":id,"values":values})),
        )
        .await
    }
    async fn seed_delivery_batch(&self, wait: &Value, count: i32, acknowledged: bool) {
        // Clone typed canonical journal ownership, not independent login fixtures.
        sqlx::query("with steps as (insert into run_step (run_id,node_id,phase,name) \
            select $1,'delivery-'||n,'execution','Delivery' from generate_series(1,$4) n returning id), \
            attempts as (insert into run_step_attempt (step_id,attempt,max_attempts,status,started_at,open_fingerprint) \
            select s.id,1,1,'running',now(),a.open_fingerprint from steps s \
            cross join run_step_attempt a where a.step_id=$3 and a.attempt=1 returning step_id,attempt) \
            insert into run_form_wait (run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema) \
            select w.run_id,a.step_id,a.attempt,w.template_run_request_id,w.requested_by_principal_id,w.schema \
            from attempts a cross join run_form_wait w where w.id=$2")
            .bind(self.run)
            .bind(wait["wait_id"].as_str().expect("wait UUID").parse::<Uuid>().expect("UUID"))
            .bind(self.step)
            .bind(count)
            .execute(&self.pool).await.expect("canonical delivery batch");
        if acknowledged {
            sqlx::query("update run_form_wait set delivery_revision=revision")
                .execute(&self.pool)
                .await
                .expect("seed fully delivered waiting revisions");
        }
    }
    async fn expire_lease(&self, wait: &Value) {
        sqlx::query("update run_form_wait set next_delivery_at=statement_timestamp()-interval '1 second' where id=$1")
            .bind(wait["wait_id"].as_str().expect("wait UUID").parse::<Uuid>().expect("UUID"))
            .execute(&self.pool).await.expect("expire only the delivery lease");
    }
    async fn acknowledged_wait(&self) -> Value {
        let wait = self.open().await;
        assert_eq!(wait["deadline_at"], Value::Null);
        assert_eq!(
            self.worker("GET", "/internal/run-forms/due", Value::Null).await.1,
            json!([self.hint(&wait, "waiting", 1, 0)])
        );
        let path = format!("/internal/run-forms/{}/ack", wait["wait_id"].as_str().expect("id"));
        assert_eq!(
            self.worker("POST", &path, json!({"revision":1})).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(self.worker("GET", "/internal/run-forms/due", Value::Null).await.1, json!([]));
        self.expire_lease(&wait).await;
        wait
    }
}

#[tokio::test]
async fn late_form_lists_preserve_order_and_reject_reference_injection() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    for groups in [
        json!(["a", "a"]),
        json!(["c"]),
        json!([false]),
        json!([["a"]]),
        json!([format!("prefix {}synthetic-list-canary", "secret://")]),
    ] {
        let (status, _) =
            f.submit(&wait, Uuid::new_v4(), json!({"groups":groups,"token":"synthetic"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, submitted) = f
        .submit(
            &wait,
            Uuid::new_v4(),
            json!({"groups":["b","a"],"count":0,"enabled":false,"token":"synthetic"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(submitted["values"]["groups"], json!(["b", "a"]));
    let (status, fetched) = f
        .worker(
            "GET",
            &format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id")),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["values"]["groups"], json!(["b", "a"]));
    assert_eq!(fetched["values"]["count"], json!(0));
    assert_eq!(fetched["values"]["enabled"], json!(false));
}

#[tokio::test]
async fn form_submission_preserves_zero_and_false_in_public_and_worker_values() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let (status, submitted) = f
        .submit(&wait, Uuid::new_v4(), json!({"count":0,"enabled":false,"token":"typed-input"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(submitted["values"], json!({"count":0,"enabled":false}));
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    let (status, fetched) = f.worker("GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["values"]["count"], json!(0));
    assert_eq!(fetched["values"]["enabled"], json!(false));
    let reference = fetched["values"]["token"].as_str().expect("sealed reference");
    let name = reference.strip_prefix("secret://").expect("API-minted reference");
    let ciphertext: Vec<u8> = sqlx::query_scalar("select ciphertext from secret where name=$1")
        .bind(name)
        .fetch_one(&f.pool)
        .await
        .expect("sealed unused secret");
    assert!(!ciphertext.windows(b"typed-input".len()).any(|bytes| bytes == b"typed-input"));
}

#[tokio::test]
async fn due_skips_locked_waits_and_does_not_acquire_parent_locks() {
    let f = Fixture::isolated(None).await;
    let wait = f.open().await;
    let id: Uuid = wait["wait_id"].as_str().expect("id").parse().expect("UUID");
    let mut tx = f.pool.begin().await.expect("lock transaction");
    sqlx::query("select id from run_form_wait where id=$1 for update")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .expect("held wait lock");
    let (status, hints) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.worker("GET", "/internal/run-forms/due", Value::Null),
    )
    .await
    .expect("skip locked is nonblocking");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hints, json!([]));
    tx.rollback().await.expect("release wait lock");
    let mut tx = f.pool.begin().await.expect("parent lock transaction");
    sqlx::query("select id from run where id=$1 for update")
        .bind(f.run)
        .fetch_one(&mut *tx)
        .await
        .expect("held parent lock");
    let (status, hints) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.worker("GET", "/internal/run-forms/due", Value::Null),
    )
    .await
    .expect("hint claims never lock parents");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hints, json!([f.hint(&wait, "waiting", 1, 0)]));
    tx.rollback().await.expect("release parent lock");
}

#[tokio::test]
async fn unacknowledged_delivery_failures_do_not_starve_younger_hints() {
    assert_delivery_rotation(false).await;
}

#[tokio::test]
async fn acknowledged_wait_monitors_do_not_starve_younger_waits() {
    assert_delivery_rotation(true).await;
}

async fn assert_delivery_rotation(acknowledged: bool) {
    let f = Fixture::isolated(None).await;
    let wait = f.open().await;
    f.seed_delivery_batch(&wait, 100, acknowledged).await;
    let (status, first) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let first = first.as_array().expect("hints");
    assert_eq!(first.len(), 100);
    // Move the whole logical clock: retry leases expire without changing their
    // ordering relative to the unclaimed younger hint. No timing-based wait.
    sqlx::query("update run_form_wait set next_delivery_at=next_delivery_at-interval '6 seconds'")
        .execute(&f.pool)
        .await
        .expect("advance lease eligibility without sleeping");
    let (status, second) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second.as_array().expect("hints").len(), 100);
    assert!(
        !first.contains(&second[0]),
        "the younger unclaimed wait must outrank expired leases of 100 older waits"
    );
    let (_, retry) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(retry.as_array().expect("retries").len(), 1, "claims are leased without ack");
    assert!(retry.as_array().expect("retries").iter().all(|hint| first.contains(hint)));
}

#[tokio::test]
async fn acknowledged_wait_without_deadline_rechecks_current_authorization() {
    let f = Fixture::isolated(None).await;
    let wait = f.acknowledged_wait().await;
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    for _ in 0..2 {
        assert_eq!(
            f.worker("GET", "/internal/run-forms/due", Value::Null).await.1,
            json!([f.hint(&wait, "waiting", 1, 1)]),
            "acknowledged waiting must still reach the authoritative rights check"
        );
        let (status, state) = f.worker("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(state["status"], "waiting");
        assert_eq!(state["revision"], 1);
        assert_eq!(state["delivery_revision"], 1);
        assert_eq!(state["outcome"], Value::Null);
        assert_eq!(state["values"], Value::Null);
        assert_eq!(f.worker("GET", "/internal/run-forms/due", Value::Null).await.1, json!([]));
        f.expire_lease(&wait).await;
    }
    let row = sqlx::query(
        "select r.status as run_status,q.status as request_status,a.status as attempt_status, \
        (select count(*) from run_step_attempt where step_id=$2) as attempts \
        from run r join template_run_request q on q.id=r.template_run_request_id \
        join run_step_attempt a on a.step_id=$2 and a.attempt=1 where r.id=$1",
    )
    .bind(f.run)
    .bind(f.step)
    .fetch_one(&f.pool)
    .await
    .expect("unchanged waiting execution");
    assert_eq!(row.get::<String, _>("run_status"), "running");
    assert_eq!(row.get::<String, _>("request_status"), "started");
    assert_eq!(row.get::<String, _>("attempt_status"), "running");
    assert_eq!(row.get::<i64, _>("attempts"), 1);
}

#[tokio::test]
async fn acknowledged_wait_queue_index_excludes_retained_terminal_waits() {
    let f = Fixture::isolated(None).await;
    let wait = f.acknowledged_wait().await;
    f.seed_delivery_batch(&wait, 5100, false).await;
    sqlx::query(
        "update run_form_wait set status='cleared',outcome='run_terminal', \
        revision=revision+1,delivery_revision=revision+1 where id not in \
        (select id from run_form_wait order by next_delivery_at,id limit 101)",
    )
    .execute(&f.pool)
    .await
    .expect("seed retained fully delivered terminal waits");
    sqlx::query(
        "update run_form_wait set delivery_revision=revision, \
        next_delivery_at=statement_timestamp()-interval '1 hour' where status='cleared'",
    )
    .execute(&f.pool)
    .await
    .expect("retained history older than active queue");
    sqlx::query("update run_form_wait set delivery_revision=revision where status='waiting'")
        .execute(&f.pool)
        .await
        .expect("all active waiting revisions already delivered");
    sqlx::query("vacuum analyze run_form_wait").execute(&f.pool).await.expect("queue statistics");
    let plan: Value = sqlx::query_scalar("explain (analyze,format json) \
        select id,next_delivery_at from run_form_wait where next_delivery_at<=statement_timestamp() \
        and (delivery_revision<revision or status='waiting') \
        order by next_delivery_at,id limit 100 for update skip locked")
        .fetch_one(&f.pool).await.expect("actual ordered monitoring queue plan");
    let scan = &plan[0]["Plan"]["Plans"][0]["Plans"][0];
    assert_eq!(scan["Node Type"], "Index Scan", "the queue must not sort retained history");
    assert_eq!(scan["Index Name"], "run_form_wait_delivery_idx");
    assert_eq!(scan["Actual Rows"].as_f64(), Some(100.0));
    assert_eq!(scan.get("Rows Removed by Filter").map_or(Some(0.0), Value::as_f64), Some(0.0));
    let (_, hints) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    let hints = hints.as_array().expect("bounded active monitoring batch");
    assert_eq!(hints.len(), 100);
    assert!(hints.contains(&f.hint(&wait, "waiting", 1, 1)));
    let retained: i64 = sqlx::query_scalar(
        "select count(*) from run_form_wait \
        where status='cleared' and delivery_revision=revision",
    )
    .fetch_one(&f.pool)
    .await
    .expect("retained terminal wait count");
    assert_eq!(retained, 5000);
}

#[tokio::test]
async fn acknowledged_wait_permission_loss_is_terminal_without_public_interaction() {
    let f = Fixture::isolated(None).await;
    let wait = f.acknowledged_wait().await;
    let group = format!("test-live-{}", f.owner);
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(&group)
        .execute(&f.pool)
        .await
        .expect("revoke waiting initiator");
    assert_eq!(
        f.worker("GET", "/internal/run-forms/due", Value::Null).await.1,
        json!([f.hint(&wait, "waiting", 1, 1)])
    );
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    let (status, denied) = f.worker("GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(denied["status"], "cleared");
    assert_eq!(denied["outcome"], "authorization_denied");
    assert_eq!(denied["values"], Value::Null);
    assert_eq!(denied["revision"], 2);
    let row = sqlx::query("select r.status as run_status,q.status as request_status,q.error,a.status as attempt_status, \
        (select count(*) from run_step_attempt where step_id=$2) as attempts \
        from run r join template_run_request q on q.id=r.template_run_request_id \
        join run_step_attempt a on a.step_id=$2 and a.attempt=1 where r.id=$1")
        .bind(f.run).bind(f.step).fetch_one(&f.pool).await.expect("background terminal outcomes");
    assert_eq!(row.get::<String, _>("run_status"), "failed");
    assert_eq!(row.get::<String, _>("request_status"), "failed");
    assert_eq!(row.get::<String, _>("attempt_status"), "failed");
    assert_eq!(row.get::<Option<String>, _>("error").as_deref(), Some("authorization_denied"));
    assert_eq!(row.get::<i64, _>("attempts"), 1);
    sqlx::query("insert into group_role_mapping (group_name,role_id) select $1,id from role where name = 'urm-admin'")
        .bind(&group).execute(&f.pool).await.expect("restore initiator right");
    assert_eq!(f.worker("GET", &path, Value::Null).await.1, denied);
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"pending"})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.worker("GET", "/internal/run-forms/due", Value::Null).await.1,
        json!([f.hint(&wait, "cleared", 2, 1)])
    );
    assert_eq!(
        f.worker("POST", &format!("{path}/ack"), json!({"revision":2})).await.0,
        StatusCode::NO_CONTENT
    );
    f.expire_lease(&wait).await;
    assert_eq!(f.worker("GET", "/internal/run-forms/due", Value::Null).await.1, json!([]));
}

#[tokio::test]
async fn delivery_lease_is_five_seconds_and_new_revision_is_immediately_eligible() {
    let f = Fixture::isolated(None).await;
    let wait = f.open().await;
    let (_, first) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(first, json!([f.hint(&wait, "waiting", 1, 0)]));
    assert_eq!(f.worker("GET", "/internal/run-forms/due", Value::Null).await.1, json!([]));
    // Revision reset is newer than creation, but still precedes a renewed lease.
    assert_eq!(f.submit(&wait, Uuid::new_v4(), json!({"token":"pending"})).await.0, StatusCode::OK);
    let (_, fresh) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(fresh, json!([f.hint(&wait, "submitted", 2, 0)]));
    let lease: bool = sqlx::query_scalar(
        "select next_delivery_at > statement_timestamp()+interval '4 seconds' \
        and next_delivery_at <= statement_timestamp()+interval '5 seconds' from run_form_wait",
    )
    .fetch_one(&f.pool)
    .await
    .expect("five-second durable lease");
    assert!(lease);
}

#[tokio::test]
async fn delivery_ack_cannot_suppress_unresolved_deadline() {
    let f = Fixture::isolated(None).await;
    let wait = f.open().await;
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    assert_eq!(
        f.worker("POST", &format!("{path}/ack"), json!({"revision":1})).await.0,
        StatusCode::NO_CONTENT
    );
    // Seed an already acknowledged, now overdue wait without changing its
    // immutable deadline through a writer or relying on wall-clock sleeps.
    sqlx::query("with original as (delete from run_form_wait returning *) \
        insert into run_form_wait (id,run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema,deadline_at,delivery_revision) \
        select id,run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema, \
        statement_timestamp()-interval '1 second',delivery_revision from original")
        .execute(&f.pool).await.expect("overdue acknowledged wait fixture");
    let (_, hints) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(hints, json!([f.hint(&wait, "waiting", 1, 1)]));
    assert_eq!(f.worker("GET", &path, Value::Null).await.1["outcome"], "timeout");
    let (_, resolved) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(resolved, json!([f.hint(&wait, "cleared", 2, 1)]));
}

#[tokio::test]
async fn late_form_roundtrip_seals_defaults_redacts_and_completes_once() {
    let captured = common::CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let f = Fixture::new(Some("1h")).await;
    let wait = f.open().await;
    assert_eq!(wait["status"], "waiting");
    assert_eq!(f.open().await["wait_id"], wait["wait_id"], "open is idempotent");
    assert!(wait["opened_at"].as_str().is_some());
    assert!(wait["deadline_at"].as_str().is_some());
    assert!(wait.get("deadline").is_none(), "no old wire alias");
    let dates=sqlx::query("select deadline_at > opened_at and deadline_at <= opened_at+interval '1 hour 1 second' as bounded from run_form_wait where id=$1")
        .bind(wait["wait_id"].as_str().expect("id").parse::<Uuid>().expect("UUID"))
        .fetch_one(&f.pool).await.expect("deadline");
    assert!(dates.get::<bool, _>("bounded"));
    let canary = common::leak_canary("late-form");
    let frozen: Value = sqlx::query_scalar("select q.execution_manifest from template_run_request q join run r on r.template_run_request_id=q.id where r.id=$1")
        .bind(f.run).fetch_one(&f.pool).await.expect("frozen snapshot");
    assert!(!frozen.to_string().contains(&canary));
    let submission = Uuid::new_v4();
    let (status, submitted) = f.submit(&wait, submission, json!({"token": &canary})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!submitted.to_string().contains(&canary));
    assert_eq!(submitted["values"], json!({"count":7}));
    assert_eq!(submitted["revision"], 2);
    let (retry, _) = f.submit(&wait, submission, json!({"token": &canary})).await;
    assert_eq!(retry, StatusCode::OK);
    assert_eq!(
        f.submit(&wait, submission, json!({"token":"different"})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"other"})).await.0,
        StatusCode::CONFLICT
    );
    let fetch = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    let (status, worker) = f.worker("GET", &fetch, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!worker.to_string().contains(&canary));
    let reference = worker["values"]["token"].as_str().expect("secret ref");
    assert!(reference.starts_with("secret://run-form-"));
    let ciphertext: Vec<u8> = sqlx::query_scalar("select ciphertext from secret where name=$1")
        .bind(reference.strip_prefix("secret://").expect("scheme"))
        .fetch_one(&f.pool)
        .await
        .expect("sealed");
    assert!(!ciphertext.windows(canary.len()).any(|bytes| bytes == canary.as_bytes()));
    let (status, done) =
        f.worker("POST", &format!("{fetch}/complete"), json!({"revision":2})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!done.to_string().contains(&canary));
    assert_eq!(done["status"], "cleared");
    assert_eq!(done["outcome"], "completed");
    assert_eq!(done["values"], worker["values"], "worker retry retains sealed references");
    assert_eq!(
        f.worker("POST", &format!("{fetch}/complete"), json!({"revision":2})).await.0,
        StatusCode::OK
    );
    let output: Value =
        sqlx::query_scalar("select outputs from run_step_attempt where step_id=$1 and attempt=1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .expect("journal output");
    assert!(!output.to_string().contains(&canary));
    assert!(!output.to_string().contains("secret://"));
    assert_eq!(output, json!({"count":7}), "public journal never receives secret references");
    assert_eq!(
        f.worker("POST", &format!("{fetch}/ack"), json!({"revision":99})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.worker("POST", &format!("{fetch}/ack"), json!({"revision":3})).await.0,
        StatusCode::NO_CONTENT
    );
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(format!("test-live-{}", f.owner))
        .execute(&f.pool)
        .await
        .expect("revoke completed replay");
    assert_eq!(f.worker("GET", &fetch, Value::Null).await.0, StatusCode::CONFLICT);
    // Successful requests do not log deterministically, so a bare non-empty
    // check on captured output is a flake; the probe proves the capture works,
    // then the canary assertion below is meaningful.
    tracing::info!(target: "run_forms_test", "late form capture probe");
    let logs = captured.as_string();
    assert!(
        logs.contains("late form capture probe"),
        "the request log capture must not be vacuous"
    );
    assert!(!logs.contains(&canary), "late form plaintext must never reach request logs");
}

#[tokio::test]
async fn public_identity_and_current_rights_are_conjunctive_and_denial_is_terminal() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    common::assert_unauthorized(&f.public, "GET", &f.path(&wait)).await;
    let other = common::authenticated_cookie(&f.public, &f.pool, "urm-admin").await;
    common::assert_forbidden(&f.public, &other, "GET", &f.path(&wait)).await;
    assert_eq!(
        f.worker(
            "GET",
            &format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id")),
            Value::Null
        )
        .await
        .1["status"],
        "waiting"
    );
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(format!("test-live-{}", f.owner))
        .execute(&f.pool)
        .await
        .expect("revoke right");
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"unused"})).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, result) = f
        .worker(
            "GET",
            &format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id")),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["outcome"], "authorization_denied");
    let status: String =
        sqlx::query_scalar("select status from run_step_attempt where step_id=$1 and attempt=1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .expect("attempt");
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn input_transport_is_fail_closed_and_creates_no_secrets() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    for values in [
        json!({"token":"secret://existing"}),
        json!({"token":null}),
        json!({"token":{"nested":"x"}}),
        json!({"token":"x","count":"7"}),
        json!({"token":"x","unknown":true}),
        json!({}),
    ] {
        assert_eq!(f.submit(&wait, Uuid::new_v4(), values).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"x","count":8})).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn api_deadline_times_out_and_due_hints_survive_ack() {
    let f = Fixture::new(Some("0.000001s")).await;
    let wait = f.open().await;
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    let (status, timed) = f.worker("GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(timed["outcome"], "timeout");
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"too-late"})).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
        StatusCode::CONFLICT
    );
    let (status, hints) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert!(hints.as_array().expect("bounded list").len() <= 100);
    assert!(hints.as_array().expect("hints").iter().any(|hint| hint["wait_id"] == wait["wait_id"]));
}

#[tokio::test]
async fn submitted_candidate_cannot_complete_after_original_deadline() {
    let f = Fixture::new(Some("1h")).await;
    let wait = f.open().await;
    let submission = Uuid::new_v4();
    let answers = json!({"token":"synthetic-accepted-answer","count":0,"enabled":false});
    assert_eq!(f.submit(&wait, submission, answers.clone()).await.0, StatusCode::OK);
    // Restore the already accepted durable row as historical data: this models
    // a delayed signal without sleeping or weakening the immutable-update fence.
    sqlx::query(
        "with accepted as (delete from run_form_wait where id=$1 returning *) \
        insert into run_form_wait select (jsonb_populate_record(null::run_form_wait, \
        to_jsonb(accepted) || jsonb_build_object('opened_at',clock_timestamp()-interval '2 hours', \
        'deadline_at',clock_timestamp()-interval '1 hour', \
        'updated_at',clock_timestamp()-interval '90 minutes'))).* from accepted",
    )
    .bind(wait["wait_id"].as_str().expect("wait UUID").parse::<Uuid>().expect("UUID"))
    .execute(&f.pool)
    .await
    .expect("restore historical accepted state");
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("wait UUID"));
    let (retry, resolution) =
        tokio::join!(f.submit(&wait, submission, answers), f.worker("GET", &path, Value::Null));
    assert_eq!(retry.0, StatusCode::CONFLICT);
    assert_eq!(resolution.0, StatusCode::OK);
    assert_eq!(resolution.1["status"], "cleared");
    assert_eq!(resolution.1["outcome"], "timeout");
    assert!(resolution.1["values"].is_null());
    assert_eq!(
        f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn token_guard_and_open_membership_are_enforced() {
    let f = Fixture::new(None).await;
    let path = format!("/internal/runs/{}/forms/open", f.temporal);
    let input = json!({"step_id":f.step,"attempt":1});
    assert_eq!(
        common::request_with_bearer_and_body(&f.internal, "POST", &path, None, input.clone())
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.worker("POST", "/internal/runs/not-this-run/forms/open", input.clone()).await.0,
        StatusCode::CONFLICT
    );
    let mut input_with_deadline = input;
    input_with_deadline["deadline_at"] = json!("2100-01-01T00:00:00Z");
    assert_eq!(f.worker("POST", &path, input_with_deadline).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn delayed_check_decisions_cannot_cross_deadline_cancel_or_authorization_fences() {
    for fence in ["deadline", "cancel", "authorization"] {
        let f = Fixture::configured(Some("1h"), true).await;
        let wait = f.open().await;
        assert_eq!(
            f.submit(
                &wait,
                Uuid::new_v4(),
                json!({"email":"pending@example.test","token":"boundary-canary"})
            )
            .await
            .0,
            StatusCode::OK
        );
        match fence {
            "deadline" => {
                // Historical durable data models a check returning after the
                // original deadline, without changing the immutable-update rule.
                sqlx::query(
                    "with accepted as (delete from run_form_wait where id=$1 returning *) \
                     insert into run_form_wait select (jsonb_populate_record(null::run_form_wait, \
                     to_jsonb(accepted) || jsonb_build_object('opened_at',clock_timestamp()-interval '2 hours', \
                     'deadline_at',clock_timestamp()-interval '1 hour', \
                     'updated_at',clock_timestamp()-interval '90 minutes'))).* from accepted",
                )
                .bind(wait["wait_id"].as_str().unwrap().parse::<Uuid>().unwrap())
                .execute(&f.pool).await.unwrap();
            }
            "cancel" => {
                sqlx::query("update run set cancel_requested_at=now() where id=$1")
                    .bind(f.run)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "authorization" => {
                sqlx::query("delete from group_role_mapping where group_name=$1")
                    .bind(format!("test-live-{}", f.owner))
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().unwrap());
        for checks in [
            json!([{"check_id":"availability","valid":false,"issues":[{"field":"email","reason_code":"occupied"}]}]),
            json!([{"check_id":"availability","valid":true,"issues":[]}]),
        ] {
            assert_eq!(
                f.worker(
                    "POST",
                    &format!("{path}/complete"),
                    json!({"revision":2,"checks":checks})
                )
                .await
                .0,
                StatusCode::CONFLICT,
                "{fence}"
            );
        }
        let (status, state) = f.worker("GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(state["status"], "cleared");
        assert!(state["values"].is_null());
        assert!(state["successor_id"].is_null());
        let expected = match fence {
            "deadline" => "timeout",
            "cancel" => "run_terminal",
            _ => "authorization_denied",
        };
        assert_eq!(state["outcome"], expected);
        let waits: i64 = sqlx::query_scalar("select count(*) from run_form_wait where step_id=$1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(waits, 1);
        let attempts: i64 =
            sqlx::query_scalar("select count(*) from run_step_attempt where step_id=$1")
                .bind(f.step)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(attempts, 1);
    }
}

#[tokio::test]
async fn concurrent_submissions_have_one_winner() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let (first, second) = tokio::join!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"one"})),
        f.submit(&wait, Uuid::new_v4(), json!({"token":"two"}))
    );
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let count: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where action='run.form.submit' and target=$1",
    )
    .bind(wait["wait_id"].as_str().expect("id"))
    .fetch_one(&f.pool)
    .await
    .expect("audit");
    assert_eq!(count, 1);
}

#[tokio::test]
async fn worker_completion_rechecks_revoked_initiator_and_commits_failure() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    assert_eq!(f.submit(&wait, Uuid::new_v4(), json!({"token":"pending"})).await.0, StatusCode::OK);
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(format!("test-live-{}", f.owner))
        .execute(&f.pool)
        .await
        .expect("revoke");
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    assert_eq!(
        f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
        StatusCode::CONFLICT
    );
    let (status, result) = f.worker("GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["outcome"], "authorization_denied");
    assert_eq!(result["values"], Value::Null);
}

#[tokio::test]
async fn wait_identity_and_deadline_are_database_immutable() {
    let f = Fixture::new(Some("PT2H")).await;
    let wait = f.open().await;
    let error = sqlx::query(
        "update run_form_wait set deadline_at=deadline_at+interval '1 day' where id=$1",
    )
    .bind(wait["wait_id"].as_str().expect("id").parse::<Uuid>().expect("UUID"))
    .execute(&f.pool)
    .await
    .expect_err("immutable deadline");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR163")
    );
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/runs/{}/forms/open", f.temporal),
            json!({"step_id":f.step,"attempt":2}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn authorization_denial_terminalizes_run_request_and_cannot_resume_after_restoration() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let group = format!("test-live-{}", f.owner);
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(&group)
        .execute(&f.pool)
        .await
        .expect("revoke");
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"never-consumed"})).await.0,
        StatusCode::FORBIDDEN
    );
    let row=sqlx::query("select r.status as run_status,r.finished_at,q.status as request_status,q.error,a.status as attempt_status \
        from run r join template_run_request q on q.id=r.template_run_request_id \
        join run_step_attempt a on a.step_id=$2 and a.attempt=1 where r.id=$1")
        .bind(f.run).bind(f.step).fetch_one(&f.pool).await.expect("terminal outcomes");
    assert_eq!(
        row.get::<String, _>("run_status"),
        "failed",
        "API must terminalize the run before a worker signal"
    );
    assert_eq!(row.get::<String, _>("request_status"), "failed");
    assert_eq!(row.get::<String, _>("attempt_status"), "failed");
    assert!(row.get::<Option<time::OffsetDateTime>, _>("finished_at").is_some());
    assert_eq!(row.get::<Option<String>, _>("error").as_deref(), Some("authorization_denied"));
    sqlx::query("insert into group_role_mapping (group_name,role_id) select $1,id from role where name = 'urm-admin'")
        .bind(&group).execute(&f.pool).await.expect("restore rights");
    assert_eq!(
        f.submit(&wait, Uuid::new_v4(), json!({"token":"still-rejected"})).await.0,
        StatusCode::CONFLICT
    );
    let (status,_)=f.worker("POST",&format!("/internal/runs/{}/journal/open",f.temporal),
        json!({"node_id":"answer","phase":"execution","name":"Answer","attempt":2,"max_attempts":2,"started_at":"2026-01-01T00:00:01Z"})).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a late attempt is journal metadata, not a resurrection of the run"
    );
    let attempts: i64 =
        sqlx::query_scalar("select count(*) from run_step_attempt where step_id=$1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .expect("attempt count");
    assert_eq!(attempts, 2);
    let terminal = sqlx::query(
        "select r.status as run_status,q.status as request_status from run r \
         join template_run_request q on q.id=r.template_run_request_id where r.id=$1",
    )
    .bind(f.run)
    .fetch_one(&f.pool)
    .await
    .expect("terminal outcomes after the late attempt");
    assert_eq!(terminal.get::<String, _>("run_status"), "failed");
    assert_eq!(terminal.get::<String, _>("request_status"), "failed");
    assert_eq!(f.open().await["outcome"], "authorization_denied");
}

#[tokio::test]
async fn late_form_review_original_answers_are_the_submission_fingerprint() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let submission = Uuid::new_v4();
    let answers = json!({"token":"synthetic-review-value"});
    assert_eq!(f.submit(&wait, submission, answers.clone()).await.0, StatusCode::OK);
    assert_eq!(f.submit(&wait, submission, answers).await.0, StatusCode::OK);
    assert_eq!(
        f.submit(&wait, submission, json!({"token":"synthetic-review-value","count":7})).await.0,
        StatusCode::CONFLICT,
        "explicit default is a different original answer payload"
    );
}

#[tokio::test]
async fn late_form_review_completed_replays_are_fenced_by_run_terminal_and_cancel() {
    for canceled in [false, true] {
        let f = Fixture::new(None).await;
        let wait = f.open().await;
        let submission = Uuid::new_v4();
        let answers = json!({"token":"synthetic-review-value"});
        assert_eq!(f.submit(&wait, submission, answers.clone()).await.0, StatusCode::OK);
        let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
        assert_eq!(
            f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
            StatusCode::OK
        );
        if canceled {
            sqlx::query("update run set cancel_requested_at=now() where id=$1")
                .bind(f.run)
                .execute(&f.pool)
                .await
                .expect("cancel intent");
        } else {
            let request: Uuid =
                sqlx::query_scalar("select template_run_request_id from run where id=$1")
                    .bind(f.run)
                    .fetch_one(&f.pool)
                    .await
                    .expect("request");
            assert_eq!(
                f.worker(
                    "POST",
                    &format!("/internal/template-runs/{request}/finished"),
                    json!({"status":"succeeded"})
                )
                .await
                .0,
                StatusCode::OK
            );
        }
        assert_eq!(
            f.worker("GET", &path, Value::Null).await.0,
            StatusCode::CONFLICT,
            "completed wait must not deliver references after terminal run or cancellation"
        );
        assert_eq!(
            f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(f.submit(&wait, submission, answers).await.0, StatusCode::CONFLICT);
        assert_eq!(
            common::request(&f.public, "GET", &f.path(&wait), Some(&f.cookie), None).await.0,
            StatusCode::CONFLICT
        );
        let row = sqlx::query("select outcome,revision from run_form_wait where id=$1")
            .bind(wait["wait_id"].as_str().expect("id").parse::<Uuid>().expect("UUID"))
            .fetch_one(&f.pool)
            .await
            .expect("immutable completed outcome");
        assert_eq!(row.get::<String, _>("outcome"), "completed");
        assert_eq!(row.get::<i64, _>("revision"), 3);
    }
}

#[tokio::test]
async fn terminal_delivery_metadata_drains_without_reopening_completed_values() {
    let f = Fixture::isolated(None).await;
    let wait = f.open().await;
    let submission = Uuid::new_v4();
    let answers = json!({"token":"terminal-delivery-private-answer"});
    assert_eq!(f.submit(&wait, submission, answers.clone()).await.0, StatusCode::OK);
    let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
    assert_eq!(
        f.worker("POST", &format!("{path}/complete"), json!({"revision":2})).await.0,
        StatusCode::OK
    );
    let request: Uuid = sqlx::query_scalar("select template_run_request_id from run where id=$1")
        .bind(f.run)
        .fetch_one(&f.pool)
        .await
        .expect("immutable request");
    assert_eq!(
        f.worker(
            "POST",
            &format!("/internal/template-runs/{request}/finished"),
            json!({"status":"succeeded"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(f.worker("GET", &path, Value::Null).await.0, StatusCode::CONFLICT);
    assert_eq!(f.submit(&wait, submission, answers).await.0, StatusCode::CONFLICT);
    let (status, hints) = f.worker("GET", "/internal/run-forms/due", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hints, json!([f.hint(&wait, "cleared", 3, 0)]));
    assert_eq!(
        f.worker("POST", &format!("{path}/ack"), json!({"revision":3})).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(f.worker("GET", "/internal/run-forms/due", Value::Null).await.1, json!([]));
    let row = sqlx::query(
        "select w.outcome,w.revision,w.delivery_revision,r.status \
        from run_form_wait w join run r on r.id=w.run_id where w.id=$1",
    )
    .bind(wait["wait_id"].as_str().expect("id").parse::<Uuid>().expect("UUID"))
    .fetch_one(&f.pool)
    .await
    .expect("terminal delivery outcome");
    assert_eq!(row.get::<String, _>("outcome"), "completed");
    assert_eq!(row.get::<String, _>("status"), "succeeded");
    assert_eq!(row.get::<i64, _>("revision"), 3);
    assert_eq!(row.get::<i64, _>("delivery_revision"), 3);
}

#[tokio::test]
async fn late_form_review_authorization_uses_the_held_single_pool_connection() {
    let f = Fixture::new(None).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_millis(300))
        .connect(&common::database_url())
        .await
        .expect("single connection pool");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let exercise = async {
        let (status, wait) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/runs/{}/forms/open", f.temporal),
            Some(TOKEN),
            json!({"step_id":f.step,"attempt":1}),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "open authorization must not acquire a second pool connection"
        );
        assert_eq!(
            f.submit(&wait, Uuid::new_v4(), json!({"token":"synthetic-review-value"})).await.0,
            StatusCode::OK
        );
        let path = format!("/internal/run-forms/{}", wait["wait_id"].as_str().expect("id"));
        assert_eq!(
            common::request_with_bearer(&internal, &path, Some(TOKEN)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            common::request_with_bearer_and_body(
                &internal,
                "POST",
                &format!("{path}/complete"),
                Some(TOKEN),
                json!({"revision":2})
            )
            .await
            .0,
            StatusCode::OK
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), exercise)
        .await
        .expect("single connection flow must finish within bounded deadline");
    pool.close().await;
}

#[tokio::test]
async fn late_form_review_submission_fingerprint_is_not_an_offline_secret_verifier() {
    let f = Fixture::new(None).await;
    let wait = f.open().await;
    let answers = json!({"token":"synthetic-review-value"});
    let canonical = answers.to_string();
    assert_eq!(f.submit(&wait, Uuid::new_v4(), answers).await.0, StatusCode::OK);
    let row=sqlx::query("select input_fingerprint_ciphertext,input_fingerprint_nonce,input_fingerprint_key_version,sha256(convert_to($2,'UTF8')) as raw_digest from run_form_wait where id=$1")
        .bind(wait["wait_id"].as_str().expect("id").parse::<Uuid>().expect("UUID"))
        .bind(&canonical).fetch_one(&f.pool).await.expect("stored fingerprint");
    let stored: Vec<u8> = row.get("input_fingerprint_ciphertext");
    let raw_digest: Vec<u8> = row.get("raw_digest");
    assert!(stored != canonical.as_bytes(), "original answers must not be stored in plaintext");
    assert!(stored != raw_digest, "unkeyed digest must not persist an offline secret verifier");
    let nonce: Vec<u8> = row.get("input_fingerprint_nonce");
    let version: i32 = row.get("input_fingerprint_key_version");
    assert_eq!(nonce.len(), 12);
    assert_eq!(version, 1);
    let rotated = urm_api::crypto::MasterKeyring::from_keys(
        std::collections::BTreeMap::from([(1, [0x42; 32]), (2, [0x43; 32])]),
        2,
    )
    .expect("rotation retains original key");
    let decrypted = rotated
        .decrypt(&stored, &nonce, version)
        .expect("fingerprint is decryptable using its recorded key version after rotation");
    assert!(decrypted == canonical.as_bytes(), "fingerprint binds the canonical original answers");
}
