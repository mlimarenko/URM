//! Resolution reuses persisted inventory; it never creates identity from a DN.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use std::{sync::Arc, time::Duration};

mod common;
#[path = "common/lock_queue.rs"]
mod lock_queue;
#[path = "common/process_execution.rs"]
mod process_execution;
use process_execution::Execution;

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    token: String,
    actor: Uuid,
    source: Uuid,
    source_name: String,
    external_id: String,
}

impl Fixture {
    async fn new() -> Self {
        let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
        Self::with_pool(pool).await
    }

    async fn with_pool(pool: PgPool) -> Self {
        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (_, actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let source_name = format!("resolve-{}", Uuid::new_v4());
        let source = common::insert_source_with_config(&pool, &source_name, json!({})).await;
        let token = format!("isolated-resolution-worker-{}", Uuid::new_v4());
        let internal = common::internal_router(pool.clone(), &token);
        Self {
            pool,
            public,
            internal,
            token,
            actor,
            source,
            source_name,
            external_id: Uuid::new_v4().to_string(),
        }
    }

    fn external_inputs(&self) -> Value {
        json!({"selector":{"kind":"external","source_id":self.source,"external_id":self.external_id}})
    }

    fn registry_inputs(&self, person: Uuid, account: Uuid) -> Value {
        json!({"selector":{"kind":"registry","account_id":account,
            "person_id":person,"source_id":self.source}})
    }

    async fn execution(&self) -> Execution {
        self.execution_for(self.actor, self.external_inputs()).await
    }

    async fn execution_for(&self, actor: Uuid, inputs: Value) -> Execution {
        process_execution::open(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start {
                actor,
                action: "access.resolve_account",
                inputs,
                dry_run: false,
            },
        )
        .await
    }

    async fn open_status(&self, actor: Uuid, inputs: Value) -> StatusCode {
        process_execution::open_status(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start {
                actor,
                action: "access.resolve_account",
                inputs,
                dry_run: false,
            },
        )
        .await
    }

    /// An operator whose only access authority is the named permission set.
    async fn actor_with(&self, permissions: &[&str]) -> Uuid {
        let role = format!("resolve-role-{}", Uuid::new_v4());
        let role_id: Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
            .bind(&role)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into role_permission(role_id,permission_id) \
             select $1,id from permission where name=any($2)",
        )
        .bind(role_id)
        .bind(permissions)
        .execute(&self.pool)
        .await
        .unwrap();
        let (_, actor) =
            common::authenticated_cookie_and_principal(&self.public, &self.pool, &role).await;
        actor
    }

    async fn resolve(&self, execution: &Execution) -> (StatusCode, Value) {
        self.resolve_inputs(execution, execution.inputs.clone()).await
    }

    async fn resolve_inputs(&self, execution: &Execution, inputs: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(
            &self.internal,
            "POST",
            &format!("/internal/runs/{}/access-account-resolution", execution.temporal),
            Some(&self.token),
            json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":inputs}),
        )
        .await
    }

    async fn account(&self) -> (Uuid, Uuid) {
        let person = sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Isolated resolve target') returning id")
            .bind(self.source).fetch_one(&self.pool).await.unwrap();
        let account = sqlx::query_scalar(
            "insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,'cn=isolated,dc=test') returning id",
        )
        .bind(self.source)
        .bind(&self.external_id)
        .bind(person)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        (person, account)
    }

    async fn sync_publication_barrier(
        &self,
        account: Uuid,
    ) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let name = format!("sync_publish_{}", self.source.simple());
        let key = format!("sync-publication-barrier/{}", self.source);
        // Identifiers and literals interpolate only typed UUIDs and fixed prefixes;
        // PostgreSQL DDL cannot bind the trigger name or its WHEN predicate.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "create function {name}() returns trigger language plpgsql as $$
             begin perform pg_advisory_xact_lock(hashtextextended('{key}',0)); return new; end $$;
             create trigger {name} after update of attributes on account
             for each row when (new.id='{account}'::uuid) execute function {name}();"
        )))
        .execute(&self.pool)
        .await
        .expect("owned source publication barrier");
        let mut barrier = self.pool.begin().await.expect("barrier transaction");
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(key)
            .execute(&mut *barrier)
            .await
            .expect("hold publication barrier");
        barrier
    }
}

#[tokio::test]
async fn resolution_and_sync_publish_without_source_account_lock_inversion() {
    let f = Arc::new(Fixture::new().await);
    let (person, account) = f.account().await;
    let execution = f.execution().await;
    let mut barrier = f.sync_publication_barrier(account).await;
    let pid: i32 = sqlx::query_scalar("select pg_backend_pid()")
        .fetch_one(&mut *barrier)
        .await
        .expect("barrier backend");
    let sync = {
        let f = Arc::clone(&f);
        tokio::spawn(async move {
            common::request_with_bearer_and_body(
                &f.internal,
                "POST",
                "/internal/sync/people",
                Some(&f.token),
                json!({"source_id":f.source,"accounts":[
                    {"external_id":f.external_id,"locator_dn":"cn=isolated,dc=test","attributes":{"login":"isolated"},"manager_external_id":null}
                ],"groups":[],"memberships":[]}),
            )
            .await
        })
    };
    lock_queue::blocked_writers(&f.pool, pid, 1).await;
    let resolution = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { f.resolve(&execution).await })
    };
    lock_queue::blocked_writers(&f.pool, pid, 2).await;
    barrier.rollback().await.expect("release source publication");
    let (synced, resolved) = tokio::time::timeout(Duration::from_secs(10), async {
        (sync.await.expect("sync task"), resolution.await.expect("resolution task"))
    })
    .await
    .expect("both transactions finish after releasing the barrier");
    assert_eq!(synced.0, StatusCode::OK, "canonical sync must commit: {}", synced.1);
    assert_eq!(
        resolved.0,
        StatusCode::OK,
        "resolver must not become a deadlock victim: {}",
        resolved.1
    );
    assert_eq!(
        resolved.1,
        json!({"source_id":f.source,"account":{
            "source_id":f.source,"person_id":person,"account_id":account,
            "external_id":f.external_id
        }})
    );
}

#[tokio::test]
async fn missing_then_synced_account_resolves_exact_inventory_identity_without_inserts() {
    let f = Fixture::new().await;
    let execution = f.execution().await;
    let (status, missing) = f.resolve(&execution).await;
    assert_eq!(status, StatusCode::OK, "{missing}");
    assert_eq!(missing, json!({"source_id":f.source,"account":null}));
    let count: i64 = sqlx::query_scalar("select count(*) from account where source_id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "resolver cannot fabricate an account or person");
    let (person, account) = f.account().await;
    let expected = json!({"source_id":f.source,"account":{"source_id":f.source,"person_id":person,"account_id":account,"external_id":f.external_id}});
    let (status, resolved) = f.resolve(&execution).await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved, expected);
    assert_eq!(f.resolve(&execution).await.1, expected);
    let records: i64 =
        sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
            .bind(execution.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(records, 1);
}

#[tokio::test]
async fn source_identity_is_rechecked_after_waiting_for_the_snapshot_writer() {
    for rename in [true, false] {
        let f = Arc::new(Fixture::new().await);
        let execution = f.execution().await;
        let step = execution.step;
        let mut writer = f.pool.begin().await.unwrap();
        let pid: i32 =
            sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *writer).await.unwrap();
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text,0))")
            .bind(f.source)
            .execute(&mut *writer)
            .await
            .unwrap();
        let resolution = {
            let f = Arc::clone(&f);
            tokio::spawn(async move { f.resolve(&execution).await })
        };
        lock_queue::blocked_writers(&f.pool, pid, 1).await;
        if rename {
            sqlx::query("update source set name=$2 where id=$1")
                .bind(f.source)
                .bind(format!("renamed-{}", f.source))
                .execute(&mut *writer)
                .await
                .unwrap();
        } else {
            sqlx::query("update source set kind='notify.smtp' where id=$1")
                .bind(f.source)
                .execute(&mut *writer)
                .await
                .unwrap();
        }
        writer.commit().await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(10), resolution)
            .await
            .expect("resolution resumes after snapshot publication")
            .unwrap();
        assert_eq!(
            result.0,
            if rename { StatusCode::OK } else { StatusCode::UNPROCESSABLE_ENTITY },
            "{}",
            result.1
        );
        let records: i64 =
            sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
                .bind(step)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(records, i64::from(rename), "only the unchanged UUID and kind may be recorded");
    }
}

#[tokio::test]
async fn absent_unlinked_and_wrong_source_never_return_invented_ids() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let execution = f.execution().await;
    sqlx::query("update account set absent_since=now() where id=$1")
        .bind(account)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.1["account"], Value::Null);
    sqlx::query("update account set absent_since=null,person_id=null where id=$1")
        .bind(account)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.1["account"], Value::Null);
    let other =
        common::insert_source_with_config(&f.pool, &format!("other-{}", Uuid::new_v4()), json!({}))
            .await;
    sqlx::query("update account set source_id=$2, person_id=$3 where id=$1")
        .bind(account)
        .bind(other)
        .bind(person)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.1["account"], Value::Null);
}

#[tokio::test]
async fn source_uuid_replay_and_changed_retry_inputs_cannot_redirect_resolution() {
    let f = Fixture::new().await;
    // Expressions are worker-resolved, but the per-step accepted basis is durable.
    let mut execution = process_execution::open(
        &f.pool,
        &f.internal,
        &f.token,
        process_execution::Start {
            actor: f.actor,
            action: "access.resolve_account",
            inputs: json!({"selector":{"kind":"external",
                "source_id":"{{ form.source_id }}","external_id":"{{ form.external_id }}"}}),
            dry_run: false,
        },
    )
    .await;
    execution.inputs = f.external_inputs();
    assert_eq!(f.resolve(&execution).await.0, StatusCode::OK);
    execution.inputs["selector"]["external_id"] = json!(Uuid::new_v4().to_string());
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
    execution.inputs = f.external_inputs();
    sqlx::query("update source set name=$2 where id=$1")
        .bind(f.source)
        .bind(format!("renamed-{}", Uuid::new_v4()))
        .execute(&f.pool)
        .await
        .unwrap();
    let other = common::insert_source_with_config(&f.pool, &f.source_name, json!({})).await;
    assert_eq!(f.resolve(&execution).await.0, StatusCode::OK);
    execution.inputs["selector"]["source_id"] = json!(other);
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
    // The declared literal kind is part of the accepted basis, not a hint.
    let (person, account) = f.account().await;
    execution.inputs = f.registry_inputs(person, account);
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn pin_cancel_and_current_rights_rejection_write_no_resolution_identity() {
    let f = Fixture::new().await;
    let mut execution = f.execution().await;
    let original = execution.pin.clone();
    execution.pin["content_digest"] = json!(format!("sha256:{}", "a".repeat(64)));
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
    execution.pin = original;
    sqlx::query("update run set cancel_requested_at=now() where id=$1")
        .bind(execution.run)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
    sqlx::query("update run set cancel_requested_at=null where id=$1")
        .bind(execution.run)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("update principal set oidc_groups='{}' where id=$1")
        .bind(f.actor)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let records: i64 =
        sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
            .bind(execution.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(records, 0);
}

#[tokio::test]
async fn retired_person_conflicts_and_recorded_basis_cannot_be_erased() {
    let f = Fixture::new().await;
    let (person, _) = f.account().await;
    let execution = f.execution().await;
    assert_eq!(f.resolve(&execution).await.0, StatusCode::OK);
    sqlx::query("update person set retired_at=now() where id=$1")
        .bind(person)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.resolve(&execution).await.0, StatusCode::CONFLICT);
    let error = sqlx::query("delete from access_account_resolution where step_id=$1")
        .bind(execution.step)
        .execute(&f.pool)
        .await
        .unwrap_err();
    assert_eq!(error.as_database_error().unwrap().code().as_deref(), Some("UR169"));
}

#[tokio::test]
async fn identity_route_rejects_old_shape_mixed_and_malformed_selectors() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let execution = f.execution().await;
    let path = format!("/internal/runs/{}/access-account-resolution", execution.temporal);
    for inputs in [
        // The historical body is rejected, not reinterpreted.
        json!({"source_id":f.source,"external_id":f.external_id}),
        json!({"source_name":f.source_name,"external_id":f.external_id}),
        json!({}),
        json!({"selector":null}),
        json!({"selector":"external"}),
        json!({"selector":{"kind":"external","source_id":f.source}}),
        json!({"selector":{"kind":"external","source_id":f.source,"external_id":f.external_id,"unknown":true}}),
        json!({"selector":{"kind":"registry","account_id":account,"person_id":person,
            "source_id":f.source,"external_id":f.external_id}}),
        json!({"selector":{"kind":"external","source_id":f.source,"external_id":f.external_id,
            "person_id":person}}),
        json!({"selector":{"kind":"unknown","source_id":f.source,"external_id":f.external_id}}),
        json!({"selector":{"source_id":f.source,"external_id":f.external_id}}),
        json!({"selector":{"kind":"external","source_id":"not-a-uuid","external_id":f.external_id}}),
        json!({"selector":{"kind":"external","source_id":f.source,"external_id":"not-a-uuid"}}),
        json!({"selector":{"kind":"external","source_id":f.source,"external_id":f.external_id},
            "source_id":f.source}),
    ] {
        let (status, body) = common::request_with_bearer_and_body(
            &f.internal,
            "POST",
            &path,
            Some(&f.token),
            json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":inputs}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let count: i64 =
        sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
            .bind(execution.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn identity_old_accepted_shape_and_name_expression_cannot_be_rewritten() {
    let f = Fixture::new().await;
    let mut execution = process_execution::open(&f.pool, &f.internal, &f.token,
        process_execution::Start { actor:f.actor, action:"access.resolve_account",
            inputs:json!({"source_name":"{{ form.source_name }}","external_id":"{{ form.external_id }}"}), dry_run:false }).await;
    assert_eq!(f.resolve(&execution).await.0, StatusCode::BAD_REQUEST);
    execution.inputs = json!({"source_id":f.source,"external_id":f.external_id});
    assert_eq!(f.resolve(&execution).await.0, StatusCode::BAD_REQUEST);
    let count: i64 =
        sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
            .bind(execution.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "old accepted pins cannot be silently repinned");
}

fn assert_refused((status, body): (StatusCode, Value)) {
    assert!(!status.is_success(), "registry resolution must refuse: {body}");
    assert!(
        body.get("account").is_none(),
        "a refused registry resolution never answers with an account: {body}"
    );
}

#[tokio::test]
async fn registry_selector_resolves_a_stored_account_without_sources_manage() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let actor = f.actor_with(&["runs.start", "access.manage", "people.read"]).await;
    let execution = f.execution_for(actor, f.registry_inputs(person, account)).await;
    let before: String = sqlx::query_scalar("select xmin::text from account where id=$1")
        .bind(account)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let (status, body) = f.resolve(&execution).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"source_id":f.source,"account":{
            "source_id":f.source,"person_id":person,"account_id":account,
            "external_id":f.external_id
        }}),
        "the registry branch answers with the stored canonical external_id"
    );
    let after: String = sqlx::query_scalar("select xmin::text from account where id=$1")
        .bind(account)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(before, after, "registry resolution must not write the inventory row");
    let records: i64 =
        sqlx::query_scalar("select count(*) from access_account_resolution where step_id=$1")
            .bind(execution.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(records, 1);
}

#[tokio::test]
async fn selector_kind_decides_the_permission_and_external_keeps_sources_manage() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    // people.read is not directory synchronisation authority: the pinned tree
    // is refused at admission, before any journal step exists.
    let reader = f.actor_with(&["runs.start", "access.manage", "people.read"]).await;
    assert_eq!(f.open_status(reader, f.external_inputs()).await, StatusCode::UNPROCESSABLE_ENTITY);
    // sources.manage does not admit the registry branch.
    let synchroniser = f.actor_with(&["runs.start", "access.manage", "sources.manage"]).await;
    assert_eq!(
        f.open_status(synchroniser, f.registry_inputs(person, account)).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // The external branch keeps its success path with sources.manage.
    let external = f.execution_for(synchroniser, f.external_inputs()).await;
    let (status, body) = f.resolve(&external).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["external_id"], json!(f.external_id));
}

#[tokio::test]
async fn registry_selector_refuses_unusable_or_mismatched_identities() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let stranger: Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name) values($1,'Another registry person') returning id",
    )
    .bind(f.source)
    .fetch_one(&f.pool)
    .await
    .unwrap();

    // A person the account does not belong to.
    let execution = f.execution_for(f.actor, f.registry_inputs(stranger, account)).await;
    assert_refused(f.resolve(&execution).await);

    // A directory source that does not own the account.
    let other = common::insert_source_with_config(
        &f.pool,
        &format!("registry-{}", Uuid::new_v4()),
        json!({}),
    )
    .await;
    let execution = f
        .execution_for(
            f.actor,
            json!({"selector":{"kind":"registry",
        "account_id":account,"person_id":person,"source_id":other}}),
        )
        .await;
    assert_refused(f.resolve(&execution).await);

    // A source that is not a directory at all.
    let mail: Uuid = sqlx::query_scalar(
        "insert into source(name,kind,config) values($1,'notify.smtp','{}'::jsonb) returning id",
    )
    .bind(format!("registry-mail-{}", Uuid::new_v4()))
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let execution = f
        .execution_for(
            f.actor,
            json!({"selector":{"kind":"registry",
        "account_id":account,"person_id":person,"source_id":mail}}),
        )
        .await;
    assert_refused(f.resolve(&execution).await);

    // An absent stored account is refused rather than synchronized.
    let absent: Uuid = sqlx::query_scalar(
        "insert into account(source_id,external_id,person_id,locator_dn,absent_since) \
         values($1,$2,$3,'cn=absent,dc=test',now()) returning id",
    )
    .bind(f.source)
    .bind(Uuid::new_v4().to_string())
    .bind(person)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let execution = f.execution_for(f.actor, f.registry_inputs(person, absent)).await;
    assert_refused(f.resolve(&execution).await);

    // A resolved account that is not linked to the selected person.
    let unlinked: Uuid = sqlx::query_scalar(
        "insert into account(source_id,external_id,locator_dn) \
         values($1,$2,'cn=unlinked,dc=test') returning id",
    )
    .bind(f.source)
    .bind(Uuid::new_v4().to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let execution = f.execution_for(f.actor, f.registry_inputs(person, unlinked)).await;
    assert_refused(f.resolve(&execution).await);

    // A retired person with a stored account is refused.
    let retired_person: Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name,retired_at) \
         values($1,'Retired registry person',now()) returning id",
    )
    .bind(f.source)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let retired_person_account: Uuid = sqlx::query_scalar(
        "insert into account(source_id,external_id,person_id,locator_dn) \
         values($1,$2,$3,'cn=retired-person,dc=test') returning id",
    )
    .bind(f.source)
    .bind(Uuid::new_v4().to_string())
    .bind(retired_person)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let execution =
        f.execution_for(f.actor, f.registry_inputs(retired_person, retired_person_account)).await;
    assert_refused(f.resolve(&execution).await);

    // A retired account needs the real retirement operation the fence checks;
    // the account transition is lawful and the registry must still refuse it.
    let account_external: String =
        sqlx::query_scalar("select external_id from account where id=$1")
            .bind(account)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let retirement_operation: Uuid = sqlx::query_scalar(
        "insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin,status,lease_id,result) \
         values($1,$2,$3,$4,$5,'{}',(select updated_at from source where id=$3),'registry-fixture','directory.ldap',$6,'{}','{}','{}','succeeded',$7,$8) returning id",
    )
    .bind(Uuid::new_v4())
    .bind(f.actor)
    .bind(f.source)
    .bind(json!({"target":{"kind":"object","ref":{"source_id":f.source,"resource_type":"user","external_id":account_external}}}))
    .bind(format!("registry-retire-{}", Uuid::new_v4()))
    .bind(common::TEST_CONTENT_DIGEST)
    .bind(Uuid::new_v4())
    .bind(json!({"status":"applied"}))
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "update account set directory_retired_at=now(),directory_retirement_operation_id=$2,absent_since=now() where id=$1",
    )
    .bind(account)
    .bind(retirement_operation)
    .execute(&f.pool)
    .await
    .unwrap();
    let execution = f.execution_for(f.actor, f.registry_inputs(person, account)).await;
    assert_refused(f.resolve(&execution).await);
}

#[tokio::test]
async fn registry_replay_of_changed_identity_inputs_is_a_conflict() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let mut execution = process_execution::open(
        &f.pool,
        &f.internal,
        &f.token,
        process_execution::Start {
            actor: f.actor,
            action: "access.resolve_account",
            inputs: json!({"selector":{"kind":"registry",
                "account_id":"{{ steps.resolve_account.output.account_id }}",
                "person_id":"{{ steps.resolve_account.output.person_id }}",
                "source_id":"{{ steps.resolve_account.output.source_id }}"}}),
            dry_run: false,
        },
    )
    .await;
    execution.inputs = f.registry_inputs(person, account);
    assert_eq!(f.resolve(&execution).await.0, StatusCode::OK);
    assert_eq!(f.resolve(&execution).await.0, StatusCode::OK, "an unchanged replay is stable");

    let changed_account = f.registry_inputs(person, Uuid::new_v4());
    assert_eq!(f.resolve_inputs(&execution, changed_account).await.0, StatusCode::CONFLICT);
    let changed_person = f.registry_inputs(Uuid::new_v4(), account);
    assert_eq!(f.resolve_inputs(&execution, changed_person).await.0, StatusCode::CONFLICT);
    let other = common::insert_source_with_config(
        &f.pool,
        &format!("replay-{}", Uuid::new_v4()),
        json!({}),
    )
    .await;
    let changed_source = json!({"selector":{"kind":"registry","account_id":account,
        "person_id":person,"source_id":other}});
    assert_eq!(f.resolve_inputs(&execution, changed_source).await.0, StatusCode::CONFLICT);
    // A different well-formed selector kind is a changed basis too.
    assert_eq!(f.resolve_inputs(&execution, f.external_inputs()).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn expression_selector_kind_is_unproven_and_accepts_the_materialized_kind() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    // The pinned node carries an expression: admission requires both implied
    // permissions, and execution must decide the branch from the materialized
    // selector rather than comparing the raw expression with a literal.
    for kind in ["{{ form.kind }}", "{% if form.registry %}registry{% endif %}"] {
        let execution = f
            .execution_for(
                f.actor,
                json!({"selector":{"kind":kind,"account_id":account,
                    "person_id":person,"source_id":f.source}}),
            )
            .await;
        let (status, body) = f.resolve_inputs(&execution, f.registry_inputs(person, account)).await;
        assert_eq!(status, StatusCode::OK, "{kind}: {body}");
        assert_eq!(body["account"]["account_id"], json!(account));
    }
}

#[tokio::test]
async fn literal_selector_kind_mismatch_is_refused() {
    let f = Fixture::new().await;
    let (person, account) = f.account().await;
    let execution = f.execution_for(f.actor, f.external_inputs()).await;
    let (status, body) = f.resolve_inputs(&execution, f.registry_inputs(person, account)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}
