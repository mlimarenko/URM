import type { ProcessNode, Violation } from '@/api';
import { useLanguage } from '@/i18n/context';
import { nodeDisplayLabel } from '../model/node-label';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { fieldErrorId } from './field-ids';
import type { BranchInspectorContext, ConditionEdge } from './types';
import { WhenField } from './when-field';
import { ArrowDown, ArrowUp } from 'lucide-react';

/**
 * Outgoing branches: each guard is a bare Jinja2 expression. Every
 * branch's `when` is edited here; an empty `when` is the default branch taken
 * only when no earlier branch matched (docs/en/workflows.md, Expressions).
 */
export function ConditionInspector({
  node,
  index,
  edges,
  nodes,
  catalog,
  edgeViolations,
  references,
  dispatch,
}: Readonly<
  BranchInspectorContext & {
    node: ProcessNode;
    index: number;
    edges: readonly ConditionEdge[];
    edgeViolations: ReadonlyMap<number, readonly Violation[]>;
  }
>) {
  const t = useText();
  const { language } = useLanguage();

  return (
    <div className="space-y-3">
      <div className="space-y-2 border-t border-border pt-2">
        <p className="text-xs font-medium text-foreground">{t('inspectorOutgoingEdges')}</p>
        {edges.length === 0 ? (
          <p className="text-xs text-muted-foreground">{t('inspectorNoOutgoingEdges')}</p>
        ) : (
          edges.map((edge, row) => {
            const target = nodes.find((candidate) => candidate.id === edge.to);
            let targetLabel = t('graphEdgeTargetUnknown');
            if (edge.to === null) targetLabel = t('canvasFinish');
            else if (target) targetLabel = nodeDisplayLabel(target, language, catalog);
            const whenErrorId = fieldErrorId(
              `${node.id}-${String(index)}`,
              `edge-${String(edge.index)}`,
            );
            return (
              <div key={edge.index} className="space-y-1">
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <span className="min-w-0 max-w-full text-xs text-foreground [overflow-wrap:anywhere]">
                    {targetLabel}
                  </span>
                  <Button
                    type="button"
                    size="icon-sm"
                    variant="ghost"
                    aria-label={t('canvasBranchUp', { row: row + 1 })}
                    disabled={row === 0}
                    onClick={() => {
                      dispatch({ type: 'reorderEdge', index: edge.index, direction: 'up' });
                    }}
                  >
                    <ArrowUp className="size-3.5" aria-hidden="true" />
                  </Button>
                  <Button
                    type="button"
                    size="icon-sm"
                    variant="ghost"
                    aria-label={t('canvasBranchDown', { row: row + 1 })}
                    disabled={row === edges.length - 1}
                    onClick={() => {
                      dispatch({ type: 'reorderEdge', index: edge.index, direction: 'down' });
                    }}
                  >
                    <ArrowDown className="size-3.5" aria-hidden="true" />
                  </Button>
                  {edge.when ? null : (
                    <span className="rounded-sm border border-border px-1 text-[11px] text-muted-foreground">
                      {t('inspectorEdgeDefault')}
                    </span>
                  )}
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="ml-auto"
                    onClick={() => {
                      dispatch({
                        type: 'setSelection',
                        selection: { nodeIds: [], edgeIndexes: [edge.index] },
                      });
                    }}
                  >
                    {t('inspectorEdgeOpen', { row: row + 1 })}
                  </Button>
                </div>
                <WhenField
                  index={edge.index}
                  label={t('inspectorEdgeWhen', { row: row + 1 })}
                  value={edge.when ?? ''}
                  references={references}
                  describedBy={whenErrorId}
                  violations={edgeViolations.get(edge.index) ?? []}
                  dispatch={dispatch}
                />
              </div>
            );
          })
        )}
      </div>
      <Button
        type="button"
        size="sm"
        variant="outline"
        onClick={() => {
          dispatch({ type: 'connect', from: node.id, to: null });
        }}
      >
        {t('canvasFinish')}
      </Button>
    </div>
  );
}
