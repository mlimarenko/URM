import { Button } from '@/components/ui/button';
// URM-STUB(dev): переключатель роли и сценариев. Удаляется вместе с моками.
import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { FlaskConical, X } from 'lucide-react';
import { useText } from '@/i18n/messages';
import {
  DEV_ROLES,
  DEV_SCENARIOS,
  MOCKS_ENABLED,
  readDevRole,
  readDevScenario,
  writeDevRole,
  writeDevScenario,
  type DevRole,
  type DevScenario,
} from '@/lib/mock-flag';

export function DevPanel() {
  const t = useText();
  const [open, setOpen] = useState(false);
  const [role, setRole] = useState<DevRole>(() => readDevRole());
  const [scenario, setScenario] = useState<DevScenario>(() => readDevScenario());
  const queryClient = useQueryClient();

  if (!MOCKS_ENABLED) return null;

  const applyRole = (next: DevRole) => {
    setRole(next);
    writeDevRole(next);
    queryClient.clear();
    void queryClient.invalidateQueries();
  };

  const applyScenario = (next: DevScenario) => {
    setScenario(next);
    writeDevScenario(next);
    queryClient.clear();
    void queryClient.invalidateQueries();
  };

  return (
    <div className="fixed bottom-4 right-4 z-50 print:hidden">
      {open ? (
        <div className="w-72 rounded-lg border bg-popover p-4 shadow-md">
          <div className="flex items-center gap-2">
            <FlaskConical className="size-4 text-primary" />
            <p className="text-sm font-medium text-foreground">{t('devDemoMode')}</p>
            <Button
              variant="ghost"
              size="icon"
              onClick={() => {
                setOpen(false);
              }}
              aria-label={t('devClose')}
              className="ml-auto"
            >
              <X className="size-4" />
            </Button>
          </div>

          <p className="mt-4 text-xs font-medium text-muted-foreground">{t('devRole')}</p>
          <div className="mt-2 space-y-1">
            {DEV_ROLES.map((item) => (
              <Button
                variant={role === item.value ? 'secondary' : 'ghost'}
                size="sm"
                key={item.value}
                onClick={() => {
                  applyRole(item.value);
                }}
                className="w-full justify-start gap-2"
              >
                <span>{item.label}</span>
                <span className="ml-auto text-[10px] text-muted-foreground">{item.hint}</span>
              </Button>
            ))}
          </div>

          <p className="mt-4 text-xs font-medium text-muted-foreground">{t('devScenario')}</p>
          <div className="mt-2 space-y-1">
            {DEV_SCENARIOS.map((item) => (
              <Button
                variant={scenario === item.value ? 'secondary' : 'ghost'}
                size="sm"
                key={item.value || 'normal'}
                onClick={() => {
                  applyScenario(item.value);
                }}
                className="w-full justify-start"
              >
                {item.label}
              </Button>
            ))}
          </div>
        </div>
      ) : (
        <Button
          variant="secondary"
          size="icon"
          onClick={() => {
            setOpen(true);
          }}
          title={t('devTitle', {
            role: DEV_ROLES.find((r) => r.value === role)?.label ?? t('devUnknownRole'),
          })}
          aria-label={t('devSettingsAria')}
        >
          <FlaskConical className="size-4" />
        </Button>
      )}
    </div>
  );
}
