import { useRef, useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Check, ChevronDown, LoaderCircle } from 'lucide-react';
import { toast } from 'sonner';
import { api, type Branding, type BrandingInput } from '@/api';
import { useBranding } from '@/hooks/use-branding';
import { useText } from '@/i18n/messages';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  brandingPresets,
  isBrandColor,
  selectedBrandingPreset,
  type BrandingColors,
} from '@/theme/branding';
import { BrandingPreview } from './branding-preview';
import { QueryBoundary } from './states';

function ColorField({
  mode,
  value,
  onChange,
}: Readonly<{ mode: 'light' | 'dark'; value: string; onChange: (value: string) => void }>) {
  const t = useText();
  const label = t(mode === 'light' ? 'brandingLight' : 'brandingDark');
  const valid = isBrandColor(value);
  const id = `branding-${mode}`;
  const errorId = `${id}-error`;
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <label className="text-sm" htmlFor={id}>
        {label}
      </label>
      <div className="flex items-center gap-2">
        {valid ? (
          <Input
            type="color"
            value={value}
            onChange={(event) => {
              onChange(event.target.value);
            }}
            aria-label={t('brandingColorPicker', { label })}
            className="w-12 shrink-0 cursor-pointer p-1"
          />
        ) : (
          <span
            className="grid size-9 shrink-0 place-items-center rounded-md border text-muted-foreground"
            aria-hidden="true"
          >
            —
          </span>
        )}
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
          {t('brandingColorInvalid')}
        </p>
      ) : null}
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
  const [customOpen, setCustomOpen] = useState(!preset);
  const [fileError, setFileError] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  const save = useMutation({
    onMutate: () => client.cancelQueries({ queryKey: ['branding'] }),
    mutationFn: async (reset: boolean) => {
      if (reset) return api.resetBranding();
      const body: BrandingInput = { ...colors };
      const logo = file.current?.files?.[0];
      if (logo) {
        if (logo.type !== 'image/png' || logo.size > 262_144) throw new Error('invalid image');
        const bytes = new Uint8Array(await logo.arrayBuffer());
        body.logo_base64 = btoa(Array.from(bytes, (byte) => String.fromCodePoint(byte)).join(''));
      }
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
      onInvalidCapture={(event) => {
        const details =
          event.target instanceof HTMLElement ? event.target.closest('details') : null;
        if (details) {
          details.open = true;
          setCustomOpen(true);
        }
      }}
      onSubmit={(event) => {
        event.preventDefault();
        save.mutate(false);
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
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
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
                    setCustomOpen(false);
                  }}
                />
                <span className="flex min-w-0 flex-col gap-3 rounded-lg border border-input p-3 transition-colors hover:bg-accent/50 peer-checked:border-primary peer-checked:bg-accent peer-focus-visible:outline-2 peer-focus-visible:outline-offset-2 peer-focus-visible:outline-ring peer-disabled:cursor-not-allowed peer-disabled:opacity-50">
                  <span className="flex items-center gap-1.5" aria-hidden="true">
                    <span
                      className="size-6 rounded-full border border-border"
                      style={{ backgroundColor: option.light_primary }}
                    />
                    <span
                      className="size-6 rounded-full border border-border"
                      style={{ backgroundColor: option.dark_primary }}
                    />
                    <span className="ml-auto flex size-5 items-center justify-center rounded-full bg-background text-foreground">
                      {preset?.id === option.id ? <Check className="size-3.5" /> : null}
                    </span>
                  </span>
                  <label htmlFor={`branding-palette-${option.id}`} className="text-sm font-medium">
                    {t(option.label)}
                  </label>
                </span>
              </div>
            ))}
          </div>
        </fieldset>
        <BrandingPreview colors={colors} logo={branding.logo_url} />
        <details
          open={customOpen}
          onToggle={(event) => {
            setCustomOpen(event.currentTarget.open);
          }}
          className="group border-y py-3"
        >
          <summary className="flex cursor-pointer list-none items-center justify-between gap-2 text-sm font-medium [&::-webkit-details-marker]:hidden">
            {t('brandingCustomize')}
            <ChevronDown
              className="size-4 shrink-0 transition-transform group-open:rotate-180 motion-reduce:transition-none"
              aria-hidden="true"
            />
          </summary>
          <div className="flex flex-col gap-3 pt-4">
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
        </details>
        <div className="flex min-w-0 items-center gap-4">
          <img src={branding.logo_url} alt="" className="size-12 shrink-0 object-contain" />
          <div className="flex min-w-0 flex-1 flex-col gap-2">
            <label className="text-sm font-medium" htmlFor="branding-logo">
              {t('brandingLogo')}
            </label>
            <Input
              id="branding-logo"
              ref={file}
              type="file"
              accept="image/png"
              aria-describedby="branding-logo-hint"
              onChange={() => {
                const logo = file.current?.files?.[0];
                setFileError(!!logo && (logo.type !== 'image/png' || logo.size > 262_144));
              }}
            />
            <p id="branding-logo-hint" className="text-xs text-muted-foreground">
              {t('brandingLogoHint')}
            </p>
          </div>
        </div>
      </fieldset>
      {fileError || save.isError ? (
        <p role="alert" className="text-sm text-danger">
          {t('brandingInvalid')}
        </p>
      ) : null}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" disabled={save.isPending || fileError}>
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
