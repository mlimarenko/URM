/**
 * Stable id for a field's diagnostics list, so the input can point at it with
 * `aria-describedby`. The path is sanitised to an HTML-safe token.
 */
export function fieldErrorId(nodeId: string, path: string): string {
  return `inspector-error-${encodeURIComponent(JSON.stringify([nodeId, path]))}`;
}
