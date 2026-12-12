use axum::{
    http::{StatusCode, header::LOCATION},
    response::IntoResponse as _,
};
use sqlx::PgPool;

use super::super::{AuthError, role_for_login};
use super::{ROLE_PRIORITY, RoleResolution, resolve_role};

#[test]
fn execution_authority_rejects_incomplete_and_blank_columns() {
    use super::ExecutionAuthority;
    let id = uuid::Uuid::new_v4();
    assert!(matches!(
        ExecutionAuthority::from_columns(None, None),
        Ok(ExecutionAuthority::Principal)
    ));
    assert!(ExecutionAuthority::from_columns(Some(id), None).is_err());
    assert!(ExecutionAuthority::from_columns(None, Some(vec!["runs.start".into()])).is_err());
    assert!(ExecutionAuthority::from_columns(Some(id), Some(vec![])).is_err());
    assert!(ExecutionAuthority::from_columns(Some(id), Some(vec![" ".into()])).is_err());
}

#[tokio::test]
async fn execution_authority_intersects_ceiling_live_token_and_principal() {
    use super::{AuthorizationContext, ExecutionAuthority, resolve_execution_authorization};
    let pool = pool().await;
    let mut tx = pool.begin().await.unwrap();
    let subject = format!("authority-{}", uuid::Uuid::new_v4());
    let principal: uuid::Uuid = sqlx::query_scalar("insert into principal(subject,display_name,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values($1,$1,'issuer',array[$1],1,now(),1) returning id")
        .bind(&subject).fetch_one(&mut *tx).await.unwrap();
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name='urm-admin'")
        .bind(&subject).execute(&mut *tx).await.unwrap();
    let token: uuid::Uuid = sqlx::query_scalar("insert into api_token(principal_id,name,token_hash,permissions) values($1,'test',$2,array['runs.start','sources.manage']) returning id")
        .bind(principal).bind(uuid::Uuid::new_v4().as_bytes().as_slice()).fetch_one(&mut *tx).await.unwrap();
    let context = AuthorizationContext { issuer: Some("issuer"), local_enabled: false };
    let authority = ExecutionAuthority::ApiToken {
        token_id: token,
        permission_ceiling: vec!["runs.start".into()],
    };
    let actor = resolve_execution_authorization(&mut *tx, context, principal, &authority)
        .await
        .unwrap()
        .unwrap();
    assert!(actor.holds("runs.start"));
    assert!(!actor.holds("sources.manage"));
    let other_subject = format!("authority-other-{}", uuid::Uuid::new_v4());
    let other: uuid::Uuid = sqlx::query_scalar("insert into principal(subject,display_name,oidc_issuer,oidc_groups,oidc_issued_at,authorization_verified_at,evidence_revision) values($1,$1,'issuer',array[$1],1,now(),1) returning id")
        .bind(&other_subject).fetch_one(&mut *tx).await.unwrap();
    assert!(
        resolve_execution_authorization(&mut *tx, context, other, &authority)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        resolve_execution_authorization(
            &mut *tx,
            AuthorizationContext { issuer: Some("other"), local_enabled: false },
            principal,
            &authority
        )
        .await
        .unwrap()
        .is_none()
    );
    sqlx::query("delete from group_role_mapping where group_name=$1")
        .bind(&subject)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        !resolve_execution_authorization(&mut *tx, context, principal, &authority)
            .await
            .unwrap()
            .unwrap()
            .holds("runs.start")
    );
    sqlx::query("insert into group_role_mapping(group_name,role_id) select $1,id from role where name='urm-admin'")
        .bind(&subject).execute(&mut *tx).await.unwrap();
    sqlx::query("update api_token set permissions=array['sources.manage'] where id=$1")
        .bind(token)
        .execute(&mut *tx)
        .await
        .unwrap();
    let actor = resolve_execution_authorization(&mut *tx, context, principal, &authority)
        .await
        .unwrap()
        .unwrap();
    assert!(!actor.holds("runs.start"));
    sqlx::query("update api_token set expires_at=now()-interval '1 second' where id=$1")
        .bind(token)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        resolve_execution_authorization(&mut *tx, context, principal, &authority)
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("update api_token set expires_at=null,revoked_at=now() where id=$1")
        .bind(token)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        resolve_execution_authorization(&mut *tx, context, principal, &authority)
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
}

/// A dedicated pool for this module's tests, migrated the same way
/// `tests/rbac_domain_migration.rs` migrates its own —
/// `URM_API_DATABASE_URL` must point at a reachable Postgres.
async fn pool() -> PgPool {
    let database_url = std::env::var("URM_API_DATABASE_URL")
        .expect("URM_API_DATABASE_URL must be set to run auth::resolve_role_tests");
    crate::connect(&database_url).await.expect("migrations apply")
}

/// Inserts a `group_role_mapping` row for a fresh, randomly-named group
/// mapped to `role_name`, returning the group name. Random names avoid
/// collisions with other tests or concurrent runs against the same
/// database — `group_role_mapping.group_name` is unique.
async fn seed_mapping(pool: &PgPool, role_name: &str) -> String {
    let group_name = format!("test-{role_name}-{}", uuid_v4_like());
    sqlx::query(
        "insert into group_role_mapping (group_name, role_id) \
         select $1, id from role where name = $2",
    )
    .bind(&group_name)
    .bind(role_name)
    .execute(pool)
    .await
    .expect("role exists in the catalog");
    group_name
}

async fn seed_custom_role(pool: &PgPool, label: &str, permission: &str) -> String {
    let name = format!("test-custom-{label}-{}", uuid_v4_like());
    sqlx::query("insert into role (name) values ($1)")
        .bind(&name)
        .execute(pool)
        .await
        .expect("custom role insert succeeds");
    sqlx::query(
        "insert into role_permission (role_id, permission_id) \
         select r.id, p.id from role r join permission p on p.name = $2 where r.name = $1",
    )
    .bind(&name)
    .bind(permission)
    .execute(pool)
    .await
    .expect("custom role gets its own permission set");
    name
}

async fn remove_custom_role(pool: &PgPool, name: &str) {
    sqlx::query(
        "delete from group_role_mapping where role_id = (select id from role where name = $1)",
    )
    .bind(name)
    .execute(pool)
    .await
    .expect("remove only this role's group mappings");
    sqlx::query("delete from role where name = $1")
        .bind(name)
        .execute(pool)
        .await
        .expect("remove only this custom role");
}

/// A unique suffix without pulling in a `uuid` dev-dependency just for
/// test fixture naming. The process-local counter is what makes it unique
/// under parallel tests: two threads can read the same coarse clock value,
/// and the first run against a reused database then dies on
/// `group_role_mapping_group_name_key` (URM-137).
fn uuid_v4_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "{:x}-{:x}-{:x}",
        SystemTime::now().duration_since(UNIX_EPOCH).expect("time moves forward").as_nanos(),
        std::process::id(),
        sequence
    )
}

#[tokio::test]
async fn returns_none_when_no_group_is_mapped() {
    let pool = pool().await;
    let role =
        resolve_role(&pool, &["test-unmapped-group".to_owned()]).await.expect("the query succeeds");
    assert_eq!(role, RoleResolution::Unmapped);
}

#[tokio::test]
async fn returns_the_mapped_role_for_a_single_matching_group() {
    let pool = pool().await;
    let group = seed_mapping(&pool, "urm-operator").await;
    let role = resolve_role(&pool, &[group]).await.expect("the query succeeds");
    assert_eq!(role, RoleResolution::Granted("urm-operator".to_owned()));
}

#[tokio::test]
async fn prefers_the_most_privileged_role_among_several_matched_groups() {
    let pool = pool().await;
    let operator_group = seed_mapping(&pool, "urm-operator").await;
    let admin_group = seed_mapping(&pool, "urm-admin").await;
    let auditor_group = seed_mapping(&pool, "urm-readonly").await;

    let role = resolve_role(&pool, &[operator_group, auditor_group, admin_group])
        .await
        .expect("the query succeeds");

    assert_eq!(role, RoleResolution::Granted("urm-admin".to_owned()));
}

/// The `groups` claim is matched as a flat name (an identity-provider
/// group mapper typically ships flat names, not path-form ones) — a
/// leading `/` must not match by accident, e.g. through prefix or
/// path-aware comparison.
#[tokio::test]
async fn a_leading_slash_does_not_match_the_flat_group_name() {
    let pool = pool().await;
    let group = seed_mapping(&pool, "urm-operator").await;
    let path_form = format!("/{group}");

    let role = resolve_role(&pool, &[path_form]).await.expect("the query succeeds");

    assert_eq!(
        role,
        RoleResolution::Unmapped,
        "a path-form group name must not match its flat-name mapping row"
    );
}

#[tokio::test]
async fn two_distinct_custom_roles_refuse_login_in_either_group_order() {
    let pool = pool().await;
    let first_role = seed_custom_role(&pool, "first", "schedules.manage").await;
    let second_role = seed_custom_role(&pool, "second", "audit.read").await;
    let first_group = seed_mapping(&pool, &first_role).await;
    let second_group = seed_mapping(&pool, &second_role).await;

    let first_order = resolve_role(&pool, &[first_group.clone(), second_group.clone()]).await;
    let reverse_order = resolve_role(&pool, &[second_group, first_group]).await;
    // Clean both unique fixtures BEFORE asserting the outcome, so even a
    // RED test cannot leave custom roles in the reused database.
    remove_custom_role(&pool, &first_role).await;
    remove_custom_role(&pool, &second_role).await;

    assert_eq!(first_order.expect("query succeeds"), RoleResolution::Ambiguous);
    assert_eq!(reverse_order.expect("query succeeds"), RoleResolution::Ambiguous);
}

#[tokio::test]
async fn one_custom_role_stays_usable_even_when_two_groups_map_to_it() {
    let pool = pool().await;
    let role = seed_custom_role(&pool, "single", "schedules.manage").await;
    let first_group = seed_mapping(&pool, &role).await;
    let second_group = seed_mapping(&pool, &role).await;
    let one_group = resolve_role(&pool, std::slice::from_ref(&first_group)).await;
    let same_role_twice = resolve_role(&pool, &[first_group, second_group]).await;
    remove_custom_role(&pool, &role).await;

    assert_eq!(one_group.expect("query succeeds"), RoleResolution::Granted(role.clone()));
    assert_eq!(same_role_twice.expect("query succeeds"), RoleResolution::Granted(role));
}

#[tokio::test]
async fn a_builtin_role_keeps_its_priority_when_a_custom_group_also_matches() {
    let pool = pool().await;
    let custom_role = seed_custom_role(&pool, "mixed", "schedules.manage").await;
    let custom_group = seed_mapping(&pool, &custom_role).await;
    let admin_group = seed_mapping(&pool, "urm-admin").await;
    let first = resolve_role(&pool, &[custom_group.clone(), admin_group.clone()]).await;
    let reverse = resolve_role(&pool, &[admin_group.clone(), custom_group]).await;
    remove_custom_role(&pool, &custom_role).await;
    sqlx::query("delete from group_role_mapping where group_name = $1")
        .bind(&admin_group)
        .execute(&pool)
        .await
        .expect("remove this test's built-in mapping");

    assert_eq!(first.expect("query succeeds"), RoleResolution::Granted("urm-admin".to_owned()));
    assert_eq!(reverse.expect("query succeeds"), RoleResolution::Granted("urm-admin".to_owned()));
}

#[tokio::test]
async fn ambiguous_role_refusal_has_the_same_generic_redirect_as_no_mapping() {
    let ambiguous = role_for_login(RoleResolution::Ambiguous)
        .expect_err("ambiguity is refused")
        .into_response();
    let unmapped = AuthError::NoRoleMapped.into_response();
    assert_eq!(ambiguous.status(), StatusCode::SEE_OTHER);
    assert_eq!(ambiguous.status(), unmapped.status());
    assert_eq!(ambiguous.headers().get(LOCATION), unmapped.headers().get(LOCATION));
    assert_eq!(
        ambiguous.headers().get(LOCATION).and_then(|value| value.to_str().ok()),
        Some("/?auth=denied")
    );
    let body = axum::body::to_bytes(ambiguous.into_body(), usize::MAX)
        .await
        .expect("redirect body is readable");
    assert!(body.is_empty(), "the redirect must not reveal role/group names");
}

#[tokio::test]
async fn a_database_failure_is_not_disguised_as_a_role_refusal() {
    let pool = pool().await;
    pool.close().await; // Only this test's pool: the shared Postgres stays up.
    let error = resolve_role(&pool, &["synthetic-group".to_owned()])
        .await
        .map_err(AuthError::Database)
        .expect_err("closed pool");
    assert!(matches!(&error, AuthError::Database(_)));
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(response.headers().get(LOCATION).is_none(), "DB errors cannot look like a denial");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the generic error body is readable");
    assert_eq!(std::str::from_utf8(&body).expect("response body is UTF-8"), "internal error");
}

#[tokio::test]
async fn empty_groups_are_unmapped_without_a_database_query() {
    let pool = pool().await;
    pool.close().await;
    assert_eq!(
        resolve_role(&pool, &[]).await.expect("empty groups need no database"),
        RoleResolution::Unmapped
    );
}

/// Read every role seed statement without depending on migration case,
/// whitespace or the order of the seed values. Unsupported role insert
/// shapes fail loudly instead of silently removing a future built-in role
/// from the priority check. Custom roles created by tests aren't seeds.
fn without_block_comments(sql: &str) -> String {
    let mut result = String::new();
    let mut remaining = sql;
    while let Some(start) = remaining.find("/*") {
        result.push_str(&remaining[..start]);
        let after_start = &remaining[start + 2..];
        let end = after_start.find("*/").expect("migration block comment must be closed");
        remaining = &after_start[end + 2..];
    }
    result.push_str(remaining);
    result
}

fn renamed_role(statement: &str) -> Option<(String, String)> {
    let compact = statement
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if !compact.starts_with("updaterolesetname=") {
        return None;
    }
    let names = statement.split('\'').skip(1).step_by(2).collect::<Vec<_>>();
    match names.as_slice() {
        [next, previous] => Some(((*next).to_owned(), (*previous).to_owned())),
        _ => None,
    }
}

fn role_names_after(sql: &str, mut names: Vec<String>) -> Vec<String> {
    // Strip line comments first: a comment such as the documented path
    // `/internal/*` is not the start of a block comment (migration 0004).
    let without_line_comments = sql
        .lines()
        .map(|line| line.split_once("--").map_or(line, |(sql, _)| sql))
        .collect::<Vec<_>>()
        .join("\n");
    let without_comments = without_block_comments(&without_line_comments);
    for statement in without_comments.split(';') {
        let compact = statement
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        let insert_count = compact.match_indices("insertinto").count();
        for (insert_at, _) in compact.match_indices("insertinto") {
            let target = &compact[insert_at + "insertinto".len()..];
            let table_end = [target.find('('), target.find("values"), target.find("select")]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(target.len());
            let table =
                target[..table_end].rsplit('.').next().unwrap_or_default().trim_matches('"');
            if table != "role" {
                continue; // role_permission is a different table.
            }
            assert!(
                insert_count == 1
                    && !compact.contains("$$")
                    && target[table_end..].starts_with("(name)values"),
                "a new role seed syntax must update this priority check"
            );
            let lowercase = statement.to_ascii_lowercase();
            let (_, values) = statement.split_at(
                lowercase.rfind("values").expect("role seed has VALUES") + "values".len(),
            );
            names.extend(values.split('\'').skip(1).step_by(2).map(str::to_owned));
        }
        if let Some((next, previous)) = renamed_role(statement)
            && let Some(name) = names.iter_mut().find(|name| **name == previous)
        {
            *name = next;
        }
    }
    names
}

fn roles_seeded_by(sql: &str) -> Vec<String> {
    role_names_after(sql, Vec::new())
}

#[test]
fn role_seed_scan_covers_later_statements_and_ignores_role_permissions() {
    let sql = "INSERT INTO role (name) VALUES ('urm-admin'); \
               insert into role(name) values ('viewer'); \
               INSERT INTO role_permission (role_id) VALUES ('not-a-role');";
    assert_eq!(roles_seeded_by(sql), ["urm-admin".to_owned(), "viewer".to_owned()]);
    for seed in [
        "/* add built-in */ INSERT INTO role (name) VALUES ('viewer');",
        "INSERT INTO public.role (name) VALUES ('viewer');",
        "INSERT INTO \"role\" (name) VALUES ('viewer');",
        "WITH one AS (SELECT 1) INSERT INTO role (name) VALUES ('viewer');",
    ] {
        assert_eq!(roles_seeded_by(seed), ["viewer".to_owned()], "role seed shape: {seed}");
    }
    assert!(
        roles_seeded_by("/* INSERT INTO role (name) VALUES ('ghost'); */").is_empty(),
        "a commented-out role is not a seed"
    );
    assert_eq!(
        roles_seeded_by(
            "-- /internal/* is a route, not a block comment\nINSERT INTO role (name) VALUES ('viewer');"
        ),
        ["viewer".to_owned()]
    );
}

#[test]
#[should_panic(expected = "a new role seed syntax must update this priority check")]
fn role_seed_scan_refuses_a_columnless_insert() {
    roles_seeded_by("INSERT INTO public.role VALUES ('viewer');");
}

#[test]
#[should_panic(expected = "a new role seed syntax must update this priority check")]
fn role_seed_scan_refuses_a_data_modifying_cte() {
    roles_seeded_by(
        "WITH x AS (INSERT INTO permission (name) VALUES ('p') RETURNING id) \
         INSERT INTO role (name) VALUES ('viewer');",
    );
}

#[test]
#[should_panic(expected = "a new role seed syntax must update this priority check")]
fn role_seed_scan_refuses_a_procedural_role_insert() {
    roles_seeded_by(
        "CREATE FUNCTION seed() RETURNS void AS $$ BEGIN INSERT INTO role (name) VALUES ('viewer'); END $$ LANGUAGE plpgsql;",
    );
}

#[test]
fn role_seed_scan_applies_renames_from_later_migrations() {
    let sql = "insert into role (name) values ('admin'), ('auditor'), ('operator'); \
               update role set name = 'urm-admin' where name = 'admin'; \
               update role set name = 'urm-readonly' where name = 'auditor'; \
               update role set name = 'urm-operator' where name = 'operator';";
    assert_eq!(
        roles_seeded_by(sql),
        ["urm-admin".to_owned(), "urm-readonly".to_owned(), "urm-operator".to_owned()]
    );
}

/// Compare the built-in roles seeded by *all* migrations with login
/// priority, not every row in the shared database. Other integration tests
/// legitimately insert custom roles; a second run must ignore those rows
/// without losing the guard against a future migration adding a role.
#[tokio::test]
async fn role_priority_covers_the_builtin_migration_roles() {
    let pool = pool().await;
    let mut seeded = Vec::new();
    for migration in crate::MIGRATOR.iter() {
        seeded = role_names_after(migration.sql.as_str(), seeded);
    }
    assert!(!seeded.is_empty(), "migrations must seed built-in roles");
    let mut ranked = ROLE_PRIORITY.iter().map(ToString::to_string).collect::<Vec<_>>();
    seeded.sort_unstable();
    ranked.sort_unstable();
    assert_eq!(seeded, ranked, "login priority must cover the built-in role set");

    for name in seeded {
        let exists: bool = sqlx::query_scalar("select exists(select 1 from role where name = $1)")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("role table is readable");
        assert!(exists, "the migration's built-in role `{name}` must exist");
    }
}
