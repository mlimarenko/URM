import { useCallback, useLayoutEffect, useRef, useState, type Dispatch } from 'react';
import { api, type ProcessBody } from '@/api';
import { docToBody } from '../model/body-layout';
import { editorReducer, type EditorAction, type EditorState } from '../model/editor-state';

/** Owns tracked draft writes and one cancellable server transform; no expression parser. */
export function useNodeRename(
  source: ProcessBody,
  readOnly: boolean,
  state: EditorState,
  rawDispatch: Dispatch<EditorAction>,
) {
  const active = useRef<{ controller: AbortController; promise: Promise<boolean> } | null>(null);
  const generation = useRef(0);
  const current = useRef({ source, readOnly });
  const document = useRef(state);
  const [scope, setScope] = useState({ source, readOnly });
  const [pending, setPending] = useState(false);
  const [error, setError] = useState(false);
  const [focusId, setFocusId] = useState<string | null>(null);
  if (scope.source !== source || scope.readOnly !== readOnly) {
    setScope({ source, readOnly });
    setPending(false);
    setError(false);
    setFocusId(null);
  }
  useLayoutEffect(() => {
    document.current = state;
  }, [state]);
  useLayoutEffect(() => {
    current.current = { source, readOnly };
    return () => {
      generation.current += 1;
      active.current?.controller.abort();
      active.current = null;
    };
  }, [source, readOnly]);

  const dispatch = useCallback<Dispatch<EditorAction>>(
    (action) => {
      if (active.current && action.type !== 'applyRenamedBody') return;
      if (current.current.readOnly && action.type !== 'setSelection') return;
      document.current = editorReducer(document.current, action);
      rawDispatch(action);
    },
    [rawDispatch],
  );
  const getBody = useCallback(() => docToBody(document.current.doc), []);
  const rename = useCallback(
    (id: string, nextId: string, name: string): Promise<boolean> => {
      if (active.current) return active.current.promise;
      if (current.current.readOnly) return Promise.resolve(false);
      const submittedSource = current.current.source;
      const body = docToBody(document.current.doc);
      const node = body.nodes.find((item) => item.id === id);
      if (!node) return Promise.resolve(false);
      // Name and identity drafts form one transaction, including failure/undo.
      const named = { ...node };
      if (name === '') delete named.name;
      else named.name = name;
      const requestBody = {
        ...body,
        nodes: body.nodes.map((item) => (item.id === id ? named : item)),
      };
      const controller = new AbortController();
      const token = ++generation.current;
      setPending(true);
      setError(false);
      const promise = api
        .renameGraphNode(requestBody, id, nextId, controller.signal)
        .then((renamed) => {
          if (
            controller.signal.aborted ||
            generation.current !== token ||
            current.current.source !== submittedSource ||
            current.current.readOnly
          )
            return false;
          dispatch({ type: 'applyRenamedBody', id, nextId, body: renamed });
          setFocusId(nextId);
          return true;
        })
        .catch(() => {
          if (!controller.signal.aborted && generation.current === token) setError(true);
          return false;
        })
        .finally(() => {
          if (generation.current === token) {
            active.current = null;
            setPending(false);
          }
        });
      active.current = { controller, promise };
      return promise;
    },
    [dispatch],
  );
  return { pending, error, rename, focusId, dispatch, getBody };
}
