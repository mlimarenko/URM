import { Plus } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';

/** First step of a newly created draft: configure the starter block or add actions. */
export function ProcessStartGuide({ onOpenPalette }: Readonly<{ onOpenPalette: () => void }>) {
  const t = useText();
  return (
    <section className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2 rounded-md border border-border bg-muted/30 px-3 py-2 text-xs">
      <p className="min-w-0 flex-1 text-muted-foreground [overflow-wrap:anywhere]">
        {t('processesNewDescription')}
      </p>
      <Button type="button" variant="outline" size="sm" onClick={onOpenPalette}>
        <Plus className="size-3.5" aria-hidden="true" />
        {t('paletteBlocksTitle')}
      </Button>
    </section>
  );
}
