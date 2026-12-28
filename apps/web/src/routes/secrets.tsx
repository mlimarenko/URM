import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { Plus } from 'lucide-react';
import { api, ApiError, type Secret } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActionBar } from '@/components/urm/row-actions';
import { Panel, FormActions } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { useSession } from '@/hooks/use-session';
import { useSectionTitle } from '@/navigation';
import { formatDateTime } from '@/lib/format';
import { documentLanguage, translate, useText } from '@/i18n/messages';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

export const Route = createFileRoute('/secrets')({
  head: () => ({
    meta: [
      { title: translate('metaSecretsTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaSecretsDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaSecretsTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaSecretsOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: SecretsPage,
});

function buildSecretColumns({
  t,
  onDelete,
}: Readonly<{
  t: ReturnType<typeof useText>;
  onDelete: (secret: Secret) => void;
}>): DataColumn<Secret>[] {
  return [
    {
      id: 'name',
      header: t('secretNameLabel'),
      required: true,
      getFilterValue: (secret) => secret.name,
      filter: { kind: 'text' },
      cell: (secret) => (
        <span className="font-mono text-sm text-foreground [overflow-wrap:anywhere]">
          {secret.name}
        </span>
      ),
    },
    {
      id: 'created',
      header: t('columnTime'),
      className: 'whitespace-nowrap',
      getFilterValue: (secret) => secret.created_at,
      filter: { kind: 'date' },
      cell: (secret) => (
        <span className="text-xs text-muted-foreground">
          {t('secretCreatedAt', { date: formatDateTime(secret.created_at) })}
        </span>
      ),
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (secret) => (
        <RowActionBar
          menuLabel={t('entityActions', { name: secret.name })}
          menu={[
            {
              label: t('secretDelete'),
              destructive: true,
              onSelect: () => {
                onDelete(secret);
              },
            },
          ]}
        />
      ),
    },
  ];
}

export function SecretsPage() {
  const title = useSectionTitle('/secrets');
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [createOpen, setCreateOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<Secret | null>(null);
  const [form, setForm] = useState({ name: '', value: '' });
  const [valueTouched, setValueTouched] = useState(false);

  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    enabled: can('secrets.manage'),
  });

  // Обновляем список даже после закрытия. reset отсоединяет от запроса только диалог
  // и его обработчик успеха, переданный в mutate.
  const refreshSecrets = () => {
    void queryClient.invalidateQueries({ queryKey: ['secrets'] });
  };
  const create = useMutation({
    mutationFn: () => api.createSecret(form),
    gcTime: 0,
    retry: false,
    onSuccess: refreshSecrets,
  });
  const nameConflict = create.error instanceof ApiError && create.error.status === 409;
  const changeCreateOpen = (next: boolean) => {
    setCreateOpen(next);
    if (!next) {
      create.reset();
      setForm({ name: '', value: '' });
      setValueTouched(false);
    }
  };

  const remove = useMutation({
    mutationFn: (secret: Secret) => api.deleteSecret(secret.name),
    retry: false,
    onSuccess: refreshSecrets,
  });
  const changeDeleteTarget = (secret: Secret | null) => {
    remove.reset();
    setDeleteTarget(secret);
  };
  const columns = buildSecretColumns({ t, onDelete: changeDeleteTarget });

  if (!can('secrets.manage')) {
    return (
      <AppShell title={title}>
        <NoPermission permission="secrets.manage" />
      </AppShell>
    );
  }

  return (
    <AppShell
      title={title}
      subtitle={t('secretsPurpose')}
      actions={
        <Button
          variant="default"
          size="sm"
          onClick={() => {
            setCreateOpen(true);
          }}
        >
          <Plus className="size-3.5" /> {t('secretsAddAction')}
        </Button>
      }
    >
      <Panel>
        <QueryBoundary query={secrets} rows={4}>
          {(items) =>
            items.length === 0 ? (
              <EmptyState title={t('secretsEmptyTitle')} hint={t('secretsEmptyHint')} />
            ) : (
              <DataTable
                id="secrets"
                label={title}
                columns={columns}
                data={items}
                rowKey={(secret) => secret.name}
                rowLabel={(secret) => secret.name}
              />
            )
          }
        </QueryBoundary>
      </Panel>

      <Dialog open={createOpen} onOpenChange={changeCreateOpen}>
        <DialogContent className="max-w-md">
          <DialogHeader>
            <DialogTitle className="text-foreground">{t('secretNewTitle')}</DialogTitle>
            <DialogDescription className="text-muted-foreground">
              {t('secretNewDescription')}
            </DialogDescription>
          </DialogHeader>
          <label className="block">
            <span className="text-xs font-medium text-muted-foreground">
              {t('secretNameLabel')}
            </span>
            <Input
              value={form.name}
              aria-label={t('secretNameLabel')}
              readOnly={create.isPending}
              onChange={(e) => {
                if (nameConflict) create.reset();
                setForm((prev) => ({ ...prev, name: e.target.value }));
              }}
              placeholder="ad-bind-password"
              aria-invalid={nameConflict}
              aria-describedby={nameConflict ? 'secret-name-hint secret-name-error' : 'secret-name-hint'}
              className="mt-1 w-full font-mono text-sm"
            />
            <span
              id="secret-name-hint"
              className="mt-1 block text-xs leading-relaxed text-muted-foreground"
            >
              {t('secretNameHint')}
            </span>
            {nameConflict ? (
              <span id="secret-name-error" role="alert" className="mt-1 block text-sm text-danger">
                {t('secretNameConflict')} {t('secretChooseAnotherName')}
              </span>
            ) : null}
          </label>
          <label className="block">
            <span className="text-xs font-medium text-muted-foreground">
              {t('secretValueLabel')}
            </span>
            <Input
              type="password"
              value={form.value}
              readOnly={create.isPending}
              onChange={(e) => {
                setValueTouched(true);
                setForm((prev) => ({ ...prev, value: e.target.value }));
              }}
              onBlur={() => {
                setValueTouched(true);
              }}
              aria-describedby={valueTouched && !form.value ? 'secret-value-required' : undefined}
              className="mt-1 w-full font-mono text-sm"
            />
            {valueTouched && !form.value ? (
              <p id="secret-value-required" role="alert" className="mt-1 text-xs text-danger">
                {t('secretValueRequired')}
              </p>
            ) : null}
          </label>
          {create.isError && !nameConflict ? (
            <p role="alert" className="text-sm text-danger">
              {create.error instanceof ApiError && create.error.status === 403
                ? t('secretActionForbidden')
                : t('secretSaveUnconfirmed')}
            </p>
          ) : null}
          <FormActions
            onCancel={() => {
              changeCreateOpen(false);
            }}
            onSubmit={() => {
              if (create.isPending || !form.name || !form.value) return;
              create.mutate(undefined, {
                onSuccess: () => {
                  toast.success(t('secretSaved'));
                  changeCreateOpen(false);
                },
              });
            }}
            submitLabel={t('save')}
            disabled={!form.name || !form.value || create.isPending}
          />
        </DialogContent>
      </Dialog>

      <ConfirmDangerous
        key={deleteTarget?.name}
        open={Boolean(deleteTarget)}
        onOpenChange={(next) => {
          if (!next) changeDeleteTarget(null);
        }}
        title={t('secretDeleteTitle')}
        description={deleteTarget ? t('secretDeleteDescription', { name: deleteTarget.name }) : ''}
        confirmWord={t('secretDeleteConfirmWord')}
        confirmLabel={t('secretDeleteConfirmLabel')}
        pending={remove.isPending}
        extra={
          remove.isError ? (
            <p role="alert" className="text-sm text-danger">
              {remove.error instanceof ApiError && remove.error.status === 403
                ? t('secretActionForbidden')
                : t('secretDeleteUnconfirmed')}
            </p>
          ) : null
        }
        consequences={[
          t('secretDeleteConsequence1'),
          t('secretDeleteConsequence2'),
          t('secretDeleteConsequence3'),
        ]}
        onConfirm={() => {
          if (!deleteTarget || remove.isPending) return;
          remove.mutate(deleteTarget, {
            onSuccess: () => {
              toast.success(t('secretDeleted'));
              changeDeleteTarget(null);
            },
          });
        }}
      />
    </AppShell>
  );
}
