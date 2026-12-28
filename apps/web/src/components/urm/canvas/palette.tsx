import { useMemo, useState, type DragEvent, type ReactNode } from 'react';
import { ChevronRight, Search, X } from 'lucide-react';
import type { ActionDefinition } from '@/api';
import { DialogContent, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PaneHeader } from '@/components/urm/primitives';
import { ServiceIcon } from '../service-icon';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { nodeTypeLabel, sourceTypeLabel } from '@/lib/vocabulary';
import { cn } from '@/lib/utils';
import { BlockTypeIcon } from './block-types';
import { CustomActionGuide } from './custom-action-guide';
import type { ProcessNodeType } from './model/types';

/**
 * Палитра блоков — левая панель конструктора. Структурные блоки добавляются
 * напрямую; действия приходят из каталога `/api/actions` и сгруппированы по
 * провайдеру.
 *
 * Каждый элемент тянется (HTML5 drag, тип `application/x-urm-block`) и
 * добавляется с клавиатуры или кликом — это путь без перетаскивания.
 */

const STRUCTURAL_KINDS = [
  'condition',
  'set',
  'wait',
  'form',
  'approval',
  'parallel',
  'join',
  'subflow',
] as const;

/** Тип HTML5-перетаскивания блока. */
export const BLOCK_DRAG_TYPE = 'application/x-urm-block';

type PaletteAction = ActionDefinition;

/** Состояние каталога действий, разрешённое оболочкой страницы. */
export interface PaletteCatalog {
  options: readonly PaletteAction[] | undefined;
  pending: boolean;
  error: boolean;
}

/** Запрос на добавление блока из палитры. */
export interface PaletteBlock {
  kind: ProcessNodeType;
  action?: string;
  /** Рядом с выбранным блоком; `null` — в конец процесса. */
  after: string | null;
}

export interface BlockPaletteProps {
  catalog: PaletteCatalog;
  /** Выбранный блок: клик/Enter ставит новый рядом с ним. */
  selectedId?: string | null | undefined;
  onAdd: (block: PaletteBlock) => void;
  /**
   * Режим осмотра: каталог листается и ищется, но добавление выключено.
   * Палитра не становится мёртвым `fieldset disabled` — иначе пропадает и
   * прокрутка, и поиск, по которым опубликованную версию как раз читают.
   */
  readOnly?: boolean | undefined;
  /**
   * `pane` — самостоятельная левая колонка; `dialog` — содержимое Radix
   * `Dialog` (родитель обязан дать управляемый `Dialog`-root, палитра рисует
   * только `DialogContent`).
   */
  variant?: 'pane' | 'dialog' | undefined;
  className?: string | undefined;
  /** Управляющий элемент в шапке панели (например, свернуть). */
  headerAction?: ReactNode | undefined;
}

const DIALOG_DESCRIPTION_ID = 'urm-block-palette';

function providerOf(action: PaletteAction): string {
  return action.provider_kinds[0] ?? action.package;
}

function groupLabel(provider: string, language: 'ru' | 'en'): string {
  if (provider === 'urm-access') return language === 'ru' ? 'Доступы' : 'Access';
  if (provider === 'urm-resource-operations') return language === 'ru' ? 'Ресурсы' : 'Resources';
  if (provider.startsWith('mounted.'))
    return provider.slice('mounted.'.length).replaceAll('_', ' ');
  return sourceTypeLabel(provider, language);
}

const ACTION_LABELS: Record<string, [string, string]> = {
  list_users: ['Список пользователей', 'List users'],
  list_groups: ['Список групп', 'List groups'],
  create_user: ['Создать пользователя', 'Create user'],
  resource_create_user: ['Создать пользователя', 'Create user'],
  check_user_create: ['Проверить создание пользователя', 'Check user creation'],
  update_profile: ['Обновить профиль', 'Update profile'],
  update_profile_observed: ['Обновить профиль с проверкой', 'Update and verify profile'],
  resource_update_profile: ['Обновить профиль', 'Update profile'],
  delete_object: ['Удалить объект', 'Delete object'],
  create_ou: ['Создать подразделение', 'Create organizational unit'],
  update_ou: ['Обновить подразделение', 'Update organizational unit'],
  rename_ou: ['Переименовать подразделение', 'Rename organizational unit'],
  create_group: ['Создать группу', 'Create group'],
  resource_create_group: ['Создать группу', 'Create group'],
  update_group: ['Обновить группу', 'Update group'],
  rename_group: ['Переименовать группу', 'Rename group'],
  rename_user_managed: ['Переименовать пользователя', 'Rename user'],
  disable_user_managed: ['Отключить пользователя', 'Disable user'],
  enable_user_managed: ['Включить пользователя', 'Enable user'],
  unlock_user_managed: ['Разблокировать пользователя', 'Unlock user'],
  reset_password_managed: ['Сбросить пароль', 'Reset password'],
  move_managed: ['Переместить объект', 'Move object'],
  find_user: ['Найти пользователя', 'Find user'],
  get_user: ['Получить пользователя', 'Get user'],
  set_user_enabled: ['Изменить статус пользователя', 'Set user status'],
  reset_password: ['Сбросить пароль', 'Reset password'],
  reset_otp: ['Сбросить OTP', 'Reset OTP'],
  logout_sessions: ['Завершить сеансы', 'End sessions'],
  unlock_user: ['Разблокировать пользователя', 'Unlock user'],
  join_group: ['Добавить в группу', 'Join group'],
  leave_group: ['Удалить из группы', 'Leave group'],
  grant_realm_role: ['Выдать роль', 'Grant realm role'],
  revoke_realm_role: ['Отозвать роль', 'Revoke realm role'],
  list_mailboxes: ['Список почтовых ящиков', 'List mailboxes'],
  get_mailbox: ['Получить почтовый ящик', 'Get mailbox'],
  create_mailbox: ['Создать почтовый ящик', 'Create mailbox'],
  set_password: ['Изменить пароль', 'Set password'],
  set_enabled: ['Изменить статус', 'Set status'],
  list_accounts: ['Список учётных записей', 'List accounts'],
  list_roles: ['Список ролей', 'List roles'],
  list_bindings: ['Список назначений', 'List bindings'],
  get_binding: ['Получить назначение', 'Get binding'],
  grant_role: ['Выдать роль', 'Grant role'],
  revoke_role: ['Отозвать роль', 'Revoke role'],
  list_group_members: ['Список участников группы', 'List group members'],
  get_group_membership: ['Получить членство в группе', 'Get group membership'],
  grant_group_membership: ['Добавить в группу', 'Grant group membership'],
  revoke_group_membership: ['Удалить из группы', 'Revoke group membership'],
  list_team_members: ['Список участников команды', 'List team members'],
  get_team_membership: ['Получить членство в команде', 'Get team membership'],
  grant_team_membership: ['Добавить в команду', 'Grant team membership'],
  revoke_team_membership: ['Удалить из команды', 'Revoke team membership'],
  list_members: ['Список участников', 'List members'],
  get_membership: ['Получить членство', 'Get membership'],
  grant_membership: ['Добавить участника', 'Grant membership'],
  revoke_membership: ['Удалить участника', 'Revoke membership'],
  grant: ['Выдать доступ', 'Grant access'],
  adopt: ['Настроить существующий доступ', 'Configure existing access'],
  renew: ['Продлить доступ', 'Renew access'],
  revoke: ['Отозвать доступ', 'Revoke access'],
  resolve_account: ['Найти учётную запись', 'Resolve account'],
  send_message: ['Отправить сообщение', 'Send message'],
  plan: ['Спланировать операцию', 'Plan operation'],
  execute: ['Выполнить операцию', 'Execute operation'],
};

function actionLabel(action: PaletteAction, language: string): string {
  if (action.package.startsWith('mounted.')) return action.name;
  const name = action.name.split('.').at(-1) ?? action.name;
  const label = ACTION_LABELS[name];
  if (label) return label[language === 'ru' ? 0 : 1];
  return action.description?.trim() || name.replaceAll('_', ' ');
}

function BlockButton({
  kind,
  action,
  label,
  description,
  disabled,
  disabledReason,
  onActivate,
}: Readonly<{
  kind: ProcessNodeType;
  action?: string | undefined;
  label: string;
  description?: string | undefined;
  disabled?: boolean | undefined;
  disabledReason?: string | undefined;
  onActivate: () => void;
}>) {
  const payload = action === undefined ? { kind } : { kind, action };
  const button = (
    <button
      type="button"
      draggable={disabled !== true}
      disabled={disabled}
      title={disabledReason}
      data-urm-block-kind={kind}
      className={cn(
        'flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left text-xs text-foreground transition-colors',
        'hover:bg-muted focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring',
        'disabled:cursor-not-allowed disabled:opacity-50',
      )}
      onDragStart={(event: DragEvent<HTMLButtonElement>) => {
        event.dataTransfer.setData(BLOCK_DRAG_TYPE, JSON.stringify(payload));
        event.dataTransfer.effectAllowed = 'copy';
      }}
      onClick={() => {
        onActivate();
      }}
    >
      <BlockTypeIcon type={kind} className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" />
      <span className="min-w-0 break-words">{label}</span>
    </button>
  );

  if (description === undefined || disabled === true) return button;
  return (
    <Tooltip>
      <TooltipTrigger asChild>{button}</TooltipTrigger>
      <TooltipContent>{description}</TooltipContent>
    </Tooltip>
  );
}

function PaletteBody({
  catalog,
  selectedId,
  readOnly = false,
  onAdd,
}: Readonly<Omit<BlockPaletteProps, 'variant' | 'className' | 'headerAction'>>) {
  const t = useText();
  const { language } = useLanguage();
  const [search, setSearch] = useState('');
  const query = search.trim().toLowerCase();
  const after =
    selectedId !== undefined && selectedId !== null && selectedId !== '' ? selectedId : null;

  const structural = useMemo(
    () =>
      STRUCTURAL_KINDS.filter(
        (kind) =>
          query.length === 0 ||
          kind.includes(query) ||
          nodeTypeLabel(kind, language).toLowerCase().includes(query),
      ),
    [query, language],
  );

  const actionGroups = useMemo(() => {
    const matches = (catalog.options ?? []).filter((action) => {
      if (query.length === 0) return true;
      const description = action.description ?? '';
      return (
        action.name.toLowerCase().includes(query) ||
        action.package.toLowerCase().includes(query) ||
        groupLabel(providerOf(action), language).toLowerCase().includes(query) ||
        description.toLowerCase().includes(query) ||
        actionLabel(action, language).toLowerCase().includes(query) ||
        action.provider_kinds.some((provider) => provider.toLowerCase().includes(query))
      );
    });
    const groups = new Map<string, PaletteAction[]>();
    for (const action of matches) {
      const provider = providerOf(action);
      const list = groups.get(provider);
      if (list === undefined) groups.set(provider, [action]);
      else list.push(action);
    }
    return [...groups.entries()];
  }, [catalog.options, query, language]);

  const add = (kind: ProcessNodeType, action?: string) => {
    if (readOnly) return;
    onAdd(action === undefined ? { kind, after } : { kind, action, after });
  };

  let catalogPanel: ReactNode;
  if (catalog.error) {
    catalogPanel = (
      <p role="alert" className="px-1 text-xs text-danger">
        {t('paletteCatalogUnavailable')}
      </p>
    );
  } else if (catalog.pending || catalog.options === undefined) {
    catalogPanel = (
      <output className="block px-1 text-xs text-muted-foreground">
        {t('paletteCatalogLoading')}
      </output>
    );
  } else if (actionGroups.length === 0) {
    catalogPanel = (
      <p className="px-1 text-xs text-muted-foreground">
        {query.length > 0 ? t('paletteSearchEmpty') : t('paletteEmpty')}
      </p>
    );
  } else {
    catalogPanel = actionGroups.map(([provider, actions]) => (
      <details key={`${provider}:${query}`} open={query.length > 0} className="group">
        <summary className="flex min-h-8 cursor-pointer list-none items-center gap-1 rounded px-1 py-1 text-xs font-medium text-muted-foreground hover:bg-muted focus-visible:outline-2 focus-visible:outline-ring max-sm:min-h-11">
          <ChevronRight className="size-3.5 shrink-0 group-open:rotate-90" aria-hidden="true" />
          <ServiceIcon kind={actions[0]!.package} className="size-3.5" />
          <span className="min-w-0 wrap-anywhere">{groupLabel(provider, language)}</span>
          <span className="ml-auto tabular-nums">{actions.length}</span>
        </summary>
        <div className="pl-3">
          {actions.map((action) => (
            <BlockButton
              key={`${action.package}:${action.name}`}
              kind="action"
              action={action.name}
              label={actionLabel(action, language)}
              description={action.description ?? action.name}
              disabled={readOnly}
              onActivate={() => {
                add('action', action.name);
              }}
            />
          ))}
        </div>
      </details>
    ));
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3">
      <div className="relative">
        <Search
          className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground"
          aria-hidden="true"
        />
        <Input
          className="h-8 pl-8 pr-8 text-xs"
          aria-label={t('paletteSearchAria')}
          placeholder={t('paletteSearchPlaceholder')}
          value={search}
          onChange={(event) => {
            setSearch(event.target.value);
          }}
        />
        {search.length > 0 ? (
          <button
            type="button"
            aria-label={t('paletteSearchClear')}
            className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground"
            onClick={() => {
              setSearch('');
            }}
          >
            <X className="size-3.5" aria-hidden="true" />
          </button>
        ) : null}
      </div>
      {!readOnly ? <CustomActionGuide onAddSet={() => add('set')} /> : null}
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain" tabIndex={0}>
        {structural.length > 0 ? (
          <section aria-label={t('paletteGroupStructure')} className="space-y-0.5">
            <h3 className="px-1 text-xs font-medium text-muted-foreground">
              {t('paletteGroupStructure')}
            </h3>
            {structural.map((kind) => (
              <BlockButton
                key={kind}
                kind={kind}
                label={nodeTypeLabel(kind, language)}
                disabled={readOnly}
                onActivate={() => {
                  add(kind);
                }}
              />
            ))}
          </section>
        ) : null}
        <section aria-label={t('paletteGroupActions')} className="space-y-1">
          <h3 className="px-1 text-xs font-medium text-muted-foreground">
            {t('paletteGroupActions')}
          </h3>
          {catalogPanel}
        </section>
      </div>
    </div>
  );
}

export function BlockPalette({
  catalog,
  selectedId,
  readOnly = false,
  onAdd,
  variant = 'pane',
  className,
  headerAction,
}: Readonly<BlockPaletteProps>) {
  const t = useText();
  const body = (
    <PaletteBody catalog={catalog} selectedId={selectedId} readOnly={readOnly} onAdd={onAdd} />
  );

  if (variant === 'dialog') {
    return (
      <DialogContent
        aria-describedby={DIALOG_DESCRIPTION_ID}
        className={cn('flex max-h-[80dvh] w-full max-w-md flex-col gap-3', className)}
      >
        <DialogTitle>{t('paletteBlocksTitle')}</DialogTitle>
        <p id={DIALOG_DESCRIPTION_ID} className="text-xs text-muted-foreground">
          {t('paletteDialogHint')}
        </p>
        {body}
      </DialogContent>
    );
  }

  return (
    <aside
      aria-label={t('paletteBlocksTitle')}
      className={cn(
        'flex h-full min-h-0 w-56 shrink-0 flex-col border-r border-border bg-card',
        className,
      )}
    >
      <PaneHeader title={t('paletteBlocksTitle')} actions={headerAction} />
      <div className="flex min-h-0 flex-1 flex-col p-3">{body}</div>
    </aside>
  );
}
