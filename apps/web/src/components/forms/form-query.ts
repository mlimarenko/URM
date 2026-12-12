import { queryOptions, useQueries } from '@tanstack/react-query';
import { api, type LaunchForm } from '@/api';

/** Current catalog form shared by authoring controls and reference pickers. */
export function formQuery(name: string) {
  return queryOptions({
    queryKey: ['form', name],
    queryFn: () => api.getForm(name),
  });
}

function catalogPinKey(form: Extract<LaunchForm, { kind: 'catalog' }>): string {
  return form.name;
}

function publishedSchema(
  query:
    { isError: boolean; data?: Awaited<ReturnType<typeof api.getForm>> | undefined } | undefined,
): unknown {
  if (!query || query.isError) return undefined;
  return query.data?.published === true ? query.data.schema : undefined;
}

/** Resolve selected published forms concurrently; publication freezes their schemas. */
export function useCatalogFormSchemas(
  forms: readonly (LaunchForm | undefined)[],
  canPublish: boolean,
) {
  const catalogForms = forms.filter(
    (form): form is Extract<LaunchForm, { kind: 'catalog' }> => form?.kind === 'catalog',
  );
  const pins = [
    ...new Map(
      catalogForms.filter((form) => form.name !== '').map((form) => [catalogPinKey(form), form]),
    ).values(),
  ];
  const queries = useQueries({
    queries: pins.map((pin) => ({
      ...formQuery(pin.name),
      enabled: canPublish,
    })),
  });
  const schemas = new Map(
    pins.map((pin, index) => [
      catalogPinKey(pin),
      canPublish ? publishedSchema(queries[index]) : undefined,
    ]),
  );
  const schemaFor = (form: LaunchForm | undefined): unknown => {
    if (form?.kind === 'inline') return form.schema;
    return form?.kind === 'catalog' ? schemas.get(catalogPinKey(form)) : undefined;
  };
  return {
    schemaFor,
    pending: canPublish && queries.some((query) => query.isPending),
    unavailable: catalogForms.some((form) => {
      if (!canPublish || form.name === '') return true;
      const query = queries[pins.findIndex((pin) => catalogPinKey(pin) === catalogPinKey(form))];
      return (
        query?.isError === true ||
        (query?.data !== undefined && publishedSchema(query) === undefined)
      );
    }),
  };
}
