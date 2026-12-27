import { useContext } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import '@testing-library/jest-dom';
import { SendErrorIndicator } from '../App';
import { ChatProvider } from '../ChatProvider';
import { PendingContext } from '../PendingContext';

type Listener = (event: MessageEvent) => void;

class MockEventSource {
  static instances: MockEventSource[] = [];
  onopen: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Set<Listener>>();
  private closed = false;

  constructor(_url: string) {
    MockEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: Listener) {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: Listener) {
    this.listeners.get(type)?.delete(listener);
  }

  emit(type: string, data = '{}') {
    if (this.closed) return;
    const evt = new MessageEvent(type, { data });
    for (const listener of this.listeners.get(type) ?? []) {
      listener(evt);
    }
  }

  close() {
    this.closed = true;
  }
}

type SseController = {
  send: (event: Record<string, unknown>) => void;
  close: () => void;
};

function createMockFetch(
  handler: (callIndex: number, ctrl: SseController) => Response | void | Promise<Response | void>,
) {
  const encoder = new TextEncoder();
  let callIndex = 0;

  return vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => {
    const idx = callIndex++;
    let streamController!: ReadableStreamDefaultController<Uint8Array>;
    let closed = false;
    const stream = new ReadableStream<Uint8Array>({
      start(c) {
        streamController = c;
      },
      cancel() {
        closed = true;
      },
    });
    const ctrl: SseController = {
      send(event) {
        if (closed) return;
        streamController.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
      },
      close() {
        if (closed) return;
        closed = true;
        streamController.close();
      },
    };
    const maybeResponse = await handler(idx, ctrl);
    if (maybeResponse) {
      closed = true;
      return maybeResponse;
    }
    return new Response(stream, {
      status: 200,
      headers: { 'content-type': 'text/event-stream' },
    });
  });
}

function ActionErrorControls() {
  const { setErrorText } = useContext(PendingContext);
  return (
    <>
      <button onClick={() => setErrorText('action failed')}>set-action-error</button>
      <button onClick={() => setErrorText('')}>set-empty-error</button>
      <button onClick={() => setErrorText(null)}>clear-all-errors</button>
    </>
  );
}

function renderProvider(sessionId = 's1') {
  return render(
    <ChatProvider agentName="alpha" sessionId={sessionId} isFreshSession={false} onOpenSubAgent={vi.fn()}>
      <SendErrorIndicator />
      <ActionErrorControls />
    </ChatProvider>,
  );
}

async function flushMicrotasks() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
    await Promise.resolve();
    await Promise.resolve();
  });
}

async function wakeAndRefresh() {
  await act(async () => {
    MockEventSource.instances.at(-1)?.emit('session-updated');
    await vi.advanceTimersByTimeAsync(300);
    await Promise.resolve();
    await Promise.resolve();
  });
}

function sendExplicitSnapshot(ctrl: SseController, messages: Record<string, unknown>[]) {
  ctrl.send({
    type: 'CUSTOM',
    name: 'history_snapshot_start',
    value: { companions: ['session_compaction', 'history_runtime_notes'] },
  });
  ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages });
  ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
  ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
}

beforeEach(() => {
  vi.useFakeTimers();
  MockEventSource.instances = [];
  vi.stubGlobal('EventSource', MockEventSource);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('error banner recovery through ChatProvider', () => {
  it('(a) clears an HTTP 503 attach error once a session-updated wake-up attaches, while the run is still active', async () => {
    const activeControllers: SseController[] = [];
    const fetchMock = createMockFetch((idx, ctrl) => {
      activeControllers[idx] = ctrl;
      if (idx === 0) {
        return new Response(
          'session changed after the request was authorized; retry the request',
          { status: 503, statusText: 'Service Unavailable' },
        );
      }
      // Second attach succeeds and remains open (run still active — no RUN_FINISHED).
      ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
      ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [{ id: 'u1', role: 'user', content: 'hi' }] });
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });

    expect(screen.getByTestId('send-error')).toHaveTextContent(/503/);

    await wakeAndRefresh();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(screen.queryByTestId('send-error')).toBeNull();

    // Clean up open stream.
    await act(async () => {
      activeControllers[1].send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
      activeControllers[1].close();
    });
  });

  it('(b) keeps a RUN_ERROR banner across a subsequent idle attach', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Upstream model failed' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [{ id: 'u1', role: 'user', content: 'hi' }] });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Upstream model failed');

    await wakeAndRefresh();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId('send-error')).toHaveTextContent('Upstream model failed');
  });

  it('(c) clears a RUN_ERROR banner once a later run emits output (with explicit snapshot unit)', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Model crashed' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        sendExplicitSnapshot(ctrl, [{ id: 'u1', role: 'user', content: 'retry' }]);
        ctrl.send({ type: 'TEXT_MESSAGE_START', messageId: 'a1', role: 'assistant' });
        ctrl.send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a1', delta: 'ok' });
        ctrl.send({ type: 'TEXT_MESSAGE_END', messageId: 'a1' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Model crashed');

    await wakeAndRefresh();

    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('(c) clears a RUN_ERROR banner on legacy THINKING_START output without explicit snapshot unit', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Model crashed' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [{ id: 'u1', role: 'user', content: 'retry' }] });
        ctrl.send({ type: 'THINKING_START' });
        ctrl.send({ type: 'THINKING_END' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Model crashed');

    await wakeAndRefresh();

    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('(c) clears a RUN_ERROR banner when a recovery stream emits output', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Model crashed' });
        ctrl.close();
      } else if (idx === 1) {
        // Primary stream opens an explicit snapshot unit and closes incomplete -> triggers recovery.
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.close();
      } else {
        // Recovery stream commits snapshot and emits live output from the new run.
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1-rec' });
        sendExplicitSnapshot(ctrl, [{ id: 'u1', role: 'user', content: 'retry' }]);
        ctrl.send({ type: 'TOOL_CALL_START', toolCallId: 'tc1', toolCallName: 'read', parentMessageId: 'a1' });
        ctrl.send({ type: 'TOOL_CALL_END', toolCallId: 'tc1' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1-rec' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Model crashed');

    await wakeAndRefresh();
    await flushMicrotasks();

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('(d) restores RUN_ERROR text after a transient 503 attach clears on a successful idle attach', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Model quota exceeded' });
        ctrl.close();
      } else if (idx === 1) {
        return new Response('session changed', { status: 503, statusText: 'Service Unavailable' });
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [{ id: 'u1', role: 'user', content: 'hi' }] });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Model quota exceeded');

    await wakeAndRefresh();
    expect(screen.getByTestId('send-error')).toHaveTextContent(/503/);

    await wakeAndRefresh();
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(screen.getByTestId('send-error')).toHaveTextContent('Model quota exceeded');
  });

  it('(e) clears a compaction failure banner when a later compaction starts', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_failed',
          value: { error: 'Compaction failed: disk full', compaction_id: 'c1' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_started',
          value: { compaction_id: 'c2' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Compaction failed: disk full');

    await wakeAndRefresh();

    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('(e) clears a compaction failure banner when a later compaction completes without a preceding started event', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_failed',
          value: { error: 'Compaction failed: timeout', compaction_id: 'c1' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_completed',
          value: { outcome: { status: 'compacted' }, compaction_id: 'c2' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Compaction failed: timeout');

    await wakeAndRefresh();

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('shows a new action error over 503, ignores empty string, and clears all stored origins on setErrorText(null)', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_failed',
          value: { error: 'Compaction failed: hidden', compaction_id: 'c1' },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'Hidden run error' });
        ctrl.close();
      } else if (idx === 1) {
        return new Response('session changed', { status: 503, statusText: 'Service Unavailable' });
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [] });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Hidden run error');

    await wakeAndRefresh();
    expect(screen.getByTestId('send-error')).toHaveTextContent(/503/);

    fireEvent.click(screen.getByText('set-empty-error'));
    expect(screen.getByTestId('send-error')).toHaveTextContent(/503/);

    fireEvent.click(screen.getByText('set-action-error'));
    expect(screen.getByTestId('send-error')).toHaveTextContent('action failed');

    fireEvent.click(screen.getByText('clear-all-errors'));
    expect(screen.queryByTestId('send-error')).toBeNull();

    // Neither the hidden run error nor hidden compaction error reappears on idle attach.
    await wakeAndRefresh();
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('clears hidden errors when switching sessions', async () => {
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_history_warning',
          value: { message: 'Old session warning' },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'Old session failure' });
        ctrl.close();
      } else if (idx === 1) {
        return new Response('session changed', { status: 503, statusText: 'Service Unavailable' });
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't2', runId: 'r2' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [] });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't2', runId: 'r2' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    const { rerender } = renderProvider('s1');
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent('Old session failure');

    await wakeAndRefresh();
    expect(screen.getByTestId('send-error')).toHaveTextContent(/503/);

    rerender(
      <ChatProvider agentName="alpha" sessionId="s2" isFreshSession={false} onOpenSubAgent={vi.fn()}>
        <SendErrorIndicator />
        <ActionErrorControls />
      </ChatProvider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });

    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(screen.queryByTestId('send-error')).toBeNull();
  });

  it('keeps session_history_warning across idle attach, run output, and compaction completion, and does not displace RUN_ERROR on replay', async () => {
    const warning = 'Failed to load session history: corrupt entry';
    const fetchMock = createMockFetch((idx, ctrl) => {
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r0' });
        ctrl.send({ type: 'CUSTOM', name: 'session_history_warning', value: { message: warning } });
        ctrl.send({ type: 'TEXT_MESSAGE_START', messageId: 'a1', role: 'assistant' });
        ctrl.send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'a1', delta: 'hi' });
        ctrl.send({ type: 'TEXT_MESSAGE_END', messageId: 'a1' });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r0' });
        ctrl.close();
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [] });
        ctrl.send({
          type: 'CUSTOM',
          name: 'session_compacting_completed',
          value: { outcome: { status: 'compacted' }, compaction_id: 'c1' },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
      } else if (idx === 2) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
        ctrl.send({ type: 'RUN_ERROR', message: 'Upstream model failed' });
        ctrl.close();
      } else {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
        ctrl.send({ type: 'MESSAGES_SNAPSHOT', messages: [] });
        ctrl.send({ type: 'CUSTOM', name: 'session_history_warning', value: { message: warning } });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
        ctrl.close();
      }
    });
    vi.stubGlobal('fetch', fetchMock);

    renderProvider();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByTestId('send-error')).toHaveTextContent(warning);

    await wakeAndRefresh();
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId('send-error')).toHaveTextContent(warning);

    await wakeAndRefresh();
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(screen.getByTestId('send-error')).toHaveTextContent('Upstream model failed');

    await wakeAndRefresh();
    expect(fetchMock).toHaveBeenCalledTimes(4);
    expect(screen.getByTestId('send-error')).toHaveTextContent('Upstream model failed');
  });
});
