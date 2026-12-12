//! Cancellation closes only assignments owned by the canceled process. Directory
//! effects are acknowledged synthetically through the existing fenced writer.
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

mod common;
#[path = "common/process_execution.rs"]
mod process_execution;
use process_execution::Execution;

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    cookie: String,
    token: String,
    actor: Uuid,
    person: Uuid,
    account: Uuid,
    group: Uuid,
}

/// Identifiers of one isolated source with its working person/account/group.
struct Trio {
    source: Uuid,
    person: Uuid,
    account: Uuid,
    group: Uuid,
}

/// A live person, account and manageable group in `source`. Seeding the rows
/// directly keeps the trio reusable when a test needs a second pair for the
/// same person.
async fn seed_trio(pool: &PgPool, source: Uuid) -> Trio {
    let person:Uuid=sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Isolated cancellation target') returning id")
        .bind(source).fetch_one(pool).await.unwrap();
    let account: Uuid = sqlx::query_scalar(
        "insert into account(source_id,external_id,person_id) values($1,$2,$3) returning id",
    )
    .bind(source)
    .bind(Uuid::new_v4().to_string())
    .bind(person)
    .fetch_one(pool)
    .await
    .unwrap();
    let group:Uuid=sqlx::query_scalar("insert into directory_group(source_id,external_id,attributes) values($1,$2,'{\"membership_support\":\"member_dn\"}') returning id")
        .bind(source).bind(Uuid::new_v4().to_string()).fetch_one(pool).await.unwrap();
    Trio { source, person, account, group }
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let source = common::insert_source_with_config(
            &pool,
            &format!("cancel-{}", Uuid::new_v4()),
            json!({"allow_writes":true}),
        )
        .await;
        let trio = seed_trio(&pool, source).await;
        Self::assembled(pool, trio).await
    }

    /// Routers, session and admitted directory scopes for an already-seeded trio.
    async fn assembled(pool: PgPool, trio: Trio) -> Self {
        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        process_execution::managed_directory(
            &pool,
            &public,
            &cookie,
            actor,
            trio.source,
            trio.account,
            trio.group,
        )
        .await;
        let token = format!("isolated-cancel-worker-{}", Uuid::new_v4());
        let internal = common::internal_router(pool.clone(), &token);
        Self {
            pool,
            public,
            internal,
            cookie,
            token,
            actor,
            person: trio.person,
            account: trio.account,
            group: trio.group,
        }
    }

    async fn worker(&self, path: &str, input: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, "POST", path, Some(&self.token), input)
            .await
    }

    async fn execute(&self, action: &str, inputs: Value) -> (Execution, Uuid) {
        let execution = process_execution::open(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start { actor: self.actor, action, inputs, dry_run: false },
        )
        .await;
        let (status,result)=self.worker(&format!("/internal/runs/{}/access-actions",execution.temporal),
            json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        (execution, result["grant_ids"][0].as_str().unwrap().parse().unwrap())
    }

    async fn assignment(&self, adopt: bool, expires: Option<String>) -> (Execution, Uuid) {
        let mut inputs = json!({"person_id":self.person,"account_id":self.account,"group_id":self.group,
            "expires_at":expires,"notice_policy":{"stages":[]}});
        if adopt {
            sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
                .bind(self.account)
                .bind(self.group)
                .execute(&self.pool)
                .await
                .unwrap();
            inputs["accept_management"] = json!(true);
        }
        self.execute(if adopt { "access.adopt" } else { "access.grant" }, inputs).await
    }

    async fn claim(&self, grant: Uuid, kind: &str) -> Uuid {
        let operation = Uuid::new_v4();
        let (status, result) = self
            .worker(
                &format!("/internal/grants/{grant}/write-claim"),
                json!({"operation_id":operation,"kind":kind}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["claimed"], true, "{result}");
        operation
    }

    async fn acknowledge(&self, grant: Uuid, operation: Uuid, kind: &str) {
        let mut input = json!({"operation_id":operation,"ok":true});
        if kind == "apply" {
            input["owned"] = json!(true);
        }
        let (status, result) =
            self.worker(&format!("/internal/grants/{grant}/{kind}-result"), input).await;
        assert_eq!(status, StatusCode::OK, "{result}");
    }

    async fn cancel(&self, execution: &Execution, cookie: &str) -> StatusCode {
        common::request(
            &self.public,
            "POST",
            &format!("/api/runs/{}/cancel", execution.run),
            Some(cookie),
            Some(json!({})),
        )
        .await
        .0
    }

    async fn state(
        &self,
        grant: Uuid,
    ) -> (Option<OffsetDateTime>, String, String, Option<Uuid>, Option<OffsetDateTime>) {
        sqlx::query_as("select revoked_at,apply_state,ownership,write_operation_id,membership_removed_at from access_grant where id=$1")
            .bind(grant).fetch_one(&self.pool).await.unwrap()
    }
}

fn future(hours: i64) -> String {
    (OffsetDateTime::now_utc() + Duration::hours(hours))
        .replace_nanosecond(0)
        .unwrap()
        .format(&Rfc3339)
        .unwrap()
}

#[sqlx::test]
async fn cancellation_removal_settles_without_revoke_effect_and_replays(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (execution, grant) = f.assignment(false, None).await;
    let apply = f.claim(grant, "apply").await;
    f.acknowledge(grant, apply, "apply").await;
    assert_eq!(f.cancel(&execution, &f.cookie).await, StatusCode::OK);
    let remove = f.claim(grant, "remove").await;
    let count: i64 = sqlx::query_scalar(
        "select count(*) from access_process_effect where write_grant_id=$1 and operation_id=$2",
    )
    .bind(grant)
    .bind(remove)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    for statement in [
        "update access_grant set write_finished_at=now() where id=$1",
        "update access_grant set membership_removed_at=now(),write_finished_at=now(),revoked_at=null where id=$1",
        "update access_grant set membership_removed_at=now(),write_finished_at=now(),ownership='unknown' where id=$1",
        "update access_grant set membership_removed_at=now(),write_finished_at=now(),apply_state='failed' where id=$1",
    ] {
        assert!(sqlx::query(statement).bind(grant).execute(&f.pool).await.is_err());
    }
    f.acknowledge(grant, remove, "remove").await;
    let settled = f.state(grant).await;
    assert_eq!(settled.3, Some(remove));
    assert!(settled.4.is_some());
    f.acknowledge(grant, remove, "remove").await;
    assert_eq!(f.state(grant).await, settled);
    assert!(sqlx::query("update access_grant set write_finished_at=write_finished_at+interval '1 second' where id=$1")
        .bind(grant).execute(&f.pool).await.is_err());
    assert!(
        sqlx::query("update access_grant set write_operation_id=gen_random_uuid() where id=$1")
            .bind(grant)
            .execute(&f.pool)
            .await
            .is_err()
    );
    let apply_effect: (Option<Value>, Option<OffsetDateTime>) = sqlx::query_as("select result,completed_at from access_process_effect where write_grant_id=$1 and operation_id=$2 and kind='apply'")
        .bind(grant).bind(apply).fetch_one(&f.pool).await.unwrap();
    assert!(apply_effect.0.is_some() && apply_effect.1.is_some());
}

#[sqlx::test]
async fn authorized_cancel_closes_managed_indefinite_assignment(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let (execution, grant) = f.assignment(false, None).await;
    let operation = f.claim(grant, "apply").await;
    f.acknowledge(grant, operation, "apply").await;
    let role = format!("cancel-only-{}", Uuid::new_v4());
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&f.pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name='runs.cancel'")
        .bind(&role).execute(&f.pool).await.unwrap();
    let (cookie, _) = common::authenticated_cookie_and_principal(&f.public, &f.pool, &role).await;
    assert_eq!(f.cancel(&execution, &cookie).await, StatusCode::OK);
    let closed = f.state(grant).await;
    assert!(
        closed.0.is_some(),
        "accepted cancellation must close its managed indefinite assignment"
    );
    assert_eq!(closed.1, "applied");
    assert_eq!(closed.2, "urm");
    assert!(closed.4.is_none(), "removal remains the existing lifecycle writer's job");
    let intent: (OffsetDateTime, Uuid) = sqlx::query_as(
        "select cancel_requested_at,cancel_requested_by_principal_id from run where id=$1",
    )
    .bind(execution.run)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(f.cancel(&execution, &cookie).await, StatusCode::OK);
    assert_eq!(f.state(grant).await, closed);
    let retried: (OffsetDateTime, Uuid) = sqlx::query_as(
        "select cancel_requested_at,cancel_requested_by_principal_id from run where id=$1",
    )
    .bind(execution.run)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(intent, retried, "retry retains the actual first cancel intent");
    let intent_audits: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where action='run.cancel_requested' and target=$1",
    )
    .bind(&execution.temporal)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(intent_audits, 1);
    let count:i64=sqlx::query_scalar("select count(*) from audit_event where action='access.grant.cancellation_closed' and target=$1")
        .bind(format!("{}/{grant}",execution.run)).fetch_one(&f.pool).await.unwrap();
    assert_eq!(count, 1, "domain close/audit is idempotent");
}

#[sqlx::test]
async fn terminal_cancellation_reports_close_adoptions_without_public_intent(pool: PgPool) {
    for channel in ["ack", "finished"] {
        let f = Fixture::new(pool.clone()).await;
        let (execution, grant) = f.assignment(true, None).await;
        let request: Uuid =
            sqlx::query_scalar("select template_run_request_id from run where id=$1")
                .bind(execution.run)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        let (path, input) = match channel {
            "ack" => (format!("/internal/runs/{}/canceled", execution.run), json!({})),
            "finished" => (
                format!("/internal/template-runs/{request}/finished"),
                json!({"status":"canceled"}),
            ),
            _ => unreachable!(),
        };
        let (status, result) = f.worker(&path, input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{channel}: {result}");
        let closed = f.state(grant).await;
        assert!(closed.0.is_some(), "{channel}");
        assert_eq!(closed.2, "adopted");
        let (status, result) = f.worker(&path, input).await;
        assert_eq!(status, StatusCode::OK, "{channel}: {result}");
        assert_eq!(f.state(grant).await, closed);
    }
}

#[sqlx::test]
async fn independent_renewal_is_retained_and_cancellation_never_rolls_it_back(pool: PgPool) {
    for extend in [false, true] {
        let f = Fixture::new(pool.clone()).await;
        let expiry = future(2);
        let (created, grant) = f.assignment(false, Some(expiry.clone())).await;
        let operation = f.claim(grant, "apply").await;
        f.acknowledge(grant, operation, "apply").await;
        let expiry = if extend { future(4) } else { expiry };
        let (renewed,_)=f.execute("access.renew",json!({"person_id":f.person,"grant_id":grant,"expires_at":expiry,"notice_policy":{"stages":[]}})).await;
        assert_eq!(f.cancel(&created, &f.cookie).await, StatusCode::OK);
        assert!(
            f.state(grant).await.0.is_none(),
            "later independent authorized renewal is not canceled"
        );
        assert_eq!(f.cancel(&renewed, &f.cookie).await, StatusCode::OK);
        let current: OffsetDateTime =
            sqlx::query_scalar("select expires_at from access_grant where id=$1")
                .bind(grant)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(
            current.format(&Rfc3339).unwrap(),
            expiry,
            "canceling a renewal does not undo it"
        );
        assert!(f.state(grant).await.0.is_none());
    }
}

/// A second live assignment for the same person, created by its own authorised
/// process, is not this cancellation's: closing one run never infers ownership
/// from the person or the actor. Each cancellation closes only the grants its
/// own command created.
#[sqlx::test]
async fn cancellation_closes_only_the_assignments_of_its_own_process(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let source: Uuid = sqlx::query_scalar("select source_id from account where id=$1")
        .bind(f.account)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // A second group on the same account is a distinct grant pair, so a second
    // live assignment can carry its own accepted origin. The principal's `grant`
    // admission is one object scope: it must name both groups, or the second
    // admission would replace the first.
    let other_group:Uuid=sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,$2,'cn=second,dc=isolated,dc=test','{\"membership_support\":\"member_dn\"}') returning id")
        .bind(source).bind(Uuid::new_v4().to_string()).fetch_one(&f.pool).await.unwrap();
    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let external_ids: Vec<String> =
        sqlx::query_scalar("select external_id from directory_group where id=any($1) order by id")
            .bind(vec![f.group, other_group])
            .fetch_all(&f.pool)
            .await
            .unwrap();
    let (status, body) = common::request(
        &f.public,
        "PUT",
        &format!("/api/sources/{source_name}/resources/grants"),
        Some(&f.cookie),
        Some(json!({"principal_id":f.actor,"resource_type":"group","operation":"grant",
            "target":"object","external_ids":external_ids,"attributes":[]})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (execution, grant) = f.assignment(false, None).await;
    let (second, other) = f
        .execute(
            "access.grant",
            json!({"person_id":f.person,"account_id":f.account,"group_id":other_group,
                "expires_at":null,"notice_policy":{"stages":[]}}),
        )
        .await;
    let origins: (Uuid, Uuid) = sqlx::query_as(
        "select mine.process_command_id, theirs.process_command_id from access_grant mine \
         join access_grant theirs on theirs.id=$2 where mine.id=$1",
    )
    .bind(grant)
    .bind(other)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_ne!(origins.0, origins.1);
    let origin: String =
        sqlx::query_scalar("select action from access_process_command where id=$1")
            .bind(origins.1)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(origin, "access.grant", "the other grant carries its own accepted origin");
    assert_eq!(f.cancel(&execution, &f.cookie).await, StatusCode::OK);
    let closed = f.state(grant).await;
    assert!(closed.0.is_some());
    assert_eq!(closed.1, "recorded", "unclaimed pending intent never requests a removal");
    assert_eq!(
        f.state(other).await,
        (None, "pending".to_owned(), "unknown".to_owned(), None, None),
        "another process's live grant for the same person and actor is untouched"
    );
    assert_eq!(f.cancel(&second, &f.cookie).await, StatusCode::OK);
    assert_eq!(f.state(grant).await, closed, "each cancellation closes only its own assignment");
    assert!(f.state(other).await.0.is_some());
}

#[sqlx::test]
async fn uncertain_apply_fence_survives_cancel_and_late_positive_ack_keeps_grant_closed(
    pool: PgPool,
) {
    let f = Fixture::new(pool.clone()).await;
    let (execution, grant) = f.assignment(false, None).await;
    let operation = f.claim(grant, "apply").await;
    assert_eq!(f.cancel(&execution, &f.cookie).await, StatusCode::OK);
    let closed = f.state(grant).await;
    assert!(closed.0.is_some());
    assert_eq!(closed.3, Some(operation));
    assert_eq!(closed.1, "recorded");
    assert_eq!(closed.2, "unknown");
    let unfinished: bool =
        sqlx::query_scalar("select write_finished_at is null from access_grant where id=$1")
            .bind(grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(unfinished, "cancellation cannot erase uncertainty or authorize another write");
    let (status, _) = f
        .worker(
            &format!("/internal/grants/{grant}/write-claim"),
            json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
        )
        .await;
    assert!(!status.is_success());
    f.acknowledge(grant, operation, "apply").await;
    let reconciled = f.state(grant).await;
    assert_eq!(reconciled.0, closed.0);
    assert_eq!(reconciled.1, "applied");
    assert_eq!(reconciled.2, "urm");
    let removal = f.claim(grant, "remove").await;
    f.acknowledge(grant, removal, "remove").await;
    let removed = f.state(grant).await;
    assert_eq!(removed.0, closed.0);
    assert!(removed.4.is_some());
}
