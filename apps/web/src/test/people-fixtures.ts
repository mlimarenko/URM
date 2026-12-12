import type { Me, PersonRequest, Source } from '@/api';

/**
 * Фикстуры раздела «Люди»: заявка на согласование, источник с включённым
 * согласованием и сессия с правом people.approve. Тесты диалогов и очереди
 * берут их отсюда, чтобы каждая форма карточки описывалась в одном месте.
 */

export const PENDING_REQUEST: PersonRequest = {
  id: 'req-pending',
  source_name: 'ad-head',
  login: 'i.petrov',
  given_name: 'Иван',
  surname: 'Петров',
  mail: 'i.petrov@romashka.local',
  state: 'pending_approval',
  person_id: null,
  error: null,
  requested_by: { subject: 'helpdesk@romashka.local', display_name: 'HelpDesk' },
  requested_at: '2026-02-01T10:00:00Z',
  decided_at: null,
  decided_by: null,
  reason: null,
  source_request_id: null,
};

export const APPROVAL_SOURCE: Source = {
  id: '00000000-0000-4000-8000-000000000010',
  name: 'ad-head',
  kind: 'directory.ldap',
  config: {},
  can_create_person: true,
  requires_person_approval: true,
  sync_requested_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};

export function meWith(permissions: string[]): Me {
  return { subject: 'admin@romashka.local', display_name: 'Админ', role: 'urm-admin', permissions };
}
