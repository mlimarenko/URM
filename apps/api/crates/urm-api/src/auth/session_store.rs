//! Postgres-backed [`SessionStore`], hand-rolled instead of pulling
//! `tower-sessions-sqlx-store`: that crate depends on `sqlx 0.8`, a distinct
//! major version from the `sqlx 0.9` pinned for this crate, so its
//! `PgPool` is not the same type as ours and cannot be handed to it
//! directly. The store itself is a handful of queries against one table
//! (`migrations/0001_init.sql`), not enough surface to justify carrying
//! two `sqlx` majors instead.

use async_trait::async_trait;
use sqlx::{PgPool, Row as _};
use time::OffsetDateTime;
use tower_sessions::session::{Id, Record};
use tower_sessions::session_store::{self, Error, Result};

#[derive(Debug, Clone)]
pub struct PgSessionStore {
    pool: PgPool,
}

impl PgSessionStore {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl session_store::SessionStore for PgSessionStore {
    /// Inserts a session under a fresh [`Id`], regenerating it on collision.
    ///
    /// The trait's default `create` merely warns and calls `save`,
    /// which would silently overwrite an existing session on an `Id` clash
    /// instead of detecting it — this insert only succeeds when the id is
    /// actually unused.
    ///
    /// Nothing else in this crate deletes expired rows (`load` only filters
    /// them out of its `select`), so every call opportunistically reaps them
    /// first — bounded by the `expiry_date` index from
    /// `migrations/0001_init.sql`. This reaps rows that have *already*
    /// expired; it does not bound the row this call is about to insert, so
    /// it is not by itself a defence against an unauthenticated flood of
    /// `/api/auth/login` accumulating live (unexpired) rows — that gap is
    /// closed by the login rate limiter (`src/auth/rate_limit.rs`).
    async fn create(&self, record: &mut Record) -> Result<()> {
        sqlx::query("delete from session where expiry_date <= now()")
            .execute(&self.pool)
            .await
            .map_err(|error| backend_error(&error))?;

        loop {
            let data = encode(&record.data)?;
            let inserted = sqlx::query(
                "insert into session (id, data, expiry_date) values ($1, $2, $3) \
                 on conflict (id) do nothing",
            )
            .bind(record.id.to_string())
            .bind(data)
            .bind(record.expiry_date)
            .execute(&self.pool)
            .await
            .map_err(|error| backend_error(&error))?;

            if inserted.rows_affected() == 1 {
                return Ok(());
            }
            record.id = Id::default();
        }
    }

    async fn save(&self, record: &Record) -> Result<()> {
        let data = encode(&record.data)?;
        // Session::save dispatches initial/rotated IDs to create. A save from an
        // in-flight request must never recreate a logged-out or expired session.
        sqlx::query(
            "update session set data = $2, expiry_date = $3 \
             where id = $1 and expiry_date > now()",
        )
        .bind(record.id.to_string())
        .bind(data)
        .bind(record.expiry_date)
        .execute(&self.pool)
        .await
        .map_err(|error| backend_error(&error))?;
        Ok(())
    }

    async fn load(&self, session_id: &Id) -> Result<Option<Record>> {
        let row = sqlx::query(
            "select data, expiry_date from session s where id = $1 and expiry_date > now() \
             and ( \
                 not (s.data->>$2 ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') \
                 or not exists (select 1 from principal p where p.id = (s.data->>$2)::uuid and p.identity_provider = 'local') \
                 or exists (select 1 from local_admin a where a.principal_id = (s.data->>$2)::uuid \
                   and a.credential_version::text = s.data->>$3) \
             )",
        )
        .bind(session_id.to_string())
        .bind(super::SESSION_PRINCIPAL_ID)
        .bind(super::local::SESSION_LOCAL_CREDENTIAL_VERSION)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| backend_error(&error))?;

        row.map(|row| {
            let data: serde_json::Value = row.get("data");
            let expiry_date: OffsetDateTime = row.get("expiry_date");
            Ok(Record { id: *session_id, data: decode(data)?, expiry_date })
        })
        .transpose()
    }

    async fn delete(&self, session_id: &Id) -> Result<()> {
        sqlx::query("delete from session where id = $1")
            .bind(session_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|error| backend_error(&error))?;
        Ok(())
    }
}

fn backend_error(error: &sqlx::Error) -> Error {
    Error::Backend(error.to_string())
}

fn encode(
    data: &std::collections::HashMap<String, serde_json::Value>,
) -> Result<serde_json::Value> {
    serde_json::to_value(data).map_err(|error| Error::Encode(error.to_string()))
}

fn decode(
    value: serde_json::Value,
) -> Result<std::collections::HashMap<String, serde_json::Value>> {
    serde_json::from_value(value).map_err(|error| Error::Decode(error.to_string()))
}
