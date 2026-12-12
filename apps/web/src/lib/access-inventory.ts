import type { AccessEntry } from '@/api';
import type { MessageKey } from '@/i18n/messages';
import { pageFromSearch, pageSizeFromSearch } from './pagination';
import { isSourceId } from './sourceOptions';
import { encodeTableFilters, parseTableFilters } from './table-filters';

const ACCESS_VIEWS = ['all', 'managed', 'observed', 'approaching', 'attention', 'history'] as const;
export type AccessView = (typeof ACCESS_VIEWS)[number];
export interface AccessSearch {
  view?: AccessView | undefined;
  q?: string | undefined;
  source?: string | undefined;
  page?: number | undefined;
  pageSize?: number | undefined;
  filters?: string | undefined;
}

export function accessSearch(search: Record<string, unknown>): AccessSearch {
  return {
    view: ACCESS_VIEWS.includes(search.view as AccessView)
      ? (search.view as AccessView)
      : undefined,
    q: typeof search.q === 'string' ? search.q.trim().slice(0, 200) || undefined : undefined,
    source: isSourceId(search.source) ? search.source : undefined,
    page: pageFromSearch(search.page),
    pageSize: search.pageSize === undefined ? undefined : pageSizeFromSearch(search.pageSize),
    filters: encodeTableFilters(parseTableFilters(search.filters)),
  };
}

/** Source observations predating an external action cannot confirm its effect. */
export function observationLabel(entry: AccessEntry): MessageKey {
  if (entry.account_absent_since) return 'accessAccountAbsent';
  if (!entry.observed_at) return 'accessObservationUnknown';
  const observation = Date.parse(entry.observed_at);
  const grant = entry.grant;
  if (grant?.write_in_flight) return 'accessUnverified';
  const effect = grant?.membership_removed_at ?? grant?.applied_at;
  if (effect && Date.parse(effect) > observation) return 'accessUnverified';
  return entry.observed ? 'accessPresent' : 'accessAbsent';
}

/** These reasons come from the API's source and observed membership checks. */
const MANAGEMENT_REASONS: Record<string, MessageKey> = {
  'the source does not allow writes': 'accessReasonReadOnly',
  'the provider does not advertise managed group access': 'accessReasonProvider',
  'the source config is not valid for membership management': 'accessReasonConfig',
  'OpenLDAP membership writes are unavailable because member DNs can be reused':
    'accessReasonOpenLdap',
  'the group is a POSIX group; URM reads its membership read-only': 'accessReasonPosix',
  "the group's observed model is mixed (POSIX and DN); URM does not guess a writable form":
    'accessReasonMixed',
  "the group's observed model is unsupported": 'accessReasonUnsupported',
  "the group's membership model is unknown; a resync must observe it": 'accessReasonResync',
  'account absent or person retired': 'accessReasonAbsent',
};

export function managementReasonLabel(reason: string | null): MessageKey {
  return reason && Object.hasOwn(MANAGEMENT_REASONS, reason)
    ? (MANAGEMENT_REASONS[reason] ?? 'accessWriteUnavailable')
    : 'accessWriteUnavailable';
}
