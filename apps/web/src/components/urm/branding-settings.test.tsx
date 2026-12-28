import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { beforeEach, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { brandingFixture } from '@/test/branding';
import { api } from '@/api';
import { brandingPresets, selectedBrandingPreset } from '@/theme/branding';
import { BrandingSettings } from './branding-settings';
import { Brand, BrandingSync } from './branding';

vi.mock('@/api', async (original) =>
  (await import('@/test/mocks')).createApiMock(original, {
    getBranding: vi.fn(async () => (await import('@/test/branding')).brandingFixture),
    putBranding: vi.fn(),
    resetBranding: vi.fn(),
  }),
);

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(api.getBranding).mockResolvedValue(brandingFixture);
  localStorage.setItem('urm.language', 'en');
});

function setup(branding = brandingFixture) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(['branding'], branding);
  render(
    <QueryClientProvider client={client}>
      <I18nProvider>
        <BrandingSync />
        <Brand />
        <BrandingSettings />
      </I18nProvider>
    </QueryClientProvider>,
  );
  return client;
}

it('saves colors, refreshes brand/favicon, and resets persisted settings', async () => {
  const changed = {
    ...brandingFixture,
    light_primary: '#123456',
    custom_logo: true,
    version: '00000000-0000-4000-8000-000000000151',
    logo_url: '/api/branding/00000000-0000-4000-8000-000000000151/logo',
    favicon_url: '/api/branding/00000000-0000-4000-8000-000000000151/favicon',
  };
  let current = brandingFixture;
  vi.mocked(api.getBranding).mockImplementation(() => Promise.resolve(current));
  vi.mocked(api.putBranding).mockImplementation(() => {
    current = changed;
    return Promise.resolve(changed);
  });
  vi.mocked(api.resetBranding).mockImplementation(() => {
    current = brandingFixture;
    return Promise.resolve(brandingFixture);
  });
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true);
  const client = setup();
  const color = screen.getByLabelText('Light theme primary color');
  await userEvent.clear(color);
  await userEvent.type(color, '#123456');
  await userEvent.click(screen.getByRole('button', { name: 'Apply branding' }));
  await waitFor(() => {
    expect(api.putBranding).toHaveBeenCalledWith({
      light_primary: '#123456',
      dark_primary: '#ededed',
    });
  });
  await waitFor(() => {
    expect(document.querySelector('link[rel="icon"]')).toHaveAttribute('href', changed.favicon_url);
  });
  expect(document.querySelector('style[data-urm-branding]')?.textContent).toContain(
    '--primary: #123456',
  );
  expect(client.getQueryData(['branding'])).toEqual(changed);
  await userEvent.click(screen.getByRole('button', { name: 'Reset branding to defaults' }));
  await waitFor(() => {
    expect(api.resetBranding).toHaveBeenCalledOnce();
  });
  await waitFor(() => {
    expect(screen.getByLabelText('Light theme primary color')).toHaveValue('#171717');
  });
  confirm.mockRestore();
});

it('previews paired preset colors without mutating the API, shared brand or local theme', async () => {
  localStorage.setItem('urm.theme', 'dark');
  const client = setup();
  expect(screen.getByRole('radio', { name: 'Graphite' })).toBeChecked();
  await userEvent.click(screen.getByRole('radio', { name: 'Ocean' }));
  expect(screen.getByRole('radio', { name: 'Ocean' })).toBeChecked();
  expect(screen.getByLabelText('Light theme preview')).toHaveStyle({ '--primary': '#0369a1' });
  expect(screen.getByLabelText('Dark theme preview')).toHaveStyle({ '--primary': '#7dd3fc' });
  expect(client.getQueryData(['branding'])).toEqual(brandingFixture);
  expect(document.querySelector('style[data-urm-branding]')?.textContent).toContain(
    '--primary: #171717',
  );
  expect(localStorage.getItem('urm.theme')).toBe('dark');
  expect(api.putBranding).not.toHaveBeenCalled();
  expect(api.resetBranding).not.toHaveBeenCalled();
});

it.each(brandingPresets)('saves $id using only the existing color fields', async (preset) => {
  const saved = {
    ...brandingFixture,
    light_primary: preset.light_primary,
    dark_primary: preset.dark_primary,
    version: `saved-${preset.id}`,
  };
  vi.mocked(api.putBranding).mockResolvedValue(saved);
  vi.mocked(api.getBranding).mockResolvedValue(saved);
  const client = setup();
  const user = userEvent.setup();
  await user.click(screen.getByDisplayValue(preset.id));
  await user.click(screen.getByRole('button', { name: 'Apply branding' }));
  await waitFor(() => {
    expect(api.putBranding).toHaveBeenCalledWith({
      light_primary: preset.light_primary,
      dark_primary: preset.dark_primary,
    });
  });
  await waitFor(() => {
    expect(client.getQueryData(['branding'])).toEqual(saved);
  });
  expect(screen.getByDisplayValue(preset.id)).toBeChecked();
});

it('selects a preset with arrow keys and keeps a visible focus target', async () => {
  setup();
  const user = userEvent.setup();
  screen.getByRole('radio', { name: 'Graphite' }).focus();
  await user.keyboard('{ArrowRight}');
  expect(screen.getByRole('radio', { name: 'Ocean' })).toHaveFocus();
  expect(screen.getByRole('radio', { name: 'Ocean' })).toBeChecked();
  await user.keyboard('{ArrowLeft}');
  expect(screen.getByRole('radio', { name: 'Graphite' })).toBeChecked();
  expect(api.putBranding).not.toHaveBeenCalled();
});

it('locks the draft while saving so the submitted pair cannot change underneath the response', async () => {
  let finish!: (value: typeof brandingFixture) => void;
  const saved = {
    ...brandingFixture,
    light_primary: '#0369a1',
    dark_primary: '#7dd3fc',
    version: 'saved-ocean',
  };
  vi.mocked(api.putBranding).mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  vi.mocked(api.getBranding).mockResolvedValue(saved);
  setup();
  const user = userEvent.setup();
  await user.click(screen.getByRole('radio', { name: 'Ocean' }));
  await user.click(screen.getByRole('button', { name: 'Apply branding' }));
  expect(await screen.findByRole('button', { name: 'Saving…' })).toBeDisabled();
  for (const radio of screen.getAllByRole('radio')) expect(radio).toBeDisabled();
  expect(screen.getByLabelText('PNG logo')).toBeDisabled();
  expect(screen.getByRole('button', { name: 'Reset branding to defaults' })).toBeDisabled();
  act(() => {
    finish(saved);
  });
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Apply branding' })).toBeEnabled();
  });
  expect(screen.getByRole('radio', { name: 'Ocean' })).toBeChecked();
});

it('preserves a saved custom pair and shows its editable controls', () => {
  const custom = { ...brandingFixture, light_primary: '#123456', dark_primary: '#abcdef' };
  vi.mocked(api.getBranding).mockResolvedValue(custom);
  setup(custom);
  expect(screen.getByText('Custom palette')).toBeInTheDocument();
  expect(screen.getByLabelText('Light theme primary color')).toHaveValue('#123456');
  expect(screen.getByLabelText('Dark theme primary color')).toHaveValue('#abcdef');
  expect(screen.getAllByRole('radio').every((radio) => !(radio as HTMLInputElement).checked)).toBe(
    true,
  );
  expect(selectedBrandingPreset(custom)).toBeUndefined();
});

it('keeps an unsaved preset on failure and never displays the raw server error', async () => {
  vi.mocked(api.putBranding).mockRejectedValue(new Error('raw private backend failure'));
  setup();
  const user = userEvent.setup();
  await user.click(screen.getByRole('radio', { name: 'Forest' }));
  await user.click(screen.getByRole('button', { name: 'Apply branding' }));
  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Check color syntax, contrast and PNG limits.',
  );
  expect(screen.getByRole('radio', { name: 'Forest' })).toBeChecked();
  expect(screen.queryByText('raw private backend failure')).not.toBeInTheDocument();
});

it('keeps invalid custom fields visible and leaves the shared style valid', async () => {
  setup();
  const user = userEvent.setup();
  const input = screen.getByLabelText('Light theme primary color');
  await user.clear(input);
  await user.type(input, '#bad');
  await user.click(screen.getByRole('button', { name: 'Apply branding' }));
  expect(input).toHaveAttribute('aria-invalid', 'true');
  expect(screen.getByLabelText('Light theme preview').style.getPropertyValue('--primary')).toBe('');
  expect(api.putBranding).not.toHaveBeenCalled();
});

it('blocks unreadable colors and keeps the color picker available for correction', async () => {
  setup();
  const user = userEvent.setup();
  const light = screen.getByLabelText('Light theme primary color');
  await user.clear(light);
  expect(screen.getByLabelText('Pick color: Light theme primary color')).toBeVisible();
  await user.type(light, '#FFFFFF');
  expect(screen.getByText('Choose a darker color for the light theme.')).toBeVisible();
  expect(screen.getByRole('button', { name: 'Apply branding' })).toBeDisabled();
  await user.click(screen.getByRole('radio', { name: 'Ocean' }));
  expect(light).toHaveValue('#0369a1');
  expect(screen.getByRole('button', { name: 'Apply branding' })).toBeEnabled();
});

it('rejects SVG and oversized files before sending and displays a safe error', async () => {
  setup();
  const user = userEvent.setup({ applyAccept: false });
  for (const file of [
    new File(['<svg/>'], 'logo.svg', { type: 'image/svg+xml' }),
    new File([new Uint8Array(262_145)], 'huge.png', { type: 'image/png' }),
  ]) {
    await user.upload(screen.getByLabelText('PNG logo'), file);
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Choose a PNG up to 256 KiB and 1024 × 1024 pixels, at most 1 MP.',
    );
    expect(screen.getByRole('button', { name: 'Apply branding' })).toBeDisabled();
  }
  expect(api.putBranding).not.toHaveBeenCalled();
});

it('does not let a delayed background read overwrite a completed reset', async () => {
  const reset = {
    ...brandingFixture,
    version: '00000000-0000-4000-8000-000000000152',
    logo_url: '/api/branding/00000000-0000-4000-8000-000000000152/logo',
    favicon_url: '/api/branding/00000000-0000-4000-8000-000000000152/favicon',
  };
  let finishRead!: (value: typeof brandingFixture) => void;
  vi.mocked(api.getBranding)
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finishRead = resolve;
        }),
    )
    .mockResolvedValue(reset);
  vi.mocked(api.resetBranding).mockResolvedValue(reset);
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true);
  const client = setup();
  const read = client.refetchQueries({ queryKey: ['branding'] });
  await waitFor(() => {
    expect(api.getBranding).toHaveBeenCalledOnce();
  });
  await userEvent.click(screen.getByRole('button', { name: 'Reset branding to defaults' }));
  await waitFor(() => {
    expect(client.getQueryData(['branding'])).toEqual(reset);
  });
  await act(async () => {
    finishRead(brandingFixture);
    await read;
  });
  expect(client.getQueryData(['branding'])).toEqual(reset);
  expect(document.querySelector('link[rel="icon"]')).toHaveAttribute('href', reset.favicon_url);
  confirm.mockRestore();
});
