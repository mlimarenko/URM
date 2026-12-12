//! Archival and retained mailbox offboarding are not alternate grant writers.
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

#[path = "common/access_commands.rs"]
mod access_commands;
mod common;
#[path = "common/process_execution.rs"]
mod process_execution;

struct Fixture {
    router: Router,
    internal: Router,
    pool: PgPool,
    cookie: String,
    actor: Uuid,
    person: Uuid,
    grant: Uuid,
    token: String,
}
impl Fixture {
    /// An isolated target whose single grant exists through the process command
    /// boundary. A receiptless row cannot be revoked or acquire a write, so every
    /// state below needs the accepted provider receipt only creation records.
    async fn new(adopt: bool) -> Self {
        let (router, pool) = common::router_and_pool().await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&router, &pool, "urm-admin").await;
        let source = common::insert_source_with_config(
            &pool,
            &format!("retirement-closure-{}", Uuid::new_v4()),
            json!({"allow_writes":true}),
        )
        .await;
        let person:Uuid = sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Isolated archival target') returning id")
            .bind(source).fetch_one(&pool).await.unwrap();
        let account: Uuid = sqlx::query_scalar(
            "insert into account(source_id,external_id,person_id) values($1,$2,$3) returning id",
        )
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .bind(person)
        .fetch_one(&pool)
        .await
        .unwrap();
        let group:Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,attributes) values($1,$2,'{\"membership_support\":\"member_dn\"}') returning id")
            .bind(source).bind(Uuid::new_v4().to_string()).fetch_one(&pool).await.unwrap();
        if adopt {
            sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
                .bind(account)
                .bind(group)
                .execute(&pool)
                .await
                .unwrap();
        }
        let token = format!("isolated-archival-worker-{}", Uuid::new_v4());
        let internal = common::internal_router(pool.clone(), &token);
        process_execution::managed_directory(
            &pool, &router, &cookie, actor, source, account, group,
        )
        .await;
        let mut inputs = json!({"person_id":person,"account_id":account,"group_id":group,
            "expires_at":null,"notice_policy":{"stages":[]}});
        if adopt {
            inputs["accept_management"] = json!(true);
        }
        let action = if adopt { "access.adopt" } else { "access.grant" };
        let (status, command) =
            access_commands::accept(&pool, &internal, &token, actor, action, inputs).await;
        assert_eq!(status, StatusCode::OK, "{command}");
        let grant: Uuid = command["grant_ids"][0].as_str().unwrap().parse().unwrap();
        Self { router, internal, pool, cookie, actor, person, grant, token }
    }

    /// The only path that acquires `write_operation_id`, so the only one whose
    /// settlement the obligation guard accepts.
    async fn claim(&self, kind: &str) -> Uuid {
        let operation = Uuid::new_v4();
        let (status, claim) = common::request_with_bearer_and_body(
            &self.internal,
            "POST",
            &format!("/internal/grants/{}/write-claim", self.grant),
            Some(&self.token),
            json!({"operation_id":operation,"kind":kind}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        assert_eq!(claim["claimed"], true, "{claim}");
        operation
    }

    /// A settled owned apply: `applied` and `urm`, still without a removal stamp.
    async fn apply_owned(&self, operation: Uuid) {
        let (status, ack) = common::request_with_bearer_and_body(
            &self.internal,
            "POST",
            &format!("/internal/grants/{}/apply-result", self.grant),
            Some(&self.token),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ack}");
    }

    async fn archive(&self) -> (StatusCode, Value) {
        common::request(
            &self.router,
            "POST",
            &format!("/api/people/{}/retire", self.person),
            Some(&self.cookie),
            Some(json!({"reason":"isolated test"})),
        )
        .await
    }

    async fn request(&self) -> Uuid {
        sqlx::query_scalar("insert into person_offboarding_request(person_id,requested_by_principal_id,reason) values($1,$2,'isolated retained request') returning id")
            .bind(self.person).bind(self.actor).fetch_one(&self.pool).await.unwrap()
    }

    async fn closure(&self, request: Uuid) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(
            &self.internal,
            "GET",
            &format!("/internal/offboarding/{request}/access-closure"),
            Some(&self.token),
            Value::Null,
        )
        .await
    }
}

#[tokio::test]
async fn archive_requires_explicit_process_revocation_without_mutating_access() {
    let f = Fixture::new(false).await;
    let (status, _) = f.archive().await;
    assert_eq!(status, StatusCode::CONFLICT);
    let unchanged:bool = sqlx::query_scalar("select p.retired_at is null and g.revoked_at is null and not exists(select 1 from person_offboarding_request where person_id=p.id) from person p join access_grant g on g.person_id=p.id where g.id=$1")
        .bind(f.grant).fetch_one(&f.pool).await.unwrap();
    assert!(unchanged, "archival rejection cannot grant, revoke or queue side effects");
    let execution = process_execution::open(
        &f.pool,
        &f.internal,
        &f.token,
        process_execution::Start {
            actor: f.actor,
            action: "access.revoke",
            inputs: json!({"person_id":f.person,"scope":"person"}),
            dry_run: false,
        },
    )
    .await;
    let (status, command) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/access-actions", execution.temporal),
        Some(&f.token),
        json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{command}");
    assert_eq!(
        command["command_state"], "complete",
        "unowned historical membership requires no LDAP removal"
    );
    assert_eq!(command["grant_ids"], json!([f.grant]));
    let command_run: Uuid =
        sqlx::query_scalar("select run_id from access_process_command where id=$1::uuid")
            .bind(command["command_id"].as_str().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(command_run, execution.run, "archival basis must come from this proved run");
    let (status, retired) = f.archive().await;
    assert_eq!(status, StatusCode::OK, "{retired}");
}

#[tokio::test]
async fn retained_request_checks_closure_but_has_no_standalone_revoke_writer() {
    let f = Fixture::new(false).await;
    let request = f.request().await;
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":false})));
    let (status, _) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/offboarding/{request}/revoke-grants"),
        Some(&f.token),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let active: bool =
        sqlx::query_scalar("select revoked_at is null from access_grant where id=$1")
            .bind(f.grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(active, "the retired-request bearer cannot revoke access");
}

#[tokio::test]
async fn acquired_uncertainty_and_owned_pending_removal_block_archival() {
    let f = Fixture::new(false).await;
    let request = f.request().await;
    let apply = f.claim("apply").await;
    sqlx::query("update access_grant set revoked_at=now(),revoke_reason='manual' where id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":false})));
    assert_eq!(f.archive().await.0, StatusCode::CONFLICT);
    f.apply_owned(apply).await;
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":false})));
    assert_eq!(f.archive().await.0, StatusCode::CONFLICT);
    sqlx::query("update access_grant set membership_removed_at=now() where id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":true})));
    // This fixture's explicit retained pending request now prevents a duplicate
    // retry, but does not make the closure read mutate any grant.
}

#[tokio::test]
async fn adopted_membership_pending_removal_also_blocks_archival() {
    let f = Fixture::new(true).await;
    let request = f.request().await;
    sqlx::query("update access_grant set revoked_at=now(),revoke_reason='manual',ownership='adopted' where id=$1")
        .bind(f.grant).execute(&f.pool).await.unwrap();
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":false})));
    assert_eq!(f.archive().await.0, StatusCode::CONFLICT);
    sqlx::query("update access_grant set membership_removed_at=now() where id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.closure(request).await, (StatusCode::OK, json!({"closed":true})));
}
