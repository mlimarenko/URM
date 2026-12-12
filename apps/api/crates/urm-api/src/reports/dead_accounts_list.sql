-- The inactive-accounts report page. `last_login_at` is the account's own
-- directory attribute: the portal principal is a different identity and never
-- stands in for a directory sign-in. A missing or unparsable value means the
-- account has no observed sign-in, and every other canonical metric is parsed
-- the same way — an invalid value becomes `null`, it is never guessed.
with snapshot as (
    select now() as now
),
classified as (
    select
        account.id as account_id,
        account.source_id,
        account.external_id,
        account.locator_dn,
        account.person_id,
        account.attributes,
        case
            when pg_input_is_valid(account.attributes->>'last_login_at', 'timestamptz')
            then (account.attributes->>'last_login_at')::timestamptz
        end as last_login_at,
        case
            when pg_input_is_valid(account.attributes->>'password_changed_at', 'timestamptz')
            then (account.attributes->>'password_changed_at')::timestamptz
        end as password_changed_at,
        case
            when pg_input_is_valid(account.attributes->>'account_expires_at', 'timestamptz')
            then (account.attributes->>'account_expires_at')::timestamptz
        end as account_expires_at,
        case
            when pg_input_is_valid(account.attributes->>'locked_at', 'timestamptz')
            then (account.attributes->>'locked_at')::timestamptz
        end as locked_at,
        case
            when pg_input_is_valid(account.attributes->>'bad_password_count', 'integer')
            then (account.attributes->>'bad_password_count')::bigint
        end as bad_password_count,
        case
            when pg_input_is_valid(account.attributes->>'password_must_change', 'boolean')
            then (account.attributes->>'password_must_change')::boolean
        end as password_must_change
    from account
    where account.absent_since is null
      and coalesce(account.attributes->>'disabled', 'false') <> 'true'
      and account.attributes->>'locked_at' is null
)
select
        classified.account_id,
        classified.source_id,
        source.name as source_name,
        classified.external_id,
        classified.locator_dn,
        coalesce(classified.attributes->>'login', classified.external_id) as login,
        classified.attributes->>'display_name' as display_name,
        classified.person_id,
        person.display_name as person_name,
        classified.last_login_at,
        classified.password_changed_at,
        classified.account_expires_at,
        classified.locked_at,
        classified.bad_password_count,
        classified.password_must_change
    from classified
    cross join snapshot
    join source on source.id = classified.source_id
    left join person on person.id = classified.person_id
    where ($1::uuid is null or classified.source_id = $1)
      and (
          ($2::boolean is true and classified.last_login_at is null)
          or
          classified.last_login_at <= snapshot.now - make_interval(days => $3::int)
       )
    -- column filters
    order by classified.last_login_at asc nulls first, classified.account_id desc
    limit $4 offset $5
