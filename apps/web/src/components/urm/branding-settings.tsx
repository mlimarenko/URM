import { useRef, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Check, Upload, LoaderCircle } from 'lucide-react';
import { toast } from 'sonner';
import { api, type Branding, type BrandingInput } from '@/api';
import { useBranding } from '@/hooks/use-branding';
import { useText } from '@/i18n/messages';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  brandingPresets,
  isBrandColor,
  readableAccent,
  selectedBrandingPreset,
  type BrandingColors,
} from '@/theme/branding';
import defaultLogo from '../../../../api/crates/urm-api/src/settings/branding.svg';
import { BrandingPreview } from './branding-preview';
import { QueryBoundary } from './states';

function ColorField({
  mode,
  value,
  onChange,
}: Readonly<{ mode: 'light' | 'dark'; value: string; onChange: (value: string) => void }>) {
  const t = useText();
  const label = t(mode === 'light' ? 'brandingLight' : 'brandingDark');
  const valid = readableAccent(mode, value);
  const id = `branding-${mode}`;
  const errorId = `${id}-error`;
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm" htmlFor={id}>
        {label}
      </label>
      <div className="flex items-center gap-2">
        <Input
          type="color"
          value={isBrandColor(value) ? value : brandingPresets[0][`${mode}_primary`]}
          onChange={(event) => {
            onChange(event.target.value);
          }}
          aria-label={t('brandingColorPicker', { label })}
          className="w-14 shrink-0 cursor-pointer p-1"
        />
        <Input
          id={id}
          value={value}
          onChange={(event) => {
            onChange(event.target.value.toLowerCase());
          }}
          pattern="#[0-9a-f]{6}"
          required
          maxLength={7}
          spellCheck={false}
          autoComplete="off"
          className="font-mono"
          aria-invalid={!valid}
          aria-describedby={valid ? 'branding-color-hint' : `branding-color-hint ${errorId}`}
        />
      </div>
      {!valid ? (
        <p id={errorId} className="text-sm text-danger">
          {t(
            !isBrandColor(value)
              ? 'brandingColorInvalid'
              : mode === 'light'
                ? 'brandingLightContrast'
                : 'brandingDarkContrast',
          )}
        </p>
      ) : null}
    </div>
  );
}

interface ImageDraft {
  data?: string;
  error?: boolean;
  loading?: boolean;
}

function imageUrl(draft: ImageDraft, current: string) {
  if (draft.data === undefined) return current;
  return draft.data ? `data:image/png;base64,${draft.data}` : defaultLogo;
}

function ImageField({
  kind,
  current,
  custom,
  draft,
  change,
}: Readonly<{
  kind: 'logo' | 'favicon';
  current: string;
  custom: boolean;
  draft: ImageDraft;
  change: (draft: ImageDraft) => void;
}>) {
  const t = useText();
  const input = useRef<HTMLInputElement>(null);
  const revision = useRef(0);
  const label = t(kind === 'logo' ? 'brandingLogo' : 'brandingFavicon');
  const id = `branding-${kind}`;
  function choose(file: File) {
    const request = ++revision.current;
    if (file.type !== 'image/png' || file.size > 262144 || !file.size) {
      change({ error: true });
      return;
    }
    change({ loading: true });
    const reader = new FileReader();
    const fail = () => {
      if (request === revision.current) change({ error: true });
    };
    reader.onerror = fail;
    reader.onload = () => {
      if (typeof reader.result !== 'string') {
        fail();
        return;
      }
      const data = reader.result.split(',')[1];
      if (!data || data.length < 32 || !data.startsWith('iVBORw0KGgo')) {
        fail();
        return;
      }
      const header = atob(data.slice(0, 32));
      const view = new DataView(Uint8Array.from(header, (c) => c.charCodeAt(0)).buffer);
      const width = view.getUint32(16),
        height = view.getUint32(20);
      if (!width || !height || width > 1024 || height > 1024 || width * height > 1000000) {
        fail();
        return;
      }
      const image = new Image();
      image.onerror = fail;
      image.onload = () => {
        if (request === revision.current) change({ data });
      };
      image.src = reader.result;
    };
    reader.readAsDataURL(file);
  }
  return (
    <div className="min-w-0 space-y-2">
      <label htmlFor={id} className="text-sm font-medium">
        {label}
      </label>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <div className="grid size-14 shrink-0 place-items-center rounded-md border bg-muted/40">
          <img
            alt=""
            src={imageUrl(draft, current)}
            className={kind === 'logo' ? 'size-10 object-contain' : 'size-6 object-contain'}
          />
        </div>
        <input
          id={id}
          hidden
          type="file"
          ref={input}
          accept="image/png"
          onChange={(event) => {
            const file = event.target.files?.[0];
            event.target.value = '';
            if (file) choose(file);
          }}
        />
        <Button
          variant="outline"
          type="button"
          aria-label={`${t('brandingUpload')}: ${label}`}
          onClick={() => input.current?.click()}
        >
          <Upload />
          {t('brandingUpload')}
        </Button>
        {custom || draft.data !== undefined || draft.error || draft.loading ? (
          <Button
            type="button"
            variant="ghost"
            onClick={() => {
              revision.current++;
              change(draft.data !== undefined || draft.error || draft.loading ? {} : { data: '' });
            }}
          >
            {t(
              draft.data !== undefined || draft.error || draft.loading
                ? 'brandingUndo'
                : 'brandingRemove',
            )}
          </Button>
        ) : null}
      </div>
      {draft.error && (
        <p role="alert" className="text-sm text-danger">
          {t('brandingFileInvalid')}
        </p>
      )}
    </div>
  );
}

function BrandingForm({ branding }: Readonly<{ branding: Branding }>) {
  const t = useText();
  const client = useQueryClient();
  const [colors, setColors] = useState<BrandingColors>({
    light_primary: branding.light_primary,
    dark_primary: branding.dark_primary,
  });
  const preset = selectedBrandingPreset(colors);
  const [logo, setLogo] = useState<ImageDraft>({});
  const [favicon, setFavicon] = useState<ImageDraft>({});
  const invalid =
    [logo, favicon].some((image) => image.error === true || image.loading === true) ||
    !readableAccent('light', colors.light_primary) ||
    !readableAccent('dark', colors.dark_primary);
  const save = useMutation({
    onMutate: () => client.cancelQueries({ queryKey: ['branding'] }),
    mutationFn: async (reset: boolean) => {
      if (reset) return api.resetBranding();
      const body: BrandingInput = { ...colors };
      if (logo.data !== undefined) body.logo_base64 = logo.data;
      if (favicon.data !== undefined) body.favicon_base64 = favicon.data;
      return api.putBranding(body);
    },
    onSuccess: async (saved) => {
      await client.cancelQueries({ queryKey: ['branding'] });
      client.setQueryData(['branding'], saved);
      toast.success(t('brandingSaved'));
    },
    onSettled: () => client.invalidateQueries({ queryKey: ['branding'] }),
  });
  return (
    <form
      className="flex flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        if (!invalid && !save.isPending) save.mutate(false);
      }}
    >
      <fieldset disabled={save.isPending} className="flex min-w-0 flex-col gap-5">
        <p className="text-sm text-muted-foreground" id="branding-palette-hint">
          {t('brandingPaletteHint')}
        </p>
        <fieldset className="min-w-0" aria-describedby="branding-palette-hint">
          <legend className="mb-3 flex w-full flex-wrap items-center justify-between gap-2 text-sm">
            <span className="font-medium">{t('brandingPalette')}</span>
            <span className="text-muted-foreground">
              {preset ? t(preset.label) : t('brandingCustom')}
            </span>
          </legend>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-6">
            {brandingPresets.map((option) => (
              <div key={option.id} className="relative min-w-0">
                <input
                  id={`branding-palette-${option.id}`}
                  type="radio"
                  name="branding-palette"
                  value={option.id}
                  checked={preset?.id === option.id}
                  className="peer absolute inset-0 z-10 size-full cursor-pointer opacity-0 disabled:cursor-not-allowed"
                  onChange={() => {
                    setColors({
                      light_primary: option.light_primary,
                      dark_primary: option.dark_primary,
                    });
                  }}
                />
                <span className="flex min-h-11 min-w-0 items-center gap-2 rounded-md border border-input px-2 py-2 transition-colors hover:bg-accent/50 peer-checked:border-primary peer-checked:bg-accent peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-ring peer-disabled:cursor-not-allowed peer-disabled:opacity-50">
                  <span className="flex shrink-0 items-center -space-x-1.5" aria-hidden="true">
                    <span
                      className="size-5 rounded-full border border-border"
                      style={{ backgroundColor: option.light_primary }}
                    />
                    <span
                      className="size-5 rounded-full border border-border"
                      style={{ backgroundColor: option.dark_primary }}
                    />
                  </span>
                  <label
                    htmlFor={`branding-palette-${option.id}`}
                    className="min-w-0 wrap-anywhere text-sm font-medium"
                  >
                    {t(option.label)}
                  </label>
                  {preset?.id === option.id ? (
                    <Check aria-hidden="true" className="ml-auto size-4 shrink-0" />
                  ) : null}
                </span>
              </div>
            ))}
          </div>
        </fieldset>
        <div className="flex flex-col gap-2">
          <div className="grid gap-4 sm:grid-cols-2">
            {(['light', 'dark'] as const).map((mode) => (
              <ColorField
                key={mode}
                mode={mode}
                value={colors[`${mode}_primary`]}
                onChange={(value) => {
                  setColors((current) => ({ ...current, [`${mode}_primary`]: value }));
                }}
              />
            ))}
          </div>
          <p id="branding-color-hint" className="text-xs text-muted-foreground">
            {t('brandingColorHint')}
          </p>
        </div>
        <fieldset className="min-w-0 border-t pt-3">
          <legend className="sr-only">{t('brandingImages')}</legend>
          <div className="grid gap-4 sm:grid-cols-2">
            <ImageField
              kind="logo"
              current={branding.logo_url}
              custom={branding.custom_logo}
              draft={logo}
              change={setLogo}
            />
            <ImageField
              kind="favicon"
              current={branding.favicon_url}
              custom={branding.custom_favicon}
              draft={favicon}
              change={setFavicon}
            />
          </div>
          <p className="mt-2 text-xs text-muted-foreground">{t('brandingLogoHint')}</p>
        </fieldset>
        <BrandingPreview
          colors={colors}
          logo={imageUrl(logo, branding.logo_url)}
          favicon={imageUrl(favicon, branding.favicon_url)}
        />
      </fieldset>
      {save.isError ? (
        <p role="alert" className="text-sm text-danger">
          {t('brandingInvalid')}
        </p>
      ) : null}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" disabled={save.isPending || invalid}>
          {save.isPending ? (
            <LoaderCircle className="size-4 animate-spin" aria-hidden="true" />
          ) : null}
          {t(save.isPending ? 'brandingSaving' : 'brandingSave')}
        </Button>
        <Button
          type="button"
          variant="outline"
          disabled={save.isPending}
          onClick={() => {
            if (window.confirm(t('brandingResetConfirm'))) save.mutate(true);
          }}
        >
          {t('brandingReset')}
        </Button>
      </div>
    </form>
  );
}

export function BrandingSettings() {
  const query = useBranding();
  return (
    <div className="flex flex-col gap-4">
      <QueryBoundary query={query} rows={3}>
        {(branding) => <BrandingForm key={branding.version} branding={branding} />}
      </QueryBoundary>
    </div>
  );
}
