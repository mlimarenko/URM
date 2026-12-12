//! Path/type binding refusals are atomic at every authoring boundary and frozen at intake.
use axum::{Router, http::StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _};

mod common;

fn object(property: Value) -> Value {
    let mut schema = json!({"type":"object","properties":{},"required":["value"]});
    schema["properties"]["value"] = property;
    schema
}

fn body(producer: &str, consumer: &str, text: &str) -> Value {
    json!({"schema_version":1,"start":"producer","launch_form":common::empty_launch_form(),
        "nodes":[{"id":"producer","type":"action","action":producer},
            {"id":"consumer","type":"action","action":consumer,"inputs":{"value":text}}],
        "edges":[{"from":"producer","to":"consumer"}]})
}

async fn seed(pool: &PgPool, name: &str, inputs: &Value, outputs: &Value) {
    common::register_action(pool, "bindings-intake", name, inputs.clone()).await;
    sqlx::query("update plugin_manifest set outputs_schema=$1::jsonb where name=$2")
        .bind(outputs.to_string())
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
}

async fn create(router: &Router, cookie: &str, name: &str, body: &Value) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({"name":name,"body":body})),
    )
    .await
}

fn refused(status: StatusCode, response: &Value, path: &str) {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    let violations = response["violations"].as_array().unwrap();
    assert!(
        violations.iter().any(|v| v["code"] == "steps_reference" && v["path"] == path),
        "{response}"
    );
    assert_eq!(response["message"], violations[0]["message"]);
}

#[tokio::test]
async fn type_refusals_are_structured_and_atomic_on_create_update_publish() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let producer = format!("bindings.producer.{suffix}");
    let consumer = format!("bindings.consumer.{suffix}");
    seed(&pool, &producer, &json!({"type":"object"}), &object(json!({"type":"string"}))).await;
    seed(&pool, &consumer, &object(json!({"type":"integer"})), &json!({"type":"object"})).await;
    let invalid = body(&producer, &consumer, "{{ steps.producer.output.value }}");
    let bad_name = format!("bindings-bad-{suffix}");
    let (status, response) = create(&router, &cookie, &bad_name, &invalid).await;
    refused(status, &response, "/nodes/1/inputs/value");
    let binding_refusal =
        response["message"].as_str().expect("the save gate names the violation").to_owned();
    let count: i64 = sqlx::query_scalar("select count(*) from template where name=$1")
        .bind(&bad_name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);

    let name = format!("bindings-write-{suffix}");
    let valid = common::minimal_graph();
    let (status, detail) = create(&router, &cookie, &name, &valid).await;
    assert_eq!(status, StatusCode::CREATED, "{detail}");
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"body":invalid,"expected_revision":detail["revision"]})),
    )
    .await;
    refused(status, &response, "/nodes/1/inputs/value");
    let unchanged: Value = sqlx::query_scalar("select body from template where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(unchanged, valid);
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let published = response;
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({"body":invalid,"expected_revision":published["revision"]})),
    )
    .await;
    refused(status, &response, "/nodes/1/inputs/value");
    let (status, unchanged) =
        common::request(&router, "GET", &format!("/api/templates/{name}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged, published, "a refused replacement must retain body, pins and revision");
    // Bypass the save gate to exercise publication's independent validation.
    sqlx::query("update template set body=$2,revision=revision+1,published=false,execution_manifest=null where name=$1")
        .bind(&name).bind(&invalid).execute(&pool).await.unwrap();
    let (status, refusal) = common::request_text(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":3})),
    )
    .await;
    // The structured catalogue gate already accepts this body: it checks step
    // references for availability, not for the frozen output type. Publication
    // revalidates the bindings while pinning
    // (`execution_manifest::freeze_for_publication` -> `graph::validate_subflow_bindings`)
    // and reports that backstop as a plain-text conflict carrying the first
    // violation's message, so the text is the save gate's own refusal.
    assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
    assert_eq!(refusal, binding_refusal, "publication repeats the binding refusal");
    let row = sqlx::query(
        "select revision,published,execution_manifest as manifest from template where name=$1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!row.get::<bool, _>("published"));
    assert_eq!(row.get::<i64, _>("revision"), 3);
    assert!(row.get::<Option<Value>, _>("manifest").is_none());
}

#[tokio::test]
async fn reordered_native_binding_and_source_guard_publish_and_use_frozen_output_schema() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let producer = format!("bindings.frozen.producer.{suffix}");
    let consumer = format!("bindings.frozen.consumer.{suffix}");
    seed(&pool, &producer, &json!({"type":"object"}), &object(json!({"type":"integer"}))).await;
    seed(&pool, &consumer, &object(json!({"type":"number"})), &json!({"type":"object"})).await;
    let mut graph = body(&producer, &consumer, "{{ steps['producer'].output['value'] }}");
    graph["nodes"].as_array_mut().unwrap().reverse();
    graph["edges"] = json!([{"from":"producer","to":"consumer","when":"steps.producer.output.value > 0"},{"from":"producer","to":null}]);
    let name = format!("bindings-frozen-{suffix}");
    let (status, response) = create(&router, &cookie, &name, &graph).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    seed(&pool, &producer, &json!({"type":"object"}), &object(json!({"type":"string"}))).await;
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({"variables":{},"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let row = sqlx::query("select body::text as body, execution_manifest::text as manifest from template_run_request where template_name=$1")
        .bind(&name).fetch_one(&pool).await.unwrap();
    let frozen_body: Value = serde_json::from_str(&row.get::<String, _>("body")).unwrap();
    let manifest: Value = serde_json::from_str(&row.get::<String, _>("manifest")).unwrap();
    assert_eq!(frozen_body, graph);
    let pinned =
        manifest["actions"].as_array().unwrap().iter().find(|pin| pin["name"] == producer).unwrap();
    assert_eq!(pinned["outputs_schema"], object(json!({"type":"integer"})));

    // An unsafe publication written out-of-band must still fail new intake.
    // The already queued request remains immutable; the failed start writes none.
    let mut unsafe_manifest = manifest.clone();
    let pin = unsafe_manifest["actions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pin| pin["name"] == producer)
        .unwrap();
    pin["outputs_schema"] = object(json!({"type":"string"}));
    sqlx::query("update template set execution_manifest=$2,revision=revision+1 where name=$1")
        .bind(&name)
        .bind(&unsafe_manifest)
        .execute(&pool)
        .await
        .unwrap();
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({"variables":{},"expected_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1, "refused intake cannot queue a request");
    let queued: String = sqlx::query_scalar(
        "select execution_manifest::text from template_run_request where template_name=$1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&queued).unwrap(), manifest);
}

#[tokio::test]
async fn frozen_late_form_binding_does_not_select_a_replaced_catalog_schema() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("bindings.form.consumer.{suffix}");
    seed(&pool, &action, &object(json!({"type":"number"})), &json!({"type":"object"})).await;
    let name = format!("bindings-form-{suffix}");
    let schema = common::inline_launch_form(
        json!({"value":{"type":"integer","title":"Count"}}),
        json!(["value"]),
    )["schema"]
        .clone();
    let (status, form) = common::request(
        &router,
        "POST",
        "/api/forms",
        Some(&cookie),
        Some(json!({"name":name,"schema":schema})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{form}");
    let form_path = format!("/api/forms/{name}");
    let (status, published_form) = common::request(
        &router,
        "POST",
        &format!("{form_path}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":form["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published_form}");
    let mut graph = body("unused", &action, "{{ steps.producer.output.value }}");
    graph["nodes"][0] =
        json!({"id":"producer","type":"form","form":{"kind":"catalog","name":name}});
    let (status, response) = create(&router, &cookie, &name, &graph).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let published_template = response;
    let later = common::inline_launch_form(
        json!({"value":{"type":"string","title":"Text"}}),
        json!(["value"]),
    )["schema"]
        .clone();
    let (status, edited_form) = common::request(
        &router,
        "PUT",
        &form_path,
        Some(&cookie),
        Some(json!({"schema":later,"expected_revision":published_form["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited_form}");
    let (status, replaced_form) = common::request(
        &router,
        "POST",
        &format!("{form_path}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":edited_form["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replaced_form}");
    assert_eq!(replaced_form["id"], form["id"]);
    assert_eq!(replaced_form["revision"], 4);
    assert_eq!(replaced_form["schema"], later);
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({"variables":{},"expected_revision":published_template["revision"]})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let frozen: String = sqlx::query_scalar(
        "select execution_manifest::text from template_run_request where template_name=$1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .unwrap();
    let manifest: Value = serde_json::from_str(&frozen).unwrap();
    assert_eq!(manifest["late_forms"]["producer"], schema);
    assert_eq!(manifest, published_template["execution_manifest"]);
    assert_eq!(
        manifest["late_form_origins"]["producer"],
        json!({"kind":"catalog","name":name,"revision":published_form["revision"]})
    );
}

#[tokio::test]
async fn path_availability_failure_policies_and_pointer_escaping_are_checked_at_save() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("bindings.phase.{suffix}");
    seed(&pool, &action, &object(json!({"type":"string"})), &object(json!({"type":"string"})))
        .await;
    for policy in ["continue", "pause"] {
        let mut graph = body(&action, &action, "{{ steps.producer.output.value }}");
        graph["nodes"][0]["on_fail"] = json!(policy);
        let (status, response) =
            create(&router, &cookie, &format!("bindings-{policy}-{suffix}"), &graph).await;
        refused(status, &response, "/nodes/1/inputs/value");
    }
    let mut graph = body(&action, &action, "{{ steps.consumer.output.value }}");
    let (status, response) =
        create(&router, &cookie, &format!("bindings-self-{suffix}"), &graph).await;
    refused(status, &response, "/nodes/1/inputs/value");
    graph["nodes"][1]["inputs"] = json!({"nested/~":{"value":"{{ steps.unknown.output.value }}"}});
    let (status, response) =
        create(&router, &cookie, &format!("bindings-pointer-{suffix}"), &graph).await;
    refused(status, &response, "/nodes/1/inputs/nested~1~0/value");
}
