import type { ProcessBody, Violation } from '@/api';
import type { SchemaFieldDecoration } from '@/components/forms/schema-form';
import { ActionBindingField } from './action-binding-field';
import { useChildCatalog } from './child-catalog';
import { FieldDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import { fieldPathKey } from '../model/diagnostics';
import { buildReferences } from './references';
import type { ActionCatalog, RunFormField } from './types';

/**
 * One node-entry field: binding input plus its structural diagnostics.
 *
 * Both the action and the subflow inspector render the same references payload
 * for the node currently being edited; the owning domain is this inspector, so
 * the composition lives here instead of being repeated per panel.
 */
export function NodeEntryBindingField({
  body,
  nodeId,
  catalog,
  formFields,
  lateFormSchemas,
  fieldViolations,
  contextKey,
  ...decoration
}: Readonly<
  SchemaFieldDecoration & {
    body: ProcessBody;
    nodeId: string;
    catalog: ActionCatalog;
    formFields: readonly RunFormField[];
    lateFormSchemas: ReadonlyMap<string, unknown> | undefined;
    fieldViolations: ReadonlyMap<string, readonly Violation[]>;
    contextKey: string;
  }
>) {
  const { outputSchemas } = useChildCatalog();
  const fieldPath = fieldPathKey(['inputs', ...decoration.path]);
  const errors = fieldViolations.get(fieldPath) ?? [];
  const errorId = fieldErrorId(nodeId, fieldPath);
  return (
    <>
      <ActionBindingField
        contextKey={contextKey}
        title={decoration.title}
        value={decoration.value}
        onChange={decoration.onChange}
        literal={decoration.literal}
        schema={decoration.schema}
        root={decoration.root}
        describedBy={errors.length > 0 ? errorId : undefined}
        invalid={errors.length > 0}
        references={buildReferences({
          nodes: body.nodes,
          edges: body.edges,
          start: body.start,
          context: { phase: 'NODE_ENTRY', nodeId },
          catalog: catalog.options,
          formFields,
          lateFormSchemas,
          childOutputSchemas: outputSchemas,
          destination: { schema: decoration.schema, root: decoration.root, path: decoration.path },
        })}
      />
      <FieldDiagnostics id={errorId} violations={errors} />
    </>
  );
}
