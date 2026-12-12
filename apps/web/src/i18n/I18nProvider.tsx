import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { I18nContext, type Language } from './context';
import { documentLanguage, LANGUAGE_STORAGE_KEY } from './messages';

export function I18nProvider({ children }: Readonly<{ children: ReactNode }>) {
  const [language, setLanguage] = useState(documentLanguage);
  // Хранилище пишется синхронно с выбором: meta маршрутов читают его через
  // documentLanguage() в эффектах потомков, которые срабатывают раньше эффекта
  // этого провайдера.
  const chooseLanguage = useCallback((next: Language) => {
    try {
      window.localStorage.setItem(LANGUAGE_STORAGE_KEY, next);
    } catch {
      // Без хранилища выбор живёт до перезагрузки.
    }
    setLanguage(next);
  }, []);
  useEffect(() => {
    document.documentElement.lang = language;
  }, [language]);
  const value = useMemo(
    () => ({ language, setLanguage: chooseLanguage }),
    [language, chooseLanguage],
  );
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}
