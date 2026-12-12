//! Resource context acceptance through the public run and read boundaries.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

mod common;

const TOKEN: &str = "context-cleanup-fixture-token-0123456789";

struct Fixture {
    router: Router,
    pool: PgPool,
    cookie: String,
    actor: Uuid,
    name: String,
    source: Uuid,
    kind: String,
    observation: Uuid,
}

fn declaration(kind: &str) -> Value {
    json!({"accepts":[{"provider_kind":kind,"resource_type":"user"}],
        "bindings":{"source_id":"source","resource_type":"kind","external_id":"external"},
        "plan_nodes":[]})
}

fn resource_ref(source: Uuid, external: &str) -> Value {
    json!({"source_id":source,"resource_type":"user","external_id":external})
}

async fn fixture() -> Fixture {
    let (router, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    let kind = format!("test.context_{suffix}");
    let package = format!("context-{suffix}");
    let source = Uuid::new_v4();
    let source_name = format!("context-{suffix}");
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users",
        "identity_attribute":"id","read":{"list":true,"get":true},
        "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutation_class":"ordinary"}],
        "operations":[]}]});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}'::jsonb,$3,$4)")
        .bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(spec)
        .execute(&pool).await.unwrap();
    // Identity-only launches must not require write permission on the source.
    sqlx::query("insert into source(id,name,kind,config) values($1,$2,$3,'{}'::jsonb)")
        .bind(source)
        .bind(&source_name)
        .bind(&kind)
        .execute(&pool)
        .await
        .unwrap();
    let name = format!("context-{suffix}");
    let action = format!("context.noop_{suffix}");
    common::register_action(&pool, &package, &action, json!({})).await;
    let form = common::inline_launch_form(
        json!({
            "source":{"type":"string","title":"Source"},
            "kind":{"type":"string","title":"Type"},
            "external":{"type":"string","title":"External"},
            "note":{"type":"string","title":"Note"}
        }),
        json!(["source", "kind", "external"]),
    );
    let body = json!({"schema_version":1,"start":"only",
        "nodes":[{"id":"only","type":"action","action":action,"inputs":{}}],
        "edges":[{"from":"only","to":null}],"launch_form":form,
        "resource_context":declaration(&kind)});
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
    let (status, ticket) = common::request(
        &router,
        "POST",
        &format!("/api/sources/{source_name}/resources/read"),
        Some(&cookie),
        Some(json!({"kind":"get","ref":resource_ref(source,"object-1")})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ticket}");
    let observation = Uuid::parse_str(ticket["id"].as_str().unwrap()).unwrap();
    let object = json!({"ref":resource_ref(source,"object-1"),"attributes":{"id":"object-1","label":"first"},
        "redacted_fields":[],"unavailable_fields":[],"version":"v1",
        "freshness":{"origin":"live","observed_at":"2026-11-04T12:00:00Z"},"supported_operations":[]});
    sqlx::query("update resource_read_request set status='succeeded',result=$2,completed_at=clock_timestamp(),expires_at=clock_timestamp()-interval '1 second' where id=$1")
        .bind(observation).bind(object).execute(&pool).await.unwrap();
    Fixture { router, pool, cookie, actor, name, source, kind, observation }
}

fn launch(f: &Fixture) -> Value {
    json!({"expected_revision":2,"variables":{"note":"keep"},
        "resource_context":{"ref":resource_ref(f.source,"object-1"),"observation_id":f.observation}})
}

async fn start(f: &Fixture, body: Value) -> (StatusCode, Value) {
    common::request(
        &f.router,
        "POST",
        &format!("/api/templates/{}/run", f.name),
        Some(&f.cookie),
        Some(body),
    )
    .await
}

async fn completed_context_run(f: &Fixture) -> (Uuid, Uuid) {
    let (status, response) = start(f, launch(f)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request: Uuid =
        sqlx::query_scalar("select id from template_run_request where template_name=$1")
            .bind(&f.name)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let temporal = format!("context-cleanup-{request}");
    let internal = common::internal_router(f.pool.clone(), TOKEN);
    let (status, response) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request}/started"),
        Some(TOKEN),
        json!({"temporal_run_id":temporal}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    for state in ["running", "succeeded"] {
        let report = json!({"temporal_workflow_id":format!("template-run-{request}"),
            "temporal_run_id":temporal,"workflow_type":"urm.run-template",
            "template_run_request_id":request,"template_name":f.name,"template_revision":2,
            "status":state,"started_at":"2026-01-01T00:00:00Z",
            "finished_at":if state == "succeeded" {Some("2026-01-01T00:05:00Z")} else {None}});
        let (status, response) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }
    let (status, response) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request}/finished"),
        Some(TOKEN),
        json!({"status":"succeeded"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let run: Uuid = sqlx::query_scalar("select id from run where template_run_request_id=$1")
        .bind(request)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    (request, run)
}

async fn cleaner(f: &Fixture) -> String {
    let role = format!("context-cleaner-{}", Uuid::new_v4().simple());
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&f.pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name in ('runs.data.cleanup','runs.read')")
        .bind(&role).execute(&f.pool).await.unwrap();
    common::authenticated_cookie(&f.router, &f.pool, &role).await
}

async fn cleanup(f: &Fixture, cookie: &str, run: Uuid) -> StatusCode {
    common::request(
        &f.router,
        "DELETE",
        &format!("/api/runs/{run}/data"),
        Some(cookie),
        Some(json!({"confirm_run_id":run})),
    )
    .await
    .0
}

#[tokio::test]
async fn public_launch_freezes_owned_successful_get_and_injects_identity() {
    let f = fixture().await;
    let (status, form) = common::request(
        &f.router,
        "GET",
        &format!("/api/templates/{}/run-form", f.name),
        Some(&f.cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["resource_context"], declaration(&f.kind));
    let (status, response) = start(&f, launch(&f)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let row: (Value, Uuid, Value, Value) = sqlx::query_as("select q.variables,c.observation_id,c.provider_pin,c.observation from template_run_request q join template_run_resource_context c on c.request_id=q.id where q.template_name=$1")
        .bind(&f.name).fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        row.0,
        json!({"source":f.source.to_string(),"kind":"user","external":"object-1","note":"keep"})
    );
    assert_eq!(row.1, f.observation);
    assert_eq!(row.2["source_id"], json!(f.source));
    assert_eq!(row.2["kind"], f.kind);
    assert_eq!(row.2["digest"], common::TEST_CONTENT_DIGEST);
    assert_eq!(row.3["attributes"]["label"], "first");
    assert_eq!(row.3["ref"], resource_ref(f.source, "object-1"));
    assert!(!row.2.to_string().contains("config"));
}

#[tokio::test]
async fn public_launch_rejects_unproved_identity_and_never_persists() {
    let f = fixture().await;
    let (_, other_actor) =
        common::authenticated_cookie_and_principal(&f.router, &f.pool, "urm-admin").await;
    for defect in [
        "missing",
        "other_object",
        "other_source",
        "conflicting_variable",
        "unknown_ticket",
        "other_principal",
        "pending",
        "failed",
        "list",
        "pin_drift",
        "source_drift",
    ] {
        let mut body = launch(&f);
        match defect {
            "missing" => {
                body.as_object_mut().unwrap().remove("resource_context");
            }
            "other_object" => body["resource_context"]["ref"]["external_id"] = json!("other"),
            "other_source" => body["resource_context"]["ref"]["source_id"] = json!(Uuid::new_v4()),
            "conflicting_variable" => body["variables"]["external"] = json!("other"),
            "unknown_ticket" => body["resource_context"]["observation_id"] = json!(Uuid::new_v4()),
            "other_principal" | "pending" | "failed" | "list" | "pin_drift" | "source_drift" => {
                let id = Uuid::new_v4();
                let req = if defect == "list" {
                    json!({"kind":"list","source_id":f.source,"resource_type":"user","limit":1})
                } else {
                    json!({"kind":"get","ref":resource_ref(f.source,"object-1")})
                };
                let status = match defect {
                    "pending" => "queued",
                    "failed" => "failed",
                    _ => "succeeded",
                };
                let result: Option<Value> = if status == "succeeded" {
                    Some(
                        json!({"ref":resource_ref(f.source,"object-1"),"attributes":{"id":"object-1","label":"first"},"freshness":{"origin":"live","observed_at":"2026-11-04T12:00:00Z"}}),
                    )
                } else {
                    None
                };
                sqlx::query("insert into resource_read_request(id,source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result,error,completed_at) select $1,id,case when $9 then updated_at-interval '1 second' else updated_at end,$2,$3,kind,$4,$5,$6,$7,case when $5='queued' then null else now() end from source where id=$8")
                    .bind(id).bind(if defect == "other_principal" {other_actor} else {f.actor}).bind(req)
                    .bind(if defect == "pin_drift" {format!("sha256:{}", "0".repeat(64))} else {common::TEST_CONTENT_DIGEST.to_owned()})
                    .bind(status).bind(result).bind(if status == "failed" {Some(json!({"code":"unavailable"}))} else {None})
                    .bind(f.source).bind(defect == "source_drift").execute(&f.pool).await.unwrap();
                body["resource_context"]["observation_id"] = json!(id);
            }
            _ => unreachable!(),
        }
        let (status, response) = start(&f, body).await;
        assert!(!status.is_success(), "{defect}: {status} {response}");
        let counts: (i64,i64) = sqlx::query_as("select (select count(*) from template_run_request where template_name=$1),(select count(*) from template_run_resource_context c join template_run_request q on q.id=c.request_id where q.template_name=$1)")
            .bind(&f.name).fetch_one(&f.pool).await.unwrap();
        assert_eq!(counts, (0, 0), "{defect}");
    }
}

#[tokio::test]
async fn accepted_context_is_immutable_and_cannot_be_deleted_without_payload_cleanup() {
    let f = fixture().await;
    let (status, response) = start(&f, launch(&f)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let request: Uuid =
        sqlx::query_scalar("select id from template_run_request where template_name=$1")
            .bind(&f.name)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(
        sqlx::query(
            "update template_run_resource_context set observation='{}'::jsonb where request_id=$1"
        )
        .bind(request)
        .execute(&f.pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query("delete from template_run_resource_context where request_id=$1")
            .bind(request)
            .execute(&f.pool)
            .await
            .is_err()
    );
    let preserved: bool = sqlx::query_scalar(
        "select exists(select 1 from template_run_resource_context where request_id=$1)",
    )
    .bind(request)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(preserved);
}

#[tokio::test]
async fn eligible_payload_cleanup_removes_resource_context_via_public_route() {
    let f = fixture().await;
    let (request, run) = completed_context_run(&f).await;
    let cookie = cleaner(&f).await;
    assert_eq!(cleanup(&f, &cookie, run).await, StatusCode::NO_CONTENT);
    let state: (bool, bool) = sqlx::query_as(
        "select exists(select 1 from template_run_resource_context where request_id=$1), \
         exists(select 1 from run_payload_cleanup where run_id=$2 and payload_at is not null)",
    )
    .bind(request)
    .bind(run)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(state, (false, true));
}

#[tokio::test]
async fn pending_child_without_run_blocks_family_payload_cleanup() {
    let f = fixture().await;
    let (parent, run) = completed_context_run(&f).await;
    let child: Uuid = sqlx::query_scalar("insert into template_run_request(template_name,template_id,template_revision,requested_by_principal_id,body,execution_manifest,variables) select template_name,template_id,template_revision,requested_by_principal_id,body,execution_manifest,variables from template_run_request where id=$1 returning id")
        .bind(parent).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) select $1,observation_id,provider_pin,observation from template_run_resource_context where request_id=$2")
        .bind(child).bind(parent).execute(&f.pool).await.unwrap();
    sqlx::query("insert into template_run_child(parent_request_id,node_id,occurrence,child_request_id,input_fingerprint) select $1,'fixture-child',1,id,sha256(convert_to(variables::text,'UTF8')) from template_run_request where id=$2")
        .bind(parent).bind(child).execute(&f.pool).await.unwrap();
    let cookie = cleaner(&f).await;
    assert_eq!(cleanup(&f, &cookie, run).await, StatusCode::CONFLICT);
    let state: (bool, bool, bool, bool) = sqlx::query_as(
        "select exists(select 1 from template_run_resource_context where request_id=$1), \
         exists(select 1 from run_payload_cleanup where run_id=$2), \
         exists(select 1 from run where template_run_request_id=$3), \
         exists(select 1 from template_run_resource_context where request_id=$3)",
    )
    .bind(parent)
    .bind(run)
    .bind(child)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(state, (true, false, false, true));
}

#[tokio::test]
async fn context_fence_allows_pending_unbound_insert_but_rejects_bound_insert() {
    let f = fixture().await;
    let (status, response) = start(&f, launch(&f)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let original: Uuid =
        sqlx::query_scalar("select id from template_run_request where template_name=$1")
            .bind(&f.name)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let create_request = || async {
        sqlx::query_scalar::<_, Uuid>("insert into template_run_request(template_name,template_id,template_revision,requested_by_principal_id,body,execution_manifest,variables) select template_name,template_id,template_revision,requested_by_principal_id,body,execution_manifest,variables from template_run_request where id=$1 returning id")
            .bind(original).fetch_one(&f.pool).await.unwrap()
    };
    let pending = create_request().await;
    sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) select $1,observation_id,provider_pin,observation from template_run_resource_context where request_id=$2")
        .bind(pending).bind(original).execute(&f.pool).await.unwrap();
    let bound = create_request().await;
    sqlx::query("update template_run_request set status='started',temporal_run_id=$2 where id=$1")
        .bind(bound)
        .bind(format!("bound-context-{bound}"))
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) select $1,observation_id,provider_pin,observation from template_run_resource_context where request_id=$2")
        .bind(bound).bind(original).execute(&f.pool).await.is_err());
}

#[tokio::test]
async fn resource_observation_filter_returns_matching_published_context() {
    let f = fixture().await;
    let path =
        format!("/api/templates?published_only=true&resource_observation_id={}", f.observation);
    let (status, response) = common::request(&f.router, "GET", &path, Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let found =
        response["items"].as_array().unwrap().iter().find(|item| item["name"] == f.name).unwrap();
    assert_eq!(found["resource_context"], declaration(&f.kind));
}

#[tokio::test]
async fn context_launch_requires_source_authority_in_addition_to_run_permission() {
    let f = fixture().await;
    let role = format!("context-runs-only-{}", Uuid::new_v4().simple());
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&f.pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.start'")
        .bind(&role).execute(&f.pool).await.unwrap();
    let cookie = common::authenticated_cookie(&f.router, &f.pool, &role).await;
    let (status, response) = common::request(
        &f.router,
        "POST",
        &format!("/api/templates/{}/run", f.name),
        Some(&cookie),
        Some(launch(&f)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&f.name)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn ordinary_template_rejects_context_but_still_accepts_ordinary_inputs() {
    let f = fixture().await;
    let mut body: Value = sqlx::query_scalar("select body from template where name=$1")
        .bind(&f.name)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    body.as_object_mut().unwrap().remove("resource_context");
    let name = format!("ordinary-context-{}", Uuid::new_v4().simple());
    let (status, created) = common::request(
        &f.router,
        "POST",
        "/api/templates",
        Some(&f.cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = common::request(
        &f.router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&f.cookie),
        Some(json!({"expected_revision":created["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let variables = json!({"source":f.source.to_string(),"kind":"user","external":"object-1"});
    let (status, _) = common::request(
        &f.router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&f.cookie),
        Some(json!({"expected_revision":2,"variables":variables.clone(),"resource_context":{
            "ref":resource_ref(f.source,"object-1"),"observation_id":f.observation
        }})),
    )
    .await;
    assert!(!status.is_success());
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let (status, response) = common::request(
        &f.router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&f.cookie),
        Some(json!({"expected_revision":2,"variables":variables})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
}
