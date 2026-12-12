//! Defects found by independent review: reparenting, frozen dry results and lock inversion.
use super::{TOKEN, blocked_writers, clean, cleanup_actor, common, fixture};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::types::Uuid;
use std::time::Duration;

#[tokio::test]
async fn cleanup_regression_source_delete_preserves_cleaned_run_identity() {
    let (public, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let (cleaner, _) = cleanup_actor(&public, &pool).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    for erased in [false, true] {
        let name = format!("cleanup-source-{}", common::unique_suffix());
        let (status, source) = common::request(
            &public,
            "POST",
            "/api/sources",
            Some(&admin),
            Some(json!({"name":name,"kind":"directory.ldap"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let source_id: Uuid = source["id"].as_str().expect("source id").parse().expect("uuid");
        let temporal = format!("cleanup-source-run-{}", common::unique_suffix());
        let report = json!({
            "temporal_workflow_id":temporal,"temporal_run_id":temporal,
            "workflow_type":"urm.sync-source","source_id":source_id,"status":"succeeded",
            "started_at":"2026-01-01T00:00:00Z","finished_at":"2026-01-01T00:05:00Z"
        });
        assert_eq!(
            common::request_with_bearer_and_body(
                &internal,
                "POST",
                "/internal/runs",
                Some(TOKEN),
                report.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        let run: Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1")
            .bind(&temporal)
            .fetch_one(&pool)
            .await
            .expect("canonical run");
        if erased {
            assert_eq!(clean(&public, &cleaner, run).await, StatusCode::NO_CONTENT);
        }
        let snapshot = "select jsonb_build_object('source',(select to_jsonb(s) from source s where id=$1),'run',(select to_jsonb(r) from run r where id=$2),'fence',(select to_jsonb(c) from run_payload_cleanup c where run_id=$2),'audit',(select jsonb_agg(to_jsonb(a) order by id) from audit_event a where run_id=$2))";
        let before: Value = sqlx::query_scalar(snapshot)
            .bind(source_id)
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("identity before delete");
        let (status, body) = common::request_text(
            &public,
            "DELETE",
            &format!("/api/sources/{name}"),
            Some(&admin),
            None,
        )
        .await;
        let after: Value = sqlx::query_scalar(snapshot)
            .bind(source_id)
            .bind(run)
            .fetch_one(&pool)
            .await
            .expect("identity after delete");
        if erased {
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(
                body,
                "source is referenced by a payload-cleaned run; its identity must be retained"
            );
            assert_eq!(
                after, before,
                "source, complete run, fence and cleanup audit remain unchanged"
            );
            assert!(!common::audit_event_exists(&pool, "source.delete", &name).await);
            assert_eq!(
                common::request_with_bearer_and_body(
                    &internal,
                    "POST",
                    "/internal/runs",
                    Some(TOKEN),
                    report
                )
                .await
                .0,
                StatusCode::GONE,
                "rejected source delete must not bypass the cleanup fence"
            );
        } else {
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            let mut expected = before;
            expected["source"] = Value::Null;
            expected["run"]["source_id"] = Value::Null;
            assert_eq!(after, expected, "uncleaned history retains the SET NULL contract");
            assert!(common::audit_event_exists(&pool, "source.delete", &name).await);
        }
    }
}

async fn clean_attempt(public: &axum::Router, cookie: &str, run: Uuid, step: Uuid) -> StatusCode {
    common::request(
        public,
        "DELETE",
        &format!("/api/runs/{run}/steps/{step}/tools?attempt=1"),
        Some(cookie),
        Some(json!({"confirm_run_id":run})),
    )
    .await
    .0
}

#[tokio::test]
async fn cleanup_regression_swapped_steps_never_lock_another_runs_parent() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let (first, _, first_step, _) = fixture(&pool, actor).await;
    let (second, _, second_step, _) = fixture(&pool, actor).await;
    for (expected, step, foreign) in [(first, second_step, second), (second, first_step, first)] {
        let mut blocker = pool.begin().await.expect("foreign run barrier");
        sqlx::query("select id from run where id=$1 for update")
            .bind(foreign)
            .fetch_one(&mut *blocker)
            .await
            .expect("hold unrelated parent");
        let request = {
            let public = public.clone();
            let cookie = cookie.clone();
            tokio::spawn(async move { clean_attempt(&public, &cookie, expected, step).await })
        };
        let mut request = request;
        let result = tokio::time::timeout(Duration::from_secs(2), &mut request).await;
        if result.is_err() {
            request.abort();
        }
        blocker.rollback().await.expect("release foreign parent");
        assert_eq!(
            result
                .expect("mismatched membership rejects without acquiring the foreign run")
                .expect("request task"),
            StatusCode::NOT_FOUND
        );
    }
    let responses = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            clean_attempt(&public, &cookie, first, second_step),
            clean_attempt(&public, &cookie, second, first_step)
        )
    })
    .await
    .expect("both swapped cleanup requests finish");
    assert_eq!(responses, (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    let retained: i64 =
        sqlx::query_scalar("select count(*) from run_tool_result where step_id in ($1,$2)")
            .bind(first_step)
            .bind(second_step)
            .fetch_one(&pool)
            .await
            .expect("foreign payload retained");
    assert_eq!(retained, 2);
    let fences: i64 =
        sqlx::query_scalar("select count(*) from run_step_tool_cleanup where step_id in ($1,$2)")
            .bind(first_step)
            .bind(second_step)
            .fetch_one(&pool)
            .await
            .expect("no cleanup fence");
    assert_eq!(fences, 0);
}

#[tokio::test]
async fn cleanup_regression_form_insert_cannot_borrow_another_runs_attempt_or_request() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    for erased in [true, false] {
        let (run, request, step, _) = fixture(&pool, actor).await;
        let (other, other_request, _, _) = fixture(&pool, actor).await;
        if erased {
            assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
        }
        for (parent, owner) in [(other, request), (run, other_request)] {
            let error = sqlx::query("insert into run_form_wait(run_id,step_id,attempt,template_run_request_id,requested_by_principal_id,schema,status,revision,submission_id,values,outcome,input_fingerprint_ciphertext,input_fingerprint_nonce,input_fingerprint_key_version) values ($1,$2,1,$3,$4,'{}','cleared',3,gen_random_uuid(),'{}','completed',decode('42','hex'),decode('424242424242424242424242','hex'),1)")
                .bind(parent).bind(step).bind(owner).bind(actor).execute(&pool).await.expect_err("form provenance must be one canonical execution");
            assert_eq!(
                error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
                Some("UR121")
            );
        }
    }
}

#[tokio::test]
async fn cleanup_regression_step_and_attempt_membership_cannot_change() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    for erased in [false, true] {
        let (run, _, step, _) = fixture(&pool, actor).await;
        let other: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at) values ('destination',$1,'urm.sync-source','succeeded',now()) returning id")
            .bind(format!("cleanup-destination-{}",common::unique_suffix())).fetch_one(&pool).await.expect("unfenced empty parent");
        let destination: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name) values ($1,'destination','execution','destination') returning id")
            .bind(other).fetch_one(&pool).await.expect("unfenced destination step");
        if erased {
            assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
        }
        for (sql, target) in [
            ("update run_step set run_id=$2 where id=$1", other),
            (
                "update run_step_attempt set step_id=$2,open_fingerprint=decode('42','hex'),outputs='{}' where step_id=$1",
                destination,
            ),
        ] {
            let error = sqlx::query(sql)
                .bind(step)
                .bind(target)
                .execute(&pool)
                .await
                .expect_err("identity membership must be immutable");
            assert_eq!(
                error.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
                Some("UR121")
            );
        }
    }
}

async fn publish_dry_run_fixture(public: &axum::Router, admin: &str, name: &str) -> Value {
    assert_eq!(
        common::request(
            public,
            "POST",
            "/api/templates",
            Some(admin),
            Some(json!({"name":name,"body":common::minimal_graph()}))
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        common::request(
            public,
            "POST",
            &format!("/api/templates/{name}/publish"),
            Some(admin),
            Some(json!({"expected_revision":1}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, detail) = common::request(
        public,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(admin),
        Some(json!({"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    detail
}

#[tokio::test]
async fn cleanup_regression_canonical_completed_dry_run_erases_its_frozen_result() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, _) = cleanup_actor(&public, &pool).await;
    let admin = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let name = format!("cleanup-dry-{}", common::unique_suffix());
    let detail = publish_dry_run_fixture(&public, &admin, &name).await;
    let run: Uuid = detail["run"]["id"].as_str().expect("run UUID").parse().expect("UUID");
    let temporal = detail["run"]["temporal_run_id"].as_str().expect("temporal identity");
    let request: Uuid = sqlx::query_scalar("select template_run_request_id from run where id=$1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .expect("request owner");
    let internal = common::internal_router(pool.clone(), TOKEN);
    let freeze_path = format!("/internal/template-runs/{request}/dry-result");
    let proposal = json!({"run":{"temporal_workflow_id":detail["run"]["temporal_workflow_id"],"temporal_run_id":temporal,
        "workflow_type":"urm.run-template","status":"succeeded","started_at":detail["run"]["started_at"],
        "finished_at":detail["run"]["started_at"],"is_dry_run":true,"template_name":name,
        "template_revision":detail["run"]["template_revision"],"template_run_request_id":request},
        "steps":{"temporal_run_id":temporal,"steps":[]}});
    let (status, frozen) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &freeze_path,
        Some(TOKEN),
        proposal,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reported = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        frozen["run"].clone(),
    )
    .await;
    assert_eq!(reported.0, StatusCode::OK);
    let finished = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request}/finished"),
        Some(TOKEN),
        json!({"status":"succeeded"}),
    )
    .await;
    assert_eq!(finished.0, StatusCode::OK);
    let was_frozen: bool =
        sqlx::query_scalar("select dry_result is not null from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("actually frozen");
    assert!(was_frozen);
    assert_eq!(clean(&public, &cookie, run).await, StatusCode::NO_CONTENT);
    let retained: Value =
        sqlx::query_scalar("select dry_result from template_run_request where id=$1")
            .bind(request)
            .fetch_one(&pool)
            .await
            .expect("scrubbed result identity");
    assert_eq!(retained["run"]["temporal_run_id"], frozen["run"]["temporal_run_id"]);
    assert_eq!(
        retained["run"]["template_run_request_id"],
        frozen["run"]["template_run_request_id"]
    );
    assert_eq!(
        common::request_with_bearer_and_body(&internal, "POST", &freeze_path, Some(TOKEN), frozen)
            .await
            .0,
        StatusCode::GONE
    );
}

#[tokio::test]
async fn cleanup_regression_direct_child_and_secret_updates_do_not_wait_for_a_late_parent() {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) = cleanup_actor(&public, &pool).await;
    for owned_secret in [false, true] {
        let (run, request, step, secret) = fixture(&pool, actor).await;
        let mut writer = pool.begin().await.expect("direct SQL child holder");
        let writer_pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
            .fetch_one(&mut *writer)
            .await
            .expect("writer pid");
        if owned_secret {
            sqlx::query("select id from secret where name=$1 for update")
                .bind(&secret)
                .fetch_one(&mut *writer)
                .await
                .expect("secret row first");
        } else {
            sqlx::query("select id from run_step where id=$1 for update")
                .bind(step)
                .fetch_one(&mut *writer)
                .await
                .expect("step row first");
        }
        let cleanup = {
            let public = public.clone();
            let cookie = cookie.clone();
            tokio::spawn(async move { clean(&public, &cookie, run).await })
        };
        // Cleanup holds its parents and is blocked on our child row.
        blocked_writers(&pool, writer_pid, 1).await;
        let rejected = tokio::time::timeout(Duration::from_secs(2), async {
            if owned_secret {
                sqlx::query("update secret set ciphertext=ciphertext where name=$1")
                    .bind(&secret)
                    .execute(&mut *writer)
                    .await
            } else {
                sqlx::query("update run_step set name=name where id=$1")
                    .bind(step)
                    .execute(&mut *writer)
                    .await
            }
        })
        .await
        .expect("late parent acquisition must fail without waiting")
        .expect_err("caller must lock parent first or retry its transaction");
        assert_eq!(
            rejected.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
            Some("55P03")
        );
        writer.rollback().await.expect("release direct child holder");
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(10), cleanup)
                .await
                .expect("cleanup finishes")
                .expect("cleanup task"),
            StatusCode::NO_CONTENT
        );
        let clean: bool = sqlx::query_scalar(
            "select variables='{}'::jsonb from template_run_request where id=$1",
        )
        .bind(request)
        .fetch_one(&pool)
        .await
        .expect("erasure committed");
        assert!(clean);
    }
}
