import { useState } from 'react';

export interface PermissionSelection {
  selected: string[];
  toggle: (permission: string) => void;
  select: (permissions: readonly string[]) => void;
  clear: () => void;
}

/**
 * Multi-select state shared by the settings dialogs. A toggle also clears the
 * dialog's validation error: the shown reason may already be resolved, and
 * leaving it would contradict the new selection.
 */
export function usePermissionSelection(
  initial: readonly string[],
  resetError: () => void,
): PermissionSelection {
  const [selected, setSelected] = useState<string[]>(() => [...initial]);
  return {
    selected,
    toggle: (permission) => {
      resetError();
      setSelected((current) =>
        current.includes(permission)
          ? current.filter((item) => item !== permission)
          : [...current, permission],
      );
    },
    select: (permissions) => {
      resetError();
      setSelected([...permissions]);
    },
    clear: () => {
      setSelected([]);
    },
  };
}
