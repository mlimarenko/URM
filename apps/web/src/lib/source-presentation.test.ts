import { describe, expect, it } from 'vitest';
import { serviceIdFor, servicePresentation } from './source-presentation';

const SERVICES = [
  ['access.github', 'urm-access-github', 'GitHub'],
  ['access.google_workspace', 'urm-access-google-workspace', 'Google Workspace'],
  ['access.miro', 'urm-access-miro', 'Miro'],
  ['access.yandex_cloud', 'urm-access-yandex-cloud', 'Yandex Cloud'],
  ['idp.keycloak', 'urm-idp-keycloak', 'Keycloak'],
  ['directory.ldap', 'urm-directory-ldap', 'LDAP / Active Directory'],
  ['mail.stalwart', 'urm-mail-stalwart', 'Stalwart'],
  ['notify.smtp', 'urm-notify-smtp', 'SMTP'],
] as const;

describe('source presentation metadata', () => {
  it.each(SERVICES)(
    'maps %s and its plugin package %s to a friendly bilingual presentation',
    (kind, packageName, title) => {
      const byKind = servicePresentation(kind);
      const byPackage = servicePresentation(packageName);
      expect(byKind).not.toBeNull();
      expect(byPackage).toEqual(byKind);
      expect(byKind?.title).toEqual({ ru: title, en: title });
      for (const language of ['ru', 'en'] as const) {
        expect(byKind?.description[language].trim().length).toBeGreaterThan(8);
      }
      expect(byKind?.description.ru).not.toBe(byKind?.description.en);
    },
  );

  it('falls back for unknown and inherited identifiers', () => {
    for (const identifier of ['example.hr', 'constructor', 'toString', '__proto__']) {
      expect(serviceIdFor(identifier)).toBeNull();
      expect(servicePresentation(identifier)).toBeNull();
    }
  });
});
