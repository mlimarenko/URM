import type { ReactNode } from 'react';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { useText } from '@/i18n/messages';
import { useNarrowLayout } from './hooks/use-narrow-layout';

/**
 * Инспектор узкого экрана: то же содержимое, что и на широком экране, но в
 * выезжающей панели Sheet. Компонент активен только до 1024 px — на широком
 * экране место инспектора занимает боковая колонка страницы.
 */

export interface NarrowInspectorSheetProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Заголовок панели; по умолчанию — «Параметры узла». */
  title?: string | undefined;
  /** Сторона выезда: снизу на узком экране, справа — когда просят. */
  side?: 'right' | 'bottom' | undefined;
  children: ReactNode;
}

export function NarrowInspectorSheet({
  open,
  onOpenChange,
  title,
  side = 'bottom',
  children,
}: Readonly<NarrowInspectorSheetProps>) {
  const t = useText();
  const narrow = useNarrowLayout();
  if (!narrow) return null;

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent side={side} aria-describedby={undefined} className="gap-3">
        <SheetHeader>
          <SheetTitle>{title ?? t('graphNodeParams')}</SheetTitle>
        </SheetHeader>
        {children}
      </SheetContent>
    </Sheet>
  );
}
