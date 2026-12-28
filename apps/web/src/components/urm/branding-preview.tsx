import type { CSSProperties } from 'react';
import { Moon, Sun } from 'lucide-react';
import { useText } from '@/i18n/messages';
import { brandColorForeground, type BrandingColors } from '@/theme/branding';

export function BrandingPreview({
  colors,
  logo,
  favicon,
}: Readonly<{ colors: BrandingColors; logo: string; favicon: string }>) {
  const t = useText();
  return (
    <section className="flex flex-col gap-3" aria-labelledby="branding-preview-title">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <h3 id="branding-preview-title" className="text-sm font-medium">
          {t('brandingPreview')}
        </h3>
        <span className="text-xs text-muted-foreground">{t('brandingPreviewHint')}</span>
      </div>
      <div className="grid gap-3 sm:grid-cols-2">
        {(['light', 'dark'] as const).map((mode) => {
          const color = colors[`${mode}_primary`];
          const foreground = brandColorForeground(color);
          const Icon = mode === 'light' ? Sun : Moon;
          return (
            <div
              key={mode}
              className={`${mode} min-w-0 overflow-hidden rounded-lg border bg-background text-foreground`}
              style={
                foreground
                  ? ({ '--primary': color, '--primary-foreground': foreground } as CSSProperties)
                  : undefined
              }
              aria-label={t(mode === 'light' ? 'brandingPreviewLight' : 'brandingPreviewDark')}
            >
              <div className="flex flex-wrap items-center gap-2 border-b bg-muted/50 px-4 py-2 text-xs">
                <img src={favicon} alt="" className="size-4 object-contain" />
                <span className="mr-auto">URM Console</span>
                <Icon className="size-3.5" aria-hidden="true" />
                {t(mode === 'light' ? 'brandingLightMode' : 'brandingDarkMode')}
              </div>
              <div className="flex gap-4 p-4">
                <div
                  className="flex w-10 shrink-0 flex-col items-center gap-3 rounded-md bg-muted py-2"
                  aria-hidden="true"
                >
                  <img src={logo} alt="" className="size-6 object-contain" />
                  <span className="h-1.5 w-5 rounded-full bg-primary" />
                  <span className="h-1.5 w-5 rounded-full bg-foreground/15" />
                  <span className="h-1.5 w-5 rounded-full bg-foreground/15" />
                </div>
                <div className="flex min-w-0 flex-1 flex-col items-start gap-3">
                  <div className="flex w-full flex-col gap-2" aria-hidden="true">
                    <span className="h-2 w-3/4 rounded-full bg-muted" />
                    <span className="h-2 w-full rounded-full bg-muted" />
                  </div>
                  <span className="max-w-full rounded-md bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground wrap-anywhere">
                    {t('brandingPreviewAction')}
                  </span>
                </div>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
