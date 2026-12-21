//! One retained request/run/journal basis for internal process-boundary tests.

use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Uuid};

use crate::common;

/// Install the typed directory facet and admit exact account/group scopes through HTTP.
#[allow(
    dead_code,
    clippy::too_many_arguments,
    reason = "shared integration test fixture included across test binaries"
)]
pub(crate) async fn managed_directory(
    pool: &PgPool,
    public: &Router,
    cookie: &str,
    actor: Uuid,
    source: Uuid,
    account: Uuid,
    group: Uuid,
) {
    let operations: Vec<Value> = ["grant", "adopt", "renew", "revoke"].iter().map(|name| json!({"name":name,"action":format!("access.{name}"),"permission":"access.manage","target":"object","effect":"access","idempotency":"unsafe","guarantee":"access_owner","managed_by":"access"})).collect();
    let spec = json!({"version":1,"types":[
        {"name":"user","title":"User","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}]},
        {"name":"group","title":"Group","identity_attribute":"id","read":{"get":true},"attributes":[{"name":"id","title":"ID","value_type":"string","mutation_class":"protected"}],"operations":operations}
    ]});
    sqlx::query("update plugin_manifest set resource_spec=$1 where kind='provider' and name='directory.ldap'").bind(spec).execute(pool).await.unwrap();
    for action in ["access.grant", "access.adopt", "access.renew", "access.revoke"] {
        common::register_action(pool, "urm-access", action, json!({"type":"object"})).await;
    }
    sqlx::query("update plugin_manifest set outputs_schema='{\"type\":\"object\"}'::jsonb,undo=null,form_check=false where kind='action' and package='urm-access' and name=any($1)")
        .bind(["access.grant", "access.adopt", "access.renew", "access.revoke"].as_slice())
        .execute(pool).await.unwrap();
    verify_access_pins(pool).await;
    grant_managed_access_scopes(pool, public, cookie, actor, source, account, group).await;
}

#[allow(dead_code, reason = "helper for managed_directory fixture")]
async fn verify_access_pins(pool: &PgPool) {
    for action in ["access.grant", "access.adopt", "access.renew", "access.revoke"] {
        let pins: Vec<Value> = sqlx::query_scalar("select jsonb_build_object('name',name,'package',package,'content_digest',content_digest,'inputs_schema',inputs_schema,'outputs_schema',outputs_schema,'undo',undo,'form_check',form_check) from plugin_manifest where kind='action' and name=$1")
            .bind(action).fetch_all(pool).await.unwrap();
        assert_eq!(pins.len(), 1, "catalog owner count for {action}");
        assert!(pins[0] == access_pin(action), "catalog pin mismatch for {action}");
    }
}

#[allow(dead_code, clippy::too_many_arguments, reason = "helper for managed_directory fixture")]
async fn grant_managed_access_scopes(
    pool: &PgPool,
    public: &Router,
    cookie: &str,
    actor: Uuid,
    source: Uuid,
    account: Uuid,
    group: Uuid,
) {
    let source_name: String = sqlx::query_scalar("select name from source where id=$1")
        .bind(source)
        .fetch_one(pool)
        .await
        .unwrap();
    let account_external: String =
        sqlx::query_scalar("select external_id from account where id=$1")
            .bind(account)
            .fetch_one(pool)
            .await
            .unwrap();
    let group_external: String =
        sqlx::query_scalar("select external_id from directory_group where id=$1")
            .bind(group)
            .fetch_one(pool)
            .await
            .unwrap();
    for name in ["grant", "adopt", "renew", "revoke"] {
        for (resource_type, operation, external) in [
            ("group", name.to_owned(), &group_external),
            ("user", format!("access.{name}"), &account_external),
        ] {
            let (status, body) = common::request(public, "PUT", &format!("/api/sources/{source_name}/resources/grants"), Some(cookie), Some(json!({"principal_id":actor,"resource_type":resource_type,"operation":operation,"target":"object","external_ids":[external],"attributes":[]}))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{resource_type}/{operation}: {body}");
        }
    }
}

pub(crate) struct Execution {
    pub(crate) temporal: String,
    pub(crate) run: Uuid,
    pub(crate) step: Uuid,
    pub(crate) pin: Value,
    pub(crate) inputs: Value,
}

pub(crate) struct Start<'a> {
    pub(crate) actor: Uuid,
    pub(crate) action: &'a str,
    pub(crate) inputs: Value,
    pub(crate) dry_run: bool,
}

fn access_pin(action: &str) -> Value {
    json!({"name":action,"package":"urm-access","content_digest":common::TEST_CONTENT_DIGEST,
        "inputs_schema":{"type":"object"},"outputs_schema":{"type":"object"},"undo":null,"form_check":false})
}

pub(crate) async fn open(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    start: Start<'_>,
) -> Execution {
    let (status, opened, execution) = open_call(pool, internal, token, start, None).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    execution.expect("a successful journal opening carries its identity")
}

/// Open the same pinned tree under an explicit request execution authority.
/// The API token id and ceiling are frozen on the request, so every later
/// execution decision is governed by that credential snapshot.
#[allow(dead_code, reason = "shared integration test fixture included across test binaries")]
pub(crate) async fn open_with_authority(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    start: Start<'_>,
    authority: (Uuid, &[&str]),
) -> Execution {
    let (status, opened, execution) =
        open_call(pool, internal, token, start, Some(authority)).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    execution.expect("a successful journal opening carries its identity")
}

/// Start the same pinned tree and report the opening status, so a permission
/// refusal at admission can be asserted directly.
#[allow(
    dead_code,
    reason = "the shared process fixture is included by unrelated integration binaries"
)]
pub(crate) async fn open_status(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    start: Start<'_>,
) -> StatusCode {
    open_call(pool, internal, token, start, None).await.0
}

async fn open_call(
    pool: &PgPool,
    internal: &Router,
    token: &str,
    start: Start<'_>,
    authority: Option<(Uuid, &[&str])>,
) -> (StatusCode, Value, Option<Execution>) {
    let Start { actor, action, inputs, dry_run } = start;
    let temporal = format!("process-{}", Uuid::new_v4());
    let pin = access_pin(action);
    let name = format!("access-process-fixture-{}", Uuid::new_v4());
    // A pinned tree authority check parses the snapshot graph: a body with only
    // nodes is not a graph and yields 422 before the journal opens.
    let body = json!({
        "nodes":[{"id":"access","type":"action","action":action,"inputs":inputs}],
        "edges":[],
        "start":"access"
    });
    let manifest = json!({"state":"pinned","actions":[pin],
        "launch_form":{"type":"object","properties":{},"additionalProperties":false},
        "launch_form_origin":{"kind":"inline"},"late_forms":{},"late_form_origins":{},"subflows":{}});
    let template: Uuid = sqlx::query_scalar("insert into template(name,body,revision,published,execution_manifest) values($1,$2,1,true,$3) returning id")
        .bind(&name).bind(&body).bind(&manifest).fetch_one(pool).await.unwrap();
    let authority_token = authority.as_ref().map(|(token, _)| *token);
    let ceiling: Option<Vec<String>> = authority
        .as_ref()
        .map(|(_, ceiling)| ceiling.iter().map(|name| (*name).to_owned()).collect());
    let request: Uuid = sqlx::query_scalar("insert into template_run_request(template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,dry_run,authority_token_id,authority_permission_ceiling) values($1,$2,1,$3,$4,$5,'started',$6,$7,$8,$9) returning id")
        .bind(template).bind(&name).bind(actor).bind(body)
        .bind(manifest).bind(&temporal).bind(dry_run)
        .bind(authority_token).bind(ceiling)
        .fetch_one(pool).await.unwrap();
    let workflow =
        if dry_run { format!("dry-run/{temporal}") } else { format!("template-run-{request}") };
    let run: Uuid = sqlx::query_scalar("insert into run(temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,is_dry_run,template_name,template_revision) values($1,$2,'urm.run-template','running',now(),$3,$4,$5,1) returning id")
        .bind(workflow).bind(&temporal).bind(request).bind(dry_run).bind(&name).fetch_one(pool).await.unwrap();
    let (status, opened) = common::request_with_bearer_and_body(
        internal,
        "POST",
        &format!("/internal/runs/{temporal}/journal/open"),
        Some(token),
        json!({"node_id":"access","phase":"execution","name":"Access","attempt":1,
            "max_attempts":3,"started_at":"2026-10-08T00:00:00Z"}),
    )
    .await;
    let execution = opened["step_id"].as_str().map(|step| Execution {
        temporal,
        run,
        step: step.parse().unwrap(),
        pin,
        inputs,
    });
    (status, opened, execution)
}
