import { Moon, Sun } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { useTheme } from '@/theme/context';
import { useText } from '@/i18n/messages';

/** Кнопка называет действие: в тёмной теме — «Включить светлую тему». */
export function ThemeToggle() {
  const { theme, toggle } = useTheme();
  const t = useText();
  const toLight = theme === 'dark';
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      aria-label={toLight ? t('switchToLightTheme') : t('switchToDarkTheme')}
      title={toLight ? t('switchToLightTheme') : t('switchToDarkTheme')}
      className="size-8 text-muted-foreground hover:text-foreground"
      onClick={toggle}
    >
      {toLight ? (
        <Sun className="size-4" aria-hidden="true" />
      ) : (
        <Moon className="size-4" aria-hidden="true" />
      )}
    </Button>
  );
}
