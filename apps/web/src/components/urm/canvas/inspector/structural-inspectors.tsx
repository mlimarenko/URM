import { EnumSelect } from '@/components/forms/enum-select';
import { Input } from '@/components/ui/input';
import { useText } from '@/i18n/messages';
import { BindingField } from './binding-field';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import type { NodePanelProps } from './types';

/** Approval node: `assignees` targets decision owners and optional `timeout` ISO duration. */
export function ApprovalInspector({
  node,
  index,
  references,
  fieldViolations,
  onUpdate,
}: Readonly<NodePanelProps>) {
  const t = useText();
  const assigneesErrorId = fieldErrorId(`${node.id}-${String(index)}`, 'assignees');
  const timeoutErrorId = fieldErrorId(`${node.id}-${String(index)}`, 'timeout');
  return (
    <div className="space-y-3">
      <div className="space-y-1">
        <span className="block text-xs text-foreground">{t('inspectorApprovalAssignees')}</span>
        <p className="text-[11px] text-muted-foreground">{t('inspectorApprovalAssigneesHint')}</p>
        <BindingField
          label={t('inspectorApprovalAssignees')}
          mode="template"
          value={node.assignees ?? ''}
          references={references}
          describedBy={assigneesErrorId}
          onChange={(value) => {
            onUpdate({ assignees: value }, `node:${node.id}:assignees`);
          }}
        />
        <FieldDiagnostics
          id={assigneesErrorId}
          violations={fieldViolations.get('assignees') ?? []}
        />
      </div>
      <label className="block space-y-1">
        <span className="block text-xs text-foreground">{t('inspectorApprovalTimeout')}</span>
        <p className="text-[11px] text-muted-foreground">{t('inspectorApprovalTimeoutHint')}</p>
        <Input
          value={node.timeout ?? ''}
          placeholder="PT1H"
          aria-label={t('inspectorApprovalTimeout')}
          aria-describedby={timeoutErrorId}
          onChange={(event) => {
            const next = event.target.value;
            onUpdate({ timeout: next === '' ? undefined : next }, `node:${node.id}:timeout`);
          }}
        />
        <FieldDiagnostics id={timeoutErrorId} violations={fieldViolations.get('timeout') ?? []} />
      </label>
    </div>
  );
}

/** Parallel gateway: runs every outgoing branch concurrently up to a matching Join node. */
export function ParallelInspector() {
  const t = useText();
  return (
    <p className="text-xs leading-relaxed text-muted-foreground">{t('inspectorParallelHint')}</p>
  );
}

/** Join gateway: synchronizes incoming parallel branches before continuing. */
export function JoinInspector({
  node,
  index,
  fieldViolations,
  onUpdate,
}: Readonly<Pick<NodePanelProps, 'node' | 'index' | 'fieldViolations' | 'onUpdate'>>) {
  const t = useText();
  const errorId = fieldErrorId(`${node.id}-${String(index)}`, 'wait_for');
  return (
    <div className="space-y-2">
      <p className="text-xs leading-relaxed text-muted-foreground">{t('inspectorJoinHint')}</p>
      <label className="block space-y-1 text-xs">
        <span className="block text-xs text-foreground">{t('inspectorJoinMode')}</span>
        <EnumSelect
          options={['all']}
          labels={[t('inspectorJoinModeAll')]}
          value={node.wait_for ?? 'all'}
          label={t('inspectorJoinMode')}
          placeholder={t('inspectorJoinModeAll')}
          onChange={() => {
            onUpdate({ wait_for: 'all' }, `node:${node.id}:wait_for`);
          }}
        />
      </label>
      <FieldDiagnostics id={errorId} violations={fieldViolations.get('wait_for') ?? []} />
    </div>
  );
}
