import { cn } from '@/lib/utils';
import { avatarTone, getInitials } from '@/lib/avatar';

export function UserAvatar({
  name,
  className,
}: Readonly<{
  name: string;
  className?: string | undefined;
}>) {
  const tone = avatarTone(name);
  return (
    <span
      className={cn(
        'flex size-8 shrink-0 items-center justify-center rounded-full text-xs font-semibold select-none',
        tone.bg,
        tone.text,
        className,
      )}
      aria-hidden="true"
    >
      {getInitials(name)}
    </span>
  );
}
