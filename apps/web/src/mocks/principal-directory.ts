import { http, HttpResponse } from 'msw';
import { ADMIN_PRINCIPAL, people } from './db';

type Guard = (request: Request, required: string | string[] | null) => Promise<Response | null>;

export interface MockPrincipal {
  id: string;
  display_name: string;
}

/** Deterministic auth-principal directory for the settings grant picker; people
 * rows stand in for their portal principals, never for accounts. */
export const mockPrincipals: MockPrincipal[] = [
  { id: ADMIN_PRINCIPAL.id, display_name: ADMIN_PRINCIPAL.display_name },
  ...people.slice(0, 8).map((person, index) => ({
    id: `00000000-0000-4000-8000-${String(1000 + index).padStart(12, '0')}`,
    display_name: person.display_name,
  })),
];

export function principalDirectoryHandlers(guard: Guard) {
  return [
    http.get('/api/settings/principals', async ({ request }) => {
      const blocked = await guard(request, 'settings.manage');
      if (blocked) return blocked;
      const url = new URL(request.url);
      const ids = (url.searchParams.get('ids') ?? '')
        .split(',')
        .map((value) => value.trim())
        .filter(Boolean);
      const search = (url.searchParams.get('search') ?? '').trim().toLowerCase();
      const limit = Math.min(Math.max(Number(url.searchParams.get('limit') ?? 50), 1), 100);
      const matched = ids.length
        ? mockPrincipals.filter((principal) => ids.includes(principal.id))
        : mockPrincipals.filter(
            (principal) =>
              !search ||
              principal.display_name.toLowerCase().includes(search) ||
              principal.id.toLowerCase().includes(search),
          );
      return HttpResponse.json({ items: matched.slice(0, limit), total: matched.length });
    }),
  ];
}
