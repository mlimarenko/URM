//! A destructive directory delete of a registry identity is admitted only
//! without a live access obligation, and only a proven completion retires it.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

mod common;
#[path = "common/lock_queue.rs"]
mod lock_queue;

const TOKEN: &str = "directory-delete-operation-token-0123456789";

struct Fixture {
    pool: PgPool,
    internal: Router,
    actor: Uuid,
    source: Uuid,
    wrapper: Value,
}

/// The canonical pinned provider spec: `serde_json::to_value` of the parsed
/// contract, which is what the operation row must carry for authorization.
fn provider_spec() -> Value {
    json!({
        "version": 1,
        "probe": false,
        "types": [{
            "name": "user",
            "title": "Users",
            "identity_attribute": "id",
            "read": {"list": false, "get": true, "search": false},
            "attributes": [{
                "name": "id", "title": "ID", "value_type": "string",
                "mutation_class": "protected", "mutable": false, "nullable": false,
                "visibility": "public"
            }],
            "operations": [{
                "name": "delete", "action": "directory.delete_object",
                "permission": "people.manage", "target": "object",
                "effect": "destructive", "idempotency": "unsafe",
                "guarantee": "backend_atomic", "managed_by": "resource",
                "attributes": [], "expectation_attributes": [],
                "secret_attributes": [], "security_attributes": [],
                "destination": "none", "destination_effect": "none"
            }]
        }]
    })
}

/// The pinned `plugin_manifest` action, exactly as `action_pin` serializes it.
async fn pin(pool: &PgPool, name: &str) -> Value {
    let pins: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('name',name,'package',package,'content_digest',content_digest,\
         'inputs_schema',inputs_schema,'outputs_schema',outputs_schema,'form_check',false,'undo',null) \
         from plugin_manifest where kind='action' and name=$1",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(pins.len(), 1, "one action owner for {name}");
    pins.into_iter().next().unwrap()
}

async fn fixture(pool: PgPool) -> Fixture {
    let public = common::router_with_fixture_pool(pool.clone()).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (_cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let spec = provider_spec();
    let updated = sqlx::query(
        "update plugin_manifest set resource_spec=$1 \
         where package='test-source-fixture' and kind='provider' and name='directory.ldap'",
    )
    .bind(&spec)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1, "fixture provider descriptor owner");
    common::register_action(
        &pool,
        "test-source-fixture",
        "directory.delete_object",
        json!({"type":"object"}),
    )
    .await;
    common::register_action(
        &pool,
        "directory-delete-wrapper",
        "resource.execute",
        json!({"type":"object"}),
    )
    .await;
    let source = common::insert_source_with_config(
        &pool,
        &format!("directory-delete-{}", common::unique_suffix()),
        json!({"allow_writes":true}),
    )
    .await;
    let wrapper = pin(&pool, "resource.execute").await;
    Fixture { pool, internal, actor, source, wrapper }
}

async fn create_person(f: &Fixture) -> Uuid {
    sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'delete clearance') returning id")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn create_group(f: &Fixture) -> Uuid {
    sqlx::query_scalar(
        "insert into directory_group(source_id,external_id) values($1,$2) returning id",
    )
    .bind(f.source)
    .bind(Uuid::new_v4().to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

/// A live resolved registry identity with its canonical UUID locator.
async fn create_account(f: &Fixture, person: Option<Uuid>) -> (Uuid, String) {
    let external = Uuid::new_v4().to_string();
    let id: Uuid = sqlx::query_scalar(
        "insert into account(source_id,person_id,external_id) values($1,$2,$3) returning id",
    )
    .bind(f.source)
    .bind(person)
    .bind(&external)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    (id, external)
}

/// One queued delete for the exact target, bound and scoped like the planner
/// writes it; nothing here disables a guard, fence or trigger.
async fn queue(f: &Fixture, external: &str) -> Uuid {
    let operation = Uuid::new_v4();
    let temporal = format!("directory-delete-{operation}");
    let workflow = format!("resource-operation/{operation}");
    let request = json!({
        "target": {"kind":"object","ref":{
            "source_id": f.source, "resource_type": "user", "external_id": external
        }},
        "operation": "delete",
        "required_guarantee": "backend_atomic",
        "preconditions": {"version": "20260101000000.000000Z#000000#000#000000"}
    });
    let action = pin(&f.pool, "directory.delete_object").await;
    sqlx::query(
        "insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,\
         safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,\
         action_pin,wrapper_pin,status,temporal_run_id,temporal_workflow_id) \
         values($1,$2,$3,$4,$1::text,'{}'::jsonb,(select updated_at from source where id=$3),\
         'test-source-fixture','directory.ldap',$5,$6,$7,$8,'queued',$9,$10)",
    )
    .bind(operation)
    .bind(f.actor)
    .bind(f.source)
    .bind(&request)
    .bind(common::TEST_CONTENT_DIGEST)
    .bind(provider_spec())
    .bind(&action)
    .bind(&f.wrapper)
    .bind(&temporal)
    .bind(&workflow)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) \
         values($1,$2,'user','delete','object',array[$3],'{}') \
         on conflict (principal_id,source_id,resource_type,operation,target,scope,container_type) \
         do update set external_ids=resource_operation_grant.external_ids||excluded.external_ids",
    )
    .bind(f.actor)
    .bind(f.source)
    .bind(external)
    .execute(&f.pool)
    .await
    .unwrap();
    operation
}

/// Bind a queued operation to a fresh run/step/attempt, exactly like the worker
/// path does, and return the step the claim must present.
async fn prepare_claim(f: &Fixture, operation: Uuid) -> Uuid {
    let temporal = format!("directory-delete-{operation}");
    let workflow = format!("resource-operation/{operation}");
    let inputs = json!({"operation_id": operation});
    let run: Uuid = sqlx::query_scalar(
        "insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,source_id,is_dry_run) \
         values($1,$2,'urm.resource-operation','running',now(),$3,false) returning id",
    )
    .bind(&workflow)
    .bind(&temporal)
    .bind(f.source)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let step: Uuid = sqlx::query_scalar(
        "insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) \
         values($1,'operation','execution','resource.execute',1,$2) returning id",
    )
    .bind(run)
    .bind(&inputs)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,inputs,open_fingerprint) \
         values($1,1,1,'running',now(),$2,sha256(convert_to($2::jsonb::text,'UTF8')))",
    )
    .bind(step)
    .bind(&inputs)
    .execute(&f.pool)
    .await
    .unwrap();
    step
}

async fn submit_claim(
    internal: &Router,
    operation: Uuid,
    step: Uuid,
    wrapper: Value,
) -> (StatusCode, Value) {
    let temporal = format!("directory-delete-{operation}");
    common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/claim"),
        Some(TOKEN),
        json!({"operation_id":operation,"step_id":step,"attempt":1,"pin":wrapper}),
    )
    .await
}

async fn claim(f: &Fixture, operation: Uuid) -> (StatusCode, Value) {
    let step = prepare_claim(f, operation).await;
    submit_claim(&f.internal, operation, step, f.wrapper.clone()).await
}

async fn complete(
    f: &Fixture,
    operation: Uuid,
    lease: &Value,
    result: Value,
    error: Value,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/resource-operations/{operation}/complete"),
        Some(TOKEN),
        json!({"lease_id":lease,"result":result,"error":error}),
    )
    .await
}

async fn operation_outcome(f: &Fixture, operation: Uuid) -> (String, Option<Uuid>, Value) {
    sqlx::query_as("select status,lease_id,error from resource_operation where id=$1")
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn guard_rows(f: &Fixture, operation: Uuid) -> i64 {
    sqlx::query_scalar("select count(*) from resource_object_effect_guard where operation_id=$1")
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn guard_status(f: &Fixture, operation: Uuid) -> String {
    sqlx::query_scalar("select status from resource_object_effect_guard where operation_id=$1")
        .bind(operation)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn retired_operation(f: &Fixture, target: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("select directory_retirement_operation_id from account where id=$1")
        .bind(target)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn retired_at(f: &Fixture, target: Uuid) -> Option<String> {
    sqlx::query_scalar("select directory_retired_at::text from account where id=$1")
        .bind(target)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[sqlx::test]
async fn live_access_obligations_fail_the_delete_before_claim_acquires(pool: PgPool) {
    let f = fixture(pool).await;
    let person = create_person(&f).await;
    let group = create_group(&f).await;
    for obligation in ["outstanding", "pending", "managed", "adopted"] {
        let (target, external) = create_account(&f, Some(person)).await;
        let grant = match obligation {
            "outstanding" => {
                "insert into access_grant(person_id,account_id,group_id,apply_state,ownership,provider_receipt) \
                 values($1,$2,$3,'recorded','unknown','{}'::jsonb)"
            }
            "pending" => {
                "insert into access_grant(person_id,account_id,group_id,apply_state,ownership,revoked_at,revoke_reason,provider_receipt) \
                 values($1,$2,$3,'pending','unknown',now(),'manual','{}'::jsonb)"
            }
            "managed" => {
                "insert into access_grant(person_id,account_id,group_id,apply_state,ownership,revoked_at,revoke_reason,provider_receipt) \
                 values($1,$2,$3,'applied','urm',now(),'manual','{}'::jsonb)"
            }
            _ => {
                "insert into access_grant(person_id,account_id,group_id,apply_state,ownership,revoked_at,revoke_reason,provider_receipt) \
                 values($1,$2,$3,'applied','adopted',now(),'manual','{}'::jsonb)"
            }
        };
        sqlx::query(grant).bind(person).bind(target).bind(group).execute(&f.pool).await.unwrap();
        let operation = queue(&f, &external).await;
        let (status, body) = claim(&f, operation).await;
        assert_eq!(status, StatusCode::CONFLICT, "{obligation}: {body}");
        let (state, lease, error) = operation_outcome(&f, operation).await;
        assert_eq!(state, "failed", "{obligation}: the claim fails the operation");
        assert!(lease.is_none(), "{obligation}: no lease is issued");
        assert_eq!(error["code"], "conflict", "{obligation}: obligation refusal code");
        assert_eq!(guard_rows(&f, operation).await, 0, "{obligation}: no object guard");
        assert!(retired_operation(&f, target).await.is_none(), "{obligation}");
    }
}

#[sqlx::test]
async fn clean_delete_retires_once_and_replays_the_same_completion(pool: PgPool) {
    let f = fixture(pool).await;
    let person = create_person(&f).await;
    let group = create_group(&f).await;
    let (target, external) = create_account(&f, Some(person)).await;
    // A revoked, settled obligation keeps its history and does not block.
    let grant: Uuid = sqlx::query_scalar(
        "insert into access_grant(id,person_id,account_id,group_id,apply_state,ownership,revoked_at,revoke_reason,provider_receipt) \
         values($1,$2,$3,$4,'recorded','unknown',now(),'manual','{}'::jsonb) returning id",
    )
    .bind(Uuid::new_v4())
    .bind(person)
    .bind(target)
    .bind(group)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let operation = queue(&f, &external).await;
    let (status, claimed) = claim(&f, operation).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["state"], "execute");
    let lease = claimed["lease_id"].clone();
    assert_eq!(guard_rows(&f, operation).await, 1, "the claim holds the object guard");
    let (status, completion) =
        complete(&f, operation, &lease, json!({"status":"applied"}), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    assert_eq!(completion["status"], "succeeded");
    assert_eq!(retired_operation(&f, target).await, Some(operation));
    let settled_at = retired_at(&f, target).await.expect("the target is retired");
    let kept: (Uuid, Uuid, Uuid, bool) = sqlx::query_as(
        "select id,person_id,account_id,revoked_at is not null from access_grant where id=$1",
    )
    .bind(grant)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(kept, (grant, person, target, true), "history is preserved");
    assert_eq!(guard_rows(&f, operation).await, 0, "a proven success releases the guard");
    let (status, replay) =
        complete(&f, operation, &lease, json!({"status":"applied"}), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay, completion, "replay is stable");
    assert_eq!(retired_at(&f, target).await.as_deref(), Some(settled_at.as_str()));
    let (status, _) =
        complete(&f, operation, &json!(Uuid::new_v4()), json!({"status":"applied"}), Value::Null)
            .await;
    assert_eq!(status, StatusCode::CONFLICT, "another lease is not this completion");
    assert_eq!(retired_at(&f, target).await.as_deref(), Some(settled_at.as_str()));
    // A settled identity is no longer a deletable target, and its retirement
    // keeps naming the one operation that proved the effect.
    let second = queue(&f, &external).await;
    let (status, refused) = claim(&f, second).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(retired_operation(&f, target).await, Some(operation));
}

#[sqlx::test]
async fn unproven_outcomes_and_foreign_identities_never_retire(pool: PgPool) {
    let f = fixture(pool).await;

    let (unknown_target, unknown_external) = create_account(&f, None).await;
    let unknown_operation = queue(&f, &unknown_external).await;
    let (status, claimed) = claim(&f, unknown_operation).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, completion) = complete(
        &f,
        unknown_operation,
        &claimed["lease_id"],
        Value::Null,
        json!({"code":"effect_unknown"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    assert_eq!(completion["status"], "unknown");
    assert_eq!(guard_status(&f, unknown_operation).await, "unknown");
    assert!(
        retired_operation(&f, unknown_target).await.is_none(),
        "an unproven effect never retires"
    );

    let (failed_target, failed_external) = create_account(&f, None).await;
    let failed_operation = queue(&f, &failed_external).await;
    let (status, claimed) = claim(&f, failed_operation).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, completion) = complete(
        &f,
        failed_operation,
        &claimed["lease_id"],
        Value::Null,
        json!({"code":"permission_denied"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    assert_eq!(completion["status"], "failed");
    assert_eq!(guard_rows(&f, failed_operation).await, 0);
    assert!(retired_operation(&f, failed_target).await.is_none());

    let (other_target, other_external) = create_account(&f, None).await;
    let other_operation = queue(&f, &other_external).await;
    let (status, claimed) = claim(&f, other_operation).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let foreign = json!({"status":"applied","resource":{
        "ref":{"source_id":f.source,"resource_type":"user","external_id":unknown_external},
        "attributes":{"id":unknown_external},
        "freshness":{"origin":"live","observed_at":"2026-01-01T00:00:00Z"}
    }});
    let (status, completion) =
        complete(&f, other_operation, &claimed["lease_id"], foreign, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    assert_eq!(completion["status"], "unknown", "a foreign identity is not this target's effect");
    assert!(retired_operation(&f, other_target).await.is_none());
    assert!(retired_operation(&f, unknown_target).await.is_none());
}

/// Backends waiting on an advisory lock of this test database: the claim shows
/// up here once it reaches the source snapshot barrier.
async fn waiting_on_advisory(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "select count(*) from pg_locks l join pg_stat_activity a on a.pid=l.pid \
         where a.datname=current_database() and l.locktype='advisory' and not l.granted",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Granted shared row locks on `source`, i.e. the lock `lock_source_provider`
/// takes. The inverted order held it while waiting for the barrier, which
/// deadlocked the sync writer that owns the barrier and rewrites the row.
async fn source_row_share_locks(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "select count(*) from pg_locks l join pg_stat_activity a on a.pid=l.pid \
         where a.datname=current_database() and l.locktype='relation' \
           and l.relation='source'::regclass and l.mode='RowShareLock' and l.granted",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn wait_until_claim_waits_on_barrier(pool: &PgPool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while waiting_on_advisory(pool).await == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the claim never reached the snapshot barrier"
        );
        tokio::task::yield_now().await;
    }
}

/// A real sync batch owns the exclusive source barrier and later rewrites the
/// source row. The claim must already hold that barrier before it takes the
/// source/provider rows; otherwise the two transactions wait on each other and
/// PostgreSQL aborts one of them.
#[sqlx::test]
async fn destructive_claim_takes_the_snapshot_barrier_before_the_source_row(pool: PgPool) {
    let f = fixture(pool).await;
    let (target, external) = create_account(&f, None).await;
    let operation = queue(&f, &external).await;
    let step = prepare_claim(&f, operation).await;
    let temporal = format!("directory-delete-{operation}");

    // Stop the sync batch inside `begin_sync` after it owns the barrier: its
    // account upsert waits for this held row.
    let mut gate = f.pool.begin().await.unwrap();
    sqlx::query("select id from account where id=$1 for update")
        .bind(target)
        .fetch_one(&mut *gate)
        .await
        .unwrap();
    let gate_pid: i32 =
        sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *gate).await.unwrap();

    let internal = f.internal.clone();
    let source = f.source;
    let syncing = tokio::spawn({
        let internal = internal.clone();
        let external = external.clone();
        async move {
            common::request_with_bearer_and_body(
                &internal,
                "POST",
                "/internal/sync/people",
                Some(TOKEN),
                json!({"source_id":source,
                    "accounts":[{"external_id":external,"locator_dn":"cn=delete,dc=test",
                        "attributes":{},"manager_external_id":null}],
                    "groups":[],"memberships":[]}),
            )
            .await
        }
    });
    lock_queue::blocked_writers(&f.pool, gate_pid, 1).await;

    let wrapper = f.wrapper.clone();
    let claiming = tokio::spawn(async move {
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/runs/{temporal}/resource-operations/claim"),
            Some(TOKEN),
            json!({"operation_id":operation,"step_id":step,"attempt":1,"pin":wrapper}),
        )
        .await
    });

    wait_until_claim_waits_on_barrier(&f.pool).await;
    assert_eq!(
        source_row_share_locks(&f.pool).await,
        0,
        "the claim takes the source row before the snapshot barrier"
    );
    gate.rollback().await.unwrap();

    let (synced, claimed) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        (syncing.await.unwrap(), claiming.await.unwrap())
    })
    .await
    .expect("sync and claim must not deadlock");
    assert_eq!(synced.0, StatusCode::OK, "sync must commit: {}", synced.1);
    assert_eq!(claimed.0, StatusCode::OK, "claim must proceed: {}", claimed.1);
    assert_eq!(claimed.1["state"], "execute");
    assert_eq!(guard_rows(&f, operation).await, 1);
    assert!(retired_operation(&f, target).await.is_none(), "a claim is not a settlement");
}
