import { useEffect, useState } from 'react';

/** Narrow-screen media query: below 1024px the inspector moves into a sheet. */
const NARROW_QUERY = '(max-width: 1023px)';

/** Tracks whether the viewport is narrower than 1024px, live. */
export function useNarrowLayout(): boolean {
  const [narrow, setNarrow] = useState(() =>
    typeof window === 'undefined' ? false : window.matchMedia(NARROW_QUERY).matches,
  );

  useEffect(() => {
    const query = window.matchMedia(NARROW_QUERY);
    const update = (event: MediaQueryListEvent | MediaQueryList) => {
      setNarrow(event.matches);
    };

    update(query);
    query.addEventListener('change', update);
    return () => {
      query.removeEventListener('change', update);
    };
  }, []);

  return narrow;
}
