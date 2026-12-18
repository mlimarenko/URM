import { Trash2 } from 'lucide-react';
import type { Violation } from '@/api';
import { useLanguage } from '@/i18n/context';
import { nodeDisplayLabel } from '../model/node-label';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { fieldErrorId } from './field-ids';
import type { BranchInspectorContext, InspectorEdge } from './types';
import { WhenField } from './when-field';
import { EnumSelect } from '@/components/forms/enum-select';
import { optionsWithCurrent } from '@/components/forms/enum-select-options';

/**
 * Inspector for one selected edge. Its `when` is judged from the `from` node's
 * position, so the reference set is built from nodes declared before it.
 */
export function EdgeInspector({
  edge,
  index,
  references,
  violations,
  dispatch,
  nodes = [],
  catalog,
}: Readonly<
  Omit<BranchInspectorContext, 'nodes'> &
    Partial<Pick<BranchInspectorContext, 'nodes'>> & {
      edge: InspectorEdge;
      index: number;
      violations: readonly Violation[];
    }
>) {
  const t = useText();
  const { language } = useLanguage();
  const errorId = fieldErrorId(`edge-${String(index)}`, 'when');
  const source = nodes.find((node) => node.id === edge.from);
  const target = nodes.find((node) => node.id === edge.to);
  const targetChoice = optionsWithCurrent({
    choices: nodes.map((node) => node.id),
    current: edge.to ?? '',
    labels: nodes.map((node) => nodeDisplayLabel(node, language, catalog)),
  });
  return (
    <div className="space-y-3" aria-label={t('inspectorEdgeTitle', { row: index + 1 })}>
      <div className="flex flex-wrap items-center gap-2 text-xs text-foreground">
        <span>
          {t('inspectorEdgeFrom', {
            id: source ? nodeDisplayLabel(source, language, catalog) : t('graphEdgeSourceUnknown'),
          })}
        </span>
        <span aria-hidden="true">→</span>
        <span>
          {edge.to === null
            ? t('canvasFinish')
            : t('inspectorEdgeTo', {
                id: target
                  ? nodeDisplayLabel(target, language, catalog)
                  : t('graphEdgeTargetUnknown'),
              })}
        </span>
        {edge.when ? null : (
          <span className="rounded-sm border border-border px-1 text-[11px] text-muted-foreground">
            {t('inspectorEdgeDefault')}
          </span>
        )}
      </div>
      <label className="flex flex-col gap-1 text-xs">
        {t('canvasTarget')}
        <EnumSelect
          options={['', ...targetChoice.options]}
          labels={[t('canvasFinish'), ...targetChoice.labels]}
          value={edge.to ?? ''}
          label={t('canvasTarget')}
          placeholder={t('canvasFinish')}
          onChange={(next) => {
            dispatch({ type: 'setEdgeTarget', index, to: next === '' ? null : next });
          }}
        />
      </label>
      <div className="space-y-1">
        <span className="block text-xs text-foreground">
          {t('inspectorEdgeWhen', { row: index + 1 })}
        </span>
        <p className="text-[11px] text-muted-foreground">{t('inspectorExpressionHint')}</p>
        <WhenField
          index={index}
          label={t('inspectorEdgeWhen', { row: index + 1 })}
          value={edge.when ?? ''}
          references={references}
          describedBy={errorId}
          violations={violations}
          dispatch={dispatch}
        />
      </div>
      <Button
        type="button"
        size="sm"
        variant="outline"
        className="text-danger"
        onClick={() => {
          dispatch({ type: 'setSelection', selection: { nodeIds: [], edgeIndexes: [index] } });
          dispatch({ type: 'deleteSelection' });
        }}
      >
        <Trash2 className="size-4" aria-hidden="true" />
        {t('inspectorEdgeDelete')}
      </Button>
    </div>
  );
}
