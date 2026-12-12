import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { graphDiagnosticLabel } from './vocabulary';

describe('graph diagnostic vocabulary', () => {
  it('covers every code in the validator parity contract in both languages', () => {
    const fixture = JSON.parse(
      readFileSync('../worker/tests/fixtures/graph_diagnostics.json', 'utf8'),
    ) as { cases: { code: string | null }[] };
    const codes = new Set(fixture.cases.flatMap((c) => (c.code ? [c.code] : [])));
    for (const language of ['ru', 'en'] as const) {
      for (const code of codes) {
        expect(graphDiagnosticLabel(code, language), code).not.toBe(
          graphDiagnosticLabel('unknown-code', language),
        );
        expect(graphDiagnosticLabel(code, language), code).not.toBe(code);
      }
    }
  });
  it('handles unknown and inherited names with a safe localized message', () => {
    expect(graphDiagnosticLabel('constructor')).toBe('Проверьте параметры выбранного блока.');
  });
});
