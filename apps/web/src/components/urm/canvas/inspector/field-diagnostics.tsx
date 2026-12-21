import type { Violation } from '@/api';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { graphViolationLabel } from '../model/diagnostics';

/**
 * Violations attached to one field: a `role="alert"` list next to the input,
 * addressed by an id from `field-ids.ts`. Renders nothing when the field is
 * clean, so no empty landmarks appear in the panel.
 */
export function FieldDiagnostics({
  id,
  violations,
  className,
}: Readonly<{
  id: string;
  violations: readonly Violation[];
  className?: string | undefined;
}>) {
  const t = useText();
  const { language } = useLanguage();
  if (violations.length === 0) return null;
  return (
    <ul
      id={id}
      role="alert"
      aria-label={t('inspectorFieldErrors')}
      className={cn('space-y-0.5 text-xs text-danger', className)}
    >
      {violations.map((violation, index) => (
        <li key={`${violation.code}-${String(index)}`} className="[overflow-wrap:anywhere]">
          {graphViolationLabel(violation.code, language)}
        </li>
      ))}
    </ul>
  );
}

/**
 * Node-level violations, shown once at the top of the node panel. Field-bound
 * violations are excluded: they already appear next to their input.
 */
export function NodeDiagnostics({
  violations,
  className,
}: Readonly<{ violations: readonly Violation[]; className?: string | undefined }>) {
  const t = useText();
  const { language } = useLanguage();
  if (violations.length === 0) return null;
  return (
    <section className={cn('rounded-md border border-danger/30 bg-danger/5 p-2', className)}>
      <p className="mb-1 text-xs font-medium text-danger">{t('inspectorNodeErrors')}</p>
      <ul role="alert" className="space-y-0.5 text-xs text-foreground/80">
        {violations.map((violation, index) => (
          <li key={`${violation.code}-${String(index)}`} className="[overflow-wrap:anywhere]">
            {graphViolationLabel(violation.code, language)}
          </li>
        ))}
      </ul>
    </section>
  );
}
