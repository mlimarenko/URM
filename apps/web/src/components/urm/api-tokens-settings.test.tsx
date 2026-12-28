import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { api } from '@/api';
import { ApiTokensSettings } from './api-tokens-settings';

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({
    can: () => true,
    me: { permissions: ['people.read', 'sources.manage'] },
    query: {},
  }),
}));

vi.mock('@/api', (importOriginal) =>
  import('@/test/mocks').then(({ createApiMock }) =>
    createApiMock(importOriginal, {
      listApiTokens: vi.fn(),
      createApiToken: vi.fn(),
      revokeApiToken: vi.fn(),
    }),
  ),
);

const token = {
  id: '00000000-0000-4000-8000-000000000101',
  name: 'MCP integration',
  permissions: ['sources.manage'],
  created_at: '2026-11-08T00:00:00Z',
  expires_at: null,
  revoked_at: null,
  last_used_at: null,
};
const created = {
  token: 'urm_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
  id: token.id,
  name: token.name,
  permissions: token.permissions,
  created_at: token.created_at,
  expires_at: null,
};

function setup() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <I18nProvider>
        <ApiTokensSettings />
      </I18nProvider>
    </QueryClientProvider>,
  );
  return client;
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'en');
  vi.mocked(api.listApiTokens).mockResolvedValue([]);
  vi.mocked(api.createApiToken).mockResolvedValue(created);
  vi.mocked(api.revokeApiToken).mockResolvedValue(undefined);
});

it('opens the create form from the button and shows the one-time value', async () => {
  setup();
  await screen.findByText('No tokens.');
  expect(screen.queryByRole('textbox', { name: 'Name' })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole('button', { name: 'Create token' }));
  expect(screen.getByRole('dialog')).toBeVisible();
  await userEvent.type(screen.getByRole('textbox', { name: 'Name' }), 'MCP integration');
  const permissions = screen.getAllByRole('checkbox');
  const sourcePermission = permissions[1];
  if (!sourcePermission) throw new Error('source permission checkbox is missing');
  await userEvent.click(sourcePermission);
  await userEvent.click(screen.getByRole('button', { name: 'Create' }));

  await waitFor(() => {
    expect(api.createApiToken).toHaveBeenCalledWith({
      name: 'MCP integration',
      permissions: ['sources.manage'],
      expires_at: null,
    });
  });
  expect(await screen.findByText('Token created')).toBeVisible();
  expect(screen.getByText(created.token)).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Done' }));
  expect(screen.queryByText(created.token)).not.toBeInTheDocument();
});

it('copies origin-based examples and allows restricting the selected permissions', async () => {
  const user = userEvent.setup();
  setup();
  await screen.findByText('No tokens.');
  await user.click(screen.getByRole('button', { name: 'Copy Codex CLI' }));
  expect(await navigator.clipboard.readText()).toBe(
    `codex mcp add urm --url '${window.location.origin}/api/v1/mcp' --bearer-token-env-var URM_API_TOKEN`,
  );
  await user.click(screen.getByRole('button', { name: 'VS Code' }));
  await user.click(screen.getByRole('button', { name: 'Copy VS Code' }));
  expect(JSON.parse(await navigator.clipboard.readText())).toEqual({
    servers: {
      urm: {
        type: 'http',
        url: `${window.location.origin}/api/v1/mcp`,
        headers: { Authorization: 'Bearer ${env:URM_API_TOKEN}' },
      },
    },
  });
  await user.click(screen.getByRole('button', { name: 'curl' }));
  await user.click(screen.getByRole('button', { name: 'Copy curl' }));
  expect(await navigator.clipboard.readText()).toContain('"method":"tools/list"');
  await user.click(screen.getByRole('button', { name: 'Create token' }));
  await user.type(screen.getByRole('textbox', { name: 'Name' }), 'Restricted');
  await user.click(screen.getByRole('button', { name: 'Select all available' }));
  const permissions = screen.getAllByRole('checkbox');
  expect(permissions).toHaveLength(2);
  expect(permissions[0]).toBeChecked();
  expect(permissions[1]).toBeChecked();
  const source = permissions[1];
  if (!source) throw new Error('Missing source permission');
  await user.click(source);
  await user.click(screen.getByRole('button', { name: 'Create' }));
  await waitFor(() => {
    expect(api.createApiToken).toHaveBeenCalledWith({
      name: 'Restricted',
      permissions: ['people.read'],
      expires_at: null,
    });
  });
});

it('lists tokens and revokes one after confirmation', async () => {
  vi.mocked(api.listApiTokens).mockResolvedValue([token]);
  setup();
  await screen.findByText('MCP integration');
  expect(screen.getByRole('table', { name: 'API tokens' })).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Revoke token MCP integration' }));
  expect(screen.getByText('Revoke token?')).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Revoke' }));
  await waitFor(() => {
    expect(api.revokeApiToken).toHaveBeenCalledWith(token.id);
  });
});

it('validates the create form before calling the API', async () => {
  setup();
  await screen.findByText('No tokens.');
  const trigger = screen.getByRole('button', { name: 'Create token' });
  await userEvent.click(trigger);
  expect(screen.getByRole('textbox', { name: 'Name' })).toHaveFocus();
  await userEvent.click(screen.getByRole('button', { name: 'Create' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Enter a name.');
  await userEvent.type(screen.getByRole('textbox', { name: 'Name' }), 'MCP integration');
  await userEvent.click(screen.getByRole('button', { name: 'Create' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Choose at least one permission.');
  expect(api.createApiToken).not.toHaveBeenCalled();
  await userEvent.keyboard('{Escape}');
  await waitFor(() => expect(trigger).toHaveFocus());
});
