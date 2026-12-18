import { useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { ArrowDown, ArrowUp, Link2, Trash2, X } from 'lucide-react';
import type { ActionDefinition, ProcessBody, ProcessNode, Violation } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { nodeTypeLabel } from '@/lib/vocabulary';
import { nodeDisplayLabel } from './model/node-label';
import { cn } from '@/lib/utils';
import { BlockTypeIcon } from './block-types';
import { indexViolations } from './model/diagnostics';
import { connectRefusal, type EditorAction } from './model/editor-state';
import { toast } from 'sonner';
import type { ReorderDirection, Selection } from './model/types';

/** Keyboard and screen-reader alternative to the canvas. List order is
 * presentation only; graph edges determine execution and binding availability. */

export interface NodeListProps {
  body: ProcessBody;
  selection: Selection;
  violations?: readonly Violation[] | undefined;
  dispatch: (action: EditorAction) => void;
  className?: string | undefined;
  readOnly?: boolean | undefined;
  catalog?: readonly ActionDefinition[] | undefined;
}

type Text = ReturnType<typeof useText>;

function nonEmpty(value: string | undefined): boolean {
  return value !== undefined && value !== '';
}

function nodeSummary(
  node: ProcessNode,
  t: Text,
  language: ReturnType<typeof useLanguage>['language'],
): string {
  switch (node.type) {
    case 'action':
      return nonEmpty(node.action) ? nodeTypeLabel(node.type, language) : t('nodeListNoAction');
    case 'condition':
      return nodeTypeLabel(node.type, language);
    case 'wait':
      return nonEmpty(node.until)
        ? t('processGraphWaitUntil', { until: node.until ?? '' })
        : nodeTypeLabel(node.type, language);
    case 'set': {
      const count = Object.keys(node.values ?? {}).length;
      return count > 0 ? t('nodeListSummarySet', { count }) : nodeTypeLabel(node.type, language);
    }
    case 'subflow':
      return nonEmpty(node.template)
        ? t('processGraphSubprocess', { template: node.template ?? '' })
        : nodeTypeLabel(node.type, language);
    case 'approval': {
      const assignees = node.assignees ?? '';
      return assignees.length > 0
        ? t('processGraphApprovers', { list: assignees })
        : nodeTypeLabel(node.type, language);
    }
    case 'form':
      return nodeTypeLabel(node.type, language);
    case 'parallel':
      return nodeTypeLabel(node.type, language);
    case 'join':
      return node.wait_for
        ? `${nodeTypeLabel(node.type, language)} · ${node.wait_for}`
        : nodeTypeLabel(node.type, language);
  }
}

function firstFocusId(
  nodes: readonly ProcessNode[],
  selectedId: string | undefined,
): string | null {
  if (nonEmpty(selectedId) && nodes.some((node) => node.id === selectedId))
    return selectedId ?? null;
  return nodes[0]?.id ?? null;
}

export function NodeList({
  body,
  selection,
  violations = [],
  dispatch,
  className,
  readOnly = false,
  catalog,
}: Readonly<NodeListProps>) {
  const t = useText();
  const { language } = useLanguage();
  const index = useMemo(() => indexViolations(violations, body), [violations, body]);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [connectFor, setConnectFor] = useState<string | null>(null);
  const [connectQuery, setConnectQuery] = useState('');
  const itemRefs = useRef(new Map<string, HTMLButtonElement>());

  const selectedId = selection.nodeIds.length === 1 ? selection.nodeIds[0] : undefined;
  const focusTarget =
    focusId !== null && body.nodes.some((node) => node.id === focusId)
      ? focusId
      : firstFocusId(body.nodes, selectedId);

  const select = (id: string) => {
    dispatch({ type: 'setSelection', selection: { nodeIds: [id], edgeIndexes: [] } });
  };

  const move = (id: string, direction: ReorderDirection) => {
    dispatch({ type: 'reorderNode', id, direction });
  };

  const remove = (id: string) => {
    dispatch({ type: 'setSelection', selection: { nodeIds: [id], edgeIndexes: [] } });
    dispatch({ type: 'deleteSelection' });
  };

  const focusItem = (id: string | undefined) => {
    if (id === undefined) return;
    setFocusId(id);
    itemRefs.current.get(id)?.focus();
  };

  const onItemKeyDown = (event: KeyboardEvent<HTMLButtonElement>, indexInList: number) => {
    let next: string | undefined;
    if (event.key === 'ArrowDown') next = body.nodes[indexInList + 1]?.id;
    else if (event.key === 'ArrowUp') next = body.nodes[indexInList - 1]?.id;
    else if (event.key === 'Home') next = body.nodes[0]?.id;
    else if (event.key === 'End') next = body.nodes.at(-1)?.id;
    else return;
    event.preventDefault();
    focusItem(next);
  };

  return (
    <div className={cn('min-w-0', className)}>
      <h2 className="mb-2 text-sm font-semibold text-foreground">{t('nodeListTitle')}</h2>
      {body.nodes.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t('nodeListEmpty')}</p>
      ) : (
        <ol className="space-y-2">
          {body.nodes.map((node, indexInList) => {
            const isSelected = node.id === selectedId;
            const errors = index.byNode.get(node.id)?.length ?? 0;
            const outgoing = body.edges
              .map((edge, edgeIndex) => ({ edge, edgeIndex }))
              .filter(({ edge }) => edge.from === node.id);
            const candidateQuery = connectQuery.trim().toLowerCase();
            const candidates = body.nodes.filter(
              (candidate) =>
                candidate.id !== node.id &&
                (candidateQuery.length === 0 ||
                  candidate.id.toLowerCase().includes(candidateQuery) ||
                  nodeDisplayLabel(candidate, language, catalog)
                    .toLowerCase()
                    .includes(candidateQuery)),
            );
            const first = candidates[0];

            return (
              <li
                key={node.id}
                className={cn(
                  'rounded-md border p-2',
                  isSelected ? 'border-primary bg-muted' : 'border-border',
                )}
              >
                <div className="flex items-center gap-1 max-sm:flex-wrap">
                  <button
                    ref={(element) => {
                      if (element === null) itemRefs.current.delete(node.id);
                      else itemRefs.current.set(node.id, element);
                    }}
                    type="button"
                    tabIndex={node.id === focusTarget ? 0 : -1}
                    aria-current={isSelected ? 'true' : undefined}
                    aria-label={`${t('nodeListSelect', { id: nodeDisplayLabel(node, language, catalog) })} · ${node.id}`}
                    className="flex min-w-0 flex-1 items-center gap-2 rounded-md px-1 py-1 text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring max-sm:basis-full"
                    onClick={() => {
                      select(node.id);
                    }}
                    onKeyDown={(event) => {
                      onItemKeyDown(event, indexInList);
                    }}
                  >
                    <span className="w-5 shrink-0 text-right text-[11px] tabular-nums text-muted-foreground">
                      {indexInList + 1}.
                    </span>
                    <BlockTypeIcon
                      type={node.type}
                      className="size-3.5 shrink-0 text-muted-foreground"
                    />
                    <span className="min-w-0 flex-1">
                      <span
                        className="block break-words text-xs text-foreground"
                        title={nodeDisplayLabel(node, language, catalog)}
                      >
                        {nodeDisplayLabel(node, language, catalog)}
                      </span>
                      <span className="block truncate font-mono text-[10px] text-muted-foreground">
                        {node.name ? `${node.id} · ` : ''}
                        {nodeSummary(node, t, language)}
                      </span>
                    </span>
                    {errors > 0 ? (
                      <span className="shrink-0 text-[11px] text-danger">
                        {t('nodeListErrors', { count: errors })}
                      </span>
                    ) : null}
                  </button>
                  {!readOnly ? (
                    <>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="size-7"
                        aria-label={t('nodeListMoveUp', { id: node.id })}
                        disabled={indexInList === 0}
                        onClick={() => {
                          move(node.id, 'up');
                        }}
                      >
                        <ArrowUp className="size-3.5" aria-hidden="true" />
                      </Button>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="size-7"
                        aria-label={t('nodeListMoveDown', { id: node.id })}
                        disabled={indexInList === body.nodes.length - 1}
                        onClick={() => {
                          move(node.id, 'down');
                        }}
                      >
                        <ArrowDown className="size-3.5" aria-hidden="true" />
                      </Button>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="size-7"
                        aria-label={t('nodeListConnect', { id: node.id })}
                        aria-expanded={connectFor === node.id}
                        onClick={() => {
                          setConnectFor(connectFor === node.id ? null : node.id);
                          setConnectQuery('');
                        }}
                      >
                        <Link2 className="size-3.5" aria-hidden="true" />
                      </Button>
                      <Button
                        size="icon"
                        variant="ghost"
                        className="size-7"
                        aria-label={t('nodeListDelete', { id: node.id })}
                        onClick={() => {
                          remove(node.id);
                        }}
                      >
                        <Trash2 className="size-3.5" aria-hidden="true" />
                      </Button>
                    </>
                  ) : null}
                </div>

                {connectFor === node.id ? (
                  <div className="mt-2">
                    <Input
                      className="h-8 text-xs"
                      autoFocus
                      aria-label={t('nodeListConnectTarget', { id: node.id })}
                      placeholder={t('nodeListConnectPlaceholder')}
                      value={connectQuery}
                      onChange={(event) => {
                        setConnectQuery(event.target.value);
                      }}
                      onKeyDown={(event) => {
                        if (event.key === 'Enter') {
                          event.preventDefault();
                          if (first !== undefined) {
                            const refusal = connectRefusal(body, node.id, first.id);
                            if (refusal !== null) {
                              toast.error(
                                refusal === 'duplicate'
                                  ? t('canvasConnectDuplicate')
                                  : t('canvasConnectSelf'),
                              );
                            } else dispatch({ type: 'connect', from: node.id, to: first.id });
                            setConnectFor(null);
                            setConnectQuery('');
                          }
                        } else if (event.key === 'Escape') {
                          setConnectFor(null);
                          setConnectQuery('');
                        }
                      }}
                    />
                    <ul className="mt-1 space-y-0.5" aria-label={t('nodeListConnectSuggestions')}>
                      <li>
                        <button
                          type="button"
                          className="w-full rounded px-2 py-1 text-left text-xs hover:bg-muted"
                          onClick={() => {
                            dispatch({ type: 'connect', from: node.id, to: null });
                            setConnectFor(null);
                          }}
                        >
                          {t('canvasFinish')}
                        </button>
                      </li>
                      {candidates.map((candidate) => (
                        <li key={candidate.id}>
                          <button
                            type="button"
                            className="w-full rounded px-2 py-1 text-left font-mono text-[11px] hover:bg-muted"
                            onClick={() => {
                              const refusal = connectRefusal(body, node.id, candidate.id);
                              if (refusal !== null) {
                                toast.error(
                                  refusal === 'duplicate'
                                    ? t('canvasConnectDuplicate')
                                    : t('canvasConnectSelf'),
                                );
                              } else dispatch({ type: 'connect', from: node.id, to: candidate.id });
                              setConnectFor(null);
                              setConnectQuery('');
                            }}
                          >
                            {nodeDisplayLabel(candidate, language, catalog)}
                          </button>
                        </li>
                      ))}
                    </ul>
                  </div>
                ) : null}

                <div className="mt-2 border-t border-border pt-2">
                  {outgoing.length > 0 ? (
                    <ul className="space-y-0.5" aria-label={t('nodeListOutgoing', { id: node.id })}>
                      {outgoing.map(({ edge, edgeIndex }) => {
                        const target = body.nodes.find((entry) => entry.id === edge.to);
                        let targetLabel = t('graphEdgeTargetUnknown');
                        if (edge.to === null) targetLabel = t('canvasFinish');
                        else if (target) targetLabel = nodeDisplayLabel(target, language, catalog);
                        return (
                          <li
                            key={`${String(edgeIndex)}-${edge.to ?? 'null'}`}
                            className="flex items-center gap-1"
                          >
                            <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-muted-foreground">
                              → {targetLabel}
                              {nonEmpty(edge.when) ? ` · ${edge.when ?? ''}` : ''}
                            </span>
                            {!readOnly ? (
                              <Button
                                size="icon"
                                variant="ghost"
                                className="size-6"
                                aria-label={t('nodeListDisconnect', {
                                  to: targetLabel,
                                })}
                                onClick={() => {
                                  dispatch({ type: 'disconnect', index: edgeIndex });
                                }}
                              >
                                <X className="size-3" aria-hidden="true" />
                              </Button>
                            ) : null}
                          </li>
                        );
                      })}
                    </ul>
                  ) : (
                    <p className="text-[11px] text-muted-foreground">{t('nodeListNoOutgoing')}</p>
                  )}
                </div>
              </li>
            );
          })}
        </ol>
      )}
    </div>
  );
}
