-- Native pg_dump dependency order; PL/pgSQL bodies reference later tables.
SET check_function_bodies = false;

--
-- PostgreSQL database dump
--




--
-- Name: pg_trgm; Type: EXTENSION; Schema: -; Owner: -
--

CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public;


--
-- Name: access_account_resolution_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_account_resolution_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    raise exception using errcode='UR169', message='account resolution identity is immutable';
end;
$$;


--
-- Name: access_grant_obligation_guard(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_grant_obligation_guard() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if old.write_operation_id is null then
        return new;
    end if;

    if old.write_finished_at is null then
        if row(new.write_operation_id, new.write_kind, new.write_started_at)
           is distinct from row(old.write_operation_id, old.write_kind, old.write_started_at) then
            raise exception 'unfinished access write identity is retained';
        end if;
        if new.write_finished_at is not null then
            if old.write_kind = 'apply' then
                if old.ownership <> 'unknown' or not exists (select 1 from access_process_effect e
                    where e.write_grant_id = old.id and e.grant_id = old.id
                      and e.operation_id = old.write_operation_id and e.kind = 'apply'
                      and e.result is null and e.completed_at is null)
                   or not ((new.apply_state = 'applied' and new.ownership = 'urm'
                            and new.applied_at is not null)
                        or (new.apply_state = 'recorded' and new.ownership = 'unknown'
                            and new.applied_at is null)) then
                    raise exception 'apply settlement requires its effect and a proven outcome';
                end if;
            elsif old.write_kind = 'remove' then
                if old.revoked_at is null or old.apply_state <> 'applied'
                   or old.ownership not in ('urm', 'adopted')
                   or new.revoked_at is distinct from old.revoked_at
                   or new.apply_state is distinct from old.apply_state
                   or new.ownership is distinct from old.ownership
                   or old.membership_removed_at is not null
                   or new.membership_removed_at is null
                   or new.membership_removed_at is distinct from new.write_finished_at then
                    raise exception 'removal settlement requires a new terminal removal';
                end if;
            else
                raise exception 'invalid access write kind';
            end if;
        end if;
    elsif row(new.write_operation_id, new.write_kind, new.write_started_at, new.write_finished_at)
          is distinct from row(old.write_operation_id, old.write_kind, old.write_started_at, old.write_finished_at) then
        if not (old.write_kind = 'apply' and new.write_kind = 'remove'
                and new.write_operation_id is not null
                and new.write_operation_id <> old.write_operation_id
                and new.write_started_at is not null and new.write_finished_at is null
                and old.revoked_at is not null and old.apply_state = 'applied'
                and old.ownership in ('urm', 'adopted') and old.membership_removed_at is null
                and not exists (select 1 from access_process_effect e
                    where e.write_grant_id = old.id and e.operation_id = old.write_operation_id
                      and e.kind = old.write_kind and e.result is null)) then
            raise exception 'completed access write identity is retained';
        end if;
    end if;
    return new;
end;
$$;


--
-- Name: access_grant_obligation_settled(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_grant_obligation_settled() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if old.write_operation_id is not null and old.write_finished_at is null
       and new.write_finished_at is not null
       and exists (select 1 from access_process_effect e
           where e.write_grant_id = old.id and e.operation_id = old.write_operation_id
             and e.kind = old.write_kind and (e.result is null or e.completed_at is null)) then
        raise exception 'access write has unfinished command obligations';
    end if;
    return null;
end;
$$;


--
-- Name: access_grant_receipt_guard(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_grant_receipt_guard() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception 'access grant history is retained';
    end if;
    if tg_op = 'INSERT' then
        if new.provider_receipt is null or jsonb_typeof(new.provider_receipt) <> 'object' then
            raise exception 'accepted provider receipt required';
        end if;
        return new;
    end if;
    if (new.id, new.person_id, new.account_id, new.group_id, new.process_command_id, new.provider_receipt)
        is distinct from
       (old.id, old.person_id, old.account_id, old.group_id, old.process_command_id, old.provider_receipt) then
        raise exception 'access grant identity and provider receipt are immutable';
    end if;
    return new;
end;
$$;


--
-- Name: access_grant_renewal_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_grant_renewal_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' and not exists (
        select 1 from access_grant where id = old.grant_id
    ) then
        return old;
    end if;
    raise exception 'access_grant_renewal is append-only: % is not permitted', tg_op;
end;
$$;


--
-- Name: access_process_command_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_process_command_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception using errcode='UR169', message='access command identity is retained';
    end if;
    if (to_jsonb(new) - 'authorized_attempt') is distinct from
       (to_jsonb(old) - 'authorized_attempt') or new.authorized_attempt < old.authorized_attempt then
        raise exception using errcode='UR169', message='access command mutation receipt is immutable';
    end if;
    return new;
end;
$$;


--
-- Name: access_process_effect_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_process_effect_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception using errcode='UR169', message='access effect proof is retained';
    end if;
    if row(new.command_id,new.grant_id,new.write_grant_id,new.operation_id,new.kind,new.started_at,new.step_id,new.attempt)
       is distinct from row(old.command_id,old.grant_id,old.write_grant_id,old.operation_id,old.kind,old.started_at,old.step_id,old.attempt)
       or (old.result is not null and row(new.result,new.completed_at)
           is distinct from row(old.result,old.completed_at)) then
        raise exception using errcode='UR169', message='access effect identity and outcome are immutable';
    end if;
    return new;
end;
$$;


--
-- Name: access_process_origin_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.access_process_origin_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.process_command_id is distinct from old.process_command_id then
        raise exception using errcode='UR169', message='access process origin is immutable';
    end if;
    return new;
end;
$$;


--
-- Name: audit_event_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.audit_event_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    raise exception 'audit_event is append-only: % is not permitted', tg_op;
end;
$$;


--
-- Name: directory_display_label(text, text, text); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.directory_display_label(display_name text, external_id text, locator_dn text) RETURNS text
    LANGUAGE plpgsql IMMUTABLE PARALLEL RESTRICTED
    AS $_$
declare
    identifier text;
    attribute_prefix text;
    rdn_value text;
    label text := '';
    octets text;
    cursor_position integer := 1;
begin
    if coalesce(display_name, '') <> ''
        and display_name is distinct from external_id
        and display_name is distinct from locator_dn then
        return display_name;
    end if;

    identifier := coalesce(
        case when coalesce(display_name, '') <> '' and display_name = locator_dn
            then locator_dn else external_id end,
        locator_dn
    );
    if identifier is null or identifier = '' then
        return '—';
    end if;

    attribute_prefix := (regexp_match(identifier,
        $pattern$^((?:[a-zA-Z][a-zA-Z0-9-]*|[0-9]+(?:\.[0-9]+)+)=)$pattern$))[1];
    if attribute_prefix is null then
        return identifier;
    end if;
    rdn_value := (regexp_match(substr(identifier, length(attribute_prefix) + 1),
        $pattern$^((?:\\(?:[a-fA-F0-9]{2}|[ #",+;<=>\\])|[^,+"\\;<>])*)(?:,|$)$pattern$))[1];
    if rdn_value is null or rdn_value = '' or starts_with(rdn_value, '#') then
        return identifier;
    end if;

    while cursor_position <= length(rdn_value) loop
        if substr(rdn_value, cursor_position, 1) <> E'\\' then
            label := label || substr(rdn_value, cursor_position, 1);
            cursor_position := cursor_position + 1;
        elsif substr(rdn_value, cursor_position + 1, 2) ~ '^[a-fA-F0-9]{2}$' then
            octets := '';
            while substr(rdn_value, cursor_position, 1) = E'\\'
                and substr(rdn_value, cursor_position + 1, 2) ~ '^[a-fA-F0-9]{2}$' loop
                octets := octets || substr(rdn_value, cursor_position + 1, 2);
                cursor_position := cursor_position + 3;
            end loop;
            label := label || convert_from(decode(octets, 'hex'), 'UTF8');
        else
            label := label || substr(rdn_value, cursor_position + 1, 1);
            cursor_position := cursor_position + 2;
        end if;
    end loop;
    return label;
exception
    when character_not_in_repertoire or untranslatable_character then
        return identifier;
end
$_$;


--
-- Name: directory_identity_transition_guard(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.directory_identity_transition_guard() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.external_id is distinct from old.external_id then
        raise exception 'resolved directory identity is immutable';
    end if;
    return new;
end;
$$;


--
-- Name: directory_retirement_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.directory_retirement_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare expected_type text;
begin
    if tg_op = 'DELETE' then
        if old.directory_retirement_operation_id is not null then
            raise exception 'retired directory identity is retained';
        end if;
        return old;
    end if;
    if old.directory_retirement_operation_id is not null then
        if row(new.id,new.source_id,new.external_id,new.directory_retired_at,new.directory_retirement_operation_id)
           is distinct from row(old.id,old.source_id,old.external_id,old.directory_retired_at,old.directory_retirement_operation_id)
           or new.absent_since is null then
            raise exception 'directory retirement identity is immutable';
        end if;
        if tg_table_name = 'account'
           and (to_jsonb(new)->'person_id') is distinct from (to_jsonb(old)->'person_id') then
            raise exception 'retired account person link is immutable';
        end if;
        return new;
    end if;
    if new.directory_retirement_operation_id is null then
        return new;
    end if;
    expected_type := case when tg_table_name = 'account' then 'user' else 'group' end;
    if row(new.id,new.source_id,new.external_id)
       is distinct from row(old.id,old.source_id,old.external_id)
       or new.absent_since is null
       or not exists (select 1 from resource_operation o
           where o.id = new.directory_retirement_operation_id
             and o.source_id = old.source_id and o.provider_kind = 'directory.ldap'
             and o.status = 'succeeded' and o.lease_id is not null
             and o.result->>'status' = 'applied'
             and o.request->'target'->>'kind' = 'object'
             and o.request->'target'->'ref'->>'source_id' = old.source_id::text
             and o.request->'target'->'ref'->>'resource_type' = expected_type
             and o.request->'target'->'ref'->>'external_id' = old.external_id) then
        raise exception 'directory retirement requires matching successful operation';
    end if;
    if tg_table_name = 'account'
       and (to_jsonb(new)->'person_id') is distinct from (to_jsonb(old)->'person_id') then
        raise exception 'directory retirement cannot relink an account';
    end if;
    return new;
end;
$$;


--
-- Name: dry_run_result_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.dry_run_result_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare c run_payload_cleanup%rowtype;
begin
    select c1.* into c from run_payload_cleanup c1 join run r on r.id=c1.run_id where r.template_run_request_id=old.id;
    if found then
        if new.dry_result is distinct from retention_scrub_dry(old.dry_result,c.payload_at is not null,c.log_at is not null,c.output_at is not null) then
            raise exception 'dry result cannot be changed or restored' using errcode='UR121'; end if;
        return new;
    end if;
    if old.dry_result is not null and new.dry_result is distinct from old.dry_result then
        raise exception using errcode='UR160', message='dry result is immutable'; end if;
    if old.dry_result is null and new.dry_result is not null and (not old.dry_run or old.status<>'pending') then
        raise exception using errcode='UR160', message='only a pending dry request can freeze'; end if;
    return new;
end;
$$;


--
-- Name: execution_authority_ceiling_valid(text[]); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.execution_authority_ceiling_valid(ceiling text[]) RETURNS boolean
    LANGUAGE sql IMMUTABLE STRICT
    AS $$
    select array_ndims(ceiling) = 1 and cardinality(ceiling) > 0
        and not exists (select 1 from unnest(ceiling) permission
                        where permission is null or btrim(permission) = '')
$$;


--
-- Name: execution_manifest_is_pinned(jsonb); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.execution_manifest_is_pinned(manifest jsonb) RETURNS boolean
    LANGUAGE sql IMMUTABLE STRICT
    AS $$
    select (jsonb_typeof(manifest) = 'object'
        and (select count(*) from jsonb_object_keys(manifest)) = 7
        and manifest->>'state' = 'pinned'
        and jsonb_typeof(manifest->'actions') = 'array'
        and jsonb_typeof(manifest->'launch_form') = 'object'
        and jsonb_typeof(manifest->'launch_form_origin') = 'object'
        and jsonb_typeof(manifest->'late_forms') = 'object'
        and jsonb_typeof(manifest->'late_form_origins') = 'object'
        and jsonb_typeof(manifest->'subflows') = 'object') is true
$$;


--
-- Name: freeze_schedule_template_revision(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.freeze_schedule_template_revision() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if row(new.template_id,new.template_revision) is distinct from row(old.template_id,old.template_revision) then
        raise exception 'a schedule template revision is immutable; recreate the schedule';
    end if;
    return new;
end;
$$;


--
-- Name: grant_notice_stage_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.grant_notice_stage_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare active boolean;
begin
    if tg_op = 'INSERT' then
        select current into active from grant_notice_window where id = new.window_id;
        new.current_source_id := case when active then new.source_id end;
        return new;
    end if;
    if tg_op = 'DELETE' and not exists (select 1 from grant_notice_window where id = old.window_id) then return old; end if;
    -- Only the owning window's archive trigger releases FK pins.
    if tg_op = 'UPDATE' and pg_trigger_depth() > 1 and new.current_source_id is null
        and (to_jsonb(old)-'current_source_id') = (to_jsonb(new)-'current_source_id') then return new; end if;
    raise exception 'grant_notice_stage is immutable';
end;
$$;


--
-- Name: grant_notice_window_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.grant_notice_window_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' and not exists (select 1 from access_grant where id = old.grant_id) then return old; end if;
    if tg_op = 'UPDATE' and old.current and not new.current
        and (to_jsonb(old)-'current') = (to_jsonb(new)-'current') then
        update grant_notice_stage set current_source_id = null where window_id = old.id;
        return new;
    end if;
    raise exception 'grant_notice_window is immutable';
end;
$$;


--
-- Name: guard_run_payload_child(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.guard_run_payload_child() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare parent uuid; request uuid; initiator uuid; c run_payload_cleanup%rowtype; expected jsonb; marked boolean;
begin
    if tg_table_name='run_form_wait' and tg_op='INSERT' then
        select s.run_id,r.template_run_request_id,q.requested_by_principal_id into parent,request,initiator
        from run_step s join run r on r.id=s.run_id join template_run_request q on q.id=r.template_run_request_id where s.id=new.step_id;
        if row(parent,request,initiator) is distinct from row(new.run_id,new.template_run_request_id,new.requested_by_principal_id) then
            raise exception 'form wait provenance is inconsistent' using errcode='UR121'; end if;
    end if;
    if tg_op='UPDATE' and row(to_jsonb(new)->'id',to_jsonb(new)->'run_id',to_jsonb(new)->'step_id',to_jsonb(new)->'attempt',to_jsonb(new)->'seq',to_jsonb(new)->'invocation',to_jsonb(new)->'ordinal')
       is distinct from row(to_jsonb(old)->'id',to_jsonb(old)->'run_id',to_jsonb(old)->'step_id',to_jsonb(old)->'attempt',to_jsonb(old)->'seq',to_jsonb(old)->'invocation',to_jsonb(old)->'ordinal') then
        raise exception 'run payload child identity is immutable' using errcode='UR121'; end if;
    if tg_op='DELETE' then
        if tg_table_name in ('run_step','run_form_wait') then parent:=old.run_id;
        else select run_id into parent from run_step where id=old.step_id; end if;
        perform id from run where id=parent for update nowait;
        if exists(select 1 from run_payload_cleanup where run_id=parent) then
            raise exception 'cleaned run identity cannot be deleted' using errcode='UR121'; end if;
        return old;
    end if;
    -- Delivery updates are guarded by run_form_wait_fence without reversing lock order.
    if tg_table_name='run_form_wait' and tg_op='UPDATE' then return new; end if;
    if tg_table_name in ('run_step','run_form_wait') then parent:=new.run_id;
    else select run_id into parent from run_step where id=new.step_id; end if;
    perform id from run where id=parent for update nowait;
    select * into c from run_payload_cleanup where run_id=parent;
    marked:=found;
    if tg_table_name='run_step' and tg_op='UPDATE' then
        if row(new.id,new.run_id,new.node_id,new.phase,new.occurrence)
           is distinct from row(old.id,old.run_id,old.node_id,old.phase,old.occurrence) then
            raise exception 'step identity is immutable' using errcode='UR121'; end if;
        if new.accepted_inputs is distinct from old.accepted_inputs
           and (c.payload_at is null or new.accepted_inputs is not null) then
            raise exception 'accepted step inputs are immutable' using errcode='UR121'; end if;
        if c.payload_at is not null and new.accepted_inputs is null
           and (to_jsonb(new)-'accepted_inputs')=(to_jsonb(old)-'accepted_inputs') then
            return new; end if;
    end if;
    if not marked then
        if tg_table_name='run_form_wait' then
            if new.payload_removed then raise exception 'payload removal requires parent fence' using errcode='UR121'; end if;
        end if;
        if tg_table_name='run_step_attempt' then
            if new.open_fingerprint is null then raise exception 'attempt fingerprint is required' using errcode='23514'; end if;
        end if;
        return new;
    end if;
    if tg_op='UPDATE' and tg_table_name='run_step_attempt' then
        expected:=to_jsonb(old);
        if c.payload_at is not null then expected:=jsonb_set(expected,'{inputs}','null'::jsonb); end if;
        if c.log_at is not null then expected:=jsonb_set(expected,'{detail}','null'::jsonb); end if;
        if c.output_at is not null then expected:=jsonb_set(expected,'{outputs}','null'::jsonb); end if;
        if c.payload_at is not null or c.log_at is not null then expected:=jsonb_set(expected,'{open_fingerprint}','null'::jsonb); end if;
        if to_jsonb(new)=expected then return new; end if;
    end if;
    if tg_op='INSERT' and tg_table_name='run_step_tool_cleanup' and c.output_at is null then
        return new;
    end if;
    raise exception 'run payload was removed' using errcode='UR121';
end;
$$;


--
-- Name: guard_run_payload_cleanup(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.guard_run_payload_cleanup() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare request uuid;
begin
    if tg_op='DELETE' then raise exception 'run cleanup is append-only' using errcode='UR121'; end if;
    if tg_op='UPDATE' and (new.run_id<>old.run_id
       or (old.payload_at is not null and row(new.payload_at,new.payload_by) is distinct from row(old.payload_at,old.payload_by))
       or (old.log_at is not null and row(new.log_at,new.log_by) is distinct from row(old.log_at,old.log_by))
       or (old.output_at is not null and row(new.output_at,new.output_by) is distinct from row(old.output_at,old.output_by))
       or (old.cleaned_at is not null and row(new.cleaned_at,new.cleaned_by_principal_id) is distinct from row(old.cleaned_at,old.cleaned_by_principal_id))) then
        raise exception 'run cleanup cannot regress' using errcode='UR121';
    end if;
    select template_run_request_id into request from run where id=new.run_id;
    if request is not null then perform id from template_run_request where id=request for update nowait; end if;
    perform id from run where id=new.run_id for update nowait;
    if not exists(select 1 from run where id=new.run_id and status in ('succeeded','failed','canceled') and (finished_at is not null or workflow_type='urm.sync-source'))
       or run_payload_cleanup_unavailable_reason(new.run_id) is not null then
        raise exception 'run is not eligible for payload cleanup' using errcode='UR121';
    end if;
    return new;
end;
$$;


--
-- Name: mailbox_matches_account(text, text, text); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.mailbox_matches_account(mailbox_address text, account_mail text, account_login text) RETURNS boolean
    LANGUAGE sql IMMUTABLE
    AS $$
    select coalesce(
        lower(mailbox_address) = lower(account_mail)
        or (
            position('@' in mailbox_address) > 1
            and (
                (
                    position('@' in coalesce(account_mail, '')) > 1
                    and lower(split_part(mailbox_address, '@', 1))
                        = lower(split_part(account_mail, '@', 1))
                )
                or (
                    coalesce(account_login, '') <> ''
                    and lower(split_part(mailbox_address, '@', 1))
                        = lower(account_login)
                )
            )
        ),
        false
    );
$$;


--
-- Name: notification_delivery_semantics_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.notification_delivery_semantics_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.delivery_semantics <> old.delivery_semantics then raise exception 'delivery semantics are immutable'; end if;
    return new;
end;
$$;


--
-- Name: person_create_origin_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.person_create_origin_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    raise exception 'person create origin is immutable' using errcode = '55000';
end $$;


--
-- Name: person_create_origin_validate(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.person_create_origin_validate() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if not exists (
        select 1 from person_create_request p join resource_operation o on o.id=new.operation_id
        where p.id=new.request_id and p.state='pending'
          and p.source_id=new.source_id and p.requested_by_principal_id=new.requester_id
          and o.source_id=new.source_id and o.requested_by_principal_id=new.requester_id
          and o.status='planned' and o.request->'target'->>'kind'='collection'
          and o.request->'target'->'ref'->>'source_id'=new.source_id::text
          and o.request->>'required_guarantee'='create'
          and ((p.password_ciphertext is null and new.secret_name is null)
            or (p.password_ciphertext is not null and exists (
                select 1 from secret s where s.name=new.secret_name
                    and s.person_create_owner_request_id=p.id
                    and exists (select 1 from jsonb_each_text(o.request->'values') v
                                where v.value='secret://' || s.name)
            )))
    ) then
        raise exception 'invalid person create resource origin' using errcode = '23514';
    end if;
    return new;
end $$;


--
-- Name: person_create_request_resource_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.person_create_request_resource_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare operation_state text;
begin
    select o.status into operation_state from person_create_resource_origin p
        join resource_operation o on o.id = p.operation_id where p.request_id = old.id;
    if not found then
        if tg_op = 'DELETE' then return old; end if;
        return new;
    end if;
    if tg_op = 'DELETE' then
        raise exception 'person create request has a retained operation' using errcode = '55000';
    end if;
    if row(new.source_id,new.requested_by_principal_id,new.login,new.given_name,new.surname,new.mail)
        is distinct from row(old.source_id,old.requested_by_principal_id,old.login,old.given_name,old.surname,old.mail) then
        raise exception 'person create intent is immutable' using errcode = '55000';
    end if;
    if row(new.password_ciphertext,new.password_nonce,new.password_key_version)
        is distinct from row(old.password_ciphertext,old.password_nonce,old.password_key_version)
        and not (new.password_ciphertext is null and new.password_nonce is null and new.password_key_version is null
            and ((new.state = 'created' and operation_state = 'succeeded')
                or (new.state = 'failed' and operation_state = 'failed'))) then
        raise exception 'person create password is retained until settlement' using errcode = '55000';
    end if;
    if new.state is distinct from old.state
        and not ((new.state = 'created' and operation_state = 'succeeded')
              or (new.state = 'failed' and operation_state = 'failed')) then
        raise exception 'person create settlement requires a known terminal operation' using errcode = '55000';
    end if;
    return new;
end $$;


--
-- Name: person_create_secret_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.person_create_secret_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        if old.person_create_owner_request_id is not null then
            raise exception 'person create secret is retained' using errcode = '55000';
        end if;
        return old;
    end if;
    if tg_op = 'UPDATE' and (
        new.person_create_owner_request_id is distinct from old.person_create_owner_request_id
        or (old.person_create_owner_request_id is not null and
            row(new.id,new.name,new.created_at,new.payload_owner_request_id)
                is distinct from row(old.id,old.name,old.created_at,old.payload_owner_request_id))
    ) then
        raise exception 'person create secret identity is immutable' using errcode = '55000';
    end if;
    if new.person_create_owner_request_id is null then
        return new;
    end if;
    -- The API holds Request before Secret. A row-first writer must fail instead of waiting.
    perform id from person_create_request where id=new.person_create_owner_request_id for update nowait;
    if tg_op = 'INSERT' then
        if not exists (
            select 1 from person_create_request p where p.id=new.person_create_owner_request_id
                and p.state='pending' and p.password_ciphertext is not null
                and row(p.password_ciphertext,p.password_nonce,p.password_key_version)
                    is not distinct from row(new.ciphertext,new.nonce,new.key_version)
        ) then
            raise exception 'person create secret requires its persisted payload' using errcode = '23514';
        end if;
    elsif row(new.ciphertext,new.nonce,new.key_version)
        is distinct from row(old.ciphertext,old.nonce,old.key_version) then
        if new.ciphertext is not null or new.nonce is not null or new.key_version is not null
            or not exists (
                select 1 from person_create_request p
                join person_create_resource_origin x on x.request_id=p.id
                join resource_operation o on o.id=x.operation_id
                where p.id=new.person_create_owner_request_id and x.secret_name=new.name
                    and p.password_ciphertext is null and p.password_nonce is null
                    and p.password_key_version is null
                    and ((p.state='created' and o.status='succeeded')
                        or (p.state='failed' and o.status='failed'))
            ) then
            raise exception 'person create secret is retained until settlement' using errcode = '55000';
        end if;
    end if;
    return new;
end $$;


--
-- Name: preserve_secret_payload_owner(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.preserve_secret_payload_owner() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare erased boolean;
begin
    if tg_op='DELETE' then
        if old.payload_owner_request_id is not null then
            raise exception 'owned secret identity cannot be deleted' using errcode='UR121';
        end if;
        return old;
    end if;
    if tg_op='UPDATE' and (new.payload_owner_request_id is distinct from old.payload_owner_request_id
        or (old.payload_owner_request_id is not null and row(new.id,new.name) is distinct from row(old.id,old.name))) then
        raise exception 'secret payload ownership is immutable' using errcode='23514';
    end if;
    if new.payload_owner_request_id is not null then
        -- HTTP writers already hold Request. Direct row-first writes may not
        -- wait here: cleanup can hold Request while waiting for this Secret.
        perform id from template_run_request where id=new.payload_owner_request_id for update nowait;
        select exists(select 1 from run r join run_payload_cleanup c on c.run_id=r.id
                      where r.template_run_request_id=new.payload_owner_request_id) into erased;
        if (tg_op='INSERT' and erased) or (new.ciphertext is null and not erased)
            or (erased and row(new.ciphertext,new.nonce,new.key_version) is distinct from row(null::bytea,null::bytea,null::integer)) then
            raise exception 'run payload was removed' using errcode='UR121';
        end if;
    end if;
    return new;
end;
$$;


--
-- Name: principal_identity_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.principal_identity_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.identity_provider is distinct from old.identity_provider
       or new.subject is distinct from old.subject
       or (old.oidc_issuer is not null and new.oidc_issuer is distinct from old.oidc_issuer) then
        raise exception 'principal identity is immutable';
    end if;
    return new;
end;
$$;


--
-- Name: resource_batch_attach_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_attach_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare
    owner_id uuid;
    owner_source uuid;
    operation_owner uuid;
    operation_source uuid;
    operation_status text;
    operation_request jsonb;
    item resource_batch_item%rowtype;
begin
    select principal_id, source_id into strict owner_id, owner_source
      from resource_batch where id = new.batch_id for update;
    if exists (select 1 from resource_batch_round
               where batch_id = new.batch_id and state in ('planned', 'confirmed')) then
        raise exception 'attempts must be created between rounds';
    end if;
    if new.operation_id is not null then
        select requested_by_principal_id, source_id, status, request
          into strict operation_owner, operation_source, operation_status, operation_request
          from resource_operation where id = new.operation_id for update;
        select * into strict item from resource_batch_item where batch_id = new.batch_id and id = new.item_id;
        if operation_owner <> owner_id or operation_source <> owner_source or operation_status <> 'planned'
            or operation_request #>> '{target,kind}' is distinct from item.target_kind
            or operation_request #>> '{target,ref,source_id}' is distinct from owner_source::text
            or operation_request #>> '{target,ref,resource_type}' is distinct from item.resource_type
            or operation_request #>> '{target,ref,external_id}' is distinct from item.external_id
            or operation_request ->> 'operation' is distinct from item.operation then
            raise exception 'batch attachment requires an owned planned operation matching the item';
        end if;
    end if;
    return new;
end;
$$;


--
-- Name: resource_batch_control_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_control_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception 'batch deletion is not permitted';
    end if;
    if row(new.id, new.principal_id, new.source_id, new.idempotency_key,
        new.input_fingerprint, new.concurrency, new.created_at) is distinct from
        row(old.id, old.principal_id, old.source_id, old.idempotency_key,
        old.input_fingerprint, old.concurrency, old.created_at)
        or new.revision <> old.revision + 1 or new.updated_at < old.updated_at then
        raise exception 'invalid batch identity or revision';
    end if;
    return new;
end;
$$;


--
-- Name: resource_batch_immutable_row(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_immutable_row() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    raise exception 'batch selection and attempt history are immutable';
end;
$$;


--
-- Name: resource_batch_item_insert_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_item_insert_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    perform 1 from resource_batch where id = new.batch_id for update;
    if exists (select 1 from resource_batch_round where batch_id = new.batch_id) then
        raise exception 'batch selection is sealed by its first round';
    end if;
    return new;
end;
$$;


--
-- Name: resource_batch_member_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_member_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare
    round_state text;
    attached_operation uuid;
begin
    if tg_op = 'DELETE' then
        raise exception 'batch round membership is immutable';
    end if;
    perform 1 from resource_batch where id = new.batch_id for update;
    select state into strict round_state from resource_batch_round
      where batch_id = new.batch_id and id = new.round_id;
    if tg_op = 'INSERT' then
        if round_state <> 'planned' or new.admission <> 'pending' then
            raise exception 'members must be pending and added to a planned round';
        end if;
        return new;
    end if;
    if row(new.batch_id, new.round_id, new.item_id, new.attempt_id) is distinct from
        row(old.batch_id, old.round_id, old.item_id, old.attempt_id)
        or round_state <> 'confirmed' or old.admission <> 'pending'
        or new.admission not in ('admitted', 'denied') then
        raise exception 'invalid batch admission decision';
    end if;
    if new.admission = 'admitted' then
        select operation_id into strict attached_operation from resource_batch_attempt
          where batch_id = new.batch_id and item_id = new.item_id and id = new.attempt_id;
        if attached_operation is null then
            raise exception 'a planning failure cannot be admitted';
        end if;
    end if;
    return new;
end;
$$;


--
-- Name: resource_batch_operation_admission_allowed(uuid); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_operation_admission_allowed(operation_id uuid) RETURNS boolean
    LANGUAGE sql STABLE
    AS $_$
    select $1 is not null and (not exists (select 1 from resource_batch_attempt a where a.operation_id = $1)
        or exists (
            select 1 from resource_batch_attempt a
            join resource_batch_round_member m on m.batch_id = a.batch_id
                and m.item_id = a.item_id and m.attempt_id = a.id
            where a.operation_id = $1 and m.admission = 'admitted'
        ));
$_$;


--
-- Name: resource_batch_round_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_batch_round_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare
    next_ordinal integer;
begin
    if tg_op = 'DELETE' then
        raise exception 'batch round deletion is not permitted';
    end if;
    perform 1 from resource_batch where id = new.batch_id for update;
    if tg_op = 'INSERT' then
        select coalesce(max(ordinal) + 1, 0) into next_ordinal
          from resource_batch_round where batch_id = new.batch_id;
        if new.ordinal <> next_ordinal or new.state <> 'planned'
            or exists (select 1 from resource_batch_round where batch_id = new.batch_id and state in ('planned', 'confirmed')) then
            raise exception 'invalid new batch round';
        end if;
        return new;
    end if;
    if row(new.id, new.batch_id, new.ordinal, new.created_at) is distinct from
        row(old.id, old.batch_id, old.ordinal, old.created_at)
        or not ((old.state = 'planned' and new.state in ('confirmed', 'stopped'))
             or (old.state = 'confirmed' and new.state in ('stopped', 'completed')))
        or (old.confirmed_at is not null and new.confirmed_at is distinct from old.confirmed_at)
        or (old.state = 'planned' and new.state = 'stopped' and new.confirmed_at is not null)
        or (new.state = 'confirmed' and not exists
            (select 1 from resource_batch_round_member where round_id = old.id)) then
        raise exception 'invalid batch round transition';
    end if;
    return new;
end;
$$;


--
-- Name: resource_cleanup_isolation_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_cleanup_isolation_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'run cleanup requires read committed' using errcode = '25000';
    end if;
    return new;
end;
$$;


--
-- Name: resource_object_effect_guard_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_object_effect_guard_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare owner_status text; owner_lease uuid; owner_error text;
begin
    if tg_op = 'DELETE' then
        if old.status = 'unknown' then
            raise exception 'unknown resource effect cannot be released';
        end if;
        select status, lease_id, error->>'code' into owner_status, owner_lease, owner_error from resource_operation where id=old.operation_id;
        if owner_lease is distinct from old.lease_id or owner_status not in ('succeeded','failed')
           or (owner_status = 'failed' and (owner_error is null or owner_error not in
               ('unsupported','invalid_request','invalid_cursor','not_found','permission_denied','conflict','invalid_secret','identity_mismatch'))) then
            raise exception 'resource effect has no proven terminal outcome';
        end if;
        return old;
    end if;
    if row(new.source_id,new.resource_type,new.external_id,new.identity_digest,new.operation_id,new.lease_id)
       is distinct from row(old.source_id,old.resource_type,old.external_id,old.identity_digest,old.operation_id,old.lease_id)
       or old.status <> 'running' or new.status <> 'unknown' then
        raise exception 'resource effect guard identity is immutable';
    end if;
    return new;
end;
$$;


--
-- Name: resource_operation_execution_step_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_operation_execution_step_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if old.execution_step_id is not null and new.execution_step_id is distinct from old.execution_step_id then
        raise exception 'resource execution step is immutable';
    end if;
    if old.execution_step_id is null and new.execution_step_id is not null and not (
        old.status in ('planned', 'queued') and new.status = 'running'
        and exists(select 1 from run_step s join run r on r.id=s.run_id
                   where s.id=new.execution_step_id and s.phase='execution'
                   and r.temporal_run_id=new.temporal_run_id
                   and r.temporal_workflow_id=new.temporal_workflow_id)
    ) then
        raise exception 'resource execution binding requires its accepted running step';
    end if;
    return new;
end;
$$;


--
-- Name: resource_operation_identity_and_terminal_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_operation_identity_and_terminal_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception 'resource operation deletion is not permitted';
    end if;
    if row(new.id, new.requested_by_principal_id, new.source_id, new.request,
           new.idempotency_key, new.observation_id, new.safe_plan, new.source_updated_at,
           new.provider_package, new.provider_kind, new.content_digest, new.resource_spec,
           new.action_pin, new.wrapper_pin, new.created_at)
       is distinct from
       row(old.id, old.requested_by_principal_id, old.source_id, old.request,
           old.idempotency_key, old.observation_id, old.safe_plan, old.source_updated_at,
           old.provider_package, old.provider_kind, old.content_digest, old.resource_spec,
           old.action_pin, old.wrapper_pin, old.created_at) then
        raise exception 'resource operation identity is immutable';
    end if;
    if old.status in ('succeeded', 'failed', 'unknown') and new is distinct from old then
        raise exception 'terminal or unknown resource operation is immutable';
    end if;
    if (old.lease_id is not null and new.lease_id is distinct from old.lease_id)
        or (old.lease_expires_at is not null and new.lease_expires_at is distinct from old.lease_expires_at)
        or (old.temporal_run_id is not null and new.temporal_run_id is distinct from old.temporal_run_id)
        or (old.temporal_workflow_id is not null and new.temporal_workflow_id is distinct from old.temporal_workflow_id) then
        raise exception 'bound resource operation identity is immutable';
    end if;
    if new.status <> old.status and not (
        (old.status = 'planned' and new.status in ('queued', 'running', 'failed')) or
        (old.status = 'queued' and new.status in ('running', 'failed')) or
        (old.status = 'running' and new.status in ('succeeded', 'failed', 'unknown'))
    ) then
        raise exception 'invalid resource operation state transition';
    end if;
    if new.status = 'running' and (new.lease_id is null or new.lease_expires_at is null) then
        raise exception 'running resource operation requires a lease';
    end if;
    if row(new.result, new.error) is distinct from row(old.result, old.error) and not (
        (old.status in ('planned', 'queued') and new.status = 'failed' and old.lease_id is null
         and new.lease_id is null and old.result is null and old.error is null and new.result is null
         and (new.error->>'code' in ('permission_denied', 'identity_mismatch', 'conflict')
              or (old.status = 'queued' and new.error->>'code' = 'timeout'
                  and old.updated_at <= clock_timestamp() - interval '2 minutes'))) or
        (
        old.status = 'running' and new.status in ('succeeded', 'failed', 'unknown') and
        old.lease_id is not null and old.result is null and old.error is null and
        ((new.status = 'succeeded' and new.result is not null and new.error is null) or
         (new.status in ('failed', 'unknown') and new.result is null and new.error is not null))
        )
    ) then
        raise exception 'resource operation outcome requires first running completion';
    end if;
    if new.status in ('succeeded', 'failed', 'unknown') and
       ((new.status = 'succeeded' and (new.result is null or new.error is not null)) or
        (new.status in ('failed', 'unknown') and (new.result is not null or new.error is null))) then
        raise exception 'invalid resource operation outcome';
    end if;
    if new.status = 'unknown' and new.error->>'code' is distinct from 'effect_unknown' then
        raise exception 'unknown resource operation requires effect_unknown';
    end if;
    return new;
end;
$$;


--
-- Name: resource_operation_intent_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_operation_intent_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'DELETE' then
        raise exception 'resource intent identity must be retained';
    end if;
    if row(new.id, new.run_id, new.step_id, new.requested_by_principal_id,
           new.source_id, new.intent, new.provider_pin, new.plan_action_pin,
           new.observation_id, new.created_at)
       is distinct from
       row(old.id, old.run_id, old.step_id, old.requested_by_principal_id,
           old.source_id, old.intent, old.provider_pin, old.plan_action_pin,
           old.observation_id, old.created_at) then
        raise exception 'accepted resource intent is immutable';
    end if;
    if old.status <> 'pending' and new is distinct from old then
        raise exception 'completed resource planning is immutable';
    end if;
    if old.status = 'pending' and new.status = 'pending' and new is distinct from old then
        raise exception 'pending resource intent cannot be rewritten';
    end if;
    return new;
end;
$$;


--
-- Name: resource_operation_lock_temporal_binding(text); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_operation_lock_temporal_binding(temporal text) RETURNS void
    LANGUAGE plpgsql
    AS $$
declare
    parent uuid;
    request uuid;
    recorded_request uuid;
begin
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'resource binding requires read committed'
            using errcode = '25000';
    end if;
    if temporal is null or btrim(temporal) = '' then
        raise exception 'resource binding requires a temporal identity'
            using errcode = '22023';
    end if;
    if not pg_try_advisory_xact_lock(hashtextextended('urm:resource-binding:' || temporal, 0)) then
        raise exception 'resource run binding is busy' using errcode = '55P03';
    end if;

    select r.id, r.template_run_request_id into parent, request
        from run r where r.temporal_run_id = temporal;
    if not found then
        return;
    end if;
    if request is not null then
        perform id from template_run_request where id = request for update nowait;
    end if;
    select r.template_run_request_id into recorded_request
        from run r where r.id = parent and r.temporal_run_id = temporal
        for update nowait;
    if not found or recorded_request is distinct from request then
        raise exception 'resource run provenance changed' using errcode = '55000';
    end if;
    if exists(select 1 from run_payload_cleanup where run_id = parent) then
        raise exception 'resource run data was removed' using errcode = 'UR121';
    end if;
end;
$$;


--
-- Name: resource_operation_temporal_binding_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_operation_temporal_binding_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op = 'UPDATE' and row(new.temporal_run_id, new.temporal_workflow_id)
        is not distinct from row(old.temporal_run_id, old.temporal_workflow_id) then
        return new;
    end if;
    if new.temporal_run_id is null and new.temporal_workflow_id is null then
        return new;
    end if;
    if new.temporal_run_id is null or new.temporal_workflow_id is null
        or btrim(new.temporal_workflow_id) = '' then
        raise exception 'resource binding requires both temporal identities'
            using errcode = '22023';
    end if;
    perform resource_operation_lock_temporal_binding(new.temporal_run_id);
    return new;
end;
$$;


--
-- Name: resource_run_insert_binding_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.resource_run_insert_binding_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    perform resource_operation_lock_temporal_binding(new.temporal_run_id);
    return new;
end;
$$;


--
-- Name: retention_scrub_dry(jsonb, boolean, boolean, boolean); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.retention_scrub_dry(value jsonb, payload boolean, logs boolean, outputs boolean) RETURNS jsonb
    LANGUAGE plpgsql IMMUTABLE
    AS $$
declare item jsonb; items jsonb := '[]'::jsonb;
begin
    if value is null then return null; end if;
    if logs then value:=jsonb_set(value,'{run,error}','null'::jsonb,false); end if;
    for item in select * from jsonb_array_elements(value->'steps'->'steps') loop
        if payload then item:=jsonb_set(item,'{inputs}','null'::jsonb,false); end if;
        if logs then item:=jsonb_set(item,'{detail}','null'::jsonb,false); end if;
        if outputs then item:=jsonb_set(item,'{outputs}','null'::jsonb,false); end if;
        items:=items || jsonb_build_array(item);
    end loop;
    return jsonb_set(value,'{steps,steps}',items,false);
end;
$$;


--
-- Name: run_decision_wait_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_decision_wait_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare parent uuid; request uuid;
begin
    if tg_op='DELETE' then raise exception 'decision history cannot be deleted' using errcode='UR121'; end if;
    parent:=new.run_id;
    select template_run_request_id into request from run where id=parent for update nowait;
    if request is distinct from new.template_run_request_id
       or exists(select 1 from run_payload_cleanup where run_id=parent) then
        raise exception 'decision run is not active' using errcode='UR121'; end if;
    -- The decision owner reconciles a stopped run by canceling an unresolved
    -- wait. This records lifecycle only; no accepted decision may change.
    if not exists(select 1 from run where id=parent and status='running') then
        if tg_op='UPDATE' and old.status in ('waiting','decided') and new.status='canceled'
           and new.revision=old.revision+1
           and (to_jsonb(new)-array['status','revision','updated_at'])=(to_jsonb(old)-array['status','revision','updated_at']) then
            return new; end if;
        raise exception 'decision run is not active' using errcode='UR121';
    end if;
    if tg_op='UPDATE' then
        if row(new.id,new.run_id,new.template_run_request_id,new.node_id,new.occurrence,new.kind,new.assignees,new.deadline_at,new.opened_at)
           is distinct from row(old.id,old.run_id,old.template_run_request_id,old.node_id,old.occurrence,old.kind,old.assignees,old.deadline_at,old.opened_at)
           or old.status in ('completed','canceled','expired')
           or (old.decision_id is not null and row(new.decision_id,new.decision_revision,new.action,new.decided_by_principal_id,new.decided_at)
               is distinct from row(old.decision_id,old.decision_revision,old.action,old.decided_by_principal_id,old.decided_at)) then
            raise exception 'decision identity is immutable' using errcode='UR121'; end if;
    end if;
    return new;
end;
$$;


--
-- Name: run_form_correction_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_form_correction_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.predecessor_id is distinct from old.predecessor_id then
        raise exception using errcode='UR120', message='form predecessor is immutable';
    end if;
    if not new.payload_removed and
       (new.initial_values is distinct from old.initial_values or
        new.diagnostics is distinct from old.diagnostics or
        (old.decision is not null and new.decision is distinct from old.decision)) then
        raise exception using errcode='UR120', message='form proposal and decision are immutable';
    end if;
    if new.payload_removed and
       (new.initial_values is not null or new.diagnostics is not null or new.decision is not null) then
        raise exception using errcode='UR120', message='removed form payload cannot be restored';
    end if;
    return new;
end;
$$;


--
-- Name: run_form_wait_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_form_wait_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if exists(select 1 from run_payload_cleanup where run_id=old.run_id and payload_at is not null) then
        if new.payload_removed and new.values is null and new.initial_values is null and new.diagnostics is null and new.decision is null and new.input_fingerprint_ciphertext is null
            and new.input_fingerprint_nonce is null and new.input_fingerprint_key_version is null and old.status='cleared'
            and (to_jsonb(new)-array['payload_removed','values','initial_values','diagnostics','decision','input_fingerprint_ciphertext','input_fingerprint_nonce','input_fingerprint_key_version','delivery_revision','next_delivery_at','updated_at'])=
                (to_jsonb(old)-array['payload_removed','values','initial_values','diagnostics','decision','input_fingerprint_ciphertext','input_fingerprint_nonce','input_fingerprint_key_version','delivery_revision','next_delivery_at','updated_at'])
            and new.delivery_revision>=old.delivery_revision then return new; end if;
        raise exception 'run payload was removed' using errcode='UR121';
    end if;
    if new.payload_removed then raise exception 'payload removal requires parent fence' using errcode='UR121'; end if;
    if row(new.run_id,new.step_id,new.attempt,new.template_run_request_id,new.requested_by_principal_id,new.schema,new.deadline_at,new.opened_at)
       is distinct from row(old.run_id,old.step_id,old.attempt,old.template_run_request_id,old.requested_by_principal_id,old.schema,old.deadline_at,old.opened_at) then
        raise exception using errcode='UR163', message='form wait identity is immutable'; end if;
    if (old.status='cleared' and new.status<>'cleared') or (old.status='submitted' and new.status='waiting') or new.revision<old.revision or new.delivery_revision<old.delivery_revision then
        raise exception using errcode='UR163', message='form wait cannot regress'; end if;
    if (old.status='cleared' and row(new.outcome,new.values,new.submission_id,new.input_fingerprint_ciphertext,new.input_fingerprint_nonce,new.input_fingerprint_key_version,new.revision)
        is distinct from row(old.outcome,old.values,old.submission_id,old.input_fingerprint_ciphertext,old.input_fingerprint_nonce,old.input_fingerprint_key_version,old.revision))
        or (old.submission_id is not null and row(new.submission_id,new.input_fingerprint_ciphertext,new.input_fingerprint_nonce,new.input_fingerprint_key_version)
        is distinct from row(old.submission_id,old.input_fingerprint_ciphertext,old.input_fingerprint_nonce,old.input_fingerprint_key_version)) then
        raise exception using errcode='UR163', message='form submission and outcome are immutable'; end if;
    if new.revision>old.revision then new.next_delivery_at:=clock_timestamp(); end if;
    return new;
end;
$$;


--
-- Name: run_identity_and_terminal_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_identity_and_terminal_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare c run_payload_cleanup%rowtype; expected run%rowtype;
begin
    select * into c from run_payload_cleanup where run_id=old.id;
    if found then
        expected:=old;
        if c.log_at is not null then expected.error:=null; end if;
        if new is distinct from expected then raise exception 'run identity cannot be changed or restored' using errcode='UR121'; end if;
        return new;
    end if;
    if row(new.temporal_workflow_id,new.temporal_run_id,new.workflow_type,new.started_at,new.is_dry_run,new.template_name,new.template_revision,new.schedule_id,new.template_run_request_id)
       is distinct from row(old.temporal_workflow_id,old.temporal_run_id,old.workflow_type,old.started_at,old.is_dry_run,old.template_name,old.template_revision,old.schedule_id,old.template_run_request_id) then
        raise exception using errcode='UR160', message='run identity is immutable'; end if;
    if old.status<>'running' then
        if new.status<>old.status then raise exception using errcode='UR160', message='run outcome is terminal'; end if;
        new.finished_at:=old.finished_at; new.error:=old.error; new.updated_at:=old.updated_at;
    end if;
    return new;
end;
$$;


--
-- Name: run_payload_cleanup_unavailable_reason(uuid); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_payload_cleanup_unavailable_reason(target uuid) RETURNS text
    LANGUAGE sql STABLE
    AS $$
    select case
        when r.status not in ('succeeded','failed','canceled') then 'running'
        when (r.workflow_type='urm.run-template' and q.id is null)
             or (q.id is not null and (r.workflow_type<>'urm.run-template'
                or row(q.temporal_run_id,q.template_name,q.template_revision,q.dry_run,q.schedule_id)
                   is distinct from row(r.temporal_run_id,r.template_name,r.template_revision,r.is_dry_run,r.schedule_id)))
             then 'identity_unavailable'
        when exists(select 1 from resource_operation op where op.temporal_run_id=r.temporal_run_id)
             or exists(select 1 from resource_operation_intent i where i.run_id=r.id)
             or exists(select 1 from run_step s join resource_operation_intent i on i.step_id=s.id where s.run_id=r.id)
             or exists(select 1 from run_step s join resource_operation op on op.execution_step_id=s.id where s.run_id=r.id)
             or (q.id is not null and exists (
                 with recursive family(id) as (
                     select q.id union
                     select case when c.parent_request_id=f.id then c.child_request_id else c.parent_request_id end
                     from family f join template_run_child c on f.id in (c.parent_request_id,c.child_request_id)
                 )
                 select 1 from family f join run fr on fr.template_run_request_id=f.id
                 where exists(select 1 from resource_operation op where op.temporal_run_id=fr.temporal_run_id)
                    or exists(select 1 from resource_operation_intent i where i.run_id=fr.id)
                    or exists(select 1 from run_step s join resource_operation_intent i on i.step_id=s.id where s.run_id=fr.id)
                    or exists(select 1 from run_step s join resource_operation op on op.execution_step_id=s.id where s.run_id=fr.id)
             )) then 'resource_operation_retained'
        when r.finished_at is null and r.workflow_type <> 'urm.sync-source' then 'running'
        when (q.id is not null and q.status not in ('succeeded','failed','canceled'))
             or exists(select 1 from run_form_wait w where w.run_id=r.id
                       and (w.status<>'cleared' or w.delivery_revision<w.revision))
             or exists(select 1 from run_decision_wait d where d.run_id=r.id and d.status in ('waiting','decided'))
             or (q.id is not null and exists (
                 with recursive family(id) as (
                     select q.id union
                     select case when c.parent_request_id=f.id then c.child_request_id else c.parent_request_id end
                     from family f join template_run_child c on f.id in (c.parent_request_id,c.child_request_id)
                 )
                 select 1 from family f join template_run_request fq on fq.id=f.id
                 left join run fr on fr.template_run_request_id=fq.id
                 where fq.status not in ('succeeded','failed','canceled')
                     or fr.id is null or fr.status not in ('succeeded','failed','canceled') or fr.finished_at is null
                    or exists(select 1 from run_form_wait fw where fw.run_id=fr.id and (fw.status<>'cleared' or fw.delivery_revision<fw.revision))
                    or exists(select 1 from run_decision_wait dw where dw.run_id=fr.id and dw.status in ('waiting','decided'))
             ))
             then 'lifecycle_pending'
        else null end
    from run r left join template_run_request q on q.id=r.template_run_request_id where r.id=target;
$$;


--
-- Name: run_request_provenance_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_request_provenance_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.template_run_request_id is null then
        if new.workflow_type = 'urm.run-template' then
            raise exception using errcode='UR160', message='template run requires request provenance';
        end if;
    elsif new.workflow_type <> 'urm.run-template' or not exists (
        select 1 from template_run_request q where q.id=new.template_run_request_id
          and row(q.temporal_run_id,q.template_name,q.template_revision,q.dry_run,q.schedule_id)
              is not distinct from row(new.temporal_run_id,new.template_name,new.template_revision,new.is_dry_run,new.schedule_id)
    ) then
        raise exception using errcode='UR160', message='template run request provenance does not match';
    end if;
    return new;
end;
$$;


--
-- Name: run_step_attempt_human_limit(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.run_step_attempt_human_limit() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if new.max_attempts is null and not exists (
        select 1 from run_step s join run r on r.id=s.run_id
        join template_run_request q on q.id=r.template_run_request_id
        where s.id=new.step_id and s.phase='execution'
          and r.workflow_type='urm.run-template' and not r.is_dry_run and not q.dry_run
          and q.temporal_run_id=r.temporal_run_id
          and q.execution_manifest->>'state'='pinned'
          and q.execution_manifest->'late_forms' ? s.node_id
          and exists (select 1 from jsonb_array_elements(q.body->'nodes') n
                      where n->>'id'=s.node_id and n->>'type'='form')
    ) then
        raise exception using errcode='UR120',
            message='nullable attempt limit requires a pinned human form';
    end if;
    return new;
end;
$$;


--
-- Name: template_run_child_authority_matches(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.template_run_child_authority_matches() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if not exists (
        select 1 from template_run_request parent join template_run_request child
            on child.id = new.child_request_id
        where parent.id = new.parent_request_id
          and row(parent.requested_by_principal_id, parent.authority_token_id, parent.authority_permission_ceiling)
              is not distinct from
              row(child.requested_by_principal_id, child.authority_token_id, child.authority_permission_ceiling)
    ) then
        raise exception 'child request execution authority differs from parent' using errcode='UR160';
    end if;
    return new;
end $$;


--
-- Name: template_run_child_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.template_run_child_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if tg_op='INSERT' then
        perform id from template_run_request where id=new.parent_request_id for update nowait;
        perform id from template_run_request where id=new.child_request_id for update nowait;
        if new.input_fingerprint is null or exists (
            select 1 from run r join run_payload_cleanup c on c.run_id=r.id
            where r.template_run_request_id in (new.parent_request_id,new.child_request_id)) then
            raise exception 'child inputs were removed' using errcode='UR121'; end if;
        return new;
    end if;
    if tg_op='DELETE' then raise exception 'child request linkage is immutable' using errcode='UR121'; end if;
    if row(new.parent_request_id,new.node_id,new.occurrence,new.child_request_id)
       is distinct from row(old.parent_request_id,old.node_id,old.occurrence,old.child_request_id)
       or old.input_fingerprint is null or new.input_fingerprint is not null
       or not exists(select 1 from run r join run_payload_cleanup c on c.run_id=r.id
           where r.template_run_request_id in (old.parent_request_id,old.child_request_id)
             and c.payload_at is not null and run_payload_cleanup_unavailable_reason(r.id) is null) then
        raise exception 'child request identity or fingerprint is immutable' using errcode='UR121'; end if;
    return new;
end;
$$;


--
-- Name: template_run_request_authority_immutable(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.template_run_request_authority_immutable() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
begin
    if row(new.requested_by_principal_id, new.authority_token_id, new.authority_permission_ceiling)
        is distinct from row(old.requested_by_principal_id, old.authority_token_id, old.authority_permission_ceiling) then
        raise exception 'template request execution authority is immutable' using errcode='UR160';
    end if;
    return new;
end $$;


--
-- Name: template_run_request_identity_and_terminal_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.template_run_request_identity_and_terminal_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare c run_payload_cleanup%rowtype; expected template_run_request%rowtype;
begin
    select c1.* into c from run_payload_cleanup c1 join run r on r.id=c1.run_id where r.template_run_request_id=old.id;
    if found then
        expected:=old;
        if c.payload_at is not null then expected.variables:='{}'::jsonb; expected.install_vars:='{}'::jsonb; end if;
        if c.log_at is not null then expected.error:=null; end if;
        expected.dry_result:=retention_scrub_dry(old.dry_result,c.payload_at is not null,c.log_at is not null,c.output_at is not null);
        if new is distinct from expected then raise exception 'run payload cannot be changed or restored' using errcode='UR121'; end if;
        return new;
    end if;
    if row(new.template_id,new.template_name,new.template_revision,new.dry_run,new.requested_by_principal_id,new.body,new.variables,new.execution_manifest,new.schedule_id,new.fire_key,new.install_vars)
       is distinct from row(old.template_id,old.template_name,old.template_revision,old.dry_run,old.requested_by_principal_id,old.body,old.variables,old.execution_manifest,old.schedule_id,old.fire_key,old.install_vars)
       or (old.temporal_run_id is not null and new.temporal_run_id is distinct from old.temporal_run_id) then
        raise exception using errcode='UR160', message='template request identity is immutable'; end if;
    if old.status in ('succeeded','failed','canceled') then
        if new.status<>old.status or new.temporal_run_id is distinct from old.temporal_run_id then
            raise exception using errcode='UR160', message='template request outcome is terminal'; end if;
        new.error:=old.error; new.updated_at:=old.updated_at;
    elsif old.status='started' and new.status='pending' then
        raise exception using errcode='UR160', message='template request cannot return to pending';
    end if;
    return new;
end;
$$;


--
-- Name: template_run_resource_context_fence(); Type: FUNCTION; Schema: public; Owner: -
--

CREATE FUNCTION public.template_run_resource_context_fence() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
declare
    parent_status text;
    temporal text;
    parent_run uuid;
begin
    if current_setting('transaction_isolation') <> 'read committed' then
        raise exception 'resource context requires read committed' using errcode = '25000';
    end if;
    if tg_op = 'UPDATE' then
        raise exception 'resource context is immutable' using errcode = '55000';
    end if;
    select status, temporal_run_id into parent_status, temporal
      from template_run_request where id = coalesce(new.request_id, old.request_id)
      for update nowait;
    if not found then
        raise exception 'resource context request missing' using errcode = '23503';
    end if;
    -- Take the same reservation as 0017 without its retained-data predicate:
    -- deletion is permitted precisely when the payload marker already exists.
    if temporal is not null and not pg_try_advisory_xact_lock(
        hashtextextended('urm:resource-binding:' || temporal, 0)
    ) then
        raise exception 'resource run binding is busy' using errcode = '55P03';
    end if;
    select id into parent_run from run
      where template_run_request_id = coalesce(new.request_id, old.request_id)
      for update nowait;
    if tg_op = 'INSERT' then
        if parent_status <> 'pending' or temporal is not null or parent_run is not null then
            raise exception 'resource context acceptance is closed' using errcode = '55000';
        end if;
        return new;
    end if;
    if parent_run is null or not exists (
        select 1 from run_payload_cleanup where run_id = parent_run and payload_at is not null
    ) then
        raise exception 'resource context deletion requires payload cleanup' using errcode = '55000';
    end if;
    return old;
end;
$$;




--
-- Name: access_account_resolution; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.access_account_resolution (
    step_id uuid NOT NULL,
    request_id uuid NOT NULL,
    run_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    source_id uuid NOT NULL,
    input_fingerprint bytea NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT access_account_resolution_input_fingerprint_check CHECK ((octet_length(input_fingerprint) = 32))
);


--
-- Name: access_grant; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.access_grant (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    person_id uuid NOT NULL,
    account_id uuid NOT NULL,
    group_id uuid NOT NULL,
    granted_by_principal_id uuid,
    granted_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone,
    revoked_at timestamp with time zone,
    revoked_by_principal_id uuid,
    apply_state text DEFAULT 'recorded'::text NOT NULL,
    applied_at timestamp with time zone,
    apply_error text,
    revoke_reason text,
    membership_removed_at timestamp with time zone,
    remove_error text,
    ownership text DEFAULT 'unknown'::text NOT NULL,
    write_operation_id uuid,
    write_kind text,
    write_started_at timestamp with time zone,
    write_finished_at timestamp with time zone,
    process_command_id uuid,
    provider_receipt jsonb NOT NULL,
    CONSTRAINT access_grant_apply_state_check CHECK ((apply_state = ANY (ARRAY['pending'::text, 'applied'::text, 'recorded'::text, 'failed'::text]))),
    CONSTRAINT access_grant_ownership_check CHECK ((ownership = ANY (ARRAY['urm'::text, 'adopted'::text, 'unknown'::text]))),
    CONSTRAINT access_grant_receipt_shape CHECK ((jsonb_typeof(provider_receipt) = 'object'::text)),
    CONSTRAINT access_grant_revoke_reason_check CHECK (((revoke_reason IS NULL) OR (revoke_reason = ANY (ARRAY['manual'::text, 'expired'::text])))),
    CONSTRAINT access_grant_write_claim_shape CHECK ((((write_operation_id IS NULL) AND (write_kind IS NULL) AND (write_started_at IS NULL) AND (write_finished_at IS NULL)) OR ((write_operation_id IS NOT NULL) AND (write_kind IS NOT NULL) AND (write_started_at IS NOT NULL)))),
    CONSTRAINT access_grant_write_kind_check CHECK ((write_kind = ANY (ARRAY['apply'::text, 'remove'::text])))
);


--
-- Name: access_grant_renewal; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.access_grant_renewal (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    grant_id uuid NOT NULL,
    renewed_by_principal_id uuid,
    renewed_at timestamp with time zone DEFAULT now() NOT NULL,
    previous_expires_at timestamp with time zone NOT NULL,
    new_expires_at timestamp with time zone NOT NULL,
    previous_notice_policy jsonb,
    new_notice_policy jsonb,
    previous_notice_window_id uuid,
    new_notice_window_id uuid,
    process_command_id uuid,
    CONSTRAINT access_grant_renewal_check CHECK ((new_expires_at > previous_expires_at))
);


--
-- Name: access_process_command; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.access_process_command (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    request_id uuid NOT NULL,
    run_id uuid NOT NULL,
    step_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    action text NOT NULL,
    initiating_attempt integer NOT NULL,
    authorized_attempt integer NOT NULL,
    input_fingerprint bytea NOT NULL,
    grant_ids uuid[] NOT NULL,
    mutation_result jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT access_process_command_action_check CHECK ((action = ANY (ARRAY['access.grant'::text, 'access.adopt'::text, 'access.renew'::text, 'access.revoke'::text]))),
    CONSTRAINT access_process_command_check CHECK ((authorized_attempt >= initiating_attempt)),
    CONSTRAINT access_process_command_initiating_attempt_check CHECK ((initiating_attempt >= 1)),
    CONSTRAINT access_process_command_input_fingerprint_check CHECK ((octet_length(input_fingerprint) = 32)),
    CONSTRAINT access_process_command_mutation_result_check CHECK ((jsonb_typeof(mutation_result) = 'object'::text))
);


--
-- Name: access_process_effect; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.access_process_effect (
    command_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    write_grant_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    kind text NOT NULL,
    step_id uuid NOT NULL,
    attempt integer NOT NULL,
    started_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    completed_at timestamp with time zone,
    result jsonb,
    CONSTRAINT access_process_effect_attempt_check CHECK ((attempt >= 1)),
    CONSTRAINT access_process_effect_check CHECK (((completed_at IS NULL) = (result IS NULL))),
    CONSTRAINT access_process_effect_kind_check CHECK ((kind = ANY (ARRAY['apply'::text, 'remove'::text]))),
    CONSTRAINT access_process_effect_result_check CHECK (((result IS NULL) OR (jsonb_typeof(result) = 'object'::text)))
);


--
-- Name: account; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.account (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_id uuid NOT NULL,
    external_id text NOT NULL,
    person_id uuid,
    attributes jsonb DEFAULT '{}'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    absent_since timestamp with time zone,
    locator_dn text,
    directory_retired_at timestamp with time zone,
    directory_retirement_operation_id uuid,
    CONSTRAINT account_directory_retirement_shape CHECK (((directory_retired_at IS NULL) = (directory_retirement_operation_id IS NULL))),
    CONSTRAINT account_external_id_nonblank CHECK ((external_id ~ '[^[:space:]]'::text))
);


--
-- Name: api_token; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.api_token (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    principal_id uuid NOT NULL,
    name text NOT NULL,
    token_hash bytea NOT NULL,
    permissions text[] NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone,
    revoked_at timestamp with time zone,
    last_used_at timestamp with time zone,
    CONSTRAINT api_token_name_check CHECK (((length(name) >= 1) AND (length(name) <= 100))),
    CONSTRAINT api_token_permissions_check CHECK ((cardinality(permissions) > 0))
);


--
-- Name: audit_event; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.audit_event (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    actor_principal_id uuid,
    action text NOT NULL,
    target text NOT NULL,
    occurred_at timestamp with time zone DEFAULT now() NOT NULL,
    run_id uuid
);


--
-- Name: branding; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.branding (
    singleton boolean DEFAULT true NOT NULL,
    light_primary text DEFAULT '#171717'::text NOT NULL,
    dark_primary text DEFAULT '#ededed'::text NOT NULL,
    version uuid DEFAULT gen_random_uuid() NOT NULL,
    logo_png bytea,
    favicon_png bytea,
    CONSTRAINT branding_check CHECK (((logo_png IS NULL) = (favicon_png IS NULL))),
    CONSTRAINT branding_dark_primary_check CHECK ((dark_primary ~ '^#[0-9a-f]{6}$'::text)),
    CONSTRAINT branding_favicon_png_check CHECK ((octet_length(favicon_png) <= 65536)),
    CONSTRAINT branding_light_primary_check CHECK ((light_primary ~ '^#[0-9a-f]{6}$'::text)),
    CONSTRAINT branding_logo_png_check CHECK ((octet_length(logo_png) <= 4194304)),
    CONSTRAINT branding_singleton_check CHECK (singleton)
);


--
-- Name: directory_group; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.directory_group (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_id uuid NOT NULL,
    external_id text NOT NULL,
    attributes jsonb DEFAULT '{}'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    absent_since timestamp with time zone,
    locator_dn text,
    directory_retired_at timestamp with time zone,
    directory_retirement_operation_id uuid,
    CONSTRAINT directory_group_external_id_nonblank CHECK ((external_id ~ '[^[:space:]]'::text)),
    CONSTRAINT directory_group_retirement_shape CHECK (((directory_retired_at IS NULL) = (directory_retirement_operation_id IS NULL)))
);


--
-- Name: form; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.form (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    schema jsonb NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    published boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT form_revision_check CHECK ((revision > 0))
);


--
-- Name: grant_notice_stage; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.grant_notice_stage (
    window_id uuid NOT NULL,
    stage_id text NOT NULL,
    "position" integer NOT NULL,
    timing_kind text NOT NULL,
    offset_seconds bigint,
    source_id uuid,
    current_source_id uuid,
    recipients jsonb NOT NULL,
    subject text NOT NULL,
    body text NOT NULL,
    CONSTRAINT grant_notice_stage_body_check CHECK ((char_length(body) <= 4000)),
    CONSTRAINT grant_notice_stage_check CHECK ((((timing_kind = 'expired'::text) AND (offset_seconds IS NULL)) OR ((timing_kind = 'before_expiry'::text) AND (offset_seconds IS NOT NULL) AND ((offset_seconds >= 0) AND (offset_seconds <= 315360000))))),
    CONSTRAINT grant_notice_stage_check1 CHECK (((current_source_id IS NULL) OR (current_source_id = source_id))),
    CONSTRAINT grant_notice_stage_position_check CHECK ((("position" >= 0) AND ("position" < 20))),
    CONSTRAINT grant_notice_stage_stage_id_check CHECK ((stage_id ~ '^[A-Za-z0-9_-]{1,64}$'::text)),
    CONSTRAINT grant_notice_stage_subject_check CHECK (((char_length(subject) >= 1) AND (char_length(subject) <= 160))),
    CONSTRAINT grant_notice_stage_timing_kind_check CHECK ((timing_kind = ANY (ARRAY['before_expiry'::text, 'expired'::text])))
);


--
-- Name: grant_notice_window; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.grant_notice_window (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    grant_id uuid NOT NULL,
    expires_at timestamp with time zone,
    policy jsonb,
    current boolean DEFAULT true NOT NULL,
    delivery_semantics text DEFAULT 'safe_retry'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    process_command_id uuid,
    CONSTRAINT grant_notice_window_delivery_semantics_check CHECK ((delivery_semantics = 'safe_retry'::text)),
    CONSTRAINT grant_notice_window_policy_check CHECK (((policy IS NULL) OR ((jsonb_typeof(policy) = 'object'::text) AND (jsonb_typeof((policy -> 'stages'::text)) = 'array'::text) AND (jsonb_array_length((policy -> 'stages'::text)) <= 20))))
);


--
-- Name: group_membership; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.group_membership (
    account_id uuid NOT NULL,
    group_id uuid NOT NULL
);


--
-- Name: group_role_mapping; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.group_role_mapping (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    group_name text NOT NULL,
    role_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);


--
-- Name: install_vars; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.install_vars (
    singleton boolean DEFAULT true NOT NULL,
    schema jsonb NOT NULL,
    "values" jsonb DEFAULT '{}'::jsonb NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT install_vars_schema_object_check CHECK ((jsonb_typeof(schema) = 'object'::text)),
    CONSTRAINT install_vars_singleton_check CHECK (singleton),
    CONSTRAINT install_vars_values_object_check CHECK ((jsonb_typeof("values") = 'object'::text))
);


--
-- Name: local_admin; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.local_admin (
    singleton boolean DEFAULT true NOT NULL,
    principal_id uuid NOT NULL,
    password_hash text NOT NULL,
    credential_version uuid DEFAULT gen_random_uuid() NOT NULL,
    CONSTRAINT local_admin_password_hash_check CHECK (((length(password_hash) >= 32) AND (length(password_hash) <= 512))),
    CONSTRAINT local_admin_singleton_check CHECK (singleton)
);


--
-- Name: mailbox; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.mailbox (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_id uuid NOT NULL,
    external_id text NOT NULL,
    address text NOT NULL,
    enabled boolean NOT NULL,
    quota_bytes bigint,
    used_bytes bigint,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    absent_since timestamp with time zone
);


--
-- Name: notification_delivery; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.notification_delivery (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid,
    rule_id text,
    event text,
    source_id uuid,
    mail_to text,
    subject text NOT NULL,
    body text NOT NULL,
    last_state text DEFAULT 'pending'::text NOT NULL,
    last_reason text,
    attempt_count integer DEFAULT 0 NOT NULL,
    claim_token uuid,
    lease_expires_at timestamp with time zone,
    next_attempt_at timestamp with time zone DEFAULT now() NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    sent_at timestamp with time zone,
    failed_at timestamp with time zone,
    window_id uuid,
    stage_id text,
    recipient_key text,
    last_attempt_token uuid,
    delivery_semantics text DEFAULT 'at_least_once'::text NOT NULL,
    CONSTRAINT notification_delivery_delivery_semantics_check CHECK ((delivery_semantics = ANY (ARRAY['at_least_once'::text, 'safe_retry'::text]))),
    CONSTRAINT notification_delivery_lease CHECK (((last_state = 'sending'::text) = ((claim_token IS NOT NULL) AND (lease_expires_at IS NOT NULL)))),
    CONSTRAINT notification_delivery_owner CHECK ((((run_id IS NOT NULL) AND (rule_id IS NOT NULL) AND (event IS NOT NULL) AND (window_id IS NULL) AND (stage_id IS NULL) AND (recipient_key IS NULL) AND (source_id IS NOT NULL) AND (mail_to IS NOT NULL) AND (delivery_semantics = 'at_least_once'::text)) OR ((run_id IS NULL) AND (rule_id IS NULL) AND (event IS NULL) AND (window_id IS NOT NULL) AND (stage_id IS NOT NULL) AND (recipient_key IS NOT NULL) AND (delivery_semantics = 'safe_retry'::text)))),
    CONSTRAINT notification_delivery_state_check CHECK ((last_state = ANY (ARRAY['pending'::text, 'sending'::text, 'sent'::text, 'failed'::text, 'uncertain'::text, 'invalidated'::text]))),
    CONSTRAINT process_notification_delivery_attempt_count_check CHECK ((attempt_count >= 0)),
    CONSTRAINT process_notification_delivery_body_check CHECK ((char_length(body) <= 4000)),
    CONSTRAINT process_notification_delivery_event_check CHECK ((event = ANY (ARRAY['run.succeeded'::text, 'run.failed'::text, 'run.canceled'::text]))),
    CONSTRAINT process_notification_delivery_mail_to_check CHECK (((char_length(mail_to) >= 3) AND (char_length(mail_to) <= 254))),
    CONSTRAINT process_notification_delivery_rule_id_check CHECK (((char_length(rule_id) >= 1) AND (char_length(rule_id) <= 64))),
    CONSTRAINT process_notification_delivery_subject_check CHECK (((char_length(subject) >= 1) AND (char_length(subject) <= 160)))
);


--
-- Name: permission; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.permission (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL
);


--
-- Name: person; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    primary_source_id uuid NOT NULL,
    display_name text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    retired_at timestamp with time zone,
    retired_by_principal_id uuid,
    retire_reason text
);


--
-- Name: person_create_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person_create_request (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_id uuid NOT NULL,
    login text NOT NULL,
    given_name text NOT NULL,
    surname text NOT NULL,
    mail text NOT NULL,
    password_ciphertext bytea,
    password_nonce bytea,
    password_key_version integer,
    state text DEFAULT 'pending'::text NOT NULL,
    error text,
    person_id uuid,
    requested_by_principal_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT person_create_request_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'created'::text, 'failed'::text])))
);


--
-- Name: person_create_resource_origin; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person_create_resource_origin (
    request_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    source_id uuid NOT NULL,
    requester_id uuid NOT NULL,
    intent_fingerprint bytea NOT NULL,
    secret_name text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT person_create_resource_origin_intent_fingerprint_check CHECK ((octet_length(intent_fingerprint) = 32))
);


--
-- Name: person_manager; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person_manager (
    person_id uuid NOT NULL,
    manager_person_id uuid NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT person_manager_check CHECK (((manager_person_id IS NULL) OR (manager_person_id <> person_id)))
);


--
-- Name: person_offboarding_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person_offboarding_request (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    person_id uuid NOT NULL,
    requested_by_principal_id uuid,
    reason text,
    state text DEFAULT 'pending'::text NOT NULL,
    error text,
    temporal_run_id text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT person_offboarding_request_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'running'::text, 'completed'::text, 'failed'::text])))
);


--
-- Name: person_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.person_request (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_name text NOT NULL,
    payload jsonb NOT NULL,
    state text DEFAULT 'pending_approval'::text NOT NULL,
    requested_by_principal_id uuid,
    requested_at timestamp with time zone DEFAULT now() NOT NULL,
    decided_by_principal_id uuid,
    decided_at timestamp with time zone,
    reason text,
    source_request_id uuid,
    error text,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT person_request_state_check CHECK ((state = ANY (ARRAY['pending_approval'::text, 'approved'::text, 'created'::text, 'rejected'::text, 'failed'::text])))
);


--
-- Name: plugin_manifest; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.plugin_manifest (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    package text NOT NULL,
    kind text NOT NULL,
    name text NOT NULL,
    config_schema jsonb,
    inputs_schema jsonb,
    outputs_schema jsonb,
    undo text,
    example_output jsonb,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    description text,
    content_digest text NOT NULL,
    distribution_version text,
    form_check boolean DEFAULT false NOT NULL,
    resource_spec jsonb,
    CONSTRAINT plugin_manifest_content_digest_syntax CHECK ((content_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT plugin_manifest_description_length CHECK (((description IS NULL) OR (length(description) <= 4000))),
    CONSTRAINT plugin_manifest_distribution_version_metadata CHECK (((distribution_version IS NULL) OR ((char_length(distribution_version) >= 1) AND (char_length(distribution_version) <= 128) AND (distribution_version ~ '[^[:space:]]'::text) AND (distribution_version !~ '[[:cntrl:]]'::text)))),
    CONSTRAINT plugin_manifest_form_check_action CHECK (((NOT form_check) OR ((kind = 'action'::text) AND (undo IS NULL))))
);


--
-- Name: principal; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.principal (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    subject text NOT NULL,
    display_name text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    last_login_at timestamp with time zone,
    identity_provider text DEFAULT 'oidc'::text NOT NULL,
    oidc_issuer text,
    oidc_groups text[],
    oidc_issued_at bigint,
    authorization_verified_at timestamp with time zone,
    local_verified_credential_version uuid,
    evidence_revision bigint DEFAULT 0 NOT NULL,
    oidc_epoch_conflict boolean DEFAULT false NOT NULL,
    CONSTRAINT principal_authorization_basis CHECK ((((authorization_verified_at IS NULL) AND (oidc_groups IS NULL) AND (oidc_issued_at IS NULL) AND (local_verified_credential_version IS NULL) AND (NOT oidc_epoch_conflict)) OR ((identity_provider = 'oidc'::text) AND (authorization_verified_at IS NOT NULL) AND (oidc_issuer IS NOT NULL) AND (oidc_groups IS NOT NULL) AND (oidc_issued_at IS NOT NULL) AND (local_verified_credential_version IS NULL) AND (evidence_revision > 0)) OR ((identity_provider = 'local'::text) AND (authorization_verified_at IS NOT NULL) AND (local_verified_credential_version IS NOT NULL) AND (oidc_issuer IS NULL) AND (oidc_groups IS NULL) AND (oidc_issued_at IS NULL) AND (NOT oidc_epoch_conflict) AND (evidence_revision > 0)))),
    CONSTRAINT principal_evidence_revision_check CHECK ((evidence_revision >= 0)),
    CONSTRAINT principal_identity_provider_check CHECK ((identity_provider = ANY (ARRAY['oidc'::text, 'local'::text])))
);


--
-- Name: principal_preference; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.principal_preference (
    principal_id uuid NOT NULL,
    telemetry_consent text,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT principal_preference_telemetry_consent_check CHECK (((telemetry_consent IS NULL) OR (telemetry_consent = ANY (ARRAY['granted'::text, 'denied'::text]))))
);


--
-- Name: process_notification; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.process_notification (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    rule_id text NOT NULL,
    event text NOT NULL,
    principal_id uuid NOT NULL,
    subject text NOT NULL,
    body text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    read_at timestamp with time zone,
    CONSTRAINT process_notification_body_check CHECK ((char_length(body) <= 4000)),
    CONSTRAINT process_notification_event_check CHECK ((event = ANY (ARRAY['run.succeeded'::text, 'run.failed'::text, 'run.canceled'::text]))),
    CONSTRAINT process_notification_rule_id_check CHECK (((char_length(rule_id) >= 1) AND (char_length(rule_id) <= 64))),
    CONSTRAINT process_notification_subject_check CHECK (((char_length(subject) >= 1) AND (char_length(subject) <= 160)))
);


--
-- Name: resource_batch; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    principal_id uuid NOT NULL,
    source_id uuid NOT NULL,
    idempotency_key text NOT NULL,
    input_fingerprint bytea NOT NULL,
    concurrency integer NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT resource_batch_concurrency_check CHECK (((concurrency >= 1) AND (concurrency <= 10))),
    CONSTRAINT resource_batch_idempotency_key_check CHECK (((char_length(idempotency_key) >= 1) AND (char_length(idempotency_key) <= 128))),
    CONSTRAINT resource_batch_input_fingerprint_check CHECK ((octet_length(input_fingerprint) = 32)),
    CONSTRAINT resource_batch_revision_check CHECK ((revision >= 1))
);


--
-- Name: resource_batch_attempt; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch_attempt (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    batch_id uuid NOT NULL,
    item_id uuid NOT NULL,
    ordinal integer NOT NULL,
    operation_id uuid,
    planning_failure text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT resource_batch_attempt_check CHECK (((operation_id IS NULL) <> (planning_failure IS NULL))),
    CONSTRAINT resource_batch_attempt_ordinal_check CHECK ((ordinal >= 0)),
    CONSTRAINT resource_batch_attempt_planning_failure_check CHECK ((planning_failure = ANY (ARRAY['invalid'::text, 'permission_denied'::text, 'not_found'::text, 'conflict'::text, 'unavailable'::text])))
);


--
-- Name: resource_batch_item; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch_item (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    batch_id uuid NOT NULL,
    ordinal integer NOT NULL,
    selection_fingerprint bytea NOT NULL,
    target_kind text NOT NULL,
    resource_type text NOT NULL,
    external_id text,
    operation text NOT NULL,
    CONSTRAINT resource_batch_item_check CHECK ((((target_kind = 'object'::text) AND (external_id IS NOT NULL) AND (char_length(external_id) > 0)) OR ((target_kind = 'collection'::text) AND (external_id IS NULL)))),
    CONSTRAINT resource_batch_item_operation_check CHECK ((char_length(operation) > 0)),
    CONSTRAINT resource_batch_item_ordinal_check CHECK ((ordinal >= 0)),
    CONSTRAINT resource_batch_item_resource_type_check CHECK ((char_length(resource_type) > 0)),
    CONSTRAINT resource_batch_item_selection_fingerprint_check CHECK ((octet_length(selection_fingerprint) = 32)),
    CONSTRAINT resource_batch_item_target_kind_check CHECK ((target_kind = ANY (ARRAY['object'::text, 'collection'::text])))
);


--
-- Name: resource_batch_round; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch_round (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    batch_id uuid NOT NULL,
    ordinal integer NOT NULL,
    state text DEFAULT 'planned'::text NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    confirmed_at timestamp with time zone,
    stopped_at timestamp with time zone,
    completed_at timestamp with time zone,
    CONSTRAINT resource_batch_round_check CHECK ((((state = 'planned'::text) AND (confirmed_at IS NULL) AND (stopped_at IS NULL) AND (completed_at IS NULL)) OR ((state = 'confirmed'::text) AND (confirmed_at IS NOT NULL) AND (stopped_at IS NULL) AND (completed_at IS NULL)) OR ((state = 'stopped'::text) AND (stopped_at IS NOT NULL) AND (completed_at IS NULL)) OR ((state = 'completed'::text) AND (confirmed_at IS NOT NULL) AND (stopped_at IS NULL) AND (completed_at IS NOT NULL)))),
    CONSTRAINT resource_batch_round_ordinal_check CHECK ((ordinal >= 0)),
    CONSTRAINT resource_batch_round_state_check CHECK ((state = ANY (ARRAY['planned'::text, 'confirmed'::text, 'stopped'::text, 'completed'::text])))
);


--
-- Name: resource_operation; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_operation (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    source_id uuid NOT NULL,
    request jsonb NOT NULL,
    idempotency_key text NOT NULL,
    observation_id uuid,
    safe_plan jsonb NOT NULL,
    source_updated_at timestamp with time zone NOT NULL,
    provider_package text NOT NULL,
    provider_kind text NOT NULL,
    content_digest text NOT NULL,
    resource_spec jsonb NOT NULL,
    action_pin jsonb NOT NULL,
    wrapper_pin jsonb NOT NULL,
    status text DEFAULT 'planned'::text NOT NULL,
    temporal_run_id text,
    temporal_workflow_id text,
    lease_id uuid,
    lease_expires_at timestamp with time zone,
    result jsonb,
    error jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone,
    execution_step_id uuid,
    CONSTRAINT resource_operation_idempotency_key_check CHECK (((char_length(idempotency_key) >= 1) AND (char_length(idempotency_key) <= 128))),
    CONSTRAINT resource_operation_status_check CHECK ((status = ANY (ARRAY['planned'::text, 'queued'::text, 'running'::text, 'succeeded'::text, 'failed'::text, 'unknown'::text])))
);


--
-- Name: resource_batch_operation_payload_hold; Type: VIEW; Schema: public; Owner: -
--

CREATE VIEW public.resource_batch_operation_payload_hold AS
 SELECT a.operation_id,
    a.batch_id,
        CASE
            WHEN (o.status = ANY (ARRAY['planned'::text, 'queued'::text, 'running'::text, 'unknown'::text])) THEN 'operation_unfinished'::text
            WHEN (EXISTS ( SELECT 1
               FROM public.resource_batch_round r
              WHERE ((r.batch_id = a.batch_id) AND (r.state = ANY (ARRAY['planned'::text, 'confirmed'::text]))))) THEN 'round_unfinished'::text
            WHEN (EXISTS ( SELECT 1
               FROM public.resource_batch_round r
              WHERE ((r.batch_id = a.batch_id) AND (r.state = 'stopped'::text)))) THEN 'selection_stopped'::text
            ELSE 'retry_unfinished'::text
        END AS reason
   FROM (public.resource_batch_attempt a
     JOIN public.resource_operation o ON ((o.id = a.operation_id)))
  WHERE ((o.status = ANY (ARRAY['planned'::text, 'queued'::text, 'running'::text, 'unknown'::text])) OR (EXISTS ( SELECT 1
           FROM public.resource_batch_round r
          WHERE ((r.batch_id = a.batch_id) AND (r.state = ANY (ARRAY['planned'::text, 'confirmed'::text]))))) OR (EXISTS ( SELECT 1
           FROM public.resource_batch_round r
          WHERE ((r.batch_id = a.batch_id) AND (r.state = 'stopped'::text)))) OR (EXISTS ( SELECT 1
           FROM (public.resource_batch_attempt latest
             LEFT JOIN public.resource_operation latest_operation ON ((latest_operation.id = latest.operation_id)))
          WHERE ((latest.batch_id = a.batch_id) AND (NOT (EXISTS ( SELECT 1
                   FROM public.resource_batch_attempt later
                  WHERE ((later.item_id = latest.item_id) AND (later.ordinal > latest.ordinal))))) AND ((latest.planning_failure IS NOT NULL) OR (latest_operation.status = 'failed'::text))))));


--
-- Name: resource_batch_retry_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch_retry_request (
    batch_id uuid NOT NULL,
    idempotency_key text NOT NULL,
    input_fingerprint bytea NOT NULL,
    round_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT resource_batch_retry_request_idempotency_key_check CHECK (((char_length(idempotency_key) >= 1) AND (char_length(idempotency_key) <= 128))),
    CONSTRAINT resource_batch_retry_request_input_fingerprint_check CHECK ((octet_length(input_fingerprint) = 32))
);


--
-- Name: resource_batch_round_member; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_batch_round_member (
    batch_id uuid NOT NULL,
    round_id uuid NOT NULL,
    item_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    admission text DEFAULT 'pending'::text NOT NULL,
    denial_code text,
    decided_at timestamp with time zone,
    CONSTRAINT resource_batch_round_member_admission_check CHECK ((admission = ANY (ARRAY['pending'::text, 'admitted'::text, 'denied'::text]))),
    CONSTRAINT resource_batch_round_member_check CHECK ((((admission = 'pending'::text) AND (decided_at IS NULL) AND (denial_code IS NULL)) OR ((admission = 'admitted'::text) AND (decided_at IS NOT NULL) AND (denial_code IS NULL)) OR ((admission = 'denied'::text) AND (decided_at IS NOT NULL) AND (denial_code IS NOT NULL)))),
    CONSTRAINT resource_batch_round_member_denial_code_check CHECK ((denial_code = ANY (ARRAY['invalid'::text, 'permission_denied'::text, 'not_found'::text, 'conflict'::text, 'unavailable'::text])))
);


--
-- Name: resource_object_effect_guard; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_object_effect_guard (
    source_id uuid NOT NULL,
    resource_type text NOT NULL COLLATE pg_catalog."C",
    external_id text NOT NULL COLLATE pg_catalog."C",
    identity_digest bytea NOT NULL,
    operation_id uuid NOT NULL,
    lease_id uuid NOT NULL,
    status text NOT NULL,
    CONSTRAINT resource_object_effect_guard_check CHECK ((identity_digest = sha256(((convert_to(resource_type, 'UTF8'::name) || decode('00'::text, 'hex'::text)) || convert_to(external_id, 'UTF8'::name))))),
    CONSTRAINT resource_object_effect_guard_external_id_check CHECK (((char_length(external_id) >= 1) AND (char_length(external_id) <= 2048))),
    CONSTRAINT resource_object_effect_guard_resource_type_check CHECK (((char_length(resource_type) >= 1) AND (char_length(resource_type) <= 128))),
    CONSTRAINT resource_object_effect_guard_status_check CHECK ((status = ANY (ARRAY['running'::text, 'unknown'::text])))
);


--
-- Name: resource_operation_grant; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_operation_grant (
    principal_id uuid NOT NULL,
    source_id uuid NOT NULL,
    resource_type text NOT NULL,
    operation text NOT NULL,
    target text NOT NULL,
    external_ids text[] NOT NULL,
    attributes text[] NOT NULL,
    scope text DEFAULT 'target'::text NOT NULL,
    container_type text DEFAULT ''::text NOT NULL,
    CONSTRAINT resource_operation_grant_check CHECK ((((target = 'object'::text) AND (cardinality(external_ids) > 0)) OR ((target = 'collection'::text) AND (cardinality(external_ids) = 0)))),
    CONSTRAINT resource_operation_grant_check1 CHECK (((array_position(external_ids, NULL::text) IS NULL) AND (array_position(attributes, NULL::text) IS NULL))),
    CONSTRAINT resource_operation_grant_check2 CHECK ((((scope = 'target'::text) AND (container_type = ''::text)) OR ((scope = 'destination'::text) AND (target = 'object'::text) AND (container_type <> ''::text)))),
    CONSTRAINT resource_operation_grant_scope_check CHECK ((scope = ANY (ARRAY['target'::text, 'destination'::text]))),
    CONSTRAINT resource_operation_grant_target_check CHECK ((target = ANY (ARRAY['object'::text, 'collection'::text])))
);


--
-- Name: resource_operation_intent; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_operation_intent (
    id uuid NOT NULL,
    run_id uuid NOT NULL,
    step_id uuid NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    source_id uuid NOT NULL,
    intent jsonb NOT NULL,
    provider_pin jsonb NOT NULL,
    plan_action_pin jsonb NOT NULL,
    observation_id uuid,
    status text DEFAULT 'pending'::text NOT NULL,
    operation_id uuid,
    error jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone,
    CONSTRAINT resource_operation_intent_check CHECK (((operation_id IS NULL) OR (operation_id = id))),
    CONSTRAINT resource_operation_intent_check1 CHECK ((((status = 'pending'::text) AND (operation_id IS NULL) AND (error IS NULL) AND (completed_at IS NULL)) OR ((status = 'ready'::text) AND (operation_id IS NOT NULL) AND (operation_id = id) AND (error IS NULL) AND (completed_at IS NOT NULL)) OR ((status = 'failed'::text) AND (operation_id IS NULL) AND (error IS NOT NULL) AND (completed_at IS NOT NULL)))),
    CONSTRAINT resource_operation_intent_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'ready'::text, 'failed'::text])))
);


--
-- Name: resource_read_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.resource_read_request (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    source_id uuid NOT NULL,
    source_updated_at timestamp with time zone NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    request jsonb NOT NULL,
    provider_kind text NOT NULL,
    content_digest text NOT NULL,
    status text DEFAULT 'queued'::text NOT NULL,
    lease_id uuid,
    result jsonb,
    error jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    expires_at timestamp with time zone DEFAULT (now() + '00:00:30'::interval) NOT NULL,
    completed_at timestamp with time zone,
    CONSTRAINT resource_read_request_status_check CHECK ((status = ANY (ARRAY['queued'::text, 'running'::text, 'succeeded'::text, 'failed'::text])))
);


--
-- Name: retention_application; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.retention_application (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    policy_revision bigint NOT NULL,
    started_at timestamp with time zone NOT NULL,
    finished_at timestamp with time zone NOT NULL,
    status text NOT NULL,
    selected_runs integer NOT NULL,
    cleaned_runs integer NOT NULL,
    failed_runs integer NOT NULL,
    CONSTRAINT retention_application_check CHECK (((cleaned_runs + failed_runs) <= selected_runs)),
    CONSTRAINT retention_application_cleaned_runs_check CHECK ((cleaned_runs >= 0)),
    CONSTRAINT retention_application_failed_runs_check CHECK ((failed_runs >= 0)),
    CONSTRAINT retention_application_selected_runs_check CHECK ((selected_runs >= 0)),
    CONSTRAINT retention_application_status_check CHECK ((status = ANY (ARRAY['completed'::text, 'partial'::text, 'failed'::text])))
);


--
-- Name: retention_policy; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.retention_policy (
    singleton boolean DEFAULT true NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    enabled boolean DEFAULT false NOT NULL,
    payload_days integer,
    log_days integer,
    output_days integer,
    updated_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    next_due_at timestamp with time zone DEFAULT (clock_timestamp() + '00:01:00'::interval) NOT NULL,
    enabled_by uuid,
    cursor_finished_at timestamp with time zone,
    cursor_run_id uuid,
    CONSTRAINT retention_policy_check CHECK (((NOT enabled) OR ((enabled_by IS NOT NULL) AND (COALESCE(payload_days, log_days, output_days) IS NOT NULL)))),
    CONSTRAINT retention_policy_check1 CHECK (((cursor_finished_at IS NULL) = (cursor_run_id IS NULL))),
    CONSTRAINT retention_policy_log_days_check CHECK (((log_days >= 1) AND (log_days <= 36500))),
    CONSTRAINT retention_policy_output_days_check CHECK (((output_days >= 1) AND (output_days <= 36500))),
    CONSTRAINT retention_policy_payload_days_check CHECK (((payload_days >= 1) AND (payload_days <= 36500))),
    CONSTRAINT retention_policy_revision_check CHECK ((revision > 0)),
    CONSTRAINT retention_policy_singleton_check CHECK (singleton)
);


--
-- Name: role; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.role (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL
);


--
-- Name: role_permission; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.role_permission (
    role_id uuid NOT NULL,
    permission_id uuid NOT NULL
);


--
-- Name: run; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    temporal_workflow_id text NOT NULL,
    temporal_run_id text NOT NULL,
    workflow_type text NOT NULL,
    source_id uuid,
    status text NOT NULL,
    started_at timestamp with time zone NOT NULL,
    finished_at timestamp with time zone,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    cancel_requested_at timestamp with time zone,
    cancel_requested_by_principal_id uuid,
    is_dry_run boolean DEFAULT false NOT NULL,
    template_name text,
    template_revision bigint,
    schedule_id uuid,
    template_run_request_id uuid,
    CONSTRAINT run_request_provenance_shape CHECK ((((template_run_request_id IS NULL) AND (template_name IS NULL) AND (template_revision IS NULL) AND (schedule_id IS NULL) AND (NOT is_dry_run)) OR ((template_run_request_id IS NOT NULL) AND (template_name IS NOT NULL) AND (template_revision IS NOT NULL)))),
    CONSTRAINT run_status_check CHECK ((status = ANY (ARRAY['running'::text, 'succeeded'::text, 'failed'::text, 'canceled'::text]))),
    CONSTRAINT run_template_revision_check CHECK ((template_revision > 0))
);


--
-- Name: run_decision_wait; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_decision_wait (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    template_run_request_id uuid NOT NULL,
    node_id text NOT NULL,
    occurrence integer NOT NULL,
    kind text NOT NULL,
    status text DEFAULT 'waiting'::text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    action text,
    decision_id uuid,
    decision_revision bigint,
    decided_by_principal_id uuid,
    decided_at timestamp with time zone,
    assignees jsonb DEFAULT '[]'::jsonb NOT NULL,
    deadline_at timestamp with time zone,
    opened_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT run_decision_wait_action_check CHECK (((action IS NULL) OR ((kind = 'approval'::text) AND (action = ANY (ARRAY['approve'::text, 'reject'::text]))) OR ((kind = 'pause'::text) AND (action = ANY (ARRAY['resume'::text, 'skip'::text]))))),
    CONSTRAINT run_decision_wait_assignment_shape CHECK (((jsonb_typeof(assignees) = 'array'::text) AND ((kind <> 'pause'::text) OR (assignees = '[]'::jsonb)) AND ((kind <> 'approval'::text) OR (jsonb_array_length(assignees) > 0)))),
    CONSTRAINT run_decision_wait_deadline_shape CHECK (((deadline_at IS NULL) OR (deadline_at >= opened_at))),
    CONSTRAINT run_decision_wait_decision_revision_check CHECK (((decision_revision IS NULL) OR ((decision_revision > 0) AND (decision_revision < revision)))),
    CONSTRAINT run_decision_wait_kind_check CHECK ((kind = ANY (ARRAY['approval'::text, 'pause'::text]))),
    CONSTRAINT run_decision_wait_node_id_check CHECK (((char_length(node_id) >= 1) AND (char_length(node_id) <= 256))),
    CONSTRAINT run_decision_wait_occurrence_positive CHECK ((occurrence >= 1)),
    CONSTRAINT run_decision_wait_revision_positive CHECK ((revision > 0)),
    CONSTRAINT run_decision_wait_shape CHECK ((((status = 'waiting'::text) AND (action IS NULL) AND (decision_id IS NULL) AND (decision_revision IS NULL) AND (decided_by_principal_id IS NULL) AND (decided_at IS NULL)) OR ((status = ANY (ARRAY['decided'::text, 'completed'::text])) AND (action IS NOT NULL) AND (decision_id IS NOT NULL) AND (decision_revision IS NOT NULL) AND (decided_by_principal_id IS NOT NULL) AND (decided_at IS NOT NULL)) OR ((status = 'canceled'::text) AND (((action IS NULL) AND (decision_id IS NULL) AND (decision_revision IS NULL) AND (decided_by_principal_id IS NULL) AND (decided_at IS NULL)) OR ((action IS NOT NULL) AND (decision_id IS NOT NULL) AND (decision_revision IS NOT NULL) AND (decided_by_principal_id IS NOT NULL) AND (decided_at IS NOT NULL)))) OR ((status = 'expired'::text) AND (action IS NULL) AND (decision_id IS NULL) AND (decision_revision IS NULL) AND (decided_by_principal_id IS NULL) AND (decided_at IS NULL) AND (deadline_at IS NOT NULL)))),
    CONSTRAINT run_decision_wait_status_check CHECK ((status = ANY (ARRAY['waiting'::text, 'decided'::text, 'completed'::text, 'canceled'::text, 'expired'::text])))
);


--
-- Name: run_form_wait; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_form_wait (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    step_id uuid NOT NULL,
    attempt integer NOT NULL,
    template_run_request_id uuid NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    schema jsonb NOT NULL,
    deadline_at timestamp with time zone,
    status text DEFAULT 'waiting'::text NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    submission_id uuid,
    input_fingerprint_ciphertext bytea,
    input_fingerprint_nonce bytea,
    input_fingerprint_key_version integer,
    "values" jsonb,
    outcome text,
    delivery_revision bigint DEFAULT 0 NOT NULL,
    next_delivery_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    opened_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    payload_removed boolean DEFAULT false NOT NULL,
    initial_values jsonb,
    diagnostics jsonb,
    predecessor_id uuid,
    decision jsonb,
    CONSTRAINT run_form_wait_check CHECK (((delivery_revision >= 0) AND (delivery_revision <= revision))),
    CONSTRAINT run_form_wait_check1 CHECK ((((input_fingerprint_ciphertext IS NULL) AND (input_fingerprint_nonce IS NULL) AND (input_fingerprint_key_version IS NULL)) OR ((input_fingerprint_ciphertext IS NOT NULL) AND (input_fingerprint_nonce IS NOT NULL) AND (input_fingerprint_key_version IS NOT NULL) AND (octet_length(input_fingerprint_nonce) = 12) AND (input_fingerprint_key_version > 0)))),
    CONSTRAINT run_form_wait_outcome_check CHECK ((outcome = ANY (ARRAY['completed'::text, 'rejected'::text, 'timeout'::text, 'authorization_denied'::text, 'run_terminal'::text]))),
    CONSTRAINT run_form_wait_outcome_shape CHECK ((((NOT payload_removed) AND (((status = 'waiting'::text) AND (submission_id IS NULL) AND (input_fingerprint_ciphertext IS NULL) AND ("values" IS NULL) AND (outcome IS NULL)) OR ((status = 'submitted'::text) AND (submission_id IS NOT NULL) AND (input_fingerprint_ciphertext IS NOT NULL) AND ("values" IS NOT NULL) AND (outcome IS NULL)) OR ((status = 'cleared'::text) AND (outcome = ANY (ARRAY['completed'::text, 'rejected'::text])) AND (submission_id IS NOT NULL) AND (input_fingerprint_ciphertext IS NOT NULL) AND ("values" IS NOT NULL)) OR ((status = 'cleared'::text) AND (outcome = ANY (ARRAY['timeout'::text, 'authorization_denied'::text, 'run_terminal'::text])) AND ("values" IS NULL)))) OR (payload_removed AND (status = 'cleared'::text) AND ("values" IS NULL) AND (initial_values IS NULL) AND (diagnostics IS NULL) AND (decision IS NULL) AND (input_fingerprint_ciphertext IS NULL) AND (input_fingerprint_nonce IS NULL) AND (input_fingerprint_key_version IS NULL)))),
    CONSTRAINT run_form_wait_revision_check CHECK ((revision > 0)),
    CONSTRAINT run_form_wait_status_check CHECK ((status = ANY (ARRAY['waiting'::text, 'submitted'::text, 'cleared'::text])))
);


--
-- Name: run_payload_cleanup; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_payload_cleanup (
    run_id uuid NOT NULL,
    cleaned_at timestamp with time zone,
    cleaned_by_principal_id uuid,
    payload_at timestamp with time zone,
    payload_by uuid,
    log_at timestamp with time zone,
    log_by uuid,
    output_at timestamp with time zone,
    output_by uuid,
    CONSTRAINT retention_cleanup_shape CHECK ((((payload_at IS NULL) = (payload_by IS NULL)) AND ((log_at IS NULL) = (log_by IS NULL)) AND ((output_at IS NULL) = (output_by IS NULL)) AND ((cleaned_at IS NULL) = (cleaned_by_principal_id IS NULL)) AND ((cleaned_at IS NULL) OR ((payload_at IS NOT NULL) AND (log_at IS NOT NULL) AND (output_at IS NOT NULL))) AND ((payload_at IS NOT NULL) OR (log_at IS NOT NULL) OR (output_at IS NOT NULL))))
);


--
-- Name: run_step; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_step (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    run_id uuid NOT NULL,
    name text NOT NULL,
    node_id text NOT NULL,
    phase text NOT NULL,
    occurrence integer DEFAULT 1 NOT NULL,
    accepted_inputs jsonb,
    CONSTRAINT run_step_occurrence_check CHECK ((occurrence > 0)),
    CONSTRAINT run_step_phase_check CHECK ((phase = ANY (ARRAY['execution'::text, 'compensation'::text])))
);


--
-- Name: run_step_attempt; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_step_attempt (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    step_id uuid NOT NULL,
    attempt integer NOT NULL,
    max_attempts integer,
    status text NOT NULL,
    started_at timestamp with time zone NOT NULL,
    finished_at timestamp with time zone,
    detail text,
    inputs jsonb,
    outputs jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    open_fingerprint bytea,
    CONSTRAINT run_step_attempt_bounds CHECK ((max_attempts >= attempt)),
    CONSTRAINT run_step_attempt_positive CHECK ((attempt >= 1)),
    CONSTRAINT run_step_attempt_status_check CHECK ((status = ANY (ARRAY['running'::text, 'succeeded'::text, 'failed'::text, 'planned'::text])))
);


--
-- Name: run_step_log; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_step_log (
    attempt integer NOT NULL,
    seq integer NOT NULL,
    at timestamp with time zone NOT NULL,
    level text NOT NULL,
    message text NOT NULL,
    stream text DEFAULT 'log'::text NOT NULL,
    tool text,
    provider text,
    step_id uuid NOT NULL,
    CONSTRAINT run_step_log_attempt_positive CHECK ((attempt >= 1)),
    CONSTRAINT run_step_log_capture_tool CHECK (((stream = 'log'::text) OR (tool IS NOT NULL))),
    CONSTRAINT run_step_log_level CHECK ((level = ANY (ARRAY['debug'::text, 'info'::text, 'warning'::text, 'error'::text]))),
    CONSTRAINT run_step_log_provider_length CHECK (((provider IS NULL) OR ((length(provider) >= 1) AND (length(provider) <= 128)))),
    CONSTRAINT run_step_log_seq_positive CHECK ((seq >= 1)),
    CONSTRAINT run_step_log_stream CHECK ((stream = ANY (ARRAY['log'::text, 'stdout'::text, 'stderr'::text]))),
    CONSTRAINT run_step_log_tool_length CHECK (((tool IS NULL) OR ((length(tool) >= 1) AND (length(tool) <= 128))))
);


--
-- Name: run_step_tool_cleanup; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_step_tool_cleanup (
    attempt integer NOT NULL,
    cleaned_at timestamp with time zone DEFAULT now() NOT NULL,
    cleaned_by_principal_id uuid,
    step_id uuid NOT NULL,
    CONSTRAINT run_step_tool_cleanup_attempt_positive CHECK ((attempt >= 1))
);


--
-- Name: run_tool_artifact; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_tool_artifact (
    step_id uuid NOT NULL,
    attempt integer NOT NULL,
    invocation integer NOT NULL,
    ordinal integer NOT NULL,
    name text NOT NULL,
    content bytea,
    unavailable_reason text,
    bytes integer GENERATED ALWAYS AS (octet_length(content)) STORED,
    sha256 text GENERATED ALWAYS AS (encode(sha256(content), 'hex'::text)) STORED,
    CONSTRAINT run_tool_artifact_check CHECK (((content IS NULL) = (unavailable_reason IS NOT NULL))),
    CONSTRAINT run_tool_artifact_content_check CHECK ((octet_length(content) <= 1048576)),
    CONSTRAINT run_tool_artifact_name_check CHECK (((char_length(name) >= 1) AND (char_length(name) <= 160))),
    CONSTRAINT run_tool_artifact_ordinal_check CHECK (((ordinal >= 1) AND (ordinal <= 4))),
    CONSTRAINT run_tool_artifact_unavailable_reason_check CHECK ((unavailable_reason = ANY (ARRAY['not_found'::text, 'not_regular'::text, 'too_large'::text, 'read_failed'::text, 'sensitive_content'::text, 'attempt_limit'::text, 'not_captured'::text])))
);


--
-- Name: run_tool_result; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.run_tool_result (
    attempt integer NOT NULL,
    invocation integer NOT NULL,
    tool text NOT NULL,
    provider text,
    started_at timestamp with time zone NOT NULL,
    finished_at timestamp with time zone NOT NULL,
    outcome text NOT NULL,
    exit_code integer,
    stdout text NOT NULL,
    stderr text NOT NULL,
    stdout_truncated boolean DEFAULT false NOT NULL,
    stderr_truncated boolean DEFAULT false NOT NULL,
    stdout_line_split boolean DEFAULT false NOT NULL,
    stderr_line_split boolean DEFAULT false NOT NULL,
    redaction_gap boolean DEFAULT false NOT NULL,
    capture_errors text[] DEFAULT '{}'::text[] NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    step_id uuid NOT NULL,
    CONSTRAINT run_tool_result_attempt_positive CHECK ((attempt >= 1)),
    CONSTRAINT run_tool_result_exit_code CHECK ((((outcome = ANY (ARRAY['completed'::text, 'timed_out'::text])) AND (exit_code IS NOT NULL)) OR ((outcome = ANY (ARRAY['canceled'::text, 'launch_failed'::text])) AND (exit_code IS NULL)))),
    CONSTRAINT run_tool_result_invocation_range CHECK (((invocation >= 1) AND (invocation <= 64))),
    CONSTRAINT run_tool_result_outcome CHECK ((outcome = ANY (ARRAY['completed'::text, 'timed_out'::text, 'canceled'::text, 'launch_failed'::text]))),
    CONSTRAINT run_tool_result_stderr_bytes CHECK ((octet_length(stderr) <= 65536)),
    CONSTRAINT run_tool_result_stdout_bytes CHECK ((octet_length(stdout) <= 65536))
);


--
-- Name: secret; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.secret (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    ciphertext bytea,
    nonce bytea,
    key_version integer DEFAULT 1,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    payload_owner_request_id uuid,
    person_create_owner_request_id uuid,
    CONSTRAINT secret_payload_shape CHECK ((((ciphertext IS NOT NULL) AND (nonce IS NOT NULL) AND (key_version IS NOT NULL)) OR (((payload_owner_request_id IS NOT NULL) OR (person_create_owner_request_id IS NOT NULL)) AND (ciphertext IS NULL) AND (nonce IS NULL) AND (key_version IS NULL)))),
    CONSTRAINT secret_person_owner_exclusive CHECK (((person_create_owner_request_id IS NULL) OR (payload_owner_request_id IS NULL)))
);


--
-- Name: session; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.session (
    id text NOT NULL,
    data jsonb NOT NULL,
    expiry_date timestamp with time zone NOT NULL
);


--
-- Name: source; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.source (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    kind text NOT NULL,
    config jsonb DEFAULT '{}'::jsonb NOT NULL,
    capabilities jsonb,
    sync_schedule jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    sync_requested_at timestamp with time zone,
    requires_person_approval boolean DEFAULT false NOT NULL,
    memberships_observed_at timestamp with time zone
);


--
-- Name: template; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.template (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    name text NOT NULL,
    body jsonb NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    published boolean DEFAULT false NOT NULL,
    execution_manifest jsonb,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT template_publication_manifest CHECK ((((NOT published) OR (execution_manifest IS NOT NULL)) AND ((execution_manifest IS NULL) OR public.execution_manifest_is_pinned(execution_manifest)))),
    CONSTRAINT template_revision_check CHECK ((revision > 0))
);


--
-- Name: template_run_child; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.template_run_child (
    parent_request_id uuid NOT NULL,
    node_id text NOT NULL,
    occurrence bigint NOT NULL,
    child_request_id uuid NOT NULL,
    input_fingerprint bytea,
    CONSTRAINT template_run_child_check CHECK ((parent_request_id <> child_request_id)),
    CONSTRAINT template_run_child_input_fingerprint_check CHECK ((octet_length(input_fingerprint) = 32)),
    CONSTRAINT template_run_child_node_id_check CHECK ((node_id <> ''::text)),
    CONSTRAINT template_run_child_occurrence_check CHECK ((occurrence > 0))
);


--
-- Name: template_run_request; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.template_run_request (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    template_name text NOT NULL,
    template_id uuid NOT NULL,
    template_revision bigint NOT NULL,
    dry_run boolean DEFAULT false NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    body jsonb NOT NULL,
    variables jsonb DEFAULT '{}'::jsonb NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    temporal_run_id text,
    error text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    schedule_id uuid,
    fire_key text,
    execution_manifest jsonb NOT NULL,
    dry_result jsonb,
    install_vars jsonb DEFAULT '{}'::jsonb NOT NULL,
    traceparent text,
    authority_token_id uuid,
    authority_permission_ceiling text[],
    CONSTRAINT template_run_request_authority_pair_check CHECK ((((authority_token_id IS NULL) AND (authority_permission_ceiling IS NULL)) OR ((authority_token_id IS NOT NULL) AND (authority_permission_ceiling IS NOT NULL) AND public.execution_authority_ceiling_valid(authority_permission_ceiling)))),
    CONSTRAINT template_run_request_dry_result_check CHECK (((dry_result IS NULL) OR ((dry_run AND (jsonb_typeof(dry_result) = 'object'::text) AND (jsonb_typeof((dry_result -> 'run'::text)) = 'object'::text) AND (jsonb_typeof((dry_result -> 'steps'::text)) = 'object'::text) AND (jsonb_typeof(((dry_result -> 'steps'::text) -> 'steps'::text)) = 'array'::text) AND (((dry_result -> 'run'::text) ->> 'status'::text) = ANY (ARRAY['succeeded'::text, 'failed'::text])) AND (((dry_result -> 'run'::text) ->> 'is_dry_run'::text) = 'true'::text) AND (((dry_result -> 'run'::text) ->> 'template_run_request_id'::text) = (id)::text) AND (((dry_result -> 'run'::text) ->> 'temporal_run_id'::text) = temporal_run_id)) IS TRUE))),
    CONSTRAINT template_run_request_install_vars_object_check CHECK ((jsonb_typeof(install_vars) = 'object'::text)),
    CONSTRAINT template_run_request_pinned_manifest CHECK (public.execution_manifest_is_pinned(execution_manifest)),
    CONSTRAINT template_run_request_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'started'::text, 'succeeded'::text, 'failed'::text, 'canceled'::text]))),
    CONSTRAINT template_run_request_template_revision_check CHECK ((template_revision > 0))
);


--
-- Name: template_run_resource_context; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.template_run_resource_context (
    request_id uuid NOT NULL,
    observation_id uuid NOT NULL,
    provider_pin jsonb NOT NULL,
    observation jsonb NOT NULL
);


--
-- Name: template_schedule; Type: TABLE; Schema: public; Owner: -
--

CREATE TABLE public.template_schedule (
    id uuid DEFAULT gen_random_uuid() NOT NULL,
    template_id uuid NOT NULL,
    every_seconds integer NOT NULL,
    variables jsonb DEFAULT '{}'::jsonb NOT NULL,
    enabled boolean DEFAULT true NOT NULL,
    created_by_principal_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    template_revision bigint NOT NULL,
    CONSTRAINT template_schedule_every_seconds_check CHECK ((every_seconds > 0)),
    CONSTRAINT template_schedule_template_revision_check CHECK ((template_revision > 0))
);


--
-- Name: access_account_resolution access_account_resolution_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_account_resolution
    ADD CONSTRAINT access_account_resolution_pkey PRIMARY KEY (step_id);


--
-- Name: access_grant access_grant_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_pkey PRIMARY KEY (id);


--
-- Name: access_grant_renewal access_grant_renewal_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant_renewal
    ADD CONSTRAINT access_grant_renewal_pkey PRIMARY KEY (id);


--
-- Name: access_process_command access_process_command_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_pkey PRIMARY KEY (id);


--
-- Name: access_process_command access_process_command_step_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_step_id_key UNIQUE (step_id);


--
-- Name: access_process_effect access_process_effect_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_effect
    ADD CONSTRAINT access_process_effect_pkey PRIMARY KEY (command_id, grant_id, kind);


--
-- Name: account account_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.account
    ADD CONSTRAINT account_pkey PRIMARY KEY (id);


--
-- Name: account account_source_id_external_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.account
    ADD CONSTRAINT account_source_id_external_id_key UNIQUE (source_id, external_id);


--
-- Name: api_token api_token_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.api_token
    ADD CONSTRAINT api_token_pkey PRIMARY KEY (id);


--
-- Name: api_token api_token_token_hash_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.api_token
    ADD CONSTRAINT api_token_token_hash_key UNIQUE (token_hash);


--
-- Name: audit_event audit_event_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_event
    ADD CONSTRAINT audit_event_pkey PRIMARY KEY (id);


--
-- Name: branding branding_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.branding
    ADD CONSTRAINT branding_pkey PRIMARY KEY (singleton);


--
-- Name: directory_group directory_group_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.directory_group
    ADD CONSTRAINT directory_group_pkey PRIMARY KEY (id);


--
-- Name: directory_group directory_group_source_id_external_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.directory_group
    ADD CONSTRAINT directory_group_source_id_external_id_key UNIQUE (source_id, external_id);


--
-- Name: form form_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.form
    ADD CONSTRAINT form_name_key UNIQUE (name);


--
-- Name: form form_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.form
    ADD CONSTRAINT form_pkey PRIMARY KEY (id);


--
-- Name: grant_notice_stage grant_notice_stage_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_stage
    ADD CONSTRAINT grant_notice_stage_pkey PRIMARY KEY (window_id, stage_id);


--
-- Name: grant_notice_stage grant_notice_stage_window_id_position_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_stage
    ADD CONSTRAINT grant_notice_stage_window_id_position_key UNIQUE (window_id, "position");


--
-- Name: grant_notice_window grant_notice_window_id_grant_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_window
    ADD CONSTRAINT grant_notice_window_id_grant_id_key UNIQUE (id, grant_id);


--
-- Name: grant_notice_window grant_notice_window_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_window
    ADD CONSTRAINT grant_notice_window_pkey PRIMARY KEY (id);


--
-- Name: group_membership group_membership_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_membership
    ADD CONSTRAINT group_membership_pkey PRIMARY KEY (account_id, group_id);


--
-- Name: group_role_mapping group_role_mapping_group_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_role_mapping
    ADD CONSTRAINT group_role_mapping_group_name_key UNIQUE (group_name);


--
-- Name: group_role_mapping group_role_mapping_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_role_mapping
    ADD CONSTRAINT group_role_mapping_pkey PRIMARY KEY (id);


--
-- Name: install_vars install_vars_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.install_vars
    ADD CONSTRAINT install_vars_pkey PRIMARY KEY (singleton);


--
-- Name: local_admin local_admin_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_admin
    ADD CONSTRAINT local_admin_pkey PRIMARY KEY (singleton);


--
-- Name: local_admin local_admin_principal_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_admin
    ADD CONSTRAINT local_admin_principal_id_key UNIQUE (principal_id);


--
-- Name: mailbox mailbox_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mailbox
    ADD CONSTRAINT mailbox_pkey PRIMARY KEY (id);


--
-- Name: mailbox mailbox_source_id_external_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mailbox
    ADD CONSTRAINT mailbox_source_id_external_id_key UNIQUE (source_id, external_id);


--
-- Name: notification_delivery notification_delivery_grant_identity; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT notification_delivery_grant_identity UNIQUE (window_id, stage_id, recipient_key);


--
-- Name: notification_delivery notification_delivery_process_identity; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT notification_delivery_process_identity UNIQUE (run_id, rule_id, mail_to);


--
-- Name: permission permission_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.permission
    ADD CONSTRAINT permission_name_key UNIQUE (name);


--
-- Name: permission permission_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.permission
    ADD CONSTRAINT permission_pkey PRIMARY KEY (id);


--
-- Name: person_create_request person_create_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_request
    ADD CONSTRAINT person_create_request_pkey PRIMARY KEY (id);


--
-- Name: person_create_resource_origin person_create_resource_origin_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_operation_id_key UNIQUE (operation_id);


--
-- Name: person_create_resource_origin person_create_resource_origin_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_pkey PRIMARY KEY (request_id);


--
-- Name: person_create_resource_origin person_create_resource_origin_secret_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_secret_name_key UNIQUE (secret_name);


--
-- Name: person_manager person_manager_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_manager
    ADD CONSTRAINT person_manager_pkey PRIMARY KEY (person_id);


--
-- Name: person_offboarding_request person_offboarding_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_offboarding_request
    ADD CONSTRAINT person_offboarding_request_pkey PRIMARY KEY (id);


--
-- Name: person person_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person
    ADD CONSTRAINT person_pkey PRIMARY KEY (id);


--
-- Name: person_request person_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_request
    ADD CONSTRAINT person_request_pkey PRIMARY KEY (id);


--
-- Name: plugin_manifest plugin_manifest_package_kind_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_manifest
    ADD CONSTRAINT plugin_manifest_package_kind_name_key UNIQUE (package, kind, name);


--
-- Name: plugin_manifest plugin_manifest_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.plugin_manifest
    ADD CONSTRAINT plugin_manifest_pkey PRIMARY KEY (id);


--
-- Name: principal principal_identity_provider_subject_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.principal
    ADD CONSTRAINT principal_identity_provider_subject_key UNIQUE (identity_provider, subject);


--
-- Name: principal principal_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.principal
    ADD CONSTRAINT principal_pkey PRIMARY KEY (id);


--
-- Name: principal_preference principal_preference_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.principal_preference
    ADD CONSTRAINT principal_preference_pkey PRIMARY KEY (principal_id);


--
-- Name: notification_delivery process_notification_delivery_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT process_notification_delivery_pkey PRIMARY KEY (id);


--
-- Name: process_notification process_notification_identity; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.process_notification
    ADD CONSTRAINT process_notification_identity UNIQUE (run_id, rule_id, principal_id);


--
-- Name: process_notification process_notification_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.process_notification
    ADD CONSTRAINT process_notification_pkey PRIMARY KEY (id);


--
-- Name: resource_batch_attempt resource_batch_attempt_batch_id_item_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_batch_id_item_id_id_key UNIQUE (batch_id, item_id, id);


--
-- Name: resource_batch_attempt resource_batch_attempt_item_id_ordinal_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_item_id_ordinal_key UNIQUE (item_id, ordinal);


--
-- Name: resource_batch_attempt resource_batch_attempt_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_operation_id_key UNIQUE (operation_id);


--
-- Name: resource_batch_attempt resource_batch_attempt_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_pkey PRIMARY KEY (id);


--
-- Name: resource_batch_item resource_batch_item_batch_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_item
    ADD CONSTRAINT resource_batch_item_batch_id_id_key UNIQUE (batch_id, id);


--
-- Name: resource_batch_item resource_batch_item_batch_id_ordinal_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_item
    ADD CONSTRAINT resource_batch_item_batch_id_ordinal_key UNIQUE (batch_id, ordinal);


--
-- Name: resource_batch_item resource_batch_item_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_item
    ADD CONSTRAINT resource_batch_item_pkey PRIMARY KEY (id);


--
-- Name: resource_batch resource_batch_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch
    ADD CONSTRAINT resource_batch_pkey PRIMARY KEY (id);


--
-- Name: resource_batch resource_batch_principal_id_idempotency_key_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch
    ADD CONSTRAINT resource_batch_principal_id_idempotency_key_key UNIQUE (principal_id, idempotency_key);


--
-- Name: resource_batch_retry_request resource_batch_retry_request_batch_id_round_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_retry_request
    ADD CONSTRAINT resource_batch_retry_request_batch_id_round_id_key UNIQUE (batch_id, round_id);


--
-- Name: resource_batch_retry_request resource_batch_retry_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_retry_request
    ADD CONSTRAINT resource_batch_retry_request_pkey PRIMARY KEY (batch_id, idempotency_key);


--
-- Name: resource_batch_round resource_batch_round_batch_id_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round
    ADD CONSTRAINT resource_batch_round_batch_id_id_key UNIQUE (batch_id, id);


--
-- Name: resource_batch_round resource_batch_round_batch_id_ordinal_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round
    ADD CONSTRAINT resource_batch_round_batch_id_ordinal_key UNIQUE (batch_id, ordinal);


--
-- Name: resource_batch_round_member resource_batch_round_member_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round_member
    ADD CONSTRAINT resource_batch_round_member_pkey PRIMARY KEY (round_id, attempt_id);


--
-- Name: resource_batch_round_member resource_batch_round_member_round_id_item_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round_member
    ADD CONSTRAINT resource_batch_round_member_round_id_item_id_key UNIQUE (round_id, item_id);


--
-- Name: resource_batch_round resource_batch_round_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round
    ADD CONSTRAINT resource_batch_round_pkey PRIMARY KEY (id);


--
-- Name: resource_object_effect_guard resource_object_effect_guard_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_object_effect_guard
    ADD CONSTRAINT resource_object_effect_guard_operation_id_key UNIQUE (operation_id);


--
-- Name: resource_object_effect_guard resource_object_effect_guard_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_object_effect_guard
    ADD CONSTRAINT resource_object_effect_guard_pkey PRIMARY KEY (source_id, identity_digest);


--
-- Name: resource_operation_grant resource_operation_grant_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_grant
    ADD CONSTRAINT resource_operation_grant_pkey PRIMARY KEY (principal_id, source_id, resource_type, operation, target, scope, container_type);


--
-- Name: resource_operation_intent resource_operation_intent_operation_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_operation_id_key UNIQUE (operation_id);


--
-- Name: resource_operation_intent resource_operation_intent_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_pkey PRIMARY KEY (id);


--
-- Name: resource_operation_intent resource_operation_intent_step_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_step_id_key UNIQUE (step_id);


--
-- Name: resource_operation resource_operation_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_pkey PRIMARY KEY (id);


--
-- Name: resource_operation resource_operation_requested_by_principal_id_idempotency_ke_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_requested_by_principal_id_idempotency_ke_key UNIQUE (requested_by_principal_id, idempotency_key);


--
-- Name: resource_read_request resource_read_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_read_request
    ADD CONSTRAINT resource_read_request_pkey PRIMARY KEY (id);


--
-- Name: retention_application retention_application_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.retention_application
    ADD CONSTRAINT retention_application_pkey PRIMARY KEY (id);


--
-- Name: retention_policy retention_policy_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.retention_policy
    ADD CONSTRAINT retention_policy_pkey PRIMARY KEY (singleton);


--
-- Name: role role_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.role
    ADD CONSTRAINT role_name_key UNIQUE (name);


--
-- Name: role_permission role_permission_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.role_permission
    ADD CONSTRAINT role_permission_pkey PRIMARY KEY (role_id, permission_id);


--
-- Name: role role_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.role
    ADD CONSTRAINT role_pkey PRIMARY KEY (id);


--
-- Name: run_decision_wait run_decision_wait_decision_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_decision_id_key UNIQUE (decision_id);


--
-- Name: run_decision_wait run_decision_wait_identity_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_identity_key UNIQUE (run_id, node_id, occurrence, kind);


--
-- Name: run_decision_wait run_decision_wait_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_pkey PRIMARY KEY (id);


--
-- Name: run_form_wait run_form_wait_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_pkey PRIMARY KEY (id);


--
-- Name: run_form_wait run_form_wait_predecessor_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_predecessor_id_key UNIQUE (predecessor_id);


--
-- Name: run_form_wait run_form_wait_step_id_attempt_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_step_id_attempt_key UNIQUE (step_id, attempt);


--
-- Name: run_payload_cleanup run_payload_cleanup_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_pkey PRIMARY KEY (run_id);


--
-- Name: run run_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_pkey PRIMARY KEY (id);


--
-- Name: run_step_attempt run_step_attempt_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_attempt
    ADD CONSTRAINT run_step_attempt_pkey PRIMARY KEY (id);


--
-- Name: run_step_attempt run_step_attempt_step_id_attempt_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_attempt
    ADD CONSTRAINT run_step_attempt_step_id_attempt_key UNIQUE (step_id, attempt);


--
-- Name: run_step run_step_identity_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step
    ADD CONSTRAINT run_step_identity_key UNIQUE (run_id, node_id, phase, occurrence);


--
-- Name: run_step_log run_step_log_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_log
    ADD CONSTRAINT run_step_log_pkey PRIMARY KEY (step_id, attempt, seq);


--
-- Name: run_step run_step_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step
    ADD CONSTRAINT run_step_pkey PRIMARY KEY (id);


--
-- Name: run_step_tool_cleanup run_step_tool_cleanup_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_tool_cleanup
    ADD CONSTRAINT run_step_tool_cleanup_pkey PRIMARY KEY (step_id, attempt);


--
-- Name: run run_template_run_request_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_template_run_request_id_key UNIQUE (template_run_request_id);


--
-- Name: run run_temporal_run_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_temporal_run_id_key UNIQUE (temporal_run_id);


--
-- Name: run_tool_artifact run_tool_artifact_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_tool_artifact
    ADD CONSTRAINT run_tool_artifact_pkey PRIMARY KEY (step_id, attempt, invocation, ordinal);


--
-- Name: run_tool_result run_tool_result_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_tool_result
    ADD CONSTRAINT run_tool_result_pkey PRIMARY KEY (step_id, attempt, invocation);


--
-- Name: secret secret_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.secret
    ADD CONSTRAINT secret_name_key UNIQUE (name);


--
-- Name: secret secret_person_create_owner_request_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.secret
    ADD CONSTRAINT secret_person_create_owner_request_id_key UNIQUE (person_create_owner_request_id);


--
-- Name: secret secret_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.secret
    ADD CONSTRAINT secret_pkey PRIMARY KEY (id);


--
-- Name: session session_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.session
    ADD CONSTRAINT session_pkey PRIMARY KEY (id);


--
-- Name: source source_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source
    ADD CONSTRAINT source_name_key UNIQUE (name);


--
-- Name: source source_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.source
    ADD CONSTRAINT source_pkey PRIMARY KEY (id);


--
-- Name: template template_name_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template
    ADD CONSTRAINT template_name_key UNIQUE (name);


--
-- Name: template template_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template
    ADD CONSTRAINT template_pkey PRIMARY KEY (id);


--
-- Name: template_run_child template_run_child_child_request_id_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_child
    ADD CONSTRAINT template_run_child_child_request_id_key UNIQUE (child_request_id);


--
-- Name: template_run_child template_run_child_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_child
    ADD CONSTRAINT template_run_child_pkey PRIMARY KEY (parent_request_id, node_id, occurrence);


--
-- Name: template_run_request template_run_request_fire_key_key; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_request
    ADD CONSTRAINT template_run_request_fire_key_key UNIQUE (fire_key);


--
-- Name: template_run_request template_run_request_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_request
    ADD CONSTRAINT template_run_request_pkey PRIMARY KEY (id);


--
-- Name: template_run_resource_context template_run_resource_context_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_resource_context
    ADD CONSTRAINT template_run_resource_context_pkey PRIMARY KEY (request_id);


--
-- Name: template_schedule template_schedule_pkey; Type: CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_schedule
    ADD CONSTRAINT template_schedule_pkey PRIMARY KEY (id);


--
-- Name: access_grant_apply_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_apply_idx ON public.access_grant USING btree (granted_at) WHERE ((apply_state = 'pending'::text) AND (revoked_at IS NULL));


--
-- Name: access_grant_due_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_due_idx ON public.access_grant USING btree (expires_at) WHERE (revoked_at IS NULL);


--
-- Name: access_grant_expires_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_expires_idx ON public.access_grant USING btree (expires_at) WHERE (revoked_at IS NULL);


--
-- Name: access_grant_person_granted_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_person_granted_idx ON public.access_grant USING btree (person_id, granted_at DESC);


--
-- Name: access_grant_remove_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_remove_idx ON public.access_grant USING btree (expires_at) WHERE ((revoked_at IS NOT NULL) AND (apply_state = 'applied'::text) AND (membership_removed_at IS NULL) AND (ownership = ANY (ARRAY['urm'::text, 'adopted'::text])));


--
-- Name: access_grant_renewal_grant_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_grant_renewal_grant_idx ON public.access_grant_renewal USING btree (grant_id, renewed_at DESC, id DESC);


--
-- Name: access_grant_unfinished_pair_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX access_grant_unfinished_pair_idx ON public.access_grant USING btree (account_id, group_id) WHERE ((write_operation_id IS NOT NULL) AND (write_finished_at IS NULL));


--
-- Name: access_process_effect_operation_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX access_process_effect_operation_idx ON public.access_process_effect USING btree (write_grant_id, operation_id, kind);


--
-- Name: account_person_id_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX account_person_id_idx ON public.account USING btree (person_id);


--
-- Name: account_source_absent_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX account_source_absent_idx ON public.account USING btree (source_id, absent_since);


--
-- Name: api_token_principal_id_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX api_token_principal_id_idx ON public.api_token USING btree (principal_id);


--
-- Name: audit_event_occurred_at_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX audit_event_occurred_at_idx ON public.audit_event USING btree (occurred_at);


--
-- Name: directory_group_source_absent_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX directory_group_source_absent_idx ON public.directory_group USING btree (source_id, absent_since);


--
-- Name: grant_notice_window_current_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX grant_notice_window_current_idx ON public.grant_notice_window USING btree (grant_id) WHERE current;


--
-- Name: mailbox_address_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX mailbox_address_idx ON public.mailbox USING btree (lower(address));


--
-- Name: mailbox_source_absent_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX mailbox_source_absent_idx ON public.mailbox USING btree (source_id, absent_since);


--
-- Name: notification_delivery_due_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX notification_delivery_due_idx ON public.notification_delivery USING btree (next_attempt_at, id) WHERE (last_state = ANY (ARRAY['pending'::text, 'sending'::text]));


--
-- Name: notification_delivery_run_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX notification_delivery_run_idx ON public.notification_delivery USING btree (run_id, id);


--
-- Name: notification_delivery_window_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX notification_delivery_window_idx ON public.notification_delivery USING btree (window_id, created_at, id);


--
-- Name: person_create_request_open_login_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX person_create_request_open_login_idx ON public.person_create_request USING btree (source_id, lower(login)) WHERE (state = 'pending'::text);


--
-- Name: person_create_request_pending_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_create_request_pending_idx ON public.person_create_request USING btree (source_id) WHERE (state = 'pending'::text);


--
-- Name: person_display_name_trgm_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_display_name_trgm_idx ON public.person USING gin (display_name public.gin_trgm_ops);


--
-- Name: person_manager_manager_person_id_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_manager_manager_person_id_idx ON public.person_manager USING btree (manager_person_id);


--
-- Name: person_offboarding_request_pending_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_offboarding_request_pending_idx ON public.person_offboarding_request USING btree (created_at) WHERE (state = ANY (ARRAY['pending'::text, 'running'::text]));


--
-- Name: person_offboarding_request_person_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_offboarding_request_person_idx ON public.person_offboarding_request USING btree (person_id, created_at DESC);


--
-- Name: person_request_requested_at_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_request_requested_at_idx ON public.person_request USING btree (requested_at);


--
-- Name: person_request_state_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_request_state_idx ON public.person_request USING btree (state);


--
-- Name: person_retired_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX person_retired_idx ON public.person USING btree (retired_at) WHERE (retired_at IS NOT NULL);


--
-- Name: process_notification_principal_created_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX process_notification_principal_created_idx ON public.process_notification USING btree (principal_id, created_at DESC, id DESC);


--
-- Name: process_notification_principal_unread_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX process_notification_principal_unread_idx ON public.process_notification USING btree (principal_id) WHERE (read_at IS NULL);


--
-- Name: resource_batch_one_open_round; Type: INDEX; Schema: public; Owner: -
--

CREATE UNIQUE INDEX resource_batch_one_open_round ON public.resource_batch_round USING btree (batch_id) WHERE (state = ANY (ARRAY['planned'::text, 'confirmed'::text]));


--
-- Name: resource_operation_object_intent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resource_operation_object_intent ON public.resource_operation USING btree (source_id, ((((request -> 'target'::text) -> 'ref'::text) ->> 'resource_type'::text)), ((((request -> 'target'::text) -> 'ref'::text) ->> 'external_id'::text))) WHERE ((status = ANY (ARRAY['planned'::text, 'queued'::text, 'running'::text, 'unknown'::text])) AND (((request -> 'target'::text) ->> 'kind'::text) = 'object'::text));


--
-- Name: resource_operation_queued; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resource_operation_queued ON public.resource_operation USING btree (created_at) WHERE ((status = 'queued'::text) AND (temporal_run_id IS NULL));


--
-- Name: resource_read_request_queued; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX resource_read_request_queued ON public.resource_read_request USING btree (created_at) WHERE (status = 'queued'::text);


--
-- Name: retention_application_recent; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX retention_application_recent ON public.retention_application USING btree (started_at DESC, id DESC);


--
-- Name: retention_resource_intent_run; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX retention_resource_intent_run ON public.resource_operation_intent USING btree (run_id);


--
-- Name: retention_resource_operation_run; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX retention_resource_operation_run ON public.resource_operation USING btree (temporal_run_id) WHERE (temporal_run_id IS NOT NULL);


--
-- Name: retention_resource_operation_step; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX retention_resource_operation_step ON public.resource_operation USING btree (execution_step_id) WHERE (execution_step_id IS NOT NULL);


--
-- Name: retention_run_candidates; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX retention_run_candidates ON public.run USING btree (finished_at, id) WHERE ((finished_at IS NOT NULL) AND (status = ANY (ARRAY['succeeded'::text, 'failed'::text, 'canceled'::text])));


--
-- Name: run_cancel_requested_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_cancel_requested_idx ON public.run USING btree (cancel_requested_at) WHERE ((cancel_requested_at IS NOT NULL) AND (status = 'running'::text));


--
-- Name: run_decision_wait_run_opened_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_decision_wait_run_opened_idx ON public.run_decision_wait USING btree (run_id, opened_at, id);


--
-- Name: run_form_wait_deadline_at_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_form_wait_deadline_at_idx ON public.run_form_wait USING btree (deadline_at, id) WHERE (status = 'waiting'::text);


--
-- Name: run_form_wait_delivery_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_form_wait_delivery_idx ON public.run_form_wait USING btree (next_delivery_at, id) WHERE ((delivery_revision < revision) OR (status = 'waiting'::text));


--
-- Name: run_schedule_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_schedule_idx ON public.run USING btree (schedule_id, started_at DESC) WHERE (schedule_id IS NOT NULL);


--
-- Name: run_started_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_started_idx ON public.run USING btree (started_at DESC, id DESC);


--
-- Name: run_workflow_type_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX run_workflow_type_idx ON public.run USING btree (workflow_type);


--
-- Name: session_expiry_date_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX session_expiry_date_idx ON public.session USING btree (expiry_date);


--
-- Name: source_sync_requested_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX source_sync_requested_idx ON public.source USING btree (sync_requested_at) WHERE (sync_requested_at IS NOT NULL);


--
-- Name: template_run_request_pending_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX template_run_request_pending_idx ON public.template_run_request USING btree (status, created_at);


--
-- Name: template_schedule_template_idx; Type: INDEX; Schema: public; Owner: -
--

CREATE INDEX template_schedule_template_idx ON public.template_schedule USING btree (template_id);


--
-- Name: access_account_resolution access_account_resolution_identity; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_account_resolution_identity BEFORE DELETE OR UPDATE ON public.access_account_resolution FOR EACH ROW EXECUTE FUNCTION public.access_account_resolution_fence();


--
-- Name: access_grant access_grant_obligation_guard; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_grant_obligation_guard BEFORE UPDATE ON public.access_grant FOR EACH ROW EXECUTE FUNCTION public.access_grant_obligation_guard();


--
-- Name: access_grant access_grant_obligation_settled; Type: TRIGGER; Schema: public; Owner: -
--

CREATE CONSTRAINT TRIGGER access_grant_obligation_settled AFTER UPDATE ON public.access_grant DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.access_grant_obligation_settled();


--
-- Name: access_grant access_grant_process_origin; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_grant_process_origin BEFORE UPDATE ON public.access_grant FOR EACH ROW EXECUTE FUNCTION public.access_process_origin_fence();


--
-- Name: access_grant access_grant_receipt_guard; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_grant_receipt_guard BEFORE INSERT OR DELETE OR UPDATE ON public.access_grant FOR EACH ROW EXECUTE FUNCTION public.access_grant_receipt_guard();


--
-- Name: access_grant_renewal access_grant_renewal_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_grant_renewal_no_mutation BEFORE DELETE OR UPDATE ON public.access_grant_renewal FOR EACH ROW EXECUTE FUNCTION public.access_grant_renewal_immutable();


--
-- Name: access_process_command access_process_command_identity; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_process_command_identity BEFORE DELETE OR UPDATE ON public.access_process_command FOR EACH ROW EXECUTE FUNCTION public.access_process_command_fence();


--
-- Name: access_process_effect access_process_effect_identity; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER access_process_effect_identity BEFORE DELETE OR UPDATE ON public.access_process_effect FOR EACH ROW EXECUTE FUNCTION public.access_process_effect_fence();


--
-- Name: account account_directory_retirement; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER account_directory_retirement BEFORE DELETE OR UPDATE ON public.account FOR EACH ROW EXECUTE FUNCTION public.directory_retirement_fence();


--
-- Name: account account_identity_transition; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER account_identity_transition BEFORE UPDATE ON public.account FOR EACH ROW EXECUTE FUNCTION public.directory_identity_transition_guard();


--
-- Name: audit_event audit_event_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER audit_event_no_mutation BEFORE DELETE OR UPDATE ON public.audit_event FOR EACH ROW EXECUTE FUNCTION public.audit_event_immutable();


--
-- Name: directory_group directory_group_identity_transition; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER directory_group_identity_transition BEFORE UPDATE ON public.directory_group FOR EACH ROW EXECUTE FUNCTION public.directory_identity_transition_guard();


--
-- Name: directory_group directory_group_retirement; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER directory_group_retirement BEFORE DELETE OR UPDATE ON public.directory_group FOR EACH ROW EXECUTE FUNCTION public.directory_retirement_fence();


--
-- Name: template_run_request dry_run_result_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER dry_run_result_immutable BEFORE UPDATE OF dry_result ON public.template_run_request FOR EACH ROW EXECUTE FUNCTION public.dry_run_result_immutable();


--
-- Name: grant_notice_stage grant_notice_stage_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER grant_notice_stage_no_mutation BEFORE INSERT OR DELETE OR UPDATE ON public.grant_notice_stage FOR EACH ROW EXECUTE FUNCTION public.grant_notice_stage_immutable();


--
-- Name: grant_notice_window grant_notice_window_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER grant_notice_window_no_mutation BEFORE DELETE OR UPDATE ON public.grant_notice_window FOR EACH ROW EXECUTE FUNCTION public.grant_notice_window_immutable();


--
-- Name: grant_notice_window grant_notice_window_process_origin; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER grant_notice_window_process_origin BEFORE UPDATE ON public.grant_notice_window FOR EACH ROW EXECUTE FUNCTION public.access_process_origin_fence();


--
-- Name: notification_delivery notification_delivery_semantics_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER notification_delivery_semantics_no_mutation BEFORE UPDATE ON public.notification_delivery FOR EACH ROW EXECUTE FUNCTION public.notification_delivery_semantics_immutable();


--
-- Name: person_create_resource_origin person_create_origin_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER person_create_origin_immutable BEFORE DELETE OR UPDATE ON public.person_create_resource_origin FOR EACH ROW EXECUTE FUNCTION public.person_create_origin_immutable();


--
-- Name: person_create_resource_origin person_create_origin_validate; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER person_create_origin_validate BEFORE INSERT ON public.person_create_resource_origin FOR EACH ROW EXECUTE FUNCTION public.person_create_origin_validate();


--
-- Name: person_create_request person_create_request_resource_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER person_create_request_resource_fence BEFORE DELETE OR UPDATE ON public.person_create_request FOR EACH ROW EXECUTE FUNCTION public.person_create_request_resource_fence();


--
-- Name: secret person_create_secret_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER person_create_secret_immutable BEFORE INSERT OR DELETE OR UPDATE ON public.secret FOR EACH ROW EXECUTE FUNCTION public.person_create_secret_immutable();


--
-- Name: principal principal_identity_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER principal_identity_immutable BEFORE UPDATE ON public.principal FOR EACH ROW EXECUTE FUNCTION public.principal_identity_immutable();


--
-- Name: resource_batch_attempt resource_batch_attach_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_attach_fence BEFORE INSERT ON public.resource_batch_attempt FOR EACH ROW EXECUTE FUNCTION public.resource_batch_attach_fence();


--
-- Name: resource_batch_attempt resource_batch_attempt_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_attempt_immutable BEFORE DELETE OR UPDATE ON public.resource_batch_attempt FOR EACH ROW EXECUTE FUNCTION public.resource_batch_immutable_row();


--
-- Name: resource_batch resource_batch_control_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_control_fence BEFORE DELETE OR UPDATE ON public.resource_batch FOR EACH ROW EXECUTE FUNCTION public.resource_batch_control_fence();


--
-- Name: resource_batch_item resource_batch_item_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_item_immutable BEFORE DELETE OR UPDATE ON public.resource_batch_item FOR EACH ROW EXECUTE FUNCTION public.resource_batch_immutable_row();


--
-- Name: resource_batch_item resource_batch_item_insert_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_item_insert_fence BEFORE INSERT ON public.resource_batch_item FOR EACH ROW EXECUTE FUNCTION public.resource_batch_item_insert_fence();


--
-- Name: resource_batch_round_member resource_batch_member_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_member_fence BEFORE INSERT OR DELETE OR UPDATE ON public.resource_batch_round_member FOR EACH ROW EXECUTE FUNCTION public.resource_batch_member_fence();


--
-- Name: resource_batch_retry_request resource_batch_retry_request_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_retry_request_immutable BEFORE DELETE OR UPDATE ON public.resource_batch_retry_request FOR EACH ROW EXECUTE FUNCTION public.resource_batch_immutable_row();


--
-- Name: resource_batch_round resource_batch_round_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_batch_round_fence BEFORE INSERT OR DELETE OR UPDATE ON public.resource_batch_round FOR EACH ROW EXECUTE FUNCTION public.resource_batch_round_fence();


--
-- Name: run_payload_cleanup resource_cleanup_isolation_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_cleanup_isolation_fence BEFORE INSERT OR UPDATE ON public.run_payload_cleanup FOR EACH ROW EXECUTE FUNCTION public.resource_cleanup_isolation_fence();


--
-- Name: resource_object_effect_guard resource_object_effect_guard_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_object_effect_guard_fence BEFORE DELETE OR UPDATE ON public.resource_object_effect_guard FOR EACH ROW EXECUTE FUNCTION public.resource_object_effect_guard_fence();


--
-- Name: resource_operation resource_operation_execution_step_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_operation_execution_step_fence BEFORE UPDATE ON public.resource_operation FOR EACH ROW EXECUTE FUNCTION public.resource_operation_execution_step_fence();


--
-- Name: resource_operation resource_operation_identity_and_terminal_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_operation_identity_and_terminal_fence BEFORE DELETE OR UPDATE ON public.resource_operation FOR EACH ROW EXECUTE FUNCTION public.resource_operation_identity_and_terminal_fence();


--
-- Name: resource_operation_intent resource_operation_intent_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_operation_intent_fence BEFORE DELETE OR UPDATE ON public.resource_operation_intent FOR EACH ROW EXECUTE FUNCTION public.resource_operation_intent_fence();


--
-- Name: resource_operation resource_operation_temporal_binding_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_operation_temporal_binding_fence BEFORE INSERT OR UPDATE OF temporal_run_id, temporal_workflow_id ON public.resource_operation FOR EACH ROW EXECUTE FUNCTION public.resource_operation_temporal_binding_fence();


--
-- Name: run resource_run_insert_binding_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER resource_run_insert_binding_fence BEFORE INSERT ON public.run FOR EACH ROW EXECUTE FUNCTION public.resource_run_insert_binding_fence();


--
-- Name: retention_application retention_application_no_mutation; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER retention_application_no_mutation BEFORE DELETE OR UPDATE ON public.retention_application FOR EACH ROW EXECUTE FUNCTION public.audit_event_immutable();


--
-- Name: run_decision_wait run_decision_wait_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_decision_wait_payload_fence BEFORE INSERT OR DELETE OR UPDATE ON public.run_decision_wait FOR EACH ROW EXECUTE FUNCTION public.run_decision_wait_fence();


--
-- Name: run_form_wait run_form_correction_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_form_correction_fence BEFORE UPDATE ON public.run_form_wait FOR EACH ROW EXECUTE FUNCTION public.run_form_correction_fence();


--
-- Name: run_form_wait run_form_wait_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_form_wait_fence BEFORE UPDATE ON public.run_form_wait FOR EACH ROW EXECUTE FUNCTION public.run_form_wait_fence();


--
-- Name: run_form_wait run_form_wait_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_form_wait_payload_fence BEFORE INSERT OR DELETE OR UPDATE ON public.run_form_wait FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run run_identity_and_terminal_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_identity_and_terminal_fence BEFORE UPDATE ON public.run FOR EACH ROW EXECUTE FUNCTION public.run_identity_and_terminal_fence();


--
-- Name: run_payload_cleanup run_payload_cleanup_guard; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_payload_cleanup_guard BEFORE INSERT OR DELETE OR UPDATE ON public.run_payload_cleanup FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_cleanup();


--
-- Name: run run_request_provenance_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_request_provenance_fence BEFORE INSERT OR UPDATE ON public.run FOR EACH ROW EXECUTE FUNCTION public.run_request_provenance_fence();


--
-- Name: run_step_attempt run_step_attempt_human_limit; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_step_attempt_human_limit BEFORE INSERT OR UPDATE OF max_attempts ON public.run_step_attempt FOR EACH ROW EXECUTE FUNCTION public.run_step_attempt_human_limit();


--
-- Name: run_step_attempt run_step_attempt_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_step_attempt_payload_fence BEFORE INSERT OR DELETE OR UPDATE ON public.run_step_attempt FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run_step_log run_step_log_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_step_log_payload_fence BEFORE INSERT OR UPDATE ON public.run_step_log FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run_step run_step_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_step_payload_fence BEFORE INSERT OR DELETE OR UPDATE ON public.run_step FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run_step_tool_cleanup run_step_tool_cleanup_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_step_tool_cleanup_payload_fence BEFORE INSERT OR DELETE OR UPDATE ON public.run_step_tool_cleanup FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run_tool_artifact run_tool_artifact_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_tool_artifact_payload_fence BEFORE INSERT OR UPDATE ON public.run_tool_artifact FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: run_tool_result run_tool_result_payload_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER run_tool_result_payload_fence BEFORE INSERT OR UPDATE ON public.run_tool_result FOR EACH ROW EXECUTE FUNCTION public.guard_run_payload_child();


--
-- Name: secret secret_payload_owner_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER secret_payload_owner_immutable BEFORE INSERT OR DELETE OR UPDATE ON public.secret FOR EACH ROW EXECUTE FUNCTION public.preserve_secret_payload_owner();


--
-- Name: template_run_child template_run_child_authority_matches; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_run_child_authority_matches BEFORE INSERT ON public.template_run_child FOR EACH ROW EXECUTE FUNCTION public.template_run_child_authority_matches();


--
-- Name: template_run_child template_run_child_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_run_child_immutable BEFORE INSERT OR DELETE OR UPDATE ON public.template_run_child FOR EACH ROW EXECUTE FUNCTION public.template_run_child_immutable();


--
-- Name: template_run_request template_run_request_authority_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_run_request_authority_immutable BEFORE UPDATE ON public.template_run_request FOR EACH ROW EXECUTE FUNCTION public.template_run_request_authority_immutable();


--
-- Name: template_run_request template_run_request_identity_and_terminal_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_run_request_identity_and_terminal_fence BEFORE UPDATE ON public.template_run_request FOR EACH ROW EXECUTE FUNCTION public.template_run_request_identity_and_terminal_fence();


--
-- Name: template_run_resource_context template_run_resource_context_fence; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_run_resource_context_fence BEFORE INSERT OR DELETE OR UPDATE ON public.template_run_resource_context FOR EACH ROW EXECUTE FUNCTION public.template_run_resource_context_fence();


--
-- Name: template_schedule template_schedule_revision_immutable; Type: TRIGGER; Schema: public; Owner: -
--

CREATE TRIGGER template_schedule_revision_immutable BEFORE UPDATE ON public.template_schedule FOR EACH ROW EXECUTE FUNCTION public.freeze_schedule_template_revision();


--
-- Name: access_account_resolution access_account_resolution_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_account_resolution
    ADD CONSTRAINT access_account_resolution_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: access_account_resolution access_account_resolution_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_account_resolution
    ADD CONSTRAINT access_account_resolution_request_id_fkey FOREIGN KEY (request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT;


--
-- Name: access_account_resolution access_account_resolution_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_account_resolution
    ADD CONSTRAINT access_account_resolution_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE RESTRICT;


--
-- Name: access_account_resolution access_account_resolution_step_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_account_resolution
    ADD CONSTRAINT access_account_resolution_step_id_fkey FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE RESTRICT;


--
-- Name: access_grant access_grant_account_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_account_id_fkey FOREIGN KEY (account_id) REFERENCES public.account(id) ON DELETE RESTRICT;


--
-- Name: access_grant access_grant_granted_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_granted_by_principal_id_fkey FOREIGN KEY (granted_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: access_grant access_grant_group_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_group_id_fkey FOREIGN KEY (group_id) REFERENCES public.directory_group(id) ON DELETE RESTRICT;


--
-- Name: access_grant access_grant_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE RESTRICT;


--
-- Name: access_grant access_grant_process_command_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_process_command_id_fkey FOREIGN KEY (process_command_id) REFERENCES public.access_process_command(id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED;


--
-- Name: access_grant_renewal access_grant_renewal_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant_renewal
    ADD CONSTRAINT access_grant_renewal_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.access_grant(id) ON DELETE CASCADE;


--
-- Name: access_grant_renewal access_grant_renewal_process_command_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant_renewal
    ADD CONSTRAINT access_grant_renewal_process_command_id_fkey FOREIGN KEY (process_command_id) REFERENCES public.access_process_command(id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED;


--
-- Name: access_grant_renewal access_grant_renewal_renewed_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant_renewal
    ADD CONSTRAINT access_grant_renewal_renewed_by_principal_id_fkey FOREIGN KEY (renewed_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: access_grant access_grant_revoked_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_grant
    ADD CONSTRAINT access_grant_revoked_by_principal_id_fkey FOREIGN KEY (revoked_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: access_process_command access_process_command_actor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: access_process_command access_process_command_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_request_id_fkey FOREIGN KEY (request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT;


--
-- Name: access_process_command access_process_command_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE RESTRICT;


--
-- Name: access_process_command access_process_command_step_id_authorized_attempt_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_step_id_authorized_attempt_fkey FOREIGN KEY (step_id, authorized_attempt) REFERENCES public.run_step_attempt(step_id, attempt) ON DELETE RESTRICT;


--
-- Name: access_process_command access_process_command_step_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_step_id_fkey FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE RESTRICT;


--
-- Name: access_process_command access_process_command_step_id_initiating_attempt_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_command
    ADD CONSTRAINT access_process_command_step_id_initiating_attempt_fkey FOREIGN KEY (step_id, initiating_attempt) REFERENCES public.run_step_attempt(step_id, attempt) ON DELETE RESTRICT;


--
-- Name: access_process_effect access_process_effect_command_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_effect
    ADD CONSTRAINT access_process_effect_command_id_fkey FOREIGN KEY (command_id) REFERENCES public.access_process_command(id) ON DELETE RESTRICT;


--
-- Name: access_process_effect access_process_effect_step_id_attempt_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.access_process_effect
    ADD CONSTRAINT access_process_effect_step_id_attempt_fkey FOREIGN KEY (step_id, attempt) REFERENCES public.run_step_attempt(step_id, attempt) ON DELETE RESTRICT;


--
-- Name: account account_directory_retirement_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.account
    ADD CONSTRAINT account_directory_retirement_operation_id_fkey FOREIGN KEY (directory_retirement_operation_id) REFERENCES public.resource_operation(id) ON DELETE RESTRICT;


--
-- Name: account account_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.account
    ADD CONSTRAINT account_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE SET NULL;


--
-- Name: account account_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.account
    ADD CONSTRAINT account_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE CASCADE;


--
-- Name: api_token api_token_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.api_token
    ADD CONSTRAINT api_token_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id) ON DELETE CASCADE;


--
-- Name: audit_event audit_event_actor_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.audit_event
    ADD CONSTRAINT audit_event_actor_principal_id_fkey FOREIGN KEY (actor_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: directory_group directory_group_directory_retirement_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.directory_group
    ADD CONSTRAINT directory_group_directory_retirement_operation_id_fkey FOREIGN KEY (directory_retirement_operation_id) REFERENCES public.resource_operation(id) ON DELETE RESTRICT;


--
-- Name: directory_group directory_group_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.directory_group
    ADD CONSTRAINT directory_group_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE CASCADE;


--
-- Name: grant_notice_stage grant_notice_stage_current_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_stage
    ADD CONSTRAINT grant_notice_stage_current_source_id_fkey FOREIGN KEY (current_source_id) REFERENCES public.source(id) ON DELETE RESTRICT;


--
-- Name: grant_notice_stage grant_notice_stage_window_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_stage
    ADD CONSTRAINT grant_notice_stage_window_id_fkey FOREIGN KEY (window_id) REFERENCES public.grant_notice_window(id) ON DELETE CASCADE;


--
-- Name: grant_notice_window grant_notice_window_grant_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_window
    ADD CONSTRAINT grant_notice_window_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES public.access_grant(id) ON DELETE CASCADE;


--
-- Name: grant_notice_window grant_notice_window_process_command_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.grant_notice_window
    ADD CONSTRAINT grant_notice_window_process_command_id_fkey FOREIGN KEY (process_command_id) REFERENCES public.access_process_command(id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED;


--
-- Name: group_membership group_membership_account_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_membership
    ADD CONSTRAINT group_membership_account_id_fkey FOREIGN KEY (account_id) REFERENCES public.account(id) ON DELETE CASCADE;


--
-- Name: group_membership group_membership_group_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_membership
    ADD CONSTRAINT group_membership_group_id_fkey FOREIGN KEY (group_id) REFERENCES public.directory_group(id) ON DELETE CASCADE;


--
-- Name: group_role_mapping group_role_mapping_role_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.group_role_mapping
    ADD CONSTRAINT group_role_mapping_role_id_fkey FOREIGN KEY (role_id) REFERENCES public.role(id) ON DELETE RESTRICT;


--
-- Name: local_admin local_admin_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.local_admin
    ADD CONSTRAINT local_admin_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: mailbox mailbox_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.mailbox
    ADD CONSTRAINT mailbox_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE CASCADE;


--
-- Name: notification_delivery notification_delivery_stage; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT notification_delivery_stage FOREIGN KEY (window_id, stage_id) REFERENCES public.grant_notice_stage(window_id, stage_id) ON DELETE CASCADE;


--
-- Name: notification_delivery notification_delivery_window_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT notification_delivery_window_id_fkey FOREIGN KEY (window_id) REFERENCES public.grant_notice_window(id) ON DELETE CASCADE;


--
-- Name: person_create_request person_create_request_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_request
    ADD CONSTRAINT person_create_request_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE SET NULL;


--
-- Name: person_create_request person_create_request_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_request
    ADD CONSTRAINT person_create_request_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: person_create_request person_create_request_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_request
    ADD CONSTRAINT person_create_request_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE CASCADE;


--
-- Name: person_create_resource_origin person_create_resource_origin_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_operation_id_fkey FOREIGN KEY (operation_id) REFERENCES public.resource_operation(id) ON DELETE RESTRICT;


--
-- Name: person_create_resource_origin person_create_resource_origin_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_request_id_fkey FOREIGN KEY (request_id) REFERENCES public.person_create_request(id) ON DELETE RESTRICT;


--
-- Name: person_create_resource_origin person_create_resource_origin_requester_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_requester_id_fkey FOREIGN KEY (requester_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: person_create_resource_origin person_create_resource_origin_secret_name_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_secret_name_fkey FOREIGN KEY (secret_name) REFERENCES public.secret(name) ON DELETE RESTRICT;


--
-- Name: person_create_resource_origin person_create_resource_origin_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_create_resource_origin
    ADD CONSTRAINT person_create_resource_origin_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE RESTRICT;


--
-- Name: person_manager person_manager_manager_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_manager
    ADD CONSTRAINT person_manager_manager_person_id_fkey FOREIGN KEY (manager_person_id) REFERENCES public.person(id) ON DELETE CASCADE;


--
-- Name: person_manager person_manager_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_manager
    ADD CONSTRAINT person_manager_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;


--
-- Name: person_offboarding_request person_offboarding_request_person_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_offboarding_request
    ADD CONSTRAINT person_offboarding_request_person_id_fkey FOREIGN KEY (person_id) REFERENCES public.person(id) ON DELETE CASCADE;


--
-- Name: person_offboarding_request person_offboarding_request_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_offboarding_request
    ADD CONSTRAINT person_offboarding_request_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: person person_primary_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person
    ADD CONSTRAINT person_primary_source_id_fkey FOREIGN KEY (primary_source_id) REFERENCES public.source(id) ON DELETE RESTRICT;


--
-- Name: person_request person_request_decided_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_request
    ADD CONSTRAINT person_request_decided_by_principal_id_fkey FOREIGN KEY (decided_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: person_request person_request_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_request
    ADD CONSTRAINT person_request_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: person_request person_request_source_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person_request
    ADD CONSTRAINT person_request_source_request_id_fkey FOREIGN KEY (source_request_id) REFERENCES public.person_create_request(id) ON DELETE SET NULL;


--
-- Name: person person_retired_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.person
    ADD CONSTRAINT person_retired_by_principal_id_fkey FOREIGN KEY (retired_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: principal_preference principal_preference_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.principal_preference
    ADD CONSTRAINT principal_preference_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id) ON DELETE CASCADE;


--
-- Name: notification_delivery process_notification_delivery_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.notification_delivery
    ADD CONSTRAINT process_notification_delivery_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE CASCADE;


--
-- Name: process_notification process_notification_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.process_notification
    ADD CONSTRAINT process_notification_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id) ON DELETE CASCADE;


--
-- Name: process_notification process_notification_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.process_notification
    ADD CONSTRAINT process_notification_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE CASCADE;


--
-- Name: resource_batch_attempt resource_batch_attempt_batch_id_item_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_batch_id_item_id_fkey FOREIGN KEY (batch_id, item_id) REFERENCES public.resource_batch_item(batch_id, id);


--
-- Name: resource_batch_attempt resource_batch_attempt_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_attempt
    ADD CONSTRAINT resource_batch_attempt_operation_id_fkey FOREIGN KEY (operation_id) REFERENCES public.resource_operation(id);


--
-- Name: resource_batch_item resource_batch_item_batch_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_item
    ADD CONSTRAINT resource_batch_item_batch_id_fkey FOREIGN KEY (batch_id) REFERENCES public.resource_batch(id);


--
-- Name: resource_batch resource_batch_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch
    ADD CONSTRAINT resource_batch_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id);


--
-- Name: resource_batch_retry_request resource_batch_retry_request_batch_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_retry_request
    ADD CONSTRAINT resource_batch_retry_request_batch_id_fkey FOREIGN KEY (batch_id) REFERENCES public.resource_batch(id);


--
-- Name: resource_batch_retry_request resource_batch_retry_request_batch_id_round_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_retry_request
    ADD CONSTRAINT resource_batch_retry_request_batch_id_round_id_fkey FOREIGN KEY (batch_id, round_id) REFERENCES public.resource_batch_round(batch_id, id);


--
-- Name: resource_batch_round resource_batch_round_batch_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round
    ADD CONSTRAINT resource_batch_round_batch_id_fkey FOREIGN KEY (batch_id) REFERENCES public.resource_batch(id);


--
-- Name: resource_batch_round_member resource_batch_round_member_batch_id_item_id_attempt_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round_member
    ADD CONSTRAINT resource_batch_round_member_batch_id_item_id_attempt_id_fkey FOREIGN KEY (batch_id, item_id, attempt_id) REFERENCES public.resource_batch_attempt(batch_id, item_id, id);


--
-- Name: resource_batch_round_member resource_batch_round_member_batch_id_round_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch_round_member
    ADD CONSTRAINT resource_batch_round_member_batch_id_round_id_fkey FOREIGN KEY (batch_id, round_id) REFERENCES public.resource_batch_round(batch_id, id);


--
-- Name: resource_batch resource_batch_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_batch
    ADD CONSTRAINT resource_batch_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id);


--
-- Name: resource_object_effect_guard resource_object_effect_guard_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_object_effect_guard
    ADD CONSTRAINT resource_object_effect_guard_operation_id_fkey FOREIGN KEY (operation_id) REFERENCES public.resource_operation(id);


--
-- Name: resource_object_effect_guard resource_object_effect_guard_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_object_effect_guard
    ADD CONSTRAINT resource_object_effect_guard_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id);


--
-- Name: resource_operation resource_operation_execution_step_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_execution_step_id_fkey FOREIGN KEY (execution_step_id) REFERENCES public.run_step(id);


--
-- Name: resource_operation_grant resource_operation_grant_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_grant
    ADD CONSTRAINT resource_operation_grant_principal_id_fkey FOREIGN KEY (principal_id) REFERENCES public.principal(id) ON DELETE CASCADE;


--
-- Name: resource_operation_grant resource_operation_grant_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_grant
    ADD CONSTRAINT resource_operation_grant_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE CASCADE;


--
-- Name: resource_operation_intent resource_operation_intent_observation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_observation_id_fkey FOREIGN KEY (observation_id) REFERENCES public.resource_read_request(id);


--
-- Name: resource_operation_intent resource_operation_intent_operation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_operation_id_fkey FOREIGN KEY (operation_id) REFERENCES public.resource_operation(id);


--
-- Name: resource_operation_intent resource_operation_intent_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id);


--
-- Name: resource_operation_intent resource_operation_intent_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id);


--
-- Name: resource_operation_intent resource_operation_intent_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id);


--
-- Name: resource_operation_intent resource_operation_intent_step_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation_intent
    ADD CONSTRAINT resource_operation_intent_step_id_fkey FOREIGN KEY (step_id) REFERENCES public.run_step(id);


--
-- Name: resource_operation resource_operation_observation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_observation_id_fkey FOREIGN KEY (observation_id) REFERENCES public.resource_read_request(id);


--
-- Name: resource_operation resource_operation_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id);


--
-- Name: resource_operation resource_operation_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.resource_operation
    ADD CONSTRAINT resource_operation_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id);


--
-- Name: retention_policy retention_policy_enabled_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.retention_policy
    ADD CONSTRAINT retention_policy_enabled_by_fkey FOREIGN KEY (enabled_by) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: role_permission role_permission_permission_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.role_permission
    ADD CONSTRAINT role_permission_permission_id_fkey FOREIGN KEY (permission_id) REFERENCES public.permission(id) ON DELETE CASCADE;


--
-- Name: role_permission role_permission_role_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.role_permission
    ADD CONSTRAINT role_permission_role_id_fkey FOREIGN KEY (role_id) REFERENCES public.role(id) ON DELETE CASCADE;


--
-- Name: run run_cancel_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_cancel_requested_by_principal_id_fkey FOREIGN KEY (cancel_requested_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: run_decision_wait run_decision_wait_decided_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_decided_by_principal_id_fkey FOREIGN KEY (decided_by_principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_decision_wait run_decision_wait_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE RESTRICT;


--
-- Name: run_decision_wait run_decision_wait_template_run_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_decision_wait
    ADD CONSTRAINT run_decision_wait_template_run_request_id_fkey FOREIGN KEY (template_run_request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT;


--
-- Name: run_form_wait run_form_wait_predecessor_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_predecessor_id_fkey FOREIGN KEY (predecessor_id) REFERENCES public.run_form_wait(id) ON DELETE RESTRICT;


--
-- Name: run_form_wait run_form_wait_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_form_wait run_form_wait_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE RESTRICT;


--
-- Name: run_form_wait run_form_wait_step_id_attempt_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_step_id_attempt_fkey FOREIGN KEY (step_id, attempt) REFERENCES public.run_step_attempt(step_id, attempt) ON DELETE RESTRICT;


--
-- Name: run_form_wait run_form_wait_template_run_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_form_wait
    ADD CONSTRAINT run_form_wait_template_run_request_id_fkey FOREIGN KEY (template_run_request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT;


--
-- Name: run_payload_cleanup run_payload_cleanup_cleaned_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_cleaned_by_principal_id_fkey FOREIGN KEY (cleaned_by_principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_payload_cleanup run_payload_cleanup_log_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_log_by_fkey FOREIGN KEY (log_by) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_payload_cleanup run_payload_cleanup_output_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_output_by_fkey FOREIGN KEY (output_by) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_payload_cleanup run_payload_cleanup_payload_by_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_payload_by_fkey FOREIGN KEY (payload_by) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: run_payload_cleanup run_payload_cleanup_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_payload_cleanup
    ADD CONSTRAINT run_payload_cleanup_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE RESTRICT;


--
-- Name: run run_source_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_source_id_fkey FOREIGN KEY (source_id) REFERENCES public.source(id) ON DELETE SET NULL;


--
-- Name: run_step_attempt run_step_attempt_step_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_attempt
    ADD CONSTRAINT run_step_attempt_step_id_fkey FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE CASCADE;


--
-- Name: run_step_log run_step_log_step_fk; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_log
    ADD CONSTRAINT run_step_log_step_fk FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE CASCADE;


--
-- Name: run_step run_step_run_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step
    ADD CONSTRAINT run_step_run_id_fkey FOREIGN KEY (run_id) REFERENCES public.run(id) ON DELETE CASCADE;


--
-- Name: run_step_tool_cleanup run_step_tool_cleanup_cleaned_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_tool_cleanup
    ADD CONSTRAINT run_step_tool_cleanup_cleaned_by_principal_id_fkey FOREIGN KEY (cleaned_by_principal_id) REFERENCES public.principal(id) ON DELETE SET NULL;


--
-- Name: run_step_tool_cleanup run_step_tool_cleanup_step_fk; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_step_tool_cleanup
    ADD CONSTRAINT run_step_tool_cleanup_step_fk FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE CASCADE;


--
-- Name: run run_template_run_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run
    ADD CONSTRAINT run_template_run_request_id_fkey FOREIGN KEY (template_run_request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT;


--
-- Name: run_tool_artifact run_tool_artifact_step_id_attempt_invocation_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_tool_artifact
    ADD CONSTRAINT run_tool_artifact_step_id_attempt_invocation_fkey FOREIGN KEY (step_id, attempt, invocation) REFERENCES public.run_tool_result(step_id, attempt, invocation) ON DELETE CASCADE;


--
-- Name: run_tool_result run_tool_result_step_fk; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.run_tool_result
    ADD CONSTRAINT run_tool_result_step_fk FOREIGN KEY (step_id) REFERENCES public.run_step(id) ON DELETE CASCADE;


--
-- Name: secret secret_payload_owner_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.secret
    ADD CONSTRAINT secret_payload_owner_request_id_fkey FOREIGN KEY (payload_owner_request_id) REFERENCES public.template_run_request(id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED;


--
-- Name: secret secret_person_create_owner_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.secret
    ADD CONSTRAINT secret_person_create_owner_request_id_fkey FOREIGN KEY (person_create_owner_request_id) REFERENCES public.person_create_request(id) ON DELETE RESTRICT;


--
-- Name: template_run_child template_run_child_child_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_child
    ADD CONSTRAINT template_run_child_child_request_id_fkey FOREIGN KEY (child_request_id) REFERENCES public.template_run_request(id) ON DELETE CASCADE;


--
-- Name: template_run_child template_run_child_parent_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_child
    ADD CONSTRAINT template_run_child_parent_request_id_fkey FOREIGN KEY (parent_request_id) REFERENCES public.template_run_request(id) ON DELETE CASCADE;


--
-- Name: template_run_request template_run_request_authority_token_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_request
    ADD CONSTRAINT template_run_request_authority_token_id_fkey FOREIGN KEY (authority_token_id) REFERENCES public.api_token(id) ON DELETE RESTRICT;


--
-- Name: template_run_request template_run_request_requested_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_request
    ADD CONSTRAINT template_run_request_requested_by_principal_id_fkey FOREIGN KEY (requested_by_principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: template_run_request template_run_request_template_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_request
    ADD CONSTRAINT template_run_request_template_id_fkey FOREIGN KEY (template_id) REFERENCES public.template(id) ON DELETE RESTRICT;


--
-- Name: template_run_resource_context template_run_resource_context_observation_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_resource_context
    ADD CONSTRAINT template_run_resource_context_observation_id_fkey FOREIGN KEY (observation_id) REFERENCES public.resource_read_request(id);


--
-- Name: template_run_resource_context template_run_resource_context_request_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_run_resource_context
    ADD CONSTRAINT template_run_resource_context_request_id_fkey FOREIGN KEY (request_id) REFERENCES public.template_run_request(id);


--
-- Name: template_schedule template_schedule_created_by_principal_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_schedule
    ADD CONSTRAINT template_schedule_created_by_principal_id_fkey FOREIGN KEY (created_by_principal_id) REFERENCES public.principal(id) ON DELETE RESTRICT;


--
-- Name: template_schedule template_schedule_template_id_fkey; Type: FK CONSTRAINT; Schema: public; Owner: -
--

ALTER TABLE ONLY public.template_schedule
    ADD CONSTRAINT template_schedule_template_id_fkey FOREIGN KEY (template_id) REFERENCES public.template(id) ON DELETE CASCADE;


--
-- PostgreSQL database dump complete
--

--
-- Canonical current seed rows (folded from the superseded chain, v1 values).
--
insert into branding (singleton) values (true);
insert into role (name) values ('urm-admin'), ('urm-operator'), ('urm-readonly');
insert into permission (name) values
    ('access.manage'), ('access.read'), ('audit.read'), ('mail.read'),
    ('notifications.read'), ('people.approve'), ('people.create'), ('people.manage'),
    ('people.read'), ('runs.cancel'), ('runs.data.cleanup'), ('runs.read'),
    ('runs.start'), ('runs.tools.cleanup'), ('schedules.manage'), ('secrets.manage'),
    ('settings.manage'), ('sources.manage'), ('templates.publish'), ('runs.decide');
insert into role_permission (role_id, permission_id)
select r.id, p.id from role r join permission p on p.name in (
    'access.manage', 'access.read', 'audit.read', 'mail.read', 'notifications.read', 'people.approve', 'people.create', 'people.manage', 'people.read', 'runs.cancel', 'runs.read', 'runs.start', 'runs.tools.cleanup', 'schedules.manage', 'secrets.manage', 'settings.manage', 'sources.manage', 'templates.publish', 'runs.decide')
where r.name = 'urm-admin';
insert into role_permission (role_id, permission_id)
select r.id, p.id from role r join permission p on p.name in (
    'access.read', 'audit.read', 'notifications.read', 'people.read', 'runs.read')
where r.name = 'urm-readonly';
insert into role_permission (role_id, permission_id)
select r.id, p.id from role r join permission p on p.name in (
    'access.read', 'mail.read', 'notifications.read', 'people.read', 'runs.cancel', 'runs.read', 'sources.manage', 'runs.decide')
where r.name = 'urm-operator';
insert into install_vars (singleton, schema, "values")
values (true,
 '{"type":"object","title":"Install configuration","additionalProperties":false,"properties":{},"required":[]}'::jsonb,
 '{}'::jsonb);
insert into retention_policy(singleton) values(true);

-- Restore the session default; only creation order needed the relaxed checker.
RESET check_function_bodies;
