import { useText } from '@/i18n/messages';
import { BindingField } from './binding-field';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import type { NodePanelProps } from './types';

/** Wait node: `until` is a template (`{{ … }}` may be substituted). */
export function WaitInspector({
  node,
  index,
  references,
  fieldViolations,
  onUpdate,
}: Readonly<NodePanelProps>) {
  const t = useText();
  const errorId = fieldErrorId(`${node.id}-${String(index)}`, 'until');
  return (
    <div className="space-y-1">
      <span className="block text-xs text-foreground">{t('inspectorWaitUntil')}</span>
      <p className="text-[11px] text-muted-foreground">{t('inspectorWaitHint')}</p>
      <BindingField
        label={t('inspectorWaitUntil')}
        mode="template"
        value={node.until ?? ''}
        references={references}
        describedBy={errorId}
        onChange={(value) => {
          onUpdate({ until: value }, `node:${node.id}:until`);
        }}
      />
      <FieldDiagnostics id={errorId} violations={fieldViolations.get('until') ?? []} />
    </div>
  );
}
