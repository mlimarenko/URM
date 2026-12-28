//! Shared integration-test harness — every `tests/*.rs` binary in this crate
//! that needs a real, migrated Postgres or the axum `Router` built against
//! it pulls these from here instead of keeping its own copy.

use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    http::{
        HeaderMap, Request, StatusCode,
        header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE},
    },
    response::Response,
};
use http_body_util::BodyExt as _;
use serde_json::Value;
use sqlx::{PgPool, Row as _};
use tower::ServiceExt as _;
use tower_sessions::cookie::Key;
use tracing_subscriber::fmt::MakeWriter;

pub(crate) fn database_url() -> String {
    std::env::var("URM_API_DATABASE_URL")
        .expect("URM_API_DATABASE_URL must point at a reachable Postgres for this test")
}

/// A syntactically valid, obviously synthetic `sha256:` digest for tests that
/// insert `plugin_manifest` rows directly. `content_digest` is NOT NULL with an
/// exact-syntax check (`migrations/0001_init.sql`); this
/// is fixture metadata, never a real package digest.
#[allow(dead_code)] // false positive: unused by binaries that never insert a manifest row
pub(crate) const TEST_CONTENT_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A deterministic, single-version keyring for tests that do not exercise
/// rotation themselves (`tests/key_rotation.rs` builds its own).
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) fn test_keyring() -> urm_api::crypto::MasterKeyring {
    urm_api::crypto::MasterKeyring::from_keys(BTreeMap::from([(1, [0x42; 32])]), 1)
        .expect("a single well-formed key version is a valid keyring")
}

// Each `tests/*.rs` binary that `mod common;`s this file compiles the whole
// module but calls only the subset it needs (e.g. `auth_secret_logging.rs`
// and `rbac_domain_migration.rs` use only `database_url`) — `dead_code` is
// evaluated per binary, so the functions below are a false positive there.
#[allow(dead_code)]
pub(crate) async fn router_and_pool() -> (Router, PgPool) {
    let pool = urm_api::connect(&database_url()).await.expect("migrations apply");
    let router = router_with_fixture_pool(pool.clone()).await;
    (router, pool)
}

/// Initialize the shared catalog fixture in a caller-owned migrated test database.
#[allow(dead_code)]
/// Points the API at the repository `templates/` catalog unless the test already
/// chose one. The image bakes that directory as `/app/catalog`, so a checkout
/// needs the same input for any request that reads the catalog — template
/// creation does, and without it the handler answers 500 instead of the
/// deployment error it is.
pub(crate) fn install_repository_catalog() {
    if std::env::var_os("URM_API_CATALOG_DIR").is_none() {
        let catalog =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../templates");
        // SAFETY (not unsafe, just process-global state): the canonical run is
        // `--test-threads=1` and no test in this crate sets the variable to a
        // different directory before this point.
        unsafe {
            std::env::set_var("URM_API_CATALOG_DIR", catalog);
        }
    }
}

pub(crate) async fn router_with_fixture_pool(pool: PgPool) -> Router {
    install_repository_catalog();
    let source_schema = serde_json::json!({
        "type": "object",
        "properties": {
            "bind_password_ref": { "type": "string", "format": "urm-secret-ref" },
            "allow_writes": { "type": "boolean" }
        }
    });
    register_provider(&pool, "directory.ldap", source_schema.clone()).await;
    register_provider_for_package(&pool, "test-mail-fixture", "mail.stalwart", source_schema).await;
    for name in ["directory.create_user", "directory.add_to_groups", "directory.remove_from_groups"]
    {
        let schema = if name == "directory.create_user" {
            // The plugin's optional SecretStr password must stay secret even
            // when this shared fixture is the row selected by catalog tests.
            serde_json::json!({ "type": "object", "properties": {
                "password": { "type": "string", "writeOnly": true, "format": "password" }
            } })
        } else {
            serde_json::json!({ "type": "object" })
        };
        register_action(&pool, "test-source-fixture", name, schema).await;
    }
    router_with_pool(pool)
}

/// Build the production HTTP router for a caller-provisioned migrated fixture database.
#[allow(dead_code, reason = "shared helper is included by unrelated integration binaries")]
pub(crate) fn router_with_pool(pool: PgPool) -> Router {
    let static_dir = tempfile::tempdir().expect("a temp dir can be created");
    urm_api::router(
        pool,
        static_dir.path(),
        urm_api::auth::AuthState::stub(),
        Key::generate(),
        true,
        Arc::new(test_keyring()),
    )
}

/// Catalog cases mutate the same manifest names. Cargo runs integration binaries
/// sequentially; within each binary hold this guard from setup through assertions.
#[allow(dead_code)] // Only the two canonical catalog binaries need this shared registry lock.
pub(crate) static CATALOG_SUITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const CATALOG_ACTIONS: &[&str] = &[
    "access.resolve_account",
    "access.grant",
    "access.adopt",
    "access.renew",
    "access.revoke",
    "resource.plan",
    "resource.execute",
    "directory.create_user",
    "mail.create_mailbox",
    "directory.check_user_create",
    "mail.check_mailbox_create",
    "notify.send_message",
    "directory.disable_user",
    "directory.move_user",
    "mail.set_enabled",
    "mail.set_password",
    "github.list_members",
    "github.get_membership",
    "github.grant_membership",
    "github.revoke_membership",
    "miro.list_team_members",
    "miro.get_team_membership",
    "miro.grant_team_membership",
    "miro.revoke_team_membership",
    "google_workspace.list_group_members",
    "google_workspace.get_group_membership",
    "google_workspace.grant_group_membership",
    "google_workspace.revoke_group_membership",
    "yandex_cloud.list_accounts",
    "yandex_cloud.list_roles",
    "yandex_cloud.list_bindings",
    "yandex_cloud.get_binding",
    "yandex_cloud.grant_role",
    "yandex_cloud.revoke_role",
    "keycloak.find_user",
    "keycloak.set_user_enabled",
    "keycloak.reset_password",
    "keycloak.reset_otp",
    "keycloak.logout_sessions",
    "keycloak.unlock_user",
    "keycloak.join_group",
    "keycloak.leave_group",
    "keycloak.grant_realm_role",
    "keycloak.revoke_realm_role",
];

fn catalog_action_input_schema(action: &str) -> Value {
    match action {
        "access.renew" => {
            serde_json::from_str(include_str!("../fixtures/renew_inputs_schema.json")).unwrap()
        }
        "directory.check_user_create" => serde_json::json!({"type":"object","properties":{
                "source":{"type":"string"},"login":{"type":"string"},"given_name":{"type":"string"},"surname":{"type":"string"},"mail":{"type":"string"}
            },"required":["source","login","given_name","surname","mail"]}),
        "mail.check_mailbox_create" => serde_json::json!({"type":"object","properties":{
                "source":{"type":"string"},"address":{"type":"string"}
            },"required":["source","address"]}),
        "yandex_cloud.grant_role" | "yandex_cloud.revoke_role" | "yandex_cloud.get_binding" => {
            serde_json::json!({
                "type":"object", "additionalProperties":false,
                "properties":{
                    "source":{"type":"object","additionalProperties":false,"properties":{
                        "organization_id":{"type":"string","minLength":1,"maxLength":50,"pattern":"^[A-Za-z0-9_-]+$"},
                        "service_account_ref":{"type":"string","minLength":1}
                    },"required":["organization_id","service_account_ref"]},
                    "subject_type":{"type":"string","const":"userAccount"},
                    "subject_id":{"type":"string","minLength":1,"maxLength":50,"pattern":"^[A-Za-z0-9_-]+$"},
                    "role_id":{"type":"string","minLength":1,"maxLength":64,"pattern":"^[A-Za-z0-9_-][A-Za-z0-9_.-]*$"}
                }, "required":["source","subject_type","subject_id","role_id"]
            })
        }
        // `ResolvedAccount`'s request selector, flattened for the binding walk:
        // both catalog shapes (external and registry) are declared, and the
        // discriminator stays in the schema as documentation of the union.
        "access.resolve_account" => serde_json::json!({"type":"object",
        "additionalProperties":false,"required":["selector"],
        "properties":{"selector":{
            "discriminator":{"propertyName":"kind"},
            "oneOf":[
                {"type":"object","additionalProperties":false,
                    "required":["kind","source_id","external_id"],
                    "properties":{"kind":{"type":"string","const":"external"},
                        "source_id":{"type":"string","format":"uuid"},
                        "external_id":{"type":"string","format":"uuid"}}},
                {"type":"object","additionalProperties":false,
                    "required":["kind","account_id","person_id","source_id"],
                    "properties":{"kind":{"type":"string","const":"registry"},
                        "account_id":{"type":"string","format":"uuid"},
                        "person_id":{"type":"string","format":"uuid"},
                        "source_id":{"type":"string","format":"uuid"}}}
            ]}}}),
        "access.revoke" => serde_json::json!({
            "type":"object","additionalProperties":false,"required":["person_id","scope"],
            "properties":{
                "person_id":{"type":"string","format":"uuid"},
                "scope":{"type":"string","enum":["grant","person"]},
                "grant_id":{"anyOf":[{"type":"string","format":"uuid"},{"type":"null"}]}
            }
        }),
        "access.grant" | "access.adopt" => serde_json::json!({"type":"object","properties":{
            "person_id":{"type":"string","format":"uuid"},"account_id":{"type":"string","format":"uuid"}
        }}),
        // Mirrors `ResourceOperationIntent` (urm_worker.plugins.resources, the
        // worker's canonical model for the managed operation): a catalog plan
        // node always names `target`, `operation`, `required_guarantee`, typed
        // `values`, `secret_refs` and an optional `version`.
        "resource.plan" => resource_plan_input_schema(),
        "resource.execute" => serde_json::json!({
            "type":"object", "additionalProperties":false,
            "properties":{"operation_id":{"type":"string","format":"uuid"}},
            "required":["operation_id"]
        }),
        "directory.create_user" => serde_json::json!({"type":"object","properties":{
            "source":{"type":"string"},"login":{"type":"string"},"given_name":{"type":"string"},"surname":{"type":"string"},"mail":{"type":"string"},"password":{"type":"string","writeOnly":true,"format":"password"}
        }}),
        "notify.send_message" => serde_json::json!({"type":"object","properties":{
            "source":{"type":"string"},"to":{"type":"string"},"subject":{"type":"string"},"body":{"type":"string"}
        }}),
        "mail.create_mailbox" | "mail.set_password" => {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "source":{"type":"string"},
                    "address":{"type":"string"},
                    "password": { "type": "string", "writeOnly": true, "format": "password" }
                }
            })
        }
        keycloak if keycloak.starts_with("keycloak.") => {
            serde_json::json!({"type":"object","properties":{
                "source":{"type":"string"},"username":{"type":"string"},"user_id":{"type":"string"},
            "password":{"type":"string","format":"password","writeOnly":true}
            }})
        }
        _ => serde_json::json!({}),
    }
}

fn resource_plan_input_schema() -> Value {
    serde_json::json!({
        "type":"object", "additionalProperties":false,
        "properties":{
            "target":{"type":"object","additionalProperties":false,"properties":{
                "kind":{"type":"string"},
                "ref":{"type":"object","additionalProperties":false,"properties":{
                    "source_id":{"type":"string","format":"uuid"},
                    "resource_type":{"type":"string"},
                    "external_id":{"type":"string"}
                }}
            }},
            "operation":{"type":"string"},
            "required_guarantee":{"type":"string"},
            "values":{"type":"object","additionalProperties":{"oneOf":[
                {"type":"object","additionalProperties":false,"required":["kind","value"],
                 "properties":{"kind":{"const":"string","type":"string"},"value":{"type":"string"}}},
                {"type":"object","additionalProperties":false,"required":["kind","value"],
                 "properties":{"kind":{"const":"boolean","type":"string"},"value":{"type":"boolean"}}},
                {"type":"object","additionalProperties":false,"required":["kind","value"],
                 "properties":{"kind":{"const":"string_list","type":"string"},"value":{"type":"array","items":{"type":"string"}}}}
            ],"discriminator":{"propertyName":"kind"}}},
            "secret_refs":{"type":"object","patternProperties":{
                "^[a-z][a-z0-9_.-]*$":{"type":"string","format":"urm-secret-ref"}
            }},
            "version":{"anyOf":[
                {"oneOf":[
                    {"type":"object","additionalProperties":false,"required":["kind"],
                     "properties":{"kind":{"type":"string","const":"observe"}}},
                    {"type":"object","additionalProperties":false,"required":["kind","version"],
                     "properties":{"kind":{"type":"string","const":"exact"},"version":{"type":"string"}}}
                ],"discriminator":{"propertyName":"kind"}},
                {"type":"null"}]},
            "destination":{"anyOf":[
                {"type":"object","additionalProperties":false,
                 "properties":{"parent":{"type":"object"},"name":{"type":"string"}}},
                {"type":"null"}]}
        }
    })
}

/// Make the shipped catalog's action schemas authoritative, regardless of rows
/// left by earlier integration binaries. Call while holding `CATALOG_SUITE`.
#[allow(dead_code)] // Other integration binaries do not prepare the canonical catalog.
pub(crate) async fn register_catalog_actions(pool: &PgPool) {
    sqlx::query("delete from plugin_manifest where kind = 'action' and name = any($1)")
        .bind(CATALOG_ACTIONS)
        .execute(pool)
        .await
        .expect("foreign fixture action rows are removed");
    for &action in CATALOG_ACTIONS {
        let schema = catalog_action_input_schema(action);
        register_action(pool, "catalog-fixture", action, schema).await;
        if matches!(action, "directory.check_user_create" | "mail.check_mailbox_create") {
            sqlx::query("update plugin_manifest set form_check=true where package='catalog-fixture' and kind='action' and name=$1")
                .bind(action).execute(pool).await.expect("explicit read-only check capability");
        }
        // Explicit publication truth from LdapUserCreateOut and ResolvedAccount,
        // not guessed from expressions in the catalog documents under test.
        let outputs = match action {
            "directory.create_user" => serde_json::json!({"type":"object","properties":{
                "dn":{"type":"string"},"login":{"type":"string"},"changed":{"type":"integer"},
                "object_classes":{"type":"array","items":{"type":"string"}},
                "attributes":{"type":"object","additionalProperties":{"type":"array","items":{"type":"string"}}}
            },"required":["dn","login","changed","object_classes","attributes"]}),
            "access.resolve_account" => serde_json::json!({"type":"object","properties":{
                "person_id":{"type":"string","format":"uuid"},"account_id":{"type":"string","format":"uuid"},"source_id":{"type":"string","format":"uuid"},
                "external_id":{"type":"string"}
            },"required":["person_id","account_id","source_id","external_id"]}),
            // `ResourceExecutionReceipt`: the catalog resolves the created object
            // from `ref`, so the receipt's identity fields are the bound outputs.
            "resource.execute" => serde_json::json!({"type":"object","additionalProperties":false,
                "properties":{
                    "status":{"type":"string"},
                    "resource":{"type":["object","null"]},
                    "changed_attributes":{"type":"array","items":{"type":"string"}},
                    "ref":{"type":"object","additionalProperties":false,"properties":{
                        "source_id":{"type":"string","format":"uuid"},
                        "resource_type":{"type":"string"},
                        "external_id":{"type":"string"}
                    },"required":["source_id","resource_type","external_id"]}
                },"required":["status","ref"]}),
            // `AccessCommand`: adoption returns the whole command with its grant.
            "access.adopt" => serde_json::json!({"type":"object","properties":{
                "command_id":{"type":"string","format":"uuid"},
                "action":{"type":"string"},
                "command_state":{"type":"string"},
                "grant":{"type":"object","properties":{"id":{"type":"string","format":"uuid"}},
                    "required":["id"]}
            },"required":["command_id","action","command_state","grant"]}),
            "keycloak.find_user" => serde_json::json!({"type":"object","properties":{
                "user_id":{"type":"string"},"username":{"type":"string"}
            },"required":["user_id","username"]}),
            "resource.plan" => serde_json::json!({"type":"object","properties":{
                "operation_id":{"type":"string","format":"uuid"},"plan":{"type":"object"}
            },"required":["operation_id","plan"]}),
            _ => serde_json::json!({"type":"object"}),
        };
        sqlx::query("update plugin_manifest set outputs_schema=$1::jsonb where package='catalog-fixture' and kind='action' and name=$2")
            .bind(outputs.to_string()).bind(action).execute(pool).await.expect("explicit catalog outputs are registered");
    }
}

/// A minimal valid graph template body: a condition leaf and no edges. The
/// smallest body `crate::graph::validate` accepts, for tests that need a
/// publishable definition but do not care about its nodes. Publication requires
/// an explicit launch form, so this fixture states the empty one.
#[allow(dead_code)] // false positive: unused by binaries that never publish a graph
pub(crate) fn minimal_graph() -> Value {
    serde_json::json!({
        "schema_version": 1,
        "start": "done",
        "nodes": [{ "id": "done", "type": "condition" }],
        "edges": [],
        "launch_form": empty_launch_form(),
    })
}

/// The publication-owned inline launch form every new template body must carry.
///
/// URM-159 replaced automatic inference from action schemas with an explicit
/// root object schema frozen into the execution manifest. Tests build the
/// canonical flat object with `inline_launch_form`; the helper never infers a
/// property from the graph, because production no longer does.
#[allow(dead_code)] // false positive: unused by binaries that never publish a graph
pub(crate) fn inline_launch_form(properties: Value, required: Value) -> Value {
    let mut schema = serde_json::json!({
        "type": "object", "title": "Launch", "additionalProperties": false,
    });
    schema["properties"] = properties;
    schema["required"] = required;
    let mut form = serde_json::json!({"kind": "inline"});
    form["schema"] = schema;
    form
}

/// An empty, valid inline launch form — the canonical replacement for a body
/// with no run-form variables.
#[allow(dead_code)] // false positive: unused by binaries that never publish a graph
pub(crate) fn empty_launch_form() -> Value {
    inline_launch_form(serde_json::json!({}), serde_json::json!([]))
}

/// Complete action-free publication metadata for native storage boundary tests.
#[allow(dead_code)] // Shared fixture is unused by unrelated integration binaries.
pub(crate) fn empty_execution_manifest() -> Value {
    serde_json::json!({
        "state":"pinned", "actions":[], "launch_form":empty_launch_form()["schema"],
        "launch_form_origin":{"kind":"inline"}, "late_forms":{}, "late_form_origins":{}, "subflows":{}
    })
}

/// A canonical flat property declaration, so sibling fixtures spell the
/// accepted subset once instead of hand-writing every keyword.
#[allow(dead_code)] // false positive: unused by binaries that never publish a graph
pub(crate) fn launch_form_property(kind: &str, title: &str) -> Value {
    serde_json::json!({ "type": kind, "title": title })
}

/// Registers a provider manifest for source API tests.
#[allow(dead_code)] // false positive: only source integration binaries need provider manifests
pub(crate) async fn register_provider(pool: &PgPool, kind: &str, config_schema: Value) {
    register_provider_for_package(pool, "test-source-fixture", kind, config_schema).await;
}

#[allow(dead_code)] // source integration binaries register provider packages separately
pub(crate) async fn register_provider_for_package(
    pool: &PgPool,
    package: &str,
    kind: &str,
    config_schema: Value,
) {
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, config_schema, content_digest) \
         values ($1, 'provider', $2, $3::jsonb, $4) on conflict (package, kind, name) do nothing",
    )
    .bind(package)
    .bind(kind)
    .bind(config_schema)
    .bind(TEST_CONTENT_DIGEST)
    .execute(pool)
    .await
    .expect("provider manifest is registered");
}

/// Registers an action manifest (`kind = 'action'`) the save gate resolves
/// template action names against. The upsert key is `(package, kind, name)`;
/// callers pass the package that owns the action, and the same row is updated
/// when the schema changes.
#[allow(dead_code)] // false positive: only graph save-gate test binaries register actions
pub(crate) async fn register_action(
    pool: &PgPool,
    package: &str,
    name: &str,
    inputs_schema: Value,
) {
    let schema_text = serde_json::to_string(&inputs_schema).expect("the schema serializes");
    sqlx::query(
        "insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest) \
         values ($1, 'action', $2, $3::jsonb, '{}'::jsonb, $4) \
         on conflict (package, kind, name) \
         do update set inputs_schema = excluded.inputs_schema, \
             outputs_schema = excluded.outputs_schema, updated_at = now()",
    )
    .bind(package)
    .bind(name)
    .bind(&schema_text)
    .bind(TEST_CONTENT_DIGEST)
    .execute(pool)
    .await
    .expect("action manifest is registered");
}

/// Like [`router_and_pool`], but against an already-migrated `pool` and with
/// a caller-supplied keyring — `tests/key_rotation.rs` builds two routers
/// with different keyrings against the same database to simulate a
/// deployment rotating its configured `URM_MASTER_KEY_V<N>` set between
/// requests.
#[allow(dead_code)] // false positive: unused by binaries that don't exercise rotation
pub(crate) fn router_with_keyring(pool: PgPool, keyring: urm_api::crypto::MasterKeyring) -> Router {
    let static_dir = tempfile::tempdir().expect("a temp dir can be created");
    urm_api::router(
        pool,
        static_dir.keep(),
        urm_api::auth::AuthState::stub(),
        Key::generate(),
        true,
        Arc::new(keyring),
    )
}

/// Starts a pre-auth session via `GET /api/auth/login` (never talks to the
/// issuer — PKCE/CSRF/nonce are generated locally) and returns its redirect
/// response, ready for [`csrf_and_cookie`].
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn start_login(router: &Router) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/login")
                .body(Body::empty())
                .expect("the request is well formed"),
        )
        .await
        .expect("the router is infallible")
}

/// Pulls the CSRF token (`state`, from the `authorize` redirect's Location)
/// and the session `Cookie` header value out of a `login` response.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) fn csrf_and_cookie(login_response: &Response) -> (String, String) {
    let location = login_response
        .headers()
        .get(LOCATION)
        .expect("a redirect carries a Location header")
        .to_str()
        .expect("Location is valid UTF-8")
        .to_owned();
    let csrf = url::Url::parse(&location)
        .expect("Location is a valid URL")
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("the authorize URL carries the CSRF token as `state`");
    let cookie = login_response
        .headers()
        .get(SET_COOKIE)
        .expect("login starts a session cookie")
        .to_str()
        .expect("Set-Cookie is valid UTF-8")
        .split(';')
        .next()
        .expect("Set-Cookie carries at least a name=value pair")
        .to_owned();
    (csrf, cookie)
}

/// Every plaintext secret value a test wants left sitting in the database
/// past its own assertions must carry this — the CI `secret-leak-gate` job
/// greps its `psql`-dumped table contents and the job's own
/// captured test log for exactly this string. A single shared marker here,
/// not a list of literals duplicated between Rust and the CI script.
#[allow(dead_code)] // false positive: unused by binaries that never plant a canary
pub(crate) const LEAK_CANARY_PREFIX: &str = "urm-leak-canary-";

/// Builds a unique plaintext value carrying [`LEAK_CANARY_PREFIX`] — for a
/// test whose secret value should still be readable (by CI's dump/log grep)
/// after the test itself has finished asserting on it.
#[allow(dead_code)] // false positive: unused by binaries that never plant a canary
pub(crate) fn leak_canary(label: &str) -> String {
    format!("{LEAK_CANARY_PREFIX}{label}-{}", unique_suffix())
}

/// Per-call uniqueness without pulling in a `uuid` dev-dependency — same
/// approach as `src/auth/mod.rs`'s own tests. The atomic counter is load-
/// bearing, not decorative: two `#[tokio::test]`s in the same binary run
/// concurrently on the same process id, and a CI VM's clock can be coarse
/// enough that two threads read the identical nanosecond timestamp — a
/// (nanos, pid) pair alone collided in exactly this way under
/// `quality:rust:coverage` (`secrets_crud.rs`'s `principal_subject_key`
/// unique-constraint violation). The counter guarantees uniqueness within a
/// process regardless of clock resolution; the pid still separates it from
/// other processes' counters, which restart at zero.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

    format!(
        "{:x}-{:x}-{:x}",
        SystemTime::now().duration_since(UNIX_EPOCH).expect("time moves forward").as_nanos(),
        std::process::id(),
        CALL_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Starts a pre-auth session via [`start_login`], then overwrites that
/// session row's `data` directly with a fabricated authenticated identity —
/// same effect `callback` has after `session.cycle_id()`, without needing a
/// reachable OIDC issuer. Returns the `Cookie` header value and the
/// fabricated principal's id.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn authenticated_cookie_and_principal(
    router: &Router,
    pool: &PgPool,
    role: &str,
) -> (String, sqlx::types::Uuid) {
    let login_response = start_login(router).await;
    let (csrf, cookie) = csrf_and_cookie(&login_response);

    let session_id: String = sqlx::query("select id from session where data ->> 'oidc_csrf' = $1")
        .bind(&csrf)
        .fetch_one(pool)
        .await
        .expect("login persisted exactly one session row for this CSRF token")
        .get("id");

    let subject = format!("test-{}", unique_suffix());
    let principal_id: sqlx::types::Uuid = sqlx::query_scalar(
        "insert into principal (subject, display_name, last_login_at,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values ($1, $1, now(),'http://oidc.invalid',array[$1],1,now(),1) \
         returning id",
    )
    .bind(&subject)
    .fetch_one(pool)
    .await
    .expect("principal insert succeeds");

    let group = format!("test-live-{principal_id}");
    sqlx::query("update principal set oidc_groups=array[$2] where id=$1")
        .bind(principal_id)
        .bind(&group)
        .execute(pool)
        .await
        .expect("verified group basis");
    sqlx::query(
        "insert into group_role_mapping(group_name,role_id) select $1,id from role where name=$2",
    )
    .bind(&group)
    .bind(role)
    .execute(pool)
    .await
    .expect("fixture role mapping");
    sqlx::query(
        "update session set data = jsonb_build_object('principal_id', $1::text) where id = $2",
    )
    .bind(principal_id.to_string())
    .bind(&session_id)
    .execute(pool)
    .await
    .expect("the session row is overwritten with an authenticated identity");

    (cookie, principal_id)
}

/// Like [`authenticated_cookie_and_principal`], for the common case where
/// only the cookie is needed.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn authenticated_cookie(router: &Router, pool: &PgPool, role: &str) -> String {
    authenticated_cookie_and_principal(router, pool, role).await.0
}

/// Sends one request through `router` and buffers its JSON body (or
/// [`Value::Null`] for an empty/non-JSON body).
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn request(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).expect("the body serializes"))
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// Sends one request with an optional `Authorization: Bearer <token>` header
/// and buffers its JSON body, returning the response headers as well so a
/// caller can assert `Mcp-Session-Id` and `WWW-Authenticate`.
#[allow(dead_code)] // false positive: only the MCP binary presents Bearer credentials
pub(crate) async fn request_bearer(
    router: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).expect("the body serializes"))
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, headers, json)
}

/// Issues an authenticated GET, asserts `200 OK` and returns the JSON body —
/// the `let (status, body) = request(...); assert_eq!(status, OK)` pair the
/// list tests repeat around every page request.
#[allow(dead_code)] // false positive: unused by binaries that don't read lists
pub(crate) async fn get_ok(router: &Router, path: &str, cookie: &str) -> Value {
    let (status, body) = request(router, "GET", path, Some(cookie), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Like [`request`], but returns the raw response body as text. The API's
/// error responses are `text/plain`, which [`request`] parses to
/// [`Value::Null`]; a test asserting an exact validation message needs the
/// bytes instead.
#[allow(dead_code)] // false positive: unused by binaries that don't read plain-text error bodies
pub(crate) async fn request_text(
    router: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value).expect("the body serializes"))
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Asserts a request with no session is rejected with `401` — the
/// `rbac::Guard::Unauthenticated` case every read route carries.
#[allow(dead_code)] // false positive: unused by binaries that don't pin 401
pub(crate) async fn assert_unauthorized(router: &Router, method: &str, path: &str) {
    let (status, _body) = request(router, method, path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Asserts an authenticated request that lacks the route's permission is
/// rejected with `403`.
#[allow(dead_code)] // false positive: unused by binaries that don't pin 403
pub(crate) async fn assert_forbidden(router: &Router, cookie: &str, method: &str, path: &str) {
    let (status, _body) = request(router, method, path, Some(cookie), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// Asserts an authenticated GET is rejected with `400` — the out-of-range
/// `q`/`offset` cases every paginated route pins.
#[allow(dead_code)] // false positive: unused by binaries that don't pin 400
pub(crate) async fn assert_bad_request(router: &Router, path: &str, cookie: &str) {
    let (status, body) = request(router, "GET", path, Some(cookie), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// `audit_event` is append-only (`migrations/0001_init.sql`'s
/// trigger), so callers scope this to a `target` unique to their test run,
/// never to a `count(*)`.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn audit_event_exists(pool: &PgPool, action: &str, target: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "select exists(select 1 from audit_event where action = $1 and target = $2)",
    )
    .bind(action)
    .bind(target)
    .fetch_one(pool)
    .await
    .expect("audit_event is readable")
}

/// `true` when the role catalogue still contains `name`.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn role_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("select exists(select 1 from role where name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("role is readable")
}

/// `true` if `secret` has a row named `name` — the write/no-write assertion
/// every `tests/secrets_crud.rs` and `tests/key_rotation.rs` case needs.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn secret_row_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("select exists(select 1 from secret where name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("secret is readable")
}

/// Like [`secret_row_exists`], for `tests/sources_crud.rs`.
#[allow(dead_code)] // false positive: unused by binaries that need only `database_url`
pub(crate) async fn source_row_exists(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("select exists(select 1 from source where name = $1)")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("source is readable")
}

/// Inserts a minimal `source` row and returns its id — the shared setup step
/// for every test that needs a real `source_id` to satisfy `account`'s and
/// `directory_group`'s foreign key (`migrations/0001_init.sql`).
#[allow(dead_code)] // false positive: unused by binaries that don't touch the people domain
pub(crate) async fn insert_source(pool: &PgPool, name: &str) -> sqlx::types::Uuid {
    sqlx::query("insert into source (name, kind) values ($1, $2) returning id")
        .bind(name)
        .bind("directory.ldap")
        .fetch_one(pool)
        .await
        .expect("inserting a source succeeds")
        .get("id")
}

/// Inserts a minimal `notify.smtp` source: the kind a grant's pinned notice
/// transport must have. Separate from [`insert_source`] (always
/// `directory.ldap`) so neither call site has to spell the kind.
#[allow(dead_code)] // false positive: unused by binaries that don't touch grant notices
pub(crate) async fn insert_notify_source(pool: &PgPool, name: &str) -> sqlx::types::Uuid {
    sqlx::query("insert into source (name, kind) values ($1, $2) returning id")
        .bind(name)
        .bind("notify.smtp")
        .fetch_one(pool)
        .await
        .expect("inserting a notify source succeeds")
        .get("id")
}

/// Like [`insert_source`], with a caller-supplied `config` — the person
/// linking cases in `tests/internal_sync.rs` need `person_match_key`/
/// `person_display_name_key` set per source.
#[allow(dead_code)] // false positive: unused by binaries that don't touch person linking
pub(crate) async fn insert_source_with_config(
    pool: &PgPool,
    name: &str,
    config: Value,
) -> sqlx::types::Uuid {
    let config_text = serde_json::to_string(&config).expect("the config serializes");
    sqlx::query("insert into source (name, kind, config) values ($1, $2, $3::jsonb) returning id")
        .bind(name)
        .bind("directory.ldap")
        .bind(&config_text)
        .fetch_one(pool)
        .await
        .expect("inserting a source succeeds")
        .get("id")
}

/// Sets `source.capabilities` directly — no `/api/sources` field exposes
/// this (docs/en/architecture.md: it is a worker-written cache, not part of the
/// admin-editable `config`), so `tests/people_crud.rs`'s capabilities-honesty
/// cases write it the same way the worker eventually will: straight SQL.
#[allow(dead_code)] // false positive: unused by binaries that don't touch capabilities
pub(crate) async fn set_source_capabilities(
    pool: &PgPool,
    source_id: sqlx::types::Uuid,
    capabilities: Value,
) {
    let capabilities_text = serde_json::to_string(&capabilities).expect("the value serializes");
    sqlx::query("update source set capabilities = $2::jsonb where id = $1")
        .bind(source_id)
        .bind(&capabilities_text)
        .execute(pool)
        .await
        .expect("updating capabilities succeeds");
}

/// Builds an `/internal/*` router against `pool`, with a fresh
/// [`test_keyring`] value — not the *same* `Arc` as [`router_and_pool`]'s
/// router, but the same key bytes, which is all AES-GCM decryption needs to
/// read a row that router's `/api/secrets` encrypted.
#[allow(dead_code)] // false positive: unused by binaries that don't exercise `/internal/*`
pub(crate) fn internal_router(pool: PgPool, token: &str) -> Router {
    urm_api::internal::router(
        pool,
        Arc::new(test_keyring()),
        urm_api::internal::InternalToken::from_value(Some(token))
            .expect("test token is well formed"),
        Arc::new(urm_api::auth::AuthState::stub()),
    )
}

/// Like [`internal_router`], but with `catalog_dir` supplied explicitly so
/// `POST /internal/catalog/sync` reads a test-controlled directory instead of
/// [`urm_api::DEFAULT_CATALOG_DIR`].
#[allow(dead_code)] // false positive: unused by binaries that don't exercise catalog sync
pub(crate) fn internal_router_with_catalog(
    pool: PgPool,
    token: &str,
    catalog_dir: impl AsRef<Path>,
) -> Router {
    urm_api::internal::router_with_catalog(
        pool,
        Arc::new(test_keyring()),
        urm_api::internal::InternalToken::from_value(Some(token))
            .expect("test token is well formed"),
        catalog_dir.as_ref().to_path_buf(),
        Arc::new(urm_api::auth::AuthState::stub()),
    )
}

/// Like [`request`], but sets `Authorization: Bearer <token>` instead of a
/// session cookie — `tests/internal_secrets.rs`'s `InternalGuard` is a bearer
/// token, unrelated to `tower-sessions`.
#[allow(dead_code)] // false positive: unused by binaries that don't exercise `/internal/*`
pub(crate) async fn request_with_bearer(
    router: &Router,
    path: &str,
    bearer: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = bearer {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// Like [`request_with_bearer`], but for a handler that takes a method and a
/// JSON body (`request_with_bearer` is GET-only) — `tests/internal_sync.rs`'s
/// `POST /internal/sync/people`.
#[allow(dead_code)] // false positive: unused by binaries that don't exercise `/internal/*` POSTs
pub(crate) async fn request_with_bearer_and_body(
    router: &Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder =
        Request::builder().method(method).uri(path).header(CONTENT_TYPE, "application/json");
    if let Some(token) = bearer {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = Body::from(serde_json::to_vec(&body).expect("the body serializes"));
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("the request is well formed"))
        .await
        .expect("the router is infallible");
    let status = response.status();
    let bytes =
        response.into_body().collect().await.expect("the body is fully buffered").to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, json)
}

/// A `tracing` writer that buffers every emitted line in memory, so a test
/// can install it as the process's subscriber and assert on captured text
/// afterward. Shared by `tests/auth_secret_logging.rs` and
/// `tests/internal_secrets.rs` — both prove a secret value never reaches a
/// log line by capturing real output rather than trusting the design.
#[derive(Clone, Default)]
#[allow(dead_code)] // false positive: unused by binaries that don't capture logs
pub(crate) struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    #[allow(dead_code)] // false positive: unused by binaries that don't capture logs
    pub(crate) fn as_string(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("no poisoned mutex")).into_owned()
    }
}

impl io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("no poisoned mutex").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
