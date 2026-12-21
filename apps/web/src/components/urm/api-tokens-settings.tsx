import { useState, type SyntheticEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Copy, Plus, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { api, type ApiTokenSummary, type CreatedApiToken } from '@/api';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { DataTable, type DataColumn } from './data-table';
import { RowActionBar } from './row-actions';
import { PermissionCheckbox } from './permission-checkbox';
import { InlineError, QueryBoundary } from './states';
import { usePermissionSelection } from './use-permission-selection';

const sortedPermissions = (permissions: readonly string[]): string[] =>
  [...new Set(permissions)].sort((left, right) => left.localeCompare(right));

type Text = ReturnType<typeof useText>;

/** Token table columns; the translator and the revoke handler are the only dependencies. */
function tokenColumns(
  t: Text,
  onRevoke: (token: ApiTokenSummary) => void,
): DataColumn<ApiTokenSummary>[] {
  return [
    {
      id: 'name',
      header: t('apiTokensColumnName'),
      getFilterValue: (token) => token.name,
      filter: { kind: 'text' },
      cell: (token) => (
        <>
          <span className="font-medium">{token.name}</span>
          {token.revoked_at ? (
            <span className="ml-2 text-xs font-normal text-danger">
              {t('apiTokensStatusRevoked')}
            </span>
          ) : null}
        </>
      ),
    },
    {
      id: 'created',
      header: t('apiTokensColumnCreated'),
      getFilterValue: (token) => token.created_at,
      filter: { kind: 'date' },
      cell: (token) => (
        <span className="text-muted-foreground">{formatDateTime(token.created_at)}</span>
      ),
    },
    {
      id: 'last-used',
      header: t('apiTokensColumnLastUsed'),
      getFilterValue: (token) => token.last_used_at ?? undefined,
      filter: { kind: 'date' },
      cell: (token) => (
        <span className="text-muted-foreground">{formatDateTime(token.last_used_at)}</span>
      ),
    },
    {
      id: 'actions',
      header: t('apiTokensColumnActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (token) =>
        token.revoked_at ? null : (
          <RowActionBar
            menuLabel={t('entityActions', { name: token.name })}
            inline={[
              {
                id: 'revoke',
                label: t('apiTokensRevoke'),
                ariaLabel: t('apiTokensRevokeAria', { name: token.name }),
                icon: <Trash2 className="size-4" aria-hidden="true" />,
                destructive: true,
                onSelect: () => {
                  onRevoke(token);
                },
              },
            ]}
          />
        ),
    },
  ];
}

export function ApiTokensSettings() {
  const t = useText();
  const { me } = useSession();
  const client = useQueryClient();
  const available = sortedPermissions(me?.permissions ?? []);
  const [createOpen, setCreateOpen] = useState(false);
  const [name, setName] = useState('');
  const [expires, setExpires] = useState('');
  const [error, setError] = useState<string | null>(null);
  const {
    selected,
    toggle,
    clear: clearSelection,
  } = usePermissionSelection([], () => {
    setError(null);
  });
  const [created, setCreated] = useState<CreatedApiToken | null>(null);
  const [revoking, setRevoking] = useState<ApiTokenSummary | null>(null);

  const tokens = useQuery({
    queryKey: ['api-tokens'],
    queryFn: api.listApiTokens,
  });

  const create = useMutation({
    mutationFn: () =>
      api.createApiToken({
        name: name.trim(),
        permissions: selected,
        expires_at: expires ? new Date(expires).toISOString() : null,
      }),
    onSuccess: (token) => {
      setCreated(token);
      closeCreate();
      void client.invalidateQueries({ queryKey: ['api-tokens'] });
    },
    onError: () => toast.error(t('apiTokensCreateFailed')),
  });

  const revoke = useMutation({
    mutationFn: (id: string) => api.revokeApiToken(id),
    onSuccess: () => {
      toast.success(t('apiTokensRevoked'));
      setRevoking(null);
      void client.invalidateQueries({ queryKey: ['api-tokens'] });
    },
    onError: () => toast.error(t('apiTokensRevokeFailed')),
  });

  const resetCreate = () => {
    setName('');
    clearSelection();
    setExpires('');
    setError(null);
  };

  const closeCreate = () => {
    setCreateOpen(false);
    resetCreate();
  };

  const submit = (event: SyntheticEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!name.trim()) {
      setError(t('apiTokensNameRequired'));
      return;
    }
    if (selected.length === 0) {
      setError(t('apiTokensPermissionsRequired'));
      return;
    }
    if (expires && new Date(expires).getTime() <= Date.now()) {
      setError(t('apiTokensExpiryInvalid'));
      return;
    }
    setError(null);
    create.mutate();
  };

  const copy = () => {
    if (!created) return;
    const clipboard: Clipboard | undefined = (navigator as { clipboard?: Clipboard }).clipboard;
    if (!clipboard) {
      toast.error(t('apiTokensCopyFailed'));
      return;
    }
    void clipboard.writeText(created.token).then(
      () => toast.success(t('apiTokensCopied')),
      () => toast.error(t('apiTokensCopyFailed')),
    );
  };

  return (
    <div className="flex flex-col gap-3">
      <Dialog
        open={createOpen}
        onOpenChange={(open) => {
          if (open) {
            resetCreate();
            setCreateOpen(true);
          } else closeCreate();
        }}
      >
        <div className="flex justify-end">
          <DialogTrigger asChild>
            <Button size="sm">
              <Plus /> {t('apiTokensCreate')}
            </Button>
          </DialogTrigger>
        </div>

        <QueryBoundary query={tokens} rows={3}>
          {(items) => (
            <DataTable
              id="api-tokens"
              label={t('apiTokensTitle')}
              data={items}
              rowKey={(token) => token.id}
              emptyState={t('apiTokensEmpty')}
              columns={tokenColumns(t, setRevoking)}
            />
          )}
        </QueryBoundary>

        <DialogContent className="max-h-[85vh] max-w-lg overflow-y-auto">
          <DialogHeader>
            <DialogTitle>{t('apiTokensCreateTitle')}</DialogTitle>
          </DialogHeader>
          <form className="flex flex-col gap-4" onSubmit={submit}>
            <label className="flex flex-col gap-2 text-sm">
              <span className="font-medium">{t('apiTokensName')}</span>
              <Input
                value={name}
                onChange={(event) => {
                  setError(null);
                  setName(event.target.value);
                }}
                placeholder={t('apiTokensNamePlaceholder')}
                maxLength={100}
              />
            </label>

            <fieldset className="flex flex-col gap-2">
              <legend className="text-sm font-medium">{t('apiTokensPermissions')}</legend>
              <div className="grid max-h-56 gap-2 overflow-y-auto pr-1 sm:grid-cols-2">
                {available.map((permission) => (
                  <PermissionCheckbox
                    key={permission}
                    permission={permission}
                    checked={selected.includes(permission)}
                    onCheckedChange={() => {
                      toggle(permission);
                    }}
                  />
                ))}
              </div>
            </fieldset>

            <label className="flex flex-col gap-2 text-sm">
              <span className="font-medium">{t('apiTokensExpiry')}</span>
              <Input
                type="datetime-local"
                value={expires}
                onChange={(event) => {
                  setError(null);
                  setExpires(event.target.value);
                }}
              />
            </label>

            {error ? <InlineError announce>{error}</InlineError> : null}

            <DialogFooter>
              <Button variant="outline" size="sm" type="button" onClick={closeCreate}>
                {t('cancel')}
              </Button>
              <Button size="sm" type="submit" disabled={create.isPending}>
                {t('apiTokensCreateSubmit')}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>

      <Dialog
        open={created !== null}
        onOpenChange={(open) => {
          if (!open) setCreated(null);
        }}
      >
        <DialogContent className="max-w-lg">
          <DialogHeader>
            <DialogTitle>{t('apiTokensCreatedTitle')}</DialogTitle>
            <DialogDescription>{t('apiTokensCreatedHint')}</DialogDescription>
          </DialogHeader>
          <code className="rounded-md border border-border bg-muted/50 p-3 font-mono text-sm break-all">
            {created?.token}
          </code>
          <DialogFooter>
            <Button variant="outline" size="sm" onClick={copy}>
              <Copy /> {t('apiTokensCopy')}
            </Button>
            <Button
              size="sm"
              onClick={() => {
                setCreated(null);
              }}
            >
              {t('apiTokensClose')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={revoking !== null}
        onOpenChange={(open) => {
          if (!open) setRevoking(null);
        }}
      >
        <DialogContent className="max-w-md">
          <DialogHeader>
            <DialogTitle>{t('apiTokensRevokeTitle')}</DialogTitle>
            <DialogDescription>
              {t('apiTokensRevokeDescription', { name: revoking?.name ?? '' })}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                setRevoking(null);
              }}
            >
              {t('cancel')}
            </Button>
            <Button
              variant="destructive"
              size="sm"
              disabled={revoke.isPending}
              onClick={() => {
                if (revoking) revoke.mutate(revoking.id);
              }}
            >
              {t('apiTokensRevokeConfirm')}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
