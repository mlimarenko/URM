import { useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  api,
  type Account,
  type DirectoryGroup,
  type PersonDetail,
  type PersonSummary,
} from '@/api';
import { DateTimePickerField, PickerFeedback } from '@/components/forms/entity-pickers';
import { usePickerList } from '@/components/forms/use-picker-list';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useLanguage } from '@/i18n/context';
import { useText, type MessageKey } from '@/i18n/messages';
import { canGrantToAccount } from '@/lib/access-inventory';
import { accountLabel, canSelect, groupLabel, submitGrantChoice } from './people-grant';
import { FilterSelect } from './list-controls';
import { ErrorState, SkeletonRows } from './states';

export function PeopleBulkGrantDialog({
  people,
  onClose,
}: Readonly<{ people: PersonSummary[]; onClose: () => void }>) {
  const t = useText();
  const { language } = useLanguage();
  const text = (ru: string, en: string) => (language === 'ru' ? ru : en);
  const client = useQueryClient();
  const [source, setSource] = useState('');
  const [group, setGroup] = useState<DirectoryGroup | null>(null);
  const [query, setQuery] = useState('');
  const [accounts, setAccounts] = useState<Record<string, string>>({});
  const [deadline, setDeadline] = useState('');
  const [now, setNow] = useState(Date.now);
  const [review, setReview] = useState(false);
  const [reviewed, setReviewed] = useState<
    {
      person: PersonDetail;
      candidates: Account[];
      account: Account | undefined;
      eligible: boolean;
    }[]
  >([]);
  const [results, setResults] = useState<
    Record<string, { status: MessageKey; requestId?: string }>
  >({});
  const lock = useRef(false);
  const details = useQuery({
    queryKey: ['bulk-grant-people', people.map((p) => p.id)],
    queryFn: () =>
      Promise.all(
        people.map(async (p) => ({
          person: await api.getPerson(p.id),
          grants: await api.listGrants(p.id),
        })),
      ),
    retry: false,
  });
  const form = useQuery({
    queryKey: ['bulk-grant-form'],
    retry: false,
    refetchOnWindowFocus: false,
    queryFn: async () => {
      const catalog = await api.listTemplates({ published_only: true });
      const process = catalog.find((x) => x.is_system && x.published && x.name === 'access-grant');
      if (!process) return null;
      const result = await api.getRunForm('access-grant');
      return !result.resource_context && result.revision === process.revision ? result : null;
    },
  });
  const sources = [
    ...new Map(
      (details.data ?? [])
        .flatMap(({ person }) => person.accounts.filter(canGrantToAccount))
        .map((a) => [a.source_id, a.source_name]),
    ).entries(),
  ];
  const sourceName = sources.find(([id]) => id === source)?.[1];
  const unavailable = details.isError || details.isFetching || form.isError || form.isFetching;
  const list = usePickerList<DirectoryGroup>(
    query,
    ['source-groups-picker', sourceName ?? ''],
    (params) => api.listSourceGroups(sourceName ?? '', params),
    Boolean(sourceName),
  );
  const expiry = new Date(deadline);
  const validDeadline =
    !deadline || (expiry.getTime() > now && expiry.getTime() <= now + 3650 * 86400000);
  const rows = (details.data ?? []).map(({ person, grants }) => {
    const candidates = person.accounts.filter(
      (a) => a.source_id === source && canGrantToAccount(a),
    );
    const account =
      candidates.length === 1
        ? candidates[0]
        : candidates.find((a) => a.id === accounts[person.id]);
    const blocked =
      account &&
      group &&
      grants.some(
        (g) =>
          g.account_id === account.id &&
          g.group_id === group.id &&
          (!g.revoked_at || g.write_in_flight || !!g.remove_error),
      );
    return {
      person,
      candidates,
      account,
      eligible: Boolean(
        !person.disabled &&
        !person.retirement &&
        account &&
        group &&
        !blocked &&
        canSelect({ account, group }),
      ),
    };
  });
  const unresolved = rows.some((r) => r.candidates.length > 1 && !r.account);
  const submit = useMutation({
    retry: false,
    mutationFn: async () => {
      if (!form.data || !group || unavailable) return;
      for (const row of reviewed) {
        const current = rows.find((item) => item.person.id === row.person.id);
        const result =
          row.eligible && row.account && current?.eligible && current.account?.id === row.account.id
            ? await submitGrantChoice(
                row.person.id,
                { account: row.account, group },
                deadline ? expiry.toISOString() : undefined,
                form.data,
              )
            : { status: 'grantNotEligible' as const };
        setResults((previous) => ({ ...previous, [row.person.id]: result }));
      }
    },
    onSettled: () => {
      void client.invalidateQueries({ queryKey: ['runs'] });
      void client.invalidateQueries({ queryKey: ['access-inventory'] });
      for (const person of people)
        for (const key of [
          ['people', person.id],
          ['grants', person.id],
          ['person-history', person.id],
        ])
          void client.invalidateQueries({ queryKey: key });
    },
  });
  const ready = details.data && form.data;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !submit.isPending) onClose();
      }}
    >
      <DialogContent className="min-w-0 grid-cols-[minmax(0,1fr)] sm:max-w-xl max-h-[90dvh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>
            {t(submit.isSuccess ? 'grantResults' : review ? 'grantReview' : 'grantAccess')}
          </DialogTitle>
          <DialogDescription>
            {text(`Людей: ${String(people.length)}`, `People: ${String(people.length)}`)}
          </DialogDescription>
        </DialogHeader>
        {(details.isPending || form.isPending) && <SkeletonRows rows={3} />}
        {details.error && <ErrorState error={details.error} onRetry={details.refetch} />}
        {form.error && <ErrorState error={form.error} onRetry={form.refetch} />}
        {!form.isPending && !form.error && !form.data && (
          <p role="alert">{t('launchFormUnavailable')}</p>
        )}
        {ready && (
          <>
            {!review && (
              <>
                <FilterSelect
                  label={t('sourceLabel')}
                  value={source}
                  onChange={(value) => {
                    setSource(value);
                    setGroup(null);
                    setAccounts({});
                  }}
                  options={sources.map(([value, label]) => ({ value, label }))}
                />
                {sourceName && (
                  <>
                    <label className="grid gap-1 text-sm">
                      {t('pickerGroupsSearchLabel')}
                      <Input
                        type="search"
                        value={query}
                        onChange={(event) => {
                          setQuery(event.target.value);
                        }}
                      />
                    </label>
                    <div className="min-w-0 max-h-48 overflow-y-auto rounded-md border divide-y">
                      {list.items.map((item) => (
                        <label
                          key={item.id}
                          className="flex min-h-11 items-center gap-3 p-2 text-sm"
                        >
                          <input
                            type="radio"
                            name="bulk-group"
                            checked={group?.id === item.id}
                            disabled={!item.management_available || item.source_id !== source}
                            onChange={() => {
                              setGroup(item);
                            }}
                          />
                          <span className="min-w-0 wrap-anywhere">
                            {groupLabel(item)}
                            {list.items.some(
                              (other) =>
                                other.id !== item.id && groupLabel(other) === groupLabel(item),
                            ) && (
                              <span className="block text-xs text-muted-foreground">
                                {item.locator_dn ?? item.external_id}
                              </span>
                            )}
                          </span>
                        </label>
                      ))}
                      <PickerFeedback
                        list={list}
                        empty={t('pickerGroupsEmpty')}
                        error={t('pickerGroupsFailed')}
                      />
                    </div>
                  </>
                )}
              </>
            )}
            {group && (
              <>
                <p className="text-sm font-medium">
                  {sourceName} · {groupLabel(group)}
                </p>
                <details className="text-xs text-muted-foreground wrap-anywhere">
                  <summary className="cursor-pointer">{t('runTechnicalDetails')}</summary>
                  {group.locator_dn && <p>{group.locator_dn}</p>}
                  <p>{group.external_id}</p>
                </details>
                <ul className="divide-y text-sm">
                  {(review ? reviewed : rows).map((row) => (
                    <li key={row.person.id} className="py-2">
                      <strong>{row.person.display_name}</strong>
                      {!review && row.candidates.length > 1 && (
                        <FilterSelect
                          label={`${t('accountLabel')}: ${row.person.display_name}`}
                          value={accounts[row.person.id] ?? ''}
                          onChange={(value) => {
                            setAccounts((previous) => ({ ...previous, [row.person.id]: value }));
                          }}
                          options={row.candidates.map((a) => ({
                            value: a.id,
                            label: accountLabel(a),
                          }))}
                        />
                      )}
                      {row.account && (
                        <p className="text-muted-foreground">{accountLabel(row.account)}</p>
                      )}
                      {!row.eligible && (review || !row.candidates.length || row.account) && (
                        <p>{t('grantNotEligible')}</p>
                      )}
                      {results[row.person.id] && (
                        <output>{t(results[row.person.id]?.status ?? 'grantNotEligible')}</output>
                      )}
                    </li>
                  ))}
                </ul>
                {!review ? (
                  <div className="min-w-0">
                    <DateTimePickerField
                      name="expires_at"
                      required={false}
                      value={deadline}
                      label={<span>{t('accessDuration')}</span>}
                      attributes={{
                        'data-form-field': 'expires_at',
                        'aria-label': t('accessDeadline'),
                        'aria-invalid': !validDeadline,
                      }}
                      onChange={(value) => {
                        setNow(Date.now());
                        setDeadline(typeof value === 'string' ? value : '');
                      }}
                      help={
                        !validDeadline ? (
                          <span role="alert">{t('accessDeadlineInvalid')}</span>
                        ) : null
                      }
                    />
                  </div>
                ) : (
                  <p>{deadline ? expiry.toLocaleString() : t('grantIndefiniteOption')}</p>
                )}
              </>
            )}
            {review && !submit.isSuccess && (
              <p className="text-sm">
                {text(
                  `Для каждого человека запустится отдельный процесс access-grant, версия ${String(form.data?.revision)}.`,
                  `A separate access-grant process will start for each person, revision ${String(form.data?.revision)}.`,
                )}
              </p>
            )}
            <div className="flex flex-wrap justify-end gap-2">
              {!review && (
                <Button
                  disabled={
                    unavailable ||
                    !group ||
                    unresolved ||
                    !rows.some((row) => row.eligible) ||
                    !validDeadline
                  }
                  onClick={() => {
                    setReviewed(
                      rows.map(({ person, candidates, account, eligible }) => ({
                        person,
                        candidates,
                        account,
                        eligible,
                      })),
                    );
                    setReview(true);
                  }}
                >
                  {t('grantReview')}
                </Button>
              )}
              {review && !submit.isPending && !submit.isSuccess && (
                <>
                  <Button
                    variant="outline"
                    onClick={() => {
                      setReview(false);
                    }}
                  >
                    {t('grantEdit')}
                  </Button>
                  <Button
                    disabled={!validDeadline || unavailable}
                    onClick={() => {
                      if (deadline && expiry.getTime() <= Date.now()) {
                        setReview(false);
                      } else if (!lock.current && validDeadline) {
                        lock.current = true;
                        submit.mutate();
                      }
                    }}
                  >
                    {t('grantConfirmCount', {
                      count: reviewed.filter((row) => row.eligible).length,
                    })}
                  </Button>
                </>
              )}
              {submit.isPending && <output>{t('launchSubmitting')}</output>}
              {submit.isSuccess && <Button onClick={onClose}>{t('pickerDone')}</Button>}
            </div>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
