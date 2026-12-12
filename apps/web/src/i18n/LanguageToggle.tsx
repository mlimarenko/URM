import { Languages } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { useLanguage } from './context';
import { translate } from './messages';

/** Показывает язык, на который переключит; имя кнопки — действие на текущем языке. */
export function LanguageToggle() {
  const { language, setLanguage } = useLanguage();
  const label = translate('languageToggleLabel', language);
  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      aria-label={label}
      title={label}
      className="h-8 gap-1.5 px-2 text-xs text-sidebar-foreground hover:text-foreground"
      onClick={() => {
        setLanguage(language === 'ru' ? 'en' : 'ru');
      }}
    >
      <Languages className="size-3.5" aria-hidden="true" />
      {language === 'ru' ? 'EN' : 'RU'}
    </Button>
  );
}
