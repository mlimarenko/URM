//! Integration test for `URM_MASTER_KEY_V<N>` rotation (the module's own
//! exit criterion): a secret written under one current key version must still be
//! readable after the deployment's current version changes, and must fail
//! loudly — not silently — once the version that wrote it is actually
//! dropped from the keyring, rather than merely superseded.
//!
//! There is no HTTP surface that returns a decrypted value (`GET
//! /api/secrets` intentionally never does — see `src/secrets.rs`'s module
//! doc; decrypting for a consumer is `/internal/*`'s job), so the write
//! side goes through the real `POST /api/secrets` handler and a real
//! Postgres `bytea` round trip, and the read side calls
//! `MasterKeyring::decrypt` directly against the row that handler wrote —
//! the same call `/internal/*` will make.

use std::collections::BTreeMap;

use axum::Router;
use serde_json::json;
use sqlx::PgPool;
use urm_api::crypto::{CryptoError, MasterKeyring};

mod common;

async fn post_secret(router: &Router, cookie: &str, name: &str, value: &str) {
    let (status, body) = common::request(
        router,
        "POST",
        "/api/secrets",
        Some(cookie),
        Some(json!({ "name": name, "value": value })),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "{body}");
}

async fn stored_ciphertext_and_nonce(pool: &PgPool, name: &str) -> (Vec<u8>, Vec<u8>, i32) {
    let row: (Vec<u8>, Vec<u8>, i32) =
        sqlx::query_as("select ciphertext, nonce, key_version from secret where name = $1")
            .bind(name)
            .fetch_one(pool)
            .await
            .expect("the secret row exists");
    row
}

fn keyring(versions: &[(i32, u8)], current: i32) -> MasterKeyring {
    let keys: BTreeMap<i32, [u8; 32]> =
        versions.iter().map(|&(version, fill)| (version, [fill; 32])).collect();
    MasterKeyring::from_keys(keys, current).expect("test keyring is well formed")
}

#[tokio::test]
async fn a_value_written_under_the_old_current_version_survives_rotation() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test-rotation-{}", common::unique_suffix());
    let value = common::leak_canary("key-rotation-pre");

    // Write under a deployment whose only configured version is 1.
    let router_v1 = common::router_with_keyring(pool.clone(), keyring(&[(1, 0xAA)], 1));
    let cookie = common::authenticated_cookie(&router_v1, &pool, "urm-admin").await;
    post_secret(&router_v1, &cookie, &name, &value).await;

    let (ciphertext, nonce, key_version) = stored_ciphertext_and_nonce(&pool, &name).await;
    assert_eq!(key_version, 1);

    // Arm (a): the operator rotated to version 2 but kept version 1
    // configured — the row written under the old version must still decrypt.
    let rotated_keyring_keeping_v1 = keyring(&[(1, 0xAA), (2, 0xBB)], 2);
    let decrypted = rotated_keyring_keeping_v1
        .decrypt(&ciphertext, &nonce, key_version)
        .expect("version 1 is still configured after rotating current to version 2");
    assert_eq!(decrypted, value.as_bytes());

    // A secret created after rotation is written under the new current version.
    let router_v2 = common::router_with_keyring(pool.clone(), keyring(&[(1, 0xAA), (2, 0xBB)], 2));
    let cookie_v2 = common::authenticated_cookie(&router_v2, &pool, "urm-admin").await;
    let post_rotation_name = format!("test-rotation-post-{}", common::unique_suffix());
    post_secret(&router_v2, &cookie_v2, &post_rotation_name, "post-rotation value").await;
    let (_, _, post_rotation_key_version) =
        stored_ciphertext_and_nonce(&pool, &post_rotation_name).await;
    assert_eq!(
        post_rotation_key_version, 2,
        "a secret created after rotation must be written under the new current version"
    );
}

#[tokio::test]
async fn dropping_the_writing_version_after_rotation_fails_loudly_not_silently() {
    let pool = urm_api::connect(&common::database_url()).await.expect("migrations apply");
    let name = format!("test-rotation-dropped-{}", common::unique_suffix());
    let value = "value whose key version gets dropped";

    let router_v1 = common::router_with_keyring(pool.clone(), keyring(&[(1, 0xAA)], 1));
    let cookie = common::authenticated_cookie(&router_v1, &pool, "urm-admin").await;
    post_secret(&router_v1, &cookie, &name, value).await;
    let (ciphertext, nonce, key_version) = stored_ciphertext_and_nonce(&pool, &name).await;
    assert_eq!(key_version, 1);

    // Arm (b): the operator rotated to version 2 and this time did NOT keep
    // version 1 configured — decrypting the same row must fail with a named
    // error, not silently return garbage and not panic.
    let keyring_missing_v1 = keyring(&[(2, 0xBB)], 2);
    let error = keyring_missing_v1
        .decrypt(&ciphertext, &nonce, key_version)
        .expect_err("key_version 1 has no configured key in this keyring");
    assert!(matches!(error, CryptoError::UnknownKeyVersion(1)), "{error}");

    // The same missing coverage is caught at startup, before any request:
    // `verify_covers` compares the keyring against every `key_version`
    // actually present in `secret`.
    let startup_check = keyring_missing_v1.verify_covers(&pool).await;
    assert!(
        startup_check.is_err(),
        "a keyring missing a version still referenced by `secret` must fail the startup check"
    );
}
