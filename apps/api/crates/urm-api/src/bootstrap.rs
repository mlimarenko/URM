//! First-admin bootstrap.
//!
//! `settings::put_group_role_mappings` refuses any change that would leave no
//! `group_role_mapping` row joined to a role carrying `settings.manage` — so
//! the *last* admin mapping can never be removed. Nothing, however, creates
//! the *first* one: `migrations/0001_init.sql` seeds the role catalog
//! and not a single mapping, `auth::callback` refuses a login whose groups
//! resolve to no role, and the only endpoint that could add a mapping is
//! itself guarded by the permission that mapping would grant. A freshly
//! deployed stand is therefore locked out permanently, with no product
//! surface able to open it.
//!
//! This module closes that circle from the deployment's own desired state:
//! [`ADMIN_GROUP_ENV`] names the group that gets the `urm-admin` role, and
//! [`ensure_admin_group`] applies it once, at startup, **only while no group
//! grants `settings.manage` at all**. That predicate is deliberately the same
//! one the lockout guard uses rather than `count(*) = 0` on the table: a stand
//! whose only mapping is an `urm-readonly` group is just as locked out, and an
//! emptiness test would call it configured.
//!
//! The self-disabling condition is what separates a bootstrap from a back
//! door. Once any group grants `settings.manage`, the variable is inert: it
//! cannot re-point the admin role at a different group, cannot restore a
//! mapping an administrator deliberately removed, and cannot be used to grant
//! access to a running installation. Changing who administers URM is the
//! settings API's job, under audit, by someone who already holds the
//! permission.
//!
//! The write leaves an `audit_event` like every other mapping change, with a
//! null `actor_principal_id` — the column is nullable and no principal exists
//! at startup. A null actor in that table means exactly this: the system
//! itself, before anyone could log in.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
};

use sqlx::PgPool;

use crate::rbac::{Permission as _, SettingsManage};

/// Environment variable naming the group that receives the `urm-admin` role when
/// — and only when — no group grants `settings.manage` yet.
///
/// Unset or blank means "do not bootstrap", which is only ever right for a
/// deployment that inherits an already-administered database — a restore, or
/// a second replica. Every deployment that can be installed from empty sets
/// it: the local compose stack to the group `urm-admin`, other deployments to
/// their own group names. The compose stand had exactly the same lockout until
/// this existed; it was not seeding a mapping of its own.
pub const ADMIN_GROUP_ENV: &str = "URM_BOOTSTRAP_ADMIN_GROUP";

/// The role granted by the bootstrap. Seeded by
/// `migrations/0001_init.sql`; it is the only role in `ROLE_PRIORITY`
/// that carries `settings.manage`, which is the permission the lockout is
/// about.
pub const ADMIN_ROLE: &str = "urm-admin";

/// `action` written to `audit_event`. Distinct from the settings API's
/// `settings.group_role_mapping.set` on purpose: this row has no actor, and a
/// reader must be able to tell "the system opened the installation" from "an
/// administrator changed a mapping".
pub const AUDIT_ACTION: &str = "settings.group_role_mapping.bootstrap";

/// What [`ensure_admin_group`] did, so the caller can say it out loud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// [`ADMIN_GROUP_ENV`] was unset or blank.
    NotRequested,
    /// Some group already grants `settings.manage`; the variable is inert.
    AlreadyAdministered,
    /// The named group was granted [`ADMIN_ROLE`].
    Granted {
        /// The group that now carries the role.
        group: String,
    },
}

/// Why a requested bootstrap could not be applied.
#[derive(Debug)]
pub enum BootstrapError {
    /// The group name carries `=`, which is the separator
    /// `settings.group_role_mapping.set` uses inside an `audit_event.target`.
    /// Rejected here for the same reason `validate_desired_mappings` rejects
    /// it there: an audit target must stay unambiguous.
    GroupNameContainsEquals(String),
    /// The `urm-admin` role is missing from the `role` catalog. Migrations seed
    /// it, so this means the database is not the one this binary expects —
    /// worth refusing to start over, not worth papering over.
    RoleMissing,
    /// The database refused the read or the write.
    Database(sqlx::Error),
}

impl Display for BootstrapError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::GroupNameContainsEquals(group) => {
                write!(f, "{ADMIN_GROUP_ENV} must not contain `=`, got `{group}`")
            }
            Self::RoleMissing => write!(
                f,
                "role `{ADMIN_ROLE}` is absent from the role catalog seeded by migrations"
            ),
            Self::Database(source) => write!(f, "bootstrap database operation failed: {source}"),
        }
    }
}

impl Error for BootstrapError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Database(source) => Some(source),
            Self::GroupNameContainsEquals(_) | Self::RoleMissing => None,
        }
    }
}

/// Reads [`ADMIN_GROUP_ENV`], treating blank as absent.
#[must_use]
pub fn admin_group() -> Option<String> {
    admin_group_from(std::env::var(ADMIN_GROUP_ENV).ok().as_deref())
}

/// Resolves the requested group from `value`, treating blank — including
/// whitespace only — as absent, and trimming what remains.
#[must_use]
pub fn admin_group_from(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|group| !group.is_empty()).map(ToOwned::to_owned)
}

/// Grants [`ADMIN_ROLE`] to `group` when no group grants `settings.manage`.
///
/// Idempotent and self-disabling: on every start after the first, and on any
/// installation that already has an administrator, this is a single `select`
/// and no write. Passing `None` skips it entirely.
///
/// The whole operation is one transaction, so two replicas starting at once
/// cannot leave a half-applied mapping; the `on conflict` clause covers the
/// case where the group already exists with a lesser role, which is a locked
/// out stand just the same.
///
/// # Errors
///
/// Returns [`BootstrapError`] when the group name is unusable as an audit
/// target, when the `urm-admin` role is absent from the catalog, or when the
/// database refuses the transaction.
pub async fn ensure_admin_group(
    pool: &PgPool,
    group: Option<&str>,
) -> Result<Outcome, BootstrapError> {
    let Some(group) = group else {
        return Ok(Outcome::NotRequested);
    };
    if group.contains('=') {
        return Err(BootstrapError::GroupNameContainsEquals(group.to_owned()));
    }

    let mut tx = pool.begin().await.map_err(BootstrapError::Database)?;

    let locked_out: bool = sqlx::query_scalar(
        "select not exists ( \
           select 1 from group_role_mapping \
           join role_permission on role_permission.role_id = group_role_mapping.role_id \
           join permission on permission.id = role_permission.permission_id \
           where permission.name = $1 \
         )",
    )
    .bind(SettingsManage::NAME)
    .fetch_one(&mut *tx)
    .await
    .map_err(BootstrapError::Database)?;

    if !locked_out {
        tx.rollback().await.map_err(BootstrapError::Database)?;
        return Ok(Outcome::AlreadyAdministered);
    }

    let role_id: Option<sqlx::types::Uuid> =
        sqlx::query_scalar("select id from role where name = $1")
            .bind(ADMIN_ROLE)
            .fetch_optional(&mut *tx)
            .await
            .map_err(BootstrapError::Database)?;
    let Some(role_id) = role_id else {
        return Err(BootstrapError::RoleMissing);
    };

    sqlx::query(
        "insert into group_role_mapping (group_name, role_id) values ($1, $2) \
         on conflict (group_name) do update set role_id = excluded.role_id",
    )
    .bind(group)
    .bind(role_id)
    .execute(&mut *tx)
    .await
    .map_err(BootstrapError::Database)?;

    sqlx::query(
        "insert into audit_event (actor_principal_id, action, target) values (null, $1, $2)",
    )
    .bind(AUDIT_ACTION)
    .bind(format!("{group}={ADMIN_ROLE}"))
    .execute(&mut *tx)
    .await
    .map_err(BootstrapError::Database)?;

    tx.commit().await.map_err(BootstrapError::Database)?;

    Ok(Outcome::Granted { group: group.to_owned() })
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::{
        ADMIN_ROLE, AUDIT_ACTION, BootstrapError, Outcome, admin_group_from, ensure_admin_group,
    };

    /// Every assertion here turns on a predicate over the **whole**
    /// `group_role_mapping` table ("does any group grant `settings.manage`"),
    /// so the shared database the rest of the suite migrates once cannot be
    /// used: a concurrent test seeding an admin mapping would make this one
    /// see an already-administered installation and pass vacuously — the
    /// worst kind of green. Each test therefore creates, migrates and drops
    /// its own database. A leaked `urm_bootstrap_test_*` database means a
    /// test panicked before its cleanup, and says which run.
    struct Scratch {
        maintenance: PgPool,
        name: String,
        pool: PgPool,
    }

    impl Scratch {
        async fn create() -> Self {
            let base = std::env::var("URM_API_DATABASE_URL")
                .expect("URM_API_DATABASE_URL must point at a reachable Postgres for this test");
            let (prefix, _database) =
                base.rsplit_once('/').expect("a Postgres URL carries a database path segment");
            let name = format!("urm_bootstrap_test_{}", uuid::Uuid::new_v4().simple());

            let maintenance = PgPool::connect(&base).await.expect("the base database is reachable");
            // Not a bind parameter: `create database` takes none. The
            // `AssertSqlSafe` audit sqlx demands is `name` itself — built two
            // lines up from a fixed prefix and a UUID, with
            // no caller input anywhere in it.
            sqlx::query(sqlx::AssertSqlSafe(format!("create database \"{name}\"")))
                .execute(&maintenance)
                .await
                .expect("the test role may create a database");

            let pool = crate::connect(&format!("{prefix}/{name}"))
                .await
                .expect("migrations apply to a fresh database");
            Self { maintenance, name, pool }
        }

        async fn drop_database(self) {
            let Self { maintenance, name, pool } = self;
            pool.close().await;
            // Same audit as `create database` above: `name` is this
            // process's own generated identifier, never caller input.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "drop database if exists \"{name}\" with (force)"
            )))
            .execute(&maintenance)
            .await
            .expect("the scratch database can be dropped");
        }
    }

    #[tokio::test]
    async fn concurrent_scratch_databases_are_independent() {
        let (first, second) = tokio::join!(Scratch::create(), Scratch::create());
        let distinct = first.name != second.name;
        first.drop_database().await;
        second.drop_database().await;
        assert!(distinct, "concurrent bootstrap fixtures must own distinct databases");
    }

    async fn role_of(pool: &PgPool, group: &str) -> Option<String> {
        sqlx::query_scalar(
            "select role.name from group_role_mapping \
             join role on role.id = group_role_mapping.role_id \
             where group_role_mapping.group_name = $1",
        )
        .bind(group)
        .fetch_optional(pool)
        .await
        .expect("group_role_mapping is readable")
    }

    async fn audit_targets(pool: &PgPool) -> Vec<String> {
        sqlx::query_scalar("select target from audit_event where action = $1 order by occurred_at")
            .bind(AUDIT_ACTION)
            .fetch_all(pool)
            .await
            .expect("audit_event is readable")
    }

    #[test]
    fn an_absent_variable_requests_no_bootstrap() {
        assert_eq!(admin_group_from(None), None);
    }

    #[test]
    fn a_blank_variable_requests_no_bootstrap() {
        assert_eq!(admin_group_from(Some("   ")), None);
    }

    #[test]
    fn a_group_name_is_trimmed() {
        assert_eq!(admin_group_from(Some("  urm-admin\n")), Some("urm-admin".to_owned()));
    }

    /// The whole point, stated as the symptom it removes: on a freshly
    /// migrated installation a member of the named group resolves to no role
    /// at all — which is the `403` in `auth::callback` — and afterwards
    /// resolves to `urm-admin`, through the very function login calls.
    #[tokio::test]
    async fn a_locked_out_installation_is_opened_for_the_named_group() {
        let scratch = Scratch::create().await;
        let groups = vec!["urm-admin".to_owned()];

        let before = crate::auth::principal::resolve_role(&scratch.pool, &groups)
            .await
            .expect("the resolution query runs");
        assert_eq!(
            before,
            crate::auth::principal::RoleResolution::Unmapped,
            "a freshly migrated database maps no group to a role"
        );

        let outcome = ensure_admin_group(&scratch.pool, Some("urm-admin"))
            .await
            .expect("the bootstrap applies to a locked out installation");

        // The behavioural assertion first, deliberately: it is the symptom
        // (`403` at login) and must be what fails when the bootstrap is
        // removed, rather than a disagreement about a return value.
        let after = crate::auth::principal::resolve_role(&scratch.pool, &groups)
            .await
            .expect("the resolution query runs");
        assert_eq!(
            after,
            crate::auth::principal::RoleResolution::Granted(ADMIN_ROLE.to_owned()),
            "login now resolves a role for this group"
        );
        assert_eq!(outcome, Outcome::Granted { group: "urm-admin".to_owned() });
        assert_eq!(audit_targets(&scratch.pool).await, vec!["urm-admin=urm-admin".to_owned()]);

        scratch.drop_database().await;
    }

    /// The test that separates a bootstrap from a back door: while any group
    /// administers the installation, the variable cannot grant the role to
    /// anyone else, however it is set.
    #[tokio::test]
    async fn it_is_inert_once_any_group_administers() {
        let scratch = Scratch::create().await;
        ensure_admin_group(&scratch.pool, Some("urm-admin"))
            .await
            .expect("the first bootstrap applies");

        let outcome = ensure_admin_group(&scratch.pool, Some("someone-else"))
            .await
            .expect("a second call is a read, not a failure");

        assert_eq!(outcome, Outcome::AlreadyAdministered);
        assert_eq!(role_of(&scratch.pool, "someone-else").await, None, "no second admin appeared");
        assert_eq!(role_of(&scratch.pool, "urm-admin").await, Some(ADMIN_ROLE.to_owned()));
        assert_eq!(
            audit_targets(&scratch.pool).await,
            vec!["urm-admin=urm-admin".to_owned()],
            "an inert call writes nothing to the audit trail"
        );

        scratch.drop_database().await;
    }

    /// An installation whose only mapping grants a role *without*
    /// `settings.manage` is locked out exactly as an empty one is, so the
    /// bootstrap must still fire — and must raise that same group rather than
    /// fail on its unique `group_name`.
    #[tokio::test]
    async fn a_group_mapped_to_a_lesser_role_is_raised() {
        let scratch = Scratch::create().await;
        sqlx::query(
            "insert into group_role_mapping (group_name, role_id) \
             select $1, id from role where name = 'urm-readonly'",
        )
        .bind("urm-admin")
        .execute(&scratch.pool)
        .await
        .expect("the urm-readonly role is seeded by migrations");

        let outcome = ensure_admin_group(&scratch.pool, Some("urm-admin"))
            .await
            .expect("the bootstrap applies");

        assert_eq!(outcome, Outcome::Granted { group: "urm-admin".to_owned() });
        assert_eq!(role_of(&scratch.pool, "urm-admin").await, Some(ADMIN_ROLE.to_owned()));

        scratch.drop_database().await;
    }

    #[tokio::test]
    async fn an_unrequested_bootstrap_writes_nothing() {
        let scratch = Scratch::create().await;

        let outcome =
            ensure_admin_group(&scratch.pool, None).await.expect("skipping is not a failure");

        assert_eq!(outcome, Outcome::NotRequested);
        let mappings: i64 = sqlx::query_scalar("select count(*) from group_role_mapping")
            .fetch_one(&scratch.pool)
            .await
            .expect("group_role_mapping is readable");
        assert_eq!(mappings, 0);

        scratch.drop_database().await;
    }

    #[tokio::test]
    async fn a_group_name_that_would_blur_an_audit_target_is_refused() {
        let scratch = Scratch::create().await;

        let error = ensure_admin_group(&scratch.pool, Some("group=admin"))
            .await
            .expect_err("`=` is refused before anything is written");

        assert!(matches!(error, BootstrapError::GroupNameContainsEquals(_)), "{error:?}");
        let mappings: i64 = sqlx::query_scalar("select count(*) from group_role_mapping")
            .fetch_one(&scratch.pool)
            .await
            .expect("group_role_mapping is readable");
        assert_eq!(mappings, 0);

        scratch.drop_database().await;
    }
}
