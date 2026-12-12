import { expect, it } from 'vitest';
import {
  brandColorForeground,
  brandingPresets,
  isBrandColor,
  selectedBrandingPreset,
} from './branding';

function luminance(hex: string, surface?: number) {
  return (
    [
      [1, 0.2126],
      [3, 0.7152],
      [5, 0.0722],
    ] as const
  ).reduce((sum, [offset, weight]) => {
    let channel = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    if (surface !== undefined) channel = channel * 0.9 + surface * 0.1;
    const linear = channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
    return sum + linear * weight;
  }, 0);
}

it.each(brandingPresets)('$id satisfies API contrast bounds including button hover', (preset) => {
  expect(isBrandColor(preset.light_primary)).toBe(true);
  expect(isBrandColor(preset.dark_primary)).toBe(true);
  expect(
    (luminance('#f5f5f5') + 0.05) / (luminance(preset.light_primary) + 0.05),
  ).toBeGreaterThanOrEqual(4.5);
  expect(
    (luminance(preset.dark_primary) + 0.05) / (luminance('#262626') + 0.05),
  ).toBeGreaterThanOrEqual(4.5);
  expect(1.05 / (luminance(preset.light_primary, 1) + 0.05)).toBeGreaterThanOrEqual(4.5);
  expect((luminance(preset.dark_primary, 0) + 0.05) / 0.05).toBeGreaterThanOrEqual(4.5);
  expect(brandColorForeground(preset.light_primary)).toBe('#ffffff');
  expect(brandColorForeground(preset.dark_primary)).toBe('#000000');
});

it('matches both colors, ignoring only hex case, rather than inventing a saved preset', () => {
  expect(selectedBrandingPreset({ light_primary: '#0369A1', dark_primary: '#7DD3FC' })?.id).toBe(
    'ocean',
  );
  expect(
    selectedBrandingPreset({ light_primary: '#0369a1', dark_primary: '#ededed' }),
  ).toBeUndefined();
});

it.each(['', '#123', '#zzzzzz', 'red', '#123456;'])(
  'never emits preview colors for invalid input %s',
  (value) => {
    expect(isBrandColor(value)).toBe(false);
    expect(brandColorForeground(value)).toBeUndefined();
  },
);
