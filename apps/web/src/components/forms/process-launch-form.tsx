import { useState } from 'react';
import { ListChecks } from 'lucide-react';
import type { LaunchForm, ProcessBody, ActionDefinition } from '@/api';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';
import { FormDefinitionEditor } from './form-definition-editor';
import { GraphLiteralPicker } from './graph-literal-picker';
import type { FormDraft } from './form-editor-model';

function LaunchFormLiterals({
  body,
  catalog,
  draft,
  onChange,
}: Readonly<{
  body: ProcessBody | undefined;
  catalog: readonly ActionDefinition[] | undefined;
  draft: FormDraft;
  onChange: (draft: FormDraft) => void;
}>) {
  return body ? (
    <GraphLiteralPicker body={body} catalog={catalog} draft={draft} onChange={onChange} />
  ) : null;
}

export function ProcessLaunchForm({
  value,
  readOnly,
  onChange,
  processBody,
  actions,
}: Readonly<{
  value: LaunchForm | undefined;
  readOnly: boolean;
  onChange: (value: LaunchForm) => void;
  processBody?: ProcessBody | undefined;
  actions?: readonly ActionDefinition[] | undefined;
}>) {
  const t = useText();
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button type="button" variant="outline" size="sm">
          <ListChecks className="size-4" aria-hidden="true" />
          {t('launchFormTitle')}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-rows-[auto_minmax(0,1fr)] overflow-hidden sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t('launchFormTitle')}</DialogTitle>
          <DialogDescription>{t('launchFormDescription')}</DialogDescription>
        </DialogHeader>
        {open ? (
          <FormDefinitionEditor
            value={value}
            readOnly={readOnly}
            title={t('launchFormTitle')}
            missingMessage={t('launchFormMissing')}
            inlineAccessory={{
              component: LaunchFormLiterals,
              props: { body: processBody, catalog: actions },
            }}
            onClose={() => {
              setOpen(false);
            }}
            onApply={(next) => {
              onChange(next);
              setOpen(false);
            }}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
