import { useMemo, useState, type DragEvent, type ReactNode } from 'react';
import { Search, X } from 'lucide-react';
import type { ActionDefinition } from '@/api';
import { DialogContent, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { PaneHeader } from '@/components/urm/primitives';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { nodeTypeLabel, sourceTypeLabel } from '@/lib/vocabulary';
import { cn } from '@/lib/utils';
import { BlockTypeIcon } from './block-types';
import type { ProcessNodeType } from './model/types';

/**
 * Палитра блоков — левая панель конструктора. Структурные блоки добавляются
 * напрямую; действия приходят из каталога `/api/actions` и сгруппированы по
 * провайдеру. `approval` отсутствует: его создание в редакторе не поддержано.
 *
 * Каждый элемент тянется (HTML5 drag, тип `application/x-urm-block`) и
 * добавляется с клавиатуры или кликом — это путь без перетаскивания.
 */

const STRUCTURAL_KINDS = ['condition', 'set', 'wait', 'form', 'subflow'] as const;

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

function actionLabel(action: PaletteAction): string {
  const description = action.description?.trim() ?? '';
  return description.length > 0 ? description : action.name;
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
  // Catalog descriptions explain the action; its canonical ID remains visible
  // and searchable, without becoming a second name on the graph node.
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
      <span className="flex min-w-0 flex-col gap-1 break-words">
        <span>{label}</span>
        {action && action !== label ? (
          <span className="font-mono text-[11px] text-muted-foreground">{action}</span>
        ) : null}
      </span>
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
        description.toLowerCase().includes(query)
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
  }, [catalog.options, query]);

  const add = (kind: ProcessNodeType, action?: string) => {
    if (readOnly) return;
    onAdd(action === undefined ? { kind, after } : { kind, action, after });
  };

  let catalogPanel: ReactNode;
  if (catalog.error) {
    catalogPanel = (
      <p role="alert" className="px-1 text-[11px] text-danger">
        {t('paletteCatalogUnavailable')}
      </p>
    );
  } else if (catalog.pending || catalog.options === undefined) {
    catalogPanel = (
      <output className="block px-1 text-[11px] text-muted-foreground">
        {t('paletteCatalogLoading')}
      </output>
    );
  } else if (actionGroups.length === 0) {
    catalogPanel = (
      <p className="px-1 text-[11px] text-muted-foreground">
        {query.length > 0 ? t('paletteSearchEmpty') : t('paletteEmpty')}
      </p>
    );
  } else {
    catalogPanel = actionGroups.map(([provider, actions]) => (
      <div key={provider} className="space-y-0.5">
        <p className="px-1 text-[11px] font-medium text-muted-foreground">
          {sourceTypeLabel(provider, language)}
        </p>
        {actions.map((action) => (
          <BlockButton
            key={`${action.package}:${action.name}`}
            kind="action"
            action={action.name}
            label={actionLabel(action)}
            description={action.package}
            disabled={readOnly}
            onActivate={() => {
              add('action', action.name);
            }}
          />
        ))}
      </div>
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
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto">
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
        <p id={DIALOG_DESCRIPTION_ID} className="text-[11px] text-muted-foreground">
          {t('paletteDialogHint')}
        </p>
        {body}
      </DialogContent>
    );
  }

  return (
    <aside
      aria-label={t('paletteBlocksTitle')}
      className={cn('flex w-56 shrink-0 flex-col border-r border-border bg-card', className)}
    >
      <PaneHeader title={t('paletteBlocksTitle')} actions={headerAction} />
      <div className="flex min-h-0 flex-1 flex-col p-3">{body}</div>
    </aside>
  );
}
