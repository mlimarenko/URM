import type { BrandingInput } from '@/api';
import type { MessageKey } from '@/i18n/messages';

export type BrandingColors = Pick<BrandingInput, 'light_primary' | 'dark_primary'>;

// Presets are recipes for the existing API fields, not a second saved theme.
export const brandingPresets = [
  { id: 'graphite', label: 'brandingGraphite', light_primary: '#171717', dark_primary: '#ededed' },
  { id: 'ocean', label: 'brandingOcean', light_primary: '#0369a1', dark_primary: '#7dd3fc' },
  { id: 'forest', label: 'brandingForest', light_primary: '#047857', dark_primary: '#6ee7b7' },
  { id: 'plum', label: 'brandingPlum', light_primary: '#7e22ce', dark_primary: '#d8b4fe' },
  { id: 'sunset', label: 'brandingSunset', light_primary: '#9a3412', dark_primary: '#fdba74' },
  { id: 'rose', label: 'brandingRose', light_primary: '#be185d', dark_primary: '#f9a8d4' },
] as const satisfies readonly (BrandingColors & { id: string; label: MessageKey })[];

export function selectedBrandingPreset(colors: BrandingColors) {
  return brandingPresets.find(
    (preset) =>
      preset.light_primary === colors.light_primary.toLowerCase() &&
      preset.dark_primary === colors.dark_primary.toLowerCase(),
  );
}

export function isBrandColor(value: string): boolean {
  return /^#[0-9a-f]{6}$/i.test(value);
}

/** Preview only; the API still validates contrast and owns saved foregrounds. */
export function brandColorForeground(color: string): string | undefined {
  if (!isBrandColor(color)) return undefined;
  return luminance(color) > 0.179 ? '#000000' : '#ffffff';
}

function luminance(color: string, surface?: number) {
  return (
    [
      [1, 0.2126],
      [3, 0.7152],
      [5, 0.0722],
    ] as const
  ).reduce((sum, [offset, weight]) => {
    const channel = Number.parseInt(color.slice(offset, offset + 2), 16) / 255;
    const value = surface === undefined ? channel : channel * 0.9 + surface * 0.1;
    const linear = value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
    return sum + linear * weight;
  }, 0);
}

export function readableAccent(mode: 'light' | 'dark', color: string) {
  if (!isBrandColor(color)) return false;
  return mode === 'light'
    ? (luminance('#f5f5f5') + 0.05) / (luminance(color) + 0.05) >= 4.5 &&
        1.05 / (luminance(color, 1) + 0.05) >= 4.5
    : (luminance(color) + 0.05) / (luminance('#262626') + 0.05) >= 4.5 &&
        (luminance(color, 0) + 0.05) / 0.05 >= 4.5;
}

/** Cached accent pairs let the boot script paint the stored branding before the API answers. */
export const BRANDING_STORAGE_KEY = 'urm.branding.colors';

export function cacheBrandingColors(
  colors: BrandingColors & {
    light_foreground: string;
    dark_foreground: string;
  },
): void {
  try {
    window.localStorage.setItem(
      BRANDING_STORAGE_KEY,
      JSON.stringify({
        light: colors.light_primary,
        lightForeground: colors.light_foreground,
        dark: colors.dark_primary,
        darkForeground: colors.dark_foreground,
      }),
    );
  } catch {
    // A disabled storage quota must not break the session.
  }
}
