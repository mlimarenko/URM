import { describe, expect, it } from 'vitest';
import { isSourceId } from './sourceOptions';

describe('isSourceId', () => {
  it('accepts a source identifier', () => {
    expect(isSourceId('304c7247-1bfb-49bb-a371-12d92638be07')).toBe(true);
    expect(isSourceId('304C7247-1BFB-49BB-A371-12D92638BE07')).toBe(true);
  });

  it('refuses a name, an empty value or a foreign type', () => {
    expect(isSourceId('e2e.people.secondary')).toBe(false);
    expect(isSourceId('304c7247-1bfb-49bb-a371')).toBe(false);
    expect(isSourceId('')).toBe(false);
    expect(isSourceId(undefined)).toBe(false);
    expect(isSourceId(42)).toBe(false);
  });
});
