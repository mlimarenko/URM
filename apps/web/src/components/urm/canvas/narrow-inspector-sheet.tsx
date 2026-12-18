import type { ReactNode } from 'react';
import { Sheet, SheetContent, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { useText } from '@/i18n/messages';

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
