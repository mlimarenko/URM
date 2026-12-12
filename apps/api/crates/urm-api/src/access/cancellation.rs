//! Close intent caused by cancellation, not graph undo or a new grant writer.
//! Callers already hold Request → Run and have durably recorded cancel intent
//! or a canceled outcome in this transaction. Commands are immutable reads only.

use sqlx::types::Uuid;

use super::{AccessError, mutations};
use crate::secrets::{insert_audit_event, insert_system_audit_event};

type Transaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

const CANDIDATES: &str = "select g.id,g.person_id,g.account_id,g.group_id \
    from run r join run_step s on s.run_id=r.id \
    join access_process_command origin on origin.step_id=s.id \
      and origin.run_id=r.id and r.template_run_request_id=origin.request_id \
    cross join lateral unnest(origin.grant_ids) owned(id) \
    join access_grant g on g.id=owned.id and g.process_command_id=origin.id \
    where r.id=$1 and r.workflow_type='urm.run-template' and not r.is_dry_run \
      and (r.cancel_requested_at is not null or r.status='canceled') \
      and origin.action in ('access.grant','access.adopt') \
      and g.revoked_at is null \
      and not exists (select 1 from access_process_command renewal \
          where renewal.action='access.renew' and renewal.run_id<>origin.run_id \
            and g.id=any(renewal.grant_ids)) \
    order by g.person_id,g.account_id,g.group_id,g.id";

/// A committed independent renewal (including a no-op renewal) is a later
/// authorization for the existing assignment. Canceling its creator cannot
/// silently revoke that independent authorization; canceling the renewal never
/// rolls its expiry/policy back. Historic null-origin grants do not match.
pub(crate) async fn close_created_grants(
    tx: &mut Transaction<'_>,
    run: Uuid,
    actor: Option<Uuid>,
) -> Result<(), AccessError> {
    let initial: Vec<(Uuid, Uuid, Uuid, Uuid)> =
        sqlx::query_as(CANDIDATES).bind(run).fetch_all(&mut **tx).await?;
    let mut persons: Vec<Uuid> = initial.iter().map(|(_, person, _, _)| *person).collect();
    persons.sort_unstable();
    persons.dedup();
    for person in persons {
        // Domain renewals acquire this same person lock before their grant and
        // retain it through command INSERT/commit. Never lock another Request.
        sqlx::query("select id from person where id=$1 for update")
            .bind(person)
            .fetch_optional(&mut **tx)
            .await?;
    }
    // READ COMMITTED recheck after waiting: an independent renewal may have
    // committed while the initial candidate/person read was waiting for locks.
    let current: Vec<(Uuid, Uuid, Uuid, Uuid)> =
        sqlx::query_as(CANDIDATES).bind(run).fetch_all(&mut **tx).await?;
    let mut pairs: Vec<(Uuid, Uuid)> =
        current.iter().map(|(_, _, account, group)| (*account, *group)).collect();
    pairs.sort_unstable();
    pairs.dedup();
    for (account, group) in pairs {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::uuid::text || ':' || $2::uuid::text,0))")
            .bind(account).bind(group).execute(&mut **tx).await?;
    }
    for (grant, person, _, _) in current {
        let updated = mutations::revoke_active_grants(tx, person, actor, Some(grant)).await?;
        for closed in updated {
            let target = format!("{run}/{closed}");
            let result = match actor {
                Some(actor) => {
                    insert_audit_event(tx, actor, "access.grant.cancellation_closed", &target).await
                }
                None => {
                    insert_system_audit_event(tx, "access.grant.cancellation_closed", &target).await
                }
            };
            result.map_err(|error| AccessError::Database(error.to_string()))?;
        }
    }
    Ok(())
}
