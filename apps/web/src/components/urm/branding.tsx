import { useEffect } from 'react';
import { useBranding } from '@/hooks/use-branding';
import { cacheBrandingColors } from '@/theme/branding';

/** One public query serves login, navigation and the browser icon. */
export function BrandingSync() {
  const { data } = useBranding();
  useEffect(() => {
    for (const node of document.head.querySelectorAll('style[data-urm-branding-boot]')) {
      node.remove();
    }
    if (!data) return;
    cacheBrandingColors(data);
  }, [data]);
  if (!data) return null;
  return (
    <>
      <style
        data-urm-branding
      >{`:root { --primary: ${data.light_primary}; --primary-foreground: ${data.light_foreground}; }
        :root.dark { --primary: ${data.dark_primary}; --primary-foreground: ${data.dark_foreground}; }`}</style>
      <link rel="icon" href={data.favicon_url} />
    </>
  );
}

export function Brand({ compact = false }: Readonly<{ compact?: boolean }>) {
  const { data } = useBranding();
  return (
    <span className="inline-flex min-w-0 items-center gap-2">
      {data ? <img src={data.logo_url} alt="" className="size-8 shrink-0 object-contain" /> : null}
      {compact ? <span className="sr-only">URM Console</span> : <span>URM Console</span>}
    </span>
  );
}
