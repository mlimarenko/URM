//! URM-159 launch-form contract on the public wire.
//!
//! `GET /api/templates/{name}/run-form` returns the publication-time frozen
//! schema itself — `{state, revision, schema}` and no `fields`. A new
//! publication requires an explicit `launch_form` root object; a graph that
//! references a form name absent from that schema, or flows a secret through
//! anything but a direct `{{ form.name }}` in a secret action input, is
//! refused at publication. Draft definitions cannot launch.

use axum::http::StatusCode;
use serde_json::{Value, json};

mod common;

#[test]
fn exported_form_value_maps_are_typed_and_bounded() {
    let document = serde_json::to_value(urm_api::openapi()).expect("OpenAPI serializes");
    let map = json!({"type":"object","additionalProperties":{"anyOf":[
        {"type":"string"},{"type":"boolean"},{"type":"number"},
        {"type":"array","items":{"type":"string"},"uniqueItems":true,"maxItems":100}
    ]}});
    for (component, field) in [
        ("TemplateRunInput", "variables"),
        ("StartRunInput", "variables"),
        ("CreateTemplateScheduleInput", "variables"),
        ("TemplateSchedule", "variables"),
        ("SubmitInput", "values"),
    ] {
        assert_eq!(
            document["components"]["schemas"][component]["properties"][field], map,
            "{component}.{field} must expose the canonical form value map, not freeform JSON"
        );
    }
    assert_eq!(
        document["components"]["schemas"]["FormWait"]["properties"]["values"],
        json!({"anyOf":[map,{"type":"null"}]}),
        "an unanswered late form is nullable, but submitted field values are not"
    );
}

#[tokio::test]
async fn preflight_reports_an_existing_login_before_a_run_exists() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let source_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into source (name, kind, config) values ($1, 'directory.ldap', '{}'::jsonb) returning id",
    )
    .bind(format!("urm192-source-{suffix}"))
    .fetch_one(&pool)
    .await
    .expect("source insert");
    sqlx::query(
        "insert into account (source_id, external_id, attributes) values ($1, $2, $3::jsonb)",
    )
    .bind(source_id)
    .bind("cn=taken,dc=example")
    .bind(json!({"login": "taken-login"}))
    .execute(&pool)
    .await
    .expect("account insert");

    let mail_source_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into source (name, kind, config) values ($1, 'mail.exchange', '{}'::jsonb) returning id",
    )
    .bind(format!("urm193-mail-source-{suffix}"))
    .fetch_one(&pool)
    .await
    .expect("mail source insert");
    sqlx::query(
        "insert into mailbox (source_id, external_id, address, enabled) values ($1, $2, $3, true)",
    )
    .bind(mail_source_id)
    .bind("mbx-taken")
    .bind("taken@example.org")
    .execute(&pool)
    .await
    .expect("mailbox insert");

    let action = format!("urm192.preflight.{suffix}");
    common::register_action(
        &pool,
        "urm192-preflight-fixture",
        &action,
        json!({"type":"object","properties":{"login":{"type":"string"}}}),
    )
    .await;
    let name = format!("urm192-preflight-{suffix}");
    let launch_form = common::inline_launch_form(
        json!({
            "login": {"type": "string", "title": "Login"},
            "mail": {"type": "string", "title": "Mail"}
        }),
        json!(["login", "mail"]),
    );
    let mut body = graph(&action, &json!({"login": "{{ form.login }}"}), launch_form);
    body["launch_checks"] = json!([
        {"id": "login_taken", "field": "login", "kind": "account_login"},
        {"id": "mail_taken", "field": "mail", "kind": "account_mail"}
    ]);
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables": {"login": "taken-login", "mail": "free@example.org"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["valid"], false);
    assert_eq!(response["issues"][0]["field"], "login");

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables": {"login": "free-login", "mail": "taken@example.org"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["valid"], false);
    assert_eq!(response["issues"][0]["field"], "mail");

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables": {"login": "free-login", "mail": "free@example.org"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["valid"], true);
}

#[tokio::test]
async fn conditional_required_launch_field_is_enforced_at_preflight() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("urm-required-if.{suffix}");
    common::register_action(
        &pool,
        "urm-required-if-fixture",
        &action,
        json!({"type":"object","properties":{}}),
    )
    .await;
    let name = format!("urm-required-if-{suffix}");
    let launch_form = common::inline_launch_form(
        json!({
            "notify_email": {"type": "string", "title": "Email", "default": ""},
            "notify_source": {
                "type": "string",
                "title": "Source",
                "x-urm-required-if": {
                    "field": "notify_email", "operator": "!=", "literal": ""
                }
            }
        }),
        json!(["notify_source"]),
    );
    let (status, response) =
        publish(&router, &cookie, &name, graph(&action, &json!({}), launch_form)).await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["valid"], true);

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "variables": {"notify_email": "ops@example.org"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");

    let source_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into source (name, kind, config) values ($1, 'notify.smtp', '{}'::jsonb) returning id",
    ).bind(format!("notify-{suffix}")).fetch_one(&pool).await.unwrap();
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/preflight"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,
            "variables": {"notify_email": "ops@example.org", "notify_source": source_id}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["valid"], true);
}

#[tokio::test]
async fn launch_form_source_kind_refuses_a_source_of_another_kind() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("urm190.source.{suffix}");
    common::register_action(
        &pool,
        "urm190-source-fixture",
        &action,
        json!({"type":"object","properties":{"source":{"type":"string"}}}),
    )
    .await;
    let name = format!("urm190-source-kind-{suffix}");
    let launch_form = common::inline_launch_form(
        json!({
            "mail_source": {
                "type": "string",
                "title": "Mail source",
                "x-urm-source-kind": "mail.*"
            }
        }),
        json!(["mail_source"]),
    );
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({"source":"{{ form.mail_source }}"}), launch_form),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let directory = format!("urm190-directory-{suffix}");
    let mail = format!("urm190-mail-{suffix}");
    for (source, kind) in [(&directory, "directory.ldap"), (&mail, "mail.stalwart")] {
        let (status, response) = common::request(
            &router,
            "POST",
            "/api/sources",
            Some(&cookie),
            Some(json!({ "name": source, "kind": kind })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{response}");
    }
    let directory_id: sqlx::types::Uuid =
        sqlx::query_scalar("select id from source where name = $1")
            .bind(&directory)
            .fetch_one(&pool)
            .await
            .unwrap();
    let mail_id: sqlx::types::Uuid = sqlx::query_scalar("select id from source where name = $1")
        .bind(&mail)
        .fetch_one(&pool)
        .await
        .unwrap();
    let directory_id = directory_id.to_string();
    let mail_id = mail_id.to_string();
    let missing_id = sqlx::types::Uuid::new_v4().to_string();

    for (value, expected) in [
        (directory_id.as_str(), "expected 'mail.*'"),
        (missing_id.as_str(), "not configured"),
        (mail.as_str(), "source UUID"),
    ] {
        let (status, response) = common::request_text(
            &router,
            "POST",
            &format!("/api/templates/{name}/run"),
            Some(&cookie),
            Some(json!({ "expected_revision": 2,  "variables": { "mail_source": value } })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
        assert!(response.contains(expected), "{value}: {response}");
    }

    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "mail_source": mail_id } })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let stored: Value =
        sqlx::query_scalar("select variables from template_run_request where id = $1::uuid")
            .bind(response["id"].as_str().expect("accepted request ID"))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, json!({"mail_source": mail_id}));
}

#[tokio::test]
async fn string_lists_and_annotations_cross_every_launch_boundary_unchanged() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("urm168.lists.{suffix}");
    common::register_action(
        &pool,
        "urm168-list-fixture",
        &action,
        json!({"type":"object",
        "properties":{"groups":{"type":"array","items":{"type":"string"}}}}),
    )
    .await;
    let name = format!("urm168-lists-{suffix}");
    let mut launch_form = common::inline_launch_form(
        json!({
            "groups":{"type":"array","title":"Groups","uniqueItems":true,"maxItems":2,
                "items":{"type":"string","enum":["a","b"],"x-urm-enum-labels":["Alpha","Beta"]}},
            "enabled":{"type":"boolean","title":"Enabled"},
            "count":{"type":"integer","title":"Count"},
            "defaults":{"type":"array","title":"Default groups","uniqueItems":true,
                "items":{"type":"string"},"default":["default"]}
        }),
        json!(["groups", "enabled", "count"]),
    );
    launch_form["schema"]["x-urm-order"] = json!(["groups", "enabled", "count", "defaults"]);
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({"groups":"{{ form.groups }}"}), launch_form.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let metadata =
        common::get_ok(&router, &format!("/api/templates/{name}/run-form"), &cookie).await;
    assert_eq!(metadata["schema"], launch_form["schema"]);
    let expected = json!({"groups":["b","a"],"enabled":false,"count":0,"defaults":["default"]});
    for (path, accepted) in [
        (format!("/api/templates/{name}/run"), StatusCode::ACCEPTED),
        (format!("/api/templates/{name}/dry-run"), StatusCode::ACCEPTED),
        ("/api/runs".to_owned(), StatusCode::ACCEPTED),
        (format!("/api/templates/{name}/schedules"), StatusCode::CREATED),
    ] {
        for value in [
            json!(["a", "a"]),
            json!(["c"]),
            json!([false]),
            json!([null]),
            json!([["a"]]),
            json!([format!("{}synthetic-list-canary", "secret://")]),
        ] {
            let (status, body) = common::request_text(
                &router,
                "POST",
                &path,
                Some(&cookie),
                Some(json!({ "expected_revision": 2, "template":name,"every_seconds":3600,
                    "variables":{"groups":value,"enabled":false,"count":0}})),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert!(!body.contains("synthetic-list-canary"));
        }
        let (status, response) = common::request(
            &router,
            "POST",
            &path,
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "template":name,"every_seconds":3600,
                "variables":{"groups":["b","a"],"enabled":false,"count":0}})),
        )
        .await;
        assert_eq!(status, accepted, "{path}: {response}");
        if path.ends_with("/schedules") {
            assert_eq!(response["variables"], expected);
        }
    }
    let stored: Vec<String> = sqlx::query_scalar(
        "select variables::text from template_run_request where template_name=$1",
    )
    .bind(&name)
    .fetch_all(&pool)
    .await
    .expect("queued list values");
    assert_eq!(stored.len(), 3);
    assert!(
        stored
            .iter()
            .all(|values| serde_json::from_str::<Value>(values).expect("stored JSON") == expected)
    );
}

async fn assert_invalid_launch_revisions(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    paths: &[(String, StatusCode)],
) {
    for (invalid, expected_status) in [
        (None, StatusCode::UNPROCESSABLE_ENTITY),
        (Some(json!(0)), StatusCode::BAD_REQUEST),
        (Some(json!(-1)), StatusCode::BAD_REQUEST),
        (Some(json!(1.5)), StatusCode::UNPROCESSABLE_ENTITY),
        (Some(json!("4")), StatusCode::UNPROCESSABLE_ENTITY),
        (Some(json!(9_223_372_036_854_775_808_u64)), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        for (path, _) in paths {
            let mut input = json!({"template":name,"every_seconds":3600,"variables":{}});
            if let Some(revision) = invalid.as_ref() {
                input["expected_revision"] = revision.clone();
            }
            let (status, _) =
                common::request(router, "POST", path, Some(cookie), Some(input)).await;
            assert_eq!(status, expected_status, "{path} must require a positive i64 revision");
        }
    }
}

async fn assert_current_launch_revision(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    paths: &[(String, StatusCode)],
) {
    for (path, expected_status) in paths {
        let input = json!({ "template": name, "every_seconds": 3600, "variables": {}, "expected_revision":4 });
        let (status, response) =
            common::request(router, "POST", path, Some(cookie), Some(input)).await;
        assert_eq!(status, *expected_status, "{path}: {response}");
        if path.ends_with("/dry-run") {
            assert_eq!(response["run"]["template_revision"], 4, "{response}");
        } else if !path.ends_with("/schedules") && !path.ends_with("/preflight") {
            assert_eq!(response["template_revision"], 4, "{response}");
        }
    }
}

/// Publishing a different graph with the same form still invalidates a
/// caller's selected process revision at every public creation boundary.
#[tokio::test]
async fn expected_revision_checks_current_publication_before_any_persistence() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let field = format!("credential{}", suffix.replace('-', ""));
    let action = format!("urm159.version.{suffix}");
    common::register_action(
        &pool,
        "urm159-version-fixture",
        &action,
        json!({ "type": "object", "properties": {
            "credential": { "type": "string", "writeOnly": true }
        } }),
    )
    .await;
    let name = format!("urm159-version-{suffix}");
    let launch_form = common::inline_launch_form(
        json!({ (field.clone()): { "type": "string", "title": "Credential", "writeOnly": true } }),
        json!([]),
    );
    let mut body = graph(
        &action,
        &json!({ "credential": format!("{{{{ form.{field} }}}}") }),
        launch_form.clone(),
    );
    let (status, response) = publish(&router, &cookie, &name, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let before = common::get_ok(&router, &format!("/api/templates/{name}/run-form"), &cookie).await;
    assert_eq!(before["revision"], 2);
    let paths = [
        (format!("/api/templates/{name}/preflight"), StatusCode::OK),
        (format!("/api/templates/{name}/run"), StatusCode::ACCEPTED),
        (format!("/api/templates/{name}/dry-run"), StatusCode::ACCEPTED),
        ("/api/runs".to_owned(), StatusCode::ACCEPTED),
        (format!("/api/templates/{name}/schedules"), StatusCode::CREATED),
    ];

    body["nodes"][0]["id"] = json!("apply-renamed");
    body["start"] = json!("apply-renamed");
    body["edges"][0]["from"] = json!("apply-renamed");
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/templates/{name}"),
        Some(&cookie),
        Some(json!({ "body": body, "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    for revision in [2, 3] {
        for (path, _) in &paths {
            let (status, response) = common::request(
                &router,
                "POST",
                path,
                Some(&cookie),
                Some(json!({"template":name,"every_seconds":3600,"expected_revision":revision,
                    "variables":{(field.clone()):"synthetic-draft-canary"}})),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "draft at {path}: {response}");
        }
    }
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision": 3})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let after = common::get_ok(&router, &format!("/api/templates/{name}/run-form"), &cookie).await;
    assert_eq!(after["revision"], 4);
    assert_eq!(before["schema"], after["schema"], "only the graph changed");
    assert_eq!(after["schema"], launch_form["schema"]);

    for (path, _) in &paths {
        let (status, response) = common::request(
            &router,
            "POST",
            path,
            Some(&cookie),
            Some(json!({ "expected_revision": 2, "template": name, "every_seconds": 3600,
                "variables": { (field.clone()): "synthetic-version-canary" } })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "stale publication at {path}: {response}");
        let counts: (i64, i64, i64, i64) = sqlx::query_as(
            "select (select count(*) from template_run_request where template_name = $1), \
                    (select count(*) from run where template_name = $1), \
                    (select count(*) from template_schedule s join template t on t.id = s.template_id where t.name = $1), \
                    (select count(*) from secret where right(name, length($2)) = $2)",
        ).bind(&name).bind(&field).fetch_one(&pool).await.expect("boundary persistence counts");
        assert_eq!(counts, (0, 0, 0, 0), "{path} persists nothing on mismatch");
    }
    // Missing and nonpositive revisions are invalid at every launch boundary.
    assert_invalid_launch_revisions(&router, &cookie, &name, &paths).await;
    // Omission of the optional secret is still supported with the current token.
    assert_current_launch_revision(&router, &cookie, &name, &paths).await;
}

/// Adds the publication-owned inline launch form to a graph body. URM-159
/// never infers the form from action schemas, so every publication fixture
/// states it explicitly.
fn graph(action: &str, inputs: &Value, launch_form: Value) -> Value {
    let mut body = json!({
        "schema_version": 1,
        "start": "apply",
        "nodes": [
            { "id": "apply", "type": "action", "action": action, "inputs": inputs },
        ],
        "edges": [{ "from": "apply", "to": null }],
    });
    body["launch_form"] = launch_form;
    body
}

#[tokio::test]
async fn unpublished_retained_manifest_cannot_launch_schedule_or_bypass_republication() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("retained.action.{suffix}");
    let name = format!("retained-template-{suffix}");
    common::register_action(
        &pool,
        "retained-manifest-fixture",
        &action,
        json!({"type":"object","properties":{}}),
    )
    .await;
    let body = graph(&action, &json!({}), common::empty_launch_form());
    let (status, response) = publish(&router, &cookie, &name, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let manifest: Value =
        sqlx::query_scalar("select execution_manifest from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("update template set published=false,revision=revision+1 where name=$1")
        .bind(&name)
        .execute(&pool)
        .await
        .unwrap();
    for path in [
        format!("/api/templates/{name}/run"),
        format!("/api/templates/{name}/preflight"),
        format!("/api/templates/{name}/dry-run"),
        format!("/api/templates/{name}/schedules"),
    ] {
        let (status, response) = common::request(
            &router,
            "POST",
            &path,
            Some(&cookie),
            Some(json!({"expected_revision":3,"every_seconds":3600,"variables":{}})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {response}");
    }
    sqlx::query("delete from plugin_manifest where package=$1 and kind='action' and name=$2")
        .bind("retained-manifest-fixture")
        .bind(&action)
        .execute(&pool)
        .await
        .unwrap();
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(&cookie),
        Some(json!({"expected_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
    assert!(
        response["violations"].as_array().unwrap().iter().any(|v| v["code"] == "unknown_action"),
        "{response}"
    );
    let row: (bool, i64, Value, Value) = sqlx::query_as(
        "select published,revision,body,execution_manifest from template where name=$1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, (false, 3, body, manifest));
    let counts: (i64, i64) = sqlx::query_as("select (select count(*) from template_run_request where template_name=$1),(select count(*) from template_schedule s join template t on t.id=s.template_id where t.name=$1)")
        .bind(&name).fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (0, 0));
}

async fn seed_registry_inputs(pool: &sqlx::PgPool, suffix: &str) -> (Vec<String>, Vec<String>) {
    let source =
        common::insert_source_with_config(pool, &format!("registry-{suffix}"), json!({})).await;
    let mut accounts = Vec::new();
    let mut groups = Vec::new();
    for n in 0..2 {
        let account: sqlx::types::Uuid = sqlx::query_scalar("insert into account(source_id,external_id,absent_since) values($1,$2,now()) returning id")
            .bind(source).bind(format!("account-{n}")).fetch_one(pool).await.unwrap();
        let group: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into directory_group(source_id,external_id) values($1,$2) returning id",
        )
        .bind(source)
        .bind(format!("group-{n}"))
        .fetch_one(pool)
        .await
        .unwrap();
        accounts.push(account.to_string());
        groups.push(group.to_string());
    }
    (accounts, groups)
}

async fn registry_readers(
    router: &axum::Router,
    pool: &sqlx::PgPool,
    suffix: &str,
) -> (String, String) {
    let role = format!("registry-reader-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&role).execute(pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name in ('runs.start','people.read')")
        .bind(&role).execute(pool).await.unwrap();
    let reader = common::authenticated_cookie(router, pool, &role).await;
    let group_role = format!("registry-group-reader-{suffix}");
    sqlx::query("insert into role(name) values($1)").bind(&group_role).execute(pool).await.unwrap();
    sqlx::query("insert into role_permission(role_id,permission_id) select r.id,p.id from role r cross join permission p where r.name=$1 and p.name in ('runs.start','access.manage')")
        .bind(&group_role).execute(pool).await.unwrap();
    let group_reader = common::authenticated_cookie(router, pool, &group_role).await;
    (reader, group_reader)
}

async fn assert_invalid_registry_inputs(
    router: &axum::Router,
    admin: &str,
    path: &str,
    wrong: &[String],
) {
    for values in [
        json!({"one":"bad","external_id":"cn=staff"}),
        json!({"one":42,"external_id":"cn=staff"}),
        json!({"one":sqlx::types::Uuid::new_v4().to_string(),"external_id":"cn=staff"}),
        json!({"one":wrong[0],"external_id":"cn=staff"}),
        json!({"many":[wrong[0]],"external_id":"cn=staff"}),
    ] {
        let (status, _) = common::request(
            router,
            "POST",
            path,
            Some(admin),
            Some(json!({"expected_revision":2,"variables":values})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn account_and_group_registry_inputs_use_their_own_permissions_and_tables() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let (accounts, groups) = seed_registry_inputs(&pool, &suffix).await;
    let action = format!("registry.form.{suffix}");
    common::register_action(
        &pool,
        "registry-form",
        &action,
        json!({"type":"object","properties":{}}),
    )
    .await;
    let (reader, group_reader) = registry_readers(&router, &pool, &suffix).await;
    for (kind, ids, wrong) in [("account", &accounts, &groups), ("group", &groups, &accounts)] {
        let name = format!("registry-{kind}-{suffix}");
        let format = format!("urm-{kind}-id");
        let form = common::inline_launch_form(
            json!({
                "one":{"type":"string","title":"One","format":format,"default":ids[0]},
                "many":{"type":"array","title":"Many","uniqueItems":true,"items":{"type":"string","format":format},"default":[ids[1]]},
                "external_id":{"type":"string","title":"External"}
            }),
            json!(["one", "many", "external_id"]),
        );
        let (status, response) =
            publish(&router, &admin, &name, graph(&action, &json!({}), form)).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let metadata =
            common::get_ok(&router, &format!("/api/templates/{name}/run-form"), &admin).await;
        assert_eq!(metadata["schema"]["properties"]["one"]["format"], format);
        assert_eq!(metadata["schema"]["properties"]["many"]["items"]["format"], format);
        let path = format!("/api/templates/{name}/run");
        assert_invalid_registry_inputs(&router, &admin, &path, wrong).await;
        let good = json!({"external_id":"cn=staff"});
        let (status, _) = common::request(
            &router,
            "POST",
            &path,
            Some(&reader),
            Some(json!({"expected_revision":2,"variables":good})),
        )
        .await;
        assert_eq!(
            status,
            if kind == "account" { StatusCode::ACCEPTED } else { StatusCode::FORBIDDEN }
        );
        let (status, _) = common::request(
            &router,
            "POST",
            &path,
            Some(&group_reader),
            Some(json!({"expected_revision":2,"variables":good})),
        )
        .await;
        assert_eq!(
            status,
            if kind == "group" { StatusCode::ACCEPTED } else { StatusCode::FORBIDDEN }
        );
        for values in [good, json!({"one":ids[1],"many":[ids[0]],"external_id":"cn=staff"})] {
            let (status, response) = common::request(
                &router,
                "POST",
                &path,
                Some(&admin),
                Some(json!({"expected_revision":2,"variables":values})),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{response}");
            let stored: (Value, Value) = sqlx::query_as(
                "select variables,execution_manifest from template_run_request where id=$1::uuid",
            )
            .bind(response["id"].as_str().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                stored.0["one"],
                values.get("one").cloned().unwrap_or_else(|| json!(ids[0]))
            );
            assert_eq!(
                stored.0["many"],
                values.get("many").cloned().unwrap_or_else(|| json!([ids[1]]))
            );
            assert_eq!(stored.0["external_id"], "cn=staff");
            assert_eq!(stored.1["launch_form"], metadata["schema"]);
        }
    }
}

#[tokio::test]
async fn invalid_person_defaults_cannot_be_published() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm249.defaults.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm249-defaults",
        &action,
        json!({"type":"object","properties":{}}),
    )
    .await;
    for field in [
        json!({"type":"string","title":"Person","format":"urm-person-id","default":"not-a-uuid"}),
        json!({"type":"array","title":"People","uniqueItems":true,"items":{"type":"string","format":"urm-person-id"},"default":["not-a-uuid"]}),
    ] {
        let name = format!("urm249-invalid-default-{}", common::unique_suffix());
        let body = graph(
            &action,
            &json!({}),
            common::inline_launch_form(json!({"subject":field}), json!([])),
        );
        let (status, rejected) = common::request(
            &router,
            "POST",
            "/api/templates",
            Some(&cookie),
            Some(json!({"name":name,"body":body})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
        let violations = rejected["violations"].as_array().expect("graph violations");
        assert_eq!(violations.len(), 1, "{rejected}");
        assert_eq!(violations[0]["code"], "launch_form");
        assert_eq!(violations[0]["path"], "/launch_form");
        assert_eq!(
            violations[0]["message"],
            "/properties/subject/default: `default` must match the property's type, format, enum and bounds"
        );
        // A corrupted or imported draft must still fail at the publication boundary.
        sqlx::query("insert into template(name,body,revision,published) values($1,$2,1,false)")
            .bind(&name)
            .bind(&body)
            .execute(&pool)
            .await
            .unwrap();
        let (status, rejected) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{name}/publish"),
            Some(&cookie),
            Some(json!({"expected_revision":1})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
        let violations = rejected["violations"].as_array().expect("graph violations");
        assert_eq!(violations.len(), 1, "{rejected}");
        assert_eq!(violations[0]["code"], "launch_form");
        assert_eq!(violations[0]["path"], "/launch_form");
        assert_eq!(
            violations[0]["message"],
            "/properties/subject/default: `default` must match the property's type, format, enum and bounds"
        );
        let published: bool = sqlx::query_scalar("select published from template where name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!published);
    }
}

async fn seed_person_inputs(pool: &sqlx::PgPool, suffix: &str) -> Vec<String> {
    let source =
        common::insert_source_with_config(pool, &format!("urm249-{suffix}"), json!({})).await;
    let mut ids = Vec::new();
    for name in ["first", "second"] {
        let id: sqlx::types::Uuid = sqlx::query_scalar(
            "insert into person (primary_source_id, display_name) values ($1, $2) returning id",
        )
        .bind(source)
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap();
        ids.push(id.to_string());
    }
    ids
}

#[tokio::test]
async fn person_inputs_are_checked_at_launch_without_trusting_the_client() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let ids = seed_person_inputs(&pool, &suffix).await;
    let missing = sqlx::types::Uuid::new_v4().to_string();
    let action = format!("urm249.person.{suffix}");
    common::register_action(
        &pool,
        "urm249-person",
        &action,
        json!({"type":"object","properties":{}}),
    )
    .await;
    let name = format!("urm249-person-{suffix}");
    let form = common::inline_launch_form(
        json!({
            "person": {"type":"string","title":"Person","format":"urm-person-id", "default":ids[0]},
            "other": {"type":"string","title":"Other","format":"urm-person-id"},
            "people": {"type":"array","title":"People","uniqueItems":true,"items":{"type":"string","format":"urm-person-id"}}
        }),
        json!(["person", "other", "people"]),
    );
    let (status, response) =
        publish(&router, &admin, &name, graph(&action, &json!({}), form)).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let metadata =
        common::get_ok(&router, &format!("/api/templates/{name}/run-form"), &admin).await;
    assert_eq!(metadata["schema"]["properties"]["person"]["format"], "urm-person-id");
    assert_eq!(metadata["schema"]["properties"]["people"]["items"]["format"], "urm-person-id");

    let role = format!("urm249-starter-{suffix}");
    sqlx::query("insert into role (name) values ($1)").bind(&role).execute(&pool).await.unwrap();
    sqlx::query("insert into role_permission (role_id, permission_id) select r.id, p.id from role r join permission p on p.name='runs.start' where r.name=$1")
        .bind(&role).execute(&pool).await.unwrap();
    let starter = common::authenticated_cookie(&router, &pool, &role).await;
    let path = format!("/api/templates/{name}/run");
    let good = json!({"other":ids[1],"people":[ids[0],ids[1]]});
    let (status, _) = common::request(
        &router,
        "POST",
        &path,
        Some(&starter),
        Some(json!({"expected_revision":2,"variables":good})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for values in [
        json!({"person":ids[0],"people":[ids[0]]}),
        json!({"person":"not-a-uuid","other":ids[1],"people":[ids[0]]}),
        json!({"person":42,"other":ids[1],"people":[ids[0]]}),
        json!({"person":ids[0],"other":missing,"people":[ids[0]]}),
        json!({"person":ids[0],"other":ids[1],"people":[missing]}),
    ] {
        let (status, text) = common::request_text(
            &router,
            "POST",
            &path,
            Some(&admin),
            Some(json!({"expected_revision":2,"variables":values})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(!text.contains(&missing));
    }
    let count: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name=$1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    for values in [good, json!({"person":ids[1],"other":ids[0],"people":[ids[1]]})] {
        let (status, response) = common::request(
            &router,
            "POST",
            &path,
            Some(&admin),
            Some(json!({"expected_revision":2,"variables":values})),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{response}");
        let stored: (Value, Value) = sqlx::query_as(
            "select variables, execution_manifest from template_run_request where id=$1::uuid",
        )
        .bind(response["id"].as_str().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored.0["person"],
            values.get("person").cloned().unwrap_or_else(|| json!(ids[0]))
        );
        assert_eq!(stored.0["people"], values["people"]);
        assert_eq!(stored.1["launch_form"], metadata["schema"]);
    }
}

async fn publish(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, response) = common::request(
        router,
        "POST",
        "/api/templates",
        Some(cookie),
        Some(json!({ "name": name, "body": body })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/templates/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision": 1})),
    )
    .await;
    (status, response)
}

/// The publication-owned inline launch form for the fixture action: one secret
/// (`token`, `format: password`) and ordinary fields.
fn fixture_launch_form() -> Value {
    common::inline_launch_form(
        json!({
            "token": { "type": "string", "title": "Token", "format": "password" },
            "display_name": { "type": "string", "title": "Display name" },
            "optional_note": { "type": "string", "title": "Optional note" },
            "optional_private": { "type": "string", "title": "Optional private", "writeOnly": true },
        }),
        json!([]),
    )
}

#[tokio::test]
async fn run_form_returns_the_frozen_schema_without_fields() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.form.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({
            "type": "object",
            "properties": {
                "token": { "type": "string", "format": "password" },
                "display_name": { "type": "string" }
            }
        }),
    )
    .await;
    let name = format!("urm159-form-{}", common::unique_suffix());
    let launch_form = fixture_launch_form();
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(
            &action,
            &json!({
                "token": "{{ form.token }}",
                "display_name": "{{ form.display_name }}"
            }),
            launch_form.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, response) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["state"], "ready");
    assert_eq!(response["revision"], 2);
    assert_eq!(response["schema"], launch_form["schema"], "the frozen schema is served verbatim");
    assert!(
        response.get("fields").is_none(),
        "URM-159 removed the inferred `fields` list: {response}"
    );
}

#[tokio::test]
async fn a_secret_field_is_available_and_its_value_becomes_a_reference() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.secret.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({
            "type": "object",
            "properties": {
                "token": { "type": "string", "format": "password" },
                "display_name": { "type": "string" }
            }
        }),
    )
    .await;
    let name = format!("urm159-secret-{}", common::unique_suffix());
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(
            &action,
            &json!({
                "token": "{{ form.token }}",
                "display_name": "{{ form.display_name }}"
            }),
            fixture_launch_form(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": {
            "token": "synthetic-canary",
            "display_name": "ordinary"
        } })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().expect("run request id");
    let stored: String =
        sqlx::query_scalar("select variables::text from template_run_request where id = $1::uuid")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("stored request variables");
    assert!(!stored.contains("synthetic-canary"), "{stored}");
    let stored: Value = serde_json::from_str(&stored).expect("stored variables are JSON");
    assert_eq!(stored["display_name"], "ordinary");
    assert!(stored["token"].as_str().is_some_and(|value| value.starts_with("secret://")));
}

#[tokio::test]
async fn checked_empty_is_ready_but_draft_and_missing_templates_cannot_launch() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let empty = format!("urm159-empty-{}", common::unique_suffix());
    let body = json!({
        "schema_version": 1,
        "start": "done",
        "nodes": [{ "id": "done", "type": "condition" }],
        "edges": [],
        "launch_form": common::empty_launch_form(),
    });
    let (status, response) = publish(&router, &cookie, &empty, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, response) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{empty}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["state"], "ready");
    assert_eq!(response["schema"]["properties"], json!({}));

    let draft = format!("urm159-draft-{}", common::unique_suffix());
    let (status, _) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({ "name": draft, "body": common::minimal_graph() })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{draft}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = common::request(
        &router,
        "GET",
        &format!("/api/templates/urm159-absent-{}/run-form", common::unique_suffix()),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn publication_without_an_explicit_launch_form_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("urm159-noform-{}", common::unique_suffix());
    // The shared fixture carries the empty form for new publications; strip it
    // to state the historical absence a pre-URM-159 publication has.
    let mut body = common::minimal_graph();
    body.as_object_mut().expect("a graph body is an object").remove("launch_form");
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "URM-159 requires an explicit launch_form: {response}"
    );
    let (status, response) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert!(response.get("fields").is_none(), "{response}");
    assert!(response.get("schema").is_none(), "{response}");
}

#[tokio::test]
async fn a_boolean_root_schema_is_not_a_valid_launch_form() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for schema in [json!(true), json!(false)] {
        let name = format!("urm159-boolschema-{}", common::unique_suffix());
        let body = json!({
            "schema_version": 1,
            "start": "done",
            "nodes": [{ "id": "done", "type": "condition" }],
            "edges": [],
            "launch_form": { "kind": "inline", "schema": schema },
        });
        let (status, response) = common::request(
            &router,
            "POST",
            "/api/templates",
            Some(&cookie),
            Some(json!({"name":name,"body":body})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "a non-object launch_form root is refused at save: {response}"
        );
    }
}

/// URM-159: a graph may only reference a form name declared by the frozen
/// schema. An undeclared `{{ form.x }}` is refused at publication, so the run
/// form never offers a name the schema cannot type.
#[tokio::test]
async fn a_form_reference_absent_from_the_frozen_schema_is_refused_at_publication() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.undeclared.{}", common::unique_suffix());
    common::register_action(&pool, "urm159-form-fixture", &action, json!({ "type": "object" }))
        .await;
    let name = format!("urm159-undeclared-{}", common::unique_suffix());
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({ "note": "{{ form.ghost }}" }), common::empty_launch_form()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an undeclared form reference must fail the publication: {response}"
    );
}

/// URM-159: an ordinary (non-secret) schema field flowing into a secret action
/// input is refused. Security never weakens: the secretness must be declared,
/// not inferred from the field name.
#[tokio::test]
async fn a_nonsecret_schema_field_flowing_to_a_secret_input_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.plainsecret.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "password": { "type": "string", "writeOnly": true } } }),
    )
    .await;
    let name = format!("urm159-plainsecret-{}", common::unique_suffix());
    let launch_form = common::inline_launch_form(
        json!({ "note": { "type": "string", "title": "Note" } }),
        json!([]),
    );
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({ "password": "{{ form.note }}" }), launch_form),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a non-secret declared field flowing to a secret input is refused: {response}"
    );
}

/// URM-159: a secret may only be a direct `{{ form.name }}` reference in a
/// secret action input. An expression or concatenation is refused.
#[tokio::test]
async fn a_secret_field_outside_a_direct_reference_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.direct.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "password": { "type": "string", "writeOnly": true } } }),
    )
    .await;
    for inputs in [
        json!({ "password": "prefix-{{ form.token }}" }),
        json!({ "password": "{{ form.token | upper }}" }),
    ] {
        let name = format!("urm159-direct-{}", common::unique_suffix());
        let launch_form = common::inline_launch_form(
            json!({ "token": { "type": "string", "title": "Token", "format": "password" } }),
            json!([]),
        );
        let (status, response) =
            publish(&router, &cookie, &name, graph(&action, &inputs, launch_form)).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "a secret must be a direct `{{{{ form.token }}}}` in a secret input: {response}"
        );
    }
}

/// URM-159: a secret flowing through a `set` alias and a non-secret input is
/// refused — only the direct form reference in a secret action input is
/// supported.
#[tokio::test]
async fn a_secret_flow_through_set_alias_is_refused() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.setsecret.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({
            "type": "object",
            "properties": {
                "address": { "type": "string" },
                "password": { "type": "string", "writeOnly": true }
            }
        }),
    )
    .await;
    let name = format!("urm159-setsecret-{}", common::unique_suffix());
    let launch_form = common::inline_launch_form(
        json!({
            "address": { "type": "string", "title": "Address" },
            "token": { "type": "string", "title": "Token", "format": "password" }
        }),
        json!([]),
    );
    let body = json!({
        "schema_version": 1,
        "start": "assign",
        "nodes": [
            { "id": "assign", "type": "set", "values": { "stored": "{{ form.token }}" } },
            {
                "id": "apply",
                "type": "action",
                "action": action,
                "inputs": { "address": "{{ form.address }}", "password": "{{ vars.stored }}" },
            },
        ],
        "edges": [
            { "from": "assign", "to": "apply" },
            { "from": "apply", "to": null },
        ],
        "launch_form": launch_form,
    });
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a secret traced through `set`/`vars` is unsupported and refused: {response}"
    );
}

#[tokio::test]
async fn run_form_is_guarded_and_ignores_non_form_namespaces() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    // A principal that may create schedules but may not start runs: the
    // schedule form loads the same run-form metadata, so `schedules.manage`
    // alone must be enough (any-of guard), while `urm-readonly` stays refused.
    let scheduler_role = format!("urm159-scheduler-{}", common::unique_suffix());
    sqlx::query("insert into role (name) values ($1) on conflict (name) do nothing")
        .bind(&scheduler_role)
        .execute(&pool)
        .await
        .expect("the scheduler role is inserted");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = 'schedules.manage' \
         where r.name = $1 on conflict do nothing",
    )
    .bind(&scheduler_role)
    .execute(&pool)
    .await
    .expect("`schedules.manage` is granted to the scheduler role");
    let scheduler = common::authenticated_cookie(&router, &pool, &scheduler_role).await;
    let name = format!("urm159-guard-{}", common::unique_suffix());
    let action = format!("urm159.guard.{}", common::unique_suffix());
    common::register_action(&pool, "urm159-form-fixture", &action, json!({ "type": "object" }))
        .await;
    let launch_form = common::inline_launch_form(
        json!({ "visible": { "type": "string", "title": "Visible" } }),
        json!([]),
    );
    let (status, response) = publish(
        &router,
        &admin,
        &name,
        graph(&action, &json!({ "note": "{{ form.visible }}" }), launch_form),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let path = format!("/api/templates/{name}/run-form");
    let (status, _) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = common::request(&router, "GET", &path, Some(&auditor), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a role with neither permission is refused");
    let (status, response) = common::request(&router, "GET", &path, Some(&scheduler), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "`schedules.manage` alone may read the run form: {response}"
    );
    assert_eq!(response["schema"]["properties"]["visible"]["type"], "string");
    let (status, response) = common::request(&router, "GET", &path, Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    // This fixture introduces a custom role solely to test the any-of guard.
    // Do not leave it in the shared test database for another migration test
    // or the next workspace run to mistake for a built-in role (URM-137).
    sqlx::query(
        "delete from group_role_mapping where role_id = (select id from role where name = $1)",
    )
    .bind(&scheduler_role)
    .execute(&pool)
    .await
    .expect("remove this fixture's group mapping");
    sqlx::query("delete from role where name = $1")
        .bind(&scheduler_role)
        .execute(&pool)
        .await
        .expect("remove this fixture's custom role");
}

/// URM-159: a `subflow` input is not covered by the form schema, so a graph
/// that references `form.*` there has no classification and must fail closed
/// at both publication and run start.
#[tokio::test]
async fn subflow_inputs_that_reference_the_form_fail_closed() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("urm159-subflow-{}", common::unique_suffix());
    let body = json!({
        "schema_version": 1,
        "start": "call",
        "nodes": [
            {
                "id": "call",
                "type": "subflow",
                "template": "child",
                "inputs": { "who": "{{ form.target }}" },
            },
        ],
        "edges": [{ "from": "call", "to": null }],
        "launch_form": common::inline_launch_form(
            json!({ "target": { "type": "string", "title": "Target" } }),
            json!([]),
        ),
    });
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a subflow input has no secret classification, so it must fail publication: {response}"
    );
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "target": "synthetic-canary" } })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an unpublished subflow form must fail the run closed: {response}"
    );
    let queued: i64 =
        sqlx::query_scalar("select count(*) from template_run_request where template_name = $1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("count this template's requests");
    assert_eq!(queued, 0, "no plaintext subflow input may ever be queued");
}

/// URM-159: a dotted form path (`form.account.login`) is not a declared flat
/// name and fails at publication; there is no run form to offer.
#[tokio::test]
async fn dotted_form_path_is_refused_at_publication() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("urm159-nested-{}", common::unique_suffix());
    let action = format!("urm159.nested.{}", common::unique_suffix());
    common::register_action(&pool, "urm159-form-fixture", &action, json!({ "type": "object" }))
        .await;
    let (status, response) = publish(
        &router,
        &admin,
        &name,
        graph(&action, &json!({ "note": "{{ form.account.login }}" }), common::empty_launch_form()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a dotted form path is not a declared flat field, so publication fails: {response}"
    );
    let (status, _) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&admin),
        Some(json!({ "expected_revision": 2,  "variables": { "account": "synthetic-canary" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// URM-159: the frozen launch form, not the live registry, governs a published
/// revision. Removing the action row must not reclassify or hide the form.
#[tokio::test]
async fn live_registry_removal_keeps_the_pinned_form() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.removed.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "credential": { "type": "string", "writeOnly": true } } }),
    )
    .await;
    let name = format!("urm159-removed-{}", common::unique_suffix());
    let launch_form = common::inline_launch_form(
        json!({ "credential": { "type": "string", "title": "Credential", "writeOnly": true } }),
        json!([]),
    );
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({ "credential": "{{ form.credential }}" }), launch_form.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    sqlx::query("delete from plugin_manifest where package = $1 and kind = 'action' and name = $2")
        .bind("urm159-form-fixture")
        .bind(&action)
        .execute(&pool)
        .await
        .expect("remove only this test's action");
    let (status, response) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the pinned schema, not the removed live row, governs the form: {response}"
    );
    assert_eq!(response["schema"], launch_form["schema"], "{response}");
}

/// URM-159: a live schema change under a published revision is irrelevant —
/// the frozen form is served, and a canary flows through a direct secret
/// reference.
#[tokio::test]
async fn a_changed_registry_does_not_reclassify_a_published_revision() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let suffix = common::unique_suffix();
    let action = format!("urm159.p1.{suffix}");
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "password": { "type": "string", "writeOnly": true } } }),
    )
    .await;

    let launch_form = common::inline_launch_form(
        json!({ "password": { "type": "string", "title": "Password", "writeOnly": true } }),
        json!([]),
    );
    let name = format!("urm159-p1-{suffix}");
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(&action, &json!({ "password": "{{ form.password }}" }), launch_form.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    // P2: the same action now has a non-secret schema.
    sqlx::query(
        "update plugin_manifest set inputs_schema = $1::jsonb where kind = 'action' and name = $2",
    )
    .bind(json!({"type": "object", "properties": {"password": {"type": "string"}}}).to_string())
    .bind(&action)
    .execute(&pool)
    .await
    .expect("registry P2 write");

    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["schema"], launch_form["schema"]);

    let canary = common::leak_canary("p1");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "password": canary } })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{response}");
    let stored: String = sqlx::query_scalar(
        "select variables::text from template_run_request where template_name = $1 \
         order by created_at desc limit 1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .expect("the request row");
    assert!(!stored.contains(&canary), "the plaintext secret must not be stored: {stored}");
    assert!(stored.contains("secret://"), "the frozen schema marks it secret: {stored}");
}

/// Creates and immediately publishes a form catalog entry, returning its slug.
async fn publish_catalog_form(router: &axum::Router, cookie: &str, schema: Value) -> String {
    let name = format!("urm159-catalog-{}", common::unique_suffix());
    let (status, response) = common::request(
        router,
        "POST",
        "/api/forms",
        Some(cookie),
        Some(json!({ "name": name, "schema": schema })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let (status, response) = common::request(
        router,
        "POST",
        &format!("/api/forms/{name}/publish"),
        Some(cookie),
        Some(json!({ "expected_revision": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    name
}

/// The canonical flat catalog schema with one typed ordinary field and one
/// declared secret.
fn catalog_schema() -> Value {
    json!({
        "type": "object",
        "title": "Catalog launch",
        "required": ["count"],
        "additionalProperties": false,
        "properties": {
            "count": { "type": "integer", "title": "Count" },
            "enabled": { "type": "boolean", "title": "Enabled" },
            "token": { "type": "string", "title": "Token", "format": "password" }
        }
    })
}

/// Publication resolves `{kind:"catalog",name}` once and freezes its schema.
#[tokio::test]
async fn a_catalog_launch_form_freezes_the_current_published_schema() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.catalog.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "token": { "type": "string", "writeOnly": true } } }),
    )
    .await;
    let slug = publish_catalog_form(&router, &cookie, catalog_schema()).await;
    let name = format!("urm159-catalog-run-{}", common::unique_suffix());
    let body = graph(
        &action,
        &json!({ "token": "{{ form.token }}" }),
        json!({ "kind": "catalog", "name": slug }),
    );
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["state"], "ready");
    assert_eq!(
        form["schema"],
        catalog_schema(),
        "the catalog schema is frozen as the run form: {form}"
    );

    // Editing the catalog form cannot reclassify an already published process.
    let mut later = catalog_schema();
    later["properties"]["token"] = json!({ "type": "string", "title": "Token" });
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/forms/{slug}"),
        Some(&cookie),
        Some(json!({ "schema": later.clone(), "expected_revision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, response) = common::request(
        &router,
        "POST",
        &format!("/api/forms/{slug}/publish"),
        Some(&cookie),
        Some(json!({ "expected_revision": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(
        form["schema"],
        catalog_schema(),
        "the frozen schema must not change with the current catalog form: {form}"
    );

    // The manifest embeds the direct resolved schema, never the catalog tag.
    let (status, detail) =
        common::request(&router, "GET", &format!("/api/templates/{name}"), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["execution_manifest"]["launch_form"],
        catalog_schema(),
        "the pinned manifest carries the resolved schema, not the catalog tag: {detail}"
    );
    assert_eq!(
        detail["execution_manifest"]["launch_form_origin"],
        json!({"kind":"catalog","name":slug,"revision":2}),
        "the process keeps the form's publication-time origin"
    );
    let reused = format!("urm159-catalog-reuse-{}", common::unique_suffix());
    let body = graph(&action, &json!({}), json!({"kind":"catalog","name":slug}));
    let (status, response) = publish(&router, &cookie, &reused, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{reused}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["schema"], later, "a new process resolves the current published form");
}

/// An unpublished or unknown catalog form is refused at publication.
#[tokio::test]
async fn catalog_launch_forms_require_a_current_published_form() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.catalogbad.{}", common::unique_suffix());
    common::register_action(&pool, "urm159-form-fixture", &action, json!({ "type": "object" }))
        .await;
    let slug = format!("urm159-catalog-draft-{}", common::unique_suffix());
    // Created but never published: the current form stays a draft.
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/forms",
        Some(&cookie),
        Some(json!({ "name": slug, "schema": catalog_schema() })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");

    for (label, catalog) in [
        ("unpublished", json!({ "kind": "catalog", "name": slug })),
        (
            "unknown-slug",
            json!({ "kind": "catalog", "name": format!("urm159-absent-{}", common::unique_suffix()) }),
        ),
    ] {
        let name = format!("urm159-catalogbad-{}", common::unique_suffix());
        let body = graph(&action, &json!({}), catalog);
        let (status, response) = publish(&router, &cookie, &name, body).await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "a {label} catalog form must refuse the publication: {response}"
        );
    }
}

/// Editing a current form does not change a process's frozen launch schema.
#[tokio::test]
async fn a_catalog_schema_edit_does_not_change_a_pinned_launch_form() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.catalogedit.{}", common::unique_suffix());
    common::register_action(&pool, "urm159-form-fixture", &action, json!({ "type": "object" }))
        .await;
    let slug = publish_catalog_form(&router, &cookie, catalog_schema()).await;
    let name = format!("urm159-catalogedit-{}", common::unique_suffix());
    let body = graph(&action, &json!({}), json!({ "kind": "catalog", "name": slug }));
    let (status, response) = publish(&router, &cookie, &name, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");

    // Replacing the catalog definition leaves the process's resolved schema intact.
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/forms/{slug}"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2, "schema": { "type": "object", "title": "Other", "required": [], "additionalProperties": false, "properties": {} } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    let (status, form) = common::request(
        &router,
        "GET",
        &format!("/api/templates/{name}/run-form"),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{form}");
    assert_eq!(form["schema"], catalog_schema(), "{form}");
}

/// URM-159 typed boundaries: a plaintext `false`/`0` must survive the run,
/// dry-run and schedule acceptance boundaries as their exact scalars, never be
/// coerced away or rejected.
#[tokio::test]
async fn typed_false_and_zero_survive_run_dryrun_and_schedule() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.typed.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "enabled": { "type": "boolean" }, "count": { "type": "integer" } } }),
    )
    .await;
    let launch_form = common::inline_launch_form(
        json!({
            "enabled": { "type": "boolean", "title": "Enabled" },
            "count": { "type": "integer", "title": "Count", "minimum": 0 }
        }),
        json!(["enabled", "count"]),
    );
    let name = format!("urm159-typed-{}", common::unique_suffix());
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(
            &action,
            &json!({ "enabled": "{{ form.enabled }}", "count": "{{ form.count }}" }),
            launch_form,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    // Run boundary.
    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "enabled": false, "count": 0 } })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let id = accepted["id"].as_str().expect("run request id");
    let stored: Value = sqlx::query_scalar::<_, String>(
        "select variables::text from template_run_request where id = $1::uuid",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .map(|text| serde_json::from_str(&text).expect("stored variables are JSON"))
    .expect("stored request variables");
    assert_eq!(stored["enabled"], false, "{stored}");
    assert_eq!(stored["count"], 0, "{stored}");

    // Dry-run boundary.
    let (status, accepted) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/dry-run"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "variables": { "enabled": false, "count": 0 } })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let stored: Value = sqlx::query_scalar::<_, String>(
        "select variables::text from template_run_request \
         where template_name = $1 and dry_run = true order by created_at desc limit 1",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await
    .map(|text| serde_json::from_str(&text).expect("stored variables are JSON"))
    .expect("the dry-run request row");
    assert_eq!(stored["enabled"], false, "{stored}");
    assert_eq!(stored["count"], 0, "{stored}");

    // Schedule boundary.
    let (status, created) = common::request(
        &router,
        "POST",
        &format!("/api/templates/{name}/schedules"),
        Some(&cookie),
        Some(json!({ "expected_revision": 2,  "every_seconds": 3600, "variables": { "enabled": false, "count": 0 } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let schedule_id = created["id"].as_str().expect("schedule id");
    let stored: Value = sqlx::query_scalar::<_, String>(
        "select variables::text from template_schedule where id = $1::uuid",
    )
    .bind(schedule_id)
    .fetch_one(&pool)
    .await
    .map(|text| serde_json::from_str(&text).expect("stored variables are JSON"))
    .expect("the schedule row");
    assert_eq!(stored["enabled"], false, "{stored}");
    assert_eq!(stored["count"], 0, "{stored}");
}

/// URM-159 typed boundaries: a missing required field, an unknown field and a
/// field violating its type or bounds are refused before anything is queued.
#[tokio::test]
async fn typed_inputs_refuse_missing_unknown_and_invalid_values() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let action = format!("urm159.typedbad.{}", common::unique_suffix());
    common::register_action(
        &pool,
        "urm159-form-fixture",
        &action,
        json!({ "type": "object", "properties": { "enabled": { "type": "boolean" }, "count": { "type": "integer" } } }),
    )
    .await;
    let launch_form = common::inline_launch_form(
        json!({
            "enabled": { "type": "boolean", "title": "Enabled" },
            "count": { "type": "integer", "title": "Count", "minimum": 0, "maximum": 5 }
        }),
        json!(["enabled", "count"]),
    );
    let name = format!("urm159-typedbad-{}", common::unique_suffix());
    let (status, response) = publish(
        &router,
        &cookie,
        &name,
        graph(
            &action,
            &json!({ "enabled": "{{ form.enabled }}", "count": "{{ form.count }}" }),
            launch_form,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");

    for (label, variables) in [
        ("missing-required", json!({ "enabled": true })),
        ("unknown", json!({ "enabled": true, "count": 1, "extra": "x" })),
        ("wrong-type", json!({ "enabled": "yes", "count": 1 })),
        ("out-of-bounds", json!({ "enabled": true, "count": 99 })),
    ] {
        let (status, response) = common::request(
            &router,
            "POST",
            &format!("/api/templates/{name}/run"),
            Some(&cookie),
            Some(json!({ "expected_revision": 2,  "variables": variables })),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a {label} value must be refused before queueing: {response}"
        );
        let queued: i64 = sqlx::query_scalar(
            "select count(*) from template_run_request where template_name = $1",
        )
        .bind(&name)
        .fetch_one(&pool)
        .await
        .expect("count requests");
        assert_eq!(queued, 0, "a refused {label} run queues nothing");
    }
}
