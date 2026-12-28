import { useLayoutEffect, useState, type RefObject } from 'react';

/** Narrow-screen media query: below 1024px the inspector moves into a sheet. */
const NARROW_QUERY = '(max-width: 1023px)';

/** Reserve 20rem for the canvas beside the 20rem inspector and 14rem palette. */
export function useNarrowLayout(workspace: RefObject<HTMLDivElement | null>) {
  const [narrow, setNarrow] = useState(() =>
    typeof window === 'undefined' ? false : window.matchMedia(NARROW_QUERY).matches,
  );
  const [paletteDialog, setPaletteDialog] = useState(narrow);

  useLayoutEffect(() => {
    const element = workspace.current;
    if (!element) return;
    const query = window.matchMedia(NARROW_QUERY);
    const update = (event: MediaQueryListEvent | MediaQueryList) => {
      const width =
        element.clientWidth /
          Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
      setNarrow(event.matches || (width > 0 && width < 40));
      setPaletteDialog(event.matches || (width > 0 && width < 54));
    };

    const measure = () => {
      update(query);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    measure();
    query.addEventListener('change', update);
    return () => {
      observer.disconnect();
      query.removeEventListener('change', update);
    };
  }, [workspace]);

  return { narrow, paletteDialog };
}
