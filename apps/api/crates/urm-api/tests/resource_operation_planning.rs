//! Graph-origin resource planning through the internal HTTP boundary.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

mod common;

const TOKEN: &str = "resource-plan-test-internal-token-0123456789";

struct AdInitialStateFixture {
    pool: PgPool,
    public: Router,
    cookie: String,
    source: Uuid,
    name: String,
    secret_name: String,
}

impl AdInitialStateFixture {
    async fn new(pool: PgPool, dialect: &str, policy: Option<Value>) -> Self {
        let public = common::router_with_fixture_pool(pool.clone()).await;
        let (cookie, actor) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let suffix = Uuid::new_v4().simple().to_string();
        let name = format!("ad-state-{suffix}");
        let secret_name = format!("ad-state-password-{suffix}");
        let action = format!("ad-state-create-{suffix}");
        common::register_action(
            &pool,
            "test-source-fixture",
            &action,
            json!({"type":"object","x-urm-resource-action":true}),
        )
        .await;
        wrapper_pin(&pool, "resource.execute").await;
        let spec = json!({"version":1,"types":[{"name":"user","title":"Users",
            "identity_attribute":"id","read":{"get":true},"attributes":[
                {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
                {"name":"label","title":"Label","value_type":"string","mutable":true,"mutation_class":"ordinary"},
                {"name":"password","title":"Password","value_type":"string","visibility":"secret","mutable":true,"mutation_class":"protected"}],
            "operations":[{"name":"create","action":action,"permission":"sources.manage",
                "target":"collection","effect":"create","idempotency":"unsafe",
                "guarantee":"create","attributes":["label","password"]}]}]});
        sqlx::query("update plugin_manifest set resource_spec=$1 where package='test-source-fixture' and kind='provider' and name='directory.ldap'")
            .bind(spec).execute(&pool).await.unwrap();
        let mut config = json!({"allow_writes":true,"dialect":dialect});
        if let Some(policy) = policy {
            config["user_create_enabled"] = policy;
        }
        let source: Uuid = sqlx::query_scalar(
            "insert into source(name,kind,config) values($1,'directory.ldap',$2) returning id",
        )
        .bind(&name)
        .bind(config)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','create','collection',array[]::text[],array['label','password']::text[])")
            .bind(actor).bind(source).execute(&pool).await.unwrap();
        sqlx::query("insert into secret(name,ciphertext,nonce,key_version) values($1,decode('000102030405060708090a0b0c0d0e0f','hex'),decode('000102030405060708090a0b','hex'),1)")
            .bind(&secret_name).execute(&pool).await.unwrap();
        Self { pool, public, cookie, source, name, secret_name }
    }

    fn body(&self, key: &str, password: bool) -> Value {
        let mut values = json!({"label":"New account"});
        if password {
            values["password"] = json!(format!("secret://{}", self.secret_name));
        }
        json!({"idempotency_key":key,"request":{
            "target":{"kind":"collection","ref":{"source_id":self.source,"resource_type":"user"}},
            "operation":"create","required_guarantee":"create","values":values,
            "preconditions":{"version":null,"expectations":{}}}})
    }

    async fn plan(&self, body: Value) -> (StatusCode, Value) {
        common::request(
            &self.public,
            "POST",
            &format!("/api/sources/{}/resources/operations", self.name),
            Some(&self.cookie),
            Some(body),
        )
        .await
    }

    async fn operation_count(&self) -> i64 {
        sqlx::query_scalar("select count(*) from resource_operation where source_id=$1")
            .bind(self.source)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[sqlx::test]
async fn ad_initial_state_is_explicit_frozen_and_source_revision_fenced(pool: PgPool) {
    let f = AdInitialStateFixture::new(pool, "active_directory", Some(json!(true))).await;
    let body = f.body("enabled", true);
    let (status, ticket) = f.plan(body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    assert_eq!(ticket["plan"]["initial_account_state"], json!({"enabled":true}));
    let id = ticket["id"].as_str().unwrap();
    sqlx::query("update source set config=jsonb_set(config,'{user_create_enabled}','false'),updated_at=now()+interval '1 second' where id=$1")
        .bind(f.source).execute(&f.pool).await.unwrap();
    let (status, reopened) = f.plan(body).await;
    assert_eq!(status, StatusCode::CREATED, "{reopened}");
    assert_eq!(reopened["id"], ticket["id"]);
    assert_eq!(reopened["plan"]["initial_account_state"], json!({"enabled":true}));
    let (status, _) = common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations/{id}/execute", f.name),
        Some(&f.cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, next) = f.plan(f.body("disabled", false)).await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    assert_eq!(next["plan"]["initial_account_state"], json!({"enabled":false}));
}

#[sqlx::test]
async fn ad_initial_state_unconfigured_or_invalid_policy_reserves_nothing(pool: PgPool) {
    for policy in [None, Some(Value::Null), Some(json!("true")), Some(json!(1))] {
        let f = AdInitialStateFixture::new(pool.clone(), "active_directory", policy).await;
        let (status, result) = f.plan(f.body("invalid-policy", true)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{result}");
        assert_eq!(f.operation_count().await, 0);
    }
}

#[sqlx::test]
async fn ad_initial_state_enabled_requires_password_without_widening_attributes(pool: PgPool) {
    let f = AdInitialStateFixture::new(pool, "active_directory", Some(json!(true))).await;
    let (status, result) = f.plan(f.body("missing-password", false)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
    assert_eq!(f.operation_count().await, 0);
    let mut body = f.body("state-override", true);
    body["request"]["values"]["enabled"] = json!(false);
    let (status, result) = f.plan(body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
    assert_eq!(f.operation_count().await, 0);
    let mut body = f.body("forged-summary", true);
    body["request"]["initial_account_state"] = json!({"enabled":false});
    let (status, result) = f.plan(body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
    assert_eq!(f.operation_count().await, 0);
}

#[sqlx::test]
async fn ad_initial_state_does_not_silently_apply_to_openldap(pool: PgPool) {
    let f = AdInitialStateFixture::new(pool.clone(), "openldap", Some(json!(true))).await;
    let (status, result) = f.plan(f.body("wrong-dialect", true)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{result}");
    assert_eq!(f.operation_count().await, 0);
}

struct Fixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    cookie: String,
    actor: Uuid,
    source: Uuid,
    source_name: String,
    run: Uuid,
    temporal: String,
    step: Uuid,
    plan_pin: Value,
    execute_pin: Value,
    intent: Value,
}

async fn wrapper_pin(pool: &PgPool, name: &str) -> Value {
    let count: i64 =
        sqlx::query_scalar("select count(*) from plugin_manifest where kind='action' and name=$1")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
    if count == 0 {
        common::register_action(pool, "resource-planning-test-wrapper", name, json!({})).await;
    }
    let pins: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('name',name,'package',package,'content_digest',content_digest,'inputs_schema',inputs_schema,'outputs_schema',outputs_schema,'form_check',form_check,'undo',null) from plugin_manifest where kind='action' and name=$1")
        .bind(name).fetch_all(pool).await.unwrap();
    assert_eq!(pins.len(), 1, "wrapper action must be uniquely registered");
    pins.into_iter().next().unwrap()
}

async fn fixture(collection: bool, dry: bool) -> Fixture {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    let package = format!("resource-test-{suffix}");
    let kind = format!("test.provider_{suffix}");
    let action = format!("test.action_{suffix}");
    let source_name = format!("resource-test-{suffix}");
    let source = Uuid::new_v4();
    let action_input = json!({"type":"object","x-urm-resource-action":true});
    common::register_action(&pool, &package, &action, action_input).await;
    let plan_pin = wrapper_pin(&pool, "resource.plan").await;
    let execute_pin = wrapper_pin(&pool, "resource.execute").await;
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id",
        "read":{"get":true},"attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutable":true,"nullable":true,"mutation_class":"ordinary"},
            {"name":"password","title":"Password","value_type":"string","visibility":"secret","mutable":true,"mutation_class":"protected"}],
        "operations":[
            {"name":"create","action":action,"permission":"sources.manage","target":"collection","effect":"create","idempotency":"safe","guarantee":"create","attributes":["label","password"]},
            {"name":"edit","action":action,"permission":"sources.manage","target":"object","effect":"write","idempotency":"safe","guarantee":"observed_precondition","attributes":["label"]}]}]});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}'::jsonb,$3,$4)")
        .bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(spec).execute(&pool).await.unwrap();
    sqlx::query(
        "insert into source(id,name,kind,config) values($1,$2,$3,'{\"allow_writes\":true}'::jsonb)",
    )
    .bind(source)
    .bind(&source_name)
    .bind(&kind)
    .execute(&pool)
    .await
    .unwrap();
    let intent = if collection {
        json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},"operation":"create","required_guarantee":"create","values":{"label":{"kind":"string","value":"after"}},"secret_refs":{"password":"secret://fixture-reference"},"version":null})
    } else {
        json!({"target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},"operation":"edit","required_guarantee":"observed_precondition","values":{"label":{"kind":"string","value":"after"}},"secret_refs":{},"version":{"kind":"observe"}})
    };
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user',$3,$4,$5,$6)")
        .bind(actor).bind(source).bind(if collection {"create"} else {"edit"})
        .bind(if collection {"collection"} else {"object"})
        .bind(if collection {vec![]} else {vec!["id-1"]})
        .bind(if collection {vec!["label", "password"]} else {vec!["label"]})
        .execute(&pool).await.unwrap();
    // The intent names its credential, so the fixture stores it as a global one.
    // These tests exercise the reference path, not the authority of the name.
    for reference in intent["secret_refs"].as_object().into_iter().flat_map(|refs| refs.values()) {
        let Some(name) = reference.as_str().and_then(|value| value.strip_prefix("secret://"))
        else {
            continue;
        };
        sqlx::query("insert into secret(name,ciphertext,nonce,key_version) values($1,decode('000102030405060708090a0b0c0d0e0f','hex'),decode('000102030405060708090a0b','hex'),1) on conflict (name) do nothing")
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }
    let template_name = format!("resource-plan-{suffix}");
    let mut authored = intent.clone();
    authored["values"]["label"]["value"] = json!("{{ form.label }}");
    let body = json!({"nodes":[{"id":"plan","type":"action","action":"resource.plan","inputs":authored},
        {"id":"execute","type":"action","action":"resource.execute","inputs":{"operation_id":"{{ steps.plan.operation_id }}"}}]});
    let mut manifest = common::empty_execution_manifest();
    manifest["actions"] = json!([plan_pin.clone(), execute_pin.clone()]);
    let template: Uuid =
        sqlx::query_scalar("insert into template(name,body) values($1,$2) returning id")
            .bind(&template_name)
            .bind(body.clone())
            .fetch_one(&pool)
            .await
            .unwrap();
    let request = Uuid::new_v4();
    let temporal = format!("resource-test-{suffix}");
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,dry_run) values($1,$2,$3,1,$4,$5,$6,'started',$7,$8)")
        .bind(request).bind(template).bind(&template_name).bind(actor).bind(body).bind(manifest).bind(&temporal).bind(dry).execute(&pool).await.unwrap();
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision,is_dry_run) values($1,$2,'urm.run-template','running',now(),$3,$4,1,$5) returning id")
        .bind(format!("template-run-{request}")).bind(&temporal).bind(request).bind(&template_name).bind(dry).fetch_one(&pool).await.unwrap();
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',1,$2) returning id")
        .bind(run).bind(intent.clone()).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('42','hex'))")
        .bind(step).execute(&pool).await.unwrap();
    Fixture {
        pool,
        public,
        internal,
        cookie,
        actor,
        source,
        source_name,
        run,
        temporal,
        step,
        plan_pin,
        execute_pin,
        intent,
    }
}

async fn plan(f: &Fixture, attempt: i32, intent: Value, pin: Value) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/plan", f.temporal),
        Some(TOKEN),
        json!({"step_id":f.step,"attempt":attempt,"pin":pin,"intent":intent}),
    )
    .await
}

async fn complete_read(f: &Fixture, label: Value) {
    let read: Uuid =
        sqlx::query_scalar("select observation_id from resource_operation_intent where step_id=$1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let result = json!({"ref":{"source_id":f.source,"resource_type":"user","external_id":"id-1"},"attributes":{"id":"id-1","label":label},"version":"v1","freshness":{"origin":"live","observed_at":"2026-11-04T00:00:00Z"},"supported_operations":["edit"]});
    sqlx::query("update resource_read_request set status='succeeded',result=$2,completed_at=clock_timestamp() where id=$1 and status='queued'")
        .bind(read).bind(result).execute(&f.pool).await.unwrap();
}

/// Seed an accepted Get through the ordinary planning route, then build a
/// separate request whose frozen context points at that very same ticket.
async fn context_run(
    f: &Fixture,
    declared: bool,
    persist: bool,
    accepted: Value,
) -> (String, Uuid, Uuid) {
    let (status, pending) = plan(f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["state"], "pending");
    complete_read(f, json!("accepted-before")).await;
    let (read, pin): (Uuid, Value) = sqlx::query_as(
        "select observation_id,provider_pin from resource_operation_intent where step_id=$1",
    )
    .bind(f.step)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let (template, name, mut body, manifest): (Uuid, String, Value, Value) = sqlx::query_as("select q.template_id,q.template_name,q.body,q.execution_manifest from template_run_request q join run r on r.template_run_request_id=q.id where r.id=$1")
        .bind(f.run).fetch_one(&f.pool).await.unwrap();
    let kind: String = sqlx::query_scalar("select kind from source where id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    body["resource_context"] = json!({"accepts":[{"provider_kind":kind,"resource_type":"user"}],
        "bindings":{"source_id":"source","resource_type":"kind","external_id":"id"},
        "plan_nodes":if declared {vec!["plan"]} else {vec![]}});
    body["nodes"][0]["inputs"]["target"]["ref"] = json!({"source_id":"{{ form.source }}","resource_type":"{{ form.kind }}","external_id":"{{ form.id }}"});
    body["nodes"][0]["inputs"]["version"] = accepted["version"].clone();
    let request = Uuid::new_v4();
    let temporal = format!("context-test-{}", Uuid::new_v4());
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status) values($1,$2,$3,1,$4,$5,$6,'pending')")
        .bind(request).bind(template).bind(&name).bind(f.actor).bind(body).bind(manifest).execute(&f.pool).await.unwrap();
    if persist {
        sqlx::query("insert into template_run_resource_context(request_id,observation_id,provider_pin,observation) select $1,id,$2,result from resource_read_request where id=$3 and status='succeeded'")
            .bind(request).bind(pin).bind(read).execute(&f.pool).await.unwrap();
    }
    sqlx::query("update template_run_request set status='started',temporal_run_id=$2 where id=$1")
        .bind(request)
        .bind(&temporal)
        .execute(&f.pool)
        .await
        .unwrap();
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values($1,$2,'urm.run-template','running',now(),$3,$4,1) returning id")
        .bind(format!("template-run-{request}")).bind(&temporal).bind(request).bind(name).fetch_one(&f.pool).await.unwrap();
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',1,$2) returning id")
        .bind(run).bind(accepted).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('42','hex'))")
        .bind(step).execute(&f.pool).await.unwrap();
    (temporal, step, read)
}

async fn context_plan(
    f: &Fixture,
    temporal: &str,
    step: Uuid,
    attempt: i32,
    intent: Value,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/plan"),
        Some(TOKEN),
        json!({"step_id":step,"attempt":attempt,"pin":f.plan_pin,"intent":intent}),
    )
    .await
}

#[tokio::test]
async fn context_plan_reuses_frozen_observation_and_retry_identity() {
    let f = fixture(false, false).await;
    let (temporal, step, read) = context_run(&f, true, true, f.intent.clone()).await;
    // A later independent observation is not the one accepted at launch.
    sqlx::query("insert into resource_read_request(source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result,completed_at) select source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,'succeeded',jsonb_set(result,'{attributes,label}',to_jsonb('later'::text)),clock_timestamp() from resource_read_request where id=$1")
        .bind(read).execute(&f.pool).await.unwrap();
    let (status, ready) = context_plan(&f, &temporal, step, 1, f.intent.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["plan"]["changes"][0]["before"], "accepted-before");
    let used: Uuid =
        sqlx::query_scalar("select observation_id from resource_operation_intent where step_id=$1")
            .bind(step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(used, read);
    let count: i64 =
        sqlx::query_scalar("select count(*) from resource_read_request where source_id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 2, "planning must not submit another Get");
    sqlx::query("update run_step_attempt set status='failed',finished_at=now() where step_id=$1 and attempt=1")
        .bind(step).execute(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,2,2,'running',now(),decode('42','hex'))")
        .bind(step).execute(&f.pool).await.unwrap();
    let (status, replay) = context_plan(&f, &temporal, step, 2, f.intent.clone()).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, ready);
    let mut changed = f.intent.clone();
    changed["values"]["label"]["value"] = json!("different");
    assert_ne!(context_plan(&f, &temporal, step, 2, changed).await.0, StatusCode::OK);
    let count: i64 =
        sqlx::query_scalar("select count(*) from resource_read_request where source_id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn context_plan_rejects_undeclared_and_missing_binding_without_refresh() {
    for (declared, persist) in [(false, true), (true, false)] {
        let f = fixture(false, false).await;
        let (temporal, step, _) = context_run(&f, declared, persist, f.intent.clone()).await;
        let (status, _) = context_plan(&f, &temporal, step, 1, f.intent.clone()).await;
        assert_ne!(status, StatusCode::OK);
        let counts: (i64, i64) = sqlx::query_as("select (select count(*) from resource_operation_intent where step_id=$1),(select count(*) from resource_read_request where source_id=$2)")
            .bind(step).bind(f.source).fetch_one(&f.pool).await.unwrap();
        assert_eq!(counts, (0, 1));
    }
}

#[tokio::test]
async fn context_plan_rejects_stale_exact_version_and_changed_provider_pin() {
    let f = fixture(false, false).await;
    let mut foreign = f.intent.clone();
    foreign["target"]["ref"]["external_id"] = json!("another-id");
    let (temporal, step, _) = context_run(&f, true, true, foreign.clone()).await;
    assert_ne!(context_plan(&f, &temporal, step, 1, foreign).await.0, StatusCode::OK);
    let count: i64 =
        sqlx::query_scalar("select count(*) from resource_read_request where source_id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);

    let f = fixture(false, false).await;
    let mut exact = f.intent.clone();
    exact["version"] = json!({"kind":"exact","version":"different"});
    let (temporal, step, _) = context_run(&f, true, true, exact.clone()).await;
    let (status, result) = context_plan(&f, &temporal, step, 1, exact).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["state"], "failed");
    assert_eq!(result["error"]["code"], "conflict");
    let reads: i64 =
        sqlx::query_scalar("select count(*) from resource_read_request where source_id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reads, 1);

    let f = fixture(false, false).await;
    let (temporal, step, _) = context_run(&f, true, true, f.intent.clone()).await;
    sqlx::query("update source set updated_at=updated_at+interval '1 second' where id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_ne!(context_plan(&f, &temporal, step, 1, f.intent.clone()).await.0, StatusCode::OK);
    let counts: (i64, i64) = sqlx::query_as("select (select count(*) from resource_operation_intent where step_id=$1),(select count(*) from resource_read_request where source_id=$2)")
        .bind(step).bind(f.source).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (0, 1));
}

#[tokio::test]
async fn collection_materializes_without_public_preplanning_and_hides_secret_values() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["plan"]["guarantee"], "create");
    assert_eq!(ready["plan"]["serialization"], "none");
    assert!(!ready.to_string().contains("secret://fixture-reference"));
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let count: i64 =
        sqlx::query_scalar("select count(*) from resource_operation where id=$1 and source_id=$2")
            .bind(id)
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let reads: i64 =
        sqlx::query_scalar("select count(*) from resource_read_request where source_id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reads, 0);
    let mut malicious = f.intent.clone();
    malicious["values"]["password"] = json!({"kind":"string","value":"plaintext-sentinel"});
    let (denied, response) = plan(&f, 1, malicious, f.plan_pin.clone()).await;
    assert_ne!(denied, StatusCode::OK);
    assert!(!response.to_string().contains("plaintext-sentinel"));
    let journal: String =
        sqlx::query_scalar("select coalesce(accepted_inputs::text,'') from run_step where id=$1")
            .bind(f.step)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!journal.contains("plaintext-sentinel"));
    assert!(!ready.to_string().contains("plaintext-sentinel"));
}

#[tokio::test]
async fn object_reserves_one_read_and_replays_first_observation_across_attempts() {
    let f = fixture(false, false).await;
    let (status, pending) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{pending}");
    assert_eq!(pending["state"], "pending");
    complete_read(&f, json!("before")).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["operation_id"], pending["operation_id"]);
    assert_eq!(ready["plan"]["limitations"], json!(["external_writer_race"]));
    assert_eq!(ready["plan"]["changes"][0]["before"], "before");
    // A later independent backend observation differs; it is not the accepted ticket.
    sqlx::query("insert into resource_read_request(source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result,completed_at) select source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,'succeeded',jsonb_set(result,'{attributes,label}',to_jsonb('external-change'::text)),clock_timestamp() from resource_read_request where id=(select observation_id from resource_operation_intent where step_id=$1)")
        .bind(f.step).execute(&f.pool).await.unwrap();
    sqlx::query("update run_step_attempt set status='failed',finished_at=now() where step_id=$1 and attempt=1")
        .bind(f.step).execute(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,2,2,'running',now(),decode('42','hex'))")
        .bind(f.step).execute(&f.pool).await.unwrap();
    let (status, replay) = plan(&f, 2, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, ready);
    let counts: (i64, i64) = sqlx::query_as("select (select count(*) from resource_operation_intent where step_id=$1),(select count(*) from resource_read_request where source_id=$2)")
        .bind(f.step).bind(f.source).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (1, 2));
}

#[tokio::test]
async fn changed_inputs_cannot_reserve_or_replace_the_accepted_occurrence() {
    let f = fixture(true, false).await;
    let (status, initial) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    for pointer in ["/values/label/value", "/secret_refs/password", "/version"] {
        let mut changed = f.intent.clone();
        *changed.pointer_mut(pointer).unwrap() = match pointer {
            "/values/label/value" => json!("different"),
            "/secret_refs/password" => json!("secret://another-reference"),
            _ => json!({"kind":"exact","version":"v2"}),
        };
        let (status, _) = plan(&f, 1, changed, f.plan_pin.clone()).await;
        assert_ne!(status, StatusCode::OK);
    }
    let counts: (i64, i64) = sqlx::query_as("select (select count(*) from resource_operation_intent where step_id=$1),(select count(*) from resource_read_request where source_id=$2)")
        .bind(f.step).bind(f.source).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (1, 0));
}

#[tokio::test]
async fn provenance_authority_and_cancellation_are_enforced_before_reservation() {
    let f = fixture(false, false).await;
    let (status, _) = plan(&f, 1, f.intent.clone(), json!({})).await;
    assert_ne!(status, StatusCode::OK);
    let (status, _) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/plan", f.temporal),
        Some(TOKEN),
        json!({"step_id":Uuid::new_v4(),"attempt":1,"pin":f.plan_pin,"intent":f.intent}),
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    sqlx::query("update principal set oidc_groups='{}' where id=$1")
        .bind(f.actor)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_ne!(status, StatusCode::OK);
    let dry = fixture(false, true).await;
    assert_ne!(plan(&dry, 1, dry.intent.clone(), dry.plan_pin.clone()).await.0, StatusCode::OK);
    let canceled = fixture(false, false).await;
    sqlx::query("update run set cancel_requested_at=now() where id=$1")
        .bind(canceled.run)
        .execute(&canceled.pool)
        .await
        .unwrap();
    assert_ne!(
        plan(&canceled, 1, canceled.intent.clone(), canceled.plan_pin.clone()).await.0,
        StatusCode::OK
    );
    for fixture in [&f, &dry, &canceled] {
        let count: i64 =
            sqlx::query_scalar("select count(*) from resource_operation_intent where step_id=$1")
                .bind(fixture.step)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }
}

async fn execution_step(f: &Fixture, operation_id: Uuid) -> Uuid {
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence) values($1,'execute','execution','resource.execute',1) returning id")
        .bind(f.run).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,inputs,open_fingerprint) values($1,1,1,'running',now(),$2,decode('42','hex'))")
        .bind(step).bind(json!({"operation_id":operation_id})).execute(&f.pool).await.unwrap();
    step
}

#[tokio::test]
async fn scoped_graph_cannot_fail_a_stale_standalone_operation() {
    let mut f = fixture(true, false).await;
    let request = json!({"target":f.intent["target"],"operation":"create",
        "required_guarantee":"create","values":{"label":"before"},"preconditions":{"version":null}});
    let (status, planned) = common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.source_name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":Uuid::new_v4().to_string(),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{planned}");
    let operation = Uuid::parse_str(planned["id"].as_str().unwrap()).unwrap();
    let name = format!("scoped-standalone-{}", Uuid::new_v4());
    let body = json!({"nodes":[{"id":"execute","type":"action","action":"resource.execute",
        "inputs":{"operation_id":"{{ form.operation_id }}"}}]});
    let mut manifest = common::empty_execution_manifest();
    manifest["actions"] = json!([f.execute_pin.clone()]);
    let template: Uuid =
        sqlx::query_scalar("insert into template(name,body) values($1,$2) returning id")
            .bind(&name)
            .bind(&body)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let token: Uuid = sqlx::query_scalar("insert into api_token(principal_id,name,token_hash,permissions) values($1,'scoped-stale',$2,array['runs.start']) returning id")
        .bind(f.actor).bind(Uuid::new_v4().as_bytes().as_slice()).fetch_one(&f.pool).await.unwrap();
    let request_id = Uuid::new_v4();
    f.temporal = format!("scoped-stale-{request_id}");
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,variables,execution_manifest,status,temporal_run_id,authority_token_id,authority_permission_ceiling) values($1,$2,$3,1,$4,$5,$6,$7,'started',$8,$9,array['runs.start'])")
        .bind(request_id).bind(template).bind(&name).bind(f.actor).bind(body)
        .bind(json!({"operation_id":operation})).bind(manifest).bind(&f.temporal).bind(token)
        .execute(&f.pool).await.unwrap();
    f.run = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) values($1,$2,'urm.run-template','running',now(),$3,$4,1) returning id")
        .bind(format!("template-run-{request_id}")).bind(&f.temporal).bind(request_id).bind(name)
        .fetch_one(&f.pool).await.unwrap();
    let step = execution_step(&f, operation).await;
    sqlx::query("update source set config=jsonb_set(config,'{changed}','true'),updated_at=now()+interval '1 second' where id=$1")
        .bind(f.source).execute(&f.pool).await.unwrap();
    let audits_before: i64 =
        sqlx::query_scalar("select count(*) from audit_event").fetch_one(&f.pool).await.unwrap();
    let (status, _) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/claim", f.temporal),
        Some(TOKEN),
        json!({"operation_id":operation,"step_id":step,"attempt":1,"pin":f.execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let saved: (String, Option<String>) =
        sqlx::query_as("select status,error from resource_operation where id=$1")
            .bind(operation)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(saved, ("planned".to_owned(), None));
    let audits_after: i64 =
        sqlx::query_scalar("select count(*) from audit_event").fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        audits_after, audits_before,
        "scope denial must not audit a terminal failure of an unrelated operation"
    );
}

#[tokio::test]
async fn successful_create_receipt_and_replay_use_persisted_identity() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let step = execution_step(&f, id).await;
    let path = format!("/internal/runs/{}/resource-operations/claim", f.temporal);
    let input = json!({"operation_id":id,"step_id":step,"attempt":1,"pin":f.execute_pin});
    let (status, claim) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &path,
        Some(TOKEN),
        input.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    let identity = json!({"source_id":f.source,"resource_type":"user","external_id":"id-1"});
    let result = json!({"status":"applied","resource":{
        "ref":identity,"attributes":{"id":"id-1","label":"after"},
        "freshness":{"origin":"live","observed_at":"2026-11-04T00:00:00Z"}
    }});
    let (status, completion) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/resource-operations/{id}/complete"),
        Some(TOKEN),
        json!({"lease_id":claim["lease_id"],"result":result,"error":null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completion}");
    assert_eq!(completion["status"], "succeeded");
    assert_eq!(completion["ref"], identity);
    let (status, replay) =
        common::request_with_bearer_and_body(&f.internal, "POST", &path, Some(TOKEN), input).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["state"], "completed");
    assert_eq!(replay["ref"], identity);
    assert_eq!(replay["result"], completion["result"]);
}

#[tokio::test]
async fn graph_operation_cannot_execute_directly_or_in_another_run() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let (status, _) = common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations/{id}/execute", f.source_name),
        Some(&f.cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let other = fixture(true, false).await;
    let other_step = execution_step(&other, id).await;
    let (status, _) = common::request_with_bearer_and_body(
        &other.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/claim", other.temporal),
        Some(TOKEN),
        json!({"operation_id":id,"step_id":other_step,"attempt":1,"pin":f.execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let step = execution_step(&f, id).await;
    let (status, claimed) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/claim", f.temporal),
        Some(TOKEN),
        json!({"operation_id":id,"step_id":step,"attempt":1,"pin":f.execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["state"], "execute");
    assert_eq!(claimed["operation_id"], id.to_string());
}

#[tokio::test]
async fn graph_claim_requires_durable_batch_admission() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let (status, batch) = common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/batches", f.source_name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("graph-batch-{id}"),"concurrency":1,"items":[
            {"kind":"ticket","operation_id":id,"target":f.intent["target"],"operation":"create"}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    let step = execution_step(&f, id).await;
    let path = format!("/internal/runs/{}/resource-operations/claim", f.temporal);
    let claim = json!({"operation_id":id,"step_id":step,"attempt":1,"pin":f.execute_pin});
    let (status, _) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &path,
        Some(TOKEN),
        claim.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let row: (String, Option<Uuid>) =
        sqlx::query_as("select status,lease_id from resource_operation where id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(row, ("planned".into(), None));
    let round = Uuid::parse_str(batch["rounds"][0]["id"].as_str().unwrap()).unwrap();
    sqlx::query("update resource_batch_round set state='confirmed',confirmed_at=clock_timestamp() where id=$1").bind(round).execute(&f.pool).await.unwrap();
    sqlx::query("update resource_batch_round_member set admission='admitted',decided_at=clock_timestamp() where round_id=$1").bind(round).execute(&f.pool).await.unwrap();
    let (status, result) =
        common::request_with_bearer_and_body(&f.internal, "POST", &path, Some(TOKEN), claim).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["state"], "execute");
}

#[tokio::test]
async fn batch_confirmation_cannot_enqueue_graph_origin_as_standalone() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let base = format!("/api/sources/{}/resources/batches", f.source_name);
    let (status, batch) = common::request(
        &f.public,
        "POST",
        &base,
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("graph-confirm-{id}"),"concurrency":1,"items":[
            {"kind":"ticket","operation_id":id,"target":f.intent["target"],"operation":"create"}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    let (status, confirmed) = common::request(
        &f.public,
        "POST",
        &format!("{base}/{}/confirm", batch["id"].as_str().unwrap()),
        Some(&f.cookie),
        Some(json!({"revision":batch["revision"],"round_id":batch["rounds"][0]["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{confirmed}");
    assert_eq!(confirmed["rounds"][0]["members"][0]["admission"], "denied");
    assert_eq!(confirmed["rounds"][0]["members"][0]["denial_code"], "conflict");
    let row: (String, Option<Uuid>) =
        sqlx::query_as("select status,lease_id from resource_operation where id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(row, ("planned".into(), None));
}

#[tokio::test]
async fn retry_cannot_detach_a_graph_owned_intent() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let base = format!("/api/sources/{}/resources/batches", f.source_name);
    let (status, batch) = common::request(
        &f.public,
        "POST",
        &base,
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("origin-batch-{id}"),"concurrency":1,"items":[
            {"kind":"ticket","operation_id":id,"target":f.intent["target"],"operation":"create"}
        ]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    let batch_path = format!("{base}/{}", batch["id"].as_str().unwrap());
    let (status, stopped) = common::request(
        &f.public,
        "POST",
        &format!("{batch_path}/stop"),
        Some(&f.cookie),
        Some(json!({"revision":batch["revision"],"round_id":batch["rounds"][0]["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    let request: Value = sqlx::query_scalar("select request from resource_operation where id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let (status, replacement) = common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.source_name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":format!("replacement-{id}"),"request":request})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let retry = json!({"revision":stopped["revision"],"idempotency_key":"graph-origin-retry",
        "items":[{"item_id":stopped["items"][0]["id"],"replacement_operation_id":replacement["id"]}]});
    let (status, _) = common::request(
        &f.public,
        "POST",
        &format!("{batch_path}/retry"),
        Some(&f.cookie),
        Some(retry),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn revoke_collection_grant(f: &Fixture) {
    let (status, body) = common::request(
        &f.public,
        "DELETE",
        &format!("/api/sources/{}/resources/grants", f.source_name),
        Some(&f.cookie),
        Some(json!({
            "principal_id": f.actor,
            "resource_type": "user",
            "operation": "create",
            "target": "collection"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

#[tokio::test]
async fn graph_create_requires_collection_scope_even_for_admin() {
    let f = fixture(true, false).await;
    revoke_collection_grant(&f).await;

    let (status, denied) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let counts: (i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from resource_operation_intent where step_id=$1), \
         (select count(*) from resource_operation where source_id=$2), \
         (select count(*) from resource_read_request where source_id=$2)",
    )
    .bind(f.step)
    .bind(f.source)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0));

    let (status, body) = common::request(
        &f.public,
        "PUT",
        &format!("/api/sources/{}/resources/grants", f.source_name),
        Some(&f.cookie),
        Some(json!({
            "principal_id": f.actor,
            "resource_type": "user",
            "operation": "create",
            "target": "collection",
            "external_ids": [],
            "attributes": ["label", "password"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready");
}

#[tokio::test]
async fn graph_create_revoked_collection_scope_never_issues_effect_lease() {
    let f = fixture(true, false).await;
    let (status, ready) = plan(&f, 1, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let id = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let step = execution_step(&f, id).await;
    revoke_collection_grant(&f).await;

    let (status, denied) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/claim", f.temporal),
        Some(TOKEN),
        json!({"operation_id":id,"step_id":step,"attempt":1,"pin":f.execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let outcome: (String, Option<Uuid>, Option<Uuid>, Option<Value>) = sqlx::query_as(
        "select status, lease_id, execution_step_id, error from resource_operation where id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(outcome.0, "failed");
    assert_eq!(outcome.1, None);
    assert_eq!(outcome.2, None);
    assert_eq!(outcome.3.as_ref().unwrap()["code"], "permission_denied");
}

/// A provider whose `user.move` owns a destination and whose container type
/// `ou` declares no operation at all. Grants and plans go through the ordinary
/// HTTP routes; only the accepted Get is seeded, because this fixture has no
/// graph step to plan one.
struct DestinationFixture {
    pool: PgPool,
    public: Router,
    cookie: String,
    actor: Uuid,
    source: Uuid,
    source_name: String,
    kind: String,
}

async fn destination_fixture() -> DestinationFixture {
    let (public, pool) = common::router_and_pool().await;
    let (cookie, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    let package = format!("resource-destination-{suffix}");
    let kind = format!("test.destination_{suffix}");
    let action = format!("test.move_{suffix}");
    let source_name = format!("resource-destination-{suffix}");
    let source = Uuid::new_v4();
    common::register_action(
        &pool,
        &package,
        &action,
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    wrapper_pin(&pool, "resource.execute").await;
    let spec = json!({"version":1,"types":[
        {"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},
         "attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutable":true,"nullable":true,"mutation_class":"ordinary"}],
         "operations":[
            {"name":"move","action":action,"permission":"sources.manage","target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic","destination":"required","attributes":[]},
            {"name":"create","action":action,"permission":"sources.manage","target":"collection","effect":"create","idempotency":"safe","guarantee":"create","attributes":["label"]}]},
        {"name":"ou","title":"Organisational units","identity_attribute":"id","read":{"get":true},
         "attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]}]});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}'::jsonb,$3,$4)")
        .bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(spec).execute(&pool).await.unwrap();
    sqlx::query(
        "insert into source(id,name,kind,config) values($1,$2,$3,'{\"allow_writes\":true}'::jsonb)",
    )
    .bind(source)
    .bind(&source_name)
    .bind(&kind)
    .execute(&pool)
    .await
    .unwrap();
    let fixture = DestinationFixture { pool, public, cookie, actor, source, source_name, kind };
    destination_observation(&fixture, "id-1").await;
    fixture
}

/// Seeds the accepted Get the planner freezes as its observation.
async fn destination_observation(f: &DestinationFixture, external_id: &str) -> Uuid {
    let observation = Uuid::new_v4();
    let request = json!({"kind":"get","ref":{"source_id":f.source,"resource_type":"user","external_id":external_id}});
    let result = json!({"ref":{"source_id":f.source,"resource_type":"user","external_id":external_id},
        "attributes":{"id":external_id,"label":"before"},"version":"v1",
        "freshness":{"origin":"live","observed_at":"2026-11-04T00:00:00Z"},
        "supported_operations":["move"]});
    sqlx::query("insert into resource_read_request(id,source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result,completed_at) values($1,$2,(select updated_at from source where id=$2),$3,$4::jsonb,$5,$6,'succeeded',$7::jsonb,clock_timestamp())")
        .bind(observation)
        .bind(f.source)
        .bind(f.actor)
        .bind(request.to_string())
        .bind(&f.kind)
        .bind(common::TEST_CONTENT_DIGEST)
        .bind(result.to_string())
        .execute(&f.pool)
        .await
        .unwrap();
    observation
}

async fn put_destination_grant(f: &DestinationFixture, body: Value) -> (StatusCode, Value) {
    common::request(
        &f.public,
        "PUT",
        &format!("/api/sources/{}/resources/grants", f.source_name),
        Some(&f.cookie),
        Some(body),
    )
    .await
}

async fn listed_grants(f: &DestinationFixture) -> Value {
    common::get_ok(
        &f.public,
        &format!("/api/sources/{}/resources/grants", f.source_name),
        &f.cookie,
    )
    .await
}

fn target_grant(f: &DestinationFixture, external_ids: &[&str]) -> Value {
    json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object",
        "external_ids":external_ids,"attributes":[]})
}

fn container_grant(f: &DestinationFixture, container_type: &str, external_ids: &[&str]) -> Value {
    json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object",
        "scope":"destination","container_type":container_type,"external_ids":external_ids,
        "attributes":[]})
}

fn destination_parent(f: &DestinationFixture, resource_type: &str, external_id: &str) -> Value {
    json!({"parent":{"source_id":f.source,"resource_type":resource_type,"external_id":external_id},"name":"moved"})
}

fn move_request(f: &DestinationFixture, external_id: &str, destination: Value) -> Value {
    json!({"target":{"kind":"object","ref":{"source_id":f.source,"resource_type":"user","external_id":external_id}},
        "operation":"move","required_guarantee":"backend_atomic","values":{},
        "preconditions":{"version":"v1"},"destination":destination})
}

async fn planned(
    f: &DestinationFixture,
    key: &str,
    observation: Uuid,
    request: Value,
) -> (StatusCode, Value) {
    common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.source_name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":key,"observation_id":observation,"request":request})),
    )
    .await
}

#[tokio::test]
async fn destination_grant_put_and_get_round_trip() {
    let f = destination_fixture().await;
    // `ou` declares no operation of its own; the destination grant never needs one.
    let (status, body) = put_destination_grant(&f, container_grant(&f, "ou", &["ou-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = put_destination_grant(&f, target_grant(&f, &["id-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let grants = listed_grants(&f).await;
    let grants = grants.as_array().unwrap();
    assert_eq!(grants.len(), 2, "{grants:?}");
    let destination = grants.iter().find(|grant| grant["scope"] == "destination").unwrap();
    assert_eq!(destination["container_type"], "ou");
    assert_eq!(destination["external_ids"], json!(["ou-1"]));
    assert_eq!(destination["attributes"], json!([]));
    let target = grants.iter().find(|grant| grant["scope"] == "target").unwrap();
    assert_eq!(target["container_type"], "");
    // A selector without a scope only names the target row; the destination row
    // with the same type, operation and target kind survives.
    let (status, body) = common::request(
        &f.public,
        "DELETE",
        &format!("/api/sources/{}/resources/grants", f.source_name),
        Some(&f.cookie),
        Some(json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let grants = listed_grants(&f).await;
    assert_eq!(grants.as_array().unwrap().len(), 1, "{grants}");
    assert_eq!(grants[0]["scope"], "destination");
    assert_eq!(grants[0]["container_type"], "ou");
}

#[tokio::test]
async fn plan_needs_the_destination_scope_next_to_the_target_scope() {
    let f = destination_fixture().await;
    let (status, body) = put_destination_grant(&f, target_grant(&f, &["id-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let request = move_request(&f, "id-1", destination_parent(&f, "ou", "ou-1"));
    let (status, denied) = planned(
        &f,
        "destination-target-only",
        destination_observation(&f, "id-1").await,
        request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], "permission_denied");
    let (status, body) = put_destination_grant(&f, container_grant(&f, "ou", &["ou-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, ticket) =
        planned(&f, "destination-both-scopes", destination_observation(&f, "id-1").await, request)
            .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    assert_eq!(ticket["status"], "planned");
    assert_eq!(ticket["plan"]["guarantee"], "backend_atomic");
    let destination = &ticket["plan"]["destination"];
    assert_eq!(destination["parent"]["resource_type"], "ou");
    assert_eq!(destination["parent"]["external_id"], "ou-1");
    assert_eq!(destination["parent"]["source_id"], f.source.to_string());
    assert_eq!(destination["name"], "moved");
}

#[tokio::test]
async fn destination_grant_refuses_wrong_container_operation_and_attributes() {
    let f = destination_fixture().await;
    for refused in [
        container_grant(&f, "missing", &["ou-1"]),
        container_grant(&f, "", &["ou-1"]),
        container_grant(&f, "OU", &["ou-1"]),
        json!({"principal_id":f.actor,"resource_type":"user","operation":"create","target":"object",
            "scope":"destination","container_type":"ou","external_ids":["ou-1"],"attributes":[]}),
        json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"collection",
            "scope":"destination","container_type":"ou","external_ids":[],"attributes":[]}),
        json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object",
            "scope":"destination","container_type":"ou","external_ids":["ou-1"],"attributes":["label"]}),
        json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object",
            "scope":"destination","container_type":"ou","external_ids":[],"attributes":[]}),
        json!({"principal_id":f.actor,"resource_type":"user","operation":"move","target":"object",
            "scope":"target","container_type":"ou","external_ids":["id-1"],"attributes":[]}),
    ] {
        let (status, body) = put_destination_grant(&f, refused.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused} {body}");
    }
    assert!(listed_grants(&f).await.as_array().unwrap().is_empty());
    let (status, body) = put_destination_grant(&f, target_grant(&f, &["id-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = put_destination_grant(&f, container_grant(&f, "ou", &["ou-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // A parent of a type the destination grant does not name is denied admission.
    let (status, denied) = planned(
        &f,
        "destination-wrong-container",
        destination_observation(&f, "id-1").await,
        move_request(&f, "id-1", destination_parent(&f, "user", "id-2")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    // A parent from another source is refused before admission.
    let foreign = json!({"parent":{"source_id":Uuid::new_v4(),"resource_type":"ou","external_id":"ou-1"},"name":"moved"});
    let (status, refused) = planned(
        &f,
        "destination-foreign-source",
        destination_observation(&f, "id-1").await,
        move_request(&f, "id-1", foreign),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
}

#[tokio::test]
async fn same_type_destination_parent_is_accepted() {
    let f = destination_fixture().await;
    let (status, body) = put_destination_grant(&f, target_grant(&f, &["id-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    // A same-type nonself parent is a legitimate container.
    let (status, body) = put_destination_grant(&f, container_grant(&f, "user", &["id-2"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, ticket) = planned(
        &f,
        "destination-same-type",
        destination_observation(&f, "id-1").await,
        move_request(&f, "id-1", destination_parent(&f, "user", "id-2")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ticket}");
    assert_eq!(ticket["plan"]["destination"]["parent"]["resource_type"], "user");
    assert_eq!(ticket["plan"]["destination"]["parent"]["external_id"], "id-2");
    // The object itself is still not its own parent.
    let (status, refused) = planned(
        &f,
        "destination-self-parent",
        destination_observation(&f, "id-1").await,
        move_request(&f, "id-1", destination_parent(&f, "user", "id-1")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    // The granted container identity is exact.
    let (status, refused) = planned(
        &f,
        "destination-other-container",
        destination_observation(&f, "id-1").await,
        move_request(&f, "id-1", destination_parent(&f, "user", "id-3")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
}

#[tokio::test]
async fn crossed_scope_plans_complete_concurrently() {
    let f = destination_fixture().await;
    let (status, body) = put_destination_grant(&f, target_grant(&f, &["id-1", "id-2"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = put_destination_grant(&f, container_grant(&f, "ou", &["ou-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = put_destination_grant(&f, container_grant(&f, "user", &["id-1"])).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let first_observation = destination_observation(&f, "id-1").await;
    let second_observation = destination_observation(&f, "id-2").await;
    // The two requests read the shared target row and one distinct destination
    // row each. A crossed pair must not invert the acquisition order, so both
    // transactions have to finish instead of deadlocking on the pair.
    let (first, second) = tokio::join!(
        planned(
            &f,
            "destination-crossed-ou",
            first_observation,
            move_request(&f, "id-1", destination_parent(&f, "ou", "ou-1")),
        ),
        planned(
            &f,
            "destination-crossed-user",
            second_observation,
            move_request(&f, "id-2", destination_parent(&f, "user", "id-1")),
        ),
    );
    assert_eq!(first.0, StatusCode::CREATED, "{}", first.1);
    assert_eq!(second.0, StatusCode::CREATED, "{}", second.1);
    assert_eq!(first.1["plan"]["destination"]["parent"]["resource_type"], "ou");
    assert_eq!(second.1["plan"]["destination"]["parent"]["resource_type"], "user");
}

/// A provider whose `reset_password` writes one `secret_attributes` credential,
/// planned by a principal that holds the operation, source and run authority but
/// not necessarily `secrets.manage`.
struct CredentialFixture {
    pool: PgPool,
    public: Router,
    internal: Router,
    cookie: String,
    actor: Uuid,
    role: String,
    source: Uuid,
    source_name: String,
    kind: String,
    observation: Uuid,
    foreign_secret: String,
    foreign_value: String,
    config_secret: String,
    config_value: String,
    unreferenced_secret: String,
    execute_pin: Value,
}

async fn credential_fixture() -> CredentialFixture {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (admin_cookie, _) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    // One role with the operation, source and run authority and no credential
    // authority; a principal resolves exactly the permissions of its one role.
    let role = format!("resource-credential-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query(
        "insert into role_permission(role_id,permission_id) \
         select r.id,p.id from role r join permission p on p.name = any($2::text[]) where r.name=$1",
    )
    .bind(&role)
    .bind(vec!["people.manage", "sources.manage", "runs.start"])
    .execute(&pool)
    .await
    .unwrap();
    let (cookie, actor) = common::authenticated_cookie_and_principal(&public, &pool, &role).await;
    let package = format!("resource-credential-{suffix}");
    let kind = format!("test.credential_{suffix}");
    let action = format!("test.reset_{suffix}");
    common::register_action(
        &pool,
        &package,
        &action,
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    let execute_pin = wrapper_pin(&pool, "resource.execute").await;
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id","read":{"get":true},
        "attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"password","title":"Password","value_type":"string","visibility":"secret","mutable":true,"mutation_class":"protected"}],
        "operations":[
            {"name":"reset_password","action":action,"permission":"people.manage","target":"object","effect":"write","idempotency":"safe","guarantee":"backend_atomic","attributes":[],"secret_attributes":["password"]}]}]});
    let config_schema = json!({"type":"object","properties":{
        "allow_writes":{"type":"boolean"},
        "bind_password_ref":{"type":"string","format":"urm-secret-ref"},
        "note":{"type":"string"}}});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,$3,$4,$5)")
        .bind(&package).bind(&kind).bind(&config_schema).bind(common::TEST_CONTENT_DIGEST).bind(&spec).execute(&pool).await.unwrap();
    // The three credentials: one the caller names, one the source configuration
    // binds, and one that nothing references.
    let foreign_secret = format!("foreign-credential-{suffix}");
    let foreign_value = format!("foreign-value-{suffix}");
    let config_secret = format!("config-credential-{suffix}");
    let config_value = format!("config-value-{suffix}");
    let unreferenced_secret = format!("unreferenced-credential-{suffix}");
    let unreferenced_value = format!("unreferenced-value-{suffix}");
    for (name, value) in [
        (&foreign_secret, &foreign_value),
        (&config_secret, &config_value),
        (&unreferenced_secret, &unreferenced_value),
    ] {
        let (status, body) = common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&admin_cookie),
            Some(json!({"name":name,"value":value})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let source_name = format!("resource-credential-{suffix}");
    // The real guarded source endpoint validates the marked field against the
    // existing credentials; the config value is the raw secret name.
    let (status, source_body) = common::request(
        &public,
        "POST",
        "/api/sources",
        Some(&admin_cookie),
        Some(json!({"name":source_name.clone(),"kind":kind.clone(),
            "config":{"allow_writes":true,
                "bind_password_ref":config_secret.clone(),
                "note":foreign_secret.clone()}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{source_body}");
    let source: Uuid = sqlx::query_scalar("select id from source where name=$1")
        .bind(&source_name)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','reset_password','object',array['id-1'],array['password'])")
        .bind(actor)
        .bind(source)
        .execute(&pool)
        .await
        .unwrap();
    let mut fixture = CredentialFixture {
        pool,
        public,
        internal,
        cookie,
        actor,
        role,
        source,
        source_name,
        kind,
        observation: Uuid::nil(),
        foreign_secret,
        foreign_value,
        config_secret,
        config_value,
        unreferenced_secret,
        execute_pin,
    };
    fixture.observation = credential_observation(&fixture).await;
    fixture
}

/// The accepted Get the planner freezes as its observation.
async fn credential_observation(f: &CredentialFixture) -> Uuid {
    let observation = Uuid::new_v4();
    let request = json!({"kind":"get","ref":{"source_id":f.source,"resource_type":"user","external_id":"id-1"}});
    let result = json!({"ref":{"source_id":f.source,"resource_type":"user","external_id":"id-1"},
        "attributes":{"id":"id-1"},"version":"v1",
        "freshness":{"origin":"live","observed_at":"2026-11-04T00:00:00Z"},
        "supported_operations":["reset_password"]});
    sqlx::query("insert into resource_read_request(id,source_id,source_updated_at,requested_by_principal_id,request,provider_kind,content_digest,status,result,completed_at) values($1,$2,(select updated_at from source where id=$2),$3,$4::jsonb,$5,$6,'succeeded',$7::jsonb,clock_timestamp())")
        .bind(observation)
        .bind(f.source)
        .bind(f.actor)
        .bind(request.to_string())
        .bind(&f.kind)
        .bind(common::TEST_CONTENT_DIGEST)
        .bind(result.to_string())
        .execute(&f.pool)
        .await
        .unwrap();
    observation
}

fn credential_request(f: &CredentialFixture, secret_ref: &str) -> Value {
    json!({"target":{"kind":"object","ref":{"source_id":f.source,"resource_type":"user","external_id":"id-1"}},
        "operation":"reset_password","required_guarantee":"backend_atomic",
        "values":{"password":secret_ref},"preconditions":{"version":"v1"}})
}

async fn plan_credential(f: &CredentialFixture, key: &str, request: Value) -> (StatusCode, Value) {
    common::request(
        &f.public,
        "POST",
        &format!("/api/sources/{}/resources/operations", f.source_name),
        Some(&f.cookie),
        Some(json!({"idempotency_key":key,"observation_id":f.observation,"request":request})),
    )
    .await
}

async fn grant_secrets_manage(f: &CredentialFixture) {
    sqlx::query(
        "insert into role_permission(role_id,permission_id) \
         select r.id,p.id from role r join permission p on p.name='secrets.manage' where r.name=$1 \
         on conflict do nothing",
    )
    .bind(&f.role)
    .execute(&f.pool)
    .await
    .unwrap();
}

/// The worker run identity of one claimed credential operation.
fn credential_temporal(id: Uuid) -> String {
    format!("resource-credential-{id}")
}

/// Queue a planned operation on a fresh standalone worker run and claim it.
async fn claim_credential(f: &CredentialFixture, id: Uuid) -> (StatusCode, Value) {
    let temporal = credential_temporal(id);
    let workflow = format!("resource-operation/{id}");
    sqlx::query(
        "update resource_operation set status='queued',temporal_run_id=$2,temporal_workflow_id=$3 \
         where id=$1 and status='planned'",
    )
    .bind(id)
    .bind(&temporal)
    .bind(&workflow)
    .execute(&f.pool)
    .await
    .unwrap();
    let inputs = json!({"operation_id":id});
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
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/claim"),
        Some(TOKEN),
        json!({"operation_id":id,"step_id":step,"attempt":1,"pin":f.execute_pin}),
    )
    .await
}

async fn resolve_secret(
    f: &CredentialFixture,
    id: Uuid,
    lease: &Value,
    name: &str,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/{id}/secret", credential_temporal(id)),
        Some(TOKEN),
        json!({"lease_id":lease,"name":name}),
    )
    .await
}

#[tokio::test]
async fn plan_refuses_a_foreign_credential_without_secrets_manage() {
    let f = credential_fixture().await;
    let request = credential_request(&f, &format!("secret://{}", f.foreign_secret));
    let (status, denied) = plan_credential(&f, "credential-denied", request).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], "permission_denied");
    let counts: (i64, i64, i64) = sqlx::query_as(
        "select (select count(*) from resource_operation where source_id=$1), \
         (select count(*) from resource_read_request where source_id=$1 and id<>$2), \
         (select count(*) from resource_object_effect_guard where operation_id in \
            (select id from resource_operation where source_id=$1))",
    )
    .bind(f.source)
    .bind(f.observation)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0, 0), "a refused reference writes nothing and causes no effect");
}

#[tokio::test]
async fn plan_accepts_the_same_credential_with_secrets_manage() {
    let f = credential_fixture().await;
    grant_secrets_manage(&f).await;
    let request = credential_request(&f, &format!("secret://{}", f.foreign_secret));
    let (status, planned) = plan_credential(&f, "credential-accepted", request).await;
    assert_eq!(status, StatusCode::CREATED, "{planned}");
    assert_eq!(planned["status"], "planned");
}

#[tokio::test]
async fn scoped_resolver_serves_references_and_refuses_unreferenced_names() {
    let f = credential_fixture().await;
    grant_secrets_manage(&f).await;
    let request = credential_request(&f, &format!("secret://{}", f.foreign_secret));
    let (status, planned) = plan_credential(&f, "credential-resolved", request).await;
    assert_eq!(status, StatusCode::CREATED, "{planned}");
    let id = Uuid::parse_str(planned["id"].as_str().unwrap()).unwrap();
    let (status, claimed) = claim_credential(&f, id).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["state"], "execute");
    let lease = claimed["lease_id"].clone();
    // The caller-selected reference resolves to its own value.
    let (status, value) = resolve_secret(&f, id, &lease, &f.foreign_secret).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value["value"].as_str() == Some(f.foreign_value.as_str()));
    // A source-configuration reference is a server-side binding, not a caller
    // selection, and resolves without the operator naming it.
    let (status, value) = resolve_secret(&f, id, &lease, &f.config_secret).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value["value"].as_str() == Some(f.config_value.as_str()));
    // An existing credential that neither the request nor the configuration
    // names proves there is no global fallback.
    let (status, refused) = resolve_secret(&f, id, &lease, &f.unreferenced_secret).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    // The live lease is part of the identity.
    let (status, refused) = resolve_secret(&f, id, &json!(Uuid::new_v4()), &f.foreign_secret).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
}

#[tokio::test]
async fn claim_refuses_revoked_credential_authority_before_any_effect() {
    let f = credential_fixture().await;
    grant_secrets_manage(&f).await;
    let request = credential_request(&f, &format!("secret://{}", f.foreign_secret));
    let (status, planned) = plan_credential(&f, "credential-revoked", request).await;
    assert_eq!(status, StatusCode::CREATED, "{planned}");
    let id = Uuid::parse_str(planned["id"].as_str().unwrap()).unwrap();
    sqlx::query("delete from role_permission where role_id=(select id from role where name=$1) and permission_id=(select id from permission where name='secrets.manage')")
        .bind(&f.role)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, denied) = claim_credential(&f, id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let outcome: (String, Option<Uuid>, Option<Value>) =
        sqlx::query_as("select status,lease_id,error from resource_operation where id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(outcome.0, "failed");
    assert!(outcome.1.is_none(), "a refused claim issues no lease");
    assert_eq!(outcome.2.as_ref().unwrap()["code"], "permission_denied");
    let guards: i64 = sqlx::query_scalar(
        "select count(*) from resource_object_effect_guard where operation_id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(guards, 0);
}

/// A manual-run form secret: the server-side seal owns the credential by the run
/// request, and the planner holds the operation, source and run authority but no
/// `secrets.manage`.
struct RunSecretFixture {
    pool: PgPool,
    internal: Router,
    source: Uuid,
    request: Uuid,
    run: Uuid,
    step: Uuid,
    temporal: String,
    plan_pin: Value,
    execute_pin: Value,
    intent: Value,
    secret: String,
    secret_value: String,
    foreign_secret: String,
}

async fn run_secret_fixture() -> RunSecretFixture {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let suffix = Uuid::new_v4().simple().to_string();
    let role = format!("resource-run-secret-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query(
        "insert into role_permission(role_id,permission_id) \
         select r.id,p.id from role r join permission p on p.name = any($2::text[]) where r.name=$1",
    )
    .bind(&role)
    .bind(vec!["sources.manage", "runs.start"])
    .execute(&pool)
    .await
    .unwrap();
    let (_, actor) = common::authenticated_cookie_and_principal(&public, &pool, &role).await;
    let package = format!("resource-run-secret-{suffix}");
    let kind = format!("test.runsecret_{suffix}");
    let action = format!("test.create_{suffix}");
    common::register_action(
        &pool,
        &package,
        &action,
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    let plan_pin = wrapper_pin(&pool, "resource.plan").await;
    let execute_pin = wrapper_pin(&pool, "resource.execute").await;
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id",
        "read":{"get":true},"attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutable":true,"nullable":true,"mutation_class":"ordinary"},
            {"name":"password","title":"Password","value_type":"string","visibility":"secret","mutable":true,"mutation_class":"protected"}],
        "operations":[
            {"name":"create","action":action,"permission":"sources.manage","target":"collection","effect":"create","idempotency":"safe","guarantee":"create","attributes":["label","password"]}]}]});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}'::jsonb,$3,$4)")
        .bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(&spec).execute(&pool).await.unwrap();
    let source = Uuid::new_v4();
    let source_name = format!("resource-run-secret-{suffix}");
    sqlx::query(
        "insert into source(id,name,kind,config) values($1,$2,$3,'{\"allow_writes\":true}'::jsonb)",
    )
    .bind(source)
    .bind(&source_name)
    .bind(&kind)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','create','collection','{}',array['label','password'])")
        .bind(actor).bind(source).execute(&pool).await.unwrap();
    let request = Uuid::new_v4();
    let secret = format!("run-form-secret-{request}");
    let secret_value = format!("run-secret-value-{suffix}");
    let foreign_request = Uuid::new_v4();
    let foreign_secret = format!("run-form-secret-{foreign_request}");
    let foreign_value = format!("foreign-secret-value-{suffix}");
    let intent = json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},
        "operation":"create","required_guarantee":"create",
        "values":{"label":{"kind":"string","value":"after"}},
        "secret_refs":{"password": format!("secret://{secret}")},"version":null});
    let mut authored = intent.clone();
    authored["values"]["label"]["value"] = json!("{{ form.label }}");
    authored["secret_refs"]["password"] = json!("{{ form.password }}");
    let body = json!({"nodes":[{"id":"plan","type":"action","action":"resource.plan","inputs":authored},
        {"id":"execute","type":"action","action":"resource.execute","inputs":{"operation_id":"{{ steps.plan.output.operation_id }}"}}]});
    let mut manifest = common::empty_execution_manifest();
    manifest["actions"] = json!([plan_pin.clone(), execute_pin.clone()]);
    let template_name = format!("resource-run-secret-template-{suffix}");
    let template: Uuid =
        sqlx::query_scalar("insert into template(name,body) values($1,$2) returning id")
            .bind(&template_name)
            .bind(body.clone())
            .fetch_one(&pool)
            .await
            .unwrap();
    let temporal = format!("resource-run-secret-{suffix}");
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,dry_run,variables) values($1,$2,$3,1,$4,$5,$6,'started',$7,false,$8)")
        .bind(request).bind(template).bind(&template_name).bind(actor).bind(body.clone()).bind(manifest.clone())
        .bind(&temporal).bind(json!({"label":"after","password":"placeholder"}))
        .execute(&pool).await.unwrap();
    // A real distinct accepted run owns the foreign credential; the FK is the
    // accepted-request identity, not a bare UUID.
    let foreign_temporal = format!("resource-run-secret-foreign-{suffix}");
    sqlx::query("insert into template_run_request(id,template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,dry_run,variables) values($1,$2,$3,1,$4,$5,$6,'started',$7,false,$8)")
        .bind(foreign_request).bind(template).bind(&template_name).bind(actor).bind(body.clone()).bind(manifest.clone())
        .bind(&foreign_temporal).bind(json!({"label":"after","password":"foreign-placeholder"}))
        .execute(&pool).await.unwrap();
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision,is_dry_run) values($1,$2,'urm.run-template','running',now(),$3,$4,1,false) returning id")
        .bind(format!("template-run-{request}")).bind(&temporal).bind(request).bind(&template_name)
        .fetch_one(&pool).await.unwrap();
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',1,$2) returning id")
        .bind(run).bind(intent.clone()).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('43','hex'))")
        .bind(step).execute(&pool).await.unwrap();
    let encrypted = common::test_keyring().encrypt(secret_value.as_bytes()).unwrap();
    let foreign_encrypted = common::test_keyring().encrypt(foreign_value.as_bytes()).unwrap();
    sqlx::query("insert into secret(name,ciphertext,nonce,key_version,payload_owner_request_id) values($1,$2,$3,1,$4)")
        .bind(&secret).bind(encrypted.ciphertext).bind(encrypted.nonce).bind(request)
        .execute(&pool).await.unwrap();
    sqlx::query("insert into secret(name,ciphertext,nonce,key_version,payload_owner_request_id) values($1,$2,$3,1,$4)")
        .bind(&foreign_secret).bind(foreign_encrypted.ciphertext).bind(foreign_encrypted.nonce)
        .bind(foreign_request)
        .execute(&pool).await.unwrap();
    RunSecretFixture {
        pool,
        internal,
        source,
        request,
        run,
        step,
        temporal,
        plan_pin,
        execute_pin,
        intent,
        secret,
        secret_value,
        foreign_secret,
    }
}

async fn plan_step(
    f: &RunSecretFixture,
    step: Uuid,
    intent: Value,
    pin: Value,
) -> (StatusCode, Value) {
    common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/plan", f.temporal),
        Some(TOKEN),
        json!({"step_id":step,"attempt":1,"pin":pin,"intent":intent}),
    )
    .await
}

#[tokio::test]
async fn run_form_secret_plans_and_resolves_without_secret_authority() {
    let f = run_secret_fixture().await;
    let (status, ready) = plan_step(&f, f.step, f.intent.clone(), f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready", "{ready}");
    let operation: Uuid = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();
    let owner: Option<Uuid> =
        sqlx::query_scalar("select payload_owner_request_id from secret where name=$1")
            .bind(&f.secret)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(owner, Some(f.request), "the seal binds the credential to this run");

    let inputs = json!({"operation_id": operation});
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'execute','execution','resource.execute',1,$2) returning id")
        .bind(f.run).bind(&inputs).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,inputs,open_fingerprint) values($1,1,1,'running',now(),$2,sha256(convert_to($2::jsonb::text,'UTF8')))")
        .bind(step).bind(&inputs).execute(&f.pool).await.unwrap();
    let (status, claimed) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/claim", f.temporal),
        Some(TOKEN),
        json!({"operation_id":operation,"step_id":step,"attempt":1,"pin":f.execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let lease = claimed["lease_id"].as_str().expect("claim issues a lease").to_owned();
    let (status, secret) = common::request_with_bearer_and_body(
        &f.internal,
        "POST",
        &format!("/internal/runs/{}/resource-operations/{operation}/secret", f.temporal),
        Some(TOKEN),
        json!({"lease_id":lease,"name":f.secret}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{secret}");
    assert!(secret["value"].as_str() == Some(f.secret_value.as_str()));
}

#[tokio::test]
async fn public_uri_like_value_is_not_a_credential() {
    let f = run_secret_fixture().await;
    let mut intent = f.intent.clone();
    intent["values"]["label"]["value"] = json!(format!("secret://{}", f.foreign_secret));
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',2,$2) returning id")
        .bind(f.run).bind(intent.clone()).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('45','hex'))")
        .bind(step).execute(&f.pool).await.unwrap();
    let (status, ready) = plan_step(&f, step, intent, f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    // An ordinary public value that looks like a reference must not demand or
    // grant credential authority; this actor has no `secrets.manage`.
    assert_eq!(ready["state"], "ready", "{ready}");
}

#[tokio::test]
async fn foreign_run_secret_is_refused_before_any_operation_or_lease() {
    let f = run_secret_fixture().await;
    let mut foreign = f.intent.clone();
    foreign["secret_refs"]["password"] = json!(format!("secret://{}", f.foreign_secret));
    let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',2,$2) returning id")
        .bind(f.run).bind(foreign.clone()).fetch_one(&f.pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('44','hex'))")
        .bind(step).execute(&f.pool).await.unwrap();
    let (status, failed) = plan_step(&f, step, foreign, f.plan_pin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["error"]["code"], "permission_denied");
    let operations: i64 = sqlx::query_scalar(
        "select count(*) from resource_operation where source_id=$1 and requested_by_principal_id= \
         (select requested_by_principal_id from template_run_request where id=$2)",
    )
    .bind(f.source)
    .bind(f.request)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(operations, 0, "a foreign run credential creates no operation");
}

/// The accepted schedule snapshot is the proof: a real schedule creation seals
/// the form credential, a real fire freezes schedule_id/fire_key/variables and
/// manifest, and deleting the schedule afterwards must not remove that proof.
#[tokio::test]
async fn scheduled_form_secret_keeps_accepted_provenance_and_resolves() {
    let _catalog = common::CATALOG_SUITE.lock().await;
    let (public, pool) = common::router_and_pool().await;
    common::register_catalog_actions(&pool).await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let admin = common::authenticated_cookie(&public, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    let role = format!("resource-schedule-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query(
        "insert into role_permission(role_id,permission_id) \
         select r.id,p.id from role r join permission p on p.name = any($2::text[]) where r.name=$1",
    )
    .bind(&role)
    .bind(vec!["schedules.manage", "sources.manage", "runs.start", "templates.read"])
    .execute(&pool)
    .await
    .unwrap();
    let (cookie, actor) = common::authenticated_cookie_and_principal(&public, &pool, &role).await;
    let package = format!("resource-schedule-{suffix}");
    let kind = format!("test.schedule_{suffix}");
    let action = format!("test.create_{suffix}");
    common::register_action(
        &pool,
        &package,
        &action,
        json!({"type":"object","x-urm-resource-action":true}),
    )
    .await;
    let plan_pin = wrapper_pin(&pool, "resource.plan").await;
    let execute_pin = wrapper_pin(&pool, "resource.execute").await;
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id",
        "read":{"get":true},"attributes":[
            {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"},
            {"name":"label","title":"Label","value_type":"string","mutable":true,"nullable":true,"mutation_class":"ordinary"},
            {"name":"password","title":"Password","value_type":"string","visibility":"secret","mutable":true,"mutation_class":"protected"}],
        "operations":[
            {"name":"create","action":action,"permission":"sources.manage","target":"collection","effect":"create","idempotency":"safe","guarantee":"create","attributes":["label","password"]}]}]});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest,resource_spec) values($1,'provider',$2,'{}'::jsonb,$3,$4)")
        .bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(&spec).execute(&pool).await.unwrap();
    let source = Uuid::new_v4();
    let source_name = format!("resource-schedule-{suffix}");
    sqlx::query(
        "insert into source(id,name,kind,config) values($1,$2,$3,'{\"allow_writes\":true}'::jsonb)",
    )
    .bind(source)
    .bind(&source_name)
    .bind(&kind)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("insert into resource_operation_grant(principal_id,source_id,resource_type,operation,target,external_ids,attributes) values($1,$2,'user','create','collection','{}',array['label','password'])")
        .bind(actor).bind(source).execute(&pool).await.unwrap();

    let name = format!("resource-schedule-template-{suffix}");
    let authored = json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},
        "operation":"create","required_guarantee":"create",
        "values":{"label":{"kind":"string","value":"{{ form.label }}"}},
        "secret_refs":{"password":"{{ form.new_password }}"},"version":null});
    let mut body = json!({"schema_version":1,"start":"plan","nodes":[
        {"id":"plan","type":"action","action":"resource.plan","inputs":authored},
        {"id":"execute","type":"action","action":"resource.execute","inputs":{"operation_id":"{{ steps.plan.output.operation_id }}"}}
    ],"edges":[{"from":"plan","to":"execute"},{"from":"execute","to":null}]});
    body["launch_form"] = common::inline_launch_form(
        json!({
            "label":{"type":"string","title":"Label"},
            "new_password":{"type":"string","title":"Password","format":"password"}
        }),
        json!(["label", "new_password"]),
    );
    let (status, created) = common::request(
        &public,
        "POST",
        "/api/templates",
        Some(&admin),
        Some(json!({"name":name.clone(),"body":body.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let (status, published) = common::request_text(
        &public,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&admin),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");

    let canary = format!("schedule-secret-value-{suffix}");
    let (status, schedule) = common::request(
        &public,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        Some(json!({"expected_revision":2,"every_seconds":900,
            "variables":{"label":"after","new_password":canary.clone()}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().expect("schedule id").to_owned();
    let (status, request) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-schedules/{schedule_id}/request"),
        Some(TOKEN),
        json!({"fire_key":format!("fire-{suffix}")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{request}");
    let request_id = Uuid::parse_str(request["id"].as_str().expect("request id")).unwrap();

    // The fire is accepted; deleting the current schedule must not remove it.
    let (status, deleted) = common::request(
        &public,
        "DELETE",
        &format!("/api/templates/{name}/schedules/{schedule_id}"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{deleted}");
    let (stored_schedule, fire_key, revision): (Option<Uuid>, Option<String>, i64) =
        sqlx::query_as(
            "select schedule_id,fire_key,template_revision from template_run_request where id=$1",
        )
        .bind(request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored_schedule.map(|id| id.to_string()), Some(schedule_id.clone()));
    assert!(fire_key.is_some(), "the accepted fire key stays frozen");
    let variables: Value =
        sqlx::query_scalar("select variables from template_run_request where id=$1")
            .bind(request_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let minted = variables["new_password"].as_str().expect("sealed schedule ref").to_owned();
    let secret = minted.trim_start_matches("secret://").to_owned();
    assert!(!secret.is_empty(), "the schedule sealed a server-minted name");

    let temporal = format!("resource-schedule-{suffix}");
    let (status, started) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/template-runs/{request_id}/started"),
        Some(TOKEN),
        json!({"temporal_run_id":temporal}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let (status, reported) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        "/internal/runs",
        Some(TOKEN),
        json!({
            "temporal_workflow_id":format!("template-run-{request_id}"),
            "temporal_run_id":temporal,
            "workflow_type":"urm.run-template",
            "status":"running",
            "started_at":"2026-05-01T10:00:00Z",
            "schedule_id":stored_schedule,
            "template_run_request_id":request_id,
            "template_name":name,
            "template_revision":revision,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reported}");
    let run = Uuid::parse_str(reported["id"].as_str().expect("reported run id")).unwrap();
    let intent = json!({"target":{"kind":"collection","ref":{"source_id":source,"resource_type":"user"}},
        "operation":"create","required_guarantee":"create",
        "values":{"label":{"kind":"string","value":"after"}},
        "secret_refs":{"password":minted},"version":null});
    let plan_step = |accepted: &Value, occurrence: i32| {
        let accepted = accepted.clone();
        let pool = pool.clone();
        async move {
            let step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'plan','execution','resource.plan',$3,$2) returning id")
                .bind(run).bind(&accepted).bind(occurrence).fetch_one(&pool).await.unwrap();
            sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,open_fingerprint) values($1,1,2,'running',now(),decode('46','hex'))")
                .bind(step).execute(&pool).await.unwrap();
            step
        }
    };
    let step = plan_step(&intent, 1).await;
    let (status, ready) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/plan"),
        Some(TOKEN),
        json!({"step_id":step,"attempt":1,"pin":plan_pin.clone(),"intent":intent.clone()}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert_eq!(ready["state"], "ready", "{ready}");
    let operation = Uuid::parse_str(ready["operation_id"].as_str().unwrap()).unwrap();

    let inputs = json!({"operation_id": operation});
    let execute_step: Uuid = sqlx::query_scalar("insert into run_step(run_id,node_id,phase,name,occurrence,accepted_inputs) values($1,'execute','execution','resource.execute',1,$2) returning id")
        .bind(run).bind(&inputs).fetch_one(&pool).await.unwrap();
    sqlx::query("insert into run_step_attempt(step_id,attempt,max_attempts,status,started_at,inputs,open_fingerprint) values($1,1,1,'running',now(),$2,sha256(convert_to($2::jsonb::text,'UTF8')))")
        .bind(execute_step).bind(&inputs).execute(&pool).await.unwrap();
    let (status, claimed) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/claim"),
        Some(TOKEN),
        json!({"operation_id":operation,"step_id":execute_step,"attempt":1,"pin":execute_pin}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let lease = claimed["lease_id"].as_str().expect("claim issues a lease").to_owned();
    let (status, resolved) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/{operation}/secret"),
        Some(TOKEN),
        json!({"lease_id":lease,"name":secret}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert!(resolved["value"].as_str() == Some(canary.as_str()));

    // A different ownerless credential is not covered by the scheduled proof.
    let global = format!("global-schedule-{suffix}");
    let (status, _) = common::request(
        &public,
        "POST",
        "/api/secrets",
        Some(&admin),
        Some(json!({"name":global,"value":format!("global-value-{suffix}")})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let mut changed = intent.clone();
    changed["secret_refs"]["password"] = json!(format!("secret://{global}"));
    let changed_step = plan_step(&changed, 2).await;
    let (status, failed) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &format!("/internal/runs/{temporal}/resource-operations/plan"),
        Some(TOKEN),
        json!({"step_id":changed_step,"attempt":1,"pin":plan_pin.clone(),"intent":changed}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed["state"], "failed", "{failed}");
    assert_eq!(failed["error"]["code"], "permission_denied");
}

/// The source-config contract is the raw secret name of a schema-declared
/// `urm-secret-ref` field; a plain field carrying the same name grants nothing.
#[tokio::test]
async fn raw_source_config_bind_resolves_and_plain_fields_do_not() {
    let (public, pool) = common::router_and_pool().await;
    let internal = common::internal_router(pool.clone(), TOKEN);
    let (admin, actor) =
        common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
    let suffix = Uuid::new_v4().simple().to_string();
    let package = format!("resource-config-{suffix}");
    let kind = format!("test.config_{suffix}");
    let config_schema = json!({"type":"object","properties":{
        "bind_password_ref":{"type":"string","format":"urm-secret-ref"},
        "note":{"type":"string"}}});
    sqlx::query("insert into plugin_manifest(package,kind,name,config_schema,content_digest) values($1,'provider',$2,$3,$4)")
        .bind(&package).bind(&kind).bind(&config_schema).bind(common::TEST_CONTENT_DIGEST)
        .execute(&pool).await.unwrap();
    let bind = format!("config-bind-{suffix}");
    let bind_value = format!("config-bind-value-{suffix}");
    let foreign = format!("config-foreign-{suffix}");
    let foreign_value = format!("config-foreign-value-{suffix}");
    for (name, value) in [(&bind, &bind_value), (&foreign, &foreign_value)] {
        let (status, body) = common::request(
            &public,
            "POST",
            "/api/secrets",
            Some(&admin),
            Some(json!({"name":name,"value":value})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let source_name = format!("resource-config-{suffix}");
    // The real guarded endpoint accepts the raw name for the marked field; the
    // note carries the same shape but is not a credential field.
    let (status, source_body) = common::request(
        &public,
        "POST",
        "/api/sources",
        Some(&admin),
        Some(json!({"name":source_name,"kind":kind,
            "config":{"bind_password_ref":bind,"note":foreign}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{source_body}");
    let source: Uuid = sqlx::query_scalar("select id from source where name=$1")
        .bind(&source_name)
        .fetch_one(&pool)
        .await
        .unwrap();
    let spec = json!({"version":1,"types":[{"name":"user","title":"Users","identity_attribute":"id","attributes":[
        {"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],"operations":[]}]});
    let operation = Uuid::new_v4();
    let temporal = format!("resource-config-{suffix}");
    let workflow = format!("resource-operation/{operation}");
    sqlx::query("insert into resource_operation(id,requested_by_principal_id,source_id,request,idempotency_key,safe_plan,source_updated_at,provider_package,provider_kind,content_digest,resource_spec,action_pin,wrapper_pin) values($1,$2,$3,$4,$5,'{}',(select updated_at from source where id=$3),$6,$7,$8,$9,'{}','{}')")
        .bind(operation).bind(actor).bind(source)
        .bind(json!({"target":{"kind":"object","ref":{"source_id":source,"resource_type":"user","external_id":"id-1"}},"operation":"edit","required_guarantee":"backend_atomic","values":{},"preconditions":{"version":"v1"}}))
        .bind(format!("config-{suffix}")).bind(&package).bind(&kind).bind(common::TEST_CONTENT_DIGEST).bind(&spec)
        .execute(&pool).await.unwrap();
    let lease = Uuid::new_v4();
    sqlx::query("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,source_id) values($1,$2,'urm.resource-operation','running',now(),$3)")
        .bind(&workflow).bind(&temporal).bind(source).execute(&pool).await.unwrap();
    sqlx::query("update resource_operation set status='running',lease_id=$2,lease_expires_at=clock_timestamp()+interval '2 minutes',temporal_run_id=$3,temporal_workflow_id=$4 where id=$1")
        .bind(operation).bind(lease).bind(&temporal).bind(&workflow).execute(&pool).await.unwrap();
    let path = format!("/internal/runs/{temporal}/resource-operations/{operation}/secret");
    let (status, resolved) = common::request_with_bearer_and_body(
        &internal,
        "POST",
        &path,
        Some(TOKEN),
        json!({"lease_id":lease,"name":bind}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert!(resolved["value"].as_str() == Some(bind_value.as_str()));
    for denied in [&foreign] {
        let (status, _) = common::request_with_bearer_and_body(
            &internal,
            "POST",
            &path,
            Some(TOKEN),
            json!({"lease_id":lease,"name":denied}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
