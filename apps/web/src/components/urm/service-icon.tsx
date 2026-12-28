import { Plug } from 'lucide-react';
import { cn } from '@/lib/utils';
import { serviceIdFor, type ServiceId } from '@/lib/source-presentation';
import githubLogo from './service-logos/github.svg';
import googleWorkspaceLogo from './service-logos/google-workspace.svg';
import miroLogo from './service-logos/miro.svg';
import yandexCloudLogo from './service-logos/yandex-cloud.svg';
import keycloakLogo from './service-logos/keycloak.svg';
import ldapLogo from './service-logos/ldap.svg';
import stalwartLogo from './service-logos/stalwart.svg';
import smtpLogo from './service-logos/smtp.svg';

const SERVICE_LOGOS: Record<ServiceId, string> = {
  github: githubLogo,
  'google-workspace': googleWorkspaceLogo,
  miro: miroLogo,
  'yandex-cloud': yandexCloudLogo,
  keycloak: keycloakLogo,
  ldap: ldapLogo,
  stalwart: stalwartLogo,
  smtp: smtpLogo,
};

const MONOCHROME_SERVICES: ReadonlySet<ServiceId> = new Set(['github', 'smtp']);

/** Local service mark for a provider kind or plugin package name; custom modules get a plug icon. */
export function ServiceIcon({ kind, className }: Readonly<{ kind: string; className?: string }>) {
  const service = serviceIdFor(kind);
  if (!service) {
    return <Plug className={cn('size-4 shrink-0', className)} aria-hidden="true" />;
  }
  return (
    <img
      src={SERVICE_LOGOS[service]}
      alt=""
      aria-hidden="true"
      draggable={false}
      className={cn(
        'size-4 shrink-0 object-contain',
        MONOCHROME_SERVICES.has(service) && 'dark:invert',
        className,
      )}
    />
  );
}
