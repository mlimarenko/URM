//! Whole-run payload erasure against a real isolated Postgres.
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use std::time::Duration;
mod common;
#[path = "common/lock_queue.rs"]
mod lock_queue;
#[path = "run_payload_cleanup/regressions.rs"]
mod regressions;
use lock_queue::blocked_writers;
const TOKEN: &str = "cleanup-fixture-token-0123456789abcdef";
static FORM_DELIVERY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
type AttemptPayload = (i32, Option<String>, Option<Value>, Option<Value>, Option<Vec<u8>>);

async fn cleanup_actor(public: &Router, pool: &PgPool) -> (String, Uuid) {
    let role = format!("payload-cleaner-{}", common::unique_suffix());
    sqlx::query("insert into role(name) values ($1)")
        .bind(&role)
        .execute(pool)
        .await
        .expect("isolated role");
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name in ('runs.data.cleanup','runs.read')")
        .bind(&role).execute(pool).await.expect("explicit fixture permission");
    common::authenticated_cookie_and_principal(public, pool, &role).await
}

async fn fixture(pool: &PgPool, actor: Uuid) -> (Uuid, Uuid, Uuid, String) {
    fixture_with_delivery(pool, actor, true).await
}

async fn fixture_with_delivery(
    pool: &PgPool,
    actor: Uuid,
    delivered: bool,
) -> (Uuid, Uuid, Uuid, String) {
    let request = Uuid::new_v4();
    let temporal = format!("payload-run-{}", common::unique_suffix());
    let manifest = json!({"state":"pinned","actions":[],
        "launch_form":{"type":"object","properties":{},"additionalProperties":false},
        "launch_form_origin":{"kind":"inline"},"late_forms":{},"late_form_origins":{},"subflows":{}});
    let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,'{}',1,true,$2) returning id")
        .bind(&temporal).bind(&manifest).fetch_one(pool).await.expect("current template");
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,body,variables,execution_manifest,status,temporal_run_id,error,requested_by_principal_id) values ($1,$2,$3,1,'{}','{\"field\":\"retained-input\"}',$4,'failed',$5,'retained-error',$6)")
        .bind(request).bind(template).bind(&temporal).bind(manifest).bind(&temporal).bind(actor).execute(pool).await.expect("terminal request");
    let run:Uuid=sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,finished_at,template_run_request_id,error,template_name,template_revision) values ($1,$2,'urm.run-template','failed',now(),now(),$3,'retained-error',$4,1) returning id")
        .bind(format!("template-run-{request}")).bind(&temporal).bind(request).bind(&temporal).fetch_one(pool).await.expect("terminal run");
    let step:Uuid=sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values ($1,'output','execution','output') returning id")
        .bind(run).fetch_one(pool).await.expect("recorded step");
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,finished_at,detail,inputs,outputs,open_fingerprint) values ($1,1,2,'failed',now(),now(),'retained-detail','{}','{}',decode('42','hex')),($1,2,2,'succeeded',now(),now(),'retained-detail','{}','{}',decode('42','hex'))")
        .bind(step).execute(pool).await.expect("attempts");
    sqlx::query("insert into run_step_log(step_id,attempt,seq,at,level,message) values ($1,1,17,now(),'info','retained-log')")
        .bind(step).execute(pool).await.expect("log");
    sqlx::query("insert into run_tool_result(step_id,attempt,invocation,tool,started_at,finished_at,outcome,exit_code,stdout,stderr) values ($1,1,7,'fixture',now(),now(),'completed',0,'retained-output','retained-error')")
        .bind(step).execute(pool).await.expect("tool");
    sqlx::query("insert into run_tool_artifact(step_id,attempt,invocation,ordinal,name,content) values ($1,1,7,1,'fixture',decode('42','hex'))")
        .bind(step).execute(pool).await.expect("artifact");
    let secret = format!("owned-cleanup-{}", common::unique_suffix());
    let encrypted =
        common::test_keyring().encrypt(b"fixture-retained-value").expect("fixture encryption");
    sqlx::query("insert into secret(name,ciphertext,nonce,key_version,payload_owner_request_id) values ($1,$2,$3,$4,$5)")
        .bind(&secret).bind(&encrypted.ciphertext).bind(&encrypted.nonce).bind(encrypted.key_version).bind(request).execute(pool).await.expect("owned secret");
    sqlx::query("insert into run_form_wait(run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema,status,revision,delivery_revision,submission_id,values,outcome,input_fingerprint_ciphertext,input_fingerprint_nonce,input_fingerprint_key_version) values ($1,$2,2,$3,$4,'{}','cleared',3,$8,gen_random_uuid(),'{}','completed',$5,$6,$7)")
        .bind(run).bind(step).bind(request).bind(actor).bind(encrypted.ciphertext).bind(encrypted.nonce).bind(encrypted.key_version).bind(if delivered { 3_i64 } else { 0_i64 }).execute(pool).await.expect("cleared form");
    (run, request, step, secret)
}

async fn clean(public: &Router, cookie: &str, run: Uuid) -> StatusCode {
    common::request(
        public,
        "DELETE",
        &format!("/api/runs/{run}/data"),
        Some(cookie),
        Some(json!({"confirm_run_id":run})),
    )
    .await
    .0
}

#[tokio::test]
async fn resource_operation_exclusion_also_protects_attempt_tools() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (run, _, step, _) = fixture(&pool, actor).await;
    let source: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,'fixture','{}') returning id",
    )
    .bind(format!("retention-tools-{}", common::unique_suffix()))
    .fetch_one(&pool)
    .await
    .expect("resource source");
    sqlx::query("insert into resource_operation(requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,temporal_run_id,temporal_workflow_id,error) select $1,$2,'{}',temporal_run_id,'{}',now(),'fixture','fixture','fixture','{}','{}','{}','unknown',temporal_run_id,temporal_workflow_id,'{\"code\":\"effect_unknown\"}' from run where id=$3")
        .bind(actor).bind(source).bind(run).execute(&pool).await.expect("unknown resource effect");
    let (status, summary) =
        common::request(&public, "GET", &format!("/api/runs/{run}"), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["run"]["payload_cleanup_available"], false);
    assert_eq!(summary["run"]["payload_cleanup_unavailable_reason"], "resource_operation_retained");
    let (status, _) = common::request(
        &public,
        "DELETE",
        &format!("/api/runs/{run}/steps/{step}/tools?attempt=1"),
        Some(&cookie),
        Some(json!({"confirm_run_id":run})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let output: String = sqlx::query_scalar(
        "select stdout from run_tool_result where step_id=$1 and attempt=1 and invocation=7",
    )
    .bind(step)
    .fetch_one(&pool)
    .await
    .expect("tool output remains");
    assert_eq!(output, "retained-output");
    let intact: bool = sqlx::query_scalar("select exists(select 1 from run_tool_artifact where step_id=$1) and not exists(select 1 from run_step_tool_cleanup where step_id=$1) and not exists(select 1 from audit_event where run_id=$2 and action in ('run.tools.cleaned','run.data.cleaned'))")
        .bind(step).bind(run).fetch_one(&pool).await.expect("artifact and audit");
    assert!(intact);
}

#[tokio::test]
async fn unmaterialized_intent_also_blocks_narrow_tool_cleanup() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (run, _, _, _) = fixture(&pool, actor).await;
    let source: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,'fixture','{}') returning id",
    )
    .bind(format!("retention-intent-{}", common::unique_suffix()))
    .fetch_one(&pool)
    .await
    .expect("source");
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','plan',2,'{\"accepted\":1}') returning id")
        .bind(run).fetch_one(&pool).await.expect("step");
    sqlx::query("insert into run_tool_result(step_id,attempt,invocation,tool,started_at,finished_at,outcome,exit_code,stdout,stderr) values($1,1,1,'fixture',now(),now(),'completed',0,'keep','keep')")
        .bind(step).execute(&pool).await.expect("tool output");
    let ticket: Uuid = sqlx::query_scalar("insert into resource_read_request(source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result) values($1,now(),$2,'{}','fixture','fixture','succeeded','{\"observed\":1}') returning id")
        .bind(source).bind(actor).fetch_one(&pool).await.expect("read ticket");
    sqlx::query("insert into resource_operation_intent(id,run_id,step_id,requested_by_principal_id,source_id,intent,provider_pin,plan_action_pin,observation_id) values($1,$2,$3,$4,$5,'{}','{}','{}',$6)")
        .bind(Uuid::new_v4()).bind(run).bind(step).bind(actor).bind(source).bind(ticket).execute(&pool).await.expect("pending intent");
    let (status, _) = common::request(
        &public,
        "DELETE",
        &format!("/api/runs/{run}/steps/{step}/tools?attempt=1"),
        Some(&cookie),
        Some(json!({"confirm_run_id":run})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let kept: bool = sqlx::query_scalar("select exists(select 1 from run_tool_result where step_id=$1) and exists(select 1 from run_step where id=$1 and accepted_inputs is not null) and exists(select 1 from resource_read_request where id=$2 and result is not null) and not exists(select 1 from run_step_tool_cleanup where step_id=$1)")
        .bind(step).bind(ticket).fetch_one(&pool).await.expect("retained resources");
    assert!(kept);
}

#[tokio::test]
async fn payload_writer_and_cleanup_serialize_in_both_lock_orders() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    for cleanup_first in [false, true] {
        let (run, _, step, _) = fixture(&pool, actor).await;
        let mut blocker = pool.begin().await.expect("barrier transaction");
        let pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&mut *blocker)
            .await
            .expect("barrier backend");
        sqlx::query("select id from run where id=$1 for update")
            .bind(run)
            .fetch_one(&mut *blocker)
            .await
            .expect("parent barrier");
        let writer = {
            let internal = common::internal_router(pool.clone(), TOKEN);
            async move {
                common::request_with_bearer_and_body(&internal,"POST",&format!("/internal/journal/steps/{step}/logs"),Some(TOKEN),
                json!({"attempt":1,"lines":[{"seq":18,"at":"2026-10-07T00:00:00Z","level":"info","message":"queued payload","stream":"log"}]})).await.0
            }
        };
        let cleanup = {
            let public = public.clone();
            let cookie = cookie.clone();
            async move { clean(&public, &cookie, run).await }
        };
        let (writer, cleanup) = if cleanup_first {
            let cleanup = tokio::spawn(cleanup);
            blocked_writers(&pool, pid, 1).await;
            let writer = tokio::spawn(writer);
            (writer, cleanup)
        } else {
            let writer = tokio::spawn(writer);
            blocked_writers(&pool, pid, 1).await;
            let cleanup = tokio::spawn(cleanup);
            (writer, cleanup)
        };
        blocked_writers(&pool, pid, 2).await;
        blocker.commit().await.expect("release queued writers");
        let (writer_status, cleanup_status) =
            tokio::time::timeout(Duration::from_secs(10), async {
                (writer.await.expect("writer task"), cleanup.await.expect("cleanup task"))
            })
            .await
            .expect("both serialized requests finish");
        assert_eq!(cleanup_status, StatusCode::NO_CONTENT);
        assert_eq!(writer_status, if cleanup_first { StatusCode::GONE } else { StatusCode::OK });
        let remaining: i64 =
            sqlx::query_scalar("select count(*) from run_step_log where step_id=$1")
                .bind(step)
                .fetch_one(&pool)
                .await
                .expect("no retained log");
        assert_eq!(remaining, 0);
    }
}

#[tokio::test]
async fn cleanup_preserves_other_requests_and_shared_credentials() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, _, _, _) = fixture(&pool, actor).await;
    let (other, other_request, other_step, other_secret) = fixture(&pool, actor).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let credential = format!("shared-cleanup-{}", common::unique_suffix());
    let encrypted =
        common::test_keyring().encrypt(b"synthetic-shared-credential").expect("fixture encryption");
    sqlx::query("insert into secret(name,ciphertext,nonce,key_version) values ($1,$2,$3,$4)")
        .bind(&credential)
        .bind(encrypted.ciphertext)
        .bind(encrypted.nonce)
        .bind(encrypted.key_version)
        .execute(&pool)
        .await
        .expect("shared credential");
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    for name in [credential, other_secret] {
        assert_eq!(
            common::request_with_bearer(
                &internal,
                &format!("/internal/secrets/{name}"),
                Some(TOKEN)
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let untouched: bool = sqlx::query_scalar("select not exists(select 1 from run_payload_cleanup where run_id=$1) and exists(select 1 from run_step_log where step_id=$2) and (select variables <> '{}'::jsonb from template_run_request where id=$3)")
        .bind(other).bind(other_step).bind(other_request).fetch_one(&pool).await.expect("other payload preserved");
    assert!(untouched);
}

#[tokio::test]
async fn populated_cleanup_erases_payload_but_preserves_identity_delivery_and_owned_tombstones() {
    let _delivery = FORM_DELIVERY.lock().await;
    let _logs =
        tracing::subscriber::set_default(tracing_subscriber::fmt().with_ansi(false).finish());
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, request, step, secret) = fixture(&pool, actor).await;
    let before: Value = sqlx::query_scalar("select to_jsonb(r)-'error' from run r where id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("run snapshot");
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    let after: Value = sqlx::query_scalar("select to_jsonb(r)-'error' from run r where id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("run snapshot");
    assert!(before == after, "run identity and timestamps are preserved");
    let payload: (Value, Option<Value>, Option<String>) =
        sqlx::query_as("select variables,dry_result,error from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("request payload");
    assert_eq!(payload, (json!({}), None, None));
    let attempts:Vec<AttemptPayload>=sqlx::query_as("select attempt,detail,inputs,outputs,open_fingerprint from run_step_attempt where step_id=$1 order by attempt").bind(step).fetch_all(&pool).await.expect("attempts");
    assert_eq!(attempts, vec![(1, None, None, None, None), (2, None, None, None, None)]);
    for table in ["run_step_log", "run_tool_result", "run_tool_artifact"] {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from {table} where step_id=$1"
        )))
        .bind(step)
        .fetch_one(&pool)
        .await
        .expect("payload count");
        assert_eq!(count, 0, "{table}");
    }
    let audits:i64=sqlx::query_scalar("select count(*) from audit_event where run_id=$1 and action='run.data.cleaned' and actor_principal_id=$2").bind(run).bind(actor).fetch_one(&pool).await.expect("audit");
    assert_eq!(audits, 1);
    let internal = common::internal_router(pool.clone(), TOKEN);
    assert_eq!(
        common::request_with_bearer(&internal, &format!("/internal/secrets/{secret}"), Some(TOKEN))
            .await
            .0,
        StatusCode::GONE
    );
    let wait: (Uuid, i64, i64, bool) = sqlx::query_as(
        "select id,revision,delivery_revision,payload_removed from run_form_wait where run_id=$1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .expect("wait");
    assert_eq!((wait.1, wait.2, wait.3), (3, 3, true));
    let detail = common::get_ok(&public, &format!("/api/runs/{run}"), &cookie).await;
    assert!(detail["run"]["payload_cleaned_at"].is_string());
    assert_eq!(detail["run"]["payload_cleanup_available"], false);
    assert!(detail["run"]["payload_cleanup_unavailable_reason"].is_null());
}

#[tokio::test]
async fn cleanup_waits_for_claimed_form_delivery_and_real_ack() {
    let _delivery = FORM_DELIVERY.lock().await;
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, _, _, _) = fixture_with_delivery(&pool, actor, false).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let wait: Uuid = sqlx::query_scalar("select id from run_form_wait where run_id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("wait");
    // Claim through the real endpoint, with only this fixture due on the page.
    sqlx::query(
        "update run_form_wait set next_delivery_at=clock_timestamp()-interval '1 day' where id=$1",
    )
    .bind(wait)
    .execute(&pool)
    .await
    .expect("own fixture due first");
    let due = common::request_with_bearer(&internal, "/internal/run-forms/due", Some(TOKEN)).await;
    assert_eq!(due.0, StatusCode::OK);
    assert!(
        due.1
            .as_array()
            .expect("delivery page")
            .iter()
            .any(|item| item["wait_id"] == wait.to_string())
    );
    let lease: (time::OffsetDateTime, i64, i64) = sqlx::query_as(
        "select next_delivery_at,revision,delivery_revision from run_form_wait where id=$1",
    )
    .bind(wait)
    .fetch_one(&pool)
    .await
    .expect("claimed lease");
    assert_eq!((lease.1, lease.2), (3, 0));
    let reason: Option<String> =
        sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("eligibility");
    assert_eq!(reason.as_deref(), Some("lifecycle_pending"));
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::CONFLICT);
    assert!(sqlx::query("insert into run_payload_cleanup(run_id,output_at,output_by) values($1,clock_timestamp(),$2)")
        .bind(run).bind(actor).execute(&pool).await.is_err(), "a partial output fence must also be refused");
    let removed: bool =
        sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("cleanup marker");
    assert!(!removed);
    let data_retained: bool = sqlx::query_scalar("select exists(select 1 from run_step_log l join run_step s on s.id=l.step_id where s.run_id=$1) and exists(select 1 from run_tool_result t join run_step s on s.id=t.step_id where s.run_id=$1)")
        .bind(run).fetch_one(&pool).await.expect("retained log and outputs");
    assert!(data_retained);
    let audit_count: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where run_id=$1 and action='run.data.cleaned'",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .expect("cleanup audit count");
    assert_eq!(audit_count, 0);
    let after: (time::OffsetDateTime, i64, i64) = sqlx::query_as(
        "select next_delivery_at,revision,delivery_revision from run_form_wait where id=$1",
    )
    .bind(wait)
    .fetch_one(&pool)
    .await
    .expect("preserved lease");
    assert_eq!(lease, after);
    let due = common::request_with_bearer(&internal, "/internal/run-forms/due", Some(TOKEN)).await;
    assert!(
        !due.1
            .as_array()
            .expect("delivery page")
            .iter()
            .any(|item| item["wait_id"] == wait.to_string())
    );
    assert_eq!(
        common::request_with_bearer_and_body(
            &internal,
            "POST",
            &format!("/internal/run-forms/{wait}/ack"),
            Some(TOKEN),
            json!({"revision":3})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let reason: Option<String> =
        sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("post-ack eligibility");
    assert!(reason.is_none());
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn public_form_erasure_checks_identity_before_reporting_gone() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, _) = cleanup_actor(&public, &pool).await;
    let (owner, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (run, _, _, _) = fixture(&pool, actor).await;
    let wait: Uuid = sqlx::query_scalar("select id from run_form_wait where run_id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("wait");
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    let path = format!("/api/runs/{run}/forms/{wait}");
    for method in ["GET", "POST"] {
        let body = (method == "POST")
            .then(|| json!({"revision":3,"submission_id":Uuid::new_v4(),"values":{}}));
        assert_eq!(
            common::request(&public, method, &path, Some(&owner), body.clone()).await.0,
            StatusCode::GONE
        );
        assert_eq!(
            common::request(&public, method, &path, Some(&cookie), body).await.0,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn cleanup_requires_its_own_permission_and_confirmation() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, _, _, _) = fixture(&pool, actor).await;
    let admin = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let path = format!("/api/runs/{run}/data");
    common::assert_unauthorized(&public, "DELETE", &path).await;
    common::assert_forbidden(&public, &admin, "DELETE", &path).await;
    assert_eq!(
        common::request(
            &public,
            "DELETE",
            &path,
            Some(&cookie),
            Some(json!({"confirm_run_id":Uuid::new_v4()}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    assert_eq!(clean(&public, &cookie, Uuid::new_v4()).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn read_contract_and_delete_share_cleanup_lifecycle_blockers() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let running: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values ('running',$1,'urm.sync-source','running',now()) returning id")
        .bind(format!("cleanup-running-{}",common::unique_suffix())).fetch_one(&pool).await.expect("running fixture");
    let (pending, request, step, _) = fixture(&pool, actor).await;
    sqlx::query("insert into run_form_wait(run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema) values ($1,$2,1,$3,$4,'{}')")
        .bind(pending).bind(step).bind(request).bind(actor).execute(&pool).await.expect("unreconciled form wait");
    for (run, reason) in [(running, "running"), (pending, "lifecycle_pending")] {
        let detail = common::get_ok(&public, &format!("/api/runs/{run}"), &cookie).await;
        assert_eq!(detail["run"]["payload_cleanup_available"], false);
        assert_eq!(detail["run"]["payload_cleanup_unavailable_reason"], reason);
        assert_eq!(clean(&public, &cookie, run).await, StatusCode::CONFLICT);
    }
}

#[tokio::test]
async fn concurrent_empty_source_sync_cleanup_has_one_fence_and_one_audit() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, _) = cleanup_actor(&public, &pool).await;
    let run:Uuid=sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values ('empty',$1,'urm.sync-source','succeeded',now()) returning id")
        .bind(format!("empty-{}",common::unique_suffix())).fetch_one(&pool).await.expect("empty source-sync run");
    let (first, second) = tokio::join!(clean(&public, &cookie, run), clean(&public, &cookie, run));
    assert_eq!((first, second), (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT));
    let count: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where run_id=$1 and action='run.data.cleaned'",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .expect("one audit");
    assert_eq!(count, 1);
}

#[tokio::test]
async fn direct_sql_cannot_restore_payload_or_create_children_after_cleanup() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, request, step, secret) = fixture(&pool, actor).await;
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    let mut tx = pool.begin().await.expect("rejected mutation transaction");
    for statement in [
        "update run set error='restored' where id=$1",
        "update run_step set name='restored' where run_id=$1",
        "delete from run_step where run_id=$1",
        "update run_step_attempt set outputs='{}' where step_id in (select id from run_step where run_id=$1)",
        "delete from run_step_attempt where step_id in (select id from run_step where run_id=$1)",
        "update run_form_wait set values='{}',payload_removed=false where run_id=$1",
        "delete from run_payload_cleanup where run_id=$1",
        "insert into run_step(run_id,node_id,phase,name) values ($1,'late','execution','late')",
        "insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) select id,3,3,'running',now(),decode('42','hex') from run_step where run_id=$1",
        "insert into run_step_log(step_id,attempt,seq,at,level,message) select id,1,1,now(),'info','late' from run_step where run_id=$1",
        "insert into run_tool_result(step_id,attempt,invocation,tool,started_at,finished_at,outcome,exit_code) select id,1,1,'late',now(),now(),'completed',0 from run_step where run_id=$1",
        "insert into run_tool_artifact(step_id,attempt,invocation,ordinal,name,content) select id,1,1,1,'late',decode('42','hex') from run_step where run_id=$1",
        "insert into run_form_wait(run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema) select run_id,step_id,1,template_run_request_id,requested_by_principal_id,schema from run_form_wait where run_id=$1",
    ] {
        rejected_sql(&mut tx, statement, run).await;
    }
    rejected_sql(
        &mut tx,
        "update template_run_request set variables='{\"restored\":true}' where id=$1",
        request,
    )
    .await;
    rejected_sql(&mut tx,"update secret set ciphertext=decode('42','hex'),nonce=decode('424242424242424242424242','hex'),key_version=1 where payload_owner_request_id=$1",request).await;
    rejected_sql(&mut tx, "delete from secret where payload_owner_request_id=$1", request).await;
    rejected_sql(&mut tx,"insert into secret(name,ciphertext,nonce,key_version,payload_owner_request_id) select name,decode('42','hex'),decode('424242424242424242424242','hex'),1,$1 from secret where payload_owner_request_id=$1 on conflict(name) do nothing",request).await;
    tx.rollback().await.expect("rejected mutations leave no changes");
    let internal = common::internal_router(pool, TOKEN);
    let (status, _) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/journal/steps/{step}/secrets"),
        Some(TOKEN),
        json!({"attempt":1,"name":secret,"value":"late-fixture"}),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
}

async fn rejected_sql(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    statement: &'static str,
    id: Uuid,
) {
    sqlx::query("savepoint rejected_payload").execute(&mut **tx).await.expect("savepoint");
    let error = sqlx::query(statement)
        .bind(id)
        .execute(&mut **tx)
        .await
        .expect_err("post-fence mutation is forbidden");
    assert_eq!(
        error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR121"),
        "{statement}"
    );
    sqlx::query("rollback to savepoint rejected_payload")
        .execute(&mut **tx)
        .await
        .expect("rollback rejected mutation");
}

#[tokio::test]
async fn audit_failure_rolls_back_the_fence_and_every_erasure() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, request, step, secret) = fixture(&pool, actor).await;
    let trigger = format!("reject_cleanup_audit_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("create function {trigger}() returns trigger language plpgsql as $$ begin raise exception 'fixture audit rejected'; end; $$; create trigger {trigger} before insert on audit_event for each row when (new.run_id='{run}'::uuid and new.action='run.data.cleaned') execute function {trigger}();")))
        .execute(&pool).await.expect("narrow audit failure fixture");
    let status = clean(&public, &cookie, run).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "drop trigger {trigger} on audit_event; drop function {trigger}();"
    )))
    .execute(&pool)
    .await
    .expect("remove narrow audit fixture");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let marker: bool =
        sqlx::query_scalar("select exists(select 1 from run_payload_cleanup where run_id=$1)")
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("fence rollback");
    assert!(!marker);
    let variables: Value =
        sqlx::query_scalar("select variables from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("request rollback");
    assert_ne!(variables, json!({}));
    let logs: i64 = sqlx::query_scalar("select count(*) from run_step_log where step_id=$1")
        .bind(step)
        .fetch_one(&pool)
        .await
        .expect("log rollback");
    assert_eq!(logs, 1);
    let retained:bool=sqlx::query_scalar("select ciphertext is not null and nonce is not null and key_version is not null from secret where name=$1").bind(secret).fetch_one(&pool).await.expect("secret rollback");
    assert!(retained);
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn valid_journal_log_tool_form_and_terminal_replays_are_gone_after_cleanup() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    let (run, request, step, _) = fixture(&pool, actor).await;
    let temporal: String = sqlx::query_scalar("select temporal_run_id from run where id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("run identity");
    let wait: Uuid = sqlx::query_scalar("select id from run_form_wait where run_id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("wait identity");
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    let internal = common::internal_router(pool, TOKEN);
    for (path, body) in [
        (
            format!("/internal/runs/{temporal}/journal/open"),
            json!({"node_id":"output","phase":"execution","name":"output","attempt":1,"max_attempts":2,"started_at":"2026-10-07T00:00:00Z"}),
        ),
        (
            format!("/internal/journal/steps/{step}/attempts/1/close"),
            json!({"status":"failed","finished_at":"2026-10-07T00:00:00Z"}),
        ),
        (format!("/internal/journal/steps/{step}/logs"), json!({"attempt":1,"lines":[]})),
        (
            format!("/internal/journal/steps/{step}/tools"),
            json!({"attempt":1,"results":[{"invocation":7,"tool":"fixture","started_at":"2026-10-07T00:00:00Z","finished_at":"2026-10-07T00:00:00Z","outcome":"completed","exit_code":0,"stdout":"retained-output","stderr":"retained-error"}]}),
        ),
        (format!("/internal/runs/{run}/canceled"), json!({})),
        (format!("/internal/runs/{temporal}/forms/open"), json!({"step_id":step,"attempt":2})),
        (format!("/internal/run-forms/{wait}/complete"), json!({"revision":2})),
        (format!("/internal/template-runs/{request}/finished"), json!({"status":"failed"})),
    ] {
        assert_eq!(
            common::request_with_bearer_and_body(&internal, "POST", &path, Some(TOKEN), body)
                .await
                .0,
            StatusCode::GONE,
            "{path}"
        );
    }
    assert_eq!(
        common::request_with_bearer(&internal, &format!("/internal/run-forms/{wait}"), Some(TOKEN))
            .await
            .0,
        StatusCode::GONE
    );
}
