import { vi } from 'vitest';

// Both retained-payload panels use the same API and permission fixture.
vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/test-doubles')).runToolApiMock(importOriginal),
);
vi.mock('@/hooks/use-session', () => import('@/test/test-doubles').then((m) => m.runToolSession));
