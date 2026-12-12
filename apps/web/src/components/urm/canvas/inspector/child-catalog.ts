import { createContext, useContext } from 'react';
import { useQueries, useQuery } from '@tanstack/react-query';
import { api, type ProcessBody, type ProcessNode, type TemplateListItem } from '@/api';
import { schemaObject, type JsonObject } from '@/components/forms/schema-model';

export interface ChildInterface {
  name: string;
  revision: number;
  inputsSchema: Record<string, unknown>;
  outputsSchema: Record<string, unknown>;
  frozen: boolean;
}

export interface ChildCatalog {
  options: readonly TemplateListItem[];
  interfaces: ReadonlyMap<string, ChildInterface>;
  outputSchemas: ReadonlyMap<string, unknown>;
  pending: boolean;
  error: boolean;
}

const emptyCatalog: ChildCatalog = {
  options: [],
  interfaces: new Map(),
  outputSchemas: new Map(),
  pending: false,
  error: false,
};
export const ChildCatalogContext = createContext<ChildCatalog>(emptyCatalog);

/** The same resolved node schemas feed the inspector and every reference picker. */
export function useChildCatalog(): ChildCatalog {
  return useContext(ChildCatalogContext);
}

function childInterface(
  name: unknown,
  revision: unknown,
  inputs: unknown,
  outputs: unknown,
  frozen: boolean,
): ChildInterface | undefined {
  const inputsSchema = schemaObject(inputs);
  const outputsSchema = schemaObject(outputs);
  if (
    typeof name !== 'string' ||
    typeof revision !== 'number' ||
    !Number.isSafeInteger(revision) ||
    revision < 1 ||
    !inputsSchema ||
    !outputsSchema
  )
    return undefined;
  return { name, revision, inputsSchema, outputsSchema, frozen };
}

const EMPTY_OUTPUTS = {
  type: 'object',
  title: 'Outputs',
  additionalProperties: false,
  properties: {},
  required: [],
};

/** A subflow node follows the parent's published pin while its name still matches. */
function childSource(
  node: ProcessNode,
  template: string | undefined,
  original: ReadonlyMap<string, string | undefined>,
  published: boolean,
): 'pin' | 'catalog' {
  return published && original.get(node.id) === template ? 'pin' : 'catalog';
}

function pinnedChild(
  template: string,
  pin: JsonObject | null,
  manifest: unknown,
): ChildInterface | undefined {
  if (pin === null) return undefined;
  if (pin.template_name !== template) return undefined;
  if (schemaObject(manifest)?.state !== 'pinned') return undefined;
  return childInterface(
    pin.template_name,
    pin.template_revision,
    pin.inputs_schema,
    pin.outputs_schema,
    true,
  );
}

type TemplateValue = Awaited<ReturnType<typeof api.getTemplate>>;

function catalogChild(data: TemplateValue | undefined): ChildInterface | undefined {
  if (data === undefined) return undefined;
  const childManifest = schemaObject(data.execution_manifest);
  const childBody = schemaObject(data.body);
  if (!data.published || childBody === null) return undefined;
  if (!childManifest) return undefined;
  if (childManifest.state !== 'pinned') return undefined;
  return childInterface(
    data.name,
    data.revision,
    childManifest.launch_form,
    childBody.outputs_schema ?? EMPTY_OUTPUTS,
    false,
  );
}

/** Published parent pins are authoritative, including when the catalog child is now a draft. */
export function useChildCatalogData(
  body: ProcessBody,
  originalBody: ProcessBody,
  published: boolean,
  manifest: unknown,
  enabled: boolean,
): ChildCatalog {
  const nodes = body.nodes.filter((node) => node.type === 'subflow');
  const original = new Map(
    originalBody.nodes
      .filter((node) => node.type === 'subflow')
      .map((node) => [node.id, node.template]),
  );
  const pins = schemaObject(schemaObject(manifest)?.subflows);
  const names = [
    ...new Set(
      nodes
        .filter(
          (node) =>
            node.template && childSource(node, node.template, original, published) === 'catalog',
        )
        .map((node) => node.template)
        .filter((name): name is string => Boolean(name)),
    ),
  ];
  const list = useQuery({
    queryKey: ['templates', { published_only: true }],
    queryFn: () => api.listTemplates({ published_only: true }),
    enabled: enabled && nodes.length > 0,
    retry: false,
  });
  const queries = useQueries({
    queries: names.map((name) => ({
      queryKey: ['templates', name],
      queryFn: () => api.getTemplate(name),
      enabled,
      retry: false,
    })),
  });
  const interfaces = new Map<string, ChildInterface>();
  for (const node of nodes) {
    const template = node.template;
    if (!template) continue;
    let child: ChildInterface | undefined;
    if (childSource(node, template, original, published) === 'pin') {
      child = pinnedChild(template, schemaObject(pins?.[node.id]), manifest);
    } else {
      child = catalogChild(queries[names.indexOf(template)]?.data);
    }
    if (child) interfaces.set(node.id, child);
  }
  return {
    options: (list.data ?? []).filter((item) => item.published),
    interfaces,
    outputSchemas: new Map([...interfaces].map(([id, child]) => [id, child.outputsSchema])),
    pending:
      enabled && nodes.length > 0 && (list.isPending || queries.some((query) => query.isPending)),
    error: list.isError || queries.some((query) => query.isError),
  };
}
