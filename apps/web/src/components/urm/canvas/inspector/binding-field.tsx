import { useRef, useState } from 'react';
import { Link2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { useText, type MessageKey } from '@/i18n/messages';
import { cn } from '@/lib/utils';
import { referenceText, type ReferenceGroup, type ReferenceNamespace } from './references';

const NAMESPACE_KEYS: Record<ReferenceNamespace, MessageKey> = {
  answer: 'inspectorBindingAnswer',
  form: 'inspectorBindingForm',
  steps: 'inspectorBindingSteps',
  vars: 'inspectorBindingVars',
  run: 'inspectorBindingRun',
};

/**
 * A template/expression text control with a reference picker. The picker only
 * ever offers `references` — the shell builds them from the node's position —
 * so suggestions never depend on declaration order. Raw expressions remain
 * editable and are validated by the canonical API parser, not another language here.
 */
export function BindingField({
  value,
  onChange,
  references,
  label,
  mode = 'template',
  placeholder,
  describedBy,
  multiline = false,
  insertion = 'selection',
  invalid,
}: Readonly<{
  value: string;
  onChange: (value: string) => void;
  references: readonly ReferenceGroup[];
  label: string;
  mode?: 'template' | 'bare';
  placeholder?: string | undefined;
  describedBy?: string | undefined;
  multiline?: boolean;
  insertion?: 'selection' | 'replace';
  invalid?: boolean | undefined;
}>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  const control = useRef<HTMLInputElement | HTMLTextAreaElement | null>(null);

  const insert = (reference: string) => {
    const text = referenceText(reference, mode);
    const element = control.current;
    const start = element?.selectionStart ?? value.length;
    const end = element?.selectionEnd ?? value.length;
    onChange(insertion === 'replace' ? text : `${value.slice(0, start)}${text}${value.slice(end)}`);
    setOpen(false);
    element?.focus();
  };

  const shared = {
    'aria-label': label,
    value,
    placeholder,
    'aria-describedby': describedBy,
    'aria-invalid': invalid,
    onChange: (event: { target: { value: string } }) => {
      onChange(event.target.value);
    },
  };

  return (
    <div className="space-y-1">
      {multiline ? (
        <Textarea
          {...shared}
          ref={(element) => {
            control.current = element;
          }}
        />
      ) : (
        <Input
          {...shared}
          ref={(element) => {
            control.current = element;
          }}
        />
      )}
      <div className="relative">
        <Button
          type="button"
          size="sm"
          variant="outline"
          aria-expanded={open}
          aria-label={t('inspectorBindingInsert')}
          onClick={() => {
            setOpen((current) => !current);
          }}
        >
          <Link2 className="size-3.5" aria-hidden="true" />
          {t('inspectorBindingInsert')}
        </Button>
        {open ? (
          <fieldset
            aria-label={t('inspectorBindingInsert')}
            className="mt-1 max-h-64 w-full min-w-0 space-y-2 overflow-y-auto rounded-md border border-border bg-popover p-2 shadow-md"
          >
            {references.length === 0 ? (
              <p className="text-xs text-muted-foreground">{t('inspectorBindingNoRefs')}</p>
            ) : (
              references.map((group) => (
                <fieldset
                  key={group.namespace}
                  aria-label={t(NAMESPACE_KEYS[group.namespace])}
                  className="min-w-0 space-y-0.5"
                >
                  <p className="text-xs font-medium text-muted-foreground">
                    {t(NAMESPACE_KEYS[group.namespace])}
                  </p>
                  {group.unavailableNames?.length ? (
                    <output className="block break-words text-xs text-muted-foreground">
                      {t('inspectorBindingUnsupportedNames', {
                        names: group.unavailableNames.join(', '),
                      })}
                    </output>
                  ) : null}
                  {group.options.map((option) => (
                    <button
                      key={option}
                      type="button"
                      className={cn(
                        'block w-full rounded-sm px-1.5 py-1 text-left font-mono text-xs',
                        'text-foreground hover:bg-accent hover:text-accent-foreground',
                      )}
                      onClick={() => {
                        insert(option);
                      }}
                    >
                      {option}
                    </button>
                  ))}
                </fieldset>
              ))
            )}
          </fieldset>
        ) : null}
      </div>
    </div>
  );
}
