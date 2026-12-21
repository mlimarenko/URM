import { act, fireEvent, render, renderHook, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { PointerEvent as ReactPointerEvent } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { ProcessNode } from '@/api';
import { I18nProvider } from '@/i18n/I18nProvider';
import { CanvasNode } from '../canvas-node';
import type { EditorAction } from '../model/editor-state';
import type { Rect } from '../model/types';
import { useEdgeConnection } from './use-edge-connection';

const boxes: Record<string, Rect> = {
  a: { x: 0, y: 0, width: 224, height: 52 },
  b: { x: 300, y: 0, width: 224, height: 52 },
};

function pointerEvent(overrides: Partial<ReactPointerEvent> = {}): ReactPointerEvent {
  return {
    pointerId: 1,
    button: 0,
    clientX: 0,
    clientY: 0,
    stopPropagation: vi.fn(),
    preventDefault: vi.fn(),
    ...overrides,
  } as unknown as ReactPointerEvent;
}

function setup(readOnly = false) {
  const dispatch = vi.fn();
  const { result } = renderHook(() =>
    useEdgeConnection({
      dispatch,
      getBoxes: () => boxes,
      toGraph: (clientX, clientY) => ({ x: clientX, y: clientY }),
      readOnly,
    }),
  );
  return { dispatch, result };
}

describe('useEdgeConnection', () => {
  it('arms by click and completes a single connection to the target', () => {
    const { dispatch, result } = setup();
    act(() => {
      result.current.startArmed('a');
    });
    expect(result.current.armedFromId).toBe('a');

    act(() => {
      expect(result.current.completeArmed('b')).toBe(true);
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
    expect(dispatch).toHaveBeenCalledWith({ type: 'connect', from: 'a', to: 'b' });
    expect(result.current.armedFromId).toBeNull();

    act(() => {
      expect(result.current.completeArmed('b')).toBe(false);
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
  });

  it('cancels without dispatching when the armed source is activated again', () => {
    const { dispatch, result } = setup();
    act(() => {
      result.current.startArmed('a');
    });
    act(() => {
      expect(result.current.completeArmed('a')).toBe(true);
    });
    expect(dispatch).not.toHaveBeenCalled();
    expect(result.current.armedFromId).toBeNull();
  });

  it('toggles the armed source and clears it on cancel', () => {
    const { result } = setup();
    act(() => {
      result.current.startArmed('a');
    });
    act(() => {
      result.current.startArmed('a');
    });
    expect(result.current.armedFromId).toBeNull();

    act(() => {
      result.current.startArmed('a');
      result.current.cancel();
    });
    expect(result.current.armedFromId).toBeNull();
  });

  it('arms on a stationary port press and click, then completes to the target', () => {
    const { dispatch, result } = setup();
    act(() => {
      result.current.onOutputPointerDown(pointerEvent({ clientX: 112, clientY: 52 }), 'a');
    });
    expect(result.current.pending?.fromId).toBe('a');

    act(() => {
      fireEvent(window, new PointerEvent('pointerup', { pointerId: 1 }));
    });
    expect(result.current.pending).toBeNull();
    expect(result.current.armedFromId).toBeNull();

    act(() => {
      result.current.startArmed('a', 1);
    });
    expect(result.current.armedFromId).toBe('a');

    act(() => {
      result.current.onInputPointerUp(pointerEvent(), 'b');
      expect(result.current.completeArmed('b')).toBe(true);
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
    expect(dispatch).toHaveBeenCalledWith({ type: 'connect', from: 'a', to: 'b' });
  });

  it('connects once on drop and ignores a trailing drag click', () => {
    const { dispatch, result } = setup();
    act(() => {
      result.current.onOutputPointerDown(pointerEvent({ clientX: 112, clientY: 52 }), 'a');
    });
    act(() => {
      fireEvent(
        window,
        new PointerEvent('pointermove', { pointerId: 1, clientX: 420, clientY: 120 }),
      );
    });
    expect(result.current.pending?.to).toEqual({ x: 420, y: 120 });

    act(() => {
      result.current.onInputPointerUp(pointerEvent(), 'b');
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
    expect(dispatch).toHaveBeenCalledWith({ type: 'connect', from: 'a', to: 'b' });
    expect(result.current.pending).toBeNull();

    act(() => {
      result.current.onInputPointerUp(pointerEvent(), 'b');
      result.current.startArmed('a', 1);
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
    expect(result.current.armedFromId).toBeNull();

    act(() => {
      fireEvent(window, new PointerEvent('pointerup', { pointerId: 1 }));
    });
    expect(dispatch).toHaveBeenCalledTimes(1);
  });

  it('does not connect or arm on the same node and suppresses the drag click', () => {
    const { dispatch, result } = setup();
    act(() => {
      result.current.onOutputPointerDown(pointerEvent(), 'a');
    });
    act(() => {
      fireEvent(window, new PointerEvent('pointermove', { pointerId: 1, clientX: 40, clientY: 0 }));
      result.current.onInputPointerUp(pointerEvent(), 'a');
      result.current.startArmed('a', 1);
    });
    expect(dispatch).not.toHaveBeenCalled();
    expect(result.current.armedFromId).toBeNull();
  });

  it('accepts a fresh port press after a drag without keeping the old suppression', () => {
    const { result } = setup();
    act(() => {
      result.current.onOutputPointerDown(pointerEvent(), 'a');
    });
    act(() => {
      fireEvent(window, new PointerEvent('pointermove', { pointerId: 1, clientX: 40, clientY: 0 }));
    });
    act(() => {
      fireEvent(window, new PointerEvent('pointerup', { pointerId: 1 }));
    });
    act(() => {
      result.current.startArmed('a', 1);
    });
    expect(result.current.armedFromId).toBeNull();

    act(() => {
      result.current.onOutputPointerDown(pointerEvent({ pointerId: 2 }), 'a');
    });
    act(() => {
      fireEvent(window, new PointerEvent('pointerup', { pointerId: 2 }));
    });
    act(() => {
      result.current.startArmed('a', 1);
    });
    expect(result.current.armedFromId).toBe('a');
  });

  it('ignores read-only gestures, arming and input release', () => {
    const { dispatch, result } = setup(true);
    act(() => {
      result.current.onOutputPointerDown(pointerEvent(), 'a');
      result.current.startArmed('a');
      result.current.onInputPointerUp(pointerEvent(), 'b');
    });
    expect(result.current.pending).toBeNull();
    expect(result.current.armedFromId).toBeNull();
    expect(result.current.completeArmed('b')).toBe(false);
    expect(dispatch).not.toHaveBeenCalled();
  });

  it('connects by clicking an output port and then a target card or input port', async () => {
    const user = userEvent.setup();
    const connects: string[] = [];
    const nodeA: ProcessNode = { id: 'a', type: 'set', values: {} };
    const nodeB: ProcessNode = { id: 'b', type: 'set', values: {} };
    function Harness() {
      const connection = useEdgeConnection({
        dispatch: (action: EditorAction) => {
          if (action.type === 'connect') connects.push(`${action.from}->${action.to ?? 'null'}`);
        },
        getBoxes: () => boxes,
        toGraph: (clientX, clientY) => ({ x: clientX, y: clientY }),
      });
      const armed = connection.armedFromId;
      const connectTarget = (id: string) =>
        armed === null ? undefined : id === armed ? ('invalid' as const) : ('valid' as const);
      const renderNode = (node: ProcessNode) => (
        <CanvasNode
          node={node}
          position={{ x: boxes[node.id]?.x ?? 0, y: boxes[node.id]?.y ?? 0 }}
          isStart={node.id === 'a'}
          selected={false}
          connect={connectTarget(node.id)}
          onPointerDown={() => undefined}
          onActivate={(id) => {
            connection.completeArmed(id);
          }}
          onStartConnect={connection.onOutputPointerDown}
          onClickOutPort={connection.startArmed}
          onDropConnect={(event, id) => {
            connection.onInputPointerUp(event, id);
          }}
          onClickInPort={(id) => {
            connection.completeArmed(id);
          }}
        />
      );
      return (
        <div>
          {renderNode(nodeA)}
          {renderNode(nodeB)}
        </div>
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    const portButton = (nodeId: string, kind: 'in' | 'out'): HTMLButtonElement => {
      const frame = screen.getByTestId(`canvas-node-${nodeId}`).parentElement;
      const element = frame?.querySelector(`[data-port="${kind}"]`);
      if (!(element instanceof HTMLButtonElement)) {
        throw new Error(`missing ${kind} port on ${nodeId}`);
      }
      return element;
    };

    await user.click(portButton('a', 'out'));
    await user.click(screen.getByTestId('canvas-node-b'));
    expect(connects).toEqual(['a->b']);

    await user.click(portButton('a', 'out'));
    await user.click(portButton('b', 'in'));
    expect(connects).toEqual(['a->b', 'a->b']);
  });
});
