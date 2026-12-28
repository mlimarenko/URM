import { useState } from 'react';
import { PersonPickerField } from '@/components/forms/entity-pickers';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import type { AccessSearch } from '@/lib/access-inventory';
import { AccessInventory } from './access-inventory';
import { NoPermission } from './states';

export function ProcessRevokeDialog({
  personId: initialPersonId,
  personLabel,
  onBack,
  onOpenChange,
}: Readonly<{
  personId?: string | undefined;
  personLabel?: string | undefined;
  onBack?: (() => void) | undefined;
  onOpenChange: (open: boolean) => void;
}>) {
  const { can } = useSession();
  const ru = useLanguage().language === 'ru';
  const t = useText();
  const [personId, setPersonId] = useState(initialPersonId ?? '');
  const [search, setSearch] = useState<AccessSearch>({});
  const missing = (['runs.start', 'people.read', 'access.read', 'access.manage'] as const).find(
    (permission) => !can(permission),
  );
  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-4xl">
        <DialogHeader>
          <DialogTitle>{ru ? 'Отозвать доступ' : 'Revoke access'}</DialogTitle>
          <DialogDescription>
            {ru ? 'Выберите сотрудника и группы доступа.' : 'Select a person and access groups.'}
          </DialogDescription>
        </DialogHeader>
        {missing ? (
          <NoPermission permission={missing} />
        ) : (
          <>
            {initialPersonId ? (
              <p className="text-sm">{personLabel}</p>
            ) : (
              <PersonPickerField
                name="person_id"
                value={personId}
                label={t('tablePerson')}
                help={null}
                attributes={{ 'data-form-field': 'person_id' }}
                required
                onChange={(value) => {
                  setPersonId(typeof value === 'string' ? value : '');
                  setSearch({});
                }}
              />
            )}
            {personId ? (
              <AccessInventory
                key={personId}
                personId={personId}
                search={search}
                onSearchChange={setSearch}
                embedded
                revokeSelection
              />
            ) : null}
          </>
        )}
        <div className="flex flex-wrap justify-end gap-2">
          {onBack ? (
            <Button variant="outline" onClick={onBack}>
              {t('processBackToPicker')}
            </Button>
          ) : null}
          <Button
            variant="outline"
            onClick={() => {
              onOpenChange(false);
            }}
          >
            {t('close')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
