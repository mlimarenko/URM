import { describe, expect, it } from 'vitest';
import { nodeDisplayLabel, nodeNameError } from './node-label';

describe('node labels', () => {
  it('uses literal names or readable type labels, never identifiers', () => {
    expect(nodeDisplayLabel({ id: 'opaque', type: 'action' })).toBe('Действие');
    expect(nodeDisplayLabel({ id: 'opaque', type: 'action', name: 'Почта {{ form.name }}' })).toBe(
      'Почта {{ form.name }}',
    );
  });

  it('validates Unicode length and control characters while allowing removal', () => {
    expect(nodeNameError('')).toBeNull();
    expect(nodeNameError('  ')).toBe('empty');
    expect(nodeNameError('📬'.repeat(160))).toBeNull();
    expect(nodeNameError('📬'.repeat(161))).toBe('tooLong');
    for (const control of ['\n', '\r', '\t', '\u007f', '\u0085']) {
      expect(nodeNameError(`Почта${control}создать`)).toBe('control');
    }
  });
});
