import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { toast } from 'sonner';
import { Plus } from 'lucide-react';
import { api, type ApiError, type Secret } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActions } from '@/components/urm/row-actions';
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
        <div className="flex justify-end">
          <RowActions
            label={t('entityActions', { name: secret.name })}
            items={[
              {
                label: t('secretDelete'),
                destructive: true,
                onSelect: () => {
                  onDelete(secret);
                },
              },
            ]}
          />
        </div>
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
  const changeCreateOpen = (next: boolean) => {
    setCreateOpen(next);
    if (!next) {
      setForm({ name: '', value: '' });
      setValueTouched(false);
    }
  };

  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    enabled: can('secrets.manage'),
  });

  const create = useMutation({
    mutationFn: () => api.createSecret(form),
    onSuccess: () => {
      toast.success(t('secretSaved'));
      changeCreateOpen(false);
      void queryClient.invalidateQueries({ queryKey: ['secrets'] });
    },
    onError: (error: ApiError) =>
      toast.error(error.status === 409 ? t('secretNameConflict') : error.message),
  });

  const remove = useMutation({
    mutationFn: (secret: Secret) => api.deleteSecret(secret.name),
    onSuccess: () => {
      toast.success(t('secretDeleted'));
      setDeleteTarget(null);
      void queryClient.invalidateQueries({ queryKey: ['secrets'] });
    },
    onError: (error: ApiError) => toast.error(error.message),
  });

  const columns = buildSecretColumns({
    t,
    onDelete: (secret) => {
      setDeleteTarget(secret);
    },
  });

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
              onChange={(e) => {
                setForm((prev) => ({ ...prev, name: e.target.value }));
              }}
              placeholder="ad-bind-password"
              aria-describedby="secret-name-hint"
              className="mt-1 w-full font-mono text-sm"
            />
            <span
              id="secret-name-hint"
              className="mt-1 block text-xs leading-relaxed text-muted-foreground"
            >
              {t('secretNameHint')}
            </span>
          </label>
          <label className="block">
            <span className="text-xs font-medium text-muted-foreground">
              {t('secretValueLabel')}
            </span>
            <Input
              type="password"
              value={form.value}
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
              <p id="secret-value-required" role="alert" className="mt-1 text-[11px] text-danger">
                {t('secretValueRequired')}
              </p>
            ) : null}
          </label>
          <FormActions
            onCancel={() => {
              changeCreateOpen(false);
            }}
            onSubmit={() => {
              create.mutate();
            }}
            submitLabel={t('save')}
            disabled={!form.name || !form.value || create.isPending}
          />
        </DialogContent>
      </Dialog>

      <ConfirmDangerous
        open={Boolean(deleteTarget)}
        onOpenChange={(next) => {
          if (!next) setDeleteTarget(null);
        }}
        title={t('secretDeleteTitle')}
        description={deleteTarget ? t('secretDeleteDescription', { name: deleteTarget.name }) : ''}
        confirmWord={t('secretDeleteConfirmWord')}
        confirmLabel={t('secretDeleteConfirmLabel')}
        pending={remove.isPending}
        consequences={[
          t('secretDeleteConsequence1'),
          t('secretDeleteConsequence2'),
          t('secretDeleteConsequence3'),
        ]}
        onConfirm={() => {
          if (deleteTarget) remove.mutate(deleteTarget);
        }}
      />
    </AppShell>
  );
}
