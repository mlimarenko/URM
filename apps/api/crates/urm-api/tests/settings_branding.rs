//! Branding persistence, public isolation, write authorization and versioned assets.
use std::io::Cursor;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

mod common;

async fn public_response(router: &axum::Router, path: &str) -> axum::response::Response {
    router.clone().oneshot(Request::builder().uri(path).body(Body::empty()).unwrap()).await.unwrap()
}

async fn assert_safe_assets(router: &axum::Router, saved: &serde_json::Value) {
    for asset in ["logo_url", "favicon_url"] {
        let response = router
            .clone()
            .oneshot(
                Request::builder().uri(saved[asset].as_str().unwrap()).body(Body::empty()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(response.headers()["cache-control"], "public, max-age=31536000, immutable");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&bytes).unwrap();
        if asset == "favicon_url" {
            assert!(decoded.width() <= 64 && decoded.height() <= 64);
        }
    }
}

async fn assert_authorization(router: &axum::Router, auditor: &str, body: &serde_json::Value) {
    for method in ["PUT", "DELETE"] {
        let payload = (method == "PUT").then(|| body.clone());
        assert_eq!(
            common::request(router, method, "/api/settings/branding", None, payload.clone())
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            common::request(router, method, "/api/settings/branding", Some(auditor), payload)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
}

async fn assert_concurrent_mutation_responses() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&common::database_url())
        .await
        .unwrap();
    let router = common::router_with_keyring(pool.clone(), common::test_keyring());
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    for _ in 0..8 {
        let body = serde_json::json!({"light_primary":"#123456", "dark_primary":"#abcdef"});
        let (put, reset) = tokio::join!(
            common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(body)),
            common::request(&router, "DELETE", "/api/settings/branding", Some(&admin), None),
        );
        assert_eq!(put.0, StatusCode::OK);
        assert_eq!(reset.0, StatusCode::OK);
        assert_eq!(put.1["light_primary"], "#123456", "PUT returns its own committed state");
        assert_eq!(reset.1["light_primary"], "#171717", "DELETE returns its own committed state");
        assert_ne!(put.1["version"], reset.1["version"]);
    }
    pool.close().await;
}

#[tokio::test]
async fn branding_public_read_guarded_write_reset_and_cache_versions() {
    let (router, pool) = common::router_and_pool().await;
    let admin = common::authenticated_cookie(&router, &pool, "urm-admin").await;
    let auditor = common::authenticated_cookie(&router, &pool, "urm-readonly").await;
    let body = serde_json::json!({"light_primary": "#123456", "dark_primary": "#abcdef"});
    assert_authorization(&router, &auditor, &body).await;
    assert_eq!(
        common::request(&router, "DELETE", "/api/settings/branding", Some(&admin), None).await.0,
        StatusCode::OK
    );
    let (status, initial) = common::request(&router, "GET", "/api/branding", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        initial.as_object().unwrap().len(),
        9,
        "public projection must contain presentation fields only"
    );
    assert_eq!(initial["custom_logo"], false);
    assert_eq!(initial["custom_favicon"], false);
    for bad in ["red", "#fff", "#ABCDEF", "#ffffff", "#171717;url(x)"] {
        let mut invalid = body.clone();
        invalid["light_primary"] = bad.into();
        assert_eq!(
            common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    for bad in
        [STANDARD.encode(b"<svg onload='x'/>"), STANDARD.encode(b"not PNG"), "A".repeat(350_000)]
    {
        let mut invalid = body.clone();
        invalid["logo_base64"] = bad.into();
        assert_eq!(
            common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    for asset in ["logo_base64", "favicon_base64"] {
        let mut invalid = body.clone();
        invalid[asset] = STANDARD.encode(b"not PNG").into();
        assert_eq!(
            common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut two_maximum_fields = body.clone();
    two_maximum_fields["logo_base64"] = "A".repeat(349_528).into();
    two_maximum_fields["favicon_base64"] = "A".repeat(349_528).into();
    assert_eq!(
        common::request(
            &router,
            "PUT",
            "/api/settings/branding",
            Some(&admin),
            Some(two_maximum_fields)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
        "both maximum-size encoded fields fit the request limit"
    );
    let mut oversized_body = body.clone();
    oversized_body["logo_base64"] = "A".repeat(730_000).into();
    assert_eq!(
        common::request(
            &router,
            "PUT",
            "/api/settings/branding",
            Some(&admin),
            Some(oversized_body)
        )
        .await
        .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(80, 40).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let mut desired = body.clone();
    let encoded = STANDARD.encode(png.into_inner());
    desired["logo_base64"] = encoded.clone().into();
    desired["favicon_base64"] = encoded.clone().into();
    let (status, saved) =
        common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(desired))
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["custom_logo"], true);
    assert_eq!(saved["custom_favicon"], true);
    assert_ne!(saved["version"], initial["version"]);
    assert_eq!(saved["light_foreground"], "#ffffff");
    assert_eq!(saved["dark_foreground"], "#000000");
    let fresh_router = common::router_with_keyring(pool.clone(), common::test_keyring());
    assert_eq!(common::request(&fresh_router, "GET", "/api/branding", None, None).await.1, saved);
    assert_safe_assets(&fresh_router, &saved).await;
    let (status, colors_only) =
        common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(body.clone()))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(colors_only["custom_logo"], true, "omitting logo keeps it");
    assert_eq!(colors_only["custom_favicon"], true);
    let mut clear_logo = body.clone();
    clear_logo["logo_base64"] = "".into();
    clear_logo["favicon_base64"] = serde_json::Value::Null;
    let (status, favicon_only) =
        common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(clear_logo))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(favicon_only["custom_logo"], false);
    assert_eq!(favicon_only["custom_favicon"], true);
    assert_eq!(
        public_response(&router, favicon_only["logo_url"].as_str().unwrap()).await.headers()["content-type"],
        "image/svg+xml"
    );
    assert_eq!(
        public_response(&router, favicon_only["favicon_url"].as_str().unwrap()).await.headers()["content-type"],
        "image/png"
    );
    let mut replace_logo = body.clone();
    replace_logo["logo_base64"] = encoded.into();
    replace_logo["favicon_base64"] = "".into();
    let (status, logo_only) =
        common::request(&router, "PUT", "/api/settings/branding", Some(&admin), Some(replace_logo))
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(logo_only["custom_logo"], true);
    assert_eq!(logo_only["custom_favicon"], false);
    assert_eq!(
        public_response(&router, logo_only["logo_url"].as_str().unwrap()).await.headers()["content-type"],
        "image/png"
    );
    assert_eq!(
        public_response(&router, logo_only["favicon_url"].as_str().unwrap()).await.headers()["content-type"],
        "image/svg+xml"
    );
    let (status, reset) =
        common::request(&router, "DELETE", "/api/settings/branding", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reset["light_primary"], "#171717");
    assert_eq!(reset["custom_logo"], false);
    assert_eq!(reset["custom_favicon"], false);
    assert_ne!(reset["version"], colors_only["version"]);
    let old = public_response(&router, saved["logo_url"].as_str().unwrap()).await;
    assert_eq!(old.status(), StatusCode::NOT_FOUND);
    assert_eq!(old.headers()["cache-control"], "no-store");
    let builtin = public_response(&router, reset["favicon_url"].as_str().unwrap()).await;
    assert_eq!(builtin.headers()["content-type"], "image/svg+xml");
    assert_eq!(builtin.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        public_response(&router, "/api/branding").await.headers()["cache-control"],
        "no-store"
    );
    assert_concurrent_mutation_responses().await;
}

#[test]
fn branding_assets_document_raw_binary_for_both_formats() {
    use utoipa::OpenApi as _;
    let spec = serde_json::to_value(urm_api::openapi::ApiDoc::openapi()).unwrap();
    let content =
        &spec["paths"]["/api/branding/{version}/{asset}"]["get"]["responses"]["200"]["content"];
    for media_type in ["image/png", "image/svg+xml"] {
        assert_eq!(content[media_type]["schema"]["type"], "string");
        assert_eq!(content[media_type]["schema"]["format"], "binary");
    }
}
