import { createFileRoute, Link, useBlocker } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import { ArrowLeft } from 'lucide-react';
import { api, type ApiError, type FormDetail } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { Panel, PanelHeader, Pill } from '@/components/urm/primitives';
import { ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { ConfirmDangerous } from '@/components/urm/confirm-dangerous';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import { CatalogScopeNote, CatalogTabs } from '@/components/forms/catalog-tabs';
import { FormEditor } from '@/components/forms/form-editor';
import { FormPreview } from '@/components/forms/form-preview';
import { formQuery } from '@/components/forms/form-query';
import { schemaObject } from '@/components/forms/schema-model';
import {
  formDraftFromSchema,
  formDraftProblem,
  formSchemaFromDraft,
  FORM_DRAFT_PROBLEM_MESSAGES as PROBLEM_KEYS,
  type FormDraft,
  type FormDraftProblem,
} from '@/components/forms/form-editor-model';

export const Route = createFileRoute('/processes/catalog/forms/$name')({
  head: () => ({
    meta: [
      { title: translate('metaFormTitle', documentLanguage()) },
      { name: 'description', content: translate('metaFormDescription', documentLanguage()) },
      { property: 'og:title', content: translate('metaFormTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaFormOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: FormDetailRoute,
});

function FormDetailRoute() {
  const { name } = Route.useParams();
  return <FormDetailPage key={name} name={name} />;
}

function formStateSubtitle(
  current: FormDetail | undefined,
  t: ReturnType<typeof useText>,
): string | undefined {
  if (!current) return undefined;
  if (current.published) return t('formStatePublished');
  return t('formStateDraft');
}

function FormDraftPane({
  draft,
  current,
  problem,
  dirty,
  stale,
  pending,
  onReload,
  onChange,
  onSave,
  onPublish,
  t,
}: Readonly<{
  draft: FormDraft;
  current: FormDetail | undefined;
  problem: FormDraftProblem | null;
  dirty: boolean;
  stale: boolean;
  pending: boolean;
  onReload: () => void;
  onChange: (draft: FormDraft) => void;
  onSave: () => void;
  onPublish: () => void;
  t: ReturnType<typeof useText>;
}>) {
  return (
    <div className="flex flex-col gap-4">
      {stale ? (
        <div
          role="alert"
          className="flex flex-col gap-2 rounded-md border border-warn/30 bg-warn/5 px-3 py-2 text-xs"
        >
          <p>{t('formStaleNotice')}</p>
          <p>{t('formStaleReloadHint')}</p>
          <Button variant="outline" size="sm" onClick={onReload}>
            {t('formStaleReload')}
          </Button>
        </div>
      ) : null}
      <div className="grid gap-4 lg:grid-cols-2">
        <Panel>
          <PanelHeader
            title={t('formEditorTitle')}
            actions={dirty ? <Pill tone="warn">{t('formDirty')}</Pill> : null}
          />
          {problem ? (
            <p role="alert" className="text-xs text-danger">
              {t(PROBLEM_KEYS[problem])}
            </p>
          ) : null}
          <FormEditor draft={draft} readOnly={pending} onChange={onChange} />
        </Panel>
        <Panel>
          <PanelHeader title={t('formPreviewTitle')} />
          <FormPreview schema={formSchemaFromDraft(draft)} />
        </Panel>
      </div>
      <div className="flex flex-wrap justify-end gap-2">
        <Button
          variant="outline"
          size="sm"
          disabled={!dirty || problem !== null || pending}
          onClick={onSave}
        >
          {t('formSaveDraft')}
        </Button>
        <Button
          size="sm"
          disabled={dirty || stale || problem !== null || pending || current?.published}
          onClick={onPublish}
        >
          {t('formPublish')}
        </Button>
      </div>
    </div>
  );
}

function FormDetailPage({ name }: Readonly<{ name: string }>) {
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const allowed = can('templates.publish');
  const detail = useQuery({ ...formQuery(name), enabled: allowed });
  const [seed, setSeed] = useState<FormDetail | null>(null);
  const [draft, setDraft] = useState<FormDraft | null>(null);
  const [dirty, setDirty] = useState(false);
  const [stale, setStale] = useState(false);
  const [publishOpen, setPublishOpen] = useState(false);
  // Pin content and its concurrency token together on the first edit.
  const current = seed ?? detail.data;
  const effectiveDraft = draft ?? (current ? formDraftFromSchema(current.schema) : null);
  const problem = effectiveDraft ? formDraftProblem(effectiveDraft) : null;
  const currentTitle = schemaObject(current?.schema)?.title;
  const title = typeof currentTitle === 'string' && currentTitle.trim() ? currentTitle : name;

  function accept(form: FormDetail) {
    setSeed(form);
    setDraft(formDraftFromSchema(form.schema));
    setDirty(false);
    setStale(false);
    queryClient.setQueryData(['form', name], form);
    void queryClient.invalidateQueries({ queryKey: ['forms'] });
  }
  function failed(error: ApiError, message: string) {
    if (error.status === 409) {
      setStale(true);
      void detail.refetch();
    } else toast.error(message);
  }
  const save = useMutation({
    mutationFn: () => {
      if (!effectiveDraft || !current) throw new Error('form is not loaded');
      return api.updateForm(name, {
        schema: formSchemaFromDraft(effectiveDraft),
        expected_revision: current.revision,
      });
    },
    onSuccess: (form) => {
      accept(form);
      toast.success(t('formSaved'));
    },
    onError: (error: ApiError) => {
      failed(error, t('formSaveFailed'));
    },
  });
  const publish = useMutation({
    mutationFn: () => {
      if (!current) throw new Error('form is not loaded');
      return api.publishForm(name, { expected_revision: current.revision });
    },
    onSuccess: (form) => {
      accept(form);
      setPublishOpen(false);
      toast.success(t('formPublishedToast'));
    },
    onError: (error: ApiError) => {
      setPublishOpen(false);
      failed(error, t('formPublishFailed'));
    },
  });
  const blocker = useBlocker({
    shouldBlockFn: () => dirty,
    enableBeforeUnload: () => dirty,
    withResolver: true,
  });
  async function reload() {
    const result = await detail.refetch();
    // Cached data from a failed read cannot replace the editing baseline.
    if (result.isSuccess) accept(result.data);
  }
  if (!allowed)
    return (
      <AppShell title={t('formTitle')}>
        <NoPermission permission="templates.publish" />
      </AppShell>
    );
  const pending = save.isPending || publish.isPending;
  let content: ReactNode;
  if (detail.isPending) {
    content = <SkeletonRows rows={6} />;
  } else if (detail.error) {
    content = <ErrorState error={detail.error} onRetry={detail.refetch} />;
  } else if (effectiveDraft) {
    content = (
      <FormDraftPane
        draft={effectiveDraft}
        current={current}
        problem={problem}
        dirty={dirty}
        stale={stale}
        pending={pending}
        onReload={() => {
          void reload();
        }}
        onChange={(next) => {
          if (!seed) setSeed(detail.data);
          setDraft(next);
          setDirty(true);
        }}
        onSave={() => {
          save.mutate();
        }}
        onPublish={() => {
          setPublishOpen(true);
        }}
        t={t}
      />
    );
  } else {
    content = <p>{t('formNotLoaded')}</p>;
  }
  return (
    <AppShell
      title={title}
      subtitle={formStateSubtitle(current, t)}
      actions={
        <Button variant="outline" size="sm" asChild>
          <Link to="/processes/catalog/forms">
            <ArrowLeft className="size-3.5" aria-hidden="true" />
            {t('formBackToList')}
          </Link>
        </Button>
      }
    >
      <CatalogTabs />
      <CatalogScopeNote />
      {content}
      <Dialog
        open={blocker.status === 'blocked'}
        onOpenChange={(open) => {
          if (!open) blocker.reset?.();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('formUnsavedTitle')}</DialogTitle>
            <DialogDescription>{t('formUnsavedDescription')}</DialogDescription>
          </DialogHeader>
          <div className="flex justify-end gap-2">
            <Button
              variant="outline"
              onClick={() => {
                blocker.reset?.();
              }}
            >
              {t('formUnsavedStay')}
            </Button>
            <Button
              variant="destructive"
              onClick={() => {
                blocker.proceed?.();
              }}
            >
              {t('formUnsavedLeave')}
            </Button>
          </div>
        </DialogContent>
      </Dialog>
      <ConfirmDangerous
        open={publishOpen}
        onOpenChange={setPublishOpen}
        title={t('formPublishConfirmTitle')}
        description={t('formPublishConfirmDescription', { title })}
        confirmWord={t('formPublishConfirmWord')}
        confirmLabel={t('formPublish')}
        consequences={[t('formPublishConsequence1')]}
        pending={publish.isPending}
        onConfirm={() => {
          publish.mutate();
        }}
      />
    </AppShell>
  );
}
