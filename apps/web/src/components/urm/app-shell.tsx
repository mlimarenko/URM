import { Fragment, lazy, Suspense, useEffect, useState, type ReactNode } from 'react';
import { Link, useRouterState } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  BookText,
  ChevronDown,
  ArrowLeft,
  FileKey,
  FolderGit2,
  GitBranch,
  History,
  Languages,
  LayoutDashboard,
  LogOut,
  Menu,
  Moon,
  Sun,
  PlayCircle,
  ScrollText,
  Search,
  Settings,
  Users,
  Bell,
} from 'lucide-react';
import { api } from '@/api';
import { canOpenSection, navigation, navigationGroups, type SectionPath } from '@/navigation';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { useSession } from '@/hooks/use-session';
import { roleLabel } from '@/lib/vocabulary';
import { cn } from '@/lib/utils';
import { Button } from '@/components/ui/button';
import { DialogTrigger } from '@/components/ui/dialog';
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
} from '@/components/ui/dropdown-menu';
import { useTheme } from '@/theme/context';
import { Brand } from './branding';
import {
  Sheet,
  SheetContent,
  SheetTitle,
  SheetTrigger,
  SheetDescription,
} from '@/components/ui/sheet';
import { CommandPalette } from './command-palette';
import { MOCKS_ENABLED } from '@/lib/mock-flag';

const DevPanel = lazy(() => import('./dev-panel').then((module) => ({ default: module.DevPanel })));

const repository = 'https://github.com/mlimarenko/URM';
const releaseInterval = 12 * 60 * 60 * 1000;
const footerLink =
  'inline-flex min-h-6 items-center justify-center gap-1 rounded-sm px-1.5 py-0.5 pointer-coarse:px-2 hover:bg-muted hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring focus-visible:outline-offset-2';

async function latestRelease({ signal }: { signal: AbortSignal }) {
  const response = await fetch('https://api.github.com/repos/mlimarenko/URM/releases/latest', {
    credentials: 'omit',
    referrerPolicy: 'no-referrer',
    signal,
  });
  if (!response.ok) return null;
  const release: unknown = await response.json();
  if (
    !release ||
    typeof release !== 'object' ||
    !('tag_name' in release) ||
    typeof release.tag_name !== 'string'
  )
    return null;
  return /^v?\d+\.\d+\.\d+$/.test(release.tag_name) ? release.tag_name : null;
}

function ShellFooter() {
  const { language } = useLanguage();
  const build = import.meta.env.VITE_APP_VERSION?.trim().match(/\S+/)?.[0];
  const version = useQuery({ queryKey: ['version'], queryFn: api.getVersion, enabled: !build });
  const current = (build ?? version.data?.version)?.replace(/^v/, '');
  const release = useQuery({
    queryKey: ['shell', 'latest-version'],
    queryFn: latestRelease,
    enabled: Boolean(build),
    staleTime: releaseInterval,
    refetchInterval: releaseInterval,
    retry: false,
  });
  const latest = release.data?.replace(/^v/, '');
  const newer =
    current &&
    latest &&
    !release.isError &&
    latest.localeCompare(current.split(/[+-]/)[0] ?? '', 'en', { numeric: true }) > 0;
  const divider = (
    <span aria-hidden="true" className="hidden text-input @min-[34rem]:inline">
      ·
    </span>
  );
  return (
    <footer
      data-urm-footer
      className="@container flex min-h-8 shrink-0 select-none flex-wrap items-center justify-center gap-1.5 border-t border-border px-3 py-0.5 text-[0.75rem] text-muted-foreground"
    >
      <div aria-live="polite" className="flex min-w-0 flex-wrap items-center gap-2">
        <span className="whitespace-nowrap">{current ? `v${current}` : 'URM'}</span>
        {newer && release.data && (
          <a
            className={footerLink}
            href={`${repository}/releases/tag/${release.data}`}
            target="_blank"
            rel="noreferrer"
          >
            <span className="rounded-sm bg-muted px-1.5 text-ok">
              {language === 'ru' ? 'Доступно обновление' : 'Update available'}: v{latest}
            </span>
          </a>
        )}
      </div>
      {divider}
      <a className={footerLink} href={repository} target="_blank" rel="noreferrer">
        <GitBranch size={12} aria-hidden="true" />
        GitHub
      </a>
      {divider}
      <a className={footerLink} href="/swagger.html">
        <BookText size={12} aria-hidden="true" />
        {language === 'ru' ? 'Документация API' : 'API docs'}
      </a>
    </footer>
  );
}

const SECTION_ICONS: Record<SectionPath, typeof LayoutDashboard> = {
  '/': LayoutDashboard,
  '/people': Users,
  '/processes': GitBranch,
  '/runs': PlayCircle,
  '/notifications': Bell,
  '/reports': ScrollText,
  '/audit': History,
  '/sources': FolderGit2,
  '/secrets': FileKey,
  '/settings': Settings,
};

function NavLinks({ onNavigate }: Readonly<{ onNavigate?: () => void }>) {
  const { can } = useSession();
  const { language } = useLanguage();
  const t = useText();
  const pathname = useRouterState({ select: (s) => s.location.pathname });

  const items = navigation.filter((item) => canOpenSection(item, can));

  return (
    <nav className="flex flex-col gap-1" aria-label={t('mainNavigation')}>
      {items.map((item, index) => {
        const active = item.to === '/' ? pathname === '/' : pathname.startsWith(item.to);
        const Icon = SECTION_ICONS[item.to];
        return (
          <Fragment key={item.to}>
            {item.group !== null && item.group !== items[index - 1]?.group ? (
              <p className="px-2 pb-1 pt-4 text-xs font-medium text-muted-foreground">
                {navigationGroups[item.group][language]}
              </p>
            ) : null}
            <Link
              to={item.to}
              onClick={onNavigate}
              aria-current={active ? 'page' : undefined}
              className={cn(
                'flex items-center gap-2 rounded-md px-2 py-1.5 text-sm text-sidebar-foreground transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground max-sm:min-h-11',
                active && 'bg-sidebar-accent font-medium text-sidebar-accent-foreground',
              )}
            >
              <Icon className="size-4 shrink-0" aria-hidden="true" />
              <span>{item.label[language]}</span>
            </Link>
          </Fragment>
        );
      })}
    </nav>
  );
}

function UserMenu() {
  const { me } = useSession();
  const { language, setLanguage } = useLanguage();
  const { theme, toggle } = useTheme();
  const t = useText();
  const client = useQueryClient();
  const logout = useMutation({
    mutationFn: api.logout,
    onSuccess: () => {
      client.clear();
      window.location.assign('/');
    },
  });
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="sm"
          className="h-11 min-w-0 shrink gap-1.5 px-2 text-xs sm:h-8"
        >
          <span className="max-w-28 truncate">{me?.display_name ?? '…'}</span>
          <ChevronDown className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        className="w-60 max-w-[calc(100vw-1rem)] max-h-[var(--radix-dropdown-menu-content-available-height)] overflow-y-auto"
      >
        <DropdownMenuLabel className="font-normal">
          <span className="block text-sm font-medium wrap-anywhere">{me?.display_name ?? '…'}</span>
          <span className="block text-xs text-muted-foreground">
            {me ? roleLabel(me.role, language) : ''}
          </span>
        </DropdownMenuLabel>
        <DropdownMenuSeparator />
        <DropdownMenuLabel className="flex items-center gap-2 text-xs text-muted-foreground">
          <Languages aria-hidden="true" className="size-4" />
          {t('chooseLanguage')}
        </DropdownMenuLabel>
        <DropdownMenuRadioGroup
          aria-label={t('chooseLanguage')}
          value={language}
          onValueChange={(value) => {
            if (value === 'ru' || value === 'en') setLanguage(value);
          }}
        >
          <DropdownMenuRadioItem className="min-h-11 sm:min-h-8" value="ru">
            Русский
          </DropdownMenuRadioItem>
          <DropdownMenuRadioItem className="min-h-11 sm:min-h-8" value="en">
            English
          </DropdownMenuRadioItem>
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem className="min-h-11 sm:min-h-8" onSelect={toggle}>
          {theme === 'dark' ? <Sun aria-hidden="true" /> : <Moon aria-hidden="true" />}
          {t(theme === 'dark' ? 'switchToLightTheme' : 'switchToDarkTheme')}
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          className="min-h-11 sm:min-h-8"
          disabled={logout.isPending}
          onSelect={(event) => {
            event.preventDefault();
            logout.mutate();
          }}
        >
          <LogOut aria-hidden="true" />
          {t('logout')}
        </DropdownMenuItem>
        {logout.error ? (
          <p role="alert" className="px-2 py-1 text-xs text-danger">
            {t('logoutError')}
          </p>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function isApplePlatform(): boolean {
  const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
  const platform = nav.userAgentData?.platform ?? navigator.userAgent;
  return /mac|iphone|ipad|ipod/i.test(platform);
}

export function AppShell({
  title,
  subtitle,
  actions,
  backTo,
  children,
  wide = false,
}: Readonly<{
  title: ReactNode;
  subtitle?: ReactNode | undefined;
  actions?: ReactNode | undefined;
  backTo?: SectionPath | undefined;
  children: ReactNode;
  /** Во всю ширину контента: для экранов с собственной широкой рабочей областью. */
  wide?: boolean | undefined;
}>) {
  const [mobileOpen, setMobileOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const t = useText();
  const { language } = useLanguage();

  const backLabel = navigation.find((item) => item.to === backTo)?.label[language];
  const searchShortcut = isApplePlatform()
    ? { label: '⌘K', keys: 'Meta+K' }
    : { label: 'Ctrl K', keys: 'Control+K' };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setPaletteOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
    };
  }, []);

  return (
    <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen}>
      <div className="flex h-dvh w-full overflow-hidden bg-background text-foreground">
        <a
          href="#main-content"
          className="sr-only focus:not-sr-only focus:absolute focus:top-2 focus:left-2 focus:z-50 focus:rounded-md focus:bg-background focus:px-3 focus:py-2 focus:text-sm focus:shadow"
        >
          {t('skipToContent')}
        </a>

        <aside className="hidden h-full w-56 shrink-0 flex-col border-r border-sidebar-border bg-sidebar md:flex">
          <div className="flex h-12 items-center border-b border-sidebar-border px-3 text-sm font-semibold tracking-tight">
            <Brand />
          </div>
          <div className="flex flex-1 flex-col overflow-y-auto p-2 scrollbar-thin">
            <NavLinks />
          </div>
        </aside>

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="relative z-20 flex min-h-12 shrink-0 flex-wrap items-center gap-x-2 gap-y-1 border-b border-border bg-background/95 px-2 py-1 backdrop-blur md:px-3">
            <Sheet open={mobileOpen} onOpenChange={setMobileOpen}>
              <SheetTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  className="md:hidden"
                  aria-label={t('menuOpen')}
                >
                  <Menu className="size-5" aria-hidden="true" />
                </Button>
              </SheetTrigger>
              <SheetContent side="left" className="w-56 p-3 flex flex-col">
                <SheetTitle className="px-2 pb-2 text-sm font-semibold">
                  <Brand />
                </SheetTitle>
                <SheetDescription className="sr-only">{t('mainNavigation')}</SheetDescription>
                <div className="flex-1 overflow-y-auto scrollbar-thin">
                  <NavLinks
                    onNavigate={() => {
                      setMobileOpen(false);
                    }}
                  />
                </div>
              </SheetContent>
            </Sheet>
            <span className="md:hidden">
              <Brand compact />
            </span>

            <DialogTrigger asChild>
              <Button
                variant="ghost"
                size="sm"
                aria-label={`${t('search')} ${searchShortcut.label}`}
                aria-keyshortcuts={searchShortcut.keys}
                className="h-8 gap-1.5 px-2 text-xs text-muted-foreground hover:text-foreground"
              >
                <Search className="size-3.5 text-muted-foreground" aria-hidden="true" />
                <span className="hidden sm:inline">{t('search')} </span>
                <kbd
                  aria-hidden="true"
                  className="hidden rounded border border-border px-1 font-mono text-xs sm:inline-block"
                >
                  {searchShortcut.label}
                </kbd>
              </Button>
            </DialogTrigger>

            <div className="ml-auto flex min-w-0 max-w-full items-center justify-end gap-1">
              <UserMenu />
            </div>
          </header>

          <main
            id="main-content"
            tabIndex={-1}
            data-scroll-restoration-id="main-content"
            className="min-h-0 flex-1 overflow-y-auto scroll-py-1.5"
          >
            <div
              className={cn(
                'flex min-h-full min-w-0 flex-col gap-4 p-4 md:p-6 [&>*]:shrink-0',
                wide ? 'max-w-none' : 'mx-auto w-full max-w-[1400px]',
              )}
            >
              {((title !== undefined && title !== null && title !== false) || actions) && (
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="min-w-0">
                    {backTo ? (
                      <Link
                        to={backTo}
                        aria-label={
                          backLabel ? `${t('backToList')} — ${backLabel}` : t('backToList')
                        }
                        className="mb-1 inline-flex min-h-8 items-center gap-1.5 rounded-sm text-xs text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"
                      >
                        <ArrowLeft className="size-3.5" aria-hidden="true" />
                        {backLabel ?? t('backToList')}
                      </Link>
                    ) : null}
                    {title ? (
                      <h1 className="text-2xl font-semibold tracking-tight text-foreground [overflow-wrap:anywhere]">
                        {title}
                      </h1>
                    ) : null}
                    {subtitle ? (
                      <p className="mt-1 text-sm text-muted-foreground [overflow-wrap:anywhere]">
                        {subtitle}
                      </p>
                    ) : null}
                  </div>
                  {actions ? (
                    <div className="ml-auto flex min-w-0 max-w-full flex-wrap items-center gap-2 [&>button]:max-w-full [&>button]:whitespace-normal">
                      {actions}
                    </div>
                  ) : null}
                </div>
              )}

              {children}
            </div>
          </main>
          <ShellFooter />
        </div>

        {MOCKS_ENABLED ? (
          <Suspense fallback={null}>
            <DevPanel />
          </Suspense>
        ) : null}
      </div>
    </CommandPalette>
  );
}
