import { useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { api, type Account, type DirectoryGroup, type PersonDetail } from '@/api';
import { DateTimePickerField, PickerFeedback } from '@/components/forms/entity-pickers';
import { usePickerList } from '@/components/forms/use-picker-list';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { useSession } from '@/hooks/use-session';
import { useText, type MessageKey } from '@/i18n/messages';
import { canGrantToAccount, managementReasonLabel } from '@/lib/access-inventory';
import { formatDateTime } from '@/lib/format';
import {
  accountLabel,
  canSelect,
  choiceKey,
  groupLabel,
  submitGrantChoice,
  type Choice,
} from './people-grant';
import { FilterSelect } from './list-controls';
import { ErrorState, SkeletonRows } from './states';

const processName = 'access-grant';
interface Result {
  choice: Choice;
  sent: boolean;
  until: string | undefined;
  status: MessageKey;
  requestId?: string;
}
function GroupList({
  account,
  blocked,
  selected,
  toggle,
}: Readonly<{
  account: Account;
  blocked: ReadonlyMap<string, MessageKey>;
  selected: Choice[];
  toggle: (item: Choice) => void;
}>) {
  const t = useText();
  const [query, setQuery] = useState('');
  const list = usePickerList<DirectoryGroup>(
    query,
    ['source-groups-picker', account.source_name],
    (params) => api.listSourceGroups(account.source_name, params),
    true,
  );
  return (
    <>
      <label className="grid gap-1 text-sm">
        {t('pickerGroupsSearchLabel')}
        <Input
          type="search"
          maxLength={100}
          value={query}
          onChange={(e) => {
            setQuery(e.currentTarget.value);
          }}
        />
      </label>
      <div className="max-h-[32dvh] overflow-y-auto rounded-md border divide-y">
        {list.items.map((group) => {
          const choice = { account, group };
          const present = account.groups.some((item) => item.id === group.id);
          const reason = blocked.get(choiceKey(choice));
          const allowed = !reason && canSelect(choice);
          return (
            <label
              key={group.id}
              className="flex min-h-11 items-center gap-3 p-2 text-sm has-[:enabled]:cursor-pointer hover:bg-muted"
            >
              <Checkbox
                checked={selected.some((x) => choiceKey(x) === choiceKey(choice))}
                disabled={!allowed}
                onCheckedChange={() => {
                  toggle(choice);
                }}
              />
              <span className="min-w-0 wrap-anywhere">
                {groupLabel(group)}
                {group.locator_dn &&
                  list.items.some(
                    (other) => other.id !== group.id && groupLabel(other) === groupLabel(group),
                  ) && (
                    <span className="block text-xs text-muted-foreground">{group.locator_dn}</span>
                  )}
                {!allowed && (
                  <span className="block text-xs text-muted-foreground">
                    {t(reason ?? groupReasonKey(present, group))}
                  </span>
                )}
              </span>
            </label>
          );
        })}
        <PickerFeedback
          list={list}
          empty={t('pickerGroupsEmpty')}
          error={t('pickerGroupsFailed')}
        />
      </div>
    </>
  );
}

function groupReasonKey(present: boolean, group: DirectoryGroup): MessageKey {
  if (present) return 'accessAlreadyPresent';
  return managementReasonLabel(group.management_unavailable_reason);
}

type GrantStage =
  'noAccounts' | 'grantError' | 'loading' | 'formError' | 'formUnavailable' | 'ready';

/** The body shows one settled state: nothing renders before its data is proven. */
function grantDialogStage(
  accounts: number,
  review: boolean,
  grants: { isError: boolean; isPending: boolean },
  grantForm: { isPending: boolean; isError: boolean; data: unknown },
): GrantStage {
  if (accounts === 0) return 'noAccounts';
  if (grants.isError && !review) return 'grantError';
  if (grantForm.isPending || grants.isPending) return 'loading';
  if (grantForm.isError) return 'formError';
  if (!grantForm.data) return 'formUnavailable';
  return 'ready';
}

/** The dialog title names the step the person is in. */
function grantDialogTitleKey(submitted: boolean, review: boolean): MessageKey {
  if (submitted) return 'grantResults';
  if (review) return 'grantReview';
  return 'grantAccess';
}

export function PersonGrantDialog({
  person,
  onClose,
}: Readonly<{ person: PersonDetail; onClose: () => void }>) {
  const t = useText();
  const { can } = useSession();
  const client = useQueryClient();
  const accounts = person.accounts.filter(canGrantToAccount);
  const unavailable = new Set(
    person.accounts
      .filter((item) => !item.management_available && item.management_unavailable_reason)
      .map((item) => managementReasonLabel(item.management_unavailable_reason)),
  );
  const [accountId, setAccountId] = useState(accounts.length === 1 ? accounts[0]?.id : undefined);
  const account = accounts.find((a) => a.id === accountId);
  const [selected, setSelected] = useState<Choice[]>([]);
  const [deadline, setDeadline] = useState('');
  const [now, setNow] = useState(Date.now);
  const [review, setReview] = useState(false);
  const [results, setResults] = useState<Result[]>([]);
  const lock = useRef(false);
  const grants = useQuery({
    queryKey: ['grants', person.id],
    queryFn: () => api.listGrants(person.id),
    enabled: accounts.length > 0,
    retry: false,
  });
  const blocked = new Map<string, MessageKey>(
    grants.data
      ?.filter((g) => !g.revoked_at || g.write_in_flight || !!g.remove_error)
      .map((g) => [`${g.account_id}:${g.group_id}`, 'grantAlreadyManaged'] as const),
  );
  for (const result of results)
    if (result.sent) blocked.set(choiceKey(result.choice), result.status);
  const grantForm = useQuery({
    queryKey: ['grant-process', person.id],
    enabled: accounts.length > 0,
    retry: false,
    refetchOnWindowFocus: false,
    queryFn: async () => {
      const catalog = await api.listTemplates({ published_only: true });
      const process = catalog.find((x) => x.is_system && x.published && x.name === processName);
      if (!process) return null;
      const form = await api.getRunForm(processName);
      if (form.resource_context || form.revision !== process.revision) return null;
      return form;
    },
  });
  const toggle = (choice: Choice) => {
    setSelected((items) =>
      items.some((x) => choiceKey(x) === choiceKey(choice))
        ? items.filter((x) => choiceKey(x) !== choiceKey(choice))
        : [...items, choice],
    );
  };
  const expiry = new Date(deadline);
  const validDeadline =
    !deadline || (expiry.getTime() > now && expiry.getTime() <= now + 3650 * 86400000);
  const submit = useMutation({
    retry: false,
    mutationFn: async () => {
      const form = grantForm.data;
      if (!form || !review || !selected.length || !validDeadline) return;
      const until = deadline ? expiry.toISOString() : undefined;
      const record = (row: Result) => {
        setResults((rows) => [...rows, row]);
      };
      // Each accepted request is independent. Never replay a POST whose outcome is unknown.
      for (const choice of selected) {
        const current = accounts.find((a) => a.id === choice.account.id);
        const result =
          current && !blocked.has(choiceKey(choice))
            ? await submitGrantChoice(
                person.id,
                { account: current, group: choice.group },
                until,
                form,
              )
            : { sent: false, status: 'grantNotEligible' as const };
        record({ choice, until, ...result });
      }
    },
    onSettled: () => {
      for (const key of [
        ['runs'],
        ['people', person.id],
        ['access-inventory'],
        ['grants', person.id],
        ['person-history', person.id],
      ]) {
        void client.invalidateQueries({ queryKey: key });
      }
    },
  });
  const pending = submit.isPending;
  const reviewing = review && !pending && !submit.isSuccess;
  const edits = !review;
  const stage = submit.isSuccess
    ? 'ready'
    : grantDialogStage(accounts.length, review, grants, grantForm);
  const rows = submit.isSuccess ? results.map((row) => row.choice) : selected;
  const unsent = results.filter((row) => !row.sent);
  const editUnsent = () => {
    if (!submit.isSuccess || !unsent.length) return;
    setSelected(unsent.map((row) => row.choice));
    setAccountId(unsent[0]?.choice.account.id);
    setResults(results.filter((row) => row.sent));
    setNow(Date.now);
    setReview(false);
    submit.reset();
    lock.current = false;
    if (unsent.some((row) => row.status === 'processLaunchConflict')) void grantForm.refetch();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <DialogContent className="min-w-0 grid-cols-[minmax(0,1fr)] sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{t(grantDialogTitleKey(submit.isSuccess, review))}</DialogTitle>
          <DialogDescription className="wrap-anywhere">{person.display_name}</DialogDescription>
        </DialogHeader>
        {stage === 'noAccounts' &&
          (unavailable.size > 0 ? (
            <div className="space-y-2 text-sm">
              {[...unavailable].map((reason) => (
                <p key={reason}>{t(reason)}</p>
              ))}
            </div>
          ) : (
            <p>{t('grantNoAccounts')}</p>
          ))}
        {stage === 'grantError' && <ErrorState error={grants.error} onRetry={grants.refetch} />}
        {stage === 'loading' && <SkeletonRows rows={3} />}
        {stage === 'formError' && (
          <ErrorState error={grantForm.error} onRetry={grantForm.refetch} />
        )}
        {stage === 'formUnavailable' && <p role="alert">{t('launchFormUnavailable')}</p>}
        {stage === 'ready' && (
          <>
            {edits && (
              <>
                {accounts.length === 1 && account ? (
                  <p className="text-sm wrap-anywhere">{accountLabel(account)}</p>
                ) : (
                  <div className="grid gap-1 text-sm">
                    {t('accountLabel')}
                    <FilterSelect
                      label={t('accountLabel')}
                      value={accountId ?? ''}
                      onChange={setAccountId}
                      options={accounts.map((a) => ({ value: a.id, label: accountLabel(a) }))}
                    />
                  </div>
                )}
                {account && (
                  <GroupList
                    blocked={blocked}
                    key={account.id}
                    account={account}
                    selected={selected}
                    toggle={toggle}
                  />
                )}
              </>
            )}
            {rows.length > 0 && (
              <div className="grid min-w-0 gap-2 text-sm">
                <p className="font-medium">
                  {t('pickerGroupsSelectedCount', { count: rows.length })}
                </p>
                <ul className="divide-y">
                  {rows.map((choice) => {
                    const result = results.find((r) => choiceKey(r.choice) === choiceKey(choice));
                    return (
                      <li
                        key={choiceKey(choice)}
                        className="flex items-center justify-between gap-2 py-1"
                      >
                        <div className="min-w-0 wrap-anywhere">
                          <strong>{groupLabel(choice.group)}</strong>
                          <span className="block text-xs text-muted-foreground">
                            {accountLabel(choice.account)}
                          </span>
                          {review && (
                            <details className="text-xs text-muted-foreground">
                              <summary className="cursor-pointer py-1">
                                {t('accessDirectoryId')}
                              </summary>
                              <code>{choice.group.external_id}</code>
                              {choice.group.locator_dn && <p>{choice.group.locator_dn}</p>}
                              {result?.requestId && (
                                <p>{t('grantRequestId', { id: result.requestId })}</p>
                              )}
                            </details>
                          )}
                          {result && (
                            <>
                              <output>{t(result.status)}</output>
                              {submit.isSuccess && result.requestId && (
                                <p>
                                  {result.until
                                    ? t('expiresOn', { date: formatDateTime(result.until) })
                                    : t('grantIndefiniteOption')}
                                </p>
                              )}
                            </>
                          )}
                        </div>
                        {edits && (
                          <Button
                            variant="ghost"
                            size="sm"
                            aria-label={t('grantRemove', { name: groupLabel(choice.group) })}
                            onClick={() => {
                              toggle(choice);
                            }}
                          >
                            {t('grantRemoveAction')}
                          </Button>
                        )}
                      </li>
                    );
                  })}
                </ul>
                {edits ? (
                  <DateTimePickerField
                    name="expires_at"
                    required={false}
                    value={deadline}
                    label={<span>{t('accessDuration')}</span>}
                    attributes={{
                      'data-form-field': 'expires_at',
                      'aria-label': t('accessDeadline'),
                      'aria-invalid': Boolean(deadline && !validDeadline),
                    }}
                    onChange={(value) => {
                      setNow(Date.now());
                      setDeadline(typeof value === 'string' ? value : '');
                    }}
                    help={
                      deadline && !validDeadline ? (
                        <span role="alert">{t('accessDeadlineInvalid')}</span>
                      ) : null
                    }
                  />
                ) : (
                  !submit.isSuccess && (
                    <p>
                      {deadline
                        ? t('expiresOn', { date: formatDateTime(expiry.toISOString()) })
                        : t('grantIndefiniteOption')}
                    </p>
                  )
                )}
              </div>
            )}
            {reviewing && grantForm.data && (
              <p className="text-sm">
                {t('grantSeparateRequests', { revision: grantForm.data.revision })}
              </p>
            )}
            {submit.isSuccess && results.some((r) => r.requestId) && (
              <p className="text-sm">{t('grantCheckResult')}</p>
            )}
            <div className="flex flex-wrap justify-end gap-2">
              {edits && (
                <Button
                  disabled={!selected.length || !validDeadline || grantForm.isFetching}
                  onClick={() => {
                    setReview(true);
                  }}
                >
                  {t('grantReview')}
                </Button>
              )}
              {reviewing && (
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
                    disabled={!validDeadline || grants.isError || grants.isFetching}
                    onClick={() => {
                      if (deadline && expiry.getTime() <= Date.now()) {
                        setNow(Date.now());
                        setReview(false);
                      } else if (!lock.current) {
                        lock.current = true;
                        submit.mutate();
                      }
                    }}
                  >
                    {selected.length === 1
                      ? t('grantAccess')
                      : t('grantConfirmCount', { count: selected.length })}
                  </Button>
                </>
              )}
              {pending && <output>{t('launchSubmitting')}</output>}
              {submit.isSuccess && (
                <>
                  {unsent.length > 0 && (
                    <Button variant="outline" onClick={editUnsent}>
                      {t('grantEditUnsent', { count: unsent.length })}
                    </Button>
                  )}
                  {can('runs.read') && results.some((row) => row.sent) && (
                    <Button asChild variant="outline">
                      <Link to="/runs">{t('grantViewRuns')}</Link>
                    </Button>
                  )}
                  <Button onClick={onClose}>{t('pickerDone')}</Button>
                </>
              )}
            </div>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
