//! Admission is driven by the public batch API and the existing worker drain.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

mod common;

const TOKEN: &str = "test-batch-worker-token-not-a-real-secret";

struct Fixture {
    api: Router,
    internal: Router,
    pool: PgPool,
    cookie: String,
    principal: Uuid,
    source: Uuid,
    name: String,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let api = common::router_with_fixture_pool(pool.clone()).await;
        let (cookie, principal) =
            common::authenticated_cookie_and_principal(&api, &pool, "urm-admin").await;
        let suffix = common::unique_suffix();
        let name = format!("batch-{suffix}");
        let kind = format!("batch.provider.{suffix}");
        let package = format!("batch-package-{suffix}");
        common::register_provider_for_package(&pool, &package, &kind, json!({"type":"object"}))
            .await;
        let operations: Vec<Value> = (0..3)
            .map(|n| {
                json!({
                    "name": format!("create_{n}"), "action": format!("batch.action.{suffix}.{n}"),
                    "permission": "sources.manage", "target": "collection", "effect": "create",
                    "idempotency": "provider_key", "guarantee": "create", "attributes":["name"]
                })
            })
            .collect();
        let spec = json!({"version":1,"types":[{"name":"user","title":"User",
            "identity_attribute":"id","attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"ordinary"},{"name":"name","title":"Name",
                "value_type":"string","mutation_class":"ordinary","mutable":true}],"operations":operations}]});
        sqlx::query("update plugin_manifest set resource_spec=$3 where package=$1 and kind='provider' and name=$2")
            .bind(&package).bind(&kind).bind(&spec).execute(&pool).await.expect("provider descriptor");
        for n in 0..3 {
            common::register_action(
                &pool,
                &package,
                &format!("batch.action.{suffix}.{n}"),
                json!({"type":"object","x-urm-resource-action":true}),
            )
            .await;
        }
        let wrapper_exists: bool = sqlx::query_scalar("select exists(select 1 from plugin_manifest where kind='action' and name='resource.execute')")
            .fetch_one(&pool).await.expect("wrapper lookup");
        if !wrapper_exists {
            common::register_action(
                &pool,
                "batch-wrapper-fixture",
                "resource.execute",
                json!({"type":"object"}),
            )
            .await;
        }
        let source: Uuid = sqlx::query_scalar("insert into source (name,kind,config) values ($1,$2,'{\"allow_writes\":true}'::jsonb) returning id")
            .bind(&name).bind(&kind).fetch_one(&pool).await.expect("source");
        for n in 0..3 {
            sqlx::query("insert into resource_operation_grant (principal_id,source_id,resource_type,operation,target,external_ids,attributes) values ($1,$2,'user',$3,'collection',array[]::text[],array['name']::text[])")
                .bind(principal).bind(source).bind(format!("create_{n}"))
                .execute(&pool).await.expect("operation scope");
        }
        let internal = common::internal_router(pool.clone(), TOKEN);
        Self { api, internal, pool, cookie, principal, source, name }
    }

    fn target(&self) -> Value {
        json!({"kind":"collection","ref":{"source_id":self.source,"resource_type":"user"}})
    }

    async fn create(&self, count: usize, concurrency: usize) -> (Value, Value) {
        let mut items = Vec::new();
        for n in 0..count {
            let operation = format!("create_{n}");
            let request = json!({"target":self.target(),"operation":operation,"required_guarantee":"create","values":{},"preconditions":{"version":null,"expectations":{}}});
            let (status, ticket) = common::request(
                &self.api,
                "POST",
                &format!("/api/sources/{}/resources/operations", self.name),
                Some(&self.cookie),
                Some(json!({"idempotency_key":format!("{}-{n}", self.name),"request":request})),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "planning: {ticket}");
            items.push(json!({"kind":"ticket","operation_id":ticket["id"],"target":self.target(),"operation":operation}));
        }
        let input = json!({"idempotency_key":format!("batch-{}",self.name),"concurrency":concurrency,"items":items});
        let (status, batch) = common::request(
            &self.api,
            "POST",
            &self.base(),
            Some(&self.cookie),
            Some(input.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "batch creation: {batch}");
        (batch, input)
    }

    fn base(&self) -> String {
        format!("/api/sources/{}/resources/batches", self.name)
    }
    fn path(&self, batch: &Value) -> String {
        format!("{}/{}", self.base(), batch["id"].as_str().expect("batch id"))
    }

    async fn fetch(&self, batch: &Value) -> Value {
        common::get_ok(&self.api, &self.path(batch), &self.cookie).await
    }

    async fn action(&self, batch: &Value, action: &str) -> Value {
        let (status, result) = common::request(
            &self.api,
            "POST",
            &format!("{}/{action}", self.path(batch)),
            Some(&self.cookie),
            Some(json!({"revision":batch["revision"],"round_id":batch["rounds"][0]["id"]})),
        )
        .await;
        assert!(
            status == StatusCode::OK || status == StatusCode::ACCEPTED,
            "{action}: {status} {result}"
        );
        result
    }

    async fn drain(&self) {
        let (status, body) = common::request_with_bearer(
            &self.internal,
            "/internal/resource-operations/pending",
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "drain: {body}");
    }
}

fn admission(batch: &Value, ordinal: usize) -> &Value {
    let item = &batch["items"][ordinal];
    batch["rounds"][0]["members"]
        .as_array()
        .expect("members")
        .iter()
        .find(|member| member["item_id"] == item["id"])
        .expect("member")
}

fn operation(batch: &Value, ordinal: usize) -> Uuid {
    Uuid::parse_str(
        batch["items"][ordinal]["attempts"][0]["operation_id"].as_str().expect("operation id"),
    )
    .expect("uuid")
}

#[sqlx::test]
async fn confirmation_gates_admission_and_caps_concurrency(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(3, 2).await;
    f.drain().await;
    let before = f.fetch(&planned).await;
    for n in 0..3 {
        assert_eq!(admission(&before, n)["admission"], "pending");
    }
    let direct =
        format!("/api/sources/{}/resources/operations/{}/execute", f.name, operation(&planned, 0));
    let (status, _) = common::request(&f.api, "POST", &direct, Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "batch member cannot bypass confirmation");
    let original: (String, Option<Uuid>) =
        sqlx::query_as("select status,lease_id from resource_operation where id=$1")
            .bind(operation(&planned, 0))
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(original, ("planned".to_owned(), None));
    f.action(&before, "confirm").await;
    f.drain().await;
    let after = f.fetch(&planned).await;
    assert_eq!(admission(&after, 0)["admission"], "admitted");
    assert_eq!(admission(&after, 1)["admission"], "admitted");
    assert_eq!(admission(&after, 2)["admission"], "pending");
    assert_eq!(after["items"][0]["attempts"][0]["ticket"]["status"], "queued");
    assert_eq!(after["items"][1]["attempts"][0]["ticket"]["status"], "queued");
    let (status, replay) = common::request(&f.api, "POST", &direct, Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "admitted slot: {replay}");
    assert_eq!(replay["status"], "queued");
    sqlx::query("update resource_operation set status='failed',error='{\"code\":\"permission_denied\"}'::jsonb,completed_at=clock_timestamp() where id=$1 and status='queued'")
        .bind(operation(&after, 0)).execute(&f.pool).await.expect("terminal transition");
    f.drain().await;
    f.drain().await;
    let refilled = f.fetch(&planned).await;
    assert_eq!(admission(&refilled, 2)["admission"], "admitted");
    assert_eq!(refilled["items"][2]["attempts"][0]["ticket"]["status"], "queued");
    assert_eq!(refilled["items"][2]["attempts"].as_array().expect("attempts").len(), 1);
}

#[sqlx::test]
async fn unknown_effect_retains_slot_across_repeated_drains(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 1).await;
    f.action(&planned, "confirm").await;
    f.drain().await;
    let id = operation(&planned, 0);
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '1 hour' where id=$1 and status='queued'")
        .bind(id).bind(Uuid::new_v4()).execute(&f.pool).await.expect("running transition");
    sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}'::jsonb,completed_at=clock_timestamp() where id=$1 and status='running'")
        .bind(id).execute(&f.pool).await.expect("unknown transition");
    f.drain().await;
    f.drain().await;
    let after = f.fetch(&planned).await;
    assert_eq!(after["items"][0]["attempts"].as_array().expect("attempts").len(), 1);
    assert_eq!(after["items"][0]["attempts"][0]["ticket"]["status"], "unknown");
    assert_eq!(admission(&after, 1)["admission"], "pending");
    assert_eq!(after["rounds"][0]["state"], "confirmed");
}

#[sqlx::test]
async fn committed_completion_refills_and_projects_safe_outcome(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 1).await;
    let confirmed = f.action(&planned, "confirm").await;
    let id = operation(&confirmed, 0);
    let lease = Uuid::new_v4();
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '1 hour' where id=$1 and status='queued'")
        .bind(id).bind(lease).execute(&f.pool).await.unwrap();
    let (status, outcome) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/resource-operations/{id}/complete"),
        Some(TOKEN),
        json!({"lease_id":lease,"result":null,"error":{"code":"permission_denied"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "permission_denied");
    let after = f.fetch(&planned).await;
    assert_eq!(admission(&after, 1)["admission"], "admitted");
    assert_eq!(after["items"][0]["attempts"][0]["ticket"]["error"]["code"], "permission_denied");
    assert_eq!(after["items"][0]["attempts"][0]["ticket"]["result"], Value::Null);
    assert_eq!(after["items"][0]["attempts"][0]["ticket"]["temporal_run_id"], Value::Null);
}

#[sqlx::test]
async fn batch_ticket_exposes_only_sanitized_result_and_run_identity(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let confirmed = f.action(&planned, "confirm").await;
    let id = operation(&confirmed, 0);
    let lease = Uuid::new_v4();
    let temporal = format!("resource-run-{id}");
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '1 hour',temporal_run_id=$3,temporal_workflow_id=$4 where id=$1 and status='queued'")
        .bind(id).bind(lease).bind(&temporal).bind(format!("resource-operation/{id}"))
        .execute(&f.pool).await.unwrap();
    let result = json!({"status":"applied","resource":{
        "ref":{"source_id":f.source,"resource_type":"user","external_id":"created-id"},
        "attributes":{"id":"created-id","name":"public"},
        "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}},
        "changed_attributes":[]});
    let (status, completion) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/resource-operations/{id}/complete"),
        Some(TOKEN),
        json!({"lease_id":lease,"result":result,"error":null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    let batch = f.fetch(&planned).await;
    let ticket = &batch["items"][0]["attempts"][0]["ticket"];
    assert_eq!(ticket["result"]["resource"]["ref"]["external_id"], "created-id");
    assert_eq!(ticket["temporal_run_id"], temporal);
    assert!(ticket.get("request").is_none());
    assert!(ticket.get("config").is_none());
}

#[sqlx::test]
async fn refill_failure_does_not_change_committed_completion(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 1).await;
    let confirmed = f.action(&planned, "confirm").await;
    let id = operation(&confirmed, 0);
    let lease = Uuid::new_v4();
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '1 hour' where id=$1 and status='queued'")
        .bind(id).bind(lease).execute(&f.pool).await.unwrap();
    let batch_id = Uuid::parse_str(confirmed["id"].as_str().unwrap()).unwrap();
    let name = format!("resource_refill_fault_{}", Uuid::new_v4().simple());
    // Only UUID-derived identifiers and the parsed UUID are interpolated.
    let function = format!(
        "create function {name}() returns trigger language plpgsql as $$ begin if new.batch_id = '{batch_id}'::uuid then raise exception 'injected refill failure'; end if; return new; end $$"
    );
    sqlx::query(sqlx::AssertSqlSafe(function)).execute(&f.pool).await.unwrap();
    let trigger = format!(
        "create trigger {name} before update on resource_batch_round_member for each row execute function {name}()"
    );
    sqlx::query(sqlx::AssertSqlSafe(trigger)).execute(&f.pool).await.unwrap();
    let (status, outcome) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/resource-operations/{id}/complete"),
        Some(TOKEN),
        json!({"lease_id":lease,"result":null,"error":{"code":"permission_denied"}}),
    )
    .await;
    // Remove only the uniquely named test trigger/function before assertions.
    sqlx::query(sqlx::AssertSqlSafe(format!("drop trigger {name} on resource_batch_round_member")))
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("drop function {name}()")))
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["status"], "failed");
    assert_eq!(outcome["error"]["code"], "permission_denied");
    let stored: String = sqlx::query_scalar("select status from resource_operation where id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(stored, "failed");
    f.drain().await;
    let after = f.fetch(&planned).await;
    assert_eq!(admission(&after, 1)["admission"], "admitted");
}

#[sqlx::test]
async fn stop_preserves_admitted_work_and_persists_on_replay(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, input) = f.create(2, 1).await;
    f.action(&planned, "confirm").await;
    f.drain().await;
    let current = f.fetch(&planned).await;
    assert_eq!(admission(&current, 0)["admission"], "admitted");
    assert_eq!(admission(&current, 1)["admission"], "pending");
    f.action(&current, "stop").await;
    let restarted = common::internal_router(f.pool.clone(), TOKEN);
    let (status, body) = common::request_with_bearer(
        &restarted,
        "/internal/resource-operations/pending",
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "restarted drain: {body}");
    let stopped = f.fetch(&planned).await;
    assert_eq!(stopped["rounds"][0]["state"], "stopped");
    assert_eq!(admission(&stopped, 0)["admission"], "admitted");
    assert_eq!(admission(&stopped, 1)["admission"], "pending");
    assert_eq!(stopped["items"][0]["attempts"][0]["ticket"]["status"], "queued");
    let (status, replay) =
        common::request(&f.api, "POST", &f.base(), Some(&f.cookie), Some(input)).await;
    assert!(status.is_success(), "replay: {status} {replay}");
    assert_eq!(replay["id"], stopped["id"]);
    assert_eq!(replay["revision"], stopped["revision"]);
    assert_eq!(replay["rounds"], stopped["rounds"]);
}

#[sqlx::test]
async fn revoked_scope_is_a_durable_denial_not_a_lost_item(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 2).await;
    sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2 and operation='create_1'")
        .bind(f.principal).bind(f.source).execute(&f.pool).await.expect("scope revoked");
    f.action(&planned, "confirm").await;
    f.drain().await;
    let after = f.fetch(&planned).await;
    assert_eq!(after["items"].as_array().expect("items").len(), 2);
    assert_eq!(admission(&after, 0)["admission"], "admitted");
    assert_eq!(admission(&after, 1)["admission"], "denied");
    assert_eq!(admission(&after, 1)["denial_code"], "permission_denied");
    assert_eq!(after["items"][1]["attempts"][0]["ticket"]["status"], "planned");
    f.drain().await;
    let repeated = f.fetch(&planned).await;
    assert_eq!(admission(&repeated, 1), admission(&after, 1));
    assert_eq!(repeated["revision"], after["revision"]);
}

#[sqlx::test]
async fn mixed_requests_keep_failures_and_retry_requires_original_intent(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    sqlx::query("delete from resource_operation_grant where principal_id=$1 and source_id=$2 and operation='create_1'")
        .bind(f.principal).bind(f.source).execute(&f.pool).await.expect("revoke one scope");
    let allowed = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create","preconditions":{"version":null,"expectations":{}},"values":{"name":"allowed"}});
    let denied = json!({"target":f.target(),"operation":"create_1","required_guarantee":"create","preconditions":{"version":null,"expectations":{}},"values":{"name":"original"}});
    let input = json!({"idempotency_key":format!("mixed-{}",f.name),"concurrency":1,"items":[
        {"kind":"request","request":allowed,"observation_id":null},
        {"kind":"request","request":denied,"observation_id":null}
    ]});
    let (status, batch) =
        common::request(&f.api, "POST", &f.base(), Some(&f.cookie), Some(input.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    let saved = f.fetch(&batch).await;
    assert_eq!(saved["items"].as_array().expect("items").len(), 2);
    assert!(saved["items"][0]["attempts"][0]["operation_id"].is_string());
    let ticket = &saved["items"][0]["attempts"][0]["ticket"];
    assert_eq!(ticket["guarantee"], "create");
    assert_eq!(ticket["plan"]["guarantee"], "create");
    assert_eq!(ticket["plan"]["serialization"], "none");
    assert_eq!(ticket["plan"]["limitations"], json!([]));
    assert_eq!(ticket["plan"]["allowed_attributes"], json!(["name"]));
    assert_eq!(ticket["plan"]["preconditions"]["expectations"], json!({}));
    assert_eq!(ticket["plan"]["changes"][0]["after"], "allowed");
    assert_eq!(saved["items"][1]["attempts"][0]["planning_failure"], "permission_denied");
    assert!(saved["items"][1]["attempts"][0]["operation_id"].is_null());
    let mut changed = input.clone();
    changed["concurrency"] = json!(2);
    let (status, _) =
        common::request(&f.api, "POST", &f.base(), Some(&f.cookie), Some(changed)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let stopped = f.action(&saved, "stop").await;
    sqlx::query("insert into resource_operation_grant (principal_id,source_id,resource_type,operation,target,external_ids,attributes) values ($1,$2,'user','create_1','collection',array[]::text[],array['name']::text[])")
        .bind(f.principal).bind(f.source).execute(&f.pool).await.expect("restore scope");
    let mut altered = denied.clone();
    altered["values"]["name"] = json!("changed");
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"intent-retry",
        "items":[{"item_id":saved["items"][1]["id"],"planning":{"request":altered,"observation_id":null}}]});
    let path = format!("{}/retry", f.path(&batch));
    let (status, _) =
        common::request(&f.api, "POST", &path, Some(&f.cookie), Some(retry.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let mut exact = retry;
    exact["items"][0]["planning"]["request"] = denied;
    let (status, retried) =
        common::request(&f.api, "POST", &path, Some(&f.cookie), Some(exact)).await;
    assert_eq!(status, StatusCode::CREATED, "{retried}");
    assert_eq!(retried["items"][1]["attempts"].as_array().expect("attempts").len(), 2);
    assert_eq!(retried["items"][1]["attempts"][0]["planning_failure"], "permission_denied");
    assert!(retried["items"][1]["attempts"][1]["operation_id"].is_string());
    assert_eq!(retried["rounds"][1]["state"], "planned");
}

#[sqlx::test]
async fn source_pin_drift_prevents_replacement(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    sqlx::query("update source set updated_at=updated_at+interval '1 second' where id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .expect("change source pin");
    let denied = f.action(&planned, "confirm").await;
    assert_eq!(admission(&denied, 0)["admission"], "denied");
    assert_eq!(admission(&denied, 0)["denial_code"], "conflict");
    assert_eq!(denied["items"][0]["attempts"][0]["ticket"]["status"], "planned");
    assert_eq!(denied["rounds"][0]["state"], "completed");

    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("replacement-{}", f.name),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "replacement: {replacement}");
    let retry = json!({"revision":denied["revision"],"idempotency_key":"replace-stale",
        "items":[{"item_id":denied["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let path = format!("{}/retry", f.path(&planned));
    let (status, body) = common::request(&f.api, "POST", &path, Some(&f.cookie), Some(retry)).await;
    assert_eq!(status, StatusCode::CONFLICT, "retry must not cross source revisions: {body}");
    let after = f.fetch(&planned).await;
    assert_eq!(after["items"][0]["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(after["rounds"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn unadmitted_planned_operation_allows_same_pinned_replacement(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let stopped = f.action(&planned, "stop").await;
    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("fresh-replacement-{}",f.name),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"replace-planned",
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let (status, next) = common::request(
        &f.api,
        "POST",
        &format!("{}/retry", f.path(&planned)),
        Some(&f.cookie),
        Some(retry),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    assert_eq!(next["items"][0]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(next["items"][0]["attempts"][1]["operation_id"], replacement["id"]);
}

#[sqlx::test]
async fn action_pin_drift_prevents_planned_replacement(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let stopped = f.action(&planned, "stop").await;
    let action: String = sqlx::query_scalar("select m.resource_spec #>> '{types,0,operations,0,action}' from plugin_manifest m join source s on s.kind=m.name where s.id=$1 and m.kind='provider'")
        .bind(f.source).fetch_one(&f.pool).await.unwrap();
    sqlx::query("update plugin_manifest set inputs_schema=inputs_schema || '{\"x-pin-revision\":true}'::jsonb where kind='action' and name=$1")
        .bind(action).execute(&f.pool).await.unwrap();
    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("pin-replacement-{}",f.name),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"pin-drift-retry",
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let (status, _) = common::request(
        &f.api,
        "POST",
        &format!("{}/retry", f.path(&planned)),
        Some(&f.cookie),
        Some(retry),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn planned_replacement_rejects_an_existing_lease(pool: PgPool) {
    reject_planned_replacement_with_an_existing_slot(pool, "lease").await;
}

#[sqlx::test]
async fn planned_replacement_rejects_an_existing_guard(pool: PgPool) {
    reject_planned_replacement_with_an_existing_slot(pool, "guard").await;
}

/// A stopped planned item cannot be replaced while its operation still holds a
/// lease or an object guard. Each mode owns its case, so one database holds one
/// fixture and no other batch can enter its drain scope.
async fn reject_planned_replacement_with_an_existing_slot(pool: PgPool, mode: &str) {
    let f = Fixture::new(pool).await;
    let (planned, _) = f.create(1, 1).await;
    let stopped = f.action(&planned, "stop").await;
    let id = operation(&planned, 0);
    let lease = Uuid::new_v4();
    if mode == "lease" {
        sqlx::query("update resource_operation set lease_id=$2 where id=$1")
            .bind(id)
            .bind(lease)
            .execute(&f.pool)
            .await
            .unwrap();
    } else {
        sqlx::query("insert into resource_object_effect_guard(source_id,resource_type,external_id,identity_digest,operation_id,lease_id,status) values($1,'user','held',sha256(convert_to('user','UTF8') || decode('00','hex') || convert_to('held','UTF8')),$2,$3,'running')")
            .bind(f.source).bind(id).bind(lease).execute(&f.pool).await.unwrap();
    }
    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("{mode}-replacement-{}",f.name),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let retry = json!({"revision":stopped["revision"],"idempotency_key":format!("{mode}-retry"),
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let (status, _) = common::request(
        &f.api,
        "POST",
        &format!("{}/retry", f.path(&planned)),
        Some(&f.cookie),
        Some(retry),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{mode}");
}

#[sqlx::test]
async fn stopped_unstarted_attempt_retries_once_and_needs_new_confirmation(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 1).await;
    f.action(&planned, "confirm").await;
    let current = f.fetch(&planned).await;
    assert_eq!(admission(&current, 1)["admission"], "pending");
    let stopped = f.action(&current, "stop").await;
    let denied = json!({"revision":stopped["revision"],"idempotency_key":"replace-admitted",
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":Uuid::new_v4()}]});
    let (status, _) = common::request(
        &f.api,
        "POST",
        &format!("{}/retry", f.path(&planned)),
        Some(&f.cookie),
        Some(denied),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let original_attempt = stopped["items"][1]["attempts"][0]["id"].clone();
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"retry-unstarted",
        "items":[{"item_id":stopped["items"][1]["id"]}]});
    let path = format!("{}/retry", f.path(&planned));
    let (status, next) =
        common::request(&f.api, "POST", &path, Some(&f.cookie), Some(retry.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    assert_eq!(next["rounds"].as_array().expect("rounds").len(), 2);
    assert_eq!(next["rounds"][1]["state"], "planned");
    assert_eq!(next["rounds"][1]["members"][0]["attempt_id"], original_attempt);
    assert_eq!(next["items"][1]["attempts"].as_array().expect("attempts").len(), 1);
    let (status, replay) =
        common::request(&f.api, "POST", &path, Some(&f.cookie), Some(retry)).await;
    assert_eq!(status, StatusCode::CREATED, "{replay}");
    assert_eq!(replay["rounds"], next["rounds"]);
    assert_eq!(replay["revision"], next["revision"]);
    f.drain().await;
    let before = f.fetch(&planned).await;
    assert_eq!(before["rounds"][1]["members"][0]["admission"], "pending");
    assert_eq!(before["items"][1]["attempts"][0]["ticket"]["status"], "planned");
    let (status, confirmed) = common::request(
        &f.api,
        "POST",
        &format!("{}/confirm", f.path(&planned)),
        Some(&f.cookie),
        Some(json!({"revision":before["revision"],"round_id":before["rounds"][1]["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{confirmed}");
    // The first round's queued work still occupies the only slot.
    assert_eq!(confirmed["rounds"][1]["state"], "confirmed");
    assert_eq!(confirmed["rounds"][1]["members"][0]["admission"], "pending");
}

#[sqlx::test]
async fn admitted_planned_attempt_cannot_be_reused_or_replaced(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let round = Uuid::parse_str(planned["rounds"][0]["id"].as_str().expect("round id")).unwrap();
    // Construct an inconsistent durable state without bypassing database fences.
    sqlx::query("update resource_batch_round set state='confirmed',confirmed_at=clock_timestamp() where id=$1")
        .bind(round).execute(&f.pool).await.expect("confirm round");
    sqlx::query("update resource_batch_round_member set admission='admitted',decided_at=clock_timestamp() where round_id=$1")
        .bind(round).execute(&f.pool).await.expect("mark admitted");
    let stopped = f.action(&planned, "stop").await;
    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(
            json!({"idempotency_key":format!("admitted-replacement-{}",f.name),"request":request}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let replacement = Uuid::parse_str(replacement["id"].as_str().unwrap()).unwrap();
    for replacement in [None, Some(replacement)] {
        let retry = json!({"revision":stopped["revision"],"idempotency_key":format!("admitted-{replacement:?}"),
            "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement}]});
        let (status, _) = common::request(
            &f.api,
            "POST",
            &format!("{}/retry", f.path(&planned)),
            Some(&f.cookie),
            Some(retry),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    assert_eq!(f.fetch(&planned).await["rounds"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn admitted_retryable_failure_accepts_owner_validated_replacement(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let confirmed = f.action(&planned, "confirm").await;
    assert_eq!(admission(&confirmed, 0)["admission"], "admitted");
    let stopped = f.action(&confirmed, "stop").await;
    sqlx::query("update resource_operation set status='failed',error='{\"code\":\"conflict\"}'::jsonb,completed_at=clock_timestamp() where id=$1 and status='queued'")
        .bind(operation(&stopped, 0)).execute(&f.pool).await.expect("non-applied failure");
    let request = json!({"target":f.target(),"operation":"create_0","required_guarantee":"create",
        "values":{},"preconditions":{"version":null,"expectations":{}}});
    let (status, replacement) = common::request(
        &f.api,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("failed-replacement-{}", f.name),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{replacement}");
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"retry-failed",
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let (status, next) = common::request(
        &f.api,
        "POST",
        &format!("{}/retry", f.path(&planned)),
        Some(&f.cookie),
        Some(retry),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    assert_eq!(next["items"][0]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(next["items"][0]["attempts"][0]["ticket"]["status"], "failed");
    assert_eq!(next["items"][0]["attempts"][1]["operation_id"], replacement["id"]);
    assert_eq!(next["rounds"][1]["state"], "planned");
}

#[sqlx::test]
async fn unknown_or_succeeded_attempt_cannot_be_replaced(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(2, 2).await;
    f.action(&planned, "confirm").await;
    let confirmed = f.fetch(&planned).await;
    let stopped = f.action(&confirmed, "stop").await;
    for n in 0..2 {
        let id = operation(&stopped, n);
        let running = sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '1 hour' where id=$1 and status='queued'")
            .bind(id).bind(Uuid::new_v4()).execute(&f.pool).await.expect("running");
        assert_eq!(running.rows_affected(), 1);
        if n == 0 {
            sqlx::query("update resource_operation set status='unknown',error='{\"code\":\"effect_unknown\"}'::jsonb,completed_at=clock_timestamp() where id=$1")
                .bind(id).execute(&f.pool).await.expect("unknown");
        } else {
            sqlx::query("update resource_operation set status='succeeded',result='{\"status\":\"applied\",\"resource\":null,\"changed_attributes\":[]}'::jsonb,completed_at=clock_timestamp() where id=$1")
                .bind(id).execute(&f.pool).await.expect("succeeded");
        }
    }
    for n in 0..2 {
        let retry = json!({"revision":stopped["revision"],"idempotency_key":format!("terminal-{n}"),
            "items":[{"item_id":stopped["items"][n]["id"],"replacement_operation_id":Uuid::new_v4()}]});
        let (status, _) = common::request(
            &f.api,
            "POST",
            &format!("{}/retry", f.path(&planned)),
            Some(&f.cookie),
            Some(retry),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "item {n}");
    }
    let after = f.fetch(&planned).await;
    assert_eq!(after["rounds"].as_array().expect("rounds").len(), 1);
}

#[sqlx::test]
async fn ownership_source_and_revision_fence_batch_controls(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (planned, _) = f.create(1, 1).await;
    let other_cookie = common::authenticated_cookie(&f.api, &f.pool, "urm-admin").await;
    let (status, _) =
        common::request(&f.api, "GET", &f.path(&planned), Some(&other_cookie), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let other_name = format!("other-{}", common::unique_suffix());
    common::insert_source(&f.pool, &other_name).await;
    let other_path = format!(
        "/api/sources/{other_name}/resources/batches/{}",
        planned["id"].as_str().expect("batch id")
    );
    let (status, _) = common::request(&f.api, "GET", &other_path, Some(&f.cookie), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let revision = planned["revision"].as_i64().expect("revision");
    let (status, _) = common::request(
        &f.api,
        "POST",
        &format!("{}/confirm", f.path(&planned)),
        Some(&f.cookie),
        Some(json!({"revision":revision+1,"round_id":planned["rounds"][0]["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let after = f.fetch(&planned).await;
    assert_eq!(after["revision"], planned["revision"]);
    assert_eq!(after["rounds"][0]["state"], "planned");
}
