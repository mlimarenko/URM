import { createContext, useCallback, useContext, useLayoutEffect, useRef, useState } from 'react';

/**
 * A save guard is registered by an inspector field whose visible value is a
 * draft that has not yet been committed to the editor state. Registration
 * metadata makes these drafts unsaved without executing the guard. The workspace calls every guard
 * before it serializes the body for save. A guard commits the draft through
 * the tracked dispatch and returns `true`, or returns `false` to veto the save
 * when the draft is invalid (the field already shows its reason).
 */
export type SaveGuard = () => boolean | Promise<boolean>;

export interface SaveGuardRegistration {
  guard: SaveGuard;
  /** Visible pending or invalid draft; read without invoking the mutating guard. */
  hasDraft: boolean;
  phase?: 'identity' | 'numeric';
}

/** Registers one guard; the returned function unregisters it. */
export type RegisterSaveGuard = (registration: SaveGuardRegistration) => () => void;

export const SaveGuardContext = createContext<RegisterSaveGuard | null>(null);

/** Numeric buffers are separate from a panel's own pending-draft guard. */
export function useAuthoringValidity() {
  const register = useContext(SaveGuardContext);
  const count = useRef(0);
  const [invalid, setInvalid] = useState(false);
  const registerInvalidDraft = useCallback(() => {
    count.current += 1;
    setInvalid(true);
    return () => {
      count.current -= 1;
      setInvalid(count.current > 0);
    };
  }, []);
  useLayoutEffect(() => {
    if (invalid && register)
      return register({ hasDraft: true, phase: 'numeric', guard: () => false });
  }, [invalid, register]);
  return { invalid, registerInvalidDraft };
}

export const RenameNodeContext = createContext<{
  pending: boolean;
  error: boolean;
  focusId?: string | null;
  rename: (id: string, nextId: string, name: string) => Promise<boolean>;
} | null>(null);
