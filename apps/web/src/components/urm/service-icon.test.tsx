import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ServiceIcon } from './service-icon';

const SERVICES = [
  ['access.github', 'urm-access-github'],
  ['access.google_workspace', 'urm-access-google-workspace'],
  ['access.miro', 'urm-access-miro'],
  ['access.yandex_cloud', 'urm-access-yandex-cloud'],
  ['idp.keycloak', 'urm-idp-keycloak'],
  ['directory.ldap', 'urm-directory-ldap'],
  ['mail.stalwart', 'urm-mail-stalwart'],
  ['notify.smtp', 'urm-notify-smtp'],
] as const;

describe('ServiceIcon', () => {
  it.each(SERVICES)('renders the same local logo for %s and package %s', (kind, packageName) => {
    const { container: byKind } = render(<ServiceIcon kind={kind} />);
    const { container: byPackage } = render(<ServiceIcon kind={packageName} className="size-6" />);
    const kindLogo = byKind.querySelector('img');
    const packageLogo = byPackage.querySelector('img');
    expect(kindLogo).not.toBeNull();
    expect(packageLogo).not.toBeNull();
    expect(kindLogo?.getAttribute('src')).toBe(packageLogo?.getAttribute('src'));
    expect(kindLogo?.getAttribute('src')).not.toMatch(/^https?:/);
    expect(kindLogo).toHaveAttribute('aria-hidden', 'true');
    expect(packageLogo).toHaveClass('size-6');
  });

  it('renders a neutral fallback for custom modules and unknown packages', () => {
    const { container } = render(<ServiceIcon kind="example.hr" className="size-5" />);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('svg')).toHaveClass('size-5');
  });
});
