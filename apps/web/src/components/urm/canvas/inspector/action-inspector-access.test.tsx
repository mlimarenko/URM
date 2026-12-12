import { fireEvent, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import type { ActionDefinition, GrantNoticePolicy, ProcessBody, ProcessNode } from '@/api';
import { renderPeople } from '@/test/people-render';
import { mockPluginIdentity } from '@/mocks/db';
import { ActionInspector } from './action-inspector';
import type { UpdateNode } from './types';

vi.mock('@/hooks/use-session', () => ({ useSession: () => ({ can: () => false }) }));

const ACTION: ActionDefinition = {
  name: 'access.grant',
  package: 'urm-access',
  ...mockPluginIdentity,
  form_check: false,
  provider_kinds: [],
  undo: null,
  inputs_schema: {
    type: 'object',
    additionalProperties: false,
    required: ['person_id', 'notice_policy'],
    properties: {
      person_id: { type: 'string', title: 'Person' },
      notice_policy: { type: 'object', properties: { stages: { type: 'array' } } },
    },
  },
  outputs_schema: { type: 'object' },
};

function renderAccess(node: ProcessNode, onUpdate = vi.fn<UpdateNode>()) {
  const body: ProcessBody = { schema_version: 1, start: node.id, nodes: [node], edges: [] };
  renderPeople(
    <ActionInspector
      node={node}
      body={body}
      index={0}
      catalog={{ options: [ACTION], pending: false, error: false }}
      secretNames={[]}
      formFields={[]}
      fieldViolations={new Map()}
      onUpdate={onUpdate}
    />,
    { withSession: false },
  );
  return onUpdate;
}

it('edits literal policy through the existing node update without a generic object input', () => {
  const onUpdate = renderAccess({
    id: 'grant',
    type: 'action',
    action: ACTION.name,
    inputs: { person_id: '{{ form.person }}', notice_policy: { stages: [] } },
  });
  expect(screen.queryByLabelText('notice_policy')).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Добавить предупреждение' }));
  expect(onUpdate.mock.lastCall?.[1]).toBe('node:grant:inputs.notice_policy');
  const inputs = onUpdate.mock.lastCall?.[0].inputs;
  if (!inputs) throw new Error('policy edit must update the process inputs');
  expect(inputs.person_id).toBe('{{ form.person }}');
  const policy = inputs.notice_policy as GrantNoticePolicy;
  expect(policy.stages).toHaveLength(1);
  expect(policy.stages[0]?.id).toEqual(expect.any(String));
});

it('preserves the separate policy and field-scoped undo key when editing scalar inputs', () => {
  const onUpdate = renderAccess({
    id: 'grant',
    type: 'action',
    action: ACTION.name,
    inputs: { notice_policy: { stages: [] }, person_id: 'initial' },
  });
  fireEvent.change(screen.getByLabelText('Person'), { target: { value: '{{ form.person }}' } });
  expect(onUpdate).toHaveBeenLastCalledWith(
    {
      inputs: {
        person_id: '{{ form.person }}',
        notice_policy: { stages: [] },
      },
    },
    'node:grant:inputs.person_id',
  );
});
