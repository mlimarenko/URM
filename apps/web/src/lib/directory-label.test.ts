import { describe, expect, it } from 'vitest';
import { directoryLabel } from './directory-label';

describe('directory labels', () => {
  it.each([
    ['Cloud administrators', 'cn=cloud,ou=Group,dc=example', 'Cloud administrators'],
    [null, 'cn=cloud,ou=Group,dc=example', 'cloud'],
    ['cn=cloud,ou=Group,dc=example', 'cn=cloud,ou=Group,dc=example', 'cloud'],
    [null, 'uid=a.example,ou=People,dc=example', 'a.example'],
    [null, 'CN=Readers\\, west,OU=Groups,DC=example', 'Readers, west'],
    [null, 'cn=50%\\2c west,dc=example', '50%, west'],
    [null, 'cn=\\d0\\9b\\d0\\b5\\d1\\81,dc=example', 'Лес'],
    [null, 'mail@example.org', 'mail@example.org'],
    [null, 'cn=Readers+uid=123,dc=example', 'cn=Readers+uid=123,dc=example'],
    [null, 'cn=#04024869,dc=example', 'cn=#04024869,dc=example'],
    [null, 'cn=bad\\ff,dc=example', 'cn=bad\\ff,dc=example'],
    [null, '1.2.840.113556=Readers,dc=example', 'Readers'],
    [null, 'cn', 'cn'],
    [null, '=Readers,dc=example', '=Readers,dc=example'],
    [null, '1=Readers,dc=example', '1=Readers,dc=example'],
    [null, 'cn=bad\\q,dc=example', 'cn=bad\\q,dc=example'],
    [null, 'cn=,dc=example', 'cn=,dc=example'],
  ])('renders %s / %s as %s without changing its identifier', (name, id, expected) => {
    expect(directoryLabel(name, id)).toBe(expected);
  });
  it('shortens a locator used as the name without replacing a real display name', () => {
    const locator = 'cn=admins,ou=Group,dc=example,dc=org';
    const identity = '550e8400-e29b-41d4-a716-446655440002';
    expect(directoryLabel(locator, identity, locator)).toBe('admins');
    expect(directoryLabel('Administrators', identity, locator)).toBe('Administrators');
    expect(directoryLabel(locator, null, locator)).toBe('admins');
  });
});
