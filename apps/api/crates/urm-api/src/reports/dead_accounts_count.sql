-- Count of the inactive-accounts report rows, classified exactly like the list:
-- `last_login_at` comes only from the account's own directory attribute, and a
-- missing or unparsable value counts as never signed in. Disabled and locked
-- accounts are excluded before both filters run.
with snapshot as (
    select now() as now
),
classified as (
    select
        account.id,
        account.source_id,
        account.external_id,
        account.person_id,
        account.attributes,
        case
            when pg_input_is_valid(account.attributes->>'password_must_change', 'boolean')
            then (account.attributes->>'password_must_change')::boolean
        end as password_must_change,
        case
            when pg_input_is_valid(account.attributes->>'last_login_at', 'timestamptz')
            then (account.attributes->>'last_login_at')::timestamptz
        end as last_login_at
    from account
    where account.absent_since is null
      and coalesce(account.attributes->>'disabled', 'false') <> 'true'
      and account.attributes->>'locked_at' is null
)
select count(*)
    from classified
    cross join snapshot
    join source on source.id = classified.source_id
    where ($1::uuid is null or classified.source_id = $1)
      and (
          ($2::boolean is true and classified.last_login_at is null)
          or
          classified.last_login_at <= snapshot.now - make_interval(days => $3::int)
       )
    -- column filters
