import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import '@testing-library/jest-dom';
import { useContext } from 'react';
import { ChatProvider } from '../ChatProvider';
import { StatusBar, ThreadMessages } from '../App';
import { SubAgentNotesContext } from '../SubAgentNotesContext';
import { getDialogFocusables } from '../useHistoryDialog';

class MockEventSource {
  static instances: MockEventSource[] = [];
  close = vi.fn();
  addEventListener = vi.fn();
  removeEventListener = vi.fn();
  constructor(_url: string) {
    MockEventSource.instances.push(this);
  }
}

type SseController = {
  body: Record<string, unknown>;
  send: (event: Record<string, unknown>) => void;
  close: () => void;
};

function createSseMockFetch(
  handler: (callIndex: number, req: SseController) => void | Promise<void>,
) {
  const encoder = new TextEncoder();
  let callCount = 0;

  return vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
    const rawBody = typeof init?.body === 'string' ? init.body : '';
    const body = rawBody ? (JSON.parse(rawBody) as Record<string, unknown>) : {};
    const idx = callCount++;

    let streamController!: ReadableStreamDefaultController<Uint8Array>;
    let closed = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        streamController = controller;
      },
    });

    const sseCtrl: SseController = {
      body,
      send: (event) => {
        if (closed) return;
        streamController.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
      },
      close: () => {
        if (closed) return;
        closed = true;
        streamController.close();
      },
    };

    void Promise.resolve().then(() => handler(idx, sseCtrl));

    return new Response(stream, {
      status: 200,
      headers: { 'content-type': 'text/event-stream' },
    });
  });
}

describe('Mounted runtime-note lifecycle, streaming stability, and live-region isolation', () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    MockEventSource.instances = [];
    (globalThis as any).EventSource = MockEventSource;
  });

  afterEach(() => {
    cleanup();
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    vi.restoreAllMocks();
  });

  it('preserves open state, summary focus, composer caret, scroll position, and live-region isolation across streaming and same-ID snapshot updates', async () => {
    let secondCallCtrl: SseController | null = null;
    const rawNotePayload =
      '[Runtime note] Started sub-agent \'coder\' in session child-1. <script>bad()</script> https://evil.example/payload';

    const fetchMock = createSseMockFetch((callIndex, ctrl) => {
      if (callIndex === 0) {
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r1' });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_snapshot_start',
          value: {
            companions: [
              'session_compaction',
              'history_reasoning',
              'history_tool_coalesce',
              'history_runtime_notes',
            ],
          },
        });
        ctrl.send({
          type: 'MESSAGES_SNAPSHOT',
          messages: [
            {
              id: 'runtime-note-v1-a',
              role: 'user',
              content: rawNotePayload,
            },
            {
              id: '00000000-0000-4000-8000-000000000011',
              role: 'user',
              content: '[Runtime note] User lookalike prompt stays a user bubble',
            },
            {
              id: 'assistant-1',
              role: 'assistant',
              content: 'Initial reply.',
            },
          ],
        });
        ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
        ctrl.send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
        ctrl.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: {} });
        ctrl.send({
          type: 'CUSTOM',
          name: 'history_runtime_notes',
          value: { 'runtime-note-v1-a': "Sub-agent 'coder' started (session child-1)" },
        });
        ctrl.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r1' });
        ctrl.close();
        return;
      }

      if (callIndex === 1) {
        secondCallCtrl = ctrl;
        ctrl.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r2' });
      }
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { container } = render(
      <ChatProvider
        agentName="coding/coder"
        sessionId="s-live"
        isFreshSession={false}
        onOpenSubAgent={() => {}}
      >
        <div
          className="aui-thread-viewport"
          data-testid="viewport"
          style={{ height: 300, overflowY: 'auto' }}
        >
          <ThreadMessages />
        </div>
        <StatusBar />
        <textarea aria-label="Composer draft" defaultValue="Draft prompt" />
      </ChatProvider>,
    );

    const noteRow = await screen.findByTestId('runtime-note-row');
    const details = noteRow.querySelector('details.aui-runtime-note') as HTMLDetailsElement;
    const summary = noteRow.querySelector('summary.aui-runtime-note-summary') as HTMLElement;

    expect(details.open).toBe(false);
    expect(noteRow).not.toHaveClass('aui-user-message');
    expect(summary).toHaveTextContent("Runtime note · Sub-agent 'coder' started (session child-1)");

    // Ordinary lookalike user prompt renders as normal user bubble, not a disclosure.
    const userBubbles = container.querySelectorAll('.aui-user-message');
    expect(userBubbles).toHaveLength(1);
    expect(userBubbles[0]).toHaveTextContent('[Runtime note] User lookalike prompt stays a user bubble');

    // Literal body has zero links/scripts.
    const body = noteRow.querySelector('.aui-runtime-note-body') as HTMLElement;
    expect(body.textContent).toBe(rawNotePayload);
    expect(body.querySelectorAll('a, script, img')).toHaveLength(0);

    // Open the runtime note and keep focus on its summary + scrolled reading offset.
    fireEvent.click(summary);
    expect(details.open).toBe(true);
    summary.focus();
    expect(document.activeElement).toBe(summary);

    const viewport = screen.getByTestId('viewport');
    viewport.scrollTop = 120;

    // Trigger an unrelated snapshot update preserving runtime-note-v1-a + a streamed assistant delta.
    expect(MockEventSource.instances).toHaveLength(1);
    const listeners = MockEventSource.instances[0].addEventListener.mock.calls;
    const sessionUpdatedCall = listeners.find(([type]) => type === 'session-updated');
    expect(sessionUpdatedCall).toBeDefined();

    await act(async () => {
      sessionUpdatedCall![1](new MessageEvent('session-updated', { data: '{"after_seq":2}' }));
    });

    await waitFor(() => {
      expect(secondCallCtrl).not.toBeNull();
    });

    await act(async () => {
      secondCallCtrl!.send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: {
          companions: [
            'session_compaction',
            'history_reasoning',
            'history_tool_coalesce',
            'history_runtime_notes',
          ],
        },
      });
      secondCallCtrl!.send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          {
            id: 'runtime-note-v1-a',
            role: 'user',
            content: rawNotePayload,
          },
          {
            id: '00000000-0000-4000-8000-000000000011',
            role: 'user',
            content: '[Runtime note] User lookalike prompt stays a user bubble',
          },
          {
            id: 'assistant-1',
            role: 'assistant',
            content: 'Initial reply.',
          },
        ],
      });
      secondCallCtrl!.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      secondCallCtrl!.send({ type: 'CUSTOM', name: 'history_reasoning', value: {} });
      secondCallCtrl!.send({ type: 'CUSTOM', name: 'history_tool_coalesce', value: {} });
      secondCallCtrl!.send({
        type: 'CUSTOM',
        name: 'history_runtime_notes',
        value: { 'runtime-note-v1-a': "Sub-agent 'coder' started (session child-1)" },
      });
      secondCallCtrl!.send({ type: 'TEXT_MESSAGE_START', messageId: 'assistant-2', role: 'assistant' });
      secondCallCtrl!.send({ type: 'TEXT_MESSAGE_CONTENT', messageId: 'assistant-2', delta: 'Streaming update.' });
      secondCallCtrl!.send({ type: 'TEXT_MESSAGE_END', messageId: 'assistant-2' });
      secondCallCtrl!.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r2' });
      secondCallCtrl!.close();
    });

    await waitFor(() => {
      expect(screen.getByText('Streaming update.')).toBeInTheDocument();
    });

    // Same <details> stays open, summary keeps focus, and scrollTop stays undisturbed.
    const sameDetails = screen.getByTestId('runtime-note-row').querySelector('details.aui-runtime-note') as HTMLDetailsElement;
    expect(sameDetails).toBe(details);
    expect(sameDetails.open).toBe(true);
    expect(document.activeElement).toBe(summary);
    expect(viewport.scrollTop).toBe(120);

    // Raw runtime-note payload never enters any live region.
    const liveRegions = container.querySelectorAll('[aria-live], [role="status"], [role="alert"], [role="log"]');
    liveRegions.forEach((region) => {
      expect(region.textContent).not.toContain('Started sub-agent');
      expect(region.textContent).not.toContain('evil.example');
    });

    // Focus the composer with an active selection BEFORE a subsequent runtime-note snapshot arrives,
    // and verify focus + caret selection survive the update.
    const composer = screen.getByLabelText('Composer draft') as HTMLTextAreaElement;
    composer.focus();
    composer.setSelectionRange(2, 5);
    expect(document.activeElement).toBe(composer);

    let thirdCallCtrl: SseController | null = null;
    fetchMock.mockImplementationOnce(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const encoder = new TextEncoder();
      const rawBody = typeof init?.body === 'string' ? init.body : '';
      void rawBody;
      let streamController!: ReadableStreamDefaultController<Uint8Array>;
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          streamController = controller;
        },
      });
      thirdCallCtrl = {
        body: {},
        send: (event) => {
          streamController.enqueue(encoder.encode(`data: ${JSON.stringify(event)}\n\n`));
        },
        close: () => {
          streamController.close();
        },
      };
      return new Response(stream, {
        status: 200,
        headers: { 'content-type': 'text/event-stream' },
      });
    });

    await act(async () => {
      sessionUpdatedCall![1](new MessageEvent('session-updated', { data: '{"after_seq":3}' }));
    });
    await waitFor(() => {
      expect(thirdCallCtrl).not.toBeNull();
    });
    await act(async () => {
      thirdCallCtrl!.send({ type: 'RUN_STARTED', threadId: 't1', runId: 'r3' });
      thirdCallCtrl!.send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      thirdCallCtrl!.send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          { id: 'runtime-note-v1-a', role: 'user', content: rawNotePayload },
          {
            id: '00000000-0000-4000-8000-000000000011',
            role: 'user',
            content: '[Runtime note] User lookalike prompt stays a user bubble',
          },
          { id: 'assistant-1', role: 'assistant', content: 'Initial reply.' },
          { id: 'assistant-2', role: 'assistant', content: 'Streaming update.' },
          { id: 'runtime-note-v1-b', role: 'user', content: '[Runtime note] Second arrived note' },
        ],
      });
      thirdCallCtrl!.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      thirdCallCtrl!.send({
        type: 'CUSTOM',
        name: 'history_runtime_notes',
        value: {
          'runtime-note-v1-a': "Sub-agent 'coder' started (session child-1)",
          'runtime-note-v1-b': 'Timing: 0.4s',
        },
      });
      thirdCallCtrl!.send({ type: 'RUN_FINISHED', threadId: 't1', runId: 'r3' });
      thirdCallCtrl!.close();
    });

    await waitFor(() => {
      expect(screen.getAllByTestId('runtime-note-row')).toHaveLength(2);
    });
    expect(document.activeElement).toBe(composer);
    expect(composer.selectionStart).toBe(2);
    expect(composer.selectionEnd).toBe(5);
    expect((screen.getAllByTestId('runtime-note-row')[1].querySelector('details') as HTMLDetailsElement).open).toBe(false);
    expect((screen.getAllByTestId('runtime-note-row')[0].querySelector('details') as HTMLDetailsElement).open).toBe(true);
  });

  it('starts notes closed when switching to a new session', async () => {
    const fetchMock = createSseMockFetch((callIndex, ctrl) => {
      const noteId = callIndex === 0 ? 'runtime-note-v1-s1' : 'runtime-note-v1-s2';
      ctrl.send({ type: 'RUN_STARTED', threadId: `t-${callIndex}`, runId: `r-${callIndex}` });
      ctrl.send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      ctrl.send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [{ id: noteId, role: 'user', content: `[Runtime note] Note ${callIndex}` }],
      });
      ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      ctrl.send({
        type: 'CUSTOM',
        name: 'history_runtime_notes',
        value: { [noteId]: 'Timing: 0.5s' },
      });
      ctrl.send({ type: 'RUN_FINISHED', threadId: `t-${callIndex}`, runId: `r-${callIndex}` });
      ctrl.close();
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { rerender } = render(
      <ChatProvider
        key="coding/coder:s-1"
        agentName="coding/coder"
        sessionId="s-1"
        isFreshSession={false}
        onOpenSubAgent={() => {}}
      >
        <ThreadMessages />
      </ChatProvider>,
    );

    const row1 = await screen.findByTestId('runtime-note-row');
    const summary1 = row1.querySelector('summary') as HTMLElement;
    fireEvent.click(summary1);
    expect((row1.querySelector('details') as HTMLDetailsElement).open).toBe(true);

    rerender(
      <ChatProvider
        key="coding/coder:s-2"
        agentName="coding/coder"
        sessionId="s-2"
        isFreshSession={false}
        onOpenSubAgent={() => {}}
      >
        <ThreadMessages />
      </ChatProvider>,
    );

    await waitFor(() => {
      const row2 = screen.getByTestId('runtime-note-row');
      expect(row2).toHaveAttribute('data-wire-id', 'runtime-note-v1-s2');
      expect((row2.querySelector('details') as HTMLDetailsElement).open).toBe(false);
    });
  });

  it('forwards MESSAGES_SNAPSHOT to SubAgentNotesContext inside explicit runtime-notes snapshot units', async () => {
    const fetchMock = createSseMockFetch((_callIndex, ctrl) => {
      ctrl.send({ type: 'RUN_STARTED', threadId: 't-sub', runId: 'r-sub' });
      ctrl.send({
        type: 'CUSTOM',
        name: 'history_snapshot_start',
        value: { companions: ['session_compaction', 'history_runtime_notes'] },
      });
      ctrl.send({
        type: 'MESSAGES_SNAPSHOT',
        messages: [
          {
            id: 'runtime-note-v1-sub',
            role: 'user',
            content: '[Runtime note] Sub-agent notice',
          },
          {
            id: 'assistant-parent',
            role: 'assistant',
            content: '',
            toolCalls: [
              {
                id: 'tc-sub-1',
                type: 'function',
                function: {
                  name: 'coder_session_send',
                  arguments: '{"message":"hi"}',
                },
              },
            ],
          },
        ],
      });
      ctrl.send({ type: 'CUSTOM', name: 'session_compaction', value: { compaction: null } });
      ctrl.send({
        type: 'CUSTOM',
        name: 'history_runtime_notes',
        value: { 'runtime-note-v1-sub': 'Sub-agent started' },
      });
      ctrl.send({
        type: 'CUSTOM',
        name: 'sub_agent_progress',
        value: {
          tool_call_id: 'tc-sub-1',
          invocation_id: 'inv-sub-1',
          agent: 'coding/coder',
          session_id: 'child-99',
          status: 'running',
          elapsed_ms: 1200,
          usage: { input_tokens: 10, output_tokens: 5, cached_tokens: 0 },
          tool_call_count: 1,
        },
      });
      ctrl.send({ type: 'RUN_FINISHED', threadId: 't-sub', runId: 'r-sub' });
      ctrl.close();
    });
    globalThis.fetch = fetchMock as unknown as typeof fetch;

    function SubAgentProbe() {
      const subAgent = useContext(SubAgentNotesContext);
      const count = subAgent.notes.filter((n) => n.parentMessageId === 'assistant-parent').length;
      return <div data-testid="subagent-count">{count}</div>;
    }

    render(
      <ChatProvider
        agentName="coding/coder"
        sessionId="s-sub"
        isFreshSession={false}
        onOpenSubAgent={() => {}}
      >
        <SubAgentProbe />
      </ChatProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('subagent-count')).toHaveTextContent('1');
    });
  });

  it('filters collapsed details descendants and hidden/inert/disabled controls in getDialogFocusables', () => {
    const dialog = document.createElement('div');
    dialog.innerHTML = `
      <button id="close">Close</button>
      <details id="closed-details">
        <summary id="closed-summary">Runtime note</summary>
        <a id="inside-closed" href="https://example.com">Inside closed</a>
      </details>
      <details id="open-details" open>
        <summary id="open-summary">Open note</summary>
        <button id="inside-open">Inside open</button>
      </details>
      <div hidden><button id="hidden-btn">Hidden</button></div>
      <div inert><button id="inert-btn">Inert</button></div>
      <div style="visibility: hidden">
        <button id="vis-hidden">Vis hidden</button>
        <button id="vis-override" style="visibility: visible">Vis override</button>
      </div>
      <fieldset disabled><button id="fieldset-disabled">Disabled</button></fieldset>
    `;
    document.body.appendChild(dialog);
    try {
      const ids = getDialogFocusables(dialog).map((el) => el.id);
      expect(ids).toEqual(['close', 'closed-summary', 'open-summary', 'inside-open', 'vis-override']);
    } finally {
      dialog.remove();
    }
  });
});
