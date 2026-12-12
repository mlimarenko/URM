import type { ReactNode } from 'react';
import type { RenderResult } from '@testing-library/react';
import { renderWithProviders } from './render';

/** Render the `component` of a file route whose `createFileRoute` is mocked. */
export function renderRoutePage(
  routeModule: { Route: unknown },
  options: Parameters<typeof renderWithProviders>[1] = {},
): RenderResult {
  const Component = (routeModule.Route as { options: { component: () => ReactNode } }).options
    .component;
  return renderWithProviders(<Component />, options);
}
