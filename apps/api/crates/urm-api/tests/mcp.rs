//! MCP Streamable HTTP and Bearer API-token tests (URM-271).
//!
//! Every case drives the real router against the migrated test database: the
//! token is issued through the session-admin route, then presented as
//! `Authorization: Bearer` — a session cookie is never accepted by the MCP
//! endpoint.

use axum::http::{StatusCode, header::ALLOW};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

mod common;

const MCP_PATH: &str = "/api/v1/mcp";

async fn mcp_call(router: &axum::Router, token: &str, name: &str, arguments: Value) -> Value {
    let (_, _, body) = common::request_bearer(
        router,
        "POST",
        MCP_PATH,
        Some(token),
        Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}})),
    )
    .await;
    body
}

#[tokio::test]
async fn mcp_start_enforces_process_permissions_and_persists_queue_authority() {
    let (router, pool) = common::router_and_pool().await;
    let (limited, _, cookie) = issue_token(&router, &pool, &["runs.start"]).await;
    let (authorized, token_id, _) =
        issue_token(&router, &pool, &["runs.start", "access.manage", "sources.manage"]).await;
    common::register_action(&pool, "keycloak-policy-fixture", "keycloak.reset_otp", json!({}))
        .await;
    let name = format!("mcp-queue-{}", common::unique_suffix());
    let body = json!({"schema_version":1,"start":"action","nodes":[
        {"id":"action","type":"action","action":"keycloak.reset_otp","inputs":{}}],
        "edges":[{"from":"action","to":null}],"launch_form":common::empty_launch_form()});
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":created["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let args = json!({"template":name,"expected_revision":published["revision"],"variables":{}});
    let denied = mcp_call(&router, &limited, "runs_start", args.clone()).await;
    assert_eq!(denied["error"]["data"]["status"], 403, "{denied}");
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let accepted = mcp_call(&router, &authorized, "runs_start", args).await;
    let request = &accepted["result"]["structuredContent"];
    let id: Uuid = request["id"].as_str().expect("native queued request id").parse().unwrap();
    let row = sqlx::query("select status,authority_token_id,authority_permission_ceiling from template_run_request where id=$1")
        .bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert_eq!(row.get::<Option<Uuid>, _>("authority_token_id"), Some(token_id));
    let ceiling: Vec<String> = row.get("authority_permission_ceiling");
    assert_eq!(ceiling.len(), 3);
    assert!(ceiling.iter().any(|v| v == "runs.start"));
    assert!(ceiling.iter().any(|v| v == "access.manage"));
    assert!(ceiling.iter().any(|v| v == "sources.manage"));
    let (status, rest) = common::request(
        &router,
        "POST",
        "/api/runs",
        Some(&cookie),
        Some(json!({"template":name,"expected_revision":published["revision"],"variables":{}})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{rest}");
    let origin: Option<Uuid> =
        sqlx::query_scalar("select authority_token_id from template_run_request where id=$1")
            .bind(rest["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(origin.is_none());
    let parent = format!("mcp-parent-{}", common::unique_suffix());
    let parent_body = json!({"schema_version":1,"start":"child","nodes":[
        {"id":"child","type":"subflow","template":name,"inputs":{}}],
        "edges":[{"from":"child","to":null}],"launch_form":common::empty_launch_form()});
    let (status, created) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":parent,"body":parent_body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{parent}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":created["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let args = json!({"template":parent,"expected_revision":published["revision"],"variables":{}});
    let rejected = mcp_call(&router, &limited, "runs_start", args.clone()).await;
    assert_eq!(rejected["error"]["data"]["status"], 403, "{rejected}");
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&parent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let accepted = mcp_call(&router, &authorized, "runs_start", args).await;
    assert_eq!(accepted["result"]["structuredContent"]["status"], "pending", "{accepted}");
}

#[tokio::test]
async fn mcp_native_reads_order_steps_page_logs_and_hide_source_config() {
    let (router, pool) = common::router_and_pool().await;
    let (reader, _, _) = issue_token(&router, &pool, &["runs.read", "sources.manage"]).await;
    let (denied, _, _) = issue_token(&router, &pool, &["runs.start"]).await;
    let run: Uuid = sqlx::query_scalar("insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values ($1,$2,'mcp.read','running',now()) returning id")
        .bind(format!("mcp-workflow-{}", common::unique_suffix())).bind(common::unique_suffix())
        .fetch_one(&pool).await.unwrap();
    let mut steps = Vec::new();
    for (name, at) in [("first", "2026-01-01T00:00:00Z"), ("second", "2026-01-02T00:00:00Z")] {
        let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values($1,$2,'execution',$2) returning id")
            .bind(run).bind(name).fetch_one(&pool).await.unwrap();
        sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,finished_at,open_fingerprint) values($1,1,1,'succeeded',$2::text::timestamptz,$2::text::timestamptz,'fixture'::bytea)")
            .bind(step).bind(at).execute(&pool).await.unwrap();
        steps.push(step);
    }
    sqlx::query("insert into run_step_log(step_id,attempt,seq,at,level,message) values($1,1,1,now(),'info','first log'),($1,1,2,now(),'info','second log')")
        .bind(steps[0]).execute(&pool).await.unwrap();
    let detail = mcp_call(&router, &reader, "runs_get", json!({"run_id":run})).await;
    assert_eq!(detail["result"]["structuredContent"]["steps"][0]["name"], "first", "{detail}");
    assert_eq!(detail["result"]["structuredContent"]["steps"][1]["name"], "second");
    let page = mcp_call(
        &router,
        &reader,
        "runs_step_logs",
        json!({"run_id":run,"step_id":steps[0],"limit":1}),
    )
    .await;
    assert_eq!(page["result"]["structuredContent"]["items"][0]["seq"], 1);
    assert_eq!(page["result"]["structuredContent"]["next_after"], 1);
    let next = mcp_call(
        &router,
        &reader,
        "runs_step_logs",
        json!({"run_id":run,"step_id":steps[0],"limit":1,"after":1}),
    )
    .await;
    assert_eq!(next["result"]["structuredContent"]["items"][0]["seq"], 2);
    let source = format!("mcp-source-{}", common::unique_suffix());
    common::insert_source_with_config(
        &pool,
        &source,
        json!({"password":"private-config-canary", "ref":"secret://opaque-canary"}),
    )
    .await;
    let result = mcp_call(&router, &reader, "sources_get", json!({"name":source})).await;
    assert_eq!(result["result"]["structuredContent"]["name"], source);
    assert!(!result.to_string().contains("private-config-canary"));
    assert!(!result.to_string().contains("opaque-canary"));
    for (name, args) in
        [("runs_get", json!({"run_id":run})), ("sources_get", json!({"name":source}))]
    {
        let rejected = mcp_call(&router, &denied, name, args).await;
        assert_eq!(rejected["error"]["code"], -32602);
    }
}

fn initialize_body() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "urm-tests", "version": "1" },
        },
    })
}

/// Registers one provider manifest carrying a resource spec. `suffix` keeps the
/// tool names of concurrent binaries apart, since the catalogue is global.
async fn register_resource_provider(pool: &PgPool, suffix: &str) -> (String, String, String) {
    let package = format!("mcp-fixture-{suffix}");
    let kind = format!("test.mcp_{suffix}");
    let action = format!("test.mcp_edit_{suffix}");
    common::register_provider_for_package(pool, &package, &kind, json!({"type": "object"})).await;
    let spec = json!({"version": 1, "types": [{
        "name": "user",
        "title": "Users",
        "identity_attribute": "id",
        "read": {"get": true},
        "attributes": [{"name": "id", "title": "ID", "value_type": "string", "mutation_class": "protected"}],
        "operations": [
            {"name":"move","action":action,"permission":"sources.manage","target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic","destination":"required","attributes":[]},
            {
                "name": "edit",
                "action": action,
                "permission": "sources.manage",
                "target": "object",
                "effect": "write",
                "idempotency": "safe",
                "guarantee": "backend_atomic",
                "attributes": []
            },
            {
                "name": "grant",
                "action": format!("access.grant_{suffix}"),
                "permission": "access.manage",
                "target": "object",
                "effect": "access",
                "idempotency": "unsafe",
                "guarantee": "access_owner",
                "managed_by": "access"
            }
        ]
    }]});
    sqlx::query(
        "update plugin_manifest set resource_spec=$3::jsonb \
         where package=$1 and kind='provider' and name=$2",
    )
    .bind(&package)
    .bind(&kind)
    .bind(spec)
    .execute(pool)
    .await
    .expect("resource spec is stored");
    let tool = format!("resource_{}_user_edit", kind.replace('.', "_"));
    (package, kind, tool)
}

/// Issues one token through the session-admin route and returns
/// `(plaintext, id, admin_cookie)`.
async fn issue_token(
    router: &axum::Router,
    pool: &PgPool,
    permissions: &[&str],
) -> (String, Uuid, String) {
    let cookie = common::authenticated_cookie(router, pool, "urm-admin").await;
    let (status, body) = common::request(
        router,
        "POST",
        "/api/tokens",
        Some(&cookie),
        Some(json!({
            "name": format!("mcp-token-{}", common::unique_suffix()),
            "permissions": permissions,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let plaintext = body["token"].as_str().expect("plaintext token is returned once").to_owned();
    assert!(
        plaintext.len() == 68
            && plaintext.starts_with("urm_")
            && plaintext[4..]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "token keeps the urm_<64 lowercase hex> shape"
    );
    let id = body["id"].as_str().expect("token id").parse().expect("token id is a uuid");
    (plaintext, id, cookie)
}

#[tokio::test]
async fn directory_tools_follow_scope_changes_without_reinitializing() {
    let (router, pool) = common::router_and_pool().await;
    let (token, id, _) = issue_token(&router, &pool, &["people.read", "access.read"]).await;
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    let (_, _, before) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(list.clone())).await;
    let tools = before["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);
    for name in ["people_list", "people_get", "access_list", "access_grants_list"] {
        assert!(tools.iter().any(|entry| entry["name"] == name));
    }
    for name in ["people_list", "access_list"] {
        let response = mcp_call(&router, &token, name, json!({"limit":1})).await;
        assert_eq!(response["result"]["isError"], false, "{name}");
    }
    sqlx::query("update api_token set permissions=array['people.read'] where id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, _, after) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(list)).await;
    assert_eq!(after["result"]["tools"].as_array().unwrap().len(), 2);
    for name in ["access_list", "roles_list", "runs_cancel", "sources_sync", "secrets_list"] {
        let denied = mcp_call(&router, &token, name, json!({})).await;
        assert_eq!(denied["error"]["message"], "unknown tool", "{name}");
    }
    let invalid = mcp_call(&router, &token, "people_get", json!({})).await;
    assert_eq!(invalid["error"]["code"], -32602);
}

#[tokio::test]
async fn mcp_rejects_missing_bearer_and_session_cookies() {
    let (router, pool) = common::router_and_pool().await;

    let (status, headers, _) =
        common::request_bearer(&router, "POST", MCP_PATH, None, Some(initialize_body())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers.get("www-authenticate").and_then(|value| value.to_str().ok()),
        Some("Bearer"),
        "a 401 names the scheme the client must present"
    );

    // A browser session is not an MCP credential: the endpoint has no
    // session/cookie path at all.
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let (status, body) =
        common::request(&router, "POST", MCP_PATH, Some(&cookie), Some(initialize_body())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn issued_token_initializes_and_revocation_takes_effect() {
    let (router, pool) = common::router_and_pool().await;
    let (token, id, cookie) = issue_token(&router, &pool, &["sources.manage"]).await;

    let (status, headers, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(initialize_body()))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["serverInfo"]["name"], "urm");
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    assert!(headers.get("mcp-session-id").is_none(), "transport is stateless");
    let (status, _, body) = common::request_bearer(
        &router,
        "POST",
        MCP_PATH,
        Some(&token),
        Some(json!({"jsonrpc":"2.0","id":9,"method":"ping"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"], json!({}));

    // Only the digest is stored; the plaintext never reaches the row.
    let stored: (i32, i64) = sqlx::query_as(
        "select octet_length(token_hash)::int, \
         (select count(*) from api_token t where t.id=$2 and position('urm_' in encode(t.token_hash,'escape'))>0) \
         from api_token where id=$1",
    )
    .bind(id)
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("token row");
    assert_eq!(stored, (32, 0));

    let (status, body) = common::request(&router, "GET", "/api/tokens", Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body.as_array().expect("token list");
    let row = listed.iter().find(|row| row["id"] == id.to_string()).expect("issued token listed");
    assert!(row.get("token_hash").is_none() && row.get("token").is_none(), "{row}");

    let (status, body) =
        common::request(&router, "DELETE", &format!("/api/tokens/{id}"), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(initialize_body()))
            .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn tools_list_is_the_permission_filtered_resource_catalogue() {
    let (router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let (_, kind, tool) = register_resource_provider(&pool, &suffix).await;
    let access_tool = format!("resource_{}_user_grant", kind.replace('.', "_"));
    let read_tool = format!("resource_{}_user_get", kind.replace('.', "_"));

    let (sources_token, token_id, _) = issue_token(&router, &pool, &["sources.manage"]).await;
    let (read_token, _, _) = issue_token(&router, &pool, &["people.read"]).await;

    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&sources_token), Some(list.clone()))
            .await;
    assert!(!body["result"]["tools"].as_array().unwrap().iter().any(|entry| entry["name"] == tool));
    let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":tool,"arguments":{}}});
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&sources_token), Some(call.clone()))
            .await;
    assert_eq!(body["error"]["code"], -32602);

    let source: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,$2,'{\"allow_writes\":true}') returning id",
    )
    .bind(format!("mcp-source-{suffix}"))
    .bind(&kind)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&sources_token), Some(list.clone()))
            .await;
    assert!(!body["result"]["tools"].as_array().unwrap().iter().any(|entry| entry["name"] == tool));
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&sources_token), Some(call)).await;
    assert_eq!(body["error"]["code"], -32602);
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) \
        select principal_id,$2,'user','edit','object',array['one'],array[]::text[] from api_token where id=$1")
        .bind(token_id).bind(source).execute(&pool).await.unwrap();
    let (status, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&sources_token), Some(list.clone()))
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tools = body["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
    assert!(names.contains(&tool.as_str()), "sources.manage exposes its resource tool: {names:?}");
    assert!(names.contains(&read_tool.as_str()), "sources.manage exposes its read tool: {names:?}");
    assert!(
        !names.contains(&access_tool.as_str()),
        "access-owner operations stay out of MCP: {names:?}"
    );
    let entry = tools.iter().find(|entry| entry["name"] == tool.as_str()).expect("tool entry");
    assert_eq!(entry["inputSchema"]["required"], json!(["source_name", "ref"]));
    assert_eq!(entry["inputSchema"]["properties"]["source_name"]["type"], "string");

    let (status, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&read_token), Some(list)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tools = body["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
    assert!(
        !names.contains(&tool.as_str()),
        "a people.read credential does not see sources.manage tools: {names:?}"
    );
}

#[tokio::test]
async fn unknown_tool_is_invalid_params_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let (token, _, _) = issue_token(&router, &pool, &["sources.manage"]).await;
    let before: i64 = sqlx::query_scalar("select count(*) from resource_operation")
        .fetch_one(&pool)
        .await
        .expect("operation count");

    let call = json!({
        "jsonrpc": "2.0",
        "id": "call-1",
        "method": "tools/call",
        "params": {"name": "resource_not_a_tool", "arguments": {}},
    });
    let (status, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(call)).await;
    assert_eq!(status, StatusCode::OK, "JSON-RPC errors travel inside a 200: {body}");
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], "call-1");
    assert_eq!(body["error"]["code"], -32602, "{body}");

    let after: i64 = sqlx::query_scalar("select count(*) from resource_operation")
        .fetch_one(&pool)
        .await
        .expect("operation count");
    assert_eq!(after, before, "an unknown tool must not reserve an operation");
}

#[tokio::test]
async fn get_is_method_not_allowed() {
    let (router, pool) = common::router_and_pool().await;
    let (token, _, _) = issue_token(&router, &pool, &["sources.manage"]).await;

    let (status, headers, _) =
        common::request_bearer(&router, "GET", MCP_PATH, Some(&token), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(ALLOW).and_then(|value| value.to_str().ok()), Some("POST"));
}

#[tokio::test]
async fn native_tools_filter_permissions_and_recheck_calls() {
    let (router, pool) = common::router_and_pool().await;
    let (token, _, _) = issue_token(&router, &pool, &["sources.manage"]).await;
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    let (status, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(list)).await;
    assert_eq!(status, StatusCode::OK);
    let tools = body["result"]["tools"].as_array().expect("catalog");
    assert!(tools.iter().any(|tool| tool["name"] == "sources_list"));
    assert!(!tools.iter().any(|tool| tool["name"] == "runs_start"));
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "runs_forms_list" || tool["name"] == "runs_form_submit")
    );
    let denied = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "runs_start", "arguments": {}
    }});
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(denied)).await;
    assert_eq!(body["error"]["code"], -32602, "{body}");

    let call = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
        "name": "sources_list", "arguments": {}
    }});
    let (_, _, body) =
        common::request_bearer(&router, "POST", MCP_PATH, Some(&token), Some(call)).await;
    let sources = body["result"]["structuredContent"].as_array().expect("source metadata list");
    assert!(sources.iter().all(|source| source.get("config").is_none()));

    let (runner, _, _) = issue_token(&router, &pool, &["runs.start"]).await;
    let (_, _, listed) = common::request_bearer(
        &router,
        "POST",
        MCP_PATH,
        Some(&runner),
        Some(json!({"jsonrpc":"2.0","id":4,"method":"tools/list"})),
    )
    .await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "runs_forms_list"));
    assert!(tools.iter().any(|tool| tool["name"] == "runs_form_submit"));
    let (_, _, denied) = common::request_bearer(
        &router,
        "POST",
        MCP_PATH,
        Some(&token),
        Some(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
            "name":"runs_forms_list","arguments":{}}})),
    )
    .await;
    assert_eq!(denied["error"]["code"], -32602);
}

#[tokio::test]
async fn move_requires_a_destination_grant_on_the_same_source() {
    let (router, pool) = common::router_and_pool().await;
    let suffix = common::unique_suffix();
    let (_, kind, _) = register_resource_provider(&pool, &suffix).await;
    let name = format!("resource_{}_user_move", kind.replace('.', "_"));
    let (token, id, _) = issue_token(&router, &pool, &["sources.manage"]).await;
    let sources: Vec<Uuid> = sqlx::query_scalar("insert into source(name,kind,config) select $1 || n::text,$1,'{\"allow_writes\":true}'::jsonb from generate_series(1,2) n returning id")
        .bind(&kind).fetch_all(&pool).await.unwrap();
    for (index, (source, scope, container)) in [
        (sources[0], "target", ""),
        (sources[1], "destination", "user"),
        (sources[0], "destination", "user"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,scope,container_type,external_ids,attributes) select principal_id,$2,'user','move','object',$3,$4,array['one'],array[]::text[] from api_token where id=$1")
            .bind(id).bind(source).bind(scope).bind(container).execute(&pool).await.unwrap();
        let (_, _, body) = common::request_bearer(
            &router,
            "POST",
            MCP_PATH,
            Some(&token),
            Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})),
        )
        .await;
        let entry = body["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == name);
        assert_eq!(entry.is_some(), index == 2);
        if let Some(tool) = entry {
            assert_eq!(
                tool["inputSchema"]["required"],
                json!(["source_name", "ref", "destination"])
            );
        }
    }
}
