/** Presentation only: the full external identifier remains the operation target. */
export function directoryLabel(
  name: string | null | undefined,
  externalId: string | null,
  locatorDn: string | null = null,
): string {
  if (name && name !== externalId && name !== locatorDn) return name;
  const identifier = (name && name === locatorDn ? locatorDn : externalId) ?? locatorDn;
  if (!identifier) return '—';
  // Read a single-valued RFC 4514 RDN, not an arbitrary comma-separated label.
  // Multi-valued or binary RDNs stay intact rather than guessing a human name.
  const attribute = /^(?:[a-z][a-z\d-]*|\d+(?:\.\d+)+)=/i.exec(identifier)?.[0];
  if (!attribute) return identifier;
  const match = /^((?:\\(?:[a-f\d]{2}|[ #",+;<=>\\])|[^,+"\\;<>])*)(?:,|$)/i.exec(
    identifier.slice(attribute.length),
  );
  const value = match?.[1];
  if (!value || value.startsWith('#')) return identifier;
  try {
    return value.replace(
      /(?:\\[a-f\d]{2})+|\\([ #",+;<=>\\])/gi,
      (escaped: string, literal: string | undefined) => {
        if (literal) return literal;
        const bytes = escaped.match(/[a-f\d]{2}/gi)?.map((hex) => Number.parseInt(hex, 16)) ?? [];
        return new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array(bytes));
      },
    );
  } catch {
    return identifier;
  }
}
