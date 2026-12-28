//! Process-only access boundary against isolated Postgres; no provider is invoked.
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};
use std::sync::Arc;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

mod common;
#[path = "common/lock_queue.rs"]
mod lock_queue;
#[path = "common/process_execution.rs"]
mod process_execution;
use process_execution::Execution;

struct Fixture {
    pool: PgPool,
    public: Router,
    cookie: String,
    source: Uuid,
    internal: Router,
    token: String,
    actor: Uuid,
    person: Uuid,
    account: Uuid,
    group: Uuid,
}

impl Fixture {
    async fn new(pool: PgPool) -> Self {
        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let source = common::insert_source_with_config(
            &pool,
            &format!("process-{}", Uuid::new_v4()),
            json!({"allow_writes":true}),
        )
        .await;
        let person: Uuid = sqlx::query_scalar("insert into person(primary_source_id,display_name) values($1,'Isolated process target') returning id")
            .bind(source).fetch_one(&pool).await.unwrap();
        let account: Uuid = sqlx::query_scalar(
            "insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,$4) returning id",
        )
        .bind(source)
        .bind(Uuid::new_v4().to_string())
        .bind(person)
        .bind(format!("uid={},dc=isolated,dc=test", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .unwrap();
        let group: Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,$2,$3,'{\"membership_support\":\"member_dn\"}') returning id")
            .bind(source).bind(Uuid::new_v4().to_string()).bind(format!("cn={},dc=isolated,dc=test",Uuid::new_v4())).fetch_one(&pool).await.unwrap();
        process_execution::managed_directory(
            &pool, &public, &cookie, actor, source, account, group,
        )
        .await;
        let token = format!("isolated-process-worker-{}", Uuid::new_v4());
        let internal = common::internal_router(pool.clone(), &token);
        Self { pool, public, cookie, source, internal, token, actor, person, account, group }
    }

    fn grant_inputs(&self) -> Value {
        json!({"person_id":self.person,"account_id":self.account,"group_id":self.group,
            "expires_at":future(2),"notice_policy":{"stages":[]}})
    }

    async fn execution(&self, action: &str, inputs: Value) -> Execution {
        process_execution::open(
            &self.pool,
            &self.internal,
            &self.token,
            process_execution::Start { actor: self.actor, action, inputs, dry_run: false },
        )
        .await
    }

    async fn worker(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, method, path, Some(&self.token), body)
            .await
    }

    async fn post(&self, execution: &Execution) -> Value {
        let (status,result) = self.worker("POST",&format!("/internal/runs/{}/access-actions",execution.temporal),
            json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result
    }

    async fn read(&self, execution: &Execution, command: &Value) -> Value {
        let path = format!(
            "/internal/runs/{}/access-actions/{}?step_id={}&attempt=1",
            execution.temporal,
            command["command_id"].as_str().unwrap(),
            execution.step
        );
        let (status, result) =
            common::request_with_bearer(&self.internal, &path, Some(&self.token)).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result
    }

    async fn finish(&self, grant: &Value, kind: &str, owned: bool) {
        let operation = self.claim(grant, kind).await;
        self.acknowledge(grant, operation, kind, true, owned).await;
    }

    async fn claim(&self, grant: &Value, kind: &str) -> Uuid {
        let operation = Uuid::new_v4();
        let (status, claim) = self
            .worker(
                "POST",
                &format!("/internal/grants/{}/write-claim", grant.as_str().unwrap()),
                json!({"operation_id":operation,"kind":kind}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        assert_eq!(claim["claimed"], true);
        operation
    }

    async fn acknowledge(&self, grant: &Value, operation: Uuid, kind: &str, ok: bool, owned: bool) {
        let mut result = json!({"operation_id":operation,"ok":ok});
        if kind == "apply" {
            result["owned"] = json!(owned);
        }
        let (status, result) = self
            .worker(
                "POST",
                &format!("/internal/grants/{}/{}-result", grant.as_str().unwrap(), kind),
                result,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
    }

    async fn repurposed_notice_source(&self) -> (Uuid, String, Execution) {
        let source = common::insert_source_with_config(
            &self.pool,
            &format!("repurposed-{}", Uuid::new_v4()),
            json!({}),
        )
        .await;
        sqlx::query("update source set kind='notify.smtp' where id=$1")
            .bind(source)
            .execute(&self.pool)
            .await
            .unwrap();
        let mut inputs = self.grant_inputs();
        inputs["notice_policy"] = json!({"stages":[{"id":"warning",
            "timing":{"kind":"before_expiry","offset_seconds":3600},
            "source_id":source,"recipients":{"kind":"holder"},"subject":"Isolated notice","body":""}]});
        let execution = self.execution("access.grant", inputs).await;
        sqlx::query("update source set kind='directory.ldap' where id=$1")
            .bind(source)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("update person set primary_source_id=$2 where id=$1")
            .bind(self.person)
            .bind(source)
            .execute(&self.pool)
            .await
            .unwrap();
        let external = Uuid::new_v4().to_string();
        sqlx::query(
            "insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,$4)",
        )
        .bind(source)
        .bind(&external)
        .bind(self.person)
        .bind(format!("uid={external},dc=isolated,dc=test"))
        .execute(&self.pool)
        .await
        .unwrap();
        (source, external, execution)
    }
}

#[sqlx::test]
async fn access_admission_collection_allows_future_account_and_preserves_concrete_receipt(
    pool: PgPool,
) {
    let f = Fixture::new(pool).await;
    let name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let path = format!("/api/sources/{name}/resources/grants");
    let selector = json!({"principal_id":f.actor,"resource_type":"user","operation":"access.grant","target":"object"});
    let (status, body) =
        common::request(&f.public, "DELETE", &path, Some(&f.cookie), Some(selector)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let collection = json!({"principal_id":f.actor,"resource_type":"user","operation":"access.grant","target":"collection","external_ids":[],"attributes":[]});
    let (status, body) =
        common::request(&f.public, "PUT", &path, Some(&f.cookie), Some(collection)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let future_id = Uuid::new_v4().to_string();
    let account: Uuid = sqlx::query_scalar("insert into account(source_id,external_id,person_id,locator_dn) values($1,$2,$3,$4) returning id")
        .bind(f.source).bind(&future_id).bind(f.person)
        .bind(format!("uid={future_id},dc=isolated,dc=test"))
        .fetch_one(&f.pool).await.unwrap();
    let mut inputs = f.grant_inputs();
    inputs["account_id"] = json!(account);
    let execution = f.execution("access.grant", inputs).await;
    let accepted = f.post(&execution).await;
    let receipt: Value =
        sqlx::query_scalar("select provider_receipt from access_grant where id=$1")
            .bind(Uuid::parse_str(accepted["grant_ids"][0].as_str().unwrap()).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipt["references"][0]["reference"]["external_id"], future_id);
    let selector = json!({"principal_id":f.actor,"resource_type":"user","operation":"access.grant","target":"collection"});
    let (status, body) =
        common::request(&f.public, "DELETE", &path, Some(&f.cookie), Some(selector)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", accepted["grant_ids"][0].as_str().unwrap()),
            json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
        )
        .await;
    assert!(!status.is_success());
}

#[sqlx::test]
async fn access_admission_domain_conflict_rolls_back_without_changing_existing_grant(pool: PgPool) {
    let f = Fixture::new(pool).await;
    let first = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&first).await;
    let grant_id = Uuid::parse_str(accepted["grant_ids"][0].as_str().unwrap()).unwrap();
    let before: Value = sqlx::query_scalar("select to_jsonb(g) from access_grant g where id=$1")
        .bind(grant_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let second = f.execution("access.grant", f.grant_inputs()).await;
    let (status, body) = f
        .worker(
            "POST",
            &format!("/internal/runs/{}/access-actions", second.temporal),
            json!({"step_id":second.step,"attempt":1,"pin":second.pin,"inputs":second.inputs}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body,
        json!({"code":"access_admission_rejected","temporal_run_id":second.temporal,"step_id":second.step,"attempt":1,"action":"access.grant"})
    );
    let command_count: i64 =
        sqlx::query_scalar("select count(*) from access_process_command where step_id=$1")
            .bind(second.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let effect_count: i64 = sqlx::query_scalar("select count(*) from access_process_effect e join access_process_command c on c.id=e.command_id where c.step_id=$1")
        .bind(second.step).fetch_one(&f.pool).await.unwrap();
    let grant_count: i64 =
        sqlx::query_scalar("select count(*) from access_grant where account_id=$1 and group_id=$2")
            .bind(f.account)
            .bind(f.group)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let after: Value = sqlx::query_scalar("select to_jsonb(g) from access_grant g where id=$1")
        .bind(grant_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(command_count, 0);
    assert_eq!(effect_count, 0);
    assert_eq!(grant_count, 1);
    assert_eq!(after, before);
}

#[sqlx::test]
async fn access_admission_collection_does_not_cross_policy_keys(pool: PgPool) {
    for case in ["principal", "source", "type", "action", "group"] {
        let f = Fixture::new(pool.clone()).await;
        let name: String = sqlx::query_scalar("select name from source where id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let path = format!("/api/sources/{name}/resources/grants");
        let (status, body) = common::request(&f.public, "DELETE", &path, Some(&f.cookie), Some(json!({"principal_id":f.actor,"resource_type":"user","operation":"access.grant","target":"object"}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{case}: {body}");
        let mut principal = f.actor;
        let mut grant_path = path.clone();
        let mut resource_type = "user";
        let mut action = "access.grant";
        match case {
            "principal" => {
                principal =
                    common::authenticated_cookie_and_principal(&f.public, &f.pool, "urm-admin")
                        .await
                        .1;
            }
            "source" => {
                let other_name = format!("other-policy-{}", Uuid::new_v4());
                common::insert_source_with_config(
                    &f.pool,
                    &other_name,
                    json!({"allow_writes":true}),
                )
                .await;
                grant_path = format!("/api/sources/{other_name}/resources/grants");
            }
            "type" => resource_type = "group",
            "action" => action = "access.revoke",
            "group" => {
                let (status, body) = common::request(&f.public, "DELETE", &path, Some(&f.cookie), Some(json!({"principal_id":f.actor,"resource_type":"group","operation":"grant","target":"object"}))).await;
                assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            }
            _ => unreachable!(),
        }
        let (status, body) = common::request(&f.public, "PUT", &grant_path, Some(&f.cookie), Some(json!({"principal_id":principal,"resource_type":resource_type,"operation":action,"target":"collection","external_ids":[],"attributes":[]}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{case}: {body}");
        let execution = f.execution("access.grant", f.grant_inputs()).await;
        let (status, body) = f.worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal), json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert_eq!(body["code"], "access_admission_rejected", "{case}: {body}");
        let count: i64 =
            sqlx::query_scalar("select count(*) from access_process_command where step_id=$1")
                .bind(execution.step)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "{case}");
    }
}

#[sqlx::test]
async fn managed_admission_requires_exact_group_and_account_scopes(pool: PgPool) {
    for missing in ["group", "user"] {
        let f = Fixture::new(pool.clone()).await;
        let name: String = sqlx::query_scalar("select name from source where id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let operation = if missing == "group" { "grant" } else { "access.grant" };
        let (status, body) = common::request(&f.public, "DELETE", &format!("/api/sources/{name}/resources/grants"), Some(&f.cookie), Some(json!({"principal_id":f.actor,"resource_type":missing,"operation":operation,"target":"object"}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let execution = f.execution("access.grant", f.grant_inputs()).await;
        let (status, body) = f.worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal), json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body,
            json!({"code":"access_admission_rejected","temporal_run_id":execution.temporal,"step_id":execution.step,"attempt":1,"action":"access.grant"})
        );
        let commands: i64 =
            sqlx::query_scalar("select count(*) from access_process_command where step_id=$1")
                .bind(execution.step)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(commands, 0);
        let effects: i64 = sqlx::query_scalar("select count(*) from access_process_effect e join access_process_command c on c.id=e.command_id where c.step_id=$1")
            .bind(execution.step).fetch_one(&f.pool).await.unwrap();
        assert_eq!(effects, 0);
        let count: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1 and account_id=$2 and group_id=$3")
            .bind(f.person).bind(f.account).bind(f.group).fetch_one(&f.pool).await.unwrap();
        assert_eq!(count, 0);
    }
}

#[sqlx::test]
async fn eligibility_and_admission_share_exact_scope_decision_without_side_effects(pool: PgPool) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    for missing in [None, Some("group"), Some("user")] {
        let f = Fixture::new(pool.clone()).await;
        if let Some(resource_type) = missing {
            let name: String = sqlx::query_scalar("select name from source where id=$1")
                .bind(f.source)
                .fetch_one(&f.pool)
                .await
                .unwrap();
            let operation = if resource_type == "group" { "grant" } else { "access.grant" };
            let (status, _) = common::request(&f.public, "DELETE", &format!("/api/sources/{name}/resources/grants"), Some(&f.cookie), Some(json!({"principal_id":f.actor,"resource_type":resource_type,"operation":operation,"target":"object"}))).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        }
        let (status, eligibility) = common::request(&f.public, "POST", "/api/access/eligibility", Some(&f.cookie), Some(json!({"action":"access.grant","person_id":f.person,"account_id":f.account,"group_id":f.group}))).await;
        assert_eq!(status, StatusCode::OK, "{eligibility}");
        assert_eq!(eligibility["eligible"], missing.is_none());
        let before: i64 =
            sqlx::query_scalar("select count(*) from access_grant where account_id=$1")
                .bind(f.account)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(before, 0);
        let execution = f.execution("access.grant", f.grant_inputs()).await;
        let (status, _) = f.worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal), json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_eq!(status == StatusCode::OK, missing.is_none());
    }
}

#[sqlx::test]
async fn managed_admission_accepts_exact_target_and_account_without_duplicate_destination(
    pool: PgPool,
) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    let id = accepted["grant_ids"][0].as_str().unwrap();
    let receipt: Value =
        sqlx::query_scalar("select provider_receipt from access_grant where id=$1")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let references = receipt["references"].as_array().unwrap();
    assert_eq!(references.len(), 1);
    assert_eq!(references[0]["role"], "referenced_account");
    assert_eq!(receipt["target"]["resource_type"], "group");
}

#[sqlx::test]
async fn managed_admission_rejects_wrong_person_source_and_openldap(pool: PgPool) {
    for case in ["person", "source", "openldap"] {
        let f = Fixture::new(pool.clone()).await;
        let mut inputs = f.grant_inputs();
        if case == "person" {
            inputs["person_id"] = json!(Uuid::new_v4());
        } else if case == "source" {
            let other = common::insert_source_with_config(
                &f.pool,
                &format!("other-{}", Uuid::new_v4()),
                json!({"allow_writes":true}),
            )
            .await;
            sqlx::query("update directory_group set source_id=$1 where id=$2")
                .bind(other)
                .bind(f.group)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            sqlx::query("update source set config=jsonb_set(config,'{dialect}', '\"openldap\"'::jsonb) where id=$1").bind(f.source).execute(&f.pool).await.unwrap();
        }
        let execution = f.execution("access.grant", inputs).await;
        let (status, _) = f.worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal), json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
        assert_ne!(status, StatusCode::OK, "{case}");
        let count: i64 =
            sqlx::query_scalar("select count(*) from access_grant where account_id=$1")
                .bind(f.account)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "{case}");
    }
}

#[sqlx::test]
async fn accepted_apply_requires_current_authority_and_provider_pin(pool: PgPool) {
    for case in ["actor", "provider", "source"] {
        let f = Fixture::new(pool.clone()).await;
        let provider_digest: String = sqlx::query_scalar("select content_digest from plugin_manifest where kind='provider' and name='directory.ldap'")
            .fetch_one(&f.pool).await.unwrap();
        let execution = f.execution("access.grant", f.grant_inputs()).await;
        let accepted = f.post(&execution).await;
        let id = accepted["grant_ids"][0].as_str().unwrap();
        match case {
            "actor" => {
                sqlx::query("delete from group_role_mapping where group_name=(select unnest(oidc_groups) from principal where id=$1)")
                    .bind(f.actor).execute(&f.pool).await.unwrap();
            }
            "provider" => {
                sqlx::query("update plugin_manifest set content_digest=$1 where kind='provider' and name='directory.ldap'")
                    .bind(format!("sha256:{}", "b".repeat(64))).execute(&f.pool).await.unwrap();
            }
            _ => {
                sqlx::query(
                    "update source set updated_at=updated_at+interval '1 second' where id=$1",
                )
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
            }
        }
        let (status, response) = f
            .worker(
                "POST",
                &format!("/internal/grants/{id}/write-claim"),
                json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
            )
            .await;
        if case == "actor" {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{case}: {status} {response}");
        } else {
            assert!(
                status == StatusCode::CONFLICT
                    || (status == StatusCode::OK && response["claimed"] == false),
                "{case}: {status} {response}"
            );
        }
        let started: Option<time::OffsetDateTime> =
            sqlx::query_scalar("select write_started_at from access_grant where id=$1")
                .bind(Uuid::parse_str(id).unwrap())
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert!(started.is_none(), "{case}");
        if case == "provider" {
            sqlx::query("update plugin_manifest set content_digest=$1 where kind='provider' and name='directory.ldap'")
                .bind(provider_digest).execute(&f.pool).await.unwrap();
        }
    }
}

#[sqlx::test]
async fn accepted_removal_cleanup_survives_actor_authority_revocation(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant_execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant_execution).await;
    let grant = accepted["grant_ids"][0].clone();
    f.finish(&grant, "apply", true).await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":grant}))
        .await;
    let revoke_receipt = f.post(&revoke).await;
    sqlx::query("delete from group_role_mapping where group_name=(select unnest(oidc_groups) from principal where id=$1)")
        .bind(f.actor).execute(&f.pool).await.unwrap();
    let operation = f.claim(&grant, "remove").await;
    f.acknowledge(&grant, operation, "remove", true, false).await;
    let removed: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select membership_removed_at from access_grant where id=$1")
            .bind(Uuid::parse_str(grant.as_str().unwrap()).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(removed.is_some());
    let restart = common::internal_router(f.pool.clone(), &f.token);
    let (status, replay) = common::request_with_bearer_and_body(
        &restart,
        "POST",
        &format!("/internal/grants/{}/remove-result", grant.as_str().unwrap()),
        Some(&f.token),
        json!({"operation_id":operation,"ok":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let effects: Vec<(String, Uuid, Option<Value>)> = sqlx::query_as("select kind,operation_id,result from access_process_effect where write_grant_id=$1 order by kind")
        .bind(Uuid::parse_str(grant.as_str().unwrap()).unwrap()).fetch_all(&f.pool).await.unwrap();
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0].0, "apply");
    assert_eq!(effects[1].0, "remove");
    assert_eq!(effects[1].1, operation);
    assert!(effects.iter().all(|effect| effect.2.is_some()));
    assert_eq!(revoke_receipt["command_state"], "pending");
}

#[sqlx::test]
async fn removal_ack_does_not_settle_a_different_group_obligation(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let second_group: Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn,attributes) values($1,$2,'cn=other,dc=test','{\"membership_support\":\"member_dn\"}') returning id")
        .bind(f.source).bind(Uuid::new_v4().to_string()).fetch_one(&f.pool).await.unwrap();
    process_execution::managed_directory(
        &f.pool,
        &f.public,
        &f.cookie,
        f.actor,
        f.source,
        f.account,
        second_group,
    )
    .await;
    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let external_ids: Vec<String> =
        sqlx::query_scalar("select external_id from directory_group where id=any($1) order by id")
            .bind(vec![f.group, second_group])
            .fetch_all(&f.pool)
            .await
            .unwrap();
    for operation in ["grant", "adopt", "renew", "revoke"] {
        let (status, _) = common::request(&f.public, "PUT", &format!("/api/sources/{source_name}/resources/grants"), Some(&f.cookie), Some(json!({"principal_id":f.actor,"resource_type":"group","operation":operation,"target":"object","external_ids":external_ids,"attributes":[]}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let first_execution = f.execution("access.grant", f.grant_inputs()).await;
    let first = f.post(&first_execution).await["grant_ids"][0].clone();
    f.finish(&first, "apply", true).await;
    let mut inputs = f.grant_inputs();
    inputs["group_id"] = json!(second_group);
    let second_execution = f.execution("access.grant", inputs).await;
    let second = f.post(&second_execution).await["grant_ids"][0].clone();
    f.finish(&second, "apply", true).await;
    for grant in [&first, &second] {
        let revoke = f
            .execution(
                "access.revoke",
                json!({"person_id":f.person,"scope":"grant","grant_id":grant}),
            )
            .await;
        f.post(&revoke).await;
    }
    let operation = f.claim(&first, "remove").await;
    f.acknowledge(&first, operation, "remove", true, false).await;
    let untouched: Option<time::OffsetDateTime> =
        sqlx::query_scalar("select membership_removed_at from access_grant where id=$1")
            .bind(Uuid::parse_str(second.as_str().unwrap()).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(untouched.is_none());
}

#[sqlx::test]
async fn invalid_repurposed_notice_source_does_not_deadlock_person_refresh(pool: PgPool) {
    let f = Arc::new(Fixture::new(pool.clone()).await);
    let (source, external, execution) = f.repurposed_notice_source().await;
    let mut barrier = f.pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *barrier).await.unwrap();
    sqlx::query("select id from person where id=$1 for update")
        .bind(f.person)
        .execute(&mut *barrier)
        .await
        .unwrap();
    let command = {
        let f = Arc::clone(&f);
        tokio::spawn(async move {
            f.worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal),
                json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await
        })
    };
    lock_queue::blocked_writers(&f.pool, pid, 1).await;
    let sync = {
        let f = Arc::clone(&f);
        tokio::spawn(async move {
            f.worker("POST", "/internal/sync/people", json!({"source_id":source,
                "accounts":[{"external_id":external,"locator_dn":format!("uid={external},dc=isolated,dc=test"),"attributes":{"display_name":"Isolated refreshed name"},"manager_external_id":null}],
                "groups":[],"memberships":[]})).await
        })
    };
    lock_queue::blocked_writers(&f.pool, pid, 2).await;
    barrier.rollback().await.unwrap();
    let (rejected, synced) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        (command.await.unwrap(), sync.await.unwrap())
    })
    .await
    .expect("invalid-policy rejection and sync must both finish");
    assert_eq!(
        rejected.0,
        StatusCode::CONFLICT,
        "invalid notice kind must fail without a database error: {}",
        rejected.1
    );
    assert_eq!(rejected.1["code"], "access_admission_rejected");
    assert_eq!(
        synced.0,
        StatusCode::OK,
        "person refresh must not become a deadlock victim: {}",
        synced.1
    );
    let display: String = sqlx::query_scalar("select display_name from person where id=$1")
        .bind(f.person)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(display, "Isolated refreshed name");
    let grants: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(f.person)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(grants, 0, "invalid policy must leave no managed grant");
}

fn future(hours: i64) -> String {
    (OffsetDateTime::now_utc() + Duration::hours(hours))
        .replace_nanosecond(0)
        .unwrap()
        .format(&Rfc3339)
        .unwrap()
}

#[sqlx::test]
async fn apply_claim_waits_for_snapshot_without_holding_person_lock(pool: PgPool) {
    let f = Arc::new(Fixture::new(pool.clone()).await);
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    let grant = accepted["grant_ids"][0].clone();
    let source: Uuid = sqlx::query_scalar("select source_id from account where id=$1")
        .bind(f.account)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let mut snapshot = f.pool.begin().await.unwrap();
    let pid: i32 =
        sqlx::query_scalar("select pg_backend_pid()").fetch_one(&mut *snapshot).await.unwrap();
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(source)
        .execute(&mut *snapshot)
        .await
        .unwrap();
    let claim = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { f.claim(&grant, "apply").await })
    };
    lock_queue::blocked_writers(&f.pool, pid, 1).await;
    // A snapshot writer can still take this row while the claim waits for it.
    sqlx::query("select id from person where id=$1 for update nowait")
        .bind(f.person)
        .fetch_one(&mut *snapshot)
        .await
        .expect("waiting claim must not hold the person row");
    snapshot.rollback().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), claim)
        .await
        .expect("claim finishes after snapshot release")
        .expect("claim task completes");
}

#[sqlx::test]
async fn grant_renew_revoke_keep_immutable_provenance_and_historical_effects(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant).await;
    assert_eq!(accepted["command_state"], "pending");
    assert_eq!(f.post(&grant).await, accepted, "identical replay must not mutate again");
    let id = accepted["grant_ids"][0].clone();
    f.finish(&id, "apply", true).await;
    let confirmed = f.read(&grant, &accepted).await;
    assert_eq!(confirmed["command_state"], "complete");
    let renew = f.execution("access.renew",json!({"person_id":f.person,"grant_id":id,"expires_at":future(4),"notice_policy":{"stages":[]}})).await;
    let renewed = f.post(&renew).await;
    assert_eq!(renewed["command_state"], "complete");
    assert_eq!(f.post(&renew).await, renewed);
    let count: i64 =
        sqlx::query_scalar("select count(*) from access_grant_renewal where grant_id=$1")
            .bind(id.as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let origins: (Uuid,Uuid,Uuid) = sqlx::query_as("select g.process_command_id,h.process_command_id,w.process_command_id from access_grant g join access_grant_renewal h on h.grant_id=g.id join grant_notice_window w on w.id=h.new_notice_window_id where g.id=$1")
        .bind(id.as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(origins.0.to_string(), accepted["command_id"].as_str().unwrap());
    assert_eq!(origins.1.to_string(), renewed["command_id"].as_str().unwrap());
    assert_eq!(origins.1, origins.2);
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let revoked = f.post(&revoke).await;
    assert_eq!(revoked["command_state"], "pending");
    f.finish(&id, "remove", false).await;
    assert_eq!(f.read(&revoke, &revoked).await["command_state"], "complete");
    assert_eq!(
        f.read(&grant, &accepted).await,
        confirmed,
        "later renew/remove cannot rewrite an accepted apply proof"
    );
    assert_eq!(f.read(&renew, &renewed).await, renewed, "renewal receipt is historical");
    sqlx::query("update run set status='succeeded',finished_at=now() where id=$1")
        .bind(grant.run)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.read(&grant, &accepted).await, confirmed, "terminal attempts remain readable");
    let command: Uuid = accepted["command_id"].as_str().unwrap().parse().unwrap();
    assert!(
        sqlx::query("update access_process_command set action='access.adopt' where id=$1")
            .bind(command)
            .execute(&f.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("delete from access_process_effect where command_id=$1")
            .bind(command)
            .execute(&f.pool)
            .await
            .is_err()
    );
}

#[sqlx::test]
async fn openldap_cannot_claim_a_previously_accepted_apply(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let apply = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&apply).await;
    let id = accepted["grant_ids"][0].as_str().unwrap();
    sqlx::query("update source set config = config || '{\"dialect\":\"openldap\"}'::jsonb where id=(select source_id from account where id=$1)")
        .bind(f.account).execute(&f.pool).await.unwrap();
    let (status, body) = f
        .worker(
            "POST",
            &format!("/internal/grants/{id}/write-claim"),
            json!({"kind":"apply","operation_id":Uuid::new_v4()}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let operation: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1")
            .bind(id.parse::<Uuid>().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(operation.is_none());
}

#[sqlx::test]
async fn openldap_revoke_cannot_claim_or_record_membership_removal(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let apply = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&apply).await;
    let id = accepted["grant_ids"][0].clone();
    f.finish(&id, "apply", true).await;
    sqlx::query("update source set config = config || '{\"dialect\":\"openldap\"}'::jsonb where id=(select source_id from account where id=$1)")
        .bind(f.account).execute(&f.pool).await.unwrap();
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let (status, body) = f
        .worker(
            "POST",
            &format!("/internal/runs/{}/access-actions", revoke.temporal),
            json!({"step_id":revoke.step,"attempt":1,"pin":revoke.pin,"inputs":revoke.inputs}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let grant_id: Uuid = id.as_str().unwrap().parse().unwrap();
    let state: (Option<OffsetDateTime>, Option<OffsetDateTime>) =
        sqlx::query_as("select revoked_at,membership_removed_at from access_grant where id=$1")
            .bind(grant_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(state.0.is_none());
    assert!(state.1.is_none());
    let effects: i64 = sqlx::query_scalar(
        "select count(*) from access_process_effect where grant_id=$1 and kind='remove'",
    )
    .bind(grant_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(effects, 0);
}

#[sqlx::test]
async fn openldap_cannot_claim_a_previously_accepted_removal(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let apply = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&apply).await;
    let id = accepted["grant_ids"][0].clone();
    f.finish(&id, "apply", true).await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let revoked = f.post(&revoke).await;
    assert_eq!(revoked["command_state"], "pending");
    sqlx::query("update source set config = config || '{\"dialect\":\"openldap\"}'::jsonb where id=(select source_id from account where id=$1)")
        .bind(f.account).execute(&f.pool).await.unwrap();
    let operation = Uuid::new_v4();
    let (status, claim) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", id.as_str().unwrap()),
            json!({"kind":"remove","operation_id":operation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], false);
    let (status, result) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/remove-result", id.as_str().unwrap()),
            json!({"operation_id":operation,"ok":true}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{result}");
    let removed: Option<OffsetDateTime> =
        sqlx::query_scalar("select membership_removed_at from access_grant where id=$1")
            .bind(id.as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(removed.is_none());
}

#[sqlx::test]
async fn openldap_transactional_opt_in_admits_and_claims_eligible_membership(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let transactional = json!({"allow_writes":true,"dialect":"openldap","mode":"ldaps",
        "openldap_transactional_memberships":true,
        "user_parent_dn":"ou=People,dc=isolated,dc=test",
        "group_parent_dn":"ou=Groups,dc=isolated,dc=test"});
    sqlx::query("update source set config=$2 where id=$1")
        .bind(f.source)
        .bind(&transactional)
        .execute(&f.pool)
        .await
        .unwrap();
    let apply = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&apply).await;
    let id = accepted["grant_ids"][0].clone();
    f.finish(&id, "apply", true).await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let revoked = f.post(&revoke).await;
    assert_eq!(revoked["command_state"], "pending");
    let operation = f.claim(&id, "remove").await;
    f.acknowledge(&id, operation, "remove", true, false).await;

    let g = Fixture::new(pool.clone()).await;
    sqlx::query("update source set config=$2 where id=$1")
        .bind(g.source)
        .bind(&transactional)
        .execute(&g.pool)
        .await
        .unwrap();
    let pending = g.execution("access.grant", g.grant_inputs()).await;
    let accepted = g.post(&pending).await;
    let id = accepted["grant_ids"][0].clone();
    let mut plain = transactional.clone();
    plain["mode"] = json!("plain");
    sqlx::query("update source set config=$2 where id=$1")
        .bind(g.source)
        .bind(&plain)
        .execute(&g.pool)
        .await
        .unwrap();
    let (status, body) = g
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", id.as_str().unwrap()),
            json!({"kind":"apply","operation_id":Uuid::new_v4()}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let claimed: Option<Uuid> =
        sqlx::query_scalar("select write_operation_id from access_grant where id=$1")
            .bind(Uuid::parse_str(id.as_str().unwrap()).unwrap())
            .fetch_one(&g.pool)
            .await
            .unwrap();
    assert!(claimed.is_none());
}

#[sqlx::test]
async fn adoption_and_person_revoke_are_explicit_without_an_add_effect(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
        .bind(f.account)
        .bind(f.group)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut inputs = f.grant_inputs();
    inputs["accept_management"] = json!(true);
    let adopt = f.execution("access.adopt", inputs).await;
    let accepted = f.post(&adopt).await;
    assert_eq!(accepted["command_state"], "complete");
    assert_eq!(accepted["grants"][0]["ownership"], "adopted");
    assert!(accepted["grants"][0]["required_write"].is_null());
    let revoke = f.execution("access.revoke", json!({"person_id":f.person,"scope":"person"})).await;
    let revoked = f.post(&revoke).await;
    assert_eq!(revoked["grant_ids"], accepted["grant_ids"]);
    f.finish(&accepted["grant_ids"][0], "remove", false).await;
    assert_eq!(f.read(&revoke, &revoked).await["command_state"], "complete");
}

async fn assert_effect_unfinished(f: &Fixture, command: &Value) {
    let unfinished:bool = sqlx::query_scalar("select result is null and completed_at is null from access_process_effect where command_id=$1::uuid")
        .bind(command["command_id"].as_str().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert!(unfinished, "an uncertain acquired effect is not a terminal immutable receipt");
}

#[sqlx::test]
async fn late_positive_apply_ack_reconciles_an_uncertain_command_receipt(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant).await;
    let id = &accepted["grant_ids"][0];
    let operation = f.claim(id, "apply").await;
    f.acknowledge(id, operation, "apply", false, false).await;
    assert_eq!(f.read(&grant, &accepted).await["command_state"], "uncertain");
    assert_effect_unfinished(&f, &accepted).await;
    f.acknowledge(id, operation, "apply", true, true).await;
    let complete = f.read(&grant, &accepted).await;
    assert_eq!(complete["command_state"], "complete");
    assert_eq!(complete["grants"][0]["ownership"], "urm");
    assert_eq!(complete["grants"][0]["write_in_flight"], false);
    f.acknowledge(id, operation, "apply", false, false).await;
    assert_eq!(
        f.read(&grant, &accepted).await,
        complete,
        "a proved terminal receipt cannot regress"
    );
}

#[sqlx::test]
async fn late_positive_remove_ack_reconciles_an_uncertain_command_receipt(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant).await;
    let id = &accepted["grant_ids"][0];
    f.finish(id, "apply", true).await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let accepted = f.post(&revoke).await;
    let operation = f.claim(id, "remove").await;
    f.acknowledge(id, operation, "remove", false, false).await;
    assert_eq!(f.read(&revoke, &accepted).await["command_state"], "uncertain");
    assert_effect_unfinished(&f, &accepted).await;
    f.acknowledge(id, operation, "remove", true, false).await;
    let complete = f.read(&revoke, &accepted).await;
    assert_eq!(complete["command_state"], "complete");
    assert!(!complete["grants"][0]["membership_removed_at"].is_null());
    assert_eq!(complete["grants"][0]["write_in_flight"], false);
    f.acknowledge(id, operation, "remove", false, false).await;
    assert_eq!(f.read(&revoke, &accepted).await, complete);
}

#[sqlx::test]
async fn revoke_during_acquired_apply_settles_with_later_owned_removal(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant).await;
    let id = &accepted["grant_ids"][0];
    let apply = f.claim(id, "apply").await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let accepted = f.post(&revoke).await;
    assert_eq!(accepted["command_state"], "uncertain");
    let state: (String, Option<Uuid>, Option<time::OffsetDateTime>) = sqlx::query_as("select apply_state,write_operation_id,write_finished_at from access_grant where id=$1::uuid")
        .bind(id.as_str().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, ("recorded".to_owned(), Some(apply), None));
    f.acknowledge(id, apply, "apply", true, true).await;
    let awaiting_removal = f.read(&revoke, &accepted).await;
    assert_eq!(awaiting_removal["command_state"], "pending");
    assert_eq!(awaiting_removal["grants"][0]["required_write"], "remove");
    let remove = f.claim(id, "remove").await;
    f.acknowledge(id, remove, "remove", true, false).await;
    let restarted = common::internal_router(f.pool.clone(), &f.token);
    let (status, replay) = common::request_with_bearer_and_body(
        &restarted,
        "POST",
        &format!("/internal/grants/{}/remove-result", id.as_str().unwrap()),
        Some(&f.token),
        json!({"operation_id":remove,"ok":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let (status, claim) = common::request_with_bearer_and_body(
        &restarted,
        "POST",
        &format!("/internal/grants/{}/write-claim", id.as_str().unwrap()),
        Some(&f.token),
        json!({"operation_id":remove,"kind":"remove"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    assert_eq!(claim["claimed"], false);
    let complete = f.read(&revoke, &accepted).await;
    assert_eq!(
        complete["command_state"], "complete",
        "a confirmed removal must settle its dependent revoke"
    );
    assert!(!complete["grants"][0]["membership_removed_at"].is_null());
    let stored: Value =
        sqlx::query_scalar("select mutation_result from access_process_command where id=$1::uuid")
            .bind(accepted["command_id"].as_str().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        stored["grants"][0]["effect_state"], "uncertain",
        "accepted mutation snapshot stays immutable"
    );
    let proofs: Vec<(String, Value)> = sqlx::query_as(
        "select kind,result from access_process_effect where command_id=$1::uuid order by kind",
    )
    .bind(accepted["command_id"].as_str().unwrap())
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(proofs.len(), 2, "apply and removal retain separate immutable proofs");
    assert_eq!(proofs[0].0, "apply");
    assert_eq!(proofs[0].1["required_write"], "remove");
    assert_eq!(proofs[1].0, "remove");
    assert_eq!(proofs[1].1["effect_state"], "complete");
    let rewrite = sqlx::query("update access_process_effect set result='{}'::jsonb where command_id=$1::uuid and kind='apply'")
        .bind(accepted["command_id"].as_str().unwrap()).execute(&f.pool).await.unwrap_err();
    assert_eq!(
        rewrite.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref(),
        Some("UR169")
    );
}

#[sqlx::test]
async fn revoke_during_acquired_apply_retains_a_proved_unowned_membership(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let grant = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&grant).await;
    let id = &accepted["grant_ids"][0];
    let apply = f.claim(id, "apply").await;
    let revoke = f
        .execution("access.revoke", json!({"person_id":f.person,"scope":"grant","grant_id":id}))
        .await;
    let accepted = f.post(&revoke).await;
    assert_eq!(accepted["command_state"], "uncertain");
    let state: (String, Option<Uuid>, Option<time::OffsetDateTime>) = sqlx::query_as("select apply_state,write_operation_id,write_finished_at from access_grant where id=$1::uuid")
        .bind(id.as_str().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, ("recorded".to_owned(), Some(apply), None));
    f.acknowledge(id, apply, "apply", true, false).await;
    let complete = f.read(&revoke, &accepted).await;
    assert_eq!(complete["command_state"], "complete");
    assert_eq!(complete["grants"][0]["reason_code"], "membership_unowned");
    assert_eq!(complete["grants"][0]["ownership"], "unknown");
    assert!(complete["grants"][0]["membership_removed_at"].is_null());
    let (status, claim) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", id.as_str().unwrap()),
            json!({"operation_id":Uuid::new_v4(),"kind":"remove"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(claim["claimed"], false, "an unowned membership can never be removed");
}

#[sqlx::test]
async fn forged_provenance_inputs_and_nonlive_execution_never_mutate(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let base =
        json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs});
    for case in [
        "step",
        "attempt",
        "pin",
        "unknown",
        "expiry",
        "missing_capability",
        "check_capability",
        "invalid_capability",
        "extra_pin",
    ] {
        let mut payload = base.clone();
        match case {
            "step" => payload["step_id"] = json!(Uuid::new_v4()),
            "attempt" => payload["attempt"] = json!(2),
            "pin" => payload["pin"]["package"] = json!("forged"),
            "missing_capability" => {
                payload["pin"].as_object_mut().unwrap().remove("form_check");
            }
            "check_capability" => payload["pin"]["form_check"] = json!(true),
            "invalid_capability" => payload["pin"]["form_check"] = json!("false"),
            "extra_pin" => payload["pin"]["unknown"] = json!(false),
            "unknown" => payload["inputs"]["actor_id"] = json!(f.actor),
            "expiry" => {
                payload["inputs"].as_object_mut().unwrap().remove("expires_at");
            }
            _ => unreachable!(),
        }
        let (status, _) = f
            .worker(
                "POST",
                &format!("/internal/runs/{}/access-actions", execution.temporal),
                payload,
            )
            .await;
        assert!(!status.is_success(), "{case}");
    }
    for case in ["dry", "cancel", "terminal", "closed", "compensation"] {
        let mut e = process_execution::open(
            &f.pool,
            &f.internal,
            &f.token,
            process_execution::Start {
                actor: f.actor,
                action: "access.grant",
                inputs: f.grant_inputs(),
                dry_run: case == "dry",
            },
        )
        .await;
        match case {
            "dry" => {}
            "cancel" => {
                sqlx::query("update run set cancel_requested_at=now() where id=$1")
                    .bind(e.run)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "terminal" => {
                sqlx::query("update run set status='succeeded',finished_at=now() where id=$1")
                    .bind(e.run)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "closed" => {
                sqlx::query("update run_step_attempt set status='failed',finished_at=now() where step_id=$1")
                .bind(e.step).execute(&f.pool).await.unwrap();
            }
            "compensation" => {
                let (status,opened)=f.worker("POST",&format!("/internal/runs/{}/journal/open",e.temporal),json!({"node_id":"access","phase":"compensation","name":"Access","attempt":1,"max_attempts":3,"started_at":"2026-10-08T00:00:00Z"})).await;
                assert_eq!(status, StatusCode::OK);
                e.step = opened["step_id"].as_str().unwrap().parse().unwrap();
            }
            _ => unreachable!(),
        }
        let (status, _) = f
            .worker(
                "POST",
                &format!("/internal/runs/{}/access-actions", e.temporal),
                json!({"step_id":e.step,"attempt":1,"pin":e.pin,"inputs":e.inputs}),
            )
            .await;
        assert!(!status.is_success(), "{case}");
    }
    let count: i64 = sqlx::query_scalar("select count(*) from access_grant where person_id=$1")
        .bind(f.person)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn revoked_rights_block_replay_and_fresh_apply_claim(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let mut authored = f.grant_inputs();
    authored["expires_at"] = json!("{{ form.expiry }}");
    let mut execution = f.execution("access.grant", authored).await;
    execution.inputs = f.grant_inputs();
    let accepted = f.post(&execution).await;
    let mut changed =
        json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs});
    changed["inputs"]["expires_at"] = json!(future(8));
    let (status, body) = f
        .worker("POST", &format!("/internal/runs/{}/access-actions", execution.temporal), changed)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_ne!(body.get("code"), Some(&json!("access_admission_rejected")));
    sqlx::query("update principal set oidc_groups='{}' where id=$1")
        .bind(f.actor)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status,_) = f.worker("POST",&format!("/internal/runs/{}/access-actions",execution.temporal),json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
    assert!(!status.is_success());
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", accepted["grant_ids"][0].as_str().unwrap()),
            json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
        )
        .await;
    assert!(!status.is_success());
    let claims: i64 =
        sqlx::query_scalar("select count(*) from access_process_effect where command_id=$1")
            .bind(accepted["command_id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(claims, 0);
}

#[sqlx::test]
async fn raced_existing_membership_is_failed_not_a_positive_projection(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    f.finish(&accepted["grant_ids"][0], "apply", false).await;
    let failed = f.read(&execution, &accepted).await;
    assert_eq!(failed["command_state"], "failed");
    assert_eq!(failed["grants"][0]["reason_code"], "ownership_unproven");
}

#[sqlx::test]
async fn cross_person_account_and_foreign_command_read_are_refused(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let mut inputs = f.grant_inputs();
    let other: Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name) select source_id,'Other isolated target' from account where id=$1 returning id",
    )
    .bind(f.account)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    inputs["person_id"] = json!(other);
    let execution = f.execution("access.grant", inputs).await;
    let (status,_) = f.worker("POST",&format!("/internal/runs/{}/access-actions",execution.temporal),json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
    assert!(!status.is_success());
    let good = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&good).await;
    let path = format!(
        "/internal/runs/{}/access-actions/{}?step_id={}&attempt=1",
        execution.temporal,
        accepted["command_id"].as_str().unwrap(),
        execution.step
    );
    let (status, _) = common::request_with_bearer(&f.internal, &path, Some(&f.token)).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn acquired_claim_is_uncertain_and_cannot_be_repeated(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    let path =
        format!("/internal/grants/{}/write-claim", accepted["grant_ids"][0].as_str().unwrap());
    let operation = Uuid::new_v4();
    let (status, claim) =
        f.worker("POST", &path, json!({"operation_id":operation,"kind":"apply"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(claim["claimed"], true);
    let uncertain = f.read(&execution, &accepted).await;
    assert_eq!(uncertain["command_state"], "uncertain");
    assert_eq!(uncertain["grants"][0]["write_in_flight"], true);
    let (status, claim) =
        f.worker("POST", &path, json!({"operation_id":Uuid::new_v4(),"kind":"apply"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(claim["claimed"], false);
    assert_eq!(f.read(&execution, &accepted).await, uncertain);
}

#[sqlx::test]
async fn pending_effect_prevents_substitution_and_unpaired_terminal_commit(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    let grant: Uuid = accepted["grant_ids"][0].as_str().unwrap().parse().unwrap();
    let operation = f.claim(&accepted["grant_ids"][0], "apply").await;
    for statement in [
        "update access_grant set write_operation_id=null,write_kind=null,write_started_at=null,write_finished_at=null where id=$1",
        "update access_grant set write_operation_id=gen_random_uuid() where id=$1",
        "update access_grant set write_kind='remove' where id=$1",
        "update access_grant set write_started_at=write_started_at+interval '1 second' where id=$1",
        "update access_grant set write_finished_at=now() where id=$1",
    ] {
        assert!(sqlx::query(statement).bind(grant).execute(&f.pool).await.is_err());
    }
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/apply-result"),
            json!({"operation_id":operation,"ok":false,"error":"diagnostic"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let reservation: (Option<Uuid>, Option<time::OffsetDateTime>) =
        sqlx::query_as("select write_operation_id,write_finished_at from access_grant where id=$1")
            .bind(grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reservation, (Some(operation), None));
    let restarted = common::internal_router(f.pool.clone(), &f.token);
    for retry in [operation, Uuid::new_v4()] {
        let (status, claim) = common::request_with_bearer_and_body(
            &restarted,
            "POST",
            &format!("/internal/grants/{grant}/write-claim"),
            Some(&f.token),
            json!({"operation_id":retry,"kind":"apply"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        assert_eq!(claim["claimed"], false);
    }
    let effects: i64 = sqlx::query_scalar("select count(*) from access_process_effect where write_grant_id=$1 and operation_id=$2 and result is null")
        .bind(grant).bind(operation).fetch_one(&f.pool).await.unwrap();
    assert_eq!(effects, 1);
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("update access_grant set apply_state='applied',ownership='urm',applied_at=now(),write_finished_at=now() where id=$1")
        .bind(grant).execute(&mut *tx).await.unwrap();
    assert!(
        sqlx::query("set constraints access_grant_obligation_settled immediate")
            .execute(&mut *tx)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
    assert_eq!(f.read(&execution, &accepted).await["command_state"], "uncertain");
    let (status, result) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/apply-result"),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/grants/{grant}/apply-result"),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test]
async fn unowned_pending_membership_is_explicitly_retained_on_revoke(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    let revoke = f
        .execution(
            "access.revoke",
            json!({"person_id":f.person,"scope":"grant","grant_id":accepted["grant_ids"][0]}),
        )
        .await;
    let revoked = f.post(&revoke).await;
    assert_eq!(revoked["command_state"], "complete");
    assert_eq!(revoked["grants"][0]["reason_code"], "membership_unowned");
    assert!(revoked["grants"][0]["required_write"].is_null());
    assert_ne!(
        f.read(&execution, &accepted).await["command_state"],
        "complete",
        "revocation is not proof of an apply effect"
    );
}

#[sqlx::test]
async fn retry_refreshes_attempt_without_repeating_grant_or_window(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    sqlx::query("update run_step_attempt set status='failed',finished_at=now() where step_id=$1 and attempt=1")
        .bind(execution.step).execute(&f.pool).await.unwrap();
    let (status,_) = f.worker("POST",&format!("/internal/runs/{}/journal/open",execution.temporal),json!({"node_id":"access","phase":"execution","name":"Access","attempt":2,"max_attempts":3,"started_at":"2026-10-08T00:01:00Z"})).await;
    assert_eq!(status, StatusCode::OK);
    let (status,replayed)=f.worker("POST",&format!("/internal/runs/{}/access-actions",execution.temporal),json!({"step_id":execution.step,"attempt":2,"pin":execution.pin,"inputs":execution.inputs})).await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed, accepted);
    let id: Uuid = accepted["command_id"].as_str().unwrap().parse().unwrap();
    let attempts: (i32, i32) = sqlx::query_as(
        "select initiating_attempt,authorized_attempt from access_process_command where id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(attempts, (1, 2));
    let count: i64 =
        sqlx::query_scalar("select count(*) from grant_notice_window where process_command_id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    f.finish(&accepted["grant_ids"][0], "apply", true).await;
    let effect_attempt: i32 =
        sqlx::query_scalar("select attempt from access_process_effect where command_id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(effect_attempt, 2);
}

#[sqlx::test]
async fn independent_expiry_removal_does_not_need_live_process_rights(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    f.finish(&accepted["grant_ids"][0], "apply", true).await;
    let complete = f.read(&execution, &accepted).await;
    let grant: Uuid = accepted["grant_ids"][0].as_str().unwrap().parse().unwrap();
    sqlx::query("update access_grant set expires_at=now()-interval '1 second' where id=$1")
        .bind(grant)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("update principal set oidc_groups='{}' where id=$1")
        .bind(f.actor)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) =
        f.worker("POST", &format!("/internal/grants/{grant}/revoke-expired"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    f.finish(&accepted["grant_ids"][0], "remove", false).await;
    assert_eq!(
        f.read(&execution, &accepted).await,
        complete,
        "expiry removal cannot rewrite accepted apply proof"
    );
}

/// A stored grant whose provenance columns are absent cannot acquire an apply:
/// no run, actor or request is inferred from its person or its receipt. Current
/// v1 stores every grant with an accepted receipt, so this row is seeded
/// directly with that stored object; the missing process origin is the subject.
#[sqlx::test]
async fn pending_grant_without_process_origin_cannot_infer_an_actor_or_acquire_apply(pool: PgPool) {
    let source: Uuid = sqlx::query_scalar("insert into source(name,kind,config) values('no-origin-pending','directory.ldap','{}') returning id").fetch_one(&pool).await.unwrap();
    let person: Uuid = sqlx::query_scalar(
        "insert into person(primary_source_id,display_name) values($1,'No origin') returning id",
    )
    .bind(source)
    .fetch_one(&pool)
    .await
    .unwrap();
    let account: Uuid = sqlx::query_scalar("insert into account(source_id,person_id,external_id,locator_dn) values($1,$2,'no-origin-account','uid=no-origin,dc=test') returning id").bind(source).bind(person).fetch_one(&pool).await.unwrap();
    let group: Uuid = sqlx::query_scalar("insert into directory_group(source_id,external_id,locator_dn) values($1,'no-origin-group','cn=no-origin,dc=test') returning id").bind(source).fetch_one(&pool).await.unwrap();
    let grant:Uuid=sqlx::query_scalar("insert into access_grant(person_id,account_id,group_id,apply_state,ownership,provider_receipt) values($1,$2,$3,'pending','unknown','{}') returning id")
        .bind(person).bind(account).bind(group).fetch_one(&pool).await.unwrap();
    let token = "historical-pending-worker-token-fixture";
    let internal = common::internal_router(pool.clone(), token);
    let (status, claim) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/grants/{grant}/write-claim"),
        Some(token),
        json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(claim["claimed"], false, "an absent process origin is not inferred");
    let untouched:bool=sqlx::query_scalar("select process_command_id is null and write_operation_id is null from access_grant where id=$1")
        .bind(grant).fetch_one(&pool).await.unwrap();
    assert!(untouched, "a refused claim leaves the grant untouched");
}

#[sqlx::test]
async fn current_target_capability_is_required_on_authorised_replay(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    let execution = f.execution("access.grant", f.grant_inputs()).await;
    let accepted = f.post(&execution).await;
    sqlx::query("update source set config=jsonb_set(config,'{allow_writes}','false') where id=(select source_id from account where id=$1)")
        .bind(f.account).execute(&f.pool).await.unwrap();
    let (status,_) = f.worker("POST",&format!("/internal/runs/{}/access-actions",execution.temporal),json!({"step_id":execution.step,"attempt":1,"pin":execution.pin,"inputs":execution.inputs})).await;
    assert!(!status.is_success());
    let (status, _) = f
        .worker(
            "POST",
            &format!("/internal/grants/{}/write-claim", accepted["grant_ids"][0].as_str().unwrap()),
            json!({"operation_id":Uuid::new_v4(),"kind":"apply"}),
        )
        .await;
    assert!(!status.is_success());
}

#[sqlx::test]
async fn operation_uuid_reuse_cannot_complete_or_poison_a_different_grant(pool: PgPool) {
    let first = Fixture::new(pool.clone()).await;
    let second = Fixture::new(pool.clone()).await;
    let one = first.execution("access.grant", first.grant_inputs()).await;
    let two = second.execution("access.grant", second.grant_inputs()).await;
    let accepted_one = first.post(&one).await;
    let accepted_two = second.post(&two).await;
    let operation = Uuid::new_v4();
    for (f, accepted) in [(&first, &accepted_one), (&second, &accepted_two)] {
        let (status, claim) = f
            .worker(
                "POST",
                &format!(
                    "/internal/grants/{}/write-claim",
                    accepted["grant_ids"][0].as_str().unwrap()
                ),
                json!({"operation_id":operation,"kind":"apply"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(claim["claimed"], true);
    }
    let (status, _) = first
        .worker(
            "POST",
            &format!(
                "/internal/grants/{}/apply-result",
                accepted_one["grant_ids"][0].as_str().unwrap()
            ),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let untouched: bool =
        sqlx::query_scalar("select result is null from access_process_effect where command_id=$1")
            .bind(accepted_two["command_id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .fetch_one(&second.pool)
            .await
            .unwrap();
    assert!(untouched, "an operation UUID is not authority for another grant");
    let (status, _) = second
        .worker(
            "POST",
            &format!(
                "/internal/grants/{}/apply-result",
                accepted_two["grant_ids"][0].as_str().unwrap()
            ),
            json!({"operation_id":operation,"ok":true,"owned":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second.read(&two, &accepted_two).await["command_state"], "complete");
}

#[sqlx::test]
async fn duplicate_live_owned_grant_is_rejected_before_new_provenance(pool: PgPool) {
    let f = Fixture::new(pool.clone()).await;
    sqlx::query("insert into group_membership(account_id,group_id) values($1,$2)")
        .bind(f.account)
        .bind(f.group)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut inputs = f.grant_inputs();
    inputs["accept_management"] = json!(true);
    let adopt = f.execution("access.adopt", inputs).await;
    let accepted = f.post(&adopt).await;
    let mut duplicate_inputs = f.grant_inputs();
    duplicate_inputs["accept_management"] = json!(true);
    let duplicate = f.execution("access.adopt", duplicate_inputs).await;
    let (status, _) = f.worker("POST", &format!("/internal/runs/{}/access-actions", duplicate.temporal),
        json!({"step_id":duplicate.step,"attempt":1,"pin":duplicate.pin,"inputs":duplicate.inputs})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let count: i64 =
        sqlx::query_scalar("select count(*) from access_grant where account_id=$1 and group_id=$2")
            .bind(f.account)
            .bind(f.group)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    assert!(accepted["grant_ids"][0].is_string());
}
