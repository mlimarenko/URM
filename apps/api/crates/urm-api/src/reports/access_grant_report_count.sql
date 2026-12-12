-- Count of the access-grant report rows. Both this statement and the list
-- classify a grant exactly once inside `classified`, so a `state` cannot be
-- computed by two different expressions. One `snapshot` row pins a single
-- `now()` for the whole statement.
with snapshot as (
    select now() as now
),
classified as (
    select
        access_grant.id,
        access_grant.account_id,
        case
            when access_grant.revoked_at is null
                and access_grant.expires_at > snapshot.now
                and exists(select 1 from grant_notice_window w join grant_notice_stage st on st.window_id = w.id
                    where w.grant_id = access_grant.id and w.current and st.timing_kind = 'before_expiry'
                        and st.offset_seconds > 0 and access_grant.expires_at - snapshot.now <= st.offset_seconds * interval '1 second')
                then 'approaching'
            when access_grant.revoked_at is null
                and access_grant.expires_at <= snapshot.now
                then 'overdue'
            when access_grant.revoked_at is not null
                and access_grant.revoke_reason = 'expired'
                then 'expired_revoked'
            else null
        end as state
    from access_grant
    cross join snapshot
)
select count(*)
from classified
join account on account.id = classified.account_id
where classified.state is not null
  and ($1::uuid is null or account.source_id = $1)
  and ($2::text is null or classified.state = $2)
