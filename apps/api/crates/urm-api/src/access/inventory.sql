-- One projection for count and page, executed in the same read snapshot.
with live as (
    select g.* from access_grant g
    where g.revoked_at is null
       or (g.membership_removed_at is null and g.ownership in ('urm', 'adopted'))
       or (g.write_operation_id is not null and g.write_finished_at is null)
), managed as (
    select account_id, group_id,
        count(*) filter (where revoked_at is null) as active_grant_count,
        bool_or(revoked_at is null and expires_at > now()
            and exists(select 1 from grant_notice_window w join grant_notice_stage st on st.window_id = w.id
                where w.grant_id = live.id and w.current and st.timing_kind = 'before_expiry'
                    and st.offset_seconds > 0 and expires_at - now() <= st.offset_seconds * interval '1 second')) as approaching,
        bool_or(apply_state = 'failed' or remove_error is not null
            or (write_operation_id is not null and write_finished_at is null)
            or (ownership = 'unknown' and apply_state <> 'pending')
            or (revoked_at is null and expires_at <= now())) as needs_attention
    from live group by account_id, group_id
), pairs as (
    select account_id, group_id from group_membership
    union select account_id, group_id from live
), selected as (
    select p.account_id, p.group_id, lg.id from pairs p
    left join lateral (
        select g.id from live g
        where g.account_id = p.account_id and g.group_id = p.group_id
        order by (g.revoked_at is null) desc, g.expires_at desc nulls first,
            g.granted_at desc, g.id desc
        limit 1
    ) lg on true
    where $4 <> 'history'
    union all
    select g.account_id, g.group_id, g.id from access_grant g
    where $4 = 'history' and (g.revoked_at is not null or g.expires_at <= now())
), inventory_facts as (
    select p.account_id, p.group_id, a.person_id,
        a.external_id as account_external_id, a.locator_dn as account_locator_dn,
        a.attributes::text as account_attributes,
        nullif(a.attributes->>'login', '') as account_login,
        a.absent_since, dg.external_id as group_external_id,
        dg.locator_dn as group_locator_dn,
        dg.attributes::text as group_attributes,
        case when s.kind = 'idp.keycloak'
            then coalesce(nullif(dg.attributes->>'name', ''), nullif(dg.attributes->>'cn', ''), nullif(dg.attributes->>'display_name', ''), dg.locator_dn, dg.external_id)
            else coalesce(nullif(dg.attributes->>'display_name', ''), dg.locator_dn, dg.external_id)
        end as group_name,
        coalesce(nullif(a.attributes->>'display_name', ''), a.locator_dn, a.external_id) as account_name,
        s.id as source_id, s.name as source_name, s.kind as source_kind,
        s.config as source_config, s.memberships_observed_at as observed_at,
        pe.display_name as person_name, pe.retired_at,
        (gm.account_id is not null) as observed,
        (m.account_id is not null) as has_managed,
        coalesce(m.active_grant_count, 0) as active_grant_count,
        coalesce(m.approaching, false) as approaching,
        coalesce(m.needs_attention, false) as needs_attention,
        -- The same `management_available` decision the page derives per entry
        -- from the catalog, evaluated before the page exists so a column filter
        -- cannot disagree with the rendered cell: `$5` is the bounded list of
        -- sources whose validated config allows membership writes and the
        -- group model comes from the joined row.
        (s.id = any($5::uuid[])
            and case
                when s.kind = 'idp.keycloak' then
                    coalesce(dg.attributes->>'membership_support', '') = 'keycloak_direct'
                    and exists (
                        select 1 from jsonb_array_elements_text(
                            case when jsonb_typeof(s.config->'managed_group_ids') = 'array'
                                then s.config->'managed_group_ids' else '[]'::jsonb end
                        ) managed(id)
                        where managed.id = dg.external_id
                    )
                else coalesce(dg.attributes->>'membership_support', '') = 'member_dn'
            end
            and a.absent_since is null and pe.retired_at is null)
            as manageable,
        g.id, g.granted_at, g.expires_at, g.revoked_at,
        (select policy from grant_notice_window where grant_id = g.id and current) as notice_policy,
        g.apply_state, g.applied_at,
        g.apply_error, g.revoke_reason, g.membership_removed_at, g.remove_error, g.ownership,
        (g.write_operation_id is not null and g.write_finished_at is null) as write_in_flight,
        pr.id as granted_by_id, pr.subject as granted_by_subject,
        pr.display_name as granted_by_display_name
    from selected p
    join account a on a.id = p.account_id
    join person pe on pe.id = a.person_id
    join source s on s.id = a.source_id
    join directory_group dg on dg.id = p.group_id
    left join access_grant g on g.id = p.id
    left join principal pr on pr.id = g.granted_by_principal_id
    left join group_membership gm on gm.account_id = p.account_id and gm.group_id = p.group_id
    left join managed m on m.account_id = p.account_id and m.group_id = p.group_id
), entries as (
    select f.*,
        directory_display_label(f.account_name, f.account_external_id, f.account_locator_dn) as account_label,
        directory_display_label(f.group_name, f.group_external_id, f.group_locator_dn) as group_label
    from inventory_facts f
), filtered as (
    select * from entries e
    where ($1::uuid is null or e.person_id = $1)
        and ($2::uuid is null or e.source_id = $2)
        and ($3::text is null or position(lower($3) in lower(concat_ws(' ',
            e.person_name, e.account_name, e.group_name, e.source_name,
            e.account_external_id, e.group_external_id))) > 0)
        and (case $4
            when 'observed' then e.observed and not e.has_managed
            when 'managed' then e.has_managed
            when 'approaching' then e.approaching
            when 'attention' then e.active_grant_count > 1 or e.absent_since is not null
                or e.needs_attention
                or (e.has_managed and (e.observed_at is null
                    or e.applied_at > e.observed_at or e.membership_removed_at > e.observed_at))
            else true end)
    -- column filters
)
