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

  it('keeps still-running child Running and surfaces observer error separately when recovery fails with a transport error (no synthetic RUN_ERROR)', async () => {
    vi.useFakeTimers();
    let callIdx = 0;
    const encoder = new TextEncoder();
    const fetchMock = vi.fn(async () => {
      const idx = callIdx++;
      if (idx === 0) {
        // Primary child attach fails mid-snapshot unit (stream closes incomplete without RUN_ERROR)
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
            send({
              type: 'CUSTOM',
              name: 'history_snapshot_start',
              value: { companions: ['session_compaction', 'history_runtime_notes'] },
            });
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      // Sterile recovery transport failure (child may still be running on the server!)
      throw new TypeError('Failed to fetch');
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const childNote: SubAgentNote = {
      id: 'inv-transport',
      invocationId: 'inv-transport',
      toolCallId: 'tc-transport',
      agent: 'researcher',
      sessionId: 'child-session-transport',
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

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });

    // Primary + 1 sterile recovery = 2 POSTs; exhausted latch prevents a 3rd POST.
    expect(callIdx).toBe(2);
    // Still-running child MUST remain Running (NOT falsely transitioned to Failed!)
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByText('Failed')).not.toBeInTheDocument();
    // Observer error MUST be visible separately!
    expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

    // Even past the 5s floor and with repeated wakeups, child stays Running and zero 3rd POST fires.
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(5_500);
    });
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByText('Failed')).not.toBeInTheDocument();
    expect(callIdx).toBe(2);
  });

  it('retains session-updated wakeup during open child snapshot unit and coalesces into one refresh after coherent publication', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'c_u1', role: 'user', content: 'start child' }],
        });
      } else if (idx === 1) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            { id: 'c_u1', role: 'user', content: 'start child' },
            { id: 'c_a1', role: 'assistant', content: 'child finished' },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 'child-1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now() - 10_000;
    const childNote: SubAgentNote = {
      id: 'inv-wakeup',
      invocationId: 'inv-wakeup',
      toolCallId: 'tc-wakeup',
      agent: 'researcher',
      sessionId: 'child-session-wakeup',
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

    // Initial hydration opens snapshot unit (stays open)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(requests.length).toBe(1);

    // Multiple /events session-updated advisories arrive while explicit snapshot unit is open
    await act(async () => {
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(requests.length).toBe(1);

    // Finish coherent publication -> child remains Running until next refresh fetches terminal state
    await act(async () => {
      controllers[0].send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      controllers[0].send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
      controllers[0].close();
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(requests.length).toBe(1);

    // Re-armed coalesced refresh fires once after debounce and picks up genuine child RUN_FINISHED -> Done!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByText('Done')).toBeInTheDocument();
  });

  it('preserves genuine primary child RUN_ERROR when sterile recovery fails with a transport error', async () => {
    vi.useFakeTimers();
    let callIdx = 0;
    const encoder = new TextEncoder();
    const fetchMock = vi.fn(async () => {
      const idx = callIdx++;
      if (idx === 0) {
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
            send({
              type: 'CUSTOM',
              name: 'history_snapshot_start',
              value: { companions: ['session_compaction', 'history_runtime_notes'] },
            });
            send({ type: 'RUN_ERROR', message: 'primary child failed' });
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      throw new TypeError('Failed to fetch');
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const childNote: SubAgentNote = {
      id: 'inv-primary-err',
      invocationId: 'inv-primary-err',
      toolCallId: 'tc-primary-err',
      agent: 'researcher',
      sessionId: 'child-session-primary-err',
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

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(callIdx).toBe(2);
    expect(screen.getByText('Running')).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    expect(screen.getByText('Failed')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it.each([
    {
      name: 'standalone RUN_ERROR on recovery stream',
      emitRecoveryError: (send: (ev: unknown) => void) => {
        send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r1' });
        send({ type: 'RUN_ERROR', message: 'recovery observer attach failed' });
      },
    },
    {
      name: 'mid-unit RUN_ERROR on recovery stream',
      emitRecoveryError: (send: (ev: unknown) => void) => {
        send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r1' });
        send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        send({ type: 'RUN_ERROR', message: 'recovery unit interrupted' });
      },
    },
  ])(
    'keeps still-running child Running and surfaces observer error when primary is incomplete without RUN_ERROR and recovery emits $name',
    async ({ emitRecoveryError }) => {
      vi.useFakeTimers();
      let callIdx = 0;
      const encoder = new TextEncoder();
      const fetchMock = vi.fn(async () => {
        const idx = callIdx++;
        if (idx === 0) {
          // Primary child attach fails mid-snapshot unit WITHOUT RUN_ERROR
          const stream = new ReadableStream<Uint8Array>({
            start(controller) {
              const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
              send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
              send({
                type: 'CUSTOM',
                name: 'history_snapshot_start',
                value: { companions: ['session_compaction', 'history_runtime_notes'] },
              });
              controller.close();
            },
          });
          return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
        }
        // Recovery stream emits RUN_ERROR without primary terminal authority
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            emitRecoveryError(send);
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      });
      globalThis.fetch = fetchMock as any;

      const now = Date.now();
      const childNote: SubAgentNote = {
        id: 'inv-rec-err',
        invocationId: 'inv-rec-err',
        toolCallId: 'tc-rec-err',
        agent: 'researcher',
        sessionId: 'child-session-rec-err',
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

      await act(async () => {
        await vi.advanceTimersByTimeAsync(300);
      });

      expect(callIdx).toBe(2);
      expect(screen.getByText('Running')).toBeInTheDocument();
      expect(screen.queryByText('Failed')).not.toBeInTheDocument();
      expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

      // Even past the 5s startup floor and after repeated session-updated wakeups, child remains Running with zero 3rd POST.
      await act(async () => {
        ControllableMockEventSource.instances.at(-1)?.emit('session-updated', '{}');
        await vi.advanceTimersByTimeAsync(5_500);
      });
      expect(screen.getByText('Running')).toBeInTheDocument();
      expect(screen.queryByText('Failed')).not.toBeInTheDocument();
      expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);
      expect(callIdx).toBe(2);
    },
  );

  it('transitions to Failed through child startup grace while recovery is held pending, with no transient observer alert while Running', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary child failed' });
        ctrl.close();
      }
      // idx === 1 (recovery) stays pending indefinitely through the 5s startup grace window!
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const childNote: SubAgentNote = {
      id: 'inv-pending-rec',
      invocationId: 'inv-pending-rec',
      toolCallId: 'tc-pending-rec',
      agent: 'researcher',
      sessionId: 'child-session-pending-rec',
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

    // Initial hydration + primary RUN_ERROR + pending recovery started
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Midway through startup grace (2.5s): still Running, still NO transient observer-only alert
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_500);
    });
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Past 5s startup grace while recovery is STILL pending -> child MUST transition to Failed
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_600);
    });
    expect(screen.getByText('Failed')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(requests.length).toBe(2);
  });

  it('preserves genuine primary child RUN_ERROR through successful recovery before startup grace without resetting timer or turning into Done', async () => {
    vi.useFakeTimers();
    const controllers: SseController[] = [];
    const { fetchMock, requests } = createSseMockFetch((idx, ctrl) => {
      controllers[idx] = ctrl;
      if (idx === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({ type: 'RUN_ERROR', message: 'primary child failed' });
        ctrl.close();
      } else if (idx === 1) {
        // Recovery succeeds cleanly BEFORE 5s grace with RUN_STARTED -> snapshot -> RUN_FINISHED
        ctrl.send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: { companions: ['session_compaction', 'history_runtime_notes'] },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [{ id: 'c_u1', role: 'user', content: 'recovered child' }],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_runtime_notes', value: {} });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 'child-1', runId: 'r1' });
        ctrl.close();
      }
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const childNote: SubAgentNote = {
      id: 'inv-succ-rec',
      invocationId: 'inv-succ-rec',
      toolCallId: 'tc-succ-rec',
      agent: 'researcher',
      sessionId: 'child-session-succ-rec',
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

    // Primary RUN_ERROR + successful recovery complete well before 5s
    await act(async () => {
      await vi.advanceTimersByTimeAsync(400);
    });
    expect(requests.length).toBe(2);
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByText('Done')).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Advance past remaining startup grace (4.7s) -> timer was NOT reset and child becomes Failed, NOT Done!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_700);
    });
    expect(screen.getByText('Failed')).toBeInTheDocument();
    expect(screen.queryByText('Done')).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('clears observerErrors when a child note is removed and re-added with the same ID, retains still-mounted alert, and fences disposed callbacks', async () => {
    vi.useFakeTimers();
    let callIdx = 0;
    const encoder = new TextEncoder();
    let firstPrimaryController: ReadableStreamDefaultController<Uint8Array> | null = null;
    const fetchMock = vi.fn(async () => {
      const idx = callIdx++;
      if (idx === 0) {
        // First mount primary fails mid-unit
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            firstPrimaryController = controller;
            const send = (ev: unknown) => controller.enqueue(encoder.encode(`data: ${JSON.stringify(ev)}\n\n`));
            send({ type: 'RUN_STARTED', threadId: 'child-1', runId: 'r0' });
            send({
              type: 'CUSTOM',
              name: 'history_snapshot_start',
              value: { companions: ['session_compaction', 'history_runtime_notes'] },
            });
            controller.close();
          },
        });
        return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (idx === 1) {
        // First mount recovery transport failure -> exhausted with observerError
        throw new TypeError('Failed to fetch');
      }
      // Second mount (after remove + re-add) stays pending indefinitely
      return await new Promise<Response>(() => {});
    });
    globalThis.fetch = fetchMock as any;

    const now = Date.now();
    const baseNote: SubAgentNote = {
      id: 'live:inv-readd',
      invocationId: 'inv-readd',
      toolCallId: 'tc-readd',
      agent: 'researcher',
      sessionId: 'child-session-readd',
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

    const { rerender } = render(<SubAgentHarness initialNote={baseNote} />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(callIdx).toBe(2);
    expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

    // Still-mounted exhausted observer retains alert on normal re-render
    rerender(<SubAgentHarness initialNote={baseNote} />);
    expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

    // Render SubAgentSessionNotes directly so we can drop and re-add the same note ID
    cleanup();
    callIdx = 0;
    firstPrimaryController = null;
    const dispatch = vi.fn();
    const onOpen = vi.fn();
    const { rerender: rerenderNotes } = render(
      <SubAgentNotesContext.Provider value={{ notes: [baseNote], openSession: onOpen, dispatch }}>
        <SubAgentSessionNotes notes={[baseNote]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(callIdx).toBe(2);
    expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

    // Re-render with same mounted note (updated metrics) -> exhausted alert STILL retained
    const updatedNote = { ...baseNote, elapsedMs: 1000, updatedAtMs: now + 1000 };
    rerenderNotes(
      <SubAgentNotesContext.Provider value={{ notes: [updatedNote], openSession: onOpen, dispatch }}>
        <SubAgentSessionNotes notes={[updatedNote]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );
    expect(screen.getByRole('alert')).toHaveTextContent(/Observer error:/);

    // Remove note (notes=[]) -> unmounts ChildMetricsSubscriber and clears observerErrors entry
    rerenderNotes(
      <SubAgentNotesContext.Provider value={{ notes: [], openSession: onOpen, dispatch }}>
        <SubAgentSessionNotes notes={[]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Re-add note with same ID while new fetch is pending -> NO stale Observer error alert!
    rerenderNotes(
      <SubAgentNotesContext.Provider value={{ notes: [baseNote], openSession: onOpen, dispatch }}>
        <SubAgentSessionNotes notes={[baseNote]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(screen.getByText('Running')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    // Also verify disposed ChildMetricsSubscriber callbacks are fenced when an active fetch errors after note removal
    cleanup();
    const pendingControllers: SseController[] = [];
    const { fetchMock: lateFetchMock } = createSseMockFetch((idx, ctrl) => {
      pendingControllers[idx] = ctrl;
    });
    globalThis.fetch = lateFetchMock as any;
    const lateDispatch = vi.fn();
    const { rerender: rerenderLate } = render(
      <SubAgentNotesContext.Provider value={{ notes: [baseNote], openSession: onOpen, dispatch: lateDispatch }}>
        <SubAgentSessionNotes notes={[baseNote]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(300);
    });
    expect(pendingControllers).toHaveLength(1);
    rerenderLate(
      <SubAgentNotesContext.Provider value={{ notes: [], openSession: onOpen, dispatch: lateDispatch }}>
        <SubAgentSessionNotes notes={[]} onOpen={onOpen} />
      </SubAgentNotesContext.Provider>,
    );
    const dispatchCallsAfterRemove = lateDispatch.mock.calls.length;
    await act(async () => {
      pendingControllers[0].send({ type: 'RUN_FINISHED', threadId: 'child-1', runId: 'r-late' });
      await vi.advanceTimersByTimeAsync(5_500);
    });
    expect(lateDispatch).toHaveBeenCalledTimes(dispatchCallsAfterRemove);
    void firstPrimaryController;
  });
});
