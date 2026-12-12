import type { ComponentProps, ReactNode } from 'react';
import { cn } from '@/lib/utils';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { ChevronRight } from 'lucide-react';

/**
 * Ряд действий объекта: переносится по ширине и держит один ритм между
 * секциями. Локальная замена ActionGroup из общего UI-пакета.
 */
export function ActionGroup({
  align = 'start',
  className,
  ...props
}: Readonly<ComponentProps<'div'> & { align?: 'start' | 'end' }>) {
  return (
    <div
      data-slot="action-group"
      data-align={align}
      className={cn(
        'flex min-w-0 flex-wrap items-center gap-2',
        align === 'end' && 'justify-end',
        className,
      )}
      {...props}
    />
  );
}

export type Tone = 'ok' | 'warn' | 'danger' | 'unknown' | 'brand' | 'neutral';

const TONE_CLASS: Record<Tone, string> = {
  ok: 'text-ok',
  warn: 'text-warn',
  danger: 'text-danger',
  unknown: 'text-unknown',
  brand: 'text-primary',
  neutral: 'text-muted-foreground',
};

const DOT_CLASS: Record<Tone, string> = {
  ok: 'bg-ok',
  warn: 'bg-warn',
  danger: 'bg-danger',
  unknown: 'bg-unknown',
  brand: 'bg-primary',
  neutral: 'bg-muted-foreground',
};

export function Pill({
  tone = 'neutral',
  children,
  dot = true,
  pulse = false,
  className,
  title,
}: Readonly<{
  tone?: Tone | undefined;
  children: ReactNode;
  dot?: boolean | undefined;
  pulse?: boolean | undefined;
  className?: string | undefined;
  title?: string | undefined;
}>) {
  return (
    <span
      title={title}
      className={cn(
        'inline-flex max-w-full items-center gap-1.5 text-xs font-medium',
        TONE_CLASS[tone],
        className,
      )}
    >
      {dot && (
        <span
          className={cn(
            'size-1.5 shrink-0 rounded-full',
            DOT_CLASS[tone],
            pulse && 'animate-pulse',
          )}
        />
      )}
      <span className="min-w-0 [overflow-wrap:anywhere]">{children}</span>
    </span>
  );
}

export function Panel({
  children,
  className,
  ariaLabel,
}: Readonly<{
  children: ReactNode;
  className?: string | undefined;
  ariaLabel?: string | undefined;
}>) {
  return (
    <section
      aria-label={ariaLabel}
      className={cn('min-w-0 rounded-lg border border-border bg-card p-4', className)}
    >
      {children}
    </section>
  );
}

/** Native disclosure keeps form drafts mounted while secondary settings are folded. */
export function Disclosure({
  title,
  children,
  className,
}: Readonly<{ title: ReactNode; children: ReactNode; className?: string }>) {
  return (
    <details className={cn('group/disclosure min-w-0 border-t border-border', className)}>
      <summary className="flex min-h-12 min-w-0 cursor-pointer list-none items-center gap-2 rounded-sm py-3 text-sm font-medium text-foreground [overflow-wrap:anywhere] focus-visible:outline-2 focus-visible:outline-ring [&::-webkit-details-marker]:hidden">
        <ChevronRight
          className="size-4 shrink-0 motion-safe:transition-transform group-open/disclosure:rotate-90"
          aria-hidden="true"
        />
        {title}
      </summary>
      <div className="min-w-0 pb-4">{children}</div>
    </details>
  );
}

export function PanelHeader({
  title,
  titleId,
  subtitle,
  actions,
  className,
}: Readonly<{
  /** Заголовок панели; не повторяет заголовок страницы, поэтому необязателен. */
  title?: ReactNode | undefined;
  titleId?: string | undefined;
  subtitle?: ReactNode | undefined;
  actions?: ReactNode | undefined;
  className?: string | undefined;
}>) {
  return (
    <div className={cn('mb-3 flex flex-wrap items-center gap-3', className)}>
      {title ? (
        <div className="min-w-0">
          <h2
            id={titleId}
            className="text-base font-semibold text-foreground [overflow-wrap:anywhere]"
          >
            {title}
          </h2>
          {subtitle ? (
            <p className="mt-1 text-sm text-muted-foreground [overflow-wrap:anywhere]">
              {subtitle}
            </p>
          ) : null}
        </div>
      ) : null}
      {actions ? (
        <ActionGroup align={title ? 'end' : 'start'} className={title ? 'ml-auto' : 'w-full'}>
          {actions}
        </ActionGroup>
      ) : null}
    </div>
  );
}

/**
 * Общая шапка панели конструктора: одна высота и типографика у палитры,
 * холста и инспектора, поэтому перегородки трёх панелей совпадают по линии.
 */
export function PaneHeader({
  title,
  actions,
  className,
}: Readonly<{
  title: ReactNode;
  actions?: ReactNode | undefined;
  className?: string | undefined;
}>) {
  return (
    <div
      className={cn('flex h-11 shrink-0 items-center gap-2 border-b border-border px-3', className)}
    >
      <h2 className="truncate text-sm font-semibold text-foreground">{title}</h2>
      {actions ? <div className="ml-auto flex items-center gap-1">{actions}</div> : null}
    </div>
  );
}

export function Mono({
  children,
  className,
  title,
}: Readonly<{
  children: ReactNode;
  className?: string | undefined;
  title?: string | undefined;
}>) {
  return (
    <span title={title} className={cn('font-mono text-xs text-muted-foreground', className)}>
      {children}
    </span>
  );
}

function plainValue(value: unknown): string {
  if (value === null || value === undefined) return '—';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return JSON.stringify(value);
}

/**
 * Параметры узла или шага как список «ключ — значение», а не JSON-блоб.
 * Вложенные структуры остаются компактной строкой в своей ячейке.
 */
export function KeyValues({
  value,
  className,
}: Readonly<{ value: unknown; className?: string | undefined }>) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    return <Mono className={className}>{plainValue(value)}</Mono>;
  }
  const entries = Object.entries(value as Record<string, unknown>);
  if (!entries.length) return <Mono className={className}>—</Mono>;
  return (
    <dl
      className={cn(
        'grid min-w-0 grid-cols-[minmax(0,max-content)_minmax(0,1fr)] gap-x-3 gap-y-1 font-mono text-xs',
        className,
      )}
    >
      {entries.map(([key, item]) => (
        <div key={key} className="contents">
          <dt className="min-w-0 text-muted-foreground [overflow-wrap:anywhere]">{key}</dt>
          <dd className="min-w-0 text-foreground/85 [overflow-wrap:anywhere]">
            {plainValue(item)}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/** Длинные DN не должны рвать вёрстку. */
export function DnValue({
  value,
  className,
}: Readonly<{ value: string; className?: string | undefined }>) {
  return (
    <span
      title={value}
      className={cn(
        'block font-mono text-xs text-muted-foreground [overflow-wrap:anywhere]',
        className,
      )}
    >
      {value}
    </span>
  );
}

export function StatLabel({ children }: Readonly<{ children: ReactNode }>) {
  return <p className="text-xs font-medium text-muted-foreground">{children}</p>;
}

export function FormActions({
  onCancel,
  onSubmit,
  submitLabel,
  disabled,
  children,
}: Readonly<{
  onCancel: () => void;
  onSubmit: () => void;
  submitLabel: string;
  disabled?: boolean;
  children?: ReactNode;
}>) {
  const t = useText();
  return (
    <ActionGroup align="end">
      <Button type="button" variant="outline" size="sm" onClick={onCancel}>
        {t('cancel')}
      </Button>
      <Button type="button" variant="default" size="sm" disabled={disabled} onClick={onSubmit}>
        {children}
        {submitLabel}
      </Button>
    </ActionGroup>
  );
}
