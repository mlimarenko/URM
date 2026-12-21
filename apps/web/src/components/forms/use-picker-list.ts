import { useEffect, useState } from 'react';
import { useInfiniteQuery } from '@tanstack/react-query';

const PICKER_PAGE_SIZE = 100;

export function usePickerList<T>(
  query: string,
  key: string[],
  load: (params: {
    q?: string;
    limit: number;
    offset: number;
  }) => Promise<{ items: T[]; total: number }>,
  enabled: boolean,
  minLength = 1,
) {
  const trimmed = query.trim();
  const [debounced, setDebounced] = useState(trimmed);
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebounced(trimmed);
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [trimmed]);
  const tooShort = trimmed.length > 0 && trimmed.length < minLength;
  const waiting = trimmed !== debounced;
  const result = useInfiniteQuery({
    queryKey: [...key, debounced],
    initialPageParam: 0,
    queryFn: ({ pageParam }) =>
      load({
        ...(debounced ? { q: debounced } : {}),
        limit: PICKER_PAGE_SIZE,
        offset: pageParam,
      }),
    getNextPageParam: (last, pages) => {
      const count = pages.reduce((sum, page) => sum + page.items.length, 0);
      return last.items.length > 0 && count < last.total ? count : undefined;
    },
    enabled: enabled && !tooShort && !waiting,
    retry: false,
  });
  return {
    ...result,
    items: tooShort || waiting ? [] : (result.data?.pages.flatMap((page) => page.items) ?? []),
    tooShort,
    waiting,
  };
}
