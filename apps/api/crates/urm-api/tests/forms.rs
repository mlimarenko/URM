//! Current form lifecycle and schema boundaries.
use axum::http::StatusCode;
use serde_json::{Value, json};
use time::macros::datetime;
mod common;
fn form_schema() -> Value {
    common::empty_launch_form()["schema"].clone()
}
async fn create(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    schema: Value,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        "/api/forms",
        Some(cookie),
        Some(json!({"name":name,"schema":schema})),
    )
    .await
}
async fn form_row_exists(pool: &sqlx::PgPool, name: &str) -> bool {
    sqlx::query_scalar("select exists(select 1 from form where name=$1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}
/// Creates a form whose schema title is `title`, asserting the write landed.
async fn create_titled(router: &axum::Router, cookie: &str, name: &str, title: &str) -> Value {
    let mut schema = form_schema();
    schema["title"] = json!(title);
    let (status, body) = create(router, cookie, name, schema).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}
/// Builds one listing path: the `filters` parameter is a single JSON document,
/// so `{`, `"` and `,` have to be percent-encoded before they can ride in a
/// request URI.
fn forms_path(filters: &Value, extra: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("filters", &filters.to_string());
    for (key, value) in extra {
        query.append_pair(key, value);
    }
    format!("/api/forms?{}", query.finish())
}
async fn publish(
    router: &axum::Router,
    cookie: &str,
    name: &str,
    revision: i64,
) -> (StatusCode, Value) {
    common::request(
        router,
        "POST",
        &format!("/api/forms/{name}/publish"),
        Some(cookie),
        Some(json!({"expected_revision":revision})),
    )
    .await
}
#[tokio::test]
async fn role_group_admission_uses_role_not_an_unrelated_enum() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for source_name in ["directory_source", "z_source"] {
        let mut schema = json!({"type":"object","title":"Onboarding",
        "additionalProperties":false,"required":[],"properties":{
            "role":{"type":"string","title":"Role","enum":["employee"]},
            "group_id":{"type":"string","title":"Group",
                "x-urm-role-groups":{"employee":"CN=staff"}}
        }});
        schema["properties"]
            .as_object_mut()
            .unwrap()
            .insert(source_name.into(), json!({"type":"string","title":"Source","enum":["ad"]}));
        let name = format!("role-groups-{}", common::unique_suffix());
        let (status, created) = create(&router, &cookie, &name, schema.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["schema"], schema);
        schema["properties"]["group_id"]["x-urm-role-groups"] = json!({"ad":"CN=staff"});
        let (status, rejected) = create(&router, &cookie, &format!("bad-{name}"), schema).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{rejected}");
        assert!(!form_row_exists(&pool, &format!("bad-{name}")).await);
    }
}

#[tokio::test]
async fn edits_and_publication_keep_one_current_form_and_guard_revisions() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("current-form-{}", common::unique_suffix());
    let path = format!("/api/forms/{name}");
    let mut schema = form_schema();
    let (status, draft) = create(&router, &cookie, &name, schema.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    assert_eq!(draft["revision"], 1);
    assert_eq!(draft["published"], false);
    assert_eq!(draft["schema"], schema);
    let (status, duplicate) = create(&router, &cookie, &name, schema.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    let (status, pinned) = publish(&router, &cookie, &name, 1).await;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["id"], draft["id"]);
    assert_eq!(pinned["revision"], 2);
    let (status, repeated) = publish(&router, &cookie, &name, 2).await;
    assert_eq!(status, StatusCode::OK, "{repeated}");
    assert_eq!(repeated, pinned);
    let (status, stale) = publish(&router, &cookie, &name, 1).await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, unchanged) = common::request(
        &router,
        "PUT",
        &path,
        Some(&cookie),
        Some(json!({"schema":schema,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged, pinned);
    schema["title"] = json!("Changed");
    let (status, edited) = common::request(
        &router,
        "PUT",
        &path,
        Some(&cookie),
        Some(json!({"schema":schema,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["revision"], 3);
    assert_eq!(edited["published"], false);
    assert_eq!(edited["id"], draft["id"]);
    let (status, stale) = common::request(
        &router,
        "PUT",
        &path,
        Some(&cookie),
        Some(json!({"schema":schema,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    let (status, invalid) = common::request(
        &router,
        "PUT",
        &path,
        Some(&cookie),
        Some(json!({"schema":{"title":"No type"},"expected_revision":3})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
    let (_, current) = common::request(&router, "GET", &path, Some(&cookie), None).await;
    assert_eq!(current, edited);
    let count: i64 = sqlx::query_scalar("select count(*) from form where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    for (method, suffix) in
        [("GET", "versions"), ("POST", "versions"), ("GET", "versions/1"), ("PUT", "draft")]
    {
        let (status, response) = common::request(
            &router,
            method,
            &format!("{path}/{suffix}"),
            Some(&cookie),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    }
    let (status, response) = publish(&router, &cookie, &name, 0).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    let (status, response) = common::request(&router, "DELETE", &path, Some(&cookie), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{response}");
    assert!(!form_row_exists(&pool, &name).await);
}

#[tokio::test]
async fn authoring_routes_keep_the_templates_publish_boundary() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let name = format!("guard-form-{}", common::unique_suffix());
    create(&router, &admin, &name, form_schema()).await;
    for cookie in [None, Some(auditor.as_str())] {
        let expected =
            if cookie.is_none() { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN };
        for (method, path, body) in [
            (
                "POST",
                "/api/forms".to_owned(),
                json!({"name":format!("denied-{name}"),"schema":form_schema()}),
            ),
            (
                "PUT",
                format!("/api/forms/{name}"),
                json!({"schema":form_schema(),"expected_revision":1}),
            ),
            ("POST", format!("/api/forms/{name}/publish"), json!({"expected_revision":1})),
            ("DELETE", format!("/api/forms/{name}"), json!({})),
        ] {
            let (status, response) =
                common::request(&router, method, &path, cookie, Some(body)).await;
            assert_eq!(status, expected, "{response}");
        }
    }
    let revision: i64 = sqlx::query_scalar("select revision from form where name=$1")
        .bind(&name)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(revision, 1);
}

#[tokio::test]
async fn catalog_reference_freezes_current_published_schema_and_revision() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("form-ref-{}", common::unique_suffix());
    create(&router, &cookie, &name, form_schema()).await;
    let mut body = common::minimal_graph();
    body["launch_form"] = json!({"kind":"catalog","name":name});
    let template = format!("uses-{name}");
    // A draft may hold a valid name-only launch reference, but publication needs a published schema.
    let (status, response) = common::request(
        &router,
        "POST",
        "/api/templates",
        Some(&cookie),
        Some(json!({"name":template,"body":body})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
    let template_path = format!("/api/templates/{template}");
    let publish_path = format!("{template_path}/publish");
    let (status, response) = common::request(
        &router,
        "POST",
        &publish_path,
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    publish(&router, &cookie, &name, 1).await;
    let (status, frozen) = common::request(
        &router,
        "POST",
        &publish_path,
        Some(&cookie),
        Some(json!({"expected_revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{frozen}");
    assert_eq!(
        frozen["execution_manifest"]["launch_form_origin"],
        json!({"kind":"catalog","name":name,"revision":2})
    );
    let mut changed = form_schema();
    changed["title"] = json!("Later schema");
    let (status, response) = common::request(
        &router,
        "PUT",
        &format!("/api/forms/{name}"),
        Some(&cookie),
        Some(json!({"schema":changed,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (_, after) = common::request(&router, "GET", &template_path, Some(&cookie), None).await;
    assert_eq!(after["execution_manifest"], frozen["execution_manifest"]);
    assert_eq!(after["execution_manifest"]["launch_form"], form_schema());
    body["launch_form"]["version"] = json!(1);
    let (status, response) = common::request(
        &router,
        "PUT",
        &template_path,
        Some(&cookie),
        Some(json!({"body":body,"expected_revision":2})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
}

#[tokio::test]
async fn create_rejects_an_invalid_schema_and_writes_nothing() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let name = format!("test-form-{}", common::unique_suffix());
    // A non-string integer `default` and an unsupported keyword: two
    // violations in one refused schema.
    let schema = json!({
        "type": "object",
        "title": "Bad",
        "additionalProperties": false,
        "required": [],
        "properties": {
            "level": { "type": "integer", "title": "Level", "default": "not-a-number" },
            "x": { "type": "string", "title": "X", "widget": "textarea" },
        },
    });

    let (status, body) = create(&router, &cookie, &name, schema).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let violations = body["violations"].as_array().expect("violations is an array");
    assert!(violations.iter().any(|violation| violation["code"] == "default_invalid"), "{body}");
    assert!(violations.iter().any(|violation| violation["code"] == "unknown_keyword"), "{body}");
    for violation in violations {
        assert!(violation["path"].as_str().is_some(), "{body}");
        assert!(violation["message"].as_str().is_some(), "{body}");
    }
    assert!(body["message"].as_str().is_some(), "{body}");
    assert!(!form_row_exists(&pool, &name).await, "a rejected schema must not create a form");
}

#[tokio::test]
async fn schema_rules_are_enforced_through_the_api() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    // A secret carrying a default, a bad email default, a non-string `enum`
    // and a non-slug name: each is refused.
    let secret_default = json!({
        "type": "object",
        "title": "T",
        "additionalProperties": false,
        "required": [],
        "properties": { "password": { "type": "string", "title": "Password", "format": "password", "default": "x" } },
    });
    let name = format!("test-form-{}", common::unique_suffix());
    let (secret_status, secret_body) = create(&router, &cookie, &name, secret_default).await;
    assert_eq!(secret_status, StatusCode::UNPROCESSABLE_ENTITY, "{secret_body}");
    assert_eq!(secret_body["violations"][0]["code"], "default_on_secret");

    let bad_email = json!({
        "type": "object",
        "title": "T",
        "additionalProperties": false,
        "required": [],
        "properties": { "email": { "type": "string", "title": "Email", "format": "email", "default": "nope" } },
    });
    let (email_status, email_body) = create(&router, &cookie, &name, bad_email).await;
    assert_eq!(email_status, StatusCode::UNPROCESSABLE_ENTITY, "{email_body}");
    assert_eq!(email_body["violations"][0]["code"], "default_invalid");

    let non_string_enum = json!({
        "type": "object",
        "title": "T",
        "additionalProperties": false,
        "required": [],
        "properties": { "level": { "type": "integer", "title": "Level", "enum": [1, 2] } },
    });
    let (enum_status, enum_body) = create(&router, &cookie, &name, non_string_enum).await;
    assert_eq!(enum_status, StatusCode::UNPROCESSABLE_ENTITY, "{enum_body}");
    assert_eq!(enum_body["violations"][0]["code"], "enum_on_non_string");

    let (name_status, name_body) = create(&router, &cookie, "Not A Slug", form_schema()).await;
    assert_eq!(name_status, StatusCode::BAD_REQUEST, "{name_body}");
    assert!(!form_row_exists(&pool, "Not A Slug").await);
}

/// The title and name columns narrow the whole listing: `total` counts the
/// filtered rows and `offset` pages through them, not through every form.
#[tokio::test]
async fn list_column_filters_narrow_total_and_the_page() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let marker = common::unique_suffix();
    let names: Vec<String> = (0..3).map(|index| format!("filtered-{marker}-{index}")).collect();
    for name in &names {
        create_titled(&router, &cookie, name, &format!("Filtered {marker}")).await;
    }

    let filters = json!({"title": {"text": marker}});
    let (status, first) = common::request(
        &router,
        "GET",
        &forms_path(&filters, &[("limit", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["total"], 3, "total must count the filtered rows: {first}");
    assert_eq!(first["items"].as_array().expect("items is an array").len(), 2, "{first}");

    let (status, second) = common::request(
        &router,
        "GET",
        &forms_path(&filters, &[("limit", "2"), ("offset", "2")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["total"], 3, "{second}");
    let mut listed: Vec<String> = first["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .chain(second["items"].as_array().expect("items is an array").iter())
        .map(|item| item["name"].as_str().expect("name is a string").to_owned())
        .collect();
    listed.sort();
    let mut expected = names.clone();
    expected.sort();
    assert_eq!(listed, expected, "both pages together walk exactly the filtered rows");

    let by_name = json!({"name": {"text": format!("-{marker}-1")}});
    let (status, body) =
        common::request(&router, "GET", &forms_path(&by_name, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["name"], names[1], "{body}");

    // A whitespace-only title is not writable through the API (`title` must
    // not be blank) but an older row can still hold one, and the cell renders
    // it as the name. A space-only trim would keep the tab, newline, thin space
    // and BOM as the title, so this filter would miss the row the console shows.
    let blank_name = format!("blank-{}", common::unique_suffix());
    create_titled(&router, &cookie, &blank_name, "Placeholder").await;
    sqlx::query(
        "update form set schema = jsonb_set(schema, '{title}', to_jsonb($2::text)) where name = $1",
    )
    .bind(&blank_name)
    .bind(" \t\n \u{2009}\u{feff}")
    .execute(&pool)
    .await
    .expect("a whitespace-only title is storable");
    let by_blank_title = json!({"title": {"text": blank_name.as_str()}});
    let (status, body) =
        common::request(&router, "GET", &forms_path(&by_blank_title, &[]), Some(&cookie), None)
            .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["total"], 1,
        "a whitespace-only title must filter as the name the cell shows: {body}"
    );
    assert_eq!(body["items"][0]["name"], blank_name, "{body}");
}

/// The state and changed columns filter exactly what their cells show: the
/// published/draft pill and the UTC day of `updated_at`.
#[tokio::test]
async fn list_state_and_changed_filters_follow_the_table_cells() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let marker = common::unique_suffix();
    let draft_name = format!("state-{marker}-draft");
    let published_name = format!("state-{marker}-published");
    let title = format!("State {marker}");
    create_titled(&router, &cookie, &draft_name, &title).await;
    let created = create_titled(&router, &cookie, &published_name, &title).await;
    let revision = created["revision"].as_i64().expect("revision is a number");
    let (status, published) = publish(&router, &cookie, &published_name, revision).await;
    assert_eq!(status, StatusCode::OK, "{published}");

    // Pinned so the day filter is a fixture, not a race with the clock.
    for (name, updated_at) in [
        (&draft_name, datetime!(2026-04-10 23:30:00 UTC)),
        (&published_name, datetime!(2026-05-02 01:00:00 UTC)),
    ] {
        sqlx::query("update form set updated_at = $2 where name = $1")
            .bind(name.as_str())
            .bind(updated_at)
            .execute(&pool)
            .await
            .expect("pinning a form timestamp succeeds");
    }

    for (state, expected_name) in [("published", &published_name), ("draft", &draft_name)] {
        let filters = json!({"title": {"text": marker}, "state": {"values": [state]}});
        let (status, body) =
            common::request(&router, "GET", &forms_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 1, "state {state} must select one form: {body}");
        assert_eq!(body["items"][0]["name"], *expected_name, "{body}");
    }

    // 2026-04-10 is one UTC day and both bounds are inclusive, so the 23:30Z
    // draft belongs to it.
    let day = json!({
        "title": {"text": marker},
        "changed": {"from": "2026-04-10", "to": "2026-04-10"},
    });
    let (status, body) =
        common::request(&router, "GET", &forms_path(&day, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    assert_eq!(body["items"][0]["name"], draft_name, "{body}");

    let span = json!({
        "title": {"text": marker},
        "changed": {"from": "2026-04-10", "to": "2026-05-02"},
    });
    let (status, body) =
        common::request(&router, "GET", &forms_path(&span, &[]), Some(&cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2, "both pinned days fall inside the span: {body}");
}

/// A column, operator, date or state value the catalog cannot honour is a 400
/// from the server's own validation, before any statement runs.
#[tokio::test]
async fn invalid_list_filters_are_rejected() {
    let (router, pool) = common::router_and_pool().await;
    let cookie = common::authenticated_cookie(&router, &pool, "urm-admin").await;

    for filters in [
        json!({"no_such_column": {"text": "x"}}),
        json!({"title": {"regex": "x"}}),
        json!({"changed": {"from": "not-a-date"}}),
        json!({"state": {"values": ["archived"]}}),
    ] {
        let (status, body) =
            common::request(&router, "GET", &forms_path(&filters, &[]), Some(&cookie), None).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "an unusable filter must be rejected by validation: {filters} {body}"
        );
    }

    let both_states = json!({"state": {"values": ["published", "draft"]}});
    let (status, body) = common::request(
        &router,
        "GET",
        &forms_path(&both_states, &[("limit", "1")]),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "both pill values remain valid: {body}");
}

/// The column filters narrow an already-permitted listing and must not open a
/// path around `templates.publish`.
#[tokio::test]
async fn list_filters_keep_the_templates_publish_boundary() {
    let (router, pool) = common::router_and_pool().await;
    let path = forms_path(&json!({"title": {"text": "x"}}), &[]);

    let (status, _) = common::request(&router, "GET", &path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let (status, _) = common::request(&router, "GET", &path, Some(&auditor), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
