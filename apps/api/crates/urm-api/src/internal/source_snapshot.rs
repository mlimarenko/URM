//! One transaction-scoped barrier for source inventory writers and locking readers.

use sqlx::{Postgres, Transaction, types::Uuid};

pub(crate) enum Access {
    Read,
    Write,
}

pub(crate) async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    source_id: Uuid,
    access: Access,
) -> Result<(), sqlx::Error> {
    let statement = match access {
        Access::Read => "select pg_advisory_xact_lock_shared(hashtextextended($1::text, 0))",
        Access::Write => "select pg_advisory_xact_lock(hashtextextended($1::text, 0))",
    };
    sqlx::query(statement).bind(source_id).execute(&mut **tx).await?;
    Ok(())
}
