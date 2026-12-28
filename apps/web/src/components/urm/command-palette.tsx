import { Input } from '@/components/ui/input';
import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { useNavigate } from '@tanstack/react-router';
import { useQuery } from '@tanstack/react-query';
import { useSession } from '@/hooks/use-session';
import { api } from '@/api';
import { Dialog, DialogContent, DialogTitle } from '@/components/ui/dialog';
import { Mono } from './primitives';
import { cn } from '@/lib/utils';
import { canOpenSection, navigation } from '@/navigation';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';

interface PaletteItem {
  key: string;
  label: string;
  hint?: string | undefined;
  hintTone?: 'muted' | 'warn';
  run: () => unknown;
}

function PaletteRow({
  item,
  index,
  active,
  onPick,
  onFocusRow,
  onMove,
}: Readonly<{
  item: PaletteItem;
  index: number;
  active: boolean;
  onPick: () => void;
  onFocusRow: () => void;
  onMove: (event: KeyboardEvent<HTMLButtonElement>) => void;
}>) {
  // Строка — обычная кнопка: стрелки переводят настоящий фокус, Enter и пробел
  // срабатывают штатно, читалка объявляет строку в фокусе.
  return (
    <button
      type="button"
      data-palette-index={index}
      onClick={onPick}
      onFocus={onFocusRow}
      onMouseMove={onFocusRow}
      onKeyDown={onMove}
      className={cn(
        'flex w-full items-center gap-2 rounded-md px-3 py-2 text-left text-sm text-foreground transition-colors',
        active ? 'bg-accent text-accent-foreground' : 'hover:bg-muted',
      )}
    >
      <span className="truncate">{item.label}</span>
      {item.hint ? (
        <Mono
          className={cn(
            'ml-auto shrink-0 text-xs',
            item.hintTone === 'warn' ? 'text-warn' : 'text-muted-foreground',
          )}
        >
          {item.hint}
        </Mono>
      ) : null}
    </button>
  );
}

export function CommandPalette({
  open,
  onOpenChange,
  children,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  children: ReactNode;
}>) {
  const [term, setTerm] = useState('');
  const [debounced, setDebounced] = useState('');
  const [cursor, setCursor] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const navigating = useRef(false);
  const navigate = useNavigate();
  const { can } = useSession();
  const { language } = useLanguage();
  const t = useText();

  useEffect(() => {
    const timer = setTimeout(() => {
      setDebounced(term.trim());
    }, 220);
    return () => {
      clearTimeout(timer);
    };
  }, [term]);

  const changeOpen = (next: boolean) => {
    if (!next) {
      setTerm('');
      setCursor(0);
    }
    onOpenChange(next);
  };

  const peopleQuery = useQuery({
    queryKey: ['palette', 'people', debounced],
    queryFn: () => api.listPeople({ q: debounced, limit: 6 }),
    enabled: open && debounced.length >= 2 && can('people.read'),
  });

  const search = term.trim().toLowerCase();
  const currentPeople =
    debounced === term.trim() && can('people.read') ? peopleQuery.data?.items : undefined;
  const people: PaletteItem[] = (currentPeople ?? []).map((person) => ({
    key: `person:${person.id}`,
    label: person.display_name,
    hint: person.retired_at ? t('retired') : undefined,
    hintTone: 'warn',
    run: () => navigate({ to: '/people/$id', params: { id: person.id } }),
  }));

  const sections: PaletteItem[] = useMemo(
    () =>
      navigation
        .filter((s) => canOpenSection(s, can) && s.label[language].toLowerCase().includes(search))
        .map((s) => ({
          key: `section:${s.to}`,
          label: s.label[language],
          hint: s.to,
          hintTone: 'muted',
          run: () => navigate({ to: s.to }),
        })),
    [search, can, language, navigate],
  );

  const items = [...people, ...sections];
  const active = Math.min(cursor, Math.max(items.length - 1, 0));

  const pick = (item: PaletteItem | undefined) => {
    if (!item) return;
    navigating.current = true;
    void item.run();
    changeOpen(false);
  };

  const focusRow = (index: number) => {
    list.current
      ?.querySelector<HTMLButtonElement>(`[data-palette-index="${String(index)}"]`)
      ?.focus();
  };

  const onInputKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'ArrowDown' && items.length) {
      event.preventDefault();
      focusRow(active);
    } else if (event.key === 'Enter') {
      // Набрал и нажал Enter — переход к подсвеченной строке без лишних клавиш.
      event.preventDefault();
      pick(items[active]);
    }
  };

  const onRowKeyDown = (index: number) => (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      focusRow((index + 1) % items.length);
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      if (index === 0) input.current?.focus();
      else focusRow(index - 1);
    }
  };

  const renderRows = (group: PaletteItem[], offset: number) =>
    group.map((item, position) => {
      const index = offset + position;
      return (
        <PaletteRow
          key={item.key}
          item={item}
          index={index}
          active={index === active}
          onPick={() => {
            pick(item);
          }}
          onFocusRow={() => {
            setCursor(index);
          }}
          onMove={onRowKeyDown(index)}
        />
      );
    });

  return (
    <Dialog open={open} onOpenChange={changeOpen}>
      {children}
      <DialogContent
        className="max-w-xl gap-0 border-border bg-popover p-0 text-foreground"
        onOpenAutoFocus={(event) => {
          navigating.current = false;
          event.preventDefault();
          input.current?.focus();
        }}
        onCloseAutoFocus={(event) => {
          if (navigating.current) event.preventDefault();
        }}
      >
        <DialogTitle className="sr-only">{t('paletteTitle')}</DialogTitle>
        <div className="p-3 pr-12">
          <Input
            ref={input}
            value={term}
            onChange={(e) => {
              setTerm(e.target.value);
              setCursor(0);
            }}
            onKeyDown={onInputKeyDown}
            placeholder={t('palettePlaceholder')}
            aria-label={t('palettePlaceholder')}
            className="w-full text-sm"
          />
        </div>
        <div
          ref={list}
          className="max-h-[60vh] overflow-y-auto border-t border-border p-2 scrollbar-thin"
        >
          {people.length ? (
            <>
              <p className="px-3 py-2 text-xs font-medium text-muted-foreground">
                {t('palettePeople')}
              </p>
              {renderRows(people, 0)}
            </>
          ) : null}
          {sections.length > 0 && (
            <p className="px-3 py-2 text-xs font-medium text-muted-foreground">
              {t('paletteSections')}
            </p>
          )}
          {renderRows(sections, people.length)}
          {!items.length && (
            <p role="status" className="px-3 py-2 text-sm text-muted-foreground">
              {t(
                can('people.read') &&
                  search.length >= 2 &&
                  (term.trim() !== debounced || peopleQuery.isFetching)
                  ? 'principalSearchPending'
                  : peopleQuery.isError && term.trim() === debounced
                    ? 'pickerPeopleFailed'
                    : 'paletteSearchEmpty',
              )}
            </p>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
