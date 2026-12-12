//! Binding and cleanup serialize through the real persisted fences, including
//! the interval before the first run report has created a parent row.

use axum::http::StatusCode;
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

mod common;

const TOKEN: &str = "resource-binding-fixture-token-0123456789";

struct Fixture {
    pool: PgPool,
    actor: Uuid,
    source: Uuid,
    operation: Uuid,
    temporal: String,
    workflow: String,
}

async fn setup(pool: PgPool) -> Fixture {
    let actor = Uuid::new_v4();
    let source = Uuid::new_v4();
    let operation = Uuid::new_v4();
    sqlx::query("insert into principal(id,subject,display_name) values($1,$2,'binding fixture')")
        .bind(actor)
        .bind(format!("binding-{actor}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into source(id,name,kind) values($1,$2,'test.binding')")
        .bind(source)
        .bind(format!("binding-{source}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status) values($1,$2,$3,'{}',$4,'{}',now(),'fixture','test.binding',$5,'{}','{}','{}','queued')")
        .bind(operation).bind(actor).bind(source).bind(operation.to_string())
        .bind(common::TEST_CONTENT_DIGEST).execute(&pool).await.unwrap();
    Fixture {
        pool,
        actor,
        source,
        operation,
        temporal: format!("binding-{operation}"),
        workflow: format!("resource-operation/{operation}"),
    }
}

async fn terminal_run(
    connection: &mut PgConnection,
    fixture: &Fixture,
    workflow_type: &str,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,source_id,status,started_at,finished_at) values($1,$2,$3,$4,'failed',now()-interval '2 days',now()-interval '1 day') returning id")
        .bind(&fixture.workflow).bind(&fixture.temporal).bind(workflow_type).bind(fixture.source)
        .fetch_one(connection).await
}

async fn bind(connection: &mut PgConnection, fixture: &Fixture) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update resource_operation set temporal_run_id=$2,temporal_workflow_id=$3 where id=$1",
    )
    .bind(fixture.operation)
    .bind(&fixture.temporal)
    .bind(&fixture.workflow)
    .execute(connection)
    .await?;
    Ok(())
}

async fn marker(
    connection: &mut PgConnection,
    fixture: &Fixture,
    run: Uuid,
    class: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("insert into run_payload_cleanup(run_id,payload_at,payload_by,log_at,log_by,output_at,output_by) values($1,case when $3='payload' then now() end,case when $3='payload' then $2::uuid end,case when $3='log' then now() end,case when $3='log' then $2::uuid end,case when $3='output' then now() end,case when $3='output' then $2::uuid end)")
        .bind(run).bind(fixture.actor).bind(class).execute(connection).await?;
    Ok(())
}

fn sql_state(error: &sqlx::Error, expected: &str) {
    assert!(
        error.as_database_error().is_some_and(|error| error.code().as_deref() == Some(expected)),
        "expected SQLSTATE {expected}, got {error}"
    );
}

async fn unchanged(fixture: &Fixture) {
    let row: (String, Option<String>, Option<Uuid>) = sqlx::query_as(
        "select status,temporal_run_id,lease_id from resource_operation where id=$1",
    )
    .bind(fixture.operation)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(row, ("queued".to_owned(), None, None));
}

#[sqlx::test]
async fn cleanup_before_binding_refuses_sql_update_insert_and_http(pool: PgPool) {
    for class in ["payload", "log", "output"] {
        let fixture = setup(pool.clone()).await;
        let mut connection = fixture.pool.acquire().await.unwrap();
        let run = terminal_run(&mut connection, &fixture, "urm.resource-operation").await.unwrap();
        marker(&mut connection, &fixture, run, class).await.unwrap();
        sql_state(&bind(&mut connection, &fixture).await.unwrap_err(), "UR121");
        let inserted = Uuid::new_v4();
        let error = sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,temporal_run_id,temporal_workflow_id) select $2::uuid,requested_by_principal_id,source_id,request,($2::uuid)::text,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,$3,$4 from resource_operation where id=$1")
            .bind(fixture.operation).bind(inserted).bind(&fixture.temporal).bind(&fixture.workflow)
            .execute(&mut *connection).await.unwrap_err();
        sql_state(&error, "UR121");
        drop(connection);
        let router = common::internal_router(fixture.pool.clone(), TOKEN);
        let (status, _) = common::request_with_bearer_and_body(
            &router,
            "POST",
            &format!("/internal/resource-operations/{}/bind", fixture.operation),
            Some(TOKEN),
            json!({"temporal_run_id":fixture.temporal,"temporal_workflow_id":fixture.workflow}),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);
        unchanged(&fixture).await;
    }
}

#[sqlx::test]
async fn binding_before_cleanup_retains_even_a_terminal_failed_operation(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    let mut connection = fixture.pool.acquire().await.unwrap();
    let run = terminal_run(&mut connection, &fixture, "urm.resource-operation").await.unwrap();
    bind(&mut connection, &fixture).await.unwrap();
    bind(&mut connection, &fixture).await.unwrap();
    sqlx::query(r#"update resource_operation set status='failed',error='{"code":"conflict"}',completed_at=now() where id=$1"#)
        .bind(fixture.operation).execute(&mut *connection).await.unwrap();
    for class in ["payload", "log", "output"] {
        sql_state(&marker(&mut connection, &fixture, run, class).await.unwrap_err(), "UR121");
    }
    let reason: Option<String> =
        sqlx::query_scalar("select run_payload_cleanup_unavailable_reason($1)")
            .bind(run)
            .fetch_one(&mut *connection)
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("resource_operation_retained"));
}

#[sqlx::test]
async fn existing_parent_lock_serializes_both_orders_without_partial_binding(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    let run = terminal_run(
        &mut fixture.pool.acquire().await.unwrap(),
        &fixture,
        "urm.resource-operation",
    )
    .await
    .unwrap();
    let mut cleanup = fixture.pool.begin().await.unwrap();
    marker(&mut cleanup, &fixture, run, "payload").await.unwrap();
    let mut binding = fixture.pool.begin().await.unwrap();
    sqlx::query("set local lock_timeout='1s'").execute(&mut *binding).await.unwrap();
    sql_state(&bind(&mut binding, &fixture).await.unwrap_err(), "55P03");
    binding.rollback().await.unwrap();
    cleanup.commit().await.unwrap();
    sql_state(
        &bind(&mut fixture.pool.acquire().await.unwrap(), &fixture).await.unwrap_err(),
        "UR121",
    );
    unchanged(&fixture).await;

    let fixture = setup(pool.clone()).await;
    let run = terminal_run(
        &mut fixture.pool.acquire().await.unwrap(),
        &fixture,
        "urm.resource-operation",
    )
    .await
    .unwrap();
    let mut binding = fixture.pool.begin().await.unwrap();
    bind(&mut binding, &fixture).await.unwrap();
    let mut cleanup = fixture.pool.begin().await.unwrap();
    sqlx::query("set local lock_timeout='1s'").execute(&mut *cleanup).await.unwrap();
    sql_state(&marker(&mut cleanup, &fixture, run, "payload").await.unwrap_err(), "55P03");
    cleanup.rollback().await.unwrap();
    binding.commit().await.unwrap();
    sql_state(
        &marker(&mut fixture.pool.acquire().await.unwrap(), &fixture, run, "payload")
            .await
            .unwrap_err(),
        "UR121",
    );
}

#[sqlx::test]
async fn absent_parent_reservation_fences_every_run_type(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    let mut binding = fixture.pool.begin().await.unwrap();
    bind(&mut binding, &fixture).await.unwrap();
    let mut report = fixture.pool.begin().await.unwrap();
    sql_state(&terminal_run(&mut report, &fixture, "urm.sync-source").await.unwrap_err(), "55P03");
    report.rollback().await.unwrap();
    binding.commit().await.unwrap();
    let mut connection = fixture.pool.acquire().await.unwrap();
    let run = terminal_run(&mut connection, &fixture, "urm.resource-operation").await.unwrap();
    sql_state(&marker(&mut connection, &fixture, run, "payload").await.unwrap_err(), "UR121");
    drop(connection);

    let fixture = setup(pool.clone()).await;
    let mut report = fixture.pool.begin().await.unwrap();
    let run = terminal_run(&mut report, &fixture, "urm.sync-source").await.unwrap();
    marker(&mut report, &fixture, run, "payload").await.unwrap();
    let mut binding = fixture.pool.begin().await.unwrap();
    sql_state(&bind(&mut binding, &fixture).await.unwrap_err(), "55P03");
    binding.rollback().await.unwrap();
    report.commit().await.unwrap();
    sql_state(
        &bind(&mut fixture.pool.acquire().await.unwrap(), &fixture).await.unwrap_err(),
        "UR121",
    );
    unchanged(&fixture).await;
}

#[sqlx::test]
async fn graph_parent_and_advisory_lock_inversion_fails_without_waiting(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    let run = terminal_run(
        &mut fixture.pool.acquire().await.unwrap(),
        &fixture,
        "urm.resource-operation",
    )
    .await
    .unwrap();
    let mut graph = fixture.pool.begin().await.unwrap();
    sqlx::query("select id from run where id=$1 for update")
        .bind(run)
        .execute(&mut *graph)
        .await
        .unwrap();
    let mut binder = fixture.pool.begin().await.unwrap();
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('urm:resource-binding:' || $1,0))")
        .bind(&fixture.temporal)
        .execute(&mut *binder)
        .await
        .unwrap();
    let error = sqlx::query("select resource_operation_lock_temporal_binding($1)")
        .bind(&fixture.temporal)
        .execute(&mut *graph)
        .await
        .unwrap_err();
    sql_state(&error, "55P03");
    graph.rollback().await.unwrap();
    binder.rollback().await.unwrap();
    unchanged(&fixture).await;
}

#[sqlx::test]
async fn stale_snapshot_transactions_cannot_bind_or_mark_cleanup(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    let run = terminal_run(
        &mut fixture.pool.acquire().await.unwrap(),
        &fixture,
        "urm.resource-operation",
    )
    .await
    .unwrap();
    let mut binding = fixture.pool.begin().await.unwrap();
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *binding)
        .await
        .unwrap();
    sql_state(&bind(&mut binding, &fixture).await.unwrap_err(), "25000");
    binding.rollback().await.unwrap();
    let mut cleanup = fixture.pool.begin().await.unwrap();
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *cleanup)
        .await
        .unwrap();
    sql_state(&marker(&mut cleanup, &fixture, run, "payload").await.unwrap_err(), "25000");
    cleanup.rollback().await.unwrap();
    unchanged(&fixture).await;
}

#[sqlx::test]
async fn bound_bootstrap_run_can_be_reported_and_replayed_without_losing_retention(pool: PgPool) {
    let fixture = setup(pool.clone()).await;
    bind(&mut fixture.pool.acquire().await.unwrap(), &fixture).await.unwrap();
    let router = common::internal_router(fixture.pool.clone(), TOKEN);
    let mut report = json!({
        "temporal_workflow_id":fixture.workflow,"temporal_run_id":fixture.temporal,
        "workflow_type":"urm.resource-operation","source_id":fixture.source,
        "status":"running","started_at":"2026-11-04T10:00:00Z"
    });
    let (status, body) = common::request_with_bearer_and_body(
        &router,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        report.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = body["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    report["status"] = json!("failed");
    report["finished_at"] = json!("2026-11-04T10:01:00Z");
    for _ in 0..2 {
        let (status, body) = common::request_with_bearer_and_body(
            &router,
            "POST",
            "/internal/runs",
            Some(TOKEN),
            report.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["id"], run.to_string());
    }
    sql_state(
        &marker(&mut fixture.pool.acquire().await.unwrap(), &fixture, run, "payload")
            .await
            .unwrap_err(),
        "UR121",
    );
}
