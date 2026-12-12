import { Link } from '@tanstack/react-router';
import { useText } from '@/i18n/messages';

const TABS = [
  { to: '/processes', labelKey: 'catalogTabProcesses', exact: true },
  { to: '/processes/catalog/forms', labelKey: 'catalogTabForms', exact: false },
] as const;

/** Общие вкладки каталога: «Процессы» и «Формы» на обеих страницах. */
export function CatalogTabs() {
  const t = useText();
  return (
    <nav
      aria-label={t('catalogTabsAria')}
      className="mb-3 flex min-w-0 flex-wrap gap-1 border-b border-border"
    >
      {TABS.map((tab) => (
        <Link
          key={tab.to}
          to={tab.to}
          activeOptions={{ exact: tab.exact, includeSearch: false }}
          className="-mb-px border-b-2 border-transparent px-3 py-2 text-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring data-[status=active]:border-primary data-[status=active]:font-medium data-[status=active]:text-foreground"
        >
          {t(tab.labelKey)}
        </Link>
      ))}
    </nav>
  );
}

/** Distinguish explicit library reuse from the process-owned form editor. */
export function CatalogScopeNote() {
  const t = useText();
  return (
    <p className="mb-3 rounded-md border border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground">
      {t('formsScopeNote')}
    </p>
  );
}
