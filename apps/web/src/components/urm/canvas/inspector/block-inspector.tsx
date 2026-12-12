import { useMemo } from 'react';
import type { Violation } from '@/api';
import { useText } from '@/i18n/messages';
import { indexViolations } from '../model/diagnostics';
import type { Selection } from '../model/types';
import { buildReferences } from './references';
import { useChildCatalog } from './child-catalog';
import { NodeInspector } from './node-inspector';
import { EdgeInspector } from './edge-inspector';
import type { InspectorSharedProps } from './types';

function MultiSelectionSummary({ selection }: Readonly<{ selection: Selection }>) {
  const t = useText();
  return (
    <div className="space-y-1">
      {selection.nodeIds.length > 0 ? (
        <p className="text-sm text-foreground">
          {t('inspectorMultiNodes', { count: selection.nodeIds.length })}
        </p>
      ) : null}
      {selection.edgeIndexes.length > 0 ? (
        <p className="text-sm text-foreground">
          {t('inspectorMultiEdges', { count: selection.edgeIndexes.length })}
        </p>
      ) : null}
      <p className="text-xs text-muted-foreground">{t('inspectorMultiHint')}</p>
    </div>
  );
}

/**
 * The block inspector panel. Given the current selection it renders one node,
 * one edge, a multi-selection summary, or an empty hint. Violations are indexed
 * once with the shared model helper and split into node-level (shown at the
 * top of the node panel) and field-level (shown next to their input).
 */
export function BlockInspector({
  selection,
  violations,
  body,
  catalog,
  secretNames,
  formFields,
  lateFormSchemas,
  dispatch,
}: Readonly<
  InspectorSharedProps & {
    selection: Selection;
    violations: readonly Violation[];
  }
>) {
  const t = useText();
  const { outputSchemas } = useChildCatalog();
  const index = useMemo(() => indexViolations(violations, body), [violations, body]);

  const fieldBound = useMemo(() => {
    const bound = new Set<Violation>();
    for (const fields of index.byField.values()) {
      for (const list of fields.values()) {
        for (const violation of list) bound.add(violation);
      }
    }
    return bound;
  }, [index]);

  const [selectedNodeId] = selection.nodeIds;
  const [selectedEdgeIndex] = selection.edgeIndexes;

  if (selection.nodeIds.length === 1 && selection.edgeIndexes.length === 0 && selectedNodeId) {
    const nodeIndex = body.nodes.findIndex((node) => node.id === selectedNodeId);
    const node = body.nodes[nodeIndex];
    if (!node) return <p className="text-xs text-muted-foreground">{t('inspectorEmpty')}</p>;
    return (
      <NodeInspector
        key={node.id}
        node={node}
        index={nodeIndex}
        body={body}
        catalog={catalog}
        secretNames={secretNames}
        formFields={formFields}
        lateFormSchemas={lateFormSchemas}
        dispatch={dispatch}
        nodeViolations={(index.byNode.get(node.id) ?? []).filter(
          (violation) => !fieldBound.has(violation),
        )}
        fieldViolations={index.byField.get(node.id) ?? new Map()}
        edgeViolations={index.byEdgeIndex}
      />
    );
  }

  if (
    selection.nodeIds.length === 0 &&
    selection.edgeIndexes.length === 1 &&
    selectedEdgeIndex !== undefined
  ) {
    const edge = body.edges[selectedEdgeIndex];
    if (!edge) return <p className="text-xs text-muted-foreground">{t('inspectorEmpty')}</p>;
    return (
      <EdgeInspector
        edge={edge}
        nodes={body.nodes}
        catalog={catalog.options}
        index={selectedEdgeIndex}
        references={buildReferences({
          nodes: body.nodes,
          edges: body.edges,
          start: body.start,
          context: { phase: 'EDGE_AFTER_SOURCE', nodeId: edge.from },
          catalog: catalog.options,
          formFields,
          lateFormSchemas,
          childOutputSchemas: outputSchemas,
        })}
        violations={index.byEdgeIndex.get(selectedEdgeIndex) ?? []}
        dispatch={dispatch}
      />
    );
  }

  if (selection.nodeIds.length > 0 || selection.edgeIndexes.length > 0) {
    return <MultiSelectionSummary selection={selection} />;
  }

  return <p className="text-xs text-muted-foreground">{t('inspectorEmpty')}</p>;
}
