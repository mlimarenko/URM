import { createRouter } from '@tanstack/react-router';
import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { routeTree } from './routeTree.gen';

describe('process and form URL ownership', () => {
  it('keeps every valid process slug available instead of reserving catalog words', () => {
    const router = createRouter({ routeTree, context: { queryClient: new QueryClient() } });
    for (const name of ['forms', 'catalog', 'forms-review', 'catalog-forms']) {
      const match = router.matchRoutes(`/processes/${name}`, {}).at(-1);
      expect(match?.routeId).toBe('/processes/$name');
      expect(match?.params).toMatchObject({ name });
    }
  });
  it('matches catalog URLs independently of the named process route', () => {
    const router = createRouter({ routeTree, context: { queryClient: new QueryClient() } });
    expect(router.matchRoutes('/processes/catalog/forms', {}).at(-1)?.routeId).toBe(
      '/processes/catalog/forms',
    );
    expect(router.matchRoutes('/processes/catalog/forms/forms', {}).at(-1)?.params).toMatchObject({
      name: 'forms',
    });
  });
});
