import { request } from './http';
import type { Components } from './generated/schema';

export type ResourceBatchSelection = Components['schemas']['BatchSelection'];
export type ResourceBatchCreateInput = Components['schemas']['CreateBatchInput'];
type ResourceBatchRoundAction = Components['schemas']['BatchRoundAction'];
export type ResourceBatchRetryItem = Components['schemas']['RetryBatchItem'];
export type ResourceBatchRetryInput = Components['schemas']['RetryBatchInput'];
export type ResourceBatchOperationTicket = Components['schemas']['BatchOperationView'];
export type ResourceBatchAttempt = Components['schemas']['BatchAttempt'];
export type ResourceBatchItem = Components['schemas']['BatchItem'];
export type ResourceBatchRoundMember = Components['schemas']['BatchRoundMember'];
export type ResourceBatchRound = Components['schemas']['BatchRound'];
export type ResourceBatchTicket = Components['schemas']['BatchTicket'];

function base(sourceName: string) {
  return `/sources/${encodeURIComponent(sourceName)}/resources/batches`;
}

export const createResourceBatch = (sourceName: string, input: ResourceBatchCreateInput) =>
  request<ResourceBatchTicket>(base(sourceName), { method: 'POST', body: input });

export const getResourceBatch = (sourceName: string, id: string) =>
  request<ResourceBatchTicket>(`${base(sourceName)}/${encodeURIComponent(id)}`);

export const confirmResourceBatch = (
  sourceName: string,
  id: string,
  input: ResourceBatchRoundAction,
) =>
  request<ResourceBatchTicket>(`${base(sourceName)}/${encodeURIComponent(id)}/confirm`, {
    method: 'POST',
    body: input,
  });

export const stopResourceBatch = (
  sourceName: string,
  id: string,
  input: ResourceBatchRoundAction,
) =>
  request<ResourceBatchTicket>(`${base(sourceName)}/${encodeURIComponent(id)}/stop`, {
    method: 'POST',
    body: input,
  });

export const retryResourceBatch = (
  sourceName: string,
  id: string,
  input: ResourceBatchRetryInput,
) =>
  request<ResourceBatchTicket>(`${base(sourceName)}/${encodeURIComponent(id)}/retry`, {
    method: 'POST',
    body: input,
  });
