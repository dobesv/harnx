import { useReducer } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen } from '@testing-library/react';
import '@testing-library/jest-dom';
import { SubAgentSessionNotes } from '../SubAgentSessionNotes';
import { SubAgentNotesContext } from '../SubAgentNotesContext';
import {
  INITIAL_SUB_AGENT_NOTES_STATE,
  reduceSubAgentNotes,
  type SubAgentNote,
} from '../subAgentNotes';

type MockEventSourceListener = (event: MessageEvent) => void;

class ControllableMockEventSource {
  static instances: ControllableMockEventSource[] = [];
  readonly url: string;
  readonly listeners = new Map<string, Set<MockEventSourceListener>>();
  onopen: ((event: Event) => void) | null = null;
  closed = false;

  constructor(url: string) {
    this.url = url;
    ControllableMockEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: MockEventSourceListener) {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: MockEventSourceListener) {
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
  signal: AbortSignal | undefined;
  send: (event: Record<string, unknown>) => void;
  close: () => void;
};

function createSseMockFetch(
  handler: (callIndex: number, req: SseController) => void | Promise<void>,
) {
  const encoder = new TextEncoder();
  const requests: Array<{ url: string; body: Record<string, unknown> }> = [];

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
    const rawBody = typeof init?.body === 'string' ? init.body : '';
    const body = rawBody ? (JSON.parse(rawBody) as Record<string, unknown>) : {};
    const idx = requests.length;
    requests.push({ url, body });

    let streamController!: ReadableStreamDefaultController<Uint8Array>;
    let closed = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        streamController = controller;
        if (init?.signal) {
          const onAbort = () => {
            if (closed) return;
            closed = true;
            try {
              controller.error(init.signal?.reason ?? new DOMException('Aborted', 'AbortError'));
            } catch {
              // ignore
            }
          };
          if (init.signal.aborted) onAbort();
          else init.signal.addEventListener('abort', onAbort, { once: true });
        }
      },
    });

    const sseCtrl: SseController = {
      signal: init?.signal ?? undefined,
      send: (event) => {
        if (closed) return;
        streamController.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
      },
      close: () => {
        if (closed) return;
        closed = true;
        try {
          streamController.close();
        } catch {
          // ignore
        }
      },
    };

    void Promise.resolve().then(() => handler(idx, sseCtrl));

    return new Response(stream, {
      status: 200,
      headers: { 'content-type': 'text/event-stream' },
    });
  });

  return { fetchMock, requests };
}

function SubAgentHarness({ initialNote }: { initialNote: SubAgentNote }) {
  const [state, dispatch] = useReducer(reduceSubAgentNotes, {
    ...INITIAL_SUB_AGENT_NOTES_STATE,
    notes: [initialNote],
  });
  return (
    <SubAgentNotesContext.Provider value={{ notes: state.notes, openSession: vi.fn(), dispatch }}>
      <SubAgentSessionNotes notes={state.notes} onOpen={vi.fn()} />
    </SubAgentNotesContext.Provider>
  );
}

describe('ChildMetricsSubscriber recovery & isSyncBlocked gate', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    ControllableMockEventSource.instances = [];
    (globalThis as any).EventSource = ControllableMockEventSource;
  });

  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    globalThis.fetch = originalFetch;
    (globalThis as any).EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('enforces 2-POST ceiling across rapid primary+recovery failure, queued session-updated refreshes, and delayed 5s child teardown', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        // Primary child attach fails mid-snapshot unit with RUN_ERROR
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary child snapshot failed' });
        ctrl.close();
      } else if (idx === 1) {
        // Sterile recovery child attach also fails
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r1' });
        ctrl.send({ type: 'RUN_ERROR', message: 'recovery child snapshot failed' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const childNote: SubAgentNote = {
      id: 'inv-1',
      invocationId: 'inv-1',
      toolCallId: 'tc-1',
      agent: 'researcher',
      sessionId: 'child-session-1',
      parentMessageId: 'assistant-1',
      status: 'running',
      elapsedMs: 0,
      inputTokens: 0,
      outputTokens: 0,
      cachedTokens: 0,
      toolCallCount: 0,
      updatedAtMs: now,
      startedAtMs: now,
    };

    render(<SubAgentHarness initialNote={childNote} />);

    // Emit an immediate wakeup while initial refresh + recovery are running
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });

    // Primary failed + 1 sterile recovery = 2 POSTs total. Child stays in 5s delayed terminal window.
    expect(requests.length).toBe(2);
    expect(screen.getByText('Running')).toBeInTheDocument();

    // Emit repeated session-updated wakeups while recovery is exhausted & child subscriber is still mounted
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);

    // Advance past the 5s startup floor -> delayed CHILD_TERMINAL transitions child to Failed and unmounts subscriber
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    expect(screen.getByText('Failed')).toBeInTheDocument();
    expect(requests.length).toBe(2);
  });
});
