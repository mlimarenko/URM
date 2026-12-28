import { useState } from 'react';
import { CalendarRange } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { useText, type MessageKey } from '@/i18n/messages';
import { encodeTableFilters, parseTableFilters } from '@/lib/table-filters';
import { FilterSelect } from './list-controls';

const dates = {
  observed: 'reportsObserved',
  granted: 'reportsGranted',
  term: 'reportsExpiry',
  revoked: 'reportsRevoked',
  time: 'reportsEventDate',
  lastLogin: 'attrLastLogin',
} as const satisfies Record<string, MessageKey>;
type DateField = keyof typeof dates;

function day(offset: number) {
  const date = new Date();
  date.setUTCDate(date.getUTCDate() + offset);
  return date.toISOString().slice(0, 10);
}

export function ReportPeriod({
  fields,
  filters,
  onApply,
}: Readonly<{
  fields: readonly [DateField, ...DateField[]];
  filters: string | undefined;
  onApply: (filters: string | undefined, field: DateField) => void;
}>) {
  const t = useText();
  const current = parseTableFilters(filters);
  const selected = fields.find((field) => current[field]?.from ?? current[field]?.to);
  const [open, setOpen] = useState(false);
  const [field, setField] = useState<DateField>(fields[0]);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const invalid = Boolean(from && to && from > to);
  function apply(start: string, end: string) {
    const next = Object.fromEntries(Object.entries(current).filter(([key]) => key !== selected));
    if (start || end) next[field] = { from: start, to: end };
    onApply(encodeTableFilters(next), field);
    setOpen(false);
  }
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next) {
          setField(selected ?? fields[0]);
          setFrom(selected ? (current[selected]?.from ?? '') : '');
          setTo(selected ? (current[selected]?.to ?? '') : '');
        }
        setOpen(next);
      }}
    >
      <PopoverTrigger asChild>
        <Button type="button" variant="outline" className="max-w-full whitespace-normal">
          <CalendarRange aria-hidden="true" />
          {selected ? t(dates[selected]) : t('reportsAnyDate')}
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="end"
        className="w-96 max-w-[calc(100vw-1rem)] max-h-[85dvh] overflow-y-auto"
        aria-label={t('reportsRange')}
      >
        <form
          className="grid min-w-0 gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            if (!invalid) apply(from, to);
          }}
        >
          {fields.length > 1 ? (
            <FilterSelect
              label={t('reportsDateField')}
              value={field}
              className="sm:w-full"
              options={fields.map((value) => ({ value, label: t(dates[value]) }))}
              onChange={(value) => {
                setField(value as DateField);
              }}
            />
          ) : (
            <strong className="text-sm">{t(dates[field])}</strong>
          )}
          <div className="flex flex-wrap gap-1">
            {[1, 7, 30, 90].map((days) => (
              <Button
                key={days}
                type="button"
                size="sm"
                variant="secondary"
                onClick={() => {
                  apply(day(1 - days), day(0));
                }}
              >
                {days === 1 ? t('reportsToday') : t('reportsLastDays', { days })}
              </Button>
            ))}
            {field === 'term' &&
              [7, 30].map((days) => (
                <Button
                  key={days}
                  type="button"
                  size="sm"
                  variant="secondary"
                  onClick={() => {
                    apply(day(0), day(days - 1));
                  }}
                >
                  {t('reportsNextDays', { days })}
                </Button>
              ))}
          </div>
          <div className="grid min-w-0 gap-2 sm:grid-cols-2">
            <label className="grid min-w-0 gap-1 text-sm">
              {t('tableFilterFrom')}
              <Input
                type="date"
                value={from}
                onChange={(event) => {
                  setFrom(event.target.value);
                }}
              />
            </label>
            <label className="grid min-w-0 gap-1 text-sm">
              {t('tableFilterTo')}
              <Input
                type="date"
                value={to}
                onChange={(event) => {
                  setTo(event.target.value);
                }}
              />
            </label>
          </div>
          <p className="text-xs text-muted-foreground">{t('tableFilterUtcHint')}</p>
          {invalid && (
            <p role="alert" className="text-sm text-danger">
              {t('reportsBadRange')}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            <Button
              type="button"
              variant="ghost"
              onClick={() => {
                apply('', '');
              }}
            >
              {t('tableFilterClear')}
            </Button>
            <Button type="submit" disabled={invalid || (!from && !to)}>
              {t('tableFilterApply')}
            </Button>
          </div>
        </form>
      </PopoverContent>
    </Popover>
  );
}
