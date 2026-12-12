/** `mail.*` accepts any `mail.<provider>`; a concrete kind compares exactly. */
export function sourceKindMatches(expected: string, actual: string): boolean {
  const prefix = expected.endsWith('.*') ? expected.slice(0, -1) : null;
  return prefix ? actual.startsWith(prefix) && actual.length > prefix.length : expected === actual;
}
