-- The access-grant report page. The `classified` CTE computes `state` exactly
-- once and one `snapshot` row pins a single `now()` for the whole statement,
-- so count and list read the same policy window. The outer query joins the
-- display objects and applies the optional source/state filters. Order is
-- `expires_at asc, id asc` — stable across pages even on equal expiry.
with snapshot as (
    select now() as now
),
classified as (
    select
        access_grant.id,
        access_grant.person_id,
        access_grant.account_id,
        access_grant.group_id,
        access_grant.granted_at,
        access_grant.expires_at,
        (select policy from grant_notice_window where grant_id = access_grant.id and current) as notice_policy,
        access_grant.revoked_at,
        access_grant.revoke_reason,
        access_grant.apply_state,
        access_grant.applied_at,
        access_grant.apply_error,
        access_grant.membership_removed_at,
        access_grant.remove_error,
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
select
        classified.id,
        classified.person_id,
        person.display_name as person_name,
        classified.account_id,
        account.external_id as account_external_id,
        account.locator_dn as account_locator_dn,
        coalesce(account.attributes->>'login', account.external_id) as login,
        account.source_id,
        source.name as source_name,
        classified.group_id,
        directory_group.external_id as group_external_id,
        directory_group.locator_dn as group_locator_dn,
        classified.granted_at,
        classified.expires_at,
        classified.notice_policy,
        classified.revoked_at,
        classified.revoke_reason,
        classified.apply_state,
        classified.applied_at,
        classified.apply_error,
        classified.membership_removed_at,
        classified.remove_error,
        classified.state
    from classified
    join person on person.id = classified.person_id
    join account on account.id = classified.account_id
    join source on source.id = account.source_id
    join directory_group on directory_group.id = classified.group_id
    where classified.state is not null
      and ($1::uuid is null or account.source_id = $1)
      and ($2::text is null or classified.state = $2)
    order by classified.expires_at asc, classified.id asc
    limit $3 offset $4
