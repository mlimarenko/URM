import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { useState, type ReactNode } from 'react';
import { AlertTriangle } from 'lucide-react';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';

/**
 * Необратимое действие: подтверждение вводом точной фразы. Кнопка остаётся
 * заблокированной, пока текст не совпал — случайный клик ничего не ломает.
 */
export function ConfirmDangerous({
  open,
  onOpenChange,
  title,
  description,
  confirmWord,
  confirmLabel,
  consequences,
  extra,
  pending,
  onConfirm,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description: string;
  confirmWord: string;
  confirmLabel: string;
  consequences: string[];
  extra?: ReactNode | undefined;
  pending?: boolean | undefined;
  onConfirm: () => void;
}>) {
  const t = useText();
  const [value, setValue] = useState('');
  const matched = value.trim().toLowerCase() === confirmWord.toLowerCase();

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) setValue('');
        onOpenChange(next);
      }}
    >
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle aria-label={title} className="flex items-center gap-2 text-foreground">
            <AlertTriangle className="size-4 shrink-0 text-danger" aria-hidden="true" />
            {title}
          </DialogTitle>
          <DialogDescription className="text-muted-foreground">{description}</DialogDescription>
        </DialogHeader>

        <ul className="flex flex-col gap-2 rounded-md border border-border bg-muted/50 p-4 text-sm">
          {consequences.map((item) => (
            <li key={item} className="flex gap-2">
              <span className="mt-1.5 size-1.5 shrink-0 rounded-full bg-danger" />
              {item}
            </li>
          ))}
        </ul>

        {extra}

        <label className="flex flex-col gap-2">
          <span className="text-sm font-medium">{t('confirmPrompt', { word: confirmWord })}</span>
          <Input
            value={value}
            onChange={(e) => {
              setValue(e.target.value);
            }}
            className="w-full text-sm"
          />
        </label>

        <div className="flex justify-end gap-2">
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setValue('');
              onOpenChange(false);
            }}
          >
            {t('cancel')}
          </Button>
          <Button
            disabled={!matched || pending}
            onClick={() => {
              setValue('');
              onConfirm();
            }}
            variant="destructive"
            size="sm"
          >
            {pending ? t('confirmPending') : confirmLabel}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
