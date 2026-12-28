import { useState } from 'react';
import { CodeXml, Download, Plus } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog';
import { useLanguage } from '@/i18n/context';

export function CustomActionGuide({ onAddSet }: Readonly<{ onAddSet: () => void }>) {
  const [open, setOpen] = useState(false);
  const ru = useLanguage().language === 'ru';
  const title = ru ? 'Своё действие' : 'Custom action';
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button type="button" variant="ghost" size="sm" className="w-full justify-start">
          <CodeXml aria-hidden="true" />
          {title}
        </Button>
      </DialogTrigger>
      <DialogContent className="grid-cols-1 text-sm [overflow-wrap:anywhere]">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>
            {ru
              ? 'Для вычисления значения хватит выражения. Для вызова своей системы подключите Python-плагин.'
              : 'Use an expression to compute a value or a Python plugin to call your system.'}
          </DialogDescription>
        </DialogHeader>
        <section className="space-y-2">
          <h3 className="font-medium">{ru ? 'Выражение в процессе' : 'Inline expression'}</h3>
          <p>
            {ru
              ? 'Если в форме запуска есть поле login, задайте переменной username значение:'
              : 'If the launch form has a login field, set username to:'}
          </p>
          <code className="block rounded-md bg-muted p-2">{'{{ form.login | lower }}'}</code>
          <p>
            {ru ? 'В следующих блоках используйте ' : 'In later blocks, use '}
            <code>{'{{ vars.username }}'}</code>.
          </p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => {
              setOpen(false);
              onAddSet();
            }}
          >
            <Plus aria-hidden="true" />
            {ru ? 'Добавить «Присваивание»' : 'Add Set block'}
          </Button>
        </section>
        <section className="space-y-2 border-t pt-4">
          <h3 className="font-medium">
            {ru ? 'Блоки своей системы' : 'Reusable integration blocks'}
          </h3>
          <ol className="list-decimal space-y-2 pl-5">
            <li>
              {ru
                ? 'Скачайте пример и замените обработчик на свой. Схема входов задаёт поля и значения по умолчанию.'
                : 'Download the example and adapt its handler. The input schema defines fields and defaults.'}
            </li>
            <li>
              {ru
                ? 'Попросите администратора проверить код и подключить папку с __init__.py к worker только для чтения по пути '
                : 'Ask an administrator to review the code and mount the folder containing __init__.py read-only in the worker at '}
              <code>/opt/urm/plugins/onboarding</code>.
            </li>
            <li>
              {ru
                ? 'После перезапуска worker обновите страницу и найдите в блоках '
                : 'After restarting the worker, reload the page and search the palette for '}
              <code>onboarding.prepare</code>.
            </li>
          </ol>
          <p className="text-muted-foreground">
            {ru
              ? 'Код выполняется с правами worker. Не храните пароли в файле или форме.'
              : 'Code runs with worker privileges. Keep passwords out of the file and form.'}
          </p>
          <Button asChild size="sm">
            <a href="/examples/onboarding/__init__.py" download="__init__.py">
              <Download aria-hidden="true" />
              {ru ? 'Скачать пример на Python' : 'Download Python example'}
            </a>
          </Button>
        </section>
      </DialogContent>
    </Dialog>
  );
}
