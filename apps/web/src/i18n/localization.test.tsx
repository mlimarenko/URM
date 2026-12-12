import { render, screen } from '@testing-library/react';
import { expect, it } from 'vitest';
import { I18nProvider } from './I18nProvider';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { FormActions } from '@/components/urm/primitives';
import {
  auditActionLabel,
  permissionLabel,
  roleLabel,
  runStatusLabel,
  workflowTypeLabel,
} from '@/lib/vocabulary';

it('renders shared destructive and form copy in English for the en locale', () => {
  localStorage.setItem('urm.language', 'en');
  render(
    <I18nProvider>
      <>
        <ConfirmDangerous
          open
          onOpenChange={() => undefined}
          title="Retire person"
          description="desc"
          confirmWord="retire"
          confirmLabel="Retire"
          consequences={[]}
          onConfirm={() => undefined}
        />
        <FormActions onCancel={() => undefined} onSubmit={() => undefined} submitLabel="Save" />
      </>
    </I18nProvider>,
  );
  expect(screen.getByText(/to confirm/)).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Cancel' })).toBeInTheDocument();
  expect(screen.queryByText(/для подтверждения/)).toBeNull();
  expect(screen.queryByRole('button', { name: 'Отмена' })).toBeNull();
});

it('maps backend codes and statuses to English labels', () => {
  expect(runStatusLabel('failed', 'en')).toBe('failed');
  expect(runStatusLabel('failed', 'ru')).toBe('сбой');
  expect(workflowTypeLabel('urm.person-offboarding', 'en')).toBe('Offboarding');
  expect(roleLabel('urm-admin', 'en')).toBe('Administrator');
  expect(permissionLabel('audit.read', 'en')).toBe('Audit, export, reports');
  expect(auditActionLabel('source.create', 'en')).toBe('Source added');
});
