export function getInitials(name: string): string {
  const parts = name
    .trim()
    .split(/[\s._-]+/)
    .filter(Boolean);
  const first = parts[0];
  const second = parts[1];
  if (first && second) {
    return `${first.charAt(0)}${second.charAt(0)}`.toUpperCase();
  }
  return name.slice(0, 2).toUpperCase();
}

export function avatarTone(name: string): { bg: string; text: string } {
  let hash = 0;
  for (let i = 0; i < name.length; i++) hash = (hash * 31 + name.charCodeAt(i)) | 0;
  const colors = [
    { bg: 'bg-blue-500/10 dark:bg-blue-400/15', text: 'text-blue-800 dark:text-blue-400' },
    {
      bg: 'bg-emerald-500/10 dark:bg-emerald-400/15',
      text: 'text-emerald-800 dark:text-emerald-400',
    },
    { bg: 'bg-violet-500/10 dark:bg-violet-400/15', text: 'text-violet-800 dark:text-violet-400' },
    { bg: 'bg-amber-500/10 dark:bg-amber-400/15', text: 'text-amber-800 dark:text-amber-400' },
    { bg: 'bg-rose-500/10 dark:bg-rose-400/15', text: 'text-rose-800 dark:text-rose-400' },
    { bg: 'bg-cyan-500/10 dark:bg-cyan-400/15', text: 'text-cyan-800 dark:text-cyan-400' },
  ];
  return colors[Math.abs(hash) % colors.length] ?? { bg: 'bg-blue-500/10', text: 'text-blue-800' };
}
