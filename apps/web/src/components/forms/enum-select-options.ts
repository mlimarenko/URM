/** Keep an out-of-list saved value visible and selectable, as the native control did. */
export function optionsWithCurrent({
  choices,
  current,
  labels,
}: Readonly<{
  choices: readonly string[];
  current: string;
  labels?: readonly string[] | undefined;
}>): Readonly<{ options: string[]; labels: string[] }> {
  const titles = choices.map((choice, index) => labels?.[index] ?? choice);
  return current !== '' && !choices.includes(current)
    ? { options: [current, ...choices], labels: [current, ...titles] }
    : { options: [...choices], labels: titles };
}
