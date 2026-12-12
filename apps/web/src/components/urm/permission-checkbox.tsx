import { Checkbox } from '@/components/ui/checkbox';
import { useLanguage } from '@/i18n/context';
import { permissionLabel } from '@/lib/vocabulary';

/** One scope of a permission multi-select; the visible label is its accessible name. */
export function PermissionCheckbox({
  permission,
  checked,
  disabled,
  onCheckedChange,
}: Readonly<{
  permission: string;
  checked: boolean;
  disabled?: boolean | undefined;
  onCheckedChange: () => void;
}>) {
  const { language } = useLanguage();
  return (
    <label className="flex items-center gap-2 text-sm">
      <Checkbox checked={checked} disabled={disabled} onCheckedChange={onCheckedChange} />
      <span className="min-w-0 [overflow-wrap:anywhere]">
        {permissionLabel(permission, language)}
      </span>
    </label>
  );
}
