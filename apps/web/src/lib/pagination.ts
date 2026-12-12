export const DEFAULT_PAGE_SIZE = 25;
export const PAGE_SIZES = [25, 50, 100] as const;

/** URL search state is not a page until it is a positive safe integer. */
export function pageFromSearch(value: unknown): number | undefined {
  if (typeof value !== 'number' && typeof value !== 'string') return undefined;
  const page = Number(value);
  return Number.isSafeInteger(page) && page > 1 ? page : undefined;
}

export function pageSizeFromSearch(
  value: unknown,
  choices: readonly number[] = PAGE_SIZES,
): number {
  const number = Number(value);
  return choices.includes(number) ? number : DEFAULT_PAGE_SIZE;
}

/** First, last and neighbouring pages with smart ellipsis gaps; 1-based page numbers. */
export function pageButtons(current: number, count: number): (number | 'start-gap' | 'end-gap')[] {
  if (count <= 0) return [];
  if (count <= 7) return Array.from({ length: count }, (_, index) => index + 1);
  const centre = Math.max(1, Math.min(current, count));
  const start = Math.max(2, Math.min(centre - 1, count - 3));
  const end = Math.min(count - 1, Math.max(centre + 1, 4));
  return [
    1,
    ...(start > 2 ? ['start-gap' as const] : []),
    ...Array.from({ length: end - start + 1 }, (_, index) => start + index),
    ...(end < count - 1 ? ['end-gap' as const] : []),
    count,
  ];
}
