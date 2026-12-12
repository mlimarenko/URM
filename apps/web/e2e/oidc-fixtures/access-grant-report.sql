with created as (
    insert into access_grant (
        person_id, account_id, group_id, granted_at, expires_at,
        revoked_at, revoke_reason, apply_state, provider_receipt
    )
    values (
        $1, $2, $3, now() - interval '30 days', now() + $4::text::interval,
        case when $5::text is null then null else now() + $5::text::interval end,
        $6, $7, '{}'::jsonb
    )
    returning id, expires_at
)
insert into grant_notice_window (grant_id, expires_at, policy)
select id, expires_at, '{"stages":[]}'::jsonb from created;
