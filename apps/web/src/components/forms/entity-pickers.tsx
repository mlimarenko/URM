import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type Dispatch,
  type ReactNode,
  type RefObject,
  type SetStateAction,
} from 'react';
import { usePickerList } from './use-picker-list';
import { useQuery } from '@tanstack/react-query';
import { Check, Plus, Search, User, Users, X } from 'lucide-react';
import { api, type AccessGrant, type Account, type DirectoryGroup, type Source } from '@/api';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { UserAvatar } from '@/components/urm/avatar';
import { cn } from '@/lib/utils';
import { formatDate, formatDateTime, formatDays } from '@/lib/format';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { sourceKindMatches } from '@/lib/source-kind';
import { accountLoginLabel, humanText } from '@/lib/account-label';
import type { FieldControlProps } from './schema-form';

interface PickerListState {
  tooShort: boolean;
  waiting: boolean;
  isPending: boolean;
  isError: boolean;
  isFetching: boolean;
  isFetchNextPageError: boolean;
  hasNextPage: boolean;
  items: unknown[];
  refetch: () => Promise<unknown>;
  fetchNextPage: () => Promise<unknown>;
}

export function PickerFeedback({
  list,
  empty,
  error,
}: Readonly<{
  list: PickerListState;
  empty: string;
  error: string;
}>) {
  const t = useText();
  if (list.tooShort)
    return <output className="block p-4 text-xs">{t('pickerSearchMinLength')}</output>;
  if (list.waiting || list.isPending)
    return <output className="block p-4 text-xs">{t('loading')}</output>;
  return (
    <>
      {list.isError ? (
        <div role="alert" className="p-4 text-xs">
          <p>{error}</p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={list.isFetching}
            onClick={() => {
              void (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch());
            }}
          >
            {t('retry')}
          </Button>
        </div>
      ) : null}
      {!list.isError && list.items.length === 0 ? (
        <p className="p-4 text-center text-xs text-muted-foreground">{empty}</p>
      ) : null}
      {list.hasNextPage && !list.isError ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={list.isFetching}
          onClick={() => {
            void list.fetchNextPage();
          }}
        >
          {list.isFetching ? t('loading') : t('pickerShowMore')}
        </Button>
      ) : null}
    </>
  );
}

const ACCOUNT_STATE = {
  ru: {
    loading: 'Загрузка учётной записи…',
    unavailable: 'Учётная запись недоступна',
    removeUnavailable: 'недоступную учётную запись',
  },
  en: {
    loading: 'Loading account…',
    unavailable: 'Account unavailable',
    removeUnavailable: 'unavailable account',
  },
} as const;

const GROUP_STATE = {
  ru: {
    loading: 'Загрузка группы доступа…',
    unavailable: 'Группа доступа недоступна',
    removeUnavailable: 'недоступную группу',
    removeLoading: 'группу доступа',
  },
  en: {
    loading: 'Loading access group…',
    unavailable: 'Access group unavailable',
    removeUnavailable: 'unavailable group',
    removeLoading: 'access group',
  },
} as const;

function cleanGroupDisplay(
  externalId: string | null | undefined,
  displayName?: string | null,
): { name?: string | undefined; detail?: string | undefined } {
  const identifier = humanText(externalId);
  const name = humanText(displayName);
  if (name && name !== identifier) {
    return { name, detail: identifier };
  }
  if (identifier) {
    const match = /^CN=([^,]+)(?:,(.*))?$/i.exec(identifier);
    if (match) {
      const cn = humanText(match[1]);
      const detail = humanText(match[2]);
      if (cn) return detail ? { name: cn, detail } : { name: cn };
    }
    return { name: identifier };
  }
  return name ? { name } : {};
}

function selectionIds(value: unknown): string[] {
  if (Array.isArray(value)) {
    return value.filter((id): id is string => typeof id === 'string' && Boolean(id));
  }
  if (typeof value === 'string' && value) {
    return [value];
  }
  return [];
}

function usePickerClearFocus(selectedIds: string[]) {
  const triggerRef = useRef<HTMLButtonElement>(null);
  const removeButtonRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const pendingFocusRef = useRef<{ kind: 'trigger' } | { kind: 'remove'; id: string } | null>(null);
  const selectionKey = selectedIds.join('\0');

  useEffect(() => {
    const target = pendingFocusRef.current;
    if (!target) return;
    pendingFocusRef.current = null;
    if (target.kind === 'remove') {
      const nextRemove = removeButtonRefs.current.get(target.id);
      if (nextRemove) {
        nextRemove.focus();
        return;
      }
    }
    triggerRef.current?.focus();
  }, [selectionKey]);

  const scheduleRemoveFocus = (removedId: string, nextIds: string[]) => {
    const removedIndex = selectedIds.indexOf(removedId);
    const nextIndex =
      nextIds.length === 0 ? -1 : Math.min(Math.max(removedIndex, 0), nextIds.length - 1);
    const nextId = nextIndex >= 0 ? nextIds[nextIndex] : undefined;
    pendingFocusRef.current =
      nextId !== undefined ? { kind: 'remove', id: nextId } : { kind: 'trigger' };
  };

  const scheduleClearFocus = () => {
    pendingFocusRef.current = { kind: 'trigger' };
  };

  const registerRemoveButton = (id: string) => (element: HTMLButtonElement | null) => {
    if (element) removeButtonRefs.current.set(id, element);
    else removeButtonRefs.current.delete(id);
  };

  return { triggerRef, registerRemoveButton, scheduleRemoveFocus, scheduleClearFocus };
}

export function PersonPickerField({
  name,
  value,
  label,
  help,
  attributes,
  onChange,
  required,
  multiple = false,
}: Readonly<{
  name: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  required: boolean;
  multiple?: boolean;
}>) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const labelId = useId();
  const triggerId = useId();
  const triggerTextId = useId();
  const searchInputRef = useRef<HTMLInputElement>(null);
  const t = useText();

  const selectedPersonIds = useMemo(() => selectionIds(value), [value]);
  const { triggerRef, registerRemoveButton, scheduleRemoveFocus, scheduleClearFocus } =
    usePickerClearFocus(selectedPersonIds);

  const peopleQuery = usePickerList(query, ['people-picker-list'], api.listPeople, true, 2);
  const items = peopleQuery.items;
  const [selectedPeople, setSelectedPeople] = useState<Record<string, (typeof items)[number]>>({});
  const searchPeople = (next: string) => {
    setSelectedPeople((previous) => ({
      ...previous,
      ...Object.fromEntries(
        items.filter((item) => selectedPersonIds.includes(item.id)).map((item) => [item.id, item]),
      ),
    }));
    setQuery(next);
  };

  const updateSelection = (nextIds: string[]) => {
    if (nextIds.length === 0) {
      onChange(multiple ? [] : undefined);
    } else if (nextIds.length === 1 && !multiple) {
      onChange(nextIds[0]);
    } else {
      onChange(nextIds);
    }
  };

  const togglePerson = (personId: string) => {
    if (selectedPersonIds.includes(personId)) {
      updateSelection(selectedPersonIds.filter((id) => id !== personId));
    } else {
      const person = items.find((item) => item.id === personId);
      if (person) setSelectedPeople((previous) => ({ ...previous, [personId]: person }));
      updateSelection(multiple ? [...selectedPersonIds, personId] : [personId]);
    }
  };

  const triggerLabelledBy = label ? `${labelId} ${triggerTextId}` : undefined;

  return (
    <div
      role="group"
      aria-labelledby={label ? labelId : undefined}
      className="space-y-1.5 sm:col-span-2"
    >
      {label ? (
        <label id={labelId} htmlFor={triggerId} className="block">
          {label}
        </label>
      ) : null}
      <input
        type="hidden"
        name={name}
        value={selectedPersonIds.join(',')}
        required={required && selectedPersonIds.length === 0}
        {...attributes}
      />

      {selectedPersonIds.length > 0 ? (
        <div className="space-y-2">
          <div className="flex flex-col gap-1.5">
            {selectedPersonIds.map((pid) => {
              const p = selectedPeople[pid] ?? items.find((item) => item.id === pid);
              const nameText =
                humanText(p?.display_name) ??
                (peopleQuery.isPending ? t('loading') : t('tablePerson'));
              return (
                <div
                  key={pid}
                  className="flex items-center justify-between gap-3 rounded-lg border border-border bg-card p-2.5 shadow-xs"
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    <UserAvatar name={nameText} className="size-8" />
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-xs font-semibold text-foreground [overflow-wrap:anywhere]">
                          {nameText}
                        </span>
                        {p?.login ? (
                          <span className="font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">
                            @{p.login}
                          </span>
                        ) : null}
                        {p?.primary_source_name ? (
                          <span className="text-xs text-muted-foreground wrap-anywhere">
                            {p.primary_source_name}
                          </span>
                        ) : null}
                      </div>
                      {p?.email ? (
                        <p className="mt-0.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                          {p.email}
                        </p>
                      ) : null}
                    </div>
                  </div>
                  <Button
                    ref={registerRemoveButton(pid)}
                    type="button"
                    variant="ghost"
                    size="icon"
                    className="size-7 text-muted-foreground hover:text-foreground shrink-0"
                    aria-label={t('pickerRemoveItem', { name: nameText })}
                    onClick={() => {
                      const nextIds = selectedPersonIds.filter((id) => id !== pid);
                      scheduleRemoveFocus(pid, nextIds);
                      updateSelection(nextIds);
                    }}
                  >
                    <X className="size-3.5" aria-hidden="true" />
                  </Button>
                </div>
              );
            })}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <Button
              ref={triggerRef}
              id={triggerId}
              type="button"
              variant="outline"
              size="sm"
              className="h-8 text-xs gap-1.5"
              aria-labelledby={triggerLabelledBy}
              aria-describedby={attributes['aria-describedby']}
              aria-invalid={attributes['aria-invalid']}
              aria-haspopup="dialog"
              aria-expanded={open}
              onClick={() => {
                setOpen(true);
              }}
            >
              <Plus className="size-3.5" aria-hidden="true" />
              <span id={triggerTextId}>
                {t(multiple ? 'pickerPersonAdd' : 'pickerPersonChange')}
              </span>
            </Button>
            {selectedPersonIds.length > 1 ? (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-8 text-xs"
                onClick={() => {
                  scheduleClearFocus();
                  updateSelection([]);
                }}
              >
                {t('pickerClearSelection')}
              </Button>
            ) : null}
          </div>
        </div>
      ) : (
        <Button
          ref={triggerRef}
          id={triggerId}
          type="button"
          variant="outline"
          className="h-10 w-full justify-between px-3 text-left font-normal text-muted-foreground hover:text-foreground"
          aria-labelledby={triggerLabelledBy}
          aria-describedby={attributes['aria-describedby']}
          aria-invalid={attributes['aria-invalid']}
          aria-haspopup="dialog"
          aria-expanded={open}
          onClick={() => {
            setOpen(true);
          }}
        >
          <span className="flex min-w-0 items-center gap-2">
            <User className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
            <span id={triggerTextId} className="truncate">
              {t(multiple ? 'pickerPeoplePlaceholder' : 'pickerSinglePerson')}
            </span>
          </span>
          <Search className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        </Button>
      )}
      {help}

      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent className="max-h-[85dvh] max-w-lg p-0 overflow-hidden flex flex-col">
          <DialogHeader className="p-4 pb-2 border-b border-border [&>h2]:pr-8">
            <DialogTitle className="text-base font-semibold">
              {t('pickerPeopleDialogTitle')}
            </DialogTitle>
            <DialogDescription className="sr-only">
              {t(multiple ? 'pickerPeopleDialogHintMultiple' : 'pickerPeopleDialogHintSingle')}
            </DialogDescription>
            <div className="relative mt-2">
              <Search
                className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
                aria-hidden="true"
              />
              <Input
                ref={searchInputRef}
                value={query}
                onChange={(e) => {
                  searchPeople(e.target.value);
                }}
                aria-label={t('pickerPeopleSearchLabel')}
                placeholder={t('pickerPeopleSearchPlaceholder')}
                className="h-9 pl-8 pr-8"
                autoFocus
              />
              {query ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={t('pickerClearSearch')}
                  className="absolute right-1 top-1/2 size-7 -translate-y-1/2 p-0 text-muted-foreground hover:text-foreground"
                  onClick={() => {
                    searchPeople('');
                    searchInputRef.current?.focus();
                  }}
                >
                  <X className="size-3.5" aria-hidden="true" />
                </Button>
              ) : null}
            </div>
          </DialogHeader>

          <div className="flex-1 overflow-y-auto p-2 divide-y divide-border/50 max-h-96">
            {items.map((person) => {
              const isSelected = selectedPersonIds.includes(person.id);
              return (
                <button
                  key={person.id}
                  type="button"
                  aria-pressed={isSelected}
                  className={cn(
                    'w-full flex items-center justify-between gap-3 p-2.5 rounded-md text-left transition-colors hover:bg-accent/60',
                    isSelected && 'bg-primary/10 border border-primary/20',
                  )}
                  onClick={() => {
                    togglePerson(person.id);
                  }}
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    <UserAvatar name={person.display_name} className="size-8" />
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-x-1.5">
                        <span className="w-full text-sm font-medium text-foreground wrap-anywhere">
                          {person.display_name}
                        </span>
                        {person.login ? (
                          <span className="font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]">
                            @{person.login}
                          </span>
                        ) : null}
                        <span className="text-xs text-muted-foreground wrap-anywhere">
                          {person.primary_source_name}
                        </span>
                      </div>
                      {person.email ? (
                        <p className="mt-0.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
                          {person.email}
                        </p>
                      ) : null}
                    </div>
                  </div>
                  {isSelected ? (
                    <span className="text-xs font-medium text-primary shrink-0">
                      {t('pickerPersonSelected')}
                    </span>
                  ) : null}
                </button>
              );
            })}
            <PickerFeedback
              list={peopleQuery}
              empty={t('pickerPeopleEmpty')}
              error={t('pickerPeopleFailed')}
            />
          </div>

          <div className="p-3 border-t border-border flex justify-between items-center bg-muted/20">
            <span className="text-xs text-muted-foreground">
              {t('pickerPeopleSelectedCount', { count: selectedPersonIds.length })}
            </span>
            <Button
              type="button"
              size="sm"
              onClick={() => {
                setOpen(false);
              }}
            >
              {t('pickerDone')}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function selectedAccountIds(value: unknown): string[] {
  if (Array.isArray(value)) {
    return [...new Set(value.filter((id): id is string => typeof id === 'string' && Boolean(id)))];
  }
  return typeof value === 'string' && value ? [value] : [];
}

function emptyAccountsMessage(pending: boolean, error: boolean): string {
  if (pending) return 'Загрузка учётных записей…';
  if (error) return 'Учётные записи недоступны';
  return 'У сотрудника нет учётных записей в каталоге';
}

function accountLabelText(account: Account | undefined): string | undefined {
  return account ? accountLoginLabel(account) : undefined;
}

function AccountOption({ account }: Readonly<{ account: Account }>) {
  const { language } = useLanguage();
  const label = accountLabelText(account);
  return (
    <SelectItem value={account.id} className="text-xs">
      <span className="font-semibold text-foreground">
        {label ?? ACCOUNT_STATE[language].unavailable}
      </span>
      {account.source_name ? (
        <span className="ml-1.5 text-muted-foreground">· {account.source_name}</span>
      ) : null}
      {account.attributes.disabled === true ? (
        <span className="ml-2 text-danger">· отключён</span>
      ) : null}
    </SelectItem>
  );
}

function SelectedAccount({
  account,
  loading,
  onRemove,
}: Readonly<{
  account: Account | undefined;
  loading: boolean;
  onRemove: () => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const text = ACCOUNT_STATE[language];
  const label = accountLabelText(account);
  const state = loading ? text.loading : text.unavailable;
  const removeName = label ?? text.removeUnavailable;
  return (
    <div className="flex items-center justify-between gap-3 rounded-lg border border-border bg-card p-2.5 shadow-xs">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5">
        <span
          className={cn(
            'text-xs font-semibold [overflow-wrap:anywhere]',
            label ? 'text-foreground' : 'text-muted-foreground',
          )}
        >
          {label ?? state}
        </span>
        {account?.source_name ? (
          <span className="text-xs text-muted-foreground wrap-anywhere">{account.source_name}</span>
        ) : null}
        {account?.attributes.disabled === true ? (
          <span className="text-xs text-danger">· отключён</span>
        ) : null}
      </div>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-7 text-muted-foreground hover:text-foreground shrink-0"
        aria-label={t('pickerRemoveItem', { name: removeName })}
        onClick={onRemove}
      >
        <X className="size-3.5" aria-hidden="true" />
      </Button>
    </div>
  );
}

export function AccountPickerField({
  name,
  value,
  multiple = false,
  label,
  help,
  attributes,
  onChange,
  linkedPerson = false,
  linkedPersonId,
}: Readonly<{
  name: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  multiple?: boolean;
  required: boolean;
  /** The form owns the person choice through its typed single person_id field. */
  linkedPerson?: boolean;
  linkedPersonId?: string | undefined;
}>) {
  const [personId, setPersonId] = useState<unknown>();
  const standalonePersonId = typeof personId === 'string' && personId ? personId : undefined;
  const singlePersonId = linkedPerson ? linkedPersonId : standalonePersonId;
  const selectedIds = selectedAccountIds(value);
  const selectedCount = selectedIds.length;
  const previousLinkedPerson = useRef(linkedPersonId);

  useEffect(() => {
    if (!linkedPerson) return;
    if (previousLinkedPerson.current === linkedPersonId) return;
    previousLinkedPerson.current = linkedPersonId;
    if (selectedCount > 0) onChange(multiple ? [] : undefined);
  }, [linkedPerson, linkedPersonId, multiple, onChange, selectedCount]);

  const personQuery = useQuery({
    queryKey: ['person-for-account-picker', singlePersonId],
    queryFn: () =>
      singlePersonId ? api.getPerson(singlePersonId) : Promise.reject(new Error('no person')),
    enabled: Boolean(singlePersonId),
  });

  const t = useText();
  const { language } = useLanguage();
  const accounts = useMemo(() => personQuery.data?.accounts ?? [], [personQuery.data?.accounts]);
  const accountById = useMemo(
    () => new Map(accounts.map((account) => [account.id, account])),
    [accounts],
  );
  const selected = selectedIds.map((id) => ({ id, account: accountById.get(id) }));
  const loadingAccounts = Boolean(singlePersonId) && personQuery.isPending;
  const canChooseAccount = Boolean(singlePersonId) && accounts.length > 0;
  const singleSelected = multiple ? undefined : selected[0];

  const removeAccount = (id: string) => {
    const next = selectedIds.filter((item) => item !== id);
    onChange(multiple ? next : undefined);
  };

  return (
    <div className="space-y-1 sm:col-span-2">
      {label}
      {multiple
        ? selected.map(({ id, account }) => (
            <SelectedAccount
              key={id}
              account={account}
              loading={loadingAccounts}
              onRemove={() => {
                removeAccount(id);
              }}
            />
          ))
        : null}
      {singleSelected && !singleSelected.account ? (
        <SelectedAccount
          account={undefined}
          loading={loadingAccounts}
          onRemove={() => {
            removeAccount(singleSelected.id);
          }}
        />
      ) : null}
      {linkedPerson ? null : (
        <PersonPickerField
          name={`${name}-person-filter`}
          value={personId}
          label={<span className="text-xs">Сотрудник для поиска учётной записи</span>}
          help={null}
          attributes={{ 'data-form-field': `${name}-person-filter` }}
          required={false}
          onChange={setPersonId}
        />
      )}
      {!singlePersonId ? (
        <p className="text-sm text-muted-foreground">{t('pickerPersonFirst')}</p>
      ) : null}
      {singlePersonId && accounts.length === 0 ? (
        <div className="flex h-10 w-full items-center rounded-md border border-border bg-muted/20 px-3 text-xs text-muted-foreground">
          {emptyAccountsMessage(personQuery.isPending, personQuery.isError)}
        </div>
      ) : null}
      {canChooseAccount ? (
        <div className="flex items-center gap-1.5">
          <Select
            value={multiple ? '' : singleSelected?.account ? singleSelected.id : ''}
            onValueChange={(val) => {
              if (!val) return;
              if (multiple) {
                if (!selectedIds.includes(val)) onChange([...selectedIds, val]);
              } else if (val !== selectedIds[0]) {
                onChange(val);
              }
            }}
          >
            <SelectTrigger className="h-10 min-w-0 flex-1 text-xs" {...attributes}>
              <SelectValue placeholder="Выберите учётную запись…" />
            </SelectTrigger>
            <SelectContent>
              {accounts.map((account) => (
                <AccountOption key={account.id} account={account} />
              ))}
            </SelectContent>
          </Select>
          {!multiple && singleSelected?.account ? (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className="size-8 shrink-0 text-muted-foreground hover:text-foreground"
              aria-label={t('pickerRemoveItem', {
                name:
                  accountLabelText(singleSelected.account) ??
                  ACCOUNT_STATE[language].removeUnavailable,
              })}
              onClick={() => {
                removeAccount(singleSelected.id);
              }}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          ) : null}
        </div>
      ) : null}
      {help}
    </div>
  );
}

export type GroupSelectionOrigin = { kind: 'manual' } | { kind: 'automatic'; ids: string[] };

function groupMatchesToken(group: DirectoryGroup, token: string): boolean {
  const needle = token.trim().toLowerCase();
  const cnNeedle = needle.startsWith('cn=') ? needle.slice(3) : needle;
  const cn = /^cn=([^,]+)/i
    .exec(group.locator_dn ?? '')?.[1]
    ?.trim()
    .toLowerCase();
  return (
    group.external_id.trim().toLowerCase() === needle ||
    group.locator_dn?.trim().toLowerCase() === needle ||
    group.display_name.toLowerCase() === needle ||
    cn === cnNeedle
  );
}

function sameGroupSelection(previous: string[], current: string[]): boolean {
  return previous.length === current.length && previous.every((id, index) => id === current[index]);
}

async function findRoleGroups(
  source: string,
  tokens: string[],
  index = 0,
  matches: DirectoryGroup[] = [],
): Promise<DirectoryGroup[] | null> {
  const token = tokens[index];
  if (token === undefined) return matches;
  const page = await api.listSourceGroups(source, { q: token, limit: 20 });
  const candidates = page.items.filter((group) => groupMatchesToken(group, token));
  const found =
    candidates.length === 1 && page.total === page.items.length ? candidates[0] : undefined;
  if (!found) return null;
  if (!matches.some((group) => group.id === found.id)) matches.push(found);
  return findRoleGroups(source, tokens, index + 1, matches);
}

function SelectedGroup({
  id,
  group,
  loading,
  onRemove,
  buttonRef,
}: Readonly<{
  id: string;
  group: DirectoryGroup | undefined;
  loading: boolean;
  onRemove: (id: string) => void;
  buttonRef: (element: HTMLButtonElement | null) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const text = GROUP_STATE[language];
  const info = group
    ? cleanGroupDisplay(group.locator_dn ?? group.external_id, group.display_name)
    : {};
  const state = loading ? text.loading : text.unavailable;
  const label = info.name ?? state;
  const removeName = info.name ?? (loading ? text.removeLoading : text.removeUnavailable);
  return (
    <div className="flex items-center justify-between gap-3 rounded-lg border border-border bg-card p-2.5 shadow-xs">
      <div className="flex min-w-0 items-center gap-2.5">
        <span className="flex size-7 shrink-0 items-center justify-center rounded-md bg-primary/10 text-primary">
          <Users className="size-3.5" aria-hidden="true" />
        </span>
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className={cn(
                'text-xs font-semibold [overflow-wrap:anywhere]',
                info.name ? 'text-foreground' : 'text-muted-foreground',
              )}
            >
              {label}
            </span>
            {group?.source_name ? (
              <span className="text-xs text-muted-foreground wrap-anywhere">
                {group.source_name}
              </span>
            ) : null}
          </div>
          {info.detail ? (
            <details className="mt-0.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
              <summary className="cursor-pointer">{t('runTechnicalDetails')}</summary>
              {info.detail}
            </details>
          ) : null}
        </div>
      </div>
      <Button
        ref={buttonRef}
        type="button"
        variant="ghost"
        size="icon"
        className="size-7 text-muted-foreground hover:text-foreground shrink-0"
        aria-label={t('pickerRemoveItem', { name: removeName })}
        onClick={() => {
          onRemove(id);
        }}
      >
        <X className="size-3.5" aria-hidden="true" />
      </Button>
    </div>
  );
}

interface GroupSourceOption {
  id: string;
  name: string;
}

function roleTokensFor(
  role: string | undefined,
  roleGroups: Record<string, unknown> | undefined,
): string[] {
  if (!role || !roleGroups) return [];
  const mapped = roleGroups[role];
  if (typeof mapped === 'string') return [mapped];
  if (Array.isArray(mapped)) {
    return mapped.filter((token): token is string => typeof token === 'string');
  }
  return [];
}

function emitAutomaticSelection(
  onChange: (value: unknown, origin?: GroupSelectionOrigin) => void,
  ids: string[],
  single: boolean,
  reportOrigin: boolean,
): void {
  const value = single ? ids[0] : ids;
  if (reportOrigin) onChange(value, { kind: 'automatic', ids });
  else onChange(value);
}

async function applyRoleGroups({
  targetSource,
  roleTokens,
  single,
  reportOrigin,
  control,
  version,
  manualChange,
  automaticSelection,
  selectedIds,
  setSelectedGroups,
  onChange,
}: Readonly<{
  targetSource: string;
  roleTokens: string[];
  single: boolean;
  reportOrigin: boolean;
  control: { cancelled: boolean };
  version: number;
  manualChange: RefObject<number>;
  automaticSelection: RefObject<string[] | null>;
  selectedIds: RefObject<string[]>;
  setSelectedGroups: Dispatch<SetStateAction<Record<string, DirectoryGroup>>>;
  onChange: RefObject<(value: unknown, origin?: GroupSelectionOrigin) => void>;
}>): Promise<void> {
  try {
    const matches = await findRoleGroups(targetSource, roleTokens);
    if (control.cancelled || version !== manualChange.current) return;
    if (selectedIds.current.length || !matches?.length) return;
    setSelectedGroups((previous) => ({
      ...previous,
      ...Object.fromEntries(matches.map((group) => [group.id, group])),
    }));
    const nextIds = (single ? matches.slice(0, 1) : matches).map((group) => group.id);
    automaticSelection.current = nextIds;
    selectedIds.current = nextIds;
    emitAutomaticSelection(onChange.current, nextIds, single, reportOrigin);
  } catch {
    // A source that cannot answer keeps the picker manual.
  }
}

/** Applies the role's mapped groups until the user picks a group by hand. */
function useRoleGroupSelection({
  role,
  roleGroups,
  targetSource,
  single,
  reportOrigin,
  selectedGroupIds,
  onChange,
  setSelectedGroups,
  origin,
}: Readonly<{
  role: string | undefined;
  roleGroups: Record<string, unknown> | undefined;
  targetSource: string | undefined;
  single: boolean;
  reportOrigin: boolean;
  selectedGroupIds: string[];
  onChange: (value: unknown, origin?: GroupSelectionOrigin) => void;
  setSelectedGroups: Dispatch<SetStateAction<Record<string, DirectoryGroup>>>;
  origin: GroupSelectionOrigin | undefined;
}>): (nextIds: string[]) => void {
  const onChangeRef = useRef(onChange);
  const manualChange = useRef(0);
  const manualSelection = useRef(origin?.kind === 'manual');
  const automaticSelection = useRef<string[] | null>(
    origin?.kind === 'automatic' ? origin.ids : null,
  );
  const selectedIds = useRef(selectedGroupIds);
  useLayoutEffect(() => {
    onChangeRef.current = onChange;
  }, [onChange]);
  const roleTokens = useMemo(() => roleTokensFor(role, roleGroups), [role, roleGroups]);
  const roleKey = roleTokens.join('\n');
  useLayoutEffect(() => {
    selectedIds.current = selectedGroupIds;
  }, [selectedGroupIds]);
  useLayoutEffect(() => {
    const previous = automaticSelection.current;
    if (previous) {
      automaticSelection.current = null;
      if (!sameGroupSelection(previous, selectedIds.current)) {
        manualSelection.current = true;
      } else {
        selectedIds.current = [];
        emitAutomaticSelection(onChangeRef.current, [], single, reportOrigin);
      }
    }
    if (manualSelection.current) return;
    if (selectedIds.current.length) return;
    if (!role || !targetSource || !roleKey) return;
    const control = { cancelled: false };
    const version = manualChange.current;
    void applyRoleGroups({
      targetSource,
      roleTokens,
      single,
      reportOrigin,
      control,
      version,
      manualChange,
      automaticSelection,
      selectedIds,
      setSelectedGroups,
      onChange: onChangeRef,
    });
    return () => {
      control.cancelled = true;
    };
    // roleTokens is represented by its stable roleKey; onChange goes through a ref.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [role, roleKey, targetSource, single, reportOrigin]);
  return (nextIds: string[]) => {
    manualChange.current += 1;
    manualSelection.current = true;
    automaticSelection.current = null;
    const value = single ? nextIds[0] : nextIds;
    if (reportOrigin) onChange(value, { kind: 'manual' });
    else onChange(value);
  };
}

function SelectedGroupsSummary({
  ids,
  single,
  open,
  groupFor,
  loading,
  onRemove,
  onClear,
  onOpen,
  triggerRef,
  triggerId,
  triggerTextId,
  triggerLabelledBy,
  describedBy,
  invalid,
  registerRemoveButton,
}: Readonly<{
  ids: string[];
  single: boolean;
  open: boolean;
  groupFor: (id: string) => DirectoryGroup | undefined;
  loading: boolean;
  onRemove: (id: string) => void;
  onClear: () => void;
  onOpen: () => void;
  triggerRef: RefObject<HTMLButtonElement | null>;
  triggerId: string;
  triggerTextId: string;
  triggerLabelledBy: string | undefined;
  describedBy: string | undefined;
  invalid: boolean | 'true' | 'false' | 'grammar' | 'spelling' | undefined;
  registerRemoveButton: (id: string) => (element: HTMLButtonElement | null) => void;
}>) {
  const t = useText();
  return (
    <div className="space-y-2">
      <div className="flex flex-col gap-1.5">
        {ids.map((gid) => (
          <SelectedGroup
            key={gid}
            id={gid}
            group={groupFor(gid)}
            loading={loading}
            buttonRef={registerRemoveButton(gid)}
            onRemove={onRemove}
          />
        ))}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          ref={triggerRef}
          id={triggerId}
          type="button"
          variant="outline"
          size="sm"
          className="h-8 text-xs gap-1.5"
          aria-labelledby={triggerLabelledBy}
          aria-describedby={describedBy}
          aria-invalid={invalid}
          aria-haspopup="dialog"
          aria-expanded={open}
          onClick={onOpen}
        >
          <Plus className="size-3.5" aria-hidden="true" />
          <span id={triggerTextId}>{t(single ? 'pickerGroupChange' : 'pickerGroupAdd')}</span>
        </Button>
        {ids.length > 1 ? (
          <Button type="button" variant="ghost" size="sm" className="h-8 text-xs" onClick={onClear}>
            {t('pickerClearSelection')}
          </Button>
        ) : null}
      </div>
    </div>
  );
}

function EmptyGroupTrigger({
  single,
  disabled,
  open,
  onOpen,
  triggerRef,
  triggerId,
  triggerTextId,
  triggerLabelledBy,
  describedBy,
  invalid,
}: Readonly<{
  single: boolean;
  disabled: boolean;
  open: boolean;
  onOpen: () => void;
  triggerRef: RefObject<HTMLButtonElement | null>;
  triggerId: string;
  triggerTextId: string;
  triggerLabelledBy: string | undefined;
  describedBy: string | undefined;
  invalid: boolean | 'true' | 'false' | 'grammar' | 'spelling' | undefined;
}>) {
  const t = useText();
  return (
    <Button
      ref={triggerRef}
      id={triggerId}
      disabled={disabled}
      type="button"
      variant="outline"
      className="h-10 w-full justify-between px-3 text-left font-normal text-muted-foreground hover:text-foreground"
      aria-labelledby={triggerLabelledBy}
      aria-describedby={describedBy}
      aria-invalid={invalid}
      aria-haspopup="dialog"
      aria-expanded={open}
      onClick={onOpen}
    >
      <span className="flex min-w-0 items-center gap-2">
        <Users className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span id={triggerTextId} className="truncate">
          {t(single ? 'pickerGroupPlaceholderSingle' : 'pickerGroupPlaceholderMultiple')}
        </span>
      </span>
      <Search className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
    </Button>
  );
}

function GroupPickerRow({
  group,
  selected,
  onToggle,
}: Readonly<{
  group: DirectoryGroup;
  selected: boolean;
  onToggle: (id: string) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const info = cleanGroupDisplay(group.locator_dn ?? group.external_id, group.display_name);
  const detail = info.detail
    ?.split(',')
    .flatMap((part) => {
      const [key, value] = part.trim().split('=');
      return key?.toLowerCase() === 'ou' && value ? [value] : [];
    })
    .reverse()
    .join(' / ');
  return (
    <button
      type="button"
      aria-pressed={selected}
      className={cn(
        'w-full flex items-center justify-between gap-3 p-2.5 rounded-md text-left transition-colors hover:bg-accent/60',
        selected && 'bg-primary/10 border border-primary/20',
      )}
      onClick={() => {
        onToggle(group.id);
      }}
    >
      <div className="flex min-w-0 items-center gap-2.5">
        <span
          className={cn(
            'flex size-7 shrink-0 items-center justify-center rounded',
            selected ? 'bg-primary text-primary-foreground' : 'bg-muted text-muted-foreground',
          )}
        >
          {selected ? (
            <Check className="size-3.5" aria-hidden="true" />
          ) : (
            <Users className="size-3.5" aria-hidden="true" />
          )}
        </span>
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className={cn(
                'text-xs font-semibold [overflow-wrap:anywhere]',
                info.name ? 'text-foreground' : 'text-muted-foreground',
              )}
            >
              {info.name ?? GROUP_STATE[language].unavailable}
            </span>
            {group.source_name ? (
              <span className="text-xs text-muted-foreground wrap-anywhere">
                {group.source_name}
              </span>
            ) : null}
            <span className="text-xs text-muted-foreground">
              {t('pickerGroupMembersCount', { count: group.members_count })}
            </span>
          </div>
          {detail ? (
            <p className="mt-0.5 text-xs text-muted-foreground [overflow-wrap:anywhere]">
              {detail}
            </p>
          ) : null}
        </div>
      </div>
      {selected ? (
        <span className="text-xs font-medium text-primary shrink-0">
          {t('pickerGroupSelected')}
        </span>
      ) : null}
    </button>
  );
}

function GroupPickerList({
  groups,
  selectedIds,
  onToggle,
  sources,
  targetSource,
  feedback,
}: Readonly<{
  groups: DirectoryGroup[];
  selectedIds: string[];
  onToggle: (id: string) => void;
  sources: {
    data: GroupSourceOption[] | undefined;
    isError: boolean;
    isPending: boolean;
    refetch: () => Promise<unknown>;
  };
  targetSource: string | undefined;
  feedback: PickerListState;
}>) {
  const t = useText();
  return (
    <div className="flex-1 overflow-y-auto p-2 divide-y divide-border/50 max-h-96">
      {groups.map((group) => (
        <GroupPickerRow
          key={group.id}
          group={group}
          selected={selectedIds.includes(group.id)}
          onToggle={onToggle}
        />
      ))}
      {sources.isError && !targetSource ? (
        <div role="alert" className="p-4 text-xs">
          <p>{t('pickerSourcesFailed')}</p>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              void sources.refetch();
            }}
          >
            {t('retry')}
          </Button>
        </div>
      ) : null}
      {!sources.isError && !targetSource && !sources.isPending ? (
        <p className="p-4 text-xs">
          {sources.data?.length ? t('pickerGroupSourcePrompt') : t('pickerSourcesEmpty')}
        </p>
      ) : null}
      {targetSource || (!sources.isError && sources.isPending) ? (
        <PickerFeedback
          list={feedback}
          empty={t('pickerGroupsEmpty')}
          error={t('pickerGroupsFailed')}
        />
      ) : null}
    </div>
  );
}

function GroupPickerDialog({
  open,
  onOpenChange,
  single,
  selectedIds,
  groups,
  onToggle,
  sources,
  sourceId,
  managed,
  onSourceId,
  targetSource,
  query,
  onQuery,
  feedback,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  single: boolean;
  selectedIds: string[];
  groups: DirectoryGroup[];
  onToggle: (id: string) => void;
  sources: {
    data: GroupSourceOption[] | undefined;
    isError: boolean;
    isPending: boolean;
    refetch: () => Promise<unknown>;
  };
  sourceId: string;
  managed: boolean;
  onSourceId: (id: string) => void;
  targetSource: string | undefined;
  query: string;
  onQuery: (query: string) => void;
  feedback: PickerListState;
}>) {
  const t = useText();
  const searchInputRef = useRef<HTMLInputElement>(null);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] max-w-lg p-0 overflow-hidden flex flex-col">
        <DialogHeader className="p-4 pb-2 border-b border-border [&>h2]:pr-8">
          <DialogTitle className="text-base font-semibold">
            {t(single ? 'pickerGroupDialogTitleSingle' : 'pickerGroupDialogTitleMultiple')}
          </DialogTitle>
          <DialogDescription className="sr-only">
            {t(single ? 'pickerGroupDialogHintSingle' : 'pickerGroupDialogHintMultiple')}
          </DialogDescription>
          {managed ? (
            <p className="text-sm break-all">{targetSource}</p>
          ) : (
            <Select value={sourceId} onValueChange={onSourceId}>
              <SelectTrigger aria-label={t('pickerGroupSourceLabel')}>
                <SelectValue placeholder={t('pickerGroupSourcePlaceholder')} />
              </SelectTrigger>
              <SelectContent>
                {sources.data?.map((source) => (
                  <SelectItem key={source.id} value={source.id}>
                    {source.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          )}
          <div className="relative mt-2">
            <Search
              className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              ref={searchInputRef}
              value={query}
              onChange={(event) => {
                onQuery(event.target.value);
              }}
              aria-label={t('pickerGroupsSearchLabel')}
              placeholder={t('pickerGroupsSearchPlaceholder')}
              className="h-9 pl-8 pr-8"
              autoFocus
            />
            {query ? (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                aria-label={t('pickerClearSearch')}
                className="absolute right-1 top-1/2 size-7 -translate-y-1/2 p-0 text-muted-foreground hover:text-foreground"
                onClick={() => {
                  onQuery('');
                  searchInputRef.current?.focus();
                }}
              >
                <X className="size-3.5" aria-hidden="true" />
              </Button>
            ) : null}
          </div>
        </DialogHeader>

        <GroupPickerList
          groups={groups}
          selectedIds={selectedIds}
          onToggle={onToggle}
          sources={sources}
          targetSource={targetSource}
          feedback={feedback}
        />

        <div className="p-3 border-t border-border flex justify-between items-center bg-muted/20">
          <span className="text-xs text-muted-foreground">
            {t('pickerGroupsSelectedCount', { count: selectedIds.length })}
          </span>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              onOpenChange(false);
            }}
          >
            {t('pickerDone')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

export function GroupPickerField({
  name,
  managedSourceId,
  value,
  role,
  roleGroups,
  single = false,
  label,
  help,
  attributes,
  onChange,
  required,
  origin,
  reportOrigin = false,
}: Readonly<{
  name: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown, origin?: GroupSelectionOrigin) => void;
  accountSource?: string | undefined;
  managedSourceId?: string | undefined;
  role?: string | undefined;
  roleGroups?: Record<string, unknown> | undefined;
  single?: boolean | undefined;
  required: boolean;
  origin?: GroupSelectionOrigin | undefined;
  reportOrigin?: boolean | undefined;
}>) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const labelId = useId();
  const triggerId = useId();
  const triggerTextId = useId();

  const selectedGroupIds = useMemo(() => selectionIds(value), [value]);
  const { triggerRef, registerRemoveButton, scheduleRemoveFocus, scheduleClearFocus } =
    usePickerClearFocus(selectedGroupIds);

  const sourcesQuery = useQuery({
    queryKey: ['sources-for-group-picker'],
    queryFn: api.listGroupSources,
  });

  const [chosenSourceId, setSourceId] = useState('');
  const managed = managedSourceId !== undefined;
  const sourceId = managedSourceId ?? chosenSourceId;
  const targetSource = sourcesQuery.data?.find((source) => source.id === sourceId)?.name;

  const groupsQuery = usePickerList<DirectoryGroup>(
    query,
    [managed ? 'managed-source-groups' : 'source-groups-picker', targetSource ?? '', sourceId],
    (params) =>
      targetSource
        ? api.listSourceGroups(targetSource, managed ? { ...params, managed_only: true } : params)
        : Promise.reject(new Error('no source')),
    Boolean(targetSource),
  );
  const groups = managed
    ? groupsQuery.items.filter(
        (group) => group.source_id === sourceId && group.management_available,
      )
    : groupsQuery.items;
  const [selectedGroups, setSelectedGroups] = useState<Record<string, DirectoryGroup>>({});
  const updateSelection = useRoleGroupSelection({
    role,
    roleGroups,
    targetSource,
    single,
    reportOrigin,
    selectedGroupIds,
    onChange,
    setSelectedGroups,
    origin,
  });
  const searchGroups = (next: string) => {
    setSelectedGroups((previous) => ({
      ...previous,
      ...Object.fromEntries(
        groups.filter((item) => selectedGroupIds.includes(item.id)).map((item) => [item.id, item]),
      ),
    }));
    setQuery(next);
  };

  const openPicker = () => {
    setOpen(true);
  };

  const toggleGroup = (groupId: string) => {
    if (selectedGroupIds.includes(groupId)) {
      updateSelection(selectedGroupIds.filter((id) => id !== groupId));
      return;
    }
    const group = groups.find((item) => item.id === groupId);
    if (group) setSelectedGroups((previous) => ({ ...previous, [groupId]: group }));
    // Single mode replaces the previous choice; multi mode appends to it.
    updateSelection(single ? [groupId] : [...selectedGroupIds, groupId]);
  };

  const triggerLabelledBy = label ? `${labelId} ${triggerTextId}` : undefined;
  const selectedGroupPending =
    Boolean(sourceId) &&
    (sourcesQuery.isPending ||
      (Boolean(targetSource) && (groupsQuery.isPending || groupsQuery.isFetching)));

  return (
    <div
      role="group"
      aria-labelledby={label ? labelId : undefined}
      className="space-y-1.5 sm:col-span-2"
    >
      {label ? (
        <label id={labelId} htmlFor={triggerId} className="block">
          {label}
        </label>
      ) : null}
      <input
        type="hidden"
        name={name}
        value={selectedGroupIds.join(',')}
        required={required && selectedGroupIds.length === 0}
        {...attributes}
      />

      {selectedGroupIds.length > 0 ? (
        <SelectedGroupsSummary
          ids={selectedGroupIds}
          single={single}
          open={open}
          groupFor={(id) => selectedGroups[id] ?? groups.find((item) => item.id === id)}
          loading={selectedGroupPending}
          onRemove={(id) => {
            const nextIds = selectedGroupIds.filter((selected) => selected !== id);
            scheduleRemoveFocus(id, nextIds);
            updateSelection(nextIds);
          }}
          onClear={() => {
            scheduleClearFocus();
            updateSelection([]);
          }}
          onOpen={openPicker}
          triggerRef={triggerRef}
          triggerId={triggerId}
          triggerTextId={triggerTextId}
          triggerLabelledBy={triggerLabelledBy}
          describedBy={attributes['aria-describedby']}
          invalid={attributes['aria-invalid']}
          registerRemoveButton={registerRemoveButton}
        />
      ) : (
        <EmptyGroupTrigger
          single={single}
          disabled={managed && !sourceId}
          open={open}
          onOpen={openPicker}
          triggerRef={triggerRef}
          triggerId={triggerId}
          triggerTextId={triggerTextId}
          triggerLabelledBy={triggerLabelledBy}
          describedBy={attributes['aria-describedby']}
          invalid={attributes['aria-invalid']}
        />
      )}
      {help}

      <GroupPickerDialog
        open={open}
        onOpenChange={setOpen}
        single={single}
        selectedIds={selectedGroupIds}
        groups={groups}
        onToggle={toggleGroup}
        sources={sourcesQuery}
        sourceId={sourceId}
        managed={managed}
        onSourceId={setSourceId}
        targetSource={targetSource}
        query={query}
        onQuery={searchGroups}
        feedback={groupsQuery}
      />
    </div>
  );
}

export function DateTimePickerField({
  name,
  value,
  label,
  help,
  attributes,
  onChange,
  required,
}: Readonly<{
  name: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  required: boolean;
}>) {
  const isoValue = typeof value === 'string' && value ? value : '';

  const toLocalDateTime = (iso: string) => {
    if (!iso) return '';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    const pad = (n: number) => String(n).padStart(2, '0');
    return `${String(d.getFullYear())}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  };

  const applyPresetDays = (days: number) => {
    const d = new Date();
    d.setDate(d.getDate() + days);
    d.setHours(18, 0, 0, 0); // 18:00
    onChange(d.toISOString());
  };

  const t = useText();

  const optionalTerm = name === 'expires_at' && !required;
  const controls = (
    <div className="min-w-0 space-y-1.5">
      <div className="flex flex-wrap items-center gap-1.5 pb-1">
        {!required && (
          <Button
            type="button"
            variant={!isoValue ? 'default' : 'outline'}
            size="sm"
            onClick={() => {
              onChange(undefined);
            }}
          >
            {t('grantIndefiniteOption')}
          </Button>
        )}
        {[1, 7, 30, 90, 365].map((days) => (
          <Button
            key={days}
            type="button"
            variant="outline"
            size="sm"
            onClick={() => {
              applyPresetDays(days);
            }}
          >
            +{formatDays(days)}
          </Button>
        ))}
      </div>
      <div className="min-w-0">
        <Input
          type="datetime-local"
          value={toLocalDateTime(isoValue)}
          onChange={(e) => {
            const raw = e.target.value;
            if (!raw) {
              onChange(undefined);
            } else {
              const d = new Date(raw);
              onChange(Number.isNaN(d.getTime()) ? undefined : d.toISOString());
            }
          }}
          className="h-9 text-xs"
          required={required}
          {...attributes}
        />
      </div>
      <p className="text-xs text-muted-foreground">
        {t('accessTimezone', { zone: Intl.DateTimeFormat().resolvedOptions().timeZone })}
      </p>
      {help}
    </div>
  );
  if (!optionalTerm)
    return (
      <div className="min-w-0 space-y-1.5">
        {label}
        {controls}
      </div>
    );
  return (
    <details className="min-w-0 space-y-2 sm:col-span-2" open={Boolean(isoValue)}>
      <summary className="cursor-pointer rounded-sm py-2 text-sm focus-visible:outline-ring">
        {t('accessDuration')} · {isoValue ? formatDateTime(isoValue) : t('grantIndefiniteOption')}
      </summary>
      {controls}
    </details>
  );
}

export function SourcePickerField({
  value,
  sourceKind,
  managed = false,
  label,
  help,
  attributes,
  onChange,
}: Readonly<{
  name: string;
  value: unknown;
  /** Plugin kind (or `namespace.*`) the process schema allows, if declared. */
  sourceKind?: string | undefined;
  managed?: boolean;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  required: boolean;
}>) {
  const sourcesQuery = useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
  });

  const t = useText();
  const sources: Source[] = sourcesQuery.data ?? [];
  const selected = typeof value === 'string' ? value : '';
  const allowed = sources.filter(
    (source) =>
      (!sourceKind || sourceKindMatches(sourceKind, source.kind)) &&
      (!managed ||
        (source.config.allow_writes === true &&
          source.config.sync_memberships === true &&
          Array.isArray(source.config.managed_group_ids) &&
          source.config.managed_group_ids.length > 0)),
  );
  const selectedSource = sources.find((source) => source.id === selected);
  const mismatch = Boolean(selected) && !allowed.some((source) => source.id === selected);
  const onlyAllowed = allowed.length === 1 ? allowed[0]?.id : undefined;
  useEffect(() => {
    if (!selected && onlyAllowed) onChange(onlyAllowed);
  }, [selected, onlyAllowed, onChange]);

  if (sourceKind && !sourcesQuery.isPending && allowed.length === 0 && !selected) {
    return (
      <div className="space-y-1">
        {label}
        <div className="rounded-md border border-dashed border-border bg-muted/20 p-3 text-xs text-muted-foreground">
          <p className="font-medium text-foreground">
            {managed
              ? t('managedGroupSourceMissing')
              : t('sourceKindEmptyTitle', { kind: sourceKind })}
          </p>
          <p className="mt-1">{t('sourceKindEmptyHint')}</p>
          <Button asChild variant="outline" size="sm" className="mt-2 h-7 text-xs">
            <a href="/sources">{t('sourceKindGoToSources')}</a>
          </Button>
        </div>
        {help}
      </div>
    );
  }

  return (
    <div className="space-y-1">
      {label}
      <Select
        value={selected}
        onValueChange={(val) => {
          onChange(val || undefined);
        }}
      >
        <SelectTrigger
          className={cn('h-9 text-xs', mismatch && 'border-danger/50')}
          {...attributes}
        >
          <SelectValue placeholder="Выберите источник…" />
        </SelectTrigger>
        <SelectContent>
          {allowed.map((s) => (
            <SelectItem key={s.id} value={s.id} className="text-xs">
              <span className="font-semibold text-foreground">{s.name}</span>{' '}
              <span className="text-muted-foreground">({s.kind})</span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {mismatch ? (
        <div className="flex flex-wrap items-center gap-2 rounded border border-danger/30 bg-danger/5 px-2 py-1.5 text-xs text-danger">
          <span>
            {managed
              ? t('managedGroupSourceMissing')
              : selectedSource
                ? t('sourceKindMismatch', {
                    name: selectedSource.name,
                    expected: sourceKind ?? '',
                    actual: selectedSource.kind,
                  })
                : t('sourceKindMissing', { name: selected, expected: sourceKind ?? '' })}
          </span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 px-1.5 text-xs text-danger hover:text-danger"
            onClick={() => {
              onChange(undefined);
            }}
          >
            {t('sourceKindReset')}
          </Button>
        </div>
      ) : null}
      {help}
    </div>
  );
}

export function GrantPickerField({
  value,
  personId,
  label,
  help,
  attributes,
  onChange,
}: Readonly<{
  name: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  personId: string | undefined;
  required: boolean;
}>) {
  const selectedGrantId = typeof value === 'string' && value ? value : undefined;
  const fieldRef = useRef<HTMLDivElement>(null);
  const labelId = useId();
  const feedbackId = useId();
  const t = useText();

  const grantsQuery = useQuery({
    queryKey: ['person-grants-for-picker', personId],
    queryFn: () => (personId ? api.listGrants(personId) : Promise.reject(new Error('no person'))),
    enabled: Boolean(personId),
    retry: false,
  });

  const grants: AccessGrant[] = grantsQuery.data ?? [];
  const describedBy =
    [attributes['aria-describedby'], personId ? feedbackId : undefined].filter(Boolean).join(' ') ||
    undefined;

  return (
    <div
      ref={fieldRef}
      role="group"
      tabIndex={-1}
      aria-labelledby={labelId}
      aria-describedby={describedBy}
      className="space-y-1 sm:col-span-2 focus-visible:outline-2 focus-visible:outline-ring focus-visible:outline-offset-2"
    >
      <div id={labelId}>{label}</div>
      {!personId ? <p className="text-sm text-muted-foreground">{t('pickerPersonFirst')}</p> : null}
      {personId ? (
        <div id={feedbackId}>
          <div role="status" aria-atomic="true">
            {grants.length === 0 && (grantsQuery.isFetching || !grantsQuery.isError) ? (
              <div className="flex h-10 w-full items-center rounded-md border border-border bg-muted/20 px-3 text-xs text-muted-foreground">
                {grantsQuery.isFetching || grantsQuery.isPending
                  ? 'Загрузка назначений доступа…'
                  : 'У сотрудника нет активных назначений доступа'}
              </div>
            ) : null}
            {grants.length > 0 && grantsQuery.isFetching ? (
              <p className="text-xs text-muted-foreground">Обновление назначений доступа…</p>
            ) : null}
            {grants.length > 0 && grantsQuery.isSuccess && !grantsQuery.isFetching ? (
              <span className="sr-only">Назначения доступа загружены</span>
            ) : null}
          </div>
          {grantsQuery.isError && !grantsQuery.isFetching ? (
            <div className="space-y-2 text-xs text-foreground">
              <p role="alert">Не удалось загрузить назначения доступа. Попробуйте ещё раз.</p>
              <Button
                type="button"
                variant="outline"
                className="max-sm:min-h-11"
                onClick={() => {
                  // Keep focus on a stable target when retry replaces its button.
                  fieldRef.current?.focus();
                  void grantsQuery.refetch({ cancelRefetch: false });
                }}
              >
                {t('retry')}
              </Button>
            </div>
          ) : null}
        </div>
      ) : null}
      {personId && grants.length > 0 ? (
        <Select
          value={selectedGrantId ?? ''}
          onValueChange={(val) => {
            onChange(val || undefined);
          }}
        >
          <SelectTrigger className="h-10 text-xs" {...attributes} aria-describedby={describedBy}>
            <SelectValue placeholder="Выберите назначение доступа…" />
          </SelectTrigger>
          <SelectContent>
            {grants.map((g) => (
              <SelectItem key={g.id} value={g.id} className="text-xs">
                <span className="font-semibold text-foreground">{g.group_id}</span>{' '}
                <span className="text-muted-foreground">(до {formatDate(g.expires_at)})</span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      ) : null}
      {help}
    </div>
  );
}
