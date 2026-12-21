//! Delegated `access.grant` authority is source-scoped, exact-object and live.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

mod common;
#[path = "common/process_execution.rs"]
mod process_execution;
use process_execution::Execution;

const ALL_DELEGATED: [&str; 4] = ["runs.start", "access.manage", "access.read", "people.read"];

struct Delegate {
    cookie: String,
    actor: Uuid,
    role: Uuid,
}

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    token: String,
    admin_cookie: String,
    admin_actor: Uuid,
    source: Uuid,
    person: Uuid,
    account: Uuid,
    group: Uuid,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (admin_cookie, admin_actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let source = common::insert_source_with_config(
            &pool,
            &format!("delegated-{}", Uuid::new_v4()),
            json!({"allow_writes": true}),
        )
        .await;
        let person: Uuid = sqlx::query_scalar(
            "insert into person(primary_source_id,display_name) values($1,'Delegated target') returning id",
        )
        .bind(source)
        .fetch_one(&pool)
        .await
        .unwrap();
        let account: Uuid = sqlx::query_scalar(
            "insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,$4) returning id",
        )
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .bind(person)
        .bind(format!("uid={},dc=delegated,dc=test", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .unwrap();
        let group: Uuid = sqlx::query_scalar(
            "insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,$2,$3,'{\"membership_support\":\"member_dn\"}') returning id",
        )
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .bind(format!("cn={},dc=delegated,dc=test", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .unwrap();
        let token = format!("delegated-worker-{}", Uuid::new_v4());
        let internal = common::internal_router(pool.clone(), &token);
        process_execution::managed_directory(
            &pool,
            &public,
            &admin_cookie,
            admin_actor,
            source,
            account,
            group,
        )
        .await;
        Self {
            pool,
            public,
            internal,
            token,
            admin_cookie,
            admin_actor,
            source,
            person,
            account,
            group,
        }
    }

    fn grant_inputs(&self) -> Value {
        let expires_at = (OffsetDateTime::now_utc() + Duration::days(30))
            .replace_nanosecond(0)
            .unwrap()
            .format(&Rfc3339)
            .unwrap();
        json!({
            "person_id": self.person,
            "account_id": self.account,
            "group_id": self.group,
            "expires_at": expires_at,
            "notice_policy": {"stages": []},
        })
    }

    fn eligibility_body(&self, action: &str) -> Value {
        json!({
            "action": action,
            "person_id": self.person,
            "account_id": self.account,
            "group_id": self.group,
        })
    }

    async fn delegate(&self, permissions: &[&str]) -> Delegate {
        let role_name = format!("delegated-role-{}", Uuid::new_v4());
        let role: Uuid = sqlx::query_scalar("insert into role(name) values($1) returning id")
            .bind(&role_name)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "insert into role_permission(role_id,permission_id) \
             select $1,id from permission where name=any($2)",
        )
        .bind(role)
        .bind(permissions)
        .execute(&self.pool)
        .await
        .unwrap();
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&self.public, &self.pool, &role_name).await;
        process_execution::managed_directory(
            &self.pool,
            &self.public,
            &self.admin_cookie,
            actor,
            self.source,
            self.account,
            self.group,
        )
        .await;
        Delegate { cookie, actor, role }
    }

    async fn eligibility(&self, cookie: &str, body: Value) -> (StatusCode, Value) {
        common::request(&self.public, "POST", "/api/access/eligibility", Some(cookie), Some(body))
            .await
    }

    async fn open(&self, actor: Uuid, action: &str, inputs: Value) -> Execution {
        process_execution::open(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start { actor, action, inputs, dry_run: false },
        )
        .await
    }

    async fn post(&self, execution: &Execution) -> (StatusCode, Value) {
        self.worker(
            "POST",
            &format!("/internal/runs/{}/access-actions", execution.temporal),
            json!({
                "step_id": execution.step,
                "attempt": 1,
                "pin": execution.pin,
                "inputs": execution.inputs,
            }),
        )
        .await
    }

    async fn worker(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, method, path, Some(&self.token), body)
            .await
    }

    async fn claim_apply(&self, grant: &str) -> (StatusCode, Value) {
        self.worker(
            "POST",
            &format!("/internal/grants/{grant}/write-claim"),
            json!({"operation_id": Uuid::new_v4(), "kind": "apply"}),
        )
        .await
    }

    async fn issue_token(&self, actor: Uuid, permissions: &[&str]) -> Uuid {
        sqlx::query_scalar(
            "insert into api_token(principal_id,name,token_hash,permissions) \
             values($1,$2,$3,$4) returning id",
        )
        .bind(actor)
        .bind(format!("delegated-token-{}", Uuid::new_v4()))
        .bind(Uuid::new_v4().as_bytes().as_slice())
        .bind(permissions)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn remove_permission(&self, role: Uuid, permission: &str) {
        sqlx::query(
            "delete from role_permission where role_id=$1 \
             and permission_id=(select id from permission where name=$2)",
        )
        .bind(role)
        .bind(permission)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn restore_permission(&self, role: Uuid, permission: &str) {
        sqlx::query(
            "insert into role_permission(role_id,permission_id) \
             select $1,id from permission where name=$2 \
             on conflict do nothing",
        )
        .bind(role)
        .bind(permission)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn grant_count(&self) -> i64 {
        sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
            .bind(self.person)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn command_count(&self, step: Uuid) -> i64 {
        sqlx::query_scalar("select count(*) from access_process_command where step_id=$1")
            .bind(step)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn effect_count(&self, command: Uuid) -> i64 {
        sqlx::query_scalar("select count(*) from access_process_effect where command_id=$1")
            .bind(command)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test]
async fn delegated_operator_grants_and_claims_with_exact_object_scopes(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let d = f.delegate(&ALL_DELEGATED).await;

    let (status, eligibility) = f.eligibility(&d.cookie, f.eligibility_body("access.grant")).await;
    assert_eq!(status, StatusCode::OK, "{eligibility}");
    assert_eq!(eligibility["eligible"], json!(true), "{eligibility}");
    assert_eq!(eligibility["reason"], Value::Null, "{eligibility}");

    let execution = f.open(d.actor, "access.grant", f.grant_inputs()).await;
    let retained_run: Uuid = sqlx::query_scalar("select id from run where temporal_run_id=$1")
        .bind(&execution.temporal)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(retained_run, execution.run);
    let (status, accepted) = f.post(&execution).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["command_state"], json!("pending"), "{accepted}");
    let grant = accepted["grant_ids"][0].as_str().expect("grant id").to_owned();
    let recorded_by: Uuid =
        sqlx::query_scalar("select granted_by_principal_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(recorded_by, d.actor);

    let (status, claim) = f.claim_apply(&grant).await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], json!(true), "{claim}");
    let claimed: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(claimed.is_some(), "the delegated apply claim acquired the write");
}

#[sqlx::test]
async fn delegated_grant_requires_all_four_permissions_at_each_decision(pool: PgPool) {
    let f = Fixture::new(pool).await;
    for missing in ALL_DELEGATED {
        let permissions: Vec<&str> =
            ALL_DELEGATED.into_iter().filter(|permission| *permission != missing).collect();
        let d = f.delegate(&permissions).await;

        let (status, eligibility) =
            f.eligibility(&d.cookie, f.eligibility_body("access.grant")).await;
        if missing == "access.read" {
            assert_eq!(status, StatusCode::FORBIDDEN, "{missing}: {eligibility}");
        } else {
            assert_eq!(status, StatusCode::OK, "{missing}: {eligibility}");
            assert_eq!(eligibility["eligible"], json!(false), "{missing}: {eligibility}");
            assert_eq!(
                eligibility["reason"],
                json!("managed_access_unavailable"),
                "{missing}: {eligibility}"
            );
        }

        let start = process_execution::Start {
            actor: d.actor,
            action: "access.grant",
            inputs: f.grant_inputs(),
            dry_run: false,
        };
        if matches!(missing, "runs.start" | "access.manage") {
            assert_eq!(
                process_execution::open_status(&f.pool, &f.internal, &f.token, start).await,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{missing}: process start must require the execution permissions"
            );
        } else {
            let execution = process_execution::open(&f.pool, &f.internal, &f.token, start).await;
            let (status, body) = f.post(&execution).await;
            assert_eq!(status, StatusCode::CONFLICT, "{missing}: {body}");
            assert_eq!(body["code"], json!("access_admission_rejected"), "{missing}: {body}");
            assert_eq!(f.command_count(execution.step).await, 0, "{missing}");
        }
        assert_eq!(f.grant_count().await, 0, "{missing}: refused command persisted no grant");
    }
}

#[sqlx::test]
async fn delegated_grant_requires_exact_object_target_and_account_scopes(pool: PgPool) {
    let f = Fixture::new(pool).await;
    for case in ["missing_target", "missing_account", "account_collection"] {
        let d = f.delegate(&ALL_DELEGATED).await;
        match case {
            "missing_target" => {
                sqlx::query(
                    "delete from resource_operation_grant where principal_id=$1 and source_id=$2 \
                     and resource_type='group' and operation='grant' and target='object'",
                )
                .bind(d.actor)
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            "missing_account" => {
                sqlx::query(
                    "delete from resource_operation_grant where principal_id=$1 and source_id=$2 \
                     and resource_type='user' and operation='access.grant' and target='object'",
                )
                .bind(d.actor)
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            "account_collection" => {
                sqlx::query(
                    "delete from resource_operation_grant where principal_id=$1 and source_id=$2 \
                     and resource_type='user' and operation='access.grant' and target='object'",
                )
                .bind(d.actor)
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
                sqlx::query(
                    "insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) \
                     values($1,$2,'user','access.grant','collection',array[]::text[],array[]::text[])",
                )
                .bind(d.actor)
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            _ => unreachable!(),
        }

        let (status, eligibility) =
            f.eligibility(&d.cookie, f.eligibility_body("access.grant")).await;
        assert_eq!(status, StatusCode::OK, "{case}: {eligibility}");
        assert_eq!(eligibility["eligible"], json!(false), "{case}: {eligibility}");
        assert_eq!(
            eligibility["reason"],
            json!("managed_access_unavailable"),
            "{case}: {eligibility}"
        );

        let execution = f.open(d.actor, "access.grant", f.grant_inputs()).await;
        let (status, body) = f.post(&execution).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert_eq!(body["code"], json!("access_admission_rejected"), "{case}: {body}");
        assert_eq!(f.command_count(execution.step).await, 0, "{case}");
        assert_eq!(f.grant_count().await, 0, "{case}");
    }
}

#[sqlx::test]
async fn delegated_authority_does_not_extend_to_other_access_actions(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let d = f.delegate(&ALL_DELEGATED).await;

    let (status, adopt) = f.eligibility(&d.cookie, f.eligibility_body("access.adopt")).await;
    assert_eq!(status, StatusCode::OK, "{adopt}");
    assert_eq!(adopt["eligible"], json!(false), "{adopt}");
    assert_eq!(adopt["reason"], json!("managed_access_unavailable"), "{adopt}");

    let admin_execution = f.open(f.admin_actor, "access.grant", f.grant_inputs()).await;
    let (status, accepted) = f.post(&admin_execution).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let grant = accepted["grant_ids"][0].as_str().expect("grant id").to_owned();

    for (action, inputs) in [
        (
            "access.renew",
            json!({"action": "access.renew", "person_id": f.person, "grant_id": grant}),
        ),
        (
            "access.revoke",
            json!({"action": "access.revoke", "person_id": f.person, "scope": "grant", "grant_id": grant}),
        ),
    ] {
        let (status, eligibility) = f.eligibility(&d.cookie, inputs).await;
        assert_eq!(status, StatusCode::OK, "{action}: {eligibility}");
        assert_eq!(eligibility["eligible"], json!(false), "{action}: {eligibility}");
        assert_eq!(
            eligibility["reason"],
            json!("managed_access_unavailable"),
            "{action}: {eligibility}"
        );
    }

    let revoke = f
        .open(
            d.actor,
            "access.revoke",
            json!({"person_id": f.person, "scope": "grant", "grant_id": grant}),
        )
        .await;
    let (status, body) = f.post(&revoke).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("access_admission_rejected"), "{body}");
    let revoked_at: Option<OffsetDateTime> =
        sqlx::query_scalar("select revoked_at from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(revoked_at.is_none(), "a delegated operator cannot revoke without sources.manage");
}

#[sqlx::test]
async fn delegated_changed_authority_is_revalidated_at_execution_and_claim(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let d = f.delegate(&ALL_DELEGATED).await;

    f.remove_permission(d.role, "access.read").await;
    let refused = f.open(d.actor, "access.grant", f.grant_inputs()).await;
    let (status, body) = f.post(&refused).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("access_admission_rejected"), "{body}");
    assert_eq!(f.command_count(refused.step).await, 0);
    assert_eq!(f.grant_count().await, 0);

    f.restore_permission(d.role, "access.read").await;
    let accepted_execution = f.open(d.actor, "access.grant", f.grant_inputs()).await;
    let (status, accepted) = f.post(&accepted_execution).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let grant = accepted["grant_ids"][0].as_str().expect("grant id").to_owned();
    let command: Uuid = accepted["command_id"].as_str().expect("command id").parse().unwrap();

    f.remove_permission(d.role, "people.read").await;
    let (status, body) = f.claim_apply(&grant).await;
    assert!(!status.is_success(), "lost people.read must refuse the apply claim: {status} {body}");
    let write: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(write.is_none(), "refused claim must not acquire the directory write");
    assert_eq!(f.effect_count(command).await, 0);

    f.restore_permission(d.role, "people.read").await;
    sqlx::query(
        "delete from resource_operation_grant where principal_id=$1 and source_id=$2 \
         and resource_type='user' and operation='access.grant' and target='object'",
    )
    .bind(d.actor)
    .bind(f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    let (status, body) = f.claim_apply(&grant).await;
    assert!(
        !status.is_success(),
        "removed account scope must refuse the apply claim: {status} {body}"
    );
    let write: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(write.is_none());
    assert_eq!(f.effect_count(command).await, 0);
}

#[sqlx::test]
async fn request_execution_authority_governs_delegated_admission_and_claim(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;

    // A token ceiling without people.read keeps process start but refuses the
    // delegated admission even though the principal still carries the permission.
    let d = f.delegate(&ALL_DELEGATED).await;
    let limited_permissions = ["runs.start", "access.manage", "access.read"];
    let limited_token = f.issue_token(d.actor, &limited_permissions).await;
    let limited = process_execution::open_with_authority(
        &f.pool,
        &f.internal,
        &f.token,
        process_execution::Start {
            actor: d.actor,
            action: "access.grant",
            inputs: f.grant_inputs(),
            dry_run: false,
        },
        (limited_token, &limited_permissions),
    )
    .await;
    let (status, body) = f.post(&limited).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("access_admission_rejected"), "{body}");
    assert_eq!(f.grant_count().await, 0);

    // A source manager keeps the existing collection fallback under principal
    // authority, but a token-scoped request without sources.manage is only the
    // strict delegated role and cannot expand through the collection row.
    sqlx::query(
        "delete from resource_operation_grant where principal_id=$1 and source_id=$2 \
         and resource_type='user' and operation='access.grant' and target='object'",
    )
    .bind(f.admin_actor)
    .bind(f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) \
         values($1,$2,'user','access.grant','collection',array[]::text[],array[]::text[])",
    )
    .bind(f.admin_actor)
    .bind(f.source)
    .execute(&f.pool)
    .await
    .unwrap();
    let delegated_token = f.issue_token(f.admin_actor, &ALL_DELEGATED).await;
    let token_scoped = process_execution::open_with_authority(
        &f.pool,
        &f.internal,
        &f.token,
        process_execution::Start {
            actor: f.admin_actor,
            action: "access.grant",
            inputs: f.grant_inputs(),
            dry_run: false,
        },
        (delegated_token, &ALL_DELEGATED),
    )
    .await;
    let (status, body) = f.post(&token_scoped).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], json!("access_admission_rejected"), "{body}");
    assert_eq!(f.grant_count().await, 0);

    let manager_execution = f.open(f.admin_actor, "access.grant", f.grant_inputs()).await;
    let (status, manager_accepted) = f.post(&manager_execution).await;
    assert_eq!(status, StatusCode::OK, "{manager_accepted}");

    // A revoked request token refuses the effect claim without acquiring the write.
    let f2 = Fixture::new(pool).await;
    let d2 = f2.delegate(&ALL_DELEGATED).await;
    let token = f2.issue_token(d2.actor, &ALL_DELEGATED).await;
    let execution = process_execution::open_with_authority(
        &f2.pool,
        &f2.internal,
        &f2.token,
        process_execution::Start {
            actor: d2.actor,
            action: "access.grant",
            inputs: f2.grant_inputs(),
            dry_run: false,
        },
        (token, &ALL_DELEGATED),
    )
    .await;
    let (status, accepted) = f2.post(&execution).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let grant = accepted["grant_ids"][0].as_str().expect("grant id").to_owned();
    let command: Uuid = accepted["command_id"].as_str().expect("command id").parse().unwrap();
    sqlx::query("update api_token set revoked_at=now() where id=$1")
        .bind(token)
        .execute(&f2.pool)
        .await
        .unwrap();
    let (status, body) = f2.claim_apply(&grant).await;
    assert!(!status.is_success(), "revoked token must refuse the apply claim: {status} {body}");
    let write: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1::uuid")
            .bind(&grant)
            .fetch_one(&f2.pool)
            .await
            .unwrap();
    assert!(write.is_none());
    assert_eq!(f2.effect_count(command).await, 0);
}
