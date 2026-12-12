import { ChevronLeft, ChevronRight, Ellipsis } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';
import { formatNumber } from '@/lib/format';
import { pageButtons, PAGE_SIZES } from '@/lib/pagination';
import { Mono } from './primitives';

export function FilterSelect({
  label,
  value,
  onChange,
  options,
  className,
}: Readonly<{
  label: string;
  value: string;
  onChange: (value: string) => unknown;
  options: { value: string; label: string }[];
  className?: string;
}>) {
  return (
    <Select
      value={value}
      onValueChange={(next) => {
        void onChange(next);
      }}
    >
      <SelectTrigger aria-label={label} className={cn('w-full min-w-36 sm:w-auto', className)}>
        <SelectValue placeholder={label} />
      </SelectTrigger>
      <SelectContent>
        {options.map((option) => (
          <SelectItem key={option.value} value={option.value}>
            {option.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

export function ListTabs<T extends string>({
  value,
  onChange,
  items,
  ariaLabel,
  className,
}: Readonly<{
  value: T;
  onChange: (value: T) => unknown;
  items: { value: T; label: string; hint?: string }[];
  ariaLabel?: string | undefined;
  className?: string | undefined;
}>) {
  const t = useText();
  return (
    // Одна строка: на узком экране прокручивается, а не рвётся на осиротевшие чипы.
    <fieldset
      className={cn('mb-3 flex min-w-0 gap-1 overflow-x-auto pb-1 scrollbar-thin', className)}
      aria-label={ariaLabel ?? t('listMode')}
    >
      {items.map((item) => (
        <Button
          key={item.value}
          type="button"
          size="sm"
          className="shrink-0"
          variant={value === item.value ? 'secondary' : 'ghost'}
          aria-pressed={value === item.value}
          title={item.hint}
          onClick={() => {
            void onChange(item.value);
          }}
        >
          {item.label}
        </Button>
      ))}
    </fieldset>
  );
}

export function ListPagination({
  page,
  totalPages,
  total,
  pageSize,
  onPageSizeChange,
  pageSizes = PAGE_SIZES,
  disabled = false,
  onChange,
}: Readonly<{
  page: number;
  totalPages: number;
  total?: number | undefined;
  pageSize?: number | undefined;
  onPageSizeChange?: ((size: number) => void) | undefined;
  pageSizes?: readonly number[] | undefined;
  disabled?: boolean | undefined;
  onChange: (page: number) => unknown;
}>) {
  const t = useText();
  const buttons = pageButtons(page, totalPages);
  return (
    <nav
      data-slot="pagination"
      aria-label={t('listPages')}
      className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-t border-border py-2.5 text-sm text-muted-foreground"
    >
      <div className="flex min-w-0 flex-wrap items-center gap-3">
        {total !== undefined ? (
          <span className="tabular-nums text-foreground">
            {pageSize
              ? t('paginationRange', {
                  from: formatNumber(total === 0 ? 0 : (page - 1) * pageSize + 1),
                  to: formatNumber(Math.min(page * pageSize, total)),
                  total: formatNumber(total),
                })
              : t('paginationTotal', { count: formatNumber(total) })}
          </span>
        ) : (
          <Mono>
            {t('pageShort')} {page} {t('pageOf')} {totalPages}
          </Mono>
        )}
        {onPageSizeChange && pageSize ? (
          <label className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs">
            <span>{t('paginationPerPage')}</span>
            <Select
              value={String(pageSize)}
              disabled={disabled}
              onValueChange={(val) => {
                const size = Number(val);
                if (pageSizes.includes(size) && size !== pageSize) {
                  onPageSizeChange(size);
                }
              }}
            >
              <SelectTrigger aria-label={t('paginationPerPage')} className="h-8 w-20 text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {pageSizes.map((size) => (
                  <SelectItem key={size} value={String(size)}>
                    {size}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </label>
        ) : null}
      </div>

      <ul className="flex items-center gap-1">
        <li>
          <Button
            variant="outline"
            size="sm"
            aria-label={t('previous')}
            disabled={disabled || page <= 1 || totalPages === 0}
            onClick={() => {
              void onChange(page - 1);
            }}
            className="h-11 min-w-11 px-2.5 sm:h-8 sm:min-w-8"
          >
            <ChevronLeft className="size-4" aria-hidden="true" />
            <span className="hidden sm:inline">{t('previous')}</span>
          </Button>
        </li>
        {buttons.map((item, idx) => (
          <li
            key={typeof item === 'number' ? `page-${String(item)}` : `gap-${String(idx)}`}
            className={item === page ? undefined : 'hidden sm:block'}
          >
            {typeof item === 'number' ? (
              <Button
                variant={page === item ? 'default' : 'outline'}
                size="sm"
                className="size-11 p-0 tabular-nums text-xs sm:size-8"
                aria-label={t('paginationPageNumber', { page: item })}
                aria-current={page === item ? 'page' : undefined}
                disabled={disabled}
                onClick={() => {
                  void onChange(item);
                }}
              >
                {item}
              </Button>
            ) : (
              <span
                className="flex size-8 items-center justify-center text-muted-foreground"
                aria-hidden="true"
              >
                <Ellipsis className="size-4" />
              </span>
            )}
          </li>
        ))}
        <li>
          <Button
            variant="outline"
            size="sm"
            aria-label={t('next')}
            disabled={disabled || page >= totalPages || totalPages === 0}
            onClick={() => {
              void onChange(page + 1);
            }}
            className="h-11 min-w-11 px-2.5 sm:h-8 sm:min-w-8"
          >
            <span className="hidden sm:inline">{t('next')}</span>
            <ChevronRight className="size-4" aria-hidden="true" />
          </Button>
        </li>
      </ul>
    </nav>
  );
}
